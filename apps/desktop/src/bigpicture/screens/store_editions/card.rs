//! Edition comparison card geometry. This is display-only and knows no
//! Store action, package ownership or commerce capability.
use std::sync::Arc;

use egui::{Color32, FontId, Galley, Painter, Pos2, Rect, Stroke, pos2, vec2};
use ui::widgets as w;

use crate::bigpicture::{paint as bp_paint, steam_skin_store_extra::STEAM_STORE_PALETTE};

pub(super) struct MembershipContent {
    pub(super) title: String,
    pub(super) lines: Vec<String>,
}

struct MembershipSection {
    title: Arc<Galley>,
    rows: Vec<Arc<Galley>>,
    title_pos: Pos2,
    row_positions: Vec<Pos2>,
    divider_y: f32,
}

pub(super) struct Layout {
    pub(super) rect: Rect,
    name: Arc<Galley>,
    amount: Arc<Galley>,
    full_name: Option<Arc<Galley>>,
    membership: Option<MembershipSection>,
    pad: f32,
    name_pos: Pos2,
    amount_pos: Pos2,
    full_pos: Pos2,
}

pub(super) struct MemberAperture {
    pub(super) readable: bool,
    pub(super) reveal: Option<Rect>,
}

impl Layout {
    // Use exactly the member galleys/positions passed to paint(), and the
    // same painter/card intersection. Neither the title nor a clipped
    // sliver is a readable member preview.
    pub(super) fn member_aperture(&self, aperture: Rect) -> Option<MemberAperture> {
        let section = self.membership.as_ref()?;
        let clip = aperture.intersect(self.rect);
        let member_rects = || section.rows.iter().zip(&section.row_positions)
            .map(|(galley, pos)| galley.rect.translate(*pos - galley.rect.min));
        let body = member_rects().fold(Rect::NOTHING, Rect::union);
        let fits = |r: Rect| r.is_positive() && r.height() <= aperture.height()
            && r.left() >= aperture.left() && r.right() <= aperture.right();
        if fits(body) {
            return Some(MemberAperture { readable: clip.contains_rect(body), reveal: Some(body) });
        }
        // In a short aperture, the page (or even one wrapped member name)
        // can be taller than the viewport. Keep the content scrollable and
        // accept a complete member, or a full text line if none can fit.
        let complete = member_rects().filter(|r| fits(*r));
        let (first, visible) = first_and_visible(complete, clip);
        if first.is_some() {
            return Some(MemberAperture { readable: visible, reveal: first });
        }
        let visual_lines = section.rows.iter().zip(&section.row_positions)
            .flat_map(|(galley, pos)| galley.rows.iter().filter(|line| !line.glyphs.is_empty())
                .map(move |line| line.rect().translate(*pos - galley.rect.min)))
            .filter(|r| fits(*r));
        let (reveal, readable) = first_and_visible(visual_lines, clip);
        Some(MemberAperture { readable, reveal })
    }

    pub(super) fn name_elided(&self) -> bool {
        self.name.elided
    }

    pub(super) fn is_disclosed(&self) -> bool {
        self.full_name.is_some()
    }

    #[cfg(test)]
    pub(super) fn has_membership(&self) -> bool {
        self.membership.is_some()
    }
}

fn first_and_visible(rects: impl Iterator<Item = Rect>, clip: Rect) -> (Option<Rect>, bool) {
    let mut first = None;
    for r in rects {
        first.get_or_insert(r);
        if clip.contains_rect(r) {
            return (first, true);
        }
    }
    (first, false)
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
// provider caption and active membership page inside the same card and sole
// focus target so scrolling into view never clips or unfocuses them.
pub(super) fn layout(
    p: &Painter,
    at: Pos2,
    width: f32,
    view: f32,
    text_factor: f32,
    name: &str,
    amount: &str,
    disclose: bool,
    membership: Option<&MembershipContent>,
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
    let member_gap = 4.0 * s;
    let member_galleys = membership.map(|section| {
        let title = text(p, &section.title, w::font_semibold(16.0 * t), inner, usize::MAX);
        let rows: Vec<_> = section
            .lines
            .iter()
            .map(|line| text(p, line, w::font(15.0 * t), inner, usize::MAX))
            .collect();
        let height = title.size().y
            + rows
                .iter()
                .map(|row| member_gap + row.size().y)
                .sum::<f32>();
        (title, rows, height)
    });
    let full_extent = full_name.as_ref().map_or(0.0, |full| gap + full.size().y);
    let member_extent = member_galleys.as_ref().map_or(0.0, |(_, _, h)| gap + *h);
    let body = header + full_extent + member_extent;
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
    let membership = member_galleys.map(|(title, rows, _)| {
        let divider_y = top + header + full_extent + gap * 0.5;
        let mut y = top + header + full_extent + gap;
        let title_pos = pos2(at.x + pad, y);
        y += title.size().y;
        let mut row_positions = Vec::with_capacity(rows.len());
        for row in &rows {
            y += member_gap;
            row_positions.push(pos2(at.x + pad, y));
            y += row.size().y;
        }
        MembershipSection {
            title,
            rows,
            title_pos,
            row_positions,
            divider_y,
        }
    });
    Some(Layout {
        rect,
        name: compact,
        amount,
        full_name,
        membership,
        pad,
        name_pos,
        amount_pos,
        full_pos,
    })
}

pub(super) fn paint(p: &Painter, row: &Layout, focused: bool, known: bool, scale: f32) {
    let pal = STEAM_STORE_PALETTE;
    let s = view_scale(scale);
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
    p.rect_filled(row.rect, bp_paint::radius(4.0 * s), fill);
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
    if let Some(section) = row.membership.as_ref() {
        p.line_segment(
            [
                pos2(row.rect.left() + row.pad, section.divider_y),
                pos2(row.rect.right() - row.pad, section.divider_y),
            ],
            Stroke::new((1.0 * s).max(1.0), pal.border),
        );
        p.galley(
            section.title_pos - section.title.rect.min.to_vec2(),
            section.title.clone(),
            primary,
        );
        for (galley, pos) in section.rows.iter().zip(&section.row_positions) {
            p.galley(*pos - galley.rect.min.to_vec2(), galley.clone(), secondary);
        }
    }
}

#[cfg(test)]
mod m56d_card_tests {
    use super::*;

    #[test]
    fn short_scrolled_aperture_reads_full_member_line_not_header_or_sliver() {
        for (view, factor) in [(1.0, 1.5), (1.5, 1.25)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 2400.0));
            let clip = Rect::from_min_size(pos2(18.0, 20.0), vec2(290.0, 900.0));
            let edition_name = "Complete edition with a long language pack collection and additional localized content";
            let members = MembershipContent {
                title: "Included apps · 1/1".into(),
                lines: vec![
                    "Base game edition · In current library".to_owned(),
                    "Extra language pack: international localized text and expanded dialogue for all additional chapters · Not in current library".to_owned(),
                    "Bonus content language pack and extra localized accessibility resources for later chapters · Library status unknown".to_owned(),
                ],
            };
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                let quote = "Price: 14.99 USD\nOriginal price: 29.99 USD (-50%)";
                let first = layout(&p, pos2(18.0, 28.0), 290.0, view, factor,
                    edition_name, quote, true, Some(&members)).unwrap();
                assert!(first.name_elided() && first.is_disclosed());
                let section = first.membership.as_ref().unwrap();
                let row = &section.rows[1];
                assert!(row.rows.len() > 2 && !row.elided);
                let line = row.rows.iter().filter(|r| !r.glyphs.is_empty()).nth(1).unwrap()
                    .rect().translate(section.row_positions[1] - row.rect.min);
                assert!(line.height() > 0.0 && row.rect.height() > line.height() * 2.0);
                // A viewport shorter than one wrapped member can reveal exactly a whole
                // visual line. A partial line, or a header-only frame, is not a read.
                let thin = Rect::from_min_max(pos2(first.rect.left(), line.top() - 0.25),
                    pos2(first.rect.right(), line.bottom() + 0.25));
                assert!(thin.height() < row.rect.height());
                assert!(first.member_aperture(thin).unwrap().readable);
                let half = Rect::from_min_max(pos2(first.rect.left(), line.top() + line.height() * 0.2),
                    pos2(first.rect.right(), line.bottom() - line.height() * 0.2));
                assert!(!first.member_aperture(half).unwrap().readable);
                let header = Rect::from_min_max(pos2(first.rect.left(), first.rect.top()),
                    pos2(first.rect.right(), section.title_pos.y));
                let header_result = first.member_aperture(header).unwrap();
                assert!(!header_result.readable && header_result.reveal.is_some());
                // Moving the clip to the neighboring card cannot read this edition.
                let second = layout(&p, pos2(first.rect.left(), first.rect.bottom()+5.0),
                    290.0, view, factor, edition_name, "Price: Unknown", false, None).unwrap();
                assert!(!first.member_aperture(second.rect).unwrap().readable);
                assert!(second.member_aperture(first.rect).is_none());
                assert!(!first.rect.intersects(second.rect));
                paint(&p, &first, true, true, view);
                paint(&p, &second, false, false, view);
                // Keep the original quotation distinct from the full name and member area.
                assert!(first.amount_pos.y < section.title_pos.y);
                assert!(!first.amount.elided && !second.amount.elided);
                assert_eq!(first.amount.job.text, quote);
                assert_eq!(second.amount.job.text, "Price: Unknown");
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }
}
