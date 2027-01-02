//! Gap7 measurements, in 1920 x 1080 reference units. No textures, capture data or account state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CardGrid {
    pub columns: usize,
    pub gap: f32,
    pub width: f32,
    pub art_h: f32,
    pub row_pitch: f32,
}

impl CardGrid {
    pub(crate) fn hidden(inside: f32, unit: f32) -> Self {
        let gap = 52.0 * unit;
        let width = (inside - 5.0 * gap).max(6.0 * unit) / 6.0;
        let art_h = width * 1.5;
        Self {
            columns: 6,
            gap,
            width,
            art_h,
            row_pitch: art_h + 98.0 * unit,
        }
    }
    pub(crate) fn at(self, index: usize) -> (f32, f32) {
        (
            (index % self.columns) as f32 * (self.width + self.gap),
            (index / self.columns) as f32 * self.row_pitch,
        )
    }
}
/// Measured right-hand action: inset 23, width 304 and height 76. Clamp before use.
pub(crate) fn action(width: f32, height: f32, unit: f32) -> (f32, f32, f32) {
    let inset = 23.0 * unit;
    let w = (304.0 * unit).min((width - 2.0 * inset).max(unit) * 0.45);
    (inset, w, (76.0 * unit).min(height - 8.0 * unit).max(unit))
}
pub(crate) fn modal_width(available: f32, unit: f32) -> f32 {
    (1070.0 * unit).min(available)
}
/// Keep native post identities and order: a filtered card must open the same article.
pub(crate) fn visible_news<T>(
    posts: impl IntoIterator<Item = T>,
    updates_only: bool,
    is_update: impl Fn(&T) -> bool,
) -> impl Iterator<Item = T> {
    posts
        .into_iter()
        .filter(move |entry| !updates_only || is_update(entry))
}
/// Vertical clipping of the scrolled first row, never baked into a cover.
pub(crate) fn top_shade(card_top: f32, card_bottom: f32, clip_top: f32, unit: f32) -> Option<f32> {
    (card_top < clip_top && clip_top < card_bottom)
        .then(|| (30.0 * unit).min(card_bottom - clip_top))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w195_gap7_settings_cta_uses_real_right_edge() {
        let (pad, w, h) = action(1357.0, 122.0, 1.0);
        assert_eq!((510.0 + 1357.0 - pad - w, pad, h), (1540.0, 23.0, 76.0));
        assert_eq!(
            action(1357.0 / 2.0, 61.0, 0.5),
            (pad / 2.0, w / 2.0, h / 2.0)
        );
    }
    #[test]
    fn w195_gap7_hidden_uses_live_count_six_columns_and_scroll_extent() {
        let grid = CardGrid::hidden(1788.0, 1.0);
        assert!(grid.at(5).0 + grid.width <= 1788.01);
        assert_eq!(grid.at(6), (0.0, grid.row_pitch));
        assert_eq!(grid.art_h, 1.5 * grid.width);
    }
    #[test]
    fn w195_gap7_filter_keeps_original_post_indexes_and_order() {
        let posts = [(7, 41, false), (7, 8, true), (9, 2, true), (7, 5, false)];
        let all: Vec<_> = visible_news(posts, false, |r| r.2).collect();
        assert_eq!(all, posts);
        let updates: Vec<_> = visible_news(posts, true, |r| r.2).collect();
        assert_eq!(updates, [posts[1], posts[2]]);
    }

    #[test]
    fn w195_gap7_modal_width_and_scrolled_collection_shade_are_bounded() {
        assert_eq!(modal_width(1800.0, 1.0), 1070.0);
        assert_eq!(modal_width(600.0, 1.0), 600.0);
        assert_eq!(top_shade(200.0, 400.0, 200.0, 1.0), None);
        assert_eq!(top_shade(100.0, 400.0, 200.0, 1.0), Some(30.0));
        assert_eq!(top_shade(100.0, 210.0, 200.0, 1.0), Some(10.0));
    }

    #[test]
    fn m48a_gap7_library_cta_reveals_and_needs_a_fresh_edge_after_section_switch() {
        use super::super::dropdowns::{W21BodyActivation as Act, W21BodyInput};
        use crate::bigpicture::focus::Hit;
        use egui::{Event, Id, Modifiers, PointerButton, RawInput, Rect, Sense, pos2, vec2};

        // The native Library settings action branch paints its measured CTA
        // inside a logical row. Compact viewports can fit the control but not
        // the whole row. Replaying through the real body gate matters here:
        // a geometry-only assertion would not exercise current-frame input.
        for (width, height, unit) in [(420.0, 64.0, 0.5), (758.0, 96.0, 0.75)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width + 80.0, 240.0));
            let row = Rect::from_min_size(pos2(20.0, 60.0), vec2(width, height));
            let (pad, cw, ch) = action(width, height, unit);
            let cta = Rect::from_center_size(
                pos2(row.right() - pad - cw / 2.0, row.center().y),
                vec2(cw, ch),
            );
            assert!(row.contains_rect(cta) && cta.is_positive());
            let live = Rect::from_min_max(
                pos2(row.left(), cta.top() - 2.0),
                pos2(row.right(), cta.bottom() + 2.0),
            );
            let clipped = live.translate(vec2(0.0, ch / 2.0));
            assert!(live.height() < row.height() && live.contains_rect(cta));
            assert!(clipped.intersects(cta) && !clipped.contains_rect(cta));
            let id = Id::unique(("bp-set-row", super::super::LIBRARY, "library-activate"));
            let other = Id::unique(("bp-set-row", super::super::DISPLAY, "disp-color-settings"));
            let press = |pressed| Event::PointerButton {
                pos: cta.center(),
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let mut time = 1.0;
            let mut frame = |owner, active, clip, confirm, events| {
                time += 1.0 / 60.0;
                let mut observed = None;
                let mut out = ctx.run_ui(RawInput {
                    screen_rect: Some(screen), focused: true, time: Some(time), events,
                    ..Default::default()
                }, |ui| {
                    let response = ui.interact(row, owner, Sense::click());
                    let hit = Hit { focused: true, activated: confirm, glow: 1.0,
                        response: Some(response) };
                    let input = W21BodyInput { native: true, active, scrolling: false, direction: None,
                        clip, reveal: std::cell::Cell::new(None) };
                    let action = input.activate(ui, owner, &hit, row, Some(cta));
                    observed = Some((action, input.reveal.get()));
                });
                textures.finish(&mut out);
                observed.expect("settings row observed")
            };
            assert_eq!(frame(id, true, clipped, true, vec![]), (Act::None, Some((id, cta))));
            assert_eq!(frame(id, false, live, true, vec![]), (Act::None, None),
                "the mixed section's same-frame confirmation cannot commit");
            assert_eq!(frame(id, true, live, true, vec![]), (Act::Confirm, None),
                "a fresh edge can reach the bottom CTA after reveal and re-entry");

            let move_in = Event::PointerMoved(cta.center());
            assert_eq!(frame(id, true, live, false, vec![move_in.clone()]), (Act::None, None));
            assert_eq!(frame(id, true, live, false, vec![press(true)]), (Act::None, None));
            assert_eq!(frame(other, false, live, false, vec![]), (Act::None, None));
            assert_eq!(frame(id, true, live, false, vec![press(false)]), (Act::None, None),
                "a release from the prior section visit cannot submit");
            assert_eq!(frame(id, true, live, false, vec![move_in]), (Act::None, None));
            assert_eq!(frame(id, true, live, false, vec![press(true)]), (Act::None, None));
            assert_eq!(frame(id, true, live, false, vec![press(false)]), (Act::Pointer, None),
                "a current press and release still activate the visible CTA");
        }
    }

    #[test]
    fn m50q_gap7_same_row_dropdown_cover_and_close_frame_retire_old_input() {
        use super::super::dropdowns::{W21BodyActivation as Act, W21BodyInput};
        use crate::bigpicture::focus::Hit;
        use egui::{Event, Id, Modifiers, PointerButton, RawInput, Rect, Sense, pos2, vec2};

        for (width, height, unit) in [(336., 96., 0.5), (560., 144., 0.75)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0., 0.), vec2(width + 80., 260.));
            let row = Rect::from_min_size(pos2(20., 40.), vec2(width, height));
            let (pad, w, h) = action(width, height, unit);
            let button = Rect::from_center_size(pos2(row.right()-pad-w/2., row.center().y), vec2(w,h));
            let live = Rect::from_min_max(pos2(row.left(), button.top()-2.), pos2(row.right(), button.bottom()+2.));
            assert!(live.contains_rect(button) && !live.contains_rect(row));
            let id = Id::unique(("bp-set-row", super::super::LIBRARY, "manage-hidden-games"));
            let at = button.center();
            let press = |pressed| Event::PointerButton {
                pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let mut time = 1.;
            let mut frame = |active, confirm, events| {
                time += 1. / 60.;
                let mut observed = None;
                let mut out = ctx.run_ui(RawInput {
                    screen_rect: Some(screen), focused: true, time: Some(time), events,
                    ..Default::default()
                }, |ui| {
                    let response = ui.interact(row, id, Sense::click());
                    let hit = Hit { focused: true, activated: confirm, glow: 1., response: Some(response) };
                    let body = W21BodyInput { native: true, active, scrolling: false, direction: None,
                        clip: live, reveal: std::cell::Cell::new(None) };
                    observed = Some((body.activate(ui, id, &hit, row, Some(button)), body.reveal.get()));
                });
                textures.finish(&mut out);
                observed.unwrap()
            };
            // The caller's active predicate is false while a listed sheet
            // owns the frame AND on its B-close frame. Neither frame may
            // submit a confirmation to the very same background row ID.
            assert_eq!(frame(false, true, vec![]), (Act::None, None));
            assert_eq!(frame(false, true, vec![]), (Act::None, None));
            assert_eq!(frame(true, false, vec![Event::PointerMoved(at)]), (Act::None, None));
            assert_eq!(frame(true, false, vec![press(true)]), (Act::None, None));
            assert_eq!(frame(false, true, vec![]), (Act::None, None));
            assert_eq!(frame(false, true, vec![press(false)]), (Act::None, None));
            assert_eq!(frame(true, false, vec![]), (Act::None, None));
            assert_eq!(frame(true, true, vec![]), (Act::Confirm, None));
            assert_eq!(frame(true, false, vec![Event::PointerMoved(at)]), (Act::None, None));
            assert_eq!(frame(true, false, vec![press(true)]), (Act::None, None));
            assert_eq!(frame(true, false, vec![press(false)]), (Act::Pointer, None));
        }
    }
}
