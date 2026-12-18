//! First M4 Performance slice: show the existing read-only thermal snapshot.

use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::super::{
    paint,
    steam_skin::{SpPalette, SpTypography},
    steam_skin_panels::SteamSkinPalette,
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

/// Read-only row kinds, using existing resolved host values and stable host IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadoutKind {
    GlobalProfile,
    PerGameProfile,
    Battery,
    Compositor,
    DirectScanout,
}

pub(crate) struct PerformanceReadout<'a> {
    pub kind: ReadoutKind,
    pub value: &'a str,
    pub alert: bool,
}

/// Paint one already-present row. The caller still owns Focus registration,
/// the sampled/unknown state, battery ETA notes and every refresh/action.
pub(crate) fn draw_readout(
    ui: &Ui,
    rect: Rect,
    clip: Rect,
    scale: f32,
    focused: bool,
    model: &PerformanceReadout<'_>,
) {
    use ReadoutKind as K;
    let visible = rect.intersect(clip).intersect(ui.clip_rect());
    if !visible.is_positive() {
        return;
    }
    let (icon, label) = match model.kind {
        K::GlobalProfile => (icons::GLOBE, t!("Active profile")),
        K::PerGameProfile => (icons::SLIDERS, t!("Active profile")),
        K::Battery => (icons::LIGHTNING, t!("Battery")),
        K::Compositor => (icons::STACK, t!("Compositor")),
        K::DirectScanout => (icons::EYE, t!("Direct scanout")),
    };
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(visible);
    let palette = SteamSkinPalette::steam_deck_dark();
    let (bg, title_fg, value_fg, icon_fg) = if focused {
        (
            palette.focus_fill,
            palette.focus_subtext,
            palette.focus_text,
            palette.focus_text,
        )
    } else {
        let value_fg = if model.alert {
            SpPalette::DESTRUCTIVE_RED
        } else {
            SpPalette::HIGH_EMPHASIS
        };
        let icon_fg = if model.alert {
            SpPalette::DESTRUCTIVE_RED
        } else if model.kind == K::PerGameProfile {
            SpPalette::FRIEND_IN_GAME
        } else {
            SpPalette::BLUE_8
        };
        (
            palette.value_pill_bg,
            SpPalette::FIELD_LABEL,
            value_fg,
            icon_fg,
        )
    };
    p.rect_filled(rect, primitives::corner_radius(4.0 * s), bg);
    p.text(
        rect.left_center() + egui::vec2(22.0 * s, 0.0),
        Align2::CENTER_CENTER,
        icon,
        w::font(20.0 * s),
        icon_fg,
    );
    let left = rect.left() + (42.0 * s).min(rect.width() * 0.25);
    let width = (rect.right() - 10.0 * s - left).max(1.0);
    paint::line(
        &p,
        pos2(left, rect.top() + 7.0 * s),
        Align2::LEFT_TOP,
        label,
        w::font_semibold(SpTypography::ACTIVITY_META * s),
        title_fg,
        width,
    );
    paint::wrapped(
        &p,
        pos2(left, rect.top() + 28.0 * s),
        model.value,
        w::font_medium(SpTypography::ACTIVITY_META * s),
        value_fg,
        width,
        2,
    );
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

    #[test]
    fn m4_performance_readouts_keep_profile_values_and_capability_truth_without_actions() {
        use ReadoutKind as K;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let status_rect = Rect::from_min_size(Pos2::new(320.0, 100.0), vec2(252.0, 66.0));
        let scope_rect = Rect::from_min_size(status_rect.min, vec2(252.0, 64.0));
        for (row, rect, kind, value, alert) in [
            (
                "perf-profile-scope",
                scope_rect,
                K::GlobalProfile,
                "Global profile",
                false,
            ),
            (
                "perf-profile-scope",
                scope_rect,
                K::PerGameProfile,
                "Per-game · Fixture (\x2342)",
                false,
            ),
            (
                "perf-battery",
                status_rect,
                K::Battery,
                "4% · Discharging",
                true,
            ),
            (
                "perf-battery",
                status_rect,
                K::Battery,
                "Unavailable",
                false,
            ),
            ("perf-compositor", status_rect, K::Compositor, "Sway", false),
            (
                "perf-scanout",
                status_rect,
                K::DirectScanout,
                "Virtual output",
                false,
            ),
            (
                "perf-scanout",
                status_rect,
                K::DirectScanout,
                "No presentation feedback",
                false,
            ),
        ] {
            for focused in [false, true] {
                let ctx = egui::Context::default();
                let model = PerformanceReadout { kind, value, alert };
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| draw_readout(ui, rect, screen, 1.0, focused, &model),
                );
                assert!(
                    output.shapes.iter().any(|item| has_full_visible_text(
                        &item.shape,
                        item.clip_rect,
                        value
                    )),
                    "{row} dropped host value {value:?}"
                );
                assert!(ctx.read_response(Id::unique(("bp-qa", row))).is_none());
                output.textures_delta.clear();
            }
        }
    }
}
