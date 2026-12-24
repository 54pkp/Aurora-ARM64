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
    let toolbar_top = current.bottom() + 12.0 * s;
    let (edit, inspect, settings, top_h) = if width >= 280.0 * s {
        let w = (width - 60.0 * s) / 2.0;
        let row = |x: f32, w: f32| Rect::from_min_size(pos2(x, toolbar_top), vec2(w, 40.0 * s));
        (
            row(left, w),
            row(left + w + 10.0 * s, w),
            row(left + width - 40.0 * s, 40.0 * s),
            198.0 * s,
        )
    } else {
        let row = |offset: f32, w: f32| {
            Rect::from_min_size(pos2(left, toolbar_top + offset * s), vec2(w, 40.0 * s))
        };
        (
            row(0.0, width),
            row(48.0, width),
            row(96.0, width.min(40.0 * s)),
            294.0 * s,
        )
    };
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
