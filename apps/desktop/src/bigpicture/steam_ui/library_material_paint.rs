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

/// Same ordinary six-column pitch and resting width as the official game
/// gallery, but soundtrack art is square; don't stretch a portrait or
/// change the source identity.
pub(super) fn soundtrack_six_metrics(content_width:f32)->Option<InstalledRecentMetrics>{
    let mut m=installed_recent_metrics(content_width)?;
    m.height=m.width;
    Some(m)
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

/// Model Chromium's GPU compositor promotion for a focused BasicUI capsule:
/// the resting 0.95x layer snaps to integer physical pixels before `scale(1/0.95)`
/// expands it uniformly around its center.
pub(super) fn focused_compositor_rect(card: Rect, dpr: f32) -> Rect {
    if !dpr.is_finite() || dpr <= 0.0 || !card.is_finite() || !card.is_positive() {
        return card;
    }
    const REST_RATIO: f32 = 0.95;
    let resting = Rect::from_center_size(card.center(), card.size() * REST_RATIO);
    let snapped = snap_resting_raster(resting, dpr);
    let promoted = Rect::from_center_size(snapped.center(), snapped.size() / REST_RATIO);
    if promoted.is_finite() && promoted.is_positive() { promoted } else { card }
}

/// Stable measured portraits use BasicUI brightness(.9), not a veil.
/// UV is determined by the unsnapped shape; equal local layers have equal
/// device-pixel sizes. Focus transforms and interactions stay logical.
pub(super) fn paint_resting_portrait(
    p: &Painter, card: Rect, texture: egui::load::SizedTexture, dpr: f32,
) -> bool {
    paint_portrait(p, card, texture, dpr, false)
}

/// Share the exact source crop with the same-card badge backdrop.
pub(super) fn portrait_uv(card: Rect, size: egui::Vec2) -> Option<Rect> {
    if !card.is_finite() || !card.is_positive() || !size.x.is_finite()
        || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0 {
        return None;
    }
    let source = size.x / size.y;
    let dest = card.width() / card.height();
    if !source.is_finite() || !dest.is_finite() || source <= 0.0 || dest <= 0.0 { return None; }
    let extent = vec2((dest / source).min(1.0), (source / dest).min(1.0));
    if extent.x <= 0.0 || extent.y <= 0.0 { return None; }
    Some(Rect::from_center_size(pos2(0.5, 0.5), extent))
}

fn focus_aa_half_px(raster: Rect, dpr: f32, focused: bool) -> Option<f32> {
    if !focused || !dpr.is_finite() || dpr <= 0.0 || (dpr - 1.0).abs() <= 0.01 {
        return None;
    }
    let half = 0.5 / dpr;
    (raster.width() > 4.0 * half && raster.height() > 4.0 * half).then_some(half)
}

/// Only the actual snapped raster (including its existing AA fringe) can
/// contribute visible material. Near-row registration is not a paint receipt.
pub(super) fn visible_portrait_raster(p: &Painter, card: Rect, dpr: f32, focused: bool) -> Option<Rect> {
    let raster = if focused { focused_compositor_rect(card, dpr) } else { snap_resting_raster(card, dpr) };
    let bounds = raster.expand(focus_aa_half_px(raster, dpr, focused).unwrap_or(0.0));
    (p.opacity() > 0.0 && raster.is_finite() && raster.is_positive()
        && bounds.intersect(p.clip_rect()).is_positive()).then_some(raster)
}

/// Reject zero, non-finite, evicted or dimension-mismatched managed textures so
/// unavailable artwork never submits a black textured quad.
pub(super) fn portrait_texture_live(
    ctx: &egui::Context,
    texture: egui::load::SizedTexture,
) -> bool {
    let size = texture.size;
    if !size.x.is_finite() || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0 {
        return false;
    }
    match texture.id {
        egui::TextureId::Managed(_) => ctx.tex_manager().read().meta(texture.id).is_some_and(|meta| {
            meta.size[0] > 0
                && meta.size[1] > 0
                && size == vec2(meta.size[0] as f32, meta.size[1] as f32)
        }),
        egui::TextureId::User(_) => true,
    }
}

/// Keep live and passive projection on one actual texture/UV/raster path.
/// Focus transforms are already owned by the caller; never rerasterize a
/// focused rect with resting-size snapping or infer art from its slot.
/// True means valid ready art, even when entirely clipped. Returning false
/// for a hidden but valid texture would make the live caller paint a fallback.
pub(super) fn paint_portrait(
    p: &Painter, card: Rect, texture: egui::load::SizedTexture, dpr: f32, focused: bool,
) -> bool {
    if !portrait_texture_live(p.ctx(), texture) { return false; }
    let size = texture.size;
    let Some(uv) = portrait_uv(card, size) else { return false; };
    let Some(raster) = visible_portrait_raster(p, card, dpr, focused) else { return true; };
    if focused && dpr.is_finite() && dpr > 0.0 && (dpr - 1.0).abs() > 0.01 {
        // Model Chromium's GPU-composited `scale(1/0.95)` quad edge coverage:
        // inner core at full opacity + 1 physical pixel linear AA border ramp.
        if let Some(half_px) = focus_aa_half_px(raster, dpr, focused) {
            let inner = raster.shrink(half_px);
            let outer = raster.expand(half_px);
            let mut mesh = egui::Mesh::with_texture(texture.id);
            let xs = [outer.left(), inner.left(), inner.right(), outer.right()];
            let ys = [outer.top(), inner.top(), inner.bottom(), outer.bottom()];
            let u_at = |x: f32| {
                uv.left() + ((x - raster.left()) / raster.width()).clamp(0.0, 1.0) * uv.width()
            };
            let v_at = |y: f32| {
                uv.top() + ((y - raster.top()) / raster.height()).clamp(0.0, 1.0) * uv.height()
            };
            for (row, &y) in ys.iter().enumerate() {
                for (col, &x) in xs.iter().enumerate() {
                    let interior = (row == 1 || row == 2) && (col == 1 || col == 2);
                    let color = if interior { Color32::WHITE } else { Color32::TRANSPARENT };
                    mesh.vertices.push(egui::epaint::Vertex {
                        pos: pos2(x, y),
                        uv: pos2(u_at(x), v_at(y)),
                        color,
                    });
                }
            }
            for row in 0..3u32 {
                for col in 0..3u32 {
                    let a = row * 4 + col;
                    let b = a + 1;
                    let c = a + 4;
                    let d = c + 1;
                    mesh.add_triangle(a, b, d);
                    mesh.add_triangle(a, d, c);
                }
            }
            p.add(mesh);
            return true;
        }
        p.image(texture.id, raster, uv, Color32::WHITE);
        return true;
    }
    let tint = if focused { Color32::WHITE } else { Color32::from_gray(230) };
    // Standard mip-1 box-filtered minification when downscaling >= 2:1 (e.g.
    // 600x900 `capsule_2x` into a 244x366 physical cell): 3x3 multi-tap mesh
    // eliminates >2x Nyquist aliasing identically in live GPU and CPU renders.
    // The nine taps are independent source-over draws, not one filtered
    // layer. During a resident-cover handoff, applying the fading painter
    // opacity to each tap overweights the incoming cover and varies its
    // coverage where shifted taps enter or leave the clipped card edge.
    // Use one linear-filtered quad until the incoming layer is opaque.
    if !focused && p.opacity() == 1.0 && dpr.is_finite() && dpr > 0.0 {
        let src_w = size.x * uv.width();
        let src_h = size.y * uv.height();
        let dst_w = raster.width() * dpr;
        let dst_h = raster.height() * dpr;
        if (src_w >= 2.0 * dst_w || src_h >= 2.0 * dst_h) && dst_w >= 8.0 && dst_h >= 8.0 {
            // Translate quad geometry by sub-pixel offsets inside a clip to
            // `raster` while keeping every vertex UV strictly inside `uv`
            // (`[0, 1]`). Binomial 3x3 mip-1 kernel (`[1,2,1; 2,4,2; 1,2,1]/16`)
            // ordered largest-weight first paints the unshifted `(0, 0)` center
            // tap at full opacity so the 1px perimeter keeps complete coverage.
            let step_x = 1.25 * raster.width() / src_w;
            let step_y = 1.25 * raster.height() / src_h;
            const TAPS: [(f32, f32, f32); 9] = [
                (0.0, 0.0, 4.0),
                (-1.0, 0.0, 2.0), (1.0, 0.0, 2.0), (0.0, -1.0, 2.0), (0.0, 1.0, 2.0),
                (-1.0, -1.0, 1.0), (1.0, -1.0, 1.0), (-1.0, 1.0, 1.0), (1.0, 1.0, 1.0),
            ];
            let mut mesh = egui::Mesh::with_texture(texture.id);
            let mut cum_w = 0.0_f32;
            for (ox, oy, w) in TAPS {
                cum_w += w;
                let a_u8 = (255.0 * w / cum_w).round().clamp(1.0, 255.0) as u8;
                let rgb = (230.0 * f32::from(a_u8) / 255.0).round().clamp(0.0, f32::from(a_u8)) as u8;
                let color = Color32::from_rgba_premultiplied(rgb, rgb, rgb, a_u8);
                let shifted = raster.translate(vec2(-ox * step_x, -oy * step_y));
                let base = mesh.vertices.len() as u32;
                mesh.vertices.push(egui::epaint::Vertex { pos: shifted.left_top(), uv: uv.left_top(), color });
                mesh.vertices.push(egui::epaint::Vertex { pos: shifted.right_top(), uv: uv.right_top(), color });
                mesh.vertices.push(egui::epaint::Vertex { pos: shifted.right_bottom(), uv: uv.right_bottom(), color });
                mesh.vertices.push(egui::epaint::Vertex { pos: shifted.left_bottom(), uv: uv.left_bottom(), color });
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base, base + 2, base + 3);
            }
            let clipped = p.with_clip_rect(raster.intersect(p.clip_rect()));
            clipped.add(mesh);
            return true;
        }
    }
    p.image(texture.id, raster, uv, tint);
    true
}

/// Outer soft drop shadow (`box-shadow: 0 0 5px 0 rgba(0,0,0,0.6)`) painted
/// strictly outside `rect` on all four sides (including upward over the bottom
/// edge of the capsule art) with a three-band Gaussian-matched falloff
/// (`0.30 * erfc(d / (2.5 * sqrt(2)))`).
fn paint_date_outer_shadow(p: &Painter, rect: Rect, s: f32, focused: bool) {
    let s1 = (1.7 * s).max(1.0);
    let s2 = (3.5 * s).max(2.0);
    let s3 = (5.6 * s).max(3.0);
    let a0 = Color32::from_black_alpha(80);
    let a1 = Color32::from_black_alpha(40);
    let a2 = Color32::from_black_alpha(13);
    let band = |a: Pos2, b: Pos2, c: Pos2, d: Pos2, col0: Color32, col1: Color32| {
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(a, col0);
        mesh.colored_vertex(b, col0);
        mesh.colored_vertex(c, col1);
        mesh.colored_vertex(d, col1);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        p.add(mesh);
    };
    let lb = rect.left_bottom();
    let rb = rect.right_bottom();
    let lt = rect.left_top();
    let rt = rect.right_top();
    // Top outer shadow (`box-shadow: 0 0 5px 0 rgba(0,0,0,0.6)` casts upward on
    // flush resting capsules at full strength and softly behind detached
    // focused strips underneath the card's `z-index: 12` stacking context).
    let (ta0, ta1, ta2) = if focused {
        (Color32::from_black_alpha(36), Color32::from_black_alpha(18), Color32::from_black_alpha(6))
    } else {
        (a0, a1, a2)
    };
    let t1l = pos2(lt.x, lt.y - s1);
    let t1r = pos2(rt.x, rt.y - s1);
    let t2l = pos2(lt.x, lt.y - s2);
    let t2r = pos2(rt.x, rt.y - s2);
    let t3l = pos2(lt.x, lt.y - s3);
    let t3r = pos2(rt.x, rt.y - s3);
    band(lt, rt, t1r, t1l, ta0, ta1);
    band(t1l, t1r, t2r, t2l, ta1, ta2);
    band(t2l, t2r, t3r, t3l, ta2, Color32::TRANSPARENT);
    // Bottom outer shadow.
    let b1l = pos2(lb.x, lb.y + s1);
    let b1r = pos2(rb.x, rb.y + s1);
    let b2l = pos2(lb.x, lb.y + s2);
    let b2r = pos2(rb.x, rb.y + s2);
    let b3l = pos2(lb.x, lb.y + s3);
    let b3r = pos2(rb.x, rb.y + s3);
    band(lb, rb, b1r, b1l, a0, a1);
    band(b1l, b1r, b2r, b2l, a1, a2);
    band(b2l, b2r, b3r, b3l, a2, Color32::TRANSPARENT);
    // Left outer shadow.
    let l1t = pos2(lt.x - s1, lt.y);
    let l1b = pos2(lb.x - s1, lb.y);
    let l2t = pos2(lt.x - s2, lt.y);
    let l2b = pos2(lb.x - s2, lb.y);
    let l3t = pos2(lt.x - s3, lt.y);
    let l3b = pos2(lb.x - s3, lb.y);
    band(lt, lb, l1b, l1t, a0, a1);
    band(l1t, l1b, l2b, l2t, a1, a2);
    band(l2t, l2b, l3b, l3t, a2, Color32::TRANSPARENT);
    // Right outer shadow.
    let r1t = pos2(rt.x + s1, rt.y);
    let r1b = pos2(rb.x + s1, rb.y);
    let r2t = pos2(rt.x + s2, rt.y);
    let r2b = pos2(rb.x + s2, rb.y);
    let r3t = pos2(rt.x + s3, rt.y);
    let r3b = pos2(rb.x + s3, rb.y);
    band(rt, rb, r1b, r1t, a0, a1);
    band(r1t, r1b, r2b, r2t, a1, a2);
    band(r2t, r2b, r3b, r3t, a2, Color32::TRANSPARENT);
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
    let dpr = p.pixels_per_point();
    // Focused date strips scale from a 24.0 CSS resting layer by `1 / 0.95`
    // (`25.26 CSS` vs the 0.5-rounded `25.5 CSS` DOM box); trim only the true
    // 0.24 CSS (~0.34px @ 1.42x) bottom rounding overhang at fractional DPR so
    // the top stays anchored and the bottom edge retains its full raster row.
    let face_rect = if focused && dpr.is_finite() && (dpr - 1.0).abs() > 0.01 && rect.height() > 4.0 / dpr {
        Rect::from_min_max(
            rect.min,
            pos2(rect.right(), rect.bottom() - (0.24 * s).min(0.40 / dpr)),
        )
    } else {
        rect
    };
    paint_date_outer_shadow(p, face_rect, s, focused);
    p.rect_filled(face_rect, rounding, SpPalette::SURFACE_TRANSLUCENT_15);
    if !focused {
        // BasicUI resting `filter: brightness(0.9)` attenuates the date strip
        // surface to match resting portrait luminance without altering the
        // underlying `SURFACE_TRANSLUCENT_15` fill contract.
        p.rect_filled(rect, rounding, Color32::from_black_alpha(20));
    }
    if let Some(label) = label {
        let visible = rect.intersect(p.clip_rect());
        if !visible.is_positive() { return; }
        let clipped = p.with_clip_rect(visible);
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
            crate::test_textures::finish_frame(&ctx, &mut out);
            let fills: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == strip => Some(r.fill),
                _ => None,
            }).collect();
            assert!(fills.contains(&SpPalette::SURFACE_TRANSLUCENT_15));
            assert_eq!(fills.contains(&Color32::from_black_alpha(20)), !focused);
            let shadow_meshes = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Mesh(_))).count();
            assert_eq!(shadow_meshes, 12, "outer shadow must paint 4-sided 3-band exterior fades");
        }
    }

    #[test]
    fn w45_hidden_ready_portrait_keeps_ready_without_submitting_a_mesh() {
        use egui::{Shape, TextureId, load::SizedTexture};
        for dpr in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 320.0));
            let clip = Rect::from_min_max(pos2(0.0, 70.0), pos2(400.0, 250.0));
            let card = Rect::from_min_size(pos2(40.0, -180.0), vec2(160.0, 200.0));
            let texture = SizedTexture::new(TextureId::User(451), vec2(600.0, 900.0));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                for focused in [false, true] {
                    assert!(paint_portrait(&p, card, texture, dpr, focused));
                    assert!(visible_portrait_raster(&p, card, dpr, focused).is_none());
                }
                assert!(paint_portrait(&p, card.translate(vec2(0.0, 60.0)), texture, dpr, false));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let art: Vec<_> = out.shapes.iter().filter(|shape| matches!(&shape.shape,
                Shape::Mesh(m) if m.texture_id == texture.id)).collect();
            assert_eq!(art.len(), 1, "only the partially revealed real portrait contributes");
            assert!(clip.contains_rect(art[0].clip_rect));
        }
    }

    #[test]
    fn resting_portrait_uses_mip1_supersampling_only_at_2x_minification() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 400.0));
        let card = Rect::from_min_size(pos2(20.0, 20.0), vec2(172.0, 258.0));
        let id = egui::TextureId::User(11);
        for (src, expected_verts) in [(vec2(300.0, 450.0), 4), (vec2(600.0, 900.0), 36)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert!(paint_resting_portrait(ui.painter(), card, egui::load::SizedTexture::new(id, src), 1.42));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let mesh = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Mesh(m) if m.texture_id == id => Some(m),
                _ => None,
            }).expect("portrait mesh");
            assert_eq!(mesh.vertices.len(), expected_verts);
        }
    }

    #[test]
    fn w52_measured_portrait_handoff_applies_fade_once_at_scrolled_edges() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 400.0));
        let clip = Rect::from_min_max(pos2(44.0, 80.0), pos2(198.0, 271.0));
        let card = Rect::from_min_size(pos2(20.3, 38.6), vec2(172.0, 258.0));
        let id = egui::TextureId::User(452);
        let texture = egui::load::SizedTexture::new(id, vec2(600.0, 900.0));

        for dpr in [1.0, 1.25, 1.42, 1.5] {
            for opacity in [0.0, 0.25, 0.5, 0.75, 1.0] {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        let mut ink = ui.painter().with_clip_rect(clip);
                        ink.multiply_opacity(opacity);
                        assert!(paint_resting_portrait(&ink, card, texture, dpr));
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);
                let mut layers = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Mesh(mesh) if mesh.texture_id == id => Some((shape, mesh)),
                    _ => None,
                });
                if opacity == 0.0 {
                    assert!(layers.next().is_none(), "invisible ready art must not paint");
                    continue;
                }
                let (shape, mesh) = layers.next().expect("visible ready portrait");
                assert!(layers.next().is_none());
                assert!(clip.contains_rect(shape.clip_rect));
                if opacity == 1.0 {
                    assert_eq!(mesh.vertices.len(), 36, "keep stable opaque mip filtering");
                } else {
                    assert_eq!(mesh.vertices.len(), 4, "the incoming cover must blend only once");
                    let raster = snap_resting_raster(card, dpr);
                    let alpha = (255.0_f32 * opacity).round() as u8;
                    assert!(mesh.vertices.iter().all(|v|
                        raster.contains(v.pos) && v.color.a().abs_diff(alpha) <= 1
                    ));
                }
            }
        }
    }

    #[test]
    fn w52_unavailable_or_evicted_managed_portrait_never_submits_black_mesh() {
        use egui::{Shape, TextureId, load::SizedTexture};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 400.0));
        let card = Rect::from_min_size(pos2(20.0, 20.0), vec2(172.0, 258.0));
        let live = ctx.load_texture(
            "m27a-live-portrait",
            egui::ColorImage::filled([12, 18], Color32::from_rgb(80, 120, 160)),
            egui::TextureOptions::LINEAR,
        );
        let live_id = live.id();
        let stale = match live_id {
            TextureId::Managed(id) => TextureId::Managed(id.wrapping_add(9999)),
            TextureId::User(id) => TextureId::Managed(id.wrapping_add(9999)),
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            assert!(!paint_portrait(p, card, SizedTexture::new(stale, vec2(300.0, 450.0)), 1.42, false));
            assert!(!paint_portrait(p, card, SizedTexture::new(stale, vec2(300.0, 450.0)), 1.42, true));
            assert!(!paint_portrait(p, card, SizedTexture::new(live_id, vec2(300.0, 450.0)), 1.42, false));
            assert!(!paint_portrait(p, card, SizedTexture::new(TextureId::User(99), vec2(0.0, 450.0)), 1.0, false));
            assert!(!paint_portrait(p, card, SizedTexture::new(TextureId::User(99), vec2(f32::NAN, 450.0)), 1.0, true));
            assert!(paint_portrait(p, card, SizedTexture::new(live_id, vec2(12.0, 18.0)), 1.42, true));
        });
        let (uploaded_live, first_free_empty) = (
            out.textures_delta.set.iter().any(|(id, _)| *id == live_id),
            out.textures_delta.free.is_empty(),
        );
        textures.finish(&mut out);
        assert!(uploaded_live, "first frame uploads the managed portrait texture");
        assert!(first_free_empty);
        let meshes: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Mesh(m) => Some(m.texture_id),
            _ => None,
        }).collect();
        assert_eq!(meshes, vec![live_id]);
        drop(live);
        let mut evict = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {});
        let (evict_set_empty, evicted_live) = (
            evict.textures_delta.set.is_empty(),
            evict.textures_delta.free.contains(&live_id),
        );
        textures.finish(&mut evict);
        assert!(evict_set_empty);
        assert!(evicted_live, "dropping the handle queues its free delta on the next frame");
        let mut after_evict = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(!paint_portrait(ui.painter(), card, SizedTexture::new(stale, vec2(12.0, 18.0)), 1.0, false));
            assert!(!paint_portrait(ui.painter(), card, SizedTexture::new(live_id, vec2(12.0, 18.0)), 1.0, false));
            assert!(!paint_portrait(ui.painter(), card, SizedTexture::new(live_id, vec2(12.0, 18.0)), 1.42, true));
        });
        let after_evict_empty = after_evict.textures_delta.is_empty();
        textures.finish(&mut after_evict);
        assert!(after_evict_empty, "post-eviction frame carries no leftover texture deltas");
        assert!(!after_evict.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(_))));
    }

    #[test]
    fn m55q_adjacent_dense_cards_keep_status_ink_and_exact_art_handoff() {
        use super::super::library_backplate_paint::{
            DownloadRingBadge, RecentBadgeState, RecentCardDecor, LibraryDeckMark,
            paint_library_card_decorations_with_download, try_paint_recent_card_art,
        };
        use egui::{Shape, TextureId, ViewportId};
        // Actual shared live gallery painters: two columns versus dense six,
        // with independent layout/font scales and native pixel ratios. The
        // live renderer has a download ring, not a bottom installation bar.
        for (columns, width) in [(2, 172.0_f32), (6, 96.0), (6, 64.0)] {
            for unit in [1.0_f32, 1.25, 1.5] {
                for dpr in [1.0_f32, 1.42, 2.0] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let gap = 16.0;
                    let screen = Rect::from_min_size(Pos2::ZERO,
                        vec2(80.0 + columns as f32 * (width + gap), width * 1.5 + 140.0));
                    let a = Rect::from_min_size(pos2(40.25, 40.75), vec2(width, width * 1.5));
                    let b = a.translate(vec2(width + gap, 0.0));
                    // First card held at the partially exposed body edge.
                    let clip = Rect::from_min_max(pos2(a.left() + width * 0.095, 20.0), screen.right_bottom());
                    let tex = |name, ink| ctx.load_texture(name,
                        egui::ColorImage::filled([160, 240], ink), egui::TextureOptions::LINEAR);
                    let old = tex("m55q-old", Color32::from_rgb(164, 49, 35));
                    let neighbor = tex("m55q-neighbor", Color32::from_rgb(28, 147, 57));
                    let fresh = tex("m55q-fresh", Color32::from_rgb(43, 106, 186));
                    let missing = TextureId::Managed(55_550_001);
                    for (id, opacity, expected_layers, progress, paused) in [
                        (old.id(), 1.0, 2, Some(0.62), false),
                        (missing, 1.0, 0, None, true),
                        (fresh.id(), 0.5, 1, Some(0.21), false),
                        (fresh.id(), 1.0, 2, Some(1.0), false),
                    ] {
                        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        input.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                        let mut shown = Rect::NOTHING;
                        let mut out = ctx.run_ui(input, |ui| {
                            let p = ui.painter().with_clip_rect(clip);
                            shown = focused_compositor_rect(a, p.pixels_per_point());
                            let mut incoming = p.clone();
                            incoming.multiply_opacity(opacity);
                            assert_eq!(try_paint_recent_card_art(&incoming, a, id, [160, 240], true),
                                id != missing);
                            // Intervening same-pass ordinary neighbor must not
                            // steal the focused backdrop, nor donate its art.
                            assert!(try_paint_recent_card_art(&p, b, neighbor.id(), [160, 240], false));
                            paint_library_card_decorations_with_download(&p, b, unit, RecentCardDecor {
                                focused: false, rim: None, date: None, reserve_date_strip: false,
                                badges: RecentBadgeState { controller_full: false,
                                    steam_os_compatible: false, group_count: Some(2) },
                            }, None, false, None, true);
                            paint_library_card_decorations_with_download(&p, shown, unit, RecentCardDecor {
                                focused: true, rim: None, date: Some("Long synthetic date"),
                                reserve_date_strip: true,
                                badges: RecentBadgeState { controller_full: true,
                                    steam_os_compatible: true, group_count: Some(12) },
                            }, Some(LibraryDeckMark::Unsupported), true,
                                Some(DownloadRingBadge { progress, paused }), true);
                        });
                        textures.with_frame(&mut out, |cache, output| {
                            let visible = shown.intersect(clip);
                            assert!(!shown.intersects(b), "layout separates adjacent cards");
                            assert!(visible.width() >= shown.width() * 0.75);
                            let mut art_layers = 0;
                            let mut neighbor_layers = 0;
                            let mut ring = None;
                            let mut count = None;
                            let mut compat = Vec::new();
                            let mut controller = Vec::new();
                            let mut progress_paths = 0;
                            let mut date_faces = Vec::new();
                            let mut ribbon = false;
                            for shape in &output.shapes {
                                match &shape.shape {
                                    Shape::Mesh(m) if [old.id(), fresh.id(), missing, neighbor.id()].contains(&m.texture_id) => {
                                        if m.texture_id == neighbor.id() {
                                            assert!(m.calc_bounds().intersect(a).area() <= 0.0);
                                            neighbor_layers += 1;
                                        } else {
                                            assert_eq!(m.texture_id, id, "stale/neighbor texture borrowed");
                                            assert_ne!(id, missing);
                                            assert!(cache.image(id).is_some());
                                            assert!(clip.contains_rect(shape.clip_rect));
                                            art_layers += 1;
                                        }
                                    }
                                    Shape::Mesh(m) if shape.clip_rect == visible && !m.vertices.is_empty() => {
                                        if m.vertices.iter().all(|v| v.color.b() > v.color.r().saturating_add(20)) {
                                            compat.push(m.calc_bounds());
                                        } else if m.vertices.iter().all(|v| {
                                            let c = v.color; c.a() > 0 && c.r().abs_diff(c.g()) <= 3
                                                && c.g().abs_diff(c.b()) <= 3 && c.r() > c.a()/2
                                        }) {
                                            controller.push(m.calc_bounds());
                                        }
                                    }
                                    Shape::Text(t) if t.galley.text() == "12" => {
                                        assert_eq!(shape.clip_rect, visible);
                                        assert!(visible.contains_rect(t.visual_bounding_rect()));
                                        count = Some(t.visual_bounding_rect());
                                    }
                                    Shape::Circle(c) if shape.clip_rect == visible
                                        && c.fill == Color32::from_black_alpha(179) => {
                                        ring = Some(c.visual_bounding_rect());
                                    }
                                    Shape::Circle(c) if shape.clip_rect == visible
                                        && [Color32::from_rgb(25,159,255), Color32::from_rgb(174,182,194)].contains(&c.stroke.color) => { progress_paths += 1; }
                                    Shape::Path(path) if shape.clip_rect == visible
                                        && [Color32::from_rgb(25,159,255), Color32::from_rgb(174,182,194)].iter().any(|ink| path.stroke.color == egui::epaint::ColorMode::Solid(*ink)) => {
                                        progress_paths += 1;
                                    }
                                    Shape::Path(path) if path.fill == Color32::from_rgb(125,167,74) => {
                                        assert!(visible.contains_rect(shape.clip_rect));
                                        ribbon = true;
                                    }
                                    Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_15 => { date_faces.push(r.rect); }
                                    _ => {}
                                }
                            }
                            assert_eq!(art_layers, expected_layers, "opaque same-card blur only; fading once");
                            assert_eq!(neighbor_layers, 1);
                            assert!(ribbon);
                            let ring = ring.expect("download ring persisted");
                            let count = count.expect("multi-copy count persisted");
                            assert!(visible.expand(0.01).contains_rect(ring));
                            assert!(!compat.is_empty() && !controller.is_empty(), "both controller and SteamOS proof painted");
                            for badge in compat.iter().chain(controller.iter()) {
                                assert!(visible.contains_rect(*badge));
                                assert!(!badge.intersects(ring) && !badge.intersects(count));
                            }
                            for c in &compat {
                                assert!(controller.iter().all(|g| g.right() < c.left()));
                            }
                            assert_eq!(progress_paths, usize::from(progress.is_some()));
                            assert_eq!(date_faces.len(), 1);
                            let date = date_faces[0];
                            assert!(date.top() > shown.bottom(), "date strip is not an installation bar");
                            assert!(date.top() > ring.bottom() && date.top() > count.bottom());
                            assert!(compat.iter().chain(controller.iter()).all(|r| date.top() > r.bottom()));
                        });
                    }
                }
            }
        }
    }
}
