//! Native counterpart of the shared Home footer material. No CPU readback,
//! other-window capture, opaque replacement, or stale fallback texture.

use super::home_scene_paint::{FOOTER_BLOCK, MAX_FOOTER_RADIUS, footer_blur_kernel, footer_source_blocks};
use eframe::{
    egui_glow::CallbackFn,
    glow::{self, HasContext as _},
};
use egui::{Context, Id, PaintCallback, PaintCallbackInfo, Painter, Rect};
use std::{
    cell::RefCell,
    sync::{Arc, Weak},
};

fn enabled_key() -> Id {
    Id::unique("steam-home-footer-glow")
}

pub(crate) fn set_enabled(ctx: &Context, gl: Option<&glow::Context>) {
    ctx.data_mut(|d| d.insert_temp(enabled_key(), gl.is_some_and(|g| g.version().major >= 3)));
}

pub(super) fn enabled(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(enabled_key()).unwrap_or(false))
}

/// Only same selected single-sample drawable pixels can be the current Home underlay.
fn same_home_buffer(read: u32, draw: u32) -> bool {
    read == draw && matches!(draw, glow::BACK | glow::FRONT | glow::BACK_LEFT | glow::BACK_RIGHT | glow::FRONT_LEFT | glow::FRONT_RIGHT)
}

pub(super) fn paint(p: &Painter, bar: Rect) {
    if !enabled(p.ctx())
        || p.ctx().viewport_id() != egui::ViewportId::ROOT
        || p.opacity() < 0.999
        || !bar.is_positive()
        || !bar.is_finite()
        || !bar.intersect(p.clip_rect()).is_positive()
    {
        return;
    }
    let expected_ppp = p.ctx().pixels_per_point();
    p.with_clip_rect(bar).add(PaintCallback {
        rect: bar,
        callback: Arc::new(CallbackFn::new(move |info, painter| {
            // A layout callback from the preceding scale may still be queued.
            if expected_ppp.to_bits() != info.pixels_per_point.to_bits() {
                return;
            }
            let Some((radius, kernel)) = footer_blur_kernel(info.pixels_per_point) else {
                return;
            };
            let Some(region) = Region::new(&info, radius) else {
                return;
            };
            let gl = painter.gl();
            // The active application surface is the only acceptable source.
            unsafe {
                if gl.version().major < 3
                    || gl
                        .get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING)
                        .is_some()
                    || gl
                        .get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING)
                        .is_some()
                    || !same_home_buffer(gl.get_parameter_i32(glow::READ_BUFFER) as u32,
                        gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32)
                    || gl.get_parameter_i32(glow::SAMPLES) != 0
                    || gl.get_parameter_i32(glow::PIXEL_UNPACK_BUFFER_BINDING) != 0
                    || gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) < region.width.max(region.height)
                {
                    return;
                }
            }
            CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                let owner = Arc::downgrade(gl);
                if cache.as_ref().is_none_or(|(old, _)| !old.ptr_eq(&owner)) {
                    *cache = Some((owner, Glass::new(gl)));
                }
                if let Some((_, Some(glass))) = cache.as_mut() {
                    glass.draw(gl, &info, region, radius as i32, &kernel[radius as usize..]);
                }
            });
        })),
    });
}

struct Region {
    width: i32,
    height: i32,
    grid: [i32; 2],
    crop: [f32; 2],
    offset_y: f32,
}
impl Region {
    fn new(info: &PaintCallbackInfo, radius: isize) -> Option<Self> {
        let [w, h] = info.screen_size_px;
        let v = info.viewport_in_pixels();
        if v.from_bottom_px != 0 || v.left_px != 0 || i32::try_from(w).ok() != Some(v.width_px) {
            return None;
        }
        Self::footer(w, h, u32::try_from(v.height_px).ok()?, radius)
    }

    fn footer(w: u32, h: u32, visible: u32, radius: isize) -> Option<Self> {
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h)
            || visible == 0 || visible > h / 4
            || !(0..=MAX_FOOTER_RADIUS as isize).contains(&radius)
        {
            return None;
        }
        // The software compositor uses a top-aligned 8px grid with actual
        // partial edge blocks. GL reads bottom-up: select that same global
        // span, not a separately bottom-aligned grid on an odd-sized window.
        let (nw, nh) = ((w as usize).div_ceil(FOOTER_BLOCK), (h as usize).div_ceil(FOOTER_BLOCK));
        let source = footer_source_blocks((h-visible) as usize..h as usize, nh, radius as usize);
        if source.is_empty() || source.end != nh { return None; }
        let height = h as usize - source.start * FOOTER_BLOCK;
        let grid_px = [nw * FOOTER_BLOCK, source.len() * FOOTER_BLOCK];
        Some(Self {
            width: w as i32,
            height: height as i32,
            grid: [nw as i32, source.len() as i32],
            // Interpolate in global block coordinates, not by stretching
            // the final short block across a nominal full-width texel.
            crop: [w as f32 / grid_px[0] as f32, visible as f32 / grid_px[1] as f32],
            offset_y: 1.0 - height as f32 / grid_px[1] as f32,
        })
    }
}

type Cache = Option<(Weak<glow::Context>, Option<Glass>)>;
thread_local! { static CACHE: RefCell<Cache> = const { RefCell::new(None) }; }

struct Glass {
    program: glow::Program,
    vao: glow::VertexArray,
    framebuffer: glow::Framebuffer,
    textures: [glow::Texture; 3],
    size: [i32; 2],
}

impl Glass {
    fn new(gl: &glow::Context) -> Option<Self> {
        unsafe {
            let program = compile(gl)?;
            let vao = gl.create_vertex_array().ok();
            let framebuffer = gl.create_framebuffer().ok();
            let textures = [
                gl.create_texture().ok(),
                gl.create_texture().ok(),
                gl.create_texture().ok(),
            ];
            if let (Some(vao), Some(framebuffer), [Some(a), Some(b), Some(c)]) =
                (vao, framebuffer, textures)
            {
                Some(Self {
                    program,
                    vao,
                    framebuffer,
                    textures: [a, b, c],
                    size: [0, 0],
                })
            } else {
                for t in textures.into_iter().flatten() {
                    gl.delete_texture(t);
                }
                if let Some(id) = vao {
                    gl.delete_vertex_array(id);
                }
                if let Some(id) = framebuffer {
                    gl.delete_framebuffer(id);
                }
                gl.delete_program(program);
                None
            }
        }
    }

    fn draw(
        &mut self,
        gl: &glow::Context,
        info: &PaintCallbackInfo,
        region: Region,
        radius: i32,
        kernel: &[f32],
    ) {
        // SAFETY: Glow supplies this current context on the rendering thread.
        // Default bindings were verified at entry; return them even on failure.
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            let [source, a, b] = self.textures;
            if self.size != [region.width, region.height] {
                for (texture, [w, h]) in [
                    (source, [region.width, region.height]),
                    (a, region.grid),
                    (b, region.grid),
                ] {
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
                    return;
                }
                self.size = [region.width, region.height];
            }
            // Recheck immediately before sampling; never relocate the read selector
            // or use a previous frame on split/ambiguous/default multisample buffers.
            if gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING).is_some()
                || gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING).is_some()
                || gl.get_parameter_i32(glow::SAMPLES) != 0
                || !same_home_buffer(gl.get_parameter_i32(glow::READ_BUFFER) as u32,
                    gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32)
            { return; }
            // Copy current, already painted application pixels to a GL texture.
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.copy_tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, 0, 0, region.width, region.height);
            if gl.get_error() != glow::NO_ERROR {
                return;
            }

            let attach = |texture| {
                gl.framebuffer_texture_2d(
                    glow::DRAW_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
                gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE
            };
            let u = |name| gl.get_uniform_location(self.program, name);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.framebuffer));
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            // A preceding glass pass can preserve destination alpha. The
            // intermediates, unlike the final window, are fresh RGBA.
            gl.color_mask(true, true, true, true);
            gl.viewport(0, 0, region.grid[0], region.grid[1]);
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));
            gl.uniform_1_i32(u("image").as_ref(), 0);
            gl.uniform_1_i32(u("radius").as_ref(), radius);
            gl.uniform_1_f32_slice(u("weights[0]").as_ref(), kernel);
            let ready = (|| {
                if !attach(a) {
                    return false;
                }
                gl.uniform_1_i32(u("mode").as_ref(), 0);
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.uniform_1_i32(u("mode").as_ref(), 1);
                for (src, dst, dir) in [(a, b, [1, 0]), (b, a, [0, 1])] {
                    if !attach(dst) {
                        return false;
                    }
                    gl.bind_texture(glow::TEXTURE_2D, Some(src));
                    gl.uniform_2_i32(u("axis").as_ref(), dir[0], dir[1]);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
                gl.get_error() == glow::NO_ERROR
            })();
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            if !ready {
                return;
            }

            let v = info.viewport_in_pixels();
            let clip = info.clip_rect_in_pixels();
            gl.viewport(v.left_px, v.from_bottom_px, v.width_px, v.height_px);
            gl.scissor(
                clip.left_px,
                clip.from_bottom_px,
                clip.width_px,
                clip.height_px,
            );
            gl.enable(glow::SCISSOR_TEST);
            // Replace only sampled RGB, like the software compositor; preserve
            // the destination/window alpha. egui reestablishes all painter state.
            gl.color_mask(true, true, true, false);
            gl.bind_texture(glow::TEXTURE_2D, Some(a));
            gl.uniform_1_i32(u("mode").as_ref(), 2);
            gl.uniform_2_f32(u("crop").as_ref(), region.crop[0], region.crop[1]);
            gl.uniform_1_f32(u("offset_y").as_ref(), region.offset_y);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
    }
}

const VERTEX: &str = r#"
out vec2 uv;
void main() {
    uv=vec2(float((gl_VertexID<<1)&2), float(gl_VertexID&2));
    gl_Position=vec4(uv*2.0-1.0,0.0,1.0);
}
"#;
const FRAGMENT: &str = r#"
in vec2 uv;
out vec4 color;
uniform sampler2D image;
uniform int mode;
uniform int radius;
uniform float weights[97];
uniform ivec2 axis;
uniform vec2 crop;
uniform float offset_y;
void main() {
    ivec2 xy=ivec2(gl_FragCoord.xy);
    if (mode==0) {
        // Source is copied bottom-up, but logical blocks start at the top.
        // Average only captured real texels in partial right/bottom blocks.
        ivec2 size=textureSize(image,0);
        int rows=(size.y+7)/8;
        ivec2 origin=ivec2(xy.x, rows-1-xy.y)*8;
        ivec2 end=min(origin+ivec2(8),size);
        color=vec4(0.0);
        for(int y=0;y<8;y++) for(int x=0;x<8;x++) {
            ivec2 q=origin+ivec2(x,y);
            if(q.x<end.x && q.y<end.y) {
                color+=texelFetch(image,ivec2(q.x,size.y-1-q.y),0);
            }
        }
        color/=float(max(1,(end.x-origin.x)*(end.y-origin.y)));
    } else if (mode==1) {
        ivec2 hi=textureSize(image,0)-ivec2(1);
        color=texelFetch(image,xy,0)*weights[0];
        for(int i=1;i<=radius;i++) {
            ivec2 off=axis*i;
            color+=(texelFetch(image,clamp(xy+off,ivec2(0),hi),0)
                   +texelFetch(image,clamp(xy-off,ivec2(0),hi),0))*weights[i];
        }
    } else {
        color=texture(image,vec2(uv.x*crop.x,offset_y+uv.y*crop.y));
    }
}
"#;

fn compile(gl: &glow::Context) -> Option<glow::Program> {
    let prefix = if gl.version().is_embedded {
        "#version 300 es\nprecision highp float;\nprecision highp int;\n"
    } else {
        "#version 130\n"
    };
    unsafe {
        let program = gl.create_program().ok()?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, VERTEX),
            (glow::FRAGMENT_SHADER, FRAGMENT),
        ] {
            let Ok(shader) = gl.create_shader(kind) else {
                gl.delete_program(program);
                return None;
            };
            gl.shader_source(shader, &format!("{prefix}{source}"));
            gl.compile_shader(shader);
            let compiled = gl.get_shader_compile_status(shader);
            if compiled {
                gl.attach_shader(program, shader);
            }
            gl.delete_shader(shader);
            if !compiled {
                gl.delete_program(program);
                return None;
            }
        }
        gl.link_program(program);
        if gl.get_program_link_status(program) {
            Some(program)
        } else {
            gl.delete_program(program);
            None
        }
    }
}

#[test]
fn w47_odd_footer_native_mapping_matches_software_global_blocks() {
    use super::home_scene_paint::footer_sample;
    // Actual shared software formula supplies the expected block indices
    // and fractional bilinear weight. No GPU execution or image inference.
    for (w, h, visible) in [(145u32, 111u32, 26u32), (1013, 577, 59), (1920, 1080, 59), (8, 5, 1)] {
        for radius in [0, 8, 54, 96] {
            let r = Region::footer(w, h, visible, radius).expect("valid footer");
            let (nw, nh) = ((w as usize).div_ceil(FOOTER_BLOCK), (h as usize).div_ceil(FOOTER_BLOCK));
            let start = (h as usize - r.height as usize) / FOOTER_BLOCK;
            assert_eq!((h as usize-r.height as usize)%FOOTER_BLOCK, 0);
            assert_eq!(r.grid, [nw as i32, (nh-start) as i32]);
            let local = |f: f32, n: usize| {
                let f = f.clamp(0.0, (n-1) as f32);
                let a = f as usize;
                (a, (a+1).min(n-1), f.fract())
            };
            for x in 0..w as usize {
                let uv = (x as f32+0.5)/w as f32*r.crop[0];
                let native = local(uv*r.grid[0] as f32-0.5, nw);
                let expected = footer_sample(x, nw);
                assert!((native.0 as f32+native.2-expected.0 as f32-expected.2).abs()<0.0002);
            }
            for y in 0..visible as usize {
                let uv = r.offset_y+(y as f32+0.5)/visible as f32*r.crop[1];
                let native = local((1.0-uv)*r.grid[1] as f32-0.5, r.grid[1] as usize);
                let expected = footer_sample(h as usize-1-y, nh);
                assert!(((native.0+start) as f32+native.2-expected.0 as f32-expected.2).abs()<0.0002);
            }
        }
    }
    let old = Region::footer(1920,1080,59,54).unwrap();
    assert_eq!(old.crop[0],1.0);
    assert_eq!(old.offset_y,0.0);
    let odd = Region::footer(145,111,26,0).unwrap();
    assert_eq!(odd.grid[0],19);
    assert_eq!(odd.height%8,7);
    assert!(odd.crop[0]<1.0 && odd.offset_y>0.0);
    for (w,h,v,r) in [(0,111,26,0),(145,0,26,0),(145,111,0,0),(145,111,28,0),(145,111,26,97)] {
        assert!(Region::footer(w,h,v,r).is_none());
    }
}

#[test]
fn home_underlay_never_samples_a_different_or_ambiguous_buffer() {
    assert!(same_home_buffer(glow::BACK, glow::BACK));
    assert!(!same_home_buffer(glow::FRONT, glow::BACK));
    assert!(!same_home_buffer(glow::FRONT, glow::NONE));
    assert!(!same_home_buffer(glow::NONE, glow::NONE));
    assert!(!same_home_buffer(glow::FRONT_AND_BACK, glow::FRONT_AND_BACK));
}
