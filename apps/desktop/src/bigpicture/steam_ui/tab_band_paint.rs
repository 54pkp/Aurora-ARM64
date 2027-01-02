//! Production tab bands shared by live focus registration and the offline adapter.
//! The painter only receives visual state; it cannot register input or dispatch actions.
use std::sync::Arc;

use super::glyphs::{GlyphStyle, SteamGlyph};
use super::paint::GlyphFamily;
use super::{SpMetrics, SpPalette, SpTypography, glyphs, icons, paint, primitives, w};
use egui::epaint::Shadow;
use egui::text::{LayoutJob, TextFormat};
use egui::{Align2, Color32, Galley, Id, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};

#[derive(Clone, Copy, Default)]
pub(super) struct TabState {
    pub focused: bool,
    pub glow: f32,
}

#[derive(Clone, Copy)]
pub(super) struct DetailTabStyle {
    pub scale: f32,
    pub high_contrast: bool,
    pub native_rail: bool,
}

pub(super) fn detail_tab_content_span(view: Rect, s: f32) -> (f32, f32) {
    let width = view.width().max(0.0);
    // Give the logical gutters back on a very narrow or collapsed host.
    let gutter = (width * SpMetrics::PAGE_GUTTER_VW).max(12.0 * s).min(width * 0.08);
    let avail_w = width - 2.0 * gutter;
    let content_w = avail_w.min(SpMetrics::CONTENT_MAX_WIDTH * s);
    let content_left = view.center().x - content_w * 0.5;
    (content_left, content_w)
}

pub(super) fn detail_tab_flow(left: f32, top: f32, width: f32, s: f32) -> Rect {
    Rect::from_min_size(
        pos2(left, top),
        vec2(width, (44.0 * s).max(paint::MIN_HIT_TARGET_PX)),
    )
}

/// The full stock Detail tab band is 58 CSS px, including 12 px padding
/// on either side of its 34 px face. Preserve the unscrolled face center
/// used by the compact flow slot and never shrink the existing hit target.
pub(super) fn detail_stock_tab_band(flow: Rect, s: f32) -> Rect {
    Rect::from_center_size(flow.center(), vec2(flow.width(), flow.height().max(58.0 * s)))
}

/// Descriptor for a single tab inside the category strip (`mod 62645 .Tab`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpTabItem<'a> {
    pub id: Id,
    pub label: &'a str,
    /// Optional numeric count shown inline beside label (`.TabCount`, e.g. online friends).
    pub count: Option<usize>,
    /// Optional subtle `#1a9fff` unread indicator dot (e.g. What's New unread).
    pub unread_dot: bool,
}

fn layout_tab_label(
    p: &Painter,
    upper: &str,
    s: f32,
    color: Color32,
    limit: f32,
) -> Option<Arc<Galley>> {
    if upper.is_empty() || limit <= 0.0 {
        return None;
    }
    let mut job = LayoutJob::default();
    job.wrap.max_width = limit;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    job.append(
        upper,
        0.0,
        TextFormat {
            font_id: w::font_bold(SpTypography::TAB_LABEL * s),
            extra_letter_spacing: 0.5 * s,
            color,
            ..Default::default()
        },
    );
    Some(p.layout_job(job))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SpTabStyle {
    Standard,
    Library,
}

/// A graphic attached to a single tab; it shares the tab's focus and pointer target.
pub(crate) struct SpTabAddon {
    pub index: usize,
    pub icon: &'static str,
    pub color: Color32,
}

// Solve the normal and compact branches in the same logical coordinate system
// as the painter. DPR belongs to egui rasterization, not this calculation.
struct TabBandFit {
    gap: f32,
    shoulders: bool,
    floor: f32,
    flex: f32,
    counted: bool,
}

impl TabBandFit {
    fn new(width: f32, count: usize, desired: f32, gap: f32, flanks: f32,
        counted_minimum: Option<f32>) -> Self {
        let n = count as f32;
        let gaps = count.saturating_sub(1) as f32;
        let minimum = paint::MIN_HIT_TARGET_PX;
        // On the Library adapter, if full ungrouped counts and minimum
        // label ink fit with the bumpers, keep both even when natural
        // translated labels need ellipsis. Do not move lanes upon selection.
        let shoulders = flanks > 0.0 && (desired + gaps * gap + flanks <= width
            || counted_minimum.is_some_and(|w| w + flanks <= width));
        let room = if shoulders { width - flanks } else { width };
        let counted = counted_minimum.is_some_and(|w| w <= room);
        let floor_total = counted_minimum.filter(|_| counted).unwrap_or(n * minimum);
        let gap = if gaps > 0.0 {
            gap.min((room - floor_total).max(0.0) / gaps)
        } else {
            0.0
        };
        let room = (room - gap * gaps).max(0.0);
        let floor = minimum.min(room / n);
        let bases = if counted { floor_total } else { n * floor };
        let requested_flex = (desired - bases).max(0.0);
        let flex = if requested_flex > 0.0 {
            ((room - bases).max(0.0) / requested_flex).min(1.0)
        } else {
            0.0
        };
        Self { gap, shoulders, floor, flex, counted }
    }

    fn width(&self, desired: f32, counted_minimum: f32) -> f32 {
        let base = if self.counted { counted_minimum } else { self.floor };
        base + (desired - base).max(0.0) * self.flex
    }
}

fn reserve_tab_ink(remaining: &mut f32, preceded: &mut bool, width: f32, gap: f32) -> Option<f32> {
    let inset = if *preceded { gap } else { 0.0 };
    if width <= 0.0 || inset + width > *remaining {
        return None;
    }
    *remaining -= inset + width;
    *preceded = true;
    Some(inset)
}

// Keep the active plate beneath an outgoing focus pulse. If this tab is
// selected in the same frame that focus moves, the pulse must still fade on
// its current face, not disappear (or retain an old layout rectangle).
fn paint_unfocused_tab_surface(
    p: &Painter,
    face: Rect,
    radius: egui::CornerRadius,
    selected: bool,
    glow: f32,
    glow_gain: f32,
) {
    let plate = SpPalette::SURFACE_TRANSLUCENT_15;
    if selected {
        p.rect_filled(face, radius, plate);
    }
    if glow.is_finite() && glow > 0.01 {
        p.rect_filled(face, radius, plate.gamma_multiply(glow.clamp(0.0, 1.0) * glow_gain));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_tab_bar_in_viewport(
    p: &Painter,
    rect: Rect,
    viewport: Rect,
    tabs: &[SpTabItem<'_>],
    active_idx: usize,
    family: GlyphFamily,
    scale: f32,
    addon: Option<SpTabAddon>,
    style: SpTabStyle,
    high_contrast: bool,
    [lb_glyph, rb_glyph]: [SteamGlyph; 2],
    mut state: impl FnMut(usize, Rect, Rect) -> TabState,
) {
    if !primitives::rect_is_finite(rect) || !rect.is_positive() || tabs.is_empty() {
        return;
    }
    // Both the parent painter and the viewport clip ink and pointer hits,
    // not the logical D-pad lanes. Register the same geometry even when a
    // scroller masks the whole band, without emitting ink.
    let clipped = rect.intersect(p.clip_rect()).intersect(viewport);
    let visible = clipped.is_positive();
    let clipped_painter = p.with_clip_rect(clipped);
    let p = if visible { &clipped_painter } else { p };
    let s = primitives::sanitize_scale(scale);
    let library = style == SpTabStyle::Library;
    let standard_h = (32.0 * s).min(rect.height());
    let visual_h = if library {
        (36.0 * s).min(rect.height())
    } else {
        standard_h
    };
    let hit_h = visual_h.max(paint::MIN_HIT_TARGET_PX);
    let cr = primitives::corner_radius(if library {
        visual_h * 0.5
    } else {
        SpMetrics::RADIUS_SM * s
    });
    let flank_style = if library {
        GlyphStyle::FooterLight
    } else {
        GlyphStyle::TabFlank
    };

    let glyph_h = (22.0 * s).min(rect.height() * 0.72).max(14.0 * s).min(rect.height());
    let lb_w = glyphs::measure_glyph(p, lb_glyph, family, glyph_h, s);
    let rb_w = glyphs::measure_glyph(p, rb_glyph, family, glyph_h, s);
    let flank_gap = 12.0 * s;
    let tab_gap = 8.0 * s;
    let pad_x = 16.0 * s;
    let item_inner_gap = 6.0 * s;
    let dot_d = 5.0 * s;
    let addon_w = 15.0 * s;
    let count_font = w::font_bold(((if library { 12.0 } else { 11.0 }) * s).max(8.0));

    struct MeasuredTab {
        upper: String,
        label_w: f32,
        count_text: Option<String>,
        count_w: f32,
        pill_w: f32,
        counted_minimum: f32,
    }

    let mut measured = Vec::with_capacity(tabs.len());
    for (idx, tab) in tabs.iter().enumerate() {
        let upper = tab.label.to_uppercase();
        let label_w = layout_tab_label(p, &upper, s, SpPalette::HIGH_EMPHASIS, f32::INFINITY)
            .map_or(0.0, |g| g.size().x);
        let count_text = tab.count.map(|n| n.to_string());
        let count_w = count_text
            .as_deref()
            .map_or(0.0, |txt| paint::text_width(p, txt, count_font.clone()));
        let mut content_w = label_w;
        if count_w > 0.0 {
            if content_w > 0.0 {
                content_w += item_inner_gap;
            }
            content_w += count_w;
        }
        if tab.unread_dot {
            if content_w > 0.0 {
                content_w += item_inner_gap;
            }
            content_w += dot_d;
        }
        if addon.as_ref().is_some_and(|a| a.index == idx) {
            content_w += item_inner_gap + addon_w;
        }
        let pill_w = (content_w + pad_x * 2.0).max(paint::MIN_HIT_TARGET_PX);
        // Match the count-first ink reservation below: minimum label lane,
        // count gap, both 4s insets and a small ink bearing allowance.
        let label_floor = label_w.min(12.0 * s);
        let counted_minimum = if count_w > 0.0 {
            (label_floor + count_w + if label_floor > 0.0 { item_inner_gap } else { 0.0 }
                + 9.0 * s).max(paint::MIN_HIT_TARGET_PX).min(pill_w)
        } else { paint::MIN_HIT_TARGET_PX };
        measured.push(MeasuredTab {
            upper,
            label_w,
            count_text,
            count_w,
            pill_w,
            counted_minimum,
        });
    }

    let desired: f32 = measured.iter().map(|m| m.pill_w).sum();
    let flanks = lb_w + 2.0 * flank_gap + rb_w;
    let counted_minimum = library.then(|| measured.iter().map(|m| m.counted_minimum).sum());
    let fit = TabBandFit::new(rect.width(), tabs.len(), desired, tab_gap, flanks, counted_minimum);
    let fitted_tabs: f32 = measured.iter().map(|m| fit.width(m.pill_w, m.counted_minimum)).sum();
    let total_w = fitted_tabs + fit.gap * tabs.len().saturating_sub(1) as f32
        + if fit.shoulders { flanks } else { 0.0 };
    let start_x = (rect.center().x - total_w * 0.5).max(rect.left());
    let below_center = if library {
        (4.0 * s).min((rect.height() - visual_h) * 0.25)
    } else {
        0.0
    };
    let cy = rect.center().y + below_center;

    let mut x = start_x;
    if fit.shoulders {
        let lb_rect = Rect::from_min_size(pos2(x, cy - glyph_h * 0.5), vec2(lb_w, glyph_h));
        if visible {
            glyphs::paint_glyph(p, lb_rect, lb_glyph, family, flank_style, s);
        }
        x = lb_rect.right() + flank_gap;
    }
    let mut registered = Vec::with_capacity(tabs.len());
    for (idx, (tab, m)) in tabs.iter().zip(&measured).enumerate() {
        let right = (x + fit.width(m.pill_w, m.counted_minimum)).min(rect.right());
        if right <= x {
            break;
        }
        let pill_rect = Rect::from_min_max(
            pos2(x, cy - visual_h * 0.5),
            pos2(right, cy + visual_h * 0.5),
        ).intersect(rect);
        // If the viewport cannot fit nominal 44px targets, paint and input
        // must share the same non-overlapping horizontal lanes.
        let hit_rect = Rect::from_min_max(
            pos2(pill_rect.left(), cy - hit_h * 0.5),
            pos2(pill_rect.right(), cy + hit_h * 0.5),
        ).intersect(rect);
        x = right + fit.gap;
        registered.push((idx, tab, m, pill_rect, state(idx, hit_rect, clipped)));
    }
    if !visible {
        return;
    }
    // Focus registration is sequential: a later real pointer target can
    // replace the earlier controller target in this very pass. Paint only
    // the final reported focus; the logical active tab still belongs to
    // the caller, and every hit target was registered exactly once.
    let focused_idx = registered.iter().rposition(|(_, _, _, _, hit)| hit.focused);
    for (index, (idx, tab, m, pill_rect, hit)) in registered.into_iter().enumerate() {
        let focused = focused_idx == Some(index);
        let glow = hit.glow;
        let selected = idx == active_idx;
        if focused {
            let drop = Shadow {
                offset: [0, (2.0 * s).clamp(0.0, 127.0) as i8],
                blur: (10.0 * s).clamp(1.0, 255.0) as u8,
                spread: 0,
                color: SpPalette::SHADOW_SUBTLE,
            };
            // The later a focused tab is painted, the more neighbors its
            // blur could otherwise darken. Reserve half the shared gap
            // for each side of the pulse, but keep the band's vertical clip.
            let mut shadow_clip = clipped;
            if idx > 0 {
                shadow_clip.min.x = shadow_clip.min.x.max(pill_rect.left() - fit.gap * 0.5);
            }
            if idx + 1 < tabs.len() {
                shadow_clip.max.x = shadow_clip.max.x.min(pill_rect.right() + fit.gap * 0.5);
            }
            if shadow_clip.is_positive() {
                p.with_clip_rect(shadow_clip).add(drop.as_shape(pill_rect, cr));
            }
            p.rect_filled(pill_rect, cr, SpPalette::FOCUS_BG);
            if high_contrast {
                let stroke = (2.0 * s).max(1.5);
                let expanded = pill_rect.expand(s);
                if fit.gap >= 2.0 * (s + stroke) && rect.contains_rect(expanded.expand(stroke)) {
                    p.rect_stroke(
                        expanded, cr, Stroke::new(stroke, SpPalette::BLUE_8), StrokeKind::Outside,
                    );
                } else {
                    // The normal focus outline must not paint over its neighbor
                    // when the compact layout has consumed the horizontal gap.
                    p.rect_stroke(
                        pill_rect, cr,
                        Stroke::new(stroke.min(pill_rect.width() / 2.0), SpPalette::BLUE_8),
                        StrokeKind::Inside,
                    );
                }
            }
        } else {
            paint_unfocused_tab_surface(p, pill_rect, cr, selected, glow, 0.5);
        }

        let label_color = if focused {
            SpPalette::FOCUS_INK
        } else if selected {
            SpPalette::HIGH_EMPHASIS
        } else if library {
            SpPalette::FIELD_LABEL
        } else {
            SpPalette::GREYNEUTRAL_11
        };
        let count_color = if library {
            if focused {
                SpPalette::FOCUS_INK
            } else {
                SpPalette::GREYNEUTRAL_11
            }
        } else if focused {
            SpPalette::FOCUS_INK.gamma_multiply(0.75)
        } else {
            SpPalette::LABEL_SUBTEXT
        };

        let tab_p = p.with_clip_rect(pill_rect);
        let inset = (4.0 * s).min(pill_rect.width() * 0.16);
        let ink_width = pill_rect.width() - 2.0 * inset;
        let label_floor = m.label_w.min(12.0 * s);
        let mut available = (ink_width - label_floor).max(0.0);
        let mut preceded = label_floor > 0.0;
        let count_gap = reserve_tab_ink(&mut available, &mut preceded, m.count_w, item_inner_gap);
        let dot_gap = tab.unread_dot.then(|| {
            reserve_tab_ink(&mut available, &mut preceded, dot_d, item_inner_gap)
        }).flatten();
        let addon = addon.as_ref().filter(|a| a.index == idx).and_then(|a| {
            // Preserve the ordinary addon spacing when there is only an icon.
            let mut preceded = true;
            reserve_tab_ink(&mut available, &mut preceded, addon_w, item_inner_gap).map(|g| (a, g))
        });
        let suffix = count_gap.map_or(0.0, |g| g + m.count_w)
            + dot_gap.map_or(0.0, |g| g + dot_d)
            + addon.map_or(0.0, |(_, g)| g + addon_w);
        let label_limit = (ink_width - suffix).max(0.0);
        let label = layout_tab_label(p, &m.upper, s, label_color, label_limit);
        let label_w = label.as_ref().map_or(0.0, |g| g.size().x.min(label_limit));
        let mut cx = pill_rect.center().x - (label_w + suffix) * 0.5;
        if let Some(galley) = label.filter(|_| label_w > 0.0) {
            let g_pos = Align2::LEFT_CENTER.anchor_size(pos2(cx, cy), galley.size()).min;
            // Even non-elided glyph ink can overhang its logical advance.
            // Protect any following count/dot/addon without clipping the
            // leading ink of a label that did not need ellipsis.
            let label_p = if m.label_w > label_limit || suffix > 0.0 {
                let lo = if m.label_w > label_limit { cx } else { pill_rect.left() };
                let lane = Rect::from_min_max(
                    pos2(lo, pill_rect.top()),
                    pos2(cx + label_w, pill_rect.bottom()),
                );
                tab_p.with_clip_rect(lane)
            } else {
                tab_p.clone()
            };
            label_p.galley(g_pos, galley, label_color);
            cx += label_w;
        }
        if let Some((count_str, gap)) = m.count_text.as_ref().zip(count_gap) {
            cx += gap;
            let galley = p.layout_no_wrap(count_str.clone(), count_font.clone(), count_color);
            let g_pos = Align2::LEFT_CENTER.anchor_size(pos2(cx, cy), galley.size()).min;
            tab_p.galley(g_pos, galley, count_color);
            cx += m.count_w;
        }
        if let Some(gap) = dot_gap {
            cx += gap;
            tab_p.circle_filled(pos2(cx + dot_d * 0.5, cy), dot_d * 0.5, SpPalette::BLUE_8);
            cx += dot_d;
        }
        if let Some((addon, gap)) = addon {
            tab_p.text(
                pos2(cx + gap + addon_w * 0.5, cy),
                Align2::CENTER_CENTER,
                addon.icon,
                w::font(addon_w),
                if focused { SpPalette::FOCUS_INK } else { addon.color },
            );
        }
    }

    if fit.shoulders {
        let rb_rect = Rect::from_min_size(
            pos2(x - fit.gap + flank_gap, cy - glyph_h * 0.5),
            vec2(rb_w, glyph_h),
        );
        glyphs::paint_glyph(p, rb_rect, rb_glyph, family, flank_style, s);
    }
}

/// Category-specific layout for the four detail tabs. First drop the optional
/// shoulder ornaments on compact views; then ellipsize text without overlapping
/// hit targets or stealing space from a label that already fits.
fn detail_tab_widths(available: f32, wanted: [f32; 4]) -> [f32; 4] {
    let floor = paint::MIN_HIT_TARGET_PX.min(available / 4.0);
    let free = (available - 4.0 * floor).max(0.0);
    let flex: f32 = wanted.iter().map(|w| (w - floor).max(0.0)).sum();
    let factor = if flex > 0.0 {
        (free / flex).min(1.0)
    } else {
        0.0
    };
    wanted.map(|w| floor + (w - floor).max(0.0) * factor)
}

fn detail_status_badge_width(addon: &SpTabAddon, style: DetailTabStyle) -> f32 {
    if style.native_rail && matches!(addon.icon, icons::CHECK | icons::QUESTION) {
        24.0 * style.scale
    } else {
        20.0 * style.scale
    }
}

fn detail_paint_status_badge(
    p: &Painter,
    center: Pos2,
    addon: &SpTabAddon,
    style: DetailTabStyle,
    focused: bool,
) {
    let s = style.scale;
    let ink = if focused {
        SpPalette::FOCUS_INK
    } else {
        addon.color
    };
    if !style.native_rail || style.high_contrast {
        p.text(
            center,
            Align2::CENTER_CENTER,
            addon.icon,
            w::font(15.0 * s),
            ink,
        );
        return;
    }
    match addon.icon {
        icons::CHECK => {
            let r = 9.25 * s;
            let (disk, mark) = if focused {
                (SpPalette::FOCUS_INK, SpPalette::FOCUS_BG)
            } else {
                (SpPalette::BLUE_8, SpPalette::FOCUS_INK)
            };
            p.circle_filled(center, r, disk);
            let stroke = Stroke::new(2.5 * s, mark);
            let joint = center + vec2(-0.12, 0.34) * r;
            p.line_segment([center + vec2(-0.59, -0.03) * r, joint], stroke);
            p.line_segment([joint, center + vec2(0.59, -0.41) * r], stroke);
        }
        icons::QUESTION => {
            let r = 8.7 * s;
            let stroke = Stroke::new(1.55 * s, ink);
            for i in 0..12 {
                let a = std::f32::consts::TAU * i as f32 / 12.0;
                let b = a + 0.32;
                p.line_segment(
                    [
                        center + vec2(a.cos(), a.sin()) * r,
                        center + vec2(b.cos(), b.sin()) * r,
                    ],
                    stroke,
                );
            }
            p.text(
                center,
                Align2::CENTER_CENTER,
                "?",
                w::font_bold(10.0 * s),
                ink,
            );
        }
        // These are actual metadata categories, not alternative Verified art.
        _ => {
            p.text(
                center,
                Align2::CENTER_CENTER,
                addon.icon,
                w::font(15.0 * s),
                ink,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_detail_tab_strip(
    p: &Painter,
    strip: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>; 4],
    active_idx: usize,
    family: GlyphFamily,
    style: DetailTabStyle,
    addon: Option<SpTabAddon>,
    mut state: impl FnMut(usize, Rect, Rect) -> TabState,
) -> bool {
    let s = primitives::sanitize_scale(style.scale);
    let style = DetailTabStyle { scale: s, ..style };
    let high_contrast = style.high_contrast;
    if !primitives::rect_is_finite(strip) || !strip.is_positive() {
        return false;
    }
    let clipped = clip.intersect(strip).intersect(p.clip_rect());
    if !clipped.is_positive() {
        return false;
    }
    let mut selected_label_painted=false;
    let p = p.with_clip_rect(clipped);
    // The dsh44 detail golden has the same 34px face on first paint and
    // after scrolling, with 16px side padding and an approximately 2px gap.
    // These DOM metrics are logical units; apply the frame scale exactly once.
    let stock_tabs = style.native_rail && !high_contrast;
    let (gap_units, pad_units, face_units) = if stock_tabs {
        (2.0, 16.0, 34.0)
    } else {
        (5.0, 14.0, if style.native_rail { 36.0 } else { 34.0 })
    };
    let label_size = SpTypography::TAB_LABEL * s;
    let font = if stock_tabs { w::font_bold(label_size) } else { w::font_semibold(label_size) };
    let count_font = w::font_bold(11.0 * s);
    let gap_budget = (strip.width() - 4.0 * paint::MIN_HIT_TARGET_PX).max(0.0);
    let gap = (gap_units * s).min(gap_budget / 3.0);
    let pad = pad_units * s;
    let inset = 6.0 * s;
    let count: [Option<(String, f32)>; 4] = tabs.map(|tab| tab.count.map(|n| {
        let text = n.to_string();
        let width = p.layout_no_wrap(text.clone(), count_font.clone(), SpPalette::FIELD_LABEL).size().x;
        (text, width)
    }));
    let labels = tabs.map(|tab| tab.label.to_uppercase());
    let wanted = std::array::from_fn(|i| {
        let tab = tabs[i];
        let label = &labels[i];
        let width = if stock_tabs {
            detail_stock_tab_label(&p, label, font.clone(), SpPalette::FIELD_LABEL, f32::INFINITY, s).size().x
        } else {
            p.layout_no_wrap(label.clone(), font.clone(), SpPalette::FIELD_LABEL).size().x
        };
        width + 2.0 * pad + count[i].as_ref().map_or(0.0, |(_, w)| w + inset)
            + if tab.unread_dot { 11.0 * s } else { 0.0 }
            + addon.as_ref().filter(|a| a.index == i).map_or(0.0, |a| detail_status_badge_width(a, style))
    });
    let glyph_h = 20.0 * s;
    let lb = glyphs::measure_glyph(&p, SteamGlyph::Lb, family, glyph_h, s);
    let rb = glyphs::measure_glyph(&p, SteamGlyph::Rb, family, glyph_h, s);
    // Reserve equal space on each side so differences in badge widths never
    // move the centers of the four actual controls.
    let ornament_w = lb.max(rb) + 12.0 * s;
    let minimum_for_badges: f32 = wanted.iter().map(|w| w.max(paint::MIN_HIT_TARGET_PX)).sum();
    let show_shoulders = family != GlyphFamily::Keyboard
        && strip.width() >= minimum_for_badges + 3.0 * gap + 2.0 * ornament_w;
    let available = strip.width() - 3.0 * gap - if show_shoulders { 2.0 * ornament_w } else { 0.0 };
    let widths = detail_tab_widths(available, wanted);
    let inner_w = widths.iter().sum::<f32>() + 3.0 * gap;
    let mut x = strip.center().x - 0.5 * inner_w;
    let y = strip.center().y;
    if show_shoulders {
        for (glyph, gx, w) in [(SteamGlyph::Lb, x - 12.0 * s - lb, lb),
            (SteamGlyph::Rb, x + inner_w + 12.0 * s, rb)] {
            glyphs::paint_glyph(&p, Rect::from_min_size(pos2(gx, y - glyph_h * 0.5), vec2(w, glyph_h)),
                glyph, family, GlyphStyle::TabFlank, s);
        }
    }

    let mut registered = Vec::with_capacity(tabs.len());
    for (i, (tab, width)) in tabs.iter().zip(widths).enumerate() {
        let right = (x + width).min(strip.right());
        let hit_rect = Rect::from_min_max(
            pos2(x.max(strip.left()), strip.top()),
            pos2(right, strip.bottom()),
        );
        x = right + gap;
        if hit_rect.is_positive() {
            registered.push((i, tab, hit_rect, state(i, hit_rect, clipped)));
        }
    }
    let focused_idx = registered.iter().rposition(|(_, _, _, hit)| hit.focused);
    for (index, (i, tab, hit_rect, mut hit)) in registered.into_iter().enumerate() {
        hit.focused = focused_idx == Some(index);
        let width = hit_rect.width();
        let h = (face_units * s).min(hit_rect.height());
        let face = Rect::from_min_max(
            pos2(hit_rect.left(), hit_rect.center().y - 0.5 * h),
            pos2(hit_rect.right(), hit_rect.center().y + 0.5 * h),
        );
        let radius = primitives::corner_radius(h * 0.5);
        let ink = if hit.focused { SpPalette::FOCUS_INK }
            else if active_idx == i { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
        if hit.focused {
            p.rect_filled(face, radius, SpPalette::FOCUS_BG);
            if high_contrast {
                p.rect_stroke(face, radius, Stroke::new((2.0 * s).max(1.0), SpPalette::BLUE_8), StrokeKind::Inside);
            }
        } else {
            paint_unfocused_tab_surface(&p, face, radius, active_idx == i, hit.glow, 1.0);
        }

        let pp = p.with_clip_rect(face);
        let side = pad.min(0.16 * width);
        let full = (width - 2.0 * side).max(0.0);
        let badge = addon.as_ref().filter(|a| {
            a.index == i && full >= (detail_status_badge_width(a, style) + 14.0 * s).min(wanted[i])
        });
        let badge_w = badge.map_or(0.0, |a| detail_status_badge_width(a, style));
        let dot = tab.unread_dot && full - badge_w >= 40.0 * s;
        let dot_w = if dot { 11.0 * s } else { 0.0 };
        let count = count[i].as_ref().filter(|(_, w)| full - badge_w - dot_w - w - inset >= 28.0 * s);
        let count_w = count.map_or(0.0, |(_, w)| w + inset);
        let limit = (full - badge_w - dot_w - count_w).max(0.0);
        let label = &labels[i];
        let galley = (limit > 0.0 && !label.is_empty()).then(|| {
            if stock_tabs {
                detail_stock_tab_label(&pp, label, font.clone(), ink, limit, s)
            } else {
                paint::layout_line(&pp, label, font.clone(), ink, limit)
            }
        });
        let measured = galley.as_ref().map_or(0.0, |g| g.size().x.min(limit));
        let mut tx = face.center().x - 0.5 * (measured + count_w + dot_w + badge_w);
        if let Some(galley) = galley.filter(|_| measured > 0.0) {
            // A single wide glyph/ellipsis may still exceed the wrap width.
            // Give it a separate ink clip so it cannot overlap real suffixes.
            let label_lane = Rect::from_min_max(
                pos2(tx, face.top()),
                pos2(tx + measured, face.bottom()),
            );
            let full_label=!galley.elided && galley.text()==label.as_str()
                && galley.size().x>0.0 && galley.size().y>0.0;
            let label_painter=pp.with_clip_rect(label_lane);
            let actual=paint::line_galley(
                &label_painter,
                pos2(tx, y),
                Align2::LEFT_CENTER,
                label,
                galley,
                ink,
            );
            if active_idx==i {
                selected_label_painted=full_label && primitives::rect_is_finite(actual)
                    && actual.is_positive() && label_painter.clip_rect().contains_rect(actual);
            }
        }
        tx += measured;
        if let Some((value, w)) = count {
            paint::line(&pp, pos2(tx + inset, y), Align2::LEFT_CENTER, value, count_font.clone(), ink, *w + 1.0);
            tx += count_w;
        }
        if dot {
            pp.circle_filled(pos2(tx + 7.0 * s, y), 2.5 * s, SpPalette::BLUE_8);
            tx += dot_w;
        }
        if let Some(badge) = badge {
            let center = pos2(tx + (badge_w * 0.5) + 2.0 * s, y);
            detail_paint_status_badge(&pp, center, badge, style, hit.focused);
        }
    }
    selected_label_painted
}

fn detail_stock_tab_label(
    p: &Painter, label: &str, font: egui::FontId, ink: Color32, limit: f32, s: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, ink, limit.max(1.0));
    // dsh44 first and scrolled frames agree: 0.5 logical px of letter spacing.
    // Apply the same tracking in measurement and painting, without multiplying DPR.
    for section in &mut job.sections {
        section.format.extra_letter_spacing = 0.5 * s;
    }
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}


#[cfg(test)]
mod w37_tab_band_tests {
    use super::*;

    #[test]
    fn w37_tab_band_uses_one_visible_lane_for_input_and_selected_ink() {
        use egui::epaint::Shape;

        let labels = [
            "\u{6599}\u{7406}\u{6d4b}\u{8bd5}",
            "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627} localized text that is extremely long",
            "\u{1f469}\u{200d}\u{1f680}\u{1f31f}",
            "Localized and counted",
        ];
        let tabs = labels.map(|label| SpTabItem {
            id: Id::new(label),
            label,
            count: Some(12345),
            unread_dot: true,
        });
        for (scale, dpr) in [(1.0, 1.0), (1.25, 1.0), (1.5, 1.5), (1.42, 1.42)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.set_pixels_per_point(dpr);
            for (width, selected) in [(0.0, 0), (1.0, 3), (65.0, 2), (150.0, 1), (600.0, 0)] {
                let band = Rect::from_min_size(pos2(35.0, 40.0), vec2(width, 32.0 * scale));
                let mut hits = Vec::new();
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    paint_tab_bar_in_viewport(
                        ui.painter(), band, ui.painter().clip_rect(), &tabs, selected, GlyphFamily::SteamDeck, scale,
                        None, SpTabStyle::Standard, false, [SteamGlyph::Lb, SteamGlyph::Rb],
                        |idx, hit, clip| {
                            assert!(hit.is_positive());
                            assert!(clip.contains_rect(hit));
                            hits.push((idx, hit));
                            TabState::default()
                        },
                    );
                });
                textures.finish(&mut output);
                if width == 0.0 {
                    assert!(hits.is_empty());
                } else {
                    assert_eq!(hits.len(), tabs.len(), "{width}@{scale}");
                    let tab = hits[selected].1;
                    for pair in hits.windows(2) {
                        assert!(pair[0].1.right() <= pair[1].1.left());
                    }
                    assert!(output.shapes.iter().any(|shape| match &shape.shape {
                        Shape::Rect(shape) if shape.fill == SpPalette::SURFACE_TRANSLUCENT_15 => {
                            (shape.rect.left() - tab.left()).abs() < 0.001
                                && (shape.rect.right() - tab.right()).abs() < 0.001
                        }
                        _ => false,
                    }), "selected ink must track the currently registered lane: {width}@{scale}");
                }
            }
        }
    }

    #[test]
    fn w52_tab_band_clips_without_recentring_active_or_focused_lanes() {
        use egui::epaint::Shape;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(20.0, 15.0), vec2(940.0, 500.0));
        let labels = ["Installed titles", "A long translated category", "Collections", "Non-Steam"];
        let tabs = labels.map(|label| SpTabItem {
            id: Id::new(label), label, count: Some(121), unread_dot: false,
        });
        for scale in [0.85, 1.0, 1.25, 1.42, 1.5] {
            let band = Rect::from_min_size(pos2(70.0, 80.0), vec2(632.0, 58.0 * scale));
            let cropped = Rect::from_min_max(
                band.min + vec2(105.0, 9.0),
                band.max - vec2(50.0, 0.0),
            );
            let mut sample = |clip: Rect, active: usize, focus: usize| {
                let mut hits: Vec<Rect> = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    ..Default::default() }, |ui| {
                    let painter = ui.painter().with_clip_rect(clip);
                    paint_tab_bar_in_viewport(
                        &painter, band, painter.clip_rect(), &tabs, active, GlyphFamily::SteamDeck, scale,
                        None, SpTabStyle::Standard, false, [SteamGlyph::Lb, SteamGlyph::Rb],
                        |i, rect, actual_clip| {
                            assert_eq!(actual_clip, band.intersect(clip));
                            hits.push(rect);
                            TabState { focused: i == focus, glow: 0.0 }
                        },
                    );
                });
                textures.finish(&mut out);
                let faces: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG
                        || r.fill == SpPalette::SURFACE_TRANSLUCENT_15 => {
                            assert_eq!(shape.clip_rect, band.intersect(clip));
                            Some((r.rect.center(), r.fill))
                        }
                    _ => None,
                }).collect();
                assert_eq!(faces.len(), 2);
                assert!(faces.contains(&(hits[active].center(), SpPalette::SURFACE_TRANSLUCENT_15)));
                assert!(faces.contains(&(hits[focus].center(), SpPalette::FOCUS_BG)));
                hits
            };
            let original = sample(band, 1, 2);
            assert_eq!(sample(cropped, 2, 1), original);
            assert_eq!(sample(cropped, 1, 2), original);
        }
    }

    #[test]
    fn w52_tab_band_later_touch_focus_replaces_early_focus_in_one_paint() {
        use egui::epaint::Shape;
        let tabs = ["One", "Two", "Three", "Four"].map(|label| SpTabItem {
            id: Id::new(label),label,count:None,unread_dot:false,
        });
        for scale in [1.0,1.5] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let band=Rect::from_min_size(pos2(18.0,40.0),vec2(600.0,60.0*scale));
            for detail in [false,true] {
                let mut hits=Vec::new();
                let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
                    let state=|idx, rect, _| {
                        hits.push(rect);
                        // Focus::item can report the earlier controller item
                        // before the later real touch target moves focus.
                        TabState{focused:idx==0||idx==3,glow:0.0}
                    };
                    if detail {
                        paint_detail_tab_strip(ui.painter(),band,band,&tabs,1,GlyphFamily::SteamDeck,
                            DetailTabStyle{scale,high_contrast:false,native_rail:true},None,state);
                    } else {
                        paint_tab_bar_in_viewport(ui.painter(),band,ui.painter().clip_rect(),&tabs,1,GlyphFamily::SteamDeck,scale,None,
                            SpTabStyle::Standard,false,[SteamGlyph::Lb,SteamGlyph::Rb],state);
                    }
                });
                textures.finish(&mut output);
                assert_eq!(hits.len(),4);
                let faces:Vec<_>=output.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill==SpPalette::FOCUS_BG=>Some(r.rect),
                    _=>None,
                }).collect();
                assert_eq!(faces.len(),1);
                assert!((faces[0].center().x-hits[3].center().x).abs()<0.01);
            }
        }
    }

    #[test]
    fn w52_detail_tab_selected_receipt_only_from_complete_visible_actual_galley(){
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let labels=["Activity","Your stuff","Community","Game info"];
        let tabs=labels.map(|label|SpTabItem{id:Id::new(label),label,count:None,unread_dot:false});
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1600.0,900.0));
        for scale in [1.0,1.25,1.42,1.5]{
            for selected in 0..4 {
                let mut result=false;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    let strip=Rect::from_min_size(pos2(30.0,200.0),vec2(1400.0,64.0*scale));
                    result=paint_detail_tab_strip(ui.painter(),strip,screen,&tabs,selected,GlyphFamily::Keyboard,
                        DetailTabStyle{scale,high_contrast:false,native_rail:true},None,|_,_,_|TabState::default());
                });
                textures.finish(&mut out);
                assert!(result,"selected {selected} at {scale}");
                assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(t)
                    if t.galley.text()==labels[selected].to_uppercase() && !t.galley.elided)));
            }
        }
        for (width,height) in [(15.0,44.0),(500.0,1.0),(0.0,44.0)]{
            let mut result=true;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                let strip=Rect::from_min_size(pos2(101.0,100.0),vec2(width,44.0));
                let clip=Rect::from_min_size(strip.min,vec2(width,height));
                result=paint_detail_tab_strip(ui.painter(),strip,clip,&tabs,1,GlyphFamily::Keyboard,
                    DetailTabStyle{scale:1.5,high_contrast:false,native_rail:true},None,|_,_,_|TabState::default());
            });
            textures.finish(&mut out);
            assert!(!result,"elided or clipped selection cannot publish");
        }
    }

    #[test]
    fn w52_detail_tab_label_uses_its_own_ink_clip() {
        use egui::epaint::Shape;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let labels = ["Activity long label", "Your stuff", "Community", "Game info"];
        let tabs = labels.map(|label| SpTabItem {
            id: Id::new(label), label, count: None, unread_dot: false,
        });
        for native_rail in [true, false] {
            let strip = Rect::from_min_size(pos2(101.0, 100.0), vec2(245.0, 68.0));
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_detail_tab_strip(
                    ui.painter(), strip, strip, &tabs, 0, GlyphFamily::Xbox,
                    DetailTabStyle { scale: 1.5, high_contrast: false, native_rail },
                    None, |_, _, _| TabState::default(),
                );
            });
            textures.finish(&mut out);
            let text: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Text(t) if t.galley.job.text == "ACTIVITY LONG LABEL" => {
                    Some(shape.clip_rect)
                }
                _ => None,
            }).collect();
            assert_eq!(text.len(), 1);
            assert!(strip.contains_rect(text[0]));
            assert!(text[0].height() < strip.height());
            assert!(text[0].width() < strip.width() / 4.0);
        }
    }

    #[test]
    fn m42i_focus_fade_and_outline_track_current_tabs_after_reflow_and_scroll() {
        use egui::epaint::Shape;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        for (scale, dpr) in [(1.0, 1.0), (1.25, 1.0), (1.5, 1.5), (1.42, 1.42)] {
            for (style, detail) in [
                (SpTabStyle::Standard, false),
                (SpTabStyle::Library, false),
                (SpTabStyle::Standard, true),
            ] {
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(dpr);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut previous = None;
                for scrolled in [false, true] {
                    let labels = if scrolled {
                        ["\u{00dc}bertragungsverlauf und Synchronisation", "Friends",
                            "\u{041c}\u{043e}\u{0438} \u{0438}\u{0433}\u{0440}\u{044b}", "Derni\u{00e8}res activit\u{00e9}s"]
                    } else {
                        ["Games", "Installed titles", "Communaut\u{00e9}", "Friends"]
                    };
                    let tabs: [SpTabItem<'_>; 4] = std::array::from_fn(|i| SpTabItem {
                        id: Id::new(("ribbon-reflow", i)),
                        label: labels[i],
                        count: (i == 0).then_some(12345),
                        unread_dot: i == 0,
                    });
                    let band = Rect::from_min_size(
                        pos2(30.0, if scrolled { 81.0 } else { 144.0 }),
                        vec2(if scrolled { 325.0 } else { 684.0 }, 58.0 * scale),
                    );
                    let clip = if scrolled {
                        Rect::from_min_max(band.min + vec2(12.0, 17.0), band.max - vec2(5.0, 0.0))
                    } else {
                        band
                    };
                    let active = if scrolled { 0 } else { 1 };
                    let focus = if scrolled { 3 } else { 0 };
                    let mut hits = Vec::new();
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            let p = ui.painter().with_clip_rect(clip);
                            let state = |i, hit, hit_clip| {
                                hits.push((i, hit, hit_clip));
                                TabState {
                                    // A later pointer target can win after the old
                                    // controller target has already registered.
                                    focused: i == 0 || i == focus,
                                    glow: if scrolled && i == 0 { 0.6 }
                                        else if i == 2 { f32::INFINITY } else { 0.0 },
                                }
                            };
                            if detail {
                                paint_detail_tab_strip(&p, band, clip, &tabs, active,
                                    GlyphFamily::SteamDeck, DetailTabStyle {
                                        scale, high_contrast: true, native_rail: true,
                                    }, None, state);
                            } else {
                                paint_tab_bar_in_viewport(&p, band, p.clip_rect(), &tabs, active, GlyphFamily::SteamDeck,
                                    scale, None, style, true,
                                    [SteamGlyph::Lb, SteamGlyph::Rb], state);
                            }
                        },
                    );
                    textures.finish(&mut out);
                    assert_eq!(hits.len(), 4);
                    for (i, (idx, hit, hit_clip)) in hits.iter().enumerate() {
                        assert_eq!(*idx, i);
                        assert_eq!(*hit_clip, clip);
                        assert!(band.contains_rect(*hit) && hit.is_positive());
                    }
                    for pair in hits.windows(2) {
                        assert!(pair[0].1.right() <= pair[1].1.left());
                    }

                    let matching_plates = |color| {
                        out.shapes.iter().filter_map(|shape| match &shape.shape {
                            // LB and RB can use the same fill as the active tab. Only
                            // exclude the asymmetric bumpers completely outside the strip:
                            // a duplicate plate (even in a gap) must still fail the count.
                            Shape::Rect(r) if r.fill == color => {
                                let lb = r.rect.right() <= hits[0].1.left()
                                    && r.corner_radius.nw > r.corner_radius.ne;
                                let rb = r.rect.left() >= hits[3].1.right()
                                    && r.corner_radius.ne > r.corner_radius.nw;
                                (!(lb || rb)).then_some((r.rect, shape.clip_rect))
                            }
                            _ => None,
                        }).collect::<Vec<_>>()
                    };
                    let assert_plate = |color, i: usize| {
                        let plates = matching_plates(color);
                        assert_eq!(plates.len(), 1, "unexpected number of plates at {scale}@{dpr}");
                        let (face, ink_clip) = plates[0];
                        let hit = hits[i].1;
                        assert!((face.left() - hit.left()).abs() < 0.001);
                        assert!((face.right() - hit.right()).abs() < 0.001);
                        assert!((face.center().y - hit.center().y).abs() < 0.001);
                        assert_eq!(ink_clip, hits[i].2);
                    };
                    assert_plate(SpPalette::FOCUS_BG, focus);
                    assert_plate(SpPalette::SURFACE_TRANSLUCENT_15, active);
                    let outlines: Vec<_> = out.shapes.iter().filter_map(|shape| {
                        match &shape.shape {
                            Shape::Rect(r) if r.stroke.color == SpPalette::BLUE_8
                                && r.stroke.width > 0.0 => Some((r.rect, shape.clip_rect)),
                            _ => None,
                        }
                    }).collect();
                    assert_eq!(outlines.len(), 1);
                    let focused_hit = hits[focus].1;
                    assert!((outlines[0].0.center().x - focused_hit.center().x).abs() < 0.001);
                    assert_eq!(outlines[0].1, clip);
                    if scrolled && !detail {
                        let shadows = matching_plates(SpPalette::SHADOW_SUBTLE);
                        assert_eq!(shadows.len(), 1);
                        assert!(clip.contains_rect(shadows[0].1));
                        assert!(shadows[0].1.left() >= hits[focus - 1].1.right());
                    }

                    let pulse = SpPalette::SURFACE_TRANSLUCENT_15
                        .gamma_multiply(0.6 * if detail { 1.0 } else { 0.5 });
                    if scrolled {
                        assert_ne!(previous, Some(hits[0].1));
                        assert_plate(pulse, active);
                    } else {
                        assert!(matching_plates(pulse).is_empty());
                    }
                    previous = Some(hits[0].1);
                }
            }
        }
    }

    #[test]
    fn m42i_full_label_has_a_separate_clip_from_its_inline_count() {
        use egui::epaint::Shape;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        let tabs = ["Favoriten \u{00dc}bersicht", "New", "Games", "Downloads"].map(|label| {
            SpTabItem {
                id: Id::new(label),
                label,
                count: (label == "Favoriten \u{00dc}bersicht").then_some(12345),
                unread_dot: false,
            }
        });
        for (scale, dpr) in [(1.0, 1.0), (1.25, 1.25), (1.5, 1.5), (1.42, 1.42)] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(dpr);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut hit = Rect::NOTHING;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let band = Rect::from_min_size(pos2(50.0, 100.0), vec2(900.0, 60.0 * scale));
                    paint_tab_bar_in_viewport(
                        ui.painter(), band, ui.painter().clip_rect(), &tabs, 0, GlyphFamily::SteamDeck, scale,
                        None, SpTabStyle::Library, false,
                        [SteamGlyph::Lb, SteamGlyph::Rb], |i, rect, _| {
                            if i == 0 {
                                hit = rect;
                            }
                            TabState::default()
                        },
                    );
                },
            );
            textures.finish(&mut output);
            let label = tabs[0].label.to_uppercase();
            let ink = |expected: &str| {
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.text() == expected && !text.galley.elided => {
                        Some((text.pos.x, shape.clip_rect))
                    }
                    _ => None,
                }).expect("the real unelided text and full count must both paint")
            };
            let (label_x, label_clip) = ink(&label);
            let (count_x, count_clip) = ink("12345");
            assert!(hit.contains_rect(label_clip) && hit.contains_rect(count_clip));
            assert!(label_clip.left() <= label_x && label_x < label_clip.right());
            assert!(label_clip.right() < count_x && count_x < count_clip.right());
        }
    }


    #[test]
    fn m57e_library_count_floor_keeps_bumpers_and_hit_lanes_when_fit_is_possible() {
        use egui::epaint::Shape;
        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1600.0,420.0));
        let labels = ["A long translated installed library category with extended text",
            "Favoriten", "Collections", "All games", "Installed", "Non-Steam", "Soundtracks"];
        let counts = [12345,6789,23456,7890,34567,8901,45678];
        let tabs = std::array::from_fn::<_,7,_>(|i| SpTabItem {
            id: Id::new(("synthetic-library",i)), label: labels[i], count: Some(counts[i]), unread_dot:false,
        });
        for scale in [1.42_f32,1.5] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            let mut baseline_lanes = None;
            let mut width = 0.0;
            let mut observations = Vec::new();
            for active in [0,1,2,6,1] {
                let mut hits = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter();
                    let font = w::font_bold(12.0*scale);
                    // Independent conservative budget: label 12s, count gap
                    // 6s, both insets 8s, 2s extra room; full glyph cells.
                    width = counts.iter().map(|n|
                        (paint::text_width(p,&n.to_string(),font.clone())+28.0*scale).max(44.0)
                    ).sum::<f32>() + 6.0*8.0*scale + 24.0*scale
                        + glyphs::measure_glyph(p,SteamGlyph::Lb,GlyphFamily::SteamDeck,22.0*scale,scale)
                        + glyphs::measure_glyph(p,SteamGlyph::Rb,GlyphFamily::SteamDeck,22.0*scale,scale);
                    let band = Rect::from_min_size(pos2(40.0,100.0),vec2(width,60.0*scale));
                    paint_tab_bar_in_viewport(p,band,screen,&tabs,active,GlyphFamily::SteamDeck,scale,
                        None,SpTabStyle::Library,false,[SteamGlyph::Lb,SteamGlyph::Rb],
                        |i,rect,clip| { hits.push((i,rect,clip)); TabState::default() });
                });
                crate::test_textures::finish_frame(&ctx,&mut out);
                let band = Rect::from_min_size(pos2(40.0,100.0),vec2(width,60.0*scale));
                let left = out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Rect(r) if r.corner_radius.nw > r.corner_radius.ne => Some(r.rect), _=>None
                });
                let right = out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Rect(r) if r.corner_radius.ne > r.corner_radius.nw => Some(r.rect), _=>None
                });
                let painted: Vec<_> = counts.iter().map(|n| out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text() == n.to_string() && !t.galley.elided =>
                        Some((t.visual_bounding_rect(),s.clip_rect)), _=>None
                })).collect();
                let plate=out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill==SpPalette::SURFACE_TRANSLUCENT_15
                        && r.corner_radius.nw==r.corner_radius.ne => Some(r.rect), _=>None
                });
                observations.push((active,band,hits,painted,left,right,plate));
            }
            let mut shoulder_point = None;
            for (active,band,hits,painted,left,right,plate) in observations {
                assert_eq!(hits.len(),7);
                assert!(hits.iter().all(|(_,r,clip)| band.contains_rect(*r)&&r.width()>=44.0&&*clip==band));
                assert!(hits.windows(2).all(|w|w[0].1.right()<=w[1].1.left()));
                let left=left.expect("LB must remain visible when minimum ink and shoulders fit");
                let right=right.expect("RB must remain visible when minimum ink and shoulders fit");
                assert!(band.contains_rect(left)&&band.contains_rect(right)&&left.right()<=hits[0].1.left()
                    &&right.left()>=hits[6].1.right());
                shoulder_point=Some(right.center());
                for (i,ink) in painted.into_iter().enumerate() {
                    let (ink,clip)=ink.expect("full four/five digit count even when long label ellipsizes");
                    assert!(clip.contains_rect(ink)&&hits[i].1.contains_rect(ink));
                }
                let active_plate=plate.expect("selected tab plate");
                assert_eq!((active_plate.left(),active_plate.right()),(hits[active].1.left(),hits[active].1.right()));
                if let Some(prior)=baseline_lanes.as_ref() { assert_eq!(prior,&hits); }
                else { baseline_lanes=Some(hits); }
            }
            // The shoulder is a painted hint, never an overlapping direct tab
            // target. A real primary contact on the last tab still activates it.
            let lanes=baseline_lanes.unwrap();
            let band=Rect::from_min_size(pos2(40.0,100.0),vec2(width,60.0*scale));
            let mut clicked=Vec::new();
            let button=|at,pressed| egui::Event::PointerButton {
                pos:at, button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE,
            };
            for (at, expected) in [(shoulder_point.unwrap(),None),(lanes[6].1.center(),Some(6))] {
                for events in [vec![egui::Event::PointerMoved(at)],vec![button(at,true)],vec![button(at,false)]] {
                    let mut output=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),events,..Default::default()},|ui| {
                        paint_tab_bar_in_viewport(ui.painter(),band,screen,&tabs,1,GlyphFamily::SteamDeck,scale,
                            None,SpTabStyle::Library,false,[SteamGlyph::Lb,SteamGlyph::Rb],|i,r,clip| {
                                if ui.interact(r.intersect(clip),tabs[i].id,egui::Sense::click()).clicked() {clicked.push(i);}
                                TabState::default()
                            });
                    });
                    crate::test_textures::finish_frame(&ctx,&mut output);
                }
                assert_eq!(clicked,expected.into_iter().collect::<Vec<_>>());
                clicked.clear();
            }
        }
    }

    #[test]
    fn m49x_compact_tab_end_uses_visible_lane_not_hidden_ink() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 220.0));
        let labels = ["Tous les jeux installés", "Colecciones", "Без категории", "Conținutul comunității"];
        let tabs = labels.map(|label| SpTabItem {
            id: Id::new(label), label, count: Some(12345), unread_dot: false,
        });
        for s in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let band = Rect::from_min_max(pos2(140.0, 14.0), pos2(320.0, 14.0 + 56.0 * s));
            let parent = Rect::from_min_max(screen.min, pos2(screen.right() - 16.0, screen.bottom()));
            let mut frame = |events, enabled: bool, focus: usize| {
                let mut lanes = Vec::new();
                let mut clicks = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let p = ui.painter().with_clip_rect(parent);
                    paint_tab_bar_in_viewport(
                        &p, band, screen, &tabs, 0, GlyphFamily::SteamDeck, s,
                        None, SpTabStyle::Library, false, [SteamGlyph::Lb, SteamGlyph::Rb],
                        |i, lane, clip| {
                            let visible = lane.intersect(clip);
                            if enabled && visible.is_positive()
                                && ui.interact(visible, tabs[i].id, egui::Sense::click()).clicked()
                            {
                                clicks.push(i);
                            }
                            lanes.push((lane, clip));
                            TabState { focused: i == focus, glow: 0.0 }
                        },
                    );
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (lanes, clicks, out.shapes)
            };
            let (lanes, _, ink) = frame(vec![], true, 3);
            let (last, clip) = lanes[3];
            assert_eq!(clip, band.intersect(parent));
            let plate = ink.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG => Some((r.rect, shape.clip_rect)),
                _ => None,
            }).expect("focused tab plate");
            assert_eq!((plate.0.left(), plate.0.right(), plate.1), (last.left(), last.right(), clip));
            let hidden = pos2(last.right() - 2.0, last.center().y);
            let visible = last.intersect(clip).center();
            assert!(last.contains(hidden) && !clip.contains(hidden));
            assert!(last.contains(visible) && clip.contains(visible));
            let button = |pos, pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            for (pt, enabled, expect) in [
                (hidden, true, None), (visible, false, None), (visible, true, Some(3)),
            ] {
                frame(vec![egui::Event::PointerMoved(pt)], enabled, 2);
                assert!(frame(vec![button(pt, true)], enabled, 2).1.is_empty());
                let (now, clicks, _) = frame(vec![button(pt, false)], enabled, 3);
                assert_eq!(now, lanes, "source focus change must not retarget the visible lane");
                assert_eq!(clicks, expect.into_iter().collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn m49c_parent_clip_cannot_drop_compact_tabs_from_the_logical_band() {
        let labels = [
            "Installed games",
            "A long translated tab title",
            "Collections",
            "Non-Steam",
            "Soundtracks",
            "Activity",
            "Community content",
            "Recently played",
        ];
        let tabs = labels.map(|label| SpTabItem {
            id: Id::new(label),
            label,
            count: Some(12345),
            unread_dot: label == "Activity",
        });
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let band = Rect::from_min_size(pos2(100.0, 100.0), vec2(288.0, 60.0 * scale));
            let no_overlap = band.translate(vec2(0.0, band.height()));
            let left_crop = Rect::from_min_max(band.min + vec2(37.0, 0.0), band.max);
            let right_crop = Rect::from_min_max(band.min, band.max - vec2(37.0, 0.0));
            let mut original_lanes = None;

            // Replay the caller's committed indexes as it steps in both directions.
            // The painter consumes these indexes; it does not dispatch LB/RB.
            for (active, focus, parent_clip, viewport) in [
                (0, 1, screen, band),
                (1, 2, screen, left_crop),
                (2, 3, right_crop, screen),
                (3, 4, screen, no_overlap),
                (4, 5, no_overlap, screen),
                (3, 2, no_overlap, band),
                (2, 1, screen, right_crop),
                (1, 0, screen, band),
            ] {
                let clip = band.intersect(parent_clip).intersect(viewport);
                let mut lanes = Vec::new();
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        let parent = ui.painter().with_clip_rect(parent_clip);
                        paint_tab_bar_in_viewport(
                            &parent, band, viewport, &tabs, active, GlyphFamily::SteamDeck,
                            scale, None, SpTabStyle::Standard, false, [SteamGlyph::Lb, SteamGlyph::Rb],
                            |idx, lane, pointer_clip| {
                                assert_eq!(pointer_clip, clip);
                                assert_eq!(idx, lanes.len());
                                lanes.push(lane);
                                TabState { focused: idx == focus, glow: 0.0 }
                            },
                        );
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut output);
                assert_eq!(lanes.len(), tabs.len(), "lost logical lanes at {scale}: {parent_clip:?}, {viewport:?}");
                for (idx, lane) in lanes.iter().enumerate() {
                    assert!(lane.is_positive() && band.contains_rect(*lane));
                    assert!(lane.height() >= paint::MIN_HIT_TARGET_PX);
                    if idx > 0 {
                        assert!(lanes[idx - 1].right() <= lane.left());
                    }
                    if !clip.is_positive() {
                        assert!(!lane.intersect(clip).is_positive(), "hidden tabs cannot take pointer input");
                    }
                }
                assert_eq!(lanes.first().unwrap().left(), band.left());
                assert_eq!(lanes.last().unwrap().right(), band.right());
                if let Some(previous) = &original_lanes {
                    assert_eq!(&lanes, previous, "viewport or selection shifted hit lanes");
                } else {
                    original_lanes = Some(lanes.clone());
                }

                let plates: Vec<_> = output.shapes.iter().filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(shape)
                        if shape.fill == SpPalette::SURFACE_TRANSLUCENT_15
                            || shape.fill == SpPalette::FOCUS_BG =>
                    {
                        Some((shape.rect, shape.fill, clipped.clip_rect))
                    }
                    _ => None,
                }).collect();
                if clip.is_positive() {
                    assert_eq!(plates.len(), 2);
                    for (index, color) in [(active, SpPalette::SURFACE_TRANSLUCENT_15), (focus, SpPalette::FOCUS_BG)] {
                        let &(plate, _, plate_clip) = plates.iter().find(|(_, fill, _)| *fill == color).unwrap();
                        assert_eq!(plate.left(), lanes[index].left());
                        assert_eq!(plate.right(), lanes[index].right());
                        assert_eq!(plate_clip, clip);
                    }
                } else {
                    assert!(plates.is_empty(), "hidden tabs cannot emit a plate");
                    assert!(output.shapes.is_empty(), "hidden tabs cannot emit ink");
                }
            }
        }
    }

    #[test]
    fn w37_detail_zero_width_has_no_spurious_logical_pixel() {
        let view = Rect::from_min_size(pos2(35.0, 40.0), vec2(0.0, 32.0));
        assert_eq!(detail_tab_content_span(view, 1.5), (35.0, 0.0));
    }
    #[test]
    fn m54y_detail_localized_suffix_ink_and_direct_hit_lanes() {
        use egui::epaint::Shape;
        let labels = [
            "Aktivit\u{e4}ten deiner Freundesliste",
            "Tus logros y contenido adicional",
            "\u{421}\u{43e}\u{43e}\u{431}\u{449}\u{435}\u{441}\u{442}\u{432}\u{43e} \u{438}\u{433}\u{440}\u{43e}\u{43a}\u{43e}\u{432}",
            "Informations suppl\u{e9}mentaires du jeu",
        ];
        let tabs = std::array::from_fn::<_, 4, _>(|i| SpTabItem {
            id: Id::new(labels[i]),
            label: labels[i],
            count: [Some(12345), Some(678), None, None][i],
            unread_dot: false,
        });
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(2800.0, 400.0));
        for scale in [1.42_f32, 1.5] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            for width in [2600.0, 660.0] {
                let strip = Rect::from_min_size(pos2(20.0, 60.0), vec2(width, 58.0 * scale));
                let mut frame = |events: Vec<egui::Event>, clip: Rect, focus: usize| {
                    let mut lanes = Vec::new();
                    let mut clicked = Vec::new();
                    let mut receipt = false;
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                        |ui| {
                            let p = ui.painter().clone();
                            receipt = paint_detail_tab_strip(
                                &p, strip, clip, &tabs, 0, GlyphFamily::SteamDeck,
                                DetailTabStyle { scale, high_contrast: false, native_rail: true },
                                Some(SpTabAddon { index: 3, icon: icons::CHECK, color: SpPalette::BLUE_8 }),
                                |i, lane, effective| {
                                    let direct = lane.intersect(effective);
                                    if direct.is_positive() &&
                                        ui.interact(direct, tabs[i].id, egui::Sense::click()).clicked() {
                                        clicked.push(i);
                                    }
                                    lanes.push(lane);
                                    TabState { focused: i == focus, glow: 0.0 }
                                },
                            );
                        },
                    );
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    (lanes, clicked, receipt, out.shapes)
                };
                let (lanes, _, receipt, shapes) = frame(vec![], strip, 2);
                assert_eq!(lanes.len(), 4);
                for (i, lane) in lanes.iter().enumerate() {
                    assert!(strip.contains_rect(*lane) && lane.width() >= paint::MIN_HIT_TARGET_PX);
                    if i > 0 { assert!(lanes[i - 1].right() < lane.left()); }
                }
                let labels_upper = labels.map(str::to_uppercase);
                let find_text = |value: &str| -> Option<(Rect, Rect)> {
                    shapes.iter().find_map(|s| match &s.shape {
                        Shape::Text(t) if t.galley.job.text == value => Some((
                            s.clip_rect,
                            t.galley.mesh_bounds.translate(t.pos.to_vec2()).intersect(s.clip_rect),
                        )),
                        _ => None,
                    })
                };
                let badge = shapes.iter().find_map(|s| match &s.shape {
                    Shape::Circle(c) if c.fill == SpPalette::BLUE_8 &&
                        (c.radius - 9.25 * scale).abs() < 0.01 => Some((
                            s.clip_rect, Rect::from_center_size(c.center, vec2(c.radius * 2.0, c.radius * 2.0)),
                        )),
                    _ => None,
                });
                let active = shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_15 &&
                        r.rect.center() == lanes[0].center() &&
                        (r.rect.height() - 34.0 * scale).abs() < 0.1)).count();
                assert_eq!(active, 1, "active detail pill survives independent controller focus");
                let focus = shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG &&
                        r.rect.center() == lanes[2].center() &&
                        (r.rect.height() - 34.0 * scale).abs() < 0.1)).count();
                assert_eq!(focus, 1);
                for i in 0..4 {
                    let (label_clip, _) = find_text(&labels_upper[i]).expect("localized label shape");
                    assert!(lanes[i].contains_rect(label_clip));
                    if let Some(value) = tabs[i].count {
                        if let Some((count_clip, count_ink)) = find_text(&value.to_string()) {
                            assert!(lanes[i].contains_rect(count_clip));
                            assert!(count_ink.is_positive() && label_clip.right() <= count_ink.left());
                        } else {
                            assert!(width < 1000.0, "wide tabs must render the count");
                        }
                    }
                    if i == 3 {
                        if let Some((badge_clip, badge_rect)) = badge {
                            assert!(lanes[i].contains_rect(badge_clip));
                            assert!(badge_clip.contains_rect(badge_rect));
                            assert!(label_clip.right() <= badge_rect.left());
                        } else {
                            assert!(width < 1000.0, "wide tabs must render verified status art");
                        }
                    }
                }
                if width > 1000.0 { assert!(receipt, "complete active title should be observable"); }
                let cut = Rect::from_min_max(pos2(lanes[0].center().x, strip.top()), strip.max);
                let (now, _, cropped, _) = frame(vec![], cut, 1);
                assert_eq!(now, lanes, "crop and focus cannot recenter registered geometry");
                assert!(!cropped, "half-hidden active title cannot claim complete visible text");
                let pointer = |pos, pressed| egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                for (point, expect) in [
                    (pos2(lanes[0].left() + 1.0, lanes[0].center().y), None),
                    (lanes[1].center(), Some(1)),
                    (lanes[3].center(), Some(3)),
                ] {
                    frame(vec![egui::Event::PointerMoved(point)], cut, 2);
                    assert!(frame(vec![pointer(point, true)], cut, 2).1.is_empty());
                    let (next, clicks, _, _) = frame(vec![pointer(point, false)], cut, 3);
                    assert_eq!(next, lanes);
                    assert_eq!(clicks, expect.into_iter().collect::<Vec<_>>());
                }
            }
        }
    }


}
