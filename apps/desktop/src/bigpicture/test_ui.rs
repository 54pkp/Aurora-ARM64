/// For test contexts used exclusively for input, layout or shape assertions.
/// A renderer (including a software atlas) needs every frame's original
/// texture updates and must keep using Context::run_ui instead.
pub(crate) trait TestUi {
    fn run_unrendered(&self, input: egui::RawInput, draw: impl FnMut(&mut egui::Ui)) -> egui::FullOutput;
}

impl TestUi for egui::Context {
    fn run_unrendered(&self, input: egui::RawInput, draw: impl FnMut(&mut egui::Ui)) -> egui::FullOutput {
        let mut output = self.run_ui(input, draw);
        output.textures_delta.clear();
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
    drop(texture);
    let next = ctx.run_unrendered(Default::default(), |_| {});
    assert!(next.textures_delta.is_empty());
    assert!(ctx.tex_manager().read().meta(id).is_none());
}
