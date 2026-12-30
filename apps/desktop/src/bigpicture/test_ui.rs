use crate::test_textures::{context_resident_image, finish_frame};

/// For test contexts used exclusively for input, layout or shape assertions.
/// A renderer (including a software atlas) needs every frame's original
/// texture updates and must keep using Context::run_ui instead.
pub(crate) trait TestUi {
    fn run_unrendered(&self, input: egui::RawInput, draw: impl FnMut(&mut egui::Ui)) -> egui::FullOutput;
}

impl TestUi for egui::Context {
    fn run_unrendered(&self, input: egui::RawInput, draw: impl FnMut(&mut egui::Ui)) -> egui::FullOutput {
        let mut output = self.run_ui(input, draw);
        finish_frame(self, &mut output);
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
    let image = context_resident_image(&ctx.clone(), id).expect("frame upload must reach the test renderer");
    assert_eq!(image.size, [2, 2]);
    assert!(context_resident_image(&egui::Context::default(), id).is_none());
    drop(texture);
    let next = ctx.run_unrendered(Default::default(), |_| {});
    assert!(next.textures_delta.is_empty());
    assert!(ctx.tex_manager().read().meta(id).is_none());
    assert!(context_resident_image(&ctx.clone(), id).is_none());
}

#[test]
fn m28ma_unrendered_and_finish_frame_share_one_context_partial_and_free() {
    use egui::{Color32, ColorImage, TextureOptions};

    let ctx = egui::Context::default();
    let clone = ctx.clone();
    let mut expected = ColorImage::filled([2, 2], Color32::WHITE);
    let mut texture = ctx.load_texture("m28ma-shared", expected.clone(), TextureOptions::NEAREST);
    let id = texture.id();

    // The trait entry uploads into the canonical cache. A direct real frame
    // on a Context clone must be able to patch that very same image.
    let first = ctx.run_unrendered(Default::default(), |_| {});
    assert!(first.textures_delta.is_empty());
    assert_eq!(context_resident_image(&clone, id), Some(expected.clone()));
    texture.set_partial(
        [1, 0],
        ColorImage::filled([1, 2], Color32::GREEN),
        TextureOptions::NEAREST,
    );
    let mut direct = clone.run_ui(Default::default(), |_| {});
    let was_partial = direct.textures_delta.set.get(&id).is_some_and(|deltas| {
        deltas.iter().any(|delta| delta.pos == Some([1, 0]))
    });
    finish_frame(&clone, &mut direct);
    assert!(was_partial, "the next frame must emit a real partial update");
    assert!(direct.textures_delta.is_empty());
    expected.pixels[1] = Color32::GREEN;
    expected.pixels[3] = Color32::GREEN;
    assert_eq!(context_resident_image(&ctx, id), Some(expected.clone()));

    // The trait entry continues that state rather than reading/writing a
    // second renderer. Check both untouched and replaced pixels.
    texture.set_partial(
        [0, 1],
        ColorImage::filled([1, 1], Color32::BLUE),
        TextureOptions::NEAREST,
    );
    let patched = ctx.run_unrendered(Default::default(), |_| {});
    assert!(patched.textures_delta.is_empty());
    expected.pixels[2] = Color32::BLUE;
    assert_eq!(context_resident_image(&clone, id), Some(expected));
    assert!(context_resident_image(&egui::Context::default(), id).is_none());

    drop(texture);
    let mut release = clone.run_ui(Default::default(), |_| {});
    let was_free = release.textures_delta.free.contains(&id);
    finish_frame(&clone, &mut release);
    assert!(was_free, "dropping the real handle must emit the free");
    assert!(release.textures_delta.is_empty());
    assert!(context_resident_image(&ctx, id).is_none());
    let next = ctx.run_unrendered(Default::default(), |_| {});
    assert!(next.textures_delta.is_empty());
    assert!(context_resident_image(&clone, id).is_none());
}
