//! Shared rendering for Gear Manage's active child aperture and passive parent.
//! Real capability filtering, row IDs, action dispatch, and modal input stay in the host.

use egui::{Align2, Color32, CornerRadius, FontId, Painter, Rect, Stroke, pos2, vec2};

use super::{SpPalette, SpTypography, paint, w};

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

pub(super) fn paint_parent<'a>(
    painter: &Painter,
    bounds: Rect,
    parent: Rect,
    row_h: f32,
    gap: f32,
    s: f32,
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
        paint::line(
            &p,
            pos2(cell.left() + 14.0 * s, cell.center().y),
            Align2::LEFT_CENTER,
            row.label,
            w::font(SpTypography::FIELD_LABEL * s),
            ink,
            (cell.width() - 48.0 * s).max(1.0),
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
        SpPalette::GREYNEUTRAL_11
    };
    paint::line(
        p,
        pos2(row.right() - 14.0 * s, row.center().y),
        Align2::RIGHT_CENTER,
        label,
        font,
        quiet_ink,
        w.max(1.0),
    );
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
