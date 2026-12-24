//! Measured input legends for the Odin reference captures only.

use crate::scene::{GlyphFamily, GlyphStyle, SteamGlyph, paint_glyph};
use egui::{
    Color32, FontFamily, FontId, Galley, Painter, Rect, pos2,
    text::{LayoutJob, TextFormat},
    vec2,
};
use i18n::{Lang, tr_for_language};
use std::sync::Arc;

pub(crate) const BACK_KEY: &str = "Back|steam_capture_footer";
pub(crate) const FILTER_KEY: &str = "Filters|steam_capture_footer";
pub(crate) const SORT_KEY: &str = "Sort by:|steam_capture_footer";

#[derive(Clone, Copy)]
pub(crate) enum Legend {
    Controller,
    DeckHome,
    KeyboardLibrary,
    KeyboardNavigation,
}

impl Legend {
    pub(crate) fn family(self) -> GlyphFamily {
        match self {
            Self::Controller => GlyphFamily::Xbox,
            Self::DeckHome => GlyphFamily::SteamDeck,
            Self::KeyboardLibrary | Self::KeyboardNavigation => GlyphFamily::Keyboard,
        }
    }
}

const KEY_HEIGHT_CSS: f32 = 24.0;
// CSS widths observed on all three keyboard samples. Reserve these widths
// independently of fallback Latin font advance; do not stretch the text.
fn cap_width(code: &str) -> f32 {
    match code {
        "Shift" => 44.0,
        "Tab" => 37.0,
        "F3" => 30.0,
        "F4" | "F9" => 31.0,
        "Enter" => 47.0,
        "Esc" => 35.0,
        _ => unreachable!("capture legend uses only the declared key caps"),
    }
}

const LABEL_GAP_CSS: f32 = 8.0;
const GROUP_GAP_CSS: f32 = 16.0;
const CHORD_GAP_CSS: f32 = 3.5;
const KEY_INK: Color32 = Color32::from_rgb(35, 38, 46);

fn layout(
    p: &Painter,
    text: &str,
    color: Color32,
    tracking: f32,
    line_height: Option<f32>,
) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: FontId::new(12.0, FontFamily::Name("bold".into())),
            color,
            extra_letter_spacing: tracking,
            line_height,
            ..Default::default()
        },
    );
    p.layout_job(job)
}

fn label(p: &Painter, language: Lang, key: &'static str) -> Arc<Galley> {
    layout(
        p,
        tr_for_language(language, key),
        Color32::WHITE,
        0.5,
        Some(22.0),
    )
}

fn draw_label(p: &Painter, text: Arc<Galley>, x: f32, cy: f32) {
    p.galley(pos2(x, cy - text.size().y * 0.5), text, Color32::WHITE);
}

pub(crate) fn paint(p: &Painter, bar: Rect, legend: Legend, language: Lang, dpr: f32) {
    if !bar.is_positive() || bar.height() < 30.0 {
        return;
    }
    // BasicFooter padding is calc(1.4vw + 4px), plus an 8px action inset.
    // Every coordinate remains in CSS units until the single raster transform.
    let inset = 12.0 + 0.014 * bar.width();
    match legend {
        Legend::Controller | Legend::DeckHome => controller(p, bar, inset, language, legend),
        Legend::KeyboardLibrary | Legend::KeyboardNavigation => {
            keyboard(p, bar, inset, legend, language, dpr)
        }
    }
}

fn controller(p: &Painter, bar: Rect, inset: f32, language: Lang, legend: Legend) {
    let deck = matches!(legend, Legend::DeckHome);
    let menu = label(p, language, "Menu");
    let cy = bar.center().y + 0.75;
    let draw_badge = |glyph, x, size| {
        let rect = Rect::from_min_size(pos2(x, cy - size * 0.5), vec2(size, size));
        // The captured controller uses neutral white badges. Do not change
        // live palette choices or substitute text for the actual glyphs.
        if deck {
            match glyph {
                SteamGlyph::FaceConfirm | SteamGlyph::FaceBack => {
                    p.circle_filled(rect.center(), size * 0.44, Color32::WHITE);
                    p.text(rect.center(), egui::Align2::CENTER_CENTER,
                        if glyph == SteamGlyph::FaceConfirm { "A" } else { "B" },
                        FontId::new(13.0, FontFamily::Name("bold".into())), KEY_INK);
                }
                SteamGlyph::XboxStart => {
                    let pill = Rect::from_center_size(rect.center(), vec2(size, 13.0));
                    p.rect_filled(pill, 7, Color32::WHITE);
                    for y in [-2.7, 0.0, 2.7] {
                        let c = rect.center() + vec2(0.0, y);
                        p.line_segment([c - vec2(4.3, 0.0), c + vec2(4.3, 0.0)],
                            egui::Stroke::new(1.3, KEY_INK));
                    }
                }
                SteamGlyph::XboxGuide => {
                    // Steam's crank silhouette, kept entirely in the Deck
                    // circle; the generic text pill overflows this 25pt cell.
                    let c = rect.center();
                    let r = size * 0.44;
                    let joint = c + r * vec2(-0.24, 0.25);
                    let wheel = c + r * vec2(0.32, -0.30);
                    p.circle_filled(c, r, Color32::WHITE);
                    p.line_segment([c + r * vec2(-0.88, -0.09), joint],
                        egui::Stroke::new(0.20*r, KEY_INK));
                    p.line_segment([joint, wheel], egui::Stroke::new(0.25*r, KEY_INK));
                    p.circle_filled(joint, 0.20*r, KEY_INK);
                    p.circle_filled(wheel, 0.31*r, KEY_INK);
                    p.circle_filled(wheel, 0.18*r, Color32::WHITE);
                    p.circle_filled(wheel, 0.11*r, KEY_INK);
                }
                _ => unreachable!("Home Deck capture has four known controls"),
            }
        } else {
            paint_glyph(p, rect, glyph, GlyphFamily::Xbox, GlyphStyle::OdinFooterLight, 1.0);
        }
    };
    let mut right = bar.right() - inset;
    let mut trailing = Vec::new();
    for (glyph, key, size, gap) in [
        (SteamGlyph::FaceBack, BACK_KEY, 25.0, LABEL_GAP_CSS),
        (SteamGlyph::FaceConfirm, "Select", 25.0, LABEL_GAP_CSS),
        (SteamGlyph::XboxStart, "Options", 28.0, 6.5),
    ] {
        let text = label(p, language, key);
        let text_x = right - text.size().x;
        let x = text_x - gap - size;
        trailing.push((glyph, x, size, text, text_x));
        right = x - GROUP_GAP_CSS;
    }
    let x = bar.left() + inset;
    let menu_x = x + 25.0 + LABEL_GAP_CSS;
    if right < menu_x + menu.size().x {
        return;
    }
    draw_badge(SteamGlyph::XboxGuide, x, 25.0);
    draw_label(p, menu, menu_x, bar.center().y);
    for (glyph, x, size, text, text_x) in trailing.into_iter().rev() {
        draw_badge(glyph, x, size);
        draw_label(p, text, text_x, bar.center().y);
    }
}

fn keyboard(p: &Painter, bar: Rect, inset: f32, legend: Legend, language: Lang, dpr: f32) {
    let trailing_keys: &[(&str, &str)] = match legend {
        Legend::KeyboardLibrary => &[
            ("F3", FILTER_KEY),
            ("F4", SORT_KEY),
            ("F9", "Options"),
            ("Enter", "Select"),
            ("Esc", BACK_KEY),
        ],
        Legend::KeyboardNavigation => &[("Enter", "Select"), ("Esc", BACK_KEY)],
        Legend::Controller | Legend::DeckHome => unreachable!("controller legend uses its own layout"),
    };

    let keycap = |cap| layout(p, cap, KEY_INK, 0.0, Some(20.4));
    let label_cy = bar.center().y;
    let cy = label_cy + 0.75;
    let draw_cap = |cap: Arc<Galley>, x, width| {
        let rect = Rect::from_min_size(
            pos2(x, cy - KEY_HEIGHT_CSS * 0.5),
            vec2(width, KEY_HEIGHT_CSS),
        );
        p.rect_filled(rect, 2, Color32::WHITE);
        // The measured translucent lower border overlays the white fill.
        // Snap the ~2 CSS px stroke to the current raster, not the reference DPR.
        let bevel = (2.0 * dpr).round().max(1.0) / dpr;
        let lower = Rect::from_min_max(pos2(rect.left(), rect.bottom() - bevel), rect.max);
        p.with_clip_rect(lower)
            .rect_filled(rect, 2, Color32::from_black_alpha(128));
        p.galley(
            pos2(rect.center().x - cap.size().x * 0.5, rect.top() + 1.0),
            cap,
            KEY_INK,
        );
        x + width
    };
    let shift = keycap("Shift");
    let tab = keycap("Tab");
    let plus = layout(p, "+", Color32::WHITE, 0.0, None);
    let menu = label(p, language, "Menu");
    let menu_left = bar.left() + inset;
    let menu_end = menu_left
        + cap_width("Shift")
        + cap_width("Tab")
        + plus.size().x
        + 2.0 * CHORD_GAP_CSS
        + LABEL_GAP_CSS
        + menu.size().x;
    let mut right = bar.right() - inset;
    let mut trailing = Vec::new();
    for &(code, key) in trailing_keys.iter().rev() {
        let cap = keycap(code);
        let width = cap_width(code);
        let text = label(p, language, key);
        let text_x = right - text.size().x;
        let cap_x = text_x - LABEL_GAP_CSS - width;
        trailing.push((cap_x, cap, width, text_x, text));
        right = cap_x - GROUP_GAP_CSS;
    }
    if right < menu_end {
        return;
    }
    let plus_x = draw_cap(shift, menu_left, cap_width("Shift")) + CHORD_GAP_CSS;
    let plus_w = plus.size().x;
    draw_label(p, plus, plus_x, cy);
    let menu_x = draw_cap(tab, plus_x + plus_w + CHORD_GAP_CSS, cap_width("Tab")) + LABEL_GAP_CSS;
    draw_label(p, menu, menu_x, label_cy);
    for (cap_x, cap, width, text_x, text) in trailing.into_iter().rev() {
        draw_cap(cap, cap_x, width);
        draw_label(p, text, text_x, label_cy);
    }
}
