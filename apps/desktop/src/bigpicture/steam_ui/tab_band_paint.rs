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
    let gutter = (view.width() * SpMetrics::PAGE_GUTTER_VW)
        .clamp(12.0 * s, (view.width() * 0.08).max(12.0 * s));
    let avail_w = (view.width() - 2.0 * gutter).max(1.0);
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

fn layout_tab_label(p: &Painter, text: &str, s: f32, color: Color32) -> Option<Arc<Galley>> {
    if text.is_empty() {
        return None;
    }
    let upper = text.to_uppercase();
    let mut job = LayoutJob::default();
    job.append(
        &upper,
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

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_tab_bar(
    p: &Painter,
    rect: Rect,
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
    if !primitives::rect_is_finite(rect) || tabs.is_empty() {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let library = style == SpTabStyle::Library;
    let standard_h = (32.0 * s).min(rect.height()).max(26.0 * s);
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

    let glyph_h = (22.0 * s).min(rect.height() * 0.72).max(14.0 * s);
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
        label_w: f32,
        count_text: Option<String>,
        count_w: f32,
        content_w: f32,
        pill_w: f32,
    }

    let mut measured = Vec::with_capacity(tabs.len());
    for (idx, tab) in tabs.iter().enumerate() {
        let label_w =
            layout_tab_label(p, tab.label, s, SpPalette::HIGH_EMPHASIS).map_or(0.0, |g| g.size().x);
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
        measured.push(MeasuredTab {
            label_w,
            count_text,
            count_w,
            content_w,
            pill_w,
        });
    }

    let tabs_sum_w: f32 = measured.iter().map(|m| m.pill_w).sum();
    let tabs_gaps_w = tab_gap * (tabs.len().saturating_sub(1) as f32);
    let flanks_total_w = lb_w + flank_gap + flank_gap + rb_w;
    let avail_tabs_w = (rect.width() - flanks_total_w - tabs_gaps_w).max(0.0);
    let shrink = if tabs_sum_w > avail_tabs_w && tabs_sum_w > 0.0 && avail_tabs_w > 0.0 {
        avail_tabs_w / tabs_sum_w
    } else {
        1.0
    };
    let total_w = flanks_total_w + tabs_sum_w * shrink + tabs_gaps_w;
    let start_x = (rect.center().x - total_w * 0.5).max(rect.left());
    let below_center = if library {
        (4.0 * s).min((rect.height() - visual_h) * 0.25)
    } else {
        0.0
    };
    let cy = rect.center().y + below_center;

    let lb_rect = Rect::from_min_size(pos2(start_x, cy - glyph_h * 0.5), vec2(lb_w, glyph_h));
    glyphs::paint_glyph(p, lb_rect, lb_glyph, family, flank_style, s);

    let mut x = lb_rect.right() + flank_gap;

    for (idx, (tab, m)) in tabs.iter().zip(measured.iter()).enumerate() {
        let pill_w = (m.pill_w * shrink).max(1.0);
        let hit_w = pill_w.max(paint::MIN_HIT_TARGET_PX);
        let pill_rect = Rect::from_min_size(pos2(x, cy - visual_h * 0.5), vec2(pill_w, visual_h));
        let hit_rect = Rect::from_center_size(pill_rect.center(), vec2(hit_w, hit_h));

        let TabState { focused, glow } = state(idx, hit_rect, p.clip_rect());

        let selected = idx == active_idx;
        if focused {
            let drop = Shadow {
                offset: [0, (2.0 * s).clamp(0.0, 127.0) as i8],
                blur: (10.0 * s).clamp(1.0, 255.0) as u8,
                spread: 0,
                color: SpPalette::SHADOW_SUBTLE,
            };
            p.add(drop.as_shape(pill_rect, cr));
            p.rect_filled(pill_rect, cr, SpPalette::FOCUS_BG);
            if high_contrast {
                p.rect_stroke(
                    pill_rect.expand(1.0 * s),
                    cr,
                    Stroke::new((2.0 * s).max(1.5), SpPalette::BLUE_8),
                    StrokeKind::Outside,
                );
            }
        } else if selected {
            p.rect_filled(pill_rect, cr, SpPalette::SURFACE_TRANSLUCENT_15);
        } else if glow.is_finite() && glow > 0.01 {
            p.rect_filled(
                pill_rect,
                cr,
                SpPalette::SURFACE_TRANSLUCENT_15.gamma_multiply(glow.clamp(0.0, 1.0) * 0.5),
            );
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

        let tab_p = p.with_clip_rect(pill_rect.intersect(p.clip_rect()));
        let mut cx = (pill_rect.center().x - m.content_w * 0.5).max(pill_rect.left() + 4.0 * s);
        if let Some(galley) = layout_tab_label(p, tab.label, s, label_color) {
            let g_pos = Align2::LEFT_CENTER
                .anchor_size(pos2(cx, cy), galley.size())
                .min;
            tab_p.galley(g_pos, galley, label_color);
            cx += m.label_w;
        }
        if let Some(count_str) = &m.count_text {
            if m.label_w > 0.0 {
                cx += item_inner_gap;
            }
            let galley = p.layout_no_wrap(count_str.clone(), count_font.clone(), count_color);
            let g_pos = Align2::LEFT_CENTER
                .anchor_size(pos2(cx, cy), galley.size())
                .min;
            tab_p.galley(g_pos, galley, count_color);
            cx += m.count_w;
        }
        if tab.unread_dot {
            if m.label_w > 0.0 || m.count_w > 0.0 {
                cx += item_inner_gap;
            }
            tab_p.circle_filled(pos2(cx + dot_d * 0.5, cy), dot_d * 0.5, SpPalette::BLUE_8);
            cx += dot_d;
        }
        if let Some(addon) = addon.as_ref().filter(|a| a.index == idx) {
            // Keep the icon inside the pill, even at a narrow viewport.
            let icon_left = (cx + item_inner_gap).min(pill_rect.right() - addon_w - 4.0 * s);
            tab_p.text(
                pos2(icon_left + addon_w * 0.5, cy),
                Align2::CENTER_CENTER,
                addon.icon,
                w::font(addon_w),
                if focused {
                    SpPalette::FOCUS_INK
                } else {
                    addon.color
                },
            );
        }

        x = pill_rect.right()
            + if idx + 1 < tabs.len() {
                tab_gap
            } else {
                flank_gap
            };
    }

    let rb_rect = Rect::from_min_size(pos2(x, cy - glyph_h * 0.5), vec2(rb_w, glyph_h));
    glyphs::paint_glyph(p, rb_rect, rb_glyph, family, flank_style, s);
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
) {
    let DetailTabStyle { scale: s, high_contrast, .. } = style;
    if !primitives::rect_is_finite(strip) {
        return;
    }
    let clipped = clip.intersect(strip).intersect(p.clip_rect());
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

    for (i, (tab, width)) in tabs.iter().zip(widths).enumerate() {
        let hit_rect = Rect::from_min_size(pos2(x, strip.top()), vec2(width, strip.height()));
        x += width + gap;
        let hit = state(i, hit_rect, clipped);
        let h = (face_units * s).min(hit_rect.height());
        let face = Rect::from_center_size(hit_rect.center(), vec2(width, h));
        let radius = primitives::corner_radius(h * 0.5);
        let ink = if hit.focused { SpPalette::FOCUS_INK }
            else if active_idx == i { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
        if hit.focused {
            p.rect_filled(face, radius, SpPalette::FOCUS_BG);
            if high_contrast {
                p.rect_stroke(face, radius, Stroke::new((2.0 * s).max(1.0), SpPalette::BLUE_8), StrokeKind::Inside);
            }
        } else if active_idx == i {
            p.rect_filled(face, radius, SpPalette::SURFACE_TRANSLUCENT_15);
        } else if hit.glow > 0.01 {
            p.rect_filled(face, radius, SpPalette::SURFACE_TRANSLUCENT_15.gamma_multiply(hit.glow.clamp(0.0, 1.0)));
        }

        let pp = p.with_clip_rect(clipped.intersect(hit_rect));
        let side = pad.min(0.16 * width);
        let full = (width - 2.0 * side).max(1.0);
        let badge = addon.as_ref().filter(|a| {
            a.index == i && full >= (detail_status_badge_width(a, style) + 14.0 * s).min(wanted[i])
        });
        let badge_w = badge.map_or(0.0, |a| detail_status_badge_width(a, style));
        let dot = tab.unread_dot && full - badge_w >= 40.0 * s;
        let dot_w = if dot { 11.0 * s } else { 0.0 };
        let count = count[i].as_ref().filter(|(_, w)| full - badge_w - dot_w - w - inset >= 28.0 * s);
        let count_w = count.map_or(0.0, |(_, w)| w + inset);
        let limit = (full - badge_w - dot_w - count_w).max(1.0);
        let label = &labels[i];
        let stock_label = stock_tabs.then(|| detail_stock_tab_label(&pp, label, font.clone(), ink, limit, s));
        let measured = if let Some(galley) = &stock_label {
            galley.size().x
        } else {
            pp.layout_no_wrap(label.clone(), font.clone(), ink).size().x
        }.min(limit);
        let mut tx = face.center().x - 0.5 * (measured + count_w + dot_w + badge_w);
        if let Some(galley) = stock_label {
            paint::line_galley(&pp, pos2(tx, y), Align2::LEFT_CENTER, label, galley, ink);
        } else {
            paint::line(&pp, pos2(tx, y), Align2::LEFT_CENTER, label, font.clone(), ink, limit);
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

