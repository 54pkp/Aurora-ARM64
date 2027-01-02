//! Detail production hero/action panel paint. Live metadata, artwork resolution
//! and interactions remain in detail.rs; the headless runner uses resolved local textures.
use super::{SpMetrics, SpPalette, SpTypography, icons, paint, primitives, w};
use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};

// The tab painter returned a witness for its real, complete selected galley.
// An invisible/disabled/discarded owner cannot promote that paint.
pub(super) fn presented_detail_label(painted:bool,ui:&egui::Ui)->bool{
    painted && ui.is_visible() && ui.is_enabled() && ui.opacity()>=0.99
        && ui.ctx().viewport_id()==egui::ViewportId::ROOT && !ui.ctx().will_discard()
}

/// Read-only Game Info summary uses the official portrait/text/feature columns;
/// narrow views stack the portrait and description, preserving full text extent.
pub(super) struct GameInfoSummaryLayout {
    pub cover: Rect,
    pub text: Rect,
    pub galley: std::sync::Arc<egui::Galley>,
    pub badges: Option<Rect>,
    pub height: f32,
}

pub(super) fn game_info_summary_layout(p:&Painter, area:Rect, description:&str,
    scale:f32, badge_count:usize)->Option<GameInfoSummaryLayout>{
    if !area.is_finite() || area.width()<1.0 {return None;}
    let s=primitives::sanitize_scale(scale);
    let width=area.width();
    let gap=(14.0*s).min(width*0.04);
    let cover_width=(160.0*s).min(width*0.40).max(1.0);
    let cover=Rect::from_min_size(area.min,vec2(cover_width,cover_width*1.5));
    let inline=width>=320.0*s;
    let badge_width=if inline && width>=760.0*s && badge_count>0 {
        (200.0*s).min(width*0.24)
    } else {0.0};
    let text_left=if inline {cover.right()+gap}else{area.left()};
    let text_top=if inline {area.top()}else{cover.bottom()+gap};
    let text_right=area.right()-if badge_width>0.0{badge_width+gap}else{0.0};
    let text_width=(text_right-text_left).max(1.0);
    let ink=SpPalette::HIGH_EMPHASIS;
    let mut job=egui::text::LayoutJob::simple(description.to_owned(),w::font(SpTypography::FIELD_DESC*s),ink,text_width);
    job.wrap.break_anywhere=true;
    let galley=p.layout_job(job);
    let text=Rect::from_min_size(pos2(text_left,text_top),vec2(text_width,galley.size().y));
    let badges=(badge_width>0.0).then(||Rect::from_min_size(pos2(area.right()-badge_width,area.top()),
        vec2(badge_width,badge_count as f32*26.0*s)));
    let bottom=cover.bottom().max(text.bottom()).max(badges.map_or(area.top(),|b|b.bottom()));
    Some(GameInfoSummaryLayout{cover,text,galley,badges,height:bottom-area.top()+gap})
}

#[cfg(test)]
#[test]
fn m29v_game_info_summary_layout_real_wrapping() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0,1080.0));
    for scale in [1.0_f32,1.42,1.5] {
        for width in [250.0_f32,600.0,1300.0] {
            let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() }, |ui| {
                let area=Rect::from_min_size(pos2(10.0,20.0),vec2(width,1030.0));
                let description="ThisLongUnbrokenSyntheticDescriptionWordRepeated".repeat(5);
                let layout=game_info_summary_layout(ui.painter(),area,&description,scale,4).unwrap();
                assert!(layout.galley.rows.len()>1);
                assert!(!layout.cover.intersects(layout.text));
                assert!(layout.text.right()<=area.right()+0.01);
                assert!(layout.height>=layout.text.bottom()-area.top());
                assert!((layout.cover.height()/layout.cover.width()-1.5).abs()<0.01);
                if let Some(badges)=layout.badges {
                    assert!(!layout.text.intersects(badges));
                    assert!(layout.height>=badges.bottom()-area.top());
                }
                ui.painter().galley(layout.text.min, layout.galley, SpPalette::HIGH_EMPHASIS);
            });
            textures.finish(&mut out);
            assert!(!out.shapes.is_empty());
        }
    }
}
/// Wrap the detail soundtrack advice without creating a click/focus target.
/// The returned height also keeps the real track list below the text at zoom.
pub(super) fn paint_detail_soundtrack_notice(
    p: &Painter,
    area: Rect,
    clip: Rect,
    text: &str,
    scale: f32,
) -> f32 {
    if !primitives::rect_is_finite(area) || area.width() <= 0.0 {
        return 0.0;
    }
    let s = primitives::sanitize_scale(scale);
    let pad = (16.0 * s).min(area.width() * 0.24);
    let ink = SpPalette::GREYNEUTRAL_11;
    let galley = p.layout(
        text.to_owned(),
        w::font(SpTypography::ACTIVITY_META * s),
        ink,
        (area.width() - 2.0 * pad).max(1.0),
    );
    let h = (galley.size().y + 24.0 * s).max(76.0 * s);
    let rect = Rect::from_min_size(area.min, vec2(area.width(), h));
    let visible = rect.intersect(clip).intersect(p.clip_rect());
    if visible.is_positive() {
        let painter = p.with_clip_rect(visible);
        let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
        painter.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6.gamma_multiply(0.55));
        painter.rect_stroke(
            rect, cr, Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.45)),
            StrokeKind::Inside,
        );
        painter.galley(rect.center() - galley.size() * 0.5, galley, ink);
    }
    h
}

/// Layout only after the active Detail keyboard has painted in this pass.
/// Keep the real editable text wholly outside that panel, even when its
/// candidate strip or floating position changes. Never use stale estimates.
pub(in super::super) fn activity_compose_rects(
    screen: Rect, keyboard: Rect, scale: f32, heading: bool,
) -> Option<(Rect, Rect, Option<Rect>)> {
    if !screen.is_finite() || !screen.is_positive() || !keyboard.is_finite()
        || !keyboard.is_positive() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let keyboard = keyboard.intersect(screen);
    if !keyboard.is_positive() { return None; }
    let above = keyboard.top() - screen.top();
    let below = screen.bottom() - keyboard.bottom();
    let bottom = below >= above;
    let band = if bottom {
        Rect::from_min_max(pos2(screen.left(), keyboard.bottom()), screen.max)
    } else {
        Rect::from_min_max(screen.min, pos2(screen.right(), keyboard.top()))
    };
    let gap = (6.0 * scale).min(band.height() * 0.06);
    let width = (900.0 * scale).min(band.width() - 2.0 * gap);
    let height = (if heading { 76.0 } else { 108.0 } * scale).min(band.height() - 2.0 * gap);
    if width <= 2.0 || height <= 2.0 { return None; }
    let y = if bottom { band.top() + gap } else { band.bottom() - gap - height };
    let field = Rect::from_min_size(pos2(band.center().x - width * 0.5, y), vec2(width, height));
    let pad = (8.0 * scale).min(width * 0.12).min(height * 0.12);
    let inner = field.shrink(pad);
    let label = if heading && inner.height() >= 42.0 * scale {
        Some(Rect::from_min_size(inner.min, vec2(inner.width(), 21.0 * scale)))
    } else { None };
    let text = Rect::from_min_max(
        pos2(inner.left(), label.map_or(inner.top(), |r| r.bottom())), inner.max);
    (text.width() >= 4.0 && text.height() >= 4.0).then_some((field, text, label))
}

#[cfg(test)]
#[test]
fn w52_detail_activity_compose_real_keyboard_band_both_docks() {
    for scale in [1.0, 1.5] {
        let screen = Rect::from_min_size(pos2(4.0, 8.0), vec2(480.0, 300.0));
        for top in [true, false] {
            for height in [190.0, 250.0, 280.0] {
                let y = if top { screen.top() } else { screen.bottom() - height };
                let keyboard = Rect::from_min_size(pos2(24.0, y), vec2(440.0, height));
                for heading in [true, false] {
                    let (field, text, label) = activity_compose_rects(screen, keyboard, scale, heading).unwrap();
                    assert!(screen.contains_rect(field) && field.contains_rect(text));
                    assert!(!field.intersect(keyboard).is_positive() && text.is_positive());
                    if let Some(label) = label { assert!(field.contains_rect(label) && label.bottom() <= text.top()); }
                }
            }
        }
        assert!(activity_compose_rects(screen, screen, scale, true).is_none());
    }
}

const HERO_MIN_HEIGHT_PX: f32 = 336.0;
// The official landscape reference places the action row after a 536px hero
// on a 1920px canvas. Cap the old zoom-scaled preference, not the UI scale.
const HERO_MAX_LANDSCAPE_WIDTH_RATIO: f32 = 67.0 / 240.0;
const ACTION_ROW_PAD_Y_PX: f32 = 16.0;
const ACTION_ICON_GAP_PX: f32 = 10.0;
pub(super) const STATS_GAP_PX: f32 = 20.0;

/// Official SteamOS 1080p Detail CSS viewport (`1353.5×761.5 @ DPR 1.42`).
pub(super) const DETAIL_REFERENCE_DPR: f32 = 1.42;
pub(super) const DETAIL_GOLDEN_HERO_HEIGHT_CSS: f32 = 350.5;
pub(super) const DETAIL_GOLDEN_PLAY_WIDTH_CSS: f32 = 210.0;
pub(super) const DETAIL_GOLDEN_CONTROL_SIDE_CSS: f32 = 48.0;
pub(super) const DETAIL_GOLDEN_ROW_LEADING_PAD_CSS: f32 = 16.0;
/// Reserves the 48px family/subtitle strip plus spacing so the 4-tab bar
/// lands at 493.5 CSS px (`350.5 + 16 + 48 + 75 + 4 = 493.5`), matching golden.
pub(super) const DETAIL_GOLDEN_ROW_TRAILING_PAD_CSS: f32 = 75.0;
pub(super) const DETAIL_GOLDEN_ICON_GAP_CSS: f32 = 10.0;
pub(super) const DETAIL_GOLDEN_STATS_GAP_CSS: f32 = 16.0;

/// Select the actual same-pass ROOT geometry only for the measured full-width
/// 1080p Auto launcher at normal text/contrast. The caller supplies the
/// committed mode and same-pass ROOT stamp independently; neither a numeric
/// page scale nor the mere existence of a root stamp identifies Auto.
/// Pure geometry is also included by the headless painter.
pub(super) fn standard_auto_root_scale(
    screen: Rect, view: Rect, ppp: f32, standard: bool, auto: bool, root: Option<f32>,
) -> Option<f32> {
    if !standard || !auto || !primitives::rect_is_finite(screen)
        || !primitives::rect_is_finite(view) || !screen.is_positive() || !view.is_positive()
        || !ppp.is_finite() || ppp <= 0.0
        || (screen.width() * ppp - 1920.0).abs() > 1.0
        || (screen.height() * ppp - 1080.0).abs() > 1.0
        || ((view.left() - screen.left()) * ppp).abs() > 1.0
        || ((view.right() - screen.right()) * ppp).abs() > 1.0
        || view.height() * ppp < 480.0
        || !screen.intersect(view).is_positive()
    {
        return None;
    }
    root.filter(|s| s.is_finite() && *s > 0.0
        && (*s * ppp - DETAIL_REFERENCE_DPR).abs() <= 0.002)
}

/// Actual top already reserved by that same ROOT frame, not a second guess
/// from a page multiplier. Reject invalid/translated/empty geometry upstream.
pub(super) fn reserved_root_top(screen: Rect, view: Rect, root: Option<f32>) -> Option<f32> {
    let reserved = view.top() - screen.top();
    root.filter(|s| s.is_finite() && *s > 0.0)
        .and_then(|_| (reserved.is_finite() && reserved >= 0.0 && reserved < screen.height())
            .then_some(reserved))
}

/// Single logical CSS scale (`1.42×` at 1920×1080, `ppp = 1.0`) for the
/// standard uncovered SteamOS launcher (`ui_text_scale_pct == 100`, non-HC).
/// Cap only the Auto/legacy reference path. A committed Manual view already
/// includes its multiplier in the frame scale, as do the existing nonstandard
/// paths (text zoom, high contrast, overlays and AuroraDefault).
pub(super) fn detail_reference_scale(
    screen: Rect,
    view: Rect,
    scale: f32,
    pixels_per_point: f32,
    use_css_reference: bool,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    if !use_css_reference
        || !primitives::rect_is_finite(screen)
        || !primitives::rect_is_finite(view)
        || !pixels_per_point.is_finite()
        || pixels_per_point <= 0.0
    {
        return s;
    }
    let w = view.width().min(screen.width());
    let h = screen.height();
    if w <= 0.0 || h <= 0.0 {
        return s;
    }
    let unit = (w / 1920.0).min(h / 1080.0);
    let css_scale = (unit * DETAIL_REFERENCE_DPR).max(pixels_per_point.recip());
    if !css_scale.is_finite() || css_scale <= 0.0 {
        return s;
    }
    s.min(css_scale)
}

/// Measured in o-40/41/42: a 399×91 play face, two 91-square
/// controls, a 19px icon gap and a larger gap before the lower tabs.
/// These are detail-only logical dimensions, not a second UI scale.
const ODIN_DETAIL_PLAY_MIN_WIDTH: f32 = 222.0;
const ODIN_DETAIL_CONTROL_SIDE: f32 = 50.5;
const ODIN_DETAIL_ROW_LEADING_PAD: f32 = 17.0;
const ODIN_DETAIL_ROW_TRAILING_PAD: f32 = 21.8;
const ODIN_DETAIL_ICON_GAP: f32 = 10.5;
const ODIN_DETAIL_STATS_LEADING_GAP: f32 = 17.0;

/// Pure geometry computed for the Hero + single Action Row (headlessly unit-testable).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GameDetailHeroLayout {
    pub hero_rect: Rect,
    pub top_gradient_rect: Rect,
    pub logo_rect: Rect,
    pub logo_band: Rect,
    pub action_row_rect: Rect,
    /// Floor in the same logical points as these faces, consumed by input.
    pub action_hit_floor: f32,
    pub play_btn_rect: Rect,
    pub stop_btn_rect: Option<Rect>,
    pub stats_rect: Rect,
    /// Right-aligned icon-only squares (`[Controller, Gear]` for games;
    /// `[Favorite, Gear]` for soundtracks).
    pub icon_btn_rects: [Option<Rect>; 3],
}

/// The golden rail owns physical pixels: convert the shared 44px target
/// exactly once to the points used by both its geometry and input presenter.
/// Unknown/invalid density retains the previous conservative 44-point floor.
pub(super) fn golden_action_hit_floor(pixels_per_point: f32) -> f32 {
    if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
        let points = paint::MIN_HIT_TARGET_PX / pixels_per_point;
        if points.is_finite() && points > 0.0 { return points; }
    }
    paint::MIN_HIT_TARGET_PX
}

/// Reserve the auxiliary controls before capping the main face. A runtime
/// Stop square is a real extra control, not part of the metadata column.
fn detail_action_lane_widths(
    inner: f32, desired_play: f32, desired_icon: f32, desired_gap: f32, stop: bool,
    min: f32,
) -> (f32, f32, f32) {
    let squares = if stop { 3.0 } else { 2.0 };
    if inner < (1.0 + squares) * min {
        // There is no room for separate minimum targets. Paint non-overlapping
        // slots; the presenter will not arm undersized hit regions.
        let slot = inner / (1.0 + squares);
        return (slot, slot, 0.0);
    }
    let gap = desired_gap.min(((inner - (1.0 + squares) * min) / squares).max(0.0));
    let icon = desired_icon.min(((inner - min) / squares - gap).max(min));
    let play = desired_play.min((inner * 0.45).max(min))
        .min((inner - squares * (icon + gap)).max(min));
    (play.max(min), icon, gap)
}

// Preserve the reference row whenever all targets fit. With less than
// one minimum target per action, stack instead of squeezing real controls
// below the dimensions the input presenter accepts. Vertical scrolling can
// then reveal the same canonical action IDs without an overlapping hit area.
fn detail_stack_narrow_actions(
    mut layout: GameDetailHeroLayout, left: f32, right: f32, scale: f32, min: f32,
) -> GameDetailHeroLayout {
    let controls = 2 + usize::from(layout.stop_btn_rect.is_some());
    let width = right - left;
    if width < min || width >= (controls + 1) as f32 * min {
        return layout;
    }
    let columns = ((width / min).floor() as usize).min(controls);
    let gap = if columns > 1 {
        (4.0 * scale).min((width - columns as f32 * min) / (columns - 1) as f32)
    } else { 0.0 };
    let row_gap = 6.0 * scale;
    let button_top = layout.play_btn_rect.top();
    let height = layout.play_btn_rect.height();
    let tail = (layout.action_row_rect.bottom() - layout.play_btn_rect.bottom()).max(0.0);
    layout.play_btn_rect = Rect::from_min_size(pos2(left, button_top), vec2(width, height));
    let mut index = 0;
    let mut place = || {
        let first = (index / columns) * columns;
        let count = (controls - first).min(columns);
        let row_w = count as f32 * min + (count - 1) as f32 * gap;
        let x = (right - row_w).max(left) + (index - first) as f32 * (min + gap);
        let y = button_top + height + row_gap + (index / columns) as f32 * (min + row_gap);
        index += 1;
        Rect::from_min_size(pos2(x, y), vec2(min, min))
    };
    layout.stop_btn_rect = layout.stop_btn_rect.map(|_| place());
    for rect in &mut layout.icon_btn_rects {
        *rect = rect.map(|_| place());
    }
    let rows = controls.div_ceil(columns);
    let stats_top = button_top + height + rows as f32 * (min + row_gap) + row_gap;
    layout.stats_rect = Rect::from_min_size(pos2(left, stats_top), vec2(width, height));
    layout.action_row_rect.max.y = layout.stats_rect.bottom() + tail;
    layout
}

#[allow(clippy::too_many_arguments)]
pub(super) fn detail_hero_layout_scoped(
    viewport: Rect,
    top_y: f32,
    header_h: f32,
    is_soundtrack: bool,
    show_stop_square: bool,
    scale: f32,
    native_rail: bool,
    gap5_install: bool,
) -> GameDetailHeroLayout {
    let s = primitives::sanitize_scale(scale);
    let safe_vp = if primitives::rect_is_finite(viewport) {
        viewport
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))
    };
    let safe_top_y = if top_y.is_finite() {
        top_y
    } else {
        safe_vp.top()
    };
    let safe_header_h = if header_h.is_finite() && header_h >= 0.0 {
        header_h
    } else {
        0.0
    };

    let gutter = (safe_vp.width() * SpMetrics::PAGE_GUTTER_VW)
        .clamp(12.0 * s, (safe_vp.width() * 0.08).max(12.0 * s));
    let inner_left = safe_vp.left() + gutter;
    let inner_right = (safe_vp.right() - gutter).max(inner_left + 1.0);
    let inner_w = (inner_right - inner_left).max(1.0);

    // Full-bleed Hero directly behind the transparent Top Bar (`clamp(336px, 80px + 20vw, 406px)`).
    let hero_top = safe_top_y - safe_header_h;
    let max_hero_h = SpMetrics::DETAIL_HERO_HEIGHT * s;
    let min_hero_h = (HERO_MIN_HEIGHT_PX * s).min(max_hero_h);
    let preferred_hero_h = (80.0 * s + safe_vp.width() * 0.20).clamp(min_hero_h, max_hero_h);
    let full_view_h = safe_vp.height() + 2.0 * safe_header_h;
    // Center the W128 install/gear view: 620px art in a 536px band.
    let preferred_hero_h = if gap5_install && !is_soundtrack {
        safe_vp.width() * HERO_MAX_LANDSCAPE_WIDTH_RATIO
    } else {
        preferred_hero_h
    };
    let hero_h = preferred_hero_h
        .min(safe_vp.width() * HERO_MAX_LANDSCAPE_WIDTH_RATIO)
        .min(full_view_h * 0.5)
        .max(1.0);
    let hero_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_top),
        vec2(safe_vp.width(), hero_h),
    );

    // `.TopGradient` (`75px * s`) ensuring top-bar readability above Hero art.
    let top_grad_h = (SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT * s).min(hero_rect.height());
    let top_gradient_rect = Rect::from_min_size(hero_rect.min, vec2(hero_rect.width(), top_grad_h));

    // Default left-aligned transparent Logo region (`85%` valid vertical region below header).
    let logo_top_bound = hero_rect.top() + safe_header_h.min(hero_rect.height() * 0.35);
    let logo_bottom = (hero_rect.bottom() - 18.0 * s).max(logo_top_bound + 24.0 * s);
    let logo_band = Rect::from_min_max(
        pos2(inner_left, logo_top_bound),
        pos2(inner_right, logo_bottom),
    );
    let logo_avail_h = (logo_bottom - logo_top_bound).max(24.0 * s);
    let logo_h = (logo_avail_h * 0.85).max(24.0 * s);
    let logo_w = (inner_w * 0.52).clamp((160.0 * s).min(inner_w), (560.0 * s).min(inner_w));
    let logo_rect = Rect::from_min_max(
        pos2(inner_left, (logo_bottom - logo_h).max(logo_top_bound)),
        pos2(inner_left + logo_w, logo_bottom),
    );

    // Asymmetric padding positions the faces and the independent lower tabs
    // without moving the artwork seam or adding a second action row.
    let (play_h, icon_side, lead, trail, play_w, icon_gap, stats_gap) = if native_rail {
        (
            ODIN_DETAIL_CONTROL_SIDE,
            ODIN_DETAIL_CONTROL_SIDE,
            ODIN_DETAIL_ROW_LEADING_PAD,
            ODIN_DETAIL_ROW_TRAILING_PAD,
            ODIN_DETAIL_PLAY_MIN_WIDTH,
            ODIN_DETAIL_ICON_GAP,
            ODIN_DETAIL_STATS_LEADING_GAP,
        )
    } else {
        (
            SpMetrics::DETAIL_PLAY_HEIGHT,
            SpMetrics::DETAIL_ICON_BTN_SIZE,
            ACTION_ROW_PAD_Y_PX,
            ACTION_ROW_PAD_Y_PX,
            SpMetrics::DETAIL_PLAY_MIN_WIDTH,
            ACTION_ICON_GAP_PX,
            STATS_GAP_PX,
        )
    };
    let play_h = (play_h * s).max(paint::MIN_HIT_TARGET_PX);
    let show_stop = show_stop_square && !is_soundtrack;
    let (play_w, icon_side, icon_gap) = detail_action_lane_widths(
        inner_w, play_w * s, (icon_side * s).max(paint::MIN_HIT_TARGET_PX), icon_gap * s, show_stop,
        paint::MIN_HIT_TARGET_PX,
    );
    let row_h = play_h.max(icon_side);
    let action_row_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_rect.bottom()),
        vec2(safe_vp.width(), row_h + (lead + trail) * s),
    );
    let row_cy = action_row_rect.top() + lead * s + row_h * 0.5;

    let play_btn_rect = Rect::from_min_size(
        pos2(inner_left, row_cy - play_h * 0.5),
        vec2(play_w, play_h),
    );

    let icon_y = row_cy - icon_side * 0.5;
    let stop_btn_rect = if show_stop {
        Some(Rect::from_min_size(
            pos2(play_btn_rect.right() + icon_gap, icon_y),
            vec2(icon_side, icon_side),
        ))
    } else {
        None
    };

    // The native upper row has Controller + Gear (Favorite + Gear on a
    // soundtrack). Game Info remains its own lower tab and focus target.
    let gear_x = (inner_right - icon_side).max(inner_left);
    let other_x = (gear_x - icon_gap - icon_side).max(inner_left);
    let icon_btn_rects = [
        Some(Rect::from_min_size(
            pos2(other_x, icon_y),
            vec2(icon_side, icon_side),
        )),
        Some(Rect::from_min_size(
            pos2(gear_x, icon_y),
            vec2(icon_side, icon_side),
        )),
        None,
    ];

    let left_after_cta = stop_btn_rect.map_or(play_btn_rect.right(), |r| r.right());
    let right_before_icons = icon_btn_rects
        .iter()
        .flatten()
        .map(|r| r.left())
        .fold(inner_right, f32::min);
    let stats_left = (left_after_cta + stats_gap * s).min(right_before_icons);
    let stats_right = (right_before_icons - 16.0 * s).max(stats_left);
    let stats_rect = Rect::from_min_max(
        pos2(stats_left, row_cy - play_h * 0.5),
        pos2(stats_right, row_cy + play_h * 0.5),
    );

    detail_stack_narrow_actions(GameDetailHeroLayout {
        hero_rect,
        top_gradient_rect,
        logo_rect,
        logo_band,
        action_row_rect,
        action_hit_floor: paint::MIN_HIT_TARGET_PX,
        play_btn_rect,
        stop_btn_rect,
        stats_rect,
        icon_btn_rects,
    }, inner_left, inner_right, s, paint::MIN_HIT_TARGET_PX)
}

/// 1:1 SteamOS 1080p (`1353.5×761.5 @ DPR 1.42`) Hero + Action Row geometry
/// for the calibrated standard launcher (`ui_text_scale_pct == 100`, non-HC):
/// Hero seam at `350.5 CSS px` (`y = 498px`), Play CTA `210×48 CSS px`
/// (`298×68px`), right Controller/Gear squares `48×48 CSS px` (`68×68px`),
/// and Logo slot `[26, 89.5, 436, 245.5] CSS px`.
pub(super) fn detail_hero_layout_golden(
    viewport: Rect,
    top_y: f32,
    header_h: f32,
    is_soundtrack: bool,
    show_stop_square: bool,
    scale: f32,
    pixels_per_point: f32,
) -> GameDetailHeroLayout {
    let s = primitives::sanitize_scale(scale);
    let min_hit_points = golden_action_hit_floor(pixels_per_point);
    let safe_vp = if primitives::rect_is_finite(viewport) {
        viewport
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))
    };
    let safe_top_y = if top_y.is_finite() { top_y } else { safe_vp.top() };
    let safe_header_h = if header_h.is_finite() && header_h >= 0.0 { header_h } else { 0.0 };

    let gutter = (safe_vp.width() * SpMetrics::PAGE_GUTTER_VW)
        .clamp(12.0 * s, (safe_vp.width() * 0.08).max(12.0 * s));
    let inner_left = safe_vp.left() + gutter;
    let inner_right = (safe_vp.right() - gutter).max(inner_left + 1.0);
    let inner_w = (inner_right - inner_left).max(1.0);

    let hero_top = safe_top_y - safe_header_h;
    let full_view_h = safe_vp.height() + 2.0 * safe_header_h;
    let hero_h = (DETAIL_GOLDEN_HERO_HEIGHT_CSS * s)
        .min(full_view_h * 0.5)
        .max(1.0);
    let hero_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_top),
        vec2(safe_vp.width(), hero_h),
    );

    let top_grad_h = (SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT * s).min(hero_rect.height());
    let top_gradient_rect = Rect::from_min_size(hero_rect.min, vec2(hero_rect.width(), top_grad_h));

    // Official library.detail.default.layout.json logo box: [26, 89.5, 436, 245.5] CSS px.
    let logo_left = safe_vp.left() + (26.0 * s).min(gutter);
    let logo_top_bound = hero_rect.top() + safe_header_h.min(hero_rect.height() * 0.35);
    let logo_bottom = (hero_rect.bottom() - 15.5 * s).max(logo_top_bound + 24.0 * s);
    let logo_band = Rect::from_min_max(
        pos2(logo_left, logo_top_bound),
        pos2(inner_right, logo_bottom),
    );
    let logo_h = (245.5 * s).min((logo_bottom - logo_top_bound).max(24.0 * s));
    let logo_w = (436.0 * s).min(inner_w);
    let logo_top = (hero_rect.top() + 89.5 * s)
        .clamp(logo_top_bound, (logo_bottom - logo_h).max(logo_top_bound));
    let logo_rect = Rect::from_min_size(pos2(logo_left, logo_top), vec2(logo_w, logo_h));

    let play_h = (DETAIL_GOLDEN_CONTROL_SIDE_CSS * s).max(min_hit_points);
    let show_stop = show_stop_square && !is_soundtrack;
    let (play_w, icon_side, icon_gap) = detail_action_lane_widths(
        inner_w, DETAIL_GOLDEN_PLAY_WIDTH_CSS * s, play_h, DETAIL_GOLDEN_ICON_GAP_CSS * s, show_stop,
        min_hit_points,
    );
    let row_h = play_h.max(icon_side);
    let lead = DETAIL_GOLDEN_ROW_LEADING_PAD_CSS * s;
    let trail = DETAIL_GOLDEN_ROW_TRAILING_PAD_CSS * s;
    let action_row_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_rect.bottom()),
        vec2(safe_vp.width(), row_h + lead + trail),
    );
    let row_cy = action_row_rect.top() + lead + row_h * 0.5;

    let play_btn_rect = Rect::from_min_size(
        pos2(inner_left, row_cy - play_h * 0.5),
        vec2(play_w, play_h),
    );

    let icon_y = row_cy - icon_side * 0.5;
    let stop_btn_rect = if show_stop {
        Some(Rect::from_min_size(
            pos2(play_btn_rect.right() + icon_gap, icon_y),
            vec2(icon_side, icon_side),
        ))
    } else {
        None
    };

    let gear_x = (inner_right - icon_side).max(inner_left);
    let other_x = (gear_x - icon_gap - icon_side).max(inner_left);
    let icon_btn_rects = [
        Some(Rect::from_min_size(pos2(other_x, icon_y), vec2(icon_side, icon_side))),
        Some(Rect::from_min_size(pos2(gear_x, icon_y), vec2(icon_side, icon_side))),
        None,
    ];

    let left_after_cta = stop_btn_rect.map_or(play_btn_rect.right(), |r| r.right());
    let right_before_icons = icon_btn_rects
        .iter()
        .flatten()
        .map(|r| r.left())
        .fold(inner_right, f32::min);
    let stats_left = (left_after_cta + DETAIL_GOLDEN_STATS_GAP_CSS * s).min(right_before_icons);
    let stats_right = (right_before_icons - 16.0 * s).max(stats_left);
    let stats_rect = Rect::from_min_max(
        pos2(stats_left, row_cy - play_h * 0.5),
        pos2(stats_right, row_cy + play_h * 0.5),
    );

    detail_stack_narrow_actions(GameDetailHeroLayout {
        hero_rect,
        top_gradient_rect,
        logo_rect,
        logo_band,
        action_row_rect,
        action_hit_floor: min_hit_points,
        play_btn_rect,
        stop_btn_rect,
        stats_rect,
        icon_btn_rects,
    }, inner_left, inner_right, s, min_hit_points)
}

/// The BasicUI Detail glass belongs to the stationary viewport, not the
/// scrolling Hero or Activity strip. Native and measured replay share the
/// recorded 100%/100% ellipse, centered at 45%/35%.
pub(super) fn paint_detail_canvas(p: &Painter, viewport: Rect) {
    if !primitives::rect_is_finite(viewport) || !viewport.intersect(p.clip_rect()).is_positive() {
        return;
    }
    const N: u32 = 16;
    let mut mesh = egui::Mesh::default();
    for row in 0..=N {
        for col in 0..=N {
            let u = col as f32 / N as f32;
            let v = row as f32 / N as f32;
            let t = (u - 0.45).hypot(v - 0.35).min(1.0);
            mesh.colored_vertex(
                viewport.min + vec2(viewport.width() * u, viewport.height() * v),
                w::mix(SpPalette::GLASS_RADIAL_CENTER, SpPalette::GLASS_RADIAL_EDGE, t),
            );
            if row < N && col < N {
                let a = row * (N + 1) + col;
                mesh.add_triangle(a, a + 1, a + N + 2);
                mesh.add_triangle(a, a + N + 2, a + N + 1);
            }
        }
    }
    p.add(mesh);
}

#[derive(Clone, Copy)]
pub(super) enum DetailPlayBarSurface {
    Inline,
    Sticky { blurred: bool, high_contrast: bool },
}

fn detail_playbar_inks(extent: f32, surface: DetailPlayBarSurface) -> (Color32, [Color32; 4]) {
    let clear = Color32::TRANSPARENT;
    let mix = |r, g, b, a, t| w::mix(clear, Color32::from_rgba_unmultiplied(r, g, b, a), t);
    let (base, rim_mix, low_perf) = match surface {
        DetailPlayBarSurface::Inline => (mix(39, 44, 53, 245, extent), 1.0, false),
        DetailPlayBarSurface::Sticky { high_contrast: true, .. } =>
            return (mix(0, 0, 0, 255, extent), [clear; 4]),
        DetailPlayBarSurface::Sticky { blurred, high_contrast: false } =>
            (mix(39, 44, 53, if blurred { 179 } else { 245 }, extent), extent, !blurred),
    };
    // Stock Glassy PlayBar: a thin top rim over a translucent gradient.
    // Premultiplied interpolation retains actual alpha at both endpoints.
    (base, [
        mix(29, 29, 29, 77, rim_mix),
        mix(193, 202, 207, 26, rim_mix),
        mix(43, 57, 66, if low_perf { 209 } else { 51 }, rim_mix),
        clear,
    ])
}

/// Gray/glass material shared by the live action row and its sticky band.
/// The caller owns timing, existing scroll geometry, and the real Glow blur.
pub(super) fn paint_detail_playbar_background(
    p: &Painter, rect: Rect, scale: f32, extent: f32, surface: DetailPlayBarSurface,
) {
    if !primitives::rect_is_finite(rect) || !rect.intersect(p.clip_rect()).is_positive() {
        return;
    }
    let (base, rim) = detail_playbar_inks(extent, surface);
    if base != Color32::TRANSPARENT {
        p.rect_filled(rect, egui::CornerRadius::ZERO, base);
    }
    if rim.iter().all(|&ink| ink == Color32::TRANSPARENT) {
        return;
    }
    let step = primitives::sanitize_scale(scale).min(rect.height() / 3.0);
    let mut mesh = egui::Mesh::default();
    for (row, (y, ink)) in [
        (rect.top(), rim[0]),
        (rect.top() + step, rim[1]),
        (rect.top() + 2.0 * step, rim[2]),
        (rect.bottom(), rim[3]),
    ].into_iter().enumerate() {
        mesh.colored_vertex(pos2(rect.left(), y), ink);
        mesh.colored_vertex(pos2(rect.right(), y), ink);
        if row > 0 {
            let a = (row as u32 - 1) * 2;
            mesh.add_triangle(a, a + 1, a + 2);
            mesh.add_triangle(a + 1, a + 3, a + 2);
        }
    }
    p.add(mesh);
}

pub(super) fn detail_hero_edge_shade(hero: Rect, native_edge: bool) -> (Rect, Color32) {
    let start = if native_edge { 0.84 } else { 0.42 };
    let shade = if native_edge {
        Color32::from_black_alpha(38)
    } else {
        SpPalette::GREYNEUTRAL_2
    };
    (
        Rect::from_min_max(
            pos2(hero.left(), hero.top() + hero.height() * start),
            hero.max,
        ),
        shade,
    )
}

// Independent publisher blur uses a small landscape raster. Keep fixture
// admission under the same limits as the live Steam librarycache path.
pub(crate) const DETAIL_BLUR_MAX_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const DETAIL_BLUR_MAX_WIDTH: u32 = 1024;
pub(crate) const DETAIL_BLUR_MAX_HEIGHT: u32 = 512;

pub(crate) fn detail_blur_dimensions_allowed(w: u32, h: u32) -> bool {
    w > h && h > 0 && w <= DETAIL_BLUR_MAX_WIDTH && h <= DETAIL_BLUR_MAX_HEIGHT
}

/// TC-6 C02: an independent 200% background centered on the sharp Hero's
/// lower seam. Its position follows the scrolling Hero, not the sticky tabs.
pub(super) fn detail_blur_reflection_rect(hero: Rect) -> Option<Rect> {
    if !hero.is_positive() || !primitives::rect_is_finite(hero) { return None; }
    let rect = Rect::from_min_size(
        pos2(hero.center().x - hero.width(), hero.bottom()),
        hero.size() * 2.0,
    );
    primitives::rect_is_finite(rect).then_some(rect)
}

pub(super) fn paint_detail_blur_reflection(
    p: &Painter, hero: Rect, ancestor_clip: Rect, texture: egui::TextureId,
) {
    let Some(rect) = detail_blur_reflection_rect(hero) else { return; };
    let clip = rect.intersect(ancestor_clip).intersect(p.clip_rect())
        .intersect(Rect::from_min_max(pos2(hero.left(), rect.top()), pos2(hero.right(), rect.bottom())));
    if !clip.is_positive() { return; }

    // TC-5 M15: the standard (non-prefixed) vertically reversed linear
    // mask fades the separate reflection from the seam to transparency.
    // The capture records opacity but not computed mask; don't infer
    // an empirical fitted stop or change the sharp Hero/Logo.
    let tint = Color32::WHITE.gamma_multiply(0.20);
    let mut mesh = egui::Mesh::with_texture(texture);
    for (pos, uv, color) in [
        (rect.left_top(), pos2(0.0, 1.0), tint),
        (rect.right_top(), pos2(1.0, 1.0), tint),
        (rect.left_bottom(), pos2(0.0, 0.0), Color32::TRANSPARENT),
        (rect.right_bottom(), pos2(1.0, 0.0), Color32::TRANSPARENT),
    ] {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    p.with_clip_rect(clip).add(egui::Shape::mesh(mesh));
}

/// Activity's playing-friend group flows horizontally in the native Detail
/// pane (dsh44 nodes 73-80). Use logical component dimensions, available
/// content width, and the supplied count, never captured account data.
pub(super) fn detail_friend_card_rects(area: Rect, count: usize, s: f32) -> Vec<Rect> {
    if count == 0 || !primitives::rect_is_finite(area) || !s.is_finite() || s <= 0.0 {
        return Vec::new();
    }
    let pad = 10.0 * s;
    let gap = 10.0 * s;
    let available = area.width() - 2.0 * pad;
    if available <= 0.0 { return Vec::new(); }
    let width = (220.5 * s).min(available);
    let height = 52.0 * s;
    let cols = (((available + gap) / (width + gap)).floor() as usize).max(1);
    (0..count.min(12)).map(|index| {
        let xy = pos2(area.left() + pad + (index % cols) as f32 * (width + gap),
                      area.top() + pad + (index / cols) as f32 * (height + gap));
        Rect::from_min_size(xy, vec2(width, height))
    }).collect()
}

/// A verified Activity row; missing data is represented as absence, not placeholder ink.
/// Artwork identity stays with the caller until a texture is resolved.
pub(super) struct DetailFriendCard<'a, A> {
    pub name: &'a str,
    pub in_game_now: bool,
    pub avatar: Option<A>,
}

pub(super) struct DetailFriendSectionText<'a> {
    pub friends: &'a str,
    pub playing_now: &'a str,
    pub in_game: &'a str,
}

pub(super) fn detail_activity_body_area(flow_strip: Rect, s: f32) -> Rect {
    // Official library.detail.default.layout.json: strip [38, 493.5, 1277.5, 44]
    // (bottom 537.5) -> Friends heading [38, 552.5, *, 22] (+15.0 CSS px).
    Rect::from_min_size(
        pos2(flow_strip.left(), flow_strip.bottom() + 15.0 * s),
        vec2(flow_strip.width(), 1.0),
    )
}

pub(super) fn paint_detail_stock_friends_heading(p: &Painter, rect: Rect, label: &str, s: f32) {
    if label.is_empty() || !primitives::rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let clipped = rect.intersect(p.clip_rect());
    if !clipped.is_positive() {
        return;
    }
    let mut job = egui::text::LayoutJob::default();
    job.append(label, 0.0, egui::text::TextFormat {
        font_id: w::font_medium(18.0 * s),
        color: SpPalette::HIGH_EMPHASIS,
        line_height: Some(22.0 * s),
        ..Default::default()
    });
    job.wrap.max_width = rect.width().max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = p.layout_job(job);
    let pos = Align2::LEFT_CENTER
        .anchor_size(pos2(rect.left(), rect.center().y - 1.35 * s), galley.size())
        .min;
    p.with_clip_rect(clipped).galley(pos, galley, SpPalette::HIGH_EMPHASIS);
}

/// Paint only authoritative source and app-specific occupancy evidence. These
/// are inert labels, never a launch/copy-switch action or inferred free copy.
pub(super) fn paint_detail_family_evidence(p: &Painter, row: Rect, source: &str, occupancy: &str, s: f32) {
    if !primitives::rect_is_finite(row) || !row.is_positive() || !s.is_finite() || s <= 0.0 { return; }
    let clipped = p.clip_rect().intersect(row);
    if !clipped.is_positive() { return; }
    let p = p.with_clip_rect(clipped);
    let font = w::font(16.0 * s);
    let source_width = paint::text_width(&p, source, font.clone());
    let occupancy_width = paint::text_width(&p, occupancy, font.clone());
    let gap = (18.0 * s).min(row.width() * 0.10);
    if occupancy_width <= row.width() * 0.52 && source_width + occupancy_width + gap <= row.width() {
        // The newer official row layout uses two independently bounded columns.
        let source_limit = row.width() - occupancy_width - gap;
        let ink = Color32::from_rgb(137, 149, 154);
        paint::line(&p, row.left_center(), Align2::LEFT_CENTER, source, font.clone(), ink, source_limit);
        paint::line(&p, row.right_center(), Align2::RIGHT_CENTER, occupancy, font, ink, occupancy_width);
    } else {
        // Retain the previous two-line evidence layout when scaling/localized
        // labels do not fit as columns. Each gets full row width, without squeeze.
        let offset = (10.0 * s).min(row.height() * 0.25);
        paint::line(&p, pos2(row.left(), row.center().y - offset), Align2::LEFT_CENTER,
            source, font.clone(), SpPalette::GREYNEUTRAL_11, row.width());
        paint::line(&p, pos2(row.left(), row.center().y + offset), Align2::LEFT_CENTER,
            occupancy, font, SpPalette::HIGH_EMPHASIS, row.width());
    }
}

/// Official SteamOS Detail Activity date/section header (scrolled1 Node 207:
/// 14px #8b929a label with a subtle bottom hairline).
pub(super) fn paint_detail_activity_date_header(p: &Painter, rect: Rect, label: &str, s: f32) {
    if label.is_empty() || !primitives::rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let clipped = rect.intersect(p.clip_rect());
    if !clipped.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clipped);
    paint::line(
        &p,
        rect.left_center(),
        Align2::LEFT_CENTER,
        label,
        w::font(SpTypography::ACTIVITY_META * s),
        SpPalette::GREYNEUTRAL_11,
        rect.width(),
    );
    p.line_segment(
        [pos2(rect.left(), rect.bottom() - 0.5), pos2(rect.right(), rect.bottom() - 0.5)],
        Stroke::new((1.0 * s).min(1.5).max(1.0), SpPalette::FIELD_SEPARATOR),
    );
}

/// Official SteamOS Detail Activity feed event card surface (`scrolled1` Node 209:
/// `rgba(172, 178, 201, 0.14)` fill = `SpPalette::ICON_BTN_BG`, crisp `0px` corners).
pub(super) fn paint_detail_activity_event_surface(
    p: &Painter,
    rect: Rect,
    focused: bool,
    glow: f32,
) -> Color32 {
    let fill = if focused {
        SpPalette::FOCUS_BG
    } else if glow.is_finite() && glow > 0.01 {
        w::mix(SpPalette::ICON_BTN_BG, SpPalette::SURFACE_TRANSLUCENT_20, glow.clamp(0.0, 1.0))
    } else {
        SpPalette::ICON_BTN_BG
    };
    p.rect_filled(rect, 0, fill);
    if focused {
        SpPalette::FOCUS_INK
    } else {
        SpPalette::GREYNEUTRAL_12
    }
}

/// One measured headline and its genuine Open/Latest News action. The
/// ordinary short row retains its full card hit. A wrapped title gets an
/// independent, visible action below a passive reading body, so a very tall
/// headline never becomes an impossible viewport-sized button.
pub(super) struct DetailNewsLabelLayout {
    pub(super) card: Rect,
    pub(super) action: Rect,
    pub(super) reading: Option<Rect>,
    title: std::sync::Arc<egui::Galley>,
    hint: std::sync::Arc<egui::Galley>,
    title_at: Pos2,
    hint_at: Pos2,
}

pub(super) fn detail_news_wrapped_galley(
    p: &Painter, text: &str, font: egui::FontId, width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, Color32::PLACEHOLDER, width.floor().max(1.0));
    job.round_output_to_gui = false;
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    p.layout_job(job)
}

pub(super) fn detail_news_label_layout(p: &Painter, base: Rect, title: &str, hint: &str, s: f32)
    -> DetailNewsLabelLayout {
    let s = primitives::sanitize_scale(s);
    let pad = (12.0 * s).min(base.width().max(0.0) * 0.15);
    let inner = (base.width() - 2.0 * pad).max(1.0);
    let title_font = w::font(15.0 * s);
    let hint_font = w::font(SpTypography::ACTIVITY_META * s);
    let a = p.layout_no_wrap(title.to_owned(), title_font.clone(), Color32::PLACEHOLDER);
    let b = p.layout_no_wrap(hint.to_owned(), hint_font.clone(), Color32::PLACEHOLDER);
    let height = base.height().max(paint::MIN_HIT_TARGET_PX);
    let inline = a.rows.len() <= 1 && b.rows.len() <= 1
        && a.size().x + b.size().x + 16.0 * s <= inner
        && a.size().y.max(b.size().y) <= height;
    if inline {
        let card = Rect::from_min_size(base.min, vec2(base.width(), height));
        return DetailNewsLabelLayout {
            card, action: card, reading: None,
            title_at: pos2(card.left() + pad, card.center().y - a.size().y * 0.5),
            hint_at: pos2(card.right() - pad - b.size().x, card.center().y - b.size().y * 0.5),
            title: a, hint: b,
        };
    }
    let a = detail_news_wrapped_galley(p, title, title_font, inner);
    let b = detail_news_wrapped_galley(p, hint, hint_font, inner);
    let reading_h = a.size().y + 16.0 * s;
    let reading = Rect::from_min_size(base.min, vec2(base.width(), reading_h));
    let action = Rect::from_min_size(reading.left_bottom(),
        vec2(base.width(), height.max(b.size().y + 16.0 * s)));
    let card = Rect::from_min_max(base.min, action.max);
    DetailNewsLabelLayout {
        card, action, reading: Some(reading),
        title_at: pos2(reading.left() + pad, reading.top() + 8.0 * s),
        hint_at: pos2(action.right() - pad - b.size().x, action.center().y - b.size().y * 0.5),
        title: a, hint: b,
    }
}

pub(super) fn paint_detail_news_label_row(p: &Painter, row: &DetailNewsLabelLayout, clip: Rect,
    focused: bool, glow: f32) {
    let clip = clip.intersect(p.clip_rect()).intersect(row.card);
    if !clip.is_positive() { return; }
    let p = p.with_clip_rect(clip);
    if let Some(reading) = row.reading {
        let ink = paint_detail_activity_event_surface(&p, reading, false, 0.0);
        p.with_clip_rect(clip.intersect(reading)).galley(row.title_at, row.title.clone(), ink);
        let ink = paint_detail_activity_event_surface(&p, row.action, focused, glow);
        p.with_clip_rect(clip.intersect(row.action)).galley(row.hint_at, row.hint.clone(), ink);
    } else {
        let ink = paint_detail_activity_event_surface(&p, row.card, focused, glow);
        p.galley(row.title_at, row.title.clone(), ink);
        p.galley(row.hint_at, row.hint.clone(), if focused { SpPalette::FOCUS_INK } else { SpPalette::GREYNEUTRAL_11 });
    }
}

pub(super) fn detail_news_visible_hit(rect: Rect, clip: Rect) -> bool {
    if !primitives::rect_is_finite(rect) || !rect.is_positive()
        || !primitives::rect_is_finite(clip) || !clip.is_positive() { return false; }
    // Keep measured edges on axes already large enough. Rebuilding them via
    // the center can move a scrolled edge by one ULP in either direction.
    let pad = vec2(
        (paint::MIN_HIT_TARGET_PX - rect.width()).max(0.0) * 0.5,
        (paint::MIN_HIT_TARGET_PX - rect.height()).max(0.0) * 0.5,
    );
    clip.contains_rect(rect.expand2(pad))
}

#[cfg(test)]
#[test]
fn m60r_detail_news_small_actions_still_require_the_whole_minimum_hit_target() {
    let center = pos2(96.0, 128.0);
    for size in [vec2(18.0, 74.0), vec2(71.0, 12.0), vec2(18.0, 12.0)] {
        let action = Rect::from_center_size(center, size);
        let minimum = egui::Vec2::splat(paint::MIN_HIT_TARGET_PX);
        let target = Rect::from_center_size(center, size.max(minimum));
        assert!(detail_news_visible_hit(action, target));
        assert!(!detail_news_visible_hit(action, action));
        assert!(!detail_news_visible_hit(action, target.shrink(1.0)));
    }
}

fn paint_detail_playing_heading(p: &Painter, rect: Rect, label: &str, scale: f32) {
    if label.is_empty() { return; }
    let s = primitives::sanitize_scale(scale);
    let mut job = egui::text::LayoutJob::default();
    job.append(&label.to_uppercase(), 0.0, egui::text::TextFormat {
        font_id: w::font_bold(SpTypography::FIELD_DESC * s),
        extra_letter_spacing: 0.5 * s,
        color: SpPalette::LABEL_SUBTEXT,
        ..Default::default()
    });
    job.wrap.max_width = rect.width().max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = p.layout_job(job);
    let pos = Align2::LEFT_CENTER.anchor_size(rect.left_center(), galley.size()).min;
    p.with_clip_rect(rect.intersect(p.clip_rect())).galley(pos, galley, SpPalette::LABEL_SUBTEXT);
}

/// Draw the stock Detail Activity Friends section from the selected view's
/// supplied rows and localized section heading. Empty data paints nothing.
pub(super) fn paint_detail_activity_friends<A>(
    p: &Painter, area: Rect, clip: Rect, friends: &[DetailFriendCard<'_, A>],
    text: DetailFriendSectionText<'_>, s: f32,
    mut resolve_avatar: impl FnMut(&A, Rect) -> Option<egui::load::SizedTexture>,
) -> f32 {
    if friends.is_empty()
        || !primitives::rect_is_finite(area)
        || !s.is_finite()
        || s <= 0.0
    {
        return 0.0;
    }
    let layer_clip = p.clip_rect();
    let p = p.with_clip_rect(clip.intersect(layer_clip));
    let row = |top, h| Rect::from_min_size(pos2(area.left(), top), vec2(area.width(), h));

    // Official library.detail.default.layout.json geometry:
    //   heading [38, 552.5, *, 22] + 10px gap -> subheading [38, 584.5, *, 22]
    //   -> translucent panel [38, 606.5, 1277.5, 72] + 18px gap -> 696.5.
    let title = row(area.top(), 22.0 * s);
    paint_detail_stock_friends_heading(&p, title, text.friends, s);
    let sub_top = title.bottom() + 10.0 * s;
    let label = row(sub_top, 22.0 * s);
    if !friends.is_empty() && friends.iter().all(|friend| friend.in_game_now) {
        paint_detail_playing_heading(&p, label, text.playing_now, s);
    }
    let cards_area = row(label.bottom(), 1.0);
    let cards = detail_friend_card_rects(cards_area, friends.len(), s);
    let panel_bottom = cards
        .last()
        .map_or(cards_area.top(), |last| last.bottom() + 10.0 * s);
    let panel = snap_fractional_dpr_panel_rect(
        Rect::from_min_max(cards_area.min, pos2(area.right(), panel_bottom)),
        p.ctx().pixels_per_point(),
    );
    let clipped = panel.intersect(p.clip_rect());
    if clipped.is_positive() {
        let p = p.with_clip_rect(clipped);
        p.rect_filled(panel, 0, SpPalette::GREYNEUTRAL_10.gamma_multiply(0.20));
        for (friend, card) in friends.iter().zip(cards) {
            let visible_card = card.intersect(clipped);
            if !visible_card.is_positive() { continue; }
            let p = p.with_clip_rect(visible_card);
            let frame_side = (36.0 * s).min(card.height() - 8.0 * s);
            let avatar_side = (31.0 * s).min(frame_side);
            let status_w = (2.5 * s).max(1.5);
            let art_left = card.left() + 8.5 * s;
            let art = Rect::from_center_size(
                pos2(art_left + avatar_side * 0.5, card.center().y),
                vec2(avatar_side, avatar_side),
            );
            // Hold the text position while a supplied avatar is still loading.
            let reserve_art = friend.avatar.is_some() && avatar_side > 0.0
                && card.right() - (art.right() + status_w) >= 40.0 * s;
            let visible_art = art.intersect(clipped);
            let can_paint_art = avatar_side > 0.0 && visible_art.is_positive()
                && (clipped.contains_rect(art) || art.intersect(layer_clip) == visible_art);
            if reserve_art && can_paint_art
                && let Some(texture) = friend.avatar.as_ref().and_then(|avatar| resolve_avatar(avatar, art))
                && let Some(uv) = detail_cover_uv(texture.size, art)
            {
                p.image(texture.id, art, uv, Color32::WHITE);
                let bar = Rect::from_min_size(
                    pos2(art.right(), art.top()),
                    vec2(status_w, art.height()),
                );
                let bar_color = if friend.in_game_now {
                    SpPalette::FRIEND_IN_GAME
                } else {
                    SpPalette::GREYNEUTRAL_10
                };
                p.rect_filled(bar, 0, bar_color);
            }
            let left = if reserve_art {
                art.right() + status_w + 6.0 * s
            } else {
                card.left() + 6.0 * s
            };
            let width = card.right() - left - 6.0 * s;
            if width <= 0.0 { continue; }
            let y = card.center().y;
            let name_ink = if friend.in_game_now {
                SpPalette::HIGH_EMPHASIS
            } else {
                SpPalette::GREYNEUTRAL_12
            };
            paint::line(&p, pos2(left, if friend.in_game_now { y - 7.0*s } else { y }),
                Align2::LEFT_CENTER, friend.name, w::font_medium(15.0*s), name_ink, width);
            if friend.in_game_now {
                paint::line(&p, pos2(left, y + 10.0*s), Align2::LEFT_CENTER, text.in_game,
                    w::font(12.0*s), SpPalette::GREYNEUTRAL_11, width);
            }
        }
    }
    panel.bottom() - area.top() + 18.0 * s
}

pub(super) fn detail_cover_uv(image: egui::Vec2, rect: Rect) -> Option<Rect> {
    if !primitives::rect_is_finite(rect)
        || !image.x.is_finite()
        || !image.y.is_finite()
        || image.x <= 0.0
        || image.y <= 0.0
    {
        return None;
    }
    let fit = rect.size() / image;
    let uv = rect.size() / (image * fit.x.max(fit.y));
    Some(Rect::from_center_size(pos2(0.5, 0.5), uv))
}

/// Apply the publisher logo's contain layout, then quantize its destination
/// origin and size once to device pixels. Rounding both opposite edges
/// independently would alternately grow/shrink an identical logo as it moves.
fn detail_logo_draw_rect(slot: Rect, source: egui::Vec2, anchor: Align2, dpr: f32) -> Option<Rect> {
    if !primitives::rect_is_finite(slot) || !slot.is_positive() || !source.x.is_finite()
        || !source.y.is_finite() || source.x <= 0.0 || source.y <= 0.0
        || !dpr.is_finite() || dpr <= 0.0
    {
        return None;
    }
    let scale = (slot.width() / source.x).min(slot.height() / source.y);
    let size = source * scale;
    let snapped_size = vec2((size.x * dpr).round(), (size.y * dpr).round()) / dpr;
    if !snapped_size.x.is_finite() || !snapped_size.y.is_finite()
        || snapped_size.x <= 0.0 || snapped_size.y <= 0.0
    {
        return None;
    }
    let origin = anchor.align_size_within_rect(size, slot).min;
    let origin = pos2((origin.x * dpr).round(), (origin.y * dpr).round()) / dpr;
    let rect = Rect::from_min_size(origin, snapped_size);
    primitives::rect_is_finite(rect).then_some(rect)
}

pub(super) fn paint_detail_logo(
    p: &Painter, slot: Rect, anchor: Align2, texture: egui::TextureId, source: egui::Vec2,
) -> bool {
    let Some(draw) = detail_logo_draw_rect(slot, source, anchor, p.ctx().pixels_per_point()) else {
        return false;
    };
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    p.with_clip_rect(p.clip_rect().intersect(slot)).image(texture, draw, uv, Color32::WHITE);
    true
}

pub(super) fn paint_detail_hero_veil(
    p: &Painter,
    hero: Rect,
    rect: Rect,
    native_sharp: bool,
) {
    // Other surfaces still use their original control-scaled veil.
    if !native_sharp {
        primitives::sp_vertical_gradient(p, rect, SpPalette::BAR_TRANSLUCENT_BG, Color32::TRANSPARENT);
        return;
    }
    if !primitives::rect_is_finite(hero) || !hero.is_positive() {
        return;
    }
    // The official QA113 .TopGradient is [0, 0, 1353.5, 75] CSS px,
    // 50% black to transparent. A control-scaled layout rect is not a
    // second height cap: lowering control zoom must not shorten this veil.
    // Anchor to the same full Hero and keep its gradient when scrolled;
    // clip the paint rather than refitting the fade to the visible slice.
    let height = (hero.width() * (SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT / 1353.5))
        .min(hero.height());
    let veil = Rect::from_min_size(hero.min, vec2(hero.width(), height));
    let clip = hero.intersect(p.clip_rect());
    if !primitives::rect_is_finite(veil) || !veil.intersect(clip).is_positive() {
        return;
    }
    primitives::sp_vertical_gradient(&p.with_clip_rect(clip), veil,
        SpPalette::BAR_TRANSLUCENT_BG, Color32::TRANSPARENT);
}

/// Paint the accepted sharp Hero and its separately resolved blurred underlay
/// for this frame. The returned texture is the only reflection input below
/// the seam. The caller supplies only a verified same-game pair.
pub(super) fn paint_detail_hero_art(
    p: &Painter, hero: Rect, clip: Rect, sharp: egui::load::SizedTexture,
    blur: Option<egui::TextureId>,
) -> Option<egui::TextureId> {
    if !hero.is_positive() { return None; }
    let uv = detail_cover_uv(sharp.size, hero)?;
    let blur = blur.filter(|id| *id != sharp.id);
    let clip = hero.intersect(clip).intersect(p.clip_rect());
    if clip.is_positive() {
        let p = p.with_clip_rect(clip);
        if let Some(texture) = blur {
            let full_uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            p.image(texture, hero, full_uv, Color32::WHITE);
        }
        p.image(sharp.id, hero, uv, Color32::WHITE);
    }
    // A scrolled-off Hero can still have a visible reflection below it.
    blur
}

/// TC-6 C02: composite the actual same-game reflection before the .25 body tint.
/// Missing blur is a valid measured state, never an invitation to guess a texture.
pub(super) fn paint_detail_reflected_body(
    p: &Painter, hero: Rect, viewport: Rect, texture: Option<egui::TextureId>,
) {
    if !primitives::rect_is_finite(hero) || !primitives::rect_is_finite(viewport) { return; }
    let body = Rect::from_min_max(pos2(viewport.left(), hero.bottom().max(viewport.top())), viewport.max);
    if !body.is_positive() { return; }
    if let Some(texture) = texture {
        paint_detail_blur_reflection(p, hero, body, texture);
    }
    p.rect_filled(body, 0, Color32::from_rgba_unmultiplied(14, 20, 27, 64));
}

/// Official SteamOS GamepadUI idle Play CTA fill (`sp.css:277:3014`,
/// `library.detail.manage-focus.layout.json` Node 32: `rgba(220, 222, 223, 0.17)`).
pub(super) const DETAIL_PLAY_IDLE_FACE: Color32 =
    Color32::from_rgba_unmultiplied_const(220, 222, 223, 43);

/// Quantize origin and size to whole device pixels on fractional HiDPI
/// viewports (such as SteamOS 1080p @ 1.42× DPR) so fixed CSS action faces
/// do not inflate by 1 physical pixel across opposite fractional edges.
/// Preserves exact logical coordinates at 1.0× DPR.
fn snap_fractional_dpr_rect(rect: Rect, dpr: f32) -> Rect {
    if !primitives::rect_is_finite(rect)
        || !rect.is_positive()
        || !dpr.is_finite()
        || dpr <= 0.0
        || (dpr - 1.0).abs() <= 1e-3
    {
        return rect;
    }
    let snapped_size = vec2((rect.width() * dpr).round(), (rect.height() * dpr).round());
    if snapped_size.x <= 0.0 || snapped_size.y <= 0.0 {
        return rect;
    }
    let center_px = rect.center().to_vec2() * dpr;
    let origin_px = vec2(
        (center_px.x - snapped_size.x * 0.5).round(),
        (center_px.y - snapped_size.y * 0.5).round(),
    );
    Rect::from_min_size(
        pos2(origin_px.x / dpr, origin_px.y / dpr),
        snapped_size / dpr,
    )
}

/// Quantize a full-width container band (such as the Detail Activity Friends
/// panel) to device pixels on fractional HiDPI viewports so the bottom edge
/// matches Chromium's enclosing layout snap (`y=861..964` at 1.42×) without
/// altering exact logical coordinates at 1.0× DPR.
fn snap_fractional_dpr_panel_rect(rect: Rect, dpr: f32) -> Rect {
    if !primitives::rect_is_finite(rect)
        || !rect.is_positive()
        || !dpr.is_finite()
        || dpr <= 0.0
        || (dpr - 1.0).abs() <= 1e-3
    {
        return rect;
    }
    let left = (rect.left() * dpr).round() / dpr;
    let right = (rect.right() * dpr).round() / dpr;
    let top = (rect.top() * dpr).round() / dpr;
    let bottom = (rect.bottom() * dpr).ceil() / dpr;
    if right <= left || bottom <= top {
        return rect;
    }
    Rect::from_min_max(pos2(left, top), pos2(right, bottom))
}

pub(super) fn paint_detail_installed_play_face(
    p: &Painter,
    rect: Rect,
    label: &str,
    s: f32,
    focused: bool,
    high_contrast: bool,
) {
    let raw_left = rect.left();
    let rect = snap_fractional_dpr_rect(rect, p.ctx().pixels_per_point());
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    if focused && high_contrast {
        let drop = egui::epaint::Shadow {
            offset: [0, (3.0 * s).clamp(0.0, 127.0) as i8],
            blur: (12.0 * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: SpPalette::SHADOW_SUBTLE,
        };
        p.add(drop.as_shape(rect, cr));
    }
    let face = if focused {
        SpPalette::PLAY_GREEN
    } else {
        DETAIL_PLAY_IDLE_FACE
    };
    p.rect_filled(rect, cr, face);
    if focused && high_contrast {
        // The native focused face is already green; keep added definition in accessibility mode.
        p.rect_stroke(
            rect.expand(1.5 * s),
            cr,
            Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
            StrokeKind::Outside,
        );
    }

    // Official SteamOS library.detail.default.layout.json Nodes 33-35:
    // 24×24 CSS px Play SVG (`viewBox="0 0 36 36"`, rounded-corner triangle) at
    // +16 CSS px leading inset + 16px/20px medium label at +56 CSS px (`16+24+16`).
    let ink = SpPalette::HIGH_EMPHASIS;
    let w = rect.width();
    let svg_lead = (16.0 * s).min(w * 0.12);
    let svg_side = (24.0 * s).min(rect.height() * 0.56).min(w * 0.25);
    let svg_left = raw_left + svg_lead;
    let svg_top = rect.center().y - svg_side * 0.5;
    let y = rect.center().y;
    let label_x = raw_left + (56.0 * s).min(w * 0.38);
    let pad = (16.0 * s).min(w * 0.12);
    let size = SpTypography::FIELD_LABEL * s;
    let mut job = egui::text::LayoutJob::default();
    job.append(
        label,
        0.0,
        egui::text::TextFormat {
            font_id: w::font_medium(size),
            color: ink,
            line_height: Some(20.0 * s),
            ..Default::default()
        },
    );
    job.wrap.max_width = (rect.right() - pad - label_x).max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let title = p.layout_job(job);
    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    clipped.add(egui::Shape::convex_polygon(
        detail_play_triangle_points(svg_left, svg_top, svg_side),
        ink,
        Stroke::NONE,
    ));
    let title_pos = Align2::LEFT_CENTER
        .anchor_size(pos2(label_x, y - 1.35 * s), title.size())
        .min;
    clipped.galley(title_pos, title, ink);
}

/// Official SteamOS GamepadUI Play SVG (`viewBox="0 0 36 36"`): convex
/// rounded-corner triangle (`r = 1.0` arcs at the 3 vertices), expanded by
/// `0.45` SVG units along its boundary so egui's inward 0.5px convex-polygon
/// feathering centers on the true SteamOS silhouette (`x=[82..106]`, `y=[541..568]`).
fn detail_play_triangle_points(svg_left: f32, svg_top: f32, svg_side: f32) -> Vec<Pos2> {
    const ARCS: [([f32; 2], f32, f32); 3] = [
        ([7.0, 4.73], 180.0, 300.0),
        ([30.0, 18.0], 300.0, 420.0),
        ([7.0, 31.27], 60.0, 180.0),
    ];
    let k = svg_side / 36.0;
    let r = 1.45;
    let mut pts = Vec::with_capacity(15);
    for ([cx, cy], a0, a1) in ARCS {
        for i in 0..=4 {
            let rad = (a0 + (a1 - a0) * (i as f32 / 4.0)).to_radians();
            let (sin, cos) = rad.sin_cos();
            pts.push(pos2(svg_left + (cx + r * cos) * k, svg_top + (cy + r * sin) * k));
        }
    }
    pts
}

/// Paint the existing Detail action square without registering input.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_detail_icon_face(
    p: &Painter,
    rect: Rect,
    clip: Rect,
    icon: &str,
    normal_ink: Color32,
    s: f32,
    focused: bool,
    high_contrast: bool,
    native_rail: bool,
) {
    let rect = snap_fractional_dpr_rect(rect, p.ctx().pixels_per_point());
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    if focused {
        let shade = egui::epaint::Shadow {
            offset: [0, (3.0 * s).clamp(0.0, 127.0) as i8],
            blur: (12.0 * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: SpPalette::SHADOW_SUBTLE,
        };
        p.add(shade.as_shape(rect, cr));
    }
    p.rect_filled(rect, cr, if focused { SpPalette::FOCUS_BG } else { SpPalette::ICON_BTN_BG });
    if focused && high_contrast {
        p.rect_stroke(rect.expand(1.5 * s), cr,
            Stroke::new((2.0 * s).max(1.5), SpPalette::BLUE_8), StrokeKind::Outside);
    }
    let size = if icon == icons::CONTROLLER { 30.0 } else { 24.0 };
    let ink = if focused { SpPalette::FOCUS_INK } else { normal_ink };
    let clipped = p.with_clip_rect(clip.intersect(rect));
    if let Some(mesh) = native_rail
        .then(|| detail_solid_icon(icon, rect, s, ink)).flatten()
    {
        clipped.add(egui::Shape::mesh(mesh));
    } else {
        clipped.text(rect.center(), Align2::CENTER_CENTER, icon, w::font(size * s), ink);
    }
}

/// Solid silhouettes for the native detail strip only. Holes reveal the
/// real face below (including a translucent idle face), not a painted color.
fn detail_solid_icon(icon: &str, rect: Rect, s: f32, ink: Color32) -> Option<egui::Mesh> {
    use std::sync::OnceLock;
    static PAD: OnceLock<egui::Mesh> = OnceLock::new();
    static GEAR: OnceLock<egui::Mesh> = OnceLock::new();
    let (template, diameter) = match icon {
        icons::CONTROLLER => (PAD.get_or_init(detail_pad_mesh), 24.0),
        icons::GEAR => (GEAR.get_or_init(detail_gear_mesh), 20.0),
        _ => return None,
    };
    let radius = 0.5 * (diameter * s).min(0.62 * rect.width().min(rect.height()));
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let mut mesh = template.clone();
    for v in &mut mesh.vertices {
        v.pos = rect.center() + v.pos.to_vec2() * radius;
        v.color = ink;
    }
    Some(mesh)
}

fn detail_pad_mesh() -> egui::Mesh {
    // Official SteamOS Game Mode controller silhouette (`SVGIcon_BigPicture`,
    // `viewBox="0 0 256 256"` mapped to `[-1, 1]` inside the 24×24 CSS px icon box).
    let shell = [
        [-0.2850, -0.5201], [-0.3891, -0.5177], [-0.5617, -0.5028], [-0.6701, -0.4636],
        [-0.7680, -0.2444], [-0.8342, 0.0174], [-0.8717, 0.2418], [-0.8832, 0.3490],
        [-0.8739, 0.4306], [-0.8370, 0.5301], [-0.7535, 0.6237], [-0.6747, 0.6632],
        [-0.5932, 0.6740], [-0.5263, 0.6519], [-0.4827, 0.5964], [-0.4319, 0.5042],
        [-0.3774, 0.4003], [-0.3331, 0.3323], [-0.3031, 0.3108], [-0.2760, 0.3053],
        [-0.1240, 0.2995], [0.0000, 0.2995], [0.1240, 0.2995], [0.2760, 0.3053],
        [0.3031, 0.3108], [0.3331, 0.3323], [0.3774, 0.4003], [0.4319, 0.5042],
        [0.4827, 0.5964], [0.5263, 0.6519], [0.5932, 0.6740], [0.6747, 0.6632],
        [0.7535, 0.6237], [0.8370, 0.5301], [0.8739, 0.4306], [0.8832, 0.3490],
        [0.8717, 0.2418], [0.8342, 0.0174], [0.7680, -0.2444], [0.6701, -0.4636],
        [0.5617, -0.5028], [0.3891, -0.5177], [0.2850, -0.5201],
    ];
    let left_pad = detail_icon_circle::<16>(-0.4746, -0.2107, 0.2118);
    let right_pad = detail_icon_circle::<16>(0.4746, -0.2107, 0.2118);
    detail_fill_contours(&[&shell, &left_pad, &right_pad])
}

fn detail_icon_circle<const N: usize>(x: f32, y: f32, radius: f32) -> [[f32; 2]; N] {
    std::array::from_fn(|i| {
        let a = std::f32::consts::TAU * i as f32 / N as f32;
        let (sin, cos) = a.sin_cos();
        [x + radius * cos, y + radius * sin]
    })
}

fn detail_gear_mesh() -> egui::Mesh {
    let shell: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let (offset, radius) = [(-16.0, 0.75), (-9.5, 1.0), (9.5, 1.0), (16.0, 0.75)][i % 4];
        let a = (i / 4) as f32 * std::f32::consts::FRAC_PI_4 + offset * std::f32::consts::PI / 180.0;
        let (sin, cos) = a.sin_cos();
        [radius * cos, radius * sin]
    });
    let hub = detail_icon_circle::<16>(0.0, 0.0, 0.33);
    detail_fill_contours(&[&shell, &hub])
}

/// Tessellate these fixed, non-crossing contours once. The horizontal
/// sweeps pair edges by even/odd fill so idle icons need no opaque backing.
/// Frame paints only translate and tint the resulting mesh.
fn detail_fill_contours(contours: &[&[[f32; 2]]]) -> egui::Mesh {
    let mut rows: Vec<f32> = contours.iter().flat_map(|path| path.iter().map(|pt| pt[1])).collect();
    rows.sort_by(f32::total_cmp);
    rows.dedup_by(|a, b| (*a - *b).abs() < 1e-5);
    let mut mesh = egui::Mesh::default();
    let mut spans = Vec::new();
    for row in rows.windows(2) {
        let (y0, y1) = (row[0], row[1]);
        let mid = (y0 + y1) * 0.5;
        spans.clear();
        for path in contours {
            for (a, b) in path.iter().zip(path.iter().cycle().skip(1)) {
                if mid <= a[1].min(b[1]) || mid >= a[1].max(b[1]) {
                    continue;
                }
                let x_at = |y| a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]);
                spans.push((x_at(mid), x_at(y0), x_at(y1)));
            }
        }
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        for pair in spans.chunks_exact(2) {
            let [left, right] = [pair[0], pair[1]];
            let i = mesh.vertices.len() as u32;
            for (x, y) in [(left.1, y0), (right.1, y0), (left.2, y1), (right.2, y1)] {
                mesh.colored_vertex(pos2(x, y), Color32::WHITE);
            }
            mesh.add_triangle(i, i + 1, i + 2);
            mesh.add_triangle(i + 1, i + 3, i + 2);
        }
    }
    mesh
}

pub(super) const DETAIL_BODY_WASH_COLUMNS: usize = 6;
pub(super) type DetailWash = [Color32; DETAIL_BODY_WASH_COLUMNS];

pub(super) fn detail_sample_wash(image: &egui::ColorImage, hero: Rect) -> Option<DetailWash> {
    let [width, height] = image.size;
    if width == 0 || height == 0 || width.checked_mul(height)? != image.pixels.len() {
        return None;
    }
    let uv = detail_cover_uv(vec2(width as f32, height as f32), hero)?;
    let mut wash = [Color32::TRANSPARENT; DETAIL_BODY_WASH_COLUMNS];
    for (i, color) in wash.iter_mut().enumerate() {
        let center = i as f32 / (DETAIL_BODY_WASH_COLUMNS - 1) as f32;
        let left = (center - 0.22).max(0.0);
        let right = (center + 0.22).min(1.0);
        let mut channels = [0u32; 3];
        let mut count = 0;
        for iy in 0..6 {
            let fy = 0.54 + ((iy as f32 + 0.5) / 6.0) * 0.44;
            let y = ((uv.top() + uv.height() * fy).clamp(0.0, 1.0) * (height - 1) as f32).round()
                as usize;
            for ix in 0..8 {
                let fx = left + (right - left) * (ix as f32 + 0.5) / 8.0;
                let x = ((uv.left() + uv.width() * fx).clamp(0.0, 1.0) * (width - 1) as f32).round()
                    as usize;
                let pixel = image.pixels[y * width + x];
                if pixel.a() < 192 {
                    continue;
                }
                let [r, g, b, _] = pixel.to_srgba_unmultiplied();
                channels[0] += u32::from(r);
                channels[1] += u32::from(g);
                channels[2] += u32::from(b);
                count += 1;
            }
        }
        if count == 0 {
            return None;
        }
        let [r, g, b] = channels.map(|v| ((v + count / 2) / count) as u8);
        *color = Color32::from_rgb(r, g, b);
    }
    Some(wash)
}

pub(super) fn paint_detail_sampled_wash(
    p: &Painter,
    band: Rect,
    page_clip: Rect,
    wash: DetailWash,
) {
    let clip = band.intersect(page_clip).intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let mut mesh = egui::Mesh::default();
    let rows = [(0.0, 65), (0.42, 54), (0.84, 38), (1.0, 0)];
    for (fy, alpha) in rows {
        let y = band.top() + fy * band.height();
        for (i, color) in wash.iter().enumerate() {
            let x = band.left() + i as f32 / (DETAIL_BODY_WASH_COLUMNS - 1) as f32 * band.width();
            mesh.colored_vertex(
                pos2(x, y),
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha),
            );
        }
    }
    let stride = DETAIL_BODY_WASH_COLUMNS as u32;
    for y in 0..rows.len() as u32 - 1 {
        for x in 0..stride - 1 {
            let left = y * stride + x;
            let below = left + stride;
            mesh.add_triangle(left, left + 1, below);
            mesh.add_triangle(left + 1, below + 1, below);
        }
    }
    p.with_clip_rect(clip).add(egui::Shape::mesh(mesh));
}

/// BlurredFrame means the caller has already composited this frame's
/// background into the footer region. Raw hero art is not that background.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailFooterMaterial {
    Retained,
    // Headless supplies the composed frame; live Glow retains its safe path.
    BlurredFrame,
}

/// One Detail footer painter shared by desktop and headless; input prompts
/// are drawn after the material and never sampled into it.
pub(crate) fn paint_detail_footer_material(
    p: &Painter, bar: Rect, material: DetailFooterMaterial,
) {
    if !primitives::rect_is_finite(bar) { return; }
    let hairline = Rect::from_min_max(bar.min, pos2(bar.right(), (bar.top() + 1.0).min(bar.bottom())));
    if material == DetailFooterMaterial::Retained {
        p.rect_filled(bar, 0, SpPalette::BAR_TRANSLUCENT_BG);
        w::gradient(p, bar, Color32::from_rgba_unmultiplied(37, 40, 42, 192),
            Color32::from_rgba_unmultiplied(31, 34, 36, 192), false);
        primitives::sp_gradient_divider(p, hairline, SpPalette::FOOTER_TOP_HAIRLINE);
        return;
    }

    // D03: independent 1pt border, with .05 white from 25% through 75%.
    let peak = SpPalette::FOOTER_TOP_HAIRLINE;
    let edge = Color32::TRANSPARENT;
    let mut mesh = egui::Mesh::default();
    for (x, color) in [(0.0, edge), (0.25, peak), (0.75, peak), (1.0, edge)] {
        let left = hairline.left() + x * hairline.width();
        mesh.colored_vertex(pos2(left, hairline.top()), color);
        mesh.colored_vertex(pos2(left, hairline.bottom()), color);
    }
    for i in [0, 2, 4] {
        mesh.add_triangle(i, i + 2, i + 3);
        mesh.add_triangle(i, i + 3, i + 1);
    }
    p.add(mesh);
}

/// CPU adapter for an already-composed, opaque frame. The desktop renderer
/// cannot furnish one today; do not substitute a stale screenshot, upper
/// Hero texture, or full-window readback from within production draw().
// Used by the render-only harness, not the live egui backend.
pub(crate) fn compose_detail_footer_rgba(
    rgba: &mut [u8], w: usize, h: usize, bar: Rect, pixels_per_point: f32,
) -> bool {
    if !primitives::rect_is_finite(bar) || !pixels_per_point.is_finite() || pixels_per_point <= 0.0
        || w == 0 || h == 0 || w.checked_mul(h).and_then(|n| n.checked_mul(4)) != Some(rgba.len())
        || (bar.left() * pixels_per_point).abs() > 0.5
        || (bar.right() * pixels_per_point - w as f32).abs() > 0.5
        || (bar.bottom() * pixels_per_point - h as f32).abs() > 0.5
        || bar.top() < 0.0
    {
        return false;
    }
    let first_row = (bar.top() * pixels_per_point - 0.5).ceil() as usize;
    if first_row >= h { return false; }
    // Three separable box passes approximate the measured CSS blur(100px).
    let radius = (100.0 * pixels_per_point).round() as usize;
    soften_detail_footer_rgba(rgba, w, h, first_row, radius);
    true
}

fn soften_detail_footer_rgba(rgba: &mut [u8], w: usize, h: usize, first_row: usize, radius: usize) {
    if w == 0 || h == 0 || first_row >= h
        || w.checked_mul(h).and_then(|n| n.checked_mul(4)) != Some(rgba.len())
    {
        return;
    }
    let mut a: Vec<[u8; 3]> = rgba.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect();
    let mut b = vec![[0; 3]; a.len()];
    let radius = radius.min(256);
    for _ in 0..3 {
        box_pass(&a, &mut b, w, h, radius, false);
        box_pass(&b, &mut a, w, h, radius, true);
    }
    for (dest, src) in rgba[first_row * w * 4..].chunks_exact_mut(4).zip(&a[first_row * w..]) {
        for c in 0..3 {
            dest[c] = src[c] / 2;
        }
    }
}

fn box_pass(src: &[[u8; 3]], dst: &mut [[u8; 3]], w: usize, h: usize, r: usize, vertical: bool) {
    let (lines, len, line_stride, step) = if vertical { (w, h, 1, w) } else { (h, w, w, 1) };
    let divisor = (2 * r + 1) as i32;
    for line in 0..lines {
        let base = line * line_stride;
        let at = |position: usize| src[base + position.min(len - 1) * step];
        let mut sum = at(0).map(|c| c as i32 * (r + 1) as i32);
        for k in 1..=r {
            let p = at(k);
            for c in 0..3 {
                sum[c] += p[c] as i32;
            }
        }
        for k in 0..len {
            dst[base + k * step] = sum.map(|c| ((c + divisor / 2) / divisor) as u8);
            let add = at(k + r + 1);
            let remove = at(k.saturating_sub(r));
            for c in 0..3 {
                sum[c] += add[c] as i32 - remove[c] as i32;
            }
        }
    }
}

#[cfg(test)]
mod detail_material_tests {
    use super::*;

    #[test]
    fn w14b_family_evidence_retains_both_labels_without_squeeze_at_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let source = "Borrowed copy";
        let occupancy = "In use by another owner";
        for scale in [1.0, 1.42, 1.8] {
            for stacked in [false, true] {
                let mut row = Rect::NOTHING;
                let mut expected_clip = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let font = w::font(16.0 * scale);
                    let sw = paint::text_width(ui.painter(), source, font.clone());
                    let ow = paint::text_width(ui.painter(), occupancy, font);
                    let width = if stacked { sw.max(ow) + 4.0 * scale } else { sw + 3.0 * ow + 30.0 * scale };
                    row = Rect::from_min_size(pos2(20.0, 50.0), vec2(width, 48.0 * scale));
                    let painter = ui.painter().with_clip_rect(row);
                    expected_clip = painter.clip_rect().intersect(row);
                    paint_detail_family_evidence(&painter, row, source, occupancy, scale);
                });
                textures.finish(&mut out);
                let centers: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == source || text.galley.job.text == occupancy => {
                        assert_eq!(shape.clip_rect, expected_clip);
                        Some((text.galley.job.text.clone(), text.visual_bounding_rect().center()))
                    }
                    _ => None,
                }).collect();
                assert_eq!(centers.len(), 2, "both actual evidence labels must remain visible");
                let left = centers.iter().find(|(label, _)| label == source).unwrap().1;
                let right = centers.iter().find(|(label, _)| label == occupancy).unwrap().1;
                assert!(row.contains(left) && row.contains(right));
                if stacked { assert!(right.y - left.y > 8.0 * scale); }
                else { assert!(right.x > left.x && (right.y - left.y).abs() < 1.0 * scale); }
            }
        }
    }

    #[test]
    fn qa113_detail_veil_uses_art_viewport_not_control_zoom() {
        let hero = Rect::from_min_size(pos2(0.0, -25.0), vec2(1920.0, 536.0));
        let requested = Rect::from_min_size(hero.min, vec2(hero.width(), 135.0));
        for (sharp, height) in [(true, 106.5_f32), (false, 135.0)] {
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(Default::default(), |ui| {
                paint_detail_hero_veil(ui.painter(), hero, requested, sharp);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            let mesh = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Mesh(m) => Some(m), _ => None,
            }).expect("one veil mesh");
            assert_eq!(mesh.vertices[0].pos, hero.min);
            assert!((mesh.vertices[2].pos.y - hero.top() - height).abs() < 0.25);
        }
    }

    #[test]
    fn r54_detail_veil_is_zoom_independent_and_preserves_full_fade_under_clip() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let hero = Rect::from_min_size(pos2(0.0, -30.0), vec2(1920.0, 536.0));
        let ancestor = Rect::from_min_max(pos2(100.0, 20.0), pos2(1800.0, 600.0));
        for height in [56.25, 75.0, 97.5, 135.0, 150.0] {
            let request = Rect::from_min_size(hero.min, vec2(hero.width(), height));
            let mut expected_clip = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(ancestor);
                expected_clip = p.clip_rect().intersect(hero);
                paint_detail_hero_veil(&p, hero, request, true);
            });
            textures.finish(&mut out);
            let meshes: Vec<_> = out.shapes.iter().filter_map(|item| match &item.shape {
                egui::Shape::Mesh(mesh) => Some((item.clip_rect, mesh)), _ => None,
            }).collect();
            assert_eq!(meshes.len(), 1, "no duplicate or viewport-fixed veil");
            let (clip, mesh) = meshes[0];
            assert_eq!(clip, expected_clip);
            assert_eq!(mesh.vertices[0].pos, hero.min);
            assert!((mesh.vertices[2].pos.y - hero.top() - 106.5).abs() < 0.25);
            assert_eq!(mesh.vertices[0].color, SpPalette::BAR_TRANSLUCENT_BG);
            assert_eq!(mesh.vertices[2].color, Color32::TRANSPARENT);
        }
        // If the fade has fully scrolled out, no invisible overlay mesh is needed.
        let hidden = hero.translate(vec2(0.0, -150.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_detail_hero_veil(ui.painter(), hidden, hidden, true);
        });
        textures.finish(&mut out);
        assert!(!out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Mesh(_))));
    }

    fn friends_test_text() -> DetailFriendSectionText<'static> {
        DetailFriendSectionText { friends: "Test friend list",
            playing_now: "Test active list", in_game: "Test in game" }
    }

    fn friends_test_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_medium(18.0).family, w::font_bold(18.0).family] {
            fonts.families.entry(family).or_insert_with(|| fallback.clone());
        }
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn unbound_detail_friends_hide_section_without_inventing_rows_or_assets() {
        let ctx = friends_test_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_max(Pos2::ZERO, pos2(620.0, 450.0));
        let bounds = Rect::from_min_size(pos2(20.0, 50.0), vec2(580.0, 1.0));
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let height = paint_detail_activity_friends::<()>(
                ui.painter(), bounds, view, &[], friends_test_text(), 1.0,
                |_, _| panic!("absent rows must not resolve assets"),
            );
            assert_eq!(height, 0.0);
        });
        textures.finish(&mut frame);
        let text: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        }).collect();
        assert!(text.is_empty());
        assert!(!frame.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Mesh(_))));
        assert!(!frame.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_10.gamma_multiply(0.20))));
    }

    #[test]
    fn shared_detail_friends_paint_only_supplied_rows_and_proven_status() {
        let ctx = friends_test_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_max(Pos2::ZERO, pos2(620.0, 450.0));
        let bounds = Rect::from_min_size(pos2(20.0, 50.0), vec2(580.0, 1.0));
        let texture = egui::TextureId::User(42);
        let rows = [
            DetailFriendCard { name: "Test row active", in_game_now: true, avatar: Some(texture) },
            DetailFriendCard { name: "Test row unknown", in_game_now: false, avatar: None },
        ];
        let mut resolved = 0;
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let height = paint_detail_activity_friends(
                ui.painter(), bounds, view, &rows, friends_test_text(), 1.0,
                |id, _| {
                    resolved += 1;
                    Some(egui::load::SizedTexture { id: *id, size: vec2(96.0, 48.0) })
                },
            );
            assert_eq!(height, 144.0);
        });
        textures.finish(&mut frame);
        assert_eq!(resolved, 1);
        let text: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        }).collect();
        assert!(text.contains(&"Test friend list"));
        assert!(text.contains(&"Test row active") && text.contains(&"Test row unknown"));
        assert_eq!(text.iter().filter(|label| **label == "Test in game").count(), 1);
        assert!(!text.contains(&"TEST ACTIVE LIST"));
        let mesh = frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Mesh(mesh) if mesh.texture_id == texture => Some(mesh),
            _ => None,
        }).expect("only the explicitly resolved avatar should draw");
        assert!(mesh.vertices.iter().all(|v| (0.25..=0.75).contains(&v.uv.x)));
    }

    #[test]
    fn w44_compact_running_detail_retains_disjoint_action_targets() {
        let eps = 0.01;
        let min = paint::MIN_HIT_TARGET_PX;
        for width in [128.0_f32, 245.0, 320.0, 400.0, 520.0, 1920.0] {
            for scale in [1.0_f32, 1.42, 1.5, 1.8] {
                let vp = Rect::from_min_size(Pos2::ZERO, vec2(width, 740.0));
                let golden = detail_hero_layout_golden(vp, 40.0, 40.0, false, true, scale, 1.0);
                let compact = detail_hero_layout_scoped(vp, 40.0, 40.0, false, true, scale, false, false);
                let native = detail_hero_layout_scoped(vp, 40.0, 40.0, false, true, scale, true, false);
                for (variant, layout) in [("golden", golden), ("compact", compact), ("native", native)] {
                    let [Some(controller), Some(gear), None] = layout.icon_btn_rects else {
                        panic!("expected game controls in {variant} at {width}/{scale}");
                    };
                    let stop = layout.stop_btn_rect.expect("running uses a separate Stop");
                    let ordered = [layout.play_btn_rect, stop, controller, gear];
                    let body = layout.action_row_rect.expand(eps);
                    for (i, &target) in ordered.iter().enumerate() {
                        assert!(target.is_positive() && body.contains_rect(target),
                            "{variant} at {width}/{scale}: slot {i} outside action strip: {target:?}");
                        assert!(target.width() >= min - eps && target.height() >= min - eps,
                            "{variant} at {width}/{scale}: undersized slot {i}: {target:?}");
                        for (j, &other) in ordered.iter().enumerate().skip(i + 1) {
                            assert!(!target.intersect(other).is_positive(),
                                "{variant} at {width}/{scale}: slots {i} and {j} intersect: {ordered:?}");
                        }
                    }

                    // Canonical order is left-to-right within a row and top-to-bottom
                    // across rows. Check the whole previous row's bottom, not just
                    // its last square: the CTA can stand taller than its peers.
                    let mut rows = 1;
                    let mut row_bottom = ordered[0].bottom();
                    for pair in ordered.windows(2) {
                        let (previous, next) = (pair[0], pair[1]);
                        if (previous.center().y - next.center().y).abs() <= eps {
                            assert!(previous.right() <= next.left() + eps,
                                "{variant} at {width}/{scale}: reversed row order: {ordered:?}");
                            row_bottom = row_bottom.max(next.bottom());
                        } else {
                            assert!(row_bottom <= next.top() + eps,
                                "{variant} at {width}/{scale}: reversed wrap order: {ordered:?}");
                            rows += 1;
                            row_bottom = next.bottom();
                        }
                    }
                    if width >= 245.0 {
                        assert_eq!(rows, 1, "{variant} at {width}/{scale}: wide strip must stay horizontal");
                    } else {
                        assert!(rows > 1, "{variant} at {width}/{scale}: narrow strip must wrap");
                    }
                }
            }
        }
    }

    #[test]
    fn w52_standard_auto_root_scale_raises_only_exact_physical_reference_with_live_stamp() {
        for ppp in [1.0, 2.0] {
            let screen=Rect::from_min_size(pos2(23.0,17.0),vec2(1920.0/ppp,1080.0/ppp));
            let view=Rect::from_min_max(pos2(screen.left(),screen.top()+56.8/ppp),
                pos2(screen.right(),screen.bottom()-59.0/ppp));
            let old=1.38/ppp;
            let root=1.42/ppp;
            let selected=standard_auto_root_scale(screen,view,ppp,true,true,Some(root)).unwrap();
            assert!((selected-root).abs()<0.001 && selected>old);
            let header=reserved_root_top(screen,view,Some(selected)).unwrap();
            let layout=detail_hero_layout_golden(view,view.top(),header,false,false,selected,ppp);
            assert!(((layout.hero_rect.bottom()-screen.top())*ppp-497.71).abs()<0.05);
            assert!((layout.play_btn_rect.height()*ppp-68.16).abs()<0.05);
            let gear=layout.icon_btn_rects[1].unwrap();
            assert!((gear.width()*ppp-68.16).abs()<0.05);
            assert!(gear.contains(gear.center()) && !gear.contains(gear.right_center()+vec2(1.0/ppp,0.0)));
            let scrolled=detail_hero_layout_golden(view,view.top()-23.0/ppp,header,false,false,selected,ppp);
            assert!(((layout.play_btn_rect.top()-scrolled.play_btn_rect.top())*ppp-23.0).abs()<0.05);
            for (standard,auto,stamp) in [(true,false,Some(root)),(false,true,Some(root)),
                (true,true,None),(true,true,Some(old)),(true,true,Some(f32::NAN))] {
                assert!(standard_auto_root_scale(screen,view,ppp,standard,auto,stamp).is_none());
            }
            let narrow=Rect::from_min_max(view.min,pos2(view.right()-50.0/ppp,view.bottom()));
            let shifted=view.translate(vec2(2.0/ppp,0.0));
            let cropped=Rect::from_min_size(view.min,vec2(view.width(),450.0/ppp));
            for v in [narrow,shifted,cropped] {
                assert!(standard_auto_root_scale(screen,v,ppp,true,true,Some(root)).is_none());
            }
            assert!((detail_reference_scale(screen,view,old,ppp,true)-old).abs()<0.001);
            assert!(reserved_root_top(screen,view,None).is_none());
        }
    }


    #[test]
    fn w52_golden_detail_physical_floor_and_narrow_wrap_are_density_invariant() {
        let min=paint::MIN_HIT_TARGET_PX;
        for invalid in [0.0,-1.0,f32::NAN,f32::INFINITY,f32::MIN_POSITIVE] {
            assert_eq!(golden_action_hit_floor(invalid),min);
        }
        assert_eq!(golden_action_hit_floor(1.0),min);
        assert_eq!(golden_action_hit_floor(2.0),min/2.0);
        for width in [104.0,136.0,172.0,192.0,320.0,1920.0] {
            for running in [false,true] {
                let base_view=Rect::from_min_size(pos2(0.0,56.8),vec2(width,680.0));
                let base=detail_hero_layout_golden(base_view,base_view.top(),56.8,false,running,1.42,1.0);
                let base_targets=[Some(base.play_btn_rect),base.stop_btn_rect,base.icon_btn_rects[0],base.icon_btn_rects[1]];
                for ppp in [1.0,1.42,2.0] {
                    let view=Rect::from_min_size(pos2(0.0,56.8/ppp),vec2(width/ppp,680.0/ppp));
                    let layout=detail_hero_layout_golden(view,view.top(),56.8/ppp,false,running,1.42/ppp,ppp);
                    assert!((layout.action_hit_floor*ppp-min).abs()<0.01);
                    let targets=[Some(layout.play_btn_rect),layout.stop_btn_rect,layout.icon_btn_rects[0],layout.icon_btn_rects[1]];
                    for (i,(target,reference)) in targets.into_iter().flatten().zip(base_targets.into_iter().flatten()).enumerate() {
                        for (a,b) in [(target.left()*ppp,reference.left()),(target.top()*ppp,reference.top()),
                            (target.width()*ppp,reference.width()),(target.height()*ppp,reference.height())] {
                            assert!((a-b).abs()<0.05, "width={width} ppp={ppp} target={i}, {a} != {b}");
                        }
                        assert!(target.width()*ppp>=min-0.01 && target.height()*ppp>=min-0.01);
                        assert!(layout.action_row_rect.expand(0.01).contains_rect(target));
                        assert!(!target.intersect(layout.stats_rect).is_positive());
                        assert!(targets.into_iter().flatten().skip(i+1).all(|other| !target.intersect(other).is_positive()));
                    }
                    // The independent compact/Aurora geometry never borrows
                    // the reference rail's physical floor.
                    let generic=detail_hero_layout_scoped(view,view.top(),56.8/ppp,false,running,1.42/ppp,true,false);
                    assert_eq!(generic.action_hit_floor,min);
                }
            }
        }
    }

    #[test]
    fn w52_manual_detail_floor_and_compact_scrolling_use_the_painted_faces() {
        for ppp in [1.0, 1.42, 2.0] {
            let view = Rect::from_min_size(pos2(0.0, 48.0 / ppp), vec2(240.0, 560.0) / ppp);
            for scale in [0.60, 2.07] {
                let s = scale / ppp;
                let golden = |top| detail_hero_layout_golden(view, top, view.top(), false, true, s, ppp);
                let compact = |top| detail_hero_layout_scoped(view, top, view.top(), false, true, s, false, false);
                let dy = 31.0 / ppp;
                for (at_top, scrolled) in [
                    (golden(view.top()), golden(view.top() - dy)),
                    (compact(view.top()), compact(view.top() - dy)),
                ] {
                    let faces = |l: GameDetailHeroLayout| [
                        Some(l.play_btn_rect), l.stop_btn_rect, l.icon_btn_rects[0], l.icon_btn_rects[1],
                    ].map(Option::unwrap);
                    let before = faces(at_top);
                    for (i, (face, moved)) in before.into_iter().zip(faces(scrolled)).enumerate() {
                        assert!(at_top.action_row_rect.expand(0.01).contains_rect(face));
                        assert!(face.left() >= view.left() && face.right() <= view.right() + 0.01);
                        assert!(face.width() * ppp >= paint::MIN_HIT_TARGET_PX - 0.01);
                        assert!(face.height() * ppp >= paint::MIN_HIT_TARGET_PX - 0.01);
                        assert!(before[i + 1..].iter().all(|r| !face.intersect(*r).is_positive()));
                        assert!((moved.center() - face.center() + vec2(0.0, dy)).length() < 0.01);
                    }
                }
            }
        }
    }

    #[test]
    fn w89_detail_reference_scale_and_golden_layout_eliminate_double_inflation() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        // Standard Odin 3 launcher (ppp=1.0, incoming inflated scale=1.8) caps to 1.42x.
        let s = detail_reference_scale(screen, view, 1.8, 1.0, true);
        assert!((s - 1.42).abs() < 1e-4);
        // Non-standard (accessibility zoom != 100%, high-contrast, AuroraDefault) preserves scale.
        assert_eq!(detail_reference_scale(screen, view, 1.8, 1.0, false), 1.8);
        // Headless CSS-space viewport (1353.5x761.5 @ ppp=1.42, scale=1.0) never enlarges.
        let css_screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        assert_eq!(detail_reference_scale(css_screen, css_screen, 1.0, 1.42, true), 1.0);

        let header = 40.0 * s;
        let layout = detail_hero_layout_golden(view, header, header, false, false, s, 1.0);
        // Hero bottom seam hits y=498px (350.5 * 1.42 = 497.71), not inflated y=536px.
        assert!((layout.hero_rect.bottom() - 497.71).abs() < 0.5);
        // Play CTA hits 298x68px at y=520..589 (not 392x89 at y=566).
        assert!((layout.play_btn_rect.width() - 298.2).abs() < 0.5);
        assert!((layout.play_btn_rect.height() - 68.16).abs() < 0.5);
        assert!((layout.play_btn_rect.top() - 520.43).abs() < 0.5);
        // Controller & Gear squares hit 68x68px aligned on the same action row.
        let [Some(ctrl), Some(gear), None] = layout.icon_btn_rects else { panic!("two icons"); };
        assert!((ctrl.width() - 68.16).abs() < 0.5 && (ctrl.height() - 68.16).abs() < 0.5);
        assert!((gear.width() - 68.16).abs() < 0.5 && (gear.height() - 68.16).abs() < 0.5);
        assert!((ctrl.center().y - layout.play_btn_rect.center().y).abs() < 0.1);
        assert!((gear.left() - ctrl.right() - 14.2).abs() < 0.5);
    }

    #[test]
    fn w91_snap_fractional_dpr_rect_quantizes_142_action_faces_without_changing_1x() {
        let play = Rect::from_min_size(pos2(38.0, 366.5), vec2(210.0, 48.0));
        let ctrl = Rect::from_min_size(pos2(1209.5, 366.5), vec2(48.0, 48.0));
        let gear = Rect::from_min_size(pos2(1267.5, 366.5), vec2(48.0, 48.0));

        // At 1.0x DPR, exact logical geometry is preserved unchanged.
        let frac_1x = Rect::from_min_size(pos2(54.0, 566.6), vec2(399.6, 90.9));
        assert_eq!(snap_fractional_dpr_rect(frac_1x, 1.0), frac_1x);
        assert_eq!(snap_fractional_dpr_rect(play, 1.0), play);

        // At SteamOS 1080p DPR=1.42, Play/Ctrl/Gear quantize cleanly to 298x68 and 68x68 px.
        let dpr = 1.42;
        for (src, exp_min, exp_size) in [
            (play, (54.0, 521.0), (298.0, 68.0)),
            (ctrl, (1718.0, 521.0), (68.0, 68.0)),
            (gear, (1800.0, 521.0), (68.0, 68.0)),
        ] {
            let snapped = snap_fractional_dpr_rect(src, dpr);
            assert!((snapped.left() * dpr - exp_min.0).abs() < 1e-3);
            assert!((snapped.top() * dpr - exp_min.1).abs() < 1e-3);
            assert!((snapped.width() * dpr - exp_size.0).abs() < 1e-3);
            assert!((snapped.height() * dpr - exp_size.1).abs() < 1e-3);
        }

        // Refined Controller & Gear silhouettes remain valid, bounded meshes.
        let pad = detail_pad_mesh();
        let cog = detail_gear_mesh();
        assert!(pad.is_valid() && !pad.vertices.is_empty() && pad.indices.len() < 1200);
        assert!(cog.is_valid() && !cog.vertices.is_empty() && cog.indices.len() < 1200);
    }

    #[test]
    fn w92_detail_panel_snap_and_play_triangle_match_steamos_142_geometry() {
        // 1. Fractional DPR panel snap preserves 1.0x identically and snaps
        //    [38, 606.5, 1277.5, 72] @ 1.42x to exact physical x=54..1868, y=861..964.
        let panel = Rect::from_min_size(pos2(38.0, 606.5), vec2(1277.5, 72.0));
        assert_eq!(snap_fractional_dpr_panel_rect(panel, 1.0), panel);
        let dpr = 1.42;
        let snapped = snap_fractional_dpr_panel_rect(panel, dpr);
        assert!((snapped.left() * dpr - 54.0).abs() < 1e-3);
        assert!((snapped.right() * dpr - 1868.0).abs() < 1e-3);
        assert!((snapped.top() * dpr - 861.0).abs() < 1e-3);
        assert!((snapped.bottom() * dpr - 964.0).abs() < 1e-3);

        // 2. Official SteamOS Play rounded triangle has 15 finite convex vertices inside its 24×24 SVG slot.
        let pts = detail_play_triangle_points(54.0, 378.5, 24.0);
        assert_eq!(pts.len(), 15);
        assert!(pts.iter().all(|p| p.x.is_finite() && p.y.is_finite()
            && (54.0..=78.0).contains(&p.x) && (378.5..=402.5).contains(&p.y)));
    }

    #[test]
    fn detail_logo_contain_snaps_origin_and_size_once_across_dpi_and_anchors() {
        let slot = Rect::from_min_size(pos2(25.25, 89.5), vec2(436.0, 245.5));
        let source = vec2(640.0, 360.0);
        for dpr in [1.0, 1.42, 2.0] {
            let center = detail_logo_draw_rect(slot, source, Align2::CENTER_CENTER, dpr).unwrap();
            let bottom = detail_logo_draw_rect(slot, source, Align2::LEFT_BOTTOM, dpr).unwrap();
            let scaled = center.size() * dpr;
            assert!((scaled.x - scaled.x.round()).abs() < 0.0001);
            assert!((scaled.y - scaled.y.round()).abs() < 0.0001);
            assert!(((bottom.size() - center.size()) * dpr).length() < 0.0001);
            assert!((bottom.left() - slot.left()).abs() * dpr <= 0.5);
            assert!((bottom.bottom() - slot.bottom()).abs() * dpr <= 1.0);
        }
        assert!(detail_logo_draw_rect(slot, egui::Vec2::ZERO, Align2::CENTER_CENTER, 1.42).is_none());
        assert!(detail_logo_draw_rect(slot, source, Align2::CENTER_CENTER, f32::NAN).is_none());
    }

    #[test]
    fn w120_detail_playbar_material_has_glow_fallback_and_high_contrast_endpoints() {
        let inline = DetailPlayBarSurface::Inline;
        let glass = DetailPlayBarSurface::Sticky { blurred: true, high_contrast: false };
        let solid = DetailPlayBarSurface::Sticky { blurred: false, high_contrast: false };
        let high_contrast = DetailPlayBarSurface::Sticky { blurred: false, high_contrast: true };
        assert_eq!(detail_playbar_inks(0.0, glass), (Color32::TRANSPARENT, [Color32::TRANSPARENT; 4]));
        assert_eq!(detail_playbar_inks(0.0, inline).1[1].a(), 26);
        assert_eq!(detail_playbar_inks(0.5, glass).0.a(), 90);
        assert_eq!(detail_playbar_inks(1.0, glass).0.a(), 179);
        assert_eq!(detail_playbar_inks(1.0, solid).0.a(), 245);
        assert_eq!(detail_playbar_inks(1.0, solid).1[2].a(), 209);
        assert_eq!(detail_playbar_inks(1.0, high_contrast), (Color32::BLACK, [Color32::TRANSPARENT; 4]));
    }

    #[test]
    fn w52_news_wrapped_label_keeps_reading_and_action_disjoint_at_all_scales() {
        let ctx=friends_test_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view=Rect::from_min_size(Pos2::ZERO,vec2(960.0,740.0));
        let title="LongUnbrokenMultilingualHeadline Español Русский 中文 ".repeat(12);
        let hint="Open";
        for s in [1.0,1.25,1.42,1.5] {
            let mut frame=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui| {
                let base=Rect::from_min_size(pos2(40.0,60.0),vec2(240.0,44.0*s));
                let short=detail_news_label_layout(ui.painter(),base,"News",hint,s);
                assert_eq!(short.card,short.action);
                assert!(short.reading.is_none());
                let row=detail_news_label_layout(ui.painter(),base,&title,hint,s);
                let reading=row.reading.expect("long title has a passive reading area");
                assert!(row.title.rows.len()>1 && !row.title.elided && !row.hint.elided);
                assert_eq!(row.title.text(),title.as_str());
                assert_eq!(row.hint.text(),hint);
                assert_eq!(reading.bottom(),row.action.top());
                assert!(row.card.contains_rect(reading) && row.card.contains_rect(row.action));
                assert!(reading.expand(0.5).contains_rect(row.title.rect.translate(row.title_at.to_vec2())));
                assert!(row.action.expand(0.5).contains_rect(row.hint.rect.translate(row.hint_at.to_vec2())));
                assert!(detail_news_visible_hit(row.action,row.action));
                let cropped=Rect::from_min_max(row.action.min+vec2(0.0,1.0),row.action.max);
                assert!(!detail_news_visible_hit(row.action,cropped));
                assert!(!detail_news_visible_hit(row.action,Rect::NOTHING));
                paint_detail_news_label_row(ui.painter(),&row,view,true,1.0);
            });
            textures.finish(&mut frame);
        }
    }

    #[test]
    fn detail_glass_keeps_viewport_coordinates_under_activity_clips() {
        let viewport = Rect::from_min_size(pos2(20.0, 40.0), vec2(960.0, 540.0));
        let clips = [
            viewport.shrink(4.0),
            Rect::from_min_max(pos2(20.0, 210.0), pos2(980.0, 520.0)),
        ];
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            for clip in clips {
                paint_detail_canvas(&ui.painter().with_clip_rect(clip), viewport);
            }
            paint_detail_canvas(ui.painter(), Rect::NOTHING);
        });
        textures.finish(&mut out);
        let meshes: Vec<_> = out.shapes.iter().filter_map(|shape| {
            let egui::Shape::Mesh(mesh) = &shape.shape else { return None; };
            (mesh.vertices.len() == 17 * 17).then_some((shape.clip_rect, mesh))
        }).collect();
        assert_eq!(meshes.len(), 2);
        assert_eq!([meshes[0].0, meshes[1].0], clips);
        let vertices = &meshes[0].1.vertices;
        assert_eq!(vertices, &meshes[1].1.vertices);
        assert_eq!(vertices.first().unwrap().pos, viewport.min);
        assert_eq!(vertices.last().unwrap().pos, viewport.max);
        let near_center = vertices[6 * 17 + 7].color;
        let far_corner = vertices.last().unwrap().color;
        assert!(near_center.r() > far_corner.r() && near_center.b() > far_corner.b());
    }

    #[test]
    fn shared_hero_and_reflection_keep_pair_order_and_scroll_clip() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_max(Pos2::ZERO, pos2(192.0, 108.0));
        let owner = Rect::from_min_max(pos2(8.0, 12.0), pos2(184.0, 92.0));
        let sharp_id = egui::TextureId::User(55);
        let blur_id = egui::TextureId::User(77);
        let tint = Color32::WHITE.gamma_multiply(0.20);
        for (top, blur, ids) in [
            (0.0, Some(blur_id), vec![blur_id, sharp_id, blur_id]),
            (-55.0, Some(blur_id), vec![blur_id]),
            (0.0, Some(sharp_id), vec![sharp_id]),
            (0.0, None, vec![sharp_id]),
        ] {
            let hero = Rect::from_min_size(pos2(0.0, top), vec2(192.0, 51.0));
            let mut frame = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport), ..Default::default()
            }, |ui| {
                let p = ui.painter().with_clip_rect(owner);
                let sharp = egui::load::SizedTexture { id: sharp_id, size: vec2(640.0, 360.0) };
                let pair = paint_detail_hero_art(&p, hero, viewport, sharp, blur);
                paint_detail_reflected_body(&p, hero, viewport, pair);
            });
            textures.finish(&mut frame);
            let meshes: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if [sharp_id, blur_id].contains(&mesh.texture_id) =>
                    Some((shape.clip_rect, mesh)),
                _ => None,
            }).collect();
            assert_eq!(meshes.iter().map(|(_, m)| m.texture_id).collect::<Vec<_>>(), ids);
            if blur == Some(blur_id) {
                let (clip, mesh) = meshes.last().unwrap();
                let dest = detail_blur_reflection_rect(hero).unwrap();
                assert_eq!(mesh.vertices[0].pos.y, hero.bottom());
                assert_eq!(mesh.vertices[0].uv.y, 1.0);
                assert_eq!(mesh.vertices[2].uv.y, 0.0);
                assert_eq!(mesh.vertices[0].color, tint);
                assert_eq!(mesh.vertices[2].color, Color32::TRANSPARENT);
                assert_eq!(*clip, owner.intersect(dest));
            }
        }
    }

    #[test]
    fn shared_body_material_uses_reflection_then_body_tint() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_max(Pos2::ZERO, pos2(192.0, 108.0));
        let hero = Rect::from_min_max(Pos2::ZERO, pos2(192.0, 51.0));
        let owner = Rect::from_min_max(pos2(8.0, 62.0), pos2(184.0, 92.0));
        let art = egui::TextureId::User(7);
        let tint = Color32::from_rgba_unmultiplied(14, 20, 27, 64);
        for blur in [None, Some(art)] {
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(owner);
                paint_detail_reflected_body(&p, hero, viewport, blur);
            });
            textures.finish(&mut frame);
            let underlay = frame.shapes.iter().position(|shape| {
                matches!(&shape.shape, egui::Shape::Mesh(mesh) if mesh.texture_id == art)
            });
            let wash = frame.shapes.iter().position(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == tint)
            }).expect("valid body always paints its foreground tint");
            assert_eq!(frame.shapes[wash].clip_rect, owner);
            if blur.is_some() {
                let underlay = underlay.expect("real reflection contributes a mesh");
                assert!(underlay < wash);
                assert_eq!(frame.shapes[underlay].clip_rect, owner);
            } else {
                assert!(underlay.is_none());
            }
        }
    }

    #[test]
    fn shared_footer_modes_never_dim_the_composed_backdrop_twice() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(192.0, 108.0));
        let bar = Rect::from_min_max(pos2(0.0, 80.0), screen.max);
        for (material, expected_vertices) in [
            (DetailFooterMaterial::Retained, 6),
            (DetailFooterMaterial::BlurredFrame, 8),
        ] {
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_detail_footer_material(&ui.painter().with_clip_rect(bar), bar, material);
            });
            textures.finish(&mut frame);
            assert_eq!(frame.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == SpPalette::BAR_TRANSLUCENT_BG)
            }), material == DetailFooterMaterial::Retained);
            let border = frame.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if mesh.vertices.len() == expected_vertices => {
                    assert_eq!(shape.clip_rect, bar);
                    Some(mesh)
                }
                _ => None,
            }).expect("the selected material draws its independent hairline");
            assert!(border.vertices.iter().all(|v| (bar.top()..=bar.top()+1.0).contains(&v.pos.y)));
        }
    }

    #[test]
    fn footer_composition_rejects_nonmatching_frame_geometry_without_mutation() {
        let size = [15, 15];
        let mut frame = [100, 120, 140, 255].repeat(size[0] * size[1]);
        let original = frame.clone();
        let bar = Rect::from_min_max(pos2(0.0, 10.0), pos2(15.0, 15.0));
        for (bounds, dpr) in [(bar.translate(vec2(1.0, 0.0)), 1.0), (bar, 2.0), (bar, f32::NAN)] {
            assert!(!compose_detail_footer_rgba(&mut frame, size[0], size[1], bounds, dpr));
            assert_eq!(frame, original);
        }
        assert!(compose_detail_footer_rgba(&mut frame, size[0], size[1], bar, 1.0));
        assert_eq!(&frame[..600], &original[..600]);
        assert_eq!(&frame[600..604], &[50, 60, 70, 255]);
    }

    #[test]
    fn footer_reads_the_preceding_frame_and_only_changes_the_reserved_rows() {
        let (w, h, y) = (15, 15, 10);
        let mut baseline = vec![100, 120, 140, 255].repeat(w * h);
        let original = baseline.clone();
        soften_detail_footer_rgba(&mut baseline, w, h, y, 3);
        assert_eq!(&baseline[..y * w * 4], &original[..y * w * 4]);
        assert_eq!(&baseline[y * w * 4..][..4], &[50, 60, 70, 255]);
        let mut changed = original;
        for row in 6..y {
            for col in 4..=10 {
                changed[(row * w + col) * 4] = 255;
            }
        }
        soften_detail_footer_rgba(&mut changed, w, h, y, 3);
        assert!(changed[(y * w + 7) * 4] > baseline[(y * w + 7) * 4]);
        assert_eq!(changed[(y * w + 7) * 4 + 3], 255);
    }
}

#[cfg(test)]
#[test]
fn m55q_detail_long_link_reflow_keeps_action_and_successor_paint_disjoint() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    // 1.42x reference and 150% text scale composed into the incoming page scale.
    let view = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 760.0));
    for scale in [1.42_f32, 1.42*1.5] {
        for width in [148.5_f32, 280.5, 540.5] {
            let first = format!("Synthetic link https://example.invalid/{}", "verylongnonbreakingpath".repeat(20));
            for crop in [false, true] {
                let mut out = ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()}, |ui| {
                    let base=Rect::from_min_size(pos2(25.25,30.0),vec2(width,44.0*scale));
                    let row=detail_news_label_layout(ui.painter(),base,&first,"Open",scale);
                    let reading=row.reading.expect("long link must have a reading body");
                    assert_eq!(row.title.text(),first.as_str());
                    assert!(!row.title.elided && row.title.rows.len()>2);
                    assert!(reading.expand(0.5).contains_rect(row.title.rect.translate(row.title_at.to_vec2())));
                    assert_eq!(row.action.top(),reading.bottom());
                    assert!(row.action.expand(0.5).contains_rect(row.hint.rect.translate(row.hint_at.to_vec2())));
                    let next = detail_news_label_layout(ui.painter(),
                        Rect::from_min_size(pos2(base.left(),row.card.bottom()+12.0*scale),vec2(width,44.0*scale)),
                        "Next","Open",scale);
                    assert!(next.card.top()>row.action.bottom());
                    let clip=if crop { Rect::from_min_max(pos2(row.action.left(),row.action.top()+1.0),next.card.max) }
                        else { Rect::from_min_max(pos2(row.action.left(),row.action.top()),next.card.max) };
                    assert_eq!(detail_news_visible_hit(row.action,clip),!crop);
                    assert!(detail_news_visible_hit(next.action,clip));
                    // Move the same natural row sequence into the real visible
                    // band, without recomputing/folding its reading height.
                    let dy=100.0-row.action.top();
                    let scrolled = detail_news_label_layout(ui.painter(),base.translate(vec2(0.0,dy)),&first,"Open",scale);
                    let following=detail_news_label_layout(ui.painter(),
                        Rect::from_min_size(pos2(base.left(),scrolled.card.bottom()+12.0*scale),vec2(width,44.0*scale)),
                        "Next","Open",scale);
                    let visible=Rect::from_min_max(pos2(scrolled.action.left()-1.0,scrolled.action.top()+if crop {1.0} else {-1.0}),following.card.max+vec2(1.0,1.0)).intersect(view);
                    assert_eq!(detail_news_visible_hit(scrolled.action,visible),!crop);
                    assert!(detail_news_visible_hit(following.action,visible));
                    // The fully scrolled-in successor remains actionable even flush
                    // with the clip. Losing a single representable edge is a crop.
                    let r = following.action;
                    assert!(visible.contains_rect(r));
                    assert!(detail_news_visible_hit(r, visible.intersect(r)));
                    for cut in [
                        Rect::from_min_max(pos2(r.left().next_up(), r.top()), r.max),
                        Rect::from_min_max(pos2(r.left(), r.top().next_up()), r.max),
                        Rect::from_min_max(r.min, pos2(r.right().next_down(), r.bottom())),
                        Rect::from_min_max(r.min, pos2(r.right(), r.bottom().next_down())),
                    ] {
                        assert!(!detail_news_visible_hit(r, visible.intersect(cut)));
                    }
                    paint_detail_news_label_row(ui.painter(),&scrolled,visible,true,1.0);
                    paint_detail_news_label_row(ui.painter(),&following,visible,false,0.0);
                    assert!(!detail_news_visible_hit(scrolled.action,following.action));
                    let dock=Rect::from_min_max(pos2(0.0,420.0),view.max);
                    let (field, inner, heading)=activity_compose_rects(view,dock,scale,true).unwrap();
                    assert!(view.contains_rect(field) && field.contains_rect(inner));
                    assert!(!field.intersect(dock).is_positive());
                    if let Some(label)=heading { assert!(label.bottom()<=inner.top()); }
                });
                textures.finish(&mut out);
                let focus_faces: Vec<_> = out.shapes.iter().filter_map(|s| {
                    match &s.shape {
                        egui::Shape::Rect(r) if r.fill==SpPalette::FOCUS_BG => Some((r.rect,s.clip_rect)),
                        _=>None,
                    }
                }).collect();
                assert_eq!(focus_faces.len(),1,"only action is filled with focus ink; reading is passive");
                if crop {assert!(!focus_faces[0].1.contains_rect(focus_faces[0].0));}
                else {assert!(focus_faces[0].1.contains_rect(focus_faces[0].0));}
            }
        }
    }
}
