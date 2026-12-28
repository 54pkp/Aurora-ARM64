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
use egui::{Align2, Color32, Id, Pos2, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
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
const MAX_QUERY_CHARS: usize = 64;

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

// The host initially focuses this entry anchor. It is never an interactive
// cell; those IDs identify an actual token in the current visit.
pub(super) fn first_item_id() -> Id {
    Id::unique("bp-chat-emoticon-entry")
}

fn item_id(scope: Id, item: &PickerItem) -> Id {
    Id::unique(("bp-chat-emoticon-item", scope, item))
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

fn community_inventory(state: &client::State) -> Option<&model::Inventory> {
    (state.steam_id != 0)
        .then(|| state.inventories.get(&(state.steam_id, STEAM_COMMUNITY_APP_ID, STEAM_COMMUNITY_CONTEXT_ID)))
        .flatten()
}

fn normalize_query(query: &str) -> String {
    query.trim().trim_matches(|ch| matches!(ch, ':' | 'ː' | '：')).trim().to_lowercase()
}

fn matching_items(
    inv: Option<&model::Inventory>, confirmed: &[String], raw_query: &str,
) -> Vec<PickerItem> {
    let mut items = collect_items_from_inventory(inv);
    let query = normalize_query(raw_query);
    if query.is_empty() {
        return items;
    }

    let mut seen: HashSet<_> = items.iter().filter_map(|item| match item {
        PickerItem::Emoticon { name } => Some(name.to_ascii_lowercase()),
        PickerItem::Emoji { .. } => None,
    }).collect();
    // The client API only exposes this list for the current confirmed login.
    // Search can find a known name beyond the tray's first-page inventory cap.
    for name in confirmed {
        if is_valid_emoticon_name(name) && seen.insert(name.to_ascii_lowercase()) {
            items.push(PickerItem::Emoticon { name: name.clone() });
        }
    }

    // Only names already authenticated by the existing inventory parser can
    // contribute display aliases. Neither alias is ever returned as a token.
    let mut alias_matches = HashSet::new();
    if let Some(inv) = inv.filter(|inv| inv.error.is_none()) {
        for item in &inv.items {
            if [&item.name, &item.market_hash_name].into_iter().any(|alias| {
                alias.chars().take(256).collect::<String>().to_lowercase().contains(&query)
            }) && let Some(name) = extract_inventory_emoticon_name(item)
            {
                alias_matches.insert(name.to_ascii_lowercase());
            }
        }
    }
    items.retain(|item| match item {
        PickerItem::Emoticon { name } => {
            let name = name.to_ascii_lowercase();
            name.contains(&query) || alias_matches.contains(&name)
        }
        PickerItem::Emoji { glyph, file } => glyph.contains(&query) || file.contains(&query),
    });
    items
}

fn tray_items(state: &client::State, query: &str) -> Vec<PickerItem> {
    let confirmed = if normalize_query(query).is_empty() {
        &[]
    } else {
        state.owned_osk_assets().map_or(&[][..], |(names, _)| names)
    };
    matching_items(community_inventory(state), confirmed, query)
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

pub(super) fn popup_fully_visible(rect: Rect, clip: Rect) -> bool {
    rect.is_positive() && rect.intersect(clip) == rect
}

// Focus::item's click can retain a previous pass's widget. Only a fresh
// physical press and release on the same current, fully visible target/box
// can authorize that click. Controller/keyboard activation stays separate.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct VisibleTap {
    armed: Option<(Id, Rect)>,
}

impl VisibleTap {
    pub(super) fn release(&mut self, ui: &Ui, targets: &[(Id, Rect)]) -> Option<Id> {
        let to_local = ui.ctx().layer_transform_from_global(ui.layer_id());
        let local = |pos| to_local.map_or(pos, |tr| tr * pos);
        ui.input(|input| self.events(
            targets, &input.raw.events, local,
            input.pointer.primary_down(), input.pointer.interact_pos(),
        ))
    }

    fn events(
        &mut self, targets: &[(Id, Rect)], events: &[egui::Event],
        local: impl Fn(Pos2) -> Pos2, down: bool, pointer: Option<Pos2>,
    ) -> Option<Id> {
        if self.armed.is_some_and(|key| !targets.contains(&key)) {
            self.armed = None;
        }
        let mut released = None;
        for event in events {
            match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                    let pos = local(*pos);
                    if *pressed {
                        self.armed = targets.iter().copied().find(|(_, rect)| rect.contains(pos));
                        released = None;
                    } else {
                        released = self.armed.take().filter(|(_, rect)| rect.contains(pos)).map(|(id, _)| id);
                    }
                }
                egui::Event::PointerMoved(pos) if self.armed.is_some_and(|(_, rect)| !rect.contains(local(*pos))) => {
                    self.armed = None;
                }
                egui::Event::PointerGone => self.armed = None,
                egui::Event::WindowFocused(false)
                | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => {
                    self.armed = None;
                    released = None;
                }
                _ => {}
            }
        }
        if !down || !pointer.is_some_and(|pos| self.armed.is_some_and(|(_, rect)| rect.contains(local(pos)))) {
            self.armed = None;
        }
        released
    }
}

pub(super) fn current_popup_activation(
    hit: &super::super::focus::Hit, id: Id, released: Option<Id>,
) -> bool {
    hit.activated
        && (!hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary))
            || released == Some(id))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TrayLayout {
    bounds: Rect,
    cols: usize,
    max_rows: usize,
    search: bool,
}

fn search_header_height(s: f32) -> f32 {
    (42.0 * s).max(paint::MIN_HIT_TARGET_PX)
}

fn tray_layout(bounds: Rect, s: f32) -> Option<TrayLayout> {
    if !s.is_finite() || s <= 0.0 || !bounds.is_positive() {
        return None;
    }
    let grid_w = bounds.width() - 28.0 * s;
    // Reserve actual header geometry before paging the result grid. Keep
    // W39's compact tray when there isn't room for two usable header targets.
    let body_available = |header_h, transcript| {
        let body_h = bounds.height() - (42.0 * s + header_h);
        let preferred = body_h - transcript;
        if preferred >= 52.0 * s { preferred } else { body_h - 40.0 * s }
    };
    // Reallocate at most 20 nominal points from W39's preferred transcript
    // reservation, without reducing its compact minimum or clipping a row.
    let search_avail = body_available(search_header_height(s), 100.0 * s);
    let search = grid_w >= (176.0 * s).max(3.0 * paint::MIN_HIT_TARGET_PX + 12.0 * s)
        && search_avail >= 52.0 * s;
    let avail = if search { search_avail } else { body_available(28.0 * s, 120.0 * s) };
    if grid_w < 44.0 * s || avail < 52.0 * s {
        return None;
    }
    let cols = (((grid_w + 8.0 * s) / (52.0 * s)).floor() as usize).min(TRAY_COLS);
    let max_rows = (((avail + 8.0 * s) / (60.0 * s)).floor() as usize).min(5);
    Some(TrayLayout { bounds, cols, max_rows, search })
}

#[derive(Clone, Copy)]
struct TrayCursor {
    scope: Id,
    frame: u64,
    listing: Id,
    layout: TrayLayout,
    index: usize,
    item: Id,
    owns: bool,
    tap: VisibleTap,
}

// A pointer hover can change Focus.current while cells register. Only a sealed
// snapshot after registration may paint a highlight or consume an activation.
fn chosen_cell(focused: Option<Id>, cell: Id, activated: bool, accept: bool) -> (bool, bool) {
    let selected = focused == Some(cell);
    (selected, selected && activated && accept)
}

/// A real local text editor for the query plus the existing Steam OSK for
/// touch/controller. No action here has a ChatTarget or a sending client.
fn edit_tray_query(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, search_id: Id, opening: bool,
) {
    let screen = f.view.intersect(ui.clip_rect());
    let s = f.s;
    if !screen.is_positive() || screen.height() < 120.0 * s {
        bp.drafts.emoticon_search.finish_edit();
        return;
    }
    let dir = bp.focus.last_dir.filter(|_| !opening && !bp.focus.by_pointer
        && bp.focus.direction_source_id() == Some(search_id));
    let press = bp.focus.take_press() && !opening && dir.is_none()
        && bp.focus.current == Some(search_id);
    let pad = bp.device == super::super::input::Device::Pad;
    let back = bp.drafts.emoticon_search.take_back();
    let input = if back {
        osk::OskInput { back: true, ..Default::default() }
    } else {
        osk::OskInput {
            dir: dir.filter(|_| pad),
            confirm: press && pad,
            rt: f.rt && !opening && dir.is_none(),
            ..Default::default()
        }
    };
    bp.focus.redirect_direction(search_id);
    bp.focus.hide_ring();
    bp.preferred = Some(search_id);
    let state = &mut bp.drafts.emoticon_search;
    let editor = search_id.with("query");
    let frame = ui.ctx().cumulative_frame_nr();
    let back_fenced = BigPicture::chat_back_frame(ui.ctx());
    let ime_cancelled = state.native_cancel_fenced(frame);
    if !back_fenced && !ime_cancelled && ui.ctx().memory(|m| m.has_focus(editor)) {
        ui.ctx().input(|i| {
            for event in &i.events {
                if let egui::Event::Ime(ime) = event {
                    state.observe_native_ime(ime);
                }
            }
        });
    }
    let margin = (12.0 * s).min(screen.width() * 0.04);
    let row_h = search_header_height(s) + 8.0 * s;
    let bar = Rect::from_min_max(
        screen.min + vec2(margin, margin),
        pos2(screen.right() - margin, screen.top() + margin + row_h),
    );
    let keyboard_screen = Rect::from_min_max(pos2(screen.left(), bar.bottom() + margin), screen.max);
    let mut close = press && !pad && !back_fenced;

    egui::Area::new(search_id.with("overlay"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .movable(false)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(screen.size());
            let area_painter = ui.painter().with_clip_rect(screen);
            area_painter.rect_filled(bar, paint::radius(8.0 * s), SpPalette::GREYNEUTRAL_2);
            let pad_x = 5.0 * s;
            let inner = bar.shrink(pad_x);
            let action_w = (inner.width() * 0.22).min(104.0 * s).max(paint::MIN_HIT_TARGET_PX);
            let done = Rect::from_min_max(pos2(inner.right() - action_w, inner.top()), inner.max);
            let clear = done.translate(vec2(-action_w - pad_x, 0.0));
            let field = Rect::from_min_max(inner.min, pos2(clear.left() - pad_x, inner.bottom()));
            let physical_edit = ui.put(field, egui::TextEdit::singleline(&mut state.query)
                .id(editor).hint_text(t!("Search")).char_limit(MAX_QUERY_CHARS)
                .interactive(!back_fenced && !ime_cancelled)
                .font(w::font(18.0 * s)).desired_width(field.width()));

            if !back_fenced && !ime_cancelled && (opening || (!physical_edit.has_focus() && !close)) {
                physical_edit.request_focus();
            }
            if physical_edit.changed() {
                state.keyboard.caret = state.query.chars().count();
                state.keyboard.selected_all = false;
                ui.ctx().request_repaint();
            }
            if ui.put(clear, egui::Button::new(t!("Clear"))).clicked() && !back_fenced {
                state.cancel_native_preedit();
                state.query.clear();
                state.keyboard = OskState::default();
                ui.ctx().request_repaint();
            }
            close |= ui.put(done, egui::Button::new(t!("Done"))).clicked() && !back_fenced;
            if !close && (!back_fenced || back) && keyboard_screen.is_positive() {
                state.keyboard.configure_private_field_pinyin(true,
                    i18n::language() == i18n::Lang::SimplifiedChinese);
                state.keyboard.sync_target(editor, &state.query);
                // A Back is cancellation, not a normal key awaiting the
                // slide-in hit gate. Only this private Back pass skips motion;
                // the only admitted operation in its batch is Back itself.
                let instant = state.keyboard.instant_menus;
                state.keyboard.instant_menus |= back;
                let actions = osk::draw_overlay(&mut state.keyboard, ui, &f.t, s,
                    keyboard_screen, f.now, t!("Done"), input);
                state.keyboard.instant_menus = instant;
                for action in actions {
                    use osk::OverlayAction::*;
                    match action {
                        Submit | Hide | Escape => { close = true; break; }
                        Char(_) | Backspace | ForwardDelete | CaretLeft | CaretRight | Home | End | SelectAll => {
                            let outcome = osk::apply_overlay_action(&mut state.keyboard, &mut state.query,
                                action, Some(MAX_QUERY_CHARS), false);
                            if outcome.changed { ui.ctx().request_repaint(); }
                        }
                        _ => {}
                    }
                }
            } else if back && !ime_cancelled {
                close = true;
            }
            if close {
                ui.memory_mut(|m| m.surrender_focus(editor));
            }
        });
    if close {
        state.finish_edit();
        if !back_fenced {
            // Native keyboard's touch Cancel/Done also retires the old footer
            // release; it must not synthesize a second Back on the next pass.
            ui.ctx().data_mut(|d| d.insert_temp(Id::unique("bp-chat-back-frame"), frame));
        }
        ui.ctx().request_repaint();
    }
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
    let Some(target) = bp.chat_for else { return (0.0, None); };
    let frame = ui.ctx().cumulative_frame_nr();
    let cache_key = Id::unique(("bp-chat-picker-cursor", bp.in_game()));
    let candidate = Rect::from_min_max(pos2(left, head_bottom), pos2(right, bottom));
    let bounds = candidate.intersect(ui.clip_rect()).intersect(f.view);
    let cached = ui.ctx().data(|d| d.get_temp::<TrayCursor>(cache_key));
    let Some(layout) = tray_layout(bounds, s) else {
        if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
            bp.drafts.emoticon_search = Default::default();
        }
        ui.ctx().data_mut(|d| { d.remove::<TrayCursor>(cache_key); });
        // Leave B/Y and the composer available without stealing an A/B
        // navigation target outside the picker.
        let owned_focus = bp.focus.current == Some(first_item_id())
            || cached.is_some_and(|c| c.owns && bp.focus.current == Some(c.item));
        if owned_focus && ui.is_enabled() && bp.chat_visible(target, ui.ctx()) {
            bp.focus.current = Some(super::chat_input_id());
        }
        return (0.0, None);
    };
    let scope = super::super::chat_drafts::EmoticonSearch::scope(f.app.state.steam_id,
        f.app.qam_identity_epochs().0, f.app.state.launch_epoch, target, bp.page_focus_epoch, steam_skin);
    let search_id = scope.with("emoticon-search");
    let clear_id = scope.with("emoticon-clear");
    let prior = cached.filter(|c| c.scope == scope && frame.checked_sub(c.frame).is_some_and(|gap| gap <= 1));
    let first_pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let url_open = steam_skin && ui.ctx().data(|d|
        d.get_temp::<Option<String>>(Id::unique(("bp-chat-pending-url", target))).flatten().is_some());
    let back_paint_only = ui.ctx().data(|d| d.get_temp::<(u64, u64)>(Id::unique("bp-chat-back-paint-only")))
        == Some((frame, bp.page_focus_epoch));
    let active = (ui.is_enabled() || back_paint_only) && ui.opacity() >= 0.99 && !url_open && !f.app.exiting
        && !bp.chat_keys && !bp.osk.composing() && bp.chat_visible(target, ui.ctx())
        && super::super::handoff::focused(ui.ctx());
    if first_pass {
        if active && layout.search {
            let reopened = bp.focus.current == Some(first_item_id());
            bp.drafts.emoticon_search.observe(scope, frame, reopened);
            let editing = bp.drafts.emoticon_search.editing;
            bp.drafts.observe_emoticon_input(ui.ctx(), editing);
        } else {
            bp.drafts.emoticon_search = Default::default();
        }
    }
    let search = active && layout.search && bp.drafts.emoticon_search.current(scope, frame);
    let editing = search && bp.drafts.emoticon_search.editing;
    let browse = active && !editing;
    let query = if search { bp.drafts.emoticon_search.query.clone() } else { String::new() };
    let items = tray_items(&f.app.state, &query);
    let ids: Vec<_> = items.iter().map(|item| item_id(scope, item)).collect();
    let listing = Id::unique((&ids, &query, editing));

    let pad_x = 14.0 * s;
    let pad_y = 12.0 * s;
    let header_h = if layout.search { search_header_height(s) } else { 28.0 * s };
    let gap = 8.0 * s;
    let cell_h = 52.0 * s;

    let grid_w = bounds.width() - pad_x * 2.0;
    let cols = layout.cols;
    let capacity = layout.max_rows * cols;
    let back_fenced = BigPicture::chat_back_frame(ui.ctx());
    let restored = browse && first_pass && bp.drafts.emoticon_search
        .take_restore(scope, frame, &ids, search_id).is_some_and(|id| {
            bp.focus.redirect_direction(id);
            bp.preferred = Some(id);
            true
        });
    let current = ids.iter().position(|id| bp.focus.current == Some(*id));
    let previous = prior.and_then(|c| ids.iter().position(|id| *id == c.item));
    let mut index = current.or(previous).unwrap_or(0);
    if browse && first_pass && !restored {
        if bp.focus.current == Some(first_item_id()) {
            index = 0;
            bp.focus.current = ids.first().copied().or(search.then_some(search_id));
        } else if !items.is_empty()
            && let Some(prev) = prior.filter(|c| c.frame < frame && c.owns)
            && let Some(dir) = bp.focus.last_dir.filter(|_| !bp.focus.by_pointer)
        {
            // Up from row one reaches Search; otherwise keep W39 token navigation.
            if search && dir == Dir::Up && previous.is_some_and(|i| i < cols) {
                bp.focus.redirect_direction(search_id);
            } else {
                index = previous.and_then(|i| tray_next(i, items.len(), cols, dir))
                    .unwrap_or_else(|| prev.index.min(items.len() - 1));
                bp.focus.redirect_direction(ids[index]);
            }
        } else if current.is_none() && cached.is_some_and(|c| c.owns && bp.focus.current == Some(c.item)) {
            index = prior.map_or(0, |c| c.index.min(items.len().saturating_sub(1)));
            bp.focus.current = ids.get(index).copied().or(search.then_some(search_id));
        }
    }
    let start = index / capacity * capacity;
    let visible_count = items.len().saturating_sub(start).min(capacity);
    let rows = visible_count.div_ceil(cols).max(1);
    let grid_h = rows as f32 * cell_h + rows.saturating_sub(1) as f32 * gap;
    let tray_h = pad_y * 2.0 + header_h + 8.0 * s + grid_h;
    let tray = Rect::from_min_max(
        pos2(bounds.left(), bounds.bottom() - tray_h),
        pos2(bounds.right(), bounds.bottom()),
    );

    let p = ui.painter().with_clip_rect(bounds);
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
    let (search_rect, clear_rect) = if layout.search {
        let clear_w = (grid_w * 0.28).max(paint::MIN_HIT_TARGET_PX).min((grid_w - gap) * 0.5);
        let header_top = tray.top() + pad_y;
        let search_rect = Rect::from_min_size(pos2(tray.left() + pad_x, header_top),
            vec2(grid_w - clear_w - gap, header_h));
        let clear_rect = Rect::from_min_size(pos2(search_rect.right() + gap, header_top),
            vec2(clear_w, header_h));
        (Some(search_rect), Some(clear_rect))
    } else {
        paint::line(
            &p,
            pos2(tray.left() + pad_x, header_y),
            Align2::LEFT_CENTER,
            &title,
            w::font_semibold(18.0 * s),
            title_col,
            ((tray.width() - 2.0 * pad_x - gap) * 0.54).max(1.0),
        );
        paint::line(
            &p,
            pos2(tray.right() - pad_x, header_y),
            Align2::RIGHT_CENTER,
            t!("Insert emoticon"),
            w::font(16.0 * s),
            hint_col,
            ((tray.width() - 2.0 * pad_x - gap) * 0.46).max(1.0),
        );
        (None, None)
    };

    let grid_top = tray.top() + pad_y + header_h + 8.0 * s;
    if items.is_empty() {
        paint::line(&p, pos2(tray.center().x, grid_top + cell_h * 0.5), Align2::CENTER_CENTER,
            t!("No results"), w::font(16.0 * s), hint_col, grid_w);
    }
    let cell_w = ((grid_w - gap * (cols - 1) as f32) / cols as f32).max(1.0);
    let clip = bounds.intersect(tray);
    let cell_rad = paint::radius(if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 10.0 * s });
    let rects: Vec<_> = (0..visible_count).map(|pos| {
        let x = tray.left() + pad_x + (pos % cols) as f32 * (cell_w + gap);
        let y = grid_top + (pos / cols) as f32 * (cell_h + gap);
        (ids[start + pos], Rect::from_min_size(pos2(x, y), vec2(cell_w, cell_h)))
    }).collect();
    let stable = prior.filter(|prev| prev.frame.checked_add(1) == Some(frame)
        && prev.listing == listing && prev.layout == layout);
    let accept = browse && first_pass && !back_fenced && !restored
        && stable.is_some() && bp.focus.last_dir.is_none();
    let mut tap = stable.map_or_else(VisibleTap::default, |prev| prev.tap);
    let released = if accept {
        let targets: Vec<_> = rects.iter().copied()
            .chain(search_rect.map(|rect| (search_id, rect)))
            .chain(clear_rect.filter(|_| !query.is_empty()).map(|rect| (clear_id, rect)))
            .filter(|(_, rect)| popup_fully_visible(*rect, clip)).collect();
        tap.release(ui, &targets)
    } else {
        tap = VisibleTap::default();
        None
    };
    let mut open_search = false;
    let mut clear_search = false;
    for (id, rect, label, enabled) in [
        (search_id, search_rect, if query.is_empty() { t!("Search") } else { query.as_str() }, search),
        (clear_id, clear_rect, t!("Clear"), search && !query.is_empty()),
    ] {
        let Some(rect) = rect else { continue };
        let hit = (browse && enabled && popup_fully_visible(rect, clip))
            .then(|| bp.focus.item(ui, id, rect, clip, Place::Page));
        let focused = hit.as_ref().is_some_and(|hit| hit.focused);
        let selected = accept && hit.as_ref().is_some_and(|hit| current_popup_activation(hit, id, released));
        if selected && !open_search && !clear_search {
            open_search = id == search_id;
            clear_search = id == clear_id;
        }
        apply_cell_focus_ring(bp, rect, s, steam_skin, focused);
        let fill = if steam_skin {
            if focused { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_6 }
        } else if focused { f.t.surface_hover } else { f.t.surface };
        p.rect_filled(rect, cell_rad, fill);
        let color = if enabled { emoticon_cell_fg(steam_skin, focused, &f.t) } else { hint_col };
        paint::line(&p, rect.center(), Align2::CENTER_CENTER, label, w::font(16.0 * s),
            color, (rect.width() - 8.0 * s).max(1.0));
    }
    let mut picked = None;
    let mut cells = Vec::with_capacity(visible_count);
    for (pos, &(id, cell)) in rects.iter().enumerate() {
        let (activated, glow) = if browse && popup_fully_visible(cell, clip) {
            let hit = bp.focus.item(ui, id, cell, clip, Place::Page);
            (current_popup_activation(&hit, id, released), hit.glow)
        } else {
            (false, 0.0)
        };
        cells.push((start + pos, id, cell, activated, glow));
    }
    let final_focus = browse.then_some(bp.focus.current).flatten();
    for (idx, id, cell, activated, glow) in cells {
        let item = &items[idx];
        let (focused, select) = chosen_cell(final_focus, id, activated, accept && !open_search && !clear_search);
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
        let icon_side = (cell_h - 14.0 * s).min(cell.width() - 8.0 * s);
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
    let item = ids.get(index).copied().unwrap_or(search_id);
    let owns = browse && !items.is_empty() && bp.focus.current == Some(item);
    if first_pass {
        if active {
            if owns && search {
                bp.drafts.emoticon_search.remember_token(item);
            }
            ui.ctx().data_mut(|d| d.insert_temp(cache_key,
                TrayCursor { scope, frame, listing, layout, index, item, owns, tap }));
            if clear_search {
                bp.drafts.emoticon_search.query.clear();
                bp.focus.redirect_direction(search_id);
                ui.ctx().request_repaint();
            }
            if open_search {
                bp.drafts.emoticon_search.begin_edit();
                bp.drafts.observe_emoticon_input(ui.ctx(), true);
                ui.ctx().request_repaint();
            }
        } else {
            ui.ctx().data_mut(|d| { d.remove::<TrayCursor>(cache_key); });
        }
    }
    if first_pass && (editing || open_search) {
        edit_tray_query(bp, ui, f, search_id, open_search);
        picked = None;
    }

    (bottom - tray.top() + 10.0 * s, picked)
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
    fn w40_search_uses_cached_labels_and_returns_only_original_tokens() {
        let inv = model::Inventory {
            steam_id: 42,
            app_id: STEAM_COMMUNITY_APP_ID,
            context_id: STEAM_COMMUNITY_CONTEXT_ID,
            items: vec![
                model::InventoryItem {
                    name: "机甲猫".into(),
                    kind: "Emoticon".into(),
                    market_hash_name: "Robot Cat - :Mech_Cat:".into(),
                    ..Default::default()
                },
                model::InventoryItem { name: "机甲猫饰品".into(), kind: "Trading Card".into(), ..Default::default() },
            ],
            total: 2,
            error: None,
        };
        let confirmed = vec!["Only_Client".to_owned(), "mech_cat".to_owned(), "坏值".to_owned()];
        for input in ["MeCH", " ：MECH_CAT： ", "Robot Cat", "机甲猫"] {
            let found = matching_items(Some(&inv), &confirmed, input);
            assert_eq!(found.iter().map(PickerItem::token).collect::<Vec<_>>(), vec![":Mech_Cat:"]);
        }
        assert_eq!(matching_items(Some(&inv), &confirmed, "only_client")[0].token(), ":Only_Client:");
        assert_eq!(matching_items(Some(&inv), &confirmed, "❤️")[0].token(), "❤️");
        assert!(matching_items(Some(&inv), &confirmed, "饰品").is_empty());
        assert!(matching_items(Some(&inv), &[], "only_client").is_empty());
    }

    #[test]
    fn w40_empty_search_clear_restores_signed_order_and_ids() {
        let scope = Id::unique(("room-fixture", 42, 7));
        let default = matching_items(None, &[], "");
        let before: Vec<_> = default.iter().map(|item| item_id(scope, item)).collect();
        assert!(matching_items(None, &[], "无匹配").is_empty());
        assert_eq!(matching_items(None, &[], "  "), default);
        let found = matching_items(None, &[], "thumbs");
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|item| before.contains(&item_id(scope, item))));
        let bounds = |width, height| Rect::from_min_size(Pos2::ZERO, vec2(width, height));
        for s in [0.72, 1.0, 1.25, 1.42, 1.5] {
            let layout = tray_layout(bounds(550.0 * s, 350.0 * s), s).unwrap();
            assert!(layout.search);
            let empty_tray = 24.0 * s + search_header_height(s) + 8.0 * s + 52.0 * s;
            assert!(layout.bounds.height() - empty_tray >= 40.0 * s);
        }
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
        let scope = Id::unique("test-cursor-scope");
        let ids = ["one", "two", "three"].map(|name| item_id(scope, &PickerItem::Emoticon { name: name.into() }));
        // Both previous pad focus and a later pointer target reported activation
        // while registering. Only the final, visible target gets either effect.
        let selected = ids.map(|id| chosen_cell(Some(ids[2]), id, id != ids[1], true));
        assert_eq!(selected, [(false, false), (false, false), (true, true)]);
        assert_eq!(chosen_cell(Some(ids[2]), ids[2], true, false), (true, false));
        assert_eq!(chosen_cell(None, ids[0], true, true), (false, false));
    }

    #[test]
    fn w39_picker_reserves_real_height_and_stable_token_ids() {
        let bounds = |w, h| Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h));
        for s in [1.0, 1.25, 1.42, 1.5] {
            assert!(tray_layout(bounds(300.0, 155.0 * s), s).is_none());
            let compact = tray_layout(bounds(300.0, 167.0 * s), s).unwrap();
            assert_eq!(compact.max_rows, 1);
            assert!(compact.cols >= 1 && compact.cols <= TRAY_COLS);
            assert!(tray_layout(bounds(45.0 * s, 300.0), s).is_none());
            let roomy = tray_layout(bounds(800.0 * s, 310.0 * s), s).unwrap();
            assert_eq!((roomy.cols, roomy.max_rows), (6, 2));
            assert_eq!(tray_next(6, 7, roomy.cols, Dir::Down), Some(0));
            assert_eq!(tray_next(5, 7, roomy.cols, Dir::Down), Some(5));
        }
        let item = |name: &str| PickerItem::Emoticon { name: name.into() };
        let a = Id::unique("account-a/visit-1");
        let b = Id::unique("account-a/visit-2");
        let before = [item("cat"), item("dog")].map(|i| item_id(a, &i));
        let after = [item("bird"), item("cat"), item("dog")].map(|i| item_id(a, &i));
        assert_eq!(before[1], after[2]);
        assert_ne!(before[1], after[1]);
        assert_ne!(before[1], item_id(b, &item("dog")));
        assert_ne!(first_item_id(), before[0]);
    }

    #[test]
    fn w39_popup_rejects_press_after_layout_or_target_changes() {
        let a = Id::unique("old");
        let b = Id::unique("new");
        let r = Rect::from_min_size(pos2(30.0, 40.0), vec2(56.0, 78.0));
        let moved = r.translate(vec2(0.0, 10.0));
        let p = r.center();
        assert!(moved.contains(p));
        let change = |pressed| egui::Event::PointerButton {
            pos: p, button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut tap = VisibleTap::default();
        for target in [vec![(a, moved)], vec![(b, r)], vec![]] {
            assert_eq!(tap.events(&[(a, r)], &[change(true)], |p| p, true, Some(p)), None);
            assert_eq!(tap.events(&target, &[change(false)], |p| p, false, Some(p)), None);
        }
        assert_eq!(tap.events(&[(a, r)], &[change(true)], |p| p, true, Some(p)), None);
        assert_eq!(tap.events(&[(a, r)], &[change(false), egui::Event::PointerGone],
            |p| p, false, None), Some(a));
        assert!(!popup_fully_visible(r, r.shrink(1.0)));
        assert!(popup_fully_visible(r, r));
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
