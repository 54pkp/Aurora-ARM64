//! Windowless single-frame smoke harness, not an Aurora launcher or a pixel gate.

#[path = "../../../apps/desktop/src/bigpicture/steam_ui/footer_wash.rs"]
mod footer_wash;

use egui::{
    Color32, Pos2, Rect, TextureId,
    epaint::{ClippedPrimitive, Primitive, Vertex, WHITE_UV},
};
use std::{error::Error, ffi::OsStr, io::Write};

const WIDTH: usize = 1920;
const HEIGHT: usize = 1080;
// An opaque fixture backdrop, not a claim about live Home background colors.
const CLEAR: [u8; 4] = [14, 20, 27, 255];

/// No application, OS, input, or power backend exists in this executable.
pub struct RenderOnly(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAction {
    Power,
    Exit,
    Sleep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Ignored,
}

impl RenderOnly {
    pub fn from_flag(flag: Option<&OsStr>) -> Result<Self, &'static str> {
        if flag == Some(OsStr::new("1")) {
            Ok(Self(()))
        } else {
            Err("set AURORA_HEADLESS_RENDER_ONLY=1 to render")
        }
    }

    /// The adapter for future scenes that expose a host-action callback.
    /// None of these actions can reach the native application or the OS.
    pub fn on_host_action(&self, _action: HostAction) -> Effect {
        Effect::Ignored
    }

    pub fn capture_home_footer_wash(&self) -> Result<Frame, &'static str> {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(Pos2::ZERO, egui::pos2(WIDTH as f32, HEIGHT as f32));
        let footer = Rect::from_min_max(egui::pos2(0.0, screen.bottom() - 40.0), screen.max);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.0),
                ..Default::default()
            },
            |ui| {
                let p = ui.painter().with_clip_rect(footer);
                footer_wash::paint_home_footer_wash(&p, footer);
            },
        );
        // The only sampled texel is WHITE_UV, the first pixel of the font atlas.
        // Validate it rather than silently discarding epaint's initial update.
        let white_texel = out
            .textures_delta
            .set
            .get(&TextureId::Managed(0))
            .and_then(|deltas| {
                deltas.iter().rev().find_map(|delta| {
                    if delta.pos.unwrap_or([0, 0]) != [0, 0] {
                        return None;
                    }
                    let egui::epaint::ImageData::Color(atlas) = &delta.image;
                    atlas.pixels.first().copied()
                })
            });
        out.textures_delta.clear();
        if white_texel != Some(Color32::WHITE) {
            return Err("epaint did not provide the expected white atlas texel");
        }
        if out.pixels_per_point != 1.0 {
            return Err("smoke scene expects one pixel per logical point");
        }
        let primitives = ctx.tessellate(out.shapes, out.pixels_per_point);
        if primitives.is_empty() {
            return Err("production painter emitted no primitives");
        }
        Frame::from_primitives(&primitives)
    }
}

pub struct Frame {
    rgba: Vec<u8>,
}

impl Frame {
    /// This initial renderer supports only WHITE_UV color meshes, in painter order.
    /// Fail rather than drawing an incorrect substitute for textures or callbacks.
    fn from_primitives(primitives: &[ClippedPrimitive]) -> Result<Self, &'static str> {
        let mut rgba = CLEAR.repeat(WIDTH * HEIGHT);
        let screen = Rect::from_min_max(Pos2::ZERO, egui::pos2(WIDTH as f32, HEIGHT as f32));
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            let Primitive::Mesh(mesh) = primitive else {
                return Err("paint callbacks are unsupported in render-only mode");
            };
            if mesh.texture_id != TextureId::Managed(0)
                || mesh.vertices.iter().any(|v| v.uv != WHITE_UV)
            {
                return Err("textured meshes are unsupported in the initial smoke renderer");
            }
            if mesh.indices.len() % 3 != 0 || !mesh.is_valid() {
                return Err("invalid mesh triangle indices");
            }
            let clip = clip_rect.intersect(screen);
            if !clip.is_positive() {
                continue;
            }
            for tri in mesh.triangles() {
                raster_triangle(&mut rgba, tri.map(|i| mesh.vertices[i as usize]), clip)?;
            }
        }
        Ok(Self { rgba })
    }

    pub fn write_png(&self, target: impl Write) -> Result<(), Box<dyn Error>> {
        let mut encoder = png::Encoder::new(target, WIDTH as u32, HEIGHT as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut png = encoder.write_header()?;
        png.write_image_data(&self.rgba)?;
        png.finish()?;
        Ok(())
    }
}

fn edge(a: Pos2, b: Pos2, x: f64, y: f64) -> f64 {
    (f64::from(b.x) - f64::from(a.x)) * (y - f64::from(a.y))
        - (f64::from(b.y) - f64::from(a.y)) * (x - f64::from(a.x))
}

fn inside(weight: f64, a: Pos2, b: Pos2) -> bool {
    // Half-open top/left convention: two adjacent triangles blend a shared edge once.
    weight > 0.0 || (weight == 0.0 && (b.y < a.y || (b.y == a.y && b.x > a.x)))
}

fn raster_triangle(rgba: &mut [u8], mut v: [Vertex; 3], clip: Rect) -> Result<(), &'static str> {
    if v.iter()
        .any(|v| !v.pos.x.is_finite() || !v.pos.y.is_finite())
    {
        return Err("nonfinite mesh position");
    }
    let mut area = edge(
        v[0].pos,
        v[1].pos,
        f64::from(v[2].pos.x),
        f64::from(v[2].pos.y),
    );
    if area == 0.0 {
        return Ok(());
    }
    if area < 0.0 {
        v.swap(1, 2);
        area = -area;
    }
    let [a, b, c] = v.map(|v| v.pos);
    let min_x = clip.min.x.max(a.x.min(b.x).min(c.x));
    let max_x = clip.max.x.min(a.x.max(b.x).max(c.x));
    let min_y = clip.min.y.max(a.y.min(b.y).min(c.y));
    let max_y = clip.max.y.min(a.y.max(b.y).max(c.y));
    // Pixel centers inside the half-open clip and triangle bounds.
    let lo = |coord: f32| (f64::from(coord) - 0.5).ceil() as usize;
    let colors = v.map(|v| v.color.to_array().map(f64::from));
    for py in lo(min_y)..lo(max_y) {
        let y = py as f64 + 0.5;
        for px in lo(min_x)..lo(max_x) {
            let x = px as f64 + 0.5;
            let w = [edge(b, c, x, y), edge(c, a, x, y), edge(a, b, x, y)];
            if !inside(w[0], b, c) || !inside(w[1], c, a) || !inside(w[2], a, b) {
                continue;
            }
            let src =
                |ch| (w[0] * colors[0][ch] + w[1] * colors[1][ch] + w[2] * colors[2][ch]) / area;
            let dst_weight = 1.0 - src(3) / 255.0;
            let offset = (py * WIDTH + px) * 4;
            // Colors arrive in gamma-space premultiplied form; the backdrop is opaque.
            for ch in 0..3 {
                rgba[offset + ch] =
                    (src(ch) + dst_weight * f64::from(rgba[offset + ch])).round() as u8;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufReader, Cursor},
        sync::Arc,
    };

    fn pixel(bytes: &[u8], x: usize, y: usize) -> &[u8] {
        let start = (y * WIDTH + x) * 4;
        &bytes[start..start + 4]
    }

    #[test]
    fn requires_exact_opt_in_and_blocks_host_effects() {
        for flag in [None, Some(""), Some("0"), Some("true"), Some(" 1")] {
            assert!(RenderOnly::from_flag(flag.map(OsStr::new)).is_err());
        }
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        for action in [HostAction::Power, HostAction::Exit, HostAction::Sleep] {
            assert_eq!(gate.on_host_action(action), Effect::Ignored);
        }
    }

    #[test]
    fn production_home_footer_tessellates_and_round_trips_to_1080p_png() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let frame = gate.capture_home_footer_wash().unwrap();
        let mut bytes = Vec::new();
        frame.write_png(&mut bytes).unwrap();
        let mut png = png::Decoder::new(BufReader::new(Cursor::new(bytes)))
            .read_info()
            .unwrap();
        let mut decoded = vec![0; png.output_buffer_size().unwrap()];
        let info = png.next_frame(&mut decoded).unwrap();
        assert_eq!(
            (info.width, info.height, info.color_type),
            (1920, 1080, png::ColorType::Rgba)
        );
        assert_eq!(&decoded[..info.buffer_size()], frame.rgba.as_slice());
        assert_eq!(pixel(&decoded, WIDTH / 2, HEIGHT - 41), CLEAR);
        assert!(pixel(&decoded, WIDTH / 2, HEIGHT - 5)[0] > CLEAR[0]);
        assert!(pixel(&decoded, WIDTH / 2, HEIGHT - 5)[0] > pixel(&decoded, 1, HEIGHT - 5)[0]);
    }

    #[test]
    fn clipping_and_shared_edges_blend_once() {
        let mut mesh = egui::Mesh::default();
        let red = Color32::from_rgba_premultiplied(128, 0, 0, 128);
        mesh.add_colored_rect(Rect::from_min_max(Pos2::ZERO, egui::pos2(8.0, 8.0)), red);
        let frame = Frame::from_primitives(&[ClippedPrimitive {
            clip_rect: Rect::from_min_max(egui::pos2(2.0, 2.0), egui::pos2(6.0, 6.0)),
            primitive: Primitive::Mesh(mesh),
        }])
        .unwrap();
        assert_eq!(pixel(&frame.rgba, 1, 3), CLEAR);
        assert_eq!(pixel(&frame.rgba, 6, 3), CLEAR);
        for y in 2..6 {
            for x in 2..6 {
                assert_eq!(pixel(&frame.rgba, x, y), [135, 10, 13, 255]);
            }
        }
    }

    #[test]
    fn native_callbacks_and_texture_draws_fail_closed() {
        let clip_rect = Rect::from_min_max(Pos2::ZERO, egui::pos2(8.0, 8.0));
        let callback = egui::PaintCallback {
            rect: clip_rect,
            callback: Arc::new(()),
        };
        assert!(
            Frame::from_primitives(&[ClippedPrimitive {
                clip_rect,
                primitive: Primitive::Callback(callback),
            }])
            .is_err()
        );
        assert!(
            Frame::from_primitives(&[ClippedPrimitive {
                clip_rect,
                primitive: Primitive::Mesh(egui::Mesh::with_texture(TextureId::User(1))),
            }])
            .is_err()
        );
    }
}
