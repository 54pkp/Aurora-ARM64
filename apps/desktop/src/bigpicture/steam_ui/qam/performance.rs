//! First M4 Performance slice: show the existing read-only thermal snapshot.

use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, Ui, pos2};
use i18n::t;
use ui::widgets as w;

use super::super::super::{
    paint,
    steam_skin::{SpPalette, SpTypography},
};
use super::super::primitives;

#[derive(Debug)]
pub(crate) struct PerformanceModel {
    /// Existing perf_status formatter output; do not query a sensor here.
    pub thermal_status: String,
}

/// Render one info row. The caller retains the existing QAM focus/scroll
/// registration and telemetry lifecycle. No action, sampler or setting is owned here.
pub(crate) fn draw(ui: &Ui, rect: Rect, clip: Rect, scale: f32, model: &PerformanceModel) {
    let visible = rect.intersect(clip).intersect(ui.clip_rect());
    if !visible.is_positive() {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(visible);
    let pad = (14.0 * s).min(rect.width() * 0.08);
    let x = rect.left() + pad;
    let width = (rect.width() - 2.0 * pad).max(1.0);
    paint::line(
        &p,
        pos2(x, rect.top() + 6.0 * s),
        Align2::LEFT_TOP,
        t!("Thermals"),
        w::font_medium(SpTypography::FIELD_LABEL * s),
        SpPalette::FIELD_LABEL,
        width,
    );

    let size = SpTypography::ACTIVITY_META * s;
    let value = &model.thermal_status;
    let fg = SpPalette::HIGH_EMPHASIS;
    let combined = p.layout_no_wrap(value.clone(), w::font(size), fg);
    let value_top = rect.top() + 27.0 * s;
    if combined.size().x <= width {
        p.galley(pos2(x, value_top), combined, fg);
    } else if let Some((cpu, gpu)) = value.split_once(" · ") {
        // Keep both measurements together as label/value/unit groups when the
        // pane narrows; never trade the second measurement for an ellipsis.
        let first_h = paint_value(&p, pos2(x, value_top), cpu, size, width, fg);
        paint_value(&p, pos2(x, value_top + first_h), gpu, size, width, fg);
    } else {
        paint_value(&p, pos2(x, value_top), value, size, width, fg);
    }

    p.line_segment(
        [pos2(rect.left(), rect.bottom()), rect.right_bottom()],
        Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR),
    );
}

fn paint_value(p: &Painter, pos: Pos2, value: &str, size: f32, width: f32, color: Color32) -> f32 {
    let mut line = p.layout_no_wrap(value.to_owned(), w::font(size), color);
    let measured = line.size().x;
    if measured > width {
        let fit = (width / measured).clamp(0.72, 1.0);
        line = p.layout_no_wrap(value.to_owned(), w::font(size * fit), color);
    }
    let height = line.size().y;
    p.galley(pos, line, color);
    height
}

#[cfg(test)]
mod tests {
    use egui::{Id, Pos2, Shape, vec2};

    use super::*;

    fn has_full_visible_text(shape: &Shape, clip: Rect, expected: &str) -> bool {
        match shape {
            Shape::Text(text) => {
                text.galley.job.text == expected
                    && !text.galley.elided
                    && clip.contains_rect(Rect::from_min_size(text.pos, text.galley.size()))
            }
            Shape::Vec(children) => children
                .iter()
                .any(|child| has_full_visible_text(child, clip, expected)),
            _ => false,
        }
    }

    #[test]
    fn m4_performance_uses_injected_thermal_status_without_registering_an_action() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(320.0, 100.0), vec2(252.0, 66.0));
        let row_id = Id::unique(("bp-qa", "perf-thermals"));
        for thermal_status in ["CPU 48.3 °C · GPU 52.4 °C", t!("Unavailable")] {
            let ctx = egui::Context::default();
            let model = PerformanceModel {
                thermal_status: thermal_status.to_owned(),
            };
            let frame = |clip| {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| draw(ui, rect, clip, 1.0, &model),
                )
            };

            let mut visible = frame(screen);
            assert!(visible.shapes.iter().any(|item| has_full_visible_text(
                &item.shape,
                item.clip_rect,
                thermal_status
            )));
            assert!(
                ctx.read_response(row_id).is_none(),
                "the renderer must not add a second, actionable row"
            );
            visible.textures_delta.clear();

            let mut clipped = frame(Rect::NOTHING);
            assert!(!clipped.shapes.iter().any(|item| has_full_visible_text(
                &item.shape,
                item.clip_rect,
                thermal_status
            )));
            clipped.textures_delta.clear();
        }
    }

    #[test]
    fn m4_performance_narrow_thermals_keep_both_complete_value_groups() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(320.0, 100.0), vec2(116.0, 66.0));
        let ctx = egui::Context::default();
        let model = PerformanceModel {
            thermal_status: "CPU 48.3 °C · GPU 52.4 °C".to_owned(),
        };
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| draw(ui, rect, screen, 1.0, &model),
        );
        for value in ["CPU 48.3 °C", "GPU 52.4 °C"] {
            assert!(
                output.shapes.iter().any(|item| has_full_visible_text(
                    &item.shape,
                    item.clip_rect,
                    value
                )),
                "missing or clipped temperature group: {value}"
            );
        }
        output.textures_delta.clear();
    }
}
