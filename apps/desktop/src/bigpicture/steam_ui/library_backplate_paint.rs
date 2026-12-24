//! Shared Steam Library gallery material, rail, portrait and footer painting.

#[path = "library_controller_glyph_paint.rs"]
mod library_controller_glyph_paint;

use super::{SpPalette, glyphs, paint::GlyphFamily, primitives, w};
use super::super::ui_motion::SteamFocusRingSample;
use glyphs::{GlyphStyle, SteamGlyph};
use egui::{
    Align2, Color32, ColorImage, CornerRadius, FontFamily, FontId, Mesh, Painter,
    Pos2, Rect, Stroke, StrokeKind, TextureId, Vec2, pos2, vec2,
    epaint::Shadow,
    text::{LayoutJob, TextFormat},
};

pub(super) fn paint_library_backplate(
    p: &Painter,
    view: Rect,
    tabs: Rect,
    high_contrast: bool,
    scale: f32,
    header_h: f32,
) {
    if !primitives::rect_is_finite(view) || !primitives::rect_is_finite(tabs) {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let bounds = Rect::from_min_max(
        pos2(view.left(), view.top() - header_h),
        view.right_bottom(),
    );
    let clip = bounds.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    if high_contrast {
        p.rect_filled(bounds, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_1);
        return;
    }

    // Keep the body mesh independent of the dark overlay: tessellating both
    // into one mesh makes the gallery's interpolated colors drift as the
    // tab-edge vertices move, especially visible in a short window.
    let upper = [SpPalette::GREYNEUTRAL_1, Color32::from_rgb(11, 16, 22)];
    let lower = [Color32::from_rgb(13, 19, 25), SpPalette::GREYNEUTRAL_2];
    let mut gallery = egui::Mesh::default();
    add_backplate_mesh_row(&mut gallery, bounds, bounds.top(), upper);
    if view.top() > bounds.top() {
        add_backplate_mesh_row(&mut gallery, bounds, view.top(), upper);
    }
    add_backplate_mesh_row(&mut gallery, bounds, bounds.bottom(), lower);
    p.add(gallery);

    let seam = tabs.bottom() + 5.0 * s;
    let feather = (12.0 * s).min(view.height() * 0.25);
    if feather <= 0.0 || seam + feather <= bounds.top() {
        return;
    }
    let stop = |y: f32| y.clamp(bounds.top(), bounds.bottom());
    let stops = [
        bounds.top(),
        stop(seam),
        stop(seam + 0.5 * feather),
        stop(seam + feather),
    ];
    let mut tab_band = egui::Mesh::default();
    for (index, y) in stops.into_iter().enumerate() {
        if index > 0 && y == stops[index - 1] {
            continue;
        }
        let remaining = 1.0 - ((y - seam) / feather).clamp(0.0, 1.0);
        let alpha = (255.0 * remaining * remaining).round() as u8;
        add_backplate_mesh_row(
            &mut tab_band,
            bounds,
            y,
            [
                Color32::from_rgba_unmultiplied(3, 5, 7, alpha),
                Color32::from_rgba_unmultiplied(5, 8, 11, alpha),
            ],
        );
    }
    if !tab_band.indices.is_empty() {
        p.add(tab_band);
    }
}

fn add_backplate_mesh_row(mesh: &mut egui::Mesh, bounds: Rect, y: f32, ink: [Color32; 2]) {
    let index = mesh.vertices.len() as u32;
    mesh.colored_vertex(pos2(bounds.left(), y), ink[0]);
    mesh.colored_vertex(pos2(bounds.right(), y), ink[1]);
    if index >= 2 {
        mesh.add_triangle(index - 2, index - 1, index + 1);
        mesh.add_triangle(index - 2, index + 1, index);
    }
}

// Capture DOM geometry, not measured from image-diff fitting. Count slots stay
// reserved even when their values were not staged.
pub(crate) const TAB_RECT: [[f32; 4]; 7] = [
    [275.,52.,163.5,34.], [440.5,52.,130.,34.], [572.5,52.,100.5,34.],
    [675.,52.,88.5,34.], [765.5,52.,81.5,34.], [849.,52.,114.5,34.],
    [965.5,52.,113.5,34.],
];
pub(crate) const LABEL_RECT: [[f32; 4]; 7] = [
    [291.,60.,90.,18.5], [456.5,60.,50.,18.5], [588.5,60.,37.5,18.5],
    [691.,60.,25.,18.5], [781.5,60.,25.,18.5], [865.,60.,59.5,18.5],
    [981.5,60.,50.,18.5],
];
pub(crate) const COUNT_RECT: [[f32; 4]; 7] = [
    [388.5,60.5,33.5,17.], [514.5,60.5,40.,17.], [634.,60.5,23.,17.],
    [724.,60.5,23.5,17.], [814.5,60.5,16.5,17.], [933.,60.5,15.,17.],
    [1039.5,60.5,24.,17.],
];


/// Measured common CSS point scale. The adapter supplies its staged coordinate
/// origin; the live rail is positioned relative to its own pinned viewport.
pub(crate) const RECENT_REFERENCE_WIDTH: f32 = 1353.5;
const COLUMNS: [f32; 6] = [46.0, 264.0, 482.0, 699.5, 917.5, 1135.5];

/// Measured canonical DOM pill, label, and count boxes (`library.grid.default.layout.json`).
/// Both `GreatOnDeck` and `SteamOsCompatible` share the exact measured CSS coordinates
/// without introducing a half-pixel left offset.
fn rail_css_rects(_lead: RecentRailCategory, index: usize) -> [[f32; 4]; 3] {
    [TAB_RECT[index], LABEL_RECT[index], COUNT_RECT[index]]
}

/// Official tab counts are ungrouped decimals, regardless of the label locale.
pub(crate) fn count_label(count: usize) -> String {
    count.to_string()
}

fn css_rect(origin: Pos2, scale: f32, [x, y, w, h]: [f32; 4]) -> Rect {
    Rect::from_min_size(origin + vec2(x * scale, y * scale), vec2(w * scale, h * scale))
}

pub(crate) fn recent_grid_metrics(scale: f32) -> (f32, f32, Vec2, f32) {
    (COLUMNS[0] * scale, 45.9 * scale, vec2(172.0 * scale, 258.0 * scale), 42.0 * scale)
}

pub(crate) fn recent_column_offset(column: usize, scale: f32) -> f32 {
    (COLUMNS[column] - COLUMNS[0]) * scale
}

pub(crate) fn captured_card_rect(origin: Pos2, unit: f32, index: usize, focused: bool) -> Rect {
    let resting = css_rect(origin, unit, [
        COLUMNS[index % COLUMNS.len()], 148.5 + 300.0 * (index / COLUMNS.len()) as f32, 172.0, 258.0,
    ]);
    if focused { settled_recent_focus_rect(resting, unit, false) } else { resting }
}

/// The measured focus transform is relative to the real resting cell (172脳258 to
/// 181脳271.5 CSS, including the half-pixel vertical bias). It never changes hit
/// registration, scroll or focus identity, and is not applied during animation.
pub(crate) fn settled_recent_focus_rect(resting: Rect, unit: f32, reduced_motion: bool) -> Rect {
    if reduced_motion || !resting.is_finite() || !resting.is_positive() || !unit.is_finite() || unit <= 0.0 {
        return resting;
    }
    Rect::from_min_size(resting.min - vec2(4.5, 7.0) * unit,
        resting.size() + vec2(9.0, 13.5) * unit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecentRailCategory {
    GreatOnDeck, SteamOsCompatible, AllGames, Installed, Favorites, Collections, NonSteam, Soundtracks, RemotePlay,
}

#[derive(Clone, Copy)]
pub(crate) struct RailTab<'a> {
    pub(crate) category: RecentRailCategory,
    pub(crate) label: &'a str,
    pub(crate) count: Option<usize>,
}

fn recent_rail_has_canonical_slots(tabs: &[RailTab<'_>; 7]) -> bool {
    use RecentRailCategory::*;
    let lead = tabs[0].category;
    matches!(lead, GreatOnDeck | SteamOsCompatible)
        && tabs.map(|tab| tab.category) == [lead, AllGames, Installed, Favorites, Collections, NonSteam, Soundtracks]
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_recent_rail(
    p: &Painter, origin: Pos2, s: f32, tabs: [RailTab<'_>; 7], active: usize,
    family: GlyphFamily, flanks: [SteamGlyph; 2],
    mut register_focus: impl FnMut(usize, Rect) -> bool,
) {
    if !recent_rail_has_canonical_slots(&tabs) || active >= tabs.len()
        || !origin.x.is_finite() || !origin.y.is_finite() || !s.is_finite() || s <= 0.0 { return; }
    let lead = tabs[0].category;
    let bold = FontId::new(12.0 * s, FontFamily::Name("bold".into()));
    for (bounds, glyph) in [[38.0, 58.5, 27.0, 20.5], [1289.5, 58.5, 26.0, 20.5]]
        .into_iter().zip(flanks)
    {
        glyphs::paint_glyph(p, css_rect(origin, s, bounds), glyph, family, GlyphStyle::FooterLight, s);
    }
    for (i, tab) in tabs.into_iter().enumerate() {
        let [pill_css, label_css, count_css] = rail_css_rects(lead, i);
        let pill = css_rect(origin, s, pill_css);
        let focused = register_focus(i, Rect::from_center_size(pill.center(), pill.size().max(vec2(0.0, 44.0 * s))));
        let radius = (pill.height() / 2.0).round() as u8;
        if focused {
            p.rect_filled(pill, radius, SpPalette::FOCUS_BG);
        } else if i == active {
            p.rect_filled(pill, radius, SpPalette::SURFACE_TRANSLUCENT_15);
        }
        let ink = if focused { SpPalette::FOCUS_INK } else if i == active { Color32::WHITE }
            else { Color32::from_rgb(220, 222, 223) };
        let p = p.with_clip_rect(pill.intersect(p.clip_rect()));
        let label_rect = css_rect(origin, s, label_css);
        let count_rect = css_rect(origin, s, count_css);
        // Reserve space before the count column so wider Latin/CJK fallback
        // fonts tighten tracking cleanly rather than clipping the final glyph.
        let label_clip = Rect::from_min_max(
            pos2(label_rect.left(), pill.top()),
            pos2((count_rect.left() - 2.0 * s).max(label_rect.right()), pill.bottom()),
        );
        paint_tracked_text(&p, label_rect, label_clip, &tab.label.to_uppercase(),
            bold.clone(), 0.5 * s, ink);
        if let Some(count) = tab.count {
            let count_clip = Rect::from_min_max(
                pos2(count_rect.left(), pill.top()),
                pos2(pill.right(), pill.bottom()),
            );
            paint_tracked_text(&p, count_rect, count_clip, &count_label(count),
                bold.clone(), 0.5 * s, if focused { ink } else { Color32::from_rgb(139, 146, 154) });
        }
    }
}

pub(crate) fn paint_recent_heading(p: &Painter, origin: Pos2, s: f32, label: &str) {
    let recent = css_rect(origin, s, [38.0, 112.0, 28.0, 18.5]);
    let heading_clip = Rect::from_min_max(
        pos2(recent.left(), recent.top() - 4.0 * s),
        pos2(recent_rule_rect(origin, s).left() - 2.0 * s, recent.bottom() + 4.0 * s),
    );
    paint_tracked_text(p, recent, heading_clip, &label.to_uppercase(),
        FontId::proportional(12.0 * s), 2.0 * s, Color32::from_white_alpha(153));
    p.add(recent_rule_mesh(recent_rule_rect(origin, s)));
}

/// Paint the full viewport's Library material, clipped by the caller's
/// actual layer. No screenshot buffer or account state participates.
pub(crate) fn paint_recent_backplate(p: &Painter, screen: Rect, unit: f32, tab_wash: bool) {
    const N: u32 = 16;
    let mut mesh = Mesh::default();
    for row in 0..=N {
        for col in 0..=N {
            let u = col as f32 / N as f32;
            let v = row as f32 / N as f32;
            let t = (u / 1.5542).hypot(v).min(1.0);
            mesh.colored_vertex(screen.min + vec2(screen.width() * u, screen.height() * v),
                w::mix(SpPalette::GREYNEUTRAL_1, SpPalette::GREYNEUTRAL_2, t));
            if row < N && col < N {
                let a = row * (N + 1) + col;
                mesh.add_triangle(a, a + 1, a + N + 2);
                mesh.add_triangle(a, a + N + 2, a + N + 1);
            }
        }
    }
    p.add(mesh);
    if tab_wash {
        // Header and tab washes abut at y=40; the 4/8 CSS shadow
        // fades below y=98 instead of darkening the full scrolling body.
        let cover = Rect::from_min_size(screen.min, vec2(screen.width(), 98.0 * unit));
        p.rect_filled(cover, 0, Color32::from_black_alpha(128));
        let fade = Rect::from_min_size(cover.left_bottom(), vec2(screen.width(), 9.0 * unit));
        w::gradient(p, fade, Color32::from_black_alpha(128), Color32::TRANSPARENT, false);
    }
}

pub(crate) fn paint_recent_card_art(
    p: &Painter, shown: Rect, texture: TextureId, [w, h]: [usize; 2], focused: bool,
) {
    if focused && shown.is_finite() && shown.is_positive() {
        // BasicUI `.Focusable:focus` elevation: `box-shadow: 0 16px 24px 0 rgba(0,0,0,.5)`
        // painted beneath the focused portrait and above its ambient glow.
        let unit = (shown.width() / 181.0).clamp(0.25, 4.0);
        let drop = Shadow {
            offset: [0, (16.0 * unit).round().clamp(-127.0, 127.0) as i8],
            blur: (28.0 * unit).round().clamp(1.0, 255.0) as u8,
            spread: 0,
            color: Color32::from_black_alpha(124),
        };
        p.add(drop.as_shape(shown, CornerRadius::ZERO));
    }
    let sized = egui::load::SizedTexture::new(texture, vec2(w as f32, h as f32));
    super::library_material_paint::paint_portrait(p, shown, sized, p.pixels_per_point(), focused);
}

pub(crate) fn paint_focus_glow(
    p: &Painter, resting_card: Rect, unit: f32, texture: TextureId,
) {
    p.image(texture, focus_glow_rect(resting_card, unit),
        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
}

fn paint_recent_focus_rim(p: &Painter, shown: Rect, unit: f32, ring: SteamFocusRingSample) {
    // Match Chromium's integer device-pixel outline snapping (`floor(css * dpr) / dpr`)
    // for `outline: 2px solid; outline-offset: 2px;`. At `dpr = 1.0`, this equals `2.0 * unit`.
    let dpr = p.pixels_per_point();
    let snap_outline = |logical: f32| {
        if dpr.is_finite() && dpr > 0.0 {
            (logical * dpr).floor().max(1.0) / dpr
        } else {
            logical
        }
    };
    let offset = snap_outline(2.0 * unit);
    let width = snap_outline(ring.outline_width_px * unit);
    p.rect_stroke(shown.expand(offset), 0,
        Stroke::new(width,
            Color32::from_white_alpha((ring.outline_alpha * 255.0).round() as u8)), StrokeKind::Outside);
}

pub(crate) fn paint_recent_date_strip(
    p: &Painter, card: Rect, focused: bool, unit: f32, date: Option<&str>,
) {
    let rect = bound_library_date_rect(card, focused, unit);
    super::library_material_paint::paint_recent_date_face(p, rect, unit, focused, date);
}
fn tracked_layout(p: &Painter, label: &str, font: FontId, tracking: f32, ink: Color32) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::default();
    job.append(label, 0., TextFormat { font_id: font, color: ink,
        extra_letter_spacing: tracking, ..Default::default() });
    p.layout_job(job)
}

pub(crate) fn recent_rail_fits(p: &Painter, unit: f32, tabs: &[RailTab<'_>; 7]) -> bool {
    if !recent_rail_has_canonical_slots(tabs) { return false; }
    let font = FontId::new(12.0 * unit, FontFamily::Name("bold".into()));
    let fits = |value: &str, width: f32| {
        tracked_layout(p, value, font.clone(), 0.5 * unit, Color32::WHITE).size().x <= width * unit + 0.5
    };
    tabs.iter().enumerate().all(|(i, tab)| {
        fits(&tab.label.to_uppercase(), LABEL_RECT[i][2])
            && tab.count.is_none_or(|count| fits(&count_label(count), COUNT_RECT[i][2]))
    })
}

pub(crate) fn recent_heading_fits(p: &Painter, unit: f32, label: &str) -> bool {
    tracked_layout(p, &label.to_uppercase(), FontId::proportional(12.0 * unit),
        2.0 * unit, Color32::WHITE).size().x <= 28.0 * unit + 0.5
}

fn paint_tracked_text(
    p: &Painter, bounds: Rect, clip_bounds: Rect, label: &str, font: FontId, tracking: f32, ink: Color32,
) {
    let mut galley = tracked_layout(p, label, font.clone(), tracking, ink);
    // If a fallback face (e.g. Inter-Bold vs Motiva Sans) exceeds the measured
    // label box with extra tracking, ease tracking down toward 0 before clipping.
    let chars = label.chars().count();
    if galley.size().x > bounds.width() && tracking > 0.0 && chars > 1 {
        let reduced = (tracking - (galley.size().x - bounds.width()) / (chars - 1) as f32).max(0.0);
        galley = tracked_layout(p, label, font.clone(), reduced, ink);
    }
    // Center on the uniform font line height, then compensate only for fallback
    // CJK script ink that sits noticeably below the Latin optical midline
    // (clamped to <= 0.85 CSS px so per-glyph bounds never jitter adjacent tabs).
    let s = (font.size / 12.0).max(0.5);
    let optical_lift = if galley.mesh_bounds.is_positive() {
        (galley.mesh_bounds.center().y - galley.size().y * 0.5 - 0.5 * s).clamp(0.0, 0.85 * s)
    } else {
        0.0
    };
    let origin = pos2(bounds.left(), bounds.center().y - galley.size().y * 0.5 - optical_lift);
    p.with_clip_rect(clip_bounds.intersect(p.clip_rect())).galley(origin, galley, ink);
}

pub(crate) fn recent_rule_rect(origin: Pos2, s: f32) -> Rect {
    // AppGridSectionHeader is [12,102,1329.5,38.5], label [38,112,28,18.5].
    // Public CSS Rule: margin-inline-start 10px, flex-grow 1, height 1px,
    // align-self center. Captured rule is visible at physical rows 171-172.
    css_rect(origin, s, [76., 120.75, 1265.5, 1.])
}

pub(crate) fn recent_rule_mesh(bounds: Rect) -> Mesh {
    let mut mesh = Mesh::default();
    let start = Color32::from_rgba_unmultiplied(126, 102, 102, 51);
    mesh.colored_vertex(bounds.left_top(), start);
    mesh.colored_vertex(bounds.right_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(bounds.right_bottom(), Color32::TRANSPARENT);
    mesh.colored_vertex(bounds.left_bottom(), start);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    mesh
}

pub(crate) fn bound_library_date_rect(card: Rect, focused: bool, unit: f32) -> Rect {
    // Installed/Recent DOM: the resting face is flush with the cover;
    // the focused face starts 4.5 CSS px below the enlarged cover.
    let (gap, height) = if focused { (4.5, 25.5) } else { (0.0, 24.0) };
    Rect::from_min_size(
        card.left_bottom() + vec2(0.0, gap * unit),
        vec2(card.width(), height * unit),
    )
}

/// Current live egui pass provides no prior-layer framebuffer view. Share the
/// translucent base/edge without falsely substituting a picture or a GPU readback.
pub(crate) fn paint_live_library_footer_glass(p: &Painter, bar: Rect) {
    paint_library_footer_glass(&p.with_clip_rect(bar.intersect(p.clip_rect())), bar, false);
}

pub(crate) fn paint_library_footer_glass(p: &Painter, bar: Rect, sample_backdrop: bool) {
    let dpr = p.pixels_per_point();
    if !dpr.is_finite() || dpr <= 0.0 || !bar.is_finite() { return; }
    // Both the existing blur marker and the wash begin on the first complete
    // framebuffer row. Keep the one-physical-pixel edge on that same seam.
    let top = (bar.top() * dpr - 1e-4).ceil() / dpr;
    let bar = Rect::from_min_max(pos2(bar.left(), top), bar.max);
    let clip = bar.intersect(p.clip_rect());
    if !bar.is_positive() || !clip.is_finite() || !clip.is_positive() { return; }
    let p = p.with_clip_rect(clip);
    // BasicFooter: .5 black over the already-painted grid. Do not layer
    // the generic charcoal wash on top. The typed marker tells the
    // render-only CPU rasterizer to sample only the already-painted
    // Library backdrop. A sample replaces pixels, so only request it on
    // a fully opaque painter; during a fade retain the scaled wash/edge.
    if sample_backdrop && p.opacity() >= 0.999 {
        p.add(egui::PaintCallback {
            rect: bar,
            callback: std::sync::Arc::new(FooterBackdrop),
        });
    }
    p.rect_filled(bar, 0, Color32::from_black_alpha(128));
    let mut edge = Mesh::default();
    let h = bar.height().min(1.0 / dpr);
    for (i, u) in [0.0, 0.25, 0.75, 1.0].into_iter().enumerate() {
        let x = bar.left() + bar.width() * u;
        let color = Color32::from_white_alpha(if i == 0 || i == 3 { 0 } else { 13 });
        edge.colored_vertex(pos2(x, bar.top()), color);
        edge.colored_vertex(pos2(x, bar.top() + h), color);
        if i != 0 {
            let n = (2 * i) as u32;
            edge.add_triangle(n - 2, n, n + 1);
            edge.add_triangle(n - 2, n + 1, n - 1);
        }
    }
    p.add(edge);
}

// BasicUI focus sheen (`WYgDg9NyCcMIVuMyZ_NBC::after`) settles at
// `background-size: 300% 100%; background-position: -180% 0%; opacity: .8;`
// with a `-45deg` white overlay band: the top-left corner sits on the 30%->36%
// shoulder (`0.3 * 0.8 = 0.24`), fading smoothly into the `0.2 * 0.8 = 0.16`
// tail across the rest of the capsule. Pure analytical overlay, zero fake art.
fn settled_sheen_at(p: Color32, u: f64, v: f64) -> Color32 {
    let diag = (1.0 - (u + v) / 0.55).clamp(0.0, 1.0);
    let weight = 0.16 + 0.08 * diag;
    let alpha = f64::from(p.a());
    let lift = |val: u8| {
        let val = f64::from(val);
        ((1.0 - weight) * val + weight * (val * 2.0).min(alpha)).round() as u8
    };
    Color32::from_rgba_premultiplied(lift(p.r()), lift(p.g()), lift(p.b()), p.a())
}

// `filter: blur(50px)` executes in local element coordinates before
// `transform: translateY(20%) scale(0.8)`, yielding a 40 CSS px screen-space
// Gaussian sigma while keeping the expanded padding envelope unchanged.
const GLOW_BLUR_CSS: f32 = 50.0;
const GLOW_SCALED_SIGMA_CSS: f32 = GLOW_BLUR_CSS * 0.8;
const GLOW_SAMPLE_CSS: f32 = 4.0;
const GLOW_PADDING_CSS: f32 = 3.0 * GLOW_BLUR_CSS;

pub(crate) fn focus_glow_rect(resting_card: Rect, s: f32) -> Rect {
    // CSS translateY(20%) scale(.8) transforms the resting portrait as a unit.
    Rect::from_center_size(
        resting_card.center() + vec2(0.0, 0.2 * resting_card.height()),
        resting_card.size() * 0.8,
    ).expand(GLOW_PADDING_CSS * s)
}

fn separable_glow(sample: impl Fn(Pos2) -> [f64; 4]) -> ColorImage {
    // One low-frequency premultiplied material sample per 4 CSS px.
    // The input's 2:3 aspect is retained; no reference or output frame pixels.
    const ART_W: usize = 34;
    const ART_H: usize = 52;
    const PAD: usize = 38;
    const W: usize = ART_W + 2 * PAD;
    const H: usize = ART_H + 2 * PAD;
    let mut src = vec![[0.0; 4]; W * H];
    for y in 0..ART_H {
        for x in 0..ART_W {
            let u = (x as f32 + 0.5) / ART_W as f32;
            let v = (y as f32 + 0.5) / ART_H as f32;
            let c = sample(pos2(u, v));
            // CSS saturate(3) then brightness(2). Premultiplied channels keep
            // the color kernel and coverage consistent at the image boundary.
            let luma = 0.213 * c[0] + 0.715 * c[1] + 0.072 * c[2];
            src[(y + PAD) * W + x + PAD] = [
                (2.0 * (luma + 3.0 * (c[0] - luma))).clamp(0.0, c[3]),
                (2.0 * (luma + 3.0 * (c[1] - luma))).clamp(0.0, c[3]),
                (2.0 * (luma + 3.0 * (c[2] - luma))).clamp(0.0, c[3]),
                c[3],
            ];
        }
    }
    let sigma = f64::from(GLOW_SCALED_SIGMA_CSS / GLOW_SAMPLE_CSS);
    let radius = (3.0 * sigma).ceil() as isize;
    let mut weights: Vec<_> = (-radius..=radius)
        .map(|i| (-0.5 * (i as f64 / sigma).powi(2)).exp()).collect();
    let total: f64 = weights.iter().sum();
    weights.iter_mut().for_each(|n| *n /= total);
    let pass = |input: &[[f64; 4]], x_axis| {
        let mut output = vec![[0.0; 4]; W * H];
        for y in 0..H {
            for x in 0..W {
                for (k, weight) in weights.iter().enumerate() {
                    let offset = k as isize - radius;
                    let (sx, sy) = if x_axis {
                        (x as isize + offset, y as isize)
                    } else {
                        (x as isize, y as isize + offset)
                    };
                    if sx >= 0 && sy >= 0 && sx < W as isize && sy < H as isize {
                        let pixel = input[sy as usize * W + sx as usize];
                        for (out, value) in output[y * W + x].iter_mut().zip(pixel) {
                            *out += value * weight;
                        }
                    }
                }
            }
        }
        output
    };
    let pixels = pass(&pass(&src, true), false).into_iter().map(|px| {
        let [r, g, b, a] = px.map(|v| v.round().clamp(0.0, 255.0) as u8);
        Color32::from_rgba_premultiplied(r.min(a), g.min(a), b.min(a), a)
    }).collect();
    ColorImage::new([W, H], pixels)
}


/// Shared low-pass portrait material. Pixels come from the already-authorized
/// source, not a game-specific color. A malformed or too large source fails clear.
pub(crate) fn focus_surfaces(size: [usize; 2], pixels: &[Color32]) -> Option<(ColorImage, ColorImage)> {
    let [w, h] = size;
    if w == 0 || h == 0 || w.checked_mul(h) != Some(pixels.len()) || pixels.len() > 4_000_000 {
        return None;
    }
    let sample = |uv: Pos2| {
        let x = (f64::from(uv.x) * w as f64 - 0.5).clamp(0.0, (w - 1) as f64);
        let y = (f64::from(uv.y) * h as f64 - 0.5).clamp(0.0, (h - 1) as f64);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (dx, dy) = (x - x0 as f64, y - y0 as f64);
        let [a, b, c, d] = [y0 * w + x0, y0 * w + x1, y1 * w + x0, y1 * w + x1]
            .map(|i| pixels[i].to_array().map(f64::from));
        std::array::from_fn(|i| {
            (a[i] * (1.0 - dx) + b[i] * dx) * (1.0 - dy)
                + (c[i] * (1.0 - dx) + d[i] * dx) * dy
        })
    };
    let mut sheened = Vec::with_capacity(pixels.len());
    for y in 0..h {
        let v = (y as f64 + 0.5) / h as f64;
        for x in 0..w {
            let u = (x as f64 + 0.5) / w as f64;
            sheened.push(settled_sheen_at(pixels[y * w + x], u, v));
        }
    }
    let capsule = ColorImage::new(size, sheened);
    Some((capsule, separable_glow(sample)))
}
// Owns no code pointer, data source, or I/O, just a sealed layer marker.
pub(crate) struct FooterBackdrop;

#[allow(dead_code)] // compositor with same-frame sample access
pub(crate) fn blur_footer_band(frame: &mut [u8], [width, height]: [usize; 2], clip: Rect, dpr: f32) {
    if width == 0 || height == 0 || !clip.is_finite() || !dpr.is_finite() || dpr <= 0.0
        || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(frame.len())
    { return; }
    // CSS backdrop-filter: blur(100px) in the same physical viewport.
    // The effect is low-pass only, so box-sample the already-painted scene
    // at 8 CSS px, convolve with a normalized separable Gaussian, and
    // interpolate only pixels owned by the footer. Content/glyphs after
    // this marker are composited normally, never fed back into the blur.
    let step = (8.0 * dpr).round().max(1.0) as usize;
    let dw = width.div_ceil(step);
    let dh = height.div_ceil(step);
    let mut source = vec![[0.0_f32; 3]; dw * dh];
    for by in 0..dh {
        for bx in 0..dw {
            let (x0, y0) = (bx * step, by * step);
            let (x1, y1) = ((x0 + step).min(width), (y0 + step).min(height));
            let mut rgb = [0_u32; 3];
            for y in y0..y1 {
                for x in x0..x1 {
                    let at = (y * width + x) * 4;
                    for (sum, value) in rgb.iter_mut().zip(&frame[at..at + 3]) {
                        *sum += u32::from(*value);
                    }
                }
            }
            source[by * dw + bx] = rgb.map(|v| v as f32 / ((x1 - x0) * (y1 - y0)) as f32);
        }
    }
    let sigma = (100.0 * dpr / step as f32).clamp(1.0, 30.0);
    let radius = (3.0 * sigma).ceil() as isize;
    let mut weights: Vec<f32> = (-radius..=radius).map(|i| {
        (-0.5 * (i as f32 / sigma).powi(2)).exp()
    }).collect();
    let sum: f32 = weights.iter().sum();
    weights.iter_mut().for_each(|w| *w /= sum);
    let pass = |input: &[[f32; 3]], horizontal: bool| {
        let mut output = vec![[0.0; 3]; dw * dh];
        for y in 0..dh {
            for x in 0..dw {
                // Normalize over in-bounds viewport blocks rather than repeating
                // the bottom border strip past the viewport edge.
                let mut wsum = 0.0_f32;
                let mut acc = [0.0_f32; 3];
                for (k, &w) in weights.iter().enumerate() {
                    let off = k as isize - radius;
                    let (sx, sy) = if horizontal {
                        (x as isize + off, y as isize)
                    } else {
                        (x as isize, y as isize + off)
                    };
                    if sx < 0 || sy < 0 || sx >= dw as isize || sy >= dh as isize {
                        continue;
                    }
                    wsum += w;
                    for (out, sample) in acc.iter_mut().zip(input[sy as usize * dw + sx as usize]) {
                        *out += sample * w;
                    }
                }
                if wsum > 0.0 {
                    output[y * dw + x] = acc.map(|v| v / wsum);
                }
            }
        }
        output
    };
    let smooth = pass(&pass(&source, true), false);
    let lo = |v: f32| (v - 0.5).ceil().max(0.0) as usize;
    for y in lo(clip.top())..lo(clip.bottom()).min(height) {
        let v = ((y as f32 + 0.5) / step as f32 - 0.5).clamp(0.0, (dh - 1) as f32);
        let (y0, y1) = (v.floor() as usize, (v.floor() as usize + 1).min(dh - 1));
        let fy = v.fract();
        for x in lo(clip.left())..lo(clip.right()).min(width) {
            let u = ((x as f32 + 0.5) / step as f32 - 0.5).clamp(0.0, (dw - 1) as f32);
            let (x0, x1) = (u.floor() as usize, (u.floor() as usize + 1).min(dw - 1));
            let fx = u.fract();
            let a = smooth[y0 * dw + x0];
            let b = smooth[y0 * dw + x1];
            let c = smooth[y1 * dw + x0];
            let d = smooth[y1 * dw + x1];
            let at = (y * width + x) * 4;
            for chan in 0..3 {
                let top = a[chan] * (1.0 - fx) + b[chan] * fx;
                let bottom = c[chan] * (1.0 - fx) + d[chan] * fx;
                frame[at + chan] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

pub(crate) fn focused_badge_shell(card: Rect, s: f32) -> Rect {
    Rect::from_min_size(card.right_bottom() - vec2(58. * s, 30.5 * s), vec2(53.5 * s, 26.5 * s))
}

pub(crate) fn left_badge_rect(shell: Rect, s: f32) -> Rect {
    Rect::from_min_size(shell.min + vec2(4.5 * s, 2. * s), vec2(24. * s, 22. * s))
}

pub(crate) fn right_badge_rect(shell: Rect, s: f32) -> Rect {
    Rect::from_min_size(shell.min + vec2(30.5 * s, 2.5 * s), vec2(21. * s, 21. * s))
}

// SteamUI's compatible icon is a radius-9 circle with a transparent check
// cutout in a 20x20 viewBox. Even-odd strips preserve that actual cutout over
// the translucent badge shell instead of painting opaque check pixels.
pub(crate) fn compatible_mesh(rect: Rect) -> Mesh {
    const CHECK: [[f32; 2]; 6] = [
        [8.33342, 11.9222], [14.4945, 5.76667], [16.4556, 7.72779],
        [8.33342, 15.8556], [3.26675, 10.7833], [5.22786, 8.82223],
    ];
    let circle: Vec<[f32; 2]> = (0..64).map(|i| {
        let a = i as f32 * std::f32::consts::TAU / 64.;
        [10. + 9. * a.cos(), 10. + 9. * a.sin()]
    }).collect();
    let contours: [&[[f32; 2]]; 2] = [&circle, &CHECK];
    even_odd_mesh(rect, 20., &contours, STEAMOS_COMPAT_COLOR)
}

pub(crate) fn controller_mesh(rect: Rect) -> Mesh {
    // The captured SVG is 24x22 CSS and the real viewBox is square.
    // Default SVG preserveAspectRatio xMidYMid meet keeps the source ratio.
    let side = rect.width().min(rect.height());
    let square = Rect::from_center_size(rect.center(), vec2(side, side));
    even_odd_mesh(square, 36., library_controller_glyph_paint::CONTOURS, CONTROLLER_FULL_COLOR)
}

fn even_odd_mesh(rect: Rect, viewbox: f32, contours: &[&[[f32; 2]]], color: Color32) -> Mesh {
    let mut levels: Vec<f32> = contours.iter().flat_map(|p| p.iter().map(|v| v[1])).collect();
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
            for (x, y) in [(x_at(pair[0], lo), lo), (x_at(pair[1], lo), lo),
                (x_at(pair[1], hi), hi), (x_at(pair[0], hi), hi)] {
                // SVG clips to its viewport. The captured controller contour
                // overshoots the 36px viewBox (one flattened point is at
                // x=36.2), so clamp after scanline evaluation rather than
                // letting the mesh paint outside the scaled viewport.
                let x = x.clamp(0., viewbox);
                let y = y.clamp(0., viewbox);
                mesh.colored_vertex(rect.min + vec2(x * rect.width() / viewbox, y * rect.height() / viewbox),
                    color);
            }
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
    }
    mesh
}




pub(crate) const STEAMOS_COMPAT_COLOR: Color32 = Color32::from_rgb(25, 159, 255);
pub(crate) const CONTROLLER_FULL_COLOR: Color32 = Color32::from_rgb(220, 222, 223);
/// Only explicitly observed positive indications are drawn. Deck Verified,
/// installation state and friend counts are not substitutes for these inputs.
#[derive(Clone, Copy, Default)]
pub(crate) struct RecentBadgeState {
    pub(crate) controller_full: bool,
    pub(crate) steam_os_compatible: bool,
    pub(crate) group_count: Option<u8>,
}

impl RecentBadgeState {
    fn focused_layout(self, card: Rect, unit: f32) -> Option<(Rect, Option<Rect>, Option<Rect>)> {
        let pair = focused_badge_shell(card, unit);
        let controller = left_badge_rect(pair, unit);
        let steam_os = right_badge_rect(pair, unit);
        match (self.controller_full, self.steam_os_compatible) {
            (false, false) => None,
            (true, true) => Some((pair, Some(controller), Some(steam_os))),
            (show_controller, _) => {
                let icon = if show_controller { controller } else { steam_os };
                let width = icon.width() + 9.0 * unit;
                let shell = Rect::from_min_max(pos2(pair.right() - width, pair.top()), pair.max);
                let icon = icon.translate(vec2(shell.center().x - icon.center().x, 0.0));
                Some((shell, show_controller.then_some(icon), (!show_controller).then_some(icon)))
            }
        }
    }

    /// Leave room for the existing live status badges without relabeling
    /// them or covering them with a controller/SteamOS indication.
    pub(crate) fn focused_right_reserve(self, card: Rect, unit: f32) -> f32 {
        self.focused_layout(card, unit).map_or(0.0, |(shell, _, _)| card.right() - shell.left())
    }
}

pub(crate) struct RecentCardDecor<'a> {
    pub(crate) focused: bool,
    pub(crate) rim: Option<SteamFocusRingSample>,
    pub(crate) badges: RecentBadgeState,
    pub(crate) date: Option<&'a str>,
    pub(crate) reserve_date_strip: bool,
}

pub(crate) fn paint_recent_card_decorations(p: &Painter, card: Rect, unit: f32, decor: RecentCardDecor<'_>) {
    if !card.is_finite() || !card.is_positive() || !unit.is_finite() || unit <= 0.0 { return; }
    if decor.focused && let Some(rim) = decor.rim {
        paint_recent_focus_rim(p, card, unit, rim);
    }
    if decor.focused && let Some((shell, controller, steam_os)) = decor.badges.focused_layout(card, unit) {
        p.rect_filled(shell, (shell.height() / 2.).round() as u8, Color32::from_black_alpha(179));
        if let Some(icon) = controller { p.add(controller_mesh(icon)); }
        if let Some(icon) = steam_os { p.add(compatible_mesh(icon)); }
    }
    if let Some(count) = decor.badges.group_count.filter(|count| (2..=99).contains(count)) {
        paint_corner_count(p, card, unit, count);
    }
    if decor.reserve_date_strip || decor.date.is_some() {
        paint_recent_date_strip(p, card, decor.focused, unit, decor.date);
    }
}

fn paint_corner_count(
    p: &Painter, card: Rect, s: f32, count: u8,
) {
    let center = card.left_bottom() + vec2((4.0 + 11.75) * s, -(4.0 + 11.75) * s);
    let ink = Color32::from_rgb(220, 222, 223);
    let p = p.with_clip_rect(card.intersect(p.clip_rect()));
    p.circle(center, 11.75 * s, Color32::from_black_alpha(77), egui::Stroke::new(0.704225 * s, ink));
    p.text(center, Align2::CENTER_CENTER, count.to_string(), FontId::proportional(14.0 * s), ink);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w54_r48_rail_tracks_observed_tab_and_count_positions_without_changing_order() {
        use RecentRailCategory::*;
        for index in 0..7 {
            let [pill, label, count] = rail_css_rects(SteamOsCompatible, index);
            assert_eq!([pill, label, count], [TAB_RECT[index], LABEL_RECT[index], COUNT_RECT[index]]);
            assert!(label[0] >= pill[0] && count[0] + count[2] <= pill[0] + pill[2]);
            assert_eq!(rail_css_rects(GreatOnDeck, index), [TAB_RECT[index], LABEL_RECT[index], COUNT_RECT[index]]);
        }
    }

    #[test]
    fn w54_r48_projection_and_live_share_raster_uv_and_keep_later_focus_texture() {
        use egui::{Shape, load::SizedTexture};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.42);
        let first = captured_card_rect(Pos2::ZERO, 1.0, 0, false);
        let later = captured_card_rect(Pos2::ZERO, 1.0, 7, false);
        let focused = settled_recent_focus_rect(later, 1.0, false);
        let id_a = TextureId::User(401);
        let id_b = TextureId::User(407);
        let mut out = ctx.run_ui(input, |ui| {
            let p = ui.painter();
            let tex = SizedTexture::new(id_a, vec2(600.0, 800.0));
            assert!(super::super::library_material_paint::paint_resting_portrait(p, first, tex, p.pixels_per_point()));
            paint_recent_card_art(p, first, id_a, [600, 800], false);
            paint_recent_card_art(p, focused, id_b, [600, 800], true);
            paint_recent_card_art(p, later, TextureId::User(999), [0, 800], false);
        });
        out.textures_delta.clear();
        let art: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            Shape::Mesh(mesh) if matches!(mesh.texture_id, TextureId::User(_)) => Some(mesh),
            _ => None,
        }).collect();
        assert_eq!(art.len(), 3);
        assert_eq!((art[0].texture_id, art[1].texture_id, art[2].texture_id), (id_a, id_a, id_b));
        assert_eq!(art[0].vertices, art[1].vertices);
        assert_eq!(art[2].calc_bounds(), focused);
        assert!(art[2].vertices.iter().all(|v| v.color == Color32::WHITE));
        assert!(art[0].vertices.iter().all(|v| v.color == Color32::from_gray(230)));
    }

    #[test]
    fn six_live_columns_and_capture_share_the_measured_offsets_and_pitch() {
        for unit in [0.67, 1.0, 1.42, 2.0] {
            let origin = pos2(12.0, 5.0);
            let (gutter, _, card, row_gap) = recent_grid_metrics(unit);
            let near = |a: f32, b: f32| assert!((a - b).abs() < 0.001, "{a} != {b}");
            for i in 0..12 {
                let rect = captured_card_rect(origin, unit, i, false);
                near(rect.left(), origin.x + gutter + recent_column_offset(i % 6, unit));
                near(rect.width(), card.x);
                near(rect.height(), card.y);
                near(rect.top(), origin.y + 148.5 * unit + (card.y + row_gap) * (i / 6) as f32);
            }
            assert!(COLUMNS[5] * unit + card.x < RECENT_REFERENCE_WIDTH * unit);
        }
    }

    #[test]
    fn settled_focus_is_relative_for_every_column_and_respects_reduced_motion() {
        let origin = pos2(10.0, 20.0);
        for column in 0..6 {
            let rest = captured_card_rect(origin, 1.0, column, false);
            let focus = settled_recent_focus_rect(rest, 1.0, false);
            assert_eq!(focus.size(), vec2(181.0, 271.5));
            assert_eq!(focus.min, rest.min - vec2(4.5, 7.0));
            assert_eq!(focus, captured_card_rect(origin, 1.0, column, true));
            assert_eq!(settled_recent_focus_rect(rest, 1.0, true), rest);
        }
    }

    #[test]
    fn recent_rail_keeps_actual_lead_identity_and_rejects_misordered_tabs() {
        use RecentRailCategory::*;
        for lead in [GreatOnDeck, SteamOsCompatible] {
            let mut tabs = [lead, AllGames, Installed, Favorites, Collections, NonSteam, Soundtracks]
                .map(|category| RailTab { category, label: "real label", count: None });
            assert!(recent_rail_has_canonical_slots(&tabs));
            assert_eq!(tabs[0].category, lead);
            tabs.swap(2, 3);
            assert!(!recent_rail_has_canonical_slots(&tabs));
            tabs.swap(2, 3);
            tabs[0].category = RemotePlay;
            assert!(!recent_rail_has_canonical_slots(&tabs));
        }
    }

    #[test]
    fn recent_focus_badges_omit_unknown_inputs_and_reserve_legacy_status_space() {
        let card = captured_card_rect(Pos2::ZERO, 1.0, 0, true);
        let none = RecentBadgeState::default();
        assert!(none.focused_layout(card, 1.0).is_none());
        assert_eq!(none.focused_right_reserve(card, 1.0), 0.0);
        let observed_controller = RecentBadgeState { controller_full: true, ..none };
        let (shell, controller, steam_os) = observed_controller.focused_layout(card, 1.0).unwrap();
        assert!(shell.contains_rect(controller.unwrap()));
        assert!(steam_os.is_none() && observed_controller.group_count.is_none());
        assert_eq!(card.right() - observed_controller.focused_right_reserve(card, 1.0), shell.left());
        let pair = RecentBadgeState { steam_os_compatible: true, ..observed_controller };
        let (shell, controller, steam_os) = pair.focused_layout(card, 1.0).unwrap();
        assert_eq!(shell, focused_badge_shell(card, 1.0));
        assert_eq!(controller, Some(left_badge_rect(shell, 1.0)));
        assert_eq!(steam_os, Some(right_badge_rect(shell, 1.0)));
    }

    #[test]
    fn live_and_cpu_footers_share_the_glass_but_only_cpu_requests_a_backdrop() {
        use egui::Shape;
        for sample in [false, true] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 150.0));
            let bar = Rect::from_min_max(pos2(0.0, 110.0), screen.max);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if sample { paint_library_footer_glass(ui.painter(), bar, true); }
                else { paint_live_library_footer_glass(ui.painter(), bar); }
            });
            out.textures_delta.clear();
            let has_base = out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
                if r.rect == bar && r.fill == Color32::from_black_alpha(128)));
            let markers = out.shapes.iter().filter(|s| matches!(&s.shape, Shape::Callback(cb)
                if cb.rect == bar && cb.callback.is::<FooterBackdrop>())).count();
            assert!(has_base);
            assert_eq!(markers, usize::from(sample));
        }
    }


    #[test]
    fn footer_does_not_sample_hidden_or_fading_regions() {
        use egui::Shape;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 150.0));
        let bar = Rect::from_min_max(pos2(0.0, 110.0), screen.max);
        let hidden = Rect::from_min_max(screen.min, pos2(screen.right(), 100.0));
        let clipped = Rect::from_min_max(pos2(10.0, 115.0), pos2(290.0, 145.0));
        for (clip, opacity, marker_count) in
            [(hidden, 1.0, 0), (clipped, 0.5, 0), (clipped, 1.0, 1)]
        {
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut painter = ui.painter().with_clip_rect(clip);
                painter.set_opacity(opacity);
                paint_library_footer_glass(&painter, bar, true);
            });
            out.textures_delta.clear();
            let markers: Vec<_> = out.shapes.iter().filter(|s| matches!(&s.shape, Shape::Callback(cb)
                if cb.rect == bar && cb.callback.is::<FooterBackdrop>())).collect();
            let washes: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Rect(r) if r.rect == bar => Some((r.fill.a(), s.clip_rect)),
                _ => None,
            }).collect();
            assert_eq!(markers.len(), marker_count);
            if marker_count == 1 {
                assert_eq!(markers[0].clip_rect, clipped);
            }
            if clip == hidden {
                assert!(washes.is_empty());
            } else {
                assert_eq!(washes, vec![(if opacity == 1.0 { 128 } else { 64 }, clipped)]);
            }
        }
    }

    #[test]
    fn library_focus_pulse_uses_stock_trough_and_reduced_motion_rest() {
        use super::super::super::ui_motion::SteamFocusRingAnim;
        let trough = SteamFocusRingAnim::at_elapsed(1.0, false);
        let accessible = SteamFocusRingAnim::at_elapsed(1.0, true);
        let idle = SteamFocusRingAnim::at_elapsed(3.0, false);
        assert_eq!(trough.outline_width_px, 2.0);
        assert!((trough.outline_alpha - 0.24).abs() < 1e-5 && trough.animating);
        assert_eq!(accessible, idle);
        assert_eq!(idle.outline_alpha, 0.6);
        assert!(!idle.animating);
    }

    #[test]
    fn library_recent_card_paints_one_stock_pulse_rim_only_for_the_focused_ready_card() {
        use super::super::super::ui_motion::SteamFocusRingAnim;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        let card = Rect::from_min_size(pos2(80.0, 70.0), vec2(181.0, 271.5));
        let trough = SteamFocusRingAnim::at_elapsed(1.0, false);
        let accessible = SteamFocusRingAnim::at_elapsed(1.0, true);
        let idle = SteamFocusRingAnim::at_elapsed(3.0, false);
        for (unit, dpr, expected_offset, expected_width) in [
            (1.0, 1.0, 2.0, 2.0),
            (1.0, 1.42, 2.0 / 1.42, 2.0 / 1.42),
            (1.42, 1.0, 2.0, 2.0),
        ] {
            for (focused, rim, alpha) in [
                (true, Some(trough), Some(61)), (true, Some(accessible), Some(153)),
                (true, Some(idle), Some(153)), (false, Some(trough), None), (true, None, None),
            ] {
                let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut out = ctx.run_ui(input, |ui| {
                    paint_recent_card_decorations(ui.painter(), card, unit, RecentCardDecor {
                        focused, rim, badges: RecentBadgeState::default(), date: None, reserve_date_strip: false,
                    });
                });
                out.textures_delta.clear();
                let strokes: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if rect.stroke.width > 0.0 => Some(rect),
                    _ => None,
                }).collect();
                assert_eq!(strokes.len(), usize::from(alpha.is_some()), "missing art or unfocused cards must not get an extra rim");
                if let Some(alpha) = alpha {
                    let ring = strokes[0];
                    assert!((ring.rect.left() - (card.left() - expected_offset)).abs() < 0.001);
                    assert!((ring.rect.right() - (card.right() + expected_offset)).abs() < 0.001);
                    assert_eq!(ring.stroke_kind, StrokeKind::Outside);
                    assert!((ring.stroke.width - expected_width).abs() < 0.001);
                    assert_eq!(ring.stroke.color.a(), alpha);
                }
            }
        }
    }

    #[test]
    fn fractional_footer_starts_at_first_complete_physical_row() {
        let ctx = egui::Context::default();
        let dpr = 1.42;
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1920.0 / dpr, 1080.0 / dpr));
        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
        let mut out = ctx.run_ui(input, |ui| {
            let bar = Rect::from_min_max(pos2(0.0, screen.bottom() - 41.5), screen.max);
            paint_library_footer_glass(ui.painter(), bar, true);
        });
        out.textures_delta.clear();
        let mark = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Callback(cb) if cb.callback.is::<FooterBackdrop>() => Some((cb.rect, s.clip_rect)),
            _ => None,
        }).unwrap();
        assert!((mark.0.top() * dpr - 1022.0).abs() < 0.001);
        assert!((mark.1.top() - mark.0.top()).abs() < 0.001);
        assert!(mark.0.expand(0.001).contains_rect(mark.1));
        let edge = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Mesh(mesh) => Some(mesh), _ => None,
        }).unwrap();
        assert!((edge.calc_bounds().height() * dpr - 1.0).abs() < 0.001);
    }

    #[test]
    fn focus_material_rejects_unusable_input_instead_of_inventing_art() {
        for size in [[0, 1], [1, 0], [4, 4], [usize::MAX, usize::MAX]] {
            assert!(focus_surfaces(size, &[Color32::WHITE]).is_none());
        }
    }

    #[test]
    fn focus_sheen_and_scaled_glow_preserve_premultiplied_invariants() {
        let pixels = vec![Color32::from_rgb(100, 120, 140); 20 * 30];
        let (capsule, glow) = focus_surfaces([20, 30], &pixels).unwrap();
        assert_eq!(capsule.size, [20, 30]);
        // Top-left corner carries the settled -45deg 0.24 shoulder while the
        // bottom-right settles on the 0.16 overlay stop.
        assert!(capsule.pixels[0].r() > capsule.pixels[29 * 20 + 19].r());
        assert!(capsule.pixels.iter().all(|px| px.r() >= 100 && px.a() == 255));
        // Glow stays premultiplied, peaks in the center, and fades cleanly to 0 at edges.
        let [gw, gh] = glow.size;
        assert!(glow.pixels[(gh / 2) * gw + gw / 2].a() > 210);
        assert_eq!(glow.pixels[0], Color32::TRANSPARENT);
        assert!(glow.pixels.iter().all(|px| px.r() <= px.a() && px.g() <= px.a() && px.b() <= px.a()));
    }

    #[test]
    fn footer_blur_normalizes_in_bounds_without_dark_bottom_clamping() {
        let (w, h) = (64, 64);
        let mut frame = vec![0_u8; w * h * 4];
        // Bright upper body, thin 8px dark strip at bottom edge.
        for y in 0..h {
            let v = if y < h - 8 { 200_u8 } else { 20_u8 };
            for x in 0..w {
                let at = (y * w + x) * 4;
                frame[at..at + 3].fill(v);
                frame[at + 3] = 255;
            }
        }
        let footer = Rect::from_min_max(pos2(0.0, (h - 8) as f32), pos2(w as f32, h as f32));
        blur_footer_band(&mut frame, [w, h], footer, 1.0);
        // Normalized in-bounds Gaussian reflects the bright viewport rather
        // than repeating the 8px dark bottom border 300px past the screen.
        let bottom_px = frame[((h - 1) * w + w / 2) * 4];
        assert!(bottom_px > 140, "expected normalized in-bounds blur > 140, got {bottom_px}");
    }
}
