//! Same-frame overlay backdrop sampling for D01 Power and launcher QAM.
//! The renderer supplies a callback for its actual composited pixels. No saved
//! image, previous frame or reference PNG is ever an input to this effect.
use egui::{Color32, Painter, Rect};
use std::{any::Any, sync::Arc};

const D01_DIM: f32 = 0.85;
const D01_BLUR_CSS_PX: f32 = 3.0;
/// Verified SteamOS `<BackgroundGlass>` `.darkblur` dim factor (`rgba(0,0,0,0.70)`).
pub(crate) const BACKGROUND_GLASS_DIM: f32 = 0.70;
/// Official SteamOS `<BackgroundGlass>` `.Blur` (`backdrop-filter: blur(8px)`) used by Left Main Menu.
#[cfg(test)]
pub(crate) const BACKGROUND_GLASS_BLUR_CSS_PX: f32 = 8.0;
// QA109/QA113 calibrated launcher QAM Gaussian sigma shared uniformly across all 7 QAM tabs.
const QAM_BLUR_SIGMA_CSS_PX: f32 = 6.0;
// Keep the larger halo budget for launcher side drawers on high-DPI surfaces.
const BASE_RADIUS: usize = 48;
// Keep the software kernel bounded by the same paired-tap capacity as Glow.
pub(crate) const MAX_PAIRS: usize = 49;
const MAX_RADIUS: usize = (MAX_PAIRS - 1) * 2;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BackdropBlur {
    sigma_points: f32,
    launcher_qam: bool,
}

impl BackdropBlur {
    pub(crate) fn sigma_points(self) -> f32 { self.sigma_points }

    pub(crate) fn kernel(self, pixels_per_point: f32) -> Option<BlurKernel> {
        let sigma_points = self.sigma_points();
        if self.launcher_qam {
            BlurKernel::launcher_qam(sigma_points, pixels_per_point)
        } else {
            BlurKernel::new(sigma_points, pixels_per_point)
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
pub(crate) const QAM_BACKDROP_DIM: f32 = BACKGROUND_GLASS_DIM;

/// Shared outer `<BackgroundGlass>` same-frame Gaussian blur underlay for launcher
/// side drawers (Right QAM and Left Main Menu), retaining the high-DPI-safe
/// `MAX_RADIUS = 96` halo budget on strictly the exposed canvas rectangle.
pub(crate) fn paint_background_glass_blur(
    painter: &Painter,
    exposed: Rect,
    blur_css_px: f32,
    scale: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    if !exposed.is_finite()
        || !blur_css_px.is_finite()
        || blur_css_px <= 0.0
        || !extent.is_finite()
        || !scale.is_finite()
        || scale <= 0.0
        || painter.opacity() < 0.999
    {
        return;
    }
    let rect = exposed.intersect(painter.clip_rect());
    let sigma_points = blur_css_px * scale * extent.clamp(0.0, 1.0);
    if rect.is_positive() && sigma_points > 0.0 && sigma_points.is_finite() {
        if let Some(callback) = callback(BackdropBlur { sigma_points, launcher_qam: true }) {
            painter.with_clip_rect(rect).add(egui::PaintCallback { rect, callback });
        }
    }
}

/// Samples only the exposed launcher to the left of the right QAM drawer using
/// the unified `<BackgroundGlass>` blur helper (`QAM_BLUR_SIGMA_CSS_PX = 6.0 CSS px`).
pub(crate) fn paint_launcher_qam_underlay(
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
    let exposed = Rect::from_min_max(
        bounds.min,
        egui::pos2(panel_left.min(bounds.right()), bounds.bottom()),
    );
    paint_background_glass_blur(painter, exposed, QAM_BLUR_SIGMA_CSS_PX, scale, extent, callback);
}

/// Unified outer `<BackgroundGlass>` launcher QAM backdrop (`sp.js` Mod 13434 / 70240)
/// used identically across all 7 QAM tabs and all Decky subpages: emits the single
/// invariant Gaussian blur underlay followed by one pure-black `rgba(0,0,0,0.70)` dim
/// veil strictly on the exposed left canvas (`blur -> dim`).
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

/// Full-width bottom strip occupied by the semi-transparent global `.BasicFooter`
/// directly below `drawer_bounds` (`drawer_bounds.bottom() .. full_viewport.bottom()`).
/// Returns `Rect::NOTHING` when `drawer_bounds` already reaches `full_viewport.bottom()`.
#[allow(dead_code, reason = "shared by native main_menu and QAM BackgroundGlass; included by steam-ui-headless")]
pub(crate) fn background_glass_footer_band(drawer_bounds: Rect, full_viewport: Rect) -> Rect {
    if !drawer_bounds.is_finite()
        || !full_viewport.is_finite()
        || full_viewport.bottom() <= drawer_bounds.bottom() + 0.5
    {
        return Rect::NOTHING;
    }
    Rect::from_min_max(
        egui::pos2(drawer_bounds.left(), drawer_bounds.bottom()),
        egui::pos2(drawer_bounds.right(), full_viewport.bottom()),
    )
}

/// Paint the single unified `<BackgroundGlass>` dim (`rgba(0,0,0,dim * extent)`) across
/// the disjoint bottom `footer_band` behind a semi-transparent global footer, avoiding
/// opaque black cutoffs and never double-darkening `drawer_bounds`.
#[allow(dead_code, reason = "shared by native main_menu and QAM BackgroundGlass; included by steam-ui-headless")]
pub(crate) fn paint_background_glass_footer_dim(
    painter: &Painter,
    footer_band: Rect,
    dim: f32,
    extent: f32,
) {
    if !footer_band.is_finite()
        || !footer_band.is_positive()
        || !dim.is_finite()
        || !extent.is_finite()
    {
        return;
    }
    let e = extent.clamp(0.0, 1.0);
    if e <= 0.0 {
        return;
    }
    let clip = footer_band.intersect(painter.clip_rect());
    let alpha = (255.0 * dim.clamp(0.0, 1.0) * e).round() as u8;
    if alpha > 0 && clip.is_positive() {
        painter
            .with_clip_rect(clip)
            .rect_filled(clip, 0.0, Color32::from_black_alpha(alpha));
    }
}

/// Grow a framebuffer rectangle by a symmetric halo, clamped to the frame.
/// The caller's pixel origin can be bottom-left (Glow) or top-left (software).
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
    // The validated nonempty frame has at most 16,777,216 pixels, so both
    // dimensions and all clipped coordinates fit the shared i32 geometry.
    let [_, top, _, halo_height] = expand_scissor(
        [x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32],
        [width as i32, height as i32],
        0,
        kernel.radius.min(height) as i32,
    );
    let (top, bottom) = (top as usize, (top + halo_height) as usize);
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
    fn background_glass_qam_and_main_menu_share_high_dpi_kernel_and_single_dim() {
        let ctx = egui::Context::default();
        let bounds = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 80.0));
        let exposed = Rect::from_min_max(bounds.min, egui::pos2(60.0, 80.0));
        for (supported, extent, alpha, sigma) in [
            (true, 1.0, 179, QAM_BLUR_SIGMA_CSS_PX),
            (false, 1.0, 179, QAM_BLUR_SIGMA_CSS_PX),
            (true, 0.5, 89, QAM_BLUR_SIGMA_CSS_PX * 0.5),
        ] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_launcher_qam_backdrop(ui.painter(), bounds, 60.0, 1.0, extent, |blur| {
                    assert_eq!(blur.sigma_points, sigma);
                    assert!(blur.launcher_qam);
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

        // Left Main Menu shares the exact same BackgroundGlass helper at 8.0 CSS px on right exposed rect.
        let right_exposed = Rect::from_min_max(egui::pos2(30.0, 0.0), egui::pos2(100.0, 80.0));
        let mut menu_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_background_glass_blur(
                ui.painter(),
                right_exposed,
                BACKGROUND_GLASS_BLUR_CSS_PX,
                1.42,
                1.0,
                |blur| {
                    assert!((blur.sigma_points - 8.0 * 1.42).abs() < 1e-4);
                    assert!(blur.launcher_qam, "side drawers share MAX_RADIUS=96 high-DPI halo");
                    Some(Arc::new(blur) as Arc<dyn Any + Send + Sync>)
                },
            );
        });
        menu_out.textures_delta.clear();
        assert_eq!(
            menu_out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Callback(c) if c.rect == right_exposed)).count(),
            1
        );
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
        for height in 1usize..=20 {
            for y0 in 0..height {
                for y1 in y0 + 1..=height {
                    for halo in [0usize, 1, 3, 9, MAX_RADIUS] {
                        let [left, top, width, span] = expand_scissor(
                            [4, y0 as i32, 7, (y1 - y0) as i32],
                            [17, height as i32], 0, halo.min(height) as i32,
                        );
                        assert_eq!((left, width), (4, 7));
                        assert_eq!(top as usize, y0.saturating_sub(halo));
                        assert_eq!((top + span) as usize, (y1 + halo).min(height));
                    }
                }
            }
        }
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

#[test]
fn w94_b6_background_glass_footer_band_is_disjoint_and_never_double_darkens() {
    let full = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1920.0, 1080.0));
    let drawer = Rect::from_min_max(egui::pos2(0.0, 57.0), egui::pos2(1920.0, 1022.0));
    let band = background_glass_footer_band(drawer, full);
    assert_eq!(band, Rect::from_min_max(egui::pos2(0.0, 1022.0), egui::pos2(1920.0, 1080.0)));
    assert!(!band.intersect(drawer).is_positive(), "footer band must be disjoint from drawer_bounds");
    assert_eq!(background_glass_footer_band(full, full), Rect::NOTHING);
    assert_eq!(background_glass_footer_band(Rect::NOTHING, full), Rect::NOTHING);

    let ctx = egui::Context::default();
    for (extent, expected) in [(0.0, None), (0.5, Some(89)), (1.0, Some(179)), (f32::NAN, None)] {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            paint_background_glass_footer_dim(ui.painter(), band, QAM_BACKDROP_DIM, extent);
        });
        out.textures_delta.clear();
        let fills: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.rect == band => Some(r.fill),
            _ => None,
        }).collect();
        assert_eq!(
            fills,
            expected.map(Color32::from_black_alpha).into_iter().collect::<Vec<_>>(),
            "extent={extent}"
        );
    }
}

#[cfg(test)]
#[allow(dead_code, reason = "shared pure-egui QAM painter verified alongside modal backdrop blur on Lane C")]
#[path = "qam/panel_paint.rs"]
mod qam_panel_paint;

#[cfg(test)]
#[allow(dead_code, reason = "shared production Chrome painter verified without raw chrome RGB splicing")]
#[path = "."]
mod shared_chrome {
    use egui::{
        Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke,
        StrokeKind, pos2, vec2,
    };

    #[path = "../steam_skin.rs"]
    mod steam_skin;
    use steam_skin::{SpMetrics, SpPalette, SpTypography};

    #[path = "footer_wash.rs"]
    mod footer_wash;
    use footer_wash::paint_home_footer_wash;

    #[path = "home_scene_paint.rs"]
    mod home_scene_paint;
    use home_scene_paint::enqueue_software_footer as paint_home_footer_backdrop;

    #[path = "detail_body_paint.rs"]
    mod detail_body_paint;

    #[path = "settings_paint.rs"]
    mod settings_paint;

    pub(super) mod primitives {
        use egui::{Color32, CornerRadius, Painter, Rect, pos2};
        include!("chrome_geometry.rs");
    }

    pub(super) mod paint {
        use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, text::LayoutJob};

        pub const MIN_HIT_TARGET_PX: f32 = 44.0;

        pub fn text_width(p: &Painter, text: &str, font: FontId) -> f32 {
            if text.is_empty() {
                return 0.0;
            }
            p.layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum GlyphFamily {
            Xbox,
            Nintendo,
            PlayStation,
            SteamDeck,
            Keyboard,
        }

        pub fn line(
            p: &Painter,
            pos: Pos2,
            align: Align2,
            text: &str,
            font: FontId,
            color: Color32,
            max_width: f32,
        ) -> Rect {
            let mut job = LayoutJob::simple(text.to_owned(), font, color, max_width.max(1.0));
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('\u{2026}');
            let galley = p.layout_job(job);
            let rect = align.anchor_size(pos, galley.size());
            p.galley(rect.min, galley, color);
            rect
        }

        pub fn line_galley(
            p: &Painter,
            pos: Pos2,
            align: Align2,
            _text: &str,
            galley: std::sync::Arc<egui::Galley>,
            color: Color32,
        ) -> Rect {
            let rect = align.anchor_size(pos, galley.size());
            p.galley(rect.min, galley, color);
            rect
        }
    }

    pub(super) mod w {
        use egui::{Color32, FontFamily, FontId, Mesh, Painter, Rect};

        pub fn font(size: f32) -> FontId {
            FontId::proportional(size)
        }
        pub fn font_medium(size: f32) -> FontId {
            FontId::new(size, FontFamily::Name("medium".into()))
        }
        pub fn font_semibold(size: f32) -> FontId {
            FontId::new(size, FontFamily::Name("semibold".into()))
        }
        pub fn font_bold(size: f32) -> FontId {
            FontId::new(size, FontFamily::Name("bold".into()))
        }
        pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
            let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
            let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
            Color32::from_rgba_premultiplied(
                l(a.r(), b.r()),
                l(a.g(), b.g()),
                l(a.b(), b.b()),
                l(a.a(), b.a()),
            )
        }
        pub fn gradient(p: &Painter, rect: Rect, a: Color32, b: Color32, horizontal: bool) {
            let mut mesh = Mesh::default();
            let (c0, c1, c2, c3) = if horizontal { (a, b, b, a) } else { (a, a, b, b) };
            mesh.colored_vertex(rect.left_top(), c0);
            mesh.colored_vertex(rect.right_top(), c1);
            mesh.colored_vertex(rect.right_bottom(), c2);
            mesh.colored_vertex(rect.left_bottom(), c3);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            p.add(mesh);
        }
    }

    pub(super) mod icons {
        pub const QUESTION: &str = "\u{E3E8}";
        pub const CHECK: &str = "\u{E182}";
        pub const SEARCH: &str = "\u{E30C}";
        pub const DOWNLOAD: &str = "\u{E20C}";
        pub const BELL: &str = "\u{E0CE}";
        pub const USER: &str = "\u{E4C2}";
        pub const CONTROLLER: &str = "\u{E26E}";
        pub const GEAR: &str = "\u{E270}";
    }

    pub(super) mod glyphs {
        use super::{
            paint::GlyphFamily,
            primitives::{corner_radius, rect_is_finite, sanitize_scale},
            steam_skin::{SpMetrics, SpPalette, SpTypography},
            w,
        };
        use egui::text::{LayoutJob, TextFormat};
        use egui::{
            Align2, Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke,
            StrokeKind, pos2, vec2,
        };
        use std::sync::Arc;
        include!("glyph_paint.rs");
    }

    use glyphs::{GlyphStyle, SteamGlyph};
    use paint::GlyphFamily;

    include!("chrome_paint.rs");

    /// Paint the real shared production QAM top bar & dynamic bottom footer chrome
    /// (zero external raw RGB splicing, zero wattage on top bar).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_qam_shared_chrome(
        p: &Painter,
        screen: Rect,
        header_h: f32,
        footer_h: f32,
        scale: f32,
        clock_text: &str,
        opaque_bars: bool,
        family: GlyphFamily,
        prompts: &[FooterPrompt<'_>],
    ) {
        let top_appearance = if opaque_bars {
            ChromeAppearance::ordinary_launcher_qam()
        } else {
            ChromeAppearance::ordinary_launcher_main_menu()
        };
        let footer_appearance = ChromeAppearance::ordinary_launcher_qam();
        let top_state = TopBarState {
            bg_opacity: 1.0,
            opaque: opaque_bars,
            page_title: None,
            search_focused: false,
            home_edge_search: false,
            search_placeholder: "",
            download_summary: None,
            download_focused: false,
            unread_notifications: 0,
            bell_focused: false,
            is_recording: false,
            bluetooth_active: false,
            wifi_strength: Some(4),
            battery_percent: Some(100),
            battery_charging: true,
            clock_text,
            avatar_initials: "A",
            presence: UserPresence::Online,
            avatar_focused: false,
            skip_avatar_fill: false,
        };
        let mut layout = compute_top_bar_layout(
            screen,
            scale,
            false,
            false,
            false,
            true,
            top_appearance,
        );
        layout.bar_rect = Rect::from_min_max(screen.min, pos2(screen.right(), screen.top() + header_h));
        paint_top_bar_with_home_marks(
            &p.with_clip_rect(layout.bar_rect),
            &layout,
            &top_state,
            top_appearance,
            None,
        );
        let footer = Rect::from_min_max(
            pos2(screen.left(), screen.bottom() - footer_h),
            screen.max,
        );
        // When `!opaque_bars`, `<BackgroundGlass>` (`blur + rgba(0,0,0,0.70/0.85)`) already
        // dimmed the underlying semi-transparent footer band, so avoid laying down a second
        // `0.50` veil or opaque `#000000` cutoff behind the footer prompts.
        let footer_material: Option<fn(&Painter, Rect)> = (!opaque_bars).then_some(|_, _| {});
        let _ = paint_footer_chrome_with_material(
            &p.with_clip_rect(footer),
            footer,
            prompts,
            family,
            scale,
            opaque_bars,
            false,
            footer_appearance,
            footer_material,
        );
    }

    /// Paint the Home lower reflection wash + snapped 1px `.BasicFooter` top hairline
    /// used beneath `<BackgroundGlass>` in translucent overlay footer verification.
    pub(super) fn paint_home_footer_wash_underlay(p: &Painter, footer_band: Rect) {
        paint_home_footer_wash(&p.with_clip_rect(footer_band), footer_band);
    }

    pub(super) fn paint_unified_footer_hairline(p: &Painter, footer_band: Rect) {
        let dpr = p.ctx().pixels_per_point();
        let snapped_top = if dpr.is_finite() && dpr > 1.0 {
            (footer_band.top() * dpr - 1e-4).ceil() / dpr
        } else {
            footer_band.top()
        };
        let hairline_h = if dpr.is_finite() && dpr > 0.0 {
            1.0 / dpr
        } else {
            1.0
        };
        let hairline_rect = Rect::from_min_max(
            pos2(footer_band.left(), snapped_top.min(footer_band.bottom())),
            pos2(footer_band.right(), (snapped_top + hairline_h).min(footer_band.bottom())),
        );
        primitives::sp_footer_hairline(
            &p.with_clip_rect(hairline_rect),
            hairline_rect,
            SpPalette::FOOTER_TOP_HAIRLINE,
        );
    }
}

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

    // 1. Always-on fast in-memory shared Chrome + QA113 blur + QAM overlay verification
    //    (zero external raw RGB splicing; directly exercises production `chrome_paint.rs`).
    let make_default_fonts = || {
        let mut fonts = FontDefinitions::default();
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        fonts.families.insert(FontFamily::Name("medium".into()), fallback.clone());
        fonts.families.insert(FontFamily::Name("semibold".into()), fallback.clone());
        fonts.families.insert(FontFamily::Name("bold".into()), fallback);
        fonts
    };
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(W as f32 / DPR, H as f32 / DPR));
    let ctx = egui::Context::default();
    ctx.set_fonts(make_default_fonts());
    let mut inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
    inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
    let st = make_qs(true, false);
    let controller_prompts = [
        shared_chrome::FooterPrompt {
            glyph: shared_chrome::glyphs::SteamGlyph::Steam,
            label: "Menu",
            align_left: true,
            flashed: false,
            hint_index: 0,
        },
        shared_chrome::FooterPrompt {
            glyph: shared_chrome::glyphs::SteamGlyph::FaceConfirm,
            label: "Select",
            align_left: false,
            flashed: false,
            hint_index: 1,
        },
        shared_chrome::FooterPrompt {
            glyph: shared_chrome::glyphs::SteamGlyph::FaceBack,
            label: "Back",
            align_left: false,
            flashed: false,
            hint_index: 2,
        },
    ];
    let mut out = ctx.run_ui(inp.clone(), |ui| {
        let geom = qam_panel_paint::compute_steam_qam_layout(screen, st.header_h, st.footer_h, 1.0, st.extent, st.is_ingame);
        paint_launcher_qam_backdrop(ui.painter(), geom.bounds, geom.panel_rect.left(), 1.0, st.extent, |b| Some(Arc::new(b)));
        let res = qam_panel_paint::paint_qam_overlay(ui.painter(), screen, 1.0, &st);
        shared_chrome::paint_qam_shared_chrome(
            ui.painter(),
            screen,
            st.header_h,
            st.footer_h,
            1.0,
            "2:50 AM",
            true,
            shared_chrome::paint::GlyphFamily::Xbox,
            &controller_prompts,
        );
        assert_eq!(res.visible_rows, 8);
        assert_eq!(res.withheld_clipped_rows, 0);
    });
    // Verify top bar has zero wattage strings and dynamic controller footer never hardcodes STEAM pill for Xbox.
    for entry in &out.shapes {
        if let egui::Shape::Text(t) = &entry.shape {
            let txt = t.galley.text();
            if t.pos.y < st.header_h {
                assert!(!txt.contains('W') && !txt.contains("°C"), "top bar leaked wattage: {txt:?}");
            }
            if t.pos.y > screen.bottom() - st.footer_h {
                assert_ne!(txt, "STEAM", "Xbox footer must not hardcode STEAM pill");
            }
        }
    }
    // Tessellate & rasterize frame 1 BEFORE testing additional controller families on fresh contexts.
    let atlas = Atlas::from_delta(&mut out.textures_delta);
    let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
    let mut rgba = vec![14u8; W * H * 4];
    for p in rgba.chunks_exact_mut(4) { p[3] = 255; }
    rasterize(&mut rgba, &prims, &atlas, DPR);
    let px = |x: usize, y: usize| [rgba[(y * W + x) * 4], rgba[(y * W + x) * 4 + 1], rgba[(y * W + x) * 4 + 2]];
    // Shared top bar & bottom bar must paint opaque #000000 QAM chrome (zero external RGB splice).
    assert_eq!(px(100, 20), [0, 0, 0]);
    assert_eq!(px(960, 1055), [0, 0, 0]);
    assert_eq!(px(1700, 980), [14, 20, 27]);
    // Crisp 1 CSS px separator below 飞行模式 (y=590..=591) must be visibly painted (~[39,44,50]), never clipped off.
    let sep = (590..=591).map(|y| px(1700, y)).max_by_key(|c| c[0]).unwrap();
    assert!(sep[0] >= 35 && sep[0] <= 44, "unclipped separator expected at y=590..=591, got {sep:?}");

    // Verify dynamic controller glyph switching across SteamDeck / Xbox / PlayStation / Keyboard.
    let kb_test_prompts = [
        shared_chrome::FooterPrompt {
            glyph: shared_chrome::glyphs::SteamGlyph::KeyCap("Shift+Tab"),
            label: "Menu",
            align_left: true,
            flashed: false,
            hint_index: 0,
        },
        shared_chrome::FooterPrompt {
            glyph: shared_chrome::glyphs::SteamGlyph::KeyCap("Enter"),
            label: "Select",
            align_left: false,
            flashed: false,
            hint_index: 1,
        },
        shared_chrome::FooterPrompt {
            glyph: shared_chrome::glyphs::SteamGlyph::KeyCap("Esc"),
            label: "Back",
            align_left: false,
            flashed: false,
            hint_index: 2,
        },
    ];
    let mut footer_signatures = Vec::new();
    for family in [
        shared_chrome::paint::GlyphFamily::SteamDeck,
        shared_chrome::paint::GlyphFamily::Xbox,
        shared_chrome::paint::GlyphFamily::PlayStation,
        shared_chrome::paint::GlyphFamily::Keyboard,
    ] {
        let fam_ctx = egui::Context::default();
        fam_ctx.set_fonts(make_default_fonts());
        let prompts_for_family = if family == shared_chrome::paint::GlyphFamily::Keyboard {
            &kb_test_prompts[..]
        } else {
            &controller_prompts[..]
        };
        let mut f_out = fam_ctx.run_ui(inp.clone(), |ui| {
            shared_chrome::paint_qam_shared_chrome(
                ui.painter(),
                screen,
                st.header_h,
                st.footer_h,
                1.0,
                "2:50 AM",
                true,
                family,
                prompts_for_family,
            );
        });
        f_out.textures_delta.clear();
        assert!(f_out.shapes.len() > 10, "empty shared chrome for {family:?}");
        let texts: Vec<String> = f_out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.pos.y > screen.bottom() - st.footer_h => {
                    Some(t.galley.text().to_owned())
                }
                _ => None,
            })
            .collect();
        if family == shared_chrome::paint::GlyphFamily::Xbox {
            assert!(!texts.iter().any(|t| t == "STEAM"), "Xbox must not hardcode STEAM pill: {texts:?}");
        }
        footer_signatures.push((family, texts));
    }
    // SteamDeck, Xbox, PlayStation, and Keyboard must all remain dynamically distinct.
    assert_ne!(footer_signatures[0].1, footer_signatures[1].1, "SteamDeck vs Xbox footer texts must differ");
    assert_ne!(footer_signatures[1].1, footer_signatures[2].1, "Xbox vs PlayStation footer texts must differ");
    assert_ne!(footer_signatures[0].1, footer_signatures[3].1, "SteamDeck vs Keyboard footer texts must differ");

    // 2. Optional Lane C 1920x1080 raw PPM dump when AURORA_QAM_VERIFY_OUT_DIR is set.
    //    Uses 100% real shared production painters (`chrome_paint.rs`, `modal_backdrop_paint.rs`, `panel_paint.rs`)
    //    with zero external raw RGB or golden PNG splicing.
    if let Ok(out_dir) = std::env::var("AURORA_QAM_VERIFY_OUT_DIR") {
        let out_dir = std::path::PathBuf::from(out_dir);
        std::fs::create_dir_all(&out_dir).expect("create QAM verify out dir");

        const INTER_REG: &[u8] = include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Regular.ttf");
        const INTER_MED: &[u8] = include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Medium.ttf");
        const INTER_SEMI: &[u8] = include_bytes!("../../../../../crates/ui/assets/fonts/Inter-SemiBold.ttf");
        const INTER_BOLD: &[u8] = include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Bold.ttf");
        const PHOSPHOR: &[u8] = include_bytes!("../../../../../crates/ui/assets/Phosphor.ttf");

        // Match production Linux Odin 3 SmoothHinting (`crates/ui/src/theme.rs:548-552`).
        let text_tweak = egui::epaint::text::FontTweak {
            hinting: Some(true),
            hinting_target: egui::epaint::text::HintingTarget::Smooth(
                egui::epaint::text::SmoothHinting {
                    light: true,
                    symmetric_rendering: true,
                    preserve_linear_metrics: true,
                },
            ),
            ..Default::default()
        };
        let mut defs = FontDefinitions::default();
        for (name, bytes) in [
            ("inter-reg", INTER_REG),
            ("inter-med", INTER_MED),
            ("inter-semi", INTER_SEMI),
            ("inter-bold", INTER_BOLD),
        ] {
            defs.font_data.insert(
                name.to_owned(),
                FontData::from_static(bytes).tweak(text_tweak.clone()).into(),
            );
        }
        defs.font_data.insert(
            "phosphor".to_owned(),
            FontData::from_static(PHOSPHOR)
                .tweak(egui::epaint::text::FontTweak {
                    hinting: Some(false),
                    ..Default::default()
                })
                .into(),
        );
        for (key, path) in [
            ("cjk-reg", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Regular.ttc"),
            ("cjk-med", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Medium.ttc"),
            ("cjk-bold", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Bold.ttc"),
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                let mut fd = FontData::from_owned(bytes).tweak(text_tweak.clone());
                fd.index = 2; // Simplified Chinese face (matching fixture.rs)
                defs.font_data.insert(key.to_owned(), fd.into());
            }
        }
        let has_cjk = defs.font_data.contains_key("cjk-reg");
        let has_cjk_bold = defs.font_data.contains_key("cjk-bold");
        let mut reg_fam = vec!["inter-reg".to_owned(), "phosphor".to_owned()];
        if has_cjk {
            reg_fam.push("cjk-reg".to_owned());
        }
        defs.families.insert(FontFamily::Proportional, reg_fam.clone());
        defs.families.insert(FontFamily::Monospace, vec!["inter-reg".to_owned()]);
        let mut med_fam = vec!["inter-med".to_owned(), "phosphor".to_owned()];
        if defs.font_data.contains_key("cjk-med") {
            med_fam.push("cjk-med".to_owned());
        }
        med_fam.extend(reg_fam.iter().cloned());
        defs.families.insert(FontFamily::Name("medium".into()), med_fam);
        // Linux fontconfig maps CSS `fontWeight: 600` (SemiBold) on NotoSansCJK to Bold.
        let mut semi_fam = vec!["inter-semi".to_owned(), "phosphor".to_owned()];
        if has_cjk_bold {
            semi_fam.push("cjk-bold".to_owned());
        }
        semi_fam.extend(reg_fam.iter().cloned());
        defs.families.insert(FontFamily::Name("semibold".into()), semi_fam);
        let mut bold_fam = vec!["inter-bold".to_owned(), "phosphor".to_owned()];
        if has_cjk_bold {
            bold_fam.push("cjk-bold".to_owned());
        }
        bold_fam.extend(reg_fam);
        defs.families.insert(FontFamily::Name("bold".into()), bold_fam);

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
        let mut home_rgba = load_raw_rgb(&out_dir.join("_home_underlay.rgb"))
            .unwrap_or_else(|| vec![14u8; W * H * 4]);
        let had_underlay = out_dir.join("_home_underlay.rgb").is_file();
        if had_underlay {
            // Production renders `<Header>` and `<BasicFooter>` ONCE above `<BackgroundGlass>`.
            // `_home_underlay.rgb` is captured from `home-recents-textured.png` with Home's own
            // top-bar marks (search `🔍` at x=1441..1462, gear at x=1493..1516, avatar at
            // x=1848..1893) and controller footer prompts baked in. Strip those baked Home chrome
            // overlays from clean same-row underlay pixels so overlaid QAM/Dropdown top bars never
            // show a ghost double `🔍` and translucent footers never leak ghost Home prompts.
            for y in 0..57usize {
                for &(x0, x1) in &[(1436usize, 1524usize), (1844usize, 1900usize)] {
                    for x in x0..x1 {
                        let src = (y * W + (x - 96)) * 4;
                        let dst = (y * W + x) * 4;
                        let px = [
                            home_rgba[src],
                            home_rgba[src + 1],
                            home_rgba[src + 2],
                            home_rgba[src + 3],
                        ];
                        home_rgba[dst..dst + 4].copy_from_slice(&px);
                    }
                }
            }
            for y in 1022..H {
                for x in 0..W {
                    let src = (1020 * W + x) * 4;
                    let dst = (y * W + x) * 4;
                    // Home `.BasicFooter` applies 50% dim over clean `#0e141b` lower canvas
                    // before `paint_home_footer_wash` adds the lower reflection wash.
                    home_rgba[dst] = home_rgba[src] / 2;
                    home_rgba[dst + 1] = home_rgba[src + 1] / 2;
                    home_rgba[dst + 2] = home_rgba[src + 2] / 2;
                    home_rgba[dst + 3] = 255;
                }
            }
        }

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

        let kb_prompts = [
            shared_chrome::FooterPrompt {
                glyph: shared_chrome::glyphs::SteamGlyph::KeyCap("Shift"),
                label: "+",
                align_left: true,
                flashed: false,
                hint_index: 0,
            },
            shared_chrome::FooterPrompt {
                glyph: shared_chrome::glyphs::SteamGlyph::KeyCap("Tab"),
                label: "菜单",
                align_left: true,
                flashed: false,
                hint_index: 1,
            },
            shared_chrome::FooterPrompt {
                glyph: shared_chrome::glyphs::SteamGlyph::KeyCap("Enter"),
                label: "选择",
                align_left: false,
                flashed: false,
                hint_index: 2,
            },
            shared_chrome::FooterPrompt {
                glyph: shared_chrome::glyphs::SteamGlyph::KeyCap("Esc"),
                label: "返回",
                align_left: false,
                flashed: false,
                hint_index: 3,
            },
        ];

        let write_ppm = |path: &std::path::Path, rgba: &[u8]| {
            let mut buf = Vec::with_capacity(20 + W * H * 3);
            buf.extend_from_slice(format!("P6\n{W} {H}\n255\n").as_bytes());
            for px in rgba.chunks_exact(4) {
                buf.extend_from_slice(&px[..3]);
            }
            std::fs::write(path, buf).expect("write verify PPM");
        };

        // Unified `.BasicFooter` height (`41.5 CSS px`, snapped top at `y = 1022` on 1080p)
        // matching `chrome_paint::standard_launcher_footer_height` and SteamOS goldens.
        let basic_footer_top = (screen.bottom() - 41.5_f32).max(40.0);
        let basic_footer_snapped_top = ((basic_footer_top * DPR - 1e-4).ceil()) / DPR;
        let basic_footer_band = Rect::from_min_max(
            pos2(screen.left(), basic_footer_snapped_top),
            screen.max,
        );
        let mut prev_tab_l1428: Option<Vec<u8>> = None;
        let mut prev_tab_foot57: Option<Vec<u8>> = None;

        for (name, clock_text, st) in [
            ("qam-quick-settings-default", "2:50 AM", make_qs(true, false)),
            ("qam-quick-settings-top", "12:25 PM", make_qs(false, true)),
            ("qam-performance-default", "2:51 AM", perf_default),
            ("qam-performance-basic-view", "2:51 AM", perf_basic),
            ("qam-performance-scrolled-bottom", "2:51 AM", perf_scrolled),
            ("qam-soundtrack-default", "2:51 AM", soundtrack),
            ("qam-help-default", "2:51 AM", help),
            ("qam-notifications-preview", "2:50 AM", notifications),
            ("qam-plugins-preview", "2:50 AM", plugins),
        ] {
            let mut frame = home_rgba.clone();
            let verify_ctx = egui::Context::default();
            // Match production Linux Odin 3 text transfer (`crates/ui/src/theme.rs`).
            verify_ctx.global_style_mut(|style| {
                style.visuals.text_options.color_transfer_function =
                    egui::epaint::FontColorTransferFunction::Gamma(0.75);
            });
            verify_ctx.set_fonts(defs.clone());
            let mut v_inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            v_inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
            let mut v_out = verify_ctx.run_ui(v_inp, |ui| {
                let geom = qam_panel_paint::compute_steam_qam_layout(screen, st.header_h, st.footer_h, 1.0, st.extent, st.is_ingame);
                // Keep `<BackgroundGlass>` disjoint across body (`y=40..basic_footer_snapped_top`)
                // and `basic_footer_band` (`y=basic_footer_snapped_top..screen.bottom()`) so
                // neither region is ever double-darkened, while preserving 0/255 cross-tab invariance.
                let body_glass_bounds = Rect::from_min_max(
                    geom.bounds.min,
                    pos2(geom.bounds.right(), basic_footer_snapped_top.min(geom.bounds.bottom())),
                );
                paint_launcher_qam_backdrop(ui.painter(), body_glass_bounds, geom.panel_rect.left(), 1.0, st.extent, |b| Some(Arc::new(b)));
                shared_chrome::paint_home_footer_wash_underlay(ui.painter(), basic_footer_band);
                paint_background_glass_footer_dim(ui.painter(), basic_footer_band, QAM_BACKDROP_DIM, st.extent);
                shared_chrome::paint_unified_footer_hairline(ui.painter(), basic_footer_band);
                let _ = qam_panel_paint::paint_qam_overlay(ui.painter(), screen, 1.0, &st);
                shared_chrome::paint_qam_shared_chrome(
                    ui.painter(),
                    screen,
                    st.header_h,
                    st.footer_h,
                    1.0,
                    clock_text,
                    false,
                    shared_chrome::paint::GlyphFamily::Keyboard,
                    &kb_prompts,
                );
            });
            let atl = Atlas::from_delta(&mut v_out.textures_delta);
            let pr = verify_ctx.tessellate(v_out.shapes, v_out.pixels_per_point);
            rasterize(&mut frame, &pr, &atl, DPR);
            if had_underlay {
                // Verify zero ghost double `🔍` in `y=10..48, x=1438..1468`.
                let ghost_max = (10..48usize)
                    .flat_map(|y| (1438..1468usize).map(move |x| (y * W + x) * 4))
                    .map(|off| frame[off].max(frame[off + 1]).max(frame[off + 2]))
                    .max()
                    .unwrap_or(0);
                assert!(ghost_max <= 25, "{name}: ghost search icon leaked in top bar (max={ghost_max})");
                // Verify semi-transparent footer wash is active (not opaque `#000000`).
                let mid_b = frame[(1050 * W + 960) * 4 + 2];
                assert!(mid_b >= 10, "{name}: QAM footer collapsed to opaque black (b={mid_b})");
            }
            // Verify 0/255 bit-identical `L1428` blur and `foot57` wash across ALL 9 QAM tabs
            // including Notifications & Plugins/Decky.
            let mut l1428 = Vec::with_capacity(1428 * (1022 - 57) * 3);
            for y in 57..1022usize {
                for x in 0..1428usize {
                    let off = (y * W + x) * 4;
                    l1428.extend_from_slice(&frame[off..off + 3]);
                }
            }
            if let Some(prev) = &prev_tab_l1428 {
                assert_eq!(&l1428, prev, "{name}: L1428 BackgroundGlass diverged from other QAM tabs");
            } else {
                prev_tab_l1428 = Some(l1428);
            }
            let mut foot57 = Vec::with_capacity((1400 - 400) * (H - 1025) * 3);
            for y in 1025..H {
                for x in 400..1400usize {
                    let off = (y * W + x) * 4;
                    foot57.extend_from_slice(&frame[off..off + 3]);
                }
            }
            if let Some(prev) = &prev_tab_foot57 {
                assert_eq!(&foot57, prev, "{name}: foot57 wash diverged from other QAM tabs");
            } else {
                prev_tab_foot57 = Some(foot57);
            }
            write_ppm(&out_dir.join(format!("{name}.ppm")), &frame);
        }

        // Also render centered performance-profile-dropdown overlay matching qam.performance-profile-dropdown.default.png.
        {
            let mut frame = home_rgba;
            let verify_ctx = egui::Context::default();
            verify_ctx.global_style_mut(|style| {
                style.visuals.text_options.color_transfer_function =
                    egui::epaint::FontColorTransferFunction::Gamma(0.75);
            });
            verify_ctx.set_fonts(defs);
            let mut v_inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            v_inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
            let mut v_out = verify_ctx.run_ui(v_inp, |ui| {
                let bounds = Rect::from_min_max(pos2(0.0, 40.0), pos2(screen.right(), basic_footer_snapped_top));
                paint_power_backdrop(ui.painter(), bounds, 1.0, 1.0, |b| Some(Arc::new(b)));
                shared_chrome::paint_home_footer_wash_underlay(ui.painter(), basic_footer_band);
                paint_background_glass_footer_dim(ui.painter(), basic_footer_band, D01_DIM, 1.0);
                shared_chrome::paint_unified_footer_hairline(ui.painter(), basic_footer_band);
                let _ = qam_panel_paint::paint_qam_dropdown_overlay(
                    ui.painter(),
                    bounds,
                    &["节能", "均衡", "性能", "取消"],
                    1,
                    false,
                    1.0,
                );
                shared_chrome::paint_qam_shared_chrome(
                    ui.painter(),
                    screen,
                    40.0,
                    39.0,
                    1.0,
                    "2:51 AM",
                    false,
                    shared_chrome::paint::GlyphFamily::Keyboard,
                    &kb_prompts,
                );
            });
            let atl = Atlas::from_delta(&mut v_out.textures_delta);
            let pr = verify_ctx.tessellate(v_out.shapes, v_out.pixels_per_point);
            rasterize(&mut frame, &pr, &atl, DPR);
            write_ppm(&out_dir.join("qam-performance-profile-dropdown.ppm"), &frame);
        }
    }
}
