//! Windowless Steam shell smoke harness, not an Aurora launcher or a pixel gate.

mod atlas;
mod capture_footer;
mod capture_viewport;
mod fixture;
// The included desktop painters exercise the same renderer-side texture contract.
#[cfg(test)]
#[path = "../../../apps/desktop/src/test_textures.rs"]
mod test_textures;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/home_scene_paint.rs"]
mod home_scene_paint;
mod home_footer_software {
    use super::home_scene_paint::{
        FOOTER_BLOCK, footer_blur_kernel, footer_sample, footer_source_blocks,
    };
    use egui::{Painter, Rect};
    include!("../../../apps/desktop/src/bigpicture/steam_ui/home_footer_software.rs");
}
mod library_capture;
mod tb15_batch;
#[cfg(test)]
#[path = "../../../apps/desktop/src/bigpicture/osk_draft_text.rs"]
mod osk_draft_text;
#[allow(dead_code)]
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/modal_backdrop_paint.rs"]
mod modal_backdrop_paint;
mod modal_backdrop_software {
    use super::modal_backdrop_paint::{BlurKernel, expand_scissor};
    use egui::Rect;
    include!("../../../apps/desktop/src/bigpicture/steam_ui/modal_backdrop_software.rs");
}
#[cfg(test)]
mod qam_lane_c_verify;
#[allow(dead_code)]
mod scene;
#[allow(dead_code)]
#[path = "../../../apps/desktop/src/bigpicture/steam_skin.rs"]
pub(crate) mod steam_skin;

use atlas::TexturePixels;

// The shared calibration painter reads the client's actual pure PadCalibration
// definition. Keep the standalone tool independent of device and session code.
#[path = "../../../crates/steamclient/src/pads_calibration.rs"]
mod desktop_pad_calibration;
pub(crate) use desktop_pad_calibration::PadCalibration;
extern crate self as client;

// The shared motion tests exercise the desktop's real pacing state and levels,
// without bringing in its platform HUD sampler or window/session dependencies.
#[cfg(test)]
#[path = "../../../apps/desktop/src/bigpicture/frame_pacer.rs"]
pub(crate) mod desktop_frame_pacer;
#[cfg(test)]
#[path = "../../../apps/desktop/src/bigpicture/perf_hud_layout/level.rs"]
pub(crate) mod desktop_perf_hud_level;
#[cfg(test)]
#[path = "../../../apps/desktop/src/bigpicture/test_ui.rs"]
pub(crate) mod test_ui;
#[cfg(test)]
mod bigpicture {
    pub(crate) mod steam_ui {
        pub(crate) use crate::scene::install_controller_test_fonts;
        // Shared OSK painter tests use the same pure caret implementation as
        // native chrome, already included by scene's chrome_paint.rs. Do not
        // import desktop launcher state or duplicate the caret module.
        pub(crate) mod chrome {
            pub(crate) use crate::scene::launcher_caret;
        }
    }
    pub(crate) use crate::test_ui;
    pub(crate) use crate::desktop_frame_pacer as frame_pacer;
    pub(crate) use crate::desktop_perf_hud_level as perf_hud_layout;
    pub(crate) use crate::steam_skin;
}

// This render-only crate shares animation and its tests, not the desktop's
// input owner or resume monitor. No stand-in input source is installed.
#[path = "../../../apps/desktop/src/bigpicture/ui_motion.rs"]
#[allow(dead_code)]
mod ui_motion;
pub use capture_viewport::CaptureViewport;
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

#[derive(Clone, Copy)]
pub(crate) struct CaptureCanvas {
    pub(crate) dpr: f32,
    pub(crate) chrome_scale: f32,
    pub(crate) footer_css: Option<f32>,
    pub(crate) separate_detail_footer: bool,
    pub(crate) detail_uncovered_header: bool,
    pub(crate) display_color_entry: Option<scene::display_color_capture::DisplayColorCapture>,
    pub(crate) internet_peer: Option<scene::settings_capture::peer::PeerCapture>,
}

impl CaptureCanvas {
    #[cfg(test)]
    fn new(reference: bool) -> Self {
        Self::with_viewport(reference, &CaptureViewport::ODIN_1080P)
    }

    fn with_viewport(reference: bool, viewport: &CaptureViewport) -> Self {
        if reference {
            // Geometry stays in CSS points. Apply the recorded pixel ratio
            // only when the egui meshes and clip rects reach the rasterizer.
            Self {
                dpr: viewport.dpr(),
                chrome_scale: 1.0,
                footer_css: Some(41.5),
                separate_detail_footer: false,
                detail_uncovered_header: viewport.detail_uncovered_header,
                display_color_entry: viewport.display_color_entry,
                internet_peer: viewport.internet_peer,
            }
        } else {
            // Keep the independent pre-reference smoke geometry.
            Self {
                dpr: 1.0,
                chrome_scale: HEIGHT as f32 / 720.0,
                footer_css: None,
                separate_detail_footer: false,
                detail_uncovered_header: false,
                display_color_entry: None,
                internet_peer: None,
            }
        }
    }

    pub(crate) fn logical(self, pixels: f32) -> f32 {
        pixels / self.dpr
    }

    fn screen(self) -> Rect {
        Rect::from_min_max(
            Pos2::ZERO,
            egui::pos2(self.logical(WIDTH as f32), self.logical(HEIGHT as f32)),
        )
    }
}
// An opaque fixture backdrop, not a claim about live Home background colors.
const CLEAR: [u8; 4] = [14, 20, 27, 255];

/// No application, OS, input, or power backend exists in this executable.
pub struct RenderOnly {
    detail_footer_probe: bool,
}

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
            Ok(Self { detail_footer_probe: false })
        } else {
            Err("set AURORA_HEADLESS_RENDER_ONLY=1 to render")
        }
    }

    /// Explicit render-only A/B diagnostic; never the default or a visual
    /// parity claim. Requires a measured TUNIC Activity binding and true blur.
    pub fn with_detail_footer_probe(mut self) -> Self {
        self.detail_footer_probe = true;
        self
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
        self.capture_inner(scene, None, &[], Default::default())
    }

    /// Preflight a manifest-fixture request before creating any output. None
    /// means the full scene batch. Settings without measured layout content
    /// would only draw chrome; it must never pass as a real candidate.
    pub fn validate_fixture_request(
        &self,
        scene: Option<Scene>,
        viewport: Option<&CaptureViewport>,
    ) -> Result<(), &'static str> {
        if scene == Some(Scene::GameMenuRowDiagnostic) {
            return Err("Gear row diagnostic requires synthetic input; not a parity scene");
        }
        if scene == Some(Scene::QamVeilDiagnostic) { return Err("QAM veil diagnostic is synthetic only"); }
        if scene == Some(Scene::QamPanelDiagnostic) { return Err("QAM panel diagnostic is synthetic only"); }
        if scene == Some(Scene::ControllerCalibrationDiagnostic) {
            return Err("Controller calibration diagnostic is synthetic; no measurement fixture");
        }
        if scene == Some(Scene::SettingsInternetPeer)
            && !viewport.is_some_and(|v| v.internet_peer.is_some())
        {
            return Err("Internet peer requires separate measured layout and anonymous state");
        }
        if scene == Some(Scene::SettingsDisplayColorEntry)
            && !viewport.is_some_and(|v| v.display_color_entry.is_some())
        {
            return Err("Display color entry requires separate measured layout and anonymous state");
        }
        if scene.is_none_or(|s| s == Scene::SettingsChrome)
            && !viewport.is_some_and(|v| v.settings.is_some())
        {
            return Err("fixture Settings requires measured Internet layout; set AURORA_HEADLESS_CAPTURE_LAYOUT_DIR");
        }
        if scene == Some(Scene::GearManageDiagnostic) {
            return Err("Gear Manage diagnostic is synthetic only; no measured fixture support");
        }
        Ok(())
    }

    pub fn capture_with_fixture(
        &self,
        scene: Scene,
        fixtures: &FixtureSet,
    ) -> Result<Frame, &'static str> {
        self.capture_inner(
            scene,
            Some(&fixtures.fonts),
            &fixtures.art,
            fixtures.presentation,
        )
    }

    pub fn capture_with_measured_fixture(
        &self,
        scene: Scene,
        fixtures: &FixtureSet,
        viewport: CaptureViewport,
    ) -> Result<Frame, &'static str> {
        self.capture_inner_with_viewport(
            scene,
            Some(&fixtures.fonts),
            &fixtures.art,
            fixtures.presentation,
            viewport,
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
        self.capture_inner(scene, None, std::slice::from_ref(texture), Default::default())
    }

    fn capture_inner(
        &self,
        scene: Scene,
        fonts: Option<&fixture::FixtureFonts>,
        textures: &[FixtureTexture],
        presentation: fixture::FixturePresentation,
    ) -> Result<Frame, &'static str> {
        self.capture_inner_with_viewport(
            scene,
            fonts,
            textures,
            presentation,
            CaptureViewport::ODIN_1080P,
        )
    }

    fn capture_inner_with_viewport(
        &self,
        scene: Scene,
        fonts: Option<&fixture::FixtureFonts>,
        textures: &[FixtureTexture],
        presentation: fixture::FixturePresentation,
        viewport: CaptureViewport,
    ) -> Result<Frame, &'static str> {
        let synthetic = (scene == Scene::HomeRecentsTextured && textures.is_empty())
            .then(FixtureTexture::synthetic);
        let textures = synthetic.as_ref().map_or(textures, std::slice::from_ref);
        let reference = fonts.is_some() && scene != Scene::HomeFooterWash;
        if scene == Scene::SettingsInternetPeer && !reference {
            return Err("Internet peer requires an explicit measured fixture");
        }
        if scene == Scene::SettingsDisplayColorEntry && !reference {
            return Err("Display color entry requires an explicit measured fixture");
        }
        if reference {
            // Also guard direct library callers, including ones presenting the
            // legacy Odin viewport as if it were a measured content fixture.
            self.validate_fixture_request(Some(scene), Some(&viewport))?;
        }
        let language = if reference {
            i18n::Lang::SimplifiedChinese
        } else {
            i18n::Lang::English
        };
        let mut canvas = CaptureCanvas::with_viewport(reference, &viewport);
        if self.detail_footer_probe &&
            (!reference || scene != Scene::DetailChrome || viewport.settings.is_none()
                || presentation.detail != Some(fixture::BoundDetail::InstalledActivity)
                || !presentation.detail_has_blur)
        {
            return Err("Detail footer probe requires four measured layouts, bound TUNIC Activity, and same-game blur");
        }
        canvas.separate_detail_footer = self.detail_footer_probe;
        let ctx = egui::Context::default();
        if matches!(scene, Scene::SettingsDisplayColorEntry | Scene::SettingsInternetPeer) {
            scene::display_color_capture::configure_caption_context(&ctx);
        }
        if scene != Scene::HomeFooterWash {
            ctx.set_fonts(scene::fixture_fonts(scene == Scene::HomeRecentsCjk, fonts));
        }
        let screen = canvas.screen();
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(0.0),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(canvas.dpr);
        let footer_input = canvas.separate_detail_footer.then(|| input.clone());
        let mut out = ctx.run_ui(input, |ui| {
            let settings = if reference { viewport.settings.as_ref() } else { None };
            scene.paint(ui.painter(), screen, canvas, language, textures, presentation, settings);
        });
        let atlas = TexturePixels::from_delta(&mut out.textures_delta)?;
        if out.pixels_per_point != canvas.dpr {
            return Err("render-only viewport did not apply the requested DPR");
        }
        let primitives = ctx.tessellate(out.shapes, out.pixels_per_point);
        if primitives.is_empty() {
            return Err("production painter emitted no primitives");
        }
        let backdrop = match scene {
            Scene::PowerBackdropDiagnostic => BackdropPass::PowerDiagnostic,
            Scene::HomeMainMenu => BackdropPass::HomeMainMenu,
            Scene::LibraryChrome if reference && presentation.library_capture.is_some() => {
                BackdropPass::LibraryFooter
            }
            _ => BackdropPass::None,
        };
        let mut frame = Frame::from_primitives_with_backdrop(
            &primitives, &atlas, textures, out.pixels_per_point, backdrop,
        )?;
        if let Some(input) = footer_input {
            let bottom = canvas.footer_css.expect("measured footer");
            let bar = Rect::from_min_max(egui::pos2(screen.left(), screen.bottom() - bottom), screen.max);
            // Blur only the already-composited scene, before any footer ink.
            if !scene::detail_body_paint::compose_detail_footer_rgba(&mut frame.rgba, WIDTH, HEIGHT, bar, canvas.dpr) {
                return Err("invalid Detail footer backdrop bounds");
            }

            let footer_ctx = egui::Context::default();
            footer_ctx.set_fonts(scene::fixture_fonts(false, fonts));
            let mut out = footer_ctx.run_ui(input, |ui| {
                let painter = ui.painter().with_clip_rect(bar);
                scene::detail_body_paint::paint_detail_footer_material(
                    &painter, bar, scene::detail_body_paint::DetailFooterMaterial::BlurredFrame,
                );
                capture_footer::paint(
                    &painter, bar,
                    capture_footer::Legend::KeyboardNavigation, language, canvas.dpr,
                );
            });
            // Consume or reject the real texture commands before any early
            // return. Preserve the footer's existing DPR-error precedence.
            let atlas = TexturePixels::from_delta(&mut out.textures_delta);
            if out.pixels_per_point != canvas.dpr {
                return Err("Detail footer did not apply the capture DPR");
            }
            let atlas = atlas?;
            let ink = footer_ctx.tessellate(out.shapes, out.pixels_per_point);
            frame.paint_primitives(&ink, &atlas, &[], canvas.dpr, BackdropPass::None)?;
        }
        Ok(frame)
    }
}

pub struct Frame {
    rgba: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackdropPass {
    None,
    LibraryFooter,
    PowerDiagnostic,
    HomeMainMenu,
}

impl Frame {
    /// No user-defined callback is invoked by render-only mode.
    #[cfg(test)]
    fn from_primitives(
        primitives: &[ClippedPrimitive],
        atlas: &TexturePixels,
        fixtures: &[FixtureTexture],
        dpr: f32,
    ) -> Result<Self, &'static str> {
        Self::from_primitives_with_backdrop(primitives, atlas, fixtures, dpr, BackdropPass::None)
    }

    fn from_primitives_with_backdrop(
        primitives: &[ClippedPrimitive],
        atlas: &TexturePixels,
        fixtures: &[FixtureTexture],
        dpr: f32,
        backdrop: BackdropPass,
    ) -> Result<Self, &'static str> {
        let mut frame = Self { rgba: CLEAR.repeat(WIDTH * HEIGHT) };
        frame.paint_primitives(primitives, atlas, fixtures, dpr, backdrop)?;
        Ok(frame)
    }

    fn paint_primitives(
        &mut self,
        primitives: &[ClippedPrimitive],
        atlas: &TexturePixels,
        fixtures: &[FixtureTexture],
        dpr: f32,
        mut backdrop: BackdropPass,
    ) -> Result<(), &'static str> {
        if !dpr.is_finite() || dpr <= 0.0 {
            return Err("invalid pixel ratio");
        }
        let screen = Rect::from_min_max(Pos2::ZERO, egui::pos2(WIDTH as f32, HEIGHT as f32));
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            if let Primitive::Callback(mark) = primitive {
                if mark.callback.is::<home_footer_software::HomeFooterBackdrop>() {
                    // Marker payload is only a type tag. There is no executable
                    // callback; coverage is clipped and the backdrop stays local.
                    let r = mark.rect.intersect(*clip_rect);
                    if r.is_finite() && r.is_positive() {
                        home_footer_software::blur_footer(
                            &mut self.rgba, WIDTH, HEIGHT,
                            Rect::from_min_max(r.min * dpr, r.max * dpr), dpr,
                        );
                    }
                    continue;
                }
                if backdrop == BackdropPass::LibraryFooter
                    && mark.callback.is::<scene::library_backplate_paint::FooterBackdrop>()
                {
                    // Only this typed, sealed marker is accepted, once, on
                    // the measured Library capture, in the footer band.
                    let to_px = |r: Rect| Rect::from_min_max(
                        egui::pos2(r.min.x * dpr, r.min.y * dpr),
                        egui::pos2(r.max.x * dpr, r.max.y * dpr),
                    );
                    let bar = to_px(mark.rect);
                    if !bar.is_finite() || bar.left().abs() > 1.0
                        || (bar.right() - screen.right()).abs() > 1.0
                        || (bar.bottom() - screen.bottom()).abs() > 1.0
                        || (bar.height() - 41.5 * dpr).abs() > 1.0
                    {
                        return Err("invalid captured Library footer bounds");
                    }
                    let clipped = bar.intersect(to_px(*clip_rect)).intersect(screen);
                    if !clipped.is_positive() {
                        return Err("empty captured Library footer bounds");
                    }
                    scene::library_backplate_paint::blur_footer_band(&mut self.rgba, [WIDTH, HEIGHT], clipped, dpr);
                    backdrop = BackdropPass::None;
                    continue;
                }
                if matches!(backdrop, BackdropPass::PowerDiagnostic | BackdropPass::HomeMainMenu) {
                    if let Some(blur) = mark.callback.downcast_ref::<modal_backdrop_paint::BackdropBlur>() {
                        let rect = mark.rect.intersect(*clip_rect);
                        let rect = Rect::from_min_max(rect.min * dpr, rect.max * dpr).intersect(screen);
                        let kernel = blur.kernel(dpr)
                            .ok_or("invalid diagnostic Power blur radius")?;
                        if !modal_backdrop_software::blur_rgba8(&mut self.rgba, WIDTH, HEIGHT, rect, &kernel) {
                            return Err("invalid diagnostic Power blur clip");
                        }
                        // Test-only data, one typed marker, not arbitrary executable callbacks.
                        backdrop = BackdropPass::None;
                        continue;
                    }
                }
                return Err("paint callbacks are unsupported in render-only mode");
            }
            let Primitive::Mesh(mesh) = primitive else {
                unreachable!()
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
            // Tessellation uses points; the rasterizer takes physical pixels.
            // Transform clipping and positions together, never art/atlas UVs.
            let to_px = |point: Pos2| egui::pos2(point.x * dpr, point.y * dpr);
            let clip =
                Rect::from_min_max(to_px(clip_rect.min), to_px(clip_rect.max)).intersect(screen);
            if !clip.is_positive() {
                continue;
            }
            for tri in mesh.triangles() {
                raster_triangle(
                    &mut self.rgba,
                    tri.map(|i| {
                        let mut v = mesh.vertices[i as usize];
                        v.pos = to_px(v.pos);
                        v
                    }),
                    clip,
                    texture,
                    atlas_mesh,
                )?;
            }
        }
        Ok(())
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
    use crate::bigpicture::test_ui::TestUi;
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
    fn display_entry_is_explicit_and_never_emits_unverified_smoke() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let scene = Scene::SettingsDisplayColorEntry;
        assert_eq!(Scene::from_name("settings-display-color-entry"), Some(scene));
        assert!(!Scene::ALL.contains(&scene));
        assert!(gate.capture(scene).is_err());
        assert!(gate.validate_fixture_request(Some(scene), Some(&CaptureViewport::ODIN_1080P)).is_err());
    }

    #[test]
    fn internet_peer_is_explicit_and_never_emits_unverified_smoke() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let scene = Scene::SettingsInternetPeer;
        assert_eq!(Scene::from_name("settings-internet-peer"), Some(scene));
        assert!(!Scene::ALL.contains(&scene));
        assert!(gate.capture(scene).is_err());
        assert!(gate.validate_fixture_request(Some(scene), Some(&CaptureViewport::ODIN_1080P)).is_err());
    }

    #[test]
    fn fixture_preflight_requires_settings_evidence_without_changing_other_scenes() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let legacy = CaptureViewport::ODIN_1080P;
        for scene in [None, Some(Scene::SettingsChrome)] {
            let error = gate.validate_fixture_request(scene, None).unwrap_err();
            assert!(error.contains("AURORA_HEADLESS_CAPTURE_LAYOUT_DIR"));
            assert_eq!(gate.validate_fixture_request(scene, Some(&legacy)), Err(error));
        }
        for scene in Scene::ALL.into_iter().filter(|s| *s != Scene::SettingsChrome) {
            assert!(gate.validate_fixture_request(Some(scene), None).is_ok());
            assert!(gate.validate_fixture_request(Some(scene), Some(&legacy)).is_ok());
        }
        // Public synthetic smoke stays available but not measured content.
        assert!(gate.capture(Scene::SettingsChrome).is_ok());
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
        ctx.run_unrendered(Default::default(), |ui| {
            ui.ctx().fonts_mut(|fonts| {
                let font = egui::FontId::monospace(18.0);
                assert!(fonts.has_glyphs(&font, "0123456789%:"));
            });
        });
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
            1.0,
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
        ctx.run_unrendered(Default::default(), |ui| {
            ui.ctx().fonts_mut(|fonts| {
                let font = egui::FontId::new(18.0, egui::FontFamily::Name("fixture-cjk".into()));
                for title in scene::CJK_TITLES {
                    assert!(fonts.has_glyphs(&font, title));
                }
            });
        });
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
    fn reference_canvas_matches_odin_css_extent_and_transforms_clip_once() {
        let canvas = CaptureCanvas::new(true);
        let screen = canvas.screen();
        assert_eq!(
            (screen.width().ceil(), screen.height().ceil()),
            (1353.0, 761.0)
        );
        assert_eq!(canvas.footer_css, Some(41.5));
        let mut mesh = egui::Mesh::default();
        mesh.add_colored_rect(
            Rect::from_min_max(Pos2::ZERO, egui::pos2(8.0, 8.0)),
            Color32::RED,
        );
        let clip = Rect::from_min_max(egui::pos2(2.0, 2.0), egui::pos2(4.0, 4.0));
        let frame = Frame::from_primitives(
            &[ClippedPrimitive {
                clip_rect: clip,
                primitive: Primitive::Mesh(mesh),
            }],
            &TexturePixels::white(),
            &[],
            canvas.dpr,
        )
        .unwrap();
        assert_eq!(pixel(&frame.rgba, 2, 3), CLEAR);
        assert_eq!(pixel(&frame.rgba, 3, 3), Color32::RED.to_array());
        assert_eq!(pixel(&frame.rgba, 5, 5), Color32::RED.to_array());
        assert_eq!(pixel(&frame.rgba, 6, 5), CLEAR);
    }

    #[test]
    fn alternate_measured_dpr_keeps_css_layout_and_clip_transform_independent() {
        let viewport = CaptureViewport::from_sidecar(
            br#"{"lang":"zh-cn","viewport":{"width":1536,"height":864,"dpr":1.25}}"#,
        )
        .unwrap();
        let canvas = CaptureCanvas::with_viewport(true, &viewport);
        let screen = canvas.screen();
        assert_eq!((screen.width(), screen.height()), (1536.0, 864.0));
        assert_eq!(scene::snapshot_scale(canvas), 1.0);
        let mut mesh = egui::Mesh::default();
        mesh.add_colored_rect(
            Rect::from_min_size(Pos2::ZERO, egui::vec2(9.0, 9.0)),
            Color32::RED,
        );
        let clip_rect = Rect::from_min_max(egui::pos2(4.0, 4.0), egui::pos2(8.0, 8.0));
        let frame = Frame::from_primitives(
            &[ClippedPrimitive {
                clip_rect,
                primitive: Primitive::Mesh(mesh),
            }],
            &TexturePixels::white(),
            &[],
            canvas.dpr,
        )
        .unwrap();
        assert_eq!(pixel(&frame.rgba, 4, 5), CLEAR);
        assert_eq!(pixel(&frame.rgba, 5, 4), CLEAR);
        assert_eq!(pixel(&frame.rgba, 5, 5), Color32::RED.to_array());
        assert_eq!(pixel(&frame.rgba, 9, 9), Color32::RED.to_array());
        assert_eq!(pixel(&frame.rgba, 10, 9), CLEAR);
        assert_eq!(pixel(&frame.rgba, 9, 10), CLEAR);
    }

    #[test]
    fn reference_footer_uses_real_chinese_catalog_at_css_font_size() {
        use i18n::{Lang, tr_for_language};
        let canvas = CaptureCanvas::new(true);
        let screen = canvas.screen();
        let ctx = egui::Context::default();
        ctx.set_fonts(scene::fixture_fonts(true, None));
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(canvas.dpr);
        let out = ctx.run_unrendered(input, |ui| {
            Scene::HomeFooter.paint(ui.painter(), screen, canvas, Lang::SimplifiedChinese, &[], Default::default(), None);
        });
        assert_eq!(out.pixels_per_point, canvas.dpr);
        for key in scene::LOCALIZED_KEYS {
            let label = tr_for_language(Lang::SimplifiedChinese, key);
            assert!(label.chars().any(|ch| !ch.is_ascii()), "{key}: {label}");
        }
        // The capture legend uses 12 CSS px and 0.5 CSS px letter spacing,
        // independently of the production footer's Odin UI scale.
        for key in ["Menu", "Options", "Select", capture_footer::BACK_KEY] {
            let label = tr_for_language(Lang::SimplifiedChinese, key);
            assert!(
                out.shapes.iter().any(|item| {
                    matches!(&item.shape, egui::Shape::Text(text)
                    if text.galley.job.text == label
                    && text.galley.job.sections[0].format.font_id.size == 12.0
                    && text.galley.job.sections[0].format.extra_letter_spacing == 0.5
                    && text.galley.job.sections[0].format.line_height == Some(22.0))
                }),
                "{label}"
            );
        }
    }

    #[test]
    fn reference_keyboard_pages_use_capture_mode_and_localized_css_labels() {
        use i18n::{Lang, tr_for_language};
        let canvas = CaptureCanvas::new(true);
        let screen = canvas.screen();
        let fixture_lang = Lang::SimplifiedChinese;
        assert_eq!(
            tr_for_language(fixture_lang, capture_footer::BACK_KEY),
            "\u{8fd4}\u{56de}"
        );
        assert_eq!(
            tr_for_language(fixture_lang, capture_footer::FILTER_KEY),
            "\u{7b5b}\u{9009}\u{6761}\u{4ef6}"
        );
        assert_eq!(
            tr_for_language(fixture_lang, capture_footer::SORT_KEY),
            "\u{6392}\u{5e8f}\u{65b9}\u{5f0f}\u{ff1a}"
        );
        assert_eq!(tr_for_language(fixture_lang, "Back"), "\u{540e}\u{9000}");

        for (scene, expected_caps, expected_keys) in [
            (
                Scene::LibraryChrome,
                &["Shift", "+", "Tab", "F3", "F4", "F9", "Enter", "Esc"][..],
                &[
                    "Menu",
                    capture_footer::FILTER_KEY,
                    capture_footer::SORT_KEY,
                    "Options",
                    "Select",
                    capture_footer::BACK_KEY,
                ][..],
            ),
            (
                Scene::DetailChrome,
                &["Shift", "+", "Tab", "Enter", "Esc"][..],
                &["Menu", "Select", capture_footer::BACK_KEY][..],
            ),
            (
                Scene::SettingsChrome,
                &["Shift", "+", "Tab", "Enter", "Esc"][..],
                &["Menu", "Select", capture_footer::BACK_KEY][..],
            ),
        ] {
            let ctx = egui::Context::default();
            ctx.set_fonts(scene::fixture_fonts(true, None));
            let mut input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(canvas.dpr);
            let out = ctx.run_unrendered(input, |ui| {
                scene.paint(ui.painter(), screen, canvas, fixture_lang, &[], Default::default(), None);
            });
            assert_eq!(out.pixels_per_point, 1.42);
            let bottom = screen.bottom() - canvas.footer_css.unwrap();
            let text: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|item| match &item.shape {
                    egui::Shape::Text(t) if t.pos.y >= bottom => Some(t),
                    _ => None,
                })
                .collect();
            assert_eq!(
                text.len(),
                expected_caps.len() + expected_keys.len(),
                "{scene:?}"
            );
            for &cap in expected_caps {
                assert!(
                    text.iter().any(|shape| shape.galley.job.text == cap),
                    "{scene:?} {cap}"
                );
            }
            for &key in expected_keys {
                let label = tr_for_language(fixture_lang, key);
                let t = text
                    .iter()
                    .find(|t| t.galley.job.text == label)
                    .unwrap_or_else(|| panic!("{scene:?} missing {label}"));
                let format = &t.galley.job.sections[0].format;
                assert_eq!(format.font_id.size, 12.0);
                assert_eq!(format.extra_letter_spacing, 0.5);
                assert_eq!(format.line_height, Some(22.0));
                assert!(t.pos.x >= 30.0 && t.pos.x + t.galley.size().x <= screen.right() - 30.0);
            }
            let mut widths: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|item| match &item.shape {
                    egui::Shape::Rect(r)
                        if r.fill == Color32::WHITE
                            && r.rect.top() > bottom
                            && (r.rect.height() - 24.0).abs() < 0.001
                            && (r.rect.height() * canvas.dpr - 34.08).abs() < 0.001 =>
                    {
                        Some(r.rect.width().round() as u32)
                    }
                    _ => None,
                })
                .collect();
            widths.sort_unstable();
            assert_eq!(
                widths,
                if scene == Scene::LibraryChrome {
                    vec![30, 31, 31, 35, 37, 44, 47]
                } else {
                    vec![35, 37, 44, 47]
                }
            );
            for cap in expected_caps.iter().filter(|&&cap| cap != "+") {
                let format = &text
                    .iter()
                    .find(|t| t.galley.job.text == *cap)
                    .unwrap()
                    .galley
                    .job
                    .sections[0]
                    .format;
                assert_eq!(
                    (format.font_id.size, format.line_height),
                    (12.0, Some(20.4))
                );
            }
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
            1.0,
        )
        .unwrap();
        assert_eq!(pixel(&frame.rgba, 0, 0), [53, 114, 153, 255]);
        assert_eq!(pixel(&frame.rgba, 3, 0), CLEAR);
    }

    #[test]
    fn bound_art_preserves_focus_brightness_and_projects_capture_dpr() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let textures: Vec<_> = (0..=fixture::HOME_FOCUS_HEADER_INDEX)
            .map(|_| {
                FixtureTexture(TexturePixels {
                    size: [1, 1],
                    pixels: vec![Color32::from_rgb(160, 100, 60)],
                })
            })
            .collect();
        let art = [160, 100, 60, 255];
        let dim = [144, 90, 54, 255];
        let library = gate
            .capture_inner(Scene::LibraryChrome, None, &textures, fixture::FixturePresentation {
                home_focus: Some(0), ..Default::default()
            })
            .unwrap();
        assert_eq!(pixel(&library.rgba, 100, 250), art);
        assert_eq!(pixel(&library.rgba, 1620, 250), dim);
        // 1135.5 CSS * 1.42 = 1612.41; width-ratio projection began at x=1611.
        assert_ne!(pixel(&library.rgba, 1611, 250), dim);
        assert_eq!(pixel(&library.rgba, 1612, 250), dim);
        assert_ne!(pixel(&library.rgba, 6, 100), pixel(&library.rgba, 6, 920));
        let home = gate
            .capture_inner(Scene::HomeRecentsTextured, None, &textures, fixture::FixturePresentation {
                home_focus: Some(0),
                home_captured_slots: Some(fixture::captured_home_slots(None)),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(pixel(&home.rgba, 100, 650), art);
        assert_eq!(pixel(&home.rgba, 780, 650), dim);
        assert_ne!(
            pixel(&home.rgba, 1240, 650),
            dim,
            "unstaged slot stays empty"
        );

        let mut with_hushwood = textures;
        let extra = with_hushwood.len();
        with_hushwood.push(FixtureTexture(TexturePixels {
            size: [1, 1],
            pixels: vec![Color32::from_rgb(30, 200, 80)],
        }));
        let filled = gate.capture_inner(
            Scene::HomeRecentsTextured, None, &with_hushwood, fixture::FixturePresentation {
                home_focus: Some(0),
                home_captured_slots: Some(fixture::captured_home_slots(Some(extra))),
                ..Default::default()
            },
        ).unwrap();
        assert_eq!(pixel(&filled.rgba, 1240, 650), [27, 180, 72, 255]);
        assert_eq!(pixel(&filled.rgba, 1500, 650), pixel(&home.rgba, 1500, 650));
    }

    #[test]
    fn bound_detail_paints_body_material_without_a_substitute_hero() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let textures: Vec<_> = (0..=fixture::HOME_FOCUS_HEADER_INDEX)
            .map(|_| {
                FixtureTexture(TexturePixels {
                    size: [1, 1],
                    pixels: vec![Color32::from_rgb(160, 100, 60)],
                })
            })
            .collect();
        let frame = gate
            .capture_inner(Scene::DetailChrome, None, &textures, fixture::FixturePresentation {
                detail: Some(fixture::BoundDetail::ArtworkOnly), ..Default::default()
            })
            .unwrap();
        assert_eq!(pixel(&frame.rgba, 890, 400), [160, 100, 60, 255]);
        let body = pixel(&frame.rgba, 890, 600);
        let corner = pixel(&frame.rgba, 1910, 980);
        assert!(body[0] > corner[0] && body[1] > corner[1]);
        assert!(
            body[0] < 44 && body[1] < 50,
            "body tint stays below glass center"
        );
        assert_eq!(
            pixel(&gate.capture(Scene::DetailChrome).unwrap().rgba, 890, 600),
            CLEAR
        );
    }

    #[test]
    fn same_detail_state_paints_play_and_opt_in_blur_without_touching_the_sharp_hero() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let texture = |color| FixtureTexture(TexturePixels { size: [1, 1], pixels: vec![color] });
        let mut art = (0..fixture::DETAIL_HERO_BLUR_INDEX)
            .map(|_| texture(Color32::from_rgb(160, 100, 60)))
            .collect::<Vec<_>>();
        let capture = |art: &[FixtureTexture], state, detail_has_blur| {
            // Bound Detail state remains independent of the selected Home row.
            gate.capture_inner(Scene::DetailChrome, None, art, fixture::FixturePresentation {
                detail: Some(state), detail_has_blur, ..Default::default()
            }).unwrap()
        };
        let artwork_only = capture(&art, fixture::BoundDetail::ArtworkOnly, false);
        let installed = capture(&art, fixture::BoundDetail::InstalledActivity, false);
        assert_ne!(pixel(&artwork_only.rgba, 70, 550), pixel(&installed.rgba, 70, 550));
        assert_eq!(pixel(&installed.rgba, 70, 550), crate::steam_skin::SpPalette::PLAY_GREEN.to_array());

        art.push(texture(Color32::from_rgb(250, 30, 90)));
        let with_unrelated_art = capture(&art, fixture::BoundDetail::InstalledActivity, false);
        assert_eq!(pixel(&installed.rgba, 890, 600), pixel(&with_unrelated_art.rgba, 890, 600));
        let with_blur = capture(&art, fixture::BoundDetail::InstalledActivity, true);
        assert_eq!(pixel(&installed.rgba, 890, 400), pixel(&with_blur.rgba, 890, 400));
        assert_ne!(pixel(&installed.rgba, 890, 600), pixel(&with_blur.rgba, 890, 600));
        assert_eq!(pixel(&installed.rgba, 70, 550), pixel(&with_blur.rgba, 70, 550));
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
                &[],
                1.0,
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
                &[],
                1.0,
            )
            .is_err()
        );
    }
    #[test]
    fn r54_home_bound_hero_uses_shared_full_stage_for_all_focus_indices() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        for focused in 0..fixture::COVER_COUNT {
            let hero_color = Color32::from_rgb(40 + focused as u8 * 20, 60, 200);
            let textures: Vec<_> = (0..=fixture::HOME_FOCUS_HEADER_INDEX)
                .map(|i| {
                    let (size, color) = if i == fixture::HOME_HERO_INDEX {
                        ([32, 10], hero_color)
                    } else {
                        ([2, 3], Color32::from_rgb(120, 80, 40))
                    };
                    FixtureTexture(TexturePixels { size, pixels: vec![color; size[0] * size[1]] })
                }).collect();
            let frame = gate.capture_inner(Scene::HomeRecentsTextured, None, &textures,
                fixture::FixturePresentation { home_focus: Some(focused), ..Default::default() }).unwrap();
            for x in [20, 960, 1899] {
                assert_eq!(pixel(&frame.rgba, x, 400), hero_color.to_array(), "focus={focused}, x={x}");
            }
        }
    }

    #[test]
    fn shared_body_scenes_draw_real_texture_slots_and_menu_focus() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let art = (0..23)
            .map(|i| {
                let size = if matches!(i, 7 | 9) { [32, 10] } else { [4, 6] };
                FixtureTexture(TexturePixels {
                    size,
                    pixels: vec![Color32::from_rgb((i * 9) as u8, 70, 140); size[0] * size[1]],
                })
            })
            .collect::<Vec<_>>();
        let home = gate.capture_inner(Scene::HomeRecentsTextured, None, &art, Default::default()).unwrap();
        let library = gate.capture_inner(Scene::LibraryChrome, None, &art, Default::default()).unwrap();
        let detail = gate.capture_inner(Scene::DetailChrome, None, &art, Default::default()).unwrap();
        let menu = gate.capture_inner(Scene::HomeMainMenu, None, &art, Default::default()).unwrap();

        // The second bound Library row reaches the rasterizer (slot 10 + 6).
        assert_eq!(pixel(&library.rgba, 170, 780), [144, 70, 140, 255]);
        // An unbound mixed fixture must not show Detail art as Home wallpaper.
        let plain = gate.capture_inner(Scene::HomeRecents, None, &[], Default::default()).unwrap();
        assert_eq!(pixel(&home.rgba, 1300, 170), pixel(&plain.rgba, 1300, 170));
        assert_eq!(pixel(&detail.rgba, 1300, 170), [63, 70, 140, 255]);
        // The menu's production selected-row ink and body clip are drawn.
        assert_ne!(pixel(&menu.rgba, 65, 280), pixel(&home.rgba, 65, 280));
        assert_eq!(pixel(&menu.rgba, 65, 1060), pixel(&home.rgba, 65, 1060));
    }

}

#[cfg(test)]
mod detail_footer_probe_tests {
    #[test]
    fn probe_is_explicit_and_refuses_synthetic_or_other_scene() {
        use crate::{RenderOnly, Scene};
        let gate = RenderOnly::from_flag(Some(std::ffi::OsStr::new("1"))).unwrap().with_detail_footer_probe();
        assert!(gate.capture(Scene::DetailChrome).is_err());
        assert!(gate.capture(Scene::HomeFooterWash).is_err());
    }
}

#[cfg(test)]
mod power_backdrop_diagnostic_tests {
    #[test]
    fn power_marker_is_opt_in_and_blurs_only_behind_the_foreground() {
        use super::{RenderOnly, Scene, WIDTH};
        use std::ffi::OsStr;

        let scene = Scene::PowerBackdropDiagnostic;
        assert!(!Scene::ALL.contains(&scene));
        assert_eq!(Scene::from_name(scene.name()), Some(scene));
        let frame = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap().capture(scene).unwrap();
        let px = |x: usize, y: usize| &frame.rgba[(y * WIDTH + x) * 4..(y * WIDTH + x) * 4 + 4];
        assert!(px(199, 130)[0] > 0 && px(199, 130)[0] < 38);
        assert!(px(200, 130)[0] > px(199, 130)[0] && px(200, 130)[0] < 38);
        assert_eq!(px(210, 150), &[255, 0, 255, 255]);
        assert_eq!(px(199, 150)[3], 255);
    }
}

#[cfg(test)]
mod controller_calibration_diagnostic_tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn calibration_diagnostic_is_explicit_only_and_renders_read_only_rows() {
        let gate = RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap();
        let scene = Scene::from_name("controller-calibration-diagnostic").unwrap();
        assert_eq!(scene, Scene::ControllerCalibrationDiagnostic);
        assert!(!Scene::ALL.contains(&scene));
        assert!(gate.validate_fixture_request(Some(scene), Some(&CaptureViewport::ODIN_1080P)).is_err());
        let frame = gate.capture(scene).unwrap();
        let px = |x: usize, y: usize| &frame.rgba[(y * WIDTH + x) * 4..][..4];
        let bg = px(1, 1);
        // Top=0, synthetic DPI/scale=1.5, first data row y=192..255, last y=570..633.
        // Both label/value columns must emit ink on the first and last rows.
        for (top, left_end, right_start) in [(192, 850, 1300), (570, 850, 1300)] {
            assert!((top + 16..top + 45).any(|y| (365..left_end).any(|x| px(x, y) != bg)));
            assert!((top + 16..top + 45).any(|y| (right_start..1550).any(|x| px(x, y) != bg)));
            assert!((top..top + 63).all(|y| px(10, y) == bg));
        }
    }
}
