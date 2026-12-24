//! Shared ink-only painter for Steam's real Symbols, Emoji, Shift states & 24 CSS IME bar.
//! App-owned hit targets, input/IME guards and actions never enter this module.

use egui::{Align2, Color32, CornerRadius, FontFamily, FontId, Galley, Painter, Pos2, Rect, pos2, vec2};
use std::sync::Arc;

/// Upper shifted sublabel opacity on idle `SteamDeckDefault` caps (`#FFFFFF @ 0.45`).
#[allow(dead_code)]
pub(crate) const STEAM_OSK_SHIFT_LABEL_ALPHA: u8 = 115;
/// Exact `TB-1d-3` OSK shell / seam / one-shot Shift background (`#23262E`).
#[allow(dead_code)]
pub(crate) const STEAM_OSK_SHELL_BG: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
/// Exact `TB-1d-3` OSK accent blue (`#1A9FFF`).
#[allow(dead_code)]
pub(crate) const STEAM_OSK_ACCENT_BLUE: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);
/// Exact `TB-1d-3` OSK focused keycap dark ink (`#0E141B`).
#[allow(dead_code)]
pub(crate) const STEAM_OSK_DARK_INK: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
/// Exact `TB-1d-3` Chinese candidate / preview bar height (`24 CSS` = `34.1 px` @ `1.42×`).
#[allow(dead_code)]
pub(crate) const CANDIDATE_BAR_HEIGHT_CSS: f32 = 24.0;
/// Exact `TB-1d-3` OSK preview / status warning ink (`#FFC82C`).
#[allow(dead_code)]
pub(crate) const CANDIDATE_BANNER_YELLOW: Color32 = Color32::from_rgb(0xff, 0xc8, 0x2c);

/// Exact `TB-1d-3` Emoji panel metrics (`tb1d3.osk.emoji.layout.json`: `1353.5×761.5 @ 1.42×`).
#[allow(dead_code)]
pub(crate) const EMOJI_PANEL_HEIGHT_CSS: f32 = 230.0;
#[allow(dead_code)]
pub(crate) const EMOJI_CATEGORY_COUNT: usize = 12;
#[allow(dead_code)]
pub(crate) const EMOJI_CATEGORY_BAR_HEIGHT_CSS: f32 = 47.0;
#[allow(dead_code)]
pub(crate) const EMOJI_CATEGORY_TAB_W_CSS: f32 = 75.5;
#[allow(dead_code)]
pub(crate) const EMOJI_CATEGORY_TAB_H_CSS: f32 = 44.0;
#[allow(dead_code)]
pub(crate) const EMOJI_CATEGORY_TAB_GAP_CSS: f32 = 3.0;
#[allow(dead_code)]
pub(crate) const EMOJI_CATEGORY_BUMPER_W_CSS: f32 = 32.0;
#[allow(dead_code)]
pub(crate) const EMOJI_GRID_ROWS: usize = 3;
#[allow(dead_code)]
pub(crate) const EMOJI_CELL_PITCH_X_CSS: f32 = 58.0;
#[allow(dead_code)]
pub(crate) const EMOJI_CELL_PITCH_Y_CSS: f32 = 44.0;
#[allow(dead_code)]
pub(crate) const EMOJI_CELL_INK_W_CSS: f32 = 28.0;
#[allow(dead_code)]
pub(crate) const EMOJI_CELL_INK_H_CSS: f32 = 32.0;
#[allow(dead_code)]
pub(crate) const EMOJI_TAB_ACTIVE_BG: Color32 = Color32::from_rgb(0x3d, 0x44, 0x50);
#[allow(dead_code)]
pub(crate) const EMOJI_TAB_IDLE_BG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
#[allow(dead_code)]
pub(crate) const EMOJI_TAB_SEPARATOR_BG: Color32 = Color32::BLACK;

/// 12 local, account-free Emoji category tabs with ASCII fallbacks matching
/// the 12-tab top strip in `tb1d3.osk.emoji.png`.
#[allow(dead_code)]
pub(crate) const STEAM_EMOJI_CATEGORIES: [(&str, &str); EMOJI_CATEGORY_COUNT] = [
    ("🕒", "Rec"),
    ("😀", "Face"),
    ("👍", "Hand"),
    ("❤️", "Heart"),
    ("🧑", "Ppl"),
    ("🐱", "Anim"),
    ("🍎", "Food"),
    ("⚽", "Act"),
    ("🚀", "Trvl"),
    ("💡", "Obj"),
    ("★", "Sym"),
    ("🏳️", "Flag"),
];

/// Shift / Caps visual state for `TB-1d-3` OSK states 1 (One-Shot) and 2 (Lock).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamOskShiftVisual {
    Idle,
    OneShot,
    Locked,
}

/// Resolved cap fill, text ink, bold flag and radius (`r = 0`) for SteamOS Shift/Caps states.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SteamOskCapStyle {
    pub fill: Color32,
    pub ink: Color32,
    pub bold: bool,
    pub radius: f32,
}

/// Resolve exact `TB-1d-3` Shift/Caps cap colors:
/// - `Idle`: `#000000` fill, `#FFFFFF` ink (`12 CSS w400`)
/// - `OneShot` (`tb1d3.osk.shift`): `#23262E` fill, `#1A9FFF` ink (`12 CSS w700`)
/// - `Locked` (`tb1d3.osk.symbols`): `#1A9FFF` fill, `#FFFFFF` ink (`12 CSS w700`)
/// - `focused`: `#FFFFFF` fill, `#0E141B` ink, `r = 0`
/// - `touched`: `#FFFFFF` fill, `#000000` ink, `r = 0`
#[allow(dead_code)]
pub(crate) fn steam_osk_shift_style(
    state: SteamOskShiftVisual,
    focused: bool,
    touched: bool,
) -> SteamOskCapStyle {
    if focused {
        return SteamOskCapStyle {
            fill: Color32::WHITE,
            ink: STEAM_OSK_DARK_INK,
            bold: state != SteamOskShiftVisual::Idle,
            radius: 0.0,
        };
    }
    if touched {
        return SteamOskCapStyle {
            fill: Color32::WHITE,
            ink: Color32::BLACK,
            bold: state != SteamOskShiftVisual::Idle,
            radius: 0.0,
        };
    }
    match state {
        SteamOskShiftVisual::Idle => SteamOskCapStyle {
            fill: Color32::BLACK,
            ink: Color32::WHITE,
            bold: false,
            radius: 0.0,
        },
        SteamOskShiftVisual::OneShot => SteamOskCapStyle {
            fill: STEAM_OSK_SHELL_BG,
            ink: STEAM_OSK_ACCENT_BLUE,
            bold: true,
            radius: 0.0,
        },
        SteamOskShiftVisual::Locked => SteamOskCapStyle {
            fill: STEAM_OSK_ACCENT_BLUE,
            ink: Color32::WHITE,
            bold: true,
            radius: 0.0,
        },
    }
}

/// Geometry of the `24 CSS` Chinese Pinyin candidate bar (`x=36, w=1280, h=24 CSS`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CandidateBarLayout {
    pub bar_rect: Rect,
    pub preedit_rect: Rect,
    pub prev_btn: Rect,
    pub candidate_rects: Vec<Rect>,
    pub next_btn: Rect,
    pub page_rect: Rect,
}

/// Lay out the `24 CSS` Chinese Pinyin candidate bar with preedit pill, `LB ‹` / `› RB`
/// pagination controls, `1..=5` candidate slots, and right page readout.
#[allow(dead_code)]
pub(crate) fn layout_candidate_bar(
    bar_rect: Rect,
    candidate_count: usize,
    scale: f32,
) -> CandidateBarLayout {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    if !bar_rect.is_finite() || !bar_rect.is_positive() {
        return CandidateBarLayout {
            bar_rect: Rect::NOTHING,
            preedit_rect: Rect::NOTHING,
            prev_btn: Rect::NOTHING,
            candidate_rects: Vec::new(),
            next_btn: Rect::NOTHING,
            page_rect: Rect::NOTHING,
        };
    }
    let gap = (3.0 * s).min(bar_rect.width() * 0.02);
    let h = bar_rect.height();
    let preedit_w = (bar_rect.width() * 0.18).clamp((72.0 * s).min(bar_rect.width()), (240.0 * s).min(bar_rect.width()));
    let nav_w = (36.0 * s).min(bar_rect.width() * 0.08);
    let page_w = (56.0 * s).min(bar_rect.width() * 0.10);

    let mut x = bar_rect.left();
    let preedit_rect = Rect::from_min_size(pos2(x, bar_rect.top()), vec2(preedit_w, h));
    x = (preedit_rect.right() + gap).min(bar_rect.right());

    let prev_btn = Rect::from_min_size(pos2(x, bar_rect.top()), vec2(nav_w.min((bar_rect.right() - x).max(0.0)), h));
    x = (prev_btn.right() + gap).min(bar_rect.right());

    let page_rect = Rect::from_min_size(
        pos2((bar_rect.right() - page_w).max(x), bar_rect.top()),
        vec2(page_w.min((bar_rect.right() - x).max(0.0)), h),
    );
    let next_left = (page_rect.left() - gap - nav_w).max(x);
    let next_btn = Rect::from_min_size(
        pos2(next_left, bar_rect.top()),
        vec2((page_rect.left() - gap - next_left).max(0.0), h),
    );

    let slots_right = (next_btn.left() - gap).max(x);
    let slots_w = (slots_right - x).max(0.0);
    let count = candidate_count.min(5);
    let mut candidate_rects = Vec::with_capacity(count);
    if count > 0 && slots_w > 0.0 {
        let slot_w = ((slots_w - gap * (count - 1) as f32) / count as f32).max(0.0);
        let mut sx = x;
        for i in 0..count {
            let right = if i + 1 == count { slots_right } else { (sx + slot_w).min(slots_right) };
            candidate_rects.push(Rect::from_min_max(pos2(sx, bar_rect.top()), pos2(right.max(sx), bar_rect.bottom())));
            sx = right + gap;
        }
    }

    CandidateBarLayout {
        bar_rect,
        preedit_rect,
        prev_btn,
        candidate_rects,
        next_btn,
        page_rect,
    }
}

/// Paint the `24 CSS` Chinese Pinyin candidate bar (`#000000` fill, `r = 0`,
/// active candidate highlight `#1A9FFF`, focused `#FFFFFF`, `14 CSS` candidates,
/// pagination arrows and page counter).
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn paint_candidate_bar(
    p: &Painter,
    layout: &CandidateBarLayout,
    preedit: &str,
    candidates: &[&str],
    active_index: usize,
    focused_slot: Option<usize>,
    page: usize,
    page_count: usize,
    scale: f32,
) {
    if !layout.bar_rect.is_finite() || !layout.bar_rect.is_positive() {
        return;
    }
    let clip = layout.bar_rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    let p = p.with_clip_rect(clip);
    p.rect_filled(layout.bar_rect, CornerRadius::ZERO, Color32::BLACK);

    let preedit_font = FontId::proportional((14.0 * s).clamp(10.0, 20.0));
    let cand_font = FontId::proportional((14.0 * s).clamp(10.0, 20.0));
    let num_font = FontId::proportional((11.0 * s).clamp(8.5, 16.0));
    let muted = Color32::from_rgb(0x8b, 0x92, 0x9a);

    if !preedit.is_empty() && layout.preedit_rect.is_positive() {
        p.with_clip_rect(layout.preedit_rect.intersect(clip)).text(
            pos2(layout.preedit_rect.left() + 8.0 * s, layout.preedit_rect.center().y),
            Align2::LEFT_CENTER,
            preedit,
            preedit_font,
            CANDIDATE_BANNER_YELLOW,
        );
    }

    let can_prev = page > 1;
    let can_next = page_count > 0 && page < page_count;
    if layout.prev_btn.is_positive() {
        p.with_clip_rect(layout.prev_btn.intersect(clip)).text(
            layout.prev_btn.center(),
            Align2::CENTER_CENTER,
            "<",
            cand_font.clone(),
            if can_prev { Color32::WHITE } else { Color32::from_rgb(0x67, 0x70, 0x7b) },
        );
    }
    if layout.next_btn.is_positive() {
        p.with_clip_rect(layout.next_btn.intersect(clip)).text(
            layout.next_btn.center(),
            Align2::CENTER_CENTER,
            ">",
            cand_font.clone(),
            if can_next { Color32::WHITE } else { Color32::from_rgb(0x67, 0x70, 0x7b) },
        );
    }

    for (idx, (rect, word)) in layout.candidate_rects.iter().zip(candidates.iter()).enumerate() {
        let slot_clip = rect.intersect(clip);
        if !slot_clip.is_positive() {
            continue;
        }
        let sp = p.with_clip_rect(slot_clip);
        let is_focused = focused_slot == Some(idx);
        let is_active = idx == active_index;
        let (bg, fg, num_fg) = if is_focused {
            (Color32::WHITE, STEAM_OSK_DARK_INK, STEAM_OSK_DARK_INK)
        } else if is_active {
            (STEAM_OSK_ACCENT_BLUE, STEAM_OSK_DARK_INK, STEAM_OSK_DARK_INK)
        } else {
            (STEAM_OSK_DARK_INK, Color32::WHITE, muted)
        };
        sp.rect_filled(*rect, CornerRadius::ZERO, bg);
        let num = format!("{}", idx + 1);
        let gutter = (16.0 * s).min(rect.width() * 0.25);
        sp.text(
            pos2(rect.left() + gutter * 0.5, rect.center().y),
            Align2::CENTER_CENTER,
            num,
            num_font.clone(),
            num_fg,
        );
        let text_cx = rect.left() + gutter + (rect.width() - gutter) * 0.5;
        sp.text(
            pos2(text_cx, rect.center().y),
            Align2::CENTER_CENTER,
            *word,
            cand_font.clone(),
            fg,
        );
    }

    if page_count > 0 && layout.page_rect.is_positive() {
        p.with_clip_rect(layout.page_rect.intersect(clip)).text(
            pos2(layout.page_rect.right() - 6.0 * s, layout.page_rect.center().y),
            Align2::RIGHT_CENTER,
            format!("{page}/{page_count}"),
            num_font,
            muted,
        );
    }
}

/// Complete geometry of the `TB-1d-3` Emoji panel (`h = 230 CSS`, 12 category tabs,
/// 3-row grid, and 7-key bottom action row).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EmojiPanelLayout {
    pub panel_rect: Rect,
    pub category_bar: Rect,
    pub lb_rect: Rect,
    pub category_tabs: [Rect; EMOJI_CATEGORY_COUNT],
    pub separator_slot: Rect,
    pub rb_rect: Rect,
    pub grid_rect: Rect,
    pub grid_cells: Vec<Rect>,
    pub bottom_row: [Rect; 7],
}

/// Compute exact `TB-1d-3` Emoji panel layout (`tb1d3.osk.emoji.layout.json`):
/// - Total panel height: `230 CSS` (`326.6 px` @ `1.42×`)
/// - Top category bar: `47 CSS` (`LB` `32×47` + 12 tabs `75.5×44` + `RB` `32×47`, `3 CSS` seam)
/// - Middle 3-row grid: `3 × 44 CSS` row pitch (`58 CSS` col pitch, `28×32 CSS` glyph box)
/// - Bottom action row: `47 CSS` (`ABC 105`, `Space 540`, `Backspace 150`, `Enter 150`, `Up/Left 105`, `Down/Right 105`, `Dismiss 105`, `h = 44 CSS`, `3 CSS` seam)
#[allow(dead_code)]
pub(crate) fn layout_emoji_panel(panel_rect: Rect, cols: usize, scale: f32) -> EmojiPanelLayout {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    if !panel_rect.is_finite() || !panel_rect.is_positive() {
        return EmojiPanelLayout {
            panel_rect: Rect::NOTHING,
            category_bar: Rect::NOTHING,
            lb_rect: Rect::NOTHING,
            category_tabs: [Rect::NOTHING; EMOJI_CATEGORY_COUNT],
            separator_slot: Rect::NOTHING,
            rb_rect: Rect::NOTHING,
            grid_rect: Rect::NOTHING,
            grid_cells: Vec::new(),
            bottom_row: [Rect::NOTHING; 7],
        };
    }

    let gap = EMOJI_CATEGORY_TAB_GAP_CSS * s;
    let pad_l = 1.0 * s;
    let pad_r = 3.0 * s;
    let pad_t = 3.0 * s;
    let pad_b = 1.0 * s;
    let inner_left = panel_rect.left() + pad_l;
    let inner_w = (panel_rect.width() - pad_l - pad_r).max(0.0);

    let cat_bar_h = (EMOJI_CATEGORY_BAR_HEIGHT_CSS * s).min(panel_rect.height() * 0.30);
    let category_bar = Rect::from_min_size(pos2(inner_left, panel_rect.top() + pad_t), vec2(inner_w, cat_bar_h));
    let bumper_w = (EMOJI_CATEGORY_BUMPER_W_CSS * s).min(inner_w * 0.08);
    let bumper_inset = (10.0 * s).min(inner_w * 0.03);
    let lb_rect = Rect::from_min_size(pos2(inner_left + bumper_inset, category_bar.top()), vec2(bumper_w, cat_bar_h));
    let rb_rect = Rect::from_min_size(
        pos2((inner_left + inner_w - bumper_inset - bumper_w).max(lb_rect.right()), category_bar.top()),
        vec2(bumper_w, cat_bar_h),
    );

    // 12 category tabs + 1 black separator slot after index 3 (matching tb1d3.osk.emoji.png)
    let total_slots = EMOJI_CATEGORY_COUNT + 1;
    let tabs_avail_left = lb_rect.right() + (16.0 * s).min(inner_w * 0.03);
    let tabs_avail_right = (rb_rect.left() - (16.0 * s).min(inner_w * 0.03)).max(tabs_avail_left);
    let tabs_avail_w = (tabs_avail_right - tabs_avail_left).max(0.0);
    let ideal_slot_w = EMOJI_CATEGORY_TAB_W_CSS * s;
    let total_gap = gap * (total_slots - 1) as f32;
    let slot_w = ideal_slot_w.min(((tabs_avail_w - total_gap) / total_slots as f32).max(0.0));
    let used_w = slot_w * total_slots as f32 + total_gap;
    let start_x = tabs_avail_left + ((tabs_avail_w - used_w) * 0.5).max(0.0);
    let tab_y = category_bar.top() + 1.0 * s;
    let tab_h = (EMOJI_CATEGORY_TAB_H_CSS * s).min((cat_bar_h - 2.0 * s).max(0.0));

    let mut category_tabs = [Rect::NOTHING; EMOJI_CATEGORY_COUNT];
    let mut separator_slot = Rect::NOTHING;
    let mut cat_i = 0usize;
    for slot_idx in 0..total_slots {
        let sx = start_x + slot_idx as f32 * (slot_w + gap);
        let r = Rect::from_min_size(pos2(sx, tab_y), vec2(slot_w, tab_h));
        if slot_idx == 4 {
            separator_slot = r;
        } else if cat_i < EMOJI_CATEGORY_COUNT {
            category_tabs[cat_i] = r;
            cat_i += 1;
        }
    }

    // Bottom 7-key action row (`h = 47 CSS`, caps `h = 44 CSS`).
    let bot_row_h = (EMOJI_CATEGORY_BAR_HEIGHT_CSS * s).min(panel_rect.height() * 0.30);
    let bot_top = (panel_rect.bottom() - pad_b - bot_row_h).max(category_bar.bottom());
    let cap_y = bot_top + 1.0 * s;
    let cap_h = (EMOJI_CATEGORY_TAB_H_CSS * s).min((bot_row_h - 2.0 * s).max(0.0));
    let raw_weights: [f32; 7] = [105.0, 540.0, 150.0, 150.0, 105.0, 105.0, 105.0];
    let sum_w: f32 = raw_weights.iter().sum();
    let bot_left = inner_left + 2.0 * s;
    let bot_w = (inner_w - 3.0 * s).max(0.0);
    let bot_avail = (bot_w - gap * 6.0).max(0.0);
    let mut bx = bot_left;
    let mut bottom_row = [Rect::NOTHING; 7];
    for (i, &w) in raw_weights.iter().enumerate() {
        let right = if i == 6 {
            bot_left + bot_w
        } else {
            (bx + bot_avail * (w / sum_w)).min(bot_left + bot_w)
        };
        bottom_row[i] = Rect::from_min_max(pos2(bx, cap_y), pos2(right.max(bx), cap_y + cap_h));
        bx = right + gap;
    }

    // Middle 3-row Emoji grid (`pitch_y = 44 CSS`, `pitch_x = 58 CSS` or evenly fitted for `cols`).
    let grid_top = category_bar.bottom();
    let grid_bottom = bot_top.max(grid_top);
    let grid_rect = Rect::from_min_max(pos2(inner_left, grid_top), pos2(inner_left + inner_w, grid_bottom));
    let cols = cols.clamp(1, 22);
    let mut grid_cells = Vec::with_capacity(EMOJI_GRID_ROWS * cols);
    if grid_rect.is_positive() {
        let row_pitch = (EMOJI_CELL_PITCH_Y_CSS * s).min(grid_rect.height() / EMOJI_GRID_ROWS as f32);
        let col_pitch = if cols >= 16 {
            (EMOJI_CELL_PITCH_X_CSS * s).min(grid_rect.width() / cols as f32)
        } else {
            grid_rect.width() / cols as f32
        };
        let cell_h = (EMOJI_CELL_INK_H_CSS * s).min(row_pitch);
        let cell_w = if cols >= 16 {
            (EMOJI_CELL_INK_W_CSS * s).min(col_pitch)
        } else {
            (col_pitch - gap).max(EMOJI_CELL_INK_W_CSS * s).min(col_pitch)
        };
        let pad_x = if cols >= 16 { 15.0 * s } else { (col_pitch - cell_w) * 0.5 };
        let pad_y = ((row_pitch - cell_h) * 0.5).max(0.0);
        for r in 0..EMOJI_GRID_ROWS {
            for c in 0..cols {
                let cx = grid_rect.left() + pad_x + c as f32 * col_pitch;
                let cy = grid_rect.top() + pad_y + r as f32 * row_pitch;
                grid_cells.push(Rect::from_min_size(pos2(cx, cy), vec2(cell_w, cell_h)));
            }
        }
    }

    EmojiPanelLayout {
        panel_rect,
        category_bar,
        lb_rect,
        category_tabs,
        separator_slot,
        rb_rect,
        grid_rect,
        grid_cells,
        bottom_row,
    }
}

/// Paint the `TB-1d-3` Emoji panel shell (`#23262E`), `LB`/`RB` bumper pills,
/// 12 category tabs (`#3D4450` active, `#0E141B` idle, `#000000` divider, `#FFFFFF` focused).
#[allow(dead_code)]
pub(crate) fn paint_emoji_panel_chrome(
    p: &Painter,
    layout: &EmojiPanelLayout,
    active_category: usize,
    focused_category: Option<usize>,
    scale: f32,
) {
    if !layout.panel_rect.is_finite() || !layout.panel_rect.is_positive() {
        return;
    }
    let clip = layout.panel_rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    let p = p.with_clip_rect(clip);
    p.rect_filled(layout.panel_rect, CornerRadius::ZERO, STEAM_OSK_SHELL_BG);

    // Bumper badges (`LB` / `RB`)
    let bumper_font = FontId::proportional((11.0 * s).clamp(9.0, 16.0));
    for (rect, text) in [(layout.lb_rect, "LB"), (layout.rb_rect, "RB")] {
        if rect.is_positive() {
            let pill = Rect::from_center_size(rect.center(), vec2((28.0 * s).min(rect.width()), (18.0 * s).min(rect.height())));
            p.rect_filled(pill, CornerRadius::same((9.0 * s).clamp(4.0, 18.0) as u8), Color32::WHITE);
            p.text(pill.center(), Align2::CENTER_CENTER, text, bumper_font.clone(), STEAM_OSK_DARK_INK);
        }
    }

    if layout.separator_slot.is_positive() {
        p.rect_filled(layout.separator_slot, CornerRadius::ZERO, EMOJI_TAB_SEPARATOR_BG);
    }

    for (idx, (&tab_rect, &(glyph, fallback))) in layout
        .category_tabs
        .iter()
        .zip(STEAM_EMOJI_CATEGORIES.iter())
        .enumerate()
    {
        if !tab_rect.is_positive() {
            continue;
        }
        let focused = focused_category == Some(idx);
        let active = idx == active_category;
        let (fill, ink) = if focused {
            (Color32::WHITE, STEAM_OSK_DARK_INK)
        } else if active {
            (EMOJI_TAB_ACTIVE_BG, Color32::WHITE)
        } else {
            (EMOJI_TAB_IDLE_BG, Color32::WHITE)
        };
        p.rect_filled(tab_rect, CornerRadius::ZERO, fill);
        paint_label(&p, tab_rect, glyph, Some(fallback), s, ink, FontFamily::Proportional);
    }
}

// Local, account-free subset for the Steam default overlay. Text fallback
// names describe the same scalar; they are never sent to the field.
pub(crate) const STEAM_EMOJI_KEYS: [[(char, &str); 8]; 3] = [
    [
        ('😀', "Grin"),
        ('🙂', "Smile"),
        ('😂', "Laugh"),
        ('😉', "Wink"),
        ('😎', "Cool"),
        ('🤔', "Think"),
        ('🙁', "Sad"),
        ('😢', "Tear"),
    ],
    [
        ('👍', "Like"),
        ('👎', "Dislike"),
        ('👏', "Clap"),
        ('👋', "Wave"),
        ('🎉', "Party"),
        ('🔥', "Fire"),
        ('⭐', "Star"),
        ('💡', "Idea"),
    ],
    [
        ('🐱', "Cat"),
        ('🐶', "Dog"),
        ('🍎', "Apple"),
        ('🍕', "Pizza"),
        ('⚽', "Ball"),
        ('🎮', "Game"),
        ('🚀', "Rocket"),
        ('🌈', "Rainbow"),
    ],
];

pub(crate) const STEAM_SYMBOL_KEYS: [[char; 8]; 3] = [
    ['7', '8', '9', '0', '.', '+', '-', '='],
    ['4', '5', '6', '*', '/', '(', ')', '@'],
    ['1', '2', '3', '#', '$', '%', '&', '?'],
];

fn centered_ink(rect: Rect, galley: Arc<Galley>) -> Option<(Pos2, Arc<Galley>)> {
    let pos = Align2::CENTER_CENTER
        .anchor_size(rect.center(), galley.size())
        .min;
    let ink = galley.mesh_bounds.translate(pos.to_vec2());
    (ink.is_finite() && ink.is_positive() && rect.contains_rect(ink)).then_some((pos, galley))
}

// A missing named family can panic on a font lookup. Review the real family
// registry and the whole string before any layout, including display fallback.
fn has_complete_glyphs(p: &Painter, family: &FontFamily, size: f32, text: &str) -> bool {
    !text.is_empty()
        && p.fonts_mut(|fonts| {
            fonts.families().contains(family)
                && fonts.has_glyphs(&FontId::new(size, family.clone()), text)
        })
}

fn fit_fallback(
    p: &Painter,
    rect: Rect,
    name: &str,
    scale: f32,
    ink: Color32,
    family: &FontFamily,
) -> Option<(Pos2, Arc<Galley>)> {
    // Do not turn arbitrary controls/whitespace into a fallback cap.
    if name.trim().is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    let size = (14.0 * scale).clamp(10.0, 18.0);
    if !has_complete_glyphs(p, family, size, name) {
        return None;
    }
    let target = (rect.width() - 8.0 * scale).max(1.0);
    let initial = p.layout_no_wrap(name.to_owned(), FontId::new(size, family.clone()), ink);
    if initial.size().x > target {
        let smaller = (size * target / initial.size().x).clamp(9.0, size);
        // Re-probe the actual fitted face; a size-dependent strike may differ.
        if !has_complete_glyphs(p, family, smaller, name) {
            return None;
        }
        let fitted = p.layout_no_wrap(name.to_owned(), FontId::new(smaller, family.clone()), ink);
        centered_ink(rect, fitted)
    } else {
        centered_ink(rect, initial)
    }
}

fn label_layout(
    p: &Painter,
    rect: Rect,
    glyph: &str,
    fallback: Option<&str>,
    scale: f32,
    ink: Color32,
    fallback_family: FontFamily,
) -> Option<(Pos2, Arc<Galley>)> {
    if !rect.is_finite() || !rect.is_positive() {
        return None;
    }
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let size = (16.0 * scale).clamp(12.0, 24.0);
    let primary = FontFamily::Proportional;
    // Font cmap support alone does not guarantee visible ink: color/bitmap
    // strikes can be absent or clipped. Never paint a replacement-glyph box.
    // Keep covered caps on the primary face. Only a missing or non-fitting
    // glyph gets one chance in the registered alternate before using its name.
    for family in
        std::iter::once(&primary).chain((fallback_family != primary).then_some(&fallback_family))
    {
        if has_complete_glyphs(p, family, size, glyph) {
            let galley = p.layout_no_wrap(glyph.to_owned(), FontId::new(size, family.clone()), ink);
            if let Some(placed) = centered_ink(rect, galley) {
                return Some(placed);
            }
        }
    }
    // egui's has_glyphs consults font cmaps, explicitly not GlyphRasterizers.
    // Aurora registers color-only emoji faces as rasterizers. For an exact
    // curated scalar/name pair only, inspect the actual color glyph allocation
    // before dropping to its name. Ordinary missing-glyph boxes are not color
    // glyphs; do not relax the cmap requirement for symbols or fallback text.
    let mut scalars = glyph.chars();
    if let Some(ch) = scalars.next()
        && scalars.next().is_none()
        && STEAM_EMOJI_KEYS.iter().flatten().any(|&(key, name)| key == ch && fallback == Some(name))
    {
        for family in std::iter::once(&primary).chain((fallback_family != primary).then_some(&fallback_family)) {
            if !p.fonts_mut(|fonts| fonts.families().contains(family)) {
                continue;
            }
            let galley = p.layout_no_wrap(glyph.to_owned(), FontId::new(size, family.clone()), ink);
            let mut glyphs = galley.rows.iter().flat_map(|row| row.row.glyphs.iter());
            let color_ink = !galley.elided && glyphs.next().is_some_and(|g| {
                g.chr == ch && g.is_color && !g.uv_rect.is_nothing()
            }) && glyphs.next().is_none();
            if color_ink && let Some(placed) = centered_ink(rect, galley) {
                return Some(placed);
            }
        }
    }
    let try_name = |name: &str| {
        fit_fallback(p, rect, name, scale, ink, &fallback_family).or_else(|| {
            (fallback_family != primary)
                .then(|| fit_fallback(p, rect, name, scale, ink, &primary))
                .flatten()
        })
    };
    if let Some(placed) = fallback.and_then(|name| try_name(name)) {
        return Some(placed);
    }
    // A single printable scalar without a usable name can still identify
    // itself without inventing glyph art. This label is paint-only.
    let mut chars = glyph.chars();
    let ch = chars.next()?;
    if chars.next().is_none() && !ch.is_control() && !ch.is_whitespace() {
        return try_name(&format!("U+{:04X}", ch as u32));
    }
    None
}

pub(crate) fn paint_label(
    p: &Painter,
    rect: Rect,
    glyph: &str,
    fallback: Option<&str>,
    scale: f32,
    ink: Color32,
    fallback_family: FontFamily,
) {
    if !rect.is_finite() {
        return;
    }
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    if let Some((at, galley)) = label_layout(p, rect, glyph, fallback, scale, ink, fallback_family)
    {
        p.with_clip_rect(clip).galley(at, galley, ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{FontData, FontDefinitions, pos2, vec2};

    fn text_only() -> egui::Context {
        let ctx = egui::Context::default();
        // Do not assume device emoji/color fonts; use the repo ordinary face.
        let mut defs = FontDefinitions::empty();
        defs.font_data.insert(
            "text".into(),
            Arc::new(FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
            ))),
        );
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .push("text".into());
        ctx.set_fonts(defs);
        ctx
    }

    #[test]
    fn real_extra_keys_select_visible_ink_and_same_scalar_name() {
        let ctx = text_only();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(64.0, 44.0));
            let choose = |glyph, fallback, family| {
                label_layout(p, rect, glyph, fallback, 1.0, Color32::WHITE, family)
                    .map(|(_, g)| g.job.text.clone())
            };
            assert_eq!(
                choose("7", None, FontFamily::Proportional).as_deref(),
                Some("7")
            );
            assert_eq!(
                choose("🌈", Some("Rainbow"), FontFamily::Proportional).as_deref(),
                Some("Rainbow")
            );
            assert_eq!(
                choose(
                    "🌈",
                    Some("Rainbow"),
                    FontFamily::Name("not-installed".into())
                )
                .as_deref(),
                Some("Rainbow")
            );
            // A fallback string itself lacking complete glyphs is not valid
            // display ink, even if the layout returns a positive tofu mesh.
            assert_eq!(
                choose("🌈", Some("🌈"), FontFamily::Proportional).as_deref(),
                Some("U+1F308")
            );
            assert_eq!(
                choose("🌈", None, FontFamily::Proportional).as_deref(),
                Some("U+1F308")
            );
            assert!(p.fonts_mut(|f| f.has_glyph(&FontId::proportional(16.0), ' ')));
            assert!(choose(" ", None, FontFamily::Proportional).is_none());
            assert_eq!(
                choose(" ", Some("Space"), FontFamily::Proportional).as_deref(),
                Some("Space")
            );
            let tiny = Rect::from_min_size(rect.min, vec2(1.0, 1.0));
            assert!(
                label_layout(
                    p,
                    tiny,
                    "🌈",
                    Some("Rainbow"),
                    1.0,
                    Color32::WHITE,
                    FontFamily::Proportional
                )
                .is_none()
            );
        });
        // The test creates a text galley but never uploads its atlas delta.
        out.textures_delta.clear();
    }

    #[test]
    fn extra_cap_uses_original_ink_from_a_registered_alternate_face() {
        let ctx = egui::Context::default();
        let mut defs = FontDefinitions::default();
        let alternate = FontFamily::Name("fixture-emoji".into());
        let (glyph, fallback) = if defs.font_data.contains_key("NotoEmoji-Regular") {
            let emoji_faces = defs.families[&FontFamily::Proportional].clone();
            defs.families.insert(alternate.clone(), emoji_faces);
            defs.font_data.insert(
                "text-only".into(),
                Arc::new(FontData::from_static(include_bytes!(
                    "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
                ))),
            );
            defs.families
                .insert(FontFamily::Proportional, vec!["text-only".into()]);
            ("\u{1f308}", "Rainbow")
        } else {
            // `tools/steam-ui-headless` builds egui without `default_fonts` or
            // `monochrome_emoji_fonts`, so `FontDefinitions::default()` is empty.
            // Pair two repo-bundled faces where primary covers ASCII fallback
            // text but lacks `\u{2295}`, while the registered alternate covers it.
            defs.font_data.insert(
                "text-only".into(),
                Arc::new(FontData::from_static(include_bytes!(
                    "../../../../../crates/ui/assets/fonts/Geist-Bold.ttf"
                ))),
            );
            defs.font_data.insert(
                "alternate-symbols".into(),
                Arc::new(FontData::from_static(include_bytes!(
                    "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
                ))),
            );
            defs.families
                .insert(FontFamily::Proportional, vec!["text-only".into()]);
            defs.families
                .insert(alternate.clone(), vec!["alternate-symbols".into()]);
            ("\u{2295}", "Plus")
        };
        ctx.set_fonts(defs);
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(64.0, 44.0));
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            assert!(!has_complete_glyphs(
                p,
                &FontFamily::Proportional,
                16.0,
                glyph
            ));
            assert!(has_complete_glyphs(p, &alternate, 16.0, glyph));
            paint_label(
                p,
                rect,
                glyph,
                Some(fallback),
                1.0,
                Color32::WHITE,
                alternate.clone(),
            );
        });
        frame.textures_delta.clear();
        let labels: Vec<_> = frame
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, vec![glyph]);
    }

    #[test]
    fn curated_color_rasterizer_only_glyph_is_admitted_without_tofu() {
        let ctx = text_only();
        // Real egui color fallback API, but no device font or downloaded art.
        // The bitmap is deliberately synthetic; the scalar is the real cap.
        ctx.add_glyph_rasterizer(egui::GlyphRasterizer::new("osk-fixture-color-only", |req| {
            let (size, is_color) = match req.cluster {
                "\u{1f642}" => (12, true),   // Smile, color-only
                "\u{1f914}" => (12, false),  // Think, not verified color ink
                "\u{1f602}" => (120, true),  // Laugh, outside cap
                "\u{1f4a9}" => (12, true),   // Not in the curated panel
                _ => return None,
            };
            Some(egui::RasterizedGlyph {
                bitmap: egui::GlyphBitmap {
                    image: egui::ColorImage::filled([size, size], Color32::RED),
                    offset_px: vec2(0.0, -(size as f32 * 0.85)),
                    is_color,
                },
                advance_px: req.font_size_px,
            })
        }));
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(64.0, 44.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let family = FontFamily::Proportional;
            let smile = "\u{1f642}";
            assert!(!has_complete_glyphs(p, &family, 16.0, smile));
            let probe = p.layout_no_wrap(smile.to_owned(), FontId::proportional(16.0), Color32::WHITE);
            let glyph = &probe.rows[0].row.glyphs[0];
            assert_eq!(glyph.chr, '\u{1f642}');
            assert!(glyph.is_color && !glyph.uv_rect.is_nothing());
            let (at, chosen) = label_layout(p, rect, smile, Some("Smile"), 1.0, Color32::WHITE, family.clone()).unwrap();
            assert_eq!(chosen.job.text, smile);
            assert!(rect.contains_rect(chosen.mesh_bounds.translate(at.to_vec2())));
            for (glyph, fallback) in [
                ("\u{1f914}", "Think"), ("\u{1f641}", "Sad"),
                ("\u{1f602}", "Laugh"), ("\u{1f4a9}", "Unlisted"),
            ] {
                assert!(!has_complete_glyphs(p, &family, 16.0, glyph));
                let (_, chosen) = label_layout(p, rect, glyph, Some(fallback), 1.0, Color32::WHITE, family.clone()).unwrap();
                assert_eq!(chosen.job.text, fallback);
            }
            paint_label(p, rect, smile, Some("Smile"), 1.0, Color32::WHITE, family);
        });
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == "\u{1f642}" && t.galley.rows[0].row.glyphs[0].is_color)));
        out.textures_delta.clear();
    }

    #[test]
    fn clipped_cap_paints_only_inside_existing_painter_clip() {
        let ctx = text_only();
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(64.0, 44.0));
        let clip = Rect::from_min_max(pos2(40.0, 0.0), pos2(100.0, 100.0));
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_label(
                &ui.painter().with_clip_rect(clip),
                rect,
                "🌈",
                Some("Rainbow"),
                f32::NAN,
                Color32::WHITE,
                FontFamily::Name("not-installed".into()),
            );
        });
        // The test only inspects the clipped text shapes; drop atlas uploads
        // deliberately instead of tripping epaint's unapplied-delta guard.
        frame.textures_delta.clear();
        let text_shapes: Vec<_> = frame
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == "Rainbow" => Some(shape.clip_rect),
                _ => None,
            })
            .collect();
        assert_eq!(text_shapes, vec![rect.intersect(clip)]);
    }

    #[test]
    fn tb1d3_shift_oneshot_and_lock_states_match_golden_palette_and_square_caps() {
        let idle = steam_osk_shift_style(SteamOskShiftVisual::Idle, false, false);
        assert_eq!((idle.fill, idle.ink, idle.bold, idle.radius), (Color32::BLACK, Color32::WHITE, false, 0.0));

        // tb1d3.osk.shift: #23262E fill + #1A9FFF bold text, r = 0
        let oneshot = steam_osk_shift_style(SteamOskShiftVisual::OneShot, false, false);
        assert_eq!((oneshot.fill, oneshot.ink, oneshot.bold, oneshot.radius), (STEAM_OSK_SHELL_BG, STEAM_OSK_ACCENT_BLUE, true, 0.0));

        // tb1d3.osk.symbols: #1A9FFF solid fill + #FFFFFF bold text, r = 0
        let locked = steam_osk_shift_style(SteamOskShiftVisual::Locked, false, false);
        assert_eq!((locked.fill, locked.ink, locked.bold, locked.radius), (STEAM_OSK_ACCENT_BLUE, Color32::WHITE, true, 0.0));

        // Focused overrides to solid #FFFFFF + #0E141B, r = 0
        for st in [SteamOskShiftVisual::Idle, SteamOskShiftVisual::OneShot, SteamOskShiftVisual::Locked] {
            let foc = steam_osk_shift_style(st, true, false);
            assert_eq!((foc.fill, foc.ink, foc.radius), (Color32::WHITE, STEAM_OSK_DARK_INK, 0.0));
        }
    }

    #[test]
    fn tb1d3_chinese_24css_candidate_bar_layout_highlight_and_pagination() {
        let bar = Rect::from_min_size(pos2(36.0, 501.5), vec2(1280.0, CANDIDATE_BAR_HEIGHT_CSS));
        let layout = layout_candidate_bar(bar, 5, 1.0);
        assert!((layout.bar_rect.height() - 24.0).abs() < 1e-3);
        assert_eq!(layout.candidate_rects.len(), 5);
        assert!(layout.preedit_rect.right() < layout.prev_btn.left());
        assert!(layout.prev_btn.right() < layout.candidate_rects[0].left());
        assert!(layout.candidate_rects[4].right() < layout.next_btn.left());
        assert!(layout.next_btn.right() < layout.page_rect.left());
        for pair in layout.candidate_rects.windows(2) {
            assert!((pair[1].left() - pair[0].right() - 3.0).abs() < 1e-2);
        }

        let ctx = text_only();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5))), ..Default::default() }, |ui| {
            paint_candidate_bar(ui.painter(), &layout, "ni", &["A", "B", "C", "D", "E"], 0, Some(2), 2, 4, 1.0);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.candidate_rects[0] && r.fill == STEAM_OSK_ACCENT_BLUE && r.corner_radius == CornerRadius::ZERO)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.candidate_rects[2] && r.fill == Color32::WHITE && r.corner_radius == CornerRadius::ZERO)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "2/4")));
    }

    #[test]
    fn tb1d3_emoji_panel_230css_12_categories_3_rows_and_bottom_action_bar() {
        let panel = Rect::from_min_size(pos2(35.0, 531.5), vec2(1284.0, EMOJI_PANEL_HEIGHT_CSS));
        let layout = layout_emoji_panel(panel, 16, 1.0);
        assert!((layout.panel_rect.height() - 230.0).abs() < 1e-3);
        assert!((layout.category_bar.height() - 47.0).abs() < 1e-3);
        assert_eq!(layout.category_tabs.len(), 12);
        assert!(layout.separator_slot.is_positive());
        for tab in layout.category_tabs {
            assert!((tab.height() - 44.0).abs() < 1e-3);
            assert!((tab.width() - 75.5).abs() < 1.0, "tab width={}", tab.width());
            assert!(layout.category_bar.contains_rect(tab));
        }
        assert_eq!(layout.grid_cells.len(), 3 * 16);
        // Verify 58 CSS col pitch and 44 CSS row pitch on 16-col Emoji grid
        assert!((layout.grid_cells[1].left() - layout.grid_cells[0].left() - 58.0).abs() < 1e-2);
        assert!((layout.grid_cells[16].top() - layout.grid_cells[0].top() - 44.0).abs() < 1e-2);
        assert!((layout.grid_cells[0].width() - 28.0).abs() < 1e-2);
        assert!((layout.grid_cells[0].height() - 32.0).abs() < 1e-2);
        // Bottom row: 7 keys, h = 44 CSS, Spacebar is widest
        assert_eq!(layout.bottom_row.len(), 7);
        for cap in layout.bottom_row {
            assert!((cap.height() - 44.0).abs() < 1e-3);
        }
        assert!(layout.bottom_row[1].width() > layout.bottom_row[2].width() * 3.0);

        let ctx = text_only();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5))), ..Default::default() }, |ui| {
            paint_emoji_panel_chrome(ui.painter(), &layout, 0, Some(1), 1.0);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.category_tabs[0] && r.fill == EMOJI_TAB_ACTIVE_BG)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.category_tabs[1] && r.fill == Color32::WHITE)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.category_tabs[2] && r.fill == EMOJI_TAB_IDLE_BG)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.separator_slot && r.fill == EMOJI_TAB_SEPARATOR_BG)));
    }
}
