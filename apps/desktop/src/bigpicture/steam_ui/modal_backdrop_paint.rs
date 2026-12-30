//! Same-frame overlay backdrop sampling for D01 Power and launcher QAM.
//! The renderer supplies a callback for its actual composited pixels. No saved
//! image, previous frame or reference PNG is ever an input to this effect.
use egui::{Color32, Painter, Rect};
use std::{any::Any, sync::{Arc, Weak}};

pub(crate) const D01_DIM: f32 = 0.85;
const D01_BLUR_CSS_PX: f32 = 3.0;
/// Verified SteamOS `<BackgroundGlass>` `.darkblur` dim factor (`rgba(0,0,0,0.70)`).
pub(crate) const BACKGROUND_GLASS_DIM: f32 = 0.70;
/// SteamOS idle launcher `<BackgroundGlass>` `.Blur` uses `blur(8px)` on
/// BOTH side drawers. CSS pixels become point sigma once at the paint scale;
/// the actual Glow/CPU kernel then multiplies once by the physical DPR.
/// QA109/113's six-CSS-pixel QAM-only calibration is historical, not a
/// second production token: same-background official Guide/QAM pixels agree.
pub(crate) const BACKGROUND_GLASS_BLUR_CSS_PX: f32 = 8.0;
// Keep the larger halo budget for launcher side drawers on high-DPI surfaces.
const BASE_RADIUS: usize = 48;
// Keep the software kernel bounded by the same paired-tap capacity as Glow.
pub(crate) const MAX_PAIRS: usize = 49;
const MAX_RADIUS: usize = (MAX_PAIRS - 1) * 2;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BackdropBlur {
    sigma_points: f32,
    launcher_qam: bool,
    preserve_destination_alpha: bool,
}

impl BackdropBlur {
    pub(crate) fn sigma_points(self) -> f32 { self.sigma_points }

    /// Admission for native callbacks without constructing Gaussian weights
    /// in the UI pass. The renderer still validates its actual mapping.
    pub(crate) fn supports_ppp(self, ppp: f32) -> bool {
        let limit = if self.launcher_qam { MAX_RADIUS } else { BASE_RADIUS };
        BlurKernel::validated_sigma(self.sigma_points, ppp, limit).is_some()
    }

    pub(crate) fn kernel(self, pixels_per_point: f32) -> Option<BlurKernel> {
        let sigma_points = self.sigma_points();
        let mut kernel = if self.launcher_qam {
            BlurKernel::launcher_qam(sigma_points, pixels_per_point)
        } else {
            BlurKernel::new(sigma_points, pixels_per_point)
        }?;
        // The draw-buffer capture compatibility is independent of the
        // compositor alpha policy, including the ordinary-sized D01 dialog.
        kernel.preserve_destination_alpha = self.preserve_destination_alpha;
        Some(kernel)
    }
}

pub(crate) fn paint_power_backdrop(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    let _ = paint_dimmed_backdrop(painter, rect, points_per_css_px, extent, D01_DIM, D01_BLUR_CSS_PX, false, None, callback);
}

type DrawCallback = dyn Any + Send + Sync;

#[derive(Clone)]
struct BackdropShapes {
    // Weak because the native callback may hold the context itself. Never
    // keep a strong callback in context data across passes.
    marker: Option<(egui::layers::ShapeIdx, Weak<DrawCallback>)>,
    veil: egui::layers::ShapeIdx,
}

#[derive(Clone)]
struct RootDialogVeil {
    frame: u64,
    pass: u64,
    rect: Rect,
    layer: egui::LayerId,
    shapes: BackdropShapes,
}

fn root_dialog_veil_alive(ctx: &egui::Context, receipt: &RootDialogVeil) -> bool {
    ctx.graphics(|g| g.get(receipt.layer).and_then(|list|
        list.all_entries().nth(receipt.shapes.veil.0)).is_some_and(|entry| {
        matches!(&entry.shape, egui::Shape::Rect(r)
            if r.rect == receipt.rect && r.fill.r() == 0 && r.fill.g() == 0
                && r.fill.b() == 0 && r.fill.a() > 0)
    }))
}

/// A replaced shape is not evidence that a veil is still displayed. Retire
/// only our own surviving callback, not a shape merely at the same index.
fn retire_root_dialog_marker(ctx: &egui::Context, receipt: &RootDialogVeil) {
    if let Some((index, callback)) = &receipt.shapes.marker
        && let Some(callback) = callback.upgrade()
    {
        ctx.graphics_mut(|g| {
            let list = g.entry(receipt.layer);
            let same = list.all_entries().nth(index.0).is_some_and(|entry|
                matches!(&entry.shape, egui::Shape::Callback(mark)
                    if mark.rect == receipt.rect && Arc::ptr_eq(&mark.callback, &callback)));
            if same {
                list.mutate_shape(*index, |entry| entry.shape = egui::Shape::Noop);
            }
        });
    }
}

/// D01 dialog has the same verified dim and narrow Gaussian as Power; its
/// existing root Glow transport retains the window's destination alpha.
pub(crate) fn paint_dialog_backdrop(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    let ctx = painter.ctx();
    let e = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
    // Only ordinary visible full ROOT dialogs participate. Cropped/child
    // dialogs, Power and explicit reserved QAM slots keep their own policy.
    let full_root = ctx.viewport_id() == egui::ViewportId::ROOT
        && rect.is_finite() && rect.is_positive()
        && (rect == ctx.content_rect() || rect == ctx.input(|i| i.viewport_rect()))
        && painter.clip_rect().contains_rect(rect) && painter.opacity().is_finite()
        && painter.opacity() > 0.0 && (255.0 * D01_DIM * e).round() > 0.0;
    if !full_root {
        paint_dialog_backdrop_at(painter, rect, points_per_css_px, extent, None, callback);
        return;
    }
    let key = egui::Id::unique(("ordinary-root-d01-veil", ctx.viewport_id()));
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    if let Some(prior) = ctx.data(|d| d.get_temp::<RootDialogVeil>(key))
        && prior.frame == frame && prior.pass == pass
    {
        if root_dialog_veil_alive(ctx, &prior) {
            // A changed aperture is replanned on the next actual layout
            // pass; don't stack opacity or schedule a perpetual repaint
            // when the viewport and safe content area differ.
            // A faded first veil is also a real claim: adding a fresh
            // blur above it would sample already dimmed content.
            return;
        }
        retire_root_dialog_marker(ctx, &prior);
    }

    if let Some(shapes) = paint_dimmed_backdrop(painter, rect, points_per_css_px, extent,
        D01_DIM, D01_BLUR_CSS_PX, true, None, callback)
    {
        ctx.data_mut(|d| d.insert_temp(key, RootDialogVeil {
            frame, pass, rect, layer: painter.layer_id(), shapes,
        }));
    }
}

pub(crate) fn paint_dialog_backdrop_at(
    painter: &Painter, rect: Rect, points_per_css_px: f32, extent: f32,
    slots: Option<[egui::layers::ShapeIdx; 2]>,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    let _ = paint_dimmed_backdrop(painter, rect, points_per_css_px, extent, D01_DIM, D01_BLUR_CSS_PX, true, slots, callback);
}

fn paint_dimmed_backdrop(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    dim: f32,
    blur_css_px: f32,
    preserve_destination_alpha: bool,
    slots: Option<[egui::layers::ShapeIdx; 2]>,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) -> Option<BackdropShapes> {
    // Slot ownership is established by the caller. Replacing a submission
    // must retire both old entries even if the new clip, extent or kernel
    // cannot emit. In particular a dim-only fallback cannot leave old blur.
    if let Some(slots) = slots {
        for slot in slots { painter.set(slot, egui::Shape::Noop); }
    }
    let rect = rect.intersect(painter.clip_rect());
    if !rect.is_finite() || !rect.is_positive() {
        return None;
    }
    // Preserve the previous D01 dim fallback even if animation timing is unavailable.
    let extent = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
    if extent == 0.0 {
        return None;
    }
    let p = painter.with_clip_rect(rect);
    let emit = |index: usize, shape: egui::Shape| {
        if let Some(slots) = slots {
            p.set(slots[index], shape);
            slots[index]
        } else {
            p.add(shape)
        }
    };
    let mut marker = None;
    let sigma_points = blur_css_px * points_per_css_px * extent;
    // Native callbacks do not inherit Painter's opacity. A faded/occluded
    // modal must not blur at full strength while its ordinary veil fades.
    // As for BackgroundGlass, keep only the honest opacity-scaled dim.
    if p.opacity() >= 0.999 && sigma_points.is_finite() && sigma_points > 0.0 {
        if let Some(callback) = callback(BackdropBlur { sigma_points, launcher_qam: false, preserve_destination_alpha }) {
            let weak = Arc::downgrade(&callback);
            marker = Some((emit(0, egui::Shape::Callback(egui::PaintCallback { rect, callback })), weak));
        }
    }
    // Explicit fallback when the renderer cannot sample the current frame.
    let veil = emit(1, egui::Shape::rect_filled(
        rect, 0.0, Color32::from_black_alpha((255.0 * dim * extent).round() as u8),
    ));
    Some(BackdropShapes { marker, veil })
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
        if let Some(callback) = callback(BackdropBlur { sigma_points, launcher_qam: true, preserve_destination_alpha: true }) {
            painter.with_clip_rect(rect).add(egui::PaintCallback { rect, callback });
        }
    }
}

/// Samples only the exposed launcher to the left of the right QAM drawer using
/// the same production `<BackgroundGlass>` blur token as the left drawer.
#[cfg(test)]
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
    let exposed = launcher_qam_exposed(bounds, panel_left);
    paint_background_glass_blur(painter, exposed, BACKGROUND_GLASS_BLUR_CSS_PX, scale, extent, callback);
}

fn launcher_qam_exposed(bounds: Rect, panel_left: f32) -> Rect {
    Rect::from_min_max(
        bounds.min,
        egui::pos2(panel_left.min(bounds.right()), bounds.bottom()),
    )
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
    let mut callback = Some(callback);
    paint_launcher_qam_backdrop_with_footer(
        painter, bounds, panel_left, Rect::NOTHING, scale, extent,
        |_, blur| callback.take().and_then(|callback| callback(blur)),
    );
}

/// Only a full-width launcher aperture on the same root can leave the global
/// translucent footer below it. Never infer a footer from a cropped child.
pub(crate) fn launcher_qam_footer_band(bounds: Rect, root: Rect, clip: Rect) -> Rect {
    if !bounds.is_finite() || !bounds.is_positive() || !root.is_finite()
        || !root.is_positive() || bounds.left() != root.left() || bounds.right() != root.right()
        || bounds.top() < root.top()
    {
        return Rect::NOTHING;
    }
    let band = background_glass_footer_band(bounds, root);
    if band.is_positive() && band.intersect(clip) == band {
        band
    } else {
        Rect::NOTHING
    }
}

/// The optional footer is disjoint from the exposed body. Submit both blur
/// markers before either veil so Glow can source both from the same pre-glass
/// root, including the shared Gaussian halo. Dim-only fallback follows the
/// exact same geometry when the callback is unavailable.
pub(crate) fn paint_launcher_qam_backdrop_with_footer(
    painter: &Painter,
    bounds: Rect,
    panel_left: f32,
    footer: Rect,
    scale: f32,
    extent: f32,
    mut callback: impl FnMut(Rect, BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    if !bounds.is_finite() || !panel_left.is_finite() || !extent.is_finite() {
        return;
    }
    let e = extent.clamp(0.0, 1.0);
    if e <= 0.0 {
        return;
    }
    let body = launcher_qam_exposed(bounds, panel_left);
    // A stale aperture (e.g. while the root is resized) must not lay a
    // second dim/blur over the body. Only its exact disjoint full-width
    // continuation is eligible, whether Glow is available or not.
    let footer = disjoint_launcher_footer(bounds, footer);
    for region in [body, footer] {
        let rect = region.intersect(painter.clip_rect());
        paint_background_glass_blur(painter, rect, BACKGROUND_GLASS_BLUR_CSS_PX, scale, e,
            |blur| callback(rect, blur));
    }
    for region in [body, footer] {
        paint_background_glass_footer_dim(painter, region, QAM_BACKDROP_DIM, e);
    }
}

fn disjoint_launcher_footer(bounds: Rect, footer: Rect) -> Rect {
    if bounds.is_finite() && bounds.is_positive() && footer.is_finite() && footer.is_positive()
        && footer.left() == bounds.left() && footer.right() == bounds.right()
        && footer.top() == bounds.bottom()
    { footer } else { Rect::NOTHING }
}

/// Full-width bottom strip occupied by the semi-transparent global `.BasicFooter`
/// directly below `drawer_bounds` (`drawer_bounds.bottom() .. full_viewport.bottom()`).
/// Returns `Rect::NOTHING` when `drawer_bounds` already reaches `full_viewport.bottom()`.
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

/// A launcher QAM child is painted after the sharp root header and before
/// the footer. Sample the real page and its footer underlay, never re-filter
/// header glyphs. A cropped/unrelated child cannot claim the root scrim.
pub(crate) fn qam_preset_glass_rect(root: Rect, body: Rect, clip: Rect) -> Option<Rect> {
    if !root.is_finite() || !root.is_positive() || !body.is_finite() || !body.is_positive()
        || root.left() != body.left() || root.right() != body.right() || !root.contains_rect(body)
    {
        return None;
    }
    let glass = root.with_min_y(body.top());
    clip.contains_rect(glass).then_some(glass)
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
    // Glow BackgroundGlass keeps the destination/window alpha unchanged.
    pub(crate) preserve_destination_alpha: bool,
}
impl BlurKernel {
    pub fn new(sigma_points: f32, ppp: f32) -> Option<Self> {
        Self::with_radius_limit(sigma_points, ppp, BASE_RADIUS, false)
    }

    pub fn launcher_qam(sigma_points: f32, ppp: f32) -> Option<Self> {
        Self::with_radius_limit(sigma_points, ppp, MAX_RADIUS, true)
    }

    fn validated_sigma(sigma_points: f32, ppp: f32, limit: usize) -> Option<f32> {
        let sigma = sigma_points * ppp;
        if !sigma.is_finite()
            || !ppp.is_finite()
            || ppp <= 0.0
            || sigma < 0.25
            || sigma * 3.0 > limit as f32
        {
            return None;
        }
        Some(sigma)
    }

    fn with_radius_limit(sigma_points: f32, ppp: f32, limit: usize, preserve_destination_alpha: bool) -> Option<Self> {
        let sigma = Self::validated_sigma(sigma_points, ppp, limit)?;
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
        Some(Self { radius, weights, preserve_destination_alpha })
    }
    /// Combine neighboring discrete taps into one bilinear GPU fetch.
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

#[cfg(test)]
mod software {
    use super::{BlurKernel, expand_scissor};
    use egui::Rect;
    include!("modal_backdrop_software.rs");
}
#[cfg(test)]
pub(crate) use software::{blur_rgba8, blur_rgba8_pair};
#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    #[test]
    fn m27a_nested_root_dialog_uses_one_current_veil_and_marker_across_layers_and_resize() {
        use egui::{Id, LayerId, Order, RawInput, Shape, pos2};
        for has_glow in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            for root in [Rect::from_min_max(pos2(0.0, 0.0), pos2(120.0, 90.0)),
                Rect::from_min_max(pos2(0.0, 0.0), pos2(160.0, 100.0))]
            {
                let make = |_: BackdropBlur| -> Option<Arc<DrawCallback>> {
                    has_glow.then(|| Arc::new(()) as Arc<DrawCallback>)
                };
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                    let first = ui.painter().with_clip_rect(root);
                    let second = ui.ctx().layer_painter(LayerId::new(Order::Foreground,
                        Id::new("m27a-child-dialog"))).with_clip_rect(root);
                    paint_dialog_backdrop(&first, root, 1.0, 1.0, make);
                    first.rect_filled(root.shrink(24.0), 0.0, Color32::GREEN);
                    // Only the shared backdrop is deduplicated, not the
                    // foreground card, pointer or focus control.
                    paint_dialog_backdrop(&second, root, 1.25, 1.0, make);
                    second.rect_filled(root.shrink(32.0), 0.0, Color32::BLUE);
                });
                textures.finish(&mut out);
                let dim = Color32::from_black_alpha((255.0 * D01_DIM).round() as u8);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.rect == root && r.fill == dim)).count(), 1);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(m) if m.rect == root)).count(), usize::from(has_glow));
                for color in [Color32::GREEN, Color32::BLUE] {
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == color)));
                }
            }
        }
    }

    #[test]
    fn m27a_nested_faded_parent_keeps_dim_only_without_resampling() {
        use egui::{RawInput, Shape, pos2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let root = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 60.0));
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(root);
            let mut faded = p.clone();
            faded.set_opacity(0.5);
            paint_dialog_backdrop(&faded, root, 1.0, 1.0, |_| {
                panic!("a faded callback must not sample at full strength")
            });
            paint_dialog_backdrop(&p, root, 1.0, 1.0, |_| {
                panic!("a later modal must not sample a dimmed root")
            });
        });
        textures.finish(&mut out);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape, Shape::Rect(r)
            if r.rect == root && r.fill.r() == 0 && r.fill.g() == 0
                && r.fill.b() == 0 && r.fill.a() > 0)).count(), 1);
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Callback(_))));
    }

    #[test]
    fn m27a_retired_root_veil_replaces_its_own_marker_without_hiding_new_dialog() {
        use egui::{RawInput, Shape, pos2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let root = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 60.0));
        let make = |_: BackdropBlur| -> Option<Arc<DrawCallback>> { Some(Arc::new(())) };
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(root);
            paint_dialog_backdrop(&p, root, 1.0, 1.0, make);
            let key = egui::Id::unique(("ordinary-root-d01-veil", ctx.viewport_id()));
            let prior = ctx.data(|d| d.get_temp::<RootDialogVeil>(key)).unwrap();
            // Simulate a same-pass owner withdrawing just its own veil.
            p.set(prior.shapes.veil, Shape::Noop);
            paint_dialog_backdrop(&p, root, 1.0, 1.0, make);
        });
        textures.finish(&mut out);
        let dim = Color32::from_black_alpha((255.0 * D01_DIM).round() as u8);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == root && r.fill == dim)).count(), 1);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Callback(m) if m.rect == root)).count(), 1);
    }

    #[test]
    fn w41_d01_dialog_alpha_policy_matches_its_kernel_without_changing_blur_or_dim() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(60.0, 40.0));
        let mut kernels = Vec::new();
        let dim = Color32::from_black_alpha((255.0 * D01_DIM).round() as u8);
        for dialog in [false, true] {
            let mut kernel = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(rect);
                let save = |blur: BackdropBlur| { kernel = blur.kernel(1.0); None };
                if dialog { paint_dialog_backdrop(&p, rect, 1.0, 1.0, save); }
                else { paint_power_backdrop(&p, rect, 1.0, 1.0, save); }
            });
            textures.finish(&mut out);
            assert_eq!(out.shapes.iter().filter(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.rect == rect && r.fill == dim)).count(), 1);
            kernels.push(kernel.unwrap());
        }
        assert_eq!(kernels[0].radius, kernels[1].radius);
        assert_eq!(kernels[0].weights, kernels[1].weights);
        assert!(!kernels[0].preserve_destination_alpha && kernels[1].preserve_destination_alpha);
        let mut original = vec![0; 12 * 6 * 4];
        for (i, pixel) in original.chunks_exact_mut(4).enumerate() {
            pixel.copy_from_slice(&[70, 90, 110, if i % 12 < 6 { 0 } else { 255 }]);
        }
        let mut power = original.clone();
        let mut dialog = original.clone();
        let sample = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(12.0, 6.0));
        assert!(blur_rgba8(&mut power, 12, 6, sample, &kernels[0]));
        assert!(blur_rgba8(&mut dialog, 12, 6, sample, &kernels[1]));
        assert!(power.chunks_exact(4).zip(dialog.chunks_exact(4)).all(|(a,b)| a[..3] == b[..3]));
        assert!(dialog.chunks_exact(4).zip(original.chunks_exact(4)).all(|(a,b)| a[3] == b[3]));
        assert!(power.chunks_exact(4).zip(original.chunks_exact(4)).any(|(a,b)| a[3] != b[3]));

    }

    #[test]
    fn w41_faded_d01_does_not_emit_unattenuated_callback() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(60.0, 40.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            let mut p = ui.painter().with_clip_rect(rect);
            p.set_opacity(0.5);
            paint_dialog_backdrop(&p, rect, 1.0, 1.0, |_| {
                panic!("callback cannot inherit painter opacity");
            });
        });
        textures.finish(&mut out);
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Callback(_))));
        let dims: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.rect == rect && r.fill.r() == 0 && r.fill.g() == 0
                && r.fill.b() == 0 && r.fill.a() > 0 => Some(r.fill.a()),
            _ => None,
        }).collect();
        assert_eq!(dims.len(), 1);
        assert!(dims[0] < (255.0 * D01_DIM).round() as u8);
    }

    #[test]
    fn unavailable_transport_keeps_a_single_clipped_dim_without_fake_blur() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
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
            textures.finish(&mut out);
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
        let mut textures = FrameTextures::default();
        let bounds = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 80.0));
        let exposed = Rect::from_min_max(bounds.min, egui::pos2(60.0, 80.0));
        for (supported, extent, alpha, sigma) in [
            (true, 1.0, 179, BACKGROUND_GLASS_BLUR_CSS_PX),
            (false, 1.0, 179, BACKGROUND_GLASS_BLUR_CSS_PX),
            (true, 0.5, 89, BACKGROUND_GLASS_BLUR_CSS_PX * 0.5),
        ] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_launcher_qam_backdrop(ui.painter(), bounds, 60.0, 1.0, extent, |blur| {
                    assert_eq!(blur.sigma_points, sigma);
                    assert!(blur.launcher_qam);
                    supported.then(|| Arc::new(blur) as Arc<dyn Any + Send + Sync>)
                });
            });
            textures.finish(&mut out);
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
        textures.finish(&mut menu_out);
        assert_eq!(
            menu_out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Callback(c) if c.rect == right_exposed)).count(),
            1
        );
    }

    #[test]
    fn qam_samples_exposed_launcher_before_foreground() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let bounds = Rect::from_min_max(egui::pos2(0.0, 10.0), egui::pos2(80.0, 50.0));
        let clip = bounds.shrink(2.0);
        let control = Rect::from_min_size(egui::pos2(60.0, 20.0), egui::vec2(9.0, 9.0));
        for (left, extent, supported, expected) in [
            (55.0, 1.0, true, Some(8.0)),
            (62.0, 0.5, true, Some(4.0)),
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
            textures.finish(&mut out);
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
    fn w39_adjacent_footer_must_sample_pre_glass_not_filtered_body() {
        let k = BlurKernel::launcher_qam(2.0, 1.0).unwrap();
        let body = Rect::from_min_max(egui::pos2(8.0, 0.0), egui::pos2(24.0, 16.0));
        let footer = Rect::from_min_max(egui::pos2(0.0, 16.0), egui::pos2(24.0, 24.0));
        assert!(!body.intersect(footer).is_positive());
        let mut raw = vec![0; 24 * 24 * 4];
        for (i, p) in raw.chunks_exact_mut(4).enumerate() {
            let v = if i / 24 < 16 { 255 } else { 0 };
            p.copy_from_slice(&[v, v, v, 255]);
        }
        // Original sequential root copy would read body's already convolved
        // lower rows for its second filter, despite disjoint output scissors.
        let mut serial = raw.clone();
        assert!(blur_rgba8(&mut serial, 24, 24, body, &k));
        let pre_footer = serial.clone();
        assert!(blur_rgba8(&mut serial, 24, 24, footer, &k));
        let mut fresh_footer = raw.clone();
        assert!(blur_rgba8(&mut fresh_footer, 24, 24, footer, &k));
        let seam = (16 * 24 + 18) * 4;
        assert_ne!(serial[seam], fresh_footer[seam], "second read of blurred halo changes RGB despite disjoint writes");
        assert_eq!(&serial[..16 * 24 * 4], &pre_footer[..16 * 24 * 4]);
        assert_eq!(&fresh_footer[..16 * 24 * 4], &raw[..16 * 24 * 4]);
    }

    #[test]
    fn w39_background_glass_software_matches_gl_destination_alpha() {
        let rect = Rect::from_min_max(egui::pos2(2.0, 1.0), egui::pos2(10.0, 5.0));
        let mut source = vec![0u8; 12 * 6 * 4];
        for (i, pixel) in source.chunks_exact_mut(4).enumerate() {
            let x = i % 12;
            let v = if x < 6 { 16 } else { 180 };
            pixel.copy_from_slice(&[v, v, v, (i * 37 % 255) as u8]);
        }
        let mut glass = source.clone();
        let mut generic = source.clone();
        let k = BlurKernel::launcher_qam(2.0, 1.0).unwrap();
        let old = BlurKernel::new(2.0, 1.0).unwrap();
        assert!(blur_rgba8(&mut glass, 12, 6, rect, &k));
        assert!(blur_rgba8(&mut generic, 12, 6, rect, &old));
        let mut alpha_changed = false;
        for ((actual, original), ordinary) in glass.chunks_exact(4).zip(source.chunks_exact(4)).zip(generic.chunks_exact(4)) {
            assert_eq!(actual[3], original[3]);
            assert_eq!(actual[..3], ordinary[..3]);
            alpha_changed |= ordinary[3] != original[3];
        }
        assert!(alpha_changed);
        assert_ne!(glass, source, "RGB blur still real");
    }

    #[test]
    fn w52_m26l_software_pair_uses_one_pre_glass_root_and_rejects_overlap() {
        let (w,h)=(16,12);
        let body=Rect::from_min_max(egui::pos2(3.,1.),egui::pos2(14.,6.));
        let footer=Rect::from_min_max(egui::pos2(0.,6.),egui::pos2(16.,12.));
        let mut source=vec![0u8;w*h*4];
        for (i,p) in source.chunks_exact_mut(4).enumerate(){
            let v=if i/w<6 {0}else{255};
            p.copy_from_slice(&[v,v,v,70+(i%140) as u8]);
        }
        let kernel=BlurKernel::launcher_qam(1.5,1.).unwrap();
        let mut first=source.clone();
        let mut second=source.clone();
        assert!(blur_rgba8(&mut first,w,h,body,&kernel));
        assert!(blur_rgba8(&mut second,w,h,footer,&kernel));
        let mut actual=source.clone();
        assert!(blur_rgba8_pair(&mut actual,w,h,body,footer,&kernel));
        for (i,p) in actual.chunks_exact(4).enumerate(){
            let (x,y)=(i%w,i/w);
            let expected=if y>=6 {&second}else if x>=3&&x<14&&y>=1 {&first}else{&source};
            assert_eq!(p,&expected[i*4..i*4+4]);
            assert_eq!(p[3],source[i*4+3]);
        }
        let mut sequential=first.clone();
        assert!(blur_rgba8(&mut sequential,w,h,footer,&kernel));
        assert_ne!(sequential,actual,"footer halo must not sample filtered body");
        let mut bad=source.clone();
        assert!(!blur_rgba8_pair(&mut bad,w,h,body,footer.with_min_y(5.),&kernel));
        assert_eq!(bad,source);
        assert!(!blur_rgba8_pair(&mut bad,w,h+1,body,footer,&kernel));
        assert_eq!(bad,source);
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
    let marker = BackdropBlur { sigma_points: BACKGROUND_GLASS_BLUR_CSS_PX, launcher_qam: true, preserve_destination_alpha: true };
    // Keep the prior six-CSS-pixel calibration's exact historical evidence;
    // it did not justify a bigger halo or a silently narrower current kernel.
    let historical = BackdropBlur { sigma_points: 6.0, ..marker };
    for (sample, dprs) in [(historical, &[2.0, 2.5, 3.0, 4.0, 5.0][..]),
        (marker, &[1.0, 1.42, 2.0, 2.5, 3.0, 4.0][..])] {
        for &ppp in dprs {
            let k = sample.kernel(ppp).unwrap();
            assert_eq!(k.radius, (3.0 * sample.sigma_points() * ppp).ceil() as usize);
            let sum = k.weights[0] + 2.0 * k.weights[1..=k.radius].iter().sum::<f32>();
            assert!((sum - 1.0).abs() < 2e-6);
            assert!((k.weights[1] / k.weights[0] - (-0.5 / (sample.sigma_points() * ppp).powi(2)).exp()).abs() < 2e-6);
        }
    }
    assert!(BlurKernel::new(8.0, 2.5).is_none());
    assert!(historical.kernel(5.34).is_none());
    assert!(marker.kernel(4.01).is_none() && marker.kernel(5.0).is_none());
    assert!(marker.kernel(5.34).is_none());
    assert!(marker.kernel(f32::NAN).is_none());
}

#[test]
fn qam_qa109_scale_reduces_softening_without_reverting_to_sharp() {
    // The settled QA109 callback logged sigma=11.775922 at ppp=1 for 8 CSS px.
    let scale = 11.775922 / 8.0;
    let old = BlurKernel::launcher_qam(8.0 * scale, 1.0).unwrap();
    let tuned = BlurKernel::launcher_qam(6.0 * scale, 1.0).unwrap();
    let current = BlurKernel::launcher_qam(BACKGROUND_GLASS_BLUR_CSS_PX * scale, 1.0).unwrap();
    assert_eq!((old.radius, tuned.radius), (36, 27));
    assert_eq!(current.radius, old.radius);
    assert_eq!(current.weights, old.weights);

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
    let mut current_frame = source.clone();
    assert!(blur_rgba8(&mut old_frame, SIDE, SIDE, rect, &old));
    assert!(blur_rgba8(&mut tuned_frame, SIDE, SIDE, rect, &tuned));
    assert!(blur_rgba8(&mut current_frame, SIDE, SIDE, rect, &current));
    assert_eq!(current_frame, old_frame, "current common 8 CSS glass at the QA109 scale");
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
    let mut textures = crate::test_textures::FrameTextures::default();
    let bounds = Rect::from_min_max(egui::pos2(0.0, 40.0), egui::pos2(1352.0, 720.0));
    let panel_left = 1004.0;
    let exposed = Rect::from_min_max(bounds.min, egui::pos2(panel_left, bounds.bottom()));
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let p = ui.painter().with_clip_rect(bounds);
        paint_launcher_qam_backdrop(&p, bounds, panel_left, 1.0, 1.0, |blur| {
            // The historical QA113 marker used six; this actual production
            // callback must now carry the common official eight CSS token.
            assert_eq!(blur.sigma_points(), 8.0);
            assert_eq!(blur.sigma_points(), BACKGROUND_GLASS_BLUR_CSS_PX);
            assert!(blur.launcher_qam);
            Some(Arc::new(blur))
        });
    });
    textures.finish(&mut out);
    let cb_idx = out.shapes.iter().position(|s| matches!(&s.shape, egui::Shape::Callback(c) if c.rect == exposed)).unwrap();
    let dim_idx = out.shapes.iter().position(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == exposed && r.fill == Color32::from_black_alpha(179))).unwrap();
    assert!(cb_idx < dim_idx, "Gaussian blur must precede 0.70 dim veil");
}

#[test]
fn launcher_qam_footer_requires_the_uncropped_root_aperture() {
    let root = Rect::from_min_max(egui::pos2(9.0, 5.0), egui::pos2(209.0, 125.0));
    let body = Rect::from_min_max(egui::pos2(9.0, 14.0), egui::pos2(209.0, 110.0));
    let band = Rect::from_min_max(egui::pos2(9.0, 110.0), root.max);
    assert_eq!(launcher_qam_footer_band(body, root, root), band);
    assert!(!body.intersect(band).is_positive());
    assert_eq!(launcher_qam_footer_band(body, root, body), Rect::NOTHING);
    assert_eq!(launcher_qam_footer_band(body.shrink(1.0), root, root), Rect::NOTHING);
    assert_eq!(launcher_qam_footer_band(root, root, root), Rect::NOTHING);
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
    let mut textures = crate::test_textures::FrameTextures::default();
    for (extent, expected) in [(0.0, None), (0.5, Some(89)), (1.0, Some(179)), (f32::NAN, None)] {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            paint_background_glass_footer_dim(ui.painter(), band, QAM_BACKDROP_DIM, extent);
        });
        textures.finish(&mut out);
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
