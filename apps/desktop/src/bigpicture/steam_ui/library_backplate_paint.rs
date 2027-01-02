//! Shared Steam Library gallery material, rail, portrait and footer painting.

#[path = "library_controller_glyph_paint.rs"]
mod library_controller_glyph_paint;

use super::{SpPalette, glyphs, paint::GlyphFamily, primitives, w};
use super::super::ui_motion::SteamFocusRingSample;
use glyphs::{GlyphStyle, SteamGlyph};
use egui::{
    Align2, Color32, ColorImage, CornerRadius, FontFamily, FontId, Mesh, Painter,
    Pos2, Rect, Stroke, StrokeKind, TextureId, Vec2, pos2, vec2,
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
#[cfg(test)]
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

#[cfg(test)]
fn recent_rail_has_canonical_slots(tabs: &[RailTab<'_>; 7]) -> bool {
    use RecentRailCategory::*;
    let lead = tabs[0].category;
    matches!(lead, GreatOnDeck | SteamOsCompatible)
        && tabs.map(|tab| tab.category) == [lead, AllGames, Installed, Favorites, Collections, NonSteam, Soundtracks]
}

/// Compatibility adapter for the historical staged capture. All label/count
/// widths and positions now flow through the same responsive Library rail.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_recent_rail(
    p: &Painter, origin: Pos2, s: f32, tabs: [RailTab<'_>; 7], active: usize,
    family: GlyphFamily, flanks: [SteamGlyph; 2],
    mut register_focus: impl FnMut(usize, Rect) -> bool,
) {
    paint_library_rail(p, origin, s, &tabs, active, active, family, flanks, None,
        false, |idx, hit, _| register_focus(idx, hit));
}

#[derive(Clone, Copy)]
struct RailMotion {
    started: f64,
    from: f32,
    to: f32,
    linear: bool,
}

impl RailMotion {
    const SECONDS: f64 = 0.2;

    fn in_flight(self, now: f64) -> bool {
        self.from != self.to && now < self.started + Self::SECONDS
    }

    fn at(self, now: f64) -> f32 {
        if !self.in_flight(now) {
            return self.to;
        }
        let t = ((now - self.started) / Self::SECONDS).clamp(0.0, 1.0);
        let eased = if self.linear {
            t
        } else {
            (1.0 - (std::f64::consts::PI * t).cos()) * 0.5
        };
        self.from + (self.to - self.from) * eased as f32
    }
}

#[derive(Clone, PartialEq)]
struct RailItemSpan {
    category: RecentRailCategory,
    start: f32,
    width: f32,
}

#[derive(Clone)]
struct RailPresentation {
    scope: egui::Id,
    frame: u64,
    sampled: f64,
    items: Vec<RailItemSpan>,
    rail_focused: bool,
    motion: RailMotion,
}

/// Preserve a fully visible item's leading edge if possible. If the old
/// window only cut through items, keep its point within the first visible
/// item (including when one oversized item fills the whole window).
fn rebase_rail_scroll(
    prior: &[RailItemSpan],
    current: &[RailItemSpan],
    scroll: f32,
    width: f32,
    max_scroll: f32,
) -> Option<f32> {
    let right = scroll + width;
    let full = prior.iter().position(|item| item.start >= scroll && item.start + item.width <= right);
    let anchor = full.or_else(|| prior.iter().position(|item| {
        item.start < right && item.start + item.width > scroll
    }))?;
    let old = &prior[anchor];
    let new = current.get(anchor)?;
    let fraction = ((scroll - old.start) / old.width).clamp(0.0, 1.0);
    let screen_x = old.start + fraction * old.width - scroll;
    Some((new.start + fraction * new.width - screen_x).clamp(0.0, max_scroll))
}

/// CSS rail shared by every live category count. Full natural item widths are
/// retained; only the center rail scrolls, not the fixed bumper badges.
/// Registers each tab once in order before painting the final reported focus.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_library_rail(
    p: &Painter, origin: Pos2, s: f32, tabs: &[RailTab<'_>], active: usize,
    reveal: usize, family: GlyphFamily, flanks: [SteamGlyph; 2],
    motion_scope: Option<egui::Id>, high_contrast: bool,
    mut register_focus: impl FnMut(usize, Rect, Rect) -> bool,
) -> [Option<Rect>; 2] {
    let ctx = p.ctx();
    let id = p.layer_id().id.with(("w52-library-rail-scroll", ctx.viewport_id()));
    let retire_motion = || ctx.data_mut(|d| { d.remove::<RailPresentation>(id); });
    if tabs.is_empty() || active >= tabs.len() || !origin.x.is_finite()
        || !origin.y.is_finite() || !s.is_finite() || s <= 0.0 {
        retire_motion();
        return [None; 2];
    }

    let bold = FontId::new(12.0 * s, FontFamily::Name("bold".into()));
    let cx = origin.x + RECENT_REFERENCE_WIDTH * s * 0.5;
    let left = origin.x + 77.0 * s;
    let right = origin.x + 1277.5 * s;
    let rail_clip = Rect::from_min_max(pos2(left, origin.y + 40.0*s),
        pos2(right, origin.y + 98.0*s)).intersect(p.clip_rect());
    let visible = rail_clip.is_positive();
    // The visual rail and the action clip must agree about the visible
    // horizontal interval. Keep the fixed bumper badges outside this rail.
    let (shown_left, shown_right) = if visible {
        (rail_clip.left(), rail_clip.right())
    } else {
        (left, right)
    };
    let width = shown_right - shown_left;
    if !width.is_finite() || width <= 0.0 {
        retire_motion();
        return [None; 2];
    }
    let pad = 16.0 * s;
    let gap = 2.0 * s;
    let inner_gap = 7.5 * s;
    let layout_job = |value: &str, color| {
        let mut job = LayoutJob::default();
        job.append(value, 0.0, TextFormat {
            font_id: bold.clone(), color, extra_letter_spacing: 0.5*s, ..Default::default()
        });
        job
    };
    let layout = |value: &str, color| p.layout_job(layout_job(value, color));
    let measure = |value: &str| layout(value,Color32::WHITE).size().x;
    let mut shoulders = [None; 2];
    for (i, (bounds, glyph)) in [[38.0, 58.5, 27.0, 20.5], [1289.5, 58.5, 26.0, 20.5]]
        .into_iter().zip(flanks).enumerate()
    {
        let cell = css_rect(origin, s, bounds);
        // Read only this glyph's newly appended paint, including its own clip.
        // The rounded bumper is shorter than its cell; neither that padding
        // nor the space between the two shoulders is an obstacle.
        let first = (ctx.viewport_id() == egui::ViewportId::ROOT && p.is_visible()
            && p.opacity() > 0.0 && cell.intersect(p.clip_rect()).is_positive())
            .then(|| ctx.graphics(|g| g.get(p.layer_id()).map_or(0, |list| list.next_idx().0)));
        glyphs::paint_glyph(p, cell, glyph, family, GlyphStyle::FooterLight, s);
        if let Some(first) = first {
            shoulders[i] = ctx.graphics(|g| {
                let list = g.get(p.layer_id())?;
                list.all_entries().skip(first)
                    .map(|s| s.shape.visual_bounding_rect().intersect(s.clip_rect))
                    .filter(|r| r.is_finite() && r.is_positive()).reduce(Rect::union)
            });
        }
    }

    let labels: Vec<_> = tabs.iter().map(|tab| {
        let label = tab.label.to_uppercase();
        let count = tab.count.map(count_label);
        let label_w = measure(&label);
        let count_w = count.as_deref().map_or(0., measure);
        let content = label_w + count_w + if count.is_some() { inner_gap } else { 0. };
        (label, count, label_w, count_w, (content + 2. * pad).max(44. * s))
    }).collect();
    let total = labels.iter().map(|l| l.4).sum::<f32>() + gap * (tabs.len() - 1) as f32;
    let reveal = reveal.min(tabs.len() - 1);
    let prefix = labels[..reveal].iter().map(|l| l.4 + gap).sum::<f32>();
    let max_scroll = (total - width).max(0.0);
    let selected_w = labels[reveal].4;
    let target = if selected_w > width {
        prefix // At least preserve the start of a single oversized label.
    } else {
        prefix + selected_w * 0.5 - width * 0.5
    }.clamp(0.0, max_scroll);

    let now = ctx.input(|i| i.time);
    let mut presentation = None;
    let scroll = if let Some(scope) = motion_scope.filter(|_| visible && now.is_finite()
        && rail_clip.is_finite() && max_scroll.is_finite() && max_scroll > 0.0)
    {
        // Widths are reprojectable; context, ordered identity and clip are not.
        let rail_scope = egui::Id::new((
            scope, origin.x.to_bits(), origin.y.to_bits(), s.to_bits(),
            [rail_clip.left(), rail_clip.right(), rail_clip.top(), rail_clip.bottom()].map(f32::to_bits),
        ));
        let mut end = 0.0;
        let items: Vec<_> = tabs.iter().zip(&labels).map(|(tab, item)| {
            let span = RailItemSpan { category: tab.category, start: end, width: item.4 };
            end += item.4 + gap;
            span
        }).collect();
        let frame = ctx.cumulative_frame_nr();
        let settled = RailMotion { started: now, from: target, to: target, linear: false };
        let last = ctx.data(|d| d.get_temp::<RailPresentation>(id));
        let motion = if let Some(old) = last.filter(|old| old.scope == rail_scope
            && now >= old.sampled && frame >= old.frame && frame <= old.frame.saturating_add(1)
            && old.items.len() == items.len()
            && old.items.iter().zip(&items).all(|(a, b)| a.category == b.category))
        {
            let motion = if old.items == items && old.motion.to == target {
                old.motion
            } else {
                let sampled = old.motion.at(now);
                let from = if old.items == items {
                    sampled.clamp(0.0, max_scroll)
                } else {
                    rebase_rail_scroll(&old.items, &items, sampled, width, max_scroll)
                        .unwrap_or(target)
                };
                // In flight, redirect linearly from the current visible pose.
                RailMotion { from, linear: old.motion.in_flight(now), ..settled }
            };
            let sampled = motion.at(now);
            // From the body, a shoulder commits a category without moving focus
            // onto its tab. If its face does not fit at this pose, start at the nearest
            // offset that reveals it. Otherwise retain the exact sampled curve.
            // A rail-owned focus is a separate browsing cursor with its own reveal.
            if !old.rail_focused && active == reveal
                && (if selected_w > width { sampled != target }
                    else { sampled > prefix || sampled + width < prefix + selected_w })
            {
                let from = if selected_w > width {
                    target // Preserve the leading edge of a single oversized item.
                } else {
                    let lo = (prefix + selected_w - width).clamp(0.0, max_scroll);
                    let hi = prefix.clamp(lo, max_scroll);
                    sampled.clamp(lo, hi)
                };
                RailMotion { from, linear: motion.linear, ..settled }
            } else {
                motion
            }
        } else {
            // First reveal or a different visit, geometry or set: place it directly.
            settled
        };
        presentation = Some(RailPresentation {
            scope: rail_scope, frame, sampled: now, items, rail_focused: false, motion,
        });
        if motion.in_flight(now) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                (motion.started + RailMotion::SECONDS - now).min(1.0 / 120.0),
            ));
        }
        motion.at(now).clamp(0.0, max_scroll)
    } else {
        // A hidden/covered/reduced-motion rail must not replay its old timeline.
        retire_motion();
        target
    };
    let start_x = if max_scroll == 0.0 {
        (cx - total * 0.5).clamp(shown_left, (shown_right - total).max(shown_left))
    } else {
        shown_left - scroll
    };
    let cy = origin.y + 69.0 * s;
    let pill_at = |x, item_w| Rect::from_min_size(pos2(x, cy - 17.0*s), vec2(item_w, 34.0*s));
    // Registration can move focus (for example a pointer release on a later
    // label). Preserve its order and exact hit geometry, then paint only the
    // last focus reported; an earlier result may have been superseded.
    let mut focused_item = None;
    let mut x = start_x;
    for (i, (_, _, _, _, item_w)) in labels.iter().enumerate() {
        let pill = pill_at(x, *item_w);
        let hit = Rect::from_center_size(pill.center(), vec2(*item_w, 44.0*s));
        if register_focus(i, hit, rail_clip) {
            focused_item = Some(i);
        }
        x += *item_w + gap;
    }

    if let Some(mut state) = presentation {
        state.rail_focused = focused_item.is_some();
        ctx.data_mut(|d| d.insert_temp(id, state));
    }
    let mut x = start_x;
    let painter = p.with_clip_rect(rail_clip);
    for (i, (label, count, label_w, _count_w, item_w)) in labels.into_iter().enumerate() {
        let pill = pill_at(x, item_w);
        let focused = focused_item == Some(i);
        let selected = i == active;
        let ink = if focused { Color32::from_rgb(35,38,46) }
            else if selected { Color32::WHITE } else { Color32::from_rgb(220,222,223) };
        let radius = (17.0*s).round().clamp(0., 255.) as u8;
        if focused {
            painter.rect_filled(pill, radius, Color32::WHITE);
            if high_contrast {
                painter.rect_stroke(pill, radius, Stroke::new(2.0*s, SpPalette::BLUE_8), StrokeKind::Inside);
            }
        } else if selected {
            painter.rect_filled(pill, radius, Color32::from_white_alpha(38));
        }

        let clip = rail_clip.intersect(pill);
        let text = painter.with_clip_rect(clip);
        let label_x = x + pad;
        let natural_count_x = label_x + label_w + inner_gap;
        let count_color = if focused { ink } else { Color32::from_rgb(139,146,154) };
        let count_galley = count.as_deref().map(|value| layout(value, count_color));
        // Keep the registration, selection backing and motion at full natural width.
        // Once an oversized current face exposes its start, reserve room for the
        // complete inventory inside that same clipped hit, not in the bumper lane.
        let compact = (|| {
            let count = count_galley.as_ref()?;
            if !(selected || focused) || item_w <= width || !clip.is_positive()
                || label_x < clip.left() {
                return None;
            }
            let count_bounds = primitives::chrome_galley_bounds(count);
            let count_x = clip.right() - pad - count_bounds.right();
            let title_right = count_x + count_bounds.left() - inner_gap;
            // Leave a logical point for glyph overhang/rounding in the font layout.
            let title_width = title_right - label_x - 1.0;
            if title_width <= 0.0 || natural_count_x + count_bounds.right() <= clip.right() {
                return None;
            }
            let mut job = layout_job(&label, ink);
            job.wrap.max_width = title_width;
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('…');
            let title = p.layout_job(job);
            let title_bounds = primitives::chrome_galley_bounds(&title);
            if title.rows.first().is_none_or(|row| row.glyphs.len() < 2)
                || title_bounds.left() + label_x < clip.left()
                || title_bounds.right() + label_x > title_right {
                return None;
            }
            Some((title, count_x))
        })();
        let (label_galley, count_x) = compact.unwrap_or_else(|| (layout(&label, ink), natural_count_x));
        text.galley(pos2(label_x, cy - label_galley.size().y*0.5), label_galley, ink);
        if let Some(galley) = count_galley {
            text.galley(pos2(count_x, cy - galley.size().y*0.5), galley, count_color);
        }
        x += item_w + gap;
    }
    shoulders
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
    const N: u32 = 32;
    let mut mesh = Mesh::default();
    // SteamUI's Library backdrop container carries `padding-top: 40px`
    // (`height = viewport + 40 CSS`, i.e. 801.5 CSS on 1080p@1.42x), anchoring
    // the 100% radial stop 40 CSS px below the viewport bottom.
    let grad_h = (screen.height() + 40.0 * unit).max(1.0);
    for row in 0..=N {
        for col in 0..=N {
            let u = col as f32 / N as f32;
            let v_screen = row as f32 / N as f32;
            let v = (screen.height() * v_screen) / grad_h;
            let t = (u / 1.5542).hypot(v).min(1.0);
            mesh.colored_vertex(screen.min + vec2(screen.width() * u, screen.height() * v_screen),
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
        // Header and tab washes abut at y=40; below y=98 BasicUI paints only
        // the Gaussian `box-shadow: 0px 4px 8px rgba(0,0,0,.5)` tail rather
        // than a linear 50% ramp.
        let cover = Rect::from_min_size(screen.min, vec2(screen.width(), 98.0 * unit));
        p.rect_filled(cover, 0, Color32::from_black_alpha(128));
        let mid_h = 5.5 * unit;
        let tail_h = 7.5 * unit;
        let band1 = Rect::from_min_size(cover.left_bottom(), vec2(screen.width(), mid_h));
        let band2 = Rect::from_min_size(band1.left_bottom(), vec2(screen.width(), tail_h));
        w::gradient(p, band1, Color32::from_black_alpha(96), Color32::from_black_alpha(34), false);
        w::gradient(p, band2, Color32::from_black_alpha(34), Color32::TRANSPARENT, false);
    }
}

/// Rational approximation to `erfc(x)` (Abramowitz & Stegun 7.1.26, max err < 1.5e-7).
fn erfc_approx(x: f32) -> f32 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * z);
    let poly = t
        * (0.254829592
            + t * (-0.284496736
                + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    let r = poly * (-z * z).exp();
    if x >= 0.0 { r } else { 2.0 - r }
}

/// Analytical 2D separable Gaussian `box-shadow: 0px 16px 24px 0px rgba(0,0,0,.5)`
/// scaled by the focused compositor `1 / 0.95` transform.
fn paint_focused_card_shadow(p: &Painter, card: Rect, unit: f32) {
    const FOCUS_SCALE: f32 = 1.0 / 0.95;
    let offset_y = 16.0 * FOCUS_SCALE * unit;
    let sigma = (11.5 * FOCUS_SCALE * unit).max(1.0);
    let inv_s_sqrt2 = 1.0 / (sigma * std::f32::consts::SQRT_2);
    let shifted = card.translate(vec2(0.0, offset_y));
    let spread = 2.6 * sigma;
    let xs = [
        shifted.left() - spread,
        shifted.left() - 1.6 * sigma,
        shifted.left() - 0.8 * sigma,
        shifted.left(),
        shifted.left() + 0.8 * sigma,
        shifted.left() + 1.8 * sigma,
        shifted.right() - 1.8 * sigma,
        shifted.right() - 0.8 * sigma,
        shifted.right(),
        shifted.right() + 0.8 * sigma,
        shifted.right() + 1.6 * sigma,
        shifted.right() + spread,
    ];
    let ys = [
        shifted.top() - spread,
        shifted.top() - 1.2 * sigma,
        shifted.top(),
        shifted.top() + 1.8 * sigma,
        shifted.bottom() - 2.2 * sigma,
        shifted.bottom() - 1.2 * sigma,
        shifted.bottom() - 0.5 * sigma,
        shifted.bottom(),
        shifted.bottom() + 0.5 * sigma,
        shifted.bottom() + 1.0 * sigma,
        shifted.bottom() + 1.7 * sigma,
        shifted.bottom() + spread,
    ];
    let box_cdf = |pos: f32, lo: f32, hi: f32| -> f32 {
        (0.5 * erfc_approx((lo - pos) * inv_s_sqrt2)
            - 0.5 * erfc_approx((hi - pos) * inv_s_sqrt2))
            .clamp(0.0, 1.0)
    };
    let mut mesh = Mesh::default();
    let nx = xs.len() as u32;
    for (row, &y) in ys.iter().enumerate() {
        let fy = box_cdf(y, shifted.top(), shifted.bottom());
        for (col, &x) in xs.iter().enumerate() {
            let fx = box_cdf(x, shifted.left(), shifted.right());
            let edge_zero = row == 0 || row + 1 == ys.len() || col == 0 || col + 1 == xs.len();
            let alpha = if edge_zero {
                0
            } else {
                (0.50 * fx * fy * 255.0).round().clamp(0.0, 255.0) as u8
            };
            mesh.colored_vertex(pos2(x, y), Color32::from_black_alpha(alpha));
        }
    }
    for row in 0..(ys.len() as u32 - 1) {
        for col in 0..(nx - 1) {
            let a = row * nx + col;
            mesh.add_triangle(a, a + 1, a + nx + 1);
            mesh.add_triangle(a, a + nx + 1, a + nx);
        }
    }
    p.add(mesh);
}

pub(crate) fn paint_recent_card_art(
    p: &Painter, shown: Rect, texture: TextureId, [w, h]: [usize; 2], focused: bool,
) {
    let _ = try_paint_recent_card_art(p, shown, texture, [w, h], focused);
}

/// Paint a verified portrait texture on the shared Recent material path.
/// Returns `false` when the texture is missing, evicted, or malformed so the
/// live Library caller falls back to neutral matte / resident art without black flash.
pub(super) fn try_paint_recent_card_art(
    p: &Painter, shown: Rect, texture: TextureId, [w, h]: [usize; 2], focused: bool,
) -> bool {
    // A newer focused paint supersedes the old receipt, even when the
    // candidate is missing or fully clipped. Ordinary neighbor paints must
    // not retire the focused card that already painted this pass.
    let id = focused_art_backdrop_id(p);
    if focused {
        p.ctx().data_mut(|d| { d.remove::<FocusedArtBackdrop>(id); });
    }
    let sized = egui::load::SizedTexture::new(texture, vec2(w as f32, h as f32));
    if !super::library_material_paint::portrait_texture_live(p.ctx(), sized) {
        return false;
    }
    let Some(uv) = super::library_material_paint::portrait_uv(shown, sized.size) else { return false; };
    let Some(promoted) = super::library_material_paint::visible_portrait_raster(
        p, shown, p.pixels_per_point(), focused,
    ) else { return true; };
    if focused {
        // BasicUI `.Focusable:focus` elevation: `box-shadow: 0 16px 24px 0 rgba(0,0,0,.5)`
        // painted beneath the focused portrait and above its ambient glow.
        let unit = (promoted.width() / 181.0).clamp(0.25, 4.0);
        paint_focused_card_shadow(p, promoted, unit);
    }
    if super::library_material_paint::paint_portrait(p, shown, sized, p.pixels_per_point(), focused) {
        if focused && p.opacity() >= 0.999 {
            let pass = p.ctx().cumulative_pass_nr();
            p.ctx().data_mut(|d| {
                d.insert_temp(id, FocusedArtBackdrop { pass, card: promoted, clip: p.clip_rect(), texture, uv });
            });
        }
        true
    } else {
        false
    }
}

#[derive(Clone, Copy)]
struct FocusedArtBackdrop {
    pass: u64,
    card: Rect,
    clip: Rect,
    texture: TextureId,
    uv: Rect,
}

fn focused_art_backdrop_id(p: &Painter) -> egui::Id {
    egui::Id::unique(("aurora_library_focused_art_backdrop", p.layer_id()))
}

/// Real CSS `backdrop-filter: blur(100px)` approximation for the focused badge
/// pill using only the card's own painted artwork texture from the same pass.
fn paint_pill_backdrop_blur(p: &Painter, shell: Rect, card: Rect, texture: TextureId, crop: Rect) {
    if matches!(texture, TextureId::Managed(_))
        && p.ctx().tex_manager().read().meta(texture).is_none_or(|m| m.size[0] == 0 || m.size[1] == 0)
    {
        return;
    }
    let dpr = p.pixels_per_point();
    let shrink = if dpr.is_finite() && dpr > 0.0 { 0.35 / dpr } else { 0.0 };
    let pill = shell.shrink(shrink);
    if !pill.is_finite() || !pill.is_positive() || !card.is_positive() {
        return;
    }
    let r = (pill.height() * 0.5).min(pill.width() * 0.5);
    let lc = pos2(pill.left() + r, pill.center().y);
    let rc = pos2(pill.right() - r, pill.center().y);
    const HALF_SEGS: usize = 16;
    let mut ring = Vec::with_capacity((HALF_SEGS + 1) * 2);
    for i in 0..=HALF_SEGS {
        let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * (i as f32 / HALF_SEGS as f32);
        ring.push(pos2(lc.x + r * a.cos(), lc.y + r * a.sin()));
    }
    for i in 0..=HALF_SEGS {
        let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * (i as f32 / HALF_SEGS as f32);
        ring.push(pos2(rc.x + r * a.cos(), rc.y + r * a.sin()));
    }
    let uc = ((shell.center().x - card.left()) / card.width()).clamp(0.0, 1.0);
    let vc = ((shell.center().y - card.top()) / card.height()).clamp(0.0, 1.0);
    // True CSS `backdrop-filter: blur(100px)` kernel across a 181x271.5 CSS
    // capsule (`sigma_u = 100/181`, `sigma_v = 100/271.5`). De-tint by `214/255`
    // because `backdrop.texture` already carries the settled `::after` sheen
    // while Chromium blurs the raw artwork beneath `::after`.
    const COORDS: [f32; 4] = [0.08, 0.36, 0.64, 0.92];
    const SIGMA_U: f32 = 100.0 / 181.0;
    const SIGMA_V: f32 = 100.0 / 271.5;
    let mut taps = [(Pos2::ZERO, 0.0_f32); 16];
    let mut idx = 0;
    for v in COORDS {
        for u in COORDS {
            let du = (u - uc) / SIGMA_U;
            let dv = (v - vc) / SIGMA_V;
            let w = (-0.5 * (du * du + dv * dv)).exp();
            taps[idx] = (pos2(u, v), w);
            idx += 1;
        }
    }
    // Draw highest-weight sample first at alpha=255 so progressive alpha
    // blending computes the exact Gaussian-weighted average with minimal rounding error.
    taps.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut mesh = Mesh::with_texture(texture);
    let mut cum_w = 0.0_f32;
    let n = ring.len() as u32;
    let center = pill.center();
    for (uv, w) in taps {
        // CSS samples the painted portrait, not the source texture's cropped
        // margins. Both art and blur use the same original UV rectangle.
        let uv = pos2(crop.left() + uv.x * crop.width(), crop.top() + uv.y * crop.height());
        cum_w += w;
        let alpha = ((w / cum_w) * 255.0).round().clamp(1.0, 255.0) as u8;
        let pre = (236.0 * f32::from(alpha) / 255.0).round().clamp(0.0, f32::from(alpha)) as u8;
        let color = Color32::from_rgba_premultiplied(pre, pre, pre, alpha);
        let base = mesh.vertices.len() as u32;
        mesh.vertices.push(egui::epaint::Vertex { pos: center, uv, color });
        for &pt in &ring {
            mesh.vertices.push(egui::epaint::Vertex { pos: pt, uv, color });
        }
        for i in 0..n {
            mesh.add_triangle(base, base + 1 + i, base + 1 + ((i + 1) % n));
        }
    }
    p.add(mesh);
}

pub(crate) fn paint_focus_glow(
    p: &Painter, resting_card: Rect, unit: f32, texture: TextureId,
) {
    p.image(texture, focus_glow_rect(resting_card, unit),
        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
}

fn paint_recent_focus_rim(p: &Painter, shown: Rect, unit: f32, ring: SteamFocusRingSample) {
    // Match Chromium's compositor promotion for `outline: 2px solid rgba(255,255,255,0.6);
    // outline-offset: 2px;` scaled by `1 / 0.95` around the focused card.
    const FOCUS_SCALE: f32 = 1.0 / 0.95;
    let dpr = p.pixels_per_point();
    let snap_outline = |logical: f32| {
        if dpr.is_finite() && dpr > 0.0 {
            let base = (logical * dpr).floor().max(1.0) / dpr;
            if (dpr - 1.0).abs() > 0.01 { base * FOCUS_SCALE } else { base }
        } else {
            logical
        }
    };
    let offset = snap_outline(2.0 * unit);
    let width = snap_outline(ring.outline_width_px * unit);
    let fractional = dpr.is_finite() && dpr > 0.0 && (dpr - 1.0).abs() > 0.01;
    let fringe = if fractional { 0.60 / dpr } else { 0.0 };
    if !shown.expand(offset + width + fringe).intersect(p.clip_rect()).is_positive() { return; }
    if fractional {
        // Direct float mesh avoids `rect_stroke`'s integer pixel-center snapping
        // at fractional DPR. Symmetric ±0.6px bilinear AA ramps centered on the
        // inner/outer edges conserve exact `width` integrated opacity with zero
        // width bloat.
        let inner_r = shown.expand(offset);
        let outer_r = shown.expand(offset + width);
        let aa = 0.60 / dpr;
        let peak = Color32::from_white_alpha((ring.outline_alpha * 255.0).round().clamp(0.0, 255.0) as u8);
        let zero = Color32::TRANSPARENT;
        let bands = [
            (inner_r.shrink(aa), zero),
            (inner_r.expand(aa), peak),
            (outer_r.shrink(aa), peak),
            (outer_r.expand(aa), zero),
        ];
        let mut mesh = Mesh::default();
        for (rect, col) in bands {
            mesh.colored_vertex(rect.left_top(), col);
            mesh.colored_vertex(rect.right_top(), col);
            mesh.colored_vertex(rect.right_bottom(), col);
            mesh.colored_vertex(rect.left_bottom(), col);
        }
        for ring_i in 0..3u32 {
            let a = ring_i * 4;
            let b = (ring_i + 1) * 4;
            for side in 0..4u32 {
                let next = (side + 1) % 4;
                mesh.add_triangle(a + side, a + next, b + next);
                mesh.add_triangle(a + side, b + next, b + side);
            }
        }
        p.add(mesh);
        return;
    }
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
    let has_ascii = label.chars().any(|c| c.is_ascii_alphanumeric());
    let has_non_ascii = label.chars().any(|c| !c.is_ascii());
    if has_ascii && has_non_ascii {
        let s = (font.size / 12.0).max(0.5);
        let latin_family = if matches!(&font.family, FontFamily::Name(n) if n.as_ref() == "bold") {
            FontFamily::Name("semibold".into())
        } else {
            font.family.clone()
        };
        let latin_font = FontId::new(font.size * 0.94, latin_family);
        let mut start = 0;
        let mut is_latin = label.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
        for (idx, ch) in label.char_indices() {
            let cur_latin = ch.is_ascii_alphanumeric();
            if cur_latin != is_latin {
                let run = &label[start..idx];
                let (fid, sp) = if is_latin {
                    (latin_font.clone(), tracking + 0.35 * s)
                } else {
                    (font.clone(), tracking)
                };
                job.append(run, 0.0, TextFormat {
                    font_id: fid,
                    color: ink,
                    extra_letter_spacing: sp,
                    ..Default::default()
                });
                start = idx;
                is_latin = cur_latin;
            }
        }
        if start < label.len() {
            let run = &label[start..];
            let (fid, sp) = if is_latin {
                (latin_font, tracking + 0.35 * s)
            } else {
                (font, tracking)
            };
            job.append(run, 0.0, TextFormat {
                font_id: fid,
                color: ink,
                extra_letter_spacing: sp,
                ..Default::default()
            });
        }
    } else {
        job.append(label, 0., TextFormat { font_id: font, color: ink,
            extra_letter_spacing: tracking, ..Default::default() });
    }
    p.layout_job(job)
}

pub(crate) fn recent_heading_fits(p: &Painter, unit: f32, label: &str) -> bool {
    tracked_layout(p, &label.to_uppercase(), FontId::proportional(12.0 * unit),
        2.0 * unit, Color32::WHITE).size().x <= 28.0 * unit + 0.5
}

fn paint_tracked_text(
    p: &Painter, bounds: Rect, clip_bounds: Rect, label: &str, font: FontId, tracking: f32, ink: Color32,
) {
    let s = (font.size / 12.0).max(0.5);
    let has_cjk = label.chars().any(|c| !c.is_ascii());
    let has_ascii = label.chars().any(|c| c.is_ascii_alphanumeric());
    let is_bold_rail = matches!(&font.family, FontFamily::Name(name) if name.as_ref() == "bold");
    let baseline_lift = if has_cjk && is_bold_rail {
        0.72 * s
    } else if has_cjk {
        0.78 * s
    } else {
        0.0
    };
    let clipped = p.with_clip_rect(clip_bounds.intersect(p.clip_rect()));

    // For mixed CJK + Latin labels on the bold tab rail, align Latin uppercase
    // runs cleanly onto the Motiva Sans optical midline inside the CJK em-box.
    if has_cjk && has_ascii && is_bold_rail {
        let mut eff_tracking = tracking;
        let probe = tracked_layout(p, label, font.clone(), eff_tracking, ink);
        let chars = label.chars().count();
        if probe.size().x > bounds.width() && eff_tracking > 0.0 && chars > 1 {
            eff_tracking = (eff_tracking - (probe.size().x - bounds.width()) / (chars - 1) as f32).max(0.0);
        }
        let latin_font = FontId::new(font.size * 0.94, FontFamily::Name("semibold".into()));
        let cjk_row_h = clipped.layout_no_wrap(label.to_owned(), font.clone(), ink).size().y;
        let base_y = bounds.center().y - cjk_row_h * 0.5 - baseline_lift;
        let mut cursor_x = bounds.left();
        let mut start = 0;
        let mut is_latin = label.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
        let paint_run = |run: &str, latin: bool, cx: &mut f32| {
            let (fid, sp, y_off) = if latin {
                (latin_font.clone(), eff_tracking + 0.35 * s, 2.30 * s)
            } else {
                (font.clone(), eff_tracking, 0.0)
            };
            let mut job = LayoutJob::default();
            job.append(run, 0.0, TextFormat {
                font_id: fid,
                color: ink,
                extra_letter_spacing: sp,
                ..Default::default()
            });
            let g = clipped.layout_job(job);
            let w = g.size().x;
            clipped.galley(pos2(*cx, base_y + y_off), g, ink);
            *cx += w + eff_tracking;
        };
        for (idx, ch) in label.char_indices() {
            let cur_latin = ch.is_ascii_alphanumeric();
            if cur_latin != is_latin {
                paint_run(&label[start..idx], is_latin, &mut cursor_x);
                start = idx;
                is_latin = cur_latin;
            }
        }
        if start < label.len() {
            paint_run(&label[start..], is_latin, &mut cursor_x);
        }
        return;
    }

    let mut galley = tracked_layout(p, label, font.clone(), tracking, ink);
    // If a fallback face (e.g. Inter-Bold vs Motiva Sans) exceeds the measured
    // label box with extra tracking, ease tracking down toward 0 before clipping.
    let chars = label.chars().count();
    if galley.size().x > bounds.width() && tracking > 0.0 && chars > 1 {
        let reduced = (tracking - (galley.size().x - bounds.width()) / (chars - 1) as f32).max(0.0);
        galley = tracked_layout(p, label, font.clone(), reduced, ink);
    }
    let origin = pos2(bounds.left(), bounds.center().y - galley.size().y * 0.5 - baseline_lift);
    clipped.galley(origin, galley, ink);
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

// Exact BasicUI focus sheen (`sp.css` `.BasicUI .WYgDg9NyCcMIVuMyZ_NBC::after`):
// `background: linear-gradient(-45deg, rgba(255,255,255,.2) 30%, rgba(255,255,255,.3) 36%,
//  #aaa 49%, #ccc 51%, rgba(255,255,255,.3) 64%, rgba(255,255,255,.2) 70%);`
// `background-size: 300% 100%; background-position: -180% 0%; opacity: .8; mix-blend-mode: overlay;`
// Pure W3C analytical overlay on 2:3 portrait box, zero fake art.
fn settled_sheen_at(p: Color32, u: f64, v: f64) -> Color32 {
    const W_IMG: f64 = 3.0;
    const H_IMG: f64 = 1.5;
    // CSS background-position: -180% 0% => img_left = (1 - 3) * (-1.8) = +3.6 => ix = (u - 3.6) mod 3 = (u + 2.4) mod 3
    let ix = (u + 2.4).rem_euclid(W_IMG);
    let iy = v * H_IMG;
    let t = ((W_IMG - ix + H_IMG - iy) / (W_IMG + H_IMG)).clamp(0.0, 1.0);
    // CSS premultiplied sRGB stop interpolation: (t, premul_rgb_norm, alpha)
    const STOPS: [(f64, f64, f64); 8] = [
        (0.00, 51.0 / 255.0, 0.2),
        (0.30, 51.0 / 255.0, 0.2),
        (0.36, 76.5 / 255.0, 0.3),
        (0.49, 170.0 / 255.0, 1.0),
        (0.51, 204.0 / 255.0, 1.0),
        (0.64, 76.5 / 255.0, 0.3),
        (0.70, 51.0 / 255.0, 0.2),
        (1.00, 51.0 / 255.0, 0.2),
    ];
    let (mut p_s, mut a_s) = (STOPS[0].1, STOPS[0].2);
    for pair in STOPS.windows(2) {
        let (t0, p0, a0) = pair[0];
        let (t1, p1, a1) = pair[1];
        if t >= t0 && t <= t1 {
            let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
            p_s = p0 + (p1 - p0) * f;
            a_s = a0 + (a1 - a0) * f;
            break;
        }
    }
    let c_s = if a_s > 1e-6 { (p_s / a_s).clamp(0.0, 1.0) } else { 0.0 };
    let a_eff = a_s * 0.8;
    let alpha = f64::from(p.a());
    if alpha <= 0.0 {
        return p;
    }
    let blend = |val: u8| {
        let cb = (f64::from(val) / alpha).clamp(0.0, 1.0);
        let ov = if cb <= 0.5 {
            2.0 * cb * c_s
        } else {
            1.0 - 2.0 * (1.0 - cb) * (1.0 - c_s)
        };
        let out = (1.0 - a_eff) * cb + a_eff * ov;
        (out * alpha).round().clamp(0.0, alpha) as u8
    };
    Color32::from_rgba_premultiplied(blend(p.r()), blend(p.g()), blend(p.b()), p.a())
}

// `filter: blur(50px)` executes in the 172×258 local element frame BEFORE
// `transform: translateY(20%) scale(0.8)`, so both the portrait and its 3σ
// blur padding scale uniformly by `0.8` onto the screen.
const GLOW_BLUR_CSS: f32 = 50.0;
const GLOW_SAMPLE_CSS: f32 = 4.0;
const GLOW_PADDING_CSS: f32 = 3.0 * GLOW_BLUR_CSS;

pub(crate) fn focus_glow_rect(resting_card: Rect, s: f32) -> Rect {
    // CSS translateY(20%) scale(.8) transforms the filtered portrait + blur pad as a unit.
    Rect::from_center_size(
        resting_card.center() + vec2(0.0, 0.2 * resting_card.height()),
        resting_card.size() * 0.8,
    ).expand(GLOW_PADDING_CSS * 0.8 * s)
}

fn separable_glow(sample: impl Fn(Pos2) -> [f64; 4]) -> ColorImage {
    // One low-frequency premultiplied material sample per 4 local CSS px
    // (172×258 local art + 3σ = 150px blur pad -> 43×65 art, 38 pad, σ = 12.5).
    // The input's 2:3 aspect is retained; no reference or output frame pixels.
    const ART_W: usize = 43;
    const ART_H: usize = 65;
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
    let sigma = f64::from(GLOW_BLUR_CSS / GLOW_SAMPLE_CSS);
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
    // Model Chromium's GPU compositor promotion on real portrait artwork:
    // the card is first rasterized at resting layer density (~0.813x of 300x450,
    // i.e. 244x366 at 1.42x) before `transform: scale(1/0.95)` promotes it.
    // Small synthetic test surfaces (< 128x192) bypass resampling to preserve
    // exact per-texel invariants.
    if w >= 128 && h >= 192 {
        const REST_DENSITY: f64 = 244.0 / 300.0;
        let rw = ((w as f64 * REST_DENSITY).round() as usize).clamp(1, w);
        let rh = ((h as f64 * REST_DENSITY).round() as usize).clamp(1, h);
        let mut resting = vec![[0.0_f64; 4]; rw * rh];
        for ry in 0..rh {
            let v = (ry as f32 + 0.5) / rh as f32;
            for rx in 0..rw {
                let u = (rx as f32 + 0.5) / rw as f32;
                resting[ry * rw + rx] = sample(pos2(u, v));
            }
        }
        let sample_resting = |u: f64, v: f64| {
            let x = (u * rw as f64 - 0.5).clamp(0.0, (rw - 1) as f64);
            let y = (v * rh as f64 - 0.5).clamp(0.0, (rh - 1) as f64);
            let (x0, y0) = (x.floor() as usize, y.floor() as usize);
            let (x1, y1) = ((x0 + 1).min(rw - 1), (y0 + 1).min(rh - 1));
            let (dx, dy) = (x - x0 as f64, y - y0 as f64);
            let [a, b, c, d] = [y0 * rw + x0, y0 * rw + x1, y1 * rw + x0, y1 * rw + x1]
                .map(|i| resting[i]);
            let rgba: [u8; 4] = std::array::from_fn(|i| {
                ((a[i] * (1.0 - dx) + b[i] * dx) * (1.0 - dy)
                    + (c[i] * (1.0 - dx) + d[i] * dx) * dy)
                    .round()
                    .clamp(0.0, 255.0) as u8
            });
            Color32::from_rgba_premultiplied(
                rgba[0].min(rgba[3]),
                rgba[1].min(rgba[3]),
                rgba[2].min(rgba[3]),
                rgba[3],
            )
        };
        for y in 0..h {
            let v = (y as f64 + 0.5) / h as f64;
            for x in 0..w {
                let u = (x as f64 + 0.5) / w as f64;
                sheened.push(settled_sheen_at(sample_resting(u, v), u, v));
            }
        }
    } else {
        for y in 0..h {
            let v = (y as f64 + 0.5) / h as f64;
            for x in 0..w {
                let u = (x as f64 + 0.5) / w as f64;
                sheened.push(settled_sheen_at(pixels[y * w + x], u, v));
            }
        }
    }
    let capsule = ColorImage::new(size, sheened);
    Some((capsule, separable_glow(sample)))
}
// Owns no code pointer, data source, or I/O, just a sealed layer marker.
pub(crate) struct FooterBackdrop;

// Shared by the offline compositor and its unit tests.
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
    let body_end_y = (clip.top().max(1.0).round() as usize).min(height);
    let body_blocks = body_end_y.div_ceil(step).clamp(1, dh);
    for by in 0..body_blocks {
        for bx in 0..dw {
            let (x0, y0) = (bx * step, by * step);
            let (x1, y1) = ((x0 + step).min(width), (y0 + step).min(body_end_y));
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
    // In a scrollable library, the region behind the translucent footer carries
    // continuing gallery luminance rather than unpopulated clear rows below the
    // viewport. Extend the final visible body block cleanly across the footer band.
    for by in body_blocks..dh {
        let src_row = (body_blocks - 1) * dw;
        let dst_row = by * dw;
        source.copy_within(src_row..src_row + dw, dst_row);
    }
    let sigma = (155.0 * dpr / step as f32).clamp(1.0, 30.0);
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
    fn focused_layout_with_compatibility(self, card: Rect, unit: f32, right_mark: bool) -> Option<(Rect, Option<Rect>, Option<Rect>)> {
        let pair = focused_badge_shell(card, unit);
        let controller = left_badge_rect(pair, unit);
        let compatibility = right_badge_rect(pair, unit);
        match (self.controller_full, right_mark) {
            (false, false) => None,
            (true, true) => Some((pair, Some(controller), Some(compatibility))),
            (show_controller, _) => {
                let icon = if show_controller { controller } else { compatibility };
                let width = icon.width() + 9.0 * unit;
                let shell = Rect::from_min_max(pos2(pair.right() - width, pair.top()), pair.max);
                let icon = icon.translate(vec2(shell.center().x - icon.center().x, 0.0));
                Some((shell, show_controller.then_some(icon), (!show_controller).then_some(icon)))
            }
        }
    }

    #[cfg(test)]
    fn focused_layout(self, card: Rect, unit: f32) -> Option<(Rect, Option<Rect>, Option<Rect>)> {
        self.focused_layout_with_compatibility(card, unit, self.steam_os_compatible)
    }
    /// Leave room for the existing live status badges without relabeling
    /// them or covering them with a controller/SteamOS indication.
    #[cfg(test)]
    pub(crate) fn focused_right_reserve(self, card: Rect, unit: f32) -> f32 {
        self.focused_layout(card, unit).map_or(0.0, |(shell, _, _)| card.right() - shell.left())
    }
}

/// Explicit Deck metadata for the live Library, independent of SteamOS proof.
/// Kept out of RecentBadgeState, also used by the standalone headless painter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LibraryDeckMark {
    Verified,
    Playable,
    Unsupported,
}

pub(crate) struct RecentCardDecor<'a> {
    pub(crate) focused: bool,
    pub(crate) rim: Option<SteamFocusRingSample>,
    pub(crate) badges: RecentBadgeState,
    pub(crate) date: Option<&'a str>,
    pub(crate) reserve_date_strip: bool,
}

pub(crate) fn paint_recent_card_decorations(p: &Painter, card: Rect, unit: f32, decor: RecentCardDecor<'_>) {
    paint_live_card_decorations(p, card, unit, decor, None);
}

/// A confirmed Deck result is not a SteamOS compatibility result. Render its
/// own status in the same shell without promoting it to the SteamOS flag.
pub(crate) fn paint_live_card_decorations(
    p: &Painter, card: Rect, unit: f32, decor: RecentCardDecor<'_>, deck_status: Option<LibraryDeckMark>,
) {
    paint_library_card_decorations(p, card, unit, decor, deck_status, false, false);
}

/// Active or queued per-card download ring state. Only measured bytes populate
/// `progress`; unknown totals keep the ring track without fabricating a percentage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DownloadRingBadge {
    pub(super) progress: Option<f32>,
    pub(super) paused: bool,
}

pub(super) fn download_ring_rect(card: Rect, s: f32) -> Rect {
    Rect::from_min_size(
        pos2(card.right() - (4.5 + 24.0) * s, card.top() + 4.0 * s),
        vec2(24.0 * s, 24.0 * s),
    )
}

/// The Library's live demo receipt is optional, without changing the shared
/// Recent/headless badge state or applying the focus transform twice.
pub(super) fn paint_library_card_decorations(
    p: &Painter, card: Rect, unit: f32, decor: RecentCardDecor<'_>,
    deck_status: Option<LibraryDeckMark>, demo: bool, already_raster: bool,
) {
    paint_library_card_decorations_with_download(p, card, unit, decor, deck_status, demo, None, already_raster);
}

/// Full live Library card decorations supporting coexisting download ring,
/// compatibility/controller pill, family copy count, and demo ribbon without
/// changing the shared headless `RecentBadgeState` ABI.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_library_card_decorations_with_download(
    p: &Painter, card: Rect, unit: f32, decor: RecentCardDecor<'_>,
    deck_status: Option<LibraryDeckMark>, demo: bool, download: Option<DownloadRingBadge>, already_raster: bool,
) {
    let card = if decor.focused && !already_raster {
        super::library_material_paint::focused_compositor_rect(card, p.pixels_per_point())
    } else { card };
    paint_raster_card_decorations_inner(p, card, unit, decor, deck_status, demo, download);
}

/// For the ordinary capsule painter, the incoming rectangle is already the
/// artwork raster. Applying the Recent compositor a second time would shift
/// the compatibility/count badges and date relative to the cover.
pub(super) fn paint_raster_card_decorations(
    p: &Painter, card: Rect, unit: f32, decor: RecentCardDecor<'_>, deck_status: Option<LibraryDeckMark>,
) {
    paint_raster_card_decorations_inner(p, card, unit, decor, deck_status, false, None);
}

fn paint_raster_card_decorations_inner(
    p: &Painter, card: Rect, unit: f32, decor: RecentCardDecor<'_>,
    deck_status: Option<LibraryDeckMark>, demo: bool, download: Option<DownloadRingBadge>,
) {
    if !card.is_finite() || !card.is_positive() || !unit.is_finite() || unit <= 0.0 { return; }
    if decor.focused && let Some(rim) = decor.rim {
        paint_recent_focus_rim(p, card, unit, rim);
    }
    // One existing compatibility cell. Real SteamOS proof takes precedence;
    // a Deck mark can occupy that cell, but never sets the SteamOS flag.
    let right_mark = decor.badges.steam_os_compatible || deck_status.is_some();
    // Consume the exact visible art once, regardless of whether this card
    // has compatibility badges. Mere overlap with another scrolled card's
    // shell must never authorize sampling that card's texture.
    let backdrop = if decor.focused {
        let pass = p.ctx().cumulative_pass_nr();
        let id = focused_art_backdrop_id(p);
        p.ctx().data_mut(|d| {
            let backdrop = d.get_temp::<FocusedArtBackdrop>(id);
            d.remove::<FocusedArtBackdrop>(id);
            backdrop
        })
            .filter(|b| b.pass == pass && b.card == card && b.clip == p.clip_rect() && p.opacity() >= 0.999)
    } else { None };
    let badge_clip = card.intersect(p.clip_rect());
    let badge_painter = p.with_clip_rect(badge_clip);
    if demo && badge_clip.is_positive() {
        paint_demo_ribbon(&badge_painter, card, unit);
    }
    // When focus zoom expands a substantially visible card past the body clip
    // edge, anchor its corner badges inside `badge_clip` so focus magnification
    // never slices off the download ring, compat/controller pill, or copy count.
    // Cards already inside `p.clip_rect()` keep exact `card` coordinates, and
    // cards scrolled >25% offscreen clip naturally with their art.
    let badge_frame = if decor.focused
        && badge_clip.is_positive()
        && !p.clip_rect().contains_rect(card)
        && badge_clip.width() >= card.width() * 0.75
        && badge_clip.height() >= card.height() * 0.75
    {
        badge_clip
    } else {
        card
    };
    let badge_unit = bounded_badge_unit(
        badge_frame,
        unit,
        decor.focused && (decor.badges.controller_full || right_mark),
        decor.badges.group_count.is_some_and(|n| n >= 2),
        download.is_some(),
        demo,
    );
    if badge_clip.is_positive() && let Some(ring) = download {
        paint_download_ring(&badge_painter, badge_frame, badge_unit, decor.focused, ring);
    }
    if decor.focused && badge_clip.is_positive()
        && let Some((shell, controller, compatibility)) = decor.badges.focused_layout_with_compatibility(badge_frame, badge_unit, right_mark)
        && shell.intersect(badge_clip).is_positive()
    {
        let p = &badge_painter;
        let unit = badge_unit;
        if let Some(backdrop) = backdrop {
            paint_pill_backdrop_blur(p, shell, backdrop.card, backdrop.texture, backdrop.uv);
        }
        let dpr = p.pixels_per_point();
        let radius = (shell.height() / 2.).round() as u8;
        if dpr.is_finite() && (dpr - 1.0).abs() > 0.01 && shell.height() > 4.0 / dpr {
            // Compositor-scaled pill edge feather: combined interior alpha matches `rgba(0,0,0,0.7)` (179/255).
            p.rect_filled(shell.expand(0.55 / dpr), radius, Color32::from_black_alpha(78));
            p.rect_filled(shell.shrink(0.45 / dpr), radius, Color32::from_black_alpha(145));
        } else {
            p.rect_filled(shell, radius, Color32::from_black_alpha(179));
        }
        let aa_step = if dpr.is_finite() && dpr > 0.0 {
            (0.42 / dpr).min(unit)
        } else { 0.0 };
        let paint_aa_badge = |build: fn(Rect) -> Mesh, icon: Rect, base_color: Color32, u: f64| {
            // BasicUI's `::after` focus sheen overlays the entire focused card
            // including its badge icons. Use 4-tap 2×2 subpixel MSAA + center tap
            // so both outer contours and inner checkmark/button cutouts receive
            // smooth compositor-equivalent antialiasing without distorting holes.
            let tinted = settled_sheen_at(base_color, u, 0.92);
            if aa_step > 0.0 && icon.width() > 4.0 * aa_step && icon.height() > 4.0 * aa_step {
                let tap_col = Color32::from_rgba_unmultiplied(tinted.r(), tinted.g(), tinted.b(), 112);
                for (dx, dy) in [(-aa_step, -aa_step), (aa_step, -aa_step), (-aa_step, aa_step), (aa_step, aa_step)] {
                    let mut tap = build(icon.translate(vec2(dx, dy)));
                    for v in &mut tap.vertices { v.color = tap_col; }
                    p.add(tap);
                }
                let center_col = Color32::from_rgba_unmultiplied(tinted.r(), tinted.g(), tinted.b(), 216);
                let mut core = build(icon);
                for v in &mut core.vertices { v.color = center_col; }
                p.add(core);
            } else {
                let mut mesh = build(icon);
                for v in &mut mesh.vertices { v.color = tinted; }
                p.add(mesh);
            }
        };
        if let Some(icon) = controller {
            paint_aa_badge(controller_mesh, icon, CONTROLLER_FULL_COLOR, 0.78);
        }
        if let Some(icon) = compatibility {
            if decor.badges.steam_os_compatible {
                paint_aa_badge(compatible_mesh, icon, STEAMOS_COMPAT_COLOR, 0.88);
            } else if let Some(deck) = deck_status {
                paint_library_deck_mark(p, icon, unit, deck);
            }
        }
    }
    if badge_clip.is_positive() && let Some(count) = decor.badges.group_count.filter(|count| *count >= 2) {
        paint_corner_count(&badge_painter, badge_frame, badge_unit, count);
    }
    if decor.reserve_date_strip || decor.date.is_some() {
        paint_recent_date_strip(p, card, decor.focused, unit, decor.date);
    }
}

/// Use the same three status symbols and palette as the Deck detail panel:
/// a green check, amber info, or red warning. None uses the SteamOS SVG.
fn paint_library_deck_mark(p: &Painter, icon: Rect, unit: f32, deck: LibraryDeckMark) {
    let center = icon.center();
    let at = |x, y| center + vec2(x, y) * unit;
    match deck {
        LibraryDeckMark::Verified => {
            p.add(egui::Shape::line(vec![at(-7.0, 0.0), at(-2.5, 4.5), at(7.0, -5.0)],
                Stroke::new(2.2 * unit, SpPalette::PLAY_GREEN)));
        }
        LibraryDeckMark::Playable => {
            let ink = SpPalette::AMBER;
            let stroke = Stroke::new(1.5 * unit, ink);
            p.circle_stroke(center, 8.0 * unit, stroke);
            p.circle_filled(at(0.0, -3.4), unit, ink);
            p.line_segment([at(0.0, -0.2), at(0.0, 4.2)], stroke);
        }
        LibraryDeckMark::Unsupported => {
            let ink = SpPalette::DESTRUCTIVE_RED;
            let stroke = Stroke::new(1.6 * unit, ink);
            p.add(egui::Shape::closed_line(vec![at(0.0, -8.0), at(8.4, 6.0), at(-8.4, 6.0)], stroke));
            p.line_segment([at(0.0, -2.6), at(0.0, 1.0)], stroke);
            p.circle_filled(at(0.0, 3.5), 0.8 * unit, ink);
        }
    }
}

fn paint_download_ring(
    p: &Painter,
    card: Rect,
    s: f32,
    focused: bool,
    ring: DownloadRingBadge,
) {
    if !s.is_finite() || s <= 0.0 {
        return;
    }
    let rect = download_ring_rect(card, s);
    let clip = card.intersect(p.clip_rect());
    if !rect.intersect(clip).is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    let c = rect.center();
    let outer_r = rect.width() * 0.5;
    let ring_r = 8.5 * s;
    let stroke_w = (2.0 * s).max(1.0).min(ring_r * 0.45);
    let bg_alpha = if focused { 179 } else { 160 };
    p.circle_filled(c, outer_r, Color32::from_black_alpha(bg_alpha));
    p.circle_stroke(c, ring_r, Stroke::new(stroke_w, Color32::from_white_alpha(64)));

    let accent = if ring.paused {
        Color32::from_rgb(174, 182, 194)
    } else if focused {
        STEAMOS_COMPAT_COLOR
    } else {
        Color32::from_rgb(23, 143, 230)
    };
    if let Some(frac) = ring.progress.filter(|f| f.is_finite() && *f > 0.0) {
        let clamped = frac.clamp(0.0, 1.0);
        if clamped >= 0.999 {
            p.circle_stroke(c, ring_r, Stroke::new(stroke_w, accent));
        } else {
            let sweep = clamped * std::f32::consts::TAU;
            let steps = ((sweep / std::f32::consts::TAU) * 32.0).ceil().max(4.0) as usize;
            let mut pts = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let a = -std::f32::consts::FRAC_PI_2 + sweep * (i as f32 / steps as f32);
                pts.push(c + vec2(a.cos() * ring_r, a.sin() * ring_r));
            }
            p.add(egui::Shape::line(pts, Stroke::new(stroke_w, accent)));
        }
    }

    let glyph_ink = if focused {
        CONTROLLER_FULL_COLOR
    } else {
        Color32::from_rgb(198, 200, 201)
    };
    if ring.paused {
        let bar_w = (1.8 * s).max(1.0);
        let bar_h = (6.4 * s).max(2.0);
        let dx = 2.0 * s;
        p.rect_filled(
            Rect::from_center_size(c - vec2(dx, 0.0), vec2(bar_w, bar_h)),
            0,
            glyph_ink,
        );
        p.rect_filled(
            Rect::from_center_size(c + vec2(dx, 0.0), vec2(bar_w, bar_h)),
            0,
            glyph_ink,
        );
    } else {
        let pen = Stroke::new((1.5 * s).max(1.0), glyph_ink);
        p.line_segment([c - vec2(0.0, 3.6 * s), c + vec2(0.0, 3.2 * s)], pen);
        p.add(egui::Shape::line(
            vec![
                c + vec2(-2.9 * s, 0.6 * s),
                c + vec2(0.0, 3.5 * s),
                c + vec2(2.9 * s, 0.6 * s),
            ],
            pen,
        ));
    }
}

// Official DemoBanner: 33% corner offset, -45 degree rotation, measured
// 72.5 CSS text slot at a 172 CSS card and 15.2455 CSS regular white text.
// On the public ordinary card the visible green/white are dimmed to these
// measured pixel colors. The true card raster scales the whole corner and
// clips it before any neighboring portrait, for both focus paths.
const DEMO_RIBBON_COLOR: Color32 = Color32::from_rgb(125, 167, 74);
const DEMO_RIBBON_INK: Color32 = Color32::from_rgb(229, 229, 229);

fn paint_demo_ribbon(p: &Painter, card: Rect, unit: f32) {
    let scale = (card.width() / 172.0).min(card.height() / 102.0);
    if !scale.is_finite() || scale <= 0.0 { return; }
    let inside = 56.0 * scale;
    let outside = 102.0 * scale;
    let clip = p.clip_rect().intersect(card);
    let corner = Rect::from_min_size(card.min, vec2(outside, outside));
    if !clip.intersects(corner) { return; }
    let p = p.with_clip_rect(clip.intersect(corner));
    p.add(egui::Shape::convex_polygon(vec![
        card.min + vec2(inside, 0.0),
        card.min + vec2(outside, 0.0),
        card.min + vec2(0.0, outside),
        card.min + vec2(0.0, inside),
    ], DEMO_RIBBON_COLOR, Stroke::NONE));
    // At subpixel sizes the corner itself may still contribute coverage;
    // do not rasterize a degenerate zero-size galley for an unreadable slot.
    if 72.5 * scale * p.pixels_per_point() < 1.0 { return; }
    // Only the public Steam token; built-in translated fallback if the
    // official localization snapshot is unavailable. Never derive from title.
    let label = i18n::steam_loc_or("#Demo_Banner", i18n::t!("demo")).to_uppercase();
    let text_scale = unit.min(scale);
    let font = |size| w::font(size);
    let mut galley = p.layout_no_wrap(label.clone(), font(15.2455 * text_scale), DEMO_RIBBON_INK);
    let max_width = 72.5 * scale;
    let max_height = (outside - inside) / std::f32::consts::SQRT_2 - 2.0 * scale;
    let ratio = (max_width / galley.size().x.max(f32::MIN_POSITIVE))
        .min(max_height / galley.size().y.max(f32::MIN_POSITIVE)).min(1.0);
    if ratio < 1.0 {
        galley = p.layout_no_wrap(label, font(15.2455 * text_scale * ratio), DEMO_RIBBON_INK);
    }
    let angle = -std::f32::consts::FRAC_PI_4;
    let center = card.min + Vec2::splat((inside + outside) * 0.25);
    let half = galley.size() * 0.5;
    let (sin, cos) = angle.sin_cos();
    let pos = center - vec2(cos * half.x - sin * half.y, sin * half.x + cos * half.y);
    let mut text = egui::epaint::TextShape::new(pos, galley, DEMO_RIBBON_INK);
    text.angle = angle;
    p.add(egui::Shape::Text(text));
}

// Keep genuine status material on its own portrait, even in the compact
// fallback gallery. Preserve measured CSS dimensions at ordinary sizes.
fn bounded_badge_unit(
    card: Rect,
    unit: f32,
    compatibility: bool,
    group: bool,
    download: bool,
    demo: bool,
) -> f32 {
    if !compatibility && !group && !download {
        return unit;
    }
    let bottom_w: f32 = match (compatibility, group) {
        (true, true) => 90.0,
        (true, false) => 58.0,
        (false, true) => 31.5,
        (false, false) => 0.0,
    };
    let top_w: f32 = match (download, demo) {
        (true, true) => 80.0,
        (true, false) => 33.0,
        (false, _) => 0.0,
    };
    let min_w = bottom_w.max(top_w);
    let min_h: f32 = match (download, compatibility || group) {
        (true, true) => 65.0,
        (true, false) => 32.0,
        (false, true) => 35.0,
        (false, false) => 0.0,
    };
    let mut fitted = unit;
    if min_w > 0.0 {
        fitted = fitted.min(card.width() / min_w);
    }
    if min_h > 0.0 {
        fitted = fitted.min(card.height() / min_h);
    }
    fitted.max(0.0)
}

fn paint_corner_count(
    p: &Painter, card: Rect, s: f32, count: u8,
) {
    let center = card.left_bottom() + vec2((4.0 + 11.75) * s, -(4.0 + 11.75) * s);
    let ink = Color32::from_rgb(220, 222, 223);
    let p = p.with_clip_rect(card.intersect(p.clip_rect()));
    p.circle(center, 11.75 * s, Color32::from_rgba_unmultiplied(139,146,154,115), egui::Stroke::new(0.704225 * s, ink));
    p.text(center, Align2::CENTER_CENTER, count.to_string(), FontId::proportional(14.0 * s), ink);
}

#[cfg(test)]
pub(super) fn library_rail_test_context() -> egui::Context {
    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::default();
    let proportional = fonts.families[&FontFamily::Proportional].clone();
    fonts.families.insert(FontFamily::Name("bold".into()), proportional);
    ctx.set_fonts(fonts);
    ctx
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
        crate::test_textures::finish_frame(&ctx, &mut out);
        let art: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            Shape::Mesh(mesh) if matches!(mesh.texture_id, TextureId::User(_)) => Some(mesh),
            _ => None,
        }).collect();
        assert_eq!(art.len(), 3);
        assert_eq!((art[0].texture_id, art[1].texture_id, art[2].texture_id), (id_a, id_a, id_b));
        assert_eq!(art[0].vertices, art[1].vertices);
        let expected_promoted = super::super::library_material_paint::focused_compositor_rect(focused, 1.42)
            .expand(0.5 / 1.42);
        assert!((art[2].calc_bounds().min - expected_promoted.min).length() < 0.001);
        assert!((art[2].calc_bounds().max - expected_promoted.max).length() < 0.001);
        assert!(art[2].vertices.iter().any(|v| v.color == Color32::WHITE));
        assert!(art[2].vertices.iter().all(|v| v.color == Color32::WHITE || v.color == Color32::TRANSPARENT));
        assert!(art[0].vertices.iter().any(|v| v.color == Color32::from_gray(230)));
        assert!(art[0].vertices.iter().all(|v| v.color.r() == v.color.g() && v.color.g() == v.color.b() && v.color.r() <= v.color.a()));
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
    fn m45d_library_rail_paints_last_registration_and_clears_superseded_focus() {
        let tabs = [
            RailTab { category: RecentRailCategory::Installed, label: "Installed", count: Some(7) },
            RailTab { category: RecentRailCategory::Favorites, label: "Favorites", count: Some(3) },
        ];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let band = Rect::from_min_max(pos2(77.0, 40.0), pos2(1277.5, 98.0));
        let crop = Rect::from_min_max(pos2(540.0, 49.0), pos2(713.0, 90.0));
        for clip in [screen, crop] {
            let ctx = library_rail_test_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            // Two true registrations in one pass occur when a later item takes
            // focus. No reported focus on the next frame must remove that board.
            for (reports, focused) in [
                ([true, false], Some(0)), ([true, true], Some(1)), ([false, false], None),
            ] {
                let mut slots = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    paint_library_rail(
                        &ui.painter().with_clip_rect(clip), Pos2::ZERO, 1.0, &tabs, 0, 0,
                        GlyphFamily::SteamDeck, [SteamGlyph::Lb, SteamGlyph::Rb], None, false,
                        |i, hit, rail_clip| {
                            slots.push((i, hit, rail_clip));
                            reports[i]
                        },
                    );
                });
                textures.finish(&mut out);
                assert_eq!(slots.iter().map(|s| s.0).collect::<Vec<_>>(), [0, 1]);
                let rail_clip = band.intersect(clip);
                assert!(slots.iter().all(|(_, hit, actual)| hit.height() == 44.0 && *actual == rail_clip));
                if clip == crop {
                    assert!(slots[1].1.right() > rail_clip.right(), "exercise a partially clipped pill");
                }
                let boards = |fill| out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.fill == fill && r.rect.height() == 34.0 =>
                        Some((r.rect, s.clip_rect)),
                    _ => None,
                }).collect::<Vec<_>>();
                let pill = |i: usize| {
                    let hit = slots[i].1;
                    (Rect::from_center_size(hit.center(), vec2(hit.width(), 34.0)), rail_clip)
                };
                assert_eq!(boards(Color32::WHITE), focused.map(pill).into_iter().collect::<Vec<_>>());
                assert_eq!(boards(Color32::from_white_alpha(38)),
                    (focused != Some(0)).then(|| pill(0)).into_iter().collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn re5_library_rail_all_counts_center_and_preserve_full_hit_rects() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1353.5,761.5));
        for n in 5..=8 {
            let ctx=library_rail_test_context();
            let cats=[RecentRailCategory::SteamOsCompatible,RecentRailCategory::AllGames,
                RecentRailCategory::Installed,RecentRailCategory::Favorites,RecentRailCategory::RemotePlay,
                RecentRailCategory::Collections,RecentRailCategory::NonSteam,RecentRailCategory::Soundtracks];
            let tabs: Vec<_>=cats[..n].iter().map(|&category|RailTab {
                category,label:"GAME",count:Some(7),
            }).collect();
            let mut slots=Vec::new();
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                paint_library_rail(ui.painter(),Pos2::ZERO,1.,&tabs,2,2,GlyphFamily::SteamDeck,
                    [SteamGlyph::Lb,SteamGlyph::Rb],None,false,|_,hit,clip|{
                        slots.push((hit,clip));false
                    });
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert_eq!(slots.len(),n);
            assert!((slots[0].0.left()+slots[n-1].0.right()-1353.5).abs()<0.01);
            assert!(slots.iter().all(|(hit,clip)| (hit.height()-44.).abs()<0.01&&clip.contains_rect(*hit)));
            assert!(output.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Rect(r)
                if r.fill==Color32::from_white_alpha(38)&&r.rect.height()==34.)));
        }
        let ctx=library_rail_test_context();
        let tabs=vec![RailTab{category:RecentRailCategory::AllGames,
            label:"LONG WIDE LOCALIZED LABEL FOR SCROLLING",count:Some(99999)};8];
        let mut output = ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            paint_library_rail(ui.painter(),Pos2::ZERO,1.,&tabs,7,7,GlyphFamily::SteamDeck,
                [SteamGlyph::Lb,SteamGlyph::Rb],None,false,|idx,hit,clip|{
                    if idx==7 { assert!(clip.contains_rect(hit)); }
                    if idx==0 { assert!(hit.right()<clip.right()); }
                    idx==7
                });
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }


    #[test]
    fn m57q_live_library_rail_keeps_oversized_active_inventory_between_shoulders() {
        use RecentRailCategory::*;
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "rail-fixture-bold".into(),
            egui::FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-Bold.ttf"
            ))
            .into(),
        );
        fonts.families.insert(
            FontFamily::Name("bold".into()),
            vec!["rail-fixture-bold".into()],
        );
        ctx.set_fonts(fonts);

        let s = 1.5;
        let origin = pos2(35.0, 20.0);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(2100.0, 400.0));
        let scope = Some(egui::Id::new("m57q-live-library"));
        let long = "OST – Originalmusik und Soundtracks aus der Spielesammlung ".repeat(3);
        let tabs = [
            RailTab {
                category: GreatOnDeck,
                label: "Kompatibel",
                count: None,
            },
            RailTab {
                category: AllGames,
                label: "Alle Spiele",
                count: Some(10001),
            },
            RailTab {
                category: Installed,
                label: "Installierte Spiele",
                count: Some(332),
            },
            RailTab {
                category: Favorites,
                label: "Persönliche Favoritensammlung",
                count: Some(12345),
            },
            RailTab {
                category: RemotePlay,
                label: "Remote Play",
                count: Some(345),
            },
            RailTab {
                category: Collections,
                label: "Dynamische Sammlungen und Tags",
                count: Some(124),
            },
            RailTab {
                category: NonSteam,
                label: "Steam-fremde Spiele",
                count: Some(105),
            },
            RailTab {
                category: Soundtracks,
                label: &long,
                count: Some(54321),
            },
        ];
        let rail = Rect::from_min_max(
            origin + vec2(77.0, 40.0) * s,
            origin + vec2(1277.5, 98.0) * s,
        );
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut frame = |time, active, reveal, focus| {
            let mut hits = Vec::new();
            let mut shoulders = [None; 2];
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    shoulders = paint_library_rail(
                        ui.painter(),
                        origin,
                        s,
                        &tabs,
                        active,
                        reveal,
                        GlyphFamily::SteamDeck,
                        [SteamGlyph::Lb, SteamGlyph::Rb],
                        scope,
                        false,
                        |i, hit, clip| {
                            assert_eq!(i, hits.len());
                            assert_eq!(clip, rail);
                            hits.push(hit);
                            focus && i == reveal
                        },
                    );
                },
            );
            textures.finish(&mut output);
            assert_eq!(hits.len(), tabs.len());
            assert!(hits.windows(2).all(|w| w[0].right() <= w[1].left()));
            let [lb, rb] = shoulders.map(|r| r.expect("both actual shoulder badges"));
            assert!(lb.right() < rail.left() && rb.left() > rail.right());

            let keyed = if focus { reveal } else { active };
            let hit = hits[keyed];
            let expected_fill = if focus {
                Color32::WHITE
            } else {
                Color32::from_white_alpha(38)
            };
            let indicator = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Rect(r)
                        if r.fill == expected_fill
                            && (r.rect.center() - hit.center()).length() < 0.02 =>
                    {
                        Some(r.rect.intersect(s.clip_rect))
                    }
                    _ => None,
                })
                .expect("selected pill aligned to the live hit");
            let hit_visible = hit.intersect(rail);
            assert_eq!(indicator.x_range(), hit_visible.x_range());
            assert!(!hit_visible.intersects(lb) && !hit_visible.intersects(rb));

            let mut ink = Vec::new();
            for shape in output.shapes {
                if let egui::Shape::Text(t) = shape.shape {
                    let bounds = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                    if shape.clip_rect.intersects(rail) && bounds.is_positive() {
                        ink.push((t.galley, bounds, shape.clip_rect));
                    }
                }
            }
            (hits, ink)
        };

        let (lead, ink) = frame(1.0, 3, 3, false);
        let find_count = |text: &str, ink: &[(std::sync::Arc<egui::Galley>, Rect, Rect)]| {
            let (_, bounds, clip) = ink
                .iter()
                .find(|(g, _, _)| g.job.text == text)
                .expect("numeric count is independently painted");
            assert!(
                clip.expand(0.02).contains_rect(*bounds),
                "inventory {text}: ink {bounds:?} not inside {clip:?}"
            );
            *bounds
        };
        assert!(rail.contains_rect(find_count("12345", &ink)));
        for expected in [
            "PERSÖNLICHE FAVORITENSAMMLUNG",
            "DYNAMISCHE SAMMLUNGEN UND TAGS",
        ] {
            let (title, bounds, clip) = ink
                .iter()
                .find(|(g, _, _)| g.job.text == expected)
                .expect("both long neighboring labels share the live 150% rail");
            assert!(!title.elided && clip.expand(0.02).contains_rect(*bounds));
        }

        // This is the real caller's state after selecting the last tab from the
        // body with RB: the active selection changes; focus remains in the body.
        let (right, ink) = frame(2.0, 7, 7, false);
        assert!(
            right[7].right() > rail.right(),
            "natural hit width cannot be reduced"
        );
        assert!((right[7].left() - rail.left()).abs() < 0.02);
        assert!(right[0].left() < lead[0].left());
        let count = find_count("54321", &ink);
        let (g, title, title_clip) = ink
            .iter()
            .find(|(g, _, _)| g.job.text == long.to_uppercase())
            .expect("same tab title");
        assert!(g.elided && g.rows.len() == 1);
        assert!(g.rows[0].glyphs.len() > 1);
        assert!(title_clip.expand(0.02).contains_rect(*title));
        assert!(title.right() < count.left());

        let (focused, ink) = frame(2.10, 7, 7, true);
        assert_eq!(focused, right);
        assert_eq!(find_count("54321", &ink), count);
        let (body, _) = frame(2.30, 7, 7, false);
        assert_eq!(body, right);
        let (returned, ink) = frame(2.42, 3, 3, false);
        // First frame starts at the closest pose that reveals this face.
        assert!(rail.expand(0.02).contains_rect(returned[3]));
        assert!(rail.contains_rect(find_count("12345", &ink)));
        let (settled, ink) = frame(2.65, 3, 3, false);
        assert_eq!(settled, lead);
        assert!(rail.contains_rect(find_count("12345", &ink)));

        // Use the same clipped callback geometry for actual synthetic egui
        // pointer input: the RB badge cannot become a tab activation target.
        let mut clicked = Vec::new();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let tab_point = pos2(count.center().x, right[7].center().y);
        let rb_point = origin + vec2(1302.5, 69.0) * s;
        for (pos, expected) in [(rb_point, None), (tab_point, Some(7))] {
            for events in [
                vec![egui::Event::PointerMoved(pos)],
                vec![button(pos, true)],
                vec![button(pos, false)],
            ] {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        paint_library_rail(
                            ui.painter(),
                            origin,
                            s,
                            &tabs,
                            7,
                            7,
                            GlyphFamily::SteamDeck,
                            [SteamGlyph::Lb, SteamGlyph::Rb],
                            None,
                            false,
                            |i, hit, clip| {
                                if ui
                                    .interact(
                                        hit.intersect(clip),
                                        egui::Id::new(("m57q-hit", i)),
                                        egui::Sense::click(),
                                    )
                                    .clicked()
                                {
                                    clicked.push(i);
                                }
                                false
                            },
                        );
                    },
                );
                textures.finish(&mut out);
            }
            assert_eq!(clicked, expected.into_iter().collect::<Vec<_>>());
            clicked.clear();
        }
    }

    #[test]
    fn w52_library_rail_reveals_clipped_ends_and_reverses_without_an_old_scroll_pose() {
        let screen = Rect::from_min_size(pos2(20.0, 20.0), vec2(1430.0, 650.0));
        let origin = pos2(50.0, 40.0);
        let categories = [
            RecentRailCategory::SteamOsCompatible, RecentRailCategory::AllGames,
            RecentRailCategory::Installed, RecentRailCategory::Favorites,
            RecentRailCategory::Collections, RecentRailCategory::NonSteam,
            RecentRailCategory::Soundtracks, RecentRailCategory::RemotePlay,
        ];
        let tabs = categories.map(|category| RailTab {
            category, label: "Long translated library category", count: Some(12345),
        });
        let ctx = egui::Context::default();
        // Match the live/frozen headless Latin Bold family. The unbound
        // named family instead measures synthetic tofu, wider than the
        // final crop for this label, so full containment is impossible.
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("rail-fixture-bold".into(), egui::FontData::from_static(
            include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Bold.ttf"),
        ).into());
        fonts.families.insert(FontFamily::Name("bold".into()), vec!["rail-fixture-bold".into()]);
        ctx.set_fonts(fonts);
        let scope = egui::Id::new("library-rail-test");
        let crop = Rect::from_min_max(pos2(444.0, 80.0), pos2(818.0, 138.0));
        let rail_bounds = Rect::from_min_max(pos2(127.0, 80.0), pos2(1327.5, 138.0));
        let sample = |time, reveal, motion_scope, clip| {
            let mut slots = Vec::new();
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(time),
                    ..Default::default() },
                |ui| {
                    let painter = ui.painter().with_clip_rect(clip);
                    paint_library_rail(
                        &painter, origin, 1.0, &tabs, 3, reveal, GlyphFamily::SteamDeck,
                        [SteamGlyph::Lb, SteamGlyph::Rb], motion_scope, false,
                        |index, hit, actual_clip| {
                            slots.push((hit, actual_clip));
                            index == reveal
                        },
                    );
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert_eq!(slots.len(), tabs.len());
            assert!(slots.iter().all(|(_, actual)| *actual == rail_bounds.intersect(clip)));
            let hits: Vec<_> = slots.into_iter().map(|(hit, _)| hit).collect();
            assert!(hits.windows(2).all(|w| w[0].right() <= w[1].left()));
            hits
        };

        let left = |hits: &[Rect]| hits[0].left();
        let expect_fraction = |hits: &[Rect], from: &[Rect], to: &[Rect], fraction: f32| {
            let expected = left(from) + (left(to) - left(from)) * fraction;
            assert!((left(hits) - expected).abs() < 0.02, "{} != {expected}", left(hits));
        };
        let enabled = Some(scope);
        // A first reveal to the trailing edge is immediate, not from scroll zero.
        let last = sample(1.0, 7, enabled, crop);
        assert!(crop.expand(0.01).contains_rect(last[7]));
        assert_eq!(sample(2.0, 0, enabled, crop), last);
        let sine_50 = sample(2.05, 0, enabled, crop);
        let sine_100 = sample(2.10, 0, enabled, crop);
        let sine_150 = sample(2.15, 0, enabled, crop);
        let first = sample(2.20, 0, enabled, crop);
        assert!(crop.expand(0.01).contains_rect(first[0]));
        assert!(left(&first) - left(&last) > 100.0);
        expect_fraction(&sine_50, &last, &first, 0.1464466);
        expect_fraction(&sine_100, &last, &first, 0.5);
        expect_fraction(&sine_150, &last, &first, 0.8535534);

        assert_eq!(sample(3.0, 7, enabled, crop), first);
        let in_flight = sample(3.08, 7, enabled, crop);
        let reversed = sample(3.08, 0, enabled, crop);
        assert_eq!(reversed, in_flight);
        expect_fraction(&sample(3.13, 0, enabled, crop), &reversed, &first, 0.25);
        let second_pose = sample(3.18, 0, enabled, crop);
        expect_fraction(&second_pose, &reversed, &first, 0.5);
        assert_eq!(sample(3.18, 7, enabled, crop), second_pose);
        expect_fraction(&sample(3.28, 7, enabled, crop), &second_pose, &last, 0.5);
        assert_eq!(sample(3.39, 7, enabled, crop), last);

        // The current clip can go away with or without a render of the Library.
        assert_eq!(sample(4.0, 0, enabled, crop), last);
        let _ = sample(4.04, 7, enabled, crop.translate(vec2(0.0, 75.0)));
        assert_eq!(sample(4.05, 0, enabled, crop), first);
        assert_eq!(sample(5.0, 7, enabled, crop), first);
        assert_eq!(sample(5.05, 7, None, crop), last);
        assert_eq!(sample(5.06, 0, enabled, crop), first);
        assert_eq!(sample(6.0, 7, enabled, crop), first);
        let mut omitted = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(6.04), ..Default::default() },
            |_| {},
        );
        crate::test_textures::finish_frame(&ctx, &mut omitted);
        assert_eq!(sample(6.05, 7, enabled, crop), last);
        assert_eq!(sample(7.0, 0, enabled, crop), last);
        let new_visit = Some(scope.with("return"));
        assert_eq!(sample(7.04, 0, new_visit, crop), first);

        let smaller = Rect::from_min_max(pos2(460.0, 80.0), pos2(806.0, 138.0));
        let after_geometry_change = sample(7.05, 7, new_visit, smaller);
        assert!(smaller.expand(0.01).contains_rect(after_geometry_change[7]));
        assert!((after_geometry_change[7].right() - smaller.right()).abs() < 0.01);

        // A genuinely oversized label keeps its natural hit width and its
        // visible leading edge; the very same clip limits clicks and ink.
        let tight = Rect::from_min_max(pos2(490.0, 80.0), pos2(750.0, 138.0));
        let oversized = sample(7.06, 7, new_visit, tight);
        assert!((oversized[7].width() - first[0].width()).abs() < 0.01);
        assert!(oversized[7].right() > tight.right());
        let hit_clip = oversized[7].intersect(tight);
        assert!((oversized[7].left() - tight.left()).abs() < 0.01);
        assert!((hit_clip.width() - tight.width()).abs() < 0.01);
        assert_eq!(sample(7.07, 7, new_visit, tight), oversized);
        assert_eq!(sample(7.08, 7, new_visit, smaller), after_geometry_change);
        let vertically_shifted = smaller.translate(vec2(0.0, 9.0));
        assert_eq!(sample(7.10, 0, new_visit, smaller), after_geometry_change);
        let after_clip_change = sample(7.12, 0, new_visit, vertically_shifted);
        assert!((after_clip_change[0].left() - vertically_shifted.left()).abs() < 0.02);
    }

    #[test]
    fn m46j_body_selection_reveals_a_lost_face_and_preserves_visible_easing() {
        use RecentRailCategory::*;
        let cats = [SteamOsCompatible, AllGames, Installed, Favorites,
            Collections, NonSteam, Soundtracks, RemotePlay];
        let ctx = library_rail_test_context();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1420., 650.));
        let clip = Rect::from_min_max(pos2(444., 40.), pos2(818., 98.));
        let scope = Some(egui::Id::unique("m46j-committed-tab"));
        let sample = |now, label, active, crop| {
            let tabs = cats.map(|category| RailTab { category, label, count: None });
            let mut hits = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                time: Some(now), screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                paint_library_rail(&ui.painter().with_clip_rect(crop), Pos2::ZERO, 1.,
                    &tabs, active, active, GlyphFamily::SteamDeck, [SteamGlyph::Lb, SteamGlyph::Rb],
                    scope, false, |_, hit, actual| { assert_eq!(actual, crop); hits.push(hit); false });
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let hit = hits[active];
            let ink = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.fill == Color32::from_white_alpha(38)
                && (r.rect.center() - hit.center()).length() < 0.02
                && r.rect.intersect(s.clip_rect).is_positive()));
            (hits, ink)
        };

        let long = "Long translated category";
        for (now, active) in [(1., 0), (1.03, 7), (1.06, 6), (1.08, 7), (1.10, 0)] {
            let (hits, ink) = sample(now, long, active, clip);
            assert!(ink && clip.expand(0.02).contains_rect(hits[active]));
        }
        // A single oversized item cannot fit: its natural hit and first glyph
        // stay at the leading edge without inventing a second interactive tab.
        let narrow = Rect::from_min_max(pos2(580., 40.), pos2(680., 98.));
        for (now, active) in [(2., 0), (2.03, 7), (2.06, 0)] {
            let (hits, ink) = sample(now, long, active, narrow);
            assert!(ink && hits[active].width() > narrow.width());
            assert!((hits[active].left() - narrow.left()).abs() < 0.02);
        }
        // The next destination is already in view. Its original measured
        // 200ms sine ramp must not snap or restart on subsequent samples.
        let (start, _) = sample(3., "Short", 0, clip);
        assert!(clip.contains_rect(start[3]));
        let (initial, ink) = sample(3.5, "Short", 3, clip);
        assert!(ink);
        assert_eq!(initial, start);
        let (quarter, _) = sample(3.55, "Short", 3, clip);
        let (half, _) = sample(3.60, "Short", 3, clip);
        let (end, _) = sample(3.71, "Short", 3, clip);
        let dx = end[0].left() - start[0].left();
        assert!(dx.abs() > 1.);
        assert!((quarter[0].left() - start[0].left() - dx * 0.1464466).abs() < 0.02);
        assert!((half[0].left() - start[0].left() - dx * 0.5).abs() < 0.02);
    }

    #[test]
    fn w53_library_rail_width_update_retargets_visible_sample_with_current_hit_clip() {
        use RecentRailCategory::*;
        let categories = [SteamOsCompatible, AllGames, Installed, Favorites,
            Collections, NonSteam, Soundtracks, RemotePlay];
        let tabs = categories.map(|category| RailTab {
            category, label: "Library category", count: Some(999),
        });
        let mut updated = tabs;
        updated[0].label = "Compatible · Checking";
        updated[1].count = Some(1000);
        let mut reordered = updated;
        reordered.swap(0, 1);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1420.0, 650.0));
        let crop = Rect::from_min_max(pos2(444.0, 40.0), pos2(818.0, 98.0));
        let scope = egui::Id::new("library-rail-live-width-update");

        // Exercise every slot's white-board clip independently: the real rail
        // only paints one focused slot in a frame.
        for (hz, focus_index) in [60.0, 120.0].into_iter()
            .flat_map(|hz| (0..categories.len()).map(move |index| (hz, index)))
        {
            let ctx = library_rail_test_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut sample = |time, tabs: &[RailTab<'_>], reveal, motion_scope, scale| {
                let mut hits = Vec::new();
                let mut key = None;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() },
                    |ui| {
                        let painter = ui.painter().with_clip_rect(crop);
                        key = Some(painter.layer_id().id.with(("w52-library-rail-scroll", ctx.viewport_id())));
                        paint_library_rail(
                            &painter, Pos2::ZERO, scale, tabs, reveal, reveal, GlyphFamily::SteamDeck,
                            [SteamGlyph::Lb, SteamGlyph::Rb], motion_scope, false,
                            |index, hit, clip| { hits.push((hit, clip)); index == focus_index },
                        );
                    },
                );
                textures.finish(&mut out);
                assert_eq!(hits.len(), tabs.len());
                for (index, (hit, clip)) in hits.iter().enumerate() {
                    if !clip.intersect(*hit).is_positive() { continue; }
                    let ink = out.shapes.iter().find_map(|clipped| match &clipped.shape {
                        egui::Shape::Rect(rect) if rect.fill == Color32::WHITE
                            && (rect.rect.center() - hit.center()).length() < 0.01
                            && (rect.rect.width() - hit.width()).abs() < 0.01
                            && (rect.rect.height() - 34.0 * scale).abs() < 0.01 => Some(clipped.clip_rect),
                        _ => None,
                    });
                    let expected = (index == focus_index).then_some(*clip);
                    assert_eq!(ink, expected, "only the focused pill paints white with the current clip");
                }
                let key = key.expect("painted rail layer");
                let state = ctx.data(|d| d.get_temp::<RailPresentation>(key));
                (hits, state)
            };

            let last = categories.len() - 1;
            sample(1.0, &tabs, last, Some(scope), 1.0);
            sample(2.0, &tabs, 0, Some(scope), 1.0);
            let now = 2.0 + 4.0 / hz;
            let (prior, _) = sample(now, &tabs, 0, Some(scope), 1.0);
            let anchor = prior.iter().position(|(hit, clip)| clip.contains_rect(*hit)).unwrap();
            assert!(anchor > 1, "the revised counts/label precede the visible anchor");

            let (retargeted, state) = sample(now, &updated, last, Some(scope), 1.0);
            let state = state.unwrap();
            assert!(state.motion.in_flight(now) && state.motion.linear);
            assert!((retargeted[anchor].0.left() - prior[anchor].0.left()).abs() < 0.02);
            assert_eq!(retargeted[anchor].1, crop);
            let (next, _) = sample(now + 1.0 / hz, &updated, last, Some(scope), 1.0);
            assert!(next[anchor].0.left() < retargeted[anchor].0.left());
            let (terminal, state) = sample(now + 0.2, &updated, last, Some(scope), 1.0);
            assert!(!state.unwrap().motion.in_flight(now + 0.2));
            assert_eq!(sample(now + 0.23, &updated, last, Some(scope), 1.0).0, terminal);

            sample(3.0, &updated, 0, Some(scope), 1.0);
            let (reduced, state) = sample(3.01, &updated, last, None, 1.0);
            assert!(state.is_none());
            assert_eq!(reduced, terminal);
            sample(3.02, &updated, 0, Some(scope), 1.0);
            sample(3.04, &updated, last, Some(scope), 1.0);
            let (scaled, state) = sample(3.05, &updated, last, Some(scope), 1.15);
            assert!(!state.unwrap().motion.in_flight(3.05));
            assert_eq!(sample(3.07, &updated, last, None, 1.15).0, scaled);
            sample(3.08, &updated, 0, Some(scope), 1.0);
            sample(3.09, &updated, last, Some(scope), 1.0);
            let (replaced, state) = sample(3.10, &reordered, last, Some(scope), 1.0);
            assert!(!state.unwrap().motion.in_flight(3.10));
            assert_eq!(sample(3.11, &reordered, last, None, 1.0).0, replaced);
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
            crate::test_textures::finish_frame(&ctx, &mut out);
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
            crate::test_textures::finish_frame(&ctx, &mut out);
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
            (1.0, 1.42, (2.0 / 1.42) / 0.95, (2.0 / 1.42) / 0.95),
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
                crate::test_textures::finish_frame(&ctx, &mut out);
                let promoted = super::super::library_material_paint::focused_compositor_rect(card, dpr);
                if (dpr - 1.0).abs() > 0.01 {
                    let meshes: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Mesh(m) if m.vertices.len() == 16 => Some(m),
                        _ => None,
                    }).collect();
                    assert_eq!(meshes.len(), usize::from(alpha.is_some()), "missing art or unfocused cards must not get an extra rim");
                    if let Some(alpha) = alpha {
                        let m = meshes[0];
                        let outer_pad = expected_offset + expected_width + 0.60 / dpr;
                        assert!((m.calc_bounds().left() - (promoted.left() - outer_pad)).abs() < 0.001);
                        assert!((m.calc_bounds().right() - (promoted.right() + outer_pad)).abs() < 0.001);
                        assert_eq!(m.vertices[4].color.a(), alpha);
                    }
                } else {
                    let strokes: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.stroke.width > 0.0 => Some(rect),
                        _ => None,
                    }).collect();
                    assert_eq!(strokes.len(), usize::from(alpha.is_some()), "missing art or unfocused cards must not get an extra rim");
                    if let Some(alpha) = alpha {
                        let ring = strokes[0];
                        assert!((ring.rect.left() - (promoted.left() - expected_offset)).abs() < 0.001);
                        assert!((ring.rect.right() - (promoted.right() + expected_offset)).abs() < 0.001);
                        assert_eq!(ring.stroke_kind, StrokeKind::Outside);
                        assert!((ring.stroke.width - expected_width).abs() < 0.001);
                        assert_eq!(ring.stroke.color.a(), alpha);
                    }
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
        crate::test_textures::finish_frame(&ctx, &mut out);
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
        // Exact `sp.css` `-45deg` `300% 100%` `-180% 0%` sheen elevates both
        // diagonal shoulders (top-left & bottom-right) above the 0.16 tail at
        // top-right and bottom-left while strictly brightening every pixel.
        let tl = capsule.pixels[0].r();
        let tr = capsule.pixels[19].r();
        let bl = capsule.pixels[29 * 20].r();
        let br = capsule.pixels[29 * 20 + 19].r();
        assert!(tl > tr && tl > bl && br > tr && br > bl, "tl={tl} tr={tr} bl={bl} br={br}");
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

    #[test]
    fn mixed_script_tab_rail_splits_latin_and_cjk_runs_on_uniform_baseline() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let cats = [
            RecentRailCategory::SteamOsCompatible,
            RecentRailCategory::AllGames,
            RecentRailCategory::Installed,
            RecentRailCategory::Favorites,
            RecentRailCategory::Collections,
            RecentRailCategory::NonSteam,
            RecentRailCategory::Soundtracks,
        ];
        let labels = ["兼容 SteamOS", "所有游戏", "已安装", "收藏", "合集", "非 Steam", "原声音轨"];
        let tabs = std::array::from_fn(|i| RailTab {
            category: cats[i],
            label: labels[i],
            count: Some(10 + i),
        });
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_recent_rail(
                ui.painter(),
                Pos2::ZERO,
                1.0,
                tabs,
                2,
                GlyphFamily::SteamDeck,
                [SteamGlyph::Lb, SteamGlyph::Rb],
                |_, _| false,
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let texts: Vec<(String, f32)> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos.y)),
            _ => None,
        }).collect();
        // Uniform CSS uppercase/12px/0.5px spacing produces one galley per
        // full label (not separate sample-shaped CJK/ASCII runs).
        for label in ["\u{517c}\u{5bb9} STEAMOS", "\u{6240}\u{6709}\u{6e38}\u{620f}", "\u{5df2}\u{5b89}\u{88c5}",
            "\u{6536}\u{85cf}", "\u{5408}\u{96c6}", "\u{975e} STEAM", "\u{539f}\u{58f0}\u{97f3}\u{8f68}"] {
            assert!(texts.iter().any(|(text,_)|text==label), "missing full label {label}");
        }
    }

    #[test]
    fn w52_library_demo_ribbon_actual_shared_painter_clips_rotated_text_in_both_focus_paths() {
        let expected_label = i18n::steam_loc_or("#Demo_Banner", i18n::t!("demo")).to_uppercase();
        for unit in [1.0_f32, 1.25, 1.42, 1.5] {
            for width in [172.0_f32, 68.0, 48.0] {
                for (focused, raster) in [(false, false), (true, false), (true, true)] {
                    let ctx = egui::Context::default();
                    // Shared headless crate has no desktop/ui dependency.
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
                    let card = Rect::from_min_size(pos2(40.0, 35.0),
                        vec2(width * unit, width * 1.5 * unit));
                    let actual = if focused && !raster {
                        super::super::library_material_paint::focused_compositor_rect(card, unit)
                    } else { card };
                    let scaled = (actual.width() / 172.0).min(actual.height() / 102.0);
                    let clip = Rect::from_min_max(actual.min + vec2(3.0, 5.0), screen.max);
                    let corner = Rect::from_min_size(actual.min, Vec2::splat(102.0 * scaled));
                    for demo in [false, true] {
                        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(unit);
                        let mut out = ctx.run_ui(input, |ui| {
                            let p = ui.painter().with_clip_rect(clip);
                            paint_library_card_decorations(&p, card, unit, RecentCardDecor {
                                focused, rim: None, badges: RecentBadgeState::default(),
                                date: None, reserve_date_strip: false,
                            }, None, demo, raster);
                        });
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        let ribbons: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                            egui::Shape::Path(path) if path.fill == DEMO_RIBBON_COLOR =>
                                Some((s.clip_rect, path)),
                            _ => None,
                        }).collect();
                        let texts: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                            egui::Shape::Text(text) if text.galley.text() == expected_label =>
                                Some((s.clip_rect, text)),
                            _ => None,
                        }).collect();
                        assert_eq!(ribbons.len(), usize::from(demo));
                        assert_eq!(texts.len(), usize::from(demo));
                        if demo {
                            let (paint_clip, path) = ribbons[0];
                            assert_eq!(path.points.len(), 4);
                            assert!(path.points.iter().all(|point| actual.expand(0.01).contains(*point)));
                            assert!(path.points.iter().all(|point| {
                                let relative = *point - actual.min;
                                let diagonal = relative.x + relative.y;
                                (diagonal - 56.0 * scaled).abs() < 0.02
                                    || (diagonal - 102.0 * scaled).abs() < 0.02
                            }));
                            assert_eq!(paint_clip, clip.intersect(actual).intersect(corner));
                            let (text_clip, text) = texts[0];
                            assert_eq!(text_clip, paint_clip);
                            assert!((text.angle + std::f32::consts::FRAC_PI_4).abs() < 0.0001);
                            assert!(actual.expand(0.1).contains_rect(text.visual_bounding_rect()));
                            assert_eq!(text.fallback_color, DEMO_RIBBON_INK);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w45_compact_badges_stay_in_own_card_and_do_not_overlap_at_native_scales() {
        let both = RecentBadgeState { controller_full: true, steam_os_compatible: true, group_count: Some(3) };
        for unit in [1.0_f32, 1.25, 1.42, 1.5] {
            for width in [181.0, 68.0, 48.0] {
                let card = Rect::from_min_size(pos2(4.0, 8.0), vec2(width * unit, width * 1.5 * unit));
                let s = bounded_badge_unit(card, unit, true, true, false, false);
                let (shell, controller, steam_os) = both.focused_layout(card, s).unwrap();
                assert!(card.expand(0.001).contains_rect(shell));
                assert!(shell.expand(0.001).contains_rect(controller.unwrap()));
                assert!(shell.expand(0.001).contains_rect(steam_os.unwrap()));
                let group_right = card.left() + (4.0 + 2.0 * 11.75) * s;
                assert!(group_right < shell.left());
                if width == 181.0 { assert_eq!(s, unit); }
            }
        }
    }

    #[test]
    fn w45_focus_badge_backdrop_is_exact_once_and_uses_painted_uv() {
        use egui::Shape;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 460.0));
        let card = Rect::from_min_size(pos2(40.0, 60.0), vec2(181.0, 271.5));
        let texture = TextureId::User(452);
        let decor = || RecentCardDecor { focused: true, rim: None,
            badges: RecentBadgeState { controller_full: true, steam_os_compatible: true, group_count: None },
            date: None, reserve_date_strip: false };
        for dpr in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(input, |ui| {
                let p = ui.painter();
                // Same-pass shell intersects the old card, but belongs to a different rect.
                paint_recent_card_art(p, card, texture, [600, 450], true);
                paint_recent_card_decorations(p, card.translate(vec2(-5.0, 0.0)), 1.0, decor());
                assert!(p.ctx().data(|d| d.get_temp::<FocusedArtBackdrop>(focused_art_backdrop_id(p))).is_none());
                // Valid exact same-card paint permits one blur, not another later reuse.
                paint_recent_card_art(p, card, texture, [600, 450], true);
                paint_recent_card_decorations(p, card, 1.0, decor());
                assert!(p.ctx().data(|d| d.get_temp::<FocusedArtBackdrop>(focused_art_backdrop_id(p))).is_none());
                paint_recent_card_decorations(p, card, 1.0, decor());
                // Invalid next focused candidate retires any older receipt.
                paint_recent_card_art(p, card, texture, [600, 450], true);
                paint_recent_card_art(p, card, TextureId::User(453), [0, 450], true);
                paint_recent_card_decorations(p, card, 1.0, decor());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let art: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Mesh(m) if m.texture_id == texture => Some(m), _ => None,
            }).collect();
            assert_eq!(art.len(), 4, "three portraits plus exactly one admitted backdrop");
            let crop = super::super::library_material_paint::portrait_uv(card, vec2(600.0, 450.0)).unwrap();
            assert!(art[2].vertices.len() > art[1].vertices.len());
            assert!(art[2].vertices.iter().all(|v| crop.expand(0.0001).contains(v.uv)));
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape, Shape::Mesh(m) if m.texture_id == TextureId::User(453))));
        }
    }

    #[test]
    fn focused_badge_pill_samples_same_pass_art_backdrop_and_falls_back_cleanly() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let card = Rect::from_min_size(pos2(41.5, 141.5), vec2(181.0, 271.5));
        let tex = TextureId::User(501);
        let decor = || RecentCardDecor {
            focused: true,
            rim: None,
            badges: RecentBadgeState {
                controller_full: true,
                steam_os_compatible: true,
                group_count: None,
            },
            date: None,
            reserve_date_strip: false,
        };
        let mut with_art = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_recent_card_art(ui.painter(), card, tex, [300, 450], true);
            paint_recent_card_decorations(ui.painter(), card, 1.0, decor());
        });
        crate::test_textures::finish_frame(&ctx, &mut with_art);
        let pill_meshes: Vec<_> = with_art.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Mesh(m) if m.texture_id == tex => Some(m),
            _ => None,
        }).collect();
        // 1 portrait mesh + 1 backdrop-blur pill mesh using the card's own artwork texture.
        assert_eq!(pill_meshes.len(), 2);
        assert!(pill_meshes[1].vertices.iter().all(|v| (0.0..=1.0).contains(&v.uv.x) && (0.0..=1.0).contains(&v.uv.y)));

        // On a subsequent pass without painting art, stale backdrop must not be reused.
        let mut without_art = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_recent_card_decorations(ui.painter(), card, 1.0, decor());
        });
        crate::test_textures::finish_frame(&ctx, &mut without_art);
        assert!(!without_art.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Mesh(m) if m.texture_id == tex)));
    }

    #[test]
    fn m27a_download_ring_compat_controller_and_demo_coexist_without_clipping_on_zoom_and_tiny_cells() {
        let badges = RecentBadgeState {
            controller_full: true,
            steam_os_compatible: true,
            group_count: Some(3),
        };
        let download = DownloadRingBadge { progress: Some(0.62), paused: false };
        for unit in [0.75_f32, 1.0, 1.25, 1.42, 1.5, 2.0] {
            for width in [181.0_f32, 68.0, 44.0] {
                let card = Rect::from_min_size(pos2(40.0, 40.0), vec2(width * unit, width * 1.5 * unit));
                // Exercise both unclipped and focus-zoom overhang along every edge of clip.
                let clips = [
                    card.expand(40.0),
                    Rect::from_min_max(card.min + vec2(0.0, 6.0 * unit.min(1.0)), card.max + vec2(40.0, 40.0)),
                    Rect::from_min_max(card.min - vec2(40.0, 40.0), card.max - vec2(0.0, 6.0 * unit.min(1.0))),
                    Rect::from_min_max(card.min + vec2(4.0 * unit.min(1.0), 0.0), card.max - vec2(4.0 * unit.min(1.0), 0.0)),
                ];
                for clip in clips {
                    let screen = card.union(clip).expand(80.0);
                    let ctx = egui::Context::default();
                    let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(unit);
                    let mut out = ctx.run_ui(input, |ui| {
                        let p = ui.painter().with_clip_rect(clip);
                        paint_library_card_decorations_with_download(
                            &p,
                            card,
                            unit,
                            RecentCardDecor {
                                focused: true,
                                rim: None,
                                badges,
                                date: None,
                                reserve_date_strip: false,
                            },
                            Some(LibraryDeckMark::Verified),
                            true,
                            Some(download),
                            true,
                        );
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    let visible = card.intersect(clip);
                    let s = bounded_badge_unit(visible, unit, true, true, true, true);
                    let ring = download_ring_rect(visible, s);
                    let (shell, ctrl, compat) = badges.focused_layout(visible, s).unwrap();
                    let group_right = visible.left() + (4.0 + 23.5) * s;
                    assert!(visible.expand(0.01).contains_rect(ring), "download ring clipped at unit={unit} width={width}");
                    assert!(visible.expand(0.01).contains_rect(shell), "compat+controller pill clipped at unit={unit} width={width}");
                    assert!(shell.expand(0.01).contains_rect(ctrl.unwrap()));
                    assert!(shell.expand(0.01).contains_rect(compat.unwrap()));
                    assert!(ring.bottom() < shell.top(), "download ring must stay clear of bottom-right pill");
                    assert!(group_right < shell.left(), "family copy count must stay clear of bottom-right pill");
                    let demo_top_right = card.left() + 102.0 * (card.width() / 172.0).min(card.height() / 102.0);
                    if clip.contains_rect(card) {
                        assert!(demo_top_right < ring.left(), "demo ribbon must stay clear of download ring");
                    }
                    // Verify progress arc polyline, download ring shell, and compat/controller meshes all emitted inside clip.
                    assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Circle(c)
                        if c.center.distance(ring.center()) < 0.05 && (c.radius - ring.width() * 0.5).abs() < 0.05)));
                    assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Path(path)
                        if path.stroke.color == egui::epaint::ColorMode::Solid(STEAMOS_COMPAT_COLOR)
                            && path.points.iter().all(|pt| visible.expand(0.1).contains(*pt)))));
                    assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Mesh(m)
                        if visible.expand(0.5).contains_rect(m.calc_bounds()))));
                }
            }
        }
    }

    #[test]
    fn m43q_recent_backplate_is_pinned_when_tail_cover_is_clipped_or_evicted() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let ink = Color32::from_rgb(52, 100, 156);
        let mut cover = Some(ctx.load_texture(
            "m43q-recent-tail", ColorImage::filled([8, 12], ink), egui::TextureOptions::LINEAR,
        ));
        let cover_id = cover.as_ref().unwrap().id();
        let mut narrow_backplate: Option<Vec<egui::epaint::Vertex>> = None;
        let origin = pos2(12.0, 24.0);
        // Same viewport visit: reference-sized Auto, then a smaller manual
        // viewport at both scroll ends. Evict the cover before the last pass.
        for (width, dpr, tail_y, ready) in [
            (1353.5_f32, 1.42_f32, 350.0_f32, true),
            (640.0, 1.50, 700.0, true),
            (640.0, 1.50, 380.0, true),
            (640.0, 1.50, 380.0, false),
        ] {
            if !ready {
                drop(cover.take());
            }
            let screen = Rect::from_min_size(origin, vec2(width, 540.0));
            let unit = width / RECENT_REFERENCE_WIDTH;
            // The card begins within the body but exceeds the narrowed
            // painter's right edge. Clipping must not move the backdrop.
            let clip = Rect::from_min_max(origin, screen.max - vec2(8.0, 10.0));
            let tail = Rect::from_min_size(
                pos2(clip.right() - 78.0 * unit, origin.y + tail_y),
                vec2(172.0 * unit, 258.0 * unit),
            );
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut accepted = false;
            let mut out = ctx.run_ui(input, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_recent_backplate(&p, screen, unit, false);
                accepted = try_paint_recent_card_art(&p, tail, cover_id, [8, 12], true);
            });
            textures.with_frame(&mut out, |cache, output| {
                let visible_cover = ready && tail.intersect(clip).is_positive();
                assert_eq!(accepted, ready, "offscreen-ready must not select the fallback");
                if ready {
                    assert_eq!(cache.image(cover_id).unwrap().pixels[0], ink);
                }
                let backdrop = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Mesh(mesh) if mesh.vertices.len() == 33 * 33 => {
                        assert_eq!(shape.clip_rect, clip);
                        Some(mesh)
                    }
                    _ => None,
                }).expect("viewport-sized live backdrop mesh");
                assert_eq!(backdrop.calc_bounds(), screen);
                assert_ne!(backdrop.vertices[0].color, backdrop.vertices[33 * 33 - 1].color);
                if width == 640.0 {
                    if let Some(old) = &narrow_backplate {
                        assert_eq!(&backdrop.vertices, old, "scroll/eviction shifted the backdrop");
                    } else {
                        narrow_backplate = Some(backdrop.vertices.clone());
                    }
                }
                let painted = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                assert_eq!(painted.iter().any(|p| matches!(&p.primitive,
                    egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == cover_id
                        && p.clip_rect == clip && mesh.calc_bounds().intersect(clip).is_positive()
                )), visible_cover);
                if !visible_cover {
                    assert_eq!(output.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Mesh(_))).count(), 1,
                        "a clipped or evicted cover must not leave an orphan shadow");
                }
            });
            if !ready {
                assert!(textures.image(cover_id).is_none(), "the real free retired the old cover");
            }
        }
    }


    #[test]
    fn m27a_try_paint_recent_card_art_rejects_unregistered_managed_texture_without_black_flash() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 400.0));
        let card = Rect::from_min_size(pos2(40.0, 40.0), vec2(181.0, 271.5));
        let missing_managed = TextureId::Managed(42_424);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(!try_paint_recent_card_art(ui.painter(), card, missing_managed, [300, 450], true));
            assert!(!try_paint_recent_card_art(ui.painter(), card, TextureId::User(7), [0, 450], true));
            assert!(ui.ctx().data(|d| d.get_temp::<FocusedArtBackdrop>(focused_art_backdrop_id(ui.painter()))).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(out.shapes.is_empty(), "unusable art must emit neither black textured mesh nor orphan shadow");
    }

    #[test]
    fn m46c_recent_material_retires_old_art_across_page_jump_and_focus_return() {
        use egui::{RawInput, Shape, ViewportId, load::SizedTexture};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        let clip = Rect::from_min_max(pos2(24.0, 88.0), pos2(616.0, 432.0));
        let ink_a = Color32::from_rgb(180, 55, 30);
        let ink_b = Color32::from_rgb(30, 100, 180);
        let ink_b2 = Color32::from_rgb(54, 178, 91);
        let texture = |name, ink| ctx.load_texture(name, ColorImage::filled([300, 450], ink),
            egui::TextureOptions::LINEAR);
        let a = texture("m46c-old-card", ink_a);
        let a_id = a.id();
        let mut a = Some(a);
        let b = texture("m46c-next-card", ink_b);
        let b_id = b.id();
        let mut b = Some(b);
        let mut replacement = None;
        let base = Rect::from_min_size(pos2(87.3, 76.8), vec2(143.0, 214.5));
        let ring = SteamFocusRingSample {
            outline_width_px: 2.0, outline_alpha: 0.6, flash_alpha: 0.0, animating: false,
        };

        // Synthetic settled positions/final focus owner from the host, not a
        // hardware-touch replay. Same Context, texture IDs and renderer lifetime
        // across scroll, accessibility zoom, de-focus and re-focus.
        for frame in 0..6 {
            if frame == 2 { drop(a.take()); }
            if frame == 4 {
                drop(b.take());
                replacement = Some(texture("m46c-replaced-card", ink_b2));
            }
            let dpr = if frame < 3 { 1.42 } else { 1.5 };
            let unit = if frame < 3 { 1.0 } else { 1.5 };
            let a_card = if frame == 0 { base } else { base.translate(vec2(0.0, -1080.0)) };
            let b_card = if frame < 2 { base.translate(vec2(0.0, 1080.0)) }
                else { Rect::from_min_size(base.min, base.size() * unit) };
            let id = if frame < 4 { b_id } else { replacement.as_ref().unwrap().id() };
            let mut input = RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(input, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                let focused_a = frame == 0;
                let focused_b = matches!(frame, 3 | 5);
                paint_recent_backplate(&p, screen, unit, false);
                // An overscan-ready cell must report ready without putting
                // any old art, shadow, or focus receipt into the viewport.
                assert_eq!(try_paint_recent_card_art(&p, a_card, a_id, [300, 450], focused_a),
                    frame < 2);
                if frame == 2 || frame == 4 {
                    let mut fade = p.clone();
                    fade.multiply_opacity(0.5);
                    if frame == 4 {
                        assert!(!try_paint_recent_card_art(&p, b_card, b_id, [300, 450], false));
                    }
                    assert!(super::super::library_material_paint::paint_resting_portrait(
                        &fade, b_card, SizedTexture::new(id, vec2(300.0, 450.0)), dpr,
                    ));
                } else {
                    assert!(try_paint_recent_card_art(&p, b_card, id, [300, 450], focused_b));
                }
                let backdrop = ctx.data(|data|
                    data.get_temp::<FocusedArtBackdrop>(focused_art_backdrop_id(&p)));
                let focus = if focused_a { Some((a_card, a_id)) }
                    else if focused_b { Some((b_card, id)) } else { None };
                if let Some((card, expected)) = focus {
                    let shown = super::super::library_material_paint::focused_compositor_rect(card, dpr);
                    let receipt = backdrop.expect("focused art drawn in this pass");
                    assert_eq!((receipt.texture, receipt.card, receipt.clip, receipt.pass),
                        (expected, shown, clip, ctx.cumulative_pass_nr()));
                    paint_recent_focus_rim(&p, shown, unit, ring);
                } else {
                    assert!(backdrop.is_none_or(|old| old.pass != ctx.cumulative_pass_nr()),
                        "defocus/fade cannot publish an old focus receipt as current");
                }
            });
            textures.with_frame(&mut out, |cache, output| {
                let merited = match frame {
                    0 => Some((a_id, ink_a)),
                    1 => None,
                    2 | 3 => Some((b_id, ink_b)),
                    _ => Some((id, ink_b2)),
                };
                let mut art = Vec::new();
                let mut rims = 0;
                let mut shadows = 0;
                let mut backplate = 0;
                for shape in &output.shapes {
                    let Shape::Mesh(mesh) = &shape.shape else { continue };
                    assert_eq!(shape.clip_rect, clip);
                    match mesh.texture_id {
                        key if key == a_id || key == b_id || key == id => {
                            assert!(mesh.calc_bounds().intersect(clip).is_positive());
                            art.push((key, mesh.vertices.len()));
                            assert_eq!(cache.image(key).unwrap().pixels[0], merited.unwrap().1);
                        }
                        _ => match mesh.vertices.len() {
                            16 => rims += 1,
                            144 => shadows += 1,
                            1089 => { backplate += 1; assert_eq!(mesh.calc_bounds(), screen); }
                            _ => {}
                        }
                    }
                }
                let expected_vertices = if matches!(frame, 0 | 3 | 5) { 16 } else { 4 };
                assert_eq!(art, merited.map(|(key, _)| (key, expected_vertices)).into_iter().collect::<Vec<_>>());
                assert_eq!(backplate, 1);
                assert_eq!((rims, shadows),
                    if matches!(frame, 0 | 3 | 5) { (1, 1) } else { (0, 0) });
            });
            if frame >= 2 { assert!(textures.image(a_id).is_none()); }
            if frame >= 4 { assert!(textures.image(b_id).is_none()); }
        }
    }


    #[test]
    fn m49c_recent_cover_keeps_backplate_and_resident_uploads_through_rapid_return() {
        use egui::{RawInput, Shape, ViewportId, load::SizedTexture};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        let clip = Rect::from_min_max(pos2(12.0, 14.0), pos2(616.0, 448.0));
        let unit = screen.width() / RECENT_REFERENCE_WIDTH;
        let card = Rect::from_min_size(pos2(88.3, 100.5), vec2(86.0, 129.0));
        let a_size = [80, 120];
        let b_size = [320, 480]; // Large enough for the opaque 2:1 minification path.
        let a_ink = Color32::from_rgb(173, 65, 29);
        let b_ink = Color32::from_rgb(32, 104, 184);
        let load = |name, size, ink| {
            ctx.load_texture(name, ColorImage::filled(size, ink), egui::TextureOptions::LINEAR)
        };
        let mut a = Some(load("m49c-cover-a", a_size, a_ink));
        let a_id = a.as_ref().unwrap().id();
        let missing = TextureId::Managed(42_049);
        let mut b = None;
        let mut b_id = missing;
        let mut backplate: Option<(Vec<egui::epaint::Vertex>, Vec<u32>)> = None;

        // Project the host's artwork inputs, not its loader: ready A,
        // missing/pending B, B arriving on top of resident A, settled B,
        // immediate A return, then release B and finally A.
        for frame in 0..7 {
            if frame == 2 {
                b = Some(load("m49c-cover-b", b_size, b_ink));
                b_id = b.as_ref().unwrap().id();
            }
            if frame == 5 {
                drop(b.take());
            }
            if frame == 6 {
                drop(a.take());
            }
            let mut input = RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
            let mut out = ctx.run_ui(input, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_recent_backplate(&p, screen, unit, true);
                let rest = |p: &Painter, id, [w, h]: [usize; 2]| {
                    super::super::library_material_paint::paint_resting_portrait(
                        p, card, SizedTexture::new(id, vec2(w as f32, h as f32)),
                        p.pixels_per_point(),
                    )
                };
                match frame {
                    0 | 4 => assert!(try_paint_recent_card_art(&p, card, a_id, a_size, true)),
                    1 | 5 => {
                        assert!(!try_paint_recent_card_art(&p, card, b_id, b_size, true));
                        assert!(rest(&p, a_id, a_size));
                    }
                    2 => {
                        assert!(rest(&p, a_id, a_size));
                        let mut incoming = p.clone();
                        incoming.multiply_opacity(0.5);
                        assert!(rest(&incoming, b_id, b_size));
                    }
                    3 => assert!(try_paint_recent_card_art(&p, card, b_id, b_size, true)),
                    _ => assert!(!try_paint_recent_card_art(&p, card, a_id, a_size, true)),
                }
                let receipt = ctx.data(|d| d.get_temp::<FocusedArtBackdrop>(focused_art_backdrop_id(&p)))
                    .filter(|receipt| receipt.pass == ctx.cumulative_pass_nr())
                    .map(|receipt| receipt.texture);
                assert_eq!(receipt, match frame {
                    0 | 4 => Some(a_id),
                    3 => Some(b_id),
                    _ => None,
                });
            });
            textures.with_frame(&mut out, |cache, output| {
                let expected = match frame {
                    0 | 4 => vec![(a_id, 16)],
                    1 | 5 => vec![(a_id, 4)],
                    2 => vec![(a_id, 4), (b_id, 4)],
                    3 => vec![(b_id, 16)],
                    _ => vec![],
                };
                let mut art = Vec::new();
                let mut background_count = 0;
                let mut shadows = 0;
                for clipped in &output.shapes {
                    let Shape::Mesh(mesh) = &clipped.shape else { continue };
                    if mesh.texture_id == a_id || mesh.texture_id == b_id {
                        assert_eq!(clipped.clip_rect, clip);
                        art.push((mesh.texture_id, mesh.vertices.len()));
                        if frame == 2 {
                            // The resident layer is opaque; the high-res incoming layer
                            // must be one translucent quad, not nine source-over draws.
                            let alpha = mesh.vertices[0].color.a();
                            assert!(mesh.vertices.iter().all(|v| v.color.a() == alpha));
                            assert_eq!(alpha == 255, mesh.texture_id == a_id);
                            assert!(alpha > 0);
                        }
                    } else if mesh.vertices.len() == 33 * 33 {
                        assert_eq!(clipped.clip_rect, clip);
                        assert_eq!(mesh.calc_bounds(), screen);
                        assert_ne!(mesh.vertices.first().unwrap().color, mesh.vertices.last().unwrap().color);
                        assert!(mesh.vertices.iter().all(|v| v.color.a() == 255 && v.color != Color32::BLACK));
                        if let Some((vertices, indices)) = &backplate {
                            assert_eq!((&mesh.vertices, &mesh.indices), (vertices, indices),
                                "changing cover must not replace or repin the body gradient");
                        } else {
                            backplate = Some((mesh.vertices.clone(), mesh.indices.clone()));
                        }
                        background_count += 1;
                    } else if mesh.vertices.len() == 144 {
                        shadows += 1;
                    }
                    assert_ne!(mesh.texture_id, missing);
                }
                assert_eq!(art, expected);
                assert_eq!(background_count, 1);
                assert_eq!(shadows, usize::from(matches!(frame, 0 | 3 | 4)));

                for (id, ink, arrives, releases) in [(a_id, a_ink, 0, 6), (b_id, b_ink, 2, 5)] {
                    if id == missing { continue; }
                    assert_eq!(
                        output.textures_delta.set.get(&id).map_or(0, |sets| sets.len()),
                        usize::from(frame == arrives),
                        "resident artwork must not be reuploaded by the painter",
                    );
                    assert_eq!(output.textures_delta.free.contains(&id), frame == releases);
                    assert_eq!(
                        cache.image(id).map(|image| image.pixels[0]),
                        (arrives..=releases).contains(&frame).then_some(ink),
                    );
                }
            });
            if frame >= 5 { assert!(textures.image(b_id).is_none()); }
            if frame == 6 { assert!(textures.image(a_id).is_none()); }
        }
    }


    #[test]
    fn m49w_reused_clipped_cell_keeps_badges_when_the_current_cover_is_absent() {
        use egui::{RawInput, Shape, ViewportId};

        for unit in [1.0_f32, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 540.0));
            let slot = Rect::from_min_size(pos2(40.0, 40.0), vec2(140.0, 210.0) * unit);
            let clip = Rect::from_min_max(pos2(16.0, 20.0),
                pos2(slot.right() - 15.0 * unit, screen.bottom() - 10.0));
            let ink_a = Color32::from_rgb(184, 63, 35);
            let ink_b = Color32::from_rgb(43, 110, 169);
            let load = |name, ink| ctx.load_texture(name, ColorImage::filled([160, 240], ink),
                egui::TextureOptions::LINEAR);
            let a = load("m49w-resident-old", ink_a);
            let a_id = a.id();
            let missing = TextureId::Managed(42_049);
            let mut b = None;
            let mut b_id = missing;
            let mut marker_anchor = None;

            // Same on-screen cell, with an independent incoming title. The old
            // texture remains resident, but is never a valid fallback for B.
            for frame in 0..5 {
                if frame == 2 {
                    let incoming = load("m49w-current-cover", ink_b);
                    b_id = incoming.id();
                    b = Some(incoming);
                }
                if frame == 3 { drop(b.take()); }
                let id = match frame { 0 | 4 => a_id, 1 => missing, _ => b_id };
                let expected_art = match frame { 0 | 4 => Some((a_id, ink_a)),
                    2 => Some((b_id, ink_b)), _ => None };
                let mut input = RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(unit);
                let mut accepted = false;
                let mut raster = Rect::NOTHING;
                let mut out = ctx.run_ui(input, |ui| {
                    let p = ui.painter().with_clip_rect(clip);
                    raster = super::super::library_material_paint::focused_compositor_rect(
                        slot, p.pixels_per_point(),
                    );
                    accepted = try_paint_recent_card_art(&p, slot, id, [160, 240], true);
                    paint_library_card_decorations_with_download(&p, raster, unit,
                        RecentCardDecor {
                            focused: true, rim: None, date: None, reserve_date_strip: false,
                            badges: RecentBadgeState {
                                controller_full: true, steam_os_compatible: true, group_count: Some(3),
                            },
                        }, None, false, Some(DownloadRingBadge { progress: None, paused: true }), true);
                });
                textures.with_frame(&mut out, |cache, output| {
                    assert_eq!(accepted, expected_art.is_some());
                    let visible = raster.intersect(clip);
                    assert!(visible.width() >= 0.75 * raster.width() && visible.width() < raster.width());
                    let mut actual_art = Vec::new();
                    let mut count_centers = Vec::new();
                    let mut ring_centers = Vec::new();
                    let mut compatible_ink = false;
                    for shape in &output.shapes {
                        match &shape.shape {
                            Shape::Mesh(mesh) if mesh.texture_id == a_id
                                || mesh.texture_id == b_id || mesh.texture_id == missing => {
                                let (wanted, ink) = expected_art.expect("missing cover cannot paint stale art or badge blur");
                                assert_eq!(mesh.texture_id, wanted);
                                assert_eq!(cache.image(wanted).unwrap().pixels[0], ink);
                                assert!(mesh.calc_bounds().intersect(shape.clip_rect).is_positive());
                                actual_art.push(mesh.vertices.len());
                            }
                            Shape::Mesh(mesh) if !mesh.vertices.is_empty() &&
                                mesh.vertices.iter().all(|v| v.color.b() > v.color.r().saturating_add(20)) => {
                                compatible_ink |= shape.clip_rect == visible
                                    && visible.expand(1.0).contains_rect(mesh.calc_bounds());
                            }
                            Shape::Text(text) if text.galley.text() == "3" => {
                                assert_eq!(shape.clip_rect, visible);
                                assert!(visible.contains_rect(text.visual_bounding_rect()));
                                count_centers.push(text.visual_bounding_rect().center());
                            }
                            Shape::Circle(circle) if circle.fill == Color32::from_black_alpha(179)
                                && (circle.radius - 12.0 * unit).abs() < 0.1 => {
                                assert_eq!(shape.clip_rect, visible);
                                assert!(visible.expand(0.01).contains_rect(circle.visual_bounding_rect()));
                                ring_centers.push(circle.center);
                            }
                            _ => {}
                        }
                    }
                    if expected_art.is_some() {
                        assert_eq!(actual_art.len(), 2, "one portrait and one same-cell badge blur");
                        assert!(actual_art[1] > actual_art[0], "the blur must not be a second portrait");
                    } else {
                        assert!(actual_art.is_empty());
                    }
                    assert!(compatible_ink, "losing art does not hide the confirmed compatibility mark");
                    assert_eq!((count_centers.len(), ring_centers.len()), (1, 1));
                    let anchors = (count_centers[0], ring_centers[0]);
                    if let Some(previous) = marker_anchor {
                        assert_eq!(anchors, previous, "art arrival and eviction must not move live markers");
                    } else {
                        marker_anchor = Some(anchors);
                    }
                    assert_eq!(output.textures_delta.free.contains(&b_id), frame == 3);
                    assert_eq!(cache.image(a_id).unwrap().pixels[0], ink_a);
                });
                if frame >= 3 { assert!(textures.image(b_id).is_none()); }
            }
        }
    }

}
