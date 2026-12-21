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
        if valid && interface == Some(false) && w >= h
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

/// Vertical metrics of the data-driven wide Properties controls. Points are relative
/// to the scrolling page origin, so the same bands are used for hit testing and paint.
#[derive(Clone, Copy)]
pub(crate) struct WideBody {
    pub top: f32,
    pub unit: f32,
}

impl WideBody {
    pub fn title(self) -> f32 { self.top + 32.0 * self.unit }
    pub fn first(self) -> f32 { self.top + 84.0 * self.unit }
    pub fn version_header(self) -> (f32, f32) {
        (self.first() + 60.0 * self.unit, 46.0 * self.unit)
    }
    pub fn versions_start(self) -> f32 {
        let (y, h) = self.version_header();
        y + h + 4.5 * self.unit
    }
    pub fn version_height(self, index: usize, floor: f32) -> f32 {
        let lines = if index == 0 { 56.0 } else { 53.0 };
        (lines * self.unit).max(floor)
    }
    /// Field caption, optional explanation, inset selector and bottom padding.
    pub fn selector(self, y: f32, help: bool) -> (f32, f32, f32) {
        let well_y = y + (if help { 66.0 } else { 38.0 }) * self.unit;
        let well_h = (56.0 * self.unit).max(44.0);
        (well_y, well_h, well_y + well_h + 12.0 * self.unit)
    }
}

#[cfg(test)]
mod tests {
    use super::RailProfile::{self, Existing, OdinWide};

    // Bands measured on the unmodified W10 reference; do not use the reference as a texture.
    #[test]
    fn w200_scaled_bands_match_reference_and_move_with_scroll() {
        let a = super::WideBody { top: 72.4, unit: 1.9 };
        let (y, h) = a.version_header();
        let first = a.versions_start();
        for (actual, expected) in [(a.first(), 232.0), (y, 346.0), (y + h, 433.0),
            (first, 442.0), (first + a.version_height(0, 44.0), 548.0),
            (first + a.version_height(0, 44.0) + a.version_height(1, 44.0), 648.0)] {
            assert!((actual - expected).abs() < 1.5);
        }
        let (well, height, _) = a.selector(a.first(), false);
        assert!((well - 304.0).abs() < 1.0 && (well + height - 410.0).abs() < 1.0);
    }

    #[test]
    fn w200_version_table_follows_scroll_unit_and_minimum_target() {
        for u in [1.0, 1.5, 1.9] {
            let a = super::WideBody { top: 76.0, unit: u };
            let b = super::WideBody { top: -124.0, unit: u };
            let (y, h) = a.version_header();
            assert!(a.title() < a.first() && a.first() + 40.0 * u < y);
            assert!((a.versions_start() - y - h - 4.5 * u).abs() < 0.001);
            assert!((a.versions_start() - b.versions_start() - 200.0).abs() < 0.001);
            assert!(a.version_height(0, 44.0) >= 44.0);
        }
        let a = super::WideBody { top: 0.0, unit: 0.5 };
        assert_eq!(a.version_height(0, 44.0), 44.0);
    }

    #[test]
    fn w200_update_cards_reserve_help_and_full_hit_height_without_overlap() {
        for u in [0.75, 1.0, 1.9] {
            let a = super::WideBody { top: 0.0, unit: u };
            let (y0, h0, bottom0) = a.selector(a.first(), false);
            let next = bottom0 + 28.0 * u;
            let (y1, h1, bottom1) = a.selector(next, true);
            assert!(h0 >= 44.0 && h1 == h0 && y0 + h0 < bottom0 && bottom0 < next);
            assert!(y1 - next > y0 - a.first() && y1 + h1 < bottom1);
        }
    }

    #[test]
    fn w194_gap13_gate_requires_verified_normal_interface_wide_screen_and_body_room() {
        let detect = |screen, body, s, ppp, interface| RailProfile::for_view(screen, body, s, ppp, interface);
        let screen = [1920.0, 1080.0];
        let body = [1920.0, 930.0];
        assert_eq!(detect(screen, body, 1.8, 1.0, Some(false)), OdinWide);
        assert_eq!(detect([960.0, 540.0], [960.0, 465.0], 1.0, 2.0, Some(false)), OdinWide);
        assert_eq!(detect([2560.0,1080.0],body,1.8,1.0,Some(false)), OdinWide);
        assert_eq!(detect(screen,[900.0,450.0],1.0,1.0,Some(false)), OdinWide);
        for interface in [None, Some(true)] {
            assert_eq!(detect(screen, body, 1.8, 1.0, interface), Existing);
        }
        for (screen, body, s, ppp) in [
            ([1080.0, 1920.0], body, 1.8, 1.0),
            (screen, [700.0, 450.0], 1.0, 1.0), (screen, [1920.0, 480.0], 1.8, 1.0),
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
