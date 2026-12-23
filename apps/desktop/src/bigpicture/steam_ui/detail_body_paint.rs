//! Detail production hero/action panel paint. Live metadata, artwork resolution
//! and interactions remain in detail.rs; the headless runner uses resolved local textures.
use super::{SpMetrics, SpPalette, SpTypography, paint, primitives, w};
use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};

const HERO_MIN_HEIGHT_PX: f32 = 336.0;
// The official landscape reference places the action row after a 536px hero
// on a 1920px canvas. Cap the old zoom-scaled preference, not the UI scale.
const HERO_MAX_LANDSCAPE_WIDTH_RATIO: f32 = 67.0 / 240.0;
const ACTION_ROW_PAD_Y_PX: f32 = 16.0;
const ACTION_ICON_GAP_PX: f32 = 10.0;
pub(super) const STATS_GAP_PX: f32 = 20.0;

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
    pub play_btn_rect: Rect,
    pub stop_btn_rect: Option<Rect>,
    pub stats_rect: Rect,
    /// Right-aligned icon-only squares (`[Controller, Gear]` for games;
    /// `[Favorite, Gear]` for soundtracks).
    pub icon_btn_rects: [Option<Rect>; 3],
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
    let icon_side = (icon_side * s).max(paint::MIN_HIT_TARGET_PX);
    let row_h = play_h.max(icon_side);
    let action_row_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_rect.bottom()),
        vec2(safe_vp.width(), row_h + (lead + trail) * s),
    );
    let row_cy = action_row_rect.top() + lead * s + row_h * 0.5;

    let play_w = (play_w * s)
        .min((inner_w * 0.45).max(paint::MIN_HIT_TARGET_PX))
        .max(paint::MIN_HIT_TARGET_PX);
    let play_btn_rect = Rect::from_min_size(
        pos2(inner_left, row_cy - play_h * 0.5),
        vec2(play_w, play_h),
    );

    let icon_gap = icon_gap * s;
    let icon_y = row_cy - icon_side * 0.5;
    let stop_btn_rect = if show_stop_square && !is_soundtrack {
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

    GameDetailHeroLayout {
        hero_rect,
        top_gradient_rect,
        logo_rect,
        logo_band,
        action_row_rect,
        play_btn_rect,
        stop_btn_rect,
        stats_rect,
        icon_btn_rects,
    }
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

pub(super) fn paint_detail_hero_veil(
    p: &Painter,
    layout: &GameDetailHeroLayout,
    native_sharp: bool,
) {
    let mut rect = layout.top_gradient_rect;
    if native_sharp
        && primitives::rect_is_finite(rect)
        && primitives::rect_is_finite(layout.hero_rect)
    {
        // Existing production reference calibration, with the artwork seam fixed.
        rect.max.y = (rect.top() + rect.height() * (19.0 / 18.0)).min(layout.hero_rect.bottom());
    }
    primitives::sp_vertical_gradient(p, rect, SpPalette::BAR_TRANSLUCENT_BG, Color32::TRANSPARENT);
}

pub(super) const DETAIL_PLAY_IDLE_FACE: Color32 =
    Color32::from_rgba_unmultiplied_const(255, 255, 255, 34);

pub(super) fn paint_detail_installed_play_face(
    p: &Painter,
    rect: Rect,
    label: &str,
    s: f32,
    focused: bool,
    high_contrast: bool,
) {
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

    // o-40/o-41/o-42: a solid start triangle in a fixed leading slot,
    // never a glyph/text group that shifts when translation width changes.
    let ink = SpPalette::HIGH_EMPHASIS;
    let w = rect.width();
    let pad = (20.0 * s).min(w * 0.14);
    let icon_w = (18.0 * s).min(w * 0.19);
    let icon_h = (20.0 * s).min(rect.height() * 0.46);
    let gap = (19.0 * s).min(w * 0.12);
    let x = rect.left() + pad;
    let y = rect.center().y;
    let label_x = x + icon_w + gap;
    let size = (SpTypography::PLAY_BUTTON - 3.0) * s;
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(),
        w::font(size),
        ink,
        (rect.right() - pad - label_x).max(1.0),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let title = p.layout_job(job);
    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    clipped.add(egui::Shape::convex_polygon(
        vec![
            pos2(x, y - icon_h * 0.5),
            pos2(x + icon_w, y),
            pos2(x, y + icon_h * 0.5),
        ],
        ink,
        Stroke::NONE,
    ));
    let title_pos = Align2::LEFT_CENTER
        .anchor_size(pos2(label_x, y), title.size())
        .min;
    clipped.galley(title_pos, title, ink);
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
