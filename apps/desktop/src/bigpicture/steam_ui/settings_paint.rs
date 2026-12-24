//! Paint-only Settings geometry and controls shared by the Steam shell and
//! the fixture rasterizer. Evidence, live values, text and input stay with callers.
use super::{SpPalette, w};
use egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, pos2,
    text::{LayoutJob, TextFormat},
    vec2,
};

pub(crate) const CARD_GAP: f32 = 6.0;
pub(crate) const CATEGORY_SCALE: f32 = 1.1;
pub(crate) const CATEGORY_LINE: f32 = 22.0 * CATEGORY_SCALE;
pub(crate) const CATEGORY_BASELINE: f32 = 18.5;
pub(crate) const CATEGORY_TRANSPARENT_BORDER: f32 = 1.40845;
pub(crate) const SECONDARY_BASELINE: f32 = 15.125;

/// The 1920x1080 System reference has 1353 CSS columns (DPR 1.42).
/// Only cap automatic launcher enlargement: never shrink an already smaller
/// desktop scale or squeeze compact text below its 1x logical size. The caller
/// omits the reference for other skins, in-game and large-text/contrast modes.
pub(crate) fn launcher_page_scale(scale: f32, unit: Option<f32>, zoom: f32, rail_bias: f32) -> f32 {
    let Some(unit) = unit.filter(|u| u.is_finite() && *u > 0.0) else { return scale };
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    scale.min((unit * 1.42 / rail_bias).max(1.0) * zoom)
}

/// Capture rows have 22 CSS px of line height and 10 px vertical padding.
/// Native interactive rows additionally keep their absolute touch target.
pub(crate) fn rail_row_height(scale: f32, min_hit: f32) -> f32 {
    (42.0 * scale).max(min_hit)
}

pub(crate) fn rail_row(rail: Rect, top: f32, height: f32) -> Rect {
    Rect::from_min_size(pos2(rail.left(), top), vec2(rail.width(), height))
}

/// Steam's measured 20vw column has a CSS minimum; both renderers reserve
/// the native detail-pane budget on compact or magnified screens.
pub(crate) fn rail_width(width: f32, css_scale: f32) -> f32 {
    (width * 0.20).max(240.0 * css_scale).min(width * 0.34)
}

/// PageListItem horizontal padding uses the full logical Settings viewport;
/// a narrow rail caps the inset without changing the focus rectangle.
pub(crate) fn rail_label_inset(rail_width: f32, viewport_width: f32, scale: f32) -> f32 {
    (12.0 * scale + 0.014 * viewport_width.max(0.0)).min(rail_width * 0.22)
}

/// Paint a Settings group separator with the caller's measured center and
/// thickness. Group membership, scrolling and hit areas remain caller-owned.
pub(crate) fn paint_rail_divider(p: &Painter, rail: Rect, y: f32, inset: f32, thickness: f32) {
    let line = Rect::from_min_max(
        pos2(rail.left() + inset, y - thickness * 0.5),
        pos2(rail.right() - inset, y + thickness * 0.5),
    );
    p.rect_filled(line, CornerRadius::ZERO, SpPalette::FIELD_SEPARATOR);
}

pub(crate) fn columns(screen: Rect, rail_width: f32) -> (Rect, Rect) {
    let split = screen.left() + rail_width;
    (
        Rect::from_min_max(screen.min, pos2(split, screen.bottom())),
        Rect::from_min_max(pos2(split, screen.top()), screen.max),
    )
}

pub(crate) fn paint_columns(p: &Painter, rail: Rect, pane: Rect) {
    p.rect_filled(rail, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
    p.rect_filled(pane, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);
}

#[derive(Clone, Copy)]
pub(crate) struct RowColumn {
    pub(crate) x: f32,
    pub(crate) width: f32,
}

impl RowColumn {
    pub(crate) fn measured(pane: Rect, full_width: f32) -> Self {
        let pad = (full_width * 0.028).min(pane.width() * 0.20);
        let width = (pane.width() - 2.0 * pad).clamp(1.0, 1100.0);
        Self {
            x: pane.center().x - width * 0.5,
            width,
        }
    }

    pub(crate) fn measured_peer(full_width: f32, rail_width: f32, left: f32) -> Self {
        let pane = full_width - rail_width;
        let pad = (full_width * 0.028).min(pane * 0.20);
        let width = (pane - 2.0 * pad).clamp(1.0, 1100.0);
        Self {
            x: left + rail_width + (pane - width) * 0.5,
            width,
        }
    }

    pub(crate) fn row(self, y: f32, height: f32) -> Rect {
        Rect::from_min_size(pos2(self.x, y), vec2(self.width, height))
    }

    /// Lay out the next card in the same semantic scroll flow. This does not
    /// register focus or read any device state.
    pub(crate) fn next(self, cursor: &mut f32, height: f32, gap: f32) -> Rect {
        let row = self.row(*cursor, height);
        *cursor = row.bottom() + gap;
        row
    }

    pub(crate) fn peer(self, top: f32, i: usize, height: f32, gap: f32) -> Rect {
        self.row(top + i as f32 * (height + gap), height)
    }
}

/// The 12% transform origin belongs to descendants, not to the registered hit rectangle.
pub(crate) fn category_x(row: Rect, offset: f32, zoom: f32) -> f32 {
    let origin = row.width() * 0.12;
    row.left() + origin + (offset - origin) * zoom
}

pub(crate) fn unfocused_category_positions(
    row: Rect,
    pad: f32,
    border: f32,
    scale: f32,
) -> (f32, f32) {
    let child_width = (row.width() - border - 2.0 * pad).max(0.0);
    let left = row.left() + border + pad - child_width * 0.12 * (CATEGORY_SCALE - 1.0);
    (
        left + 20.0 * scale * CATEGORY_SCALE * 0.5,
        left + (20.0 + 16.0) * scale * CATEGORY_SCALE,
    )
}

pub(crate) fn paint_category_highlight(p: &Painter, row: Rect, border: f32, focus_width: f32) {
    let area = Rect::from_min_max(row.min + vec2(border, 0.0), row.max);
    if area.is_positive() {
        let active = if focus_width > 0.0 {
            SpPalette::ACTIVE_TAB_BLUE_40
        } else {
            SpPalette::ACTIVE_TAB_BLUE_22
        };
        w::gradient(p, area, active, Color32::TRANSPARENT, true);
    }
    if focus_width > 0.0 {
        let indicator =
            Rect::from_min_size(row.min, vec2(focus_width.min(row.width()), row.height()));
        p.rect_filled(indicator, CornerRadius::ZERO, SpPalette::BLUE_8);
    }
}

pub(crate) fn action_button(row: Rect, inset: f32, width: f32, height: f32) -> Rect {
    Rect::from_min_size(
        pos2(row.right() - inset - width, row.center().y - height * 0.5),
        vec2(width, height),
    )
}

fn radius(r: f32) -> CornerRadius {
    CornerRadius::same(r.round().clamp(0.0, 255.0) as u8)
}

pub(crate) fn paint_card(p: &Painter, row: Rect, focused: bool, scale: f32) {
    if !row.min.is_finite()
        || !row.max.is_finite()
        || !row.is_positive()
        || !row.intersects(p.clip_rect())
    {
        return;
    }
    let fill = if focused {
        SpPalette::GREYNEUTRAL_8
    } else {
        SpPalette::GREYNEUTRAL_6
    };
    p.rect_filled(row, radius(2.0 * scale), fill);
}

pub(crate) fn paint_switch_track(p: &Painter, track: Rect, fill: Color32) {
    p.rect_filled(track, radius(track.height() * 0.5), fill);
}

/// Unknown snapshots pass no thumb. A live caller passes the verified
/// (possibly animating) thumb center; geometry never establishes radio state.
pub(crate) fn paint_switch_thumb(p: &Painter, thumb: Option<(Pos2, f32)>, fill: Color32) {
    if let Some((center, r)) = thumb
        && r > 0.0
    {
        p.circle_filled(center, r, fill);
    }
}

/// Appearance only: no radio identity, association state, or raw reading
/// crosses the painter boundary. These are the local scan's existing bins,
/// not an inference about any captured peer or the reference device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeerSignal {
    Unknown,
    Low,
    Medium,
    High,
}

impl PeerSignal {
    pub(crate) fn from_scan_percent(percent: u8) -> Self {
        match percent {
            1..=39 => Self::Low,
            40..=69 => Self::Medium,
            70..=100 => Self::High,
            // The scan also uses zero when SIGNAL is absent or unparseable.
            // It cannot establish a measured weak or disconnected network.
            _ => Self::Unknown,
        }
    }

    fn treatment(self, ink: Color32) -> (Color32, Option<usize>) {
        match self {
            Self::Unknown => {
                let [r, g, b, a] = ink.to_srgba_unmultiplied();
                // Preserve the recorded neutral silhouette (64/255 for
                // opaque ink). Mute the center as well as all three arcs.
                let alpha = ((u16::from(a) + 2) / 4) as u8;
                (Color32::from_rgba_unmultiplied(r, g, b, alpha), None)
            }
            Self::Low => (ink, Some(1)),
            Self::Medium => (ink, Some(2)),
            Self::High => (ink, Some(3)),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PeerGlyphs {
    pub(crate) security: Option<Rect>,
    pub(crate) signal: Rect,
    pub(crate) strength: PeerSignal,
    pub(crate) signal_ink: Color32,
    pub(crate) row_surface: Color32,
}

impl PeerGlyphs {
    pub(crate) fn paint(self, p: &Painter) {
        if let Some(security) = self.security {
            paint_lock(p, security, SpPalette::GREYNEUTRAL_10, self.row_surface);
        }
        let (ink, bands) = self.strength.treatment(self.signal_ink);
        paint_wireless_geometry(p, self.signal, ink, bands);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Caption {
    pub(crate) font_size: f32,
    pub(crate) line_height: f32,
    pub(crate) baseline: f32,
}

impl Caption {
    pub(crate) fn paint(
        self,
        p: &Painter,
        anchor: Pos2,
        align: Align2,
        label: &str,
        mut font: FontId,
        ink: Color32,
    ) {
        font.size = self.font_size;
        let mut job = LayoutJob::default();
        job.append(
            label,
            0.0,
            TextFormat {
                font_id: font,
                color: ink,
                line_height: Some(self.line_height),
                ..Default::default()
            },
        );
        job.wrap.max_rows = 1;
        let galley = p.layout_job(job);
        if let Some(line) = galley.rows.first()
            && let Some(glyph) = line.row.glyphs.first()
        {
            let x = align.anchor_size(anchor, galley.size()).min.x;
            let y = self.baseline - (line.pos.y + glyph.pos.y);
            p.galley(pos2(x, y), galley, ink);
        }
    }
}

pub(crate) fn paint_secondary_button(
    p: &Painter,
    button: Rect,
    label: &str,
    font: FontId,
    focused: bool,
    baseline: f32,
    scale: f32,
) {
    let p = p.with_clip_rect(button);
    let (fill, ink) = if focused {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else {
        (SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::FIELD_LABEL)
    };
    p.rect_filled(button, radius(2.0 * scale), fill);
    let inset = vec2(24.0, 10.0) * scale;
    let content = Rect::from_min_max(button.min + inset, button.max - inset);
    Caption {
        font_size: 16.0 * scale,
        line_height: 20.0 * scale,
        baseline: content.top() + baseline,
    }
    .paint(
        &p,
        content.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        ink,
    );
}

pub(crate) fn paint_internet_category(p: &Painter, rect: Rect, ink: Color32) {
    // The launcher category's constant three arcs (no connectivity state).
    let u = rect.width().min(rect.height()) / 20.0;
    let xy = |x: f32, y: f32| rect.min + vec2(x, y) * u;
    for radius in [6.8, 11.3, 15.8] {
        let points = (0..=12)
            .map(|step| {
                let a = std::f32::consts::FRAC_PI_2 * step as f32 / 12.0;
                xy(1.7 + radius * a.sin(), 18.1 - radius * a.cos())
            })
            .collect();
        p.add(egui::Shape::line(points, egui::Stroke::new(2.0 * u, ink)));
    }
    p.circle_filled(xy(3.6, 16.2), 1.9 * u, ink);
}

// Static category or neutral/known peer arcs from the pinned Settings vector.
pub(crate) fn paint_wireless_geometry(p: &Painter, rect: Rect, ink: Color32, bands: Option<usize>) {
    let u = rect.width().min(rect.height()) / 36.0;
    let center = rect.min + vec2(3.0, 33.0) * u;
    let point = |r: f32, i: usize| {
        let a = std::f32::consts::FRAC_PI_2 * i as f32 / 24.0;
        center + vec2(a.sin(), -a.cos()) * r * u
    };
    let mut wedge = vec![center];
    wedge.extend((0..=24).map(|i| point(7.54, i)));
    p.add(egui::Shape::convex_polygon(wedge, ink, Stroke::NONE));
    for (i, radius) in [12.92, 20.46, 28.0].into_iter().enumerate() {
        p.add(egui::Shape::line(
            (0..=24).map(|i| point(radius, i)).collect(),
            Stroke::new(
                4.0 * u,
                if bands.is_none_or(|n| i < n) {
                    ink
                } else {
                    ink.gamma_multiply(0.25)
                },
            ),
        ));
    }
}

// Observed Lock silhouette (static SteamUI sp.js @14472032/@7345154,
// 36x36 viewBox). No real security bit or action is represented.
fn paint_lock(p: &Painter, rect: Rect, ink: Color32, surface: Color32) {
    let u = rect.width().min(rect.height()) / 36.0;
    let xy = |x: f32, y: f32| rect.min + vec2(x, y) * u;
    // Shackle outer radius 8, inner radius 4, vertical legs.
    let mut shackle = vec![xy(12.0, 16.0)];
    shackle.extend((0..=24).map(|i| {
        let a = std::f32::consts::PI * (1.0 - i as f32 / 24.0);
        xy(18.0 + 6.0 * a.cos(), 10.0 - 6.0 * a.sin())
    }));
    shackle.push(xy(24.0, 16.0));
    p.add(egui::Shape::line(shackle, Stroke::new(4.0 * u, ink)));
    let mut body = vec![xy(6.0, 16.0), xy(30.0, 16.0)];
    body.extend((0..=32).map(|i| {
        let a = std::f32::consts::PI * i as f32 / 32.0;
        xy(18.0 + 12.0 * a.cos(), 22.0 + 12.0 * a.sin())
    }));
    p.add(egui::Shape::convex_polygon(body, ink, Stroke::NONE));
    p.rect_filled(
        Rect::from_min_max(xy(16.0, 21.0), xy(20.0, 27.0)),
        CornerRadius::ZERO,
        surface,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_scan_strength_becomes_only_a_bounded_visual_tier() {
        for (sample, tier) in [
            (0, PeerSignal::Unknown),
            (1, PeerSignal::Low),
            (39, PeerSignal::Low),
            (40, PeerSignal::Medium),
            (69, PeerSignal::Medium),
            (70, PeerSignal::High),
            (100, PeerSignal::High),
            (101, PeerSignal::Unknown),
            (255, PeerSignal::Unknown),
        ] {
            assert_eq!(PeerSignal::from_scan_percent(sample), tier);
        }
    }

    #[test]
    fn peer_unknown_mutes_the_center_and_arcs_without_moving_any_path() {
        use egui::epaint::ColorMode;

        let ctx = egui::Context::default();
        let slot = Rect::from_min_size(pos2(10.0, 8.0), vec2(24.0, 24.0));
        let ink = SpPalette::FIELD_LABEL;
        let [r, g, b, _] = ink.to_array();
        let neutral = Color32::from_rgba_unmultiplied(r, g, b, 64);
        let paint_paths = |strength| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(80.0, 64.0))),
                    ..Default::default()
                },
                |ui| {
                    PeerGlyphs {
                        security: None,
                        signal: slot,
                        strength,
                        signal_ink: ink,
                        row_surface: SpPalette::GREYNEUTRAL_6,
                    }
                    .paint(ui.painter());
                },
            );
            out.textures_delta.clear();
            out.shapes
                .into_iter()
                .filter_map(|item| match item.shape {
                    egui::Shape::Path(path) => Some(path),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let unknown = paint_paths(PeerSignal::Unknown);
        assert_eq!(unknown.len(), 4);
        assert_eq!(unknown[0].fill, neutral);
        assert!(unknown[1..]
            .iter()
            .all(|arc| arc.stroke.color == ColorMode::Solid(neutral)));

        for (tier, lit_arcs) in [
            (PeerSignal::Low, 1),
            (PeerSignal::Medium, 2),
            (PeerSignal::High, 3),
        ] {
            let paths = paint_paths(tier);
            assert_eq!(paths.len(), unknown.len());
            assert_eq!(paths[0].fill, ink);
            for (i, (path, reference)) in paths.iter().zip(&unknown).enumerate() {
                assert_eq!(path.points, reference.points);
                assert_eq!(path.stroke.width, reference.stroke.width);
                if i > 0 {
                    let expected = if i <= lit_arcs { ink } else { ink.gamma_multiply(0.25) };
                    assert_eq!(path.stroke.color, ColorMode::Solid(expected));
                }
            }
        }
    }

    #[test]
    fn measured_launcher_density_respects_compact_fonts_zoom_and_touch() {
        let density = |natural, unit, zoom| launcher_page_scale(natural, unit, zoom, 1.06);
        let css = density(1.765, Some(1.0), 1.0) * 1.06;
        assert!((rail_width(1920.0, css) - 384.0).abs() < 0.01);
        assert!((rail_row_height(css, 44.0) - 59.64).abs() < 0.01);
        assert_eq!(rail_row_height(1.0, 0.0), 42.0); // capture CSS units
        assert_eq!(rail_row_height(0.75, 44.0), 44.0); // native hit target
        assert_eq!(density(0.8, Some(0.4), 1.0), 0.8);
        assert_eq!(density(1.5, Some(0.4), 1.0), 1.0);
        assert!((density(2.1, Some(1.0), 1.25) * 1.06 - 1.775).abs() < 0.001);
        assert_eq!(density(1.765, None, 1.0), 1.765);
        assert_eq!(rail_width(600.0, 1.0), 204.0); // neither fixed 20% nor the old capture-only 240px
    }

    #[test]
    fn scroll_origin_preserves_the_independent_peer_row_pitch() {
        let column = RowColumn {
            x: 308.5,
            width: 1007.0,
        };
        let mut cursor = 77.5 - 25.0;
        for i in 0..10 {
            let observed = column.peer(77.5 - 25.0, i, 46.5, CARD_GAP);
            let live = column.next(&mut cursor, 46.5, CARD_GAP);
            assert_eq!(observed, live);
            assert_eq!(observed.width(), column.width);
        }
        assert_eq!(cursor, 577.5);
    }

    #[test]
    fn rail_divider_shares_viewport_padding_and_preserves_caller_thickness() {
        let rail = Rect::from_min_size(pos2(4.0, 10.0), vec2(100.0, 80.0));
        assert!((rail_label_inset(320.0, 1600.0, 1.0) - 34.4).abs() < 0.001);
        let inset = rail_label_inset(rail.width(), 960.0, 2.0);
        assert!((inset - 22.0).abs() < 0.001);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(160.0, 120.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            paint_rail_divider(ui.painter(), rail, 40.0, inset, 2.0);
        });
        out.textures_delta.clear();
        let expected = Rect::from_min_max(pos2(26.0, 39.0), pos2(82.0, 41.0));
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Rect(r)
                if r.rect == expected && r.fill == SpPalette::FIELD_SEPARATOR)
        }));
    }

    #[test]
    fn unfocused_rail_centers_track_responsive_flex_origin() {
        let row = Rect::from_min_size(pos2(0.0, 40.0), vec2(270.5, 42.0));
        let (icon, label) =
            unfocused_category_positions(row, 30.9493, CATEGORY_TRANSPARENT_BORDER, 1.0);
        assert!((icon - 40.871).abs() < 0.02);
        assert!((label - 69.471).abs() < 0.02);
        let moved = row.translate(vec2(33.0, -40.0));
        let (moved_icon, moved_label) =
            unfocused_category_positions(moved, 30.9493, CATEGORY_TRANSPARENT_BORDER, 1.0);
        assert!((moved_icon - icon - 33.0).abs() < 0.001);
        assert!((moved_label - label - 33.0).abs() < 0.001);
        assert_eq!(row.height(), moved.height());
    }

    #[test]
    fn switch_unknown_draws_no_thumb_and_never_selects_an_endpoint() {
        let ctx = egui::Context::default();
        let track = Rect::from_min_size(pos2(20.0, 20.0), vec2(38.0, 22.0));
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            paint_switch_track(ui.painter(), track, SpPalette::SURFACE_TRANSLUCENT_15);
            paint_switch_thumb(ui.painter(), None, SpPalette::HIGH_EMPHASIS);
        });
        // This test inspects paint geometry only; no atlas consumer runs.
        out.textures_delta.clear();
        assert!(
            out.shapes
                .iter()
                .any(|s| { matches!(&s.shape, egui::Shape::Rect(r) if r.rect == track) })
        );
        assert!(
            !out.shapes
                .iter()
                .any(|s| matches!(s.shape, egui::Shape::Circle(_)))
        );
    }
}

#[test]
fn launcher_scale_fits_qa92_rail_and_keeps_user_zoom() {
    let scale = launcher_page_scale(1.765, Some(1.0), 1.0, 1.06) * 1.06;
    assert!((rail_width(1920.0, scale) - 384.0).abs() < 0.01);
    assert!((rail_row_height(scale, 44.0) - 59.64).abs() < 0.01);
    assert_eq!(launcher_page_scale(1.765, None, 1.0, 1.06), 1.765);
    assert!(launcher_page_scale(1.765, Some(1.0), 1.25, 1.06) * 1.06 > scale);
}
