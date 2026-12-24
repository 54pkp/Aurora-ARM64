//! Shared measured Library resting artwork and Recent date material.
//! Inputs are the actual decoded portrait and caller-supplied truthful date.
//! Pixel projection does not change logical hit, scroll, or layout geometry.
use super::{SpPalette, primitives};
use egui::{Align2, Color32, CornerRadius, FontId, Painter, Rect, pos2, vec2,
    text::{LayoutJob, TextFormat}};

fn snap_resting_raster(rect: Rect, dpr: f32) -> Rect {
    if !dpr.is_finite() || dpr <= 0.0 { return rect; }
    let snap = |x: f32| (x * dpr).round() / dpr;
    let raster = Rect::from_min_max(pos2(snap(rect.left()), snap(rect.top())),
                                    pos2(snap(rect.right()), snap(rect.bottom())));
    if raster.is_positive() { raster } else { rect }
}

/// Stable measured portraits use BasicUI brightness(.9), not a veil.
/// UV is determined by the unsnapped shape; both absolute raster edges
/// land on physical pixels. Focus transforms and interactions stay logical.
pub(super) fn paint_resting_portrait(
    p: &Painter, card: Rect, texture: egui::load::SizedTexture, dpr: f32,
) -> bool {
    let size = texture.size;
    if !card.is_positive() || !card.width().is_finite() || !card.height().is_finite()
        || !size.x.is_finite() || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0 {
        return false;
    }
    let source = size.x / size.y;
    let dest = card.width() / card.height();
    let extent = vec2((dest / source).min(1.0), (source / dest).min(1.0));
    let uv = Rect::from_center_size(pos2(0.5, 0.5), extent);
    let raster = snap_resting_raster(card, dpr);
    p.image(texture.id, raster, uv, Color32::from_gray(230));
    true
}

/// The caller supplies actual date semantics. Missing data stays empty.
pub(super) fn paint_recent_date_face(p: &Painter, rect: Rect, s: f32, label: Option<&str>) {
    let r = primitives::corner_radius(2.0 * s).sw;
    p.rect_filled(rect, CornerRadius { nw: 0, ne: 0, sw: r, se: r },
        SpPalette::SURFACE_TRANSLUCENT_15);
    if let Some(label) = label {
        let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
        let mut job = LayoutJob::default();
        job.append(label, 0.0, TextFormat {
            font_id: FontId::proportional(12.0 * s),
            line_height: Some(16.0 * s),
            color: Color32::WHITE,
            ..Default::default()
        });
        let galley = clipped.layout_job(job);
        let pos = Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size()).min;
        clipped.galley(pos, galley, Color32::WHITE);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resting_edges_snap_uniformly_without_moving_logical_geometry() {
        let rect = Rect::from_min_size(pos2(264.0, 148.5), vec2(172.0, 258.0));
        for dpr in [1.0_f32, 1.25, 1.42, 1.5, 2.0] {
            let snapped = snap_resting_raster(rect, dpr);
            for (got, source) in [(snapped.left(), rect.left()), (snapped.right(), rect.right()),
                                  (snapped.top(), rect.top()), (snapped.bottom(), rect.bottom())] {
                assert!((got * dpr - (source * dpr).round()).abs() < 0.001);
                assert!((got - source).abs() * dpr <= 0.501);
            }
        }
        assert_eq!(snap_resting_raster(rect, 0.0), rect);
        assert_eq!(snap_resting_raster(rect, f32::NAN), rect);
    }
}
