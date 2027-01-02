//! Shared Steam Home image materials. Layout, asset ownership and input stay with the callers.
use egui::{Align2, Color32, ColorImage, CornerRadius, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, TextureId, Vec2, pos2, vec2};

const STEAMOS_COMPAT_BLUE: Color32 = Color32::from_rgb(25, 159, 255);
const BADGE_LIGHT_INK: Color32 = Color32::from_rgb(220, 222, 223);
/// Unfocused SteamOS BasicUI portrait cards apply `filter: brightness(0.9)` to
/// the entire capsule, dimming `#DCDEDF` corner count badge ink to `#C6C8C9`.
const BADGE_RESTING_INK: Color32 = Color32::from_rgb(198, 200, 201);
const HOME_BACKPLATE_ORIGIN: Color32 = Color32::from_rgb(6, 10, 14);
const HOME_BACKPLATE_EDGE: Color32 = Color32::from_rgb(14, 20, 27);

/// Official SteamOS Home radial canvas (`sp.css:143:2778`):
/// `radial-gradient(155.42% 100% at 0% 0%, #060a0e 0%, #0e141b 100%)`.
pub(crate) fn paint_home_radial_backplate(p: &Painter, bounds: Rect) {
    if !bounds.is_finite() || !bounds.is_positive() {
        return;
    }
    const N: u32 = 16;
    let mix = |a: u8, b: u8, t: f32| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    let mut mesh = Mesh::default();
    for row in 0..=N {
        for col in 0..=N {
            let u = col as f32 / N as f32;
            let v = row as f32 / N as f32;
            let t = (u / 1.5542).hypot(v).min(1.0);
            let color = Color32::from_rgb(
                mix(HOME_BACKPLATE_ORIGIN.r(), HOME_BACKPLATE_EDGE.r(), t),
                mix(HOME_BACKPLATE_ORIGIN.g(), HOME_BACKPLATE_EDGE.g(), t),
                mix(HOME_BACKPLATE_ORIGIN.b(), HOME_BACKPLATE_EDGE.b(), t),
            );
            mesh.colored_vertex(bounds.min + vec2(bounds.width() * u, bounds.height() * v), color);
            if row < N && col < N {
                let a = row * (N + 1) + col;
                mesh.add_triangle(a, a + 1, a + N + 2);
                mesh.add_triangle(a, a + N + 2, a + N + 1);
            }
        }
    }
    p.add(mesh);
}

/// Focused Home capsule drop shadow (`home.topbar.default.layout.json` node 16:
/// `box-shadow: 0px 12px 10px 0px rgba(0, 0, 0, 0.5)` inside `.BigArtMode`
/// `transform: scale(0.85)` → effective `offset_y = 10.2 CSS`, `blur = 8.5 CSS`,
/// horizontal spread `<= 4.0 CSS` so it never bleeds across the `4.5 CSS` gap
/// onto the neighboring portrait card).
pub(crate) fn paint_featured_card_shadow(p: &Painter, rect: Rect, css: f32) {
    if !rect.is_finite() || !rect.is_positive() || !css.is_finite() || css <= 0.0 {
        return;
    }
    for (expand_x_css, expand_y_css, offset_y_css, alpha) in [
        (4.0, 9.5, 10.2, 10_u8),
        (3.2, 6.8, 10.2, 12_u8),
        (2.5, 4.2, 10.0, 18_u8),
        (1.8, 2.0, 9.5, 26_u8),
        (1.0, 0.4, 8.4, 38_u8),
        (0.4, 0.0, 6.2, 34_u8),
        (0.0, 0.0, 3.8, 28_u8),
    ] {
        let shadow = rect
            .translate(vec2(0.0, offset_y_css * css))
            .expand2(vec2(expand_x_css * css, expand_y_css * css));
        p.rect_filled(shadow, CornerRadius::ZERO, Color32::from_black_alpha(alpha));
    }
}

/// Official SteamOS focused featured card optical lift matching `sp.css`
/// `._3VOR2AeYATx3qSE0I-Pm-5 img { filter: brightness(1.1) contrast(0.95) saturate(1) }`
/// (`1.045 * c + 6.375`). Uses premultiplied additive `alpha = 0` so darks lift
/// smoothly without attenuating bright highlights; never tinted per game.
pub(crate) fn paint_featured_card_shine(p: &Painter, rect: Rect) {
    if !rect.is_finite() || !rect.is_positive() {
        return;
    }
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let lift = Color32::from_rgba_premultiplied(7, 7, 7, 0);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), lift);
    mesh.colored_vertex(rect.right_top(), lift);
    mesh.colored_vertex(rect.right_bottom(), lift);
    mesh.colored_vertex(rect.left_bottom(), lift);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.with_clip_rect(clip).add(mesh);
}

/// Official SteamOS focused non-featured portrait card optical filter matching
/// `sp.css` `.BasicUI ... ._2YsY_x7hLyKlUqjX9bhn0R:not(._3VOR2AeYATx3qSE0I-Pm-5)`
/// `filter: brightness(1) contrast(0.95) saturate(1)` (`0.95 * c + 6.375`).
pub(crate) fn paint_focused_portrait_contrast_lift(p: &Painter, rect: Rect) {
    if !rect.is_finite() || !rect.is_positive() {
        return;
    }
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    p.with_clip_rect(clip).rect_filled(
        rect,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(128, 128, 128, 13),
    );
}

/// Focused Home lower-tab pill drop shadow (`home.tab.*.default.layout.json`
/// nodes 109/111/116: `box-shadow: 0px 3px 6px 0px rgba(0, 0, 0, 0.32)`).
pub(crate) fn paint_home_tab_pill_shadow(p: &Painter, pill: Rect, css: f32, opacity: f32) {
    if !pill.is_finite() || !pill.is_positive() || !css.is_finite() || css <= 0.0
        || !opacity.is_finite() || opacity <= 0.0
    {
        return;
    }
    for (expand_css, offset_y_css, alpha) in [
        (5.0, 3.5, 14_u8),
        (2.75, 3.0, 26_u8),
        (1.0, 2.5, 42_u8),
    ] {
        let shadow = pill
            .translate(vec2(0.0, offset_y_css * css))
            .expand(expand_css * css);
        let radius = CornerRadius::same((shadow.height() * 0.5).round().clamp(1.0, 255.0) as u8);
        let alpha = (f32::from(alpha) * opacity.min(1.0)).round() as u8;
        if alpha != 0 {
            p.rect_filled(shadow, radius, Color32::from_black_alpha(alpha));
        }
    }
}

/// SteamOS pinned lower-tab header scrim (`M10` / `sp:116`: `rgba(0, 0, 0, 0.5)`
/// translucent top veil yielding `[3, 6, 8]` over `#060A0E`).
pub(crate) fn paint_home_sticky_tab_backdrop(p: &Painter, strip: Rect, css: f32) {
    if !strip.is_finite() || !strip.is_positive() || !css.is_finite() || css <= 0.0 {
        return;
    }
    p.rect_filled(strip, CornerRadius::ZERO, Color32::from_black_alpha(128));
}

/// SteamOS `8 CSS` downward dissolve shadow immediately beneath the pinned
/// lower-tab header (`M10` / `home.newsinfo.scrolled.png`), painted after the
/// scrolled content panels so cards dissolve smoothly into the sticky bar.
pub(crate) fn paint_home_sticky_tab_fade(p: &Painter, strip: Rect, css: f32) {
    if !strip.is_finite() || !strip.is_positive() || !css.is_finite() || css <= 0.0 {
        return;
    }
    let fade = Rect::from_min_size(strip.left_bottom(), vec2(strip.width(), 8.0 * css));
    let top = Color32::from_black_alpha(128);
    let bottom = Color32::TRANSPARENT;
    let mut mesh = Mesh::default();
    mesh.colored_vertex(fade.left_top(), top);
    mesh.colored_vertex(fade.right_top(), top);
    mesh.colored_vertex(fade.right_bottom(), bottom);
    mesh.colored_vertex(fade.left_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(mesh);
}

/// SteamOS Friends tab vertical presence bar flush against the right edge of
/// the square avatar (`home.tab.friends.default.layout.json` nodes 127-128,
/// 135-136, 194-195, 205-206: `2.5 × 31 CSS` bar at `avatar.right()`).
pub(crate) fn paint_home_friend_presence_bar(p: &Painter, avatar: Rect, css: f32, color: Color32) -> Rect {
    if !avatar.is_finite() || !avatar.is_positive() || !css.is_finite() || css <= 0.0 {
        return Rect::NOTHING;
    }
    let bar_w = (2.5 * css).max(1.5);
    let bar_h = (31.0 * css).min(avatar.height());
    let bar = Rect::from_min_size(
        pos2(avatar.right(), avatar.center().y - bar_h * 0.5),
        vec2(bar_w, bar_h),
    );
    p.rect_filled(bar, CornerRadius::ZERO, color);
    bar
}

fn home_even_odd_mesh(rect: Rect, viewbox: f32, contours: &[&[[f32; 2]]], color: Color32) -> Mesh {
    let mut levels: Vec<f32> = contours.iter().flat_map(|c| c.iter().map(|v| v[1])).collect();
    levels.sort_by(f32::total_cmp);
    levels.dedup_by(|a, b| (*a - *b).abs() < 0.0001);
    let x_at = |edge: ([f32; 2], [f32; 2]), y: f32| {
        let (a, b) = edge;
        a[0] + (b[0] - a[0]) * ((y - a[1]) / (b[1] - a[1]))
    };
    let mut mesh = Mesh::default();
    for interval in levels.windows(2) {
        let (lo, hi) = (interval[0], interval[1]);
        let mid = (lo + hi) * 0.5;
        let mut crossing = Vec::new();
        for contour in contours {
            for i in 0..contour.len() {
                let (a, b) = (contour[i], contour[(i + 1) % contour.len()]);
                if mid > a[1].min(b[1]) && mid < a[1].max(b[1]) {
                    crossing.push((a, b));
                }
            }
        }
        crossing.sort_by(|a, b| x_at(*a, mid).total_cmp(&x_at(*b, mid)));
        for pair in crossing.chunks_exact(2) {
            let base = mesh.vertices.len() as u32;
            for (x, y) in [
                (x_at(pair[0], lo), lo),
                (x_at(pair[1], lo), lo),
                (x_at(pair[1], hi), hi),
                (x_at(pair[0], hi), hi),
            ] {
                let x = x.clamp(0.0, viewbox);
                let y = y.clamp(0.0, viewbox);
                mesh.colored_vertex(
                    rect.min + vec2(x * rect.width() / viewbox, y * rect.height() / viewbox),
                    color,
                );
            }
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
    }
    mesh
}

fn paint_home_gamepad_mark(p: &Painter, slot: Rect, color: Color32) {
    // Procedural vector gamepad silhouette with D-pad and face button cutouts
    // in a 20x18 viewBox, matching SteamOS's full-controller-support badge.
    const BODY: &[[f32; 2]] = &[
        [4.2, 4.0], [15.8, 4.0], [17.4, 5.2], [18.8, 12.6], [18.2, 14.8],
        [16.2, 15.0], [13.5, 11.8], [6.5, 11.8], [3.8, 15.0], [1.8, 14.8],
        [1.2, 12.6], [2.6, 5.2],
    ];
    const DPAD_H: &[[f32; 2]] = &[[4.2, 7.3], [7.8, 7.3], [7.8, 8.7], [4.2, 8.7]];
    const DPAD_V: &[[f32; 2]] = &[[5.3, 6.2], [6.7, 6.2], [6.7, 9.8], [5.3, 9.8]];
    const BTN_A: &[[f32; 2]] = &[[13.4, 8.6], [14.8, 8.6], [14.8, 10.0], [13.4, 10.0]];
    const BTN_B: &[[f32; 2]] = &[[14.8, 6.6], [16.2, 6.6], [16.2, 8.0], [14.8, 8.0]];
    const BTN_X: &[[f32; 2]] = &[[12.0, 6.6], [13.4, 6.6], [13.4, 8.0], [12.0, 8.0]];
    let side = slot.width().min(slot.height() * (20.0 / 18.0));
    let target = Rect::from_center_size(slot.center(), vec2(side, side * (18.0 / 20.0)));
    let contours: [&[[f32; 2]]; 6] = [BODY, DPAD_H, DPAD_V, BTN_A, BTN_B, BTN_X];
    p.add(home_even_odd_mesh(target, 20.0, &contours, color));
}

fn paint_home_deck_verified_mark(p: &Painter, slot: Rect) {
    // Radius-9 blue circle with transparent checkmark cutout in a 20x20 viewBox.
    const CHECK: [[f32; 2]; 6] = [
        [8.33342, 11.9222], [14.4945, 5.76667], [16.4556, 7.72779],
        [8.33342, 15.8556], [3.26675, 10.7833], [5.22786, 8.82223],
    ];
    let circle: Vec<[f32; 2]> = (0..48)
        .map(|i| {
            let a = i as f32 * std::f32::consts::TAU / 48.0;
            [10.0 + 9.0 * a.cos(), 10.0 + 9.0 * a.sin()]
        })
        .collect();
    let side = slot.width().min(slot.height());
    let square = Rect::from_center_size(slot.center(), vec2(side, side));
    let contours: [&[[f32; 2]]; 2] = [&circle, &CHECK];
    p.add(home_even_odd_mesh(square, 20.0, &contours, STEAMOS_COMPAT_BLUE));
}

// Both corners use the same scale: the widest pill (44.5 CSS) and count
// circle (20 CSS), side insets (3.5 + 3 CSS) and a 2 CSS gap fit even when
// the recents card narrows to its 64 CSS minimum. At normal size the scale
// stays exactly as supplied, independent of which live badges happen to show.
fn home_card_badge_scale(card: Rect, css: f32) -> Option<f32> {
    if !card.is_finite() || !card.is_positive() || !css.is_finite() || css <= 0.0 {
        return None;
    }
    let fitted = css.min(card.width() / 73.0).min(card.height() / 29.0);
    (fitted > 0.0 && fitted.is_finite()).then_some(fitted)
}

/// Official bottom-right Home featured card compatibility pill
/// (`home.topbar.default.layout.json` nodes 19–21: `[459, 605.5, 44.5, 21.5]` CSS
/// inside `[26.5, 406, 480.5, 224.5]`, `rgba(0,0,0,0.7)`, radius `20px`).
/// Only paints for verified live compatibility flags, never fabricated badges.
pub(crate) fn paint_home_compat_badge(
    p: &Painter,
    card: Rect,
    css: f32,
    controller_full: bool,
    deck_verified: bool,
) -> Option<Rect> {
    if !controller_full && !deck_verified {
        return None;
    }
    let css = home_card_badge_scale(card, css)?;
    let pill_h = 21.5 * css;
    let pill_w = if controller_full && deck_verified { 44.5 * css } else { 24.5 * css };
    let inset = 3.5 * css;
    if card.width() < pill_w + inset * 2.0 || card.height() < pill_h + inset * 2.0 {
        return None;
    }
    let shell = Rect::from_min_size(
        card.right_bottom() - vec2(pill_w + inset, pill_h + inset),
        vec2(pill_w, pill_h),
    );
    let clip = card.intersect(p.clip_rect());
    if !shell.intersect(clip).is_positive() {
        return None;
    }
    let p = p.with_clip_rect(clip);
    let radius = CornerRadius::same((pill_h * 0.5).round().clamp(1.0, 255.0) as u8);
    p.rect_filled(shell, radius, Color32::from_black_alpha(179));
    match (controller_full, deck_verified) {
        (true, true) => {
            let pad_rect = Rect::from_min_size(shell.min + vec2(3.5, 1.5) * css, vec2(20.0, 18.5) * css);
            let check_rect = Rect::from_min_size(shell.min + vec2(25.5, 2.0) * css, vec2(17.5, 17.5) * css);
            paint_home_gamepad_mark(&p, pad_rect, BADGE_LIGHT_INK);
            paint_home_deck_verified_mark(&p, check_rect);
        }
        (true, false) => {
            let pad_rect = Rect::from_center_size(shell.center(), vec2(20.0, 18.5) * css);
            paint_home_gamepad_mark(&p, pad_rect, BADGE_LIGHT_INK);
        }
        (false, true) => {
            let check_rect = Rect::from_center_size(shell.center(), vec2(17.5, 17.5) * css);
            paint_home_deck_verified_mark(&p, check_rect);
        }
        (false, false) => unreachable!(),
    }
    Some(shell)
}

/// Official bottom-left circular count badge on Home carousel portrait cards
/// (`home.topbar.default.layout.json` nodes 48 & 55: `20×20` CSS, 50% radius,
/// `rgba(0,0,0,0.3)`, `0.704225px solid rgb(220,222,223)`, `14px/400` count).
/// When `focused == false`, applies BasicUI's `brightness(0.9)` rest dimming.
pub(crate) fn paint_home_card_count_badge_styled(
    p: &Painter,
    card: Rect,
    css: f32,
    count: usize,
    focused: bool,
) -> Option<Rect> {
    if count == 0 {
        return None;
    }
    let css = home_card_badge_scale(card, css)?;
    let diam = 20.0 * css;
    let rect = Rect::from_min_size(
        pos2(card.left() + 3.0 * css, card.bottom() - 3.5 * css - diam),
        vec2(diam, diam),
    );
    let clip = card.intersect(p.clip_rect());
    if !rect.intersect(clip).is_positive() {
        return None;
    }
    let p = p.with_clip_rect(clip);
    let ink = if focused { BADGE_LIGHT_INK } else { BADGE_RESTING_INK };
    let stroke_w = (0.704225 * css).max(0.75);
    p.circle(
        rect.center(),
        (diam * 0.5 - stroke_w * 0.5).max(1.0),
        Color32::from_black_alpha(77),
        Stroke::new(stroke_w, ink),
    );
    let label = if count > 99 { "99".to_owned() } else { count.to_string() };
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(14.0 * css),
        ink,
    );
    Some(rect)
}

/// Official bottom-left circular count badge on Home carousel portrait cards
/// (focused full-brightness wrapper around [`paint_home_card_count_badge_styled`]).
pub(crate) fn paint_home_card_count_badge(p: &Painter, card: Rect, css: f32, count: usize) -> Option<Rect> {
    paint_home_card_count_badge_styled(p, card, css, count, true)
}

/// Official SteamOS Home green play triangle on the focused playtime subtitle
/// (`home.topbar.default.layout.json` node 25: `10×10` CSS, `rgb(89, 191, 64)`).
pub(crate) fn paint_home_play_triangle(p: &Painter, left_center: Pos2, css: f32, color: Color32) {
    if !left_center.x.is_finite() || !left_center.y.is_finite() || !css.is_finite() || css <= 0.0 {
        return;
    }
    let x = left_center.x + 0.8 * css;
    let y = left_center.y;
    p.add(Shape::convex_polygon(
        vec![
            pos2(x, y - 4.8 * css),
            pos2(x + 8.4 * css, y),
            pos2(x, y + 4.8 * css),
        ],
        color,
        Stroke::NONE,
    ));
}

/// Shared two-person silhouette for the Home "Friends" tab online count pill
/// (`home.topbar.default.layout.json` node 68: `16×16` CSS).
pub(crate) fn paint_home_friend_silhouettes(p: &Painter, slot: Rect, color: Color32) {
    if !slot.is_finite() || !slot.is_positive() {
        return;
    }
    let at = |x, y| pos2(slot.left() + x * slot.width(), slot.top() + y * slot.height());
    let person = |center: f32, head_y: f32, shoulder: f32, hem: f32, half: f32| {
        p.circle_filled(at(center, head_y), 0.141 * slot.width(), color);
        let outline = vec![
            at(center - half, hem),
            at(center - half, shoulder + 0.22),
            at(center - 0.91 * half, shoulder + 0.13),
            at(center - 0.64 * half, shoulder + 0.052),
            at(center - 0.29 * half, shoulder + 0.009),
            at(center, shoulder),
            at(center + 0.29 * half, shoulder + 0.009),
            at(center + 0.64 * half, shoulder + 0.052),
            at(center + 0.91 * half, shoulder + 0.13),
            at(center + half, shoulder + 0.22),
            at(center + half, hem),
        ];
        p.add(Shape::convex_polygon(outline, color, Stroke::NONE));
    };
    person(0.765, 0.221, 0.459, 0.839, 0.209);
    person(0.263, 0.270, 0.527, 0.900, 0.238);
}

/// BigArt's stage is viewport height minus 50 CSS pixels, independent of
/// the footer and the actual art crop.
pub(crate) fn big_art_stage_height(viewport_height: f32, css: f32) -> f32 {
    if !viewport_height.is_finite() || viewport_height <= 0.0 {
        return 0.0;
    }
    (viewport_height - 50.0 * css).max(0.0)
}

/// One full-width BigArt stage for both native and render-only Home.
pub(crate) fn big_art_stage(view: Rect, full_top: f32, viewport_height: f32, css: f32) -> Rect {
    Rect::from_min_size(pos2(view.left(), full_top),
        vec2(view.width(), big_art_stage_height(viewport_height, css)))
}

// TC-5 M06 / TC-6 L02: two independently applied BigArt art opacity
// ramps are anchored to the stage viewport, not the overscanned image.
// These are artwork alpha stops, not masks used in the pixel comparison.
const STOPS: [(f32, f32); 4] = [(0.0, 0.85), (0.25, 1.0), (0.80, 1.0), (1.0, 0.0)];

pub(crate) fn big_art_mesh(
    id: TextureId, size: Vec2, art: Rect, stage: Rect, clip: Rect,
) -> Option<Mesh> {
    let (w, h) = (size.x, size.y);
    if w <= h || h <= 0.0 || !w.is_finite() || !h.is_finite()
        || !art.is_finite() || !art.is_positive()
        || !stage.is_finite() || !stage.is_positive() {
        return None;
    }
    let vis = art.intersect(stage).intersect(clip);
    if !vis.is_positive() { return None; }
    let a = w / h;
    let b = art.width() / art.height();
    let extent = vec2((b / a).min(1.0), (a / b).min(1.0));
    let origin = (vec2(1.0, 1.0) - extent) * 0.5;
    let uv = |p: Pos2| {
        let t = (p - art.min) / art.size();
        let point = origin + t * extent;
        pos2(point.x.clamp(0.0, 1.0), point.y.clamp(0.0, 1.0))
    };
    let mut mesh = Mesh::with_texture(id);
    for pair in STOPS.windows(2) {
        let [(a, av), (b, bv)] = [pair[0], pair[1]];
        let steps = if av == bv { 1 } else { 16 };
        for step in 0..steps {
            let phase = |i| i as f32 / steps as f32;
            let edge = |i| stage.top() + (a + (b - a) * phase(i)) * stage.height();
            let y0 = edge(step).max(vis.top());
            let y1 = edge(step + 1).min(vis.bottom());
            if y0 >= y1 { continue; }
            let band = Rect::from_min_max(pos2(vis.left(), y0), pos2(vis.right(), y1));
            let start = mesh.vertices.len();
            mesh.add_rect_with_uv(band, Rect::from_min_max(uv(band.min), uv(band.max)), Color32::WHITE);
            for vertex in &mut mesh.vertices[start..] {
                let f = ((vertex.pos.y - stage.top()) / stage.height() - a) / (b - a);
                let alpha = av + (bv - av) * f.clamp(0.0, 1.0);
                // Official SteamOS BigArt applies two stacked opacity masks
                // (0.85 -> 1.0 over 0..25% stage height, then 1.0 -> 0.0 over
                // 80..100%) without an extra 75px black top darkening strip.
                vertex.color = Color32::from_white_alpha((alpha * alpha * 255.0).round() as u8);
            }
        }
    }
    (!mesh.vertices.is_empty()).then_some(mesh)
}

#[cfg(test)]
#[test]
fn home_top_gradient_does_not_restart_at_the_clip() {
    let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 720.0));
    let clip = viewport.with_min_y(40.0);
    let mesh = big_art_mesh(TextureId::User(87), vec2(1920.0, 650.0), viewport, viewport, clip).unwrap();
    let start = mesh.vertices.iter().find(|v| (v.pos.y - 40.0).abs() < 0.01).unwrap();
    let expected_alpha: f32 = 0.85 + 0.15 * ((40.0 / 720.0) / 0.25);
    let expected_u8 = (expected_alpha * expected_alpha * 255.0).round() as u8;
    assert_eq!(start.color.a(), expected_u8);
    assert_eq!(start.color.r(), start.color.a(), "no extra top black darkening");
    assert!(mesh.vertices.iter().all(|v| clip.contains(v.pos)));
}

// The measured settled Home carousel's compositor starts one
// physical row earlier than the rounded CSS DOM boxes. Raw-frame QA
// observed the same phase on all seven same-source faces (including TUNIC,
// HushWood and the focused Header), not a per-image correction. Retain X, aspect and coverage; alter only the paint origin, never the hit rect.
pub(crate) fn snap_measured_card_origin(rect: Rect, dpr: f32) -> Rect {
    if rect.is_finite() && rect.is_positive() && dpr.is_finite() && dpr > 0.0 {
        rect.translate(vec2(0.0, -1.0 / dpr))
    } else {
        rect
    }
}

// M03/M04 static steady-focus glyph wash is not a drawn replacement image.
// CSS (`sp.css` `._1H3KfkJV5jxe2CR41DtUi0`): 10×30 element with
// `object-fit: fill; filter: saturate(3) brightness(200%) blur(3px)`,
// then its transformed geometry; pad 4 sigma for transparent convolution.
const GLOW_PAD: usize = 12;

fn capsule_glow_core(size: [usize; 2], source: &[Color32]) -> Option<ColorImage> {
    if size[0] == 0 || size[1] == 0 || source.len() != size[0].saturating_mul(size[1]) {
        return None;
    }
    const X: usize = GLOW_PAD*2+10;
    const Y: usize = GLOW_PAD*2+30;
    let mut layers = vec![[0.0_f64;4]; X*Y];
    for y in 0..30 {
        for x in 0..10 {
            let u = (x as f32 + 0.5) / 10.0;
            let v = (y as f32 + 0.5) / 30.0;
            let pix = sample_color_pixels(size, source, pos2(u, v));
            let l = 0.213*pix[0]+0.715*pix[1]+0.072*pix[2];
            let dst = &mut layers[(y+GLOW_PAD)*X+x+GLOW_PAD];
            for c in 0..3 {
                // Saturation and brightness in sRGB, retaining coverage.
                dst[c] = ((l+3.0*(pix[c]-l)).clamp(0.0,255.0)*2.0)
                    .clamp(0.0,pix[3]);
            }
            dst[3]=pix[3];
        }
    }
    let mut k: Vec<f64> = (-9_i32..=9).map(|i|(-(i*i) as f64/18.0).exp()).collect();
    let sum: f64=k.iter().sum();
    k.iter_mut().for_each(|v|*v/=sum);
    let pass = |input: &[[f64;4]], horizontal: bool| {
        let mut dst=vec![[0.0;4];X*Y];
        for y in 0..Y {
            for x in 0..X {
                for (i,w) in (-9_i32..=9).zip(&k) {
                    let nx=x as i32+if horizontal {i} else {0};
                    let ny=y as i32+if horizontal {0} else {i};
                    if (0..X as i32).contains(&nx) && (0..Y as i32).contains(&ny) {
                        let z=input[ny as usize*X+nx as usize];
                        for c in 0..4 {dst[y*X+x][c]+=w*z[c];}
                    }
                }
            }
        }
        dst
    };
    let result = pass(&pass(&layers,true),false);
    let pixels=result.into_iter().map(|z|{
        let [r,g,b,a]=z.map(|v|v.round().clamp(0.0,255.0) as u8);
        Color32::from_rgba_premultiplied(r.min(a),g.min(a),b.min(a),a)
    }).collect();
    Some(ColorImage::new([X,Y], pixels))
}

pub(crate) fn header_glow(size: [usize; 2], source: &[Color32]) -> Option<ColorImage> {
    if !matches!(size, [460, 215] | [920, 430]) {
        return None;
    }
    capsule_glow_core(size, source)
}

/// Portrait capsule ambient glow (`M03`, `home.topbar.default.layout.json`
/// nodes 28/35/42/50/57/63): accepts same-game portrait art (`w < h`).
pub(crate) fn portrait_glow(size: [usize; 2], source: &[Color32]) -> Option<ColorImage> {
    if size[0] == 0 || size[1] == 0 || size[0] >= size[1] {
        return None;
    }
    capsule_glow_core(size, source)
}

fn glow_field_shape(id: TextureId, field: Rect) -> Shape {
    let padding = vec2(field.width() / 10.0, field.height() / 30.0) * GLOW_PAD as f32;
    Shape::image(
        id, field.expand2(padding),
        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
        Color32::from_white_alpha(128),
    )
}

/// Fixture and live callers place the CSS field using their own layout;
/// this expands its UV-bearing shape only, never the cover or its hit cell.
pub(crate) fn header_glow_shape(id: TextureId, card_origin: Pos2, css: f32) -> Shape {
    // One transform from the settled Header origin into the CSS glow field.
    let field = Rect::from_min_size(card_origin + vec2(-104.0, 94.5) * css, vec2(356.5, 178.5) * css);
    glow_field_shape(id, field)
}

/// Portrait capsule CSS glow transform (`home.topbar.default.layout.json`
/// nodes 28/35/42/50/57/63: `card_origin + (-41.5, +71.5)`, `187.0 × 178.5` CSS).
pub(crate) fn portrait_glow_shape(id: TextureId, card_origin: Pos2, css: f32) -> Shape {
    let field = Rect::from_min_size(card_origin + vec2(-41.5, 71.5) * css, vec2(187.0, 178.5) * css);
    glow_field_shape(id, field)
}

/// Paint already-vetted news art. The client owns the current-story source
/// and clip; the fixture adapter can supply its separately manifested banner.
pub(crate) fn paint_news_art(p: &Painter, rect: Rect, id: TextureId, pixels: Vec2) -> bool {
    if !rect.is_finite() || !rect.is_positive() || !rect.intersect(p.clip_rect()).is_positive()
        || !pixels.x.is_finite() || !pixels.y.is_finite() || pixels.x <= 0.0 || pixels.y <= 0.0
    {
        return false;
    }
    let source = pixels.x / pixels.y;
    let dest = rect.width() / rect.height();
    let extent = vec2((dest / source).min(1.0), (source / dest).min(1.0));
    let uv = Rect::from_center_size(pos2(0.5, 0.5), extent);
    let index = p.image(id, rect, uv, Color32::WHITE);
    record_footer_underlay(p, index);
    true
}

// Draw-only eligibility. Home's live lower-pane motion can rewrite, fade,
// clip or retire shapes after the source painter has returned. Keep only the
// current-pass draw identity and its material signature, never a snapshot.
#[derive(Clone, Copy, PartialEq)]
struct FooterMaterial {
    texture: TextureId,
    colors: [Color32; 4],
    uv: [Pos2; 4],
}

#[derive(Clone, Copy)]
struct FooterInk {
    layer: egui::layers::LayerId,
    index: egui::layers::ShapeIdx,
    material: FooterMaterial,
}

#[derive(Clone)]
struct FooterUnderlay {
    pass: u64,
    ink: Vec<FooterInk>,
}

fn footer_underlay_id(p: &Painter) -> egui::Id {
    egui::Id::unique(("steam-home-footer-underlay", p.ctx().viewport_id()))
}

fn footer_material(shape: &egui::epaint::ClippedShape) -> Option<(FooterMaterial, Rect)> {
    let Shape::Mesh(mesh) = &shape.shape else { return None; };
    let [a, b, c, d] = mesh.vertices.as_slice() else { return None; };
    let colors = [a.color, b.color, c.color, d.color];
    let uv = [a.uv, b.uv, c.uv, d.uv];
    let bounds = mesh.calc_bounds().intersect(shape.clip_rect);
    if mesh.indices.len() != 6 || colors.iter().any(|c| c.a() != 255)
        || !bounds.is_finite() || !bounds.is_positive()
    {
        return None;
    }
    Some((FooterMaterial { texture: mesh.texture_id, colors, uv }, bounds))
}

fn record_footer_underlay(p: &Painter, index: egui::layers::ShapeIdx) {
    if !p.is_visible() || p.opacity() < 0.999 { return; }
    let layer = p.layer_id();
    let Some(material) = p.ctx().graphics(|g| {
        footer_material(g.get(layer)?.all_entries().nth(index.0)?).map(|(ink, _)| ink)
    }) else { return; };
    let pass = p.ctx().cumulative_pass_nr();
    let id = footer_underlay_id(p);
    p.ctx().data_mut(|d| {
        let state = d.get_temp_mut_or_insert_with(id, || FooterUnderlay { pass, ink: Vec::new() });
        if state.pass != pass {
            *state = FooterUnderlay { pass, ink: Vec::new() };
        }
        if state.ink.len() < 64 {
            state.ink.push(FooterInk { layer, index, material });
        }
    });
}

pub(crate) fn footer_underlay_present(p: &Painter, bar: Rect) -> bool {
    if !bar.is_finite() || !bar.is_positive() { return false; }
    let id = footer_underlay_id(p);
    let pass = p.ctx().cumulative_pass_nr();
    let Some(state) = p.ctx().data(|d| d.get_temp::<FooterUnderlay>(id).filter(|s| s.pass == pass))
    else { return false; };
    // Read the live paint list after BodyPaint::finish. It may have narrowed
    // the clip to the lower pane, translated or faded the quad, or removed it.
    p.ctx().graphics(|g| state.ink.iter().any(|ink| {
        g.get(ink.layer).and_then(|list| list.all_entries().nth(ink.index.0))
            .and_then(footer_material)
            .is_some_and(|(material, bounds)| material == ink.material && bounds.intersect(bar).is_positive())
    }))
}


// Only the texture painter may extend below the page clip. It is not used for
// hit rectangles, focus, text, or scrolling. Refuse nonadjacent/covered geometry.
pub(crate) fn footer_art_clip(page: Rect, bar: Rect) -> Option<Rect> {
    if page.is_finite() && page.is_positive() && bar.is_finite() && bar.is_positive()
        && (page.bottom() - bar.top()).abs() <= 0.5
        && page.left() >= bar.left() && page.right() <= bar.right()
    {
        Some(page.with_max_y(bar.bottom()))
    } else { None }
}

// Enlarge only the paint of a material intersecting the adjacent reserved
// band. Focus, text, hit testing, scrolling and source selection stay with
// the original page clip and may not inherit this painter.
pub(crate) fn footer_material_painter(p: &Painter, footer: Option<Rect>, art: Rect) -> Painter {
    let Some(extended) = footer.filter(|bar| art.is_finite() && art.intersect(*bar).is_positive())
        .and_then(|bar| footer_art_clip(p.clip_rect(), bar))
    else { return p.clone(); };
    let mut paint_only = p.clone();
    paint_only.set_clip_rect(extended);
    paint_only
}

// The product can sample the real Store tile it painted, even when no
// current campaign image is available. This does not claim seasonal parity.
pub(crate) fn paint_store_underlay(p: &Painter, rect: Rect) {
    if !rect.is_finite() || !rect.is_positive() || !rect.intersect(p.clip_rect()).is_positive() {
        return;
    }
    let mut mesh = Mesh::default();
    let left = Color32::from_rgb(24, 48, 65);
    let right = Color32::from_rgb(17, 31, 49);
    mesh.colored_vertex(rect.left_top(), left);
    mesh.colored_vertex(rect.right_top(), right);
    mesh.colored_vertex(rect.right_bottom(), right);
    mesh.colored_vertex(rect.left_bottom(), left);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    let index = p.add(mesh);
    record_footer_underlay(p, index);
}

pub(crate) const FOOTER_BLOCK: usize = 8;
pub(crate) const MAX_FOOTER_RADIUS: i32 = 96;

pub(crate) fn footer_blur_kernel(dpr: f32) -> Option<(isize, Vec<f32>)> {
    if !dpr.is_finite() || dpr <= 0.0 { return None; }
    let sigma = (100.0 * dpr / FOOTER_BLOCK as f32).clamp(0.5, 32.0);
    let rad = (3.0 * sigma).ceil() as isize;
    let mut kernel: Vec<f32> = (-rad..=rad).map(|q| {
        let u = q as f32 / sigma;
        (-0.5 * u * u).exp()
    }).collect();
    let total = kernel.iter().sum::<f32>();
    kernel.iter_mut().for_each(|w| *w /= total);
    Some((rad, kernel))
}

pub(crate) fn footer_sample(pixel: usize, blocks: usize) -> (usize, usize, f32) {
    let f = ((pixel as f32 + 0.5) / FOOTER_BLOCK as f32 - 0.5).clamp(0.0, (blocks - 1) as f32);
    (f as usize, (f as usize + 1).min(blocks - 1), f.fract())
}

/// The globally aligned source blocks needed by an output span, including
/// both bilinear neighbors and the full Gaussian support. Nonempty bounds.
pub(crate) fn footer_source_blocks(
    pixels: std::ops::Range<usize>, blocks: usize, radius: usize,
) -> std::ops::Range<usize> {
    let (first, _, _) = footer_sample(pixels.start, blocks);
    let (_, last, _) = footer_sample(pixels.end - 1, blocks);
    first.saturating_sub(radius)..(last + 1 + radius).min(blocks)
}

pub(crate) fn sample_color_pixels(size: [usize; 2], pixels: &[Color32], uv: Pos2) -> [f64; 4] {
    // Clamp-to-edge bilinear sampling of premultiplied atlas colors. Pixel
    // centers are half a texel in from the texture bounds.
    let [w, h] = size;
    let x = (f64::from(uv.x) * w as f64 - 0.5).clamp(0.0, (w - 1) as f64);
    let y = (f64::from(uv.y) * h as f64 - 0.5).clamp(0.0, (h - 1) as f64);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let dx = x - x0 as f64;
    let dy = y - y0 as f64;
    let [a, b, c, d] = [y0 * w + x0, y0 * w + x1, y1 * w + x0, y1 * w + x1]
        .map(|i| pixels[i].to_array().map(f64::from));
    std::array::from_fn(|i| {
        (a[i] * (1.0 - dx) + b[i] * dx) * (1.0 - dy) + (c[i] * (1.0 - dx) + d[i] * dx) * dy
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    mod software {
        use super::{FOOTER_BLOCK, footer_blur_kernel, footer_sample, footer_source_blocks};
        use egui::{Painter, Rect};
        include!("home_footer_software.rs");
    }
    use software::{HomeFooterBackdrop, blur_footer, enqueue_software_footer};

    #[test]
    fn store_underlay_entirely_below_body_is_eligible_only_when_painted_in_footer() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let page = Rect::from_min_max(pos2(0.0, 40.0), pos2(220.0, 120.0));
        let bar = Rect::from_min_max(page.left_bottom(), pos2(220.0, 160.0));
        let store = Rect::from_min_max(pos2(10.0, 130.0), pos2(210.0, 220.0));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let body = ui.painter().with_clip_rect(page);
            paint_store_underlay(&body, store);
            assert!(!footer_underlay_present(&body, bar));
            let extended = footer_material_painter(&body, Some(bar), store);
            paint_store_underlay(&extended, store);
            assert!(footer_underlay_present(&body, bar));
            assert_eq!(body.clip_rect(), page);
            assert_eq!(extended.clip_rect().bottom(), bar.bottom());
            let distant = bar.translate(vec2(0.0, 100.0));
            assert_eq!(footer_material_painter(&body, Some(distant), store).clip_rect(), page);
        });
        textures.finish(&mut output);
    }

    #[test]
    fn footer_image_extension_is_paint_only_and_requires_adjacent_reserved_geometry() {
        let page=Rect::from_min_max(pos2(0.0,0.0),pos2(200.0,120.0));
        let bar=Rect::from_min_max(pos2(0.0,120.0),pos2(200.0,160.0));
        assert_eq!(footer_art_clip(page,bar),Some(page.with_max_y(160.0)));
        assert!(footer_art_clip(page.with_max_y(100.0),bar).is_none());
        assert!(footer_art_clip(page.with_max_x(210.0),bar).is_none());
        // Callers retain the original hit/content rectangle.
        assert_eq!(page.bottom(),120.0);
    }

    #[test]
    fn footer_block_span_matches_exact_blur_and_bilinear_support() {
        let (rad, _) = footer_blur_kernel(1.42).unwrap();
        assert_eq!(rad, 54);
        assert_eq!(footer_source_blocks(1021..1080, 135, 0), 127..135);
        assert_eq!(footer_source_blocks(1021..1080, 135, rad as usize), 73..135);
        assert_eq!(footer_source_blocks(0..59, 135, rad as usize), 0..62);
        assert_eq!(footer_source_blocks(0..1, 1, 96), 0..1);
    }

    #[test]
    fn footer_local_blur_matches_full_surface_with_fractional_clip_and_odd_dimensions() {
        let (w, h) = (145, 111);
        let original: Vec<u8> = (0..w * h).flat_map(|i| {
            [(i * 43 % 253) as u8, (i * 17 % 251) as u8, (i * 7 % 249) as u8, (i % 256) as u8]
        }).collect();
        let clip = Rect::from_min_max(pos2(60.6, 85.7), pos2(108.4, 111.0));
        let mut full = original.clone();
        let mut local = original.clone();
        blur_footer(&mut full, w, h, Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32)), 0.125);
        blur_footer(&mut local, w, h, clip, 0.125);
        assert_ne!(local, original);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let want = if (61..108).contains(&x) && (86..111).contains(&y) { &full } else { &original };
                assert_eq!(local[i..i + 4], want[i..i + 4], "pixel ({x},{y})");
                assert_eq!(local[i + 3], original[i + 3], "alpha ({x},{y})");
            }
        }
    }

    #[test]
    fn hidden_or_fading_painters_do_not_record_footer_underlays() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(220.0, 160.0));
        let bar = screen.with_min_y(120.0);
        let img = screen.with_min_y(100.0);
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(screen);
            let mut hidden = p.clone();
            hidden.set_invisible();
            paint_store_underlay(&hidden, img);
            assert!(!footer_underlay_present(&p, bar));
            let mut fading = p.clone();
            fading.set_opacity(0.5);
            paint_news_art(&fading, img, TextureId::Managed(19), vec2(420.0, 100.0));
            assert!(!footer_underlay_present(&p, bar));
            paint_store_underlay(&p, img);
            assert!(footer_underlay_present(&p, bar));
        });
        textures.finish(&mut frame);
    }


    #[test]
    fn footer_qualification_is_bound_to_this_paint_pass_and_visible_art() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_max(pos2(0.0,0.0),pos2(200.0,160.0));
        let bar=Rect::from_min_max(pos2(0.0,120.0),pos2(200.0,160.0));
        let img=Rect::from_min_max(pos2(8.0,110.0),pos2(192.0,150.0));
        for actual in [true,false] {
            let mut frame=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                assert!(!footer_underlay_present(ui.painter(),bar));
                if actual {
                    let p=ui.painter().with_clip_rect(screen);
                    assert!(paint_news_art(&p,img,TextureId::Managed(19),vec2(400.0,100.0)));
                    assert!(footer_underlay_present(&p,bar));
                    assert!(!footer_underlay_present(&p,bar.translate(vec2(0.0,80.0))));
                }
            });
            textures.finish(&mut frame);
        }
    }

    #[test]
    fn m54i_lower_pane_motion_retires_pre_transform_footer_material() {
        use egui::layers::ShapeIdx;
        for scale in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0 * scale, 200.0 * scale));
            let bar = screen.with_min_y(160.0 * scale);
            let body = screen.with_max_y(bar.top());
            let art = Rect::from_min_max(pos2(20.0 * scale, 145.0 * scale),
                pos2(300.0 * scale, 185.0 * scale));
            let texture = ctx.load_texture("synthetic-news", ColorImage::filled([8, 4], Color32::LIGHT_BLUE),
                egui::TextureOptions::NEAREST);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(body);
                let paint = footer_material_painter(&p, Some(bar), art);
                let idx = ctx.graphics(|g| g.get(p.layer_id()).map_or(ShapeIdx(0), |l| l.next_idx()));
                assert!(paint_news_art(&paint, art, texture.id(), vec2(8.0, 4.0)));
                assert!(footer_underlay_present(&p, bar));
                // Home BodyPaint::finish/translate_fade applies this exact
                // translation, pane clipping and color fade after the painter.
                ctx.graphics_mut(|g| g.entry(p.layer_id()).mutate_shape(idx, |shape| {
                    shape.transform(egui::emath::TSTransform::from_translation(vec2(12.0 * scale, 0.0)));
                    shape.clip_rect = shape.clip_rect.intersect(body);
                    egui::epaint::shape_transform::adjust_colors(&mut shape.shape,
                        |color| { if *color != Color32::PLACEHOLDER { *color = color.gamma_multiply(0.65); } });
                }));
                assert!(!footer_underlay_present(&p, bar),
                    "retired translated/clipped lower-pane art cannot authorize footer blur at {scale}");
                assert_eq!(p.clip_rect(), body, "paint witness must not alter hit geometry");
                // A genuine settled fresh picture on the same page still works.
                assert!(paint_news_art(&paint, art, texture.id(), vec2(8.0, 4.0)));
                assert!(footer_underlay_present(&p, bar));
            });
            textures.finish(&mut output);
            drop(texture);
            let mut returned = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert!(!footer_underlay_present(ui.painter(), bar),
                    "empty/reduced target pane must not inherit the news footer");
                paint_store_underlay(&ui.painter().with_clip_rect(screen), art);
                assert!(footer_underlay_present(ui.painter(), bar));
            });
            textures.finish(&mut returned);
        }
    }

    #[test]
    fn m54i_footer_requires_current_shape_not_just_original_rect() {
        use egui::layers::ShapeIdx;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 200.0));
        let bar = screen.with_min_y(160.0);
        let art = Rect::from_min_max(pos2(20.0, 140.0), pos2(280.0, 180.0));
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(screen);
            let next = || ctx.graphics(|g| g.get(p.layer_id()).map_or(ShapeIdx(0), |l| l.next_idx()));
            for mode in 0..4 {
                let idx = next();
                paint_store_underlay(&p, art);
                assert!(footer_underlay_present(&p, bar));
                ctx.graphics_mut(|g| g.entry(p.layer_id()).mutate_shape(idx, |c| match mode {
                    0 => c.shape = Shape::Noop,
                    1 => c.transform(egui::emath::TSTransform::from_translation(vec2(400.0, 0.0))),
                    2 => c.clip_rect = c.clip_rect.intersect(screen.with_max_y(bar.top())),
                    _ => egui::epaint::shape_transform::adjust_colors(&mut c.shape,
                        |color| { if *color != Color32::PLACEHOLDER { *color = color.gamma_multiply(0.5); } }),
                }));
                assert!(!footer_underlay_present(&p, bar), "retired evidence mode {mode}");
            }
            paint_store_underlay(&p, art);
            assert!(footer_underlay_present(&p, bar), "fresh opaque material still qualifies");
        });
        textures.finish(&mut frame);
    }


    #[test]
    fn home_big_art_retains_cover_uv_and_both_stage_alpha_ramps() {
        let stage = Rect::from_min_max(pos2(0.0, 0.0), pos2(120.0, 100.0));
        let art = Rect::from_min_max(pos2(-10.0,-12.0),pos2(130.0,106.0));
        let mesh = big_art_mesh(TextureId::User(1), vec2(1920.0,620.0), art, stage, stage).unwrap();
        let row = |y: f32, alpha: u8| assert!(mesh.vertices.iter().any(|v| {
            (v.pos.y - y).abs() < 0.001 && v.color.a() == alpha
        }));
        row(0.0,184);
        row(25.0,255);
        row(80.0,255);
        row(90.0,64);
        row(100.0,0);
        assert!(mesh.vertices.iter().all(|v| stage.contains(v.pos)
            && (0.0..=1.0).contains(&v.uv.x) && (0.0..=1.0).contains(&v.uv.y)));
        assert!(big_art_mesh(TextureId::User(1),vec2(300.0,450.0),art,stage,stage).is_none());
    }

    #[test]
    fn w53_home_big_art_two_layer_reflow_keeps_masks_and_live_textures_separate() {
        let ctx = egui::Context::default();
        let mut frames = crate::test_textures::FrameTextures::default();
        let mut back = None;
        let mut front = None;
        let mut retired = None;

        // One live Context: a narrow automatic layout, a manual large layout
        // while the same two sources reverse direction, then the retained
        // source alone. The caller's poses are inputs here; the material must
        // neither reset its mask at a clipped edge nor stretch the crop.
        for (index, (dpr, css, width, height)) in [
            (1.42, 1.0, 740.5, 490.0),
            (1.5, 1.5, 620.0, 500.0),
            (1.42, 1.0, 740.5, 490.0),
        ].into_iter().enumerate() {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let stage = big_art_stage(screen, 0.0, height, css);
            let clip = Rect::from_min_max(
                pos2(31.25 * css, stage.height() * 0.113),
                pos2(width - 27.5 * css, stage.height() * 0.891),
            );
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point =
                Some(dpr);
            if index == 2 {
                let old: egui::TextureHandle = front.take().unwrap();
                retired = Some(old.id());
                drop(old);
            }
            let mut expected = Vec::new();
            let mut output = ctx.run_ui(input, |ui| {
                let make = |name, size, color| {
                    ctx.load_texture(name, ColorImage::filled(size, color), egui::TextureOptions::LINEAR)
                };
                expected.clear();
                if index == 0 && back.is_none() {
                    back = Some(make("big art A", [12, 5], Color32::RED));
                    front = Some(make("big art B", [15, 6], Color32::BLUE));
                }
                let a = back.as_ref().unwrap();
                let mut ordered = vec![(a, Color32::RED, -17.0 * css)];
                if let Some(b) = &front {
                    ordered.push((b, Color32::BLUE, 15.0 * css));
                    if index == 1 {
                        ordered.reverse();
                    }
                }
                for (texture, color, offset) in ordered {
                    let art = stage.expand2(vec2(22.0 * css, 28.0 * css))
                        .translate(vec2(if index == 1 { -offset } else { offset }, 0.0));
                    let [w, h] = texture.size();
                    let pixels = vec2(w as f32, h as f32);
                    let mesh = big_art_mesh(texture.id(), pixels, art, stage, clip).unwrap();
                    expected.push((texture.id(), color, art, pixels));
                    ui.painter().with_clip_rect(clip).add(Shape::mesh(mesh));
                }
            });
            frames.with_frame(&mut output, |resident, output| {
                assert!((output.pixels_per_point - dpr).abs() < 0.001);
                if let Some(id) = retired {
                    assert!(!output.shapes.iter().any(|entry| matches!(&entry.shape,
                        Shape::Mesh(mesh) if mesh.texture_id == id)));
                }
                let actual: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Mesh(mesh) if expected.iter().any(|entry| entry.0 == mesh.texture_id) => {
                        assert_eq!(shape.clip_rect, clip);
                        Some(mesh)
                    }
                    _ => None,
                }).collect();
                assert_eq!(actual.len(), expected.len());
                for (mesh, (id, ink, art, pixels)) in actual.into_iter().zip(&expected) {
                    assert_eq!(mesh.texture_id, *id, "layers must retain paint order");
                    let image = resident.image(*id).unwrap();
                    assert_eq!(image.pixels[0], *ink);
                    assert_eq!(mesh.calc_bounds(), art.intersect(stage).intersect(clip));
                    let ratio = art.aspect_ratio() / (pixels.x / pixels.y);
                    let (u_span, v_span) = (ratio.min(1.0), ratio.recip().min(1.0));
                    for vertex in &mesh.vertices {
                        let y = (vertex.pos.y - stage.top()) / stage.height();
                        let mask = if y < 0.25 {
                            0.85 + y * 0.6
                        } else if y > 0.8 {
                            (1.0 - y) * 5.0
                        } else {
                            1.0
                        };
                        let alpha = (mask * mask * 255.0).round() as i16;
                        assert!((i16::from(vertex.color.a()) - alpha).abs() <= 1,
                            "offset clipping must not reanchor either stage ramp");
                        let u = (1.0 - u_span) * 0.5
                            + (vertex.pos.x - art.left()) / art.width() * u_span;
                        let v = (1.0 - v_span) * 0.5
                            + (vertex.pos.y - art.top()) / art.height() * v_span;
                        assert!((vertex.uv - pos2(u, v)).length() < 0.0001,
                            "offset clipping must preserve each source's cover UV");
                    }
                    for pair in mesh.vertices.chunks_exact(4).collect::<Vec<_>>().windows(2) {
                        let a = pair[0].iter().max_by(|a, b| a.pos.y.total_cmp(&b.pos.y)).unwrap().pos.y;
                        let b = pair[1].iter().min_by(|a, b| a.pos.y.total_cmp(&b.pos.y)).unwrap().pos.y;
                        assert_eq!(a, b, "adjacent mask bands must not leave a seam");
                    }
                }
            });
            if let Some(id) = retired {
                assert!(frames.image(id).is_none(), "the retired layer must be freed");
            }
        }
    }

    #[test]
    fn captured_carousel_raster_phase_translates_all_cards_without_resize() {
        for dpr in [1.0, 1.42, 2.0] {
            let a = Rect::from_min_size(pos2(26.5,406.0),vec2(480.5,224.5));
            let b = Rect::from_min_size(pos2(511.5,408.5),vec2(146.0,219.5));
            for r in [a,b] {
                let shifted = snap_measured_card_origin(r,dpr);
                assert!(((r.top()-shifted.top())*dpr - 1.0).abs() < 0.0001);
                assert_eq!(shifted.left(),r.left());
                assert_eq!(shifted.width(),r.width());
                assert!((shifted.height()-r.height()).abs() < 0.0001);
            }
        }
    }
    #[test]
    fn home_stage_anchors_mask_before_clip_and_never_from_art_height() {
        assert_eq!(big_art_stage_height(760.0, 1.0), 710.0);
        assert_eq!(big_art_stage_height(1240.0, 2.0), 1140.0);
        assert_eq!(big_art_stage_height(40.0, 1.0), 0.0);
        let art = Rect::from_min_max(pos2(-10.0, -20.0), pos2(140.0, 120.0));
        let stage = Rect::from_min_max(Pos2::ZERO, pos2(120.0, 100.0));
        let clip = Rect::from_min_max(pos2(20.0, 80.0), pos2(100.0, 90.0));
        let mesh = big_art_mesh(TextureId::User(7), vec2(600.0, 200.0), art, stage, clip).unwrap();
        assert!(mesh.vertices.iter().all(|v| clip.contains(v.pos)));
        assert!(mesh.vertices.iter().any(|v| v.pos.y == 90.0 && v.color.a() == 64));
    }

    #[test]
    fn glow_field_reuses_css_offsets_without_moving_or_resizing_the_cover() {
        let id = TextureId::User(7);
        let Shape::Mesh(mesh) = header_glow_shape(id, pos2(26.5, 406.0), 1.0) else {
            panic!("expected a texture-backed glow quad");
        };
        let actual = mesh.calc_bounds();
        let field = Rect::from_min_size(pos2(-77.5, 500.5), vec2(356.5, 178.5));
        assert_eq!(actual, field.expand2(vec2(field.width() / 10.0, field.height() / 30.0) * 12.0));
        assert_eq!(mesh.texture_id, id);
        assert!(mesh.vertices.iter().all(|v| v.color.a() == 128));
    }

    #[test]
    fn home_header_glow_has_source_bound_color_and_transparent_padding() {
        let source = vec![Color32::from_rgb(0, 90, 120); 460 * 215];
        let out = header_glow([460, 215], &source).unwrap();
        assert_eq!(out.size, [34, 54]);
        assert_eq!(out.pixels[0], Color32::TRANSPARENT);
        let center = out.pixels[27 * 34 + 17];
        assert!(center.a() > 200 && center.b() > center.r() && center.g() > center.r());
        let source_2x = vec![Color32::from_rgb(0, 90, 120); 920 * 430];
        let out_2x = header_glow([920, 430], &source_2x).unwrap();
        assert_eq!(out_2x.size, [34, 54]);
        assert_eq!(out_2x.pixels[27 * 34 + 17], center);
        // CSS `object-fit: fill` (`sp.css` `._1H3KfkJV5jxe2CR41DtUi0`) samples
        // across the full header width so left/right art regions contribute to
        // the ambient glow color.
        let mut striped = vec![Color32::from_rgb(160, 20, 20); 460 * 215];
        for y in 0..215 {
            for x in 190..270 {
                striped[y * 460 + x] = Color32::from_rgb(0, 90, 120);
            }
        }
        let fill_out = header_glow([460, 215], &striped).unwrap();
        let fill_left = fill_out.pixels[27 * 34 + 13];
        assert!(fill_left.r() > fill_left.b() && fill_left.a() > 150);
        assert!(header_glow([1, 1], &[Color32::WHITE]).is_none());
        assert!(header_glow([460, 215], &[Color32::WHITE]).is_none());
    }

    #[test]
    fn home_compat_and_count_badges_match_steamos_bounds_and_skip_absent_flags() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let featured = Rect::from_min_size(pos2(26.5, 406.0), vec2(480.5, 224.5));
        let portrait = Rect::from_min_size(pos2(981.0, 408.5), vec2(146.0, 219.5));
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(screen);
            paint_home_radial_backplate(&p, screen);
            paint_featured_card_shadow(&p, featured, 1.0);
            paint_featured_card_shine(&p, featured);
            assert!(paint_home_compat_badge(&p, featured, 1.0, false, false).is_none());
            let both = paint_home_compat_badge(&p, featured, 1.0, true, true).unwrap();
            assert!((both.left() - 459.0).abs() < 0.01);
            assert!((both.top() - 605.5).abs() < 0.01);
            assert!((both.width() - 44.5).abs() < 0.01);
            assert!((both.height() - 21.5).abs() < 0.01);
            let single = paint_home_compat_badge(&p, featured, 1.0, false, true).unwrap();
            assert!(single.width() < both.width() && featured.contains_rect(single));
            assert!(paint_home_card_count_badge(&p, portrait, 1.0, 0).is_none());
            let count = paint_home_card_count_badge(&p, portrait, 1.0, 3).unwrap();
            assert!((count.left() - 984.0).abs() < 0.01);
            assert!((count.top() - 604.5).abs() < 0.01);
            assert!((count.width() - 20.0).abs() < 0.01);
            assert!((count.height() - 20.0).abs() < 0.01);
            let dimmed = paint_home_card_count_badge_styled(&p, portrait, 1.0, 2, false).unwrap();
            assert_eq!(dimmed, count);
            paint_focused_portrait_contrast_lift(&p, portrait);
            let pill = Rect::from_min_size(pos2(644.5, 52.0), vec2(103.0, 34.0));
            paint_home_tab_pill_shadow(&p, pill, 1.0, 1.0);
            let sticky_strip = Rect::from_min_size(pos2(0.0, 40.0), vec2(1353.5, 58.0));
            paint_home_sticky_tab_backdrop(&p, sticky_strip, 1.0);
            paint_home_sticky_tab_fade(&p, sticky_strip, 1.0);
            let avatar = Rect::from_min_size(pos2(54.5, 153.5), vec2(31.0, 31.0));
            let bar = paint_home_friend_presence_bar(&p, avatar, 1.0, Color32::from_rgb(89, 191, 64));
            assert!((bar.left() - 85.5).abs() < 0.01);
            assert!((bar.width() - 2.5).abs() < 0.01);
            assert!((bar.height() - 31.0).abs() < 0.01);
        });
        textures.finish(&mut frame);
        assert!(frame.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m)
            if m.vertices.iter().any(|v| v.color == STEAMOS_COMPAT_BLUE))));
        assert!(frame.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
            if r.fill == Color32::from_black_alpha(128) && (r.rect.height() - 58.0).abs() < 0.01)));
        assert!(frame.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m)
            if (m.calc_bounds().top() - 98.0).abs() < 0.01 && (m.calc_bounds().height() - 8.0).abs() < 0.01)));
        // Premultiplied additive lift (7, 7, 7, 0) for featured card and neutral contrast(0.95) for portraits.
        assert!(frame.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m)
            if m.vertices.iter().all(|v| v.color == Color32::from_rgba_premultiplied(7, 7, 7, 0)))));
        assert!(frame.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
            if r.fill == Color32::from_rgba_unmultiplied(128, 128, 128, 13) && r.rect == portrait)));
        // Shadow horizontal spread stays <= 4.0 CSS so it never bleeds over neighboring card 1 (4.5 CSS gap).
        assert!(frame.shapes.iter().all(|s| match &s.shape {
            Shape::Rect(r)
                if r.fill.r() == 0
                    && r.fill.g() == 0
                    && r.fill.b() == 0
                    && r.rect.top() >= featured.top() - 20.0
                    && r.rect.left() < featured.left() =>
            {
                (featured.left() - r.rect.left()) <= 4.01 && (r.rect.right() - featured.right()) <= 4.01
            }
            _ => true,
        }));
        // Dimmed unfocused count badge uses brightness(0.9) ink (#C6C8C9).
        assert!(frame.shapes.iter().any(|s| matches!(&s.shape, Shape::Circle(c)
            if c.stroke.color == BADGE_RESTING_INK)));
    }

    #[test]
    fn home_compact_portrait_keeps_the_two_live_corner_badges_apart() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        let mut frame = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let p = ui.painter().with_clip_rect(screen);
                for css in [1.0, 1.5] {
                    for width in [64.0, 146.0] {
                        let card = Rect::from_min_size(pos2(20.0, 30.0), vec2(width, width * 1.5) * css);
                        assert!(paint_home_card_count_badge(&p, card, css, 0).is_none());
                        let both = paint_home_compat_badge(&p, card, css, true, true).unwrap();
                        let one = paint_home_card_count_badge(&p, card, css, 1).unwrap();
                        let many = paint_home_card_count_badge(&p, card, css, 100).unwrap();
                        let fitted = one.width() / 20.0;
                        assert_eq!(one, many);
                        assert!(card.contains_rect(both) && card.contains_rect(many));
                        assert!(both.left() - many.right() >= 2.0 * fitted - 0.001);
                        assert!((both.width() - 44.5 * fitted).abs() < 0.001);
                        if width == 146.0 {
                            assert!((fitted - css).abs() < 0.001);
                        }
                    }
                }
            },
        );
        textures.finish(&mut frame);
        for label in ["1", "99"] {
            assert!(frame.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.job.text == label)));
        }
    }

    #[test]
    fn portrait_glow_matches_steamos_m03_offsets_and_rejects_landscape_sources() {
        let portrait = vec![Color32::from_rgb(20, 110, 160); 300 * 450];
        let out = portrait_glow([300, 450], &portrait).unwrap();
        assert_eq!(out.size, [34, 54]);
        assert_eq!(out.pixels[0], Color32::TRANSPARENT);
        assert!(out.pixels[27 * 34 + 17].a() > 200);
        assert!(portrait_glow([460, 215], &vec![Color32::WHITE; 460 * 215]).is_none());
        let id = TextureId::User(9);
        let Shape::Mesh(mesh) = portrait_glow_shape(id, pos2(511.5, 408.5), 1.0) else {
            panic!("expected a texture-backed portrait glow quad");
        };
        let field = Rect::from_min_size(pos2(470.0, 480.0), vec2(187.0, 178.5));
        assert_eq!(mesh.calc_bounds(), field.expand2(vec2(field.width() / 10.0, field.height() / 30.0) * 12.0));
        assert!(mesh.vertices.iter().all(|v| v.color.a() == 128));
    }
    #[test]
    fn home_footer_blurs_actual_scene_only_within_footer_clip() {
        let width = 64;
        let height = 64;
        let mut rgba = [4, 18, 28, 255].repeat(width * height);
        for y in 0..52 {
            for x in 0..(width/2) {
                rgba[(y*width+x)*4..][..4].copy_from_slice(&[156, 77, 33, 255]);
            }
        }
        let before = rgba.clone();
        let clip = Rect::from_min_max(pos2(8.0, 52.0), pos2(56.0, 64.0));
        blur_footer(&mut rgba, width, height, clip, 0.30);
        assert!(rgba[(58*width+15)*4] > rgba[(58*width+47)*4]);
        assert!(rgba[(58*width+47)*4] > 4);
        for (i,(old,new)) in before.chunks_exact(4).zip(rgba.chunks_exact(4)).enumerate() {
            let y = i/width;
            let x = i%width;
            if y < 52 || !(8..56).contains(&x) { assert_eq!(old,new); }
            assert_eq!(new[3],255);
        }
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            enqueue_software_footer(ui.painter(), clip);
        });
        textures.finish(&mut frame);
        assert!(frame.shapes.iter().any(|s| matches!(
            &s.shape,
            Shape::Callback(cb) if cb.rect == clip && cb.callback.is::<HomeFooterBackdrop>()
        )));
    }
}
