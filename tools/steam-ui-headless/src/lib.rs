//! Windowless Steam shell smoke harness, not an Aurora launcher or a pixel gate.

mod atlas;
mod fixture;
#[allow(dead_code)]
mod scene;
#[allow(dead_code)]
#[path = "../../../apps/desktop/src/bigpicture/steam_skin.rs"]
mod steam_skin;

use atlas::TexturePixels;
pub use fixture::{FixtureSet, FixtureTexture};
pub use scene::Scene;

#[path = "../../../apps/desktop/src/bigpicture/steam_ui/footer_wash.rs"]
mod footer_wash;

use egui::{
    Pos2, Rect, TextureId,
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
        self.capture(Scene::HomeFooterWash)
    }

    pub fn capture(&self, scene: Scene) -> Result<Frame, &'static str> {
        self.capture_inner(scene, None, &[], None)
    }

    pub fn capture_with_fixture(
        &self,
        scene: Scene,
        fixtures: &FixtureSet,
    ) -> Result<Frame, &'static str> {
        self.capture_inner(
            scene,
            Some(&fixtures.font),
            &fixtures.art,
            fixtures.home_focus,
        )
    }

    pub fn capture_with_texture(
        &self,
        scene: Scene,
        texture: &FixtureTexture,
    ) -> Result<Frame, &'static str> {
        if scene != Scene::HomeRecentsTextured {
            return Err("external texture supplied to an untextured scene");
        }
        self.capture_inner(scene, None, std::slice::from_ref(texture), None)
    }

    fn capture_inner(
        &self,
        scene: Scene,
        font: Option<&egui::FontData>,
        textures: &[FixtureTexture],
        home_focus: Option<usize>,
    ) -> Result<Frame, &'static str> {
        let synthetic = (scene == Scene::HomeRecentsTextured && textures.is_empty())
            .then(FixtureTexture::synthetic);
        let textures = synthetic.as_ref().map_or(textures, std::slice::from_ref);
        let ctx = egui::Context::default();
        if scene != Scene::HomeFooterWash {
            ctx.set_fonts(scene::fixture_fonts(scene == Scene::HomeRecentsCjk, font));
        }
        let screen = Rect::from_min_max(Pos2::ZERO, egui::pos2(WIDTH as f32, HEIGHT as f32));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.0),
                ..Default::default()
            },
            |ui| scene.paint(ui.painter(), screen, textures, home_focus),
        );
        let atlas = TexturePixels::from_delta(&mut out.textures_delta)?;
        if out.pixels_per_point != 1.0 {
            return Err("smoke scene expects one pixel per logical point");
        }
        let primitives = ctx.tessellate(out.shapes, out.pixels_per_point);
        if primitives.is_empty() {
            return Err("production painter emitted no primitives");
        }
        Frame::from_primitives(&primitives, &atlas, textures)
    }
}

pub struct Frame {
    rgba: Vec<u8>,
}

impl Frame {
    /// Accept only in-order meshes with the font atlas or the explicit fixture ID.
    /// Unknown textures and paint callbacks never silently become white.
    fn from_primitives(
        primitives: &[ClippedPrimitive],
        atlas: &TexturePixels,
        fixtures: &[FixtureTexture],
    ) -> Result<Self, &'static str> {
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
            let atlas_mesh = mesh.texture_id == TextureId::Managed(0);
            let texture = match mesh.texture_id {
                TextureId::Managed(0) => atlas,
                TextureId::User(id) => {
                    let index = id
                        .checked_sub(1)
                        .and_then(|i| usize::try_from(i).ok())
                        .ok_or("invalid fixture texture ID")?;
                    &fixtures
                        .get(index)
                        .ok_or("fixture texture is not loaded")?
                        .0
                }
                _ => return Err("unknown texture ID in render-only mode"),
            };
            if mesh
                .vertices
                .iter()
                .any(|v| !(0.0..=1.0).contains(&v.uv.x) || !(0.0..=1.0).contains(&v.uv.y))
            {
                return Err("invalid texture UV");
            }
            if mesh.indices.len() % 3 != 0 || !mesh.is_valid() {
                return Err("invalid mesh triangle indices");
            }
            let clip = clip_rect.intersect(screen);
            if !clip.is_positive() {
                continue;
            }
            for tri in mesh.triangles() {
                raster_triangle(
                    &mut rgba,
                    tri.map(|i| mesh.vertices[i as usize]),
                    clip,
                    texture,
                    atlas_mesh,
                )?;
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

fn raster_triangle(
    rgba: &mut [u8],
    mut v: [Vertex; 3],
    clip: Rect,
    texture: &TexturePixels,
    atlas_mesh: bool,
) -> Result<(), &'static str> {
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
    let uv = v.map(|v| v.uv);
    let untextured = atlas_mesh && uv.iter().all(|p| *p == WHITE_UV);
    for py in lo(min_y)..lo(max_y) {
        let y = py as f64 + 0.5;
        for px in lo(min_x)..lo(max_x) {
            let x = px as f64 + 0.5;
            let w = [edge(b, c, x, y), edge(c, a, x, y), edge(a, b, x, y)];
            if !inside(w[0], b, c) || !inside(w[1], c, a) || !inside(w[2], a, b) {
                continue;
            }
            let weights = w.map(|w| w / area);
            let texel = if untextured {
                [255.0; 4]
            } else {
                let x = weights[0] * f64::from(uv[0].x)
                    + weights[1] * f64::from(uv[1].x)
                    + weights[2] * f64::from(uv[2].x);
                let y = weights[0] * f64::from(uv[0].y)
                    + weights[1] * f64::from(uv[1].y)
                    + weights[2] * f64::from(uv[2].y);
                texture.sample(egui::pos2(x as f32, y as f32))
            };
            let src = |ch: usize| {
                (weights[0] * colors[0][ch]
                    + weights[1] * colors[1][ch]
                    + weights[2] * colors[2][ch])
                    * texel[ch]
                    / 255.0
            };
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
    use egui::Color32;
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
    fn full_chrome_matches_the_isolated_bands_without_painting_the_body() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let full = gate.capture(Scene::HomeChrome).unwrap();
        let header = gate.capture(Scene::HomeHeader).unwrap();
        let footer = gate.capture(Scene::HomeFooter).unwrap();
        let whole = full.rgba.chunks_exact(4);
        for (i, (pixel, (top, bottom))) in whole
            .zip(header.rgba.chunks_exact(4).zip(footer.rgba.chunks_exact(4)))
            .enumerate()
        {
            let y = i / WIDTH;
            let (want, empty) = if y < HEIGHT / 2 {
                (top, bottom)
            } else {
                (bottom, top)
            };
            assert_eq!(pixel, want, "composition changed at pixel {i}");
            assert_eq!(
                empty, CLEAR,
                "a strip painted outside its band at pixel {i}"
            );
            if (60..HEIGHT - 60).contains(&y) {
                assert_eq!(
                    pixel, CLEAR,
                    "fixture unexpectedly painted the Home body at pixel {i}"
                );
            }
        }
        // Fixture status and controller legends produce more than solid backdrops.
        for strip in [
            &full.rgba[..60 * WIDTH * 4],
            &full.rgba[(HEIGHT - 60) * WIDTH * 4..],
        ] {
            assert!(strip.chunks_exact(4).filter(|p| p[0] > 210).count() > 200);
        }
    }

    #[test]
    fn fixture_numeric_status_font_has_digits_percent_and_clock() {
        let ctx = egui::Context::default();
        ctx.set_fonts(scene::fixture_fonts(false, None));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            ui.ctx().fonts_mut(|fonts| {
                let font = egui::FontId::monospace(18.0);
                assert!(fonts.has_glyphs(&font, "0123456789%:"));
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn new_chrome_scenes_are_distinct_and_keep_body_unpainted() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let base = gate.capture(Scene::HomeChrome).unwrap();
        for scene in [
            Scene::HomeSearch,
            Scene::HomeStatus,
            Scene::HomeLowerTabs,
            Scene::LibraryChrome,
            Scene::DetailChrome,
            Scene::SettingsChrome,
        ] {
            assert_eq!(Scene::from_name(scene.name()), Some(scene));
            let frame = gate.capture(scene).unwrap();
            assert_ne!(frame.rgba, base.rgba, "{}", scene.name());
            assert!(
                frame.rgba[60 * WIDTH * 4..(HEIGHT - 60) * WIDTH * 4]
                    .chunks_exact(4)
                    .all(|p| p == CLEAR),
                "{}",
                scene.name()
            );
        }
        let search = gate.capture(Scene::HomeSearch).unwrap();
        // Real focused Home search is white at the left edge; its actual status area stays distinct.
        assert!(pixel(&search.rgba, 1, 30)[0] > 210);
        assert!(pixel(&search.rgba, WIDTH - 1, 30)[0] < 210);
    }

    #[test]
    fn shared_recents_geometry_and_unloaded_paint_have_visible_tail_and_bounded_chrome() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let first = gate.capture(Scene::HomeRecents).unwrap();
        let tail = gate.capture(Scene::HomeRecentsTail).unwrap();
        assert_eq!(first.rgba[..60 * WIDTH * 4], tail.rgba[..60 * WIDTH * 4]);
        assert_eq!(
            first.rgba[(HEIGHT - 60) * WIDTH * 4..],
            tail.rgba[(HEIGHT - 60) * WIDTH * 4..]
        );
        assert_ne!(
            first.rgba[60 * WIDTH * 4..(HEIGHT - 60) * WIDTH * 4],
            tail.rgba[60 * WIDTH * 4..(HEIGHT - 60) * WIDTH * 4]
        );
        // A substantial emitted body is required; a blank chrome-only capture cannot pass.
        for frame in [first, tail] {
            let modified = frame.rgba[60 * WIDTH * 4..(HEIGHT - 60) * WIDTH * 4]
                .chunks_exact(4)
                .filter(|p| *p != CLEAR)
                .count();
            assert!(modified > 100_000);
        }
    }

    #[test]
    fn clipping_and_shared_edges_blend_once() {
        let mut mesh = egui::Mesh::default();
        let red = Color32::from_rgba_premultiplied(128, 0, 0, 128);
        mesh.add_colored_rect(Rect::from_min_max(Pos2::ZERO, egui::pos2(8.0, 8.0)), red);
        let frame = Frame::from_primitives(
            &[ClippedPrimitive {
                clip_rect: Rect::from_min_max(egui::pos2(2.0, 2.0), egui::pos2(6.0, 6.0)),
                primitive: Primitive::Mesh(mesh),
            }],
            &TexturePixels::white(),
            &[],
        )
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
    fn cjk_capture_uses_real_han_glyphs_and_all_scene_names_round_trip() {
        let ctx = egui::Context::default();
        ctx.set_fonts(scene::fixture_fonts(true, None));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            ui.ctx().fonts_mut(|fonts| {
                let font = egui::FontId::new(18.0, egui::FontFamily::Name("fixture-cjk".into()));
                for title in scene::CJK_TITLES {
                    assert!(fonts.has_glyphs(&font, title));
                }
            });
        });
        out.textures_delta.clear();
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let cjk = gate.capture(Scene::HomeRecentsCjk).unwrap();
        let english = gate.capture(Scene::HomeRecents).unwrap();
        assert_ne!(cjk.rgba, english.rgba);
        let names: std::collections::BTreeSet<_> = Scene::ALL.iter().map(|s| s.name()).collect();
        assert_eq!(names.len(), Scene::ALL.len());
        for scene in Scene::ALL {
            assert_eq!(Scene::from_name(scene.name()), Some(scene));
        }
    }

    #[test]
    fn user_texture_zero_uv_samples_art_not_white_and_respects_clip() {
        let clip = Rect::from_min_max(Pos2::ZERO, egui::pos2(3.0, 4.0));
        let mut mesh = egui::Mesh::with_texture(fixture::id(0));
        mesh.add_rect_with_uv(
            Rect::from_min_max(Pos2::ZERO, egui::pos2(4.0, 4.0)),
            Rect::from_min_max(Pos2::ZERO, Pos2::ZERO),
            Color32::WHITE,
        );
        let frame = Frame::from_primitives(
            &[ClippedPrimitive {
                clip_rect: clip,
                primitive: Primitive::Mesh(mesh),
            }],
            &TexturePixels::white(),
            &[FixtureTexture::synthetic()],
        )
        .unwrap();
        assert_eq!(pixel(&frame.rgba, 0, 0), [53, 114, 153, 255]);
        assert_eq!(pixel(&frame.rgba, 3, 0), CLEAR);
    }

    #[test]
    fn native_callbacks_and_external_textures_fail_closed() {
        let clip_rect = Rect::from_min_max(Pos2::ZERO, egui::pos2(8.0, 8.0));
        let callback = egui::PaintCallback {
            rect: clip_rect,
            callback: Arc::new(()),
        };
        assert!(
            Frame::from_primitives(
                &[ClippedPrimitive {
                    clip_rect,
                    primitive: Primitive::Callback(callback),
                }],
                &TexturePixels::white(),
                &[]
            )
            .is_err()
        );
        assert!(
            Frame::from_primitives(
                &[ClippedPrimitive {
                    clip_rect,
                    primitive: Primitive::Mesh(egui::Mesh::with_texture(TextureId::User(1))),
                }],
                &TexturePixels::white(),
                &[]
            )
            .is_err()
        );
    }
}
