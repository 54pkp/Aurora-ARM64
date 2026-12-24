//! D01 launcher Power backdrop: one same-frame blur, then one black veil.
//! The renderer supplies a callback for its actual composited pixels. No saved
//! image, previous frame or reference PNG is ever an input to this effect.
use egui::{Color32, Painter, Rect};
use std::{any::Any, sync::Arc};

const D01_DIM: f32 = 0.85;
const D01_BLUR_CSS_PX: f32 = 3.0;
const MAX_RADIUS: usize = 48;
#[allow(dead_code, reason = "GPU transport uses the paired taps; CPU raster uses full taps")]
pub(crate) const MAX_PAIRS: usize = MAX_RADIUS / 2 + 1;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BackdropBlur {
    pub sigma_points: f32,
}

pub(crate) fn paint_power_backdrop(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    let rect = rect.intersect(painter.clip_rect());
    if !rect.is_finite() || !rect.is_positive() {
        return;
    }
    // Preserve the previous D01 dim fallback even if animation timing is unavailable.
    let extent = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
    if extent == 0.0 {
        return;
    }
    let p = painter.with_clip_rect(rect);
    let sigma_points = D01_BLUR_CSS_PX * points_per_css_px * extent;
    if sigma_points.is_finite() && sigma_points > 0.0 {
        if let Some(callback) = callback(BackdropBlur { sigma_points }) {
            p.add(egui::PaintCallback { rect, callback });
        }
    }
    // Explicit fallback when the renderer cannot sample the current frame.
    p.rect_filled(
        rect,
        0.0,
        Color32::from_black_alpha((255.0 * D01_DIM * extent).round() as u8),
    );
}

pub(crate) struct BlurKernel {
    pub radius: usize,
    pub weights: [f32; MAX_RADIUS + 1],
}
impl BlurKernel {
    pub fn new(sigma_points: f32, ppp: f32) -> Option<Self> {
        let sigma = sigma_points * ppp;
        if !sigma.is_finite()
            || !ppp.is_finite()
            || ppp <= 0.0
            || sigma < 0.25
            || sigma * 3.0 > MAX_RADIUS as f32
        {
            return None;
        }
        let radius = (3.0 * sigma).ceil() as usize;
        let mut weights = [0.0; MAX_RADIUS + 1];
        for (i, w) in weights.iter_mut().take(radius + 1).enumerate() {
            let x = i as f32 / sigma;
            *w = (-0.5 * x * x).exp();
        }
        let sum = weights[0] + 2.0 * weights[1..=radius].iter().sum::<f32>();
        for w in &mut weights {
            *w /= sum;
        }
        Some(Self { radius, weights })
    }
    /// Combine neighboring discrete taps into one bilinear GPU fetch.
    #[allow(dead_code, reason = "used by the Glow transport and offline kernel tests")]
    pub fn pairs(&self) -> ([f32; MAX_PAIRS], [f32; MAX_PAIRS], i32) {
        let mut offsets = [0.0; MAX_PAIRS];
        let mut weights = [0.0; MAX_PAIRS];
        weights[0] = self.weights[0];
        let mut count = 1;
        for i in (1..=self.radius).step_by(2) {
            let a = self.weights[i];
            let b = if i < self.radius {
                self.weights[i + 1]
            } else {
                0.0
            };
            weights[count] = a + b;
            offsets[count] = i as f32 + b / (a + b);
            count += 1;
        }
        (offsets, weights, count as i32)
    }
}

/// Software counterpart of the two-pass GPU kernel. The supplied frame is
/// already composited up to the marker, not the final frame. Only the requested
/// rectangle is replaced; taps may see real neighbors beyond its clip.
#[allow(dead_code, reason = "compiled in both renderers but used only by the CPU adapter")]
pub(crate) fn blur_rgba8(
    rgba: &mut [u8],
    width: usize,
    height: usize,
    rect: Rect,
    kernel: &BlurKernel,
) -> bool {
    if width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(rgba.len())
        || width == 0
        || height == 0
        || width.saturating_mul(height) > 16_777_216
        || !rect.is_finite()
        || !rect.is_positive()
    {
        return false;
    }
    let x0 = rect.min.x.round().clamp(0.0, width as f32) as usize;
    let x1 = rect.max.x.round().clamp(0.0, width as f32) as usize;
    let y0 = rect.min.y.round().clamp(0.0, height as f32) as usize;
    let y1 = rect.max.y.round().clamp(0.0, height as f32) as usize;
    if x0 >= x1 || y0 >= y1 {
        return false;
    }
    let top = y0.saturating_sub(kernel.radius);
    let bottom = (y1 + kernel.radius).min(height);
    let stride = (x1 - x0) * 4;
    let mut tmp = vec![0u8; (bottom - top) * stride];
    for y in top..bottom {
        for x in x0..x1 {
            let mut out = [0.0f32; 4];
            for c in 0..4 {
                out[c] = f32::from(rgba[(y * width + x) * 4 + c]) * kernel.weights[0];
            }
            for i in 1..=kernel.radius {
                let a = (y * width + x.saturating_sub(i)) * 4;
                let b = (y * width + (x + i).min(width - 1)) * 4;
                for c in 0..4 {
                    out[c] += (f32::from(rgba[a + c]) + f32::from(rgba[b + c])) * kernel.weights[i];
                }
            }
            let off = (y - top) * stride + (x - x0) * 4;
            for c in 0..4 {
                tmp[off + c] = out[c].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let k = (x - x0) * 4;
            let mut out = [0.0f32; 4];
            for c in 0..4 {
                out[c] = f32::from(tmp[(y - top) * stride + k + c]) * kernel.weights[0];
            }
            for i in 1..=kernel.radius {
                let a = (y.saturating_sub(i) - top) * stride + k;
                let b = ((y + i).min(height - 1) - top) * stride + k;
                for c in 0..4 {
                    out[c] += (f32::from(tmp[a + c]) + f32::from(tmp[b + c])) * kernel.weights[i];
                }
            }
            let off = (y * width + x) * 4;
            for c in 0..4 {
                rgba[off + c] = out[c].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    true
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unavailable_transport_keeps_a_single_clipped_dim_without_fake_blur() {
        let ctx = egui::Context::default();
        let bounds = Rect::from_min_max(egui::pos2(35.0, 25.0), egui::pos2(155.0, 135.0));
        let clip = Rect::from_min_max(egui::pos2(40.0, 40.0), egui::pos2(100.0, 100.0));
        for (extent, scale, expected, callback_attempted) in [
            (1.0, 1.0, Some(217), true),
            (1.0, f32::NAN, Some(217), false),
            (f32::NAN, 0.0, Some(217), false),
            (0.5, 1.0, Some(108), true),
            (0.0, 1.0, None, false),
        ] {
            let calls = std::cell::Cell::new(0);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_power_backdrop(&ui.painter().with_clip_rect(clip), bounds, scale, extent, |_| {
                    calls.set(calls.get() + 1);
                    None // no native framebuffer / inactive / experiment disabled
                });
            });
            out.textures_delta.clear();
            let dims = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.rect == clip => {
                    assert_eq!(shape.clip_rect, clip);
                    Some(rect.fill)
                }
                egui::Shape::Callback(_) => panic!("unsupported transport emitted a marker"),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(dims, expected.map(Color32::from_black_alpha).into_iter().collect::<Vec<_>>());
            assert_eq!(calls.get(), i32::from(callback_attempted));
        }
    }

    #[test]
    fn kernel_dpr_and_pair_weights() {
        for (sigma, ppp) in [(3.0, 1.0), (3.0, 1.42), (8.0, 1.42)] {
            let k = BlurKernel::new(sigma, ppp).unwrap();
            assert_eq!(k.radius, (3.0_f32 * sigma * ppp).ceil() as usize);
            let (offsets, pairs, n) = k.pairs();
            assert!((pairs[0] + 2.0 * pairs[1..n as usize].iter().sum::<f32>() - 1.0).abs() < 1e-5);
            for j in 1..n as usize {
                let i = 2 * j - 1;
                assert!((pairs[j] * (1.0 - (offsets[j] - i as f32)) - k.weights[i]).abs() < 1e-5);
            }
        }
        for x in [0.0, f32::NAN, f32::INFINITY, 100.0] {
            assert!(BlurKernel::new(x, 1.0).is_none());
        }
    }
    #[test]
    fn same_frame_edge_and_clip_no_stale_source() {
        let w = 31;
        let h = 9;
        let mut frame = [0u8; 31 * 9 * 4];
        for y in 0..h {
            for x in 0..w {
                let val = if x < 15 { 0 } else { 255 };
                frame[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[val, val, val, 255]);
            }
        }
        let before = frame;
        let k = BlurKernel::new(3.0, 1.0).unwrap();
        let clip = Rect::from_min_max(egui::pos2(8.0, 2.0), egui::pos2(23.0, 7.0));
        assert!(blur_rgba8(&mut frame, w, h, clip, &k));
        assert_eq!(&frame[..w * 4 * 2], &before[..w * 4 * 2]);
        assert!(frame[(4 * w + 14) * 4] > 0 && frame[(4 * w + 15) * 4] < 255);
        assert_eq!(frame[(4 * w + 15) * 4 + 3], 255);
        frame.fill(72);
        assert!(blur_rgba8(&mut frame, w, h, clip, &k));
        assert!(frame.iter().all(|&v| v == 72));
    }
}
