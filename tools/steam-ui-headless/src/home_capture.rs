//! Same-state Home offline material. Reference pixels are never inputs.
use egui::{Color32, Mesh, Painter, Pos2, Rect, TextureId, pos2, vec2};
use std::sync::Arc;

// TC-5 M06 / TC-6 L02: two independently applied BigArt art opacity
// ramps are anchored to the stage viewport, not the overscanned image.
// These are artwork alpha stops, not masks used in the pixel comparison.
const STOPS: [(f32, f32); 4] = [(0.0, 0.85), (0.25, 1.0), (0.80, 1.0), (1.0, 0.0)];

pub(crate) fn big_art_mesh(
    id: TextureId, [w, h]: [usize; 2], art: Rect, stage: Rect,
) -> Option<Mesh> {
    if w <= h || h == 0 || !art.is_finite() || !art.is_positive()
        || !stage.is_finite() || !stage.is_positive() {
        return None;
    }
    let vis = art.intersect(stage);
    if !vis.is_positive() { return None; }
    let a = w as f32 / h as f32;
    let b = art.width() / art.height();
    let extent = vec2((b / a).min(1.0), (a / b).min(1.0));
    let origin = (vec2(1.0, 1.0) - extent) * 0.5;
    let uv = |p: Pos2| {
        let t = (p - art.min) / art.size();
        let point = origin + t * extent;
        pos2(point.x.clamp(0.0, 1.0), point.y.clamp(0.0, 1.0))
    };
    let mut mesh = Mesh::with_texture(id);
    for pair in STOPS.windows(2) {
        let [(a, av), (b, bv)] = [pair[0], pair[1]];
        let steps = if av == bv { 1 } else { 16 };
        for step in 0..steps {
            let phase = |i| i as f32 / steps as f32;
            let edge = |i| stage.top() + (a + (b - a) * phase(i)) * stage.height();
            let y0 = edge(step).max(vis.top());
            let y1 = edge(step + 1).min(vis.bottom());
            if y0 >= y1 { continue; }
            let band = Rect::from_min_max(pos2(vis.left(), y0), pos2(vis.right(), y1));
            let start = mesh.vertices.len();
            mesh.add_rect_with_uv(band, Rect::from_min_max(uv(band.min), uv(band.max)), Color32::WHITE);
            for vertex in &mut mesh.vertices[start..] {
                let f = ((vertex.pos.y - stage.top()) / stage.height() - a) / (b - a);
                let alpha = av + (bv - av) * f.clamp(0.0, 1.0);
                vertex.color = Color32::from_white_alpha((alpha * alpha * 255.0).round() as u8);
            }
        }
    }
    (!mesh.vertices.is_empty()).then_some(mesh)
}

// The exact dsh44 measured Home carousel's compositor starts one
// physical row earlier than the rounded CSS DOM boxes. Raw-frame QA
// observed the same phase on all seven same-source faces (including TUNIC,
// HushWood and the focused Header), not a per-image correction. Retain X,
// aspect and coverage; alter only the measured fixture's common row origin.
pub(crate) fn snap_measured_card_origin(rect: Rect, dpr: f32) -> Rect {
    if rect.is_finite() && rect.is_positive() && dpr.is_finite() && dpr > 0.0 {
        rect.translate(vec2(0.0, -1.0 / dpr))
    } else {
        rect
    }
}

// M03 static steady-focus glyph wash is not a drawn replacement image.
// CSS: 10×30 element with saturate(3) brightness(200%) blur(3px),
// then its transformed geometry; pad 4 sigma for transparent convolution.
pub(crate) const GLOW_PAD: usize = 12;
pub(crate) fn header_glow(src: &crate::atlas::TexturePixels) -> Option<crate::atlas::TexturePixels> {
    if src.size != [460, 215] || src.pixels.len() != 460*215 {
        return None;
    }
    const X: usize = GLOW_PAD*2+10;
    const Y: usize = GLOW_PAD*2+30;
    let mut layers = vec![[0.0_f64;4]; X*Y];
    for y in 0..30 {
        for x in 0..10 {
            let pix = src.sample(pos2((x as f32+0.5)/10.0, (y as f32+0.5)/30.0));
            let l = 0.213*pix[0]+0.715*pix[1]+0.072*pix[2];
            let dst = &mut layers[(y+GLOW_PAD)*X+x+GLOW_PAD];
            for c in 0..3 {
                // Saturation and brightness in sRGB, retaining coverage.
                dst[c] = ((l+3.0*(pix[c]-l)).clamp(0.0,255.0)*2.0)
                    .clamp(0.0,pix[3]);
            }
            dst[3]=pix[3];
        }
    }
    let mut k: Vec<f64> = (-9_i32..=9).map(|i|(-(i*i) as f64/18.0).exp()).collect();
    let sum: f64=k.iter().sum();
    k.iter_mut().for_each(|v|*v/=sum);
    let pass = |input: &[[f64;4]], horizontal: bool| {
        let mut dst=vec![[0.0;4];X*Y];
        for y in 0..Y {
            for x in 0..X {
                for (i,w) in (-9_i32..=9).zip(&k) {
                    let nx=x as i32+if horizontal {i} else {0};
                    let ny=y as i32+if horizontal {0} else {i};
                    if (0..X as i32).contains(&nx) && (0..Y as i32).contains(&ny) {
                        let z=input[ny as usize*X+nx as usize];
                        for c in 0..4 {dst[y*X+x][c]+=w*z[c];}
                    }
                }
            }
        }
        dst
    };
    let result = pass(&pass(&layers,true),false);
    let pixels=result.into_iter().map(|z|{
        let [r,g,b,a]=z.map(|v|v.round().clamp(0.0,255.0) as u8);
        Color32::from_rgba_premultiplied(r.min(a),g.min(a),b.min(a),a)
    }).collect();
    Some(crate::atlas::TexturePixels {size:[X,Y],pixels})
}

/// Private inert marker, never invokes third-party paint code.
pub(crate) struct FooterBackdrop;

pub(crate) fn mark_footer_backdrop(p: &Painter, rect: Rect) {
    p.add(egui::PaintCallback { rect, callback: Arc::new(FooterBackdrop) });
}

/// CSS blur(100px), separable Gaussian with 8px block averaging and linear
/// sampling. Sample only this same frame before the bar tint/foreground ink.
pub(crate) fn blur_footer(rgba: &mut [u8], width: usize, height: usize, rect: Rect, dpr: f32) {
    if !rect.is_finite() || !rect.is_positive() || !dpr.is_finite() || dpr <= 0.0
        || rgba.len() != width.saturating_mul(height).saturating_mul(4)
        || width == 0 || height == 0 {
        return;
    }
    let edge = |v: f32, limit: usize| (v - 0.5).ceil().clamp(0.0, limit as f32) as usize;
    let (x0, x1) = (edge(rect.left(), width), edge(rect.right(), width));
    let (y0, y1) = (edge(rect.top(), height), edge(rect.bottom(), height));
    if x0 == x1 || y0 == y1 { return; }
    const B: usize = 8;
    let (nw, nh) = (width.div_ceil(B), height.div_ceil(B));
    let sigma = (100.0 * dpr / B as f32).clamp(0.5, 32.0);
    let rad = (3.0 * sigma).ceil() as isize;
    let mut kernel: Vec<f32> = (-rad..=rad).map(|q| {
        let u = q as f32 / sigma;
        (-0.5 * u * u).exp()
    }).collect();
    let total = kernel.iter().sum::<f32>();
    kernel.iter_mut().for_each(|w| *w /= total);
    let mut grid = vec![[0.0; 3]; nw * nh];
    for gy in 0..nh {
        for gx in 0..nw {
            let (x, y) = (gx * B, gy * B);
            let (ex, ey) = ((x+B).min(width), (y+B).min(height));
            let mut rgb = [0.0; 3];
            for py in y..ey {
                for px in x..ex {
                    let i = (py * width + px) * 4;
                    for c in 0..3 { rgb[c] += rgba[i+c] as f32; }
                }
            }
            grid[gy*nw+gx] = rgb.map(|v| v / ((ex-x)*(ey-y)) as f32);
        }
    }
    let clamp = |i: usize, delta: isize, len: usize| (i as isize + delta).clamp(0, len as isize - 1) as usize;
    let mut horizontal = vec![[0.0; 3]; nw*nh];
    for y in 0..nh {
        for x in 0..nw {
            let dst = &mut horizontal[y*nw+x];
            for (k, w) in (-rad..=rad).zip(&kernel) {
                let px = grid[y*nw+clamp(x,k,nw)];
                for c in 0..3 { dst[c] += w * px[c]; }
            }
        }
    }
    let sample = |p: usize, limit: usize| {
        let f = ((p as f32 + 0.5) / B as f32 - 0.5).clamp(0.0, (limit - 1) as f32);
        (f as usize, (f as usize + 1).min(limit - 1), f.fract())
    };
    let (gy0, _, _) = sample(y0, nh);
    let (_, gy1, _) = sample(y1-1, nh);
    let mut backdrop = vec![[0.0; 3]; (gy1-gy0+1)*nw];
    for y in gy0..=gy1 {
        for x in 0..nw {
            let dst = &mut backdrop[(y-gy0)*nw+x];
            for (k,w) in (-rad..=rad).zip(&kernel) {
                let px = horizontal[clamp(y,k,nh)*nw+x];
                for c in 0..3 { dst[c] += w * px[c]; }
            }
        }
    }
    let lerp = |a: f32, b: f32, f: f32| a + (b-a)*f;
    for py in y0..y1 {
        let (a,b,fy) = sample(py,nh);
        for px in x0..x1 {
            let (l,r,fx) = sample(px,nw);
            let i = (py*width+px)*4;
            let [tl,tr,bl,br] = [backdrop[(a-gy0)*nw+l], backdrop[(a-gy0)*nw+r],
                backdrop[(b-gy0)*nw+l], backdrop[(b-gy0)*nw+r]];
            for c in 0..3 {
                let value: f32 = lerp(lerp(tl[c],tr[c],fx),lerp(bl[c],br[c],fx),fy);
                rgba[i+c] = value.round().clamp(0.0,255.0) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_big_art_retains_cover_uv_and_both_stage_alpha_ramps() {
        let stage = Rect::from_min_max(pos2(0.0, 0.0), pos2(120.0, 100.0));
        let art = Rect::from_min_max(pos2(-10.0,-12.0),pos2(130.0,106.0));
        let mesh = big_art_mesh(TextureId::User(1), [1920,620], art, stage).unwrap();
        let row = |y: f32, alpha: u8| assert!(mesh.vertices.iter().any(|v| {
            (v.pos.y - y).abs() < 0.001 && v.color.a() == alpha
        }));
        row(0.0,184);
        row(25.0,255);
        row(80.0,255);
        row(90.0,64);
        row(100.0,0);
        assert!(mesh.vertices.iter().all(|v| stage.contains(v.pos)
            && (0.0..=1.0).contains(&v.uv.x) && (0.0..=1.0).contains(&v.uv.y)));
        assert!(big_art_mesh(TextureId::User(1),[300,450],art,stage).is_none());
    }

    #[test]
    fn captured_carousel_raster_phase_translates_all_cards_without_resize() {
        for dpr in [1.0, 1.42, 2.0] {
            let a = Rect::from_min_size(pos2(26.5,406.0),vec2(480.5,224.5));
            let b = Rect::from_min_size(pos2(511.5,408.5),vec2(146.0,219.5));
            for r in [a,b] {
                let shifted = snap_measured_card_origin(r,dpr);
                assert!(((r.top()-shifted.top())*dpr - 1.0).abs() < 0.0001);
                assert_eq!(shifted.left(),r.left());
                assert_eq!(shifted.width(),r.width());
                assert!((shifted.height()-r.height()).abs() < 0.0001);
            }
        }
    }
    #[test]
    fn home_header_glow_has_source_bound_color_and_transparent_padding() {
        let source=crate::atlas::TexturePixels{
            size:[460,215],pixels:vec![Color32::from_rgb(0,90,120);460*215],
        };
        let out=header_glow(&source).unwrap();
        assert_eq!(out.size,[34,54]);
        assert_eq!(out.pixels[0],Color32::TRANSPARENT);
        let center=out.pixels[27*34+17];
        assert!(center.a()>200 && center.b()>center.r() && center.g()>center.r());
        let wrong=crate::atlas::TexturePixels{size:[1,1],pixels:vec![Color32::WHITE]};
        assert!(header_glow(&wrong).is_none());
    }
    #[test]
    fn home_footer_blurs_actual_scene_only_within_footer_clip() {
        let width = 64;
        let height = 64;
        let mut rgba = [4, 18, 28, 255].repeat(width * height);
        for y in 0..52 {
            for x in 0..(width/2) {
                rgba[(y*width+x)*4..][..4].copy_from_slice(&[156, 77, 33, 255]);
            }
        }
        let before = rgba.clone();
        let clip = Rect::from_min_max(pos2(8.0, 52.0), pos2(56.0, 64.0));
        blur_footer(&mut rgba, width, height, clip, 0.30);
        assert!(rgba[(58*width+15)*4] > rgba[(58*width+47)*4]);
        assert!(rgba[(58*width+47)*4] > 4);
        for (i,(old,new)) in before.chunks_exact(4).zip(rgba.chunks_exact(4)).enumerate() {
            let y = i/width;
            let x = i%width;
            if y < 52 || !(8..56).contains(&x) { assert_eq!(old,new); }
            assert_eq!(new[3],255);
        }
    }
}
