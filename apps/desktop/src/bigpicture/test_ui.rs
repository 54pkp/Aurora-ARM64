use crate::test_textures::FrameTextures;
use std::sync::{Arc, Mutex};

/// For test contexts used exclusively for input, layout or shape assertions.
/// A renderer (including a software atlas) needs every frame's original
/// texture updates and must keep using Context::run_ui instead.
pub(crate) trait TestUi {
    fn run_unrendered(&self, input: egui::RawInput, draw: impl FnMut(&mut egui::Ui)) -> egui::FullOutput;
}

fn texture_cache(ctx: &egui::Context) -> Arc<Mutex<FrameTextures>> {
    // Context clones used by test helpers still share one renderer cache.
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Arc<Mutex<FrameTextures>>>(egui::Id::unique("headless-test-textures"))
            .clone()
    })
}

impl TestUi for egui::Context {
    fn run_unrendered(&self, input: egui::RawInput, draw: impl FnMut(&mut egui::Ui)) -> egui::FullOutput {
        let mut output = self.run_ui(input, draw);
        texture_cache(self).lock().unwrap().finish(&mut output);
        output
    }
}

#[test]
fn unrendered_frames_keep_shapes_and_consume_both_texture_updates_and_releases() {
    let ctx = egui::Context::default();
    let texture = ctx.load_texture(
        "test-ui", egui::ColorImage::filled([2, 2], egui::Color32::WHITE), egui::TextureOptions::LINEAR,
    );
    let id = texture.id();
    let first = ctx.run_unrendered(Default::default(), |ui| {
        ui.painter().circle_filled(egui::pos2(20.0, 20.0), 3.0, egui::Color32::WHITE);
    });
    assert!(first.textures_delta.is_empty());
    assert!(first.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(_))));
    assert!(ctx.tex_manager().read().meta(id).is_some());
    let renderer = texture_cache(&ctx.clone());
    let renderer_frame = renderer.lock().unwrap();
    let image = renderer_frame.image(id).expect("frame upload must reach the test renderer");
    assert_eq!(image.size, [2, 2]);
    drop(renderer_frame);
    assert!(texture_cache(&egui::Context::default()).lock().unwrap().image(id).is_none());
    drop(texture);
    let next = ctx.run_unrendered(Default::default(), |_| {});
    assert!(next.textures_delta.is_empty());
    assert!(ctx.tex_manager().read().meta(id).is_none());
    assert!(renderer.lock().unwrap().image(id).is_none());
}
