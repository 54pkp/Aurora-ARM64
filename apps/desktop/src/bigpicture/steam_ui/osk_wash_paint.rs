//! D03 keyboard dock material. Host supplies actual animated panel and backend;
//! this painter never owns keys, hit targets, geometry of the editor or input.

use egui::{Color32, Painter, Rect, pos2};

const WASH_DIM: f32 = 0.70;
const WASH_SIGMA_CSS: f32 = 8.0;

/// Full-width wash follows the visible keyboard band, not the whole screen,
/// fade transition, independent editor or keyboard in another viewport.
pub(crate) fn paint_osk_wash(
    painter: &Painter,
    screen: Rect,
    panel: Rect,
    ui_scale: f32,
    use_backdrop: bool,
    paint_backdrop: impl FnOnce(&Painter, Rect, f32, f32),
) {
    if !screen.is_finite() || !panel.is_finite() {
        return;
    }
    let panel = panel.intersect(screen);
    let clip = painter.clip_rect().intersect(screen);
    if !panel.is_positive() || !clip.is_positive() {
        return;
    }
    let band = Rect::from_min_max(
        pos2(screen.left(), panel.top()), pos2(screen.right(), panel.bottom()),
    );
    if !band.intersect(clip).is_positive() {
        return;
    }
    let p = painter.with_clip_rect(clip);
    if use_backdrop && ui_scale.is_finite() && ui_scale > 0.0 {
        // Backend reads already painted lower pixels before tinting. The
        // host opts in only when the subsequently painted shell is opaque.
        // CSS px become points here; backend alone converts to physical px.
        paint_backdrop(&p, band, WASH_DIM, WASH_SIGMA_CSS * ui_scale);
        return;
    }
    // On a backend without readable lower pixels, or a user-translucent
    // shell, tint only exposed gutters; do not darken the shell twice.
    for (left, right) in [(screen.left(), panel.left()), (panel.right(), screen.right())] {
        let gutter = Rect::from_min_max(pos2(left, panel.top()), pos2(right, panel.bottom()));
        if gutter.intersect(clip).is_positive() {
            p.rect_filled(gutter, 0.0, Color32::from_black_alpha(179));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, RawInput, Shape, vec2};

    #[test]
    fn d03_wash_requests_only_visible_band_with_scaled_css_sigma() {
        let ctx = Context::default();
        let screen = Rect::from_min_size(pos2(12., 20.), vec2(1354., 762.));
        for top in [true, false] {
            let y = if top { screen.top() - 25. } else { screen.bottom() - 214. };
            let panel = Rect::from_min_size(pos2(47., y), vec2(1284., 239.));
            let clip = screen.shrink(8.);
            let mut called = 0;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_osk_wash(&p, screen, panel, 1.25, true, |p, band, dim, sigma| {
                    called += 1;
                    let panel = panel.intersect(screen);
                    assert_eq!(band.min, pos2(screen.left(), panel.top()));
                    assert_eq!(band.max, pos2(screen.right(), panel.bottom()));
                    assert_eq!(p.clip_rect(), clip);
                    assert_eq!((dim, sigma), (0.70, 10.));
                });
            });
            out.textures_delta.clear();
            assert!(called > 0);
            assert!(!out.shapes.iter().any(|item| matches!(&item.shape, Shape::Rect(r) if r.fill == Color32::from_black_alpha(179))));
        }
    }

    #[test]
    fn d03_fallback_never_double_tints_panel_or_requests_backdrop() {
        let ctx = Context::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(1354., 762.));
        for y in [0., 523.] {
            let panel = Rect::from_min_size(pos2(37., y), vec2(1280., 239.));
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter();
                paint_osk_wash(p, screen, panel, 1., false, |_, _, _, _| panic!("fallback sampled"));
                paint_osk_wash(p, screen, screen, 1., false, |_, _, _, _| panic!("fallback sampled"));
            });
            out.textures_delta.clear();
            let gutters: Vec<_> = out.shapes.iter().filter_map(|item| match &item.shape {
                Shape::Rect(r) if r.fill == Color32::from_black_alpha(179) => Some(r.rect),
                _ => None,
            }).collect();
            assert_eq!(gutters.len(), 2);
            assert_eq!(gutters[0].right(), panel.left());
            assert_eq!(gutters[1].left(), panel.right());
            assert!(gutters.iter().all(|r| r.top() == panel.top() && r.bottom() == panel.bottom()));
        }
    }

    #[test]
    fn d03_offscreen_invalid_or_empty_clip_never_requests_backdrop() {
        let ctx = Context::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(100., 100.));
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            let hidden = screen.translate(vec2(0., 100.));
            for panel in [Rect::NOTHING, hidden] {
                paint_osk_wash(p, screen, panel, 1., true, |_, _, _, _| panic!("invalid sample"));
            }
        });
        out.textures_delta.clear();
    }
}
