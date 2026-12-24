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
    Arc, Mutex, OnceLock,
    atomic::{AtomicU32, Ordering},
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
}

fn qam_trace(pass: Pass, info: Option<([u32; 2], f32)>) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static SEEN: AtomicU32 = AtomicU32::new(0);
    if !*ENABLED.get_or_init(|| {
        std::env::var_os("AURORA_QAM_BACKDROP_TRACE").as_deref() == Some(std::ffi::OsStr::new("1"))
    }) {
        return;
    }
    let bit = 1 << pass as u8;
    if SEEN.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        if let Some((size, ppp)) = info {
            eprintln!("aurora-qam-backdrop {pass:?} surface={size:?} ppp={ppp}");
        } else {
            eprintln!("aurora-qam-backdrop {pass:?}");
        }
    }
}

#[derive(Clone, Copy)]
enum Surface {
    Power,
    Notification,
    LauncherQam,
}

impl Surface {
    fn qam(self) -> bool {
        matches!(self, Self::LauncherQam)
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
        let state = has_glow.then(State::default);
        if let Some(state) = &state {
            let power = std::env::var_os("AURORA_EXPERIMENTAL_POWER_BACKDROP").as_deref()
                == Some(std::ffi::OsStr::new("1"));
            ctx.data_mut(|d| {
                d.insert_temp(key(false), state.clone());
                if power {
                    d.insert_temp(key(true), state.clone());
                }
            });
        }
        Self(state)
    }

    pub(crate) fn on_exit(&mut self, gl: Option<&glow::Context>) {
        let Some(state) = self.0.take() else { return };
        let Ok(mut cache) = state.lock() else { return };
        cache.failed = true;
        let Some(resources) = cache.resources.take() else {
            return;
        };
        if let Some(gl) = gl.filter(|gl| *gl as *const _ as usize == cache.owner) {
            // eframe invokes on_exit with this painter context current.
            unsafe { resources.destroy(gl) };
        }
    }
}

pub(crate) fn paint_power_backdrop(
    p: &Painter,
    rect: Rect,
    picture_scale: f32,
    extent: f32,
    active: bool,
) {
    shared::paint_power_backdrop(p, rect, picture_scale, extent, |blur| {
        active
            .then(|| same_frame_callback(p, Surface::Power, blur))
            .flatten()
    });
}

pub(crate) fn paint_notification_backdrop(
    p: &Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
) {
    shared::paint_notification_backdrop(p, bounds, panel_left, scale, extent, |blur| {
        same_frame_callback(p, Surface::Notification, blur)
    });
}

pub(crate) fn paint_launcher_qam_underlay(
    p: &Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
) {
    shared::paint_launcher_qam_underlay(p, bounds, panel_left, scale, extent, |blur| {
        same_frame_callback(p, Surface::LauncherQam, blur)
    });
}

fn same_frame_callback(
    p: &Painter,
    surface: Surface,
    blur: BackdropBlur,
) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
    let qam = surface.qam();
    if p.ctx().viewport_id() != ViewportId::ROOT {
        if qam {
            qam_trace(Pass::NoRoot, None);
        }
        return None;
    }
    let Some(state) = p
        .ctx()
        .data(|d| d.get_temp::<State>(key(matches!(surface, Surface::Power))))
    else {
        if qam {
            qam_trace(Pass::NoGlow, None);
        }
        return None;
    };
    Some(Arc::new(CallbackFn::new(move |info, painter| {
        let kernel = blur.kernel(info.pixels_per_point);
        let metrics = (info.screen_size_px, info.pixels_per_point);
        let pass = match (kernel, state.lock()) {
            (Some(kernel), Ok(mut state)) => {
                // Glow is drawing this window right now, before the veil/panel.
                unsafe { state.paint(painter.gl(), info, &kernel, qam) }
            }
            (None, _) => Pass::Kernel,
            (_, Err(_)) => Pass::Context,
        };
        if qam {
            qam_trace(pass, Some(metrics));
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
            self.fbo = Some(gl.create_framebuffer().ok()?);
            self.source = Some(gl.create_texture().ok()?);
            self.temp = Some(gl.create_texture().ok()?);
            Some(())
        }
    }
    unsafe fn destroy(self, gl: &glow::Context) {
        unsafe {
            if let Some(t) = self.source {
                gl.delete_texture(t);
            }
            if let Some(t) = self.temp {
                gl.delete_texture(t);
            }
            if let Some(f) = self.fbo {
                gl.delete_framebuffer(f);
            }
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
    ) -> Result<bool, Pass> {
        unsafe {
            // Root's selected draw buffer may differ from the default read
            // selector. Never sample FRONT just because it happens to be bound.
            let previous = gl.get_parameter_i32(glow::READ_BUFFER) as u32;
            let draw = gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32;
            let wanted = same_draw_read_buffer(draw, previous, qam, gl.version().is_embedded)
                .ok_or(Pass::ReadBuffer)?;
            let changed = wanted != previous;
            if changed {
                gl.read_buffer(wanted);
            }
            let sampled = (|| {
                if gl.get_error() != glow::NO_ERROR {
                    return Err(Pass::ReadBuffer);
                }
                if strategy != Capture::BlitOnly {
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
                let attachment = if gl.version().is_embedded {
                    glow::BACK
                } else {
                    match wanted {
                        glow::FRONT => glow::FRONT_LEFT,
                        glow::BACK => glow::BACK_LEFT,
                        exact => exact,
                    }
                };
                let encoding = gl.get_framebuffer_attachment_parameter_i32(
                    glow::READ_FRAMEBUFFER,
                    attachment,
                    glow::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING,
                ) as u32;
                if gl.get_error() != glow::NO_ERROR || encoding != glow::LINEAR {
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

    unsafe fn draw(
        &mut self,
        gl: &glow::Context,
        info: PaintCallbackInfo,
        kernel: &BlurKernel,
        qam: bool,
    ) -> Pass {
        unsafe {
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
            let Some(strategy) = capture_strategy(qam, gl.get_parameter_i32(glow::SAMPLES)) else {
                return Pass::Resolve;
            };
            let (Some(source), Some(temp), Some(fbo), Some(program), Some(vao)) =
                (self.source, self.temp, self.fbo, self.program, self.vao)
            else {
                return Pass::Resources;
            };
            if self.size != [w, h] {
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
                    self.size = [0, 0];
                    return Pass::Texture;
                }
                self.size = [w, h];
            }
            // The read FBO is the active, already-composited root; its
            // selector and all FBO bindings are restored before egui resumes.
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            let write = [
                clip.left_px,
                clip.from_bottom_px,
                clip.width_px,
                clip.height_px,
            ];
            let pad = kernel.radius as i32 + 1; // bilinear edge guard, including fractional DPR
            let [tx, ty, tw, th] = shared::expand_scissor(write, [w, h], 1, pad);
            let input = shared::expand_scissor([tx, ty, tw, th], [w, h], pad, 1);
            let blitted = match Self::copy_underlay(gl, source, fbo, input, strategy, qam) {
                Ok(blitted) => blitted,
                Err(pass) => return pass,
            };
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
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                clip.left_px,
                clip.from_bottom_px,
                clip.width_px,
                clip.height_px,
            );
            if qam {
                // Preserve destination/window alpha. eframe restores the
                // painter's color mask before the sharp veil/foreground.
                gl.color_mask(true, true, true, false);
            }
            gl.bind_texture(glow::TEXTURE_2D, Some(temp));
            gl.uniform_2_f32(step.as_ref(), 0.0, 1.0 / h as f32);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            if gl.get_error() != glow::NO_ERROR {
                Pass::Vertical
            } else if blitted {
                Pass::Blitted
            } else {
                Pass::Copied
            }
        }
    }
}
impl Cache {
    unsafe fn paint(
        &mut self,
        gl: &glow::Context,
        info: PaintCallbackInfo,
        kernel: &BlurKernel,
        qam: bool,
    ) -> Pass {
        unsafe {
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
            let unit = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
            gl.active_texture(glow::TEXTURE0);
            let bound_texture = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let pass = r.draw(gl, info, kernel, qam);
            // Restore framebuffer and texture state on early failures as well.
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

    #[test]
    fn real_root_glow_adapter_submits_current_frame_callback_before_ink() {
        use egui::{Color32, RawInput, Shape, pos2, vec2};
        let bounds = Rect::from_min_size(pos2(5.0, 7.0), vec2(100.0, 80.0));
        let exposed = Rect::from_min_max(bounds.min, pos2(60.0, bounds.bottom()));
        let panel = Rect::from_min_max(pos2(60.0, bounds.top()), bounds.max);
        let veil = Color32::from_black_alpha(184);
        for has_glow in [false, true] {
            let ctx = Context::default();
            let _owner = PowerBackdrop::new(&ctx, has_glow);
            // A new scene on each pass: verify actual vendor callback type and
            // paint order, not a CPU surrogate or a demand for a GL device.
            for base in [Color32::BLUE, Color32::GREEN] {
                let mut out = ctx.run_ui(RawInput::default(), |ui| {
                    let p = ui.painter().with_clip_rect(bounds);
                    p.rect_filled(bounds, 0.0, base);
                    paint_launcher_qam_underlay(&p, bounds, 60.0, 1.0, 1.0);
                    p.rect_filled(bounds, 0.0, veil);
                    p.rect_filled(panel, 0.0, Color32::MAGENTA);
                });
                out.textures_delta.clear();
                let ink = |color| out.shapes.iter().position(|shape| {
                    matches!(&shape.shape, Shape::Rect(r) if r.fill == color)
                }).unwrap();
                let marks: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, shape)| {
                    match &shape.shape {
                        Shape::Callback(mark) => Some((i, shape.clip_rect, mark)),
                        _ => None,
                    }
                }).collect();
                assert_eq!(marks.len(), usize::from(has_glow));
                assert!(ink(base) < ink(veil) && ink(veil) < ink(Color32::MAGENTA));
                if let Some((i, clip, marker)) = marks.first() {
                    assert!(ink(base) < *i && *i < ink(veil));
                    assert_eq!(*clip, exposed);
                    assert_eq!(marker.rect, exposed);
                    assert!(marker.callback.is::<CallbackFn>());
                }
            }
        }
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
}
