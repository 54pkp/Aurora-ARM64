use super::{NightPass, Offer, Receipt, Scope, coefficients, receipt, receipt_key, retire_root_night, safe_output};
use eframe::{egui_glow::CallbackFn, glow::{self, HasContext}};
use egui::{Color32, Context, PaintCallback, PaintCallbackInfo, Shape, epaint::ClippedShape};
use std::{cell::RefCell, sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}}};

#[derive(Default)]
pub(super) struct FinalPass(Option<(Offer, Option<NightPass>, [u8; 4])>);

impl FinalPass {
    pub(super) fn queue(&mut self, offer: Offer, night: Option<NightPass>, fallback: [u8; 4]) {
        self.0 = Some((offer, night, fallback));
    }
}

impl egui::plugin::Plugin for FinalPass {
    fn debug_name(&self) -> &'static str { "launcher-sdr-night" }

    fn input_hook(&mut self, _: &Context, _: &mut egui::RawInput) { self.0 = None; }

    fn output_hook(&mut self, ctx: &Context, output: &mut egui::FullOutput) {
        let Some((offer, night, fallback)) = self.0.take() else { return };
        if !offer.admits_output(ctx, Scope::current(ctx), output.pixels_per_point) {
            if offer.is_offered(ctx) {
                // Even the legacy rectangle belonged to the old target.
                // Let the next ROOT pass choose its own route and coverage.
                retire_root_night(ctx);
                ctx.request_repaint();
            }
            return;
        }
        offer.append(ctx, output, night, fallback, super::super::live_tier2_alpha(fallback[3]));
    }
}

impl Offer {
    fn append(self, ctx: &Context, output: &mut egui::FullOutput, night: Option<NightPass>,
        [r,g,b,_]: [u8;4], safe_alpha: Option<u8>) {
        let scope = self.scope;
        let screen = scope.screen;
        let old = receipt(ctx, scope);
        // This pair owns exactly one texture. Never put sampled pixels into
        // the program cache, Context, settings or another frame's callbacks.
        let source = Arc::new(Mutex::new(None));
        if night.is_some() {
            let capture_source = Arc::clone(&source);
            let captured = AtomicBool::new(false);
            let capture_ctx = ctx.clone();
            let capture_offer = self.clone();
            output.shapes.push(ClippedShape::new(screen, Shape::Callback(PaintCallback {
                rect: screen,
                callback: Arc::new(CallbackFn::new(move |info, painter| {
                    if !captured.swap(true, Ordering::Relaxed)
                        && capture_offer.admits_draw(&capture_ctx, Scope::current(&capture_ctx))
                        && let Ok(mut slot) = capture_source.lock()
                        && let Some(target) = Target::current(painter.gl(), &info, scope)
                    {
                        *slot = target.capture(painter.gl());
                    }
                })),
            })));
            if let Some(alpha) = safe_alpha {
                output.shapes.push(ClippedShape::new(screen, Shape::rect_filled(
                    screen, 0.0, Color32::from_rgba_unmultiplied(r,g,b,alpha))));
            }
        }
        let ctx = ctx.clone();
        let consumed = AtomicBool::new(false);
        output.shapes.push(ClippedShape::new(screen, Shape::Callback(PaintCallback {
            rect: screen,
            callback: Arc::new(CallbackFn::new(move |info, painter| {
                if consumed.swap(true, Ordering::Relaxed) { return; }
                let gl = painter.gl();
                let image = source.lock().ok().and_then(|mut slot| slot.take());
                let current = self.admits_draw(&ctx, Scope::current(&ctx));
                let target = current.then(|| Target::current(gl, &info, scope)).flatten();
                let program = target.and_then(|_| program(gl));
                let success = match (night, target, program, image) {
                    (None, Some(_), Some(_), None) => true, // Settings capability check only.
                    (Some(grade), Some(target), Some(program), Some((from, texture)))
                        if from == target && safe_output() == Some(scope.output) && self.is_offered(&ctx) =>
                            draw(gl, program, texture, grade),
                    _ => false,
                };
                if let Some((from, texture)) = image && from.owner == Arc::as_ptr(gl) as usize {
                    unsafe { gl.delete_texture(texture) };
                }
                if success {
                    ctx.data_mut(|d| {
                        if d.get_temp::<Arc<()>>(super::offer_key())
                            .is_some_and(|latest| Arc::ptr_eq(&latest, &self.token))
                        {
                            d.insert_temp(receipt_key(), Receipt { scope, applied: night });
                        }
                    });
                }
                if old.map(|r| r.applied) != success.then_some(night) { ctx.request_repaint(); }
            })),
        })));
    }
}

#[cfg(test)]
#[test]
fn w52_night_orders_gpu_copy_before_legacy_fallback_and_replacement_only_once() {
    let ctx = Context::default();
    let scope = Scope { frame: 0, screen: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(80.0,60.0)),
        ppp: 1.0, output: (1, None) };
    let night = NightPass { tint: Default::default(), strength: 0.7, base: [0;4] };
    let mut offer = FinalPass::default();
    for _ in 0..2 {
        offer.queue(scope.offer(&ctx), Some(night), [255,144,85,60]);
    }
    let (_, grade, fallback) = offer.0.take().unwrap();
    assert!(offer.0.is_none());
    // This synthetic output exercises callback ordering without running an egui frame.
    let mut output = egui::FullOutput::default();
    scope.offer(&ctx).append(&ctx, &mut output, grade, fallback, Some(60));
    let kinds = |out: &egui::FullOutput| out.shapes.iter().map(|s| match s.shape {
        Shape::Callback(_) => 'C', Shape::Rect(_) => 'R', _ => '?',
    }).collect::<String>();
    assert_eq!(kinds(&output), "CRC");
    output.shapes.clear();
    scope.offer(&ctx).append(&ctx, &mut output, None, fallback, Some(60));
    assert_eq!(kinds(&output), "C");
    output.shapes.clear();
    scope.offer(&ctx).append(&ctx, &mut output, grade, fallback, None);
    assert_eq!(kinds(&output), "CC");
    output.shapes.clear();

    // A still-queued but retired offer appends neither legacy nor GPU work.
    use egui::plugin::Plugin as _;
    offer.queue(scope.offer(&ctx), grade, fallback);
    retire_root_night(&ctx);
    offer.output_hook(&ctx, &mut output);
    assert!(output.shapes.is_empty());
    assert!(offer.0.is_none());
}

#[derive(Clone, Copy, PartialEq)]
struct Target {
    owner: usize,
    width: i32,
    height: i32,
    format: u32,
    draw: u32,
}

impl Target {
    fn current(gl: &Arc<glow::Context>, info: &PaintCallbackInfo, scope: Scope) -> Option<Self> {
        let [Ok(width), Ok(height)] = info.screen_size_px.map(i32::try_from) else { return None };
        if scope.ppp != info.pixels_per_point || width <= 0 || height <= 0
            || i64::from(width) * i64::from(height) > 8_294_400 { return None; }
        for rect in [info.viewport_in_pixels(), info.clip_rect_in_pixels()] {
            if [rect.left_px, rect.from_bottom_px, rect.width_px, rect.height_px] != [0,0,width,height] {
                return None;
            }
        }
        unsafe {
            let es = gl.version().is_embedded;
            if gl.version().major < 3 || (!es && (gl.version().major,gl.version().minor) < (3,3))
                || gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING).is_some()
                || gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING).is_some()
                || gl.get_parameter_i32(glow::SAMPLES) != 0
                || gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) < width.max(height)
                || gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32 != glow::TEXTURE0
                || gl.get_parameter_sampler(glow::SAMPLER_BINDING).is_some()
                || gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK) != [true;4]
                || gl.is_enabled(glow::DEPTH_TEST) || gl.is_enabled(glow::STENCIL_TEST)
                || gl.is_enabled(glow::CULL_FACE) || gl.is_enabled(glow::RASTERIZER_DISCARD)
                || (!es && gl.is_enabled(glow::FRAMEBUFFER_SRGB))
            { return None; }
            let draw = gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32;
            if gl.get_parameter_i32(glow::READ_BUFFER) as u32 != draw
                || !matches!(draw, glow::BACK | glow::BACK_LEFT) { return None; }
            let attachment = if es { glow::BACK } else { glow::BACK_LEFT };
            let get = |key| gl.get_framebuffer_attachment_parameter_i32(glow::DRAW_FRAMEBUFFER, attachment, key);
            // egui_glow writes gamma-coded display values. Only raw UNORM
            // storage is admitted. Never decode an sRGB attachment twice.
            let encoding = get(glow::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING) as u32;
            let component = get(glow::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE) as u32;
            let bits = [glow::FRAMEBUFFER_ATTACHMENT_RED_SIZE, glow::FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,
                glow::FRAMEBUFFER_ATTACHMENT_BLUE_SIZE, glow::FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE].map(get);
            if gl.get_error() != glow::NO_ERROR || encoding != glow::LINEAR
                || component != glow::UNSIGNED_NORMALIZED { return None; }
            let format = match bits {
                [8,8,8,8] => glow::RGBA8,
                [8,8,8,0] => glow::RGB8,
                _ => return None,
            };
            Some(Self { owner: Arc::as_ptr(gl) as usize, width, height, format, draw })
        }
    }

    fn capture(self, gl: &glow::Context) -> Option<(Self, glow::Texture)> {
        unsafe {
            let previous = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let texture = gl.create_texture().ok()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for param in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, param, glow::NEAREST as i32);
            }
            gl.copy_tex_image_2d(glow::TEXTURE_2D, 0, self.format, 0, 0, self.width, self.height, 0);
            gl.bind_texture(glow::TEXTURE_2D, previous);
            if gl.get_error() == glow::NO_ERROR { Some((self, texture)) }
            else { gl.delete_texture(texture); None }
        }
    }
}

type Cache = Option<(Weak<glow::Context>, Option<glow::Program>)>;
thread_local! { static PROGRAM: RefCell<Cache> = const { RefCell::new(None) }; }

fn program(gl: &Arc<glow::Context>) -> Option<glow::Program> {
    PROGRAM.with(|slot| {
        let mut cache = slot.borrow_mut();
        let owner = Arc::downgrade(gl);
        if cache.as_ref().is_none_or(|(old, _)| !old.ptr_eq(&owner)) {
            *cache = Some((owner, compile(gl)));
        }
        cache.as_ref().and_then(|(_, program)| *program)
    })
}

const VERTEX: &str = r#"
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(2.0 * p - 1.0, 0.0, 1.0);
}
"#;

const FRAGMENT: &str = r#"
uniform highp sampler2D source;
uniform vec4 grade;
uniform vec4 base;
out vec4 color;
vec3 decode_rgb(vec3 x) {
    return mix(pow((x + 0.055) / 1.055, vec3(2.4)), x / 12.92, lessThanEqual(x, vec3(0.04045)));
}
vec3 encode_rgb(vec3 x) {
    return mix(1.055 * pow(max(x, vec3(0.0)), vec3(1.0/2.4)) - 0.055,
               x * 12.92, lessThanEqual(x, vec3(0.0031308)));
}
void main() {
    vec4 pixel = texelFetch(source, ivec2(gl_FragCoord.xy), 0);
    vec3 straight = clamp(pixel.rgb / max(pixel.a, 1.0/255.0), 0.0, 1.0);
    vec3 rgb = decode_rgb(mix(straight, base.rgb, base.a));
    float y = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
    float sat = mix(grade.z, grade.y, smoothstep(0.0, 1.0, y));
    vec3 dye = vec3(1.0, 1.0 - sat * (1.0 - grade.x), 1.0 - sat);
    color = vec4(pixel.a * encode_rgb(mix(rgb, y * dye, grade.w)), pixel.a);
}
"#;

fn compile(gl: &glow::Context) -> Option<glow::Program> {
    let prefix = if gl.version().is_embedded {
        "#version 300 es\nprecision highp float;\nprecision highp int;\n"
    } else { "#version 330 core\n" };
    unsafe {
        let program = gl.create_program().ok()?;
        for (kind, text) in [(glow::VERTEX_SHADER,VERTEX), (glow::FRAGMENT_SHADER,FRAGMENT)] {
            let Ok(shader) = gl.create_shader(kind) else { gl.delete_program(program); return None };
            gl.shader_source(shader, &format!("{prefix}{text}"));
            gl.compile_shader(shader);
            let compiled = gl.get_shader_compile_status(shader);
            if compiled { gl.attach_shader(program, shader); }
            gl.delete_shader(shader);
            if !compiled { gl.delete_program(program); return None; }
        }
        gl.link_program(program);
        if gl.get_program_link_status(program) { Some(program) }
        else { gl.delete_program(program); None }
    }
}

fn draw(gl: &glow::Context, program: glow::Program, image: glow::Texture, pass: NightPass) -> bool {
    unsafe {
        let previous = gl.get_parameter_program(glow::CURRENT_PROGRAM);
        let texture = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
        let blend = gl.is_enabled(glow::BLEND);
        let Some(source) = gl.get_uniform_location(program, "source") else { return false };
        let Some(grade) = gl.get_uniform_location(program, "grade") else { return false };
        let Some(base) = gl.get_uniform_location(program, "base") else { return false };
        // gl_VertexID needs no user attributes. Keep the painter's VAO,
        // viewport, mask, scissor, framebuffer and active unit untouched.
        gl.use_program(Some(program));
        gl.bind_texture(glow::TEXTURE_2D, Some(image));
        gl.uniform_1_i32(Some(&source), 0);
        gl.uniform_4_f32_slice(Some(&grade), &coefficients(pass.tint, pass.strength));
        gl.uniform_4_f32_slice(Some(&base), &pass.base.map(|v| f32::from(v) / 255.0));
        gl.disable(glow::BLEND);
        let mut ok = gl.get_error() == glow::NO_ERROR;
        if ok {
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            ok = gl.get_error() == glow::NO_ERROR;
        }
        if blend { gl.enable(glow::BLEND); }
        gl.bind_texture(glow::TEXTURE_2D, texture);
        gl.use_program(previous);
        ok
    }
}
