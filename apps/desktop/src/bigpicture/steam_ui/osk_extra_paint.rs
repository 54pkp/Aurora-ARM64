//! Shared ink-only painter for Steam's real Symbols, Emoji, Shift states & 24 CSS IME bar.
//! App-owned hit targets, input/IME guards and actions never enter this module.

use egui::{Align2, Color32, CornerRadius, FontFamily, FontId, Galley, Painter, Pos2, Rect, pos2, vec2};
use std::sync::Arc;

/// Read-only status of the live candidate rail. The painter never owns
/// or modifies the underlying Pinyin buffer or its actions.
pub(crate) enum CandidateBarStatus<'a> {
    Banner(&'a str),
    Editing { spelling: &'a str, limit: Option<&'a str> },
}

/// Upper shifted sublabel opacity on idle `SteamDeckDefault` caps (`#FFFFFF @ 0.45`).
pub(crate) const STEAM_OSK_SHIFT_LABEL_ALPHA: u8 = 115;
/// Exact `TB-1d-3` OSK shell / seam / one-shot Shift background (`#23262E`).
pub(crate) const STEAM_OSK_SHELL_BG: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
/// Exact `TB-1d-3` OSK accent blue (`#1A9FFF`).
pub(crate) const STEAM_OSK_ACCENT_BLUE: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);
/// Exact `TB-1d-3` OSK focused keycap dark ink (`#0E141B`).
pub(crate) const STEAM_OSK_DARK_INK: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
/// Exact `TB-1d-3` Chinese candidate / preview bar height (`24 CSS` = `34.1 px` @ `1.42×`).
pub(crate) const CANDIDATE_BAR_HEIGHT_CSS: f32 = 28.0;
/// Exact `TB-1d-3` OSK preview / status warning ink (`#FFC82C`).
pub(crate) const CANDIDATE_BANNER_YELLOW: Color32 = Color32::from_rgb(0xff, 0xc8, 0x2c);

/// Exact `TB-1d-3` Emoji panel metrics (`tb1d3.osk.emoji.layout.json`: `1353.5×761.5 @ 1.42×`).
pub(crate) const EMOJI_PANEL_HEIGHT_CSS: f32 = 230.0;
/// Four leading category tabs and nine other tabs (plus a separator slot).
pub(crate) const EMOJI_CATEGORY_COUNT: usize = 13;
pub(crate) const EMOJI_CATEGORY_BAR_HEIGHT_CSS: f32 = 47.0;
pub(crate) const EMOJI_CATEGORY_TAB_W_CSS: f32 = 75.5;
pub(crate) const EMOJI_CATEGORY_TAB_H_CSS: f32 = 44.0;
pub(crate) const EMOJI_CATEGORY_TAB_GAP_CSS: f32 = 3.0;
pub(crate) const EMOJI_CATEGORY_BUMPER_W_CSS: f32 = 32.0;
pub(crate) const EMOJI_GRID_ROWS: usize = 3;
pub(crate) const EMOJI_CELL_PITCH_X_CSS: f32 = 58.0;
pub(crate) const EMOJI_CELL_PITCH_Y_CSS: f32 = 44.0;
pub(crate) const EMOJI_CELL_INK_W_CSS: f32 = 28.0;
pub(crate) const EMOJI_CELL_INK_H_CSS: f32 = 32.0;
pub(crate) const EMOJI_TAB_ACTIVE_BG: Color32 = Color32::from_rgb(0x3d, 0x44, 0x50);
pub(crate) const EMOJI_TAB_IDLE_BG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
pub(crate) const EMOJI_TAB_SEPARATOR_BG: Color32 = Color32::BLACK;

/// Separate modal geometry for a base Emoji and its five Unicode skin tones.
pub(crate) struct EmojiTintPopupLayout {
    pub(crate) panel: Rect,
    pub(crate) pills: Vec<Rect>,
    pub(crate) columns: usize,
}

pub(crate) fn layout_emoji_tint_popup(
    anchor: Rect, clip: Rect, scale: f32,
) -> Option<EmojiTintPopupLayout> {
    let finite = |r: Rect| [r.left(), r.top(), r.right(), r.bottom()]
        .iter().all(|v| v.is_finite()) && r.is_positive();
    if !finite(anchor) || !finite(clip) || !clip.contains_rect(anchor)
        || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let s = scale.clamp(0.5, 3.0);
    let cell = 48.0 * s;
    let gap = 4.0 * s;
    let pad = 6.0 * s;
    let columns = (1usize..=6).rev().find(|&n| {
        let rows = 6usize.div_ceil(n);
        n as f32 * cell + (n - 1) as f32 * gap + 2.0 * pad <= clip.width()
            && rows as f32 * cell + (rows - 1) as f32 * gap + 2.0 * pad <= clip.height()
    })?;
    let rows = 6usize.div_ceil(columns);
    let w = columns as f32 * cell + (columns - 1) as f32 * gap + 2.0 * pad;
    let h = rows as f32 * cell + (rows - 1) as f32 * gap + 2.0 * pad;
    // A fitting span and its translated far edge can round in opposite
    // directions. Keep the origin interval ordered, then trim only the
    // outer padding to the actual clip; never enlarge or crop a hit cell.
    let last_x = (clip.right() - w).max(clip.left());
    let last_y = (clip.bottom() - h).max(clip.top());
    let x = (anchor.center().x - w / 2.0).clamp(clip.left(), last_x);
    let above = anchor.top() - h - gap;
    let below = anchor.bottom() + gap;
    let y = if above >= clip.top() {
        above
    } else if below + h <= clip.bottom() {
        below
    } else {
        above.clamp(clip.top(), last_y)
    };
    let panel = Rect::from_min_size(pos2(x, y), vec2(w, h)).intersect(clip);
    let pills = (0..6)
        .map(|i| {
            let offset = vec2(
                pad + (i % columns) as f32 * (cell + gap),
                pad + (i / columns) as f32 * (cell + gap),
            );
            Rect::from_min_size(panel.min + offset, vec2(cell, cell))
        })
        .collect::<Vec<_>>();
    (panel.is_positive()
        && pills.iter().enumerate().all(|(i, pill)| {
            pill.is_positive()
                && panel.contains_rect(*pill)
                && pills[i + 1..].iter().all(|other| !pill.intersects(*other))
        }))
    .then_some(EmojiTintPopupLayout { panel, pills, columns })
}

pub(crate) fn paint_emoji_tint_popup(
    p: &Painter, layout: &EmojiTintPopupLayout, selected: usize, scale: f32,
) {
    let radius=(6.0 * scale.clamp(0.5, 3.0)).round() as u8;
    p.rect_filled(layout.panel, CornerRadius::same(radius), STEAM_OSK_SHELL_BG);
    for (i, rect) in layout.pills.iter().enumerate() {
        p.rect_filled(*rect, CornerRadius::same(radius), if i == selected {
            Color32::WHITE
        } else { STEAM_OSK_DARK_INK });
    }
}

#[cfg(test)]
#[test]
fn w52_emoji_tints_wrap_inside_actual_popup_clip_without_overlapping_targets() {
    for s in [0.85, 1.0, 1.25, 1.42, 1.5] {
        for width in [140.0, 280.0, 700.0] {
            let clip=Rect::from_min_size(pos2(0.0,0.0),vec2(width,520.0));
            let anchor=Rect::from_min_size(pos2(width-30.0,430.0),vec2(28.0,28.0));
            let layout=layout_emoji_tint_popup(anchor,clip,s).unwrap();
            assert_eq!(layout.pills.len(),6);
            assert!(clip.contains_rect(layout.panel));
            for (i,pill) in layout.pills.iter().enumerate() {
                assert!(clip.contains_rect(*pill) && pill.width()>=48.0*s-0.01);
                assert!(layout.pills.iter().skip(i+1).all(|r| !r.intersects(*pill)));
            }
            assert!(layout_emoji_tint_popup(anchor.translate(vec2(width,0.0)),clip,s).is_none());
        }
    }
}

#[cfg(test)]
#[test]
fn w53_emoji_tint_exact_fractional_clip_keeps_all_wrapped_targets() {
    let scale = 1.42;
    // A three-column, two-row popup fits in f32 point space. At this origin,
    // subtracting its width/height from the far edge rounds below the near edge.
    for clip in [
        Rect::from_min_max(pos2(20.01, 19.01), pos2(252.88997, 410.0)),
        Rect::from_min_max(pos2(20.01, 20.01), pos2(300.0, 179.04997)),
        Rect::from_min_max(pos2(20.01, 20.01), pos2(252.88997, 179.04997)),
    ] {
        for x in [clip.left(), clip.right() - 28.0] {
            for y in [clip.top(), clip.bottom() - 28.0] {
                let anchor = Rect::from_min_size(pos2(x, y), vec2(28.0, 28.0));
                let layout = layout_emoji_tint_popup(anchor, clip, scale).expect("six complete choices fit");
                assert_eq!(layout.columns, 3);
                assert_eq!(layout.pills.len(), 6);
                assert!(clip.contains_rect(layout.panel));
                for (i, pill) in layout.pills.iter().enumerate() {
                    assert!(layout.panel.contains_rect(*pill));
                    assert!((pill.width() - 48.0 * scale).abs() < 0.001);
                    assert!((pill.height() - 48.0 * scale).abs() < 0.001);
                    assert!(layout.pills[i + 1..].iter().all(|other| !pill.intersects(*other)));
                }
            }
        }
    }
    let tiny = Rect::from_min_max(pos2(20.01, 20.01), pos2(90.0, 90.0));
    let anchor = Rect::from_min_size(tiny.min, vec2(28.0, 28.0));
    assert!(layout_emoji_tint_popup(anchor, tiny, scale).is_none());
}

/// Shared SteamOS OSK keycap action alignment (`osk.default.layout.json` & `tb1d3.osk.*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamOskActionPlacement {
    /// Centered primary glyph / utility label (character caps, `粘贴`, `ABC`).
    Centered,
    /// Left-hand modifier cap (`Tab`, `Caps`, left `Shift`): label bottom-left, optional badge bottom-right.
    LeftModifier,
    /// Right-hand modifier cap (`Backspace`, `Enter`/`搜索`, right `Shift`): optional badge bottom-left, label bottom-right.
    RightModifier,
    /// Spacebar (`Y` glyph bottom-left, layout label dead-centered in full cap).
    Spacebar,
}

/// Shared SteamOS OSK utility vector icons for bottom-row caps (`osk.default` & `tb1d3.osk.*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamOskUtilityIcon {
    Emoji,
    Globe,
    ArrowsUpLeft { shift_only: bool },
    ArrowsDownRight { shift_only: bool },
    DismissKeyboard,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
}

/// Compute exact `20×20 CSS` controller badge rect inside a SteamOS OSK keycap.
pub(crate) fn steam_osk_badge_rect(
    rect: Rect,
    placement: SteamOskActionPlacement,
    scale: f32,
) -> Rect {
    let s = if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 3.0) } else { 1.0 };
    let dim = (20.0 * s)
        .min((rect.height() - 4.0 * s).max(rect.height() * 0.6))
        .min(rect.height())
        .min(rect.width() * 0.4)
        .max(1.0)
        .min(rect.width().min(rect.height()).max(0.0));
    let side_inset = (6.0 * s)
        .min(rect.width() * 0.15)
        .min(((rect.width() - dim) * 0.5).max(0.0));
    let bottom_inset = match placement {
        SteamOskActionPlacement::Spacebar => 7.0 * s,
        _ => 5.0 * s,
    }
    .min(((rect.height() - dim) * 0.5).max(0.0));
    let cy = (rect.bottom() - bottom_inset - dim * 0.5)
        .clamp(rect.top() + dim * 0.5, (rect.bottom() - dim * 0.5).max(rect.top() + dim * 0.5));
    let cx = match placement {
        SteamOskActionPlacement::LeftModifier => rect.right() - side_inset - dim * 0.5,
        SteamOskActionPlacement::RightModifier | SteamOskActionPlacement::Spacebar => {
            rect.left() + side_inset + dim * 0.5
        }
        SteamOskActionPlacement::Centered => rect.left() + side_inset + dim * 0.5,
    }
    .clamp(rect.left() + dim * 0.5, (rect.right() - dim * 0.5).max(rect.left() + dim * 0.5));
    Rect::from_center_size(pos2(cx, cy), vec2(dim, dim))
}

/// Compute exact text anchor `(Pos2, Align2, clip_rect)` for a SteamOS OSK cap label.
pub(crate) fn steam_osk_label_anchor(
    rect: Rect,
    placement: SteamOskActionPlacement,
    has_badge: bool,
    scale: f32,
) -> (Pos2, Align2, Rect) {
    let s = if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 3.0) } else { 1.0 };
    let badge_reserve = if has_badge {
        let badge = steam_osk_badge_rect(rect, placement, s);
        let actual = match placement {
            SteamOskActionPlacement::LeftModifier => (rect.right() - badge.left()) + 2.0 * s,
            SteamOskActionPlacement::RightModifier
            | SteamOskActionPlacement::Spacebar
            | SteamOskActionPlacement::Centered => (badge.right() - rect.left()) + 2.0 * s,
        };
        actual.min(28.0 * s).min(rect.width() * 0.65)
    } else {
        0.0
    };
    let avail_w = (rect.width() - badge_reserve).max(0.0);
    // Keep the 12 CSS action-label line optically inside the visible cap.
    let left_pad = (7.0 * s).min(avail_w * 0.25);
    let right_pad = (8.0 * s).min(avail_w * 0.25);
    let pad_b = (6.65 * s).min(rect.height() * 0.35);
    match placement {
        SteamOskActionPlacement::LeftModifier => {
            let max_x = (rect.right() - badge_reserve).max(rect.left());
            let clip = Rect::from_min_max(pos2(rect.left(), rect.top()), pos2(max_x, rect.bottom()));
            (pos2(rect.left() + left_pad, rect.bottom() - pad_b), Align2::LEFT_BOTTOM, clip)
        }
        SteamOskActionPlacement::RightModifier => {
            let min_x = (rect.left() + badge_reserve).min(rect.right());
            let clip = Rect::from_min_max(pos2(min_x, rect.top()), pos2(rect.right(), rect.bottom()));
            (pos2(rect.right() - right_pad, rect.bottom() - pad_b), Align2::RIGHT_BOTTOM, clip)
        }
        SteamOskActionPlacement::Spacebar => {
            let min_x = (rect.left() + badge_reserve).min(rect.right());
            let clip = Rect::from_min_max(pos2(min_x, rect.top()), rect.max);
            let half = (rect.center().x - min_x).min(rect.right() - rect.center().x);
            let anchor_x = if half > 4.0 * s { rect.center().x } else { clip.center().x };
            (pos2(anchor_x, rect.center().y - 0.7 * s), Align2::CENTER_CENTER, clip)
        }
        SteamOskActionPlacement::Centered => {
            let min_x = (rect.left() + badge_reserve).min(rect.right());
            let clip = Rect::from_min_max(pos2(min_x, rect.top()), rect.max);
            (clip.center(), Align2::CENTER_CENTER, clip)
        }
    }
}

/// Paint geometric SteamOS monochrome utility icons inside OSK bottom-row caps
/// (`Emoji`, `Globe`, `▲/◀`, `▼/▶`, `DismissKeyboard`) using pure vector shapes.
pub(crate) fn paint_steam_osk_utility_icon(
    p: &Painter,
    rect: Rect,
    icon: SteamOskUtilityIcon,
    ink: Color32,
    scale: f32,
) {
    if !rect.is_finite() || !rect.is_positive() {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 3.0) } else { 1.0 };
    use SteamOskUtilityIcon::*;
    // Two composite arrow faces; the owner registers exactly one cap per pair.
    // Shift-only uses the same cap geometry/identity, displaying just vertical.
    let pair = match icon {
        ArrowsUpLeft { shift_only } => Some((ArrowUp, ArrowLeft, shift_only)),
        ArrowsDownRight { shift_only } => Some((ArrowDown, ArrowRight, shift_only)),
        _ => None,
    };
    if let Some((up, horizontal, single)) = pair {
        if single {
            paint_steam_osk_utility_icon(p, rect, up, ink, s);
        } else {
            let top = Rect::from_min_max(rect.min, pos2(rect.right(), rect.center().y));
            let bottom = Rect::from_min_max(pos2(rect.left(), rect.center().y), rect.max);
            paint_steam_osk_utility_icon(p, top, up, ink, s);
            paint_steam_osk_utility_icon(p, bottom, horizontal, ink, s);
        }
        return;
    }
    // Exact source: steamui-snapshot/sp.js webpack 69385, named exports
    // Emoji, Globe, HideKeyboard, Karat{Up,Down,Left,Right} (viewBox 0 0 36 36,
    // fill-rule="evenodd"). Pure-Rust 4x4 AA rasterizer into white mask tinted
    // by actual cap ink so desktop & steam-ui-headless stay 100% identical.
    let (name, path_d) = match icon {
        SteamOskUtilityIcon::Emoji => ("Emoji", "M18 3C15.0333 3 12.1332 3.87973 9.66645 5.52796C7.19972 7.17618 5.27713 9.51886 4.14181 12.2597C3.0065 15.0006 2.70945 18.0166 3.28823 20.9264C3.86701 23.8361 5.29562 26.5088 7.3934 28.6066C9.49119 30.7044 12.1639 32.133 15.0737 32.7118C17.9834 33.2906 20.9994 32.9935 23.7403 31.8582C26.4811 30.7229 28.8238 28.8003 30.472 26.3336C32.1203 23.8668 33 20.9667 33 18C33 16.0302 32.612 14.0796 31.8582 12.2597C31.1044 10.4399 29.9995 8.78628 28.6066 7.3934C27.2137 6.00052 25.5601 4.89563 23.7403 4.14181C21.9204 3.38799 19.9698 3 18 3ZM9.00001 15C9.00001 14.4067 9.17595 13.8266 9.5056 13.3333C9.83524 12.8399 10.3038 12.4554 10.852 12.2284C11.4001 12.0013 12.0033 11.9419 12.5853 12.0576C13.1672 12.1734 13.7018 12.4591 14.1213 12.8787C14.5409 13.2982 14.8266 13.8328 14.9424 14.4147C15.0581 14.9967 14.9987 15.5999 14.7716 16.1481C14.5446 16.6962 14.1601 17.1648 13.6667 17.4944C13.1734 17.8241 12.5934 18 12 18C11.2044 18 10.4413 17.6839 9.87869 17.1213C9.31608 16.5587 9.00001 15.7956 9.00001 15ZM24 18C23.4067 18 22.8266 17.8241 22.3333 17.4944C21.8399 17.1648 21.4554 16.6962 21.2284 16.1481C21.0013 15.5999 20.9419 14.9967 21.0576 14.4147C21.1734 13.8328 21.4591 13.2982 21.8787 12.8787C22.2982 12.4591 22.8328 12.1734 23.4147 12.0576C23.9967 11.9419 24.5999 12.0013 25.1481 12.2284C25.6962 12.4554 26.1648 12.8399 26.4944 13.3333C26.8241 13.8266 27 14.4067 27 15C27 15.7956 26.6839 16.5587 26.1213 17.1213C25.5587 17.6839 24.7957 18 24 18ZM26.3149 23.6788C26.7672 22.8295 27 21.9193 27 21H18H9C9 21.9193 9.23279 22.8295 9.68508 23.6788C10.1374 24.5281 10.8003 25.2997 11.636 25.9497C12.4718 26.5998 13.4639 27.1154 14.5558 27.4672C15.6478 27.8189 16.8181 28 18 28C19.1819 28 20.3522 27.8189 21.4442 27.4672C22.5361 27.1154 23.5282 26.5998 24.364 25.9497C25.1997 25.2997 25.8626 24.5281 26.3149 23.6788Z"),
        SteamOskUtilityIcon::Globe => ("Globe", "M18 3C15.0333 3 12.1332 3.87973 9.66645 5.52796C7.19972 7.17618 5.27713 9.51886 4.14181 12.2597C3.0065 15.0006 2.70945 18.0166 3.28823 20.9264C3.86701 23.8361 5.29562 26.5088 7.3934 28.6066C9.49119 30.7044 12.1639 32.133 15.0737 32.7118C17.9834 33.2906 20.9994 32.9935 23.7403 31.8582C26.4811 30.7229 28.8238 28.8003 30.472 26.3336C32.1203 23.8668 33 20.9667 33 18C33 16.0302 32.612 14.0796 31.8582 12.2597C31.1044 10.4399 29.9995 8.78628 28.6066 7.3934C27.2137 6.00052 25.5601 4.89563 23.7403 4.14181C21.9204 3.38799 19.9698 3 18 3ZM28.82 16.1H24.35C24.2655 13.4171 23.8112 10.7587 23 8.2C24.5154 8.97652 25.8298 10.0942 26.8397 11.4651C27.8496 12.836 28.5275 14.4226 28.82 16.1ZM18.09 29H17.91C17.16 28.35 15.73 25.29 15.45 19.9H20.55C20.27 25.29 18.84 28.35 18.09 29ZM15.45 16.1C15.73 10.71 17.16 7.65 17.91 7H18.09C18.84 7.65 20.27 10.71 20.55 16.1H15.45ZM13 8.2C12.1752 10.7568 11.7075 13.4152 11.61 16.1H7.18001C7.47249 14.4226 8.15039 12.836 9.16033 11.4651C10.1703 10.0942 11.4847 8.97652 13 8.2ZM7.18001 19.9H11.65C11.7345 22.5829 12.1888 25.2413 13 27.8C11.4847 27.0235 10.1703 25.9058 9.16033 24.5349C8.15039 23.164 7.47249 21.5774 7.18001 19.9ZM23 27.8C23.8248 25.2432 24.2925 22.5848 24.39 19.9H28.86C28.5633 21.5812 27.8793 23.1703 26.8622 24.5415C25.8451 25.9126 24.5228 27.0282 23 27.8Z"),
        SteamOskUtilityIcon::DismissKeyboard => ("DismissKeyboard", "M2 6H34V23H2V6ZM5 10H7V12H5V10ZM7 14H5V16H7V14ZM5 18H7V20H5V18ZM11 10H9V12H11V10ZM9 14H11V16H9V14ZM15 10H13V12H15V10ZM13 14H15V16H13V14ZM27 18H9V20H27V18ZM17 10H19V12H17V10ZM19 14H17V16H19V14ZM21 10H23V12H21V10ZM27 10H25V12H27V10ZM29 10H31V12H29V10ZM23 14H21V16H23V14ZM25 14H27V16H25V14ZM31 14H29V16H31V14ZM29 18H31V20H29V18ZM18 32L23 27H13L18 32Z"),
        SteamOskUtilityIcon::ArrowUp => ("ArrowUp", "M26 21L18 13L10 21H26Z"),
        SteamOskUtilityIcon::ArrowDown => ("ArrowDown", "M26 15L18 23L10 15H26Z"),
        SteamOskUtilityIcon::ArrowLeft => ("ArrowLeft", "M21 10L13 18L21 26V10Z"),
        SteamOskUtilityIcon::ArrowRight => ("ArrowRight", "M15 10L23 18L15 26L15 10Z"),
        ArrowsUpLeft { .. } | ArrowsDownRight { .. } => unreachable!(),
    };
    let key = egui::Id::unique(("steam-osk-official-svg", name));
    let cached = p.ctx().data(|d| d.get_temp::<egui::TextureHandle>(key));
    let texture = if let Some(tex) = cached {
        tex
    } else {
        let image = rasterize_valve_svg_mask(path_d, 96);
        let tex = p.ctx().load_texture(name, image, egui::TextureOptions::LINEAR);
        p.ctx().data_mut(|d| d.insert_temp(key, tex.clone()));
        tex
    };
    let size = (24.0 * s).min(rect.height()).min(rect.width());
    if size > 0.0 {
        p.image(texture.id(), Rect::from_center_size(rect.center(), vec2(size,size)),
            Rect::from_min_max(pos2(0.0,0.0),pos2(1.0,1.0)), ink);
    }
}

fn parse_valve_svg_edges(d: &str) -> Vec<(f32, f32, f32, f32)> {
    let bytes = d.as_bytes();
    let mut i = 0usize;
    let skip_sep = |i: &mut usize| {
        while *i < bytes.len() && (bytes[*i].is_ascii_whitespace() || bytes[*i] == b',') {
            *i += 1;
        }
    };
    let next_num = |i: &mut usize| -> Option<f32> {
        skip_sep(i);
        let start = *i;
        if *i < bytes.len() && matches!(bytes[*i], b'+' | b'-') {
            *i += 1;
        }
        let mut saw_digit = false;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            saw_digit = true;
            *i += 1;
        }
        if *i < bytes.len() && bytes[*i] == b'.' {
            *i += 1;
            while *i < bytes.len() && bytes[*i].is_ascii_digit() {
                saw_digit = true;
                *i += 1;
            }
        }
        if !saw_digit {
            *i = start;
            return None;
        }
        d[start..*i].parse::<f32>().ok()
    };
    let mut edges = Vec::new();
    let mut push_edge = |x0: f32, y0: f32, x1: f32, y1: f32| {
        if (y1 - y0).abs() > 1e-6 {
            edges.push((x0, y0, x1, y1));
        }
    };
    let mut cmd = 0u8;
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    loop {
        skip_sep(&mut i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i].is_ascii_alphabetic() {
            cmd = bytes[i];
            i += 1;
        }
        match cmd {
            b'M' => {
                let (Some(x), Some(y)) = (next_num(&mut i), next_num(&mut i)) else { break };
                cx = x; cy = y; sx = x; sy = y;
                cmd = b'L';
            }
            b'L' => {
                let (Some(x), Some(y)) = (next_num(&mut i), next_num(&mut i)) else { break };
                push_edge(cx, cy, x, y);
                cx = x; cy = y;
            }
            b'H' => {
                let Some(x) = next_num(&mut i) else { break };
                push_edge(cx, cy, x, cy);
                cx = x;
            }
            b'V' => {
                let Some(y) = next_num(&mut i) else { break };
                push_edge(cx, cy, cx, y);
                cy = y;
            }
            b'C' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    next_num(&mut i), next_num(&mut i), next_num(&mut i),
                    next_num(&mut i), next_num(&mut i), next_num(&mut i),
                ) else { break };
                let (x0, y0) = (cx, cy);
                let (mut px, mut py) = (x0, y0);
                const STEPS: usize = 16;
                for step in 1..=STEPS {
                    let t = step as f32 / STEPS as f32;
                    let mt = 1.0 - t;
                    let nx = mt * mt * mt * x0 + 3.0 * mt * mt * t * x1 + 3.0 * mt * t * t * x2 + t * t * t * x3;
                    let ny = mt * mt * mt * y0 + 3.0 * mt * mt * t * y1 + 3.0 * mt * t * t * y2 + t * t * t * y3;
                    push_edge(px, py, nx, ny);
                    px = nx; py = ny;
                }
                cx = x3; cy = y3;
            }
            b'Z' | b'z' => {
                push_edge(cx, cy, sx, sy);
                cx = sx; cy = sy;
                cmd = 0;
            }
            _ => break,
        }
    }
    edges
}

fn rasterize_valve_svg_mask(path_d: &str, dim: usize) -> egui::ColorImage {
    let edges = parse_valve_svg_edges(path_d);
    let mut rgba = vec![0u8; dim * dim * 4];
    let scale = 36.0 / dim as f32;
    let mut row_edges = Vec::with_capacity(edges.len());
    for py in 0..dim {
        let y_lo = py as f32 * scale;
        let y_hi = (py + 1) as f32 * scale;
        row_edges.clear();
        for &(x0, y0, x1, y1) in &edges {
            if y0.min(y1) <= y_hi && y0.max(y1) >= y_lo {
                row_edges.push((x0, y0, x1, y1));
            }
        }
        if row_edges.is_empty() {
            continue;
        }
        for px in 0..dim {
            let mut hits = 0u32;
            for sy in 0..4 {
                let y = (py as f32 + (sy as f32 + 0.5) * 0.25) * scale;
                for sx in 0..4 {
                    let x = (px as f32 + (sx as f32 + 0.5) * 0.25) * scale;
                    let mut inside = false;
                    for &(x0, y0, x1, y1) in &row_edges {
                        if (y0 > y) != (y1 > y) && x < x0 + (y - y0) * (x1 - x0) / (y1 - y0) {
                            inside = !inside;
                        }
                    }
                    if inside {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let a = ((hits * 255 + 8) / 16) as u8;
                let off = (py * dim + px) * 4;
                rgba[off] = 255;
                rgba[off + 1] = 255;
                rgba[off + 2] = 255;
                rgba[off + 3] = a;
            }
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([dim, dim], &rgba)
}

/// Paint a monochrome Emoji category mark. The local text tab is not ChatFX.
fn paint_emoji_category_icon(
    p: &Painter,
    rect: Rect,
    idx: usize,
    ink: Color32,
    bg_hole: Color32,
    scale: f32,
) {
    let s = if scale.is_finite() && scale > 0.0 { scale.clamp(0.25, 3.0) } else { 1.0 };
    let c = pos2(rect.center().x, rect.center().y - 0.7 * s);
    let stroke = egui::Stroke::new((2.1 * s).max(1.4), ink);
    match idx {
        0 => {
            // Recent clock (thick outline circle centerline r = 8.2 CSS + 12/4:30 hands)
            let r = 8.2 * s;
            p.circle_stroke(c, r, egui::Stroke::new((2.2 * s).max(1.5), ink));
            let hstroke = egui::Stroke::new((2.1 * s).max(1.4), ink);
            p.line_segment([c, c + vec2(0.0, -4.8 * s)], hstroke);
            p.line_segment([c, c + vec2(3.4 * s, 2.8 * s)], hstroke);
        }
        1 => {
            // Steam Emoticon speech bubble with dark inner face + white eyes & smile
            let r = 9.6 * s;
            p.circle_filled(c, r, ink);
            p.add(egui::Shape::convex_polygon(
                vec![c + vec2(-6.5 * s, 4.5 * s), c + vec2(-9.5 * s, 9.6 * s), c + vec2(-1.5 * s, 7.8 * s)],
                ink, egui::Stroke::NONE,
            ));
            p.circle_filled(c, r * 0.56, bg_hole);
            p.circle_filled(c + vec2(-2.1 * s, -1.2 * s), 1.3 * s, ink);
            p.circle_filled(c + vec2(2.1 * s, -1.2 * s), 1.3 * s, ink);
            let mut mouth = vec![c + vec2(-2.9 * s, 0.8 * s), c + vec2(2.9 * s, 0.8 * s)];
            for i in 1..7 {
                let a = std::f32::consts::PI * (i as f32 / 7.0);
                mouth.push(c + vec2(a.cos() * 2.9 * s, 0.8 * s + a.sin() * 2.6 * s));
            }
            p.add(egui::Shape::convex_polygon(mouth, ink, egui::Stroke::NONE));
        }
        2 => {
            // Sticker rounded square with curved peeled bottom-right flap
            let sq = Rect::from_center_size(c, vec2(17.5 * s, 17.5 * s));
            p.rect_filled(sq, CornerRadius::same((3.5 * s) as u8), ink);
            let cut = Rect::from_min_max(pos2(c.x - 1.0 * s, c.y - 1.0 * s), sq.max);
            p.rect_filled(cut, CornerRadius::ZERO, bg_hole);
            // Peeled triangle flap: curved white outer fold with crisp diagonal edge
            p.add(egui::Shape::convex_polygon(
                vec![
                    pos2(c.x - 1.0 * s, sq.bottom()),
                    pos2(c.x - 1.0 * s, c.y - 1.0 * s),
                    pos2(sq.right(), c.y - 1.0 * s),
                ],
                ink, egui::Stroke::NONE,
            ));
            p.add(egui::Shape::convex_polygon(
                vec![
                    pos2(c.x + 1.1 * s, sq.bottom() - 2.6 * s),
                    pos2(c.x + 1.1 * s, c.y + 1.1 * s),
                    pos2(sq.right() - 2.6 * s, c.y + 1.1 * s),
                ],
                bg_hole, egui::Stroke::NONE,
            ));
        }
        EmojiPanelLayout::TEXT_SYMBOL_CATEGORY => {
            let label = p.layout_no_wrap(
                i18n::t!("Text symbols").to_owned(), FontId::proportional(12.0 * s), ink,
            );
            if label.size().x + 4.0 * s <= rect.width()
                && let Some(at) = anchored_ime_ink(rect, c, Align2::CENTER_CENTER, &label)
            {
                p.galley(at, label, ink);
            } else {
                // Narrow tabs still show a text mark, not an effect icon.
                let font = FontId::proportional((16.0 * s).max(5.0));
                if !paint_fitted_osk_line(p, rect, "Aa", font.clone(), ink) {
                    paint_fitted_osk_line(p, rect, "A", font, ink);
                }
            }
        }
        4 => {
            // Filled clock (recent Unicode emoji)
            let r = 9.6 * s;
            p.circle_filled(c, r, ink);
            let hstroke = egui::Stroke::new((2.5 * s).max(1.5), bg_hole);
            p.line_segment([c, c + vec2(0.0, -5.2 * s)], hstroke);
            p.line_segment([c, c + vec2(3.6 * s, 3.2 * s)], hstroke);
        }
        5 => {
            // Smiley face matching bottom-row Emoji glyph (filled D-mouth)
            paint_steam_osk_utility_icon(p, Rect::from_center_size(c, vec2(28.0 * s, 28.0 * s)), SteamOskUtilityIcon::Emoji, ink, s);
        }
        6 => {
            // Roller skate / boot facing left + 2 round wheels underneath
            // Upper ankle shaft (right side)
            p.rect_filled(
                Rect::from_min_max(c + vec2(0.0, -9.2 * s), c + vec2(8.2 * s, 3.2 * s)),
                CornerRadius::same((1.5 * s) as u8),
                ink,
            );
            // Rounded boot foot extending left
            p.rect_filled(
                Rect::from_min_max(c + vec2(-8.6 * s, -2.5 * s), c + vec2(8.2 * s, 4.0 * s)),
                CornerRadius::same((3.5 * s) as u8),
                ink,
            );
            // Smooth instep wedge connecting ankle to toe
            p.add(egui::Shape::convex_polygon(
                vec![c + vec2(-5.0 * s, -2.5 * s), c + vec2(0.2 * s, -6.0 * s), c + vec2(0.2 * s, -2.5 * s)],
                ink, egui::Stroke::NONE,
            ));
            // Two round wheels underneath
            p.circle_filled(c + vec2(-4.4 * s, 7.6 * s), 2.2 * s, ink);
            p.circle_filled(c + vec2(4.4 * s, 7.6 * s), 2.2 * s, ink);
        }
        7 => {
            // Animals / Bear head with ears, eyes, and dark snout circle with white T-nose
            p.circle_filled(c + vec2(-5.9 * s, -6.0 * s), 3.1 * s, ink);
            p.circle_filled(c + vec2(5.9 * s, -6.0 * s), 3.1 * s, ink);
            p.rect_filled(
                Rect::from_center_size(c + vec2(0.0, 0.8 * s), vec2(17.4 * s, 15.2 * s)),
                CornerRadius::same((6.8 * s) as u8),
                ink,
            );
            p.circle_filled(c + vec2(-3.5 * s, -1.6 * s), 1.4 * s, bg_hole);
            p.circle_filled(c + vec2(3.5 * s, -1.6 * s), 1.4 * s, bg_hole);
            let snout_c = c + vec2(0.0, 3.0 * s);
            p.circle_filled(snout_c, 4.0 * s, bg_hole);
            p.circle_filled(snout_c + vec2(0.0, -1.1 * s), 1.5 * s, ink);
            p.line_segment([snout_c + vec2(0.0, -0.2 * s), snout_c + vec2(0.0, 2.0 * s)], egui::Stroke::new((1.4 * s).max(1.0), ink));
            p.line_segment([snout_c + vec2(-1.7 * s, 1.9 * s), snout_c + vec2(1.7 * s, 1.9 * s)], egui::Stroke::new((1.3 * s).max(1.0), ink));
        }
        8 => {
            // Food / Quarter-circle watermelon wedge (top-left apex, curved bottom-right + separate outer rind arc)
            let apex = c + vec2(-8.2 * s, -8.5 * s);
            let r_flesh = 13.8 * s;
            let mut flesh = vec![apex];
            for i in 0..=12 {
                let a = std::f32::consts::FRAC_PI_2 * (i as f32 / 12.0);
                flesh.push(apex + vec2(a.cos() * r_flesh, a.sin() * r_flesh));
            }
            p.add(egui::Shape::convex_polygon(flesh, ink, egui::Stroke::NONE));
            p.circle_filled(apex + vec2(3.6 * s, 3.4 * s), 1.15 * s, bg_hole);
            p.circle_filled(apex + vec2(8.2 * s, 3.4 * s), 1.15 * s, bg_hole);
            p.circle_filled(apex + vec2(3.6 * s, 8.0 * s), 1.15 * s, bg_hole);
            let r_rind = 17.2 * s;
            let rind_pts: Vec<Pos2> = (0..=14).map(|i| {
                let a = std::f32::consts::FRAC_PI_2 * (i as f32 / 14.0);
                apex + vec2(a.cos() * r_rind, a.sin() * r_rind)
            }).collect();
            p.add(egui::Shape::line(rind_pts, egui::Stroke::new((2.5 * s).max(1.6), ink)));
        }
        9 => {
            // Travel / Map pin
            p.circle_filled(c + vec2(0.0, -2.5 * s), 6.8 * s, ink);
            p.add(egui::Shape::convex_polygon(
                vec![c + vec2(-5.8 * s, 0.2 * s), c + vec2(5.8 * s, 0.2 * s), c + vec2(0.0, 9.6 * s)],
                ink, egui::Stroke::NONE,
            ));
            p.circle_filled(c + vec2(0.0, -2.5 * s), 3.1 * s, bg_hole);
        }
        10 => {
            // Activities / Teardrop balloon + knot + S-curved string
            let bc = c + vec2(0.0, -3.2 * s);
            let mut oval = Vec::with_capacity(20);
            for i in 0..20 {
                let a = std::f32::consts::TAU * (i as f32 / 20.0);
                let rx = if a.sin() > 0.0 { 5.4 * s * (1.0 - 0.16 * a.sin()) } else { 5.7 * s };
                let ry = 6.7 * s;
                oval.push(bc + vec2(a.cos() * rx, a.sin() * ry));
            }
            p.add(egui::Shape::convex_polygon(oval, ink, egui::Stroke::NONE));
            p.add(egui::Shape::convex_polygon(
                vec![c + vec2(0.0, 3.0 * s), c + vec2(-2.2 * s, 5.2 * s), c + vec2(2.2 * s, 5.2 * s)],
                ink, egui::Stroke::NONE,
            ));
            let str_pts = vec![
                c + vec2(0.0, 5.0 * s),
                c + vec2(1.4 * s, 7.0 * s),
                c + vec2(-0.8 * s, 8.6 * s),
                c + vec2(1.6 * s, 10.2 * s),
            ];
            p.add(egui::Shape::line(str_pts, egui::Stroke::new((1.6 * s).max(1.2), ink)));
        }
        11 => {
            // Symbols (`&` bold matching 28px REF height)
            let fam = if p.fonts_mut(|f| f.families().contains(&FontFamily::Name("bold".into()))) {
                FontFamily::Name("bold".into())
            } else {
                FontFamily::Proportional
            };
            let font = FontId::new((25.0 * s).clamp(15.0, 34.0), fam);
            paint_ime_line(p, rect, c, Align2::CENTER_CENTER, "&", font, ink);
        }
        _ => {
            // Waving flag banner (no tall pole; 0.35 CSS overlap eliminates subpixel quad seams)
            let mut flag = Vec::with_capacity(22);
            let w = 9.4 * s;
            let h = 6.2 * s;
            for i in 0..=10 {
                let t = i as f32 / 10.0;
                let x = c.x - w + 2.0 * w * t;
                let wave = (t * std::f32::consts::TAU).sin() * 1.4 * s;
                flag.push(pos2(x, c.y - h - wave));
            }
            for i in (0..=10).rev() {
                let t = i as f32 / 10.0;
                let x = c.x - w + 2.0 * w * t;
                let wave = (t * std::f32::consts::TAU).sin() * 1.4 * s;
                flag.push(pos2(x, c.y + h - wave));
            }
            for i in 0..10 {
                let pad = if i + 1 < 10 { 0.35 * s } else { 0.0 };
                let tl = flag[i];
                let tr = pos2(flag[i + 1].x + pad, flag[i + 1].y);
                let br = pos2(flag[21 - (i + 1)].x + pad, flag[21 - (i + 1)].y);
                let bl = flag[21 - i];
                p.add(egui::Shape::convex_polygon(vec![tl, tr, br, bl], ink, egui::Stroke::NONE));
            }
            let _ = stroke;
        }
    }
}

/// Shift / Caps visual state for `TB-1d-3` OSK states 1 (One-Shot) and 2 (Lock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamOskShiftVisual {
    Idle,
    OneShot,
    Locked,
}

/// Resolved cap fill, text ink, bold flag and radius (`r = 0`) for SteamOS Shift/Caps states.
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
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CandidateBarLayout {
    pub bar_rect: Rect,
    pub preedit_rect: Rect,
    pub prev_btn: Rect,
    pub candidate_rects: Vec<Rect>,
    pub next_btn: Rect,
    pub page_rect: Rect,
    // The live rail measures and paints from one committed text-scale sample.
    // Keyboard geometry keeps its independent scale.
    text_factor: f32,
}

/// Lay out the `24 CSS` Chinese Pinyin candidate bar with preedit pill, `LB ‹` / `› RB`
/// pagination controls, `1..=5` candidate slots, and right page readout.
pub(crate) fn layout_candidate_bar(
    bar_rect: Rect,
    candidate_count: usize,
    scale: f32,
) -> CandidateBarLayout {
    layout_candidate_bar_core(bar_rect, candidate_count, scale, 0.0, 1.0)
}

fn layout_candidate_bar_core(
    bar_rect:Rect,candidate_count:usize,scale:f32,page_need:f32,text_factor:f32,
)->CandidateBarLayout {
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
            text_factor,
        };
    }
    let gap = (3.0 * s).min(bar_rect.width() * 0.02);
    // Every rail child owns the exact vertical endpoints of the measured
    // bar. In particular, do not subtract and re-add a width at the right
    // edge: fractional origins can reconstruct an endpoint one ULP outside.
    let rail_cell = |left: f32, right: f32| Rect::from_min_max(
        pos2(left, bar_rect.top()), pos2(right, bar_rect.bottom()));
    // The spelling cell's CSS minimum must not consume the entire rail at
    // high zoom / small viewports. Keep the normal reference proportions and
    // reserve width for every real candidate, arrow and current-page cell.
    let preedit_cap = (240.0 * s).min(bar_rect.width() * 0.24);
    let preedit_floor = (72.0 * s).min(preedit_cap);
    let preedit_w = (bar_rect.width() * 0.18).clamp(preedit_floor, preedit_cap);
    let nav_w = (36.0 * s).min(bar_rect.width() * 0.08);
    let reference_page_w=(56.0*s).min(bar_rect.width()*0.10);
    // Keep reference rail geometry unless the real current page counter
    // needs more room; even a narrow final-page counter gets distinct ink.
    let page_w=reference_page_w.max(page_need.min(bar_rect.width()*0.20));

    let mut x = bar_rect.left();
    let preedit_rect = rail_cell(x, (x + preedit_w).min(bar_rect.right()));
    x = (preedit_rect.right() + gap).min(bar_rect.right());

    let prev_btn = rail_cell(x, (x + nav_w).min(bar_rect.right()));
    x = (prev_btn.right() + gap).min(bar_rect.right());

    let page_left = (bar_rect.right() - page_w).max(x);
    let page_rect = rail_cell(page_left, bar_rect.right());
    let next_left = (page_rect.left() - gap - nav_w).max(x);
    let next_btn = rail_cell(next_left, (page_rect.left() - gap).max(next_left));

    let slots_right = (next_btn.left() - gap).max(x);
    let slots_w = (slots_right - x).max(0.0);
    let count = candidate_count.min(5);
    let mut candidate_rects = Vec::with_capacity(count);
    if count > 0 && slots_w > 0.0 {
        let slot_gap = gap.min(slots_w / (2.0 * count as f32));
        let slot_w = (slots_w - slot_gap * (count - 1) as f32) / count as f32;
        for i in 0..count {
            let left = (x + i as f32 * (slot_w + slot_gap)).min(slots_right);
            let right = if i + 1 == count { slots_right } else { (left + slot_w).min(slots_right) };
            candidate_rects.push(rail_cell(left, right));
        }
    }

    CandidateBarLayout {
        bar_rect,
        preedit_rect,
        prev_btn,
        candidate_rects,
        next_btn,
        page_rect,
        text_factor,
    }
}

fn ime_word_font(key_scale: f32, text_factor: f32) -> FontId {
    FontId::proportional((14.0 * key_scale).clamp(10.0, 20.0) * text_factor)
}

fn ime_number_font(key_scale: f32, text_factor: f32) -> FontId {
    FontId::proportional((11.0 * key_scale).clamp(8.5, 16.0) * text_factor)
}

fn ime_ordinal_width(key_scale: f32, text_factor: f32) -> f32 {
    16.0 * key_scale * text_factor
}

/// Actual live rail: use the same measured slots for paint and hit. Preserve
/// the equal reference geometry when all labels fit; distribute existing
/// candidate width to multi-character/long words rather than clipping a
/// word while a neighboring one has unused space.
pub(crate) fn layout_candidate_bar_measured(
    p: &Painter, bar: Rect, candidates: &[&str], page: usize, page_count: usize,
    scale: f32, text_factor: f32,
)->CandidateBarLayout {
    let s=if scale.is_finite()&&scale>0.0{scale.clamp(0.5,3.0)}else{1.0};
    if candidates.is_empty() || !bar.is_finite() || !bar.is_positive() {
        return layout_candidate_bar_core(bar, candidates.len(), s, 0.0, text_factor);
    }
    let measured=|text:&str,font:FontId|{
        let g=p.layout_no_wrap(text.to_owned(),font,Color32::PLACEHOLDER);
        g.size().x.max(g.mesh_bounds.width())
    };
    let page_need=if page_count>0 {
        measured(&format!("{page}/{page_count}"), ime_number_font(s, text_factor))
            + 6.0*s+2.0
    }else{0.0};
    let mut lay=layout_candidate_bar_core(bar, candidates.len(), s, page_need, text_factor);
    let count=lay.candidate_rects.len();
    if count<2{return lay;}
    let font = ime_word_font(s, text_factor);
    let wants:Vec<_>=candidates.iter().take(count).map(|word|
        measured(word,font.clone()) + (20.0 + 16.0 * (text_factor - 1.0)) * s).collect();
    if lay.candidate_rects.iter().zip(&wants).all(|(rect,w)|rect.width()>=*w){
        return lay;
    }
    let left=lay.candidate_rects[0].left();
    let right=lay.candidate_rects[count-1].right();
    let gap=(lay.candidate_rects[1].left()-lay.candidate_rects[0].right()).max(0.0);
    let available=(right-left-gap*(count-1)as f32).max(0.0);
    if available<=0.0{return lay;}
    let total=wants.iter().sum::<f32>();
    let floor=available/count as f32*0.30;
    let weighted=wants.iter().map(|w|(*w-floor).max(1.0)).sum::<f32>();
    let mut x=left;
    for (i,rect) in lay.candidate_rects.iter_mut().enumerate(){
        let width=if total<=available{
            wants[i]+(available-total)/count as f32
        }else{
            floor+(available-floor*count as f32)*((wants[i]-floor).max(1.0)/weighted)
        };
        let end=if i+1==count{right}else{(x+width).min(right)};
        *rect=Rect::from_min_max(pos2(x.min(right),bar.top()),pos2(end.max(x.min(right)),bar.bottom()));
        x=(end+gap).min(right);
    }
    lay
}

// A line box can be asymmetric (descenders, punctuation, fallback face).
// Keep its reference position if it fits, else translate only the actual
// ink back into the same cell before shrinking or eliding any text.
fn anchored_ime_ink(bounds: Rect, anchor: Pos2, align: Align2, galley: &Galley) -> Option<Pos2> {
    let at = align.anchor_size(anchor, galley.size()).min;
    let mesh = galley.mesh_bounds;
    let fits = |pos: Pos2| {
        let drawn = mesh.translate(pos.to_vec2());
        drawn.is_finite() && drawn.is_positive() && bounds.contains_rect(drawn)
    };
    if fits(at) { return Some(at); }
    if !mesh.is_finite() || !mesh.is_positive() || !bounds.is_finite() || !bounds.is_positive()
        || mesh.width() > bounds.width() || mesh.height() > bounds.height() {
        return None;
    }
    let lo = bounds.min - mesh.min.to_vec2();
    let hi = bounds.max - mesh.max.to_vec2();
    // Move just enough to retain left/right alignment as far as possible.
    // A re-add can be one ULP outside at fractional origins; the exact
    // contained centered placement is an independent final possibility.
    if lo.x <= hi.x && lo.y <= hi.y {
        let clamped = pos2(at.x.clamp(lo.x, hi.x), at.y.clamp(lo.y, hi.y));
        if fits(clamped) { return Some(clamped); }
    }
    let centered = bounds.center() - mesh.center().to_vec2();
    fits(centered).then_some(centered)
}

/// Fit IME ink to its cell, measuring the actual font mesh rather than
/// slicing the first or last stroke of the candidate or paging label.
fn paint_ime_line(
    p: &Painter,
    bounds: Rect,
    anchor: Pos2,
    align: Align2,
    label: &str,
    mut font: FontId,
    ink: Color32,
) {
    let clip = p.clip_rect().intersect(bounds);
    if !bounds.is_positive() || !clip.is_positive() || label.is_empty() {
        return;
    }
    let min_size = (font.size * 0.54).max(7.0).min(font.size);
    let paint_if_fits = |galley: Arc<Galley>| {
        if let Some(pos) = anchored_ime_ink(bounds, anchor, align, &galley) {
            p.with_clip_rect(clip).galley(pos, galley, ink);
            true
        } else {
            false
        }
    };
    loop {
        if paint_if_fits(p.layout_no_wrap(label.to_owned(), font.clone(), ink)) {
            return;
        }
        if font.size <= min_size {
            break;
        }
        font.size = (font.size * 0.86).max(min_size);
    }
    // Leave the text/IME model unchanged; elide truly long labels visually
    // rather than dropping them or painting partially clipped characters.
    let left = anchor.x - bounds.left();
    let right = bounds.right() - anchor.x;
    let width = if align == Align2::LEFT_CENTER {
        right
    } else if align == Align2::RIGHT_CENTER {
        left
    } else {
        2.0 * left.min(right)
    };
    if width > 2.0 {
        let try_elide = |size: f32, max_w: f32| {
            let mut f = font.clone();
            f.size = size;
            let mut job = egui::text::LayoutJob::simple(label.to_owned(), f, ink, max_w);
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('\u{2026}');
            paint_if_fits(p.layout_job(job))
        };
        if !try_elide(font.size, width - 1.0) {
            let floor = 5.0_f32.min(font.size);
            let mut size = font.size;
            while size > floor {
                size = (size * 0.84).max(floor);
                if paint_if_fits(p.layout_no_wrap(label.to_owned(), FontId::new(size, font.family.clone()), ink))
                    || try_elide(size, (width - 1.0).max(1.0))
                {
                    break;
                }
            }
        }
    }
}

/// Keep a complete candidate legible when a narrow rail has room for two rows.
/// The ordinal, selection, navigation and host hit cell remain independent.
fn paint_candidate_word(p: &Painter, bounds: Rect, label: &str, font: FontId, ink: Color32, larger_text: bool) {
    let clip = bounds.intersect(p.clip_rect());
    if !bounds.is_finite() || !bounds.is_positive() || !clip.is_positive() || label.is_empty() {
        return;
    }
    let anchor = bounds.center();
    let paint_if_fits = |galley: Arc<Galley>| {
        if let Some(at) = anchored_ime_ink(bounds, anchor, Align2::CENTER_CENTER, &galley) {
            p.with_clip_rect(clip).galley(at, galley, ink);
            true
        } else {
            false
        }
    };
    if paint_if_fits(p.layout_no_wrap(label.to_owned(), font.clone(), ink)) {
        return;
    }

    let mut wrapped_font = font.clone();
    let min_size = (font.size * 0.54).max(7.0).min(font.size);
    wrapped_font.size = (font.size * 0.86).max(min_size);
    if bounds.width() > 2.0 {
        loop {
            // Default epaint wrapping recognizes CJK break opportunities and
            // retains ordinary word boundaries when they fit.
            let mut job = egui::text::LayoutJob::simple(
                label.to_owned(), wrapped_font.clone(), ink, bounds.width() - 1.0,
            );
            job.wrap.max_rows = 2;
            let galley = p.layout_job(job);
            if !galley.elided && paint_if_fits(galley) {
                return;
            }
            if wrapped_font.size <= min_size {
                break;
            }
            wrapped_font.size = (wrapped_font.size * 0.86).max(min_size);
        }
        // At large T the relative fitting floor can itself be taller than
        // this unchanged key rail. Before eliding, prefer complete ink down
        // to the ordinary readable floor, including unbroken long tokens.
        let readable_floor = 7.0_f32.min(wrapped_font.size);
        while larger_text {
            if paint_if_fits(p.layout_no_wrap(label.to_owned(), wrapped_font.clone(), ink)) {
                return;
            }
            let mut job = egui::text::LayoutJob::simple(
                label.to_owned(), wrapped_font.clone(), ink, bounds.width() - 1.0,
            );
            job.wrap.max_rows = 2;
            job.wrap.break_anywhere = true;
            let galley = p.layout_job(job);
            if !galley.elided && paint_if_fits(galley) {
                return;
            }
            if wrapped_font.size <= readable_floor {
                break;
            }
            wrapped_font.size = (wrapped_font.size * 0.86).max(readable_floor);
        }
    }
    // Use measured single-line elision only when complete ink cannot fit.
    paint_ime_line(p, bounds, anchor, Align2::CENTER_CENTER, label, font, ink);
}

/// Fit unabridged ink inside one physical legend cell.
pub(super) fn paint_fitted_osk_line(
    p: &Painter, bounds: Rect, label: &str, mut font: FontId, ink: Color32,
) -> bool {
    let clip = bounds.intersect(p.clip_rect());
    if !bounds.is_positive() || !clip.is_positive() {
        return false;
    }
    let min_size = (font.size * 0.48).max(5.0).min(font.size);
    loop {
        let galley = p.layout_no_wrap(label.to_owned(), font.clone(), ink);
        if let Some(at) = anchored_ime_ink(bounds, bounds.center(), Align2::CENTER_CENTER, &galley) {
            p.with_clip_rect(clip).galley(at, galley, ink);
            return true;
        }
        if font.size <= min_size {
            return false;
        }
        font.size = (font.size * 0.82).max(min_size);
    }
}

/// Passive emoji/owned-asset status. Keep the ordinary single-line look
/// when it fits; a narrow grid has height for a localized wrapped notice.
/// Never change the actual grid, item or navigation ownership.
pub(super) fn paint_osk_notice(p: &Painter, bounds: Rect, label: &str, mut font: FontId, ink: Color32) {
    let clip = bounds.intersect(p.clip_rect());
    if !bounds.is_finite() || !bounds.is_positive() || !clip.is_positive() || label.is_empty() {
        return;
    }
    let anchor = bounds.center();
    let paint_if_fits = |galley: Arc<Galley>| {
        if let Some(at) = anchored_ime_ink(bounds, anchor, Align2::CENTER_CENTER, &galley) {
            p.with_clip_rect(clip).galley(at, galley, ink);
            true
        } else {
            false
        }
    };
    if paint_if_fits(p.layout_no_wrap(label.to_owned(), font.clone(), ink)) {
        return;
    }
    let min_size = (font.size * 0.70).max(9.0).min(font.size);
    let width = (bounds.width() - 2.0 * (font.size * 0.25).min(bounds.width() * 0.05)).max(1.0);
    loop {
        let mut job = egui::text::LayoutJob::simple(label.to_owned(), font.clone(), ink, width);
        job.wrap.break_anywhere = true;
        if paint_if_fits(p.layout_job(job)) { return; }
        if font.size <= min_size { break; }
        font.size = (font.size * 0.86).max(min_size);
    }
    // A very short passive sticker strip cannot fit multiple lines. Use the
    // same bounded single-line ink fallback, never draw beyond that strip.
    paint_ime_line(p, bounds, anchor, Align2::CENTER_CENTER, label, font, ink);
}

/// The single focused control in the currently registered candidate rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CandidateBarFocus {
    Previous,
    Word(usize),
    Next,
}

fn paint_preedit_tail(p: &Painter, bounds: Rect, raw: &str, font: FontId, scale: f32) {
    if !bounds.is_positive() || raw.is_empty() {
        return;
    }
    let ink = CANDIDATE_BANNER_YELLOW;
    let inset = (8.0 * scale).min(bounds.width() * 0.125);
    let anchor = pos2(bounds.left() + inset, bounds.center().y);
    let fits = |label: &str| {
        let galley = p.layout_no_wrap(label.to_owned(), font.clone(), ink);
        if let Some(at) = anchored_ime_ink(bounds, anchor, Align2::LEFT_CENTER, &galley) {
            p.with_clip_rect(bounds).galley(at, galley, ink);
            return true;
        }
        false
    };
    // Pinyin normalizes its raw buffer to ASCII letters and apostrophes.
    // Retain the previous fourteen-character budget, but remove only whole
    // characters from the leading edge when the actual ink needs less room.
    let start = raw.char_indices().rev().nth(13).map_or(0, |(at, _)| at);
    for (offset, _) in raw[start..].char_indices() {
        let at = start + offset;
        let suffix = &raw[at..];
        if (at == 0 && fits(suffix))
            || (at != 0 && fits(&format!("\u{2026}{suffix}")))
        {
            return;
        }
    }
    // An exceptionally tight cell still favors the active letter over the
    // omission marker. It never falls back to a left-prefix elision.
    if let Some((at, _)) = raw.char_indices().next_back() {
        paint_ime_line(p, bounds, anchor, Align2::LEFT_CENTER, &raw[at..], font, ink);
    }
}

fn paint_preedit_limit(p: &Painter, cell: Rect, label: &str, scale: f32) -> (Rect, Rect) {
    let font = FontId::proportional((10.0 * scale).clamp(8.0, 13.0));
    let ink = CANDIDATE_BANNER_YELLOW;
    let label_mesh = p.layout_no_wrap(label.to_owned(), font.clone(), ink);
    let available = cell.width() * 0.55;
    let full = label_mesh.mesh_bounds.width() + 8.0 * scale <= available;
    let width = if full {
        label_mesh.mesh_bounds.width() + 8.0 * scale
    } else {
        (16.0 * scale).min(available)
    };
    let seam = cell.right() - width;
    let gap = (3.0 * scale).min(cell.width() * 0.06);
    let spelling = Rect::from_min_max(cell.min, pos2(seam - gap, cell.bottom()));
    let badge = Rect::from_min_max(pos2(seam, cell.top()), cell.max);
    let bg = badge.shrink2(vec2(0.0, (3.0 * scale).min(badge.height() * 0.16)));
    p.with_clip_rect(badge).rect_filled(bg, CornerRadius::same(3), Color32::from_rgb(0x3b, 0x30, 0x16));
    paint_ime_line(p, badge, badge.center(), Align2::CENTER_CENTER,
        if full { label } else { "!" }, font, ink);
    (spelling, badge)
}

/// Paint the `24 CSS` Chinese Pinyin candidate bar (`#000000` fill, `r = 0`,
/// active candidate highlight `#1A9FFF`, focused `#FFFFFF`, `14 CSS` candidates,
/// pagination arrows and page counter).
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_candidate_bar<'a>(
    p: &Painter,
    layout: &CandidateBarLayout,
    status: CandidateBarStatus<'a>,
    candidates: &[&str],
    active_index: usize,
    focus: Option<CandidateBarFocus>,
    page: usize,
    page_count: usize,
    scale: f32,
) -> Option<(Rect, &'a str)> {
    if !layout.bar_rect.is_finite() || !layout.bar_rect.is_positive() {
        return None;
    }
    let clip = layout.bar_rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return None;
    }
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    let p = p.with_clip_rect(clip);
    p.rect_filled(layout.bar_rect, CornerRadius::ZERO, Color32::BLACK);

    let text_factor = layout.text_factor;
    let cand_font = ime_word_font(s, text_factor);
    let num_font = ime_number_font(s, text_factor);
    let muted = Color32::from_rgb(0x8b, 0x92, 0x9a);

    // Only an explicit idle status may use the entire strip. An unmatched
    // active spelling still needs its editable tail and any limit receipt.
    if let CandidateBarStatus::Banner(notice) = status {
        if !notice.is_empty() {
            let banner_family = if p.fonts_mut(|f| f.families().contains(&FontFamily::Name("bold".into()))) {
                FontFamily::Name("bold".into())
            } else {
                FontFamily::Proportional
            };
            // The 16 CSS reference uses different face metrics; the fitted
            // 15.8 CSS substitute keeps the measured advance and full ink.
            let banner_font = FontId::new((15.8 * s).clamp(11.0, 24.0), banner_family);
            paint_ime_line(
                &p,
                layout.bar_rect,
                layout.bar_rect.center() + vec2(0.9 * s, 0.0),
                Align2::CENTER_CENTER,
                notice,
                banner_font,
                CANDIDATE_BANNER_YELLOW,
            );
        }
        return None;
    }

    let unmatched = candidates.is_empty() && page_count == 0;
    let preedit_cell = if unmatched { layout.bar_rect } else { layout.preedit_rect };
    let mut limit_receipt = None;
    if let CandidateBarStatus::Editing { spelling, limit } = status
        && preedit_cell.is_positive()
    {
        let bounds = if let Some(label) = limit {
            let (spelling, badge) = paint_preedit_limit(&p, preedit_cell, label, s);
            let hit = badge.intersect(clip);
            if hit.is_positive() {
                limit_receipt = Some((hit, label));
            }
            spelling
        } else {
            preedit_cell
        };
        paint_preedit_tail(&p, bounds, spelling, cand_font.clone(), s);
    }
    if unmatched {
        return limit_receipt;
    }

    for (rect, label, enabled, target) in [
        (layout.prev_btn, "<", page > 1, CandidateBarFocus::Previous),
        (layout.next_btn, ">", page < page_count, CandidateBarFocus::Next),
    ] {
        if !rect.is_positive() {
            continue;
        }
        let ink = if enabled && focus == Some(target) {
            p.rect_filled(rect, CornerRadius::ZERO, Color32::WHITE);
            STEAM_OSK_DARK_INK
        } else if enabled {
            Color32::WHITE
        } else {
            Color32::from_rgb(0x67, 0x70, 0x7b)
        };
        paint_ime_line(&p, rect, rect.center(), Align2::CENTER_CENTER, label, ime_word_font(s, 1.0), ink);
    }

    for (idx, (rect, word)) in layout.candidate_rects.iter().zip(candidates.iter()).enumerate() {
        let slot_clip = rect.intersect(clip);
        if !slot_clip.is_positive() {
            continue;
        }
        let sp = p.with_clip_rect(slot_clip);
        let is_focused = focus == Some(CandidateBarFocus::Word(idx));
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
        let gutter = ime_ordinal_width(s, text_factor).min(rect.width() * 0.25);
        // A narrow, tall slot can still show both the number and the word.
        // Stack their ink only when the usual gutter cannot fit the smallest
        // digit; widening that gutter here can erase the neighboring word.
        // While the ink can reflow, the shared visual/hit cell cannot.
        let digit_floor = sp.layout_no_wrap(num.clone(),
            FontId::new(5.0_f32.min(num_font.size), num_font.family.clone()), num_fg)
            .mesh_bounds.width();
        let (number_rect, word_rect) = if gutter < digit_floor + 0.25 && rect.height() >= 24.0 {
            let split = rect.top() + rect.height() * 0.28;
            (Rect::from_min_max(rect.min, pos2(rect.right(), split)),
             Rect::from_min_max(pos2(rect.left(), split), rect.max))
        } else {
            let split = rect.left() + gutter;
            (Rect::from_min_max(rect.min, pos2(split, rect.bottom())),
             Rect::from_min_max(pos2(split, rect.top()), rect.max))
        };
        paint_ime_line(
            &sp,
            number_rect,
            number_rect.center(),
            Align2::CENTER_CENTER,
            &num,
            num_font.clone(),
            num_fg,
        );
        paint_candidate_word(&sp, word_rect, word, cand_font.clone(), fg, text_factor > 1.0);
    }

    if page_count > 0 && layout.page_rect.is_positive() {
        let inset = (6.0 * s).min(layout.page_rect.width() * 0.125);
        paint_ime_line(
            &p,
            layout.page_rect,
            pos2(layout.page_rect.right() - inset, layout.page_rect.center().y),
            Align2::RIGHT_CENTER,
            &format!("{page}/{page_count}"),
            num_font,
            muted,
        );
    }
    limit_receipt
}

/// Complete geometry of the `TB-1d-3` Emoji panel (`h = 230 CSS`, 12 category tabs,
/// 3-row grid, and 7-key bottom action row).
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
    /// The non-overlapping pitch cells for hit testing, centered on the ink.
    pub grid_slots: Vec<Rect>,
    pub bottom_row: [Rect; 7],
}

impl EmojiPanelLayout {
    /// Category identity shared by native item selection and standalone painting.
    pub(crate) const TEXT_SYMBOL_CATEGORY: usize = 3;
}

/// Compute exact `TB-1d-3` Emoji panel layout (`tb1d3.osk.emoji.layout.json`):
/// - Total panel height: `230 CSS` (`326.6 px` @ `1.42×`)
/// - Top category bar: `47 CSS` (`LB` `32×47` + 12 tabs `75.5×44` + `RB` `32×47`, `3 CSS` seam)
/// - Middle 3-row grid: `3 × 44 CSS` row pitch (`58 CSS` col pitch, `28×32 CSS` glyph box)
/// - Bottom action row: `47 CSS` (`ABC 105`, `Space 540`, `Backspace 150`, `Enter 150`, `Up/Left 105`, `Down/Right 105`, `Dismiss 105`, `h = 44 CSS`, `3 CSS` seam)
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
            grid_slots: Vec::new(),
            bottom_row: [Rect::NOTHING; 7],
        };
    }

    let pad_l = (1.0 * s).min(panel_rect.width() * 0.025);
    let pad_r = (3.0 * s).min(panel_rect.width() * 0.075);
    let pad_t = (3.0 * s).min(panel_rect.height() * 0.075);
    let pad_b = (1.0 * s).min(panel_rect.height() * 0.025);
    let inner_left = panel_rect.left() + pad_l;
    let inner_w = (panel_rect.width() - pad_l - pad_r).max(0.0);
    let gap = (EMOJI_CATEGORY_TAB_GAP_CSS * s).min(inner_w / 28.0);

    let cat_bar_h = (EMOJI_CATEGORY_BAR_HEIGHT_CSS * s).min(panel_rect.height() * 0.30);
    let category_bar = Rect::from_min_size(pos2(inner_left, panel_rect.top() + pad_t), vec2(inner_w, cat_bar_h));
    let bumper_w = (EMOJI_CATEGORY_BUMPER_W_CSS * s).min(inner_w * 0.08);
    let bumper_inset = (10.7 * s).min(inner_w * 0.03);
    let lb_rect = Rect::from_min_size(pos2(inner_left + bumper_inset, category_bar.top()), vec2(bumper_w, cat_bar_h));
    let rb_rect = Rect::from_min_size(
        pos2((inner_left + inner_w - (9.3 * s).min(inner_w * 0.03) - bumper_w).max(lb_rect.right()), category_bar.top()),
        vec2(bumper_w, cat_bar_h),
    );

    // 13 category tabs + 1 black separator slot after index 3 (matching tb1d3.osk.emoji.png:
    // 14 slots at 78.28 CSS pitch = 75.5 CSS cap + 2.78 CSS seam, centered on shell).
    let total_slots = EMOJI_CATEGORY_COUNT + 1;
    let tabs_avail_left = lb_rect.right() + (16.0 * s).min(inner_w * 0.03);
    let tabs_avail_right = (rb_rect.left() - (16.0 * s).min(inner_w * 0.03)).max(tabs_avail_left);
    let tabs_avail_w = (tabs_avail_right - tabs_avail_left).max(0.0);
    // The fixed seams themselves can exceed a compressed category band.
    // Fit them before allocating cap widths; all current tabs and the
    // separator remain inside the same band as their hit geometry.
    let slot_gap = (2.78 * s).min(tabs_avail_w / (2.0 * (total_slots - 1) as f32));
    let ideal_slot_w = EMOJI_CATEGORY_TAB_W_CSS * s;
    let total_gap = slot_gap * (total_slots - 1) as f32;
    let slot_w = ideal_slot_w.min(((tabs_avail_w - total_gap) / total_slots as f32).max(0.0));
    let used_w = slot_w * total_slots as f32 + total_gap;
    let centered_x = panel_rect.center().x - used_w * 0.5;
    let start_x = centered_x.clamp(tabs_avail_left, (tabs_avail_right - used_w).max(tabs_avail_left));
    let tab_y = category_bar.top() + (1.75 * s).min(category_bar.height() * 0.1);
    let tab_h = (EMOJI_CATEGORY_TAB_H_CSS * s).min((category_bar.bottom() - tab_y).max(0.0));

    let mut category_tabs = [Rect::NOTHING; EMOJI_CATEGORY_COUNT];
    let mut separator_slot = Rect::NOTHING;
    let mut cat_i = 0usize;
    for slot_idx in 0..total_slots {
        let sx = start_x + slot_idx as f32 * (slot_w + slot_gap);
        // At fractional 150% origins the reconstructed last edge can be
        // one ULP past its allocated band. Clamp inward without widening
        // an adjacent category or its actual hit rectangle.
        let r = Rect::from_min_max(pos2(sx, tab_y), pos2(
            (sx + slot_w).min(tabs_avail_right),
            (tab_y + tab_h).min(category_bar.bottom())));
        if slot_idx == 4 {
            separator_slot = r;
        } else if cat_i < EMOJI_CATEGORY_COUNT {
            category_tabs[cat_i] = r;
            cat_i += 1;
        }
    }

    // Bottom 7-key action row (`h = 47 CSS`, caps `h = 44 CSS`, aligned flush above 2.25 CSS bottom seam).
    let bot_row_h = (EMOJI_CATEGORY_BAR_HEIGHT_CSS * s).min(panel_rect.height() * 0.30);
    let bot_top = (panel_rect.bottom() - pad_b - bot_row_h).max(category_bar.bottom());
    let cap_h = (EMOJI_CATEGORY_TAB_H_CSS * s)
        .min(bot_row_h - (2.0 * s).min(bot_row_h * 0.15));
    let cap_y = (panel_rect.bottom() - (2.25 * s).min(bot_row_h * 0.12) - cap_h).max(bot_top);
    let raw_weights: [f32; 7] = [105.0, 540.0, 150.0, 150.0, 105.0, 105.0, 105.0];
    let sum_w: f32 = raw_weights.iter().sum();
    let bot_left = inner_left + (3.0 * s).min(inner_w * 0.06);
    let bot_w = (inner_w - (3.5 * s).min(inner_w * 0.07)).max(0.0);
    let gap = gap.min(bot_w / 12.0);
    let bot_avail = (bot_w - gap * 6.0).max(0.0);
    let mut widths = raw_weights.map(|w| bot_avail * (w / sum_w));
    // Preserve the reference widths at normal sizes. Under pressure, give
    // each existing action (including the two pagers and dismiss) a square
    // target when possible; only take the deficit from wider neighboring caps.
    let floor = (EMOJI_CATEGORY_TAB_H_CSS * s).min(bot_avail / widths.len() as f32);
    let deficit: f32 = widths.iter().map(|&w| (floor - w).max(0.0)).sum();
    if deficit > 0.0 {
        let surplus: f32 = widths.iter().map(|&w| (w - floor).max(0.0)).sum();
        let keep = 1.0 - deficit / surplus.max(deficit);
        for w in &mut widths {
            *w = floor + (*w - floor).max(0.0) * keep;
        }
    }
    let bot_right = (bot_left + bot_w).min(panel_rect.right());
    let mut bx = bot_left;
    let mut bottom_row = [Rect::NOTHING; 7];
    for (i, w) in widths.into_iter().enumerate() {
        let right = if i + 1 == bottom_row.len() {
            bot_right
        } else {
            (bx + w).min(bot_right)
        };
        bottom_row[i] = Rect::from_min_max(
            pos2(bx, cap_y),
            pos2(right, (cap_y + cap_h).min(panel_rect.bottom())),
        );
        bx = (right + gap).min(bot_right);
    }

    // Middle 3-row Emoji grid (`pitch_y = 44 CSS`, `pitch_x = 58 CSS` or evenly fitted for `cols`).
    let grid_top = category_bar.bottom();
    let grid_bottom = bot_top.max(grid_top);
    let grid_rect = Rect::from_min_max(pos2(inner_left, grid_top), pos2(inner_left + inner_w, grid_bottom));
    let cols = cols.clamp(1, 22);
    let mut grid_cells = Vec::with_capacity(EMOJI_GRID_ROWS * cols);
    let mut grid_slots = Vec::with_capacity(EMOJI_GRID_ROWS * cols);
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
        // 58/28 CSS gives the calibrated 15 CSS inset. Center within
        // the actual column, including when a narrow viewport reduces pitch.
        let pad_x = ((col_pitch - cell_w) * 0.5).max(0.0);
        let pad_y = ((row_pitch - cell_h) * 0.5).max(0.0);
        for r in 0..EMOJI_GRID_ROWS {
            for c in 0..cols {
                let edge = |col: usize, row: usize| pos2(
                    grid_rect.left() + col as f32 * col_pitch,
                    grid_rect.top() + row as f32 * row_pitch,
                );
                let slot = Rect::from_min_max(edge(c, r), edge(c + 1, r + 1)).intersect(grid_rect);
                // Derive ink from the exact shared slot and clip only inward.
                // Equal-width cells can otherwise re-add width one ULP beyond
                // the registered slot at a non-integral origin.
                let ink = Rect::from_min_size(
                    pos2(slot.left() + pad_x, slot.top() + pad_y),
                    vec2(cell_w, cell_h),
                ).intersect(slot);
                grid_cells.push(ink);
                grid_slots.push(slot);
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
        grid_slots,
        bottom_row,
    }
}

/// Paint the `TB-1d-3` Emoji panel shell (`#23262E`), `LB`/`RB` bumper pills,
/// 12 category tabs (`#3D4450` active, `#0E141B` idle, `#000000` divider, `#FFFFFF` focused).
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

    // Bumper badges (`LB` / `RB`: SteamOS angled shoulder-button capsules aligned with tabs)
    let bumper_family = if p.fonts_mut(|f| f.families().contains(&FontFamily::Name("bold".into()))) {
        FontFamily::Name("bold".into())
    } else {
        FontFamily::Proportional
    };
    let bumper_font = FontId::new((11.5 * s).clamp(9.0, 16.0), bumper_family);
    let tab_cy = layout.category_tabs[0].center().y;
    for (rect, text, is_left) in [(layout.lb_rect, "LB", true), (layout.rb_rect, "RB", false)] {
        if rect.is_positive() {
            let cy = if tab_cy.is_finite() && tab_cy > 0.0 { tab_cy } else { rect.center().y };
            let pill = Rect::from_center_size(
                pos2(rect.center().x, cy),
                vec2((31.2 * s).min(rect.width()), (19.5 * s).min(rect.height())),
            );
            let r_big = (11.5 * s).clamp(4.0, 22.0) as u8;
            let r_small = (6.0 * s).clamp(3.0, 12.0) as u8;
            let cr = if is_left {
                CornerRadius { nw: r_big, ne: r_small, sw: r_small, se: r_small }
            } else {
                CornerRadius { nw: r_small, ne: r_big, sw: r_small, se: r_small }
            };
            p.rect_filled(pill, cr, Color32::WHITE);
            paint_ime_line(&p, pill, pill.center(), Align2::CENTER_CENTER, text,
                bumper_font.clone(), STEAM_OSK_DARK_INK);
        }
    }

    if layout.separator_slot.is_positive() {
        p.rect_filled(layout.separator_slot, CornerRadius::ZERO, EMOJI_TAB_SEPARATOR_BG);
    }

    for (idx, &tab_rect) in layout.category_tabs.iter().enumerate() {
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
        let icon_s = s.min(tab_rect.width().min(tab_rect.height()) / 24.0);
        let icon_clip = clip.intersect(tab_rect);
        if icon_s >= 0.25 && icon_clip.is_positive() {
            paint_emoji_category_icon(&p.with_clip_rect(icon_clip), tab_rect, idx, ink, fill, icon_s);
        }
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
    let mesh = galley.mesh_bounds;
    let fits = |at: Pos2| {
        let ink = mesh.translate(at.to_vec2());
        ink.is_finite() && ink.is_positive() && rect.contains_rect(ink)
    };
    if fits(pos) {
        return Some((pos, galley));
    }
    // Keep the ordinary line-box alignment when it is valid. A narrow
    // symbol or emoji key can contain the true glyph mesh even when that
    // alignment overhangs a side or the descender edge. Recenter only that
    // measured ink, and still demand exact containment in the same cap.
    if !mesh.is_finite() || !mesh.is_positive()
        || mesh.width() > rect.width() || mesh.height() > rect.height()
    {
        return None;
    }
    let at = rect.center() - mesh.center().to_vec2();
    fits(at).then_some((at, galley))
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
    paint_label_with_compact(p, rect, glyph, fallback, None, scale, ink, fallback_family);
}

// When an explicitly named, locally authored emoji variant cannot fit its
// full name, a distinct short text label is still honest ink, not an invented
// pictograph. Use only its real measured galley and the same exact cap clip.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_label_with_compact(
    p: &Painter, rect: Rect, glyph: &str, fallback: Option<&str>, compact: Option<&str>,
    scale: f32, ink: Color32, fallback_family: FontFamily,
) {
    if !rect.is_finite() { return; }
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() { return; }
    let fitted = label_layout(p, rect, glyph, fallback, scale, ink, fallback_family.clone())
        .or_else(|| compact.and_then(|name| {
            let primary = FontFamily::Proportional;
            let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let size = (14.0 * s).clamp(9.0, 18.0);
            // The full name path keeps its readability floor. Only an
            // explicit, short identity code may use smaller measured ink:
            // a narrow cap must not become indistinguishable from a blank.
            std::iter::once(&fallback_family)
                .chain((fallback_family != primary).then_some(&primary))
                .find_map(|family| {
                    [size, 9.0, 7.0, 6.0].into_iter().find_map(|size| {
                        has_complete_glyphs(p, family, size, name)
                            .then(|| p.layout_no_wrap(name.to_owned(), FontId::new(size, family.clone()), ink))
                            .and_then(|galley| centered_ink(rect, galley))
                    })
                })
        }));
    if let Some((at, galley)) = fitted {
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
    fn w53_emoji_tint_real_paint_tracks_docked_cells_and_clears_between_opens() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(700.0, 540.0));
        let cases = [(1.0, 420.0), (1.42, 232.87997), (1.5, 280.0)];
        for (scale, width) in cases {
            let clip = Rect::from_min_size(pos2(20.01, 21.37), vec2(width, 440.0));
            for (top, left, selected) in [(true, true, 1), (false, false, 5)] {
                let x = if left { clip.left() } else { clip.right() - 28.0 };
                let y = if top { clip.top() } else { clip.bottom() - 28.0 };
                let anchor = Rect::from_min_size(pos2(x, y), vec2(28.0, 28.0));
                let layout = layout_emoji_tint_popup(anchor, clip, scale).unwrap();
                if top {
                    assert!(layout.panel.top() > anchor.bottom());
                } else {
                    assert!(layout.panel.bottom() < anchor.top());
                }
                assert!(clip.contains_rect(layout.panel));
                let colors = |i| if i == selected {
                    (Color32::WHITE, STEAM_OSK_DARK_INK)
                } else {
                    (STEAM_OSK_DARK_INK, Color32::WHITE)
                };
                for open in [true, false] {
                    let mut input = egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    };
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                        .native_pixels_per_point = Some(scale);
                    let mut out = ctx.run_ui(input, |ui| {
                        if !open { return; }
                        let p = ui.painter().with_clip_rect(clip);
                        paint_emoji_tint_popup(&p, &layout, selected, scale);
                        for (i, pill) in layout.pills.iter().enumerate().skip(1) {
                            let name = format!("{}{i}", i18n::tr_for_language(
                                i18n::Lang::SimplifiedChinese, "Wave",
                            ));
                            let compact = format!("W{i}");
                            paint_label_with_compact(
                                &p, pill.shrink2(vec2(3.0 * scale, 5.0 * scale)),
                                "", Some(&name), Some(&compact), scale, colors(i).1,
                                FontFamily::Proportional,
                            );
                        }
                    });
                    textures.with_frame(&mut out, |frame, output| {
                        let faces = output.shapes.iter().filter_map(|clipped| {
                            if let egui::Shape::Rect(face) = &clipped.shape {
                                Some((clipped.clip_rect, face.rect, face.fill))
                            } else {
                                None
                            }
                        }).collect::<Vec<_>>();
                        if !open {
                            assert!(!faces.iter().any(|&(_, rect, _)| {
                                rect == layout.panel || layout.pills.contains(&rect)
                            }));
                            return;
                        }
                        assert_eq!(faces.len(), 7);
                        assert_eq!(faces[0], (clip, layout.panel, STEAM_OSK_SHELL_BG));
                        let mesh = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                        for (i, pill) in layout.pills.iter().enumerate() {
                            let (fill, ink) = colors(i);
                            assert_eq!(faces[i + 1], (clip, *pill, fill));
                            assert!(mesh.iter().any(|p| {
                                p.clip_rect == clip
                                    && matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                                        if m.vertices.iter().any(|v| v.color == fill && pill.contains(v.pos)))
                            }), "choice {i} has no tessellated face at {scale}");
                            if i == 0 { continue; }
                            let label = format!("W{i}");
                            let inner = pill.shrink2(vec2(3.0 * scale, 5.0 * scale));
                            assert!(output.shapes.iter().any(|clipped| {
                                matches!(&clipped.shape, egui::Shape::Text(t)
                                    if clipped.clip_rect == inner && t.galley.text() == label
                                        && t.fallback_color == ink
                                        && inner.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))
                            }), "choice {i} lost its distinct, contrasting ink at {scale}");
                            assert!(mesh.iter().any(|p| {
                                p.clip_rect == inner
                                    && matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                                        if frame.image(m.texture_id).is_some()
                                            && m.vertices.iter().any(|v| v.color == ink && inner.contains(v.pos)))
                            }), "choice {i} has no real glyph mesh at {scale}");
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn w52_distinct_wave_fallback_ink_fits_the_same_narrow_cap() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut expected = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (i, name) in ["W1", "W2", "W3", "W4", "W5"].into_iter().enumerate() {
                let rect = Rect::from_min_size(pos2(10.0 + i as f32 * 30.0,10.0),vec2(25.0,28.0));
                paint_label_with_compact(ui.painter(),rect,"",Some("Long skin tone name"),Some(name),
                    1.5,Color32::WHITE,FontFamily::Proportional);
                expected.push((name,rect));
            }
        });
        textures.finish(&mut out);
        for (name,rect) in expected {
            assert!(out.shapes.iter().any(|shape| {
                let egui::Shape::Text(text)=&shape.shape else { return false };
                text.galley.job.text==name && shape.clip_rect==rect
                    && rect.contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2()))
            }),"distinct real text fallback must stay inside its own cap");
        }
    }

    #[test]
    fn real_extra_keys_select_visible_ink_and_same_scalar_name() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        textures.finish(&mut out);
    }

    #[test]
    fn extra_cap_uses_original_ink_from_a_registered_alternate_face() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        textures.finish(&mut frame);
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
        let mut textures = crate::test_textures::FrameTextures::default();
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
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == "\u{1f642}" && t.galley.rows[0].row.glyphs[0].is_color)));
    }

    #[test]
    fn clipped_cap_paints_only_inside_existing_painter_clip() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        textures.finish(&mut frame);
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
        assert!((layout.bar_rect.height() - CANDIDATE_BAR_HEIGHT_CSS).abs() < 1e-3);
        assert_eq!(layout.candidate_rects.len(), 5);
        assert!(layout.preedit_rect.right() < layout.prev_btn.left());
        assert!(layout.prev_btn.right() < layout.candidate_rects[0].left());
        assert!(layout.candidate_rects[4].right() < layout.next_btn.left());
        assert!(layout.next_btn.right() < layout.page_rect.left());
        for pair in layout.candidate_rects.windows(2) {
            assert!((pair[1].left() - pair[0].right() - 3.0).abs() < 1e-2);
        }

        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5))), ..Default::default() }, |ui| {
            paint_candidate_bar(ui.painter(), &layout, CandidateBarStatus::Editing { spelling: "ni", limit: None }, &["A", "B", "C", "D", "E"], 0, Some(CandidateBarFocus::Word(2)), 2, 4, 1.0);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.candidate_rects[0] && r.fill == STEAM_OSK_ACCENT_BLUE && r.corner_radius == CornerRadius::ZERO)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.candidate_rects[2] && r.fill == Color32::WHITE && r.corner_radius == CornerRadius::ZERO)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "2/4")));
    }

    #[test]
    fn w52_measured_candidate_long_word_and_final_page_keep_complete_ink_and_hits() {
        let ctx=text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(960.0,600.0));

        // One Context and fixed keyboard geometry/DPR: only T changes.
        let wide = Rect::from_min_size(pos2(12.35, 30.25), vec2(680.0, 24.0));
        let mut prior: Option<[egui::Vec2; 5]> = None;
        for text_factor in [1.0, 1.5] {
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.42);
            let mut painted = None;
            let mut out = ctx.run_ui(raw, |ui| {
                let p = ui.painter();
                let words = ["Sun"];
                let layout = layout_candidate_bar_measured(p, wide, &words, 18, 18, 1.0, text_factor);
                paint_candidate_bar(p, &layout, CandidateBarStatus::Editing { spelling: "shi", limit: None },
                    &words, 0, None, 18, 18, 1.0);
                painted = Some(layout);
            });
            textures.finish(&mut out);
            let layout = painted.unwrap();
            assert_eq!(layout.bar_rect, wide);
            let metrics = [
                ("shi", layout.preedit_rect), ("1", layout.candidate_rects[0]),
                ("Sun", layout.candidate_rects[0]), ("18/18", layout.page_rect),
                ("<", layout.prev_btn),
            ].map(|(label, cell)| {
                out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == label && !t.galley.elided => {
                        let mesh = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                        (cell.contains_rect(mesh) && shape.clip_rect.contains_rect(mesh)).then_some(mesh.size())
                    }
                    _ => None,
                }).unwrap_or_else(|| panic!("whole {label} at T={text_factor}"))
            });
            if let Some(before) = prior {
                for (a, b) in metrics[..4].iter().zip(&before[..4]) {
                    assert!(a.x > b.x && a.y > b.y, "IME glyph must grow at fixed keyboard geometry");
                }
                assert_eq!(metrics[4], before[4], "arrow ink keeps keyboard scale");
            }
            prior = Some(metrics);
        }

        for s in [0.85,1.5] {
            let bar=Rect::from_min_size(pos2(12.35,30.25),vec2(680.0,24.0*s));
            let words=["A","B","C","D","SyntheticLongMultisyllable"];
            let last=["SyntheticLongMultisyllable"];
            let narrow = Rect::from_min_size(bar.min, vec2(330.0, bar.height()));
            for (labels, bar, text_factor) in [
                (&words[..], bar, 1.0), (&last[..], bar, 1.0), (&last[..], narrow, 1.5),
            ] {
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    let lay=layout_candidate_bar_measured(ui.painter(),bar,labels,18,18,s,text_factor);
                    assert_eq!(lay.candidate_rects.len(),labels.len());
                    assert_eq!(lay.page_rect.right(),bar.right());
                    let mut cells=vec![lay.preedit_rect,lay.prev_btn];
                    cells.extend_from_slice(&lay.candidate_rects);
                    cells.extend([lay.next_btn,lay.page_rect]);
                    for (i,cell)in cells.iter().enumerate(){
                        assert!(cell.is_positive()&&bar.contains_rect(*cell));
                        assert!(!cells[i+1..].iter().any(|o|cell.intersect(*o).is_positive()));
                    }
                    if labels.len()>1 {
                        assert!(lay.candidate_rects[4].width()>lay.candidate_rects[0].width());
                    }
                    paint_candidate_bar(ui.painter(),&lay,CandidateBarStatus::Editing { spelling: "shi", limit: None },labels,0,
                        Some(CandidateBarFocus::Word(labels.len()-1)),18,18,s);
                });
                textures.finish(&mut out);
                for wanted in labels.iter().copied().chain(std::iter::once("18/18")){
                    assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(t)
                        if t.galley.text()==wanted&&!t.galley.elided
                            && shape.clip_rect.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))),
                        "full label {wanted} at {s}");
                }
            }
        }
    }

    #[test]
    fn w52_search_osk_candidate_wrap_keeps_selection_ordinal_and_complete_ink() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(950.0, 640.0));
        // Use a bundled deterministic face, not a device-dependent CJK font.
        let word = "WWWWWWWW WWWWWWWW";
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for y in [13.37, 528.25] {
                let mut expected = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    let p = ui.painter();
                    let nominal = (14.0 * s).clamp(10.0, 20.0);
                    let min_size = (nominal * 0.54).max(7.0);
                    let minimum = p.layout_no_wrap(word.to_owned(), FontId::proportional(min_size),
                        Color32::WHITE);
                    let column = minimum.mesh_bounds.width() * 0.62;
                    let gutter = 16.0 * s;
                    let layout = |w| {
                        let bar = Rect::from_min_size(pos2(11.23, y), vec2(w, 28.0 * s));
                        layout_candidate_bar_measured(p, bar, &[word], 2, 5, s, 1.0)
                    };
                    // Exercise the same layout used for host hit registration,
                    // narrowing its viewport until only a two-line word fits.
                    let (mut lo, mut hi) = (90.0, 640.0);
                    for _ in 0..20 {
                        let mid = (lo + hi) * 0.5;
                        if layout(mid).candidate_rects[0].width() < column + gutter {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                    let lay = layout(hi);
                    let slot = lay.candidate_rects[0];
                    let ordinal = Rect::from_min_max(
                        slot.min, pos2(slot.left() + gutter.min(slot.width() * 0.25), slot.bottom()),
                    );
                    let label = Rect::from_min_max(pos2(ordinal.right(), slot.top()), slot.max);
                    assert!(minimum.mesh_bounds.width() > label.width());
                    for other in [lay.preedit_rect, lay.prev_btn, lay.next_btn, lay.page_rect] {
                        assert!(!slot.intersect(other).is_positive());
                    }
                    paint_candidate_bar(p, &lay,
                        CandidateBarStatus::Editing { spelling: "longspellingtailz", limit: Some("Pinyin limit reached") },
                        &[word], 0, Some(CandidateBarFocus::Word(0)), 2, 5, s);
                    expected = Some((slot, ordinal, label));
                });
                textures.finish(&mut out);
                let (slot, ordinal, label) = expected.expect("painted candidate");
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                    if r.rect == slot && r.fill == Color32::WHITE)));
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.text() == "1" && s.clip_rect == ordinal)));
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.text() == word && !t.galley.elided && t.galley.rows.len() == 2
                        && s.clip_rect == label
                        && label.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))),
                    "both complete lines must fit the original word cell at {s}x and y={y}");
            }
        }
    }

    #[test]
    fn w52_search_osk_emoji_narrow_footer_reserves_original_pagers_and_dismiss_hits() {
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for y in [13.37, 460.27] {
                for width in [260.0, 430.0, 1284.0] {
                    let panel = Rect::from_min_size(pos2(11.23, y), vec2(width, 126.75));
                    let layout = layout_emoji_panel(panel, 16, s);
                    let row = layout.bottom_row;
                    let total: f32 = row.iter().map(|rect| rect.width()).sum();
                    let expected = (44.0 * s).min(total / row.len() as f32);
                    for (i, rect) in row.iter().enumerate() {
                        assert!(rect.is_positive() && panel.contains_rect(*rect));
                        assert!(rect.width() + 0.001 >= expected, "action {i} fell below {expected}");
                        assert!(layout.grid_rect.bottom() <= rect.top());
                        assert!(row[i + 1..].iter().all(|other| !rect.intersect(*other).is_positive()));
                    }
                    assert!(row[0].left() < row[4].left());
                    assert!(row[4].left() < row[5].left() && row[5].left() < row[6].left());
                    if width == 1284.0 {
                        assert!((row[1].width() / row[2].width() - 3.6).abs() < 0.01);
                    }
                }
            }
        }
    }

    #[test]
    fn w52_search_osk_emoji_compressed_categories_keep_the_text_and_symbol_marks() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(950.0, 640.0));
        for y in [13.37, 460.27] {
            let panel = Rect::from_min_size(pos2(11.23, y), vec2(246.0, 126.75));
            let s = 1.5;
            let l = layout_emoji_panel(panel, 16, s);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| paint_emoji_panel_chrome(ui.painter(), &l, 0, Some(11), s));
            textures.finish(&mut out);
            for (i, labels) in [(EmojiPanelLayout::TEXT_SYMBOL_CATEGORY, &["Aa", "A"][..]),
                (11, &["&"][..])]
            {
                let cap = l.category_tabs[i];
                assert!(cap.width() >= 6.0 && cap.width() < 12.0);
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if labels.contains(&t.galley.text()) && s.clip_rect == cap && !t.galley.elided
                        && cap.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))));
            }
        }
    }

    #[test]
    fn w51_fractional_ime_rail_and_emoji_ink_share_exact_parent_edges() {
        // Reproduces old f32 right edge 652.630615 vs parent 652.630554
        // when the page cell reconstructed its width at a fractional dock.
        let bar = Rect::from_min_max(pos2(83.32665, 11.081254), pos2(652.63055, 37.153175));
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ime = layout_candidate_bar(bar, 5, scale);
            assert_eq!(ime.page_rect.right(), bar.right());
            let mut cells = vec![ime.preedit_rect, ime.prev_btn];
            cells.extend(ime.candidate_rects.iter().copied());
            cells.extend([ime.next_btn, ime.page_rect]);
            for (i, rect) in cells.iter().enumerate() {
                assert!(rect.is_positive() && bar.contains_rect(*rect));
                assert_eq!(rect.top(), bar.top());
                assert_eq!(rect.bottom(), bar.bottom());
                assert!(cells[i+1..].iter().all(|other| !rect.intersect(*other).is_positive()));
            }
            // Old ink.right at r0/c2 = 52.567501, exact slot.right = 52.567497.
            let panel = Rect::from_min_size(pos2(17.03, 361.37), vec2(96.1, 130.17));
            let emoji = layout_emoji_panel(panel, 8, scale);
            assert_eq!(emoji.grid_slots.len(), 24);
            for (slot, ink) in emoji.grid_slots.iter().zip(&emoji.grid_cells) {
                assert!(slot.is_positive() && ink.is_positive());
                assert!(emoji.grid_rect.contains_rect(*slot) && slot.contains_rect(*ink));
            }
        }
    }

    #[test]
    fn w51_extra_key_recovers_real_ink_at_fractional_origin_without_expanding_clip() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut expected = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            for (i, scale) in [1.0_f32, 1.25, 1.42, 1.5].into_iter().enumerate() {
                let size = (16.0 * scale).clamp(12.0, 24.0);
                let (glyph, rect, galley) = ["j", "g", ".", "|", "W", "?"].into_iter().find_map(|glyph| {
                    let galley = p.layout_no_wrap(glyph.to_owned(), FontId::proportional(size), Color32::WHITE);
                    let mesh = galley.mesh_bounds;
                    if !mesh.is_positive() { return None; }
                    let rect = Rect::from_min_size(pos2(23.37 + 50.0 * i as f32, 11.81),
                        mesh.size() + vec2(0.25, 0.25));
                    let old_pos = Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size()).min;
                    (!rect.contains_rect(mesh.translate(old_pos.to_vec2()))).then_some((glyph, rect, galley))
                }).expect("a real asymmetric glyph fits but not at the line-box center");
                let (pos, chosen) = centered_ink(rect, galley).expect("measured ink fits inside its own key");
                assert_eq!(chosen.job.text, glyph);
                assert!(rect.contains_rect(chosen.mesh_bounds.translate(pos.to_vec2())));
                paint_label(p, rect, glyph, None, scale, Color32::WHITE, FontFamily::Proportional);
                expected.push((glyph.to_owned(), rect));
            }
        });
        textures.finish(&mut out);
        for (glyph, cap) in expected {
            assert!(out.shapes.iter().any(|s| {
                let egui::Shape::Text(t) = &s.shape else { return false };
                t.galley.job.text == glyph && s.clip_rect == cap
                    && cap.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2()))
            }), "original glyph must paint with the unchanged exact cap clip");
        }
    }

    #[test]
    fn w52_text_board_ime_keeps_measured_asymmetric_ink_before_shrinking() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut expected = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            for (i, scale) in [1.0_f32, 1.42, 1.5].into_iter().enumerate() {
                let font = FontId::proportional((14.0 * scale).clamp(10.0, 20.0));
                let (label, bounds) = ["j", "g", ".", "|", "W", "?"].into_iter().find_map(|label| {
                    let g = p.layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE);
                    let mesh = g.mesh_bounds;
                    if !mesh.is_positive() { return None; }
                    let bounds = Rect::from_min_size(pos2(21.37 + 60.0 * i as f32, 31.81),
                        mesh.size() + vec2(0.25, 0.25));
                    let old = Align2::CENTER_CENTER.anchor_size(bounds.center(), g.size()).min;
                    (!bounds.contains_rect(mesh.translate(old.to_vec2()))).then_some((label, bounds))
                }).expect("actual asymmetric glyph fits but line-box placement does not");
                paint_ime_line(p, bounds, bounds.center(), Align2::CENTER_CENTER,
                    label, font.clone(), Color32::WHITE);
                expected.push((label.to_owned(), bounds, font));
            }
            let bounds = Rect::from_min_size(pos2(25.0, 100.0), vec2(62.0, 28.0));
            let long = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
            paint_ime_line(p, bounds, bounds.center(), Align2::CENTER_CENTER, long,
                FontId::proportional(20.0), Color32::WHITE);
        });
        textures.finish(&mut out);
        for (label, bounds, font) in expected {
            assert!(out.shapes.iter().any(|shape| {
                let egui::Shape::Text(t) = &shape.shape else { return false };
                t.galley.job.text == label && t.galley.job.sections[0].format.font_id == font
                    && !t.galley.elided && shape.clip_rect == bounds
                    && bounds.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2()))
            }), "measure original ink before changing the original font");
        }
        let bounds = Rect::from_min_size(pos2(25.0, 100.0), vec2(62.0, 28.0));
        assert!(out.shapes.iter().any(|shape| {
            let egui::Shape::Text(t) = &shape.shape else { return false };
            t.galley.job.text == "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
                && t.galley.elided && shape.clip_rect == bounds
                && bounds.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2()))
        }));
    }

    #[test]
    fn w52_text_board_fractional_emoji_end_band_remains_exact() {
        // Old f32 last right 1756.990112, allocated right 1756.989990.
        let panel = Rect::from_min_size(pos2(30.21, 71.327), vec2(1817.23, 326.6));
        let s = 1.5;
        let layout = layout_emoji_panel(panel, 16, s);
        let inner_w = panel.width() - (1.0 * s).min(panel.width() * 0.025)
            - (3.0 * s).min(panel.width() * 0.075);
        let right = layout.rb_rect.left() - (16.0 * s).min(inner_w * 0.03);
        let last = *layout.category_tabs.last().unwrap();
        assert!(last.right() <= right && last.is_positive());
        assert!(layout.category_tabs.iter().all(|r| layout.category_bar.contains_rect(*r)));
        assert_eq!(layout.grid_slots.len(), 48);
        assert!(layout.grid_slots.iter().zip(&layout.grid_cells).all(|(hit, ink)|
            hit.contains_rect(*ink)));
        let empty = layout_candidate_bar(Rect::from_min_size(pos2(14.0, 8.0), vec2(310.0, 28.0)), 0, s);
        assert!(empty.candidate_rects.is_empty());
        let words = ["候选文字边界测试用超长中文词组"];
        let end = layout_candidate_bar(empty.bar_rect, words.len(), s);
        assert_eq!(end.candidate_rects.len(), words.len());
        assert!(end.bar_rect.contains_rect(end.candidate_rects[0]));
        assert!(!end.candidate_rects[0].intersect(end.next_btn).is_positive());
        assert!(!end.candidate_rects[0].intersect(end.prev_btn).is_positive());
    }

    #[test]
    fn w45_narrow_high_zoom_keeps_real_ime_slots_and_emoji_rows_distinct() {
        for width in [96.0,260.0,720.0] {
            let bar=Rect::from_min_size(pos2(7.0,11.0),vec2(width,42.0));
            let ime=layout_candidate_bar(bar,5,1.5);
            assert_eq!(ime.candidate_rects.len(),5);
            let mut cells=vec![ime.preedit_rect,ime.prev_btn];
            cells.extend(ime.candidate_rects.iter().copied());
            cells.extend([ime.next_btn,ime.page_rect]);
            for (i,rect) in cells.iter().enumerate() {
                assert!(rect.is_positive() && bar.expand(0.01).contains_rect(*rect));
                assert!(cells[i+1..].iter().all(|other|!rect.intersect(*other).is_positive()));
            }
            let panel=Rect::from_min_size(pos2(7.0,60.0),vec2(width,130.0));
            let emoji=layout_emoji_panel(panel,16,1.5);
            let tabs=emoji.category_tabs;
            for (i,rect) in tabs.iter().enumerate() {
                assert!(rect.is_positive() && emoji.category_bar.expand(0.01).contains_rect(*rect));
                assert!(!rect.intersect(emoji.lb_rect).is_positive());
                assert!(!rect.intersect(emoji.rb_rect).is_positive());
                assert!(tabs[i+1..].iter().all(|other|!rect.intersect(*other).is_positive()));
            }
            for (i,rect) in emoji.bottom_row.iter().enumerate() {
                assert!(rect.is_positive() && panel.expand(0.01).contains_rect(*rect));
                assert!(!rect.intersect(emoji.grid_rect).is_positive());
                assert!(emoji.bottom_row[i+1..].iter().all(|other|!rect.intersect(*other).is_positive()));
            }
            assert!(emoji.grid_slots.iter().all(|r|emoji.grid_rect.expand(0.01).contains_rect(*r)));
        }
    }

    #[test]
    fn w41_emoji_ink_and_hit_slots_share_pitch_even_with_a_clamped_touch_floor() {
        for (scale, width, height) in [
            (0.8, 900.0, 211.0), (1.0, 1280.0, 230.0), (1.25, 1600.0, 287.5),
            (1.42, 1817.6, 326.6), (1.5, 1920.0, 345.0),
        ] {
            let panel = Rect::from_min_size(pos2(16.0, 11.0), vec2(width, height));
            let layout = layout_emoji_panel(panel, 8, scale);
            assert_eq!(layout.grid_slots.len(), 24);
            for (i, (slot, ink)) in layout.grid_slots.iter().zip(&layout.grid_cells).enumerate() {
                assert!(layout.grid_rect.expand(0.01).contains_rect(*slot));
                assert!(slot.expand(0.01).contains_rect(*ink));
                assert!(slot.center().distance_sq(ink.center()) < 0.01);
                assert!(layout.grid_slots[i + 1..].iter().all(|other| !slot.intersect(*other).is_positive()));
            }
        }
    }

    #[test]
    fn w98_ime_ink_fits_its_cell_and_emoji_grid_stays_inside_narrow_panels() {
        let ctx = text_only();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(512.0, 240.0));
        let bar = Rect::from_min_size(pos2(32.0, 24.0), vec2(384.0, 24.0));
        let layout = layout_candidate_bar(bar, 5, 1.0);
        let labels = ["alpha", "bravo", "charlie", "delta", "echo"];
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_candidate_bar(ui.painter(), &layout, CandidateBarStatus::Editing { spelling: "preedit", limit: None }, &labels, 0, Some(CandidateBarFocus::Word(2)), 2, 4, 1.0);
        });
        textures.finish(&mut out);
        for (word, slot) in labels.iter().zip(layout.candidate_rects.iter()) {
            let (shape, ink) = out.shapes.iter().find_map(|s| {
                let egui::Shape::Text(t) = &s.shape else { return None; };
                (t.galley.job.text == *word).then_some((s, t.galley.mesh_bounds.translate(t.pos.to_vec2())))
            }).expect("visible whole candidate ink");
            assert!(slot.contains_rect(ink));
            assert!(shape.clip_rect.contains_rect(ink));
        }
        for cols in [8, 16, 22] {
            let panel = Rect::from_min_size(pos2(4.0, 7.0), vec2(260.0, 230.0));
            let emoji = layout_emoji_panel(panel, cols, 1.0);
            assert_eq!(emoji.grid_cells.len(), 3 * cols);
            assert!(emoji.grid_cells.iter().all(|cell| emoji.grid_rect.contains_rect(*cell)));
        }
    }

    #[test]
    fn tb1d3_emoji_panel_230css_12_categories_3_rows_and_bottom_action_bar() {
        let panel = Rect::from_min_size(pos2(35.0, 531.5), vec2(1284.0, EMOJI_PANEL_HEIGHT_CSS));
        let layout = layout_emoji_panel(panel, 16, 1.0);
        assert!((layout.panel_rect.height() - 230.0).abs() < 1e-3);
        assert!((layout.category_bar.height() - 47.0).abs() < 1e-3);
        assert_eq!(layout.category_tabs.len(), EMOJI_CATEGORY_COUNT);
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
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5))), ..Default::default() }, |ui| {
            paint_emoji_panel_chrome(ui.painter(), &layout, 0, Some(1), 1.0);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.category_tabs[0] && r.fill == EMOJI_TAB_ACTIVE_BG)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.category_tabs[1] && r.fill == Color32::WHITE)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.category_tabs[2] && r.fill == EMOJI_TAB_IDLE_BG)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == layout.separator_slot && r.fill == EMOJI_TAB_SEPARATOR_BG)));
        assert_eq!(EmojiPanelLayout::TEXT_SYMBOL_CATEGORY, 3);
        let text_tab = layout.category_tabs[EmojiPanelLayout::TEXT_SYMBOL_CATEGORY];
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text)
            if text_tab.contains(text.pos)
                && (text.galley.text() == i18n::t!("Text symbols") || text.galley.text() == "Aa"))));
    }

    #[test]
    fn tb1d3_osk_6state_lane_c_verify() {
        use egui::epaint::{ClippedPrimitive, Primitive, Vertex, WHITE_UV};
        use egui::{Align2, FontData, FontDefinitions, FontFamily, FontId, Pos2, TextureId};

        const W: usize = 1920;
        const H: usize = 1080;
        const DPR: f32 = 1.42;

        struct Atlas<'a>(&'a egui::ColorImage);
        impl Atlas<'_> {
            fn sample(&self, uv: Pos2) -> [f64; 4] {
                let [w, h] = self.0.size;
                let fx = (f64::from(uv.x) * w as f64 - 0.5).clamp(0.0, (w - 1) as f64);
                let fy = (f64::from(uv.y) * h as f64 - 0.5).clamp(0.0, (h - 1) as f64);
                let x0 = fx.floor() as usize; let y0 = fy.floor() as usize;
                let x1 = (x0 + 1).min(w - 1); let y1 = (y0 + 1).min(h - 1);
                let (tx, ty) = (fx - x0 as f64, fy - y0 as f64);
                let px = |x: usize, y: usize| self.0.pixels[y * w + x].to_array().map(f64::from);
                let (c00, c10, c01, c11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
                let mut out = [0.0; 4];
                for ch in 0..4 {
                    out[ch] = (c00[ch] * (1.0 - tx) + c10[ch] * tx) * (1.0 - ty)
                        + (c01[ch] * (1.0 - tx) + c11[ch] * tx) * ty;
                }
                out
            }
        }
        fn edge(a: Pos2, b: Pos2, x: f64, y: f64) -> f64 {
            (f64::from(b.x) - f64::from(a.x)) * (y - f64::from(a.y))
                - (f64::from(b.y) - f64::from(a.y)) * (x - f64::from(a.x))
        }
        fn inside(w: f64, a: Pos2, b: Pos2) -> bool {
            w > 0.0 || (w == 0.0 && (b.y < a.y || (b.y == a.y && b.x > a.x)))
        }
        fn rasterize(rgba: &mut [u8], primitives: &[ClippedPrimitive], atlas: &Atlas<'_>, dpr: f32) {
            let screen = Rect::from_min_max(Pos2::ZERO, pos2(W as f32, H as f32));
            for ClippedPrimitive { clip_rect, primitive } in primitives {
                let Primitive::Mesh(mesh) = primitive else { continue };
                let to_px = |p: Pos2| pos2(p.x * dpr, p.y * dpr);
                let clip = Rect::from_min_max(to_px(clip_rect.min), to_px(clip_rect.max)).intersect(screen);
                if !clip.is_positive() { continue; }
                for tri in mesh.triangles() {
                    let mut v: [Vertex; 3] = tri.map(|i| { let mut vx = mesh.vertices[i as usize]; vx.pos = to_px(vx.pos); vx });
                    let mut area = edge(v[0].pos, v[1].pos, f64::from(v[2].pos.x), f64::from(v[2].pos.y));
                    if area == 0.0 { continue; }
                    if area < 0.0 { v.swap(1, 2); area = -area; }
                    let [a, b, c] = v.map(|vx| vx.pos);
                    let min_x = clip.min.x.max(a.x.min(b.x).min(c.x));
                    let max_x = clip.max.x.min(a.x.max(b.x).max(c.x));
                    let min_y = clip.min.y.max(a.y.min(b.y).min(c.y));
                    let max_y = clip.max.y.min(a.y.max(b.y).max(c.y));
                    let lo = |coord: f32| ((f64::from(coord) - 0.5).ceil().max(0.0)) as usize;
                    let colors = v.map(|vx| vx.color.to_array().map(f64::from));
                    let uv = v.map(|vx| vx.uv);
                    let untextured = uv.iter().all(|p| *p == WHITE_UV);
                    for py in lo(min_y)..lo(max_y).min(H) {
                        let y = py as f64 + 0.5;
                        for px in lo(min_x)..lo(max_x).min(W) {
                            let x = px as f64 + 0.5;
                            let w = [edge(b, c, x, y), edge(c, a, x, y), edge(a, b, x, y)];
                            if !inside(w[0], b, c) || !inside(w[1], c, a) || !inside(w[2], a, b) { continue; }
                            let wts = w.map(|val| val / area);
                            let tex = if untextured { [255.0; 4] } else {
                                let ux = wts[0] * f64::from(uv[0].x) + wts[1] * f64::from(uv[1].x) + wts[2] * f64::from(uv[2].x);
                                let uy = wts[0] * f64::from(uv[0].y) + wts[1] * f64::from(uv[1].y) + wts[2] * f64::from(uv[2].y);
                                atlas.sample(pos2(ux as f32, uy as f32))
                            };
                            let src = |ch: usize| {
                                (wts[0] * colors[0][ch] + wts[1] * colors[1][ch] + wts[2] * colors[2][ch]) * tex[ch] / 255.0
                            };
                            let dst_w = 1.0 - src(3) / 255.0;
                            let off = (py * W + px) * 4;
                            for ch in 0..3 {
                                rgba[off + ch] = (src(ch) + dst_w * f64::from(rgba[off + ch])).round().clamp(0.0, 255.0) as u8;
                            }
                            rgba[off + 3] = 255;
                        }
                    }
                }
            }
        }
        fn write_ppm(path: &std::path::Path, rgba: &[u8]) {
            use std::io::Write;
            let mut f = std::fs::File::create(path).expect("create ppm");
            write!(f, "P6\n{W} {H}\n255\n").expect("ppm header");
            let mut rgb = Vec::with_capacity(W * H * 3);
            for p in rgba.chunks_exact(4) { rgb.extend_from_slice(&p[..3]); }
            f.write_all(&rgb).expect("ppm data");
        }
        fn load_fonts() -> FontDefinitions {
            let mut defs = FontDefinitions::empty();
            let try_add = |defs: &mut FontDefinitions, key: &str, path: &str, idx: u32| -> bool {
                if let Ok(bytes) = std::fs::read(path) {
                    let mut fd = FontData::from_owned(bytes);
                    fd.index = idx;
                    defs.font_data.insert(key.into(), Arc::new(fd));
                    true
                } else { false }
            };
            let _ = try_add(&mut defs, "inter-reg", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Regular.ttf"), 0);
            let _ = try_add(&mut defs, "inter-med", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Medium.ttf"), 0);
            let _ = try_add(&mut defs, "inter-bold", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf"), 0);
            let cjk_reg = try_add(&mut defs, "cjk-reg", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Regular.ttc", 2);
            let cjk_med = try_add(&mut defs, "cjk-med", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Medium.ttc", 2);
            let cjk_bold = try_add(&mut defs, "cjk-bold", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Bold.ttc", 2);
            let mk = |pri: &str, cjk: Option<&str>| {
                let mut v = vec![pri.to_string()];
                if let Some(c) = cjk { v.push(c.to_string()); }
                v
            };
            defs.families.insert(FontFamily::Proportional, mk("inter-reg", cjk_reg.then_some("cjk-reg")));
            defs.families.insert(FontFamily::Name("medium".into()), mk("inter-med", cjk_med.then_some("cjk-med")));
            defs.families.insert(FontFamily::Name("bold".into()), mk("inter-bold", cjk_bold.then_some("cjk-bold")));
            defs
        }

        // Fast CI-safe in-memory pixel check.
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(W as f32 / DPR, H as f32 / DPR));
        let emoji_shell = Rect::from_min_size(pos2(35.0, screen.bottom() - EMOJI_PANEL_HEIGHT_CSS), vec2(1284.0, EMOJI_PANEL_HEIGHT_CSS));
        let quick_ctx = text_only();
        let mut q_inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        q_inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
        let el = layout_emoji_panel(emoji_shell, 16, 1.0);
        let mut q_rgba = vec![0u8; W * H * 4];
        for px in q_rgba.chunks_exact_mut(4) { px.copy_from_slice(&[14, 20, 27, 255]); }
        let mut quick_textures = crate::test_textures::FrameTextures::default();
        let mut q_out = quick_ctx.run_ui(q_inp, |ui| {
            paint_emoji_panel_chrome(ui.painter(), &el, 0, None, 1.0);
        });
        quick_textures.with_frame(&mut q_out, |frame, output| {
            let atlas = Atlas(frame.image(TextureId::Managed(0)).expect("Emoji font atlas"));
            let prims = quick_ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
            rasterize(&mut q_rgba, &prims, &atlas, DPR);
        });
        let qpx = |x: usize, y: usize| [q_rgba[(y * W + x) * 4], q_rgba[(y * W + x) * 4 + 1], q_rgba[(y * W + x) * 4 + 2]];
        assert_eq!(qpx((el.category_tabs[0].left() + 6.0) as usize * 142 / 100, (el.category_tabs[0].top() + 6.0) as usize * 142 / 100), [61, 68, 80]);

        let Ok(out_dir) = std::env::var("AURORA_W92_B7_VERIFY_OUT_DIR") else { return; };
        let out_dir = std::path::PathBuf::from(out_dir);
        std::fs::create_dir_all(&out_dir).expect("create osk verify dir");

        let fonts = load_fonts();
        let split_row = |row: Rect, widths: &[f32]| -> Vec<Rect> {
            let gap = 3.0_f32;
            let total_w: f32 = widths.iter().sum();
            let avail = (row.width() - gap * (widths.len().saturating_sub(1)) as f32).max(0.0);
            let mut x = row.left();
            let mut out = Vec::with_capacity(widths.len());
            for (i, &w) in widths.iter().enumerate() {
                let rw = if i + 1 == widths.len() { (row.right() - x).max(0.0) } else { avail * (w / total_w) };
                out.push(Rect::from_min_size(pos2(x, row.top()), vec2(rw, row.height())));
                x += rw + gap;
            }
            out
        };
        let render = |name: &str, total_h: f32, has_cand: bool, draw: &dyn Fn(&Painter, Rect, Option<Rect>, [Rect; 5])| {
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts.clone());
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
            let band_y = screen.bottom() - total_h;
            let shell_x = screen.center().x - 642.0;
            let shell = Rect::from_min_size(pos2(shell_x, band_y), vec2(1284.0, total_h));
            let inner = Rect::from_min_size(pos2(shell_x + 1.0, band_y + 3.0), vec2(1280.0, total_h - 4.0));
            let cand = has_cand.then(|| Rect::from_min_size(pos2(inner.left(), inner.top() + 0.75), vec2(1280.0, CANDIDATE_BAR_HEIGHT_CSS)));
            let rows_top = cand.map_or(inner.top(), |c| c.bottom() - 0.75);
            let rows = std::array::from_fn(|i| {
                let y = rows_top + i as f32 * 47.0 + 1.75;
                Rect::from_min_size(pos2(inner.left() + 3.0, y), vec2(1276.5, 44.0))
            });
            let mut rgba = vec![0u8; W * H * 4];
            for px in rgba.chunks_exact_mut(4) { px.copy_from_slice(&[14, 20, 27, 255]); }
            // Each dump has its own Context, hence its own renderer cache.
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(raw, |ui| {
                let p = ui.painter();
                // Flanking gutters
                p.rect_filled(Rect::from_min_max(pos2(0.0, band_y), pos2(shell.left(), screen.bottom())), CornerRadius::ZERO, Color32::from_black_alpha(179));
                p.rect_filled(Rect::from_min_max(pos2(shell.right(), band_y), screen.max), CornerRadius::ZERO, Color32::from_black_alpha(179));
                p.rect_filled(shell, CornerRadius::ZERO, STEAM_OSK_SHELL_BG);
                draw(&p.with_clip_rect(shell), shell, cand, rows);
            });
            textures.with_frame(&mut out, |frame, output| {
                let atlas = Atlas(frame.image(TextureId::Managed(0)).expect("OSK font atlas"));
                let prims = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                rasterize(&mut rgba, &prims, &atlas, DPR);
            });
            write_ppm(&out_dir.join(format!("{name}.ppm")), &rgba);
        };

        // Round 1 refined shared OSK cap painter (using shared steam_osk_badge_rect,
        // steam_osk_label_anchor, paint_steam_osk_utility_icon, paint_candidate_bar, paint_emoji_panel_chrome).
        #[derive(Clone, Copy)]
        enum MockBadge { XBlue, XWhite, YYellow, YWhite, L3Deck, L3Xbox, L2Deck, LtXbox, R2Deck, RtXbox }
        let paint_badge = |p: &Painter, b: MockBadge, br: Rect| {
            let bold_f = FontId::new(9.5, FontFamily::Name("bold".into()));
            let c = br.center();
            match b {
                MockBadge::XBlue | MockBadge::XWhite | MockBadge::YYellow | MockBadge::YWhite => {
                    let (bg, fg, ch) = match b {
                        MockBadge::XBlue => (Color32::from_rgb(0x28, 0x99, 0xee), Color32::BLACK, "X"),
                        MockBadge::XWhite => (Color32::WHITE, Color32::BLACK, "X"),
                        MockBadge::YYellow => (Color32::from_rgb(0xf4, 0xc4, 0x24), Color32::BLACK, "Y"),
                        MockBadge::YWhite => (Color32::WHITE, Color32::BLACK, "Y"),
                        _ => unreachable!(),
                    };
                    p.circle_filled(c, 8.5, bg);
                    p.text(c, Align2::CENTER_CENTER, ch, FontId::new(11.0, FontFamily::Name("bold".into())), fg);
                }
                MockBadge::L2Deck | MockBadge::R2Deck | MockBadge::LtXbox | MockBadge::RtXbox => {
                    let lbl = match b {
                        MockBadge::L2Deck => "L2", MockBadge::R2Deck => "R2",
                        MockBadge::LtXbox => "LT", MockBadge::RtXbox => "RT",
                        _ => unreachable!(),
                    };
                    let pill = Rect::from_center_size(c, vec2(18.0, 16.0));
                    p.rect_filled(pill, CornerRadius::same(3), Color32::WHITE);
                    p.text(pill.center(), Align2::CENTER_CENTER, lbl, bold_f, Color32::BLACK);
                }
                MockBadge::L3Deck | MockBadge::L3Xbox => {
                    let lbl = if matches!(b, MockBadge::L3Deck) { "L3" } else { "L" };
                    let pill = Rect::from_center_size(c + vec2(0.0, 1.5), vec2(16.0, 13.0));
                    p.rect_filled(pill, CornerRadius::same(4), Color32::WHITE);
                    p.text(pill.center(), Align2::CENTER_CENTER, lbl, FontId::new(8.5, FontFamily::Name("bold".into())), Color32::BLACK);
                }
            }
        };

        let paint_cap = |p: &Painter, r: Rect, prim: &str, sec: Option<&str>, bg: Color32, ink: Color32, placement: SteamOskActionPlacement, badge: Option<MockBadge>, weight: u16| {
            p.rect_filled(r, CornerRadius::ZERO, bg);
            if let Some(s_lbl) = sec {
                let sec_ink = if bg == Color32::WHITE { Color32::BLACK } else { Color32::from_rgba_unmultiplied(255, 255, 255, STEAM_OSK_SHIFT_LABEL_ALPHA) };
                let g1 = p.layout_no_wrap(s_lbl.to_owned(), FontId::proportional(14.0), sec_ink);
                let g2 = p.layout_no_wrap(prim.to_owned(), FontId::proportional(16.0), ink);
                p.galley(pos2(r.center().x, r.top() + r.height() * (10.5 / 44.0)) - g1.size() * 0.5, g1, sec_ink);
                p.galley(pos2(r.center().x, r.top() + r.height() * (29.75 / 44.0)) - g2.size() * 0.5, g2, ink);
                return;
            }
            if let Some(b) = badge {
                paint_badge(p, b, steam_osk_badge_rect(r, placement, 1.0));
            }
            if !prim.is_empty() {
                let (anchor, align, clip) = steam_osk_label_anchor(r, placement, badge.is_some(), 1.0);
                let font = match (placement, weight) {
                    (SteamOskActionPlacement::Centered | SteamOskActionPlacement::Spacebar, 0) => FontId::proportional(16.0),
                    (_, 700) => FontId::new(12.0, FontFamily::Name("bold".into())),
                    (_, 500) => FontId::new(12.0, FontFamily::Name("medium".into())),
                    _ => FontId::proportional(12.0),
                };
                p.with_clip_rect(clip).text(anchor, align, prim, font, ink);
            }
        };

        let paint_qwerty = |p: &Painter, rows: [Rect; 5], shift_state: SteamOskShiftVisual, zh: bool, enter_lbl: &str, space_lbl: &str, focus_rc: (usize, usize), xbox: bool| {
            let shifted = shift_state != SteamOskShiftVisual::Idle;
            let shift_st = steam_osk_shift_style(shift_state, false, false);
            let b_x = if xbox { MockBadge::XBlue } else { MockBadge::XWhite };
            let b_y = if xbox { MockBadge::YYellow } else { MockBadge::YWhite };
            let b_l3 = if xbox { MockBadge::L3Xbox } else { MockBadge::L3Deck };
            let b_l2 = if xbox { MockBadge::LtXbox } else { MockBadge::L2Deck };
            let b_r2 = if xbox { MockBadge::RtXbox } else { MockBadge::R2Deck };

            let r0_w = [42.0, 87.0, 87.0, 87.0, 87.0, 87.0, 87.0, 87.0, 87.0, 87.0, 87.0, 87.0, 87.0, 150.0];
            let r0_lo = ["`","1","2","3","4","5","6","7","8","9","0","-","="];
            let r0_hi = ["~","!","@","#","$","%","^","&","*","(",")","_","+"];
            let r0 = split_row(rows[0], &r0_w);
            for i in 0..13 {
                let (bg, ink) = if focus_rc == (0, i) { (Color32::WHITE, STEAM_OSK_DARK_INK) } else { (STEAM_OSK_DARK_INK, Color32::WHITE) };
                let (pr, sc) = if shifted { (r0_hi[i], None) } else { (r0_lo[i], Some(r0_hi[i])) };
                paint_cap(p, r0[i], pr, sc, bg, ink, SteamOskActionPlacement::Centered, None, 0);
            }
            paint_cap(p, r0[13], "Backspace", None, Color32::BLACK, Color32::WHITE, SteamOskActionPlacement::RightModifier, Some(b_x), 400);

            let r1_w = [89.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5];
            let r1_a = if shifted { ["Q","W","E","R","T","Y","U","I","O","P"] } else { ["q","w","e","r","t","y","u","i","o","p"] };
            let r1_lo = if zh { ["「","」","、"] } else { ["[","]","\\"] };
            let r1_hi = if zh { ["『","』","|"] } else { ["{","}","|"] };
            let r1 = split_row(rows[1], &r1_w);
            paint_cap(p, r1[0], "Tab", None, Color32::BLACK, Color32::WHITE, SteamOskActionPlacement::LeftModifier, None, 400);
            for i in 0..10 {
                paint_cap(p, r1[i + 1], r1_a[i], None, STEAM_OSK_DARK_INK, Color32::WHITE, SteamOskActionPlacement::Centered, None, 0);
            }
            for i in 0..3 {
                let (pr, sc) = if shifted { (r1_hi[i], None) } else { (r1_lo[i], Some(r1_hi[i])) };
                paint_cap(p, r1[11 + i], pr, sc, STEAM_OSK_DARK_INK, Color32::WHITE, SteamOskActionPlacement::Centered, None, 0);
            }

            let r2_w = [120.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 150.0];
            let r2_a = if shifted { ["A","S","D","F","G","H","J","K","L"] } else { ["a","s","d","f","g","h","j","k","l"] };
            let r2_p = [(";",":"), ("'","\"")];
            let r2 = split_row(rows[2], &r2_w);
            paint_cap(p, r2[0], "Caps", None, Color32::BLACK, Color32::WHITE, SteamOskActionPlacement::LeftModifier, Some(b_l3), 400);
            for i in 0..9 {
                let (bg, ink) = if focus_rc == (2, i + 1) { (Color32::WHITE, STEAM_OSK_DARK_INK) } else { (STEAM_OSK_DARK_INK, Color32::WHITE) };
                paint_cap(p, r2[i + 1], r2_a[i], None, bg, ink, SteamOskActionPlacement::Centered, None, 0);
            }
            for i in 0..2 {
                let (pr, sc) = if shifted { (r2_p[i].1, None) } else { (r2_p[i].0, Some(r2_p[i].1)) };
                paint_cap(p, r2[10 + i], pr, sc, STEAM_OSK_DARK_INK, Color32::WHITE, SteamOskActionPlacement::Centered, None, 0);
            }
            paint_cap(p, r2[12], enter_lbl, None, Color32::BLACK, Color32::WHITE, SteamOskActionPlacement::RightModifier, Some(b_r2), 500);

            let r3_w = [179.0, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 88.5, 179.0];
            let r3_a = if shifted { ["Z","X","C","V","B","N","M"] } else { ["z","x","c","v","b","n","m"] };
            let r3_p = if zh { [("，","，"), ("。","。"), ("/","?")] } else { [(",","<"), (".",">"), ("/","?")] };
            let r3 = split_row(rows[3], &r3_w);
            let sw = if shift_st.bold { 700 } else { 400 };
            paint_cap(p, r3[0], "Shift", None, shift_st.fill, shift_st.ink, SteamOskActionPlacement::LeftModifier, Some(b_l2), sw);
            for i in 0..7 {
                paint_cap(p, r3[i + 1], r3_a[i], None, STEAM_OSK_DARK_INK, Color32::WHITE, SteamOskActionPlacement::Centered, None, 0);
            }
            for i in 0..3 {
                let (pr, sc) = if shifted { (r3_p[i].1, None) } else if r3_p[i].0 == r3_p[i].1 { (r3_p[i].0, None) } else { (r3_p[i].0, Some(r3_p[i].1)) };
                paint_cap(p, r3[8 + i], pr, sc, STEAM_OSK_DARK_INK, Color32::WHITE, SteamOskActionPlacement::Centered, None, 0);
            }
            paint_cap(p, r3[11], "Shift", None, shift_st.fill, shift_st.ink, SteamOskActionPlacement::RightModifier, Some(b_l2), sw);

            let r4_w = [105.0, 105.0, 629.5, 105.0, 105.0, 105.0, 105.0];
            let r4 = split_row(rows[4], &r4_w);
            p.rect_filled(r4[0], CornerRadius::ZERO, Color32::BLACK);
            paint_steam_osk_utility_icon(p, r4[0], SteamOskUtilityIcon::Emoji, Color32::WHITE, 1.0);
            let (gbg, gink) = if focus_rc == (4, 1) { (Color32::WHITE, STEAM_OSK_DARK_INK) } else { (Color32::BLACK, Color32::WHITE) };
            p.rect_filled(r4[1], CornerRadius::ZERO, gbg);
            paint_steam_osk_utility_icon(p, r4[1], SteamOskUtilityIcon::Globe, gink, 1.0);
            paint_cap(p, r4[2], space_lbl, None, STEAM_OSK_DARK_INK, Color32::WHITE, SteamOskActionPlacement::Spacebar, Some(b_y), 0);
            p.rect_filled(r4[3], CornerRadius::ZERO, Color32::BLACK);
            paint_steam_osk_utility_icon(p, r4[3], SteamOskUtilityIcon::ArrowsUpLeft { shift_only: shifted }, Color32::WHITE, 1.0);
            p.rect_filled(r4[4], CornerRadius::ZERO, Color32::BLACK);
            paint_steam_osk_utility_icon(p, r4[4], SteamOskUtilityIcon::ArrowsDownRight { shift_only: shifted }, Color32::WHITE, 1.0);
            paint_cap(p, r4[5], "粘贴", None, Color32::BLACK, Color32::WHITE, SteamOskActionPlacement::Centered, None, 400);
            p.rect_filled(r4[6], CornerRadius::ZERO, STEAM_OSK_DARK_INK);
            paint_steam_osk_utility_icon(p, r4[6], SteamOskUtilityIcon::DismissKeyboard, Color32::WHITE, 1.0);
        };

        render("osk.default", 239.0, false, &|p, _, _, rows| {
            paint_qwerty(p, rows, SteamOskShiftVisual::Idle, false, "Enter", "", (2, 5), false);
        });
        render("osk.zh-pinyin", 263.0, true, &|p, _, cand, rows| {
            if let Some(bar) = cand {
                let cl = layout_candidate_bar(bar, 0, 1.0);
                paint_candidate_bar(p, &cl, CandidateBarStatus::Banner("若要使用此键盘，请于“设置”>“系统”中选择加入预览通道。"), &[], 0, None, 0, 0, 1.0);
            }
            paint_qwerty(p, rows, SteamOskShiftVisual::Idle, true, "Enter", "", (4, 1), false);
        });
        render("tb1d3.osk.shift", 239.0, false, &|p, _, _, rows| {
            paint_qwerty(p, rows, SteamOskShiftVisual::OneShot, false, "搜索", "", (2, 5), true);
        });
        render("tb1d3.osk.symbols", 263.0, true, &|p, _, cand, rows| {
            if let Some(bar) = cand {
                let cl = layout_candidate_bar(bar, 0, 1.0);
                paint_candidate_bar(p, &cl, CandidateBarStatus::Banner("若要使用此键盘，请于“设置”>“系统”中选择加入预览通道。"), &[], 0, None, 0, 0, 1.0);
            }
            paint_qwerty(p, rows, SteamOskShiftVisual::Locked, true, "搜索", "", (2, 5), true);
        });
        render("tb1d3.osk.symbols-shift", 263.0, true, &|p, _, cand, rows| {
            if let Some(bar) = cand {
                let cl = layout_candidate_bar(bar, 0, 1.0);
                paint_candidate_bar(p, &cl, CandidateBarStatus::Banner("若要使用此键盘，请于“设置”>“系统”中选择加入预览通道。"), &[], 0, None, 0, 0, 1.0);
            }
            paint_qwerty(p, rows, SteamOskShiftVisual::Idle, true, "搜索", "简体中文（拼音）", (2, 5), true);
        });
        render("tb1d3.osk.emoji", EMOJI_PANEL_HEIGHT_CSS, false, &|p, shell, _, _| {
            let el = layout_emoji_panel(shell, 16, 1.0);
            paint_emoji_panel_chrome(p, &el, 0, None, 1.0);
            paint_cap(p, el.bottom_row[0], "ABC", None, Color32::BLACK, Color32::WHITE, SteamOskActionPlacement::Centered, None, 400);
            paint_cap(p, el.bottom_row[1], "英语（QWERTY）", None, STEAM_OSK_DARK_INK, Color32::WHITE, SteamOskActionPlacement::Spacebar, Some(MockBadge::YYellow), 0);
            paint_cap(p, el.bottom_row[2], "Backspace", None, Color32::BLACK, Color32::WHITE, SteamOskActionPlacement::RightModifier, Some(MockBadge::XBlue), 400);
            paint_cap(p, el.bottom_row[3], "搜索", None, Color32::BLACK, Color32::WHITE, SteamOskActionPlacement::RightModifier, Some(MockBadge::RtXbox), 500);
            p.rect_filled(el.bottom_row[4], CornerRadius::ZERO, Color32::BLACK);
            paint_steam_osk_utility_icon(p, el.bottom_row[4], SteamOskUtilityIcon::ArrowsUpLeft { shift_only: false }, Color32::WHITE, 1.0);
            p.rect_filled(el.bottom_row[5], CornerRadius::ZERO, Color32::BLACK);
            paint_steam_osk_utility_icon(p, el.bottom_row[5], SteamOskUtilityIcon::ArrowsDownRight { shift_only: false }, Color32::WHITE, 1.0);
            p.rect_filled(el.bottom_row[6], CornerRadius::ZERO, STEAM_OSK_DARK_INK);
            paint_steam_osk_utility_icon(p, el.bottom_row[6], SteamOskUtilityIcon::DismissKeyboard, Color32::WHITE, 1.0);
        });
    }

    #[test]
    fn w52_m28o_action_badge_and_label_anchor_stay_inside_narrow_high_scale_caps() {
        for s in [1.0_f32, 1.25, 1.42, 1.5, 1.875] {
            for origin in [pos2(0.0, 0.0), pos2(137.37, 511.25)] {
                for (w, h) in [(52.0, 44.0), (74.0, 44.0), (60.0, 28.0), (150.0, 44.0), (629.5, 44.0)] {
                    let rect = Rect::from_min_size(origin, vec2(w, h));
                    for placement in [
                        SteamOskActionPlacement::LeftModifier,
                        SteamOskActionPlacement::RightModifier,
                        SteamOskActionPlacement::Spacebar,
                        SteamOskActionPlacement::Centered,
                    ] {
                        let badge = steam_osk_badge_rect(rect, placement, s);
                        assert!(badge.is_positive() && rect.expand(1e-3).contains_rect(badge));
                        let (anchor, align, clip) = steam_osk_label_anchor(rect, placement, true, s);
                        assert!(clip.is_positive() && rect.expand(1e-3).contains_rect(clip));
                        match placement {
                            SteamOskActionPlacement::LeftModifier => {
                                assert_eq!(align, Align2::LEFT_BOTTOM);
                                assert!(anchor.x < clip.right());
                                assert!(clip.right() <= badge.left() + 1e-3);
                            }
                            SteamOskActionPlacement::RightModifier => {
                                assert_eq!(align, Align2::RIGHT_BOTTOM);
                                assert!(anchor.x > clip.left());
                                assert!(badge.right() <= clip.left() + 1e-3);
                            }
                            SteamOskActionPlacement::Spacebar => {
                                assert_eq!(align, Align2::CENTER_CENTER);
                                assert!(badge.right() <= clip.left() + 1e-3);
                                assert!(clip.expand(1e-3).contains(anchor));
                            }
                            SteamOskActionPlacement::Centered => {
                                assert_eq!(align, Align2::CENTER_CENTER);
                                assert!(badge.right() <= clip.left() + 1e-3);
                                assert!(clip.expand(1e-3).contains(anchor));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w52_m28o_candidate_bar_long_preedit_and_high_scale_preserve_controls_within_bounds() {
        let ctx = text_only();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 640.0));
        let preedit = "zhonghuarenmingongheguoz";
        let warning = "Pinyin limit reached";
        let words = ["Alpha", "Beta", "Gamma", "Delta", "LongCandidatePhrase"];
        for s in [1.25_f32, 1.5, 1.875] {
            for origin in [pos2(117.37, 19.25), pos2(117.37, 512.75)] {
                for bar_size in [vec2(300.0, 22.0), vec2(460.0, 28.0 * s)] {
                    let bar = Rect::from_min_size(origin, bar_size);
                    let mut painted_layout = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let lay = layout_candidate_bar_measured(ui.painter(), bar, &words, 12, 18, s, 1.0);
                        assert_eq!(lay.candidate_rects.len(), 5);
                        assert_eq!(lay.page_rect.right(), bar.right());
                        let mut cells = vec![lay.preedit_rect, lay.prev_btn];
                        cells.extend_from_slice(&lay.candidate_rects);
                        cells.extend([lay.next_btn, lay.page_rect]);
                        for (i, cell) in cells.iter().enumerate() {
                            assert!(cell.is_positive() && bar.contains_rect(*cell));
                            assert!(!cells[i + 1..].iter().any(|o| cell.intersect(*o).is_positive()));
                        }
                        let receipt = paint_candidate_bar(ui.painter(), &lay,
                            CandidateBarStatus::Editing { spelling: preedit, limit: Some(warning) },
                            &words, 0, Some(CandidateBarFocus::Word(4)), 12, 18, s);
                        painted_layout = Some((lay, receipt.expect("separate saturation receipt")));
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    let (lay, (badge, notice)) = painted_layout.expect("candidate bar layout");
                    assert_eq!(notice, warning);
                    assert!(lay.preedit_rect.contains_rect(badge));
                    for (cell, expected_text) in [
                        (lay.prev_btn, "<"),
                        (lay.next_btn, ">"),
                        (lay.page_rect, "12/18"),
                    ] {
                        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                            if shape.clip_rect == cell && t.galley.text() == expected_text
                                && cell.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))),
                            "missing bounded text in {cell:?} at scale={s}");
                    }
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                        if shape.clip_rect == badge && !t.galley.elided
                            && matches!(t.galley.text(), "!" | "Pinyin limit reached")
                            && badge.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))),
                        "saturation must have independent visible ink at {s}");
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                        if lay.preedit_rect.contains_rect(shape.clip_rect)
                            && !shape.clip_rect.intersect(badge).is_positive()
                            && !t.galley.elided && t.galley.text().ends_with('z')
                            && preedit.ends_with(t.galley.text().trim_start_matches('\u{2026}'))
                            && shape.clip_rect.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))),
                        "the shape must show the editable tail, not a left-prefix ellipsis at {s}");
                    assert!(out.shapes.iter().all(|shape| bar.expand(1e-3).contains_rect(shape.clip_rect)));
                }
            }
        }
    }

    #[test]
    fn m49c_narrow_150_percent_cjk_rail_keeps_complete_focused_ink() {
        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::empty();
        fonts.font_data.insert(
            "inter".into(),
            Arc::new(FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
            ))),
        );
        fonts.font_data.insert(
            "cjk".into(),
            Arc::new(FontData::from_static(include_bytes!(
                "sort_font_w52/DroidSansFallback-W52.ttf"
            ))),
        );
        fonts.families.insert(FontFamily::Proportional, vec!["inter".into(), "cjk".into()]);
        ctx.set_fonts(fonts);
        let words = ["好", "玩", "和好友們同在", "在", "地"];
        let ordinals = ["1", "2", "3", "4", "5"];
        let word_index = 2;
        let scale = 1.5;
        let text_factor = 1.5;
        for (width, active, focus, page, wrapped) in [
            (740.0, 0, CandidateBarFocus::Word(word_index), 11, false),
            (335.0, 1, CandidateBarFocus::Word(word_index), 11, true),
            (335.0, word_index, CandidateBarFocus::Previous, 12, true),
            (740.0, 0, CandidateBarFocus::Word(word_index), 11, false),
        ] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width + 24.0, 390.0));
            let bar = Rect::from_min_size(
                pos2(11.37, 271.25), vec2(width, CANDIDATE_BAR_HEIGHT_CSS * scale),
            );
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point =
                Some(1.42);
            let mut layout = None;
            let mut out = ctx.run_ui(raw, |ui| {
                let p = ui.painter();
                for word in words {
                    assert!(p.fonts_mut(|fonts| fonts.has_glyphs(&ime_word_font(scale, text_factor), word)),
                        "CJK fixture must cover all original candidate glyphs: {word}");
                }
                let lay = layout_candidate_bar_measured(p, bar, &words, page, 12, scale, text_factor);
                paint_candidate_bar(
                    p, &lay, CandidateBarStatus::Editing { spelling: "hehaoyou", limit: None },
                    &words, active, Some(focus), page, 12, scale,
                );
                layout = Some(lay);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let lay = layout.expect("painted layout");
            let bounded_ink = |label: &str, cell: Rect| {
                out.shapes.iter().find_map(|shape| {
                    let egui::Shape::Text(t) = &shape.shape else { return None };
                    let ink = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                    (shape.clip_rect == cell && t.galley.text() == label && !t.galley.elided
                        && ink.is_positive() && cell.contains_rect(ink))
                        .then_some(t.galley.rows.len())
                }).unwrap_or_else(|| panic!("missing complete {label} ink at width {width}: {cell:?}"))
            };
            let filled = |cell: Rect, color: Color32| {
                out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                    if r.rect == cell && r.fill == color && shape.clip_rect.contains_rect(cell)))
            };
            let mut cells = vec![lay.preedit_rect, lay.prev_btn];
            cells.extend_from_slice(&lay.candidate_rects);
            cells.extend([lay.next_btn, lay.page_rect]);
            for (i, cell) in cells.iter().enumerate() {
                assert!(cell.is_positive() && bar.contains_rect(*cell));
                assert!(cells[i + 1..].iter().all(|other| !cell.intersect(*other).is_positive()));
            }
            assert_eq!(lay.candidate_rects.len(), words.len());
            assert_eq!(lay.page_rect.right(), bar.right());
            for (idx, slot) in lay.candidate_rects.iter().copied().enumerate() {
                let gutter = ime_ordinal_width(scale, text_factor).min(slot.width() * 0.25);
                let split_x = slot.left() + gutter;
                let ordinal = Rect::from_min_max(slot.min, pos2(split_x, slot.bottom()));
                let word_bounds = Rect::from_min_max(pos2(split_x, slot.top()), slot.max);
                assert_eq!(bounded_ink(ordinals[idx], ordinal), 1);
                let rows = bounded_ink(words[idx], word_bounds);
                if idx == word_index {
                    assert_eq!(rows, if wrapped { 2 } else { 1 });
                }
                let color = if focus == CandidateBarFocus::Word(idx) {
                    Color32::WHITE
                } else if idx == active {
                    STEAM_OSK_ACCENT_BLUE
                } else {
                    STEAM_OSK_DARK_INK
                };
                assert!(filled(slot, color), "candidate highlight at {idx}/{width}");
            }
            assert_eq!(bounded_ink("<", lay.prev_btn), 1);
            assert_eq!(bounded_ink(">", lay.next_btn), 1);
            assert_eq!(bounded_ink(&format!("{page}/12"), lay.page_rect), 1);
            if focus == CandidateBarFocus::Previous {
                assert!(filled(lay.prev_btn, Color32::WHITE));
                assert!(!filled(lay.next_btn, Color32::WHITE), "disabled next cannot own focus");
            }
        }
    }


    #[test]
    fn m49v_search_caret_and_candidate_ink_follow_live_page_then_retire() {
        use crate::bigpicture::steam_ui::chrome::launcher_caret::{
            launcher_caret_from_paint, visible_single_line_origin,
        };

        let ctx = text_only();
        let mut fonts = FontDefinitions::empty();
        fonts.font_data.insert(
            "inter".into(),
            Arc::new(FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
            ))),
        );
        fonts.font_data.insert(
            "cjk".into(),
            Arc::new(FontData::from_static(include_bytes!(
                "sort_font_w52/DroidSansFallback-W52.ttf"
            ))),
        );
        fonts.families.insert(FontFamily::Proportional, vec!["inter".into(), "cjk".into()]);
        ctx.set_fonts(fonts);
        let mut textures = crate::test_textures::FrameTextures::default();

        let text = format!("{}\u{4f60}\u{597d}ZX", "long search draft ".repeat(20));
        let end = text.chars().count();
        let cases: [(&[&str], usize, usize, Option<CandidateBarFocus>, bool); 5] = [
            (&["\u{4f60}", "\u{597d}", "\u{4f60}\u{597d}"], 1, 0,
                Some(CandidateBarFocus::Word(2)), true),
            (&["\u{597d}\u{4f60}"], 2, 0, Some(CandidateBarFocus::Word(0)), true),
            (&[], 0, 0, None, true),
            (&[], 0, 0, None, false),
            (&["\u{597d}\u{597d}", "\u{4f60}"], 1, 1, Some(CandidateBarFocus::Word(0)), true),
        ];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(780.0, 490.0));
        let editor = Rect::from_min_max(pos2(42.5, 31.25), pos2(268.5, 77.25));

        for (scale, dpr, width, text_factor) in [
            (1.0, 1.0, 650.0, 1.0),
            (1.42, 1.42, 490.0, 1.0),
            (1.5, 1.5, 420.0, 1.5),
        ] {
            let rail = Rect::from_min_size(pos2(15.25, 288.75), vec2(width, 28.0 * scale));
            for (step, &(labels, page, active, focus, shown)) in cases.iter().enumerate() {
                let current = if shown { rail } else { Rect::NOTHING };
                let page_count = if page > 0 { 2 } else { 0 };
                let raw = if labels.is_empty() { "zz" } else { "ni" };
                let stop = if step == 1 || step == 2 { end - 2 } else { end };
                let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(dpr);
                let mut frame_data = None;
                let mut out = ctx.run_ui(input, |ui| {
                    let p = ui.painter();
                    let editor_painter = p.with_clip_rect(editor);
                    let galley = editor_painter.layout_no_wrap(
                        text.clone(), FontId::proportional(15.0 * text_factor), Color32::WHITE,
                    );
                    let boundary = galley.pos_from_cursor(egui::text::CCursor::new(stop)).min.x;
                    let origin = pos2(
                        visible_single_line_origin(editor.left(), boundary, editor, 2.0, 4.0),
                        editor.center().y - galley.size().y * 0.5,
                    );
                    let cursor = pos2(origin.x + boundary, editor.center().y);
                    editor_painter.galley(origin, galley.clone(), Color32::WHITE);
                    editor_painter.line_segment(
                        [cursor - vec2(0.0, 8.0), cursor + vec2(0.0, 8.0)],
                        egui::Stroke::new(2.0, Color32::WHITE),
                    );
                    let picked = [editor.top() + 1.0, editor.bottom() - 1.0].map(|y| {
                        launcher_caret_from_paint(&text, &galley, origin, pos2(cursor.x, y))
                    });

                    let covered = labels.iter().all(|word| {
                        p.fonts_mut(|f| f.has_glyphs(&ime_word_font(scale, text_factor), word))
                    });
                    let layout = layout_candidate_bar_measured(p, current, labels, page, page_count, scale, text_factor);
                    paint_candidate_bar(p, &layout, CandidateBarStatus::Editing { spelling: raw, limit: None },
                        labels, active, focus, page, page_count, scale);
                    frame_data = Some((origin, cursor, picked, covered, layout));
                });
                textures.with_frame(&mut out, |_, output| {
                    let (origin, cursor, picked, covered, layout) = frame_data.expect("rendered frame");
                    assert!(covered, "checked-in font must cover visible Chinese words");
                    assert!(origin.x < editor.left(), "long draft must actually scroll");
                    assert_eq!(picked, [stop, stop], "painted caret lost touch column at step {step}");
                    assert!(cursor.x - 1.0 >= editor.left() && cursor.x + 1.0 <= editor.right());
                    assert!(output.shapes.iter().any(|s| {
                        matches!(&s.shape, egui::Shape::Text(t)
                            if t.galley.text() == text && t.pos == origin && s.clip_rect == editor)
                    }), "editor's clip or paint origin changed");
                    assert_eq!(layout.candidate_rects.len(), labels.len());
                    let has_text = |needle: &str, cell: Rect| {
                        output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                            if t.galley.text() == needle && !t.galley.elided
                                && cell.contains_rect(s.clip_rect)
                                && s.clip_rect.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2()))))
                    };
                    if !shown {
                        assert!(!output.shapes.iter().any(|s| rail.intersect(s.clip_rect).is_positive()),
                            "closed rail still emitted a candidate shape");
                        return;
                    }
                    let has_face = |cell: Rect, ink: Color32| {
                        output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                            if r.rect == cell && r.fill == ink && s.clip_rect.contains_rect(cell)))
                    };
                    if labels.is_empty() {
                        assert!(has_text(raw, rail));
                        for stale in ["1", "2", "3", "1/2", "2/2", "\u{597d}\u{4f60}"] {
                            assert!(!has_text(stale, rail), "unmatched preedit leaked {stale}");
                        }
                    } else {
                        let page_label = format!("{page}/{page_count}");
                        assert!(has_text(&page_label, layout.page_rect));
                        for (i, &slot) in layout.candidate_rects.iter().enumerate() {
                            assert!(rail.contains_rect(slot) && slot.is_positive());
                            assert_eq!(layout.candidate_rects.iter().position(|r| r.contains(slot.center())), Some(i));
                            assert!(has_text(labels[i], slot), "candidate ink detached from hit slot {i} at step {step}");
                            assert!(has_face(slot, if focus == Some(CandidateBarFocus::Word(i)) {
                                Color32::WHITE
                            } else if active == i {
                                STEAM_OSK_ACCENT_BLUE
                            } else {
                                STEAM_OSK_DARK_INK
                            }), "highlight not bound to current measured slot {i} at step {step}");
                        }
                        if step == 1 {
                            assert!(!has_text("2", rail) && !has_text("3", rail),
                                "short final page kept absent candidate ordinals");
                        }
                    }
                });
            }
        }
    }

    #[test]
    fn m53p_narrow_pinyin_keeps_visible_ordinals_with_their_live_words() {
        let ctx = egui::Context::default();
        let mut fonts = FontDefinitions::empty();
        fonts.font_data.insert("inter".into(), Arc::new(FontData::from_static(include_bytes!(
            "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
        ))));
        fonts.font_data.insert("cjk".into(), Arc::new(FontData::from_static(include_bytes!(
            "sort_font_w52/DroidSansFallback-W52.ttf"
        ))));
        fonts.families.insert(FontFamily::Proportional, vec!["inter".into(), "cjk".into()]);
        ctx.set_fonts(fonts);

        // Synthetic content from the checked-in CJK subset: one long
        // candidate alongside much shorter candidates in the same rail.
        let title = "\u{548c}\u{597d}\u{53cb}\u{5011}\u{5728}\u{661f}\u{661f}\u{91cc}\u{73a9}";
        let first = [title, "\u{548c}\u{597d}\u{53cb}\u{4eec}\u{73a9}", "\u{6211}\u{548c}\u{53cb}",
            "\u{597d}\u{73a9}", "\u{5728}\u{5730}"];
        let second = ["\u{4f60}", "\u{6211}", "\u{4ed6}", "\u{5011}", "\u{597d}"];
        let page_count = 4;

        // A long first-page word narrows its real neighboring cells; check
        // both automatic CSS and separately enlarged OSK pixel geometry.
        let frames = [(240.0, 1.42), (240.0, 1.5), (960.0, 1.5), (240.0, 1.5)];
        for (step, (width, scale)) in frames.into_iter().enumerate() {
            let (page, words) = if step == 3 { (2, &second) } else { (1, &first) };
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width + 24.0, 650.0));
            let rail = Rect::from_min_size(
                pos2(11.37, 450.23), vec2(width, CANDIDATE_BAR_HEIGHT_CSS * scale),
            );
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point =
                Some(1.42);
            let mut layout = None;
            let mut covered = false;
            let mut output = ctx.run_ui(raw, |ui| {
                let p = ui.painter();
                covered = words.iter().all(|word| p.fonts_mut(|f|
                    f.has_glyphs(&ime_word_font(scale, 1.5), word)));
                let current = layout_candidate_bar_measured(
                    p, rail, words, page, page_count, scale, 1.5,
                );
                paint_candidate_bar(
                    p, &current, CandidateBarStatus::Editing { spelling: "hehaoyoumen", limit: None },
                    words, 0, Some(CandidateBarFocus::Word(3)), page, page_count, scale,
                );
                layout = Some(current);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert!(covered, "recorded candidates must have their actual glyphs");
            let layout = layout.expect("current frame layout");
            let ink = |label: &str, cell: Rect, full: bool| {
                output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.text() == label && (!full || !t.galley.elided)
                        && cell.contains_rect(shape.clip_rect)
                        && t.galley.mesh_bounds.is_positive()
                        && shape.clip_rect.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2()))))
            };
            assert_eq!(layout.candidate_rects.len(), words.len());
            assert!(ink(&format!("{}/{}", page, page_count), layout.page_rect, true));
            assert!(ink(">", layout.next_btn, true));
            if step == 3 {
                assert!(!ink(title, rail, false), "previous page ink must retire");
                assert!(ink("<", layout.prev_btn, true));
            }
            for (idx, (&word, &cell)) in words.iter().zip(&layout.candidate_rects).enumerate() {
                assert!(cell.is_positive() && rail.contains_rect(cell));
                assert_eq!(layout.candidate_rects.iter().position(|r| r.contains(cell.center())), Some(idx));
                assert!(ink(&(idx + 1).to_string(), cell, true),
                    "live ordinal {} disappeared at CSS scale {scale}, width {width}, page {}", idx + 1, page);
                assert!(ink(word, cell, step >= 2 || idx >= 3),
                    "candidate {idx} not painted inside its own slot");
            }
        }
    }

}
