//! Shared rendering for Gear Manage's active child aperture and passive parent.
//! Real capability filtering, row IDs, action dispatch, and modal input stay in the host.

use egui::emath::GuiRounding;
use egui::{Align2, Color32, CornerRadius, FontId, Painter, Rect, Stroke, pos2, vec2};

use super::{SpPalette, SpTypography, paint, w};
#[cfg(test)]
use crate::test_textures::FrameTextures;

#[derive(Clone, Copy)]
pub(super) struct SideMetrics {
    pub width: f32,
    pub row_h: f32,
    pub margin: f32,
    pub center_bias: f32,
}

/// The host computes counts from the actual rows. Only core rows contribute
/// to the aperture; additional commands stay in the host's scroll content.
pub(super) fn side_panels(
    bounds: Rect,
    centered_parent: Rect,
    metrics: SideMetrics,
    anchor_offset: f32,
    core_h: f32,
) -> Option<(Rect, Rect)> {
    let parent = centered_parent.translate(vec2(-0.5 * metrics.width, 0.0));
    let anchor_y = parent.top() + anchor_offset;
    let bottom = bounds.bottom() - metrics.margin;
    if bottom - core_h < bounds.top() + metrics.margin {
        return None;
    }
    let top = (anchor_y - 0.5 * metrics.row_h - metrics.center_bias)
        .clamp(bounds.top() + metrics.margin, bottom - core_h);
    let height = core_h.min(bottom - top);
    let child = Rect::from_min_size(pos2(parent.right(), top), vec2(metrics.width, height));
    Some((parent, child))
}

/// Row edges are derived from counts, just like the panel height and scroll
/// extent. A fitted edge uses the exact aperture boundary, not an epsilon
/// that could make an actually clipped row actionable.
#[derive(Clone, Copy)]
pub(super) struct FlatGearRows {
    origin: f32,
    row_h: f32,
    gap: f32,
    anchor: Option<(usize, usize, f32)>,
}

impl FlatGearRows {
    pub(super) fn new(
        viewport: (f32, f32),
        whole_viewport: bool,
        scroll: f32,
        metrics: (f32, f32),
        total: (usize, usize),
        side_core: Option<(usize, usize)>,
    ) -> Self {
        let (top, bottom) = viewport;
        let (row_h, gap) = metrics;
        let extent = row_h * total.0 as f32 + gap * total.1 as f32;
        let max_scroll = (extent - (bottom - top).max(0.0)).max(0.0);
        let fitted = if bottom <= top {
            None
        } else if scroll > 0.0 && scroll == max_scroll && top + extent != bottom {
            // Fit the nominal tail even if an ancestor clips the other end
            // of the aperture. The host still checks the actual body clip,
            // so a real crop of this row does not become actionable.
            Some(total)
        } else if whole_viewport && scroll == 0.0 {
            side_core.or_else(|| (top + extent == bottom).then_some(total))
        } else {
            None
        };
        Self {
            origin: top - scroll,
            row_h,
            gap,
            anchor: fitted.map(|(rows, gaps)| (rows, gaps, bottom)),
        }
    }

    pub(super) fn edge(self, rows: usize, gaps: usize) -> f32 {
        let height = |rows, gaps| self.row_h * rows as f32 + self.gap * gaps as f32;
        match self.anchor {
            _ if rows == 0 && gaps == 0 => self.origin,
            Some((r, g, y)) if rows <= r && gaps <= g => y - height(r - rows, g - gaps),
            Some((r, g, y)) if rows >= r && gaps >= g => y + height(rows - r, gaps - g),
            _ => self.origin + height(rows, gaps),
        }
    }
}

pub(super) struct ParentRow<'a> {
    pub label: &'a str,
    pub manage: bool,
    pub submenu: bool,
    pub gap_after: bool,
}

pub(super) fn paint_gear_context_chevron(p: &Painter, cell: Rect, s: f32) {
    let at = pos2(cell.right() - 13.0 * s, cell.center().y);
    p.line(
        vec![
            at + vec2(-2.0 * s, -4.0 * s),
            at + vec2(2.0 * s, 0.0),
            at + vec2(-2.0 * s, 4.0 * s),
        ],
        Stroke::new((1.4 * s).max(1.0), SpPalette::GREYNEUTRAL_11),
    );
}

// The render-only headless scene also includes this module. Keep its official
// unscaled entry point; the live host passes its independently measured type.
pub(super) fn paint_parent<'a>(
    painter: &Painter, bounds: Rect, parent: Rect, row_h: f32, gap: f32, s: f32,
    rows: impl IntoIterator<Item = ParentRow<'a>>,
) {
    paint_parent_with_type(painter, bounds, parent, row_h, gap, s, s, rows);
}

pub(super) fn paint_parent_with_type<'a>(
    painter: &Painter,
    bounds: Rect,
    parent: Rect,
    row_h: f32,
    gap: f32,
    s: f32,
    text_s: f32,
    rows: impl IntoIterator<Item = ParentRow<'a>>,
) {
    let p = painter.with_clip_rect(bounds.intersect(parent));
    p.rect_filled(parent, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
    let mut top = parent.top();
    for row in rows {
        let cell = Rect::from_min_size(pos2(parent.left(), top), vec2(parent.width(), row_h));
        if row.manage {
            // Breadcrumb only: it is not a second active action or focus face.
            p.rect_filled(cell, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_7);
        }
        let ink = if row.manage {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_12
        };
        // Match the active Gear row's own padding and leave the submenu
        // chevron its own gutter. This parent row stays strictly paint-only.
        let end = if row.submenu { 36.0 } else { 14.0 };
        let label_cell = Rect::from_min_max(
            pos2(cell.left() + 14.0 * s, cell.top()),
            pos2(cell.right() - end * s, cell.bottom()),
        );
        paint_bounded_label(
            &p,
            label_cell,
            Align2::LEFT_CENTER,
            row.label,
            w::font(SpTypography::FIELD_LABEL * text_s),
            ink,
        );
        if row.submenu {
            paint_gear_context_chevron(&p, cell, s);
        }
        top += row_h;
        if row.gap_after {
            let separator =
                Rect::from_min_size(pos2(parent.left(), top), vec2(parent.width(), gap));
            p.rect_filled(separator, CornerRadius::ZERO, Color32::BLACK);
            top += gap;
        }
    }
}

// Prefer the full label at the existing font. The host's row heights, hit
// rectangles and scroll extent must not change just because a label is long.
pub(super) fn paint_bounded_label(
    p: &Painter,
    cell: Rect,
    align: Align2,
    label: &str,
    font: FontId,
    ink: Color32,
) {
    let clip = cell.intersect(p.clip_rect());
    if !clip.is_positive() || label.is_empty() || !font.size.is_finite() || font.size <= 0.0 {
        return;
    }

    let layout = |size| {
        let mut font = font.clone();
        font.size = size;
        let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, ink, cell.width());
        job.wrap.max_rows = 2;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = None;
        p.layout_job(job)
    };
    let pixels_per_point = p.ctx().pixels_per_point();
    let anchor = match align {
        Align2::RIGHT_CENTER => cell.right_center(),
        Align2::CENTER_CENTER => cell.center(),
        _ => cell.left_center(),
    };
    let origin_limits = |galley: &egui::Galley| {
        // Advance bounds do not include glyph overhang (e.g. the hook of
        // Inter's j). Fit the outline plus the advance box, and leave an
        // origin on the raster grid that still fits after text snapping.
        let footprint = galley.rect.union(galley.mesh_bounds);
        let edge = |origin: egui::Pos2, round: fn(f32) -> f32| {
            let snap = |v| round(v * pixels_per_point) / pixels_per_point;
            pos2(snap(origin.x), snap(origin.y))
        };
        let min = edge(cell.min - footprint.min.to_vec2(), f32::ceil);
        let max = edge(cell.max - footprint.max.to_vec2(), f32::floor);
        (min.x <= max.x && min.y <= max.y).then_some((min, max))
    };
    let fits = |galley: &egui::Galley| {
        !galley.elided && (1..=2).contains(&galley.rows.len())
            && origin_limits(galley).is_some()
    };
    let mut galley = layout(font.size);
    if !fits(&galley) {
        // The actual reserved cell (including the Local only 28% cap) may
        // need more than a 20% font reduction. Search the largest measured
        // complete two-line fit instead of painting the elided lower bound.
        let (mut lo, mut hi) = (0.5_f32.min(font.size), font.size);
        let lower = layout(lo);
        if fits(&lower) {
            galley = lower;
            for _ in 0..10 {
                let mid = (lo + hi) * 0.5;
                let candidate = layout(mid);
                if fits(&candidate) {
                    lo = mid;
                    galley = candidate;
                } else {
                    hi = mid;
                }
            }
        } else {
            // Extremely narrow but positive geometry can be smaller than a
            // rasterizable glyph even at the minimum size. Preserve the full
            // single-line galley and scale its actual mesh uniformly into the
            // reserved cell. Ordinary rows use the re-rasterized fit above.
            let full = p.layout_job(egui::text::LayoutJob::simple_singleline(
                label.to_owned(), font.clone(), ink,
            ));
            let size = full.rect.union(full.mesh_bounds).size();
            let factor = (cell.width() / size.x.max(f32::MIN_POSITIVE))
                .min(cell.height() / size.y.max(f32::MIN_POSITIVE)).min(1.0);
            let mut shape = egui::epaint::TextShape::new(pos2(0.0, 0.0), full, ink);
            shape.transform(egui::emath::TSTransform::from_scaling(factor * 0.9999));
            galley = shape.galley;
        }
    }

    let origin = align.anchor_size(anchor, galley.size()).min - galley.rect.min.to_vec2();
    let shifted = if let Some((min, max)) = origin_limits(&galley) {
        let snapped = origin.round_to_pixels(pixels_per_point);
        anchor + (snapped.clamp(min, max) - snapped)
    } else {
        // The subpixel-scale fallback may have no whole raster point.
        // Contain it in the same cell, never extend the clipping aperture.
        let footprint = galley.rect.union(galley.mesh_bounds);
        let min = cell.min - footprint.min.to_vec2();
        let max = (cell.max - footprint.max.to_vec2()).max(min);
        anchor + (origin.clamp(min, max) - origin)
    };
    paint::line_galley(&p.with_clip_rect(clip), shifted, align, label, galley, ink);
}

/// Existing inline Local only label; return the width to reserve for its text.
pub(super) fn paint_private_scope(
    p: &Painter,
    row: Rect,
    s: f32,
    label: &str,
    font: FontId,
    focused: bool,
    ink: Color32,
) -> f32 {
    let w = p
        .layout_no_wrap(label.to_owned(), font.clone(), ink)
        .size()
        .x
        .min(row.width() * 0.28);
    let quiet_ink = if focused {
        SpPalette::FOCUS_INK
    } else {
        // Reuse the real row's ink. The smaller scope label is already
        // visually secondary; gray11 only just passes on the idle card and
        // falls under 4.5:1 on an unfocused hover face.
        ink
    };
    let right = row.right() - 14.0 * s;
    let cell = Rect::from_min_max(pos2(right - w, row.top()), pos2(right, row.bottom()));
    paint_bounded_label(p, cell, Align2::RIGHT_CENTER, label, font, quiet_ink);
    w + 10.0 * s
}

#[cfg(test)]
#[test]
fn manage_side_aperture_uses_core_height_and_clamps_inside_modal() {
    let bounds = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
    let center = Rect::from_min_size(pos2(820.0, 300.0), vec2(280.0, 242.0));
    let metrics = SideMetrics {
        width: 280.0,
        row_h: 48.0,
        margin: 16.0,
        center_bias: 3.0,
    };
    let (parent, child) = side_panels(bounds, center, metrics, 96.0, 146.0).unwrap();
    assert_eq!(parent.left(), 680.0);
    assert_eq!(child.left(), parent.right());
    assert_eq!(child.top(), 369.0);
    assert_eq!(child.height(), 146.0);
    let (_, low) = side_panels(bounds, center, metrics, 850.0, 146.0).unwrap();
    assert_eq!(low.bottom(), bounds.bottom() - metrics.margin);
    assert!(side_panels(bounds, center, metrics, 96.0, bounds.height()).is_none());
}
#[cfg(test)]
#[test]
fn manage_long_parent_labels_and_local_scope_stay_in_their_columns() {
    const PARENT: &str = "Configure controller mappings for this installed game";
    const SCOPE: &str = "Only on this device";
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1365.0, 800.0));
    let mut frame = ctx.run_ui(
        egui::RawInput { screen_rect: Some(bounds), ..Default::default() },
        |ui| {
            let p = ui.painter();
            for (i, s) in [1.42, 1.42 * 1.25, 1.42 * 1.5].into_iter().enumerate() {
                let top = 24.0 + 150.0 * i as f32;
                let parent = Rect::from_min_size(pos2(20.0, top), vec2(280.0 * s, 48.0 * s));
                let active = parent.translate(vec2(parent.width(), 0.0));
                let parent_font = w::font(SpTypography::FIELD_LABEL * s);
                let scope_font = w::font(12.0 * s);
                assert!(p.layout_no_wrap(PARENT.to_owned(), parent_font, Color32::WHITE).size().x
                    > parent.width() - 48.0 * s);
                assert!(p.layout_no_wrap(SCOPE.to_owned(), scope_font.clone(), Color32::WHITE).size().x
                    > active.width() * 0.28);
                paint_parent(p, bounds, parent, 48.0 * s, 2.0 * s, s, [
                    ParentRow { label: PARENT, manage: true, submenu: true, gap_after: false },
                ]);
                let reserved = paint_private_scope(p, active, s, SCOPE, scope_font, i == 0, Color32::WHITE);
                assert!((reserved - (active.width() * 0.28 + 10.0 * s)).abs() < 1e-3);
            }
        },
    );
    // Consume this synthetic frame's atlas delta before assertions: if an
    // assertion fails, unwinding must report it rather than panic again in
    // TexturesDelta::drop and abort the entire shared harness.
    textures.finish(&mut frame);
    for label in [PARENT, SCOPE] {
        let mut seen = 0;
        for item in &frame.shapes {
            if let egui::Shape::Text(t) = &item.shape
                && t.galley.text() == label
            {
                assert!(!t.galley.elided);
                assert!((1..=2).contains(&t.galley.rows.len()));
                let rect = t.galley.rect.translate(t.pos.to_vec2());
                assert!(item.clip_rect.expand(1.0).contains_rect(rect));
                seen += 1;
            }
        }
        assert_eq!(seen, 3);
    }
}


#[cfg(test)]
#[test]
fn w52_gear_local_scope_uses_legible_ink_in_actual_idle_hover_and_focus_faces() {
    use super::game_menu_row_paint::{GearRowTone, paint_gear_row_face};
    use crate::bigpicture::steam_skin::wcag_contrast_ratio;
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1500.0, 800.0));
    let mut frames = Vec::new();
    for s in [1.0, 1.25, 1.5] {
        for (focused, glow) in [(false, 0.0), (false, 1.0), (true, 0.0)] {
            let mut frame = ctx.run_ui(egui::RawInput {screen_rect:Some(bounds),..Default::default()}, |ui| {
                let rect = Rect::from_min_size(pos2(40.0, 40.0), vec2(280.0*s, 48.0*s));
                let p = ui.painter();
                let ink = paint_gear_row_face(p,rect,GearRowTone::Normal,focused,glow);
                let reserved = paint_private_scope(p,rect,s,"Local only",w::font(12.0*s),focused,ink);
                assert!(reserved > 10.0*s && reserved < rect.width()*0.5);
            });
            textures.finish(&mut frame);
            frames.push((focused,glow,frame.shapes));
        }
    }
    for (focused,glow,shapes) in frames {
        let bg = if focused {SpPalette::FOCUS_BG}
            else if glow > 0.0 {SpPalette::GREYNEUTRAL_7} else {SpPalette::GREYNEUTRAL_6};
        let expected = if focused {SpPalette::FOCUS_INK} else {SpPalette::GREYNEUTRAL_12};
        let mut count = 0;
        for item in shapes {
            if let egui::Shape::Text(text) = &item.shape
                && text.galley.text() == "Local only"
            {
                assert_eq!(text.fallback_color, expected);
                assert!(wcag_contrast_ratio(text.fallback_color,bg) >= 4.5);
                assert!(item.clip_rect.expand(1.0).contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
                count+=1;
            }
        }
        assert_eq!(count,1);
    }
}


#[cfg(test)]
#[test]
fn w52_manage_low_anchor_keeps_first_and_last_core_rows_inside_the_drawer() {
    // Same CSS units used by FlatContextList; the drawer ends before the
    // footer. At either supported scale the bottom clamp must not sacrifice
    // the last row or move the child horizontally away from its parent.
    for s in [1.42_f32, 1.42 * 1.5] {
        let bounds = Rect::from_min_max(pos2(0.0, 40.0 * s), pos2(1920.0, 1080.0 - 42.0 * s));
        let m = SideMetrics {
            width: 280.0 * s,
            row_h: 48.0 * s,
            margin: 16.0 * s,
            center_bias: 3.0 * s,
        };
        let gap = 2.0 * s;
        let parent_h = 7.0 * m.row_h + 2.0 * gap;
        let centered = Rect::from_min_size(
            pos2(bounds.center().x - m.width * 0.5, bounds.bottom() - m.margin - parent_h),
            vec2(m.width, parent_h),
        );
        let core_h = 3.0 * m.row_h + gap;
        let last_anchor = 6.0 * m.row_h + 2.0 * gap;
        let (parent, child) = side_panels(bounds, centered, m, last_anchor, core_h).unwrap();
        assert!(bounds.expand(0.01).contains_rect(parent));
        assert!(bounds.expand(0.01).contains_rect(child));
        assert!((parent.right() - child.left()).abs() < 0.01);
        assert!((child.bottom() - (bounds.bottom() - m.margin)).abs() < 0.01);
        let first = Rect::from_min_size(child.min, vec2(child.width(), m.row_h));
        let last = Rect::from_min_size(pos2(child.left(), child.bottom() - m.row_h), vec2(child.width(), m.row_h));
        assert!(child.expand(0.01).contains_rect(first));
        assert!(child.expand(0.01).contains_rect(last));
        assert!(!first.intersect(last).is_positive());
    }
}

#[cfg(test)]
#[test]
fn w52_gear_flat_edge_matches_core_and_scrolled_tail_without_widening_clip() {
    // A real three-row Manage core includes the gap before Uninstall.
    // This exact native origin and fractional scale used to step past the
    // measured aperture by one f32 ULP, losing the last row's strict witness.
    let top = 443.0999755859375_f32;
    let row = 48.0 * 1.9;
    let gap = 2.0 * 1.9;
    let bottom = top + (3.0 * row + gap);
    let old_edge = ((top + row) + (row + gap)) + row;
    assert!(old_edge > bottom);

    let whole = FlatGearRows::new((top, bottom), true, 0.0, (row, gap), (9, 3), Some((3, 1)));
    assert_eq!(whole.edge(0, 0), top);
    assert_eq!(whole.edge(3, 1), bottom);
    assert!(whole.edge(2, 1) < bottom);
    assert!(whole.edge(3, 2) > bottom, "next action remains offscreen");
    assert!(whole.edge(4, 2) > whole.edge(3, 2));

    let max = (9.0 * row + 3.0 * gap) - (bottom - top);
    let tail = FlatGearRows::new((top, bottom), true, max, (row, gap), (9, 3), Some((3, 1)));
    assert_eq!(tail.edge(9, 3), bottom);
    assert!(tail.edge(8, 3) < bottom);

    let clipped = FlatGearRows::new((top, bottom), false, 0.0, (row, gap), (9, 3), Some((3, 1)));
    assert!(clipped.edge(3, 1) > bottom - 1.0);
    let incomplete = FlatGearRows::new((top, bottom - 1.0), true, 0.0, (row, gap), (3, 1), None);
    assert!(incomplete.edge(3, 1) > bottom - 1.0, "a genuine crop is not anchored as a fit");
}

#[cfg(test)]
#[test]
fn m46l_gear_caption_and_passive_chevron_keep_raster_ink_inside_reserved_cells() {
    use egui::emath::GuiRounding;
    use std::sync::Arc;

    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "m46l-inter".into(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
        ))),
    );
    fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap()
        .insert(0, "m46l-inter".into());
    ctx.set_fonts(fonts);
    const LABEL: &str = "j Adjust local controller layout for this device";
    const TITLE: &str = "j Adventure in the starship and the collector editions";
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(340.0, 180.0));
    let viewport = Rect::from_min_size(pos2(30.0, 77.0), vec2(260.0, 72.0));
    let clipped = Rect::from_min_max(pos2(0.0, 97.0), bounds.max);
    for (dpr, clip) in [(1.0, bounds), (1.5, bounds), (1.5, clipped)] {
        let mut raw = egui::RawInput { screen_rect: Some(bounds), ..Default::default() };
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
        let mut frame = ctx.run_ui(
            raw,
            |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_bounded_label(&p, Rect::from_min_size(pos2(42.0, 0.0), vec2(185.0, 68.0)),
                    Align2::CENTER_CENTER, TITLE, w::font(18.0 * 1.5 * 1.5), Color32::WHITE);
                paint_parent_with_type(
                    &p, bounds, viewport, 72.0, 3.0, 1.5, 2.25,
                    [ParentRow { label: LABEL, manage: false, submenu: true, gap_after: false }],
                );
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut frame);
        let mut arrow = None;
        let mut label = None;
        let mut title = None;
        for item in &frame.shapes {
            match &item.shape {
                egui::Shape::Path(path) if path.points.len() == 3 => arrow = Some(path),
                egui::Shape::Text(t) if t.galley.text() == LABEL => label = Some((item.clip_rect, t)),
                egui::Shape::Text(t) if t.galley.text() == TITLE => title = Some((item.clip_rect, t)),
                _ => (),
            }
        }
        let (label_clip, label) = label.expect("passive row retained its entire string");
        let ink = |t: &egui::epaint::TextShape| {
            t.galley.mesh_bounds.translate(t.pos.round_to_pixels(frame.pixels_per_point).to_vec2())
        };
        let lane = Rect::from_min_max(
            pos2(viewport.left() + 14.0 * 1.5, viewport.top()),
            pos2(viewport.right() - 36.0 * 1.5, viewport.bottom()),
        );
        assert_eq!(label_clip, lane.intersect(clip));
        assert!(lane.expand(0.001).contains_rect(ink(label)),
            "view {dpr}: passive label {} escapes its own lane {}", ink(label), lane);
        let arrow = arrow.expect("passive submenu arrow");
        let arrow_left = arrow.points.iter().map(|point| point.x).fold(f32::INFINITY, f32::min);
        assert!(ink(label).right() < arrow_left - arrow.stroke.width);
        assert!(!label.galley.elided);
        if clip == bounds {
            let (title_clip, title) = title.expect("game caption retained its entire string");
            assert!(!title.galley.elided);
            assert!(title_clip.expand(0.001).contains_rect(ink(title)),
                "view {dpr}: caption {} escapes its own lane {}", ink(title), title_clip);
        } else {
            assert!(title.is_none(), "fully offscreen caption has no text shape");
            assert!(!label_clip.contains_rect(lane), "scroll/host clipping was not widened");
        }
    }
}

#[cfg(test)]
#[test]
fn m49c_gear_tail_fit_survives_top_only_host_clip_but_not_a_real_bottom_crop() {
    use super::game_menu_row_paint::{GearRowTone, paint_gear_row_face};

    // Compact window, fractional scale, three core rows followed by more
    // actions. The final Back row fits at the nominal end of the aperture.
    let s = 0.94_f32;
    let bounds = Rect::from_min_max(pos2(0.0, 40.0 * s), pos2(1000.0, 450.0));
    let metrics = SideMetrics { width: 280.0 * s, row_h: 48.0 * s,
        margin: 16.0 * s, center_bias: 3.0 * s };
    let row_h = metrics.row_h;
    let gap = 2.0 * s;
    let parent_h = 7.0 * row_h + 2.0 * gap;
    let parent = Rect::from_min_size(pos2(bounds.center().x - metrics.width * 0.5, 86.820_01),
        vec2(metrics.width, parent_h));
    let (_, child) = side_panels(bounds, parent, metrics, 3.0 * row_h, 3.0 * row_h + gap)
        .expect("compact split still fits");
    let extent = 9.0 * row_h + 3.0 * gap;
    let max_scroll = extent - child.height();
    assert!((child.top() - max_scroll) + extent > child.bottom(),
        "fixture must distinguish an exact anchored edge from a f32 overshoot");
    let tail = |clip, scroll| {
        let edges = FlatGearRows::new((child.top(), child.bottom()), clip == child,
            scroll, (row_h, gap), (9, 3), Some((3, 1)));
        Rect::from_min_max(pos2(child.left(), edges.edge(8, 3)),
            pos2(child.right(), edges.edge(9, 3)))
    };
    let top_clipped = Rect::from_min_max(child.min + vec2(0.0, 2.0), child.max);
    let bottom_clipped = Rect::from_min_max(child.min,
        pos2(child.right(), child.bottom().next_down()));
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();

    for (clip, scroll, full_row) in [
        (child, max_scroll, true),
        (top_clipped, max_scroll, true),
        (bottom_clipped, max_scroll, false),
        (top_clipped, max_scroll - 1.0, false),
    ] {
        let row = tail(clip, scroll);
        let visible = row.intersect(clip);
        let mut hit_rect = Rect::NOTHING;
        let mut clicked = false;
        let mut render = |events| {
            let mut raw = egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
            let mut out = ctx.run_ui(raw, |ui| {
                ui.set_clip_rect(clip);
                let response = ui.interact(visible, ui.scope_id().with("gear-tail"), egui::Sense::click());
                hit_rect = response.interact_rect;
                clicked = response.clicked();
                let p = ui.painter();
                let ink = paint_gear_row_face(p, row, GearRowTone::Normal, true, 0.0);
                let cell = row.shrink2(vec2(14.0 * s, 0.0));
                paint_bounded_label(p, cell, Align2::LEFT_CENTER, "Back",
                    w::font(SpTypography::FIELD_LABEL * s), ink);
            });
            textures.finish(&mut out);
            out.shapes
        };
        let pos = visible.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        render(vec![egui::Event::PointerMoved(pos)]);
        render(vec![pointer(true)]);
        let shapes = render(vec![pointer(false)]);
        // egui reports the physical click even on the visible portion of a
        // cropped row. The real host adds the strict witness below.
        assert!(clicked);
        assert_eq!(hit_rect, visible);
        // The host uses the full row, not its intersected hit rectangle, for
        // the strict input witness. A real bottom crop must still fail it.
        assert_eq!(clip.contains_rect(row), full_row, "row {row:?}, clip {clip:?}");
        if full_row {
            assert_eq!(row.bottom(), child.bottom());
        } else {
            assert!(hit_rect.bottom() < row.bottom());
        }
        assert!(shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Text(text) => text.galley.text() == "Back"
                && clip.contains_rect(shape.clip_rect),
            _ => false,
        }));
    }
}
#[cfg(test)]
#[test]
fn m49v_manage_back_uses_current_smaller_aperture_and_tail_after_rows_retire() {
    use super::game_menu_row_paint::{GearRowTone, paint_gear_row_face};

    // The host supplies the row counts after applying current capabilities.
    // Lose the installed action and another optional row in a new pass. The
    // previous core aperture and tail scroll must not be used for the new
    // Back geometry. Parent Manage remains only a painted breadcrumb.
    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
    let back_id = egui::Id::unique("m49v-current-gear-back");
    for (s, dpr) in [(0.94_f32, 1.42), (1.0, 1.5), (1.5, 1.5)] {
        let bounds = Rect::from_min_max(pos2(0.0, 40.0 * s), pos2(1100.0, 710.0));
        let row_h = 48.0 * s;
        let gap = 2.0 * s;
        let width = 280.0 * s;
        let parent_h = 7.0 * row_h + 2.0 * gap;
        let centered = Rect::from_min_size(
            pos2(bounds.center().x - width * 0.5, 86.820_01),
            vec2(width, parent_h),
        );
        let metrics = SideMetrics {
            width,
            row_h,
            margin: 16.0 * s,
            center_bias: 3.0 * s,
        };
        let mut previous = None;
        for (total, gaps, core, core_gaps) in [(9, 3, 3, 1), (7, 2, 2, 0)] {
            let (parent, child) = side_panels(
                bounds,
                centered,
                metrics,
                3.0 * row_h,
                row_h * core as f32 + gap * core_gaps as f32,
            )
            .expect("both projected row sets fit a two-column aperture");
            let scroll = (row_h * total as f32 + gap * gaps as f32) - child.height();
            let clip = Rect::from_min_max(child.min + vec2(0.0, 2.0), child.max);
            let edges = FlatGearRows::new(
                (child.top(), child.bottom()),
                false,
                scroll,
                (row_h, gap),
                (total, gaps),
                Some((core, core_gaps)),
            );
            let back = Rect::from_min_max(
                pos2(child.left(), edges.edge(total - 1, gaps)),
                pos2(child.right(), edges.edge(total, gaps)),
            );
            if let Some((old_child, old_scroll, old_back)) = previous {
                assert_ne!(old_child, child);
                assert!(scroll < old_scroll);
                assert_ne!(old_back, back);
            }
            previous = Some((child, scroll, back));
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_max(egui::Pos2::ZERO, bounds.max)),
                ..Default::default()
            };
            raw.viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(raw, |ui| {
                paint_parent(
                    ui.painter(),
                    bounds,
                    parent,
                    row_h,
                    gap,
                    s,
                    [ParentRow {
                        label: "Manage",
                        manage: true,
                        submenu: true,
                        gap_after: false,
                    }],
                );
                ui.set_clip_rect(clip);
                ui.interact(back.intersect(clip), back_id, egui::Sense::click());
                let p = ui.painter();
                let ink = paint_gear_row_face(p, back, GearRowTone::Normal, true, 0.0);
                paint_bounded_label(
                    p,
                    back.shrink2(vec2(14.0 * s, 0.0)),
                    Align2::LEFT_CENTER,
                    "Back",
                    w::font(SpTypography::FIELD_LABEL * s),
                    ink,
                );
            });
            textures.finish(&mut out);
            assert_eq!(
                back.bottom(),
                child.bottom(),
                "current tail has exact lower edge"
            );
            assert!(
                clip.contains_rect(back),
                "Back must be fully visible, not merely hittable"
            );
            assert!(!parent.intersect(back).is_positive());
            let hit = crate::test_textures::last_pass_widget(&ctx, back_id)
                .expect("Back has a registered current-frame hit box");
            assert_eq!(hit.interact_rect, back);
            assert!(out.shapes.iter().any(|item| matches!(&item.shape,
                egui::Shape::Rect(r) if r.rect == parent && r.fill == SpPalette::GREYNEUTRAL_6
            )));
            assert!(!out.shapes.iter().any(|item| matches!(&item.shape,
                egui::Shape::Rect(r) if parent.contains_rect(r.rect) && r.fill == SpPalette::FOCUS_BG
            )));
            let mut labels = out.shapes.iter().filter_map(|item| match &item.shape {
                egui::Shape::Text(t) => Some((t.galley.text(), item.clip_rect, t.fallback_color)),
                _ => None,
            });
            assert!(
                labels
                    .clone()
                    .any(|(text, lane, _)| text == "Manage" && parent.contains_rect(lane))
            );
            assert!(labels.any(|(text, lane, ink)| {
                text == "Back" && back.contains_rect(lane) && ink == SpPalette::FOCUS_INK
            }));
        }
    }
}

#[cfg(test)]
#[test]
fn m54y_gear_lower_edge_multirow_arrow_and_horizontal_crop_keep_exact_witnesses() {
    use super::game_menu_row_paint::{GearRowTone, paint_gear_row_face};
    use egui::emath::GuiRounding;
    // The host selects two columns only when the measured width fits 2.5
    // times. This is just inside that real gate, not an invented flip path.
    // Exercise 150% type on separate fractional DPRs and a low parent anchor.
    for (s, dpr) in [(0.94_f32, 1.42_f32), (1.25, 1.5), (1.5, 1.9)] {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let width = 300.0 * s;
        let row_h = 62.0 * s;
        let gap = 2.0 * s;
        let margin = 16.0 * s;
        let bounds = Rect::from_min_size(pos2(11.23, 32.17),
            vec2(2.5 * width + 0.25, 400.0 * s));
        let parent_h = 4.0 * row_h + 2.0 * gap;
        let centered = Rect::from_min_size(
            pos2(bounds.center().x - width * 0.5, bounds.bottom() - margin - parent_h),
            vec2(width, parent_h),
        );
        let m = SideMetrics { width, row_h, margin, center_bias: 3.0 * s };
        let anchor = 3.0 * row_h + 2.0 * gap;
        let (parent, child) = side_panels(bounds, centered, m, anchor, 3.0 * row_h + gap)
            .expect("fit at host two-column threshold");
        assert!(bounds.contains_rect(parent));
        assert!(bounds.contains_rect(child));
        assert_eq!(parent.right(), child.left());
        assert!((child.bottom() - (bounds.bottom() - margin)).abs() * dpr < 0.01);
        let manage = Rect::from_min_size(pos2(parent.left(), parent.top() + anchor),
            vec2(width, row_h));
        let back_id = egui::Id::unique("m54y-back");
        let max_scroll = (6.0 * row_h + 2.0 * gap) - child.height();
        let edges = FlatGearRows::new((child.top(), child.bottom()), true, max_scroll,
            (row_h, gap), (6, 2), Some((3, 1)));
        let back = Rect::from_min_max(pos2(child.left(), edges.edge(5, 2)),
            pos2(child.right(), edges.edge(6, 2)));
        assert_eq!(back.bottom(), child.bottom());
        assert!(!manage.intersect(back).is_positive());
        let screen = Rect::from_min_max(pos2(0.0, 0.0), bounds.max + vec2(10.0, 10.0));
        let side_crop = Rect::from_min_max(child.min,
            pos2(child.right() - 1.0 / dpr, child.bottom()));
        for clip in [child, side_crop, child] {
            let visible = back.intersect(clip);
            let mut clicked = false;
            let mut registered = Rect::NOTHING;
            let mut render = |events| {
                let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut out = ctx.run_ui(raw, |ui| {
                    paint_parent_with_type(ui.painter(), bounds, parent, row_h, gap, s, 1.5*s, [
                        ParentRow { label: "Add to collection", manage: false, submenu: false, gap_after: true },
                        ParentRow { label: "Game options", manage: false, submenu: false, gap_after: false },
                        ParentRow { label: "Properties", manage: false, submenu: false, gap_after: true },
                        ParentRow { label: "Manage", manage: true, submenu: true, gap_after: false },
                    ]);
                    ui.set_clip_rect(clip);
                    let response = ui.interact(visible, back_id, egui::Sense::click());
                    clicked = response.clicked();
                    registered = response.interact_rect;
                    let ink = paint_gear_row_face(ui.painter(), back, GearRowTone::Normal, true, 0.0);
                    paint_bounded_label(ui.painter(), back.shrink2(vec2(14.0*s, 0.0)),
                        Align2::LEFT_CENTER, "Back", w::font(SpTypography::FIELD_LABEL * 1.5*s), ink);
                });
                textures.finish(&mut out);
                out
            };
            let pos = visible.center();
            let pointer = |pressed| egui::Event::PointerButton { pos,
                button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            render(vec![egui::Event::PointerMoved(pos)]);
            render(vec![pointer(true)]);
            let out = render(vec![pointer(false)]);
            assert!(clicked);
            assert_eq!(registered, visible);
            // Host rejects cropped full-row witnesses even if egui's partial
            // physical hit is valid; after crop removal the anchor is intact.
            assert_eq!(clip.contains_rect(back), clip == child);
            assert_eq!(crate::test_textures::last_pass_widget(&ctx, back_id).unwrap().interact_rect, visible);
            let arrow = out.shapes.iter().find_map(|item| match &item.shape {
                egui::Shape::Path(path) if path.points.len() == 3 => Some((item.clip_rect, path)),
                _ => None,
            }).expect("Manage breadcrumb arrow");
            let at = pos2(manage.right()-13.0*s, manage.center().y);
            assert!((arrow.1.points[1].x - (at.x + 2.0*s)).abs()*dpr < 0.01);
            assert!((arrow.1.points[1].y - at.y).abs()*dpr < 0.01,
                "gap-separated Manage arrow must retain its original parent row anchor");
            assert_eq!(arrow.0, parent.intersect(bounds));
            assert!(manage.contains(arrow.1.points[1]));
            let lane = Rect::from_min_max(pos2(manage.left()+14.0*s,manage.top()),
                pos2(manage.right()-36.0*s,manage.bottom()));
            let label = out.shapes.iter().find_map(|item| match &item.shape {
                egui::Shape::Text(t) if t.galley.text() == "Manage" => Some((item.clip_rect,t)),
                _ => None,
            }).expect("complete Manage label");
            assert!(!label.1.galley.elided);
            assert!(lane.expand(0.001).contains_rect(label.1.galley.mesh_bounds.translate(
                label.1.pos.round_to_pixels(out.pixels_per_point).to_vec2())));
            assert!(!out.shapes.iter().any(|item| matches!(&item.shape,
                egui::Shape::Rect(r) if parent.contains_rect(r.rect) && r.fill==SpPalette::FOCUS_BG)));
        }
    }
}

#[cfg(test)]
#[test]
fn m57q_shared_clip_preserves_passive_parent_and_exact_child_tail() {
    use super::game_menu_row_paint::{GearRowTone, paint_gear_row_face};
    use std::sync::Arc;

    const MANAGE: &str = "Manage installation and advanced compatibility settings for this game";
    const BACK: &str = "Back to the previous settings menu";
    // Standard, fractional native scale and larger accessibility text.
    for (s, text_s, dpr) in [(1.0_f32, 1.0, 1.0), (1.42, 1.42, 1.42), (1.0, 1.5, 1.42)] {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "m57q-inter".into(),
            Arc::new(egui::FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf",
            ))),
        );
        fonts
            .families
            .get_mut(&egui::FontFamily::Proportional)
            .unwrap()
            .insert(0, "m57q-inter".into());
        ctx.set_fonts(fonts);
        let mut textures = FrameTextures::default();

        let width = 276.0 * s;
        let row_h = 62.0 * s;
        let gap = 2.0 * s;
        let margin = 16.0 * s;
        let center_bias = 3.0 * s;
        let caption = 42.0 * s;
        let parent_h = 4.0 * row_h + 2.0 * gap;
        // Just inside the live two-column gate, including its caption and margins.
        let bounds = Rect::from_min_size(
            pos2(11.25, 37.25),
            vec2(2.5 * width + 0.25, parent_h + caption + 2.0 * margin + 0.25),
        );
        let lower = bounds.bottom() - margin;
        let y = (bounds.center().y + center_bias - 0.5 * parent_h)
            .clamp(bounds.top() + caption + 10.0 * s, lower - parent_h);
        let centered = Rect::from_min_size(
            pos2(bounds.center().x - 0.5 * width, y),
            vec2(width, parent_h),
        );
        let anchor = 3.0 * row_h + 2.0 * gap;
        let (parent, child) = side_panels(
            bounds,
            centered,
            SideMetrics {
                width,
                row_h,
                margin,
                center_bias,
            },
            anchor,
            3.0 * row_h + gap,
        )
        .expect("cascade fits just inside the host geometry gate");
        assert_eq!(parent.right(), child.left());
        assert!(!parent.intersect(child).is_positive());
        assert!((child.bottom() - lower).abs() * dpr < 0.01);
        let manage_row = Rect::from_min_size(
            pos2(parent.left(), parent.top() + anchor),
            vec2(width, row_h),
        );
        let label_cell = Rect::from_min_max(
            pos2(manage_row.left() + 14.0 * s, manage_row.top()),
            pos2(manage_row.right() - 36.0 * s, manage_row.bottom()),
        );

        let scroll = 6.0 * row_h + 2.0 * gap - child.height();
        let screen = Rect::from_min_max(egui::Pos2::ZERO, bounds.max + vec2(20.0, 20.0));
        let parent_crop =
            Rect::from_min_max(pos2(label_cell.left() + 52.0 * s, bounds.top()), bounds.max);
        let both_crop = Rect::from_min_max(
            parent_crop.min,
            pos2(child.right() - 1.0 / dpr, child.bottom() - 1.0 / dpr),
        );
        let back_id = egui::Id::unique("m57q-child-back");
        let mut original_ink = None;

        for (phase, ancestor) in [bounds, parent_crop, both_crop, bounds]
            .into_iter()
            .enumerate()
        {
            let parent_clip = parent.intersect(ancestor);
            let body_clip = child.intersect(ancestor);
            let edges = FlatGearRows::new(
                (child.top(), child.bottom()),
                body_clip == child,
                scroll,
                (row_h, gap),
                (6, 2),
                Some((3, 1)),
            );
            let back = Rect::from_min_max(
                pos2(child.left(), edges.edge(5, 2)),
                pos2(child.right(), edges.edge(6, 2)),
            );
            let visible = back.intersect(body_clip);
            assert_eq!(
                back.bottom(),
                child.bottom(),
                "clip must not move the nominal tail"
            );
            assert!(visible.is_positive());
            assert_eq!(body_clip.contains_rect(back), phase != 2);

            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            raw.viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(raw, |ui| {
                ui.set_clip_rect(ancestor);
                paint_parent_with_type(
                    ui.painter(),
                    bounds,
                    parent,
                    row_h,
                    gap,
                    s,
                    text_s,
                    [
                        ParentRow {
                            label: "Add to collection",
                            manage: false,
                            submenu: false,
                            gap_after: true,
                        },
                        ParentRow {
                            label: "Game options",
                            manage: false,
                            submenu: false,
                            gap_after: false,
                        },
                        ParentRow {
                            label: "Properties",
                            manage: false,
                            submenu: false,
                            gap_after: true,
                        },
                        ParentRow {
                            label: MANAGE,
                            manage: true,
                            submenu: true,
                            gap_after: false,
                        },
                    ],
                );

                // Same visible-intersection registration as the host; a partial
                // egui rectangle is not its separate complete-row witness.
                ui.set_clip_rect(body_clip);
                ui.interact(visible, back_id, egui::Sense::click());
                let p = ui.painter();
                let ink = paint_gear_row_face(p, back, GearRowTone::Normal, true, 0.0);
                paint_bounded_label(
                    p,
                    back.shrink2(vec2(14.0 * s, 0.0)),
                    Align2::LEFT_CENTER,
                    BACK,
                    w::font(SpTypography::FIELD_LABEL * text_s),
                    ink,
                );
            });
            textures.finish(&mut out);
            assert_eq!(
                crate::test_textures::last_pass_widget(&ctx, back_id)
                    .expect("active child registered")
                    .interact_rect,
                visible
            );

            let find_label = |label| {
                out.shapes
                    .iter()
                    .find_map(|entry| match &entry.shape {
                        egui::Shape::Text(t) if t.galley.text() == label => {
                            Some((entry.clip_rect, t))
                        }
                        _ => None,
                    })
                    .expect("full source label is still present")
            };
            let (parent_label_clip, parent_text) = find_label(MANAGE);
            assert!(!parent_text.galley.elided);
            assert_eq!(parent_text.galley.rows.len(), 2);
            // The raster coverage and origin must not follow a scissor edge:
            // clipped text is a crop, not a new measurement or line break.
            let parent_ink = parent_text.galley.mesh_bounds.translate(
                parent_text
                    .pos
                    .round_to_pixels(out.pixels_per_point)
                    .to_vec2(),
            );
            let origin_and_ink = (parent_text.pos, parent_ink);
            assert!(label_cell.expand(0.001).contains_rect(parent_ink));
            let crumb = out
                .shapes
                .iter()
                .find_map(|entry| match &entry.shape {
                    egui::Shape::Rect(face) if face.fill == SpPalette::GREYNEUTRAL_7 => {
                        Some((entry.clip_rect, face.rect))
                    }
                    _ => None,
                })
                .expect("passive breadcrumb face");
            assert_eq!(crumb.0, parent_clip);
            assert!((crumb.1.min - manage_row.min).length() * dpr < 0.01);
            assert!((crumb.1.max - manage_row.max).length() * dpr < 0.01);
            let crumb_lane = Rect::from_min_max(
                pos2(crumb.1.left() + 14.0 * s, crumb.1.top()),
                pos2(crumb.1.right() - 36.0 * s, crumb.1.bottom()),
            );
            assert_eq!(parent_label_clip, crumb_lane.intersect(parent_clip));
            if let Some(original) = original_ink {
                assert_eq!(
                    origin_and_ink, original,
                    "ancestor clip must not reflow parent text"
                );
            } else {
                original_ink = Some(origin_and_ink);
            }
            assert_eq!(
                parent_label_clip.contains_rect(parent_ink),
                phase != 1 && phase != 2
            );

            let mut arrows = out.shapes.iter().filter_map(|entry| match &entry.shape {
                egui::Shape::Path(p) if p.points.len() == 3 => Some((entry.clip_rect, p)),
                _ => None,
            });
            let (arrow_clip, arrow) = arrows.next().expect("one passive Manage arrow");
            assert!(arrows.next().is_none());
            assert_eq!(
                arrow_clip, parent_clip,
                "arrow inherits the shared ancestor clip"
            );
            let tip = arrow.points[1];
            assert!((tip.x - (manage_row.right() - 11.0 * s)).abs() * dpr < 0.01);
            assert!((tip.y - manage_row.center().y).abs() * dpr < 0.01);
            assert!(arrow_clip.contains(tip));
            assert!(tip.x > label_cell.right() && tip.x < child.left());

            let (active_clip, active_text) = find_label(BACK);
            assert_eq!(
                active_clip,
                back.shrink2(vec2(14.0 * s, 0.0)).intersect(body_clip)
            );
            assert_eq!(active_text.fallback_color, SpPalette::FOCUS_INK);
            let focused: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|entry| match &entry.shape {
                    egui::Shape::Rect(face) if face.fill == SpPalette::FOCUS_BG => {
                        Some((entry.clip_rect, face.rect))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                focused,
                vec![(body_clip, back)],
                "no active face in passive parent"
            );
        }
    }
}
