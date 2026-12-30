//! Edition comparison card geometry. This is display-only and knows no
//! Store action, package ownership or commerce capability.
use std::sync::Arc;

use egui::{Color32, FontId, Galley, Painter, Pos2, Rect, pos2, vec2};
use ui::widgets as w;

use crate::bigpicture::{paint as bp_paint, steam_skin_store_extra::STEAM_STORE_PALETTE};

pub(super) struct Layout {
    pub(super) rect: Rect,
    name: Arc<Galley>,
    amount: Arc<Galley>,
    full_name: Option<Arc<Galley>>,
    name_pos: Pos2,
    amount_pos: Pos2,
    full_pos: Pos2,
}

impl Layout {
    pub(super) fn name_elided(&self) -> bool {
        self.name.elided
    }

    pub(super) fn is_disclosed(&self) -> bool {
        self.full_name.is_some()
    }
}

fn text(p: &Painter, value: &str, font: FontId, width: f32, max_rows: usize) -> Arc<Galley> {
    let mut job =
        egui::text::LayoutJob::simple(value.to_owned(), font, Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.max_rows = max_rows;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    p.layout_job(job)
}

pub(super) fn view_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

// Measure using the same fonts and clips that are painted. View scale sizes
// chrome and the minimum hit area; text scale independently sizes all copy.
// When expanded, keep the original name/quote header and show the whole
// provider caption below it inside the same card and focus target.
pub(super) fn layout(
    p: &Painter,
    at: Pos2,
    width: f32,
    view: f32,
    text_factor: f32,
    name: &str,
    amount: &str,
    disclose: bool,
) -> Option<Layout> {
    if !at.x.is_finite() || !at.y.is_finite() || !width.is_finite() || width <= 1.0 {
        return None;
    }
    let s = view_scale(view);
    let t = s * text_factor;
    let pad = (14.0 * s).min(width * 0.08);
    let inner = (width - 2.0 * pad).max(1.0);
    let gap = (12.0 * s).min(inner * 0.1);
    let name_font = w::font_semibold(20.0 * t);
    let amount_font = w::font_semibold(19.0 * t);
    let amount_natural = p
        .layout_no_wrap(amount.to_owned(), amount_font.clone(), Color32::PLACEHOLDER)
        .size()
        .x;
    let stack = inner < 380.0 * t || amount_natural > inner * 0.40;
    let amount_w = if stack {
        inner
    } else {
        amount_natural.max(120.0 * t).min(inner * 0.40)
    };
    let name_w = if stack {
        inner
    } else {
        (inner - amount_w - gap).max(1.0)
    };
    let compact = text(p, name, name_font, name_w, 2);
    let amount = text(p, amount, amount_font, amount_w, usize::MAX);
    let full_name =
        (disclose && compact.elided).then(|| text(p, name, w::font(16.0 * t), inner, usize::MAX));
    let header = if stack {
        compact.size().y + gap + amount.size().y
    } else {
        compact.size().y.max(amount.size().y)
    };
    let body = header + full_name.as_ref().map_or(0.0, |full| gap + full.size().y);
    let height = (body + 2.0 * pad).max((52.0 * s).max(bp_paint::MIN_HIT_TARGET_PX));
    let rect = Rect::from_min_size(at, vec2(width, height));
    let top = rect.center().y - body * 0.5;
    let name_pos = pos2(
        at.x + pad,
        if stack {
            top
        } else {
            top + (header - compact.size().y) * 0.5
        },
    );
    let amount_pos = if stack {
        pos2(at.x + pad, top + compact.size().y + gap)
    } else {
        pos2(
            rect.right() - pad - amount.size().x,
            top + (header - amount.size().y) * 0.5,
        )
    };
    let full_pos = pos2(at.x + pad, top + header + gap);
    Some(Layout {
        rect,
        name: compact,
        amount,
        full_name,
        name_pos,
        amount_pos,
        full_pos,
    })
}

/// Draw a bounded page attached to the edition card. The existing edition
/// header is the only activation target; the content is not a commerce UI.
pub(super) fn paint_membership(
    p: &Painter, at: Pos2, width: f32, s: f32, text_factor: f32, title: String,
    lines: impl Iterator<Item = String>,
) -> f32 {
    let pad = (14.0 * s).min(width * 0.08);
    let inner = (width - 2.0 * pad).max(1.0);
    let title = text(p, &title, w::font_semibold(16.0 * s * text_factor), inner, usize::MAX);
    let rows: Vec<_> = lines
        .map(|line| text(p, &line, w::font(15.0 * s * text_factor), inner, usize::MAX))
        .collect();
    let gap = 4.0 * s;
    let height = pad * 2.0 + title.size().y + rows.iter().map(|row| gap + row.size().y).sum::<f32>();
    let rect = Rect::from_min_size(at, vec2(width, height));
    let p = p.with_clip_rect(p.clip_rect().intersect(rect));
    let pal = STEAM_STORE_PALETTE;
    p.rect_filled(rect, bp_paint::radius(4.0 * s), pal.surface_raised);
    let mut y = at.y + pad;
    let h = title.size().y;
    p.galley(pos2(at.x + pad, y) - title.rect.min.to_vec2(), title, pal.text_primary);
    y += h;
    for row in rows {
        y += gap;
        let h = row.size().y;
        p.galley(pos2(at.x + pad, y) - row.rect.min.to_vec2(), row, pal.text_secondary);
        y += h;
    }
    height
}

pub(super) fn paint(p: &Painter, row: &Layout, focused: bool, known: bool, scale: f32) {
    let pal = STEAM_STORE_PALETTE;
    let p = p.with_clip_rect(p.clip_rect().intersect(row.rect));
    let fill = if focused {
        pal.focus_fill
    } else {
        pal.surface_raised
    };
    let primary = if focused {
        pal.focus_ink
    } else {
        pal.text_primary
    };
    let secondary = if focused {
        pal.focus_ink
    } else {
        pal.text_secondary
    };
    let quote = if focused {
        pal.focus_ink
    } else if known {
        pal.price_green
    } else {
        pal.text_secondary
    };
    p.rect_filled(row.rect, bp_paint::radius(4.0 * view_scale(scale)), fill);
    p.galley(
        row.name_pos - row.name.rect.min.to_vec2(),
        row.name.clone(),
        primary,
    );
    p.galley(
        row.amount_pos - row.amount.rect.min.to_vec2(),
        row.amount.clone(),
        quote,
    );
    if let Some(full) = row.full_name.as_ref() {
        p.galley(
            row.full_pos - full.rect.min.to_vec2(),
            full.clone(),
            secondary,
        );
    }
}
