//! Passive Controller Layout visuals shared by the live page and diagnostics.
//! Device evidence, commands, pointer actions and focus remain in the host.
use super::{SpMetrics, SpPalette, glyphs, icons, paint, primitives, w};
use egui::{Align2, Color32, CornerRadius, Painter, Rect, pos2, vec2};

#[allow(dead_code)]
#[path = "controller_configurator_paint.rs"]
pub(crate) mod configurator;

const TOP_BACKGROUND: Color32 = Color32::from_rgb(0x0a, 0x0e, 0x13);

/// Official SteamOS 1080p Controller captures run at 1353×761 CSS px (DPR 1.42).
pub(crate) const STEAMOS_CONTROLLER_DPR: f32 = 1.42;

/// Under standard Steam Game Mode (`!high_contrast` and `ui_text_scale_pct == 100`),
/// clamp automatic handheld enlargement to a single `1.42×` viewport CSS scale so
/// `bigpicture_scale = 1.3` does not doubly magnify controller surfaces on 1080p
/// displays. Never shrinks desktop `1.0×` or compact scales, remains invariant
/// across horizontal slide transitions, and preserves full `scale` when
/// accessibility or `AuroraDefault` opts out (`standard == false`).
pub(crate) fn launcher_controller_scale(
    screen: Rect,
    view: Rect,
    scale: f32,
    pixels_per_point: f32,
    standard: bool,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    if !standard
        || !primitives::rect_is_finite(screen)
        || !primitives::rect_is_finite(view)
        || !pixels_per_point.is_finite()
        || pixels_per_point <= 0.0
    {
        return s;
    }
    let visible = screen.intersect(view);
    if !visible.is_positive() {
        return s;
    }
    let unit = (view.width().min(screen.width()) / 1920.0).min(screen.height() / 1080.0);
    if !unit.is_finite() || unit <= 0.0 {
        return s;
    }
    let css_cap = (unit * STEAMOS_CONTROLLER_DPR).max(pixels_per_point.recip());
    primitives::sanitize_scale(s.min(css_cap))
}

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
    let current = Rect::from_min_size(pos2(left, top + 72.0 * s), vec2(width, 56.0 * s));
    // sp_button expands the painted rectangle to the input floor on both axes.
    // Leave one point between hits if that expansion is larger than the normal gap.
    let hit_growth = |length: f32| (paint::MIN_HIT_TARGET_PX - length).max(0.0) * 0.5;
    let button_h = 40.0 * s;
    let gear_w = 40.0 * s;
    let toolbar_top = current.bottom()
        + (24.0 * s).max(hit_growth(current.height()) + hit_growth(button_h) + 1.0);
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
    let top_h = last_toolbar_top - top + button_h + 44.0 * s;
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
        pos2(left, top + 14.0 * s),
        Align2::LEFT_TOP,
        heading,
        w::font(15.0 * s),
        SpPalette::GREYNEUTRAL_12,
        section_w,
    );
    paint::line(
        p,
        pos2(left, top + 35.0 * s),
        Align2::LEFT_TOP,
        game_title,
        w::font_bold(22.0 * s),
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
    let pad = (24.0 * s).min(rect.width() * 0.1);
    let mut left = rect.left() + pad;
    let mut right = rect.right() - pad;
    if rect.width() >= 160.0 * s {
        p.text(
            pos2(left, rect.center().y),
            Align2::LEFT_CENTER,
            icons::CONTROLLER,
            w::font(28.0 * s),
            primary,
        );
        left += 44.0 * s;
        if let Some(caret_right) = caret_right {
            p.text(
                pos2(right, rect.center().y),
                Align2::RIGHT_CENTER,
                caret_right,
                w::font(16.0 * s),
                primary,
            );
            right -= 24.0 * s;
        }
    }
    let width = (right - left).max(1.0);
    paint::line(
        p,
        pos2(left, rect.center().y - 9.0 * s),
        Align2::LEFT_CENTER,
        caption,
        w::font(12.0 * s),
        secondary,
        width,
    );
    paint::line(
        p,
        pos2(left, rect.center().y + 9.0 * s),
        Align2::LEFT_CENTER,
        layout_name,
        w::font_semibold(16.0 * s),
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

    #[test]
    fn qa109_controller_scale_uses_single_142_css_scale_without_130_double_inflation() {
        for ppp in [1.0_f32, 1.25, 1.42, 2.0] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0) / ppp);
            let view = Rect::from_min_max(pos2(0.0, 70.7 / ppp), pos2(1920.0, 1009.3) / ppp);
            let inflated = 1.7665554 / ppp;
            for dx in [136.9_f32, 5.8, 0.0] {
                let moved = view.translate(vec2(dx / ppp, 0.0));
                let s = launcher_controller_scale(screen, moved, inflated, ppp, true);
                assert!((s * ppp - 1.42).abs() < 0.001, "ppp={ppp} dx={dx} s={s}");
                let layout = overview_layout(moved, moved.top(), s);
                assert!((layout.current.width() * ppp - 1136.0).abs() < 0.1);
                if ppp <= 1.42 {
                    assert!((layout.edit.width() * ppp - 525.4).abs() < 0.1);
                    assert!((layout.inspect.width() * ppp - 525.4).abs() < 0.1);
                    assert!((layout.settings.width() * ppp - 56.8).abs() < 0.1);
                }
            }
            // Accessibility / AuroraDefault opt-out retains the caller's full scale.
            assert!((launcher_controller_scale(screen, view, inflated, ppp, false) - inflated).abs() < 0.001);
        }
        // Desktop 1280x720, reduced 800x520, and 4K 3840x2160 are never shrunk.
        let desktop = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        assert_eq!(launcher_controller_scale(desktop, desktop, 1.0, 1.0, true), 1.0);
        let compact = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 520.0));
        assert_eq!(launcher_controller_scale(compact, compact, 0.55, 1.0, true), 0.55);
        let uhd = Rect::from_min_size(pos2(0.0, 0.0), vec2(3840.0, 2160.0));
        assert_eq!(launcher_controller_scale(uhd, uhd, 2.0, 1.0, true), 2.0);
    }

    #[test]
    fn tb1d3_overview_shell_matches_56_card_and_236_header_metrics() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = STEAMOS_CONTROLLER_DPR;
        let layout = overview_layout(view, 40.0 * s, s);
        assert!((layout.current.width() - 800.0 * s).abs() < 0.1);
        assert!((layout.current.height() - 56.0 * s).abs() < 0.1);
        assert!((layout.edit.width() - 370.0 * s).abs() < 0.1);
        assert!((layout.inspect.width() - 370.0 * s).abs() < 0.1);
        assert!((layout.settings.width() - 40.0 * s).abs() < 0.1);
        assert!((layout.top_h - 236.0 * s).abs() < 0.1);
    }
}
