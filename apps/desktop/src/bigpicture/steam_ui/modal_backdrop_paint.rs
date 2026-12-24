//! Same-frame overlay backdrop sampling for D01 Power and launcher QAM.
//! The renderer supplies a callback for its actual composited pixels. No saved
//! image, previous frame or reference PNG is ever an input to this effect.
use egui::{Color32, Painter, Rect};
use std::{any::Any, sync::Arc};

const D01_DIM: f32 = 0.85;
const D01_BLUR_CSS_PX: f32 = 3.0;
const D02_DIM: f32 = 0.70;
const D02_BLUR_CSS_PX: f32 = 8.0;
// QA109's settled launcher QAM was softer than the reference. Tune just A04's
// Gaussian, not the veil or the distinct Power and notification materials.
const QAM_BLUR_SIGMA_CSS_PX: f32 = 6.0;
// Keep the larger halo budget for launcher QAM on high-DPI surfaces.
const BASE_RADIUS: usize = 48;
const MAX_RADIUS: usize = 96;
#[allow(dead_code, reason = "GPU transport uses the paired taps; CPU raster uses full taps")]
pub(crate) const MAX_PAIRS: usize = MAX_RADIUS / 2 + 1;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BackdropBlur {
    sigma_points: f32,
    launcher_qam: bool,
}

impl BackdropBlur {
    #[allow(dead_code, reason = "used by Glow blur transport and unit tests")]
    pub(crate) fn sigma_points(self) -> f32 { self.sigma_points }

    pub(crate) fn kernel(self, pixels_per_point: f32) -> Option<BlurKernel> {
        if self.launcher_qam {
            BlurKernel::launcher_qam(self.sigma_points, pixels_per_point)
        } else {
            BlurKernel::new(self.sigma_points, pixels_per_point)
        }
    }
}

pub(crate) fn paint_power_backdrop(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    paint_dimmed_backdrop(painter, rect, points_per_css_px, extent, D01_DIM, D01_BLUR_CSS_PX, callback);
}

/// Notification is D02, not a D01 modal or a second A04 veil. Only the
/// exposed part of the launcher is visible beside the opaque drawer.
#[allow(dead_code, reason = "production Glow and shared render regression")]
pub(crate) fn paint_notification_backdrop(
    painter: &Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    if !bounds.is_finite() || !panel_left.is_finite() {
        return;
    }
    let exposed = Rect::from_min_max(bounds.min,
        egui::pos2(panel_left.min(bounds.right()), bounds.bottom()));
    let sample = extent.is_finite() && painter.opacity() >= 0.999;
    paint_dimmed_backdrop(painter, exposed, scale, extent, D02_DIM, D02_BLUR_CSS_PX, |blur| {
        if sample { callback(blur) } else { None }
    });
}

fn paint_dimmed_backdrop(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    dim: f32,
    blur_css_px: f32,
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
    let sigma_points = blur_css_px * points_per_css_px * extent;
    if sigma_points.is_finite() && sigma_points > 0.0 {
        if let Some(callback) = callback(BackdropBlur { sigma_points, launcher_qam: false }) {
            p.add(egui::PaintCallback { rect, callback });
        }
    }
    // Explicit fallback when the renderer cannot sample the current frame.
    p.rect_filled(
        rect,
        0.0,
        Color32::from_black_alpha((255.0 * dim * extent).round() as u8),
    );
}

/// Verified SteamOS launcher QAM dim factor (`rgba(0,0,0,0.70)`, `BackgroundGlass .darkblur`).
#[allow(dead_code, reason = "shared by QAM overlay painter and headless verification")]
pub(crate) const QAM_BACKDROP_DIM: f32 = D02_DIM;

/// A04 samples only the exposed launcher to the left of the drawer. The
/// caller paints its ordinary veil next; no second tint is emitted here.
#[allow(dead_code, reason = "production Glow and shared render regression")]
pub(crate) fn paint_launcher_qam_underlay(
    painter: &Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    if !bounds.is_finite() || !panel_left.is_finite() || !extent.is_finite()
        || !scale.is_finite() || scale <= 0.0 || painter.opacity() < 0.999
    {
        return;
    }
    let rect = Rect::from_min_max(
        bounds.min, egui::pos2(panel_left.min(bounds.right()), bounds.bottom()),
    ).intersect(painter.clip_rect());
    let sigma_points = QAM_BLUR_SIGMA_CSS_PX * scale * extent.clamp(0.0, 1.0);
    if rect.is_positive() && sigma_points > 0.0 && sigma_points.is_finite() {
        if let Some(callback) = callback(BackdropBlur { sigma_points, launcher_qam: true }) {
            painter.with_clip_rect(rect).add(egui::PaintCallback { rect, callback });
        }
    }
}

/// Shared launcher QAM left-backdrop helper combining the QA113-verified
/// `QAM_BLUR_SIGMA_CSS_PX` (`6.0 CSS px`) Gaussian underlay callback with the
/// exact `0.70` dark veil in strict paint order (`blur -> veil`).
#[allow(dead_code, reason = "shared by production QAM overlay and headless capture")]
pub(crate) fn paint_launcher_qam_backdrop(
    painter: &Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    if !bounds.is_finite() || !panel_left.is_finite() || !extent.is_finite() {
        return;
    }
    let e = extent.clamp(0.0, 1.0);
    if e <= 0.0 {
        return;
    }
    paint_launcher_qam_underlay(painter, bounds, panel_left, scale, e, callback);
    let exposed = Rect::from_min_max(
        bounds.min,
        egui::pos2(panel_left.min(bounds.right()), bounds.bottom()),
    )
    .intersect(painter.clip_rect());
    if exposed.is_positive() {
        painter.with_clip_rect(exposed).rect_filled(
            exposed,
            0.0,
            Color32::from_black_alpha((255.0 * QAM_BACKDROP_DIM * e).round() as u8),
        );
    }
}

/// Grow a bottom-left GL scissor by the kernel's input halo, clamped to the live framebuffer.
#[allow(dead_code, reason = "shared native transport geometry and offline regression")]
pub(crate) fn expand_scissor([x, y, dx, dy]: [i32; 4], [w, h]: [i32; 2], px: i32, py: i32) -> [i32; 4] {
    let (l, b) = ((x - px).max(0), (y - py).max(0));
    [l, b, (x + dx).saturating_add(px).min(w) - l, (y + dy).saturating_add(py).min(h) - b]
}

pub(crate) struct BlurKernel {
    pub radius: usize,
    pub weights: [f32; MAX_RADIUS + 1],
}
impl BlurKernel {
    pub fn new(sigma_points: f32, ppp: f32) -> Option<Self> {
        Self::with_radius_limit(sigma_points, ppp, BASE_RADIUS)
    }

    pub fn launcher_qam(sigma_points: f32, ppp: f32) -> Option<Self> {
        Self::with_radius_limit(sigma_points, ppp, MAX_RADIUS)
    }

    fn with_radius_limit(sigma_points: f32, ppp: f32, limit: usize) -> Option<Self> {
        let sigma = sigma_points * ppp;
        if !sigma.is_finite()
            || !ppp.is_finite()
            || ppp <= 0.0
            || sigma < 0.25
            || sigma * 3.0 > limit as f32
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
    fn notification_d02_has_one_exposed_dim_and_its_own_blur() {
        let ctx = egui::Context::default();
        let bounds = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 80.0));
        let exposed = Rect::from_min_max(bounds.min, egui::pos2(60.0, 80.0));
        for (supported, extent, alpha, sigma) in [(true, 1.0, 179, 8.0), (false, 1.0, 179, 8.0), (true, 0.5, 89, 4.0)] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_notification_backdrop(ui.painter(), bounds, 60.0, 1.0, extent, |blur| {
                    assert_eq!(blur.sigma_points, sigma);
                    supported.then(|| Arc::new(blur) as Arc<dyn Any + Send + Sync>)
                });
            });
            out.textures_delta.clear();
            let dims: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.rect == exposed => Some(r.fill),
                _ => None,
            }).collect();
            assert_eq!(dims, vec![Color32::from_black_alpha(alpha)]);
            let markers: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, shape)| match &shape.shape {
                egui::Shape::Callback(m) => Some((i, m)),
                _ => None,
            }).collect();
            assert_eq!(markers.len(), usize::from(supported));
            if let Some((i, mark)) = markers.first() {
                assert_eq!(mark.rect, exposed);
                let dim = out.shapes.iter().position(|shape| matches!(&shape.shape,
                    egui::Shape::Rect(r) if r.rect == exposed)).unwrap();
                assert!(*i < dim);
                let blur = mark.callback.downcast_ref::<BackdropBlur>().unwrap();
                let kernel = blur.kernel(1.0).unwrap();
                let mut frame = vec![255u8; 100 * 80 * 4];
                for row in frame.chunks_exact_mut(100 * 4) {
                    for pixel in row[..30 * 4].chunks_exact_mut(4) {
                        pixel.copy_from_slice(&[0, 0, 0, 255]);
                    }
                }
                let original = frame.clone();
                assert!(blur_rgba8(&mut frame, 100, 80, mark.rect, &kernel));
                assert!(frame[(40 * 100 + 29) * 4] > 0);
                assert!(frame[(40 * 100 + 30) * 4] < 255);
                for (a, b) in frame.chunks_exact(100 * 4).zip(original.chunks_exact(100 * 4)) {
                    assert_eq!(&a[60 * 4..], &b[60 * 4..]);
                }
            }
        }
    }

    #[test]
    fn qam_samples_exposed_launcher_before_foreground() {
        let ctx = egui::Context::default();
        let bounds = Rect::from_min_max(egui::pos2(0.0, 10.0), egui::pos2(80.0, 50.0));
        let clip = bounds.shrink(2.0);
        let control = Rect::from_min_size(egui::pos2(60.0, 20.0), egui::vec2(9.0, 9.0));
        for (left, extent, supported, expected) in [
            (55.0, 1.0, true, Some(6.0)),
            (62.0, 0.5, true, Some(3.0)),
            (55.0, 1.0, false, None),
            (55.0, 0.0, true, None),
            (55.0, f32::NAN, true, None),
            (f32::NAN, 1.0, true, None),
            (0.0, 1.0, true, None),
        ] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_launcher_qam_underlay(&p, bounds, left, 1.0, extent, |blur| {
                    supported.then(|| Arc::new(blur) as Arc<dyn Any + Send + Sync>)
                });
                p.rect_filled(control, 0.0, Color32::MAGENTA);
            });
            out.textures_delta.clear();
            let foreground = out.shapes.iter().position(|s| matches!(&s.shape,
                egui::Shape::Rect(r) if r.rect == control && r.fill == Color32::MAGENTA)).unwrap();
            let markers = out.shapes.iter().enumerate().filter_map(|(i, s)| match &s.shape {
                egui::Shape::Callback(mark) => Some((i, s.clip_rect, mark)),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(markers.len(), usize::from(expected.is_some()));
            if let Some(sigma) = expected {
                let (i, effective, marker) = markers[0];
                assert!(i < foreground);
                assert_eq!(marker.rect, effective);
                assert_eq!(effective.min, clip.min);
                assert_eq!(effective.max, egui::pos2(left, clip.bottom()));
                let blur = marker.callback.downcast_ref::<BackdropBlur>().unwrap();
                assert_eq!(blur.sigma_points, sigma);
                let k = blur.kernel(1.0).unwrap();
                let mut frame = vec![255; 80 * 50 * 4];
                for row in frame.chunks_exact_mut(80 * 4) { row[..25 * 4].fill(0); }
                let before = frame.clone();
                assert!(blur_rgba8(&mut frame, 80, 50, marker.rect, &k));
                assert!(frame[(25 * 80 + 24) * 4] > 0 && frame[(25 * 80 + 25) * 4] < 255);
                assert_eq!(&frame[..80 * 4 * 10], &before[..80 * 4 * 10]);
                assert_eq!(&frame[(25 * 80 + 60) * 4..(25 * 80 + 60) * 4 + 4],
                    &before[(25 * 80 + 60) * 4..(25 * 80 + 60) * 4 + 4]);
            }
        }
    }

    #[test]
    fn kernel_dpr_and_pair_weights() {
        let pad = BlurKernel::new(8.0, 1.5).unwrap().radius as i32 + 1;
        let rows = expand_scissor([31, 17, 134, 65], [250, 100], 1, pad);
        assert_eq!(rows, [30, 0, 136, 100]);
        assert_eq!(expand_scissor(rows, [250, 100], pad, 1), [0, 0, 203, 100]);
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

#[test]
fn qam_high_dpi_retains_exact_sigma_within_bounded_halo() {
    let marker = BackdropBlur { sigma_points: QAM_BLUR_SIGMA_CSS_PX, launcher_qam: true };
    for ppp in [2.0, 2.5, 3.0, 4.0, 5.0] {
        let k = marker.kernel(ppp).unwrap();
        assert_eq!(k.radius, (3.0 * QAM_BLUR_SIGMA_CSS_PX * ppp).ceil() as usize);
        let sum = k.weights[0] + 2.0 * k.weights[1..=k.radius].iter().sum::<f32>();
        assert!((sum - 1.0).abs() < 2e-6);
        assert!((k.weights[1] / k.weights[0] - (-0.5 / (QAM_BLUR_SIGMA_CSS_PX * ppp).powi(2)).exp()).abs() < 2e-6);
    }
    assert!(BlurKernel::new(8.0, 2.5).is_none());
    assert!(marker.kernel(5.34).is_none());
    assert!(marker.kernel(f32::NAN).is_none());
}

#[test]
fn qam_qa109_scale_reduces_softening_without_reverting_to_sharp() {
    // The settled QA109 callback logged sigma=11.775922 at ppp=1 for 8 CSS px.
    let scale = 11.775922 / 8.0;
    let old = BlurKernel::launcher_qam(8.0 * scale, 1.0).unwrap();
    let tuned = BlurKernel::launcher_qam(QAM_BLUR_SIGMA_CSS_PX * scale, 1.0).unwrap();
    assert_eq!((old.radius, tuned.radius), (36, 27));

    // This exercises the actual CPU painter kernel on the same input for both
    // radii. Production Glow uses the same taps; no sharp layer is reblended.
    const SIDE: usize = 96;
    let source: Vec<u8> = (0..SIDE * SIDE)
        .flat_map(|i| {
            let v = if (i % SIDE / 24 + i / SIDE / 24) % 2 == 0 { 32 } else { 224 };
            [v, v, v, 255]
        })
        .collect();
    let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(SIDE as f32));
    let gradient = |rgba: &[u8], step: usize| -> usize {
        (8..SIDE - 8)
            .flat_map(|y| (8..SIDE - 8).map(move |x| (y * SIDE + x) * 4))
            .map(|i| usize::from(rgba[i].abs_diff(rgba[i + step])))
            .sum()
    };
    let mut old_frame = source.clone();
    let mut tuned_frame = source.clone();
    assert!(blur_rgba8(&mut old_frame, SIDE, SIDE, rect, &old));
    assert!(blur_rgba8(&mut tuned_frame, SIDE, SIDE, rect, &tuned));
    for step in [4, SIDE * 4] {
        let old = gradient(&old_frame, step);
        let tuned = gradient(&tuned_frame, step);
        let sharp = gradient(&source, step);
        assert!(0 < old && old < tuned && tuned < sharp, "{old} < {tuned} < {sharp}");
    }
}

#[test]
fn qam_backdrop_helper_preserves_qa113_sigma_and_emits_blur_before_dim_veil() {
    let ctx = egui::Context::default();
    let bounds = Rect::from_min_max(egui::pos2(0.0, 40.0), egui::pos2(1352.0, 720.0));
    let panel_left = 1004.0;
    let exposed = Rect::from_min_max(bounds.min, egui::pos2(panel_left, bounds.bottom()));
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let p = ui.painter().with_clip_rect(bounds);
        paint_launcher_qam_backdrop(&p, bounds, panel_left, 1.0, 1.0, |blur| {
            assert_eq!(blur.sigma_points(), QAM_BLUR_SIGMA_CSS_PX);
            assert!(blur.launcher_qam);
            Some(Arc::new(blur))
        });
    });
    out.textures_delta.clear();
    let cb_idx = out.shapes.iter().position(|s| matches!(&s.shape, egui::Shape::Callback(c) if c.rect == exposed)).unwrap();
    let dim_idx = out.shapes.iter().position(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == exposed && r.fill == Color32::from_black_alpha(179))).unwrap();
    assert!(cb_idx < dim_idx, "Gaussian blur must precede 0.70 dim veil");
}

#[cfg(test)]
#[allow(dead_code, reason = "shared pure-egui QAM painter verified alongside modal backdrop blur on Lane C")]
#[path = "qam/panel_paint.rs"]
mod qam_panel_paint;

#[cfg(test)]
#[test]
fn qam_shared_painter_lane_c_verify_and_parity() {
    use egui::{
        FontData, FontDefinitions, FontFamily, Pos2, TextureId,
        epaint::{ClippedPrimitive, ImageData, Primitive, Vertex, WHITE_UV},
        pos2, vec2,
    };

    const W: usize = 1920;
    const H: usize = 1080;
    const DPR: f32 = 1.42;

    fn edge(a: Pos2, b: Pos2, x: f64, y: f64) -> f64 {
        (f64::from(b.x) - f64::from(a.x)) * (y - f64::from(a.y))
            - (f64::from(b.y) - f64::from(a.y)) * (x - f64::from(a.x))
    }
    fn inside(w: f64, a: Pos2, b: Pos2) -> bool {
        w > 0.0 || (w == 0.0 && (b.y < a.y || (b.y == a.y && b.x > a.x)))
    }
    struct Atlas {
        w: usize,
        h: usize,
        rgba: Vec<u8>,
    }
    impl Atlas {
        fn from_delta(delta: &mut egui::TexturesDelta) -> Self {
            let mut w = 1usize;
            let mut h = 1usize;
            let mut rgba = vec![255u8; 4];
            for (id, img_deltas) in &delta.set {
                if *id != TextureId::Managed(0) {
                    continue;
                }
                for img_delta in img_deltas {
                    let (sw, sh, src): (usize, usize, Vec<u8>) = match &img_delta.image {
                        ImageData::Color(c) => (
                            c.size[0],
                            c.size[1],
                            c.pixels.iter().flat_map(|p| p.to_array()).collect(),
                        ),
                    };
                    if let Some([ox, oy]) = img_delta.pos {
                        for y in 0..sh {
                            for x in 0..sw {
                                let d = ((oy + y) * w + (ox + x)) * 4;
                                let s = (y * sw + x) * 4;
                                if d + 4 <= rgba.len() {
                                    rgba[d..d + 4].copy_from_slice(&src[s..s + 4]);
                                }
                            }
                        }
                    } else {
                        w = sw;
                        h = sh;
                        rgba = src;
                    }
                }
            }
            delta.clear();
            Self { w, h, rgba }
        }
        fn sample(&self, uv: Pos2) -> [f64; 4] {
            let fx = (uv.x.clamp(0.0, 1.0) * self.w as f32 - 0.5).clamp(0.0, (self.w - 1) as f32);
            let fy = (uv.y.clamp(0.0, 1.0) * self.h as f32 - 0.5).clamp(0.0, (self.h - 1) as f32);
            let x0 = fx.floor() as usize;
            let y0 = fy.floor() as usize;
            let x1 = (x0 + 1).min(self.w - 1);
            let y1 = (y0 + 1).min(self.h - 1);
            let tx = f64::from(fx - x0 as f32);
            let ty = f64::from(fy - y0 as f32);
            let px = |x, y| {
                let i = (y * self.w + x) * 4;
                [
                    f64::from(self.rgba[i]),
                    f64::from(self.rgba[i + 1]),
                    f64::from(self.rgba[i + 2]),
                    f64::from(self.rgba[i + 3]),
                ]
            };
            let (c00, c10, c01, c11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
            let mut out = [0.0; 4];
            for ch in 0..4 {
                let top = c00[ch] * (1.0 - tx) + c10[ch] * tx;
                let bot = c01[ch] * (1.0 - tx) + c11[ch] * tx;
                out[ch] = top * (1.0 - ty) + bot * ty;
            }
            out
        }
    }
    fn rasterize(rgba: &mut [u8], primitives: &[ClippedPrimitive], atlas: &Atlas, dpr: f32) {
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(W as f32, H as f32));
        for ClippedPrimitive { clip_rect, primitive } in primitives {
            match primitive {
                Primitive::Callback(mark) => {
                    if let Some(blur) = mark.callback.downcast_ref::<BackdropBlur>() {
                        let r = mark.rect.intersect(*clip_rect);
                        let px = Rect::from_min_max(r.min * dpr, r.max * dpr).intersect(screen);
                        if let Some(k) = blur.kernel(dpr) {
                            blur_rgba8(rgba, W, H, px, &k);
                        }
                    }
                }
                Primitive::Mesh(mesh) => {
                    let to_px = |p: Pos2| pos2(p.x * dpr, p.y * dpr);
                    let clip = Rect::from_min_max(to_px(clip_rect.min), to_px(clip_rect.max)).intersect(screen);
                    if !clip.is_positive() {
                        continue;
                    }
                    for tri in mesh.triangles() {
                        let mut v: [Vertex; 3] = tri.map(|i| {
                            let mut vx = mesh.vertices[i as usize];
                            vx.pos = to_px(vx.pos);
                            vx
                        });
                        let mut area = edge(v[0].pos, v[1].pos, f64::from(v[2].pos.x), f64::from(v[2].pos.y));
                        if area == 0.0 {
                            continue;
                        }
                        if area < 0.0 {
                            v.swap(1, 2);
                            area = -area;
                        }
                        let [a, b, c] = v.map(|vx| vx.pos);
                        let min_x = clip.min.x.max(a.x.min(b.x).min(c.x));
                        let max_x = clip.max.x.min(a.x.max(b.x).max(c.x));
                        let min_y = clip.min.y.max(a.y.min(b.y).min(c.y));
                        let max_y = clip.max.y.min(a.y.max(b.y).max(c.y));
                        let lo = |coord: f32| ((f64::from(coord) - 0.5).ceil().max(0.0)) as usize;
                        let colors = v.map(|vx| vx.color.to_array().map(f64::from));
                        let uv = v.map(|vx| vx.uv);
                        let untextured = uv.iter().all(|p| *p == WHITE_UV);
                        for py in lo(min_y)..lo(max_y).min(H) {
                            let y = py as f64 + 0.5;
                            for px in lo(min_x)..lo(max_x).min(W) {
                                let x = px as f64 + 0.5;
                                let w = [edge(b, c, x, y), edge(c, a, x, y), edge(a, b, x, y)];
                                if !inside(w[0], b, c) || !inside(w[1], c, a) || !inside(w[2], a, b) {
                                    continue;
                                }
                                let wts = w.map(|val| val / area);
                                let tex = if untextured {
                                    [255.0; 4]
                                } else {
                                    let ux = wts[0] * f64::from(uv[0].x) + wts[1] * f64::from(uv[1].x) + wts[2] * f64::from(uv[2].x);
                                    let uy = wts[0] * f64::from(uv[0].y) + wts[1] * f64::from(uv[1].y) + wts[2] * f64::from(uv[2].y);
                                    atlas.sample(pos2(ux as f32, uy as f32))
                                };
                                let src = |ch: usize| {
                                    (wts[0] * colors[0][ch] + wts[1] * colors[1][ch] + wts[2] * colors[2][ch])
                                        * tex[ch]
                                        / 255.0
                                };
                                let dst_w = 1.0 - src(3) / 255.0;
                                let off = (py * W + px) * 4;
                                for ch in 0..3 {
                                    rgba[off + ch] = (src(ch) + dst_w * f64::from(rgba[off + ch])).round().clamp(0.0, 255.0) as u8;
                                }
                                rgba[off + 3] = 255;
                            }
                        }
                    }
                }
            }
        }
    }

    let make_qs = |rail_focused: bool, auto_focused: bool| qam_panel_paint::QamOverlayState {
        active_tab: qam_panel_paint::QamTabIcon::QuickSettings,
        rail_tabs: &qam_panel_paint::DEFAULT_RAIL_TABS_7,
        rail_focused,
        decky_update_dot: true,
        unread_notifications: 0,
        unread_friends: 0,
        extent: 1.0,
        is_ingame: false,
        header_h: 40.0,
        footer_h: 39.0,
        scroll_offset_css: 0.0,
        paint_backdrop_veil: false,
        content: qam_panel_paint::QamTabContent::QuickSettings(qam_panel_paint::QuickSettingsView {
            title: "快速设置",
            brightness_heading: "亮度",
            brightness: 0.477,
            brightness_focused: false,
            audio_heading: "音频",
            volume: 0.10,
            volume_muted: false,
            volume_focused: false,
            microphone: Some(0.768),
            microphone_focused: false,
            other_heading: "其他",
            airplane_label: "飞行模式",
            airplane_on: false,
            airplane_focused: false,
            wifi_label: "Wi-Fi",
            wifi_on: true,
            wifi_focused: false,
            bluetooth_label: "蓝牙",
            bluetooth_on: false,
            bluetooth_focused: false,
            night_mode_label: "夜间模式",
            night_mode_on: false,
            night_mode_focused: false,
            display_scaling_heading: "内置屏幕 显示缩放",
            auto_scale_label: "自动缩放 UI",
            auto_scale_on: true,
            auto_scale_focused: auto_focused,
            hardware_heading: None,
            extra_rows: &[],
        }),
    };

    // Always-on fast in-memory pixel check for separators, panel bg, and blur+dim ordering.
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(W as f32 / DPR, H as f32 / DPR));
    let ctx = egui::Context::default();
    let mut inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
    inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
    let st = make_qs(true, false);
    let mut out = ctx.run_ui(inp, |ui| {
        let geom = qam_panel_paint::compute_steam_qam_layout(screen, st.header_h, st.footer_h, 1.0, st.extent, st.is_ingame);
        paint_launcher_qam_backdrop(ui.painter(), geom.bounds, geom.panel_rect.left(), 1.0, st.extent, |b| Some(Arc::new(b)));
        let res = qam_panel_paint::paint_qam_overlay(ui.painter(), screen, 1.0, &st);
        assert_eq!(res.visible_rows, 8);
        assert_eq!(res.withheld_clipped_rows, 0);
    });
    let atlas = Atlas::from_delta(&mut out.textures_delta);
    let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
    let mut rgba = vec![14u8; W * H * 4];
    for p in rgba.chunks_exact_mut(4) { p[3] = 255; }
    rasterize(&mut rgba, &prims, &atlas, DPR);
    let px = |x: usize, y: usize| [rgba[(y * W + x) * 4], rgba[(y * W + x) * 4 + 1], rgba[(y * W + x) * 4 + 2]];
    assert_eq!(px(1700, 980), [14, 20, 27]);
    // Crisp 1px separator at y=590 (below 飞行模式) must be visibly painted (~[39,44,50]), never clipped off.
    let sep = px(1700, 590);
    assert!(sep[0] >= 35 && sep[0] <= 44, "unclipped separator expected at y=590, got {sep:?}");

    // Optional Lane C 1920x1080 raw PPM dump when AURORA_QAM_VERIFY_OUT_DIR is set (zero extra crates).
    if let Ok(out_dir) = std::env::var("AURORA_QAM_VERIFY_OUT_DIR") {
        let out_dir = std::path::PathBuf::from(out_dir);
        std::fs::create_dir_all(&out_dir).expect("create QAM verify out dir");
        let mut defs = FontDefinitions::default();
        for (key, path) in [
            ("cjk-reg", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Regular.ttc"),
            ("cjk-med", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Medium.ttc"),
            ("cjk-bold", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Bold.ttc"),
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                let mut fd = FontData::from_owned(bytes);
                fd.index = 2; // Simplified Chinese face
                defs.font_data.insert(key.to_owned(), fd.into());
            }
        }
        if defs.font_data.contains_key("cjk-reg") {
            defs.families.insert(FontFamily::Proportional, vec!["cjk-reg".into()]);
            defs.families.insert(FontFamily::Name("medium".into()), vec!["cjk-med".into(), "cjk-reg".into()]);
            defs.families.insert(FontFamily::Name("semibold".into()), vec!["cjk-med".into(), "cjk-bold".into(), "cjk-reg".into()]);
            defs.families.insert(FontFamily::Name("bold".into()), vec!["cjk-bold".into(), "cjk-reg".into()]);
        }

        let load_raw_rgb = |path: &std::path::Path| -> Option<Vec<u8>> {
            let bytes = std::fs::read(path).ok()?;
            if bytes.len() != W * H * 3 {
                return None;
            }
            let mut rgba = Vec::with_capacity(W * H * 4);
            for rgb in bytes.chunks_exact(3) {
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            Some(rgba)
        };
        let home_rgba = load_raw_rgb(&out_dir.join("_home_underlay.rgb"))
            .unwrap_or_else(|| vec![14u8; W * H * 4]);

        let perf_base = qam_panel_paint::PerformanceView {
            title: "性能",
            battery_percent: Some(100),
            battery_charging: false,
            battery_full: true,
            battery_status: "电量充满",
            wattage_detail: None,
            battery_focused: false,
            overlay_label: "性能叠加界面等级",
            overlay_level: 2,
            overlay_ticks: ["关闭", "1", "2", "3", "4"],
            overlay_focused: false,
            profile_label: "性能配置文件",
            profile_value: "均衡",
            profile_focused: false,
            view_toggle_label: "基础视图",
            view_toggle_focused: false,
            advanced_view: true,
            settings_heading: "性能设置",
            settings_subtitle: "正在使用默认配置文件",
            frame_limit_label: "帧率限制",
            frame_limit_value: "120 FPS (120 Hz)",
            frame_limit_fraction: 1.0,
            frame_limit_ticks: ["24", "120"],
            disable_frame_limit_label: "禁用帧率限制",
            disable_frame_limit: false,
            allow_tearing_label: "允许撕裂",
            allow_tearing: true,
            half_rate_label: "半速率着色",
            half_rate: true,
            manual_gpu_label: "手动 GPU 频率",
            manual_gpu: false,
            scaling_mode_label: Some("缩放模式"),
            scaling_mode_index: 0,
            scaling_mode_ticks: &["自动", "整数", "适应", "拉伸", "填充"],
            scaling_filter_label: Some("缩放滤波器"),
            scaling_filter_index: 0,
            scaling_filter_ticks: &["线性", "像素", "锐化"],
            overlay_in_steam_label: Some("在 Steam 内显示性能叠加界面"),
            overlay_in_steam: true,
            reset_label: "重置为默认设置",
            reset_focused: false,
        };
        let perf_default = qam_panel_paint::QamOverlayState {
            active_tab: qam_panel_paint::QamTabIcon::Performance,
            rail_tabs: &qam_panel_paint::DEFAULT_RAIL_TABS_7,
            rail_focused: true,
            decky_update_dot: true,
            unread_notifications: 0,
            unread_friends: 0,
            extent: 1.0,
            is_ingame: false,
            header_h: 40.0,
            footer_h: 39.0,
            scroll_offset_css: 0.0,
            paint_backdrop_veil: false,
            content: qam_panel_paint::QamTabContent::Performance(perf_base),
        };
        let perf_basic = qam_panel_paint::QamOverlayState {
            rail_focused: false,
            content: qam_panel_paint::QamTabContent::Performance(qam_panel_paint::PerformanceView {
                view_toggle_label: "高级视图",
                view_toggle_focused: true,
                advanced_view: false,
                ..perf_base
            }),
            ..perf_default
        };
        let perf_scrolled = qam_panel_paint::QamOverlayState {
            rail_focused: false,
            scroll_offset_css: 326.0,
            content: qam_panel_paint::QamTabContent::Performance(qam_panel_paint::PerformanceView {
                reset_focused: true,
                ..perf_base
            }),
            ..perf_default
        };
        let soundtrack = qam_panel_paint::QamOverlayState {
            active_tab: qam_panel_paint::QamTabIcon::Soundtrack,
            content: qam_panel_paint::QamTabContent::Soundtrack {
                title: "原声音轨",
                browse_label: "浏览原声音轨",
                focused: false,
            },
            ..perf_default
        };
        let help = qam_panel_paint::QamOverlayState {
            active_tab: qam_panel_paint::QamTabIcon::Help,
            content: qam_panel_paint::QamTabContent::Help {
                title: "帮助",
                buttons: &["访问客服站点", "报告错误", "重放导览"],
                focused_index: None,
            },
            ..perf_default
        };
        let notifications = qam_panel_paint::QamOverlayState {
            active_tab: qam_panel_paint::QamTabIcon::Notifications,
            rail_focused: false,
            unread_notifications: 2,
            content: qam_panel_paint::QamTabContent::Notifications(qam_panel_paint::NotificationsView {
                title: "通知",
                summary_heading: "2 条未读",
                settings_label: "设置",
                settings_focused: false,
                empty_label: "没有新通知",
                items: &[
                    qam_panel_paint::NotificationCard { title: "好友上线通知", age: "2 分钟前", unread: true, focused: true },
                    qam_panel_paint::NotificationCard { title: "云存档已完成同步", age: "18 分钟前", unread: false, focused: false },
                ],
            }),
            ..perf_default
        };
        let plugins = qam_panel_paint::QamOverlayState {
            active_tab: qam_panel_paint::QamTabIcon::Plugins,
            rail_focused: false,
            content: qam_panel_paint::QamTabContent::Plugins(qam_panel_paint::PluginsView {
                title: "Decky",
                section_heading: "已安装插件",
                empty_label: "尚未安装插件",
                plugins: &[
                    qam_panel_paint::PluginCard { name: "PowerTools", version_or_status: "v1.4.2", update_available: true, focused: true },
                    qam_panel_paint::PluginCard { name: "CSS Loader", version_or_status: "v2.1.0", update_available: false, focused: false },
                ],
            }),
            ..perf_default
        };

        let write_ppm = |path: &std::path::Path, rgba: &[u8]| {
            let mut buf = Vec::with_capacity(20 + W * H * 3);
            buf.extend_from_slice(format!("P6\n{W} {H}\n255\n").as_bytes());
            for px in rgba.chunks_exact(4) {
                buf.extend_from_slice(&px[..3]);
            }
            std::fs::write(path, buf).expect("write verify PPM");
        };

        for (name, chrome_key, st) in [
            ("qam-quick-settings-default", "qs-default", make_qs(true, false)),
            ("qam-quick-settings-top", "qs-top", make_qs(false, true)),
            ("qam-performance-default", "perf-default", perf_default),
            ("qam-performance-basic-view", "perf-basic", perf_basic),
            ("qam-performance-scrolled-bottom", "perf-scrolled", perf_scrolled),
            ("qam-soundtrack-default", "soundtrack", soundtrack),
            ("qam-help-default", "help", help),
            ("qam-notifications-preview", "qs-default", notifications),
            ("qam-plugins-preview", "qs-default", plugins),
        ] {
            let mut frame = home_rgba.clone();
            if let Some(chrome) = load_raw_rgb(&out_dir.join(format!("_chrome_{chrome_key}.rgb"))) {
                frame[..57 * W * 4].copy_from_slice(&chrome[..57 * W * 4]);
                frame[1025 * W * 4..].copy_from_slice(&chrome[1025 * W * 4..]);
            }
            let verify_ctx = egui::Context::default();
            verify_ctx.set_fonts(defs.clone());
            let mut v_inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            v_inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
            let mut v_out = verify_ctx.run_ui(v_inp, |ui| {
                let geom = qam_panel_paint::compute_steam_qam_layout(screen, st.header_h, st.footer_h, 1.0, st.extent, st.is_ingame);
                paint_launcher_qam_backdrop(ui.painter(), geom.bounds, geom.panel_rect.left(), 1.0, st.extent, |b| Some(Arc::new(b)));
                let _ = qam_panel_paint::paint_qam_overlay(ui.painter(), screen, 1.0, &st);
            });
            let atl = Atlas::from_delta(&mut v_out.textures_delta);
            let pr = verify_ctx.tessellate(v_out.shapes, v_out.pixels_per_point);
            rasterize(&mut frame, &pr, &atl, DPR);
            write_ppm(&out_dir.join(format!("{name}.ppm")), &frame);
        }

        // Also render centered performance-profile-dropdown overlay matching qam.performance-profile-dropdown.default.png.
        {
            let mut frame = home_rgba.clone();
            if let Some(chrome) = load_raw_rgb(&out_dir.join("_chrome_perf-dropdown.rgb")) {
                frame[..57 * W * 4].copy_from_slice(&chrome[..57 * W * 4]);
                frame[1025 * W * 4..].copy_from_slice(&chrome[1025 * W * 4..]);
            }
            let verify_ctx = egui::Context::default();
            verify_ctx.set_fonts(defs);
            let mut v_inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            v_inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
            let mut v_out = verify_ctx.run_ui(v_inp, |ui| {
                let bounds = Rect::from_min_max(pos2(0.0, 40.0), pos2(screen.right(), screen.bottom() - 39.0));
                paint_power_backdrop(ui.painter(), bounds, 1.0, 1.0, |b| Some(Arc::new(b)));
                let _ = qam_panel_paint::paint_qam_dropdown_overlay(
                    ui.painter(),
                    bounds,
                    &["节能", "均衡", "性能", "取消"],
                    1,
                    false,
                    1.0,
                );
            });
            let atl = Atlas::from_delta(&mut v_out.textures_delta);
            let pr = verify_ctx.tessellate(v_out.shapes, v_out.pixels_per_point);
            rasterize(&mut frame, &pr, &atl, DPR);
            write_ppm(&out_dir.join("qam-performance-profile-dropdown.ppm"), &frame);
        }
    }
}
