//! Glow transport for the shared, same-frame modal backdrop. The current
//! render pass is copied before the overlay's subsequent veil/card meshes.
//! Unsupported renderers or invalid buffers retain the explicit dim fallback.
use super::modal_backdrop_paint::{self as shared, BackdropBlur, BlurKernel};
use eframe::{
    egui_glow::CallbackFn,
    glow::{self, HasContext},
};
use egui::{Context, Id, PaintCallbackInfo, Painter, Rect, ViewportId};
use std::sync::{Arc, Mutex};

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
        let Some(resources) = cache.resources.take() else { return };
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
        active.then(|| same_frame_callback(p, true, blur)).flatten()
    });
}

pub(crate) fn paint_notification_backdrop(
    p: &Painter, bounds: Rect, panel_left: f32, scale: f32, extent: f32,
) {
    shared::paint_notification_backdrop(p, bounds, panel_left, scale, extent, |blur| {
        same_frame_callback(p, false, blur)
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
        same_frame_callback(p, false, blur)
    });
}

fn same_frame_callback(
    p: &Painter,
    power: bool,
    blur: BackdropBlur,
) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
    if p.ctx().viewport_id() != ViewportId::ROOT {
        return None;
    }
    let state = p.ctx().data(|d| d.get_temp::<State>(key(power)))?;
    Some(Arc::new(CallbackFn::new(move |info, painter| {
        let Some(kernel) = BlurKernel::new(blur.sigma_points, info.pixels_per_point) else {
            return;
        };
        if let Ok(mut state) = state.lock() {
            // The callback runs on the actual active Glow painter thread.
            unsafe { state.paint(painter.gl(), info, &kernel) };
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
    unsafe fn draw(
        &mut self,
        gl: &glow::Context,
        info: PaintCallbackInfo,
        kernel: &BlurKernel,
        target: Option<glow::Framebuffer>,
    ) -> bool {
        unsafe {
            let [Ok(w), Ok(h)] = info.screen_size_px.map(i32::try_from) else { return false };
            let clip = PaintCallbackInfo { clip_rect: info.clip_rect.intersect(info.viewport), ..info }.clip_rect_in_pixels();
            if w <= 0
                || h <= 0
                || clip.width_px <= 0
                || clip.height_px <= 0
                || i64::from(w) * i64::from(h) > 8_294_400
                || gl.get_parameter_i32(glow::SAMPLES) > 0
                || gl.get_parameter_i32(glow::PIXEL_UNPACK_BUFFER_BINDING) != 0
                || w > gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE)
                || h > gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE)
            {
                return false;
            }
            let (Some(source), Some(temp), Some(fbo), Some(program), Some(vao)) =
                (self.source, self.temp, self.fbo, self.program, self.vao)
            else {
                return false;
            };
            gl.active_texture(glow::TEXTURE0);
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
                    return false;
                }
                self.size = [w, h];
            }
            // Always copy this frame before any blur/veil. Never draw an old
            // texture on resize, failed copy, multisample or unavailable input.
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, target);
            // On double-buffered windows a wrong read buffer can be the
            // previous/front buffer. Require the actual active draw buffer.
            let draw_buffer = gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32;
            let read_buffer = gl.get_parameter_i32(glow::READ_BUFFER) as u32;
            if draw_buffer == glow::NONE || read_buffer != draw_buffer {
                return false;
            }
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            let write = [clip.left_px, clip.from_bottom_px, clip.width_px, clip.height_px];
            let pad = kernel.radius as i32 + 1; // bilinear edge guard, including fractional DPR
            let [tx, ty, tw, th] = shared::expand_scissor(write, [w, h], 1, pad);
            let [sx, sy, sw, sh] = shared::expand_scissor([tx, ty, tw, th], [w, h], pad, 1);
            gl.copy_tex_sub_image_2d(glow::TEXTURE_2D, 0, sx, sy, sx, sy, sw, sh);
            if gl.get_error() != glow::NO_ERROR {
                return false;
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
                return false;
            }
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(tx, ty, tw, th);
            gl.disable(glow::BLEND);
            gl.viewport(0, 0, w, h);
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
                return false;
            }
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                clip.left_px,
                clip.from_bottom_px,
                clip.width_px,
                clip.height_px,
            );
            gl.bind_texture(glow::TEXTURE_2D, Some(temp));
            gl.uniform_2_f32(step.as_ref(), 0.0, 1.0 / h as f32);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.get_error() == glow::NO_ERROR
        }
    }
}
impl Cache {
    unsafe fn paint(&mut self, gl: &glow::Context, info: PaintCallbackInfo, kernel: &BlurKernel) {
        unsafe {
            let owner = gl as *const _ as usize;
            if self.failed || (self.owner != 0 && self.owner != owner) {
                return;
            }
            self.owner = owner;
            if self.resources.is_none() {
                self.resources = Resources::create(gl);
            }
            let Some(r) = self.resources.as_mut() else {
                self.failed = true;
                return;
            };
            let draw = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            let read = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
            // Only the root window default framebuffer has a verified redraw
            // and restoration contract. No sampling custom/offscreen targets.
            if draw.is_some() {
                return;
            }
            let bound_texture = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let _ = r.draw(gl, info, kernel, draw);
            // Egui's callback contract restores mesh program, blend/VAO and
            // viewport, but not framebuffer bindings.
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, draw);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, read);
            gl.bind_texture(glow::TEXTURE_2D, bound_texture);
        }
    }
}
