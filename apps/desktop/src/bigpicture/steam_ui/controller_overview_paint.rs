//! Passive Controller Layout visuals shared by the live page and diagnostics.
//! Device evidence, commands, pointer actions and focus remain in the host.
use super::{SpMetrics, SpPalette, glyphs, icons, paint, primitives, w};
use egui::{Align2, Color32, CornerRadius, Painter, Rect, pos2, vec2};

#[path = "controller_configurator_paint.rs"]
pub(crate) mod configurator;

const TOP_BACKGROUND: Color32 = Color32::from_rgb(0x0a, 0x0e, 0x13);
const COMMUNITY_STRIP: Color32 = Color32::from_rgb(61, 68, 80);

/// Official SteamOS 1080p Controller captures run at 1353×761 CSS px (DPR 1.42).
pub(crate) const STEAMOS_CONTROLLER_DPR: f32 = 1.42;

/// Apply the launcher cap only when the host explicitly observed Auto.
/// Keep this painter independent of launcher settings and frame construction.
pub(crate) fn launcher_controller_scale_for_mode(
    screen: Rect,
    view: Rect,
    frame_scale: f32,
    pixels_per_point: f32,
    standard: bool,
    observed_auto: bool,
) -> f32 {
    // The host's frame scale already incorporates a manual multiplier or the
    // fallback for an unknown preference. Do not reapply or infer either.
    launcher_controller_scale(
        screen,
        view,
        frame_scale,
        pixels_per_point,
        standard && observed_auto,
    )
}

/// Apply the existing single `1.42×` Steam Game Mode viewport cap when the
/// caller selects it. It does not shrink desktop or compact scales and is
/// invariant across horizontal slides. Compatibility fixtures and the
/// legacy calibration wrapper can still opt in without a frame preference.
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

/// Shared geometry for the four scoped overview axis controls. The same
/// rectangles own painting, hit testing, directional registration and extent.
pub(super) struct OverviewAxisRow {
    pub card: Rect,
    pub label: Rect,
    pub control: Rect,
}
pub(super) fn overview_axis_row(left: f32, width: f32, y: f32, s: f32, _gain: bool) -> OverviewAxisRow {
    let label_h=(32.0*s).max(26.0);
    let input_h=(44.0*s).max(paint::MIN_HIT_TARGET_PX);
    let inset=(12.0*s).min(width*0.25);
    let card=Rect::from_min_size(pos2(left,y),vec2(width,label_h+input_h+4.0*s));
    let label=Rect::from_min_size(pos2(left+inset,y),vec2((width-2.0*inset).max(0.0),label_h));
    let control=Rect::from_min_size(pos2(label.left(),label.bottom()),vec2(label.width(),input_h));
    OverviewAxisRow{card,label,control}
}
pub(super) fn overview_axes_height(s:f32)->f32{
    4.0*(overview_axis_row(0.0,300.0,0.0,s,true).card.height()+6.0*s)
}

pub(crate) fn overview_layout(view: Rect, top: f32, s: f32) -> OverviewLayout {
    let width = (view.width() * 0.66)
        .clamp(580.0 * s, 800.0 * s)
        .min((view.width() - 32.0 * s).max(1.0));
    let left = view.center().x - width * 0.5;
    let current = Rect::from_min_size(pos2(left, top + 50.0 * s), vec2(width, 56.0 * s));
    // sp_button expands the painted rectangle to the input floor on both axes.
    // Leave one point between hits if that expansion is larger than the normal gap.
    let hit_growth = |length: f32| (paint::MIN_HIT_TARGET_PX - length).max(0.0) * 0.5;
    let button_h = 40.0 * s;
    let gear_w = 40.0 * s;
    // The standard gap contains a passive 24 CSS px provenance strip,
    // with 2 px above it and 10 px below it; it is never a tap target.
    let toolbar_top = current.bottom()
        + (36.0 * s).max(hit_growth(current.height()) + hit_growth(button_h) + 1.0);
    let gap = 10.0 * s;
    let gear_gap = gap.max(hit_growth(gear_w) + 1.0);
    let inline_w = (width - gear_w - gap - gear_gap) * 0.5;
    let (inspect, edit, settings, last_toolbar_top) =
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
    // At the standard scale this is 236 CSS px; compact layouts keep the
    // same trailing geometry below the last button of their stacked toolbar.
    let top_h = last_toolbar_top - top + button_h + 54.0 * s;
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
    // Leave the verified top-right help slot to the interactive host.
    let heading_w = (section_w - 50.0 * s).max(1.0);
    paint::line(
        p,
        pos2(left, top + 14.0 * s),
        Align2::LEFT_TOP,
        heading,
        w::font(18.0 * s),
        SpPalette::HIGH_EMPHASIS,
        heading_w,
    );
    if !game_title.trim().is_empty() {
        paint::line(
            p,
            pos2(left, top + 35.0 * s),
            Align2::LEFT_TOP,
            game_title,
            w::font(12.0 * s),
            SpPalette::GREYNEUTRAL_12,
            heading_w,
        );
    }
}

fn overview_note_rects(layout: &OverviewLayout, s: f32) -> (Rect, Rect) {
    let community = Rect::from_min_size(
        pos2(layout.left, layout.current.bottom() + 2.0 * s),
        vec2(layout.width, 24.0 * s),
    );
    let toolbar_bottom = layout
        .inspect
        .bottom()
        .max(layout.edit.bottom())
        .max(layout.settings.bottom());
    let note = Rect::from_min_size(
        pos2(layout.left, toolbar_bottom + 10.0 * s),
        vec2(layout.width, 24.0 * s),
    );
    (community, note)
}

/// Passive only: the host supplies proven source/scope text or leaves it absent.
/// Blank or unknown state must not advertise a source or a capability.
pub(crate) fn paint_overview_notes(
    p: &Painter,
    layout: &OverviewLayout,
    s: f32,
    community_hint: Option<&str>,
    controller_note: Option<&str>,
) {
    let (community, note) = overview_note_rects(layout, s);
    if let Some(hint) = community_hint.filter(|text| !text.trim().is_empty()) {
        let p = p.with_clip_rect(p.clip_rect().intersect(community));
        p.rect_filled(community, CornerRadius::ZERO, COMMUNITY_STRIP);
        let pad = (11.0 * s).min(community.width() * 0.12);
        paint::line(
            &p,
            pos2(community.left() + pad, community.center().y),
            Align2::LEFT_CENTER,
            hint,
            w::font(12.0 * s),
            SpPalette::GREYNEUTRAL_12,
            (community.width() - 2.0 * pad).max(1.0),
        );
    }
    if let Some(text) = controller_note.filter(|text| !text.trim().is_empty()) {
        let p = p.with_clip_rect(p.clip_rect().intersect(note));
        paint::line(
            &p,
            note.left_center(),
            Align2::LEFT_CENTER,
            text,
            w::font(16.0 * s),
            SpPalette::HIGH_EMPHASIS,
            note.width(),
        );
    }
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
            w::font(32.0 * s),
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
        pos2(left, rect.center().y - 10.0 * s),
        Align2::LEFT_CENTER,
        caption,
        w::font(12.0 * s),
        secondary,
        width,
    );
    paint::line(
        p,
        pos2(left, rect.center().y + 8.0 * s),
        Align2::LEFT_CENTER,
        layout_name,
        w::font(16.0 * s),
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
    fn w32_shared_controller_scale_treats_auto_as_explicit_host_evidence() {
        // These are frame-scale inputs supplied by a host, not a second
        // implementation of picture_scale or a simulated preferences store.
        for ppp in [1.0_f32, 1.25, 1.42, 2.0] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0) / ppp);
            for native_frame in [1.173_f32, 1.242, 1.380, 1.518, 1.656, 1.725, 1.794, 1.932, 2.070] {
                let frame = native_frame / ppp;
                // Manual and unknown both arrive as no Auto evidence.
                assert_eq!(launcher_controller_scale_for_mode(screen, screen, frame, ppp, true, false), frame);
                // A non-standard surface retains its frame scale even with Auto.
                assert_eq!(launcher_controller_scale_for_mode(screen, screen, frame, ppp, false, true), frame);
                let auto = launcher_controller_scale_for_mode(screen, screen, frame, ppp, true, true);
                assert!((auto * ppp - native_frame.min(STEAMOS_CONTROLLER_DPR)).abs() < 0.001);
            }
            let frame = 2.07 / ppp;
            assert_eq!(launcher_controller_scale_for_mode(screen, Rect::NOTHING, frame, ppp, true, true), frame);
            assert_eq!(launcher_controller_scale_for_mode(screen, screen, frame, 0.0, true, true), frame);
            assert_eq!(launcher_controller_scale_for_mode(screen, screen, frame, f32::NAN, true, true), frame);
        }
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
        let close = |actual: f32, expected: f32| {
            assert!((actual - expected * s).abs() < 0.1, "{actual} != {expected} CSS px");
        };
        let (community, note) = overview_note_rects(&layout, s);
        close(layout.current.top(), 90.0);
        close(community.top(), 148.0);
        close(community.height(), 24.0);
        close(layout.inspect.top(), 182.0);
        close(note.top(), 232.0);
        // Gold has a centred 800 CSS px band, with View on the left.
        assert!((layout.current.center().x - view.center().x).abs() < 0.1);
        close(layout.inspect.center().x - layout.current.left(), 185.0);
        close(layout.edit.center().x - layout.current.left(), 565.0);
        close(layout.settings.center().x - layout.current.left(), 780.0);
        for button in [layout.inspect, layout.edit, layout.settings] {
            close(button.center().y, 202.0);
        }
        close(layout.edit.left() - layout.inspect.right(), 10.0);
        close(layout.settings.left() - layout.edit.right(), 10.0);
        assert_eq!(layout.inspect.left(), layout.current.left());
        assert!(layout.inspect.right() < layout.edit.left());
        assert!(layout.edit.right() < layout.settings.left());
        assert_eq!(layout.settings.right(), layout.current.right());
    }

    #[test]
    fn w06_controller_overview_compact_order_keeps_view_before_edit_and_gear() {
        for (width, s, pitch) in [(150.0, 0.55, 45.0), (240.0, 1.0, 48.0), (300.0, 1.0, 48.0)] {
            let view = Rect::from_min_size(pos2(13.0, 17.0), vec2(width, 520.0));
            let layout = overview_layout(view, view.top(), s);
            let (community, note) = overview_note_rects(&layout, s);
            assert!(community.bottom() < layout.inspect.top());
            assert!(layout.inspect.bottom() < layout.edit.top());
            assert!(layout.edit.bottom() < layout.settings.top());
            assert!(layout.settings.bottom() < note.top());
            assert!(note.bottom() < view.top() + layout.top_h);
            assert!((layout.inspect.center().x - view.center().x).abs() < 0.01);
            assert!((layout.edit.center().x - view.center().x).abs() < 0.01);
            assert!((layout.edit.center().y - layout.inspect.center().y - pitch).abs() < 0.01);
            assert!((layout.settings.center().y - layout.edit.center().y - pitch).abs() < 0.01);
            for rect in [layout.current, layout.inspect, layout.edit, layout.settings] {
                assert_eq!(rect.left(), layout.current.left());
                assert!(view.contains_rect(rect), "width={width}, scale={s}: {rect:?}");
            }
        }
    }

    #[test]
    fn w06_controller_overview_only_paints_proven_notes() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = STEAMOS_CONTROLLER_DPR;
        let layout = overview_layout(view, 40.0 * s, s);
        let ctx = egui::Context::default();
        let raw = || egui::RawInput { screen_rect: Some(view), ..Default::default() };
        let output = ctx.run_ui(raw(), |ui| {
            paint_overview_notes(ui.painter(), &layout, s, Some(" "), None);
        });
        let count_strip = |mut output: egui::FullOutput| {
            let count = output.shapes.iter().filter(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == COMMUNITY_STRIP)
            }).count();
            // This shape-only fixture has no renderer to apply the texture updates.
            output.textures_delta.clear();
            count
        };
        assert_eq!(count_strip(output), 0);
        let output = ctx.run_ui(raw(), |ui| {
            paint_overview_notes(ui.painter(), &layout, s, Some("Community fixture"), None);
        });
        assert_eq!(count_strip(output), 1);
    }
}
