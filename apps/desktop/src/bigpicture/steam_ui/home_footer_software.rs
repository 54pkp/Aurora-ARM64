// Software compositor backdrop marker and separable Gaussian blur for the Home
// footer band. Compiled by `tools/steam-ui-headless` and `home_scene_paint` tests;
// native `aurora` renders the identical kernel through Glow (`chrome_backdrop.rs`).

pub(crate) struct HomeFooterBackdrop;

pub(crate) fn enqueue_software_footer(p: &Painter, bar: Rect) {
    p.add(egui::PaintCallback {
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
