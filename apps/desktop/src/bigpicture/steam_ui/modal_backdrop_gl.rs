//! Glow transport for the shared, same-frame modal backdrop. The current
//! render pass is copied before the overlay's subsequent veil/card meshes.
//! Unsupported renderers or invalid buffers retain the explicit dim fallback.
use super::modal_backdrop_paint::{self as shared, BackdropBlur, BlurKernel};
use eframe::{
    egui_glow::CallbackFn,
    glow::{self, HasContext},
};
use egui::{Context, Id, PaintCallbackInfo, Painter, Rect, ViewportId};
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

#[derive(Clone, Copy, Debug)]
#[repr(u8)]
enum Pass {
    NoRoot,
    NoGlow,
    Kernel,
    Context,
    Resources,
    WrongTarget,
    Bounds,
    ReadBuffer,
    Texture,
    Copy,
    ColorEncoding,
    Resolve,
    Horizontal,
    Vertical,
    Copied,
    Blitted,
    Mapping,
    SideSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TraceMode {
    Off,
    Branch,
    SampleOnce,
    RoiOnce,
    StagesOnce,
}

fn trace_mode(value: Option<&std::ffi::OsStr>) -> TraceMode {
    match value.and_then(std::ffi::OsStr::to_str) {
        Some("1") => TraceMode::Branch,
        Some("sample-once") => TraceMode::SampleOnce,
        Some("roi-once") => TraceMode::RoiOnce,
        Some("stages-once") => TraceMode::StagesOnce,
        _ => TraceMode::Off,
    }
}

fn qam_trace_mode() -> TraceMode {
    static MODE: OnceLock<TraceMode> = OnceLock::new();
    *MODE.get_or_init(|| trace_mode(std::env::var_os("AURORA_QAM_BACKDROP_TRACE").as_deref()))
}

fn qam_trace(pass: Pass, frame: u64, info: Option<([u32; 2], f32)>) {
    static SEEN: AtomicU32 = AtomicU32::new(0);
    if qam_trace_mode() == TraceMode::Off {
        return;
    }
    let bit = 1 << pass as u8;
    if SEEN.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        if let Some((size, ppp)) = info {
            eprintln!("aurora-qam-backdrop {pass:?} frame={frame} surface={size:?} ppp={ppp}");
        } else {
            eprintln!("aurora-qam-backdrop {pass:?} frame={frame}");
        }
    }
}

// Opt-in, once per process, on the *executed* settled launcher callback.
// No screenshot is retained. The small, interior tile is a local diagnostic
// witness, not the historical pixel-diff ROI or the final veiled frame.
const PROBE_SIDE: i32 = 16;
const PROBE_BYTES: usize = (PROBE_SIDE * PROBE_SIDE * 4) as usize;

#[derive(Default)]
struct FrameProbe {
    tile: Option<[i32; 4]>,
    before: Option<PixelProbe>,
    after: Option<PixelProbe>,
    roi_enabled: bool,
    stages_enabled: bool,
    samples: Option<i32>,
    rois: [RoiEvidence; 2],
}

// Separate fixed physical top-left windows; never rescale or admit a partial
// window/panel pixels to the pre-veil comparison.
const QA_ROIS_TOP: [[i32;4];2] = [[560,530,870,830],[870,530,1180,830]];

#[derive(Default)]
struct RoiEvidence {
    rect: Option<[i32;4]>,
    root: Option<RoiProbe>,
    copied: Option<RoiProbe>,
    root_copy_rgb_mismatches: Option<usize>,
    horizontal: Option<RoiProbe>,
    blurred: Option<RoiProbe>,
}

#[derive(Debug,PartialEq,Eq)]
struct RoiProbe {
    pixels: u32,
    rgb_sum: u64,
    horizontal_rgb_delta: u64,
    vertical_rgb_delta: u64,
}

struct RoiReadback {
    summary: RoiProbe,
    rgba: Vec<u8>,
}

// Aggregate sums and gradient magnitudes can agree for different images.
// Compare the same coordinates exactly, but exclude native window alpha.
fn rgb_mismatched_pixels(root: &[u8], copied: &[u8]) -> Option<usize> {
    if root.is_empty() || root.len() != copied.len() || root.len() % 4 != 0 {
        return None;
    }
    Some(
        root.chunks_exact(4)
            .zip(copied.chunks_exact(4))
            .filter(|(root, copied)| root[..3] != copied[..3])
            .count(),
    )
}

fn qa_roi_gl(surface: [i32;2], write: [i32;4], [l,t,r,b]: [i32;4]) -> Option<[i32;4]> {
    if surface != [1920,1080] || r-l != 310 || b-t != 300
        || l < 0 || t < 0 || r > surface[0] || b > surface[1] { return None; }
    let y = surface[1] - b;
    let [x,bottom,w,h] = write;
    (l >= x && y >= bottom && r <= x.saturating_add(w)
        && surface[1]-t <= bottom.saturating_add(h)).then_some([l,y,r-l,b-t])
}

fn summarize_roi(rgba: &[u8], w: usize, h: usize) -> Option<RoiProbe> {
    if w == 0 || h == 0 || w > 310 || h > 300 || rgba.len() != w*h*4 { return None; }
    let mut out = RoiProbe { pixels:(w*h) as u32, rgb_sum:0,
        horizontal_rgb_delta:0, vertical_rgb_delta:0 };
    for (i,px) in rgba.chunks_exact(4).enumerate() {
        out.rgb_sum += px[..3].iter().map(|&x| u64::from(x)).sum::<u64>();
        let delta = |j| px[..3].iter().zip(&rgba[j..j+3])
            .map(|(&a,&b)| u64::from(a.abs_diff(b))).sum::<u64>();
        if i % w != 0 { out.horizontal_rgb_delta += delta((i-1)*4); }
        if i >= w { out.vertical_rgb_delta += delta((i-w)*4); }
    }
    Some(out)
}

#[derive(Debug, PartialEq, Eq)]
struct PixelProbe {
    horizontal_rgb_delta: u32,
    vertical_rgb_delta: u32,
}

fn claim_probe(mode: TraceMode, steady: bool, claimed: &AtomicBool) -> bool {
    matches!(mode, TraceMode::SampleOnce | TraceMode::RoiOnce | TraceMode::StagesOnce)
        && steady && !claimed.swap(true, Ordering::Relaxed)
}

fn probe_tile([x, y, w, h]: [i32; 4]) -> Option<[i32; 4]> {
    (w >= PROBE_SIDE && h >= PROBE_SIDE).then(|| {
        [x + (w - PROBE_SIDE) / 2, y + (h - PROBE_SIDE) / 2, PROBE_SIDE, PROBE_SIDE]
    })
}

fn summarize_probe(rgba: &[u8; PROBE_BYTES]) -> PixelProbe {
    let mut horizontal = 0;
    let mut vertical = 0;
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        let delta = |j| px[..3].iter().zip(&rgba[j..j + 3])
            .map(|(&a, &b)| u32::from(a.abs_diff(b))).sum::<u32>();
        if i % PROBE_SIDE as usize != 0 {
            horizontal += delta((i - 1) * 4);
        }
        if i >= PROBE_SIDE as usize {
            vertical += delta((i - PROBE_SIDE as usize) * 4);
        }
    }
    PixelProbe { horizontal_rgb_delta: horizontal, vertical_rgb_delta: vertical }
}

#[derive(Clone, Copy)]
enum Surface {
    Power,
    Dialog,
    BackgroundGlass,
}

impl Surface {
    fn qam(self) -> bool {
        matches!(self, Self::BackgroundGlass)
    }
}

#[derive(Debug, PartialEq)]
enum Capture {
    CopyOnly,
    TryCopyThenBlit,
    BlitOnly,
}

// Blit is available on the same GL3/GLES3 path as the existing two-pass
// shader. On ES, a resolve still has to satisfy the driver's format rules.
fn capture_strategy(qam: bool, samples: i32) -> Option<Capture> {
    match (qam, samples > 0) {
        (false, true) => None,
        (false, false) => Some(Capture::CopyOnly),
        (true, true) => Some(Capture::BlitOnly),
        (true, false) => Some(Capture::TryCopyThenBlit),
    }
}

fn root_color_attachment(wanted: u32, embedded: bool) -> u32 {
    if embedded {
        glow::BACK
    } else {
        match wanted {
            glow::FRONT => glow::FRONT_LEFT,
            glow::BACK => glow::BACK_LEFT,
            exact => exact,
        }
    }
}

/// Keep a single display-space brightness mapping across GL Copy, GL Blit, and
/// software blur: reject sRGB default attachments whenever hardware write
/// encoding (GLES3 or desktop `FRAMEBUFFER_SRGB`) or blit linearization would
/// double-encode or shift blurred luminance.
fn root_color_encoding_permits_blur(
    embedded: bool,
    framebuffer_srgb_enabled: bool,
    blitting: bool,
    encoding: Option<u32>,
) -> bool {
    if blitting || embedded || framebuffer_srgb_enabled {
        encoding == Some(glow::LINEAR)
    } else {
        true
    }
}

fn same_draw_read_buffer(draw: u32, read: u32, qam: bool, embedded: bool) -> Option<u32> {
    if draw == glow::NONE {
        return None;
    }
    if draw == read
        || qam
            && (draw == glow::BACK
                || !embedded
                    && matches!(
                        draw,
                        glow::FRONT
                            | glow::FRONT_LEFT
                            | glow::FRONT_RIGHT
                            | glow::BACK_LEFT
                            | glow::BACK_RIGHT
                    ))
    {
        Some(draw)
    } else {
        None
    }
}

#[derive(Default)]
struct Cache {
    owner: usize,
    submitted: Option<(u64, u64)>,
    resources: Option<Resources>,
    failed: bool,
}
type State = Arc<Mutex<Cache>>;
fn key(power: bool) -> Id {
    if power {
        Id::unique("steam-modal-backdrop-gl-cache")
    } else {
        Id::unique("steam-qam-backdrop-gl-cache")
    }
}

/// Owns the root Glow sampler for the app lifetime. Power and the launcher
/// QAM have separate admission keys; the D01 Power opt-in remains unchanged.
pub(crate) struct PowerBackdrop(Option<State>);
impl PowerBackdrop {
    pub(crate) fn new(ctx: &Context, has_glow: bool) -> Self {
        let power = std::env::var_os("AURORA_EXPERIMENTAL_POWER_BACKDROP").as_deref()
            == Some(std::ffi::OsStr::new("1"));
        Self::with_power_opt_in(ctx, has_glow, power)
    }

    // Test the exact renderer admission without changing process environment.
    #[cfg(test)]
    pub(super) fn new_for_power_test(ctx: &Context, has_glow: bool, power: bool) -> Self {
        Self::with_power_opt_in(ctx, has_glow, power)
    }

    fn with_power_opt_in(ctx: &Context, has_glow: bool, power: bool) -> Self {
        // A new renderer admission supersedes both keys even when the
        // replacement cannot use Glow. Delayed callbacks holding the old
        // Arc must fail closed; only its old owner may destroy GL handles.
        if let Some(previous) = ctx.data(|d| d.get_temp::<State>(key(false))) {
            if let Ok(mut old) = previous.lock() {
                old.retire();
            }
        }
        let state = has_glow.then(State::default);
        ctx.data_mut(|d| {
            d.remove::<State>(key(false));
            d.remove::<State>(key(true));
            if let Some(state) = &state {
                d.insert_temp(key(false), state.clone());
                if power {
                    d.insert_temp(key(true), state.clone());
                }
            }
        });
        if state.is_some() {
            install_scratch_retirement(ctx);
        }
        Self(state)
    }

    pub(crate) fn on_exit(&mut self, gl: Option<&glow::Context>) {
        let Some(state) = self.0.take() else { return };
        let Ok(mut cache) = state.lock() else { return };
        cache.retire();
        let Some(resources) = cache.resources.take() else {
            return;
        };
        if let Some(gl) = gl.filter(|gl| *gl as *const _ as usize == cache.owner) {
            // eframe invokes on_exit with this painter context current.
            unsafe { resources.destroy(gl) };
        }
    }
}

// A closed overlay submits no blur callback. Retire its full-surface images
// on the first idle ROOT paint, not on the UI thread or a different GL owner.
// Keep the shader and VAO warm. A newer pass/reopen invalidates delayed work.
fn install_scratch_retirement(ctx: &Context) {
    let hook = Id::unique("steam-glass-retire-idle-scratch");
    if ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(hook), true)) {
        return;
    }
    ctx.on_end_pass("steam-glass-retire-idle-scratch", Arc::new(|ui| {
        let ctx = ui.ctx();
        if ctx.viewport_id() != ViewportId::ROOT || ctx.will_discard() { return; }
        let Some(state) = ctx.data(|d| d.get_temp::<State>(key(false))) else { return };
        let pass = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
        if !state.lock().is_ok_and(|cache| cache.idle_scratch(pass)) { return; }
        let root = ctx.input(|i| i.viewport_rect());
        let Some(expected) = RootCallbackStamp::new(pass.0, pass.1, root, ctx.pixels_per_point()) else { return };
        let ctx = ctx.clone();
        let consumed = AtomicBool::new(false);
        ui.painter().add(egui::PaintCallback {
            rect: root,
            callback: Arc::new(CallbackFn::new(move |info, painter| {
                if !expected.claim(&consumed, ctx.cumulative_frame_nr_for(ViewportId::ROOT),
                    ctx.cumulative_pass_nr_for(ViewportId::ROOT), info.screen_size_px, info.pixels_per_point) { return; }
                let gl = painter.gl().as_ref();
                if let Ok(mut cache) = state.lock() {
                    if cache.owner == gl as *const _ as usize && cache.idle_scratch(pass) {
                        if let Some(r) = cache.resources.as_mut() { unsafe { r.release_targets(gl) }; }
                    }
                }
            })),
        });
    }));
}

pub(crate) fn paint_power_backdrop(
    p: &Painter,
    rect: Rect,
    picture_scale: f32,
    extent: f32,
    _active: bool,
) {
    // As with a centered dialog, the visible material outlives input
    // admission. The shared painter still checks extent, opacity and visibility;
    // the Power-specific renderer opt-in and current ROOT stamp remain required.
    shared::paint_power_backdrop(p, rect, picture_scale, extent, |blur| {
        same_frame_callback(p, Surface::Power, blur, false, None)
    });
}

/// A centered Game Mode dialog is visible before its input is armed. Sample
/// the root once before its veil, using the launcher's existing Glow cache.
/// The separate Power opt-in and QAM diagnostic probes stay surface-specific.
pub(crate) fn paint_dialog_backdrop(p: &Painter, rect: Rect, scale: f32, extent: f32) {
    shared::paint_dialog_backdrop(p, rect, scale, extent, |blur| {
        same_frame_callback(p, Surface::Dialog, blur, false, None)
    });
}

#[derive(Clone, Copy)]
struct PresetGlassSlots {
    pass: u64,
    root: Rect,
    shapes: [egui::layers::ShapeIdx; 2],
}

/// Exact two-shape receipt, including clip and callback Arc identity. Never
/// overwrite an index just because it once belonged to a different shell.
#[derive(Clone)]
struct PresetGlassSubmission {
    pass: u64,
    root: Rect,
    glass: Rect,
    scale_bits: u32,
    opacity_bits: u32,
    reserved: bool,
    slots: [egui::layers::ShapeIdx; 2],
    ink: [PresetSlotInk; 2],
    ticket: Option<shared::RootVeilTicket>,
}

// The merged callback captures Context. Retaining its Arc in a Context
// receipt would form a cycle. Record only the exact permitted slot shapes;
// compare callback geometry and weak identity without retaining the callback.
#[derive(Clone)]
enum PresetSlotShape {
    Plain(egui::Shape),
    Callback { rect: Rect, marker: Weak<dyn std::any::Any + Send + Sync> },
}

#[derive(Clone)]
struct PresetSlotInk {
    clip: Rect,
    shape: PresetSlotShape,
}

impl PresetSlotInk {
    fn capture(entry: &(Rect, egui::Shape)) -> Option<Self> {
        Self::capture_owned(entry, false)
    }

    fn capture_owned((clip, shape): &(Rect, egui::Shape), proven_pair: bool) -> Option<Self> {
        let shape = match shape {
            egui::Shape::Noop | egui::Shape::Rect(_) => PresetSlotShape::Plain(shape.clone()),
            // Composite ink is accepted only after the shared paint ledger
            // has validated this exact current ROOT/layer/slot pair.
            egui::Shape::Vec(_) if proven_pair => PresetSlotShape::Plain(shape.clone()),
            egui::Shape::Callback(mark) => PresetSlotShape::Callback {
                rect: mark.rect, marker: Arc::downgrade(&mark.callback),
            },
            _ => return None,
        };
        Some(Self { clip: *clip, shape })
    }

    fn matches(&self, (clip, shape): &(Rect, egui::Shape)) -> bool {
        if self.clip != *clip { return false; }
        match (&self.shape, shape) {
            (PresetSlotShape::Plain(prior), shape) => prior == shape,
            (PresetSlotShape::Callback { rect, marker }, egui::Shape::Callback(mark)) => {
                *rect == mark.rect && marker.upgrade().is_some_and(|old| Arc::ptr_eq(&old, &mark.callback))
            }
            _ => false,
        }
    }
}

fn preset_ink_matches(p: &Painter, slots: [egui::layers::ShapeIdx; 2], ink: &[PresetSlotInk; 2]) -> bool {
    backdrop_slot_ink(p, slots).is_some_and(|actual|
        ink.iter().zip(actual.iter()).all(|(stored, current)| stored.matches(current)))
}

fn preset_ink_matches_current(p: &Painter, old: &PresetGlassSubmission) -> bool {
    match &old.ticket {
        Some(ticket) => shared::owned_d01_slot_matches(p, old.slots, ticket),
        None => preset_ink_matches(p, old.slots, &old.ink),
    }
}

fn preset_ink_capture(p: &Painter, slots: [egui::layers::ShapeIdx; 2])
    -> Option<([PresetSlotInk; 2], Option<shared::RootVeilTicket>)>
{
    let [a, b] = backdrop_slot_ink(p, slots)?;
    let ticket = shared::owned_d01_slot_ticket(p, slots);
    let proven_pair = ticket.is_some();
    Some(([PresetSlotInk::capture_owned(&a, proven_pair)?,
        PresetSlotInk::capture_owned(&b, proven_pair)?], ticket))
}

fn backdrop_slot_ink(p: &Painter, slots: [egui::layers::ShapeIdx; 2])
    -> Option<[(Rect, egui::Shape); 2]>
{
    if slots[0].0.checked_add(1) != Some(slots[1].0) { return None; }
    p.ctx().graphics(|g| {
        let mut entries = g.get(p.layer_id())?.all_entries().skip(slots[0].0);
        let a = entries.next()?;
        let b = entries.next()?;
        Some([(a.clip_rect, a.shape.clone()), (b.clip_rect, b.shape.clone())])
    })
}

fn preset_slots_key(p: &Painter) -> Id {
    Id::unique(("root-qam-preset-paint-slots", p.layer_id(), p.ctx().viewport_id()))
}

fn preset_submission_key(p: &Painter) -> Id {
    Id::unique(("root-qam-preset-d01-submission", p.layer_id(), p.ctx().viewport_id()))
}

/// The page is already painted; the sharp global header is not. Reserve two
/// inert entries only for a candidate preset. Nothing visible is written until
/// the real child confirms ownership later, on this exact root/layer/pass.
pub(crate) fn reserve_qam_preset_glass(p: &Painter, root: Rect) {
    if p.ctx().viewport_id() != ViewportId::ROOT || root != p.ctx().content_rect()
        || !root.is_finite() || !root.is_positive() || !p.clip_rect().contains_rect(root)
    { return; }
    let pass = p.ctx().cumulative_pass_nr();
    let key = preset_slots_key(p);
    if p.ctx().data(|d| d.get_temp::<PresetGlassSlots>(key)).is_some_and(|s| s.pass == pass) {
        return;
    }
    let shapes = [p.add(egui::Shape::Noop), p.add(egui::Shape::Noop)];
    p.ctx().data_mut(|d| d.insert_temp(key, PresetGlassSlots { pass, root, shapes }));
}

/// The root QAM preset replaces the parent for its entire paint pass. A
/// later same-pass aperture or scale owns a replacement in the same exact
/// two slots, not another mask. Lost ownership requests a new pass without
/// adding a competing dark layer, and an invalidated aperture retires only
/// shapes still proven to be ours.
pub(crate) fn paint_root_qam_preset_backdrop(p: &Painter, root: Rect, body: Rect, scale: f32) -> bool {
    let pass = p.ctx().cumulative_pass_nr();
    let key = preset_submission_key(p);
    let old = p.ctx().data(|d| d.get_temp::<PresetGlassSubmission>(key))
        .filter(|old| old.pass == pass);
    let glass = (p.ctx().viewport_id() == ViewportId::ROOT && root == p.ctx().content_rect()
        && p.opacity().is_finite() && p.opacity() > 0.0 && scale.is_finite() && scale > 0.0)
        .then(|| shared::qam_preset_glass_rect(root, body, p.clip_rect())).flatten();
    let Some(glass) = glass else {
        if let Some(old) = old {
            let retired = match &old.ticket {
                Some(ticket) => shared::retire_owned_d01_slots(p, old.slots, ticket),
                None if preset_ink_matches_current(p, &old) => {
                    for slot in old.slots { p.set(slot, egui::Shape::Noop); }
                    true
                }
                None => false,
            };
            if !retired {
                p.ctx().request_repaint();
                return true;
            }
            p.ctx().data_mut(|d| { d.remove::<PresetGlassSubmission>(key); });
        }
        return false;
    };
    let (slots, reserved) = if let Some(old) = old {
        if !preset_ink_matches_current(p, &old) {
            p.ctx().request_repaint();
            return true;
        }
        // The body aperture can stay unchanged while its caller loses
        // ownership of the header. Don't keep the earlier full-root mask.
        let reserved = old.reserved && old.root == root && p.clip_rect().contains_rect(root);
        if old.root == root && old.glass == glass && old.scale_bits == scale.to_bits()
            && old.opacity_bits == p.opacity().to_bits() && old.reserved == reserved
        {
            return true;
        }
        (old.slots, reserved)
    } else {
        let reserve = preset_slots_key(p);
        let reserved = p.ctx().data(|d| d.get_temp::<PresetGlassSlots>(reserve))
            .filter(|s| s.pass == pass && s.root == root && p.clip_rect().contains_rect(root))
            .filter(|s| backdrop_slot_ink(p, s.shapes)
                .is_some_and(|ink| ink.iter().all(|(_, shape)| matches!(shape, egui::Shape::Noop))));
        match reserved {
            Some(reserved) => (reserved.shapes, true),
            None => ([p.add(egui::Shape::Noop), p.add(egui::Shape::Noop)], false),
        }
    };
    // Official qam.performance-profile-dropdown.default node 1: one 0.85 +
    // blur(3px) beneath chrome and card. Never blur a painted header.
    let rect = if reserved { root } else { glass };
    shared::paint_dialog_backdrop_at(p, rect, scale, 1.0, Some(slots), |blur| {
        same_frame_callback(p, Surface::Dialog, blur, false, None)
    });
    if let Some((ink, ticket)) = preset_ink_capture(p, slots) {
        p.ctx().data_mut(|d| d.insert_temp(key, PresetGlassSubmission {
            pass, root, glass, scale_bits: scale.to_bits(), opacity_bits: p.opacity().to_bits(),
            reserved, slots, ink, ticket,
        }));
    } else {
        p.ctx().request_repaint();
    }
    true
}

/// Unified outer `<BackgroundGlass>` `.darkblur` backdrop for launcher QAM
/// across ALL 7 tabs (`Notifications`, `Friends`, `Settings`, `Performance`,
/// `Media`, `Help`, `Decky`) and all Decky subpages (`sp.js` Mod 13434 / 70240).
/// The exposed body keeps its existing blur and pure-black 0.70 veil. An
/// ordinary full-width ROOT aperture also paints the disjoint launcher footer
/// like Left Main Menu; both use the same current pre-glass sample.
pub(crate) fn paint_launcher_qam_backdrop(
    p: &Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
    allow_blur: bool,
) {
    // The contrast path's footer is opaque; do not introduce a new effect
    // there, in a child viewport, or below a caller's cropped local canvas.
    let footer = if allow_blur && p.ctx().viewport_id() == ViewportId::ROOT {
        shared::launcher_qam_footer_band(bounds, p.ctx().content_rect(), p.clip_rect())
    } else {
        Rect::NOTHING
    };
    if !footer.is_positive() {
        shared::paint_launcher_qam_backdrop(p, bounds, panel_left, scale, extent, |blur| {
            allow_blur
                .then(|| same_frame_callback(p, Surface::BackgroundGlass, blur, extent >= 0.999, None))
                .flatten()
        });
        return;
    }

    let mut body_marker = false;
    shared::paint_launcher_qam_backdrop_with_footer(
        p, bounds, panel_left, footer, scale, extent, |rect, blur| {
            let is_footer = rect == footer;
            let side = if is_footer {
                body_marker.then_some((rect, true))
            } else {
                Some((rect, false))
            };
            let mark = same_frame_callback(
                p,
                Surface::BackgroundGlass,
                blur,
                !is_footer && extent >= 0.999,
                side,
            );
            if !is_footer {
                body_marker = mark.is_some();
            }
            mark
        },
    );
}

/// Shared outer `<BackgroundGlass>` same-frame Gaussian blur underlay for
/// launcher side drawers (Left Main Menu right-hand exposed canvas at `8.0 CSS px`
/// before its single `rgba(0,0,0,0.70)` dark dim).
pub(crate) fn paint_launcher_side_drawer_blur(
    p: &Painter,
    exposed: Rect,
    blur_css_px: f32,
    scale: f32,
    extent: f32,
) -> bool {
    if shared::has_live_glass_veil(p.ctx(), exposed.intersect(p.clip_rect())) {
        // The current root already contains a tinted drawer. Do not capture it
        // or let a later footer claim a pending body marker from this layer.
        forget_side_marker(p);
        return false;
    }
    paint_launcher_side_glass_marker(p, exposed, blur_css_px, scale, extent, Some(false))
}

/// If this pass already emitted a body marker, a later footer must use its
/// exact adjacent pre-glass source. An intervening paint, changed clip or
/// scale cannot make the already-filtered body a new Gaussian source.
/// With no body marker the footer may capture independently. The caller
/// still paints its existing once-only dim, even when no blur is submitted.
pub(crate) fn paint_launcher_side_drawer_footer_blur(
    p: &Painter,
    footer: Rect,
    blur_css_px: f32,
    scale: f32,
    extent: f32,
    body_marker: bool,
) {
    let clipped = footer.intersect(p.clip_rect());
    if shared::has_live_glass_veil(p.ctx(), clipped) {
        if body_marker {
            forget_side_marker(p);
        }
        return;
    }
    paint_launcher_side_glass_marker(
        p,
        footer,
        blur_css_px,
        scale,
        extent,
        body_marker.then_some(true),
    );
}

fn forget_side_marker(p: &Painter) {
    let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), p.ctx().viewport_id()));
    p.ctx().data_mut(|d| d.remove::<SideMarker>(key));
}

fn paint_launcher_side_glass_marker(
    p: &Painter,
    exposed: Rect,
    blur_css_px: f32,
    scale: f32,
    extent: f32,
    side_pair_mode: Option<bool>,
) -> bool {
    let mut submitted = false;
    shared::paint_background_glass_blur(p, exposed, blur_css_px, scale, extent, |blur| {
        let side = side_pair_mode.map(|require_pair| (exposed.intersect(p.clip_rect()), require_pair));
        let marker = same_frame_callback(p, Surface::BackgroundGlass, blur, extent >= 0.999, side);
        submitted = marker.is_some();
        marker
    });
    submitted
}

// The left menu's body and footer blur markers are consecutive on one
// paint layer. Their output rectangles are disjoint but their Gaussian
// sampling halos overlap. They need one pre-glass source, not the first
// marker's already blurred result. Never group an intervening draw, another
// pass/layer/viewport, another sigma, or an unrelated region.
#[derive(Clone)]
enum SideCapture {
    Independent,
    First(Arc<AtomicBool>),
    Footer(Arc<AtomicBool>),
}

#[derive(Clone)]
struct SideMarker {
    frame: u64,
    pass: u64,
    layer: egui::LayerId,
    viewport: ViewportId,
    index: usize,
    sigma_bits: u32,
    rect: Rect,
    pair: Arc<AtomicBool>,
}

/// Physical mapping is part of the sample receipt, not the texture
/// allocation key. A scale or sRGB-write change can keep the same texture size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RenderMapping {
    size: [u32; 2],
    ppp_bits: u32,
    root_draw_buffer: u32,
    framebuffer_srgb: bool,
}

impl RenderMapping {
    fn new(size: [u32; 2], ppp: f32, root_draw_buffer: u32, framebuffer_srgb: bool) -> Self {
        Self { size, ppp_bits: ppp.to_bits(), root_draw_buffer, framebuffer_srgb }
    }
}

struct SavedSideSource {
    pair: Arc<AtomicBool>,
    mapping: RenderMapping,
    blitted: bool,
}

fn exact_callback_ppp(expected: f32, actual: f32) -> bool {
    expected.is_finite() && expected > 0.0 && expected.to_bits() == actual.to_bits()
}

// ROOT input is in local logical points; the renderer's screen_size_px
// is the full actual framebuffer, not the callback's clipped viewport.
// Reject a stale same-DPR surface after resize, rather than using its old
// mask geometry with a newly allocated texture.
fn callback_screen_size(root: Rect, ppp: f32) -> Option<[u32; 2]> {
    if !root.is_finite() || !root.is_positive() || root.min != egui::Pos2::ZERO
        || !ppp.is_finite() || ppp <= 0.0 { return None; }
    let to_px = |points: f32| {
        let pixels = (f64::from(points) * f64::from(ppp)).round();
        (pixels >= 1.0 && pixels <= f64::from(u32::MAX)).then_some(pixels as u32)
    };
    Some([to_px(root.width())?, to_px(root.height())?])
}

fn exact_callback_mapping(expected_size: [u32; 2], expected_ppp: f32,
    actual_size: [u32; 2], actual_ppp: f32) -> bool
{
    expected_size == actual_size && exact_callback_ppp(expected_ppp, actual_ppp)
}

/// The full viewport (not this marker's clipped rectangle or safe area) is
/// the drawable mapping. The exact currently completed frame and pass are
/// required as well: stale work from another scene is not a current sample.
#[derive(Clone, Copy)]
struct RootCallbackStamp {
    frame: u64,
    pass: u64,
    root_size_px: [u32; 2],
    ppp: f32,
}

impl RootCallbackStamp {
    fn new(frame: u64, pass: u64, root: Rect, ppp: f32) -> Option<Self> {
        let size = callback_screen_size(root, ppp)?;
        if size.into_iter().any(|v| v >= i32::MAX as u32) { return None; }
        Some(Self { frame, pass, root_size_px: size, ppp })
    }

    fn permits(self, completed_frame: u64, completed_pass: u64,
        actual_size: [u32; 2], actual_ppp: f32) -> bool {
        // egui 0.37 increments frame once at run_ui completion and pass
        // once at end_pass. Only the final output's own pass can render.
        self.frame.checked_add(1) == Some(completed_frame)
            && self.pass.checked_add(1) == Some(completed_pass)
            && exact_callback_mapping(self.root_size_px, self.ppp, actual_size, actual_ppp)
    }

    fn claim(self, executed: &AtomicBool, completed_frame: u64, completed_pass: u64,
        actual_size: [u32; 2], actual_ppp: f32) -> bool {
        !executed.swap(true, Ordering::AcqRel)
            && self.permits(completed_frame, completed_pass, actual_size, actual_ppp)
    }
}

/// A confirmed paired footer cannot use an independent capture after its
/// first marker: that root may already contain the body Gaussian. Missing,
/// wrong mapping or consumed receipt means the existing dim-only fallback.
fn take_side_source(
    source_role: &SideCapture, mapping: RenderMapping, saved_root: &mut Option<SavedSideSource>,
) -> Result<Option<bool>, ()> {
    let prior = saved_root.take();
    match source_role {
        SideCapture::Footer(pair) => prior
            .filter(|source| Arc::ptr_eq(&source.pair, pair) && source.mapping == mapping)
            .map(|source| Some(source.blitted)).ok_or(()),
        _ => Ok(None),
    }
}

fn is_adjacent_footer(previous: &SideMarker, current: &SideMarker, viewport_bottom: f32) -> bool {
    previous.frame == current.frame && previous.pass == current.pass
        && previous.layer == current.layer && previous.viewport == current.viewport
        && previous.index.checked_add(1) == Some(current.index)
        && previous.sigma_bits == current.sigma_bits
        && previous.rect.is_positive() && current.rect.is_positive()
        && previous.rect.bottom() == current.rect.top()
        && current.rect.left() <= previous.rect.left()
        && current.rect.right() >= previous.rect.right()
        // On compact root apertures the body can be shorter than the footer.
        // Exact same-pass geometry, not a height heuristic, proves the pair.
        && current.rect.bottom() == viewport_bottom
}

fn side_capture_role(
    p: &Painter, rect: Rect, sigma: f32, require_paired_source: bool,
) -> Option<SideCapture> {
    let ctx = p.ctx();
    let layer = p.layer_id();
    let viewport = ctx.viewport_id();
    let index = ctx.graphics(|g| g.get(layer).map_or(0, |l| l.next_idx().0));
    let viewport_bottom = ctx.content_rect().bottom();
    let current = SideMarker {
        frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr(),
        layer, viewport, index, sigma_bits: sigma.to_bits(), rect,
        pair: Arc::new(AtomicBool::new(false)),
    };
    let key = Id::unique(("steam-side-glass-last-marker", layer, viewport));
    ctx.data_mut(|d| {
        if require_paired_source {
            // Only the caller that emitted a body requests its one-shot
            // pre-glass source. Geometry alone cannot join unrelated layers.
            let previous = d.get_temp::<SideMarker>(key);
            d.remove::<SideMarker>(key);
            let previous = previous.filter(|m| is_adjacent_footer(m, &current, viewport_bottom))?;
            previous.pair.store(true, Ordering::Release);
            return Some(SideCapture::Footer(previous.pair));
        }
        let pair = current.pair.clone();
        d.insert_temp(key, current);
        Some(SideCapture::First(pair))
    })
}

// Test-only admission witness. The actual callback has passed the ROOT,
// Glow, kernel and adjacent-source gates before this is recorded; no pixels
// are sampled and no production render or capture state is changed.
#[cfg(test)]
fn record_test_glass_sigma(ctx: &Context, sigma: f32) {
    let stamp = (ctx.viewport_id(), ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
    let key = Id::unique("test-accepted-root-glass-sigma");
    ctx.data_mut(|d| {
        let mut v = d.get_temp::<((ViewportId, u64, u64), Vec<f32>)>(key)
            .filter(|(old, _)| *old == stamp).map_or_else(Vec::new, |(_, v)| v);
        v.push(sigma);
        d.insert_temp(key, (stamp, v));
    });
}

#[cfg(test)]
pub(crate) fn take_test_glass_sigmas(ctx: &Context) -> Vec<f32> {
    let stamp = (ctx.viewport_id(), ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
    let key = Id::unique("test-accepted-root-glass-sigma");
    ctx.data_mut(|d| {
        let receipt = d.get_temp::<((ViewportId, u64, u64), Vec<f32>)>(key);
        d.remove::<((ViewportId, u64, u64), Vec<f32>)>(key);
        receipt.filter(|(old, _)| *old == stamp).map_or_else(Vec::new, |(_, v)| v)
    })
}

fn same_frame_callback(
    p: &Painter,
    surface: Surface,
    blur: BackdropBlur,
    settled: bool,
    side: Option<(Rect, bool)>,
) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
    let qam = surface.qam();
    let launcher_capture = matches!(surface, Surface::BackgroundGlass | Surface::Dialog);
    let frame = qam.then(|| p.ctx().cumulative_frame_nr());
    let expected_ppp = p.ctx().pixels_per_point();
    if p.ctx().viewport_id() != ViewportId::ROOT {
        if let Some(frame) = frame {
            qam_trace(Pass::NoRoot, frame, None);
        }
        return None;
    }
    let ctx = p.ctx().clone();
    let expected = RootCallbackStamp::new(
        ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr(),
        ctx.input(|i| i.viewport_rect()), expected_ppp,
    )?;
    let Some(state) = p
        .ctx()
        .data(|d| d.get_temp::<State>(key(matches!(surface, Surface::Power))))
    else {
        if let Some(frame) = frame {
            qam_trace(Pass::NoGlow, frame, None);
        }
        return None;
    };
    // A callback splits the egui mesh batch and resets the GL painter even
    // when the kernel cannot run. Reject it before recording a side marker.
    if !blur.supports_ppp(expected_ppp) {
        if let Some(frame) = frame {
            qam_trace(Pass::Kernel, frame, None);
        }
        return None;
    }
    let source_role = match side {
        Some((rect, require_pair)) => side_capture_role(p, rect, blur.sigma_points(), require_pair)?,
        None => SideCapture::Independent,
    };
    #[cfg(test)]
    if matches!(surface, Surface::BackgroundGlass) {
        record_test_glass_sigma(p.ctx(), blur.sigma_points());
    }
    state.lock().ok()?.submitted = Some((expected.frame, expected.pass));
    let executed = AtomicBool::new(false);
    Some(Arc::new(CallbackFn::new(move |info, painter| {
        // Reject replayed work and stale mappings before claiming a diagnostic
        // readback or reallocating resources. A valid marker samples once.
        let current = expected.claim(&executed, ctx.cumulative_frame_nr_for(ViewportId::ROOT),
            ctx.cumulative_pass_nr_for(ViewportId::ROOT), info.screen_size_px, info.pixels_per_point);
        let kernel = current.then(|| blur.kernel(info.pixels_per_point)).flatten();
        let metrics = (info.screen_size_px, info.pixels_per_point);
        static CLAIMED: AtomicBool = AtomicBool::new(false);
        let mode = if qam { qam_trace_mode() } else { TraceMode::Off };
        let mut probe = (current && claim_probe(mode, settled, &CLAIMED)).then(|| FrameProbe {
            roi_enabled: matches!(mode, TraceMode::RoiOnce | TraceMode::StagesOnce),
            stages_enabled: mode == TraceMode::StagesOnce, ..FrameProbe::default()
        });
        let radius = kernel.as_ref().map(|kernel| kernel.radius);
        let pass = match state.lock() {
            Ok(mut state) if !current => {
                let _ = state.retire_side_source();
                Pass::Mapping
            }
            Ok(mut state) => match kernel {
                Some(kernel) => {
                    // Only the actual, consistently mapped current draw.
                    unsafe { state.paint(painter.gl(), info, &kernel, launcher_capture, &source_role, probe.as_mut()) }
                }
                None => {
                    let _ = state.retire_side_source();
                    Pass::Kernel
                }
            },
            Err(_) => Pass::Context,
        };
        if let Some(frame) = frame {
            qam_trace(pass, frame, Some(metrics));
            if let Some(FrameProbe { tile, before, after, roi_enabled, stages_enabled, samples, rois }) = probe {
                eprintln!(
                    "aurora-qam-backdrop-evidence pid={} frame={frame} pass={pass:?} \
                     surface={:?} ppp={} radius={radius:?} tile_gl={tile:?} \
                     copied_underlay={before:?} blurred_pre_veil={after:?}",
                    std::process::id(), metrics.0, metrics.1,
                );
                let sigma_points = blur.sigma_points();
                for (roi_top, roi) in QA_ROIS_TOP.into_iter().zip(rois).filter(|_| roi_enabled) {
                    eprintln!(
                        "aurora-qam-backdrop-roi-evidence pid={} frame={frame} pass={pass:?} surface={:?} ppp={} sigma_points={sigma_points} sigma_px={} radius={radius:?} samples={samples:?} roi_top={roi_top:?} roi_gl={:?} root_pre_blur={:?} copied_underlay={:?} blurred_pre_veil={:?} downstream=not_observed",
                        std::process::id(), metrics.0, metrics.1, sigma_points*metrics.1,
                        roi.rect, roi.root, roi.copied, roi.blurred,
                    );
                    if stages_enabled {
                        // Keep the existing exact ROI record stable for older
                        // QA consumers. This companion line isolates H from V.
                        eprintln!(
                            "aurora-qam-backdrop-stage-evidence pid={} frame={frame} pass={pass:?} surface={:?} ppp={} sigma_points={sigma_points} sigma_px={} radius={radius:?} samples={samples:?} roi_top={roi_top:?} roi_gl={:?} copied_underlay={:?} horizontal_output={:?} vertical_pre_veil={:?} downstream=not_observed",
                            std::process::id(), metrics.0, metrics.1, sigma_points*metrics.1,
                            roi.rect, roi.copied, roi.horizontal, roi.blurred,
                        );
                        // The separate report keeps the earlier line format stable
                        // and never confuses sample absence with exact equality.
                        eprintln!(
                            "aurora-qam-backdrop-copy-evidence pid={} frame={frame} pass={pass:?} roi_top={roi_top:?} roi_gl={:?} root_copy_rgb_mismatches={:?}",
                            std::process::id(), roi.rect, roi.root_copy_rgb_mismatches,
                        );
                    }
                }
            }
        }
    })))
}

#[derive(Default)]
struct Resources {
    program: Option<glow::Program>,
    vao: Option<glow::VertexArray>,
    fbo: Option<glow::Framebuffer>,
    source: Option<glow::Texture>,
    temp: Option<glow::Texture>,
    size: [i32; 2],
    // Only the matching second marker may consume this exact current-root
    // source. Independent captures invalidate it, including copy failures.
    side_source: Option<SavedSideSource>,
}
impl Resources {
    unsafe fn create(gl: &glow::Context) -> Option<Self> {
        let mut r = Self::default();
        let result = unsafe { r.allocate(gl) };
        if result.is_none() {
            unsafe { r.destroy(gl) };
            return None;
        }
        Some(r)
    }
    unsafe fn allocate(&mut self, gl: &glow::Context) -> Option<()> {
        unsafe {
            let version = gl.get_parameter_string(glow::VERSION);
            let prefix = if version.contains("OpenGL ES") {
                "#version 300 es\nprecision highp float;\n"
            } else {
                "#version 150\n"
            };
            let vertex = "out vec2 uv;\nvoid main(){vec2 p=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2)); uv=p; gl_Position=vec4(p*2.0-1.0,0.0,1.0);}";
            let fragment = format!(
                "in vec2 uv;\nout vec4 out_color;\nuniform sampler2D source_tex;\nuniform vec2 step_uv;\nuniform int count;\nuniform float offs[{0}];\nuniform float weights[{0}];\nvoid main(){{ vec4 v=texture(source_tex,uv)*weights[0]; for(int i=1;i<{0};++i){{ if(i>=count)break;vec2 d=step_uv*offs[i]; v+=(texture(source_tex,uv+d)+texture(source_tex,uv-d))*weights[i]; }} out_color=v; }}",
                shared::MAX_PAIRS
            );
            let program = gl.create_program().ok()?;
            self.program = Some(program);
            let mut shaders = Vec::new();
            for (ty, source) in [
                (glow::VERTEX_SHADER, vertex),
                (glow::FRAGMENT_SHADER, fragment.as_str()),
            ] {
                let shader = match gl.create_shader(ty) {
                    Ok(s) => s,
                    Err(_) => {
                        for s in shaders {
                            gl.delete_shader(s);
                        }
                        return None;
                    }
                };
                gl.shader_source(shader, &format!("{prefix}{source}"));
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    gl.delete_shader(shader);
                    for s in shaders {
                        gl.delete_shader(s);
                    }
                    return None;
                }
                gl.attach_shader(program, shader);
                shaders.push(shader);
            }
            gl.link_program(program);
            for shader in shaders {
                gl.detach_shader(program, shader);
                gl.delete_shader(shader);
            }
            if !gl.get_program_link_status(program) {
                return None;
            }
            self.vao = Some(gl.create_vertex_array().ok()?);
            Some(())
        }
    }
    unsafe fn release_targets(&mut self, gl: &glow::Context) {
        // Drop the private attachment first: GL can retain a deleted texture
        // while a non-current FBO still refers to it.
        unsafe {
            if let Some(f) = self.fbo.take() { gl.delete_framebuffer(f); }
            if let Some(t) = self.source.take() { gl.delete_texture(t); }
            if let Some(t) = self.temp.take() { gl.delete_texture(t); }
        }
        self.size = [0, 0];
        self.side_source = None;
    }
    unsafe fn destroy(mut self, gl: &glow::Context) {
        unsafe {
            self.release_targets(gl);
            if let Some(v) = self.vao {
                gl.delete_vertex_array(v);
            }
            if let Some(p) = self.program {
                gl.delete_program(p);
            }
        }
    }
    unsafe fn copy_underlay(
        gl: &glow::Context,
        source: glow::Texture,
        fbo: glow::Framebuffer,
        [x, y, w, h]: [i32; 4],
        strategy: Capture,
        qam: bool,
        framebuffer_srgb: bool,
    ) -> Result<bool, Pass> {
        unsafe {
            // Root's selected draw buffer may differ from the default read
            // selector. Never sample FRONT just because it happens to be bound.
            let embedded = gl.version().is_embedded;
            let previous = gl.get_parameter_i32(glow::READ_BUFFER) as u32;
            let draw = gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32;
            let wanted = same_draw_read_buffer(draw, previous, qam, embedded)
                .ok_or(Pass::ReadBuffer)?;
            let changed = wanted != previous;
            if changed {
                gl.read_buffer(wanted);
            }
            let sampled = (|| {
                if gl.get_error() != glow::NO_ERROR {
                    return Err(Pass::ReadBuffer);
                }
                let attachment = root_color_attachment(wanted, embedded);
                let mut cached_encoding: Option<Option<u32>> = None;
                let mut query_encoding = || -> Option<u32> {
                    *cached_encoding.get_or_insert_with(|| {
                        let value = gl.get_framebuffer_attachment_parameter_i32(
                            glow::READ_FRAMEBUFFER,
                            attachment,
                            glow::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING,
                        ) as u32;
                        (gl.get_error() == glow::NO_ERROR).then_some(value)
                    })
                };
                if strategy != Capture::BlitOnly {
                    // On GLES3 (always sRGB-encoding on sRGB default attachments)
                    // or desktop GL with FRAMEBUFFER_SRGB active, writing RGBA8
                    // back to an sRGB root would double-encode luminance.
                    if (embedded || framebuffer_srgb)
                        && !root_color_encoding_permits_blur(
                            embedded,
                            framebuffer_srgb,
                            false,
                            query_encoding(),
                        )
                    {
                        return Err(Pass::ColorEncoding);
                    }
                    gl.bind_texture(glow::TEXTURE_2D, Some(source));
                    gl.copy_tex_sub_image_2d(glow::TEXTURE_2D, 0, x, y, x, y, w, h);
                    if gl.get_error() == glow::NO_ERROR {
                        return Ok(false);
                    }
                }
                if strategy == Capture::CopyOnly {
                    return Err(Pass::Copy);
                }
                // A blit can linearize sRGB. Only use this path when the
                // default attachment reports a linear encoding.
                if !root_color_encoding_permits_blur(
                    embedded,
                    framebuffer_srgb,
                    true,
                    query_encoding(),
                ) {
                    return Err(Pass::ColorEncoding);
                }
                // Normalize opaque/default GLES color or resolve supported
                // multisampling into a fresh texture. A failed resolve never
                // enters the Gaussian passes or shows last frame's texture.
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(fbo));
                gl.framebuffer_texture_2d(
                    glow::DRAW_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(source),
                    0,
                );
                if gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE
                {
                    return Err(Pass::Resolve);
                }
                // A blit honors scissor; the incoming QAM clip excludes the
                // neighboring underlay needed by the separable filter.
                gl.disable(glow::SCISSOR_TEST);
                gl.blit_framebuffer(
                    x,
                    y,
                    x + w,
                    y + h,
                    x,
                    y,
                    x + w,
                    y + h,
                    glow::COLOR_BUFFER_BIT,
                    glow::NEAREST,
                );
                if gl.get_error() != glow::NO_ERROR {
                    return Err(Pass::Resolve);
                }
                Ok(true)
            })();
            if changed {
                // Restore the root's selector while it is still the read FBO.
                gl.read_buffer(previous);
                if gl.get_error() != glow::NO_ERROR {
                    return Err(Pass::ReadBuffer);
                }
            }
            sampled
        }
    }

    unsafe fn read_probe(gl: &glow::Context, [x, y, w, h]: [i32; 4]) -> Option<PixelProbe> {
        unsafe {
            // Avoid nondefault pack state (a PBO, row strides or skip offsets)
            // entirely. The RGBA tile's 64-byte rows fit every legal alignment.
            if [glow::PIXEL_PACK_BUFFER_BINDING, glow::PACK_ROW_LENGTH,
                glow::PACK_SKIP_PIXELS, glow::PACK_SKIP_ROWS].into_iter()
                .any(|key| gl.get_parameter_i32(key) != 0)
            {
                return None;
            }
            let mut rgba = [0; PROBE_BYTES];
            gl.read_pixels(x, y, w, h, glow::RGBA, glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut rgba)));
            (gl.get_error() == glow::NO_ERROR).then(|| summarize_probe(&rgba))
        }
    }

    unsafe fn read_roi(gl: &glow::Context, rect: [i32; 4]) -> Option<RoiProbe> {
        unsafe { Self::read_roi_pixels(gl, rect).map(|pixels| pixels.summary) }
    }

    unsafe fn read_roi_pixels(gl: &glow::Context, [x,y,w,h]: [i32;4]) -> Option<RoiReadback> {
        unsafe {
            // At most 372000 bytes per read, up to eight ROI reads once per
            // process. Pixels stay within this render callback, never on disk.
            if w != 310 || h != 300 || [glow::PIXEL_PACK_BUFFER_BINDING,
                glow::PACK_ROW_LENGTH, glow::PACK_SKIP_PIXELS, glow::PACK_SKIP_ROWS]
                .into_iter().any(|key| gl.get_parameter_i32(key) != 0)
            { return None; }
            let mut rgba = vec![0; (w*h*4) as usize];
            gl.read_pixels(x,y,w,h,glow::RGBA,glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut rgba)));
            if gl.get_error() != glow::NO_ERROR { return None; }
            let summary = summarize_roi(&rgba, w as usize, h as usize)?;
            Some(RoiReadback { summary, rgba })
        }
    }

    unsafe fn probe_underlay<T>(
        gl: &glow::Context, fbo: glow::Framebuffer, source: glow::Texture,
        read: impl FnOnce(&glow::Context) -> Option<T>,
    ) -> Option<T> {
        unsafe {
            // Read the fresh, single-sample texture used by the horizontal
            // pass, not another read buffer, and never a previous frame.
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::READ_FRAMEBUFFER, glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D, Some(source), 0);
            gl.read_buffer(glow::COLOR_ATTACHMENT0);
            let probe = if gl.get_error() == glow::NO_ERROR
                && gl.check_framebuffer_status(glow::READ_FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE
            {
                read(gl)
            } else {
                None
            };
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            probe
        }
    }

    unsafe fn probe_root<T>(gl: &glow::Context,
        read: impl FnOnce(&glow::Context) -> Option<T>) -> Option<T> {
        unsafe {
            // Read only the current root draw buffer at the requested stage,
            // not a stale front buffer.
            let previous = gl.get_parameter_i32(glow::READ_BUFFER) as u32;
            let draw = gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32;
            let wanted = same_draw_read_buffer(draw, previous, true, gl.version().is_embedded)?;
            if wanted != previous {
                gl.read_buffer(wanted);
            }
            let probe = if gl.get_error() == glow::NO_ERROR {
                read(gl)
            } else {
                None
            };
            if wanted != previous {
                gl.read_buffer(previous);
                if gl.get_error() != glow::NO_ERROR {
                    return None;
                }
            }
            probe
        }
    }

    unsafe fn draw(
        &mut self,
        gl: &glow::Context,
        info: PaintCallbackInfo,
        kernel: &BlurKernel,
        qam: bool,
        source_role: &SideCapture,
        mut saved_root: Option<SavedSideSource>,
        mut probe: Option<&mut FrameProbe>,
    ) -> Pass {
        unsafe {
            let framebuffer_srgb = !gl.version().is_embedded && gl.is_enabled(glow::FRAMEBUFFER_SRGB);
            let mapping = RenderMapping::new(
                info.screen_size_px,
                info.pixels_per_point,
                gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32,
                framebuffer_srgb,
            );
            let [Ok(w), Ok(h)] = info.screen_size_px.map(i32::try_from) else {
                return Pass::Bounds;
            };
            let clip = PaintCallbackInfo {
                clip_rect: info.clip_rect.intersect(info.viewport),
                ..info
            }
            .clip_rect_in_pixels();
            if w <= 0
                || h <= 0
                || clip.width_px <= 0
                || clip.height_px <= 0
                || i64::from(w) * i64::from(h) > 8_294_400
                || gl.get_parameter_i32(glow::PIXEL_UNPACK_BUFFER_BINDING) != 0
                || w > gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE)
                || h > gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE)
            {
                return Pass::Bounds;
            }
            let samples = gl.get_parameter_i32(glow::SAMPLES);
            let Some(strategy) = capture_strategy(qam, samples) else {
                return Pass::Resolve;
            };
            let (Some(program), Some(vao)) = (self.program, self.vao)
            else {
                return Pass::Resources;
            };
            if self.size != [w, h] {
                // Reallocation invalidates all existing source bytes even
                // if the receipt happens to carry the same pair identity.
                saved_root = None;
            }
            let retained = match take_side_source(source_role, mapping, &mut saved_root) {
                Ok(retained) => retained,
                Err(()) => return Pass::SideSource,
            };
            if self.size != [w, h] {
                self.release_targets(gl);
                self.fbo = gl.create_framebuffer().ok();
                self.source = gl.create_texture().ok();
                self.temp = gl.create_texture().ok();
                let (Some(_), Some(source), Some(temp)) = (self.fbo, self.source, self.temp) else {
                    self.release_targets(gl);
                    return Pass::Texture;
                };
                for texture in [source, temp] {
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    for param in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, param, glow::LINEAR as i32);
                    }
                    for param in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, param, glow::CLAMP_TO_EDGE as i32);
                    }
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        w,
                        h,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(None),
                    );
                }
                if gl.get_error() != glow::NO_ERROR {
                    self.release_targets(gl);
                    return Pass::Texture;
                }
                self.size = [w, h];
            }
            let (Some(source), Some(temp), Some(fbo)) = (self.source, self.temp, self.fbo) else {
                return Pass::Texture;
            };
            // The read FBO is the active, already-composited root; its
            // selector and all FBO bindings are restored before egui resumes.
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            let write = [
                clip.left_px,
                clip.from_bottom_px,
                clip.width_px,
                clip.height_px,
            ];
            if let Some(probe) = probe.as_deref_mut() {
                if probe.roi_enabled {
                    probe.samples = Some(samples);
                    for (roi,top) in probe.rois.iter_mut().zip(QA_ROIS_TOP) {
                        roi.rect = qa_roi_gl([w,h],write,top);
                    }
                }
            }
            let pad = kernel.radius as i32 + 1; // bilinear edge guard, including fractional DPR
            let [tx, ty, tw, th] = shared::expand_scissor(write, [w, h], 1, pad);
            let input = shared::expand_scissor([tx, ty, tw, th], [w, h], pad, 1);
            let mut paired_capture = None;
            let blitted = if let Some(blitted) = retained {
                // Exact adjacent pair, current frame, same owner and size. Do
                // not resample the already blurred body across the footer halo.
                blitted
            } else {
                // Snapshot the whole bounded root only for a confirmed pair;
                // independent QAM/detail/power callbacks retain the regional copy.
                let paired = match source_role {
                    SideCapture::First(pair) if pair.load(Ordering::Acquire) => Some(pair),
                    _ => None,
                };
                let capture = if paired.is_some() { [0, 0, w, h] } else { input };
                let blitted = match Self::copy_underlay(
                    gl, source, fbo, capture, strategy, qam, framebuffer_srgb,
                ) {
                    Ok(blitted) => blitted,
                    Err(pass) => return pass,
                };
                if let Some(pair) = paired {
                    paired_capture = Some(SavedSideSource { pair: pair.clone(), mapping, blitted });
                }
                blitted
            };
            if let Some(probe) = probe.as_deref_mut() {
                probe.tile = probe_tile(write);
                probe.before = probe.tile.and_then(|tile| Self::probe_underlay(gl,fbo,source,
                    |gl| Self::read_probe(gl,tile)));
                let compare_exact = probe.stages_enabled && samples == 0;
                let mut copied_pixels = [None, None];
                for (roi, copied) in probe.rois.iter_mut().zip(&mut copied_pixels) {
                    roi.copied = roi.rect.and_then(|rect| {
                        Self::probe_underlay(gl, fbo, source, |gl| Self::read_roi_pixels(gl, rect))
                            .map(|pixels| {
                                if compare_exact {
                                    *copied = Some(pixels.rgba);
                                }
                                pixels.summary
                            })
                    });
                }
                // After successful copy/resolve and before blur, root is still
                // unchanged. Never read it directly on multisample surfaces.
                if samples == 0 && probe.rois.iter().any(|r| r.rect.is_some()) {
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
                    for (roi, copied) in probe.rois.iter_mut().zip(copied_pixels) {
                        let Some(rect) = roi.rect else { continue; };
                        let root = Self::probe_root(gl, |gl| Self::read_roi_pixels(gl, rect));
                        roi.root = root.map(|root| {
                            roi.root_copy_rgb_mismatches = copied.as_deref()
                                .and_then(|copied| rgb_mismatched_pixels(&root.rgba, copied));
                            root.summary
                        });
                    }
                }
            }
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::DRAW_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(temp),
                0,
            );
            if gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                return Pass::Horizontal;
            }
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(tx, ty, tw, th);
            gl.disable(glow::BLEND);
            // The intermediate is freshly authored RGBA even if the previous
            // final pass preserved window alpha.
            gl.color_mask(true, true, true, true);
            gl.viewport(0, 0, w, h);
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.bind_vertex_array(Some(vao));
            gl.use_program(Some(program));
            let (offsets, weights, count) = kernel.pairs();
            let step = gl.get_uniform_location(program, "step_uv");
            gl.uniform_1_i32(gl.get_uniform_location(program, "source_tex").as_ref(), 0);
            gl.uniform_1_i32(gl.get_uniform_location(program, "count").as_ref(), count);
            gl.uniform_1_f32_slice(
                gl.get_uniform_location(program, "offs[0]").as_ref(),
                &offsets,
            );
            gl.uniform_1_f32_slice(
                gl.get_uniform_location(program, "weights[0]").as_ref(),
                &weights,
            );
            gl.uniform_2_f32(step.as_ref(), 1.0 / w as f32, 0.0);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            if gl.get_error() != glow::NO_ERROR {
                return Pass::Horizontal;
            }
            if let Some(probe) = probe.as_deref_mut().filter(|p| p.stages_enabled) {
                // Exact same-frame intermediate texture, after H and before V.
                // Reuse the existing FBO read guard; the attached texture is
                // already temp and the production DRAW binding is unchanged.
                // The fixed output ROIs are wholly inside H's expanded scissor.
                for roi in &mut probe.rois {
                    roi.horizontal = roi.rect.and_then(|rect| Self::probe_underlay(gl, fbo, temp,
                        |gl| Self::read_roi(gl, rect)));
                }
            }
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                clip.left_px,
                clip.from_bottom_px,
                clip.width_px,
                clip.height_px,
            );
            // Capture-route permission must not silently alter the kernel
            // compositing contract. D01 dialog and BackgroundGlass explicitly
            // preserve destination/window alpha, while ordinary Power does not.
            gl.color_mask(true, true, true, !kernel.preserve_destination_alpha);
            gl.bind_texture(glow::TEXTURE_2D, Some(temp));
            gl.uniform_2_f32(step.as_ref(), 0.0, 1.0 / h as f32);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            if gl.get_error() != glow::NO_ERROR {
                return Pass::Vertical;
            }
            if let Some(probe) = probe {
                probe.after = probe.tile.and_then(|tile| Self::probe_root(gl,
                    |gl| Self::read_probe(gl,tile)));
                for roi in &mut probe.rois {
                    roi.blurred = roi.rect.and_then(|rect| Self::probe_root(gl,
                        |gl| Self::read_roi(gl,rect)));
                }
            }
            // Only a successfully painted first marker may grant its paired
            // footer a one-shot reuse of the complete pre-glass root.
            self.side_source = paired_capture;
            if blitted { Pass::Blitted } else { Pass::Copied }
        }
    }
}
impl Cache {
    fn idle_scratch(&self, pass: (u64, u64)) -> bool {
        !self.failed && self.submitted != Some(pass)
            && self.resources.as_ref().is_some_and(|r| r.source.is_some() || r.temp.is_some())
    }
    fn retire(&mut self) {
        self.failed = true;
        let _ = self.retire_side_source();
    }

    fn retire_side_source(&mut self) -> Option<SavedSideSource> {
        self.resources.as_mut().and_then(|r| r.side_source.take())
    }

    unsafe fn paint(
        &mut self,
        gl: &glow::Context,
        info: PaintCallbackInfo,
        kernel: &BlurKernel,
        qam: bool,
        source_role: &SideCapture,
        probe: Option<&mut FrameProbe>,
    ) -> Pass {
        unsafe {
            // Consume before *any* early rejection, including target, owner,
            // unsupported sample strategy, bounds or GL allocation failures.
            // No stale receipt survives an intervening attempted callback.
            let saved_root = self.retire_side_source();
            let owner = gl as *const _ as usize;
            if self.failed {
                return Pass::Resources;
            }
            if self.owner != 0 && self.owner != owner {
                return Pass::Context;
            }
            self.owner = owner;
            if self.resources.is_none() {
                self.resources = Resources::create(gl);
            }
            let Some(r) = self.resources.as_mut() else {
                self.failed = true;
                return Pass::Resources;
            };
            let draw = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            let read = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
            // Only the root window default framebuffer has a verified redraw
            // and restoration contract. No sampling custom/offscreen targets.
            if draw.is_some() {
                return Pass::WrongTarget;
            }
            let color_mask = gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK);
            let unit = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
            gl.active_texture(glow::TEXTURE0);
            let bound_texture = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let program = gl.get_parameter_program(glow::CURRENT_PROGRAM);
            let vao = gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING);
            let (mut viewport, mut scissor) = ([0; 4], [0; 4]);
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor);
            let blend_on = gl.is_enabled(glow::BLEND);
            let scissor_on = gl.is_enabled(glow::SCISSOR_TEST);
            let pass = r.draw(gl, info, kernel, qam, source_role, saved_root, probe);
            // The last callback in a pass has the same restoration contract
            // as one followed by an egui mesh, including a failed H/V pass.
            gl.use_program(program);
            gl.bind_vertex_array(vao);
            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            gl.scissor(scissor[0], scissor[1], scissor[2], scissor[3]);
            if blend_on { gl.enable(glow::BLEND); } else { gl.disable(glow::BLEND); }
            if scissor_on { gl.enable(glow::SCISSOR_TEST); } else { gl.disable(glow::SCISSOR_TEST); }
            gl.color_mask(color_mask[0], color_mask[1], color_mask[2], color_mask[3]);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, draw);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, read);
            gl.bind_texture(glow::TEXTURE_2D, bound_texture);
            gl.active_texture(unit);
            pass
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn m27a_modal_callback_rejects_old_size_same_dpr_and_stale_frame_or_pass() {
        use egui::{RawInput, pos2};
        let root = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 160.0));
        let stamp = RootCallbackStamp::new(7, 11, root, 1.25).unwrap();
        assert!(stamp.permits(8, 12, [400, 200], 1.25));
        assert!(!stamp.permits(8, 12, [399, 200], 1.25));
        assert!(!stamp.permits(8, 12, [400, 200], 1.5));
        assert!(!stamp.permits(9, 12, [400, 200], 1.25));
        assert!(!stamp.permits(8, 13, [400, 200], 1.25));
        assert!(RootCallbackStamp::new(7, 11, root, f32::NAN).is_none());
        assert!(RootCallbackStamp::new(7, 11, Rect::NOTHING, 1.0).is_none());

        // The real egui run_ui counters advance after the plan, before
        // the renderer receives the callback; a later scene is not accepted.
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut planned = None;
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            let c = ui.ctx();
            planned = RootCallbackStamp::new(c.cumulative_frame_nr(), c.cumulative_pass_nr(),
                c.input(|i| i.viewport_rect()), c.pixels_per_point());
        });
        textures.finish(&mut output);
        let planned = planned.unwrap();
        let done = (ctx.cumulative_frame_nr_for(ViewportId::ROOT),
            ctx.cumulative_pass_nr_for(ViewportId::ROOT));
        assert!(planned.permits(done.0, done.1, planned.root_size_px, planned.ppp));
        let mut next = ctx.run_ui(RawInput { screen_rect: Some(root.with_max_x(360.0)),
            ..Default::default() }, |_| {});
        textures.finish(&mut next);
        assert!(!planned.permits(ctx.cumulative_frame_nr_for(ViewportId::ROOT),
            ctx.cumulative_pass_nr_for(ViewportId::ROOT), planned.root_size_px, planned.ppp));
    }


    #[test]
    fn w53_preset_composite_ink_requires_exact_current_paint_ticket() {
        use egui::{Color32, RawInput, Shape, pos2};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let root = Rect::from_min_max(pos2(0., 0.), pos2(480., 270.));
        let centered = Rect::from_min_max(pos2(80., 60.), pos2(300., 210.));
        let edge = Rect::from_min_max(pos2(0., 60.), pos2(300., 210.));
        let mut old: Option<PresetGlassSubmission> = None;
        let mut checks = Vec::new();
        for prior in [edge, centered] {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(root);
                if let Some(old) = &old {
                    checks.push(!preset_ink_matches_current(&p, old));
                }
                shared::paint_dialog_backdrop(&p, prior, 1.0, 0.35, |_| None);
                let slots = [p.add(Shape::Noop), p.add(Shape::Noop)];
                shared::paint_dialog_backdrop_at(&p, root, 1.0, 0.5, Some(slots), |_| None);
                let captured = preset_ink_capture(&p, slots).map(|(ink, ticket)| PresetGlassSubmission {
                    pass: ctx.cumulative_pass_nr(), root, glass: root, scale_bits: 1.0_f32.to_bits(),
                    opacity_bits: 1.0_f32.to_bits(), reserved: true, slots, ink, ticket,
                });
                checks.push(captured.as_ref().is_some_and(|receipt|
                    receipt.ticket.is_some() && preset_ink_matches_current(&p, receipt)));
                // A composite is not generic plain ink. An actual ledger
                // ticket must prove the exact pair first.
                let parts = backdrop_slot_ink(&p, slots);
                checks.push(parts.as_ref().is_some_and(|ink| ink.iter().any(|entry|
                    matches!(&entry.1, Shape::Vec(_)) && PresetSlotInk::capture(entry).is_none())));
                let foreign_slots = [p.add(Shape::Noop), p.add(Shape::Vec(vec![
                    Shape::rect_filled(root.shrink(10.0), 0.0, Color32::BLACK)]))];
                checks.push(preset_ink_capture(&p, foreign_slots).is_none());
                checks.push(preset_ink_capture(&p, [slots[1], slots[0]]).is_none());
                let other = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("m40u-foreign-layer")))
                    .with_clip_rect(root);
                other.add(Shape::Noop);
                checks.push(captured.as_ref().is_some_and(|receipt| !preset_ink_matches_current(&other, receipt)));
                // A legitimate later contribution can refine the current
                // ink while its original slot owner and ticket remain valid.
                shared::paint_launcher_qam_backdrop(&p, root, 340.0, 1.0, 1.0, |_| None);
                checks.push(captured.as_ref().is_some_and(|receipt| preset_ink_matches_current(&p, receipt)));
                // A real foreign replacement, by contrast, is never adopted.
                p.set(slots[1], Shape::rect_filled(root.shrink(9.0), 0.0, Color32::GREEN));
                checks.push(captured.as_ref().is_some_and(|receipt| !preset_ink_matches_current(&p, receipt)
                    && receipt.ticket.as_ref().is_some_and(|ticket| !shared::retire_owned_d01_slots(&p, slots, ticket))));
                let _ = shared::has_live_glass_veil(&ctx, root);
                old = captured;
            });
            textures.finish(&mut out);
            assert!(checks.iter().all(|&ok| ok), "{checks:?}");
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(rect) if rect.fill == Color32::GREEN)));
        }
    }

    #[test]
    fn m27t_preset_receipt_does_not_retain_context_callback_and_checks_ink_identity() {
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 160.0));
        let callback: Arc<dyn std::any::Any + Send + Sync> = Arc::new(Context::default());
        let actual = (rect, egui::Shape::Callback(egui::PaintCallback { rect, callback: callback.clone() }));
        let weak = Arc::downgrade(&callback);
        let receipt = PresetSlotInk::capture(&actual).unwrap();
        assert_eq!(Arc::strong_count(&callback), 2); // actual + local, never the receipt
        assert!(receipt.matches(&actual));
        let other = (rect, egui::Shape::Callback(egui::PaintCallback { rect, callback: Arc::new(Context::default()) }));
        assert!(!receipt.matches(&other));
        let moved = (rect.translate(egui::vec2(1.0, 0.0)), actual.1.clone());
        assert!(!receipt.matches(&moved));
        drop(moved);
        drop(actual);
        drop(callback);
        assert!(weak.upgrade().is_none()); // receipt itself survives without keeping Context alive
        assert!(!receipt.matches(&other));
        let veil = (rect, egui::Shape::rect_filled(rect, 0.0, egui::Color32::BLACK));
        let stamped = PresetSlotInk::capture(&veil).unwrap();
        assert!(stamped.matches(&veil));
        assert!(!stamped.matches(&(rect, egui::Shape::Noop)));
    }

    #[test]
    fn m27t_modal_merge_requires_one_shot_current_root_mapping() {
        let root = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 160.0));
        assert!(RootCallbackStamp::new(7, 11, root.translate(egui::vec2(1.0, 0.0)), 1.25).is_none());
        let stamp = RootCallbackStamp::new(7, 11, root, 1.25).unwrap();
        let executed = AtomicBool::new(false);
        assert!(stamp.claim(&executed, 8, 12, [400, 200], 1.25));
        assert!(!stamp.claim(&executed, 8, 12, [400, 200], 1.25));
        let stale = AtomicBool::new(false);
        assert!(!stamp.claim(&stale, 8, 13, [400, 200], 1.25));
        assert!(!stamp.claim(&stale, 8, 12, [400, 200], 1.25));
    }

    #[test]
    fn m27a_replaced_renderer_retires_fake_resources_without_reusing_old_admission() {
        let ctx = Context::default();
        let mut first = PowerBackdrop::new(&ctx, true);
        let old = ctx.data(|d| d.get_temp::<State>(key(false))).unwrap();
        let pair = Arc::new(AtomicBool::new(true));
        old.lock().unwrap().resources = Some(Resources {
            side_source: Some(SavedSideSource { pair, mapping: RenderMapping::new([80, 60], 1.0, glow::BACK, false),
                blitted: false }),
            ..Default::default()
        });
        let _no_renderer = PowerBackdrop::new(&ctx, false);
        {
            let old = old.lock().unwrap();
            assert!(old.failed);
            assert!(old.resources.as_ref().unwrap().side_source.is_none());
        }
        assert!(ctx.data(|d| d.get_temp::<State>(key(false))).is_none());
        assert!(ctx.data(|d| d.get_temp::<State>(key(true))).is_none());

        let _new_owner = PowerBackdrop::new(&ctx, true);
        let current = ctx.data(|d| d.get_temp::<State>(key(false))).unwrap();
        assert!(!Arc::ptr_eq(&old, &current));
        assert!(!current.lock().unwrap().failed);
        // Without a real GL context no handle is destroyed through it.
        // The old owner retires its fake resource independently.
        first.on_exit(None);
        assert!(old.lock().unwrap().resources.is_none());
        assert!(!current.lock().unwrap().failed);
    }

    #[test]
    fn m27a_modal_software_crop_matches_gl_px_after_resize_and_scale() {
        use egui::{pos2, vec2};
        for (logical, ppp, size) in [([80.0, 60.0], 1.0, [80, 60]),
            ([100.0, 70.0], 1.25, [125, 88]), ([60.0, 45.0], 2.0, [120, 90])]
        {
            let root = Rect::from_min_size(pos2(0.0, 0.0), vec2(logical[0], logical[1]));
            let clip = root.intersect(Rect::from_min_max(pos2(3.4, 9.1), pos2(42.7, 35.6)));
            let expected = RootCallbackStamp::new(0, 0, root, ppp).unwrap();
            assert_eq!(expected.root_size_px, size);
            let px = PaintCallbackInfo { viewport: root, clip_rect: clip,
                pixels_per_point: ppp, screen_size_px: size }.clip_rect_in_pixels();
            let [w, h] = size.map(|v| v as usize);
            let top = h as i32 - px.from_bottom_px - px.height_px;
            let gpu_crop = Rect::from_min_size(pos2(px.left_px as f32, top as f32),
                vec2(px.width_px as f32, px.height_px as f32));
            let sw_crop = Rect::from_min_max(pos2(clip.left() * ppp, clip.top() * ppp),
                pos2(clip.right() * ppp, clip.bottom() * ppp));
            let mut a = vec![0u8; w * h * 4];
            for (i, dst) in a.chunks_exact_mut(4).enumerate() {
                dst.copy_from_slice(&[(i % 255) as u8, 70, (i % 63) as u8, (i % 179) as u8]);
            }
            let mut b = a.clone();
            let kernel = BlurKernel::new(1.5, ppp).unwrap();
            assert!(shared::blur_rgba8(&mut a, w, h, gpu_crop, &kernel));
            assert!(shared::blur_rgba8(&mut b, w, h, sw_crop, &kernel));
            assert_eq!(a, b);
        }
    }

    #[test]
    fn pixel_probe_is_explicit_once_and_not_spent_by_animation_or_legacy_trace() {
        use std::ffi::OsStr;
        let fresh = AtomicBool::new(false);
        assert_eq!(trace_mode(None), TraceMode::Off);
        assert_eq!(trace_mode(Some(OsStr::new("true"))), TraceMode::Off);
        assert_eq!(trace_mode(Some(OsStr::new("1"))), TraceMode::Branch);
        let mode = trace_mode(Some(OsStr::new("sample-once")));
        assert!(!claim_probe(mode, false, &fresh));
        assert!(!claim_probe(TraceMode::Branch, true, &fresh));
        assert!(claim_probe(mode, true, &fresh));
        assert!(!claim_probe(mode, true, &fresh));
        let roi_mode = trace_mode(Some(OsStr::new("roi-once")));
        assert_eq!(roi_mode, TraceMode::RoiOnce);
        assert!(!claim_probe(roi_mode, true, &fresh));
        let separate = AtomicBool::new(false);
        assert!(!claim_probe(roi_mode, false, &separate));
        assert!(claim_probe(roi_mode, true, &separate));
        assert!(!claim_probe(mode, true, &separate));
        let stages_mode = trace_mode(Some(OsStr::new("stages-once")));
        assert_eq!(stages_mode, TraceMode::StagesOnce);
        assert!(!claim_probe(stages_mode, true, &separate));
        let fresh_stages = AtomicBool::new(false);
        assert!(!claim_probe(stages_mode, false, &fresh_stages));
        assert!(claim_probe(stages_mode, true, &fresh_stages));
        assert!(!claim_probe(roi_mode, true, &fresh_stages));
    }

    #[test]
    fn pixel_probe_stays_inside_clip_and_reports_rgb_deltas_not_alpha() {
        assert_eq!(probe_tile([2, 3, 15, 32]), None);
        assert_eq!(probe_tile([2, 3, 16, 16]), Some([2, 3, 16, 16]));
        assert_eq!(probe_tile([2, 3, 32, 48]), Some([10, 19, 16, 16]));
        let mut rgba = [0u8; PROBE_BYTES];
        for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
            px[0] = (i % 16) as u8;
            px[1] = (i / 16) as u8 * 2;
            px[3] = i as u8;
        }
        assert_eq!(summarize_probe(&rgba), PixelProbe {
            horizontal_rgb_delta: 240,
            vertical_rgb_delta: 480,
        });
    }

    #[test]
    fn qam_fixed_roi_requires_exact_surface_and_full_exposed_clip() {
        let all = [0,0,1180,1080];
        assert_eq!(qa_roi_gl([1920,1080],all,QA_ROIS_TOP[0]),Some([560,250,310,300]));
        assert_eq!(qa_roi_gl([1920,1080],all,QA_ROIS_TOP[1]),Some([870,250,310,300]));
        assert_eq!(qa_roi_gl([1920,1080],[0,0,1179,1080],QA_ROIS_TOP[1]),None);
        assert_eq!(qa_roi_gl([1920,1080],[0,251,1180,829],QA_ROIS_TOP[0]),None);
        assert_eq!(qa_roi_gl([1280,720],all,QA_ROIS_TOP[0]),None);
    }

    #[test]
    fn qam_roi_aggregate_counts_rgb_and_neighbors_not_alpha() {
        let pixels = [0,0,0,255, 1,0,0,0, 0,2,0,99, 1,2,0,3];
        assert_eq!(summarize_roi(&pixels,2,2),Some(RoiProbe { pixels:4,rgb_sum:6,
            horizontal_rgb_delta:2,vertical_rgb_delta:4 }));
        assert_eq!(summarize_roi(&pixels,2,3),None);
        assert_eq!(summarize_roi(&pixels,0,0),None);
    }

    #[test]
    fn qam_copy_evidence_distinguishes_equal_aggregates_from_exact_rgb() {
        let root = [0,0,0,255, 1,0,0,0, 0,2,0,99, 1,2,0,3];
        let swapped = [1,2,0,255, 0,2,0,0, 1,0,0,99, 0,0,0,3];
        assert_eq!(summarize_roi(&root, 2, 2), summarize_roi(&swapped, 2, 2));
        assert_eq!(rgb_mismatched_pixels(&root, &swapped), Some(4));
        let mut only_alpha = root;
        for px in only_alpha.chunks_exact_mut(4) {
            px[3] = 255 - px[3];
        }
        assert_eq!(rgb_mismatched_pixels(&root, &only_alpha), Some(0));
        assert_eq!(rgb_mismatched_pixels(&root, &only_alpha[..12]), None);
        assert_eq!(rgb_mismatched_pixels(&root[..15], &only_alpha[..15]), None);
        assert_eq!(rgb_mismatched_pixels(&[], &[]), None);
    }

    #[test]
    fn real_root_glow_adapter_submits_current_frame_callback_before_ink() {
        use egui::{Color32, RawInput, Shape, pos2, vec2};
        let bounds = Rect::from_min_size(pos2(5.0, 7.0), vec2(100.0, 80.0));
        let exposed = Rect::from_min_max(bounds.min, pos2(60.0, bounds.bottom()));
        let panel = Rect::from_min_max(pos2(60.0, bounds.top()), bounds.max);
        let veil = Color32::from_black_alpha(179);
        for (has_glow, allow_blur) in [(false, true), (true, true), (true, false)] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let _owner = PowerBackdrop::new(&ctx, has_glow);
            // A new scene on each pass: verify actual vendor callback type and
            // paint order, not a CPU surrogate or a demand for a GL device.
            for base in [Color32::BLUE, Color32::GREEN] {
                let mut out = ctx.run_ui(RawInput::default(), |ui| {
                    let p = ui.painter().with_clip_rect(bounds);
                    p.rect_filled(bounds, 0.0, base);
                    paint_launcher_qam_backdrop(&p, bounds, 60.0, 1.0, 1.0, allow_blur);
                    p.rect_filled(panel, 0.0, Color32::MAGENTA);
                });
                textures.finish(&mut out);
                let ink = |color| out.shapes.iter().position(|shape| {
                    matches!(&shape.shape, Shape::Rect(r) if r.fill == color)
                }).unwrap();
                let marks: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, shape)| {
                    match &shape.shape {
                        Shape::Callback(mark) => Some((i, shape.clip_rect, mark)),
                        _ => None,
                    }
                }).collect();
                assert_eq!(marks.len(), usize::from(has_glow && allow_blur));
                // Exactly ONE 0.70 pure-black dim rect on exposed, zero duplicate scrims.
                assert_eq!(
                    out.shapes.iter().filter(|shape| matches!(&shape.shape,
                        Shape::Rect(r) if r.rect == exposed && r.fill == veil)).count(),
                    1
                );
                assert!(ink(base) < ink(veil) && ink(veil) < ink(Color32::MAGENTA));
                if let Some((i, clip, marker)) = marks.first() {
                    assert!(ink(base) < *i && *i < ink(veil));
                    assert_eq!(*clip, exposed);
                    assert_eq!(marker.rect, exposed);
                    assert!(marker.callback.is::<CallbackFn>());
                }
            }
        }

        // Left Main Menu shares the same BackgroundGlass Glow transport on the right exposed canvas.
        let right_exposed = Rect::from_min_max(pos2(45.0, bounds.top()), bounds.max);
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let _owner = PowerBackdrop::new(&ctx, true);
        let mut menu_out = ctx.run_ui(RawInput::default(), |ui| {
            let p = ui.painter().with_clip_rect(bounds);
            paint_launcher_side_drawer_blur(
                &p,
                right_exposed,
                shared::BACKGROUND_GLASS_BLUR_CSS_PX,
                1.0,
                1.0,
            );
            p.rect_filled(bounds, 0.0, veil);
        });
        textures.finish(&mut menu_out);
        let cb_idx = menu_out.shapes.iter().position(|s| matches!(&s.shape,
            Shape::Callback(m) if m.rect == right_exposed && m.callback.is::<CallbackFn>())).unwrap();
        let dim_idx = menu_out.shapes.iter().position(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == bounds && r.fill == veil)).unwrap();
        assert!(cb_idx < dim_idx);
    }


    #[test]
    fn m33a_side_drawer_body_overlap_retires_pending_pair_marker() {
        use egui::{Color32, RawInput, Shape, pos2};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let _owner = PowerBackdrop::new(&ctx, true);
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(480.0, 270.0));
        let body = full.with_max_y(240.0);
        let exposed = body.with_min_x(140.0);
        let mut admitted = false;
        let mut overlapping = true;
        let mut pending_before = false;
        let mut pending_after = true;

        let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(full);
            let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), ctx.viewport_id()));
            admitted = paint_launcher_side_drawer_blur(&p, exposed, 8.0, 1.42, 1.0);
            pending_before = ctx.data(|d| d.get_temp::<SideMarker>(key).is_some());
            shared::paint_launcher_body_glass_dim(&p, body, 1.0);
            overlapping = paint_launcher_side_drawer_blur(&p, exposed, 8.0, 1.42, 1.0);
            pending_after = ctx.data(|d| d.get_temp::<SideMarker>(key).is_some());
        });
        textures.finish(&mut out);
        assert!(admitted && pending_before);
        assert!(!overlapping && !pending_after);
        let shapes = out.shapes.iter().filter_map(|entry| match &entry.shape {
            Shape::Callback(marker) => {
                assert!(marker.callback.is::<CallbackFn>());
                Some((marker.rect, true))
            }
            Shape::Rect(veil) if veil.fill == Color32::from_black_alpha(179) => {
                Some((veil.rect, false))
            }
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(shapes, vec![(exposed, true), (body, false)]);
    }
    #[test]
    fn launcher_qam_footer_shares_current_glass_and_fades_without_accumulating() {
        use egui::{Color32, RawInput, Shape, pos2};
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(240.0, 180.0));
        let aperture = Rect::from_min_max(pos2(0.0, 25.0), pos2(240.0, 160.0));
        let footer = Rect::from_min_max(pos2(0.0, 160.0), full.max);
        let chrome = Color32::from_rgba_unmultiplied(20, 34, 49, 127);
        for (has_glow, ordinary) in [(true, true), (false, true), (true, false)] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let _owner = PowerBackdrop::new(&ctx, has_glow);
            for (extent, base) in [
                (0.0_f32, Color32::BLUE), (0.45, Color32::GREEN),
                (1.0, Color32::BLUE), (0.35, Color32::GREEN),
                (0.0, Color32::BLUE), (1.0, Color32::GREEN),
            ] {
                let left = full.right() - 70.0 * extent;
                let body = Rect::from_min_max(aperture.min, pos2(left, aperture.bottom()));
                let veil = Color32::from_black_alpha((255.0 * 0.70 * extent).round() as u8);
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(full);
                    p.rect_filled(full, 0.0, base);
                    paint_launcher_qam_backdrop(&p, aperture, left, 1.42, extent, ordinary);
                    if has_glow && ordinary && extent > 0.0 {
                        // The production adjacent marker path has consumed
                        // the body's planning entry, not left a second root.
                        let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), ctx.viewport_id()));
                        assert!(ctx.data(|d| d.get_temp::<SideMarker>(key)).is_none());
                    }
                    p.rect_filled(footer, 0.0, chrome);
                });
                textures.finish(&mut out);
                let expected = if extent <= 0.0 {
                    vec![]
                } else if ordinary {
                    vec![body, footer]
                } else {
                    vec![body]
                };
                let masks: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, s)| match &s.shape {
                    Shape::Rect(r) if r.fill == veil => Some((i, r.rect)),
                    _ => None,
                }).collect();
                assert_eq!(masks.iter().map(|&(_, r)| r).collect::<Vec<_>>(), expected);
                assert!(!body.intersect(footer).is_positive());
                let markers: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, s)| match &s.shape {
                    Shape::Callback(mark) => {
                        assert!(mark.callback.is::<CallbackFn>());
                        assert_eq!(s.clip_rect, mark.rect);
                        Some((i, mark.rect))
                    }
                    _ => None,
                }).collect();
                if has_glow && ordinary && extent > 0.0 {
                    assert_eq!(markers.iter().map(|&(_, r)| r).collect::<Vec<_>>(), expected);
                    assert!(markers[0].0 < markers[1].0 && markers[1].0 < masks[0].0);
                } else {
                    assert!(markers.is_empty());
                }
                let chrome_index = out.shapes.iter().position(|s|
                    matches!(&s.shape, Shape::Rect(r) if r.rect == footer && r.fill == chrome)
                ).unwrap();
                assert!(masks.iter().all(|&(i, _)| i < chrome_index));
            }
        }
    }

    #[test]
    fn w39_side_capture_source_is_single_use_and_cannot_cross_pair() {
        let a = Arc::new(AtomicBool::new(true));
        let b = Arc::new(AtomicBool::new(true));
        let mapping = RenderMapping::new([1920, 1080], 1.0, glow::BACK, false);
        let save = |pair: &Arc<AtomicBool>, blitted| Some(SavedSideSource { pair: pair.clone(), mapping, blitted });
        let mut source = save(&a, false);
        assert_eq!(take_side_source(&SideCapture::Footer(a.clone()), mapping, &mut source), Ok(Some(false)));
        assert_eq!(take_side_source(&SideCapture::Footer(a.clone()), mapping, &mut source), Err(()));
        source = save(&a, true);
        assert_eq!(take_side_source(&SideCapture::Footer(b), mapping, &mut source), Err(()));
        assert!(source.is_none());
        source = save(&a, true);
        assert_eq!(take_side_source(&SideCapture::Independent, mapping, &mut source), Ok(None));
        assert!(source.is_none());
    }

    #[test]
    fn w41_same_size_new_ppp_and_wrong_root_never_reuse_paired_capture() {
        let pair = Arc::new(AtomicBool::new(true));
        let original = RenderMapping::new([1920, 1080], 1.0, glow::BACK, false);
        for mapping in [
            RenderMapping::new([1920, 1080], 1.25, glow::BACK, false),
            RenderMapping::new([1920, 1080], 1.0, glow::FRONT, false),
            RenderMapping::new([1280, 720], 1.0, glow::BACK, false),
            RenderMapping::new([1920, 1080], 1.0, glow::BACK, true),
        ] {
            let mut source = Some(SavedSideSource { pair: pair.clone(), mapping: original, blitted: false });
            assert_eq!(take_side_source(&SideCapture::Footer(pair.clone()), mapping, &mut source), Err(()));
            assert!(source.is_none());
        }
        assert!(exact_callback_ppp(1.25, 1.25));
        assert!(!exact_callback_ppp(1.0, 1.25));
        assert!(!exact_callback_ppp(f32::NAN, f32::NAN));
        let mut cache = Cache::default();
        cache.resources = Some(Resources {
            side_source: Some(SavedSideSource { pair: pair.clone(), mapping: original, blitted: true }),
            ..Default::default()
        });
        assert!(cache.retire_side_source().is_some());
        assert!(cache.retire_side_source().is_none());
        assert_eq!(take_side_source(&SideCapture::Footer(pair), original,
            &mut cache.resources.as_mut().unwrap().side_source), Err(()));
    }

    #[test]
    fn w39_side_glass_pair_requires_adjacent_same_pass_footer() {
        use egui::{RawInput, pos2};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let _gl = PowerBackdrop::new(&ctx, true);
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(200.0, 120.0));
        let body = Rect::from_min_max(pos2(60.0, 0.0), pos2(200.0, 100.0));
        let footer = Rect::from_min_max(pos2(0.0, 100.0), full.max);
        for intervening in [false, true] {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(full);
                let body_marker=paint_launcher_side_drawer_blur(&p, body, 8.0, 1.0, 1.0);
                assert!(body_marker);
                let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), ctx.viewport_id()));
                let previous = ctx.data(|d| d.get_temp::<SideMarker>(key)).unwrap();
                assert!(!previous.pair.load(Ordering::Acquire));
                let wrong_frame = SideMarker { frame: previous.frame + 1, index: previous.index + 1,
                    rect: footer, ..previous.clone() };
                assert!(!is_adjacent_footer(&previous, &wrong_frame, full.bottom()));
                let wrong_pass = SideMarker { pass: previous.pass + 1, frame: previous.frame,
                    ..wrong_frame.clone() };
                assert!(!is_adjacent_footer(&previous, &wrong_pass, full.bottom()));
                if intervening { p.rect_filled(body, 0.0, egui::Color32::BLUE); }
                paint_launcher_side_drawer_footer_blur(&p, footer, 8.0, 1.0, 1.0, body_marker);
                assert_eq!(previous.pair.load(Ordering::Acquire), !intervening);
                assert!(ctx.data(|d| d.get_temp::<SideMarker>(key)).is_none());
            });
            textures.finish(&mut out);
            assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Callback(_))).count(),
                if intervening {1}else{2});
        }
    }

    #[test]
    fn w47_short_body_and_taller_footer_share_one_current_pre_glass_source() {
        use egui::{RawInput, pos2};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let _gl = PowerBackdrop::new(&ctx, true);
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(207.0, 111.0));
        let body = Rect::from_min_max(pos2(42.0, 45.0), pos2(207.0, 74.0));
        let footer = Rect::from_min_max(pos2(0.0, 74.0), full.max);
        assert!(body.height() < footer.height());
        for pass in 0..3 {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(full);
                let body_marker=paint_launcher_side_drawer_blur(&p, body, 8.0, 1.25, 1.0);
                assert!(body_marker);
                let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), ctx.viewport_id()));
                let prior = ctx.data(|d| d.get_temp::<SideMarker>(key)).unwrap();
                assert!(!prior.pair.load(Ordering::Acquire));
                if pass == 1 {
                    p.rect_filled(body, 0.0, egui::Color32::BLUE);
                }
                paint_launcher_side_drawer_footer_blur(&p, footer, 8.0, 1.25, 1.0, body_marker);
                assert_eq!(prior.pair.load(Ordering::Acquire), pass != 1);
                assert!(ctx.data(|d| d.get_temp::<SideMarker>(key)).is_none());
            });
            textures.finish(&mut out);
            assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Callback(_))).count(),
                if pass==1 {1}else{2});
        }
    }

    #[test]
    fn w51_invalid_blur_does_not_split_batches_or_register_a_body() {
        use egui::{Color32, RawInput, Shape, pos2};
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(420.0, 240.0));
        let body = full.with_max_y(200.0);
        for has_glow in [false, true] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let _gl = PowerBackdrop::new(&ctx, has_glow);
            for (scale, extent, valid) in [(1.0, 0.025, false), (1.25, 1.0, true),
                (6.0, 1.0, false), (1.5, 0.5, true)]
            {
                let submitted = has_glow && valid;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(full);
                    let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), ctx.viewport_id()));
                    paint_launcher_qam_backdrop(&p, body, 300.0, scale, extent, true);
                    // Independent actual apertures: QAM exposed left and its
                    // full-width footer, top-right dialog, then bottom-right
                    // side marker. Keep this kernel test independent from
                    // the explicit full-root mixed-family suppression test.
                    let dialog = body.with_min_x(300.0).with_max_y(100.0);
                    paint_dialog_backdrop(&p, dialog, scale, extent);
                    let left = paint_launcher_side_drawer_blur(&p, body.with_min_x(300.0).with_min_y(100.0), 8.0, scale, extent);
                    assert_eq!(left, submitted);
                    let planned = ctx.data(|d| d.get_temp::<SideMarker>(key));
                    assert_eq!(planned.is_some_and(|m| m.pass == ctx.cumulative_pass_nr()), submitted);
                });
                textures.finish(&mut out);
                let count = out.shapes.iter().filter(|s| matches!(&s.shape, Shape::Callback(_))).count();
                assert_eq!(count, if submitted { 4 } else { 0 });
                for (dim, count) in [(shared::QAM_BACKDROP_DIM, 2), (shared::D01_DIM, 1)] {
                    let veil = Color32::from_black_alpha((255.0 * dim * extent).round() as u8);
                    let actual = out.shapes.iter().filter(|s| matches!(&s.shape,
                        Shape::Rect(r) if r.fill == veil)).count();
                    assert_eq!(actual, count);
                }
            }
        }
    }


    #[test]
    fn w53_full_root_dialog_and_qam_original_overlap_never_double_dim_or_capture() {
        use egui::{RawInput, Shape, pos2};
        fn alpha_at(shape: &Shape, pt: egui::Pos2, alphas: &mut Vec<u8>) {
            match shape {
                Shape::Vec(inner) => inner.iter().for_each(|s| alpha_at(s, pt, alphas)),
                Shape::Rect(r) if r.rect.contains(pt) && r.fill.r() == 0
                    && r.fill.g() == 0 && r.fill.b() == 0 && r.fill.a() != 0 =>
                    alphas.push(r.fill.a()),
                _ => {},
            }
        }
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(420.0, 240.0));
        let body = full.with_max_y(200.0);
        for has_glow in [false, true] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let _owner = PowerBackdrop::new(&ctx, has_glow);
            for (scale, extent, valid) in [(1.0, 0.025, false), (1.25, 1.0, true),
                (6.0, 1.0, false), (1.5, 0.5, true)]
            {
                for dialog_first in [false, true] {
                    let mut left = true;
                    let mut pending_pair = true;
                    let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                        let p = ui.painter().with_clip_rect(full);
                        let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), ctx.viewport_id()));
                        // Preserve the exact prior full-root dialog vs QAM
                        // geometry, including the right-side attempt and footer.
                        if dialog_first {
                            paint_dialog_backdrop(&p, full, scale, extent);
                            paint_launcher_qam_backdrop(&p, body, 300.0, scale, extent, true);
                        } else {
                            paint_launcher_qam_backdrop(&p, body, 300.0, scale, extent, true);
                            paint_dialog_backdrop(&p, full, scale, extent);
                        }
                        left = paint_launcher_side_drawer_blur(&p, body.with_min_x(300.0), 8.0, scale, extent);
                        pending_pair = ctx.data(|d| d.get_temp::<SideMarker>(key)).is_some();
                    });
                    textures.finish(&mut out);
                    assert!(!left && !pending_pair);
                    let expected = (255.0 * shared::D01_DIM * extent).round() as u8;
                    for point in [pos2(150., 100.), pos2(360., 100.), pos2(210., 220.)] {
                        let mut alphas = Vec::new();
                        for entry in &out.shapes {
                            if entry.clip_rect.contains(point) { alpha_at(&entry.shape, point, &mut alphas); }
                        }
                        assert_eq!(alphas, vec![expected], "overlap and exclusive strip {point:?}");
                    }
                    let callbacks: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                        Shape::Callback(cb) => Some(cb), _ => None,
                    }).collect();
                    let expected_rects = if has_glow && valid {
                        if dialog_first { vec![full] }
                        else { vec![body.with_max_x(300.0), full.with_min_y(body.bottom())] }
                    } else { vec![] };
                    assert_eq!(callbacks.iter().map(|cb| cb.rect).collect::<Vec<_>>(), expected_rects);
                    assert!(callbacks.iter().all(|cb| cb.callback.is::<CallbackFn>()));
                }
            }
        }
    }

    #[test]
    fn w51_adjacent_independent_glass_does_not_claim_previous_body() {
        use egui::{RawInput, pos2};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let _gl = PowerBackdrop::new(&ctx, true);
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 240.0));
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(full);
            assert!(paint_launcher_side_drawer_blur(&p, full.with_max_y(200.0), 8.0, 1.0, 1.0));
            let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), ctx.viewport_id()));
            let prior = ctx.data(|d| d.get_temp::<SideMarker>(key)).unwrap();
            paint_launcher_side_drawer_footer_blur(&p, full.with_min_y(200.0), 8.0, 1.0, 1.0, false);
            assert!(!prior.pair.load(Ordering::Acquire));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w50_left_footer_rejects_unpaired_clip_and_scale_without_accumulating_on_return() {
        use egui::{Color32, RawInput, Shape, pos2};
        let full=Rect::from_min_max(pos2(0.0,0.0),pos2(240.0,180.0));
        let body=Rect::from_min_max(pos2(72.0,25.0),pos2(240.0,160.0));
        let footer=Rect::from_min_max(pos2(0.0,160.0),full.max);
        let body_clip=Rect::from_min_max(full.min,pos2(full.right(),159.0));
        let dim=Color32::from_black_alpha(179);
        for has_glow in [true,false] {
            let ctx=Context::default();
            let mut textures = FrameTextures::default();
            let _owner=PowerBackdrop::new(&ctx,has_glow);
            // Settle, clipped body, changed sigma, no body (e.g. retired
            // panel), new same-pass settle. An actual marker, not call order
            // alone, determines whether independent footer capture is safe.
            for case in [0,1,2,3,0] {
                let mut out=ctx.run_ui(RawInput{screen_rect:Some(full),..Default::default()},|ui|{
                    let p=ui.painter().with_clip_rect(full);
                    let bp=if case==1 {p.with_clip_rect(body_clip)}else{p.clone()};
                    p.rect_filled(full,0.0,Color32::GREEN);
                    let marked=case!=3&&paint_launcher_side_drawer_blur(&bp,body,8.0,1.42,1.0);
                    assert_eq!(marked,has_glow&&case!=3);
                    paint_launcher_side_drawer_footer_blur(&p.with_clip_rect(footer),
                        footer,8.0,if case==2{1.25}else{1.42},1.0,marked);
                    // Real caller retains its single dim on disjoint surfaces,
                    // even when the footer callback was rejected.
                    shared::paint_background_glass_footer_dim(&p,footer,shared::BACKGROUND_GLASS_DIM,1.0);
                    if case!=3{p.rect_filled(body,0.0,dim);}
                });
                textures.finish(&mut out);
                let callbacks=out.shapes.iter().filter_map(|entry| match &entry.shape {
                    Shape::Callback(mark)=>Some(mark.rect),_=>None,
                }).collect::<Vec<_>>();
                let expected=if !has_glow{vec![]}else{match case{
                    0=>vec![body,footer],1=>vec![body.intersect(body_clip)],
                    2=>vec![body],3=>vec![footer],_=>unreachable!(),
                }};
                assert_eq!(callbacks,expected,"has_glow={has_glow} case={case}");
                assert_eq!(out.shapes.iter().filter(|entry|matches!(&entry.shape,
                    Shape::Rect(r) if r.rect==footer&&r.fill==dim)).count(),1);
                assert_eq!(out.shapes.iter().filter(|entry|matches!(&entry.shape,
                    Shape::Rect(r) if r.rect==body&&r.fill==dim)).count(),usize::from(case!=3));
            }
        }
    }

    #[test]
    fn w52_m26l_root_preset_replaces_owned_slots_on_aperture_change_then_reopens() {
        use egui::{Color32, RawInput, Shape, pos2};
        let root=Rect::from_min_max(pos2(0.,0.),pos2(240.,180.));
        for glow in [false,true] {
            for reserved in [false,true] {
                let ctx=Context::default();
                let mut textures = FrameTextures::default();
                let _owner=PowerBackdrop::new(&ctx,glow);
                let mut out=ctx.run_ui(RawInput{screen_rect:Some(root),..Default::default()},|ui|{
                    let p=ui.painter().with_clip_rect(root);
                    if reserved {reserve_qam_preset_glass(&p,root);}
                    let hdr=p.rect_filled(root.with_max_y(18.),0.,Color32::GREEN);
                    let a=root.with_min_y(22.).with_max_y(145.);
                    let b=root.with_min_y(35.).with_max_y(145.);
                    assert!(paint_root_qam_preset_backdrop(&p,root,a,1.));
                    let key=preset_submission_key(&p);
                    let old=ctx.data(|d|d.get_temp::<PresetGlassSubmission>(key)).unwrap();
                    assert!(paint_root_qam_preset_backdrop(&p,root,b,1.25));
                    let next=ctx.data(|d|d.get_temp::<PresetGlassSubmission>(key)).unwrap();
                    assert_eq!(old.slots,next.slots);
                    assert_ne!(old.glass,next.glass);
                    assert!(preset_ink_matches(&p,next.slots,&next.ink));
                    assert!(!paint_root_qam_preset_backdrop(&p,root,b.with_max_x(190.),1.25));
                    assert!(backdrop_slot_ink(&p,next.slots).unwrap().iter().all(|(_,s)|matches!(s,Shape::Noop)));
                    assert!(paint_root_qam_preset_backdrop(&p,root,b,1.25));
                    let still=ctx.graphics(|g|g.get(p.layer_id()).unwrap().all_entries().nth(hdr.0).unwrap().shape.clone());
                    assert!(matches!(still,Shape::Rect(r) if r.fill==Color32::GREEN));
                });
                textures.finish(&mut out);
                let mask_rect=if reserved {root}else{root.with_min_y(35.)};
                assert_eq!(out.shapes.iter().filter(|s|matches!(&s.shape,Shape::Rect(r)
                    if r.fill==Color32::from_black_alpha(217) && r.rect==mask_rect)).count(),1);
                assert_eq!(out.shapes.iter().filter(|s|matches!(&s.shape,Shape::Rect(r)
                    if r.fill==Color32::from_black_alpha(217))).count(),1);
                assert_eq!(out.shapes.iter().filter(|s|matches!(&s.shape,Shape::Callback(_))).count(),usize::from(glow));
            }
        }
    }

    #[test]
    fn w52_m26l_physical_callback_mapping_requires_same_root_size_and_dpr() {
        use egui::pos2;
        let root=Rect::from_min_max(pos2(0.,0.),pos2(1280./1.42,720./1.42));
        assert_eq!(callback_screen_size(root,1.42),Some([1280,720]));
        assert!(exact_callback_mapping([1280,720],1.42,[1280,720],1.42));
        assert!(!exact_callback_mapping([1280,720],1.42,[1281,720],1.42));
        assert!(!exact_callback_mapping([1280,720],1.42,[1280,720],1.));
        assert_eq!(callback_screen_size(root.translate(egui::vec2(1.,0.)),1.42),None);
        assert_eq!(callback_screen_size(root,f32::NAN),None);
    }

    #[test]
    fn qam_can_reselect_current_root_buffer_but_never_uses_stale_front() {
        assert_eq!(
            same_draw_read_buffer(glow::BACK, glow::FRONT, true, false),
            Some(glow::BACK)
        );
        assert_eq!(
            same_draw_read_buffer(glow::BACK, glow::NONE, true, true),
            Some(glow::BACK)
        );
        assert_eq!(
            same_draw_read_buffer(glow::BACK, glow::FRONT, false, false),
            None
        );
        assert_eq!(
            same_draw_read_buffer(glow::NONE, glow::FRONT, true, false),
            None
        );
        assert_eq!(
            same_draw_read_buffer(glow::FRONT_AND_BACK, glow::FRONT, true, false),
            None
        );
        assert_eq!(
            same_draw_read_buffer(glow::COLOR_ATTACHMENT0, glow::BACK, true, true),
            None
        );
    }

    #[test]
    fn qam_uses_only_valid_same_frame_gpu_capture_routes() {
        assert_eq!(capture_strategy(true, 0), Some(Capture::TryCopyThenBlit));
        assert_eq!(capture_strategy(true, 4), Some(Capture::BlitOnly));
        assert_eq!(capture_strategy(false, 0), Some(Capture::CopyOnly));
        assert_eq!(capture_strategy(false, 4), None);
    }

    #[test]
    fn m28j_gl_color_encoding_fence_keeps_single_luminance_across_copy_blit_and_srgb() {
        assert_eq!(root_color_attachment(glow::BACK, true), glow::BACK);
        assert_eq!(root_color_attachment(glow::FRONT, true), glow::BACK);
        assert_eq!(root_color_attachment(glow::BACK, false), glow::BACK_LEFT);
        assert_eq!(root_color_attachment(glow::FRONT, false), glow::FRONT_LEFT);
        assert_eq!(root_color_attachment(glow::BACK_RIGHT, false), glow::BACK_RIGHT);

        // GLES3: both Copy and Blit must require LINEAR to prevent hardware double-gamma.
        for blitting in [false, true] {
            assert!(root_color_encoding_permits_blur(true, false, blitting, Some(glow::LINEAR)));
            assert!(!root_color_encoding_permits_blur(true, false, blitting, Some(glow::SRGB)));
            assert!(!root_color_encoding_permits_blur(true, false, blitting, None));
        }
        // Desktop GL with FRAMEBUFFER_SRGB enabled: both Copy and Blit require LINEAR.
        for blitting in [false, true] {
            assert!(root_color_encoding_permits_blur(false, true, blitting, Some(glow::LINEAR)));
            assert!(!root_color_encoding_permits_blur(false, true, blitting, Some(glow::SRGB)));
            assert!(!root_color_encoding_permits_blur(false, true, blitting, None));
        }
        // Desktop GL with FRAMEBUFFER_SRGB disabled: raw Copy matches software on both encodings,
        // while Blit still requires LINEAR so the driver cannot linearize sRGB into RGBA8.
        assert!(root_color_encoding_permits_blur(false, false, false, Some(glow::LINEAR)));
        assert!(root_color_encoding_permits_blur(false, false, false, Some(glow::SRGB)));
        assert!(root_color_encoding_permits_blur(false, false, true, Some(glow::LINEAR)));
        assert!(!root_color_encoding_permits_blur(false, false, true, Some(glow::SRGB)));
        assert!(!root_color_encoding_permits_blur(false, false, true, None));
    }

    #[test]
    fn m28j_root_preset_and_nested_dialog_share_one_d01_veil_and_clean_switch_footer() {
        use egui::{Color32, RawInput, Shape, pos2};
        let root = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
        let body = Rect::from_min_max(pos2(0.0, 20.0), pos2(320.0, 170.0));
        let footer = Rect::from_min_max(pos2(0.0, 170.0), root.max);
        let d01 = Color32::from_black_alpha(217);

        for has_glow in [false, true] {
            for reserved in [false, true] {
                let ctx = Context::default();
                let _owner = PowerBackdrop::new(&ctx, has_glow);

                // Preset first, then nested dialog + Power modal in the same pass:
                // strictly one D01 veil and one blur callback (when Glow is present).
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(root);
                    if reserved {
                        reserve_qam_preset_glass(&p, root);
                    }
                    assert!(paint_root_qam_preset_backdrop(&p, root, body, 1.42));
                    paint_dialog_backdrop(&p, body, 1.42, 1.0);
                    paint_power_backdrop(&p, body, 1.42, 1.0, true);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.fill == d01)).count(), 1);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(_))).count(), usize::from(has_glow));

                // Dialog first on full root, then preset in the same pass: preset leaves
                // its slots as Noop so nothing double-darkens or reblurs.
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(root);
                    if reserved {
                        reserve_qam_preset_glass(&p, root);
                    }
                    paint_dialog_backdrop(&p, root, 1.42, 1.0);
                    assert!(paint_root_qam_preset_backdrop(&p, root, body, 1.42));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.fill == d01)).count(), 1);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(_))).count(), usize::from(has_glow));
            }
        }

        // Narrow QAM with zero exposed body emits an independent footer blur without
        // leaving a dangling SideMarker; a footer already veiled in this pass skips
        // redundant side-drawer footer blur and leaves body's pair flag unset.
        let ctx = Context::default();
        let _owner = PowerBackdrop::new(&ctx, true);
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(root);
            paint_launcher_qam_backdrop(&p, body, 0.0, 1.0, 1.0, true);
            let key = Id::unique(("steam-side-glass-last-marker", p.layer_id(), ctx.viewport_id()));
            assert!(ctx.data(|d| d.get_temp::<SideMarker>(key)).is_none());
            let left_body = Rect::from_min_max(pos2(90.0, 20.0), pos2(320.0, 170.0));
            let marked = paint_launcher_side_drawer_blur(&p, left_body, 8.0, 1.0, 1.0);
            assert!(marked);
            let prior = ctx.data(|d| d.get_temp::<SideMarker>(key)).unwrap();
            paint_launcher_side_drawer_footer_blur(&p, footer, 8.0, 1.0, 1.0, marked);
            assert!(!prior.pair.load(Ordering::Acquire));
            assert!(ctx.data(|d| d.get_temp::<SideMarker>(key)).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let cb_rects: Vec<Rect> = out.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Callback(m) => Some(m.rect),
            _ => None,
        }).collect();
        assert_eq!(cb_rects, vec![footer, Rect::from_min_max(pos2(90.0, 20.0), pos2(320.0, 170.0))]);
    }
}


#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn m48b_last_glass_pass_keeps_scratch_and_next_closed_root_schedules_release() {
    use crate::test_textures::FrameTextures;
    use std::num::NonZeroU32;
    let ctx = Context::default();
    let _owner = PowerBackdrop::new(&ctx, true);
    let state = ctx.data(|d| d.get_temp::<State>(key(false))).unwrap();
    let mut textures = FrameTextures::default();
    let root = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320., 180.));
    let run = |open, textures: &mut FrameTextures| {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            if open {
                paint_dialog_backdrop(ui.painter(), root, 1.0, 1.0);
            }
        });
        textures.finish(&mut out);
        out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Callback(_))).count()
    };
    assert_eq!(run(false, &mut textures), 0, "never allocated: no GPU work");
    // Only opaque synthetic object names; no renderer or hardware is invoked.
    state.lock().unwrap().resources = Some(Resources {
        source: Some(glow::NativeTexture(NonZeroU32::new(7).unwrap())),
        temp: Some(glow::NativeTexture(NonZeroU32::new(8).unwrap())),
        size: [320, 180], ..Default::default()
    });
    assert_eq!(run(true, &mut textures), 1, "only current-frame blur while still open");
    assert_eq!(run(false, &mut textures), 1, "first closed root must retire scratch on its GL owner");
    state.lock().unwrap().resources = None;
    assert_eq!(run(false, &mut textures), 0, "already retired: no repeated callback");
}
#[cfg(test)]
#[test]
fn m49v_reserved_glass_downgrades_when_same_aperture_loses_header_clip() {
    use crate::test_textures::FrameTextures;
    use egui::{Color32, RawInput, Shape, pos2};

    for glow in [true, false] {
        for zoom in [1.0, 1.42, 1.50] {
            let ctx = Context::default();
            ctx.set_zoom_factor(zoom);
            let mut frames = FrameTextures::default();
            let _owner = PowerBackdrop::new(&ctx, glow);
            for (step, size) in [(0, [1001., 643.]), (1, [1001., 643.]), (2, [997., 641.])] {
                let mut root = Rect::NOTHING;
                let mut aperture = Rect::NOTHING;
                let mut accepted = Vec::new();
                let mut out = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(Rect::from_min_max(pos2(0., 0.), pos2(size[0], size[1]))),
                        ..Default::default()
                    },
                    |ui| {
                        root = ui.ctx().content_rect();
                        let body = root.shrink2(egui::vec2(0., 36.));
                        aperture = root.with_min_y(body.top());
                        let p = ui.painter().with_clip_rect(root);
                        if step != 1 {
                            reserve_qam_preset_glass(&p, root);
                        }
                        p.rect_filled(root.with_max_y(25.), 0., Color32::GREEN);
                        if step != 1 {
                            accepted.push(paint_root_qam_preset_backdrop(&p, root, body, zoom));
                            if step == 0 {
                                // Same layer, geometry, scale and opacity; only
                                // ownership of the header strip was withdrawn.
                                let clipped = p.with_clip_rect(aperture);
                                accepted.push(paint_root_qam_preset_backdrop(
                                    &clipped, root, body, zoom,
                                ));
                                accepted.push(paint_root_qam_preset_backdrop(
                                    &clipped, root, body, zoom,
                                ));
                            }
                        }
                    },
                );
                frames.finish(&mut out);
                assert_eq!(out.pixels_per_point, zoom);
                assert!(accepted.iter().all(|v| *v));
                let masks: Vec<_> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        Shape::Rect(r) if r.fill == Color32::from_black_alpha(217) => {
                            Some((r.rect, s.clip_rect))
                        }
                        _ => None,
                    })
                    .collect();
                let callbacks: Vec<_> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        Shape::Callback(cb) => Some((cb.rect, s.clip_rect)),
                        _ => None,
                    })
                    .collect();
                let expected = match step {
                    0 => vec![(aperture, aperture)],
                    1 => vec![],
                    _ => vec![(root, root)],
                };
                assert_eq!(masks, expected, "glow={glow}, zoom={zoom}, step={step}");
                assert_eq!(callbacks, if glow { expected } else { Vec::new() });
                assert_eq!(
                    out.shapes
                        .iter()
                        .filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.fill == Color32::GREEN))
                        .count(),
                    1
                );
            }
        }
    }
}
