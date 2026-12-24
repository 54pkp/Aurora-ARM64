//! Shared measured Library resting artwork and Recent date material.
//! Inputs are the actual decoded portrait and caller-supplied truthful date.
//! Pixel projection does not change logical hit, scroll, or layout geometry.
use super::{SpPalette, primitives};
use egui::{Color32, CornerRadius, FontId, Painter, Pos2, Rect, pos2, vec2,
    text::{LayoutJob, TextFormat}};

/// The dsh44 and R48 ordinary Recent captures record a 1353.5-point CSS box, not the cropped
/// physical framebuffer. The actual computed inset is 2.8vw + 8px and
/// the portrait's unrounded 2:3 content height is 257.989px.
pub(super) const INSTALLED_RECENT_CONTENT_WIDTH: f32 = 1353.5;
pub(super) struct InstalledRecentMetrics {
    pub(super) edge: f32,
    pub(super) gap: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) row_gap: f32,
}
pub(super) fn installed_recent_metrics(content_width: f32) -> Option<InstalledRecentMetrics> {
    if !content_width.is_finite() || content_width <= 0.0 { return None; }
    let css = content_width / INSTALLED_RECENT_CONTENT_WIDTH;
    let edge = content_width * 0.028 + 8.0 * css;
    let height = 257.989 * css;
    let width = height * (2.0 / 3.0);
    // Six equal cards fill the actual available width. Preserve subpixel
    // layout until painting; do not quantize the serialized DOM bounds.
    let gap = (content_width - 2.0 * edge - 6.0 * width) / 5.0;
    Some(InstalledRecentMetrics { edge, gap, width, height, row_gap: 42.0 * css })
}

fn snap_resting_raster(rect: Rect, dpr: f32) -> Rect {
    if !dpr.is_finite() || dpr <= 0.0 { return rect; }
    let snap = |x: f32| (x * dpr).round() / dpr;
    // CSS lays out equal local image layers. Snap the origin and the
    // layer's own size independently, not two absolute endpoints: an
    // equal-width column must not alternate between unequal raster widths.
    let raster = Rect::from_min_size(pos2(snap(rect.left()), snap(rect.top())),
                                    vec2(snap(rect.width()), snap(rect.height())));
    if raster.is_finite() && raster.is_positive() { raster } else { rect }
}

/// Stable measured portraits use BasicUI brightness(.9), not a veil.
/// UV is determined by the unsnapped shape; equal local layers have equal
/// device-pixel sizes. Focus transforms and interactions stay logical.
pub(super) fn paint_resting_portrait(
    p: &Painter, card: Rect, texture: egui::load::SizedTexture, dpr: f32,
) -> bool {
    paint_portrait(p, card, texture, dpr, false)
}

/// Keep live and passive projection on one actual texture/UV/raster path.
/// Focus transforms are already owned by the caller; never rerasterize a
/// focused rect with resting-size snapping or infer art from its slot.
pub(super) fn paint_portrait(
    p: &Painter, card: Rect, texture: egui::load::SizedTexture, dpr: f32, focused: bool,
) -> bool {
    let size = texture.size;
    if !card.is_finite() || !card.is_positive() || !size.x.is_finite()
        || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0 {
        return false;
    }
    let source = size.x / size.y;
    let dest = card.width() / card.height();
    if !source.is_finite() || !dest.is_finite() || source <= 0.0 || dest <= 0.0 { return false; }
    let extent = vec2((dest / source).min(1.0), (source / dest).min(1.0));
    if extent.x <= 0.0 || extent.y <= 0.0 { return false; }
    let uv = Rect::from_center_size(pos2(0.5, 0.5), extent);
    let raster = if focused { card } else { snap_resting_raster(card, dpr) };
    let tint = if focused { Color32::WHITE } else { Color32::from_gray(230) };
    p.image(texture.id, raster, uv, tint);
    true
}

/// Outer soft drop shadow (`box-shadow: 0 0 5px 0 rgba(0,0,0,0.6)`) painted
/// strictly outside `rect` so translucent date surfaces keep their true tint.
fn paint_date_outer_shadow(p: &Painter, rect: Rect, s: f32) {
    let spread = (3.5 * s).max(1.0);
    let edge = Color32::from_black_alpha(72);
    let strip = |a: Pos2, b: Pos2, c: Pos2, d: Pos2| {
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(a, edge);
        mesh.colored_vertex(b, edge);
        mesh.colored_vertex(c, Color32::TRANSPARENT);
        mesh.colored_vertex(d, Color32::TRANSPARENT);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        p.add(mesh);
    };
    let lb = rect.left_bottom();
    let rb = rect.right_bottom();
    let lt = rect.left_top();
    let rt = rect.right_top();
    // Bottom, left, and right outer shadow fades (top abuts the capsule art).
    strip(lb, rb, pos2(rb.x, rb.y + spread), pos2(lb.x, lb.y + spread));
    strip(lt, lb, pos2(lb.x - spread, lb.y), pos2(lt.x - spread, lt.y));
    strip(rt, rb, pos2(rb.x + spread, rb.y), pos2(rt.x + spread, rt.y));
}

/// The caller supplies actual date semantics. Missing data stays empty.
/// Resting Library items carry BasicUI `filter: brightness(0.9)` across both
/// cover artwork and date strip; focused items render at full brightness.
pub(super) fn paint_recent_date_face(
    p: &Painter, rect: Rect, s: f32, focused: bool, label: Option<&str>,
) {
    if !rect.is_finite() || !rect.is_positive() || !s.is_finite() || s <= 0.0 { return; }
    let r = primitives::corner_radius(2.0 * s).sw;
    let rounding = CornerRadius { nw: 0, ne: 0, sw: r, se: r };
    paint_date_outer_shadow(p, rect, s);
    p.rect_filled(rect, rounding, SpPalette::SURFACE_TRANSLUCENT_15);
    if !focused {
        // BasicUI resting `filter: brightness(0.9)` attenuates the date strip
        // surface to match resting portrait luminance without altering the
        // underlying `SURFACE_TRANSLUCENT_15` fill contract.
        p.rect_filled(rect, rounding, Color32::from_black_alpha(20));
    }
    if let Some(label) = label {
        let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
        let ink = if focused { Color32::WHITE } else { Color32::from_gray(230) };
        let font = FontId::proportional((12.0 * s).min(rect.height() * 0.62));
        let mut job = LayoutJob::default();
        job.wrap.max_width = (rect.width() - 8.0 * s).max(1.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('\u{2026}');
        job.append(label, 0.0, TextFormat {
            font_id: font.clone(),
            line_height: Some((16.0 * s).min(rect.height())),
            color: ink,
            ..Default::default()
        });
        let galley = clipped.layout_job(job);
        let line_h = clipped.fonts_mut(|f| f.row_height(&font));
        let align_h = if line_h.is_finite() && line_h > 0.0 {
            line_h.max(galley.size().y)
        } else {
            galley.size().y
        };
        let x = rect.center().x - galley.size().x * 0.5;
        let y = rect.center().y - align_h * 0.5;
        clipped.galley(pos2(x, y), galley, ink);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resting_layer_origin_and_size_snap_uniformly_without_moving_layout() {
        let g = installed_recent_metrics(INSTALLED_RECENT_CONTENT_WIDTH).unwrap();
        for dpr in [1.0_f32, 1.25, 1.42, 1.5, 2.0] {
            for column in 0..6 {
                let rect = Rect::from_min_size(pos2(g.edge + column as f32 * (g.width + g.gap), 148.5),
                    vec2(g.width, g.height));
                let snapped = snap_resting_raster(rect, dpr);
                for (got, source) in [(snapped.left(), rect.left()), (snapped.width(), rect.width()),
                                      (snapped.top(), rect.top()), (snapped.height(), rect.height())] {
                    assert!((got * dpr - (source * dpr).round()).abs() < 0.001);
                    assert!((got - source).abs() * dpr <= 0.501);
                }
                assert_eq!(snap_resting_raster(rect, 0.0), rect);
                assert_eq!(snap_resting_raster(rect, f32::NAN), rect);
            }
        }
        assert!((2.0 * g.edge + 6.0 * g.width + 5.0 * g.gap - INSTALLED_RECENT_CONTENT_WIDTH).abs() < 0.001);
    }
    #[test]
    fn installed_recent_metrics_reflow_without_rounded_dom_card_offsets() {
        let g = installed_recent_metrics(INSTALLED_RECENT_CONTENT_WIDTH).unwrap();
        let x: Vec<_> = (0..6).map(|i| ((g.edge + i as f32 * (g.width + g.gap)) * 1.42).round() as i32).collect();
        assert_eq!(x, vec![65, 375, 684, 994, 1303, 1613]);
        assert_eq!((g.width * 1.42).round(), 244.0);
        let larger = installed_recent_metrics(INSTALLED_RECENT_CONTENT_WIDTH * 2.0).unwrap();
        assert!((larger.width - g.width * 2.0).abs() < 0.001);
        assert!((larger.row_gap - g.row_gap * 2.0).abs() < 0.001);
        assert!(installed_recent_metrics(0.0).is_none());
    }

    #[test]
    fn recent_date_face_distinguishes_resting_and_focused_brightness_and_emits_outer_shadow() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0));
        let strip = Rect::from_min_size(pos2(40.0, 80.0), vec2(172.0, 24.0));
        for focused in [false, true] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_recent_date_face(ui.painter(), strip, 1.0, focused, Some("Today"));
            });
            out.textures_delta.clear();
            let fills: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == strip => Some(r.fill),
                _ => None,
            }).collect();
            assert!(fills.contains(&SpPalette::SURFACE_TRANSLUCENT_15));
            assert_eq!(fills.contains(&Color32::from_black_alpha(20)), !focused);
            let shadow_meshes = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Mesh(_))).count();
            assert_eq!(shadow_meshes, 3, "outer shadow must paint 3 disjoint exterior strips");
        }
    }
}
