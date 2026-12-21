//! Physical layout measurements, not a replay of official screenshots. Reference
//! sites admit these only after validating the real Steam launcher, view and accessibility.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CollectionGrid {
    pub unit: f32,
    pub inset: f32,
    pub side: f32,
    pub gap: f32,
    pub meta: f32,
}

impl CollectionGrid {
    pub const COLS: usize = 4;

    pub fn fit(unit: f32, width: f32) -> Option<Self> {
        let layout = Self {
            unit,
            inset: 54.0 * unit,
            side: 351.0 * unit,
            gap: 42.36 * unit,
            meta: 100.0 * unit,
        };
        (unit.is_finite()
            && unit > 0.0
            && width.is_finite()
            && width >= 2.0 * layout.inset + 4.0 * layout.side + 3.0 * layout.gap)
            .then_some(layout)
    }

    // The reference leaves a trailing gutter. Keep the real local manager there
    // only if its localized label + icon fit; otherwise use its original row.
    pub fn manager_slot(self, inner_width: f32, minimum: f32) -> Option<(f32, f32)> {
        let offset = (self.side + self.gap) * Self::COLS as f32;
        let room = inner_width - offset;
        (room.is_finite() && minimum.is_finite() && minimum > 0.0 && room >= minimum)
            .then_some((offset, room))
    }

    pub fn body_start(self, content_top: f32) -> f32 {
        content_top + 141.0 * self.unit
    }
    pub fn clip_start(self, view_top: f32, tabs_bottom: f32) -> f32 {
        (view_top + 111.0 * self.unit).max(tabs_bottom)
    }
}

/// Row order is semantic: a scaled launcher still needs the same controller path.
/// Only geometry and painting depend on the measured reference layout.
pub(crate) fn order_downloads(steam_launcher: bool, standalone_arm: bool, reference: bool) -> bool {
    steam_launcher && (standalone_arm || reference)
}

/// Presentation-only flow. An otherwise eligible launcher may not match the exact
/// viewport/density gate. Use its normal layout scale in that case, not 1920px coordinates.
pub(crate) fn download_flow_unit(
    ordered: bool, measured: Option<f32>, scale: f32, accessible: impl FnOnce() -> bool,
) -> Option<f32> {
    if !ordered { return None; }
    let unit = match measured {
        Some(unit) => unit, // detection already checked the accessibility settings
        None if accessible() => scale / 1.8,
        None => return None,
    };
    (unit.is_finite() && unit > 0.0).then_some(unit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadHeading { Updates, Shaders }

impl DownloadHeading {
    // Anchoring to a key (rather than focus index 3) also works when bandwidth adds its speed picker.
    pub fn before(key: &str) -> Option<Self> {
        match key {
            "dl-auto-updates" => Some(Self::Updates),
            "dl-shader-precache" => Some(Self::Shaders),
            _ => None,
        }
    }

    /// (band height, text center from band start). The previous row has already added its gap.
    pub fn band(self, unit: f32) -> (f32, f32) {
        match self {
            Self::Updates => (102.0 * unit, 69.0 * unit),
            Self::Shaders => (67.0 * unit, 36.85 * unit),
        }
    }
}

/// Sort only the controls the host actually supplied. Unknown/extension rows have
/// equal rank and retain their relative order via the caller's stable sort.
pub(crate) fn download_rank(key: &str) -> usize {
    const ORDER: &[&str] = &[
        "dl-region",
        "dl-limit-bw",
        "dl-speed",
        "dl-bits",
        "dl-auto-updates",
        "dl-schedule",
        "dl-from",
        "dl-to",
        "dl-while-playing",
        "dl-steam-gameplay",
        "dl-connections",
    ];
    ORDER.iter().position(|&k| k == key).unwrap_or(ORDER.len())
}

pub(crate) const FAMILY_HEADER_TAG: &str = "aurora.bp.family.reference-header";

/// Public chrome only; no names, IDs, family membership or account state in the UI tag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FamilyHeader {
    pub unit: f32,
    pub inset: f32,
    pub account_y: f32,
    pub title_y: f32,
    pub height: f32,
}

pub(crate) fn family_header(unit: f32, width: f32, height: f32) -> Option<FamilyHeader> {
    if !(unit.is_finite() && unit > 0.0 && width.is_finite() && height.is_finite())
        || width / unit < 1200.0
        || height / unit < 700.0
    {
        return None;
    }
    // At body origin y=76: public headings start around y=207 and y=384.
    Some(FamilyHeader {
        unit,
        inset: 48.0 * unit,
        account_y: 131.0 * unit,
        title_y: 308.0 * unit,
        height: 380.0 * unit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w195_gap8_square_grid_and_fixed_clip_follow_real_scroll() {
        let g = CollectionGrid::fit(1.0, 1920.0).unwrap();
        assert_eq!(CollectionGrid::COLS, 4);
        assert_eq!((g.inset, g.side, g.meta), (54.0, 351.0, 100.0));
        assert!((g.side + g.gap - 393.36).abs() < 0.01);
        assert!(g.manager_slot(1812.0, 210.0).is_some());
        assert!(g.manager_slot(1812.0, 320.0).is_none());
        assert_eq!(g.body_start(76.0), 217.0);
        assert_eq!(g.body_start(45.0), 186.0);
        assert_eq!(g.clip_start(76.0, 170.0), 187.0);
        assert_eq!(g.clip_start(76.0, 195.0), 195.0);
        assert_eq!(
            CollectionGrid::fit(0.5, 960.0).unwrap().body_start(38.0),
            108.5
        );
        assert!(CollectionGrid::fit(1.0, 1280.0).is_none());
        assert!(CollectionGrid::fit(f32::NAN, 1920.0).is_none());
    }
    #[test]
    fn w201_gap8_download_flow_respects_scope_scale_and_accessibility() {
        assert_eq!(download_flow_unit(false, Some(1.0), 1.8, || unreachable!()), None);
        assert_eq!(download_flow_unit(true, Some(1.0), 1.8, || unreachable!()), Some(1.0));
        assert_eq!(download_flow_unit(true, None, 0.9, || true), Some(0.5));
        assert_eq!(download_flow_unit(true, None, 1.8, || false), None);
        assert_eq!(download_flow_unit(true, None, f32::NAN, || true), None);
    }

    #[test]
    fn w201_gap8_updates_heading_tracks_real_rows_and_scrolls_in_content() {
        let keys = ["dl-region", "dl-limit-bw", "dl-speed", "dl-bits", "dl-auto-updates",
                    "dl-schedule", "dl-while-playing", "dl-connections"];
        let mut anchors = keys.iter().enumerate().filter_map(|(i,k)| DownloadHeading::before(k).map(|h| (i,h)));
        assert_eq!(anchors.next(), Some((4, DownloadHeading::Updates)));
        assert_eq!(anchors.next(), None);
        let (height, center) = DownloadHeading::Updates.band(1.0);
        // g8-17: public heading at ~594; next card top at 627. g8-23 scrolled 305px.
        for offset in [0.0, 305.0] {
            assert_eq!((525.0-offset+center, 525.0-offset+height), (594.0-offset, 627.0-offset));
        }
        assert_eq!(DownloadHeading::Updates.band(0.5), (51.0, 34.5));
        assert_eq!(DownloadHeading::before("dl-shader-precache"), Some(DownloadHeading::Shaders));
    }

    #[test]
    fn w198_download_order_survives_layout_fallback_only_in_steam_launcher() {
        assert!(order_downloads(true, true, false));
        assert!(order_downloads(true, false, true));
        assert!(!order_downloads(true, false, false));
        for arm in [true, false] {
            for measured in [true, false] {
                assert!(!order_downloads(false, arm, measured));
            }
        }
    }

    #[test]
    fn w198_downloads_w12_host_focus_sequence_and_unknown_rows() {
        // Seven rows from W12, plus two extension rows with independent payloads.
        let mut live = [
            ("dl-auto-updates", 0), ("dl-while-playing", 1), ("dl-region", 2),
            ("dl-limit-bw", 3), ("dl-schedule", 4), ("dl-connections", 5),
            ("dl-bits", 6), ("other-a", 7), ("other-b", 8),
        ];
        live.sort_by_key(|row| download_rank(row.0));
        assert_eq!(live.map(|(_, original)| original), [2, 3, 6, 0, 4, 1, 5, 7, 8]);
    }

    #[test]
    fn w195_gap8_download_rank_keeps_host_values_and_conditional_rows() {
        let mut live = [
            ("dl-auto-updates", 1),
            ("extension-x", 5),
            ("dl-speed", 88),
            ("dl-bits", 0),
            ("dl-region", 33),
            ("extension-y", 7),
        ];
        live.sort_by_key(|r| download_rank(r.0));
        assert_eq!(
            live,
            [
                ("dl-region", 33),
                ("dl-speed", 88),
                ("dl-bits", 0),
                ("dl-auto-updates", 1),
                ("extension-x", 5),
                ("extension-y", 7)
            ]
        );
        assert_eq!(live.len(), 6); // no invented bandwidth/schedule step
    }
    #[test]
    fn w195_gap8_family_body_scales_or_falls_back_without_an_account() {
        let h = family_header(1.0, 1920.0, 925.0).unwrap();
        assert_eq!(
            (h.inset, 76.0 + h.account_y, 76.0 + h.title_y, h.height),
            (48.0, 207.0, 384.0, 380.0)
        );
        let half = family_header(0.5, 960.0, 463.0).unwrap();
        assert_eq!((half.title_y, half.height), (154.0, 190.0));
        for dims in [
            (1.0, 800.0, 925.0),
            (1.0, 1920.0, 400.0),
            (0.0, 1920.0, 925.0),
            (1.0, 1920.0, f32::NAN),
        ] {
            assert_eq!(family_header(dims.0, dims.1, dims.2), None);
        }
    }
}
