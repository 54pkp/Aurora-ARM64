// Software compositor backdrop marker and separable Gaussian blur for the Home
// footer band. Compiled by `tools/steam-ui-headless` and `home_scene_paint` tests;
// native `aurora` renders the identical kernel through Glow (`chrome_backdrop.rs`).

pub(crate) struct HomeFooterBackdrop;

pub(crate) fn enqueue_software_footer(p: &Painter, bar: Rect) {
    // Callback shapes do not inherit an egui painter's partial opacity.
    // Match the native backdrop's guard: a fading footer must not blur at full strength.
    if !p.is_visible()
        || p.opacity() < 0.999
        || !bar.is_finite()
        || !bar.is_positive()
        || !bar.intersect(p.clip_rect()).is_positive()
    {
        return;
    }
    p.with_clip_rect(bar).add(egui::PaintCallback {
        rect: bar,
        callback: std::sync::Arc::new(HomeFooterBackdrop),
    });
}

/// CSS blur(100px), separable Gaussian with 8px block averaging and linear
/// sampling. Requires a caller-owned, composited same-frame surface.
pub(crate) fn blur_footer(rgba: &mut [u8], width: usize, height: usize, rect: Rect, dpr: f32) {
    if !rect.is_finite()
        || !rect.is_positive()
        || !dpr.is_finite()
        || dpr <= 0.0
        || rgba.len() != width.saturating_mul(height).saturating_mul(4)
        || width == 0
        || height == 0
    {
        return;
    }
    let edge = |v: f32, limit: usize| (v - 0.5).ceil().clamp(0.0, limit as f32) as usize;
    let (x0, x1) = (edge(rect.left(), width), edge(rect.right(), width));
    let (y0, y1) = (edge(rect.top(), height), edge(rect.bottom(), height));
    if x0 == x1 || y0 == y1 {
        return;
    }
    const B: usize = FOOTER_BLOCK;
    let (nw, nh) = (width.div_ceil(B), height.div_ceil(B));
    let Some((rad, kernel)) = footer_blur_kernel(dpr) else {
        return;
    };
    let mx = footer_source_blocks(x0..x1, nw, 0);
    let my = footer_source_blocks(y0..y1, nh, 0);
    let sx = footer_source_blocks(x0..x1, nw, rad as usize);
    let sy = footer_source_blocks(y0..y1, nh, rad as usize);
    let raw = |x, y| (y - sy.start) * sx.len() + x - sx.start;
    let intermediate = |x, y| (y - sy.start) * mx.len() + x - mx.start;
    let output = |x, y| (y - my.start) * mx.len() + x - mx.start;

    let mut grid = vec![[0.0; 3]; sx.len() * sy.len()];
    for gy in sy.clone() {
        for gx in sx.clone() {
            let (x, y) = (gx * B, gy * B);
            let (ex, ey) = ((x + B).min(width), (y + B).min(height));
            let mut rgb = [0.0; 3];
            for py in y..ey {
                for px in x..ex {
                    let i = (py * width + px) * 4;
                    for c in 0..3 {
                        rgb[c] += rgba[i + c] as f32;
                    }
                }
            }
            grid[raw(gx, gy)] = rgb.map(|v| v / ((ex - x) * (ey - y)) as f32);
        }
    }
    let clamp = |i: usize, delta: isize, len: usize| {
        (i as isize + delta).clamp(0, len as isize - 1) as usize
    };
    let mut horizontal = vec![[0.0; 3]; mx.len() * sy.len()];
    for y in sy.clone() {
        for x in mx.clone() {
            let dst = &mut horizontal[intermediate(x, y)];
            for (k, w) in (-rad..=rad).zip(&kernel) {
                let px = grid[raw(clamp(x, k, nw), y)];
                for c in 0..3 {
                    dst[c] += w * px[c];
                }
            }
        }
    }
    let mut backdrop = vec![[0.0; 3]; mx.len() * my.len()];
    for y in my.clone() {
        for x in mx.clone() {
            let dst = &mut backdrop[output(x, y)];
            for (k, w) in (-rad..=rad).zip(&kernel) {
                let px = horizontal[intermediate(x, clamp(y, k, nh))];
                for c in 0..3 {
                    dst[c] += w * px[c];
                }
            }
        }
    }
    let lerp = |a: f32, b: f32, f: f32| a + (b - a) * f;
    for py in y0..y1 {
        let (a, b, fy) = footer_sample(py, nh);
        for px in x0..x1 {
            let (l, r, fx) = footer_sample(px, nw);
            let i = (py * width + px) * 4;
            let [tl, tr, bl, br] = [
                backdrop[output(l, a)],
                backdrop[output(r, a)],
                backdrop[output(l, b)],
                backdrop[output(r, b)],
            ];
            for c in 0..3 {
                let value: f32 = lerp(lerp(tl[c], tr[c], fx), lerp(bl[c], br[c], fx), fy);
                rgba[i + c] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[cfg(test)]
mod footer_software_tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use egui::{RawInput, Shape, pos2};

    #[test]
    fn m49l_software_marker_respects_painter_opacity_and_visible_band() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(41.0, 32.0));
        let clip = Rect::from_min_max(pos2(2.0, 1.0), pos2(39.0, 29.0));
        let bar = Rect::from_min_max(pos2(-5.0, 20.75), pos2(46.0, 35.0));
        for (opacity, bounds, enabled) in [
            (0.75, bar, false),
            (0.0, bar, false),
            (1.0, bar.translate(egui::vec2(0.0, 9.0)), false),
            (1.0, Rect::from_min_max(pos2(-5.0, 20.75), pos2(f32::INFINITY, 29.0)), false),
            (1.0, Rect::from_min_max(pos2(4.0, 20.75), pos2(4.0, 29.0)), false),
            (0.9995, bar, true),
            (1.0, bar, true),
        ] {
            let mut frame = ctx.run_ui(RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            }, |ui| {
                let mut painter = ui.painter().with_clip_rect(clip);
                painter.set_opacity(opacity);
                enqueue_software_footer(&painter, bounds);
            });
            textures.finish(&mut frame);
            let markers: Vec<_> = frame.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Callback(cb) if cb.callback.is::<HomeFooterBackdrop>() => Some((s.clip_rect, cb.rect)),
                _ => None,
            }).collect();
            if enabled {
                assert_eq!(markers, vec![(clip.intersect(bar), bar)], "opacity {opacity}");
            } else {
                assert!(markers.is_empty(), "unexpected software backfill at opacity {opacity}, bounds {bounds:?}");
            }
        }
    }

    #[test]
    fn m49l_software_blur_limits_odd_tiny_surface_and_preserves_alpha() {
        for (w, h) in [(1, 1), (1, 13), (17, 1), (17, 13)] {
            let source: Vec<_> = (0..w * h).flat_map(|i| {
                [(i * 197 % 253) as u8, (i * 51 % 251) as u8, (i * 17 % 211) as u8, (i * 47 % 256) as u8]
            }).collect();
            let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(w as f32, h as f32));
            // Keep the last pixel row/column (even if it is the only one) and cross the outer edges.
            let band = Rect::from_min_max(pos2(w as f32 - 1.25, h as f32 - 1.25), pos2(w as f32 + 1.0, h as f32 + 3.0));
            for dpr in [f32::MIN_POSITIVE, 0.125, 1.42, f32::MAX] {
                let mut full = source.clone();
                let mut local = source.clone();
                blur_footer(&mut full, w, h, whole, dpr);
                blur_footer(&mut local, w, h, band, dpr);
                let tail = (w * h - 1) * 4;
                assert_eq!(&local[..tail], &source[..tail], "{w}x{h} dpr={dpr}");
                assert_eq!(&local[tail..], &full[tail..]);
                assert_eq!(local[tail + 3], source[tail + 3]);
                if w * h > 1 {
                    assert_ne!(&local[tail..tail + 3], &source[tail..tail + 3]);
                }
            }
            for dpr in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
                let mut local = source.clone();
                blur_footer(&mut local, w, h, band, dpr);
                assert_eq!(local, source);
            }
        }
    }
    #[test]
    fn m56n_software_footer_fractional_band_keeps_adjacent_card_pixels() {
        for (w, h) in [(91_usize, 53_usize), (123, 77)] {
            let input: Vec<u8> = (0..w*h).flat_map(|i| {
                [(i * 197 % 253) as u8, (i * 51 % 251) as u8,
                 (i * 17 % 211) as u8, (i * 47 % 256) as u8]
            }).collect();
            let full_rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(w as f32, h as f32));
            let band = Rect::from_min_max(pos2(2.75, h as f32 - 9.25),
                pos2(w as f32 + 1.0, h as f32 + 2.0));
            for dpr in [0.75, 1.25, 2.0] {
                let mut reference = input.clone();
                let mut local = input.clone();
                blur_footer(&mut reference, w, h, full_rect, dpr);
                blur_footer(&mut local, w, h, band, dpr);
                let mut changed = false;
                for y in 0..h {
                    for x in 0..w {
                        let i = 4 * (y * w + x);
                        let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
                        let expected = if band.contains(p) { &reference } else { &input };
                        assert_eq!(&local[i..i+4], &expected[i..i+4],
                            "band boundary {x},{y}, DPR {dpr}");
                        assert_eq!(local[i+3], input[i+3], "alpha");
                        changed |= local[i..i+3] != input[i..i+3];
                    }
                }
                assert!(changed, "blur must not become a no-op");
            }
        }
    }

}
