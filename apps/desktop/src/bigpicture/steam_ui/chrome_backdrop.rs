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
    sync::{Arc, Weak, atomic::{AtomicBool, Ordering}},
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

/// Captured while ROOT is being laid out. Its counters advance at end_pass
/// and run_ui completion, before egui_glow paints the submitted shapes.
struct FooterRoot {
    completed_frame: u64,
    completed_pass: u64,
    size_px: [u32; 2],
    ppp_bits: u32,
    attempted: AtomicBool,
}

impl FooterRoot {
    fn at_layout(ctx: &Context) -> Option<Self> {
        if ctx.viewport_id() != egui::ViewportId::ROOT {
            return None;
        }
        let ppp = ctx.pixels_per_point();
        let rect = ctx.input(|i| i.viewport_rect());
        if !rect.is_finite() || !rect.is_positive() || rect.min != egui::Pos2::ZERO
            || !ppp.is_finite() || ppp <= 0.0
        {
            return None;
        }
        let to_px = |points| {
            let px = (f64::from(points) * f64::from(ppp)).round();
            (1.0..f64::from(i32::MAX)).contains(&px).then_some(px as u32)
        };
        Some(Self {
            completed_frame: ctx.cumulative_frame_nr().checked_add(1)?,
            completed_pass: ctx.cumulative_pass_nr().checked_add(1)?,
            size_px: [to_px(rect.width())?, to_px(rect.height())?],
            ppp_bits: ppp.to_bits(),
            attempted: AtomicBool::new(false),
        })
    }

    fn claim(&self, ctx: &Context, size_px: [u32; 2], ppp: f32) -> bool {
        // Also consume a failed attempt: restoring the old dimensions must
        // not resurrect a callback that has already seen a different target.
        !self.attempted.swap(true, Ordering::AcqRel)
            && self.size_px == size_px && self.ppp_bits == ppp.to_bits()
            && self.completed_frame == ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT)
            && self.completed_pass == ctx.cumulative_pass_nr_for(egui::ViewportId::ROOT)
    }
}

fn root_attachment(read: u32, draw: u32, embedded: bool) -> Option<u32> {
    if !same_home_buffer(read, draw) { return None; }
    if embedded { return (draw == glow::BACK).then_some(glow::BACK); }
    Some(match draw {
        glow::BACK => glow::BACK_LEFT,
        glow::FRONT => glow::FRONT_LEFT,
        exact => exact,
    })
}

unsafe fn current_attachment(gl: &glow::Context) -> Option<u32> {
    unsafe {
        if gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING).is_some()
            || gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING).is_some()
            || gl.get_parameter_i32(glow::SAMPLES) != 0
        {
            return None;
        }
        root_attachment(gl.get_parameter_i32(glow::READ_BUFFER) as u32,
            gl.get_parameter_i32(glow::DRAW_BUFFER0) as u32, gl.version().is_embedded)
    }
}

// Copying display-space values through RGBA8 is safe only when the final
// write will not encode them a second time. Unknown encoding fails closed.
fn permits_footer_encoding(embedded: bool, srgb_write: bool, query: impl FnOnce() -> Option<u32>) -> bool {
    !(embedded || srgb_write) || query() == Some(glow::LINEAR)
}

pub(super) fn paint(p: &Painter, bar: Rect) {
    if !enabled(p.ctx())
        || p.opacity() < 0.999
        || !bar.is_positive()
        || !bar.is_finite()
        || !bar.intersect(p.clip_rect()).is_positive()
    {
        return;
    }
    let ctx = p.ctx().clone();
    let Some(root) = FooterRoot::at_layout(&ctx) else { return };
    p.with_clip_rect(bar).add(PaintCallback {
        rect: bar,
        callback: Arc::new(CallbackFn::new(move |info, painter| {
            if !root.claim(&ctx, info.screen_size_px, info.pixels_per_point) {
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
            let attachment = unsafe {
                if gl.version().major < 3
                    || gl.get_parameter_i32(glow::PIXEL_UNPACK_BUFFER_BINDING) != 0
                    || gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) < region.width.max(region.height)
                {
                    return;
                }
                let Some(attachment) = current_attachment(gl) else { return };
                let embedded = gl.version().is_embedded;
                let srgb_write = !embedded && gl.is_enabled(glow::FRAMEBUFFER_SRGB);
                if !permits_footer_encoding(embedded, srgb_write, || {
                    let encoding = gl.get_framebuffer_attachment_parameter_i32(
                        glow::READ_FRAMEBUFFER, attachment, glow::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING,
                    ) as u32;
                    (gl.get_error() == glow::NO_ERROR).then_some(encoding)
                }) {
                    return;
                }
                attachment
            };
            CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                if let Some(glass) = cache.acquire(gl, || Glass::new(gl)) {
                    glass.draw(gl, &info, region, attachment, radius as i32, &kernel[radius as usize..]);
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

// Scratch allocation survives a callback, never a promise that its pixels
// are current. Every draw must pass the ROOT fence and recopy the drawable.
struct ScratchCache<C, T> {
    entries: Vec<(Weak<C>, T)>,
}

impl<C, T> ScratchCache<C, T> {
    const fn new() -> Self {
        Self { entries: Vec::new() }
    }

    fn acquire(&mut self, owner: &Arc<C>, create: impl FnOnce() -> Option<T>) -> Option<&mut T> {
        // GL object names belong to their originating context. Never delete
        // a retired owner's names on another context; GL owns its teardown.
        self.entries.retain(|(owner, _)| owner.strong_count() != 0);
        let owner = Arc::downgrade(owner);
        if let Some(index) = self.entries.iter().position(|(old, _)| old.ptr_eq(&owner)) {
            return Some(&mut self.entries[index].1);
        }
        // Glass::new cleans up incomplete allocation. Don't latch that
        // failure permanently for the same live context.
        let scratch = create()?;
        self.entries.push((owner, scratch));
        self.entries.last_mut().map(|(_, scratch)| scratch)
    }
}

thread_local! {
    static CACHE: RefCell<ScratchCache<glow::Context, Glass>> =
        const { RefCell::new(ScratchCache::new()) };
}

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
        attachment: u32,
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
            if current_attachment(gl) != Some(attachment) { return; }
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

#[cfg(test)]
mod m32i_footer_tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use egui::{Pos2, RawInput, vec2};

    fn root_input(width: f32, height: f32) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, height))),
            ..Default::default()
        }
    }

    #[test]
    fn m32i_footer_rejects_same_dpr_rotation_resize_stale_frame_and_replay() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut stamps = [const { None }; 5];
        let mut out = ctx.run_ui(root_input(1280.0, 800.0), |ui| {
            stamps = std::array::from_fn(|_| FooterRoot::at_layout(ui.ctx()));
        });
        textures.finish(&mut out);
        let [valid, rotated, resized, scale, old_frame] = stamps.map(Option::unwrap);
        assert!(valid.claim(&ctx, [1280, 800], 1.0));
        assert!(!valid.claim(&ctx, [1280, 800], 1.0));
        assert!(!rotated.claim(&ctx, [800, 1280], 1.0));
        assert!(!rotated.claim(&ctx, [1280, 800], 1.0));
        assert!(!resized.claim(&ctx, [1281, 800], 1.0));
        assert!(!scale.claim(&ctx, [1280, 800], f32::from_bits(1.0f32.to_bits() + 1)));

        let mut portrait = None;
        let mut next = ctx.run_ui(root_input(800.0, 1280.0), |ui| {
            portrait = FooterRoot::at_layout(ui.ctx());
        });
        textures.finish(&mut next);
        // Even presenting the old mapping cannot authorize sampling a new frame.
        assert!(!old_frame.claim(&ctx, [1280, 800], 1.0));
        assert!(portrait.unwrap().claim(&ctx, [800, 1280], 1.0));
    }

    #[test]
    fn m32i_footer_discarded_pass_cannot_claim_final_root() {
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let mut passes = Vec::new();
        let mut out = ctx.run_ui(root_input(1280.0, 800.0), |ui| {
            passes.push(FooterRoot::at_layout(ui.ctx()));
            if passes.len() == 1 {
                ui.ctx().request_discard("synthetic footer relayout");
            }
        });
        textures.finish(&mut out);
        assert_eq!(passes.len(), 2);
        let mut passes = passes.into_iter().map(Option::unwrap);
        assert!(!passes.next().unwrap().claim(&ctx, [1280, 800], 1.0));
        assert!(passes.next().unwrap().claim(&ctx, [1280, 800], 1.0));
    }

    #[test]
    fn m43p_footer_scratch_retries_and_live_owners_do_not_evict_each_other() {
        let a = Arc::new(());
        let b = Arc::new(());
        let mut cache = ScratchCache::new();

        assert!(cache.acquire(&a, || None::<u8>).is_none());
        assert!(cache.entries.is_empty());
        assert_eq!(cache.acquire(&a, || Some(10)).map(|scratch| *scratch), Some(10));
        assert_eq!(cache.acquire(&b, || Some(20)).map(|scratch| *scratch), Some(20));
        assert_eq!(
            cache.acquire(&a, || panic!("reallocated a still-live context")).map(|scratch| *scratch),
            Some(10),
        );

        drop(a);
        assert_eq!(
            cache.acquire(&b, || panic!("reallocated b after a closed")).map(|scratch| *scratch),
            Some(20),
        );
        assert_eq!(cache.entries.len(), 1);
        let reopened = Arc::new(());
        assert_eq!(cache.acquire(&reopened, || Some(30)).map(|scratch| *scratch), Some(30));
    }

    #[test]
    fn m43p_footer_paint_reentry_uses_current_eligibility_and_geometry() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        for (enabled, masked, width, height, expected) in [
            (true, false, 1280.0, 800.0, 1),
            (true, true, 1280.0, 800.0, 0),
            (false, false, 1280.0, 800.0, 0),
            (true, false, 800.0, 1280.0, 1),
        ] {
            ctx.data_mut(|data| data.insert_temp(enabled_key(), enabled));
            let footer = Rect::from_min_size(egui::pos2(0.0, height - 44.0), vec2(width, 44.0));
            let mut out = ctx.run_ui(root_input(width, height), |ui| {
                let visible_height = if masked { height - 44.0 } else { height };
                let clip = Rect::from_min_size(Pos2::ZERO, vec2(width, visible_height));
                paint(&ui.painter().with_clip_rect(clip), footer);
            });
            textures.finish(&mut out);
            let callbacks: Vec<_> = out.shapes.iter().filter_map(|shape| {
                if let egui::Shape::Callback(callback) = &shape.shape {
                    Some((callback.rect, shape.clip_rect))
                } else {
                    None
                }
            }).collect();
            assert_eq!(callbacks.len(), expected);
            if expected == 1 {
                assert_eq!(callbacks[0], (footer, footer));
            }
        }
    }

    #[test]
    fn m49c_native_footer_does_not_override_a_faded_or_hidden_foreground() {
        let ctx = Context::default();
        ctx.data_mut(|data| data.insert_temp(enabled_key(), true));
        ctx.set_zoom_factor(1.5);
        // Odd physical dimensions at synthetic 150% zoom. Partial ownership is
        // a clip, not a smaller source rectangle or a different sampled grid.
        let screen = Rect::from_min_max(Pos2::ZERO, egui::pos2(1013.0, 577.0));
        let bar = Rect::from_min_max(egui::pos2(0.0, 518.0 / 1.5), screen.max / 1.5);
        let left_owner = Rect::from_min_max(egui::pos2(240.0, 0.0), screen.max / 1.5);
        let right_owner = Rect::from_min_max(Pos2::ZERO, egui::pos2(370.0, 577.0 / 1.5));
        let hidden = Rect::from_min_max(Pos2::ZERO, egui::pos2(676.0, bar.top()));
        let full = Rect::from_min_max(Pos2::ZERO, screen.max / 1.5);
        let fill = egui::Color32::from_black_alpha(128);

        for (lane, clip, opacity, blends) in [
            ("full", full, 1.0, true),
            ("left clipped", left_owner, 1.0, true),
            ("right clipped", right_owner, 1.0, true),
            ("occluded", hidden, 1.0, false),
            ("faded", full, 0.75, false),
            ("almost opaque fade", full, 0.998, false),
            ("fully transparent", full, 0.0, false),
            ("returned", full, 1.0, true),
        ] {
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let mut p = ui.painter().with_clip_rect(clip);
                    p.set_opacity(opacity);
                    paint(&p, bar);
                    if blends {
                        // Same order as paint_footer_chrome_with_text:
                        // native sampled material first, translucent wash above.
                        p.rect_filled(bar, egui::CornerRadius::ZERO, fill);
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            let callbacks: Vec<_> = out
                .shapes
                .iter()
                .enumerate()
                .filter_map(|(index, shape)| match &shape.shape {
                    egui::Shape::Callback(callback) => Some((index, shape.clip_rect, callback)),
                    _ => None,
                })
                .collect();
            assert_eq!(callbacks.len(), usize::from(blends), "{lane}");
            if !blends {
                continue;
            }
            let (index, callback_clip, callback) = callbacks[0];
            assert_eq!(callback.rect, bar, "{lane}");
            assert_eq!(callback_clip, bar.intersect(clip), "{lane}");
            assert!(
                out.shapes[index + 1..].iter().any(|shape| {
                    shape.clip_rect == clip
                        && matches!(
                            &shape.shape, egui::Shape::Rect(r) if r.rect == bar && r.fill == fill
                        )
                }),
                "{lane}: translucent wash must follow the callback"
            );

            let info = PaintCallbackInfo {
                viewport: callback.rect,
                clip_rect: callback_clip,
                pixels_per_point: out.pixels_per_point,
                screen_size_px: [1013, 577],
            };
            assert_eq!(info.pixels_per_point, 1.5);
            let region = Region::new(&info, 54).expect("ROOT-aligned native source");
            let reference = Region::footer(1013, 577, 59, 54).unwrap();
            assert_eq!(
                (region.width, region.height, region.grid, region.crop),
                (
                    reference.width,
                    reference.height,
                    reference.grid,
                    reference.crop
                )
            );
            let scissor = info.clip_rect_in_pixels();
            let expected = match lane {
                "left clipped" => (360, 653),
                "right clipped" => (0, 555),
                _ => (0, 1013),
            };
            assert_eq!((scissor.left_px, scissor.width_px), expected, "{lane}");
            assert_eq!(
                (scissor.from_bottom_px, scissor.height_px),
                (0, 59),
                "{lane}"
            );
        }
    }

    #[test]
    fn m32i_footer_only_linear_root_for_gles_or_desktop_srgb_writes() {
        assert_eq!(root_attachment(glow::BACK, glow::BACK, true), Some(glow::BACK));
        assert_eq!(root_attachment(glow::BACK, glow::BACK, false), Some(glow::BACK_LEFT));
        assert_eq!(root_attachment(glow::FRONT, glow::FRONT, false), Some(glow::FRONT_LEFT));
        assert_eq!(root_attachment(glow::BACK_RIGHT, glow::BACK_RIGHT, false), Some(glow::BACK_RIGHT));
        assert_eq!(root_attachment(glow::FRONT, glow::FRONT, true), None);
        assert_eq!(root_attachment(glow::FRONT_LEFT, glow::BACK_LEFT, false), None);
        assert_eq!(root_attachment(glow::FRONT_AND_BACK, glow::FRONT_AND_BACK, false), None);
        for (embedded, srgb_write) in [(true, false), (false, true)] {
            assert!(permits_footer_encoding(embedded, srgb_write, || Some(glow::LINEAR)));
            assert!(!permits_footer_encoding(embedded, srgb_write, || Some(glow::SRGB)));
            assert!(!permits_footer_encoding(embedded, srgb_write, || None));
        }
        // With no hardware write conversion, the copy path retains display-space RGB.
        assert!(permits_footer_encoding(false, false, || panic!("unexpected attachment query")));
    }
}

#[test]
fn m55q_home_material_switches_do_not_retain_prior_frame_or_duplicate_wash() {
    use egui::{Color32, ColorImage, Pos2, RawInput, Shape, TextureOptions, pos2, vec2};
    use super::super::footer_wash::paint_home_footer_wash;

    let ctx = Context::default();
    ctx.data_mut(|d| d.insert_temp(enabled_key(), true));
    ctx.set_zoom_factor(1.5);
    let mut textures = crate::test_textures::FrameTextures::default();
    let first = ctx.load_texture("synthetic-first-news", ColorImage::filled([3, 2], Color32::RED), TextureOptions::LINEAR);
    let second = ctx.load_texture("synthetic-second-news", ColorImage::filled([2, 3], Color32::BLUE), TextureOptions::LINEAR);

    // Follow the actual Home branch in paint_footer_chrome_with_text: sample
    // only eligible current art, then fill, otherwise wash on uncovered Home.
    // The parent owns route selection; here the inputs are synthetic.
    for (lane, physical, home, art, faded, clip_left, native, wash) in [
        ("home without news", [1013, 577], true, None, false, 0.0, false, true),
        ("news A", [1013, 577], true, Some(&first), false, 0.0, true, false),
        ("opaque cover with same news", [1013, 577], false, Some(&first), false, 0.0, false, false),
        ("returned without news", [1013, 577], true, None, false, 0.0, false, true),
        ("faded replacement news", [1013, 577], true, Some(&second), true, 0.0, false, true),
        ("returned with news B and resize", [977, 603], true, Some(&second), false, 96.0, true, false),
        ("covered again", [977, 603], false, Some(&second), false, 0.0, false, false),
        ("returned after cover", [977, 603], true, None, false, 96.0, false, true),
    ] {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(physical[0] as f32, physical[1] as f32));
        let view = Rect::from_min_max(Pos2::ZERO, screen.max / 1.5);
        let bar = Rect::from_min_max(pos2(0.0, (physical[1] - 59) as f32 / 1.5), view.max);
        let clip = Rect::from_min_max(pos2(clip_left, 0.0), view.max);
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            if let Some(texture) = art {
                let mut background = ui.painter().with_clip_rect(view);
                if faded {
                    background.set_opacity(0.5);
                }
                assert!(super::home_scene_paint::paint_news_art(&background, bar, texture.id(), vec2(3.0, 2.0)));
            }
            let p = ui.painter().with_clip_rect(clip);
            let eligible = super::eligible_footer_backdrop(home, &p, bar);
            if eligible {
                paint(&p, bar);
            }
            let fill = if home { Color32::from_black_alpha(128) } else { Color32::BLACK };
            p.rect_filled(bar, egui::CornerRadius::ZERO, fill);
            if home && !eligible {
                paint_home_footer_wash(&p, bar);
            }
        });
        textures.finish(&mut out);

        let mut callback = Vec::new();
        let mut washes = Vec::new();
        let mut backdrop = Vec::new();
        let mut artwork = Vec::new();
        for (i, item) in out.shapes.iter().enumerate() {
            match &item.shape {
                Shape::Callback(c) => callback.push((i, item.clip_rect, c)),
                Shape::Mesh(m) if m.vertices.len() == 6 && m.texture_id == egui::TextureId::default() => washes.push((i, item.clip_rect, m)),
                Shape::Mesh(m) if art.is_some_and(|t| t.id() == m.texture_id) => artwork.push(i),
                Shape::Rect(r) if r.rect == bar => backdrop.push((i, r.fill)),
                _ => (),
            }
        }
        assert_eq!(callback.len(), usize::from(native), "{lane}: native material ownership");
        assert_eq!(washes.len(), usize::from(wash), "{lane}: fallback wash ownership");
        assert_eq!(backdrop.len(), 1, "{lane}: exactly one cover");
        assert_eq!(artwork.len(), usize::from(art.is_some()), "{lane}: current artwork");
        let (fill_index, fill) = backdrop[0];
        assert_eq!(fill, if home { Color32::from_black_alpha(128) } else { Color32::BLACK });
        if native {
            let (i, actual_clip, cb) = callback[0];
            assert!(artwork[0] < i && i < fill_index, "{lane}: art -> sampled material -> cover");
            assert_eq!(cb.rect, bar);
            assert_eq!(actual_clip, clip.intersect(bar));
            let info = PaintCallbackInfo { viewport: cb.rect, clip_rect: actual_clip,
                pixels_per_point: out.pixels_per_point, screen_size_px: physical };
            let (radius, _) = footer_blur_kernel(out.pixels_per_point).unwrap();
            assert!(Region::new(&info, radius).is_some(), "{lane}: full ROOT source");
            let scissor = info.clip_rect_in_pixels();
            assert_eq!(scissor.from_bottom_px, 0);
            assert_eq!(scissor.height_px, 59);
            assert_eq!(scissor.left_px, (clip_left * 1.5).round() as i32);
            assert_eq!(scissor.width_px + scissor.left_px, physical[0] as i32);
        }
        if wash {
            let (i, actual_clip, mesh) = washes[0];
            assert!(fill_index < i, "{lane}: cover -> fallback reflection");
            assert_eq!(actual_clip, clip);
            assert_eq!(mesh.calc_bounds(), bar);
            for j in [0, 2, 3, 5] {
                assert_eq!(mesh.vertices[j].color, Color32::TRANSPARENT);
            }
        }
    }
}
