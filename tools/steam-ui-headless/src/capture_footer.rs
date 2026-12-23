//! Measured keyboard legend for the Odin reference captures only.

use egui::{
    Color32, FontFamily, FontId, Painter, Rect, pos2,
    text::{LayoutJob, TextFormat},
    vec2,
};
use i18n::{Lang, tr_for_language};

pub(crate) const BACK_KEY: &str = "Back|steam_capture_footer";
pub(crate) const FILTER_KEY: &str = "Filters|steam_capture_footer";
pub(crate) const SORT_KEY: &str = "Sort by:|steam_capture_footer";

#[derive(Clone, Copy)]
pub(crate) enum KeyboardPage {
    Library,
    DetailOrSettings,
}

impl KeyboardPage {
    fn trailing(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Library => &[
                ("F3", FILTER_KEY),
                ("F4", SORT_KEY),
                ("F9", "Options"),
                ("Enter", "Select"),
                ("Esc", BACK_KEY),
            ],
            Self::DetailOrSettings => &[("Enter", "Select"), ("Esc", BACK_KEY)],
        }
    }
}

const KEY_HEIGHT_CSS: f32 = 24.0;
const KEY_PAD_CSS: f32 = 8.0;
const LABEL_GAP_CSS: f32 = 8.0;
const GROUP_GAP_CSS: f32 = 16.0;
const CHORD_GAP_CSS: f32 = 3.5;
const KEY_INK: Color32 = Color32::from_rgb(35, 38, 46);

pub(crate) fn paint(p: &Painter, bar: Rect, page: KeyboardPage, language: Lang) {
    // All layout values are logical CSS units; the capture canvas applies DPR.
    let font = || FontId::new(12.0, FontFamily::Name("bold".into()));
    let label = |key| {
        let mut job = LayoutJob::default();
        job.append(
            tr_for_language(language, key),
            0.0,
            TextFormat {
                font_id: font(),
                color: Color32::WHITE,
                extra_letter_spacing: 0.5,
                line_height: Some(22.0),
                ..Default::default()
            },
        );
        p.layout_job(job)
    };
    let keycap = |cap: &str| p.layout_no_wrap(cap.to_owned(), font(), KEY_INK);
    let width = |cap: &egui::Galley| cap.size().x + 2.0 * KEY_PAD_CSS;
    // Captured BasicFooter left/right padding is calc(1.4vw + 4px)
    // followed by an 8px action inset. The legend centers on its line box.
    let inset = 12.0 + 0.014 * bar.width();
    let cy = bar.center().y + 0.75;
    let draw_cap = |cap: std::sync::Arc<egui::Galley>, x| {
        let width = width(&cap);
        let rect = Rect::from_min_size(
            pos2(x, cy - KEY_HEIGHT_CSS * 0.5),
            vec2(width, KEY_HEIGHT_CSS),
        );
        p.rect_filled(rect, 2, Color32::WHITE);
        p.galley(
            rect.center() - cap.size() * 0.5 - vec2(0.0, 0.75),
            cap,
            KEY_INK,
        );
        x + width
    };
    let draw_label = |text: std::sync::Arc<egui::Galley>, x| {
        p.galley(pos2(x, cy - text.size().y * 0.5), text, Color32::WHITE);
    };
    let shift = keycap("Shift");
    let tab = keycap("Tab");
    let plus = p.layout_no_wrap("+".to_owned(), font(), Color32::WHITE);
    let menu = label("Menu");
    let menu_left = bar.left() + inset;
    let menu_end = menu_left
        + width(&shift)
        + width(&tab)
        + plus.size().x
        + 2.0 * CHORD_GAP_CSS
        + LABEL_GAP_CSS
        + menu.size().x;
    let mut right = bar.right() - inset;
    let mut trailing = Vec::new();
    for &(cap, key) in page.trailing().iter().rev() {
        let cap = keycap(cap);
        let text = label(key);
        let text_x = right - text.size().x;
        let cap_x = text_x - LABEL_GAP_CSS - width(&cap);
        trailing.push((cap_x, cap, text_x, text));
        right = cap_x - GROUP_GAP_CSS;
    }
    // Defensive for callers with unsupported or narrow capture geometry.
    if !bar.is_positive() || bar.height() < KEY_HEIGHT_CSS + 2.0 || right < menu_end {
        return;
    }
    let plus_x = draw_cap(shift, menu_left) + CHORD_GAP_CSS;
    p.galley(
        pos2(plus_x, cy - plus.size().y * 0.5),
        plus.clone(),
        Color32::WHITE,
    );
    let menu_x = draw_cap(tab, plus_x + plus.size().x + CHORD_GAP_CSS) + LABEL_GAP_CSS;
    draw_label(menu, menu_x);
    for (cap_x, cap, text_x, text) in trailing.into_iter().rev() {
        draw_cap(cap, cap_x);
        draw_label(text, text_x);
    }
}
