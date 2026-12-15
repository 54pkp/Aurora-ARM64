//! Include only the pure production contact mapper in this test target.
//! That also runs the in-tree tests beside host/touch.rs without starting
//! the WebKit bridge or compiling the Loader's network integration tests.
#![cfg(test)]

include!(concat!(env!("OUT_DIR"), "/touch_module.rs"));

use egui::{Context, Event, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

#[test]
fn a_scaled_panel_maps_a_tap_to_the_last_visible_webkit_pixel() {
    let ui_rect = Rect::from_min_size(pos2(20., 30.), vec2(720., 384.));
    let button = |pressed| Event::PointerButton {
        pos: ui_rect.max,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let ctx = Context::default();
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 480.))),
        events: vec![button(true), button(false), Event::PointerGone],
        ..RawInput::default()
    };
    let mut contact = None;
    let mut batch = touch::Batch::default();
    ctx.run_ui(input, |ui| {
        batch = ui
            .input(|input| touch::collect(&mut contact, input, ui_rect, ui_rect, [480, 256], 1.5));
    })
    .textures_delta
    .clear();
    assert_eq!(batch.events, [("down", [479, 255]), ("up", [479, 255])]);
    assert_eq!(batch.tap, Some(true));
    assert!(batch.wheel.is_none() && contact.is_none());
}
