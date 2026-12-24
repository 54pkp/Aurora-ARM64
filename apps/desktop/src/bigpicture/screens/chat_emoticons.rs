//! Big Picture chat emoticon & emoji picker tray plus live draft preview.
//!
//! Combines cached owned Steam Community emoticons (AppID 753, context 6),
//! curated Steam emoticons, and quick Unicode emoji into a 6-column focusable
//! tray with caret-safe insertion and an inline draft preview strip.

use super::super::focus::{Dir, Place};
use super::super::osk::{self, OskState};
use super::super::paint;
use super::super::steam_skin::SpPalette;
use super::super::steam_ui::modals::zoo;
use super::super::{BigPicture, Frame};
use egui::{Align2, Color32, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use model::AppId;
use std::collections::HashSet;
use ui::steam_text::{self, Piece};
#[cfg(test)]
use ui::steam_text::Mode;
use ui::{icons, widgets as w};

pub(super) const STEAM_COMMUNITY_APP_ID: AppId = 753;
pub(super) const STEAM_COMMUNITY_CONTEXT_ID: u64 = 6;
pub(super) const TRAY_COLS: usize = 6;
const MAX_OWNED_EMOTICONS: usize = 24;
const MAX_DRAFT_CHARS: usize = 4096;

pub(super) const CURATED_EMOTICONS: &[&str] = &[
    "steamhappy",
    "steamsad",
    "steamthumbsup",
    "steamfacepalm",
    "steammocking",
    "steambored",
    "steamheart",
    "steamsalty",
    "steamthis",
    "steamthumbsdown",
    "steamsunny",
    "steamdance",
];

pub(super) const QUICK_EMOJIS: &[&str] = &[
    "😀", "😂", "😊", "😍", "😎", "🤔",
    "😢", "😡", "👍", "👎", "❤️", "🔥",
    "🎮", "🎉", "⭐", "💯", "🙏", "✨",
];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum PickerItem {
    Emoticon { name: String },
    Emoji { glyph: &'static str, file: String },
}

impl PickerItem {
    pub(super) fn token(&self) -> String {
        match self {
            Self::Emoticon { name } => format!(":{name}:"),
            Self::Emoji { glyph, .. } => (*glyph).to_owned(),
        }
    }
}

pub(super) fn button_id() -> Id {
    Id::unique("bp-chat-emoticon")
}

pub(super) fn item_id(index: usize) -> Id {
    Id::unique(("bp-chat-emoticon-item", index))
}

pub(super) fn first_item_id() -> Id {
    item_id(0)
}

/// Whether parsed chat pieces contain any inline media (emoticons, stickers, or emoji).
pub(super) fn has_preview_media(pieces: &[Piece]) -> bool {
    pieces
        .iter()
        .any(|p| matches!(p, Piece::Emoticon(..) | Piece::Emoji(..) | Piece::Sticker(..)))
}

/// Minimum bubble `(width, height)` for a chat message containing inline media,
/// ensuring enlarged `pic_only` emoji/emoticon bubbles never clip or wrap prematurely.
pub(super) fn media_bubble_min_size(pieces: &[Piece], font_size: f32, s: f32, wrap: f32) -> egui::Vec2 {
    let media_count = pieces
        .iter()
        .filter(|p| matches!(p, Piece::Emoticon(..) | Piece::Emoji(..)))
        .count();
    let has_sticker = pieces.iter().any(|p| matches!(p, Piece::Sticker(..)));
    let pic_only = media_count > 0
        && media_count <= 3
        && !has_sticker
        && pieces.iter().all(|p| match p {
            Piece::Text(t, _) => t.trim().is_empty(),
            Piece::Emoticon(..) | Piece::Emoji(..) => true,
            _ => false,
        });
    let pad_x = 36.0 * s;
    let pad_y = 24.0 * s;
    let max_w = wrap + pad_x;
    if pic_only {
        let side = (font_size * 2.6).round();
        // show_pieces uses a wrapped row and a two-point vertical gap.
        // Reserving the width but only one row's height used to clip row two.
        let per_row = ((wrap / side.max(1.0)).floor() as usize).max(1);
        let rows = media_count.div_ceil(per_row);
        let min_w = (side * media_count as f32 + pad_x).min(max_w.max(side + pad_x));
        vec2(min_w, rows as f32 * side + (rows - 1) as f32 * 2.0 + pad_y)
    } else if has_sticker {
        let min_w = (128.0 + pad_x).min(max_w);
        vec2(min_w, 128.0 + pad_y)
    } else if media_count > 0 {
        let side = (font_size * 1.35).round();
        let min_w = (side * media_count.min(3) as f32 + pad_x).min(max_w);
        vec2(min_w, side + pad_y)
    } else {
        egui::Vec2::ZERO
    }
}

fn is_valid_emoticon_name(name: &str) -> bool {
    (2..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && name.bytes().any(|b| b.is_ascii_alphabetic())
}

fn unwrap_colon_token(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    for delim in [':', 'ː'] {
        if let Some(inner) = trimmed.strip_prefix(delim).and_then(|s| s.strip_suffix(delim))
            && is_valid_emoticon_name(inner)
        {
            return Some(inner);
        }
    }
    None
}

/// Extract a valid Steam emoticon name from a cached AppID 753 context 6 inventory item.
pub(super) fn extract_inventory_emoticon_name(item: &model::InventoryItem) -> Option<String> {
    let looks_like_emoticon = item.kind.to_ascii_lowercase().contains("emoticon")
        || item.tags.iter().any(|(cat, tag, _)| {
            cat.eq_ignore_ascii_case("item_class")
                && (tag.eq_ignore_ascii_case("emoticon") || tag.eq_ignore_ascii_case("item_class_4"))
        })
        || unwrap_colon_token(&item.name).is_some();
    if !looks_like_emoticon {
        return None;
    }
    if let Some(name) = unwrap_colon_token(&item.name) {
        return Some(name.to_owned());
    }
    let market = item.market_hash_name.trim();
    if let Some(name) = unwrap_colon_token(market) {
        return Some(name.to_owned());
    }
    if let Some((_, suffix)) = market.split_once('-')
        && let Some(name) = unwrap_colon_token(suffix)
    {
        return Some(name.to_owned());
    }
    None
}

pub(super) fn collect_items_from_inventory(inv: Option<&model::Inventory>) -> Vec<PickerItem> {
    let mut items = Vec::with_capacity(CURATED_EMOTICONS.len() + QUICK_EMOJIS.len() + 8);
    let mut seen_emoticons: HashSet<String> = HashSet::new();

    if let Some(inv) = inv
        && inv.error.is_none()
    {
        let mut owned = 0usize;
        for item in &inv.items {
            if owned >= MAX_OWNED_EMOTICONS {
                break;
            }
            if let Some(name) = extract_inventory_emoticon_name(item)
                && seen_emoticons.insert(name.to_ascii_lowercase())
            {
                items.push(PickerItem::Emoticon { name });
                owned += 1;
            }
        }
    }

    for &name in CURATED_EMOTICONS {
        if seen_emoticons.insert(name.to_ascii_lowercase()) {
            items.push(PickerItem::Emoticon {
                name: name.to_owned(),
            });
        }
    }

    for &glyph in QUICK_EMOJIS {
        if let Some((_, file)) = steam_text::emoji_at(glyph) {
            items.push(PickerItem::Emoji { glyph, file });
        }
    }

    items
}

pub(super) fn collect_items(state: &client::State) -> Vec<PickerItem> {
    let inv = (state.steam_id != 0)
        .then(|| {
            state
                .inventories
                .get(&(state.steam_id, STEAM_COMMUNITY_APP_ID, STEAM_COMMUNITY_CONTEXT_ID))
        })
        .flatten();
    collect_items_from_inventory(inv)
}

/// Insert an emoticon or emoji token at `osk.caret` without splitting UTF-8.
/// Adds a leading space before `:emoticon:` if the character immediately before
/// the caret is ASCII alphanumeric (matching `steam_text::parse` word boundary rules).
pub(super) fn insert_token(osk: &mut OskState, text: &mut String, token: &str) -> bool {
    use crate::builtin::chat_render::chat_token_len;
    let count = if osk.selected_all { 0 } else { text.chars().count() };
    let mut caret = osk.caret.min(count);
    if !osk.selected_all {
        // The OSK indexes scalar values. Snap a caret inside an existing
        // emoticon/emoji to its right edge, not between a joiner and its glyph.
        let mut pos = 0;
        let mut rest = text.as_str();
        while pos < caret {
            let ch = rest.chars().next().expect("caret clamped to draft");
            let n = chat_token_len(rest).unwrap_or(ch.len_utf8());
            pos += rest[..n].chars().count();
            rest = &rest[n..];
        }
        caret = pos;
    }
    let needs_space = token.starts_with([':', 'ː']) && caret > 0
        && text.chars().nth(caret - 1).is_some_and(|c| c.is_ascii_alphanumeric());
    // The generic text editor truncates at the scalar limit. Picker tokens
    // must be all-or-nothing; a partial delimiter/selector changes meaning.
    if count + usize::from(needs_space) + token.chars().count() > MAX_DRAFT_CHARS { return false; }
    osk.caret = caret;
    if needs_space {
        osk::insert_text_at_caret(osk, text, &format!(" {token}"), Some(MAX_DRAFT_CHARS), false)
    } else {
        osk::insert_text_at_caret(osk, text, token, Some(MAX_DRAFT_CHARS), false)
    }
}

/// Paint a compact inline preview strip above the composer when the draft contains
/// `:emoticon:` tokens, stickers, or Unicode emoji. Returns total vertical height consumed.
pub(super) fn draw_draft_preview(
    ui: &mut Ui,
    f: &Frame,
    left: f32,
    right: f32,
    bottom: f32,
    draft: &str,
    steam_skin: bool,
) -> f32 {
    if draft.trim().is_empty() {
        return 0.0;
    }
    let pieces = crate::builtin::chat_render::chat_pieces(draft);
    if !has_preview_media(&pieces) && !steam_text::has_rich_content(&pieces) {
        return 0.0;
    }
    let s = f.s;
    let strip_h = 52.0 * s;
    let gap = 10.0 * s;
    let rect = Rect::from_min_max(pos2(left, bottom - strip_h), pos2(right, bottom));
    let p = ui.painter().clone();
    let rad = paint::radius(if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 14.0 * s });
    let fill = if steam_skin {
        SpPalette::GREYNEUTRAL_6
    } else {
        Color32::from_black_alpha(110)
    };
    let border = if steam_skin {
        SpPalette::GREYNEUTRAL_8
    } else {
        f.t.border
    };
    p.rect_filled(rect, rad, fill);
    p.rect_stroke(rect, rad, Stroke::new(1.0 * s, border), StrokeKind::Inside);

    let label = t!("Preview");
    let label_font = w::font_semibold(16.0 * s);
    let label_col = if steam_skin {
        SpPalette::GREYNEUTRAL_12
    } else {
        f.t.text_dim
    };
    let label_galley = p.layout_no_wrap(label.to_owned(), label_font, label_col);
    let label_w = label_galley.size().x;
    p.galley(
        pos2(rect.left() + 16.0 * s, rect.center().y - label_galley.size().y * 0.5),
        label_galley,
        label_col,
    );

    let content_left = rect.left() + 16.0 * s + label_w + 14.0 * s;
    let content_rect = Rect::from_min_max(
        pos2(content_left, rect.top() + 8.0 * s),
        pos2(rect.right() - 16.0 * s, rect.bottom() - 8.0 * s),
    );
    if content_rect.is_positive() {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(content_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.set_clip_rect(child.clip_rect().intersect(content_rect));
        let skin_t = steam_skin.then(|| super::super::steam_skin_modals::steam_surface_theme(&f.t));
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        let preview_fg = if steam_skin { SpPalette::HIGH_EMPHASIS } else { f.t.text };
        let _ = steam_text::show_pieces(&mut child, pt, &pieces, 20.0 * s, preview_fg);
    }

    strip_h + gap
}

fn emoticon_cell_fg(steam_skin: bool, focused: bool, theme: &ui::Theme) -> Color32 {
    if steam_skin {
        if focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS }
    } else {
        theme.text
    }
}

fn apply_cell_focus_ring(bp: &mut BigPicture, cell: Rect, s: f32, steam_skin: bool, focused: bool) {
    if !focused {
        return;
    }
    if steam_skin {
        bp.focus.hide_ring();
    } else {
        bp.focus.ring_around(cell, 10.0 * s);
    }
}

/// Move across the whole collection, not just the rows visible on this frame.
/// Horizontal movement follows reading order; vertical movement wraps in the
/// same column. B/Y still close the picker in the host.
fn tray_next(index: usize, count: usize, cols: usize, dir: Dir) -> Option<usize> {
    if index >= count || cols == 0 { return None; }
    let col = index % cols;
    let row = index / cols;
    let rows_in_col = (count - 1 - col) / cols + 1;
    Some(match dir {
        Dir::Left => if index == 0 { count - 1 } else { index - 1 },
        Dir::Right => (index + 1) % count,
        Dir::Up => ((row + rows_in_col - 1) % rows_in_col) * cols + col,
        Dir::Down => ((row + 1) % rows_in_col) * cols + col,
    })
}

#[derive(Clone, Copy)]
struct TrayCursor {
    scope: Id,
    frame: u64,
    index: usize,
    item: Id,
    owns: bool,
}

// A pointer hover can change Focus.current while cells register. Only a sealed
// snapshot after registration may paint a highlight or consume an activation.
fn chosen_cell(focused: Option<Id>, cell: Id, activated: bool, accept: bool) -> (bool, bool) {
    let selected = focused == Some(cell);
    (selected, selected && activated && accept)
}

/// Draw a paged picker, keeping the active controller cell in view.
/// Returns `(consumed_height, picked_token)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_tray(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &Frame,
    left: f32,
    right: f32,
    bottom: f32,
    head_bottom: f32,
    steam_skin: bool,
) -> (f32, Option<String>) {
    let s = f.s;
    let items = collect_items(&f.app.state);
    if items.is_empty() {
        return (0.0, None);
    }

    let pad_x = 14.0 * s;
    let pad_y = 12.0 * s;
    let header_h = 28.0 * s;
    let gap = 8.0 * s;
    let cell_h = 52.0 * s;

    let avail_h = (bottom - head_bottom - 120.0 * s).max(header_h + pad_y * 2.0 + cell_h);
    let max_rows = (((avail_h - header_h - pad_y * 2.0 + gap) / (cell_h + gap)).floor() as usize)
        .clamp(2, 5);
    let grid_w = (right - left - pad_x * 2.0).max(1.0);
    let cols = (((grid_w + gap) / (44.0 * s + gap)).floor() as usize).clamp(1, TRAY_COLS);
    let capacity = max_rows * cols;
    let frame = ui.ctx().cumulative_frame_nr();
    let cache_key = Id::unique(("bp-chat-picker-cursor", bp.in_game()));
    let scope = Id::unique((f.app.state.steam_id, bp.chat_for));
    let prior = ui.ctx().data(|d| d.get_temp::<TrayCursor>(cache_key))
        .filter(|c| c.scope == scope && frame.saturating_sub(c.frame) <= 1 && c.index < items.len());
    let current = (0..items.len()).find(|&i| bp.focus.current == Some(item_id(i)));
    let stable = prior.filter(|c| Id::unique(&items[c.index]) == c.item);
    let mut index = current.or(stable.map(|c| c.index)).unwrap_or(0);
    if let Some(prev) = stable {
        if prev.frame == frame {
            index = prev.index;
        } else if let Some(dir) = bp.focus.last_dir.filter(|_| prev.owns && ui.is_enabled() && !bp.focus.by_pointer) {
            // begin_frame has already run nearest-neighbour on last frame's
            // page. Use the prior picker item, not that tentative result.
            index = tray_next(prev.index, items.len(), cols, dir).unwrap_or(0);
            bp.focus.current = Some(item_id(index));
            bp.focus.moved = true;
        }
    }
    let start = index / capacity * capacity;
    let visible_count = (items.len() - start).min(capacity);
    let rows = visible_count.div_ceil(cols);
    let grid_h = rows as f32 * cell_h + rows.saturating_sub(1) as f32 * gap;
    let tray_h = pad_y * 2.0 + header_h + 8.0 * s + grid_h;
    let tray = Rect::from_min_max(pos2(left, bottom - tray_h), pos2(right, bottom));

    let p = ui.painter().clone();
    let rad = paint::radius(if steam_skin { zoo::MODAL_DIALOG_RADIUS_CSS * s } else { 16.0 * s });
    let fill = if steam_skin {
        SpPalette::GREYNEUTRAL_2
    } else {
        Color32::from_black_alpha(150)
    };
    let border = if steam_skin {
        SpPalette::GREYNEUTRAL_8
    } else {
        f.t.border
    };
    p.rect_filled(tray, rad, fill);
    p.rect_stroke(tray, rad, Stroke::new(1.0 * s, border), StrokeKind::Inside);

    let title = format!("{}  {}", icons::SPARKLE, t!("Emoticons"));
    let title_col = if steam_skin { SpPalette::HIGH_EMPHASIS } else { f.t.text };
    let hint_col = if steam_skin {
        SpPalette::GREYNEUTRAL_12
    } else {
        f.t.text_dim
    };
    let header_y = tray.top() + pad_y + header_h * 0.5;
    paint::line(
        &p,
        pos2(tray.left() + pad_x, header_y),
        Align2::LEFT_CENTER,
        &title,
        w::font_semibold(18.0 * s),
        title_col,
        (tray.width() * 0.5).max(120.0 * s),
    );
    paint::line(
        &p,
        pos2(tray.right() - pad_x, header_y),
        Align2::RIGHT_CENTER,
        t!("Insert emoticon"),
        w::font(16.0 * s),
        hint_col,
        (tray.width() * 0.45).max(120.0 * s),
    );

    let grid_top = tray.top() + pad_y + header_h + 8.0 * s;
    let cell_w = ((grid_w - gap * (cols - 1) as f32) / cols as f32).max(1.0);
    let clip = ui.clip_rect().intersect(tray);
    let cell_rad = paint::radius(if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 10.0 * s });

    let mut picked = None;
    let mut cells = Vec::with_capacity(visible_count);
    for pos in 0..visible_count {
        let idx = start + pos;
        let row = pos / cols;
        let col = pos % cols;
        let x = tray.left() + pad_x + col as f32 * (cell_w + gap);
        let y = grid_top + row as f32 * (cell_h + gap);
        let cell = Rect::from_min_size(pos2(x, y), vec2(cell_w, cell_h));
        let hit = bp.focus.item(ui, item_id(idx), cell, clip, Place::Page);
        cells.push((idx, cell, hit.activated, hit.glow));
    }
    let final_focus = bp.focus.current;
    let accept = stable.is_some_and(|prev| prev.frame < frame)
        && bp.focus.last_dir.is_none() && ui.ctx().current_pass_index() == 0;
    for (idx, cell, activated, glow) in cells {
        let item = &items[idx];
        let (focused, select) = chosen_cell(final_focus, item_id(idx), activated, accept);
        if focused { index = idx; }
        apply_cell_focus_ring(bp, cell, s, steam_skin, focused);

        if steam_skin {
            let cell_fill = if focused {
                SpPalette::FOCUS_BG
            } else {
                SpPalette::GREYNEUTRAL_6
            };
            p.rect_filled(cell, cell_rad, cell_fill);
            if !focused {
                p.rect_stroke(
                    cell,
                    cell_rad,
                    Stroke::new(1.0, SpPalette::GREYNEUTRAL_8),
                    StrokeKind::Inside,
                );
            }
        } else {
            p.rect_filled(cell, cell_rad, w::mix(f.t.surface, f.t.surface_hover, if focused { glow } else { 0.0 }));
        }

        let fg = emoticon_cell_fg(steam_skin, focused, &f.t);
        let icon_side = (cell_h - 14.0 * s).max(24.0 * s);
        let icon_rect = Rect::from_center_size(cell.center(), vec2(icon_side, icon_side));

        match item {
            PickerItem::Emoticon { name } => {
                let url = steam_text::emoticon_url(name, true);
                if !w::paint_contain(ui, icon_rect, &url, Align2::CENTER_CENTER) {
                    paint::line(
                        &p,
                        cell.center(),
                        Align2::CENTER_CENTER,
                        &format!(":{name}:"),
                        w::font(14.0 * s),
                        fg,
                        cell.width() - 8.0 * s,
                    );
                }
            }
            PickerItem::Emoji { glyph, file } => {
                let url = steam_text::emoji_url(file);
                if !w::paint_contain(ui, icon_rect, &url, Align2::CENTER_CENTER) {
                    p.text(cell.center(), Align2::CENTER_CENTER, *glyph, w::font(24.0 * s), fg);
                }
            }
        }

        if select { picked = Some(item.token()); }
    }
    let owns = bp.focus.current == Some(item_id(index));
    ui.ctx().data_mut(|d| d.insert_temp(cache_key, TrayCursor { scope, frame, index, item: Id::unique(&items[index]), owns }));

    (tray_h + 10.0 * s, picked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave3_picker_visits_every_item_and_wraps_partial_columns() {
        for cols in 1..=TRAY_COLS {
            for count in 1..=54 {
                let mut i = 0;
                for expected in 0..count {
                    assert_eq!(i, expected);
                    let right = tray_next(i, count, cols, Dir::Right).unwrap();
                    assert_eq!(tray_next(right, count, cols, Dir::Left), Some(i));
                    let down = tray_next(i, count, cols, Dir::Down).unwrap();
                    assert_eq!(down % cols, i % cols);
                    assert_eq!(tray_next(down, count, cols, Dir::Up), Some(i));
                    i = right;
                }
                assert_eq!(i, 0);
            }
        }
        assert_eq!(tray_next(0, 0, 6, Dir::Right), None);
    }

    #[test]
    fn quick_emojis_all_parse_as_steam_text_emoji() {
        for &glyph in QUICK_EMOJIS {
            assert!(steam_text::emoji_at(glyph).is_some(), "missing Twemoji mapping for {glyph}");
            let pieces = steam_text::parse(glyph, Mode::Chat);
            assert!(has_preview_media(&pieces), "expected inline media for {glyph}");
        }
    }

    #[test]
    fn curated_emoticons_all_parse_as_steam_text_emoticon() {
        for &name in CURATED_EMOTICONS {
            let token = format!(":{name}:");
            let pieces = steam_text::parse(&token, Mode::Chat);
            assert!(
                pieces.iter().any(|p| matches!(p, Piece::Emoticon(n, _) if n == name)),
                "failed to parse curated emoticon {token}"
            );
        }
    }

    #[test]
    fn inventory_emoticon_extraction_handles_owned_and_ignores_non_emoticons() {
        let owned = model::InventoryItem {
            name: ":portal2:".into(),
            kind: "Uncommon Emoticon".into(),
            ..Default::default()
        };
        assert_eq!(extract_inventory_emoticon_name(&owned).as_deref(), Some("portal2"));

        let market_prefixed = model::InventoryItem {
            name: "Party Hat".into(),
            kind: "Emoticon".into(),
            market_hash_name: "753-:partyhat:".into(),
            ..Default::default()
        };
        assert_eq!(extract_inventory_emoticon_name(&market_prefixed).as_deref(), Some("partyhat"));

        let trading_card = model::InventoryItem {
            name: "Gordon Freeman".into(),
            kind: "Trading Card".into(),
            market_hash_name: "220-Gordon Freeman".into(),
            ..Default::default()
        };
        assert_eq!(extract_inventory_emoticon_name(&trading_card), None);

        let invalid = model::InventoryItem {
            name: ":../bad:".into(),
            kind: "Emoticon".into(),
            ..Default::default()
        };
        assert_eq!(extract_inventory_emoticon_name(&invalid), None);
    }

    #[test]
    fn collect_items_deduplicates_owned_and_curated_emoticons() {
        let inv = model::Inventory {
            steam_id: 42,
            app_id: STEAM_COMMUNITY_APP_ID,
            context_id: STEAM_COMMUNITY_CONTEXT_ID,
            items: vec![
                model::InventoryItem {
                    name: ":steamhappy:".into(),
                    kind: "Emoticon".into(),
                    ..Default::default()
                },
                model::InventoryItem {
                    name: ":custom_cat:".into(),
                    kind: "Rare Emoticon".into(),
                    ..Default::default()
                },
            ],
            total: 2,
            error: None,
        };
        let items = collect_items_from_inventory(Some(&inv));
        let happy_count = items
            .iter()
            .filter(|i| matches!(i, PickerItem::Emoticon { name } if name.eq_ignore_ascii_case("steamhappy")))
            .count();
        assert_eq!(happy_count, 1);
        assert!(items.iter().any(|i| matches!(i, PickerItem::Emoticon { name } if name == "custom_cat")));
        assert!(items.iter().any(|i| matches!(i, PickerItem::Emoji { glyph, .. } if *glyph == "🎮")));
    }

    #[test]
    fn insert_token_is_caret_and_utf8_safe() {
        let mut osk = OskState::default();
        let mut text = "你好世界".to_owned();
        osk.caret = 2;
        assert!(insert_token(&mut osk, &mut text, ":steamhappy:"));
        assert_eq!(text, "你好:steamhappy:世界");
        assert_eq!(osk.caret, 2 + ":steamhappy:".chars().count());

        // ASCII alphanumeric before caret inserts a separator space so steam_text parses it.
        let mut ascii = "hello".to_owned();
        osk.caret = 5;
        assert!(insert_token(&mut osk, &mut ascii, ":steamhappy:"));
        assert_eq!(ascii, "hello :steamhappy:");
        let pieces = steam_text::parse(&ascii, Mode::Chat);
        assert!(pieces.iter().any(|p| matches!(p, Piece::Emoticon(n, _) if n == "steamhappy")));

        // Emoji insertion replaces selected_all cleanly.
        osk.selected_all = true;
        assert!(insert_token(&mut osk, &mut ascii, "🎮"));
        assert_eq!(ascii, "🎮");
        assert_eq!(osk.caret, 1);
        assert!(!osk.selected_all);
    }

    #[test]
    fn insert_keeps_vs16_zwj_and_both_delimited_tokens_atomic() {
        for protected in ["❤️", "🙂‍↔️", ":happy:", "ːportal2ː"] {
            let mut text = format!("{protected}!");
            let mut osk = OskState::default();
            osk.caret = 1;
            assert!(insert_token(&mut osk, &mut text, "🎮"));
            assert_eq!(text, format!("{protected}🎮!"));
        }
        let mut text = "x".repeat(MAX_DRAFT_CHARS - 1);
        let mut osk = OskState::default();
        osk.caret = text.len();
        assert!(!insert_token(&mut osk, &mut text, "🙂‍↔️"));
        assert_eq!(text.len(), MAX_DRAFT_CHARS - 1);
        let mut text = String::from("hello");
        osk.caret = 5;
        assert!(insert_token(&mut osk, &mut text, "ːportal2ː"));
        assert_eq!(text, "hello ːportal2ː");
    }

    #[test]
    fn narrow_pic_only_bubble_reserves_every_wrapped_row() {
        let pieces = crate::builtin::chat_render::chat_pieces(":happy:ːportal2ː🙂‍↔️");
        let side = (22.0_f32 * 2.6).round();
        let min = media_bubble_min_size(&pieces, 22.0, 1.0, side * 1.5);
        assert_eq!(min.y, side * 3.0 + 4.0 + 24.0);
        assert!(min.x >= side + 36.0);
    }

    #[test]
    fn media_bubble_min_size_enlarges_pic_only_emoji_width_and_height() {
        let pieces = steam_text::parse("🎮😊", Mode::Chat);
        let min = media_bubble_min_size(&pieces, 22.0, 1.0, 500.0);
        let side = (22.0_f32 * 2.6).round();
        assert_eq!(min.x, side * 2.0 + 36.0);
        assert_eq!(min.y, side + 24.0);
    }

    #[test]
    fn pointer_after_controller_has_one_visual_owner_and_only_one_insert() {
        let ids = [item_id(0), item_id(1), item_id(2)];
        // Both previous pad focus and a later pointer target reported activation
        // while registering. Only the final, visible target gets either effect.
        let selected = ids.map(|id| chosen_cell(Some(ids[2]), id, id != ids[1], true));
        assert_eq!(selected, [(false, false), (false, false), (true, true)]);
        assert_eq!(chosen_cell(Some(ids[2]), ids[2], true, false), (true, false));
        assert_eq!(chosen_cell(None, ids[0], true, true), (false, false));
    }

    #[test]
    fn steam_skin_emoticon_cell_suppresses_outer_ring_only_when_steam_and_focused() {
        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = item_id(0);
            let cell = Rect::from_min_size(pos2(16.0, 40.0), vec2(52.0, 52.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, cell, screen, Place::Page);
                apply_cell_focus_ring(&mut bp, cell, 1.0, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 10.0, screen);
            });
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }

    #[test]
    fn steam_skin_emoticon_cell_fg_uses_sp_palette_without_theme_leak() {
        let light = ui::Theme::daylight();
        assert_eq!(emoticon_cell_fg(true, true, &light), SpPalette::FOCUS_INK);
        assert_eq!(emoticon_cell_fg(true, false, &light), SpPalette::HIGH_EMPHASIS);
        assert_eq!(emoticon_cell_fg(false, false, &light), light.text);
        assert_eq!(emoticon_cell_fg(false, true, &light), light.text);
    }
}
