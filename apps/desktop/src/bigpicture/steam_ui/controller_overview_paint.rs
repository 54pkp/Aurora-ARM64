//! Passive Controller Layout visuals shared by the live page and diagnostics.
//! Device evidence, commands, pointer actions and focus remain in the host.
use super::{SpMetrics, SpPalette, icons, paint, primitives, w};
use egui::{Align2, Color32, CornerRadius, Painter, Rect, pos2, vec2};

const TOP_BACKGROUND: Color32 = Color32::from_rgb(0x0a, 0x0e, 0x13);

#[derive(Clone, Copy)]
pub(crate) struct OverviewLayout {
    pub(crate) left: f32,
    pub(crate) width: f32,
    pub(crate) current: Rect,
    pub(crate) edit: Rect,
    pub(crate) inspect: Rect,
    pub(crate) settings: Rect,
    pub(crate) top_h: f32,
}

pub(crate) fn overview_layout(view: Rect, top: f32, s: f32) -> OverviewLayout {
    let width = (view.width() * 0.66)
        .clamp(580.0 * s, 800.0 * s)
        .min((view.width() - 32.0 * s).max(1.0));
    let left = view.center().x - width * 0.5;
    let current = Rect::from_min_size(pos2(left, top + 72.0 * s), vec2(width, 58.0 * s));
    // sp_button expands the painted rectangle to the input floor on both axes.
    // Leave one point between hits if that expansion is larger than the normal gap.
    let hit_growth = |length: f32| (paint::MIN_HIT_TARGET_PX - length).max(0.0) * 0.5;
    let button_h = 40.0 * s;
    let gear_w = 40.0 * s;
    let toolbar_top = current.bottom()
        + (12.0 * s).max(hit_growth(current.height()) + hit_growth(button_h) + 1.0);
    let gap = 10.0 * s;
    let gear_gap = gap.max(hit_growth(gear_w) + 1.0);
    let inline_w = (width - gear_w - gap - gear_gap) * 0.5;
    let (edit, inspect, settings, last_toolbar_top) =
        if width >= 280.0 * s && inline_w >= paint::MIN_HIT_TARGET_PX {
            let row = |x: f32, w: f32| Rect::from_min_size(pos2(x, toolbar_top), vec2(w, button_h));
            (
                row(left, inline_w),
                row(left + inline_w + gap, inline_w),
                row(left + width - gear_w, gear_w),
                toolbar_top,
            )
        } else {
            let pitch = (48.0 * s).max(button_h.max(paint::MIN_HIT_TARGET_PX) + 1.0);
            let row = |y: f32, w: f32| Rect::from_min_size(pos2(left, y), vec2(w, button_h));
            let tail = toolbar_top + 2.0 * pitch;
            (
                row(toolbar_top, width),
                row(toolbar_top + pitch, width),
                row(tail, width.min(gear_w)),
                tail,
            )
        };
    let top_h = last_toolbar_top - top + button_h + 16.0 * s;
    OverviewLayout {
        left,
        width,
        current,
        edit,
        inspect,
        settings,
        top_h,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_overview_shell(
    p: &Painter,
    view: Rect,
    top: f32,
    layout: &OverviewLayout,
    bottom_layout_h: f32,
    s: f32,
    heading: &str,
    game_title: &str,
) {
    let OverviewLayout {
        left,
        width: section_w,
        ..
    } = *layout;
    p.rect_filled(
        Rect::from_min_max(
            pos2(view.left(), top),
            pos2(view.right(), top + layout.top_h),
        ),
        CornerRadius::ZERO,
        TOP_BACKGROUND,
    );
    p.rect_filled(
        Rect::from_min_max(
            pos2(view.left(), top + layout.top_h),
            pos2(
                view.right(),
                (top + layout.top_h + bottom_layout_h).max(view.bottom()),
            ),
        ),
        CornerRadius::ZERO,
        SpPalette::GREYNEUTRAL_2,
    );
    paint::line(
        p,
        pos2(left, top + 13.0 * s),
        Align2::LEFT_TOP,
        heading,
        w::font(14.0 * s),
        SpPalette::GREYNEUTRAL_12,
        section_w,
    );
    paint::line(
        p,
        pos2(left, top + 32.0 * s),
        Align2::LEFT_TOP,
        game_title,
        w::font_bold(26.0 * s),
        SpPalette::HIGH_EMPHASIS,
        section_w,
    );
}

pub(crate) fn paint_passive_layout_plate(p: &Painter, rect: Rect, s: f32) {
    p.rect_filled(
        rect,
        primitives::corner_radius(SpMetrics::RADIUS_SM * s),
        SpPalette::GREYNEUTRAL_5,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_current_layout_labels(
    p: &Painter,
    rect: Rect,
    s: f32,
    caption: &str,
    layout_name: &str,
    caret_right: Option<&str>,
    primary: Color32,
    secondary: Color32,
) {
    let pad = (14.0 * s).min(rect.width() * 0.1);
    let mut left = rect.left() + pad;
    let mut right = rect.right() - pad;
    if rect.width() >= 160.0 * s {
        p.text(
            pos2(left, rect.center().y),
            Align2::LEFT_CENTER,
            icons::CONTROLLER,
            w::font(26.0 * s),
            primary,
        );
        left += 38.0 * s;
        if let Some(caret_right) = caret_right {
            p.text(
                pos2(right, rect.center().y),
                Align2::RIGHT_CENTER,
                caret_right,
                w::font(18.0 * s),
                primary,
            );
            right -= 26.0 * s;
        }
    }
    let width = (right - left).max(1.0);
    paint::line(
        p,
        pos2(left, rect.center().y - 11.0 * s),
        Align2::LEFT_CENTER,
        caption,
        w::font(13.0 * s),
        secondary,
        width,
    );
    paint::line(
        p,
        pos2(left, rect.center().y + 10.0 * s),
        Align2::LEFT_CENTER,
        layout_name,
        w::font_semibold(19.0 * s),
        primary,
        width,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_toolbar_hit_targets_do_not_overlap_at_reduced_scale() {
        let min = paint::MIN_HIT_TARGET_PX;
        // These are the actual focus/tap extents used by sp_button.
        let hit = |rect: Rect| Rect::from_center_size(
            rect.center(),
            vec2(rect.width().max(min), rect.height().max(min)),
        );
        for (width, s) in [(800.0, 0.55), (150.0, 0.55), (240.0, 1.0), (1280.0, 1.0)] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 520.0));
            let layout = overview_layout(view, -34.0, s);
            let buttons = [layout.current, layout.edit, layout.inspect, layout.settings];
            for (i, a) in buttons.iter().enumerate() {
                for (j, b) in buttons.iter().enumerate().skip(i + 1) {
                    let overlap = hit(*a).intersect(hit(*b));
                    assert!(!overlap.is_positive(),
                        "viewport {width}, scale {s}, target {i} overlaps {j}: {overlap:?}");
                }
            }
        }
    }
}
