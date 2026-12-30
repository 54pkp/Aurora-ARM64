//! Include only the pure production contact mapper and its real hit-map
//! dependency. Keep the same sibling module layout as the product so the
//! in-tree tests compile without starting the renderer or Loader.
#![cfg(test)]

#[path = "../../../apps/desktop/src/test_textures.rs"]
mod test_textures;

mod decky {
    mod renderer {
        pub(super) mod presentation {
            include!(concat!(env!("OUT_DIR"), "/touch_presentation.rs"));
        }
    }

    mod host {
        include!(concat!(env!("OUT_DIR"), "/touch_module.rs"));

        use crate::test_textures::FrameTextures;
        use egui::{Context, Event, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

        fn scaled_tap(ui_rect: Rect, pos: Pos2) -> (touch::Batch, bool) {
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 480.))),
                events: vec![button(true), button(false), Event::PointerGone],
                ..RawInput::default()
            };
            let surface = touch::Surface {
                rect: ui_rect,
                clip: ui_rect,
                cover: None,
                size: [480, 256],
                scale: 1.5,
            };
            let mut contact = None;
            let mut wheel = None;
            let mut batch = touch::Batch::default();
            let mut out = ctx.run_ui(input, |ui| {
                batch = ui.input(|input| touch::collect(&mut contact, &mut wheel, 1, input, surface));
            });
            textures.finish(&mut out);
            (batch, contact.is_none())
        }

        #[test]
        fn the_production_drawer_fit_feeds_the_production_hit_map() {
            use super::renderer::presentation::{DrawerEdges, TextureHitMap, fit_in_drawer};

            let clip = Rect::from_min_size(pos2(20., 30.), vec2(400., 320.));
            let flush = fit_in_drawer(clip, clip.top(), [400, 320], 1.0, DrawerEdges::Flush);
            assert_eq!(flush, clip);

            let focused = fit_in_drawer(clip, clip.top(), [400, 320], 1.0, DrawerEdges::FocusInset);
            assert!(focused.is_positive());
            assert!(focused.top() > clip.top() && focused.bottom() < clip.bottom());
            assert!(focused.left() > clip.left() && focused.right() < clip.right());

            let hits = TextureHitMap::new(focused, clip, [400, 320]).unwrap();
            assert_eq!(hits.page_pixel(focused.max - vec2(0.25, 0.25)), Some([399, 319]));
            assert_eq!(hits.page_pixel(pos2(focused.right(), focused.center().y)), None);
        }

        #[test]
        fn a_scaled_panel_maps_a_tap_to_the_last_visible_webkit_pixel() {
            let ui_rect = Rect::from_min_size(pos2(20., 30.), vec2(720., 384.));
            // The quad is half-open: the last visible pixel is still
            // reachable, but the exact right and bottom edges are not.
            let inside = ui_rect.max - vec2(0.25, 0.25);
            let (batch, released) = scaled_tap(ui_rect, inside);
            assert_eq!(batch.events, [("down", [479, 255]), ("up", [479, 255])]);
            assert_eq!(batch.tap, Some(true));
            assert!(batch.wheel.is_none() && released);
        }

        #[test]
        fn a_scaled_panel_rejects_the_exclusive_right_and_bottom_edges() {
            let ui_rect = Rect::from_min_size(pos2(20., 30.), vec2(720., 384.));
            let inside = ui_rect.max - vec2(0.25, 0.25);
            for pos in [
                ui_rect.max,
                pos2(ui_rect.max.x, inside.y),
                pos2(inside.x, ui_rect.max.y),
            ] {
                let (batch, released) = scaled_tap(ui_rect, pos);
                assert!(batch.events.is_empty());
                assert_eq!(batch.tap, Some(false));
                assert!(batch.wheel.is_none() && released);
            }
        }
    }
}
