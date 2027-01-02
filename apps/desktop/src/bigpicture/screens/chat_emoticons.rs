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
use super::super::{BigPicture, ChatTarget, Frame};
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
    Emoji { glyph: &'static str, file: Option<String> },
}

// Only the three modifier bases in the shipped quick strip have a family.
// These are standardized single-base sequences; never append a modifier to
// an arbitrary emoji, emoticon, variation-selector or existing ZWJ sequence.
fn emoji_family(base: &str) -> &'static [&'static str] {
    match base {
        "👍" => &["👍", "👍🏻", "👍🏼", "👍🏽", "👍🏾", "👍🏿"],
        "👎" => &["👎", "👎🏻", "👎🏼", "👎🏽", "👎🏾", "👎🏿"],
        "🙏" => &["🙏", "🙏🏻", "🙏🏼", "🙏🏽", "🙏🏾", "🙏🏿"],
        _ => &[],
    }
}

// The quick strip and modifier families supply only our curated Unicode.
// Keep the cell even when an asset index is incomplete; a shorter match
// (e.g. base glyph instead of the selected skin tone) cannot lend its image.
fn picker_emoji_with(
    glyph: &'static str, lookup: impl FnOnce(&str) -> Option<(usize, String)>,
) -> PickerItem {
    let file = lookup(glyph).filter(|(len, _)| *len == glyph.len()).map(|(_, file)| file);
    PickerItem::Emoji { glyph, file }
}

fn picker_emoji(glyph: &'static str) -> PickerItem {
    picker_emoji_with(glyph, steam_text::emoji_at)
}

impl PickerItem {
    fn variant_base(&self) -> Option<&'static str> {
        match self {
            Self::Emoji { glyph, .. } if !emoji_family(glyph).is_empty() => Some(*glyph),
            _ => None,
        }
    }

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

// Match the enlarged, at-most-three picture row in steam_text::show_pieces.
fn picture_only_count(pieces: &[Piece]) -> Option<usize> {
    let count = pieces.iter().filter(|p| matches!(p, Piece::Emoticon(..) | Piece::Emoji(..))).count();
    ((1..=3).contains(&count) && pieces.iter().all(|p| match p {
        Piece::Text(text, _) => text.trim().is_empty(),
        Piece::Emoticon(..) | Piece::Emoji(..) => true,
        _ => false,
    })).then_some(count)
}

// The rich renderer uses zero horizontal spacing and two points between rows.
// Reserve the picture geometry independently of the raw-text galley: UTF-8
// glyph advances alone cannot describe the loaded (or placeholder) image size.
#[derive(Default)]
struct MediaRows {
    row_width: f32,
    row_height: f32,
    width: f32,
    height: f32,
}

impl MediaRows {
    fn finish_row(&mut self) {
        if self.row_height > 0.0 {
            self.width = self.width.max(self.row_width);
            if self.height > 0.0 {
                self.height += 2.0;
            }
            self.height += self.row_height;
        }
        self.row_width = 0.0;
        self.row_height = 0.0;
    }

    fn picture(&mut self, side: f32, wrap: f32) {
        if self.row_width > 0.0 && self.row_width + side > wrap {
            self.finish_row();
        }
        self.row_width += side;
        self.row_height = self.row_height.max(side);
    }
}

/// Minimum bubble (width, height) for fixed-size inline media and explicit rows.
/// The caller still measures text separately; mixed text may consume additional
/// rows not predictable from the picture dimensions alone.
pub(super) fn media_bubble_min_size(pieces: &[Piece], font_size: f32, s: f32, wrap: f32) -> egui::Vec2 {
    if !has_preview_media(pieces) {
        return egui::Vec2::ZERO;
    }
    let large = picture_only_count(pieces).is_some();
    let line_h = (font_size * 1.35).round();
    let large_side = (font_size * 2.6).round();
    let emoji_side = if large { large_side } else { (font_size * 1.2).round() };
    let emoticon_side = if large { large_side } else { line_h };
    let mut rows = MediaRows::default();
    for piece in pieces {
        match piece {
            Piece::Emoticon(..) => rows.picture(emoticon_side, wrap),
            Piece::Emoji(..) => rows.picture(emoji_side, wrap),
            Piece::Sticker(..) => {
                rows.finish_row();
                rows.picture(128.0, wrap);
                rows.finish_row();
            }
            Piece::Break => {
                if rows.row_height == 0.0 {
                    rows.row_height = line_h * 0.6;
                }
                rows.finish_row();
            }
            Piece::Rule => {
                rows.finish_row();
                rows.row_height = 9.0;
                rows.row_width = wrap;
                rows.finish_row();
            }
            // Text's exact width/height is the caller's font measurement.
            // A nonempty text piece owns at least a line on explicit breaks.
            Piece::Text(text, _) if !text.is_empty() => {
                rows.row_height = rows.row_height.max(font_size);
            }
            Piece::Text(..) => {}
        }
    }
    rows.finish_row();
    vec2(rows.width + 36.0 * s, rows.height + 24.0 * s)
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

    items.extend(QUICK_EMOJIS.iter().copied().map(picker_emoji));

    items
}

fn normalize_query(query: &str) -> String {
    query.trim().trim_matches(|ch| matches!(ch, ':' | 'ː' | '：')).trim().to_lowercase()
}

// A complete successful Community inventory is the current collection
// for this tray. The separate, once-per-login OSK list can fill only an
// unknown/partial read; it must not revive a removed item after a complete read.
fn supplemental_osk_items<'a>(inv: Option<&model::Inventory>, confirmed: &'a [String]) -> &'a [String] {
    if inv.is_some_and(|inv| inv.error.is_none() && inv.items.len() >= inv.total as usize) {
        &[]
    } else {
        confirmed
    }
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
    // All keeps its bounded default strip. Search can match an authenticated
    // inventory token beyond that strip, with aliases used only to match.
    let mut alias_matches = HashSet::new();
    if let Some(inv) = inv.filter(|inv| inv.error.is_none()) {
        for item in &inv.items {
            let Some(name) = extract_inventory_emoticon_name(item) else { continue; };
            let key = name.to_ascii_lowercase();
            let alias = [&item.name, &item.market_hash_name].into_iter().any(|alias| {
                alias.chars().take(256).collect::<String>().to_lowercase().contains(&query)
            });
            if alias { alias_matches.insert(key.clone()); }
            if (alias || key.contains(&query)) && seen.insert(key) {
                items.push(PickerItem::Emoticon { name });
            }
        }
    }
    for name in supplemental_osk_items(inv, confirmed) {
        if is_valid_emoticon_name(name) {
            let key = name.to_ascii_lowercase();
            if (key.contains(&query) || alias_matches.contains(&key)) && seen.insert(key) {
                items.push(PickerItem::Emoticon { name: name.clone() });
            }
        }
    }
    items.retain(|item| match item {
        PickerItem::Emoticon { name } => {
            let name = name.to_ascii_lowercase();
            name.contains(&query) || alias_matches.contains(&name)
        }
        PickerItem::Emoji { glyph, file } => glyph.contains(&query)
            || file.as_ref().is_some_and(|file| file.contains(&query)),
    });
    items
}

pub(super) fn collect_items(state: &client::State) -> Vec<PickerItem> {
    collect_items_from_inventory(owner_inventory(state))
}

/// Insert an emoticon or emoji token at `osk.caret` without splitting UTF-8.
/// Adds a leading space before `:emoticon:` if the character immediately before
/// the caret is ASCII alphanumeric (matching `steam_text::parse` word boundary rules).
fn insertion_capacity(osk: &OskState, text: &str) -> (usize, usize, bool) {
    let len = text.chars().count();
    // The physical composer may have a directional selection. Its insertion
    // point is the left boundary, not necessarily the active OSK caret.
    let (caret, count) = if osk.selected_all {
        (0, 0)
    } else if let Some(span) = osk.chat_selection_range(text) {
        (span.start, len - span.len())
    } else {
        (super::super::chat_drafts::snap_draft_caret(text, osk.caret), len)
    };
    let after_word = caret > 0 && text.chars().nth(caret - 1).is_some_and(|c| c.is_ascii_alphanumeric());
    (caret, MAX_DRAFT_CHARS.saturating_sub(count), after_word)
}

fn insertion_plan_with((caret, remaining, after_word): (usize, usize, bool), token: &str)
    -> Option<(usize, bool)>
{
    let needs_space = token.starts_with([':', 'ː']) && after_word;
    // The generic text editor truncates at the scalar limit. Picker tokens
    // must be all-or-nothing; a partial delimiter/selector changes meaning.
    if usize::from(needs_space) + token.chars().count() > remaining || token.is_empty() { return None; }
    Some((caret, needs_space))
}

fn insertion_plan(osk: &OskState, text: &str, token: &str) -> Option<(usize, bool)> {
    insertion_plan_with(insertion_capacity(osk, text), token)
}

#[cfg(test)]
fn token_fits(osk: &OskState, text: &str, token: &str) -> bool {
    insertion_plan(osk, text, token).is_some()
}

pub(super) fn insert_token(osk: &mut OskState, text: &mut String, token: &str) -> bool {
    let Some((caret, needs_space)) = insertion_plan(osk, text, token) else { return false; };
    // Moving the active end of a forward selection would invalidate the
    // range before the shared editor can replace it.
    if osk.chat_selection_range(text).is_none() { osk.caret = caret; }
    if needs_space {
        osk::insert_text_at_caret(osk, text, &format!(" {token}"), Some(MAX_DRAFT_CHARS), false)
    } else {
        osk::insert_text_at_caret(osk, text, token, Some(MAX_DRAFT_CHARS), false)
    }
}

// Only a live, open picker may edit its composer. A stale selection is not
// a text command that can be delivered to another chat or replayed later.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PickerEdit {
    target: ChatTarget,
    visit: u64,
    frame: u64,
    login: u64,
    owner: model::SteamId,
    launch_epoch: u64,
    composition: Id,
}

impl PickerEdit {
    fn new(bp: &BigPicture, state: &client::State, target: ChatTarget, frame: u64, login: u64) -> Self {
        Self { target, visit: bp.page_focus_epoch, frame, login,
            owner: state.steam_id, launch_epoch: state.launch_epoch,
            composition: Id::unique((&bp.drafts.text, bp.osk.caret, bp.osk.selected_all,
                bp.osk.chat_selection_range(&bp.drafts.text))) }
    }

    fn apply(self, bp: &mut BigPicture, state: &client::State, frame: u64, demo: bool, token: &str) -> bool {
        if !bp.chat_emoticon_picker || bp.drafts.quick_chat_open() || bp.chat_keys || bp.osk.composing()
            || bp.chat_for != Some(self.target) || !bp.chat_page_open(self.target)
            || self != Self::new(bp, state, self.target, frame, self.login)
            || (!demo && !bp.drafts.accepts_emoticon_visit(state, self.target, self.login, self.visit, frame))
        { return false; }
        if !insert_token(&mut bp.osk, &mut bp.drafts.text, token) { return false; }
        bp.chat_emoticon_picker = false; // consume this visit before returning focus
        bp.drafts.emoticon_variants = None;
        bp.drafts.finish_emoticon_pick(self.target, self.visit, bp.osk.caret);
        bp.osk.cancel_confirm();
        bp.focus.retire_drawer_pointer_for_repaint();
        return_to_composer(bp);
        true
    }
}

/// Paint a compact inline preview strip above the composer when the draft contains
/// `:emoticon:` tokens, stickers, or Unicode emoji. Returns total vertical height consumed.
// This strip must keep its existing stack budget: giving its rich content
// a larger height would remove a real picker/transcript row above it.
fn draft_preview_columns(rect: Rect, s: f32, label_width: f32) -> Option<(Rect, Rect)> {
    let inner = rect.shrink2(vec2((16.0 * s).min(rect.width() * 0.10), 8.0 * s));
    if !inner.is_positive() {
        return None;
    }
    let label_width = label_width.min(inner.width() * 0.38);
    let label = Rect::from_min_size(inner.min, vec2(label_width, inner.height()));
    let gap = (14.0 * s).min(inner.width() * 0.10);
    let content = Rect::from_min_max(pos2(label.right() + gap, inner.top()), inner.max);
    content.is_positive().then_some((label, content))
}

fn draft_preview_piece_size(pieces: &[Piece], content: Rect, base_size: f32) -> f32 {
    let Some(count) = picture_only_count(pieces) else { return base_size; };
    // A bubble may enlarge these token-only pictures to 2.6× text. In the
    // preview keep every image whole in the existing strip instead of hiding
    // its lower edge or forcing a second, invisible image row.
    let rounded_side = content.height().min(content.width() / count as f32).floor();
    base_size.min(((rounded_side - 0.5) / 2.6).max(0.0))
}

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
    let rect = Rect::from_min_max(pos2(left, bottom - strip_h), pos2(right, bottom))
        .intersect(ui.clip_rect()).intersect(f.view);
    let label = t!("Preview");
    let label_font = w::font_semibold(16.0 * s);
    let Some((label_rect, content_rect)) = draft_preview_columns(
        rect, s, paint::text_width(ui.painter(), label, label_font.clone()),
    ) else {
        return 0.0;
    };
    let p = ui.painter().with_clip_rect(rect);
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

    let label_col = if steam_skin {
        SpPalette::GREYNEUTRAL_12
    } else {
        f.t.text_dim
    };
    paint::line(&p.with_clip_rect(label_rect), label_rect.left_center(), Align2::LEFT_CENTER,
        label, label_font, label_col, label_rect.width());

    let piece_size = draft_preview_piece_size(&pieces, content_rect, 20.0 * s);
    if piece_size > 0.0 {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(content_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.set_clip_rect(child.clip_rect().intersect(content_rect));
        let skin_t = steam_skin.then(|| super::super::steam_skin_modals::steam_surface_theme(&f.t));
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        let preview_fg = if steam_skin { SpPalette::HIGH_EMPHASIS } else { f.t.text };
        let _ = steam_text::show_pieces(&mut child, pt, &pieces, piece_size, preview_fg);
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
// A picker returns focus without resetting the physical/OSK caret or selection.
// Both the controller shortcut and the drawn opener own the same tray.
pub(super) fn toggle_from_composer(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    target: ChatTarget,
    can_open: bool,
    button: bool,
    shortcut_y: bool,
) -> bool {
    use super::super::chat_drafts::ChatOverlay;

    if !(button || (!bp.chat_keys && shortcut_y)) {
        return false;
    }
    if bp.chat_emoticon_picker {
        close_picker(bp, ctx, target, true);
        return true;
    }
    if can_open {
        let opener = if bp.chat_keys {
            bp.drafts.take_overlay_opener(target, bp.page_focus_epoch, ChatOverlay::Keyboard)
        } else {
            bp.focus.current
        };
        bp.drafts.remember_overlay_opener(target, bp.page_focus_epoch, ChatOverlay::Emoticons, opener);
        bp.chat_keys = false;
        bp.chat_emoticon_picker = true;
        bp.focus.redirect_direction(first_item_id());
        ctx.request_repaint();
    }
    false
}

fn close_picker(bp: &mut BigPicture, ctx: &egui::Context, target: ChatTarget, restore_focus: bool) {
    use super::super::chat_drafts::{ChatOverlay, restore_overlay_focus};

    bp.drafts.emoticon_search.retire(ctx);
    bp.drafts.emoticon_variants = None;
    bp.chat_emoticon_picker = false;
    if restore_focus {
        restore_overlay_focus(bp, target, ChatOverlay::Emoticons);
    } else {
        let _ = bp.drafts.take_overlay_opener(target, bp.page_focus_epoch, ChatOverlay::Emoticons);
    }
    // The composer button was already drawn as active on this pass.
    ctx.request_repaint();
}

pub(super) fn return_to_composer(bp: &mut BigPicture) {
    let id = super::chat_input_id();
    let _ = bp.focus.take_press();
    bp.focus.redirect_direction(id);
    bp.preferred = Some(id);
}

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

// Consume at most one physical wheel page in a frame. Trackpad momentum,
// modified/zoom wheels, and horizontal deltas cannot change the selection.
fn tray_wheel_direction(events: &[egui::Event]) -> Option<bool> {
    use egui::{Event, MouseWheelSource, TouchPhase};
    let mut y = 0.0;
    for event in events {
        if let Event::MouseWheel { delta, phase: TouchPhase::Move, source, modifiers, .. } = event
            && matches!(source, MouseWheelSource::Wheel | MouseWheelSource::Unknown)
            && modifiers.is_none() && delta.y.is_finite() && delta.y.abs() > delta.x.abs()
            && (y + delta.y).is_finite()
        {
            y += delta.y;
        }
    }
    (y != 0.0).then_some(y < 0.0)
}

fn tray_wheel_on_grid(ui: &Ui, grid: Rect) -> Option<bool> {
    if !grid.is_positive() || !ui.rect_contains_pointer(grid) { return None; }
    ui.input(|input| tray_wheel_direction(&input.raw.events))
}

fn tray_wheel_index(index: usize, count: usize, capacity: usize, next: bool) -> Option<usize> {
    if index >= count || capacity == 0 { return None; }
    let page = index / capacity;
    let last = (count - 1) / capacity;
    let dest = if next { page.saturating_add(1).min(last) } else { page.saturating_sub(1) };
    (page != dest).then(|| (dest * capacity).saturating_add(index % capacity).min(count - 1))
}

fn tray_grid_height(count: usize, capacity: usize, cols: usize, cell_h: f32, gap: f32) -> f32 {
    // A partial last page keeps the same wheel aperture and transcript
    // space as the preceding page, without adding any targets to empty cells.
    let rows = count.min(capacity).div_ceil(cols).max(1);
    rows as f32 * cell_h + rows.saturating_sub(1) as f32 * gap
}

pub(super) fn popup_fully_visible(rect: Rect, clip: Rect) -> bool {
    rect.is_positive() && rect.intersect(clip) == rect
}

// Focus::item's click can retain a previous pass's widget. Only a fresh
// physical press and release on the same current, fully visible target/box
// can authorize that click. Controller/keyboard activation stays separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TapSource {
    Pointer,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

// Logical points, independent of the card's text/paint scale.
const NATIVE_TAP_SLOP: f32 = 12.0;
const NATIVE_PAGE_SLOP: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct TouchMotion {
    start: Pos2,
    max_distance_sq: f32,
    max_horizontal: f32,
    left_cell: bool,
}

#[derive(Clone, Copy)]
enum PopupTouch {
    Exact,
    Tap,
    Page(Rect),
}

#[derive(Default)]
struct PopupGesture {
    released: Option<Id>,
    next_page: Option<bool>,
    retired_native: bool,
}

// A disabled, fully painted grid cell can lend its native contact to paging,
// never to insertion. Keep the absolute slot as well as the exact paint box.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PageContact {
    slot: usize,
    origin: (Id, Rect, TapSource),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct VisibleTap {
    armed: Option<(Id, Rect, TapSource)>,
    page_only: Option<PageContact>,
    last_frame: Option<(egui::ViewportId, egui::LayerId, u64)>,
    motion: Option<TouchMotion>,
}

impl VisibleTap {
    fn admit_frame(&mut self, viewport: egui::ViewportId, layer: egui::LayerId, frame: u64) -> bool {
        if let Some((old_viewport, old_layer, old_frame)) = self.last_frame {
            if old_frame == frame {
                // egui reuses raw events across passes.
                if old_viewport != viewport || old_layer != layer { self.armed = None; }
                return false;
            }
            if old_viewport != viewport || old_layer != layer || old_frame.checked_add(1) != Some(frame) {
                self.armed = None;
            }
        }
        self.last_frame = Some((viewport, layer, frame));
        true
    }

    pub(super) fn release(&mut self, ui: &Ui, targets: &[(Id, Rect)]) -> Option<Id> {
        self.gesture(ui, targets, PopupTouch::Exact).released
    }

    pub(super) fn cell_gesture(&mut self, ui: &Ui, targets: &[(Id, Rect)]) -> (Option<Id>, bool) {
        let gesture = self.gesture(ui, targets, PopupTouch::Tap);
        (gesture.released, gesture.retired_native)
    }

    fn gesture(&mut self, ui: &Ui, targets: &[(Id, Rect)], touch: PopupTouch) -> PopupGesture {
        if !self.admit_frame(ui.ctx().viewport_id(), ui.layer_id(), ui.ctx().cumulative_frame_nr()) {
            return PopupGesture::default();
        }
        let to_local = ui.ctx().layer_transform_from_global(ui.layer_id());
        let local = |pos| to_local.map_or(pos, |tr| tr * pos);
        ui.input(|input| self.events_with_touch(
            targets, &input.raw.events, local,
            input.pointer.primary_down(), input.pointer.interact_pos(), touch,
        ))
    }

    fn keep_page_only(&mut self, slot: Option<usize>) {
        let origin = self.armed.take();
        self.page_only = slot.zip(origin).and_then(|(slot, origin)| {
            matches!(origin.2, TapSource::Touch(..)).then_some(PageContact { slot, origin })
        });
    }

    // Reuse exactly the same native motion thresholds, excursion and contact
    // cancellation rules, but do not expose the tracker's tap release.
    fn tray_gesture(
        &mut self, ui: &Ui, targets: &[(Id, Rect)], mode: PopupTouch,
        same_slot: impl FnOnce(usize, Id) -> bool,
    ) -> PopupGesture {
        let Some(contact) = self.page_only.take() else {
            return self.gesture(ui, targets, mode);
        };
        let (id, rect, _) = contact.origin;
        let mut result = PopupGesture { retired_native: true, ..Default::default() };
        if matches!(mode, PopupTouch::Page(grid) if grid.contains(rect.center()))
            && targets.contains(&(id, rect)) && same_slot(contact.slot, id)
        {
            let mut tracker = Self { armed: Some(contact.origin), ..*self };
            result.next_page = tracker.gesture(ui, targets, mode).next_page;
            if tracker.armed == Some(contact.origin) {
                self.page_only = Some(contact);
                self.last_frame = tracker.last_frame;
                self.motion = tracker.motion;
            }
        }
        result
    }

    #[cfg(test)]
    fn events(
        &mut self, targets: &[(Id, Rect)], events: &[egui::Event],
        local: impl Fn(Pos2) -> Pos2, down: bool, pointer: Option<Pos2>,
    ) -> Option<Id> {
        self.events_with_touch(targets, events, local, down, pointer, PopupTouch::Exact).released
    }

    fn events_with_touch(
        &mut self, targets: &[(Id, Rect)], events: &[egui::Event],
        local: impl Fn(Pos2) -> Pos2, down: bool, pointer: Option<Pos2>, touch: PopupTouch,
    ) -> PopupGesture {
        use egui::{Event, TouchPhase};
        if self.armed.is_some_and(|(id, rect, _)| !targets.contains(&(id, rect))) {
            self.armed = None;
        }
        // Native contact and its projected pointer events are not two
        // confirmations. Keep native identity through a retired tap's End.
        let native_touch = self.armed.is_some_and(|(_, _, source)| matches!(source, TapSource::Touch(..)))
            || events.iter().any(|event| matches!(event, Event::Touch { .. }));
        if native_touch && self.armed.is_some_and(|(_, _, source)| source == TapSource::Pointer) {
            self.armed = None;
            return PopupGesture::default();
        }
        let target_at = |pos: Pos2, source| {
            let mut matches = targets.iter().copied().filter(|(_, rect)| rect.contains(pos));
            let (id, rect) = matches.next()?;
            matches.next().is_none().then_some((id, rect, source))
        };
        let mut result = PopupGesture {
            retired_native: !matches!(touch, PopupTouch::Exact)
                && self.armed.is_some_and(|(_, _, source)| matches!(source, TapSource::Touch(..)))
                && self.motion.is_some_and(|m| m.left_cell || m.max_distance_sq >= NATIVE_TAP_SLOP.powi(2)),
            ..PopupGesture::default()
        };
        let mut ended = false;
        for event in events {
            match event {
                Event::Touch { device_id, id, phase, pos, .. } => {
                    let source = TapSource::Touch(*device_id, *id);
                    let pos = local(*pos);
                    let owned = self.armed.filter(|(_, _, owner)| *owner == source);
                    match (*phase, owned) {
                        (TouchPhase::Start, _) if self.armed.is_none() && !ended =>
                        {
                            self.armed = target_at(pos, source);
                            if self.armed.is_none() { return PopupGesture::default(); }
                            self.motion = Some(TouchMotion {
                                start: pos, max_distance_sq: 0.0, max_horizontal: 0.0, left_cell: false,
                            });
                        }
                        (TouchPhase::Move | TouchPhase::End, Some((id, rect, _))) => {
                            ended |= *phase == TouchPhase::End;
                            if matches!(touch, PopupTouch::Exact) {
                                if !rect.contains(pos) {
                                    self.armed = None;
                                    return PopupGesture::default();
                                }
                                if *phase == TouchPhase::End {
                                    self.armed = None;
                                    result.released = Some(id);
                                }
                                continue;
                            }
                            let Some(motion) = self.motion.as_mut() else {
                                self.armed = None;
                                return PopupGesture::default();
                            };
                            // End can be the first sample after Start. Excursion
                            // or leaving the cell permanently retires this tap.
                            let delta = pos - motion.start;
                            motion.max_distance_sq = motion.max_distance_sq.max(delta.length_sq());
                            motion.max_horizontal = motion.max_horizontal.max(delta.x.abs());
                            motion.left_cell |= !rect.contains(pos);
                            result.retired_native = motion.left_cell
                                || motion.max_distance_sq >= NATIVE_TAP_SLOP.powi(2);
                            if *phase == TouchPhase::End {
                                self.armed = None;
                                if !result.retired_native {
                                    result.released = Some(id);
                                } else if let PopupTouch::Page(grid) = touch
                                    // The prior control is already fully
                                    // painted; use its center to distinguish
                                    // grid rows from header controls despite
                                    // fractional edge rounding at scale.
                                    && grid.contains(rect.center())
                                    && delta.y.abs() >= NATIVE_PAGE_SLOP
                                    && delta.y.abs() > motion.max_horizontal
                                {
                                    result.next_page = Some(delta.y < 0.0);
                                }
                            }
                        }
                        // A second finger, cancel or unrelated End invalidates
                        // both interpretations of the contact.
                        _ => {
                            self.armed = None;
                            return PopupGesture {
                                retired_native: !matches!(touch, PopupTouch::Exact),
                                ..PopupGesture::default()
                            };
                        }
                    }
                }
                Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } if !native_touch => {
                    let pos = local(*pos);
                    if *pressed {
                        if self.armed.is_some() || result.released.is_some() {
                            self.armed = None;
                            return PopupGesture::default();
                        }
                        self.armed = target_at(pos, TapSource::Pointer);
                    } else {
                        result.released = self.armed.take().filter(|(_, rect, _)| rect.contains(pos)).map(|(id, _, _)| id);
                    }
                }
                Event::PointerMoved(pos) if !native_touch
                    && self.armed.is_some_and(|(_, rect, _)| !rect.contains(local(*pos))) => {
                    self.armed = None;
                }
                Event::PointerGone if !native_touch => self.armed = None,
                Event::WindowFocused(false) => { self.armed = None; return PopupGesture::default(); }
                _ => {}
            }
        }
        if !native_touch && (!down || !pointer.is_some_and(|pos|
            self.armed.is_some_and(|(_, rect, _)| rect.contains(local(pos))))) {
            self.armed = None;
        }
        result
    }
}

pub(super) fn current_popup_activation(
    hit: &super::super::focus::Hit, id: Id, released: Option<Id>,
) -> bool {
    hit.activated
        && (!hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary))
            || released == Some(id))
}

/// A witnessed native-only release may select its live control without an
/// egui click. A projected primary event instead follows the ordinary click
/// path; both event families never act on the same physical contact.
pub(super) fn native_popup_release(released: Option<Id>, events: &[egui::Event]) -> Option<Id> {
    use egui::{Event, PointerButton, TouchPhase};
    released.filter(|_| {
        events.iter().any(|event| matches!(event, Event::Touch { phase: TouchPhase::End, .. }))
            && !events.iter().any(|event| matches!(event,
                Event::PointerButton { button: PointerButton::Primary, .. }))
    })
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

fn tray_fixed_height(s: f32, search: bool) -> f32 {
    90.0 * s + if search { search_header_height(s) + 6.0 * s } else { 0.0 }
}

// An exact native tap is tested against the painted control, not an egui
// pointer expansion. Give the variant Back a full target where the tray has
// room without clipping any result row on short views.
fn tray_variant_header_height(s: f32, available_height: f32) -> f32 {
    (28.0 * s).max(paint::MIN_HIT_TARGET_PX.min(available_height))
}

fn tray_header_action(tray: Rect, pad_x: f32, pad_y: f32, header_h: f32) -> Rect {
    let width = (tray.width() - 2.0 * pad_x) * 0.48;
    Rect::from_min_size(pos2(tray.right() - pad_x - width, tray.top() + pad_y),
        vec2(width, header_h))
}

fn tray_cell_height(s: f32) -> f32 {
    (52.0 * s).max(paint::MIN_HIT_TARGET_PX)
}

fn tray_layout(bounds: Rect, s: f32) -> Option<TrayLayout> {
    if !s.is_finite() || s <= 0.0 || !bounds.is_positive() {
        return None;
    }
    let pad_x = (14.0 * s).min(bounds.width() * 0.1);
    let grid_w = bounds.width() - pad_x * 2.0;
    let gap = 6.0 * s;
    let row_h = tray_cell_height(s);
    let min_cell_w = (44.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let body = bounds.height() - tray_fixed_height(s, false);
    let preferred = body - 100.0 * s;
    let base_avail = if preferred >= row_h { preferred } else { body - 16.0 * s };
    if grid_w < min_cell_w || base_avail < row_h {
        return None;
    }
    let row_count = |h: f32| (((h + gap) / (row_h + gap)).floor() as usize).clamp(1, 5);
    // Preserve C's tab/header reservation and A's minimum transcript area
    // when adding a genuine search row. Retain the prior page capacity when
    // it still fits; never steal the space needed for a full result row.
    let search_body = bounds.height() - tray_fixed_height(s, true);
    let previous_rows = row_count(base_avail) as f32;
    let previous_grid = previous_rows * row_h + (previous_rows - 1.0) * gap;
    let search_avail = (search_body - 100.0 * s)
        .max(previous_grid.min(search_body - 40.0 * s));
    let search = grid_w >= (176.0 * s).max(3.0 * paint::MIN_HIT_TARGET_PX + 2.0 * gap)
        && search_avail >= row_h;
    let avail = if search { search_avail } else { base_avail };
    let cols = (((grid_w + gap) / (min_cell_w + gap)).floor() as usize).clamp(1, TRAY_COLS);
    let max_rows = row_count(avail);
    Some(TrayLayout { bounds, cols, max_rows, search })
}


#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TrayTab {
    Favorites,
    Recent,
    All,
}

impl TrayTab {
    const ALL: [Self; 3] = [Self::Favorites, Self::Recent, Self::All];

    fn label(self) -> &'static str {
        match self {
            Self::Favorites => t!("Favorites"),
            Self::Recent => t!("Recent"),
            Self::All => t!("All"),
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Favorites => 0,
            Self::Recent => 1,
            Self::All => 2,
        }
    }

    fn step(self, backwards: bool) -> Self {
        Self::ALL[(self.index() + if backwards { 2 } else { 1 }) % Self::ALL.len()]
    }
}

#[derive(Clone, Default)]
struct TrayHistory {
    owner: Option<Id>,
    favorites: Vec<PickerItem>,
    recent: Vec<PickerItem>,
}

impl TrayHistory {
    fn bind(&mut self, owner: Option<Id>) {
        if self.owner != owner {
            *self = Self { owner, ..Default::default() };
        }
    }

    fn items(&self, tab: TrayTab, available: &[PickerItem]) -> Vec<PickerItem> {
        let source = match tab {
            TrayTab::Favorites => &self.favorites,
            TrayTab::Recent => &self.recent,
            TrayTab::All => return available.to_vec(),
        };
        source.iter().filter(|item| available.contains(item)).cloned().collect()
    }

    // Recent/Favorites are projections of currently valid items, not of
    // the first 24 owned tiles used by the unfiltered All strip. Look up only
    // saved names absent from that bounded strip, never a full extra grid.
    fn inventory_extras(
        &self, available: &[PickerItem], inv: Option<&model::Inventory>, confirmed: &[String],
    ) -> Vec<PickerItem> {
        let mut missing: HashSet<&str> = self.favorites.iter().chain(&self.recent)
            .filter_map(|item| match item {
                PickerItem::Emoticon { name } if !available.contains(item) => Some(name.as_str()),
                _ => None,
            }).collect();
        let mut extras = Vec::new();
        if !missing.is_empty()
            && let Some(inv) = inv.filter(|inv| inv.error.is_none())
        {
            for row in &inv.items {
                if let Some(name) = extract_inventory_emoticon_name(row)
                    && missing.remove(name.as_str())
                {
                    extras.push(PickerItem::Emoticon { name });
                }
                if missing.is_empty() { break; }
            }
        }
        if !missing.is_empty() {
            for name in supplemental_osk_items(inv, confirmed) {
                if is_valid_emoticon_name(name) && missing.remove(name.as_str()) {
                    extras.push(PickerItem::Emoticon { name: name.clone() });
                }
                if missing.is_empty() { break; }
            }
        }
        extras
    }

    fn variant_extras(&self, available: &[PickerItem]) -> Vec<PickerItem> {
        // Recent and Favorites share only currently eligible parent variants.
        // A successful favorite outlives the bounded MRU; neither adds variants
        // to All, and dropping the parent from the filter still hides its tones.
        available.iter().filter_map(PickerItem::variant_base)
            .flat_map(|base| emoji_family(base).iter().copied().skip(1))
            .map(picker_emoji)
            .filter(|item| self.recent.contains(item) || self.favorites.contains(item))
            .collect()
    }

    fn remember(&mut self, item: &PickerItem) {
        if self.owner.is_none() { return; }
        self.recent.retain(|old| old != item);
        self.recent.insert(0, item.clone());
        self.recent.truncate(MAX_OWNED_EMOTICONS);
    }

    fn toggle_favorite(&mut self, item: &PickerItem) {
        if self.owner.is_none() { return; }
        if self.favorites.contains(item) {
            self.favorites.retain(|old| old != item);
        } else if self.favorites.len() < MAX_OWNED_EMOTICONS + CURATED_EMOTICONS.len() + QUICK_EMOJIS.len() {
            self.favorites.push(item.clone());
        }
    }
}

// The frozen full-draft regression previously combined a read_response lookup
// (which may fall back to the preceding pass) and a text check. Capture the
// actual returned registration for this test frame, not a guessed widget or
// a second input path. No production cache, draft contents or input authority.
#[cfg(test)]
#[derive(Clone, Debug)]
struct TrayRegistrationReceipt {
    frame: u64,
    scope: Id,
    // Exact logical widget, full box, current branch, actual response enabled.
    controls: Vec<(Id, Rect, bool, Option<bool>)>,
}

// A selection is just a navigation hint for this visit, never an input
// witness. An empty/filtered projection must not turn its first replacement
// into a remembered choice unless the user navigates to it.
#[derive(Clone, Default)]
struct TraySelection([Option<PickerItem>; TrayTab::ALL.len()]);

impl TraySelection {
    fn choose(
        &self, tab: TrayTab, items: &[PickerItem], fallback: Option<&PickerItem>,
    ) -> Option<PickerItem> {
        self.0[tab.index()].as_ref().filter(|item| items.contains(item))
            .or_else(|| fallback.filter(|item| items.contains(item)))
            .or_else(|| items.first())
            .cloned()
    }

    fn remember(&mut self, tab: TrayTab, items: &[PickerItem], selected: &PickerItem, explicit: bool) {
        let previous = &mut self.0[tab.index()];
        if previous.as_ref().is_none_or(|item| items.contains(item)) || explicit {
            *previous = Some(selected.clone());
        }
    }
}

// A private search must not replace a tab's full-collection page/selection.
// Within each projection the anchor is the item, not its changing index.
#[derive(Clone, Default)]
struct TrayAnchors {
    unfiltered: TraySelection,
    filtered: TraySelection,
    browsing_filtered: bool,
}

impl TrayAnchors {
    fn current(&self, filtered: bool) -> &TraySelection {
        if filtered { &self.filtered } else { &self.unfiltered }
    }

    fn remember(&mut self, filtered: bool, tab: TrayTab, items: &[PickerItem],
        selected: &PickerItem, explicit: bool,
    ) {
        let anchors = if filtered { &mut self.filtered } else { &mut self.unfiltered };
        anchors.remember(tab, items, selected, explicit);
    }

    fn unfiltered_anchor(&self, tab: TrayTab, items: &[PickerItem]) -> Option<&PickerItem> {
        self.unfiltered.0[tab.index()].as_ref().filter(|item| items.contains(item))
    }
}

#[derive(Clone)]
struct TrayCursor {
    scope: Id,
    frame: u64,
    layout: (TrayLayout, f32),
    tab: TrayTab,
    item: Option<PickerItem>,
    selection: TrayAnchors,
    focus: Option<Id>,
    // Only exact fully visible controls painted on the preceding frame may act.
    painted: Vec<(Id, Rect)>,
    draft: Id,
    tap: VisibleTap,
    inventory_requested_at: Option<f64>,
}

impl TrayCursor {
    fn matches_paint(&self, frame: u64, draft: Id, layout: (TrayLayout, f32),
        tab: TrayTab, controls: &[(Id, Rect)],
    ) -> bool {
        self.frame.checked_add(1) == Some(frame) && self.layout == layout
            && self.tab == tab && self.draft == draft && self.painted == controls
    }
}

// A search/variant restoration already painted its final controls; fence its
// own input and retire its old tap, but keep its current paint as a witness
// for the next independent contact. Model changes whose final projection is
// not on screen yet must instead discard both.
fn finish_tray_input(
    controls: &mut Vec<(Id, Rect)>, tap: &mut VisibleTap, retire_projection: bool, restored: bool,
) {
    if retire_projection {
        controls.clear();
    }
    if retire_projection || restored {
        *tap = VisibleTap::default();
    }
}

fn current_tray_cursor(
    cached: Option<TrayCursor>, scope: Id, frame: u64, active: bool,
) -> Option<TrayCursor> {
    cached.filter(|c| active && c.scope == scope
        && frame.checked_sub(c.frame).is_some_and(|gap| gap <= 1))
}

// An explicit host-open sentinel is a new picker visit even when B then
// reopen happen on adjacent frames of the same conversation/page scope.
fn opened_tray_cursor(
    cached: Option<TrayCursor>, scope: Id, frame: u64, active: bool, reopened: bool,
) -> Option<TrayCursor> {
    current_tray_cursor(cached, scope, frame, active && !reopened)
}

fn tray_owns_focus(cursor: &TrayCursor, id: Id) -> bool {
    // The search editor deliberately has no painted buttons while editing.
    // Its scoped anchor still belongs to this tray when reflow hides the row.
    id == cursor.scope.with("emoticon-search") || id == cursor.scope.with("emoticon-clear")
        // A tab still owns focus while the newly selected model awaits its
        // first paint, but its old controls cannot authorize activation.
        || TrayTab::ALL.iter().any(|&tab| id == tab_id(cursor.scope, tab))
        || cursor.painted.iter().any(|(key, _)| *key == id)
}

fn tray_direction_origin(
    prior: Option<&TrayCursor>, frame: u64, from: Option<(Id, Place)>,
) -> Option<Id> {
    let prior = prior?;
    let (id, Place::Page) = from? else { return None; };
    (prior.frame.checked_add(1) == Some(frame)
        && prior.focus == Some(id) && tray_owns_focus(prior, id)).then_some(id)
}

fn tray_direction_target(
    controls: &[(Id, Rect)], scope: Id, origin: Id, intended: Id,
    selected_cell: Option<Id>, tab: TrayTab,
) -> Option<Id> {
    let search = scope.with("emoticon-search");
    let clear_to_search = (origin == scope.with("emoticon-clear")).then_some(search);
    [Some(intended), Some(origin), clear_to_search, selected_cell, Some(search), Some(tab_id(scope, tab))]
        .into_iter().flatten().find(|id| controls.iter().any(|(key, _)| key == id))
}

fn tray_reflow_focus(
    prior: &TrayCursor, current: Option<Id>, controls: &[(Id, Rect)],
    selected_cell: Option<Id>, current_tab: Id,
) -> Option<Id> {
    let old = prior.focus.filter(|&id| tray_owns_focus(prior, id))?;
    let visible = |id| controls.iter().any(|(key, _)| *key == id);
    if current.is_some_and(visible) {
        return None; // A real destination is already selected.
    }
    let search = prior.scope.with("emoticon-search");
    let clear_to_search = (old == prior.scope.with("emoticon-clear")).then_some(search);
    [Some(old), clear_to_search, selected_cell, Some(search), Some(current_tab)]
        .into_iter().flatten().find(|&id| visible(id))
}

fn tab_id(scope: Id, tab: TrayTab) -> Id {
    scope.with(("tab", tab))
}

fn cell_id(scope: Id, tab: TrayTab, item: &PickerItem) -> Id {
    item_id(scope.with(("cell", tab)), item)
}

fn favorite_id(scope: Id, item: &PickerItem) -> Id {
    scope.with(("favorite", item))
}

fn tray_input_stamp(
    composition: Id, query: &str, editing: bool, available: &[PickerItem], search: bool,
    pixels_per_point: f32,
) -> Id {
    // Equal point-space layout is not proof of the same physical hit targets
    // after a compositor density change. Keep item/focus IDs independent.
    composition.with((query, editing, available, search, pixels_per_point.to_bits()))
}

fn tray_projection_stamp(draft: Id, projected: &[PickerItem]) -> Id {
    // Recent/Favorites can reorder without the inventory catalog changing.
    draft.with(projected)
}

fn exact_cell(previous: Option<&TrayCursor>, frame: u64, draft: Id, id: Id, rect: Rect) -> bool {
    previous.is_some_and(|prev| prev.frame.checked_add(1) == Some(frame)
        && prev.draft == draft
        && prev.painted.iter().any(|&(old_id, old_rect)| old_id == id && old_rect == rect))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InventoryRead {
    Pending,
    Ready,
    Unavailable,
}

fn owner_inventory(state: &client::State) -> Option<&model::Inventory> {
    let owner = state.steam_id;
    if owner == 0 { return None; }
    state.inventories.get(&(owner, STEAM_COMMUNITY_APP_ID, STEAM_COMMUNITY_CONTEXT_ID))
        .filter(|inv| inv.steam_id == owner && inv.app_id == STEAM_COMMUNITY_APP_ID
            && inv.context_id == STEAM_COMMUNITY_CONTEXT_ID)
}

fn picker_scale(base: f32, width: f32, height: f32) -> Option<f32> {
    // A header, three tabs and at least one real row must fit the safe area.
    // A temporary reduction is confined to the tray, never a saved scale change.
    if !base.is_finite() || !width.is_finite() || !height.is_finite()
        || width < 108.0 || height < 80.0 || base <= 0.0
    { return None; }
    // On a short viewport, the hit target does not shrink with typography.
    let height_scale = (height - paint::MIN_HIT_TARGET_PX) / 108.0;
    Some(base.min(height / 160.0).min(height_scale).min(width / 168.0))
}

#[allow(clippy::too_many_arguments)]
fn tray_layout_or_retire(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    target: ChatTarget,
    bounds: Rect,
    base_scale: f32,
    scope: Id,
    cache_key: Id,
    cached: Option<&TrayCursor>,
    active: bool,
) -> Option<(TrayLayout, f32)> {
    let layout = picker_scale(base_scale, bounds.width(), bounds.height())
        .and_then(|scale| tray_layout(bounds, scale).map(|layout| (layout, scale)));
    if layout.is_none() && ctx.current_pass_index() == 0 && !ctx.will_discard() {
        // Avoid an invisible tray trapping the composer. The focus handoff
        // belongs only to this presentation, never another overlay's widget.
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|data| { data.remove::<TrayCursor>(cache_key); });
        let search = scope.with("emoticon-search");
        ctx.memory_mut(|memory| memory.surrender_focus(search.with("query")));
        let owned_focus = bp.focus.current == Some(first_item_id())
            || bp.focus.current == Some(search)
            || cached.is_some_and(|cursor| cursor.scope == scope
                && frame.checked_sub(cursor.frame).is_some_and(|gap| gap <= 1)
                && bp.focus.current.is_some_and(|id| tray_owns_focus(cursor, id)));
        if active {
            close_picker(bp, ctx, target, owned_focus);
        } else {
            bp.drafts.emoticon_search.retire(ctx);
            bp.drafts.emoticon_variants = None;
        }
    }
    layout
}

fn inventory_read(inv: Option<&model::Inventory>, pending: bool) -> InventoryRead {
    match inv {
        Some(inv) if inv.error.is_none() => InventoryRead::Ready,
        Some(_) => InventoryRead::Unavailable,
        None if pending => InventoryRead::Pending,
        None => InventoryRead::Unavailable,
    }
}

// A pointer hover can change Focus.current while cells register. Only a sealed
// snapshot after registration may paint a highlight or consume an activation.
fn chosen_cell(focused: Option<Id>, cell: Id, activated: bool, accept: bool) -> (bool, bool) {
    let selected = focused == Some(cell);
    (selected, selected && activated && accept)
}

// Native candidate selection can deliver Enter before its Commit, or in
// the same input batch. Hold the previous preedit through the entire batch.
fn query_ime_owns_enter(
    state: &mut super::super::chat_drafts::EmoticonSearch, events: &[egui::Event],
) -> bool {
    let mut owns_enter = state.native_preedit_active();
    for event in events {
        if let egui::Event::Ime(ime) = event {
            owns_enter |= matches!(ime, egui::ImeEvent::Preedit { .. }
                | egui::ImeEvent::Commit(_) | egui::ImeEvent::Disabled
                | egui::ImeEvent::DeleteSurrounding { .. });
            state.observe_native_ime(ime);
        }
    }
    owns_enter
}

// A native compositor can commit one candidate and start the next in the
// same paint. Only a definite Commit followed by uninterrupted Preedit can
// supply a new cancellation baseline. Leave mixed editing batches alone.
fn query_ime_rebase_event(events: &[egui::Event]) -> Option<&egui::ImeEvent> {
    use egui::{Event, ImeEvent, Key};
    let mut committed = false;
    let mut tail = None;
    for event in events {
        match event {
            Event::Ime(ImeEvent::Commit(text)) => {
                committed = !text.is_empty() && !text.contains(['\n', '\r']);
                tail = None;
            }
            Event::Ime(ime @ ImeEvent::Preedit { text, .. })
                if committed && !text.is_empty() && !text.contains(['\n', '\r']) =>
            {
                tail = Some(ime);
            }
            // The existing IME admission has already fenced Enter.
            Event::Key { key: Key::Enter, .. } | Event::Key { pressed: false, .. } => {}
            _ => {
                committed = false;
                tail = None;
            }
        }
    }
    tail
}

fn rebase_query_ime_cancel(
    state: &mut super::super::chat_drafts::EmoticonSearch,
    preedit: &egui::ImeEvent,
    cursor: egui::text::CCursorRange,
) {
    let egui::ImeEvent::Preedit { text, .. } = preedit else { return; };
    let range = cursor.as_sorted_char_range();
    let byte_at = |index: usize| state.query.char_indices().map(|(byte, _)| byte)
        .chain(std::iter::once(state.query.len())).nth(index);
    let Some((start, end)) = byte_at(range.start.0).zip(byte_at(range.end.0)) else { return; };
    let painted = &state.query[start..end];
    // TextEdit's painted selection is the newly inserted composition for
    // this event order. Exact text (or its char-limit-clipped prefix) also
    // guards against mistaking an ordinary keyboard selection for preedit.
    if !state.native_preedit_active()
        || (painted != text && !(state.query.chars().count() == MAX_QUERY_CHARS
            && text.starts_with(painted)))
    {
        return;
    }
    let mut committed = state.query.clone();
    committed.replace_range(start..end, "");
    let displayed = std::mem::take(&mut state.query);
    state.cancel_native_preedit();
    state.query = committed;
    state.observe_native_ime(preedit);
    state.query = displayed;
}

/// A real local text editor for the query plus the existing Steam OSK for
/// touch/controller. No action here has a ChatTarget or a sending client.
fn edit_tray_query(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, search_id: Id, opening: bool, input_current: bool,
) {
    let screen = f.view.intersect(ui.clip_rect());
    let s = f.s;
    if !screen.is_positive() || screen.height() < 120.0 * s {
        bp.drafts.emoticon_search.finish_edit();
        return;
    }
    let dir = bp.focus.last_dir.filter(|_| input_current && !opening && !bp.focus.by_pointer
        && bp.focus.direction_source_id() == Some(search_id));
    let press = bp.focus.take_press() && input_current && !opening && dir.is_none()
        && bp.focus.current == Some(search_id);
    let pad = bp.device == super::super::input::Device::Pad;
    let back = bp.drafts.emoticon_search.take_back();
    let input = if back {
        osk::OskInput { back: true, ..Default::default() }
    } else {
        osk::OskInput {
            dir: dir.filter(|_| pad),
            confirm: press && pad,
            rt: input_current && f.rt && !opening && dir.is_none(),
            ..Default::default()
        }
    };
    bp.focus.redirect_direction(search_id);
    bp.focus.hide_ring();
    bp.preferred = Some(search_id);
    let state = &mut bp.drafts.emoticon_search;
    let editor = search_id.with("query");
    let frame = ui.ctx().cumulative_frame_nr();
    let back_fenced = BigPicture::chat_back_frame(ui.ctx()) || !input_current;
    let ime_cancelled = state.native_cancel_fenced(frame);
    let mut ime_owns_enter = ime_cancelled || state.native_preedit_active() || state.keyboard.composing();
    let mut next_preedit = None;
    if !back_fenced && !ime_cancelled && ui.ctx().memory(|m| m.has_focus(editor)) {
        ime_owns_enter |= ui.ctx().input_mut(|i| {
            next_preedit = query_ime_rebase_event(&i.events).cloned();
            let owned = query_ime_owns_enter(state, &i.events);
            if owned {
                // Preserve the actual IME events for TextEdit, but its
                // ordinary single-line Return must not surrender focus.
                i.events.retain(|event| !matches!(event,
                    egui::Event::Key { key: egui::Key::Enter, .. }));
            }
            owned
        });
    }
    let margin = (12.0 * s).min(screen.width() * 0.04);
    let row_h = search_header_height(s) + 8.0 * s;
    let bar = Rect::from_min_max(
        screen.min + vec2(margin, margin),
        pos2(screen.right() - margin, screen.top() + margin + row_h),
    );
    let keyboard_screen = Rect::from_min_max(pos2(screen.left(), bar.bottom() + margin), screen.max);
    let mut close = press && !pad && !back_fenced && !ime_owns_enter;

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
            if physical_edit.has_focus() && let Some(preedit) = next_preedit.as_ref()
                && let Some(cursor) = egui::TextEdit::load_state(ui.ctx(), editor)
                    .and_then(|state| state.cursor.char_range())
            {
                rebase_query_ime_cancel(state, preedit, cursor);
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

/// Draw the real Steam tabbed picker, retaining item identity instead of
/// collection indices across a late inventory read, tab change, or resize.
/// Returns only the consumed height. The picker commits its own scoped draft
/// edit once, before giving focus back; no transferable token or send action.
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
) -> f32 {
    let Some(target) = bp.chat_for else { return 0.0; };
    let frame = ui.ctx().cumulative_frame_nr();
    let first_pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let cache_key = Id::unique(("bp-chat-picker-cursor", bp.in_game(), ui.ctx().viewport_id()));
    let history_key = Id::unique(("bp-chat-picker-history", ui.ctx().viewport_id()));
    let cached = ui.ctx().data(|d| d.get_temp::<TrayCursor>(cache_key));
    let owner = f.app.state.steam_id;
    let account_epoch = f.app.qam_identity_epochs().0;
    let owner_key = (owner != 0).then(|| Id::unique((owner, account_epoch, f.app.state.launch_epoch)));
    // This scope also names the editor used by consume_chat_search_back.
    let scope = super::super::chat_drafts::EmoticonSearch::scope(owner, account_epoch,
        f.app.state.launch_epoch, target, bp.page_focus_epoch, steam_skin).with((bp.in_game(), ui.ctx().viewport_id()));
    let edit = PickerEdit::new(bp, &f.app.state, target, frame, account_epoch);
    let composition = edit.composition;
    let url_open = steam_skin && ui.ctx().data(|d|
        d.get_temp::<Option<String>>(Id::unique(("bp-chat-pending-url", target))).flatten().is_some());
    let back_fenced = BigPicture::chat_back_frame(ui.ctx());
    let back_paint_only = ui.ctx().data(|d| d.get_temp::<(u64, u64)>(Id::unique("bp-chat-back-paint-only")))
        == Some((frame, bp.page_focus_epoch));
    let active = (ui.is_enabled() || back_paint_only) && ui.opacity() >= 0.99 && !url_open && !f.app.exiting
        && !bp.chat_keys && !bp.osk.composing() && bp.chat_visible(target, ui.ctx())
        && (f.app.demo || bp.drafts.accepts_picker_owner(&f.app.state))
        && super::super::handoff::focused(ui.ctx());
    if first_pass && active {
        bp.drafts.observe_emoticon_input(ui.ctx());
    }
    let outer_bottom = bottom;
    let bounds = Rect::from_min_max(pos2(left, head_bottom), pos2(right, bottom))
        .intersect(ui.clip_rect()).intersect(f.view);
    let Some((layout, s)) = tray_layout_or_retire(
        bp, ui.ctx(), target, bounds, f.s, scope, cache_key, cached.as_ref(), active,
    ) else {
        return 0.0;
    };
    let left = layout.bounds.left();
    let right = layout.bounds.right();
    let bottom = layout.bounds.bottom();
    let search_id = scope.with("emoticon-search");
    let clear_id = scope.with("emoticon-clear");
    let reopened = first_pass && active && bp.focus.current == Some(first_item_id());
    if first_pass {
        if reopened {
            // Old native query focus must not survive a newly opened tray.
            ui.ctx().memory_mut(|m| m.surrender_focus(search_id.with("query")));
            let _ = bp.focus.take_press();
        }
        if active && layout.search {
            bp.drafts.emoticon_search.observe(scope, frame, reopened);
        } else {
            if active {
                // The tray can remain visible when its search row stops
                // fitting. Retire only this exact vanished query widget.
                ui.ctx().memory_mut(|m| m.surrender_focus(search_id.with("query")));
            }
            bp.drafts.emoticon_search = Default::default();
        }
    }
    let layer = bp.drafts.emoticon_variants.filter(|layer|
        active && !reopened && layer.is_current(scope, composition, frame));
    let returning = layer.filter(|layer| layer.returning);
    let variants = layer.filter(|layer| !layer.returning);
    let transitioning = bp.drafts.emoticon_variants.is_some() && variants.is_none();
    if first_pass {
        bp.drafts.emoticon_variants = variants.map(|layer| super::super::chat_drafts::EmoticonVariants {
            frame, ..layer
        });
    }
    let search = variants.is_none() && active && layout.search
        && bp.drafts.emoticon_search.current(scope, frame);
    let editing = search && bp.drafts.emoticon_search.editing;
    let browse = active && !editing;
    let cell_scope = variants.map_or(scope, |layer| scope.with(("variants", layer.base)));
    let variant_back = scope.with("variant-back");
    let reader_current = f.app.demo || bp.drafts.accepts_picker_edge(target, frame);
    let can_input = browse && reader_current && ui.is_enabled() && !back_fenced && !back_paint_only;
    let query = if search { bp.drafts.emoticon_search.query.clone() } else { String::new() };
    let mut history = ui.ctx().data(|d| d.get_temp::<TrayHistory>(history_key)).unwrap_or_default();
    history.bind(owner_key);
    let prior = opened_tray_cursor(cached, scope, frame, active, reopened);
    let inv = owner_inventory(&f.app.state);
    let mut requested_at = prior.as_ref().and_then(|c| c.inventory_requested_at);
    // A missing cache is not an empty inventory. Use the normal read path once
    // per visible visit, not on every paint or while offline/covered.
    if inv.is_none() && requested_at.is_none() && can_input && owner != 0
        && !f.app.demo && matches!(f.app.state.link, client::Link::Online)
        && first_pass
    {
        f.app.client.send(client::Command::LoadInventory {
            steam_id: owner, app_id: STEAM_COMMUNITY_APP_ID,
            context_id: STEAM_COMMUNITY_CONTEXT_ID,
            language: i18n::language().steam_name().into(),
        });
        requested_at = Some(f.now);
    }
    let read = inventory_read(inv, requested_at.is_some_and(|time| f.now >= time && f.now - time < 10.0)
        && matches!(f.app.state.link, client::Link::Online));
    if read == InventoryRead::Pending {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
    }
    let confirmed = f.app.state.owned_osk_assets().map_or(&[][..], |(names, _)| names);
    let default_query = normalize_query(&query).is_empty();
    let available = if default_query {
        collect_items(&f.app.state)
    } else {
        matching_items(inv, confirmed, &query)
    };
    let mut extras = history.variant_extras(&available);
    if default_query { extras.extend(history.inventory_extras(&available, inv, confirmed)); }
    let history_available = (!extras.is_empty())
        .then(|| available.iter().cloned().chain(extras).collect::<Vec<_>>());
    let for_tab = |tab| -> &[PickerItem] {
        if tab == TrayTab::All { &available } else { history_available.as_deref().unwrap_or(&available) }
    };
    let draft_base = tray_input_stamp(composition.with((cell_scope, history_available.as_deref())),
        &query, editing, &available, layout.search, ui.ctx().pixels_per_point());
    let mut tab = prior.as_ref().map_or(TrayTab::All, |c| c.tab);
    let initial_tab = tab;
    let filtered = !default_query;
    let mut selection = prior.as_ref().map_or_else(TrayAnchors::default, |c| c.selection.clone());
    let project = |history: &TrayHistory, tab| match variants {
        Some(layer) => emoji_family(layer.base).iter().copied().map(picker_emoji).collect(),
        None => history.items(tab, for_tab(tab)),
    };
    let pad_x = (14.0 * s).min((right - left).max(0.0) * 0.1);
    let pad_y = 8.0 * s;
    let gap = 6.0 * s;
    let tabs_h = 34.0 * s;
    let cell_h = tray_cell_height(s);
    let grid_w = right - left - pad_x * 2.0;
    let cols = layout.cols;
    let capacity = layout.max_rows * cols;
    let mut items = project(&history, tab);
    let draft = tray_projection_stamp(draft_base, &items);
    let restore_id = if browse && first_pass && search {
        let exact_ids: Vec<_> = items.iter()
            .map(|item| cell_id(cell_scope, tab, item)).collect();
        bp.drafts.emoticon_search.take_restore(scope, frame, &exact_ids, search_id)
            .map(|id| {
                // Clearing in the editor returns to the full tab's anchor,
                // not to the most recently focused search result.
                if !filtered {
                    selection.unfiltered_anchor(tab, &items)
                        .map_or(search_id, |item| cell_id(cell_scope, tab, item))
                } else { id }
            })
    } else { None };
    // When reflow removes the search row outright, its previous result must
    // not override the saved full tab just because that result is still visible.
    let restore_id = restore_id.or_else(|| {
        if !can_input || !first_pass || filtered || variants.is_some() || transitioning {
            return None;
        }
        let old = prior.as_ref().filter(|old| old.tab == tab && old.selection.browsing_filtered)?;
        let focus = old.focus?;
        let old_item = old.item.as_ref()?;
        (bp.focus.current == Some(focus)
            && (focus == cell_id(cell_scope, tab, old_item) || focus == favorite_id(scope, old_item)))
            .then(|| selection.unfiltered_anchor(tab, &items).or_else(|| items.first())
                .map_or_else(|| tab_id(scope, tab), |item| cell_id(cell_scope, tab, item)))
    });
    let restored = restore_id.is_some() || returning.is_some();
    let neutral_pass = can_input && first_pass && !restored && !transitioning && !f.x && !f.y;
    let fresh = prior.as_ref().is_some_and(|p| p.frame.checked_add(1) == Some(frame) && p.draft == draft);
    let shoulder = variants.is_none() && neutral_pass && fresh && (f.lb ^ f.rb);
    if shoulder {
        tab = tab.step(f.lb);
        items = project(&history, tab);
        let _ = bp.focus.take_press();
        bp.focus.redirect_direction(tab_id(scope, tab));
    }
    let returned_item = returning.map(|layer| picker_emoji(layer.base))
        .filter(|item| items.contains(item));
    let previous_item = prior.as_ref().filter(|c| c.tab == tab
        && c.selection.browsing_filtered == filtered).and_then(|c| c.item.as_ref());
    let mut selected = returned_item.clone().or_else(|| if variants.is_some() {
        previous_item.filter(|item| items.contains(item)).or_else(|| items.first()).cloned()
    } else {
        selection.current(filtered).choose(tab, &items, previous_item)
    });
    // Restore the token in the original tab, or the tab if it disappeared.
    // An invalidated composition never restores the prior token/click.
    let variant_restore = (transitioning && active && !reopened).then(|| returned_item.as_ref()
        .map_or_else(|| tab_id(scope, tab), |item| cell_id(scope, tab, item)));
    if first_pass && let Some(id) = variant_restore {
        bp.focus.redirect_direction(id);
        bp.preferred = Some(id);
    }
    let mut index = selected.as_ref().and_then(|item| items.iter().position(|i| i == item)).unwrap_or(0);
    if let Some(id) = restore_id {
        if let Some(position) = items.iter().position(|item| cell_id(cell_scope, tab, item) == id) {
            index = position;
            selected = items.get(position).cloned();
        }
        bp.focus.redirect_direction(id);
        bp.preferred = Some(id);
    }
    // Global focus has already taken one geometric step on the old paint.
    // Replace it only for an exact prior tray origin, even if the new filter
    // is empty or the viewport can no longer fit the old search/grid row.
    // The wheel belongs to the same painted collection, not to the
    // transcript or a replacement reached while the pointer stayed still.
    let grid_h = tray_grid_height(items.len(), capacity, cols, cell_h, gap);
    let grid_bottom = bottom - pad_y;
    let grid = Rect::from_min_max(pos2(left + pad_x, grid_bottom - grid_h),
        pos2(right - pad_x, grid_bottom));
    // Read once against the preceding exact paint. A surviving projection
    // may page, while a tap is still revalidated against current geometry.
    let gesture_owner = prior.as_ref().filter(|old| neutral_pass && !shoulder && fresh
        && bp.focus.last_dir.is_none() && old.layout == (layout, s) && old.tab == tab);
    let mut tap = gesture_owner.map_or_else(VisibleTap::default, |old| old.tap);
    let pageable = variants.is_none() && items.len() > capacity && grid.is_positive();
    let gesture = gesture_owner.map_or_else(PopupGesture::default, |old| {
        let mode = if pageable { PopupTouch::Page(grid) } else { PopupTouch::Tap };
        tap.tray_gesture(ui, &old.painted, mode, |slot, id| {
            slot / capacity == index / capacity
                && items.get(slot).is_some_and(|item| cell_id(cell_scope, tab, item) == id)
        })
    });
    let wheel = gesture_owner.filter(|old| items.len() > capacity
        && selected.as_ref().is_some_and(|item| {
            let id = cell_id(cell_scope, tab, item);
            old.painted.iter().any(|(key, _)| *key == id)
        })).and_then(|_| tray_wheel_on_grid(ui, grid));
    let page = gesture.next_page.or(wheel);
    let page_target = page.and_then(|next| tray_wheel_index(index, items.len(), capacity, next))
        .and_then(|next| {
            index = next;
            selected = items.get(next).cloned();
            selected.as_ref().map(|item| cell_id(cell_scope, tab, item))
        });
    if gesture.retired_native {
        // Do not let the projected pointer move focus to a neighboring cell
        // mid-swipe or click its replacement. Keep an independent new pad edge.
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    if page.is_some() {
        let _ = bp.focus.take_press();
        if gesture.next_page.is_some() {
            ui.ctx().request_repaint();
        }
    }
    let direction = if neutral_pass && !shoulder && page.is_none() && !bp.focus.by_pointer {
        tray_direction_origin(prior.as_ref(), frame, bp.focus.direction_source())
            .zip(bp.focus.last_dir)
    } else { None };
    let mut destination = direction.map(|(origin, _)| origin);
    if let Some((origin, dir)) = direction
        && fresh && prior.as_ref().is_some_and(|p| p.layout == (layout, s))
    {
        // A changed projection is reveal-only: an old direction must not
        // navigate the replacement item/index or use a newly computed column.
        if variants.is_some() && origin == variant_back {
            if dir == Dir::Down { destination = selected.as_ref().map(|item| cell_id(cell_scope, tab, item)); }
        } else if search && (origin == search_id || origin == clear_id) {
            destination = match dir {
                Dir::Up => Some(tab_id(scope, tab)),
                Dir::Down => Some(selected.as_ref().map_or_else(
                    || tab_id(scope, tab), |item| cell_id(cell_scope, tab, item))),
                Dir::Left if origin == clear_id => Some(search_id),
                Dir::Right if origin == search_id && !query.is_empty() => Some(clear_id),
                _ => destination,
            };
        } else if variants.is_none()
            && let Some(focused_tab) = TrayTab::ALL.into_iter().find(|&t| origin == tab_id(scope, t))
        {
            match dir {
                Dir::Left | Dir::Right => {
                    tab = focused_tab.step(dir == Dir::Left);
                    items = project(&history, tab);
                    selected = selection.current(filtered).choose(tab, &items, None);
                    index = selected.as_ref().and_then(|item| items.iter().position(|i| i == item)).unwrap_or(0);
                    destination = Some(tab_id(scope, tab));
                }
                Dir::Down => {
                    if focused_tab != tab {
                        tab = focused_tab;
                        items = project(&history, tab);
                        selected = selection.current(filtered).choose(tab, &items, None);
                        index = selected.as_ref().and_then(|item| items.iter().position(|i| i == item)).unwrap_or(0);
                    }
                    if search {
                        destination = Some(search_id);
                    } else if let Some(item) = &selected {
                        destination = Some(cell_id(cell_scope, tab, item));
                    }
                }
                Dir::Up => {
                    if let Some(item) = &selected { destination = Some(favorite_id(scope, item)); }
                }
            }
        } else if let Some(item) = &selected {
            if origin == favorite_id(scope, item) {
                destination = Some(tab_id(scope, tab));
            } else if origin == cell_id(cell_scope, tab, item) {
                if dir == Dir::Up && index < cols {
                    destination = Some(if variants.is_some() { variant_back }
                        else if search { search_id } else { tab_id(scope, tab) });
                } else if let Some(next) = tray_next(index, items.len(), cols, dir) {
                    index = next;
                    selected = items.get(index).cloned();
                    destination = selected.as_ref().map(|item| cell_id(cell_scope, tab, item));
                }
            }
        }
    }
    // The host opens with an ordinal sentinel. No ordinal is a live cell ID:
    // an asynchronous inventory insertion cannot retarget an old input.
    if browse && first_pass && !restored && (prior.is_none() || bp.focus.current == Some(first_item_id())) {
        if let Some(item) = &selected {
            bp.focus.current = Some(cell_id(cell_scope, tab, item));
        } else {
            bp.focus.current = Some(if search { search_id } else { tab_id(scope, tab) });
        }
    } else if browse && first_pass && !restored && let Some(prev) = prior.as_ref()
        && prev.focus.is_some_and(|id| prev.item.as_ref().is_some_and(|old|
            id == cell_id(cell_scope, prev.tab, old) || id == favorite_id(scope, old)))
        && !items.iter().any(|candidate| bp.focus.current == Some(cell_id(cell_scope, tab, candidate))
            || bp.focus.current == Some(favorite_id(scope, candidate)))
        && !TrayTab::ALL.iter().any(|&t| bp.focus.current == Some(tab_id(scope, t)))
        && bp.focus.current != Some(variant_back)
        && !(search && bp.focus.current.is_some_and(|id| id == search_id || id == clear_id))
    {
        bp.focus.current = selected.as_ref().map(|item| cell_id(cell_scope, tab, item))
            .or(Some(if search { search_id } else { tab_id(scope, tab) }));
    }
    let start = index / capacity * capacity;
    let visible_count = items.len().saturating_sub(start).min(capacity);
    let painted_grid_h = tray_grid_height(items.len(), capacity, cols, cell_h, gap);
    let variant_padding = 2.0 * pad_y + gap;
    let header_h = if variants.is_some() {
        tray_variant_header_height(s, layout.bounds.height() - variant_padding - painted_grid_h)
    } else {
        28.0 * s
    };
    let fixed_h = if variants.is_some() { variant_padding + header_h }
        else { tray_fixed_height(s, layout.search) };
    let tray_h = fixed_h + painted_grid_h;
    let tray = Rect::from_min_max(pos2(left, bottom - tray_h), pos2(right, bottom));
    let clip = layout.bounds.intersect(tray);
    let p = ui.painter().with_clip_rect(clip);
    let rad = paint::radius(if steam_skin { zoo::MODAL_DIALOG_RADIUS_CSS * s } else { 16.0 * s });
    let fill = if steam_skin { SpPalette::GREYNEUTRAL_2 } else { Color32::from_black_alpha(150) };
    let border = if steam_skin { SpPalette::GREYNEUTRAL_8 } else { f.t.border };
    p.rect_filled(tray, rad, fill);
    p.rect_stroke(tray, rad, Stroke::new(1.0 * s, border), StrokeKind::Inside);
    let title_col = if steam_skin { SpPalette::HIGH_EMPHASIS } else { f.t.text };
    let hint_col = if steam_skin { SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
    let header_y = tray.top() + pad_y + header_h * 0.5;
    let title = match (variants.is_some(), read) {
        (false, InventoryRead::Pending) => t!("Loading…"),
        (false, InventoryRead::Unavailable) => t!("Unavailable"),
        _ => t!("Emoticons"),
    };

    let activation_ok = neutral_pass && !shoulder && page.is_none() && bp.focus.last_dir.is_none();
    let header_action = tray_header_action(tray, pad_x, pad_y, header_h);
    let variant_back_rect = variants.is_some().then_some(header_action);
    let favorite = selected.as_ref().filter(|_| variants.is_none()).map(|item| {
        let id = favorite_id(scope, item);
        (id, header_action, item.clone())
    });
    let tab_w = ((grid_w - gap * 2.0) / 3.0).max(1.0);
    let tabs_y = tray.top() + pad_y + header_h + gap;
    let tab_rects = TrayTab::ALL.into_iter().enumerate().filter(|_| variants.is_none()).map(|(i, t)| {
        let id = tab_id(scope, t);
        let rect = Rect::from_min_size(pos2(left + pad_x + i as f32 * (tab_w + gap), tabs_y),
            vec2(tab_w, tabs_h));
        (t, id, rect)
    }).collect::<Vec<_>>();
    let toolbar_top = tabs_y + tabs_h + gap;
    let search_h = search_header_height(s);
    let search_rects = (variants.is_none() && layout.search).then(|| {
        let clear_w = (grid_w * 0.28).max(paint::MIN_HIT_TARGET_PX).min((grid_w - gap) * 0.5);
        let field = Rect::from_min_size(pos2(left + pad_x, toolbar_top),
            vec2(grid_w - clear_w - gap, search_h));
        let clear = Rect::from_min_size(pos2(field.right() + gap, toolbar_top),
            vec2(clear_w, search_h));
        [(search_id, field, if query.is_empty() { t!("Search") } else { query.as_str() }, search),
         (clear_id, clear, t!("Clear"), search && !query.is_empty())]
    });
    let grid_top = if variants.is_some() { tabs_y }
        else { toolbar_top + if layout.search { search_h + gap } else { 0.0 } };
    let cell_w = ((grid_w - gap * (cols - 1) as f32) / cols as f32).max(1.0);
    let cell_rad = paint::radius(if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 10.0 * s });
    let draft_capacity = insertion_capacity(&bp.osk, &bp.drafts.text);
    let cell_rects = (0..visible_count).map(|pos| {
        let item = &items[start + pos];
        let cell = Rect::from_min_size(
            pos2(left + pad_x + (pos % cols) as f32 * (cell_w + gap),
                grid_top + (pos / cols) as f32 * (cell_h + gap)),
            vec2(cell_w, cell_h));
        // The base emoji can still open its family for inspection. Actual
        // insertions (including the variants inside that family) must fit.
        let can_activate = (variants.is_none() && item.variant_base().is_some())
            || insertion_plan_with(draft_capacity, &item.token()).is_some();
        (cell_id(cell_scope, tab, item), cell, item, can_activate)
    }).collect::<Vec<_>>();

    // Current, fully visible geometry authorizes both the keyboard target and
    // the same physical press/release. A new draft, tab, target or reflow
    // retires any press cached in the previous frame.
    let mut controls = Vec::new();
    if browse {
        controls.extend(favorite.iter().filter(|_| owner_key.is_some()).map(|(id, rect, _)| (*id, *rect))
            .chain(variant_back_rect.map(|rect| (variant_back, rect)))
            .chain(tab_rects.iter().map(|(_, id, rect)| (*id, *rect)))
            .chain(search_rects.iter().flatten().filter(|(_, _, _, enabled)| *enabled)
                .map(|(id, rect, _, _)| (*id, *rect)))
            .chain(cell_rects.iter().map(|(id, rect, _, _)| (*id, *rect)))
            .filter(|(_, rect)| popup_fully_visible(*rect, clip)));
    }
    let selected_cell = selected.as_ref().map(|item| cell_id(cell_scope, tab, item));
    let directed = page_target.filter(|id| controls.iter().any(|(key, _)| key == id))
        .or_else(|| direction.zip(destination).and_then(|((origin, _), intended)|
            tray_direction_target(&controls, scope, origin, intended, selected_cell, tab)));
    if let Some(id) = directed {
        let _ = bp.focus.take_press();
        bp.focus.redirect_direction(id);
        if page_target == Some(id) { bp.preferred = Some(id); }
    }
    let stable = prior.as_ref().filter(|p| p.matches_paint(frame, draft, (layout, s), tab, &controls));
    // A width/height/scale change or a vanished Clear button must not let
    // the global geometry fallback walk from this open tray to the composer.
    // This is restoration only; the old press/tap cannot act on the new row.
    let reflowed = if can_input && first_pass && !restored && !shoulder
        && directed.is_none() && stable.is_none()
        && (!bp.focus.by_pointer || prior.as_ref().is_some_and(|prev| bp.focus.current == prev.focus))
    {
        prior.as_ref().and_then(|prev| tray_reflow_focus(
            prev, bp.focus.current, &controls, selected_cell, tab_id(scope, tab),
        ))
    } else { None };
    if let Some(id) = reflowed {
        let _ = bp.focus.take_press();
        bp.focus.redirect_direction(id);
        bp.preferred = Some(id);
    }
    // Page motion was handled once against the preceding paint. Keep
    // unavailable cells in the focus geometry, never in the tap witness.
    let actionable = |id: Id| !cell_rects.iter()
        .any(|(cell, _, _, can_activate)| *cell == id && !can_activate);
    let released = if activation_ok && stable.is_some() {
        if let Some((id, rect, _)) = tap.armed && !actionable(id) {
            let slot = cell_rects.iter().position(|(cell, painted, _, _)| (*cell, *painted) == (id, rect))
                .filter(|_| pageable).map(|offset| start + offset);
            tap.keep_page_only(slot);
        }
        gesture.released.filter(|id| actionable(*id))
    } else {
        tap = VisibleTap::default();
        None
    };
    let native_release = ui.input(|input| native_popup_release(released, &input.raw.events));
    if native_release.is_some() {
        let _ = bp.focus.take_press();
    }
    let mut native_target = None;
    #[cfg(test)]
    let registrations = std::cell::RefCell::new(Vec::new());
    let mut register = |bp: &mut BigPicture, id: Id, rect: Rect, ui: &Ui| {
        if !controls.contains(&(id, rect)) { return false; }
        let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
        #[cfg(test)]
        registrations.borrow_mut().push((id, rect, true,
            hit.response.as_ref().map(|response| response.enabled())));
        let exact_native = native_release == Some(id)
            && hit.response.as_ref().is_some_and(|response| response.enabled());
        if exact_native { native_target = Some(id); }
        can_input && !restored && (exact_native || current_popup_activation(&hit, id, released))
    };
    let back_control = variant_back_rect.map(|rect| (rect, register(bp, variant_back, rect, ui)));
    let favorite = favorite.map(|(id, rect, item)| (id, rect, register(bp, id, rect, ui), item));
    let tab_controls = tab_rects.into_iter().map(|(t, id, rect)| (t, id, rect, register(bp, id, rect, ui)))
        .collect::<Vec<_>>();
    let search_controls = search_rects.into_iter().flatten().map(|(id, rect, label, enabled)|
        (id, rect, label, enabled, register(bp, id, rect, ui))).collect::<Vec<_>>();
    let mut inspected = None;
    let inspect_pointer = activation_ok && stable.is_some() && !restored && ui.input(|i|
        !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released()
            && i.pointer.delta().length_sq() > 1.0);
    let cells = cell_rects.into_iter().map(|(id, rect, item, can_activate)| {
        let visible = controls.contains(&(id, rect));
        let hit = if can_activate {
            register(bp, id, rect, ui)
        } else {
            if visible {
                let disabled = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(rect).disabled());
                let _hit = bp.focus.item(&disabled, id, rect, clip, Place::Page);
                #[cfg(test)]
                registrations.borrow_mut().push((id, rect, false,
                    _hit.response.as_ref().map(|response| response.enabled())));
                // Hover can inspect / select an item for favoriting, but cannot
                // arm a press, claim a confirm or turn into a later insertion.
                if inspect_pointer && ui.rect_contains_pointer(rect) {
                    inspected = Some(id);
                }
            }
            false
        };
        (id, rect, hit, item, can_activate)
    }).collect::<Vec<_>>();
    if let Some(id) = inspected {
        bp.focus.current = Some(id);
        bp.focus.by_pointer = true;
    }
    // Seal the scoped navigation/restoration or exact native target after
    // registration; a later hover cannot replace its focus in this frame.
    if let Some(id) = variant_restore.or(restore_id).or(directed).or(reflowed).or(native_target) {
        bp.focus.redirect_direction(id);
    }
    let final_focus = browse.then_some(bp.focus.current).flatten();
    let allow = |id, rect| activation_ok && stable.is_some() && exact_cell(prior.as_ref(), frame, draft, id, rect);
    let paint_control = |rect: Rect, label: &str, focused: bool, selected: bool, enabled: bool| {
        let fg = if enabled { emoticon_cell_fg(steam_skin, focused, &f.t) } else { hint_col };
        let bg = if steam_skin {
            if focused { SpPalette::FOCUS_BG } else if selected { SpPalette::GREYNEUTRAL_8 } else { SpPalette::GREYNEUTRAL_6 }
        } else if focused || selected { f.t.surface_hover } else { f.t.surface };
        p.rect_filled(rect, cell_rad, bg);
        paint::line(&p, rect.center(), Align2::CENTER_CENTER, label, w::font(16.0 * s), fg,
            (rect.width() - 10.0 * s).max(1.0));
    };
    let back_chosen = back_control.is_some_and(|(rect, hit)| {
        let (focused, chosen) = chosen_cell(final_focus, variant_back, hit, allow(variant_back, rect));
        paint_control(rect, t!("Back"), focused, false, true);
        apply_cell_focus_ring(bp, rect, s, steam_skin, focused);
        chosen
    });
    let mut open_search = false;
    let mut clear_search = false;
    for (id, rect, label, enabled, hit) in search_controls {
        let (focused, select) = chosen_cell(final_focus, id, hit, enabled && allow(id, rect));
        if select {
            open_search = id == search_id;
            clear_search = id == clear_id;
        }
        paint_control(rect, label, focused, false, enabled);
        apply_cell_focus_ring(bp, rect, s, steam_skin, focused);
    }
    let mut changed_tab = false;
    // Search/tab/favorite selections own this frame before a token is returned.
    for (t, id, rect, hit) in tab_controls {
        let (focused, select) = chosen_cell(final_focus, id, hit, allow(id, rect));
        paint_control(rect, t.label(), focused, t == tab, true);
        apply_cell_focus_ring(bp, rect, s, steam_skin, focused);
        if select && t != tab && !open_search && !clear_search {
            tab = t;
            changed_tab = true;
        }
    }
    let mut favorite_changed = false;
    if let Some((id, rect, hit, item)) = favorite {
        let (focused, select) = chosen_cell(final_focus, id, hit, allow(id, rect));
        paint_control(rect, if history.favorites.contains(&item) { t!("Unfavorite") } else { t!("Favorite") },
            focused, history.favorites.contains(&item), owner_key.is_some());
        apply_cell_focus_ring(bp, rect, s, steam_skin, focused);
        if select && !changed_tab && !open_search && !clear_search {
            history.toggle_favorite(&item);
            favorite_changed = true;
        }
    }
    let mut picked = None;
    // Native-only touch need not project an egui pointer. Read its local
    // position for feedback only; disabled cells never enter VisibleTap.
    let attempted_touch = if activation_ok && stable.is_some() {
        let global = ui.input(|input| input.raw.events.iter().rev().find_map(|event| match event {
            egui::Event::Touch { phase: egui::TouchPhase::Start | egui::TouchPhase::End, pos, .. } => Some(*pos),
            _ => None,
        }));
        global.filter(|&pos| ui.ctx().layer_id_at(pos).is_none_or(|layer| layer == ui.layer_id()))
            .map(|pos| ui.ctx().layer_transform_from_global(ui.layer_id()).map_or(pos, |tr| tr * pos))
    } else { None };
    let mut capacity_blocked = false;
    for (id, cell, hit, item, can_activate) in cells {
        let (focused, select) = chosen_cell(final_focus, id, hit, can_activate && allow(id, cell));
        capacity_blocked |= !can_activate && popup_fully_visible(cell, clip)
            && (focused || (can_input && ui.rect_contains_pointer(cell))
                || attempted_touch.is_some_and(|pos| cell.contains(pos)));
        if focused && !changed_tab { selected = Some(item.clone()); }
        apply_cell_focus_ring(bp, cell, s, steam_skin, focused);
        let cell_fill = if steam_skin {
            if focused { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_6 }
        } else if focused { f.t.surface_hover } else { f.t.surface };
        p.rect_filled(cell, cell_rad, cell_fill);
        if steam_skin && !focused {
            p.rect_stroke(cell, cell_rad, Stroke::new(1.0, SpPalette::GREYNEUTRAL_8), StrokeKind::Inside);
        }
        let fg = if can_activate { emoticon_cell_fg(steam_skin, focused, &f.t) } else { hint_col };
        let dimmed_art = (!can_activate).then(|| {
            let mut child = ui.new_child(egui::UiBuilder::new().id_salt(("capacity-art", id)).max_rect(cell));
            child.set_clip_rect(clip);
            child.set_opacity(ui.opacity() * 0.45);
            child
        });
        let art_ui = dimmed_art.as_ref().unwrap_or(ui);
        let icon_side = (cell_h - 14.0 * s).min(cell.width() - 8.0 * s).max(1.0);
        let icon_rect = Rect::from_center_size(cell.center(), vec2(icon_side, icon_side));
        match item {
            PickerItem::Emoticon { name } => {
                let url = steam_text::emoticon_url(name, true);
                if !popup_fully_visible(icon_rect, clip) || !w::paint_contain(art_ui, icon_rect, &url, Align2::CENTER_CENTER) {
                    paint::line(&p, cell.center(), Align2::CENTER_CENTER, &format!(":{name}:"),
                        w::font(14.0 * s), fg, (cell.width() - 8.0 * s).max(1.0));
                }
            }
            PickerItem::Emoji { glyph, file } => {
                let painted = popup_fully_visible(icon_rect, clip) && file.as_ref().is_some_and(|file|
                    w::paint_contain(art_ui, icon_rect, &steam_text::emoji_url(file), Align2::CENTER_CENTER));
                if !painted {
                    paint::line(&p, cell.center(), Align2::CENTER_CENTER, glyph,
                        w::font(24.0 * s), fg, cell.width().max(1.0));
                }
            }
        }
        if variants.is_none() && item.variant_base().is_some() {
            paint::line(&p, cell.right_bottom() - vec2(4.0 * s, 1.0 * s), Align2::RIGHT_BOTTOM,
                "▾", w::font(13.0 * s), fg, cell.width());
        }
        if select && picked.is_none() && !back_chosen && !changed_tab && !favorite_changed && !open_search && !clear_search {
            picked = Some(item);
        }
    }
    let title_pos = pos2(left + pad_x, header_y);
    let title_w = (grid_w * 0.46).max(1.0);
    if capacity_blocked {
        paint::line(&p, title_pos - vec2(0.0, 7.0 * s), Align2::LEFT_CENTER, title,
            w::font_semibold(13.0 * s), title_col, title_w);
        paint::line(&p, title_pos + vec2(0.0, 7.0 * s), Align2::LEFT_CENTER, t!("Character limit"),
            w::font(12.0 * s), title_col, title_w);
    } else {
        paint::line(&p, title_pos, Align2::LEFT_CENTER, title,
            w::font_semibold(17.0 * s), title_col, (grid_w * 0.42).max(1.0));
    }
    if visible_count == 0 {
        let label = if tab == TrayTab::All && read == InventoryRead::Pending {
            t!("Loading…")
        } else { t!("No results") };
        paint::line(&p, pos2(tray.center().x, grid_top + cell_h * 0.5), Align2::CENTER_CENTER,
            label, w::font(16.0 * s), hint_col, grid_w);
    }
    if changed_tab || favorite_changed {
        let projected = history.items(tab, for_tab(tab));
        let fallback = (!changed_tab).then_some(selected.as_ref()).flatten();
        selected = selection.current(filtered).choose(tab, &projected, fallback);
        controls.clear(); // newly selected model has not painted its rows yet
        bp.focus.current = Some(tab_id(scope, tab));
        ui.ctx().request_repaint();
    }
    let current_focus = bp.focus.current;
    if first_pass && can_input && variants.is_none() && !changed_tab && !favorite_changed
        && let Some(item) = &selected
        && current_focus == Some(cell_id(scope, tab, item))
        && controls.iter().any(|(id, _)| Some(*id) == current_focus)
    {
        selection.remember(filtered, tab, &items, item, fresh && (directed.is_some() || inspected.is_some()
            || (bp.focus.by_pointer && ui.input(|i| i.pointer.delta().length_sq() > 1.0))));
    }
    if first_pass && search && browse && !changed_tab && !favorite_changed
        && let Some(id) = current_focus.filter(|id| selected.as_ref()
            .is_some_and(|item| *id == cell_id(cell_scope, tab, item)))
        && controls.iter().any(|(key, _)| *key == id)
    {
        bp.drafts.emoticon_search.remember_token(id);
    }
    let retire_projection = picked.is_some() || back_chosen || !can_input
        || changed_tab || favorite_changed || open_search || clear_search;
    finish_tray_input(&mut controls, &mut tap, retire_projection, restored);
    if first_pass && back_chosen {
        bp.drafts.back_from_emoticon_variants(target, bp.page_focus_epoch);
        bp.focus.retire_drawer_pointer_for_repaint();
        ui.ctx().request_repaint();
    }
    if first_pass && !editing && !open_search && let Some(item) = picked {
        if let Some(base) = item.variant_base().filter(|_| variants.is_none()) {
            // The opening gesture cannot also select the default skin tone.
            bp.drafts.emoticon_variants = Some(super::super::chat_drafts::EmoticonVariants {
                target, visit: bp.page_focus_epoch, scope, composition, frame, base, returning: false,
            });
            let id = cell_id(scope.with(("variants", base)), tab, &picker_emoji(base));
            let _ = bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.focus.redirect_direction(id);
            bp.preferred = Some(id);
            ui.ctx().request_repaint();
        } else if edit.apply(bp, &f.app.state, frame, f.app.demo, &item.token()) {
            history.remember(item);
            ui.ctx().request_repaint();
        }
    }
    if first_pass {
        selection.browsing_filtered = filtered;
        let draft = if tab != initial_tab || favorite_changed {
            tray_projection_stamp(draft_base, &project(&history, tab))
        } else { draft };
        #[cfg(test)]
        let receipt = TrayRegistrationReceipt { frame, scope, controls: registrations.into_inner() };
        ui.ctx().data_mut(|d| {
            #[cfg(test)]
            d.insert_temp(cache_key.with("test-registration-receipt"), receipt);
            d.insert_temp(history_key, history);
            if active && bp.chat_emoticon_picker {
                d.insert_temp(cache_key, TrayCursor { scope, frame, layout: (layout, s), tab, item: selected,
                    selection, focus: current_focus, painted: controls, draft, inventory_requested_at: requested_at, tap });
            } else {
                d.remove::<TrayCursor>(cache_key);
            }
        });
    }
    if first_pass && clear_search {
        bp.drafts.emoticon_search.query.clear();
        bp.focus.redirect_direction(search_id);
        ui.ctx().request_repaint();
    }
    if first_pass && open_search {
        bp.drafts.emoticon_search.begin_edit();
        ui.ctx().request_repaint();
    }
    if first_pass && (editing || open_search) {
        edit_tray_query(bp, ui, f, search_id, open_search, reader_current);
    }
    outer_bottom - tray.top() + 10.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn group_emoji_variants_back_keeps_long_draft_and_original_entry() {
        use super::super::super::Page;
        use super::super::super::chat_drafts::{ChatOverlay, EmoticonVariants};
        for target in [ChatTarget::Friend(2), ChatTarget::Group(3, 4)] {
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.drafts.bind(1);
            bp.open(Page::Chat(target), 1.0);
            bp.drafts.select(Some(target));
            bp.drafts.system_preedit(true);
            assert!(!bp.drafts.can_open_emoticons());
            bp.drafts.system_preedit(false);
            assert!(bp.drafts.can_open_emoticons());
            let draft = "第一行e\u{301}👨‍👩‍👧\n第二行🇧🇷🙏🏽\n".repeat(100);
            bp.drafts.text = draft.clone();
            bp.osk.caret = 7;
            bp.osk.selected_all = true;
            let opener = Id::unique(("test-group-emoji-opener", target));
            let visit = bp.page_focus_epoch;
            bp.drafts.remember_overlay_opener(target, visit, ChatOverlay::Emoticons, Some(opener));
            bp.chat_emoticon_picker = true;
            let scope = Id::unique((target, visit));
            let composition = PickerEdit::new(&bp, &client::State::default(), target, 5, 1).composition;
            let layer = EmoticonVariants { target, visit, scope, composition, frame: 5,
                base: "🙏", returning: false };
            bp.drafts.emoticon_variants = Some(layer);
            assert!(layer.is_current(scope, composition, 6));
            assert!(!layer.is_current(scope, composition, 7));
            assert!(!layer.is_current(scope.with("other"), composition, 6));
            assert!(!layer.is_current(scope, composition.with("different-selection"), 6));
            bp.back(2.0);
            assert!(bp.chat_emoticon_picker);
            assert!(bp.drafts.emoticon_variants.is_some_and(|v| v.returning));
            assert_eq!(bp.page(), Page::Chat(target));
            bp.back(3.0);
            assert!(!bp.chat_emoticon_picker);
            assert!(bp.drafts.emoticon_variants.is_none());
            assert_eq!(bp.focus.current, Some(opener));
            assert_eq!(bp.page(), Page::Chat(target));
            assert_eq!(bp.drafts.text, draft);
            assert_eq!(bp.osk.caret, 7);
            assert!(bp.osk.selected_all);
            assert!(bp.drafts.take_send(1, target, true, false).is_none());
            bp.drafts.emoticon_variants = Some(layer);
            let other = ChatTarget::Group(3, 9);
            bp.drafts.select(Some(other));
            assert!(bp.drafts.emoticon_variants.is_none());
            assert!(!bp.drafts.back_from_emoticon_variants(other, visit));
            assert!(!bp.drafts.has(other));
            assert!(bp.drafts.has(target));
        }
    }

    #[test]
    fn group_emoji_variants_recent_projects_exact_successful_family_and_owner() {
        let bases = collect_items_from_inventory(None);
        let mut history = TrayHistory::default();
        history.bind(Some(Id::new(1)));
        for base in ["👍", "👎", "🙏"] {
            let family = emoji_family(base);
            assert_eq!(family.len(), 6);
            assert!(family.iter().all(|&glyph| matches!(picker_emoji(glyph), PickerItem::Emoji { file: Some(_), .. })));
            assert!(family[1..].iter().all(|glyph| emoji_family(glyph).is_empty()));
        }
        assert!(emoji_family("👨‍👩‍👧").is_empty());
        let tone = picker_emoji("🙏🏽");
        let all = history.items(TrayTab::All, &bases);
        assert!(!all.contains(&tone));
        assert!(history.variant_extras(&bases).is_empty());
        history.remember(&tone);
        assert_eq!(history.variant_extras(&bases), vec![tone.clone()]);
        assert_eq!(history.items(TrayTab::Recent, &history.variant_extras(&bases)), vec![tone.clone()]);
        assert!(history.variant_extras(&[picker_emoji("👍")]).is_empty());
        history.bind(Some(Id::new(2)));
        assert!(history.variant_extras(&bases).is_empty());
    }

    #[test]
    fn w52_picker_commit_consumes_exact_visit_once_without_submitting() {
        use super::super::super::Page;
        let a = ChatTarget::Friend(2);
        let b = ChatTarget::Group(3, 4);
        let mut state = client::State::default();
        state.steam_id = 1;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_epoch = 17;
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
            ..Default::default()
        });
        for (target, other) in [(a, b), (b, a)] {
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.drafts.bind(1);
            bp.drafts.select(Some(target));
            bp.stack.push(Page::Chat(target));
            bp.chat_for = Some(target);
            bp.chat_emoticon_picker = true;
            bp.drafts.text = "你\nni\u{30c}好".into();
            bp.osk.caret = 4; // between i and its combining caron
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, true);
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, true);
                let pick = PickerEdit::new(&bp, &state, target, frame, 1);
                bp.drafts.select(Some(other));
                bp.stack.push(Page::Chat(other));
                bp.chat_for = Some(other);
                bp.drafts.text = "另一个草稿".into();
                assert!(!pick.apply(&mut bp, &state, frame, false, "😀"));
                assert_eq!(bp.drafts.text, "另一个草稿");
                bp.stack.pop();
                bp.drafts.select(Some(target));
                bp.chat_for = Some(target);
                bp.page_focus_epoch += 1;
                bp.osk.caret = 4;
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, true);
                assert!(!pick.apply(&mut bp, &state, frame, false, "😀"));
                assert_eq!(bp.drafts.text, "你\nni\u{30c}好");
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, true);
                let stale_login = PickerEdit::new(&bp, &state, target, frame, 7);
                assert!(!stale_login.apply(&mut bp, &state, frame, false, "😀"));
                bp.drafts.render_connected(target, true);
                let fresh = PickerEdit::new(&bp, &state, target, frame, 1);
                assert!(!fresh.apply(&mut bp, &state, frame + 1, false, "😀"));
                state.launch_epoch += 1;
                assert!(!fresh.apply(&mut bp, &state, frame, false, "😀"));
                state.launch_epoch -= 1;
                bp.osk.caret = 3;
                assert!(!fresh.apply(&mut bp, &state, frame, false, "😀"));
                bp.osk.caret = 4;
                assert_eq!(bp.drafts.text, "你\nni\u{30c}好");
                // Stable synthetic reader; a new click commits at the cluster end.
                assert!(fresh.apply(&mut bp, &state, frame, false, "😀"));
                assert!(!fresh.apply(&mut bp, &state, frame, false, "😀"));
                assert_eq!(bp.drafts.text, "你\nni\u{30c}😀好");
                assert_eq!((bp.osk.caret, bp.drafts.composer_caret(target)), (6, 6));
                assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
                assert!(bp.drafts.reader_edge_retired());
                bp.drafts.request(target);
                assert!(bp.drafts.take_send(1, target, true, false).is_none());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m28e_emoticon_insert_return_keeps_reading_position_and_settles_composer() {
        use super::super::super::Page;
        let friend = ChatTarget::Friend(2);
        let group = ChatTarget::Group(3, 4);
        let mut state = client::State::default();
        state.steam_id = 1;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_epoch = 17;
        state.friends.insert(2, model::Relationship::Friend);
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
            ..Default::default()
        });
        for target in [friend, group] {
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.drafts.bind(1);
            bp.drafts.select(Some(target));
            bp.stack.push(Page::Chat(target));
            bp.chat_for = Some(target);
            bp.chat_follow = false; // scrolled up reading history
            bp.chat_emoticon_picker = true;
            bp.drafts.text = "合成回复".into();
            bp.osk.sync_target(Id::unique(("bp-osk-chat", target)), &bp.drafts.text);
            bp.osk.caret = 4;
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, true);
            });
            textures.finish(&mut out);
            // Pick an emoticon while scrolled up reading history.
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, true);
                bp.drafts.render_connected(target, true);
                bp.drafts.observe_emoticon_input(ui.ctx());
                let pick = PickerEdit::new(&bp, &state, target, frame, 1);
                assert!(pick.apply(&mut bp, &state, frame, false, "😀"));
                assert_eq!(bp.drafts.text, "合成回复😀");
                assert!(!bp.chat_follow, "inserting an emoticon must not steal reading position");
                assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
            });
            textures.finish(&mut out);
            // Neutral release frame must request repaint to settle editor/Pinyin admission.
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, true);
                bp.drafts.render_connected(target, true);
                assert!(!bp.drafts.accepts_editor_input_for(&state, target));
            });
            textures.finish(&mut out);
            assert!(out.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.repaint_delay.is_zero()));
            // Next settled frame: composer and Pinyin candidate bar are reachable again.
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, true);
                bp.drafts.render_connected(target, true);
                assert!(bp.drafts.accepts_editor_input_for(&state, target));
                assert!(!bp.chat_follow);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_picker_replaces_physical_selection_at_limit_in_either_direction() {
        use egui::{Event, Key, Modifiers};
        for (target, key) in [(ChatTarget::Friend(2), Key::ArrowRight),
            (ChatTarget::Group(3, 4), Key::ArrowLeft)]
        {
            let ctx = egui::Context::default();
            let mut osk = OskState::default();
            let prefix = format!("{}\n", "界".repeat(MAX_DRAFT_CHARS - 6));
            let mut text = format!("{prefix}Ae\u{301}漢Z");
            let start = prefix.chars().count();
            assert_eq!(text.chars().count(), MAX_DRAFT_CHARS);
            osk.sync_target(Id::unique(("bp-osk-chat", target)), &text);
            osk.observe_chat_selection_surface(&ctx, target);
            osk.caret = if key == Key::ArrowRight { start } else { start + 4 };
            let shift = Event::Key { key, physical_key: None, pressed: true, repeat: false,
                modifiers: Modifiers::SHIFT };
            ctx.input_mut(|i| i.events = vec![shift.clone(), shift.clone(), shift]);
            osk::edit_chat_physical(&mut osk, &mut text, &ctx, false, target);
            assert_eq!(osk.chat_selection_range(&text), Some(start..start + 4));
            assert!(!insert_token(&mut osk, &mut text, ":long:"));
            assert_eq!(osk.chat_selection_range(&text), Some(start..start + 4));
            assert!(insert_token(&mut osk, &mut text, ":xx:"));
            assert_eq!(text, format!("{prefix}:xx:Z"));
            assert_eq!(osk.caret, start + 4);
            assert_eq!(osk.chat_selection_range(&text), None);
        }
    }

    #[test]
    fn w43_candidate_enter_does_not_close_the_private_query() {
        let mut search = super::super::super::chat_drafts::EmoticonSearch::default();
        search.query = "合成前缀 ".into();
        search.begin_edit();
        let enter = egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let preedit = egui::Event::Ime(egui::ImeEvent::Preedit {
            text: "nihao".into(), active_range_chars: None,
        });
        let commit = egui::Event::Ime(egui::ImeEvent::Commit("你好".into()));
        assert!(query_ime_owns_enter(&mut search, &[preedit, enter.clone()]));
        assert!(query_ime_owns_enter(&mut search, std::slice::from_ref(&enter)));
        assert!(query_ime_owns_enter(&mut search, &[enter.clone(), commit.clone()]));
        assert!(!search.native_preedit_active());
        assert!(query_ime_owns_enter(&mut search, &[commit, enter.clone()]));
        assert!(!query_ime_owns_enter(&mut search, &[enter]));
    }

    #[test]
    fn m46l_query_back_keeps_native_commit_before_same_frame_preedit() {
        use super::super::super::{ChatTarget, chat_drafts::EmoticonSearch};
        use egui::{Event, ImeEvent, Key, Modifiers, RawInput};
        use egui::text::{CCursor, CCursorRange};

        let cap_before = "界".repeat(MAX_QUERY_CHARS - 2);
        let cap_visible = format!("{cap_before}你h");
        let cap_kept = format!("{cap_before}你");
        let full_before = "界".repeat(MAX_QUERY_CHARS - 1);
        let full_kept = format!("{full_before}你");
        for (initial, caret, before, commit, after, visible, kept, active) in [
            ("", 0, "ni", "你", "hao", "你hao", "你", None),
            ("甲尾", 1, "ni", "你", "👋n", "甲你👋n尾", "甲你尾", Some(1..2)),
            ("甲不改", 1, "ni", "你", "不改", "甲你不改不改", "甲你不改", None),
            (cap_before.as_str(), MAX_QUERY_CHARS - 2, "n", "你", "hao",
                cap_visible.as_str(), cap_kept.as_str(), None),
            (full_before.as_str(), MAX_QUERY_CHARS - 1, "n", "你", "hao",
                full_kept.as_str(), full_kept.as_str(), None),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let scope = EmoticonSearch::scope(1, 2, 3, ChatTarget::Group(4, 5), 6, true);
            let id = scope.with("emoticon-search").with("query");
            let mut search = EmoticonSearch::default();
            search.observe(scope, ctx.cumulative_frame_nr(), false);
            search.query = initial.into();
            search.begin_edit();
            let preedit = |text: &str, range| Event::Ime(ImeEvent::Preedit {
                text: text.into(), active_range_chars: range,
            });
            let enter = Event::Key { key: Key::Enter, physical_key: None, pressed: true,
                repeat: false, modifiers: Modifiers::NONE };
            for (step, events) in [
                vec![],
                vec![preedit(before, None)],
                vec![enter, Event::Ime(ImeEvent::Commit(commit.into())), preedit(after, active)],
            ].into_iter().enumerate() {
                let mut out = ctx.run_ui(RawInput { events, focused: true, ..Default::default() }, |ui| {
                    search.observe(scope, ui.ctx().cumulative_frame_nr(), false);
                    if step == 0 {
                        ui.memory_mut(|m| m.request_focus(id));
                        let mut edit = egui::text_edit::TextEditState::default();
                        edit.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(caret))));
                        edit.store(ui.ctx(), id);
                    }
                    let tail = ui.ctx().input_mut(|i| {
                        let tail = query_ime_rebase_event(&i.events).cloned();
                        if query_ime_owns_enter(&mut search, &i.events) {
                            i.events.retain(|event| !matches!(event, Event::Key { key: Key::Enter, .. }));
                        }
                        tail
                    });
                    let edit = ui.put(Rect::from_min_size(pos2(16.0, 16.0), vec2(250.0, 30.0)),
                        egui::TextEdit::singleline(&mut search.query).id(id).char_limit(MAX_QUERY_CHARS));
                    if edit.has_focus() && let Some(tail) = tail.as_ref()
                        && let Some(cursor) = egui::TextEdit::load_state(ui.ctx(), id)
                            .and_then(|state| state.cursor.char_range())
                    {
                        rebase_query_ime_cancel(&mut search, tail, cursor);
                    }
                });
                textures.finish(&mut out);
            }
            assert!(search.editing && search.native_preedit_active());
            assert_eq!(search.query, visible);
            // Back uses cancel_native_preedit before it may close the editor.
            assert!(search.cancel_native_preedit());
            assert_eq!(search.query, kept);
            assert!(!search.cancel_native_preedit(), "one composition consumes one Back");
        }

        // No ordinary selection, bare preedit, or mid-batch editing edge
        // may be treated as a newly committed cancellation baseline.
        let commit = Event::Ime(ImeEvent::Commit("你".into()));
        let preedit = Event::Ime(ImeEvent::Preedit { text: "hao".into(), active_range_chars: None });
        assert!(query_ime_rebase_event(std::slice::from_ref(&preedit)).is_none());
        assert!(query_ime_rebase_event(&[commit, Event::Text("x".into()), preedit]).is_none());
    }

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
            total: 3, // a partial read can use the scoped CM fallback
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
            let empty_tray = tray_fixed_height(s, true) + 52.0 * s;
            assert!(layout.bounds.height() - empty_tray >= 40.0 * s);
        }
    }

    #[test]
    fn w53_picker_search_retires_on_composer_toggle_and_unfit_tray() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.5] {
                    let ctx = egui::Context::default();
                    ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let target = ChatTarget::Friend(2);
                    let opener = Id::new("synthetic-picker-opener");
                    let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
                    for (button, y, resized, restore_opener) in [
                        (false, true, false, true),
                        (true, false, false, false),
                        (false, false, true, true),
                    ] {
                        let mut bp = BigPicture::default();
                        bp.drafts.bind(1);
                        bp.drafts.select(Some(target));
                        bp.chat_emoticon_picker = true;
                        bp.drafts.text = "synthetic composer".into();
                        let parent = if restore_opener { Some(opener) } else { None };
                        bp.drafts.remember_overlay_opener(
                            target, bp.page_focus_epoch,
                            super::super::super::chat_drafts::ChatOverlay::Emoticons, parent,
                        );
                        let scope = super::super::super::chat_drafts::EmoticonSearch::scope(
                            1, 3, 5, target, bp.page_focus_epoch, true,
                        ).with((bp.in_game(), ctx.viewport_id()));
                        let search = scope.with("emoticon-search");
                        let query = search.with("query");
                        bp.focus.current = Some(search);
                        let mut warmed = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                            bp.drafts.emoticon_search.observe(scope, ctx.cumulative_frame_nr(), false);
                            bp.drafts.emoticon_search.editing = true;
                            bp.drafts.emoticon_search.query = "synthetic query".into();
                            ctx.memory_mut(|memory| memory.request_focus(query));
                            ui.add(egui::TextEdit::singleline(&mut bp.drafts.emoticon_search.query).id(query));
                        });
                        textures.finish(&mut warmed);
                        assert!(ctx.memory(|memory| memory.has_focus(query)));

                        let mut retired = false;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                            if resized {
                                let clipped = Rect::from_min_size(pos2(0.0, 0.0), vec2(105.0, 74.0));
                                retired = tray_layout_or_retire(
                                    &mut bp, ui.ctx(), target, clipped, scale, scope,
                                    Id::new("synthetic-tray-cache"), None, true,
                                ).is_none();
                            } else {
                                retired = toggle_from_composer(&mut bp, ui.ctx(), target, false, button, y);
                            }
                        });
                        textures.finish(&mut out);
                        assert!(retired && !bp.chat_emoticon_picker);
                        assert!(!ctx.memory(|memory| memory.has_focus(query)));
                        assert!(!bp.drafts.emoticon_search.editing);
                        assert!(bp.drafts.emoticon_search.query.is_empty());
                        let expected = parent.unwrap_or_else(super::super::chat_input_id);
                        assert_eq!(bp.focus.current, Some(expected));
                        assert_eq!(bp.preferred, Some(expected));
                        assert_eq!(bp.drafts.text, "synthetic composer");
                        assert!(bp.drafts.take_send(1, target, true, false).is_none());
                        assert!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero());
                    }
                }
            });
        }
    }

    #[test]
    fn w52_picker_returns_focus_to_composer_without_resetting_edit_state() {
        let mut bp = BigPicture::default();
        bp.drafts.text = "synthetic draft".into();
        bp.osk.caret = 4;
        bp.osk.selected_all = true;
        bp.focus.current = Some(first_item_id());
        bp.focus.by_pointer = true;

        return_to_composer(&mut bp);

        assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
        assert_eq!(bp.preferred, bp.focus.current);
        assert!(!bp.focus.by_pointer);
        assert!(bp.focus.moved);
        assert_eq!(bp.drafts.text, "synthetic draft");
        assert_eq!(bp.osk.caret, 4);
        assert!(bp.osk.selected_all);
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
    fn w47_combining_caret_uses_post_cluster_space_and_capacity() {
        let mut osk = OskState::default();
        osk.caret = 1; // Between e and the combining accent.
        let token = ":it:";
        let mut text = format!("e\u{301}{}", "Z".repeat(MAX_DRAFT_CHARS - 2 - token.len()));
        assert!(token_fits(&osk, &text, token));
        assert!(insert_token(&mut osk, &mut text, token));
        assert!(text.starts_with("e\u{301}:it:Z"));
        assert_eq!(text.chars().count(), MAX_DRAFT_CHARS);
        assert_eq!(osk.caret, 6);
        let unchanged = text.clone();
        assert!(!insert_token(&mut osk, &mut text, "⭐"));
        assert_eq!((text, osk.caret), (unchanged, 6));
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
    fn w51_many_emoji_reserve_every_fixed_media_row_at_all_scales() {
        let pieces = steam_text::parse("🎮😊🎮😊🎮😊", Mode::Chat);
        assert_eq!(pieces.iter().filter(|p| matches!(p, Piece::Emoji(..))).count(), 6);
        for s in [1.0_f32, 1.25, 1.5] {
            let font = 22.0 * s;
            let side = (font * 1.2).round();
            let min = media_bubble_min_size(&pieces, font, s, 2.5 * side);
            assert_eq!(min.x, side * 2.0 + 36.0 * s);
            assert_eq!(min.y, side * 3.0 + 4.0 + 24.0 * s);
        }
    }

    #[test]
    fn w51_mixed_media_explicit_rows_and_multiple_stickers_do_not_overlap() {
        let pieces = [
            Piece::Text("合成 message".into(), Default::default()),
            Piece::Emoji("fixture".into(), "🎮".into(), Default::default()),
            Piece::Break,
            Piece::Emoticon("fixture".into(), Default::default()),
            Piece::Sticker("synthetic-one".into()),
            Piece::Sticker("synthetic-two".into()),
        ];
        let min = media_bubble_min_size(&pieces, 22.0, 1.0, 240.0);
        assert_eq!(min.x, 128.0 + 36.0);
        assert_eq!(min.y, 26.0 + 30.0 + 256.0 + 6.0 + 24.0);
        let text_only = [Piece::Text("合成".into(), Default::default())];
        assert_eq!(media_bubble_min_size(&text_only, 22.0, 1.0, 240.0), egui::Vec2::ZERO);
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
    fn w51_popup_native_touch_identity_beats_projection_and_rejects_contact_switch() {
        use egui::{Event, TouchPhase::{Start, Move, End, Cancel}};
        let id = Id::unique("synthetic-cell");
        let r = Rect::from_min_size(pos2(10.0, 10.0), vec2(90.0, 60.0));
        let p = r.center();
        let target = [(id, r)];
        let touch = |device, finger, phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(device), id: egui::TouchId(finger), phase, pos, force: None,
        };
        let mouse = |pressed| Event::PointerButton { pos: p, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE };
        let mut tap = VisibleTap::default();
        for end in [touch(1, 2, End, p), touch(2, 1, End, p), touch(1, 1, Cancel, p),
            touch(1, 1, Move, p + vec2(100.0, 0.0))] {
            assert_eq!(tap.events(&target, &[touch(1, 1, Start, p), mouse(true)], |p| p, true, Some(p)), None);
            assert_eq!(tap.events(&target, &[end, mouse(false)], |p| p, false, Some(p)), None);
            assert_eq!(tap.events(&target, &[touch(1, 1, End, p)], |p| p, false, Some(p)), None);
        }
        assert_eq!(tap.events(&target, &[touch(1, 1, Start, p), touch(1, 2, Start, p)], |p| p, true, Some(p)), None);
        assert_eq!(tap.events(&target, &[mouse(false), touch(1, 2, End, p)], |p| p, false, Some(p)), None);
        // Same contact can complete over several passes, despite projected
        // PointerGone or release; only its native End can authorize the click.
        assert_eq!(tap.events(&target, &[mouse(true), touch(7, 3, Start, p)], |p| p, true, Some(p)), None);
        assert_eq!(tap.events(&target, &[mouse(false), Event::PointerGone], |p| p, false, None), None);
        assert_eq!(tap.events(&target, &[touch(7, 3, End, p), mouse(false), Event::PointerGone], |p| p, false, None), Some(id));
        assert_eq!(tap.events(&target, &[touch(7, 3, End, p)], |p| p, false, None), None);
        // A real mouse cannot be completed by a new touch device.
        assert_eq!(tap.events(&target, &[mouse(true)], |p| p, true, Some(p)), None);
        assert_eq!(tap.events(&target, &[touch(1, 4, End, p), mouse(false)], |p| p, false, Some(p)), None);
        assert_eq!(tap.events(&target, &[mouse(true)], |p| p, true, Some(p)), None);
        assert_eq!(tap.events(&target, &[mouse(false), Event::PointerGone], |p| p, false, None), Some(id));
    }

    #[test]
    fn w52_invite_revoke_physical_contact_cannot_cross_frame_gap_or_layer() {
        use egui::{Event, PointerButton, Modifiers};
        let id = Id::new("synthetic-same-number-invite");
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(60.0, 40.0));
        let p = rect.center();
        let target = [(id, rect)];
        let viewport = egui::ViewportId::ROOT;
        let one = egui::LayerId::new(egui::Order::Middle, Id::new("old"));
        let two = egui::LayerId::new(egui::Order::Middle, Id::new("new"));
        let mouse = |pressed| Event::PointerButton {
            pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut tap = VisibleTap::default();
        assert!(tap.admit_frame(viewport, one, 10));
        assert_eq!(tap.events(&target, &[mouse(true)], |p| p, true, Some(p)), None);
        assert!(!tap.admit_frame(viewport, one, 10));
        assert!(!tap.admit_frame(viewport, two, 10));
        assert!(tap.admit_frame(viewport, two, 11));
        assert_eq!(tap.events(&target, &[mouse(false)], |p| p, false, Some(p)), None);
        assert!(tap.admit_frame(viewport, two, 12));
        assert_eq!(tap.events(&target, &[mouse(true)], |p| p, true, Some(p)), None);
        assert!(tap.admit_frame(viewport, two, 14)); // row absent at 13
        assert_eq!(tap.events(&target, &[mouse(false)], |p| p, false, Some(p)), None);
        assert!(tap.admit_frame(viewport, two, 15));
        assert_eq!(tap.events(&target, &[mouse(true)], |p| p, true, Some(p)), None);
        assert!(tap.admit_frame(viewport, two, 16));
        assert_eq!(tap.events(&target, &[mouse(false)], |p| p, false, Some(p)), Some(id));
        assert!(!tap.admit_frame(viewport, two, 16));
    }

    #[test]
    fn w51_adjacent_reopen_discards_old_cell_tap_and_inventory_request() {
        let scope = Id::unique(("synthetic-chat", 7, 3));
        let item = PickerItem::Emoticon { name: "steamheart".into() };
        let id = cell_id(scope, TrayTab::All, &item);
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(60.0, 60.0));
        let draft = Id::unique("same-draft");
        let old = TrayCursor { scope, frame: 10, layout: fixture_tray_layout(), tab: TrayTab::All, item: Some(item),
            selection: TrayAnchors::default(), focus: Some(id), painted: vec![(id, rect)], draft,
            tap: VisibleTap { armed: Some((id, rect, TapSource::Pointer)), ..Default::default() }, inventory_requested_at: Some(1.0) };
        assert!(exact_cell(opened_tray_cursor(Some(old.clone()), scope, 11, true, false).as_ref(),
            11, draft, id, rect));
        let reopened = opened_tray_cursor(Some(old.clone()), scope, 11, true, true);
        assert!(reopened.is_none());
        assert!(!exact_cell(reopened.as_ref(), 11, draft, id, rect));
        assert!(opened_tray_cursor(Some(old.clone()), scope.with("new-conversation"), 11, true, false).is_none());
        assert!(opened_tray_cursor(Some(old), scope, 11, false, false).is_none());
    }

    #[test]
    fn steam_skin_emoticon_cell_suppresses_outer_ring_only_when_steam_and_focused() {
        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = cell_id(Id::unique("ring-test"), TrayTab::All,
                &PickerItem::Emoticon { name: "steamheart".into() });
            let cell = Rect::from_min_size(pos2(16.0, 40.0), vec2(52.0, 52.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, cell, screen, Place::Page);
                apply_cell_focus_ring(&mut bp, cell, 1.0, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 10.0, screen);
            });
            textures.finish(&mut output);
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
    #[test]
    fn w37_picker_tabs_are_real_owner_scoped_sets_and_recent_is_mru() {
        let owner = Id::new((42_u64, 2_u64));
        let mut history = TrayHistory::default();
        history.bind(Some(owner));
        let a = PickerItem::Emoticon { name: "first".into() };
        let b = PickerItem::Emoticon { name: "second".into() };
        let available = vec![a.clone(), b.clone()];
        assert_eq!(history.items(TrayTab::All, &available), available);
        assert!(history.items(TrayTab::Recent, &available).is_empty());
        history.toggle_favorite(&b);
        history.remember(&a);
        history.remember(&b);
        history.remember(&a);
        assert_eq!(history.items(TrayTab::Favorites, &available), vec![b.clone()]);
        assert_eq!(history.items(TrayTab::Recent, &available), vec![a.clone(), b.clone()]);
        assert!(history.items(TrayTab::Favorites, &[a.clone()]).is_empty());
        history.toggle_favorite(&b);
        assert!(history.items(TrayTab::Favorites, &available).is_empty());
        assert_eq!(TrayTab::All.step(false), TrayTab::Favorites);
        assert_eq!(TrayTab::Favorites.step(true), TrayTab::All);
        history.bind(Some(Id::new((42_u64, 3_u64))));
        assert!(history.items(TrayTab::Recent, &available).is_empty());
        history.bind(None);
        history.remember(&a);
        history.toggle_favorite(&a);
        assert!(history.items(TrayTab::Recent, &available).is_empty());
        assert!(history.items(TrayTab::Favorites, &available).is_empty());
    }

    #[test]
    fn w37_picker_activation_requires_exact_prior_item_tab_draft_and_geometry() {
        let scope = Id::new("visit");
        let a = PickerItem::Emoticon { name: "same".into() };
        let b = PickerItem::Emoticon { name: "new-inventory-item".into() };
        let id = cell_id(scope, TrayTab::All, &a);
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(50.0, 52.0));
        let draft = Id::new(("synthetic draft", 2));
        let cursor = TrayCursor {
            scope, frame: 10, layout: fixture_tray_layout(), tab: TrayTab::All, item: Some(a.clone()), selection: TrayAnchors::default(), focus: Some(id),
            painted: vec![(id, rect)], draft, inventory_requested_at: None, tap: VisibleTap::default(),
        };
        assert!(exact_cell(Some(&cursor), 11, draft, id, rect));
        assert!(!exact_cell(Some(&cursor), 10, draft, id, rect));
        assert!(!exact_cell(Some(&cursor), 12, draft, id, rect));
        assert!(!exact_cell(Some(&cursor), 11, draft, cell_id(scope, TrayTab::All, &b), rect));
        assert!(!exact_cell(Some(&cursor), 11, draft, cell_id(scope, TrayTab::Recent, &a), rect));
        assert!(!exact_cell(Some(&cursor), 11, Id::new(("synthetic draft", 3)), id, rect));
        assert!(!exact_cell(Some(&cursor), 11, draft, id, rect.translate(vec2(0.0, 1.0))));
        let available = [a.clone()];
        let before = tray_input_stamp(draft, "a", false, &available, true, 1.0);
        let changed_query = tray_input_stamp(draft, "aa", false, &available, true, 1.0);
        let changed_mode = tray_input_stamp(draft, "a", true, &available, true, 1.0);
        let removed_inventory = tray_input_stamp(draft, "a", false, &[], true, 1.0);
        let search_cursor = TrayCursor { draft: before, ..cursor.clone() };
        assert!(exact_cell(Some(&search_cursor), 11, before, id, rect));
        assert!(!exact_cell(Some(&search_cursor), 11, changed_query, id, rect));
        assert!(!exact_cell(Some(&search_cursor), 11, changed_mode, id, rect));
        assert!(!exact_cell(Some(&search_cursor), 11, removed_inventory, id, rect));
        assert!(!exact_cell(None, 11, draft, id, rect));
        assert!(!exact_cell(Some(&cursor), 11, draft,
            cell_id(Id::new("new visit"), TrayTab::All, &a), rect));
    }

    #[test]
    fn w37_picker_inventory_missing_pending_and_authoritative_empty_are_distinct() {
        assert_eq!(inventory_read(None, true), InventoryRead::Pending);
        assert_eq!(inventory_read(None, false), InventoryRead::Unavailable);
        let empty = model::Inventory { steam_id: 42, app_id: STEAM_COMMUNITY_APP_ID,
            context_id: STEAM_COMMUNITY_CONTEXT_ID, ..Default::default() };
        assert_eq!(inventory_read(Some(&empty), false), InventoryRead::Ready);
        let mut state = client::State::default();
        state.steam_id = 42;
        let key = (42, STEAM_COMMUNITY_APP_ID, STEAM_COMMUNITY_CONTEXT_ID);
        state.inventories.insert(key, model::Inventory { steam_id: 99, ..empty.clone() });
        assert!(owner_inventory(&state).is_none());
        state.inventories.insert(key, empty);
        assert!(owner_inventory(&state).is_some());
    }

    #[test]
    fn m54j_variant_back_has_an_accessible_native_hit_without_stealing_the_result_row() {
        use egui::{Event, RawInput, TouchPhase};
        let scope = Id::unique("m54j-variant-back");
        let back = scope.with("variant-back");
        let current = scope.with("same-geometry-other-variant");
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let bounds = Rect::from_min_size(pos2(10.0, 10.0), vec2(400.0, 240.0));
            let pad_y = 8.0 * scale;
            let padding = 2.0 * pad_y + 6.0 * scale;
            let row = tray_cell_height(scale);
            let height = tray_variant_header_height(scale, bounds.height() - padding - row);
            let tray = Rect::from_min_max(pos2(bounds.left(), bounds.bottom() - padding - height - row), bounds.max);
            let rect = tray_header_action(tray, 14.0 * scale, pad_y, height);
            assert!(popup_fully_visible(rect, bounds));
            // Both layouts anchor the result row and the header bottom.
            // Tap the same physical point within the newly exposed top edge.
            let edge = pos2(rect.center().x, rect.bottom() - (28.0 * scale + paint::MIN_HIT_TARGET_PX) / 2.0);
            let outside = pos2(rect.center().x, rect.bottom() + 0.25);
            let touch = |phase, pos| Event::Touch {
                device_id: egui::TouchDeviceId(8), id: egui::TouchId(3), phase, pos, force: None,
            };
            let mut tap = VisibleTap::default();
            let mut frame = |id, phase, pos| {
                let events = vec![touch(phase, pos)];
                let mut release = None;
                let mut output = ctx.run_ui(RawInput {
                    screen_rect: Some(bounds), events, ..Default::default()
                }, |ui| {
                    // Register exactly the full painted rectangle. No
                    // projected pointer event can rescue a missed native hit.
                    let hit = ui.interact(rect, id, egui::Sense::click());
                    assert_eq!(hit.interact_rect, rect);
                    let raw = tap.cell_gesture(ui, &[(id, rect)]).0;
                    release = ui.input(|input| native_popup_release(raw, &input.raw.events));
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                release
            };
            assert_eq!(frame(back, TouchPhase::Start, edge), None);
            assert_eq!(frame(current, TouchPhase::End, edge), None);
            assert_eq!(frame(back, TouchPhase::Start, outside), None);
            assert_eq!(frame(back, TouchPhase::End, outside), None);
            assert_eq!(frame(back, TouchPhase::Start, edge), None);
            assert_eq!(frame(back, TouchPhase::End, edge), Some(back), "scale={scale}");
            assert_eq!(frame(back, TouchPhase::End, edge), None);
            assert!(height >= paint::MIN_HIT_TARGET_PX);
            // A compact variant tray gives priority to the existing visible
            // result row; it cannot reserve touch padding it doesn't have.
            let tight = 28.0 * scale + 0.5;
            let compact_height = tray_variant_header_height(scale, tight);
            assert_eq!(compact_height, tight);
            let compact = Rect::from_min_max(pos2(bounds.left(), bounds.bottom() - padding - tight - row), bounds.max);
            let back_rect = tray_header_action(compact, 14.0 * scale, pad_y, compact_height);
            let results = Rect::from_min_max(pos2(compact.left(), compact.bottom() - pad_y - row),
                pos2(compact.right(), compact.bottom() - pad_y));
            assert!(back_rect.bottom() < results.top() && popup_fully_visible(results, compact));
        }
    }

    #[test]
    fn w37_picker_scaled_geometry_keeps_a_real_row_and_three_tabs_inside_safe_area() {
        for base in [1.0, 1.42, 1.5, 1.8] {
            for (width, height) in [(320.0, 170.0), (600.0, 500.0), (160.0, 100.0)] {
                let s = picker_scale(base, width, height).unwrap();
                assert!(s <= base);
                assert!((16.0 + 28.0 + 34.0 + 12.0 + 52.0) * s <= height);
                assert!(168.0 * s <= width + 0.001);
            }
        }
        assert_eq!(picker_scale(1.5, 100.0, 100.0), None);
        assert_eq!(picker_scale(1.5, 300.0, 70.0), None);
    }

    #[test]
    fn w44_preview_columns_keep_long_label_and_three_whole_pictures_at_100_150() {
        let pictures = crate::builtin::chat_render::chat_pieces("😀😂😊");
        assert_eq!(picture_only_count(&pictures), Some(3));
        let multiline = crate::builtin::chat_render::chat_pieces("第一行 😀\n另一个很长的草稿行");
        assert_eq!(picture_only_count(&multiline), None);
        for scale in [1.0, 1.5] {
            let strip = Rect::from_min_size(pos2(30.0, 100.0), vec2(175.0, 52.0 * scale));
            let (label, content) = draft_preview_columns(strip, scale, 480.0).unwrap();
            assert!(popup_fully_visible(label, strip));
            assert!(popup_fully_visible(content, strip));
            assert!(label.right() < content.left() && content.width() > label.width());
            let compact = draft_preview_piece_size(&pictures, content, 20.0 * scale);
            let image = (compact * 2.6).round();
            assert!(image > 0.0 && image <= content.height() && 3.0 * image <= content.width());
            assert!((20.0_f32 * scale * 2.6).round() > content.height());
            assert_eq!(draft_preview_piece_size(&multiline, content, 20.0 * scale), 20.0 * scale);
        }
    }

    fn fixture_tray_layout() -> (TrayLayout, f32) {
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 340.0));
        (tray_layout(bounds, 1.0).unwrap(), 1.0)
    }


    #[test]
    fn m48h_tray_restoration_preserves_fresh_contact_without_rearming_old_one() {
        use egui::{Event, RawInput, TouchPhase::*};

        for (scale, tab, replaced) in [
            (1.0, TrayTab::All, false),
            (1.5, TrayTab::Recent, false),
            (1.5, TrayTab::Favorites, true),
        ] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 340.0));
            let layout = (tray_layout(screen, scale).unwrap(), scale);
            let scope = Id::new("m48h-restore-tray");
            let item = PickerItem::Emoticon { name: "fixture-restored".into() };
            let id = cell_id(scope, tab, &item);
            let rect = Rect::from_min_size(pos2(22.0, 163.0), vec2(56.0, 48.0) * scale);
            let controls = vec![(id, rect)];
            let draft = tray_projection_stamp(Id::new("full-filter-result"), std::slice::from_ref(&item));
            let at = rect.center();
            let contact = |serial, phase| Event::Touch {
                device_id: egui::TouchDeviceId(41), id: egui::TouchId(serial), phase, pos: at, force: None,
            };
            let mut prior: Option<TrayCursor> = None;
            let mut accepted = Vec::new();

            // This replay starts at the real draw_tray receipt boundary,
            // with an old captured contact retired by the restoration paint.
            // The first new contact starts on the immediately following pass.
            for (step, events) in [
                (0, vec![]),
                (1, vec![contact(18, Start)]),
                (2, vec![contact(18, End)]),
                (3, vec![contact(17, End)]),
            ] {
                let mut output = ctx.run_ui(RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let frame = ui.ctx().cumulative_frame_nr();
                    assert!(popup_fully_visible(rect, ui.clip_rect()));
                    let response = ui.interact(rect, id, egui::Sense::click());
                    assert!(response.enabled());
                    let mut painted = controls.clone();
                    let stable = prior.as_ref().filter(|p| p.matches_paint(frame, draft, layout, tab, &controls));
                    let mut tap = prior.as_ref().map_or_else(VisibleTap::default, |p| p.tap);
                    let restored = step == 0;
                    if restored {
                        tap.armed = Some((id, rect, TapSource::Touch(egui::TouchDeviceId(41), egui::TouchId(17))));
                    }
                    let released = if !restored && stable.is_some() {
                        tap.tray_gesture(ui, &controls, PopupTouch::Tap, |_, _| false).released
                    } else { None };
                    let native = ui.input(|input| native_popup_release(released, &input.raw.events));
                    if let Some(target) = native {
                        assert!(exact_cell(prior.as_ref(), frame, draft, target, rect));
                        assert_eq!(chosen_cell(Some(target), id, true, true), (true, true));
                        accepted.push(target);
                    }
                    finish_tray_input(&mut painted, &mut tap, (restored && replaced) || native.is_some(), restored);
                    if restored {
                        assert_eq!(tap, VisibleTap::default(), "restore must retire the older contact");
                    }
                    prior = Some(TrayCursor { scope, frame, layout, tab, item: Some(item.clone()),
                        selection: TrayAnchors::default(), focus: Some(id), painted, draft, tap,
                        inventory_requested_at: None });
                });
                textures.finish(&mut output);
            }
            let expected = if replaced { vec![] } else { vec![id] };
            assert_eq!(accepted, expected, "{scale} {tab:?}: restored tray must admit the first fresh tap once");
        }
    }

    #[test]
    fn w52_emoji_empty_tab_and_reflow_never_use_the_parent_geometry_candidate() {
        let scope = Id::new("synthetic-grid");
        let (layout, scale) = fixture_tray_layout();
        let empty = tab_id(scope, TrayTab::Favorites);
        let next = tab_id(scope, TrayTab::Recent);
        let old = TrayCursor { scope, frame: 10, layout: (layout, scale),
            tab: TrayTab::Favorites, item: None, selection: TrayAnchors::default(), focus: Some(empty), painted: vec![],
            draft: Id::new("synthetic-empty"), tap: VisibleTap::default(), inventory_requested_at: None };
        let unrelated = Id::new("outside-tray");
        assert_eq!(tray_direction_origin(Some(&old), 11, Some((empty, Place::Page))), Some(empty));
        assert_eq!(tray_direction_origin(Some(&old), 11, Some((unrelated, Place::Page))), None);
        assert_eq!(tray_direction_origin(Some(&old), 11, Some((empty, Place::Bar))), None);
        assert_eq!(tray_direction_origin(Some(&old), 12, Some((empty, Place::Page))), None);
        let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(80.0, 48.0));
        let next_rect = rect.translate(vec2(100.0, 0.0));
        let tabs = [(empty, rect), (next, next_rect)];
        // Empty Up/Down stay on a real tab; an explicit tab hop remains live.
        assert_eq!(tray_direction_target(&tabs, scope, empty, empty, None, old.tab), Some(empty));
        assert_eq!(tray_direction_target(&tabs, scope, empty, next, None, TrayTab::Recent), Some(next));
        let item = PickerItem::Emoticon { name: "fixture".into() };
        let cell = cell_id(scope, old.tab, &item);
        let moved_cell = rect.translate(vec2(0.0, 60.0));
        let clear = scope.with("emoticon-clear");
        let search = scope.with("emoticon-search");
        let search_rect = rect.translate(vec2(0.0, 120.0));
        // A disappearing Clear recovers to the real Search; without a search
        // row, only the already painted selected cell may regain the focus.
        assert_eq!(tray_direction_target(&[(empty, rect), (cell, moved_cell), (search, search_rect)],
            scope, clear, clear, Some(cell), old.tab), Some(search));
        assert_eq!(tray_direction_target(&[(empty, rect), (cell, moved_cell)],
            scope, clear, clear, Some(cell), old.tab), Some(cell));
        assert_eq!(tray_direction_target(&tabs, scope, clear, clear, Some(cell), old.tab), Some(empty));
        assert!(!exact_cell(Some(&old), 11, old.draft, cell, moved_cell));
    }

    #[test]
    fn m42m_emoji_tab_memory_survives_empty_projection_without_inheriting_a_slot() {
        let all = PickerItem::Emoticon { name: "fixture-all".into() };
        let base = "👍";
        let tone = emoji_family(base)[3];
        let recent = PickerItem::Emoji { glyph: tone, file: Some("fixture-toned.png".into()) };
        let favorite = PickerItem::Emoticon { name: "fixture-favorite".into() };
        let projection = [favorite.clone(), all.clone(), recent.clone()];
        let mut memory = TraySelection::default();
        memory.remember(TrayTab::All, &projection, &all, true);
        memory.remember(TrayTab::Recent, &projection, &recent, true);
        memory.remember(TrayTab::Favorites, &projection, &favorite, true);

        assert_eq!(memory.choose(TrayTab::Recent, &[], Some(&all)), None);
        let replacement = [favorite.clone()];
        let automatic = memory.choose(TrayTab::Recent, &replacement, None).unwrap();
        memory.remember(TrayTab::Recent, &replacement, &automatic, false);
        assert_eq!(memory.choose(TrayTab::Recent, &projection, Some(&automatic)), Some(recent.clone()));
        assert_eq!(memory.choose(TrayTab::Recent, &projection, None).unwrap().token(), "👍🏽");
        assert_eq!(memory.choose(TrayTab::All, &projection, Some(&recent)), Some(all));
        assert_eq!(memory.choose(TrayTab::Favorites, &projection, None), Some(favorite.clone()));

        // An explicit choice in the new projection may replace a missing one;
        // this changes position only, not the stamp needed to confirm a cell.
        memory.remember(TrayTab::Recent, &replacement, &favorite, true);
        assert_eq!(memory.choose(TrayTab::Recent, &projection, None), Some(favorite));
        assert_eq!(TrayTab::All.step(false), TrayTab::Favorites);
        assert_eq!(TrayTab::Favorites.step(true), TrayTab::All);
    }

    #[test]
    fn m43b_emote_scopes_search_anchor() {
        let a = picker_emoji("😀");
        let b = picker_emoji("😄");
        let c = picker_emoji("😁");
        let stable = [a.clone(), b.clone(), c.clone()];
        let mut selection = TrayAnchors::default();
        selection.remember(false, TrayTab::Recent, &stable, &c, true);
        selection.remember(true, TrayTab::Recent, &stable, &b, true);
        let reordered = [c.clone(), b.clone(), a.clone()];
        assert_eq!(selection.current(true).choose(TrayTab::Recent, &reordered, None), Some(b.clone()));
        assert_eq!(selection.unfiltered_anchor(TrayTab::Recent, &reordered), Some(&c));
        assert_eq!(selection.current(false).choose(TrayTab::Recent, &reordered, None), Some(c.clone()));
        assert_eq!(selection.current(false).choose(TrayTab::Recent, &[], None), None);
        selection.remember(false, TrayTab::Recent, std::slice::from_ref(&a), &a, false);
        assert_eq!(selection.unfiltered_anchor(TrayTab::Recent, &reordered), Some(&c));
        assert!(selection.unfiltered_anchor(TrayTab::All, &reordered).is_none());
    }

    #[test]
    fn m43b_emote_retires_mru_projection() {
        let a = picker_emoji("😀");
        let b = picker_emoji("😄");
        let c = picker_emoji("😁");
        let stable = [a.clone(), b.clone(), c.clone()];
        let reordered = [c, b.clone(), a];
        // B's logical ID and geometry did not change but its surrounding
        // Recent projection did. No old contact may become a new action.
        let scope = Id::unique("m43b-recent");
        let id = cell_id(scope, TrayTab::Recent, &b);
        let rect = Rect::from_min_size(pos2(80.0, 60.0), vec2(38.0, 52.0));
        let base = Id::unique("same-catalog-and-composition");
        let before = tray_projection_stamp(base, &stable);
        let after = tray_projection_stamp(base, &reordered);
        let prior = TrayCursor { scope, frame: 4, layout: fixture_tray_layout(), tab: TrayTab::Recent,
            item: Some(b), selection: TrayAnchors::default(), focus: Some(id), painted: vec![(id, rect)],
            draft: before, tap: VisibleTap::default(), inventory_requested_at: None };
        assert!(exact_cell(Some(&prior), 5, before, id, rect));
        assert!(!exact_cell(Some(&prior), 5, after, id, rect));
    }

    #[test]
    fn w52_emoji_replacement_at_the_same_slot_never_inherits_the_touch() {
        let scope = Id::new("synthetic-touch-grid");
        let old_item = PickerItem::Emoticon { name: "fixture-old".into() };
        let new_item = PickerItem::Emoticon { name: "fixture-new".into() };
        let tab = TrayTab::All;
        let (old, new) = (cell_id(scope, tab, &old_item), cell_id(scope, tab, &new_item));
        assert_ne!(old, new);
        let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(80.0, 48.0));
        let at = rect.center();
        let contact = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(3),
            id: egui::TouchId(4), phase, pos: at, force: None };
        let mut tap = VisibleTap::default();
        assert_eq!(tap.events(&[(old, rect)], &[contact(egui::TouchPhase::Start)],
            |p| p, true, Some(at)), None);
        let draft = Id::new("synthetic-draft");
        let old_draft = tray_input_stamp(draft, "", false, std::slice::from_ref(&old_item), true, 1.0);
        let new_draft = tray_input_stamp(draft, "", false, std::slice::from_ref(&new_item), true, 1.0);
        let previous = TrayCursor { scope, frame: 10, layout: fixture_tray_layout(), tab,
            item: Some(old_item), selection: TrayAnchors::default(), focus: Some(old), painted: vec![(old, rect)], draft: old_draft,
            tap, inventory_requested_at: None };
        assert!(!exact_cell(Some(&previous), 11, new_draft, new, rect));
        assert_eq!(tap.events(&[(new, rect)], &[contact(egui::TouchPhase::End)],
            |p| p, false, None), None);
        assert_eq!(tap.events(&[(new, rect)], &[contact(egui::TouchPhase::Start)],
            |p| p, true, Some(at)), None);
        assert_eq!(tap.events(&[(new, rect)], &[contact(egui::TouchPhase::End)],
            |p| p, false, None), Some(new));
    }

    #[test]
    fn w44_tray_reflow_restores_only_its_visible_scope_without_retargeting_a_press() {
        use super::super::super::{chat_drafts::EmoticonSearch, ChatTarget};
        let scope = EmoticonSearch::scope(7, 4, 11, ChatTarget::Friend(20), 5, true);
        let other = EmoticonSearch::scope(7, 4, 11, ChatTarget::Group(3, 9), 6, true);
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 300.0));
        assert!(tray_layout(bounds, picker_scale(1.0, 620.0, 300.0).unwrap()).unwrap().search);
        assert!(!tray_layout(bounds, picker_scale(1.5, 620.0, 300.0).unwrap()).unwrap().search);
        let search = scope.with("emoticon-search");
        let clear = scope.with("emoticon-clear");
        let tab = tab_id(scope, TrayTab::All);
        let pick = PickerItem::Emoticon { name: "steamhappy".into() };
        let cell = cell_id(scope, TrayTab::All, &pick);
        let old_rect = Rect::from_min_size(pos2(30.0, 180.0), vec2(80.0, 40.0));
        let new_rect = old_rect.translate(vec2(0.0, 15.0));
        let draft = Id::new("synthetic multiline draft");
        let old = TrayCursor {
            scope, frame: 17, layout: fixture_tray_layout(), tab: TrayTab::All, item: Some(pick),
            selection: TrayAnchors::default(), focus: Some(clear), painted: vec![(search, old_rect), (clear, new_rect)],
            draft, tap: VisibleTap::default(), inventory_requested_at: None,
        };
        let provider = Some(Id::new("composer"));
        // Narrow 150% aperture: fallback stays in the newly visible tray.
        assert_eq!(tray_reflow_focus(&old, provider, &[(tab, old_rect), (cell, new_rect)],
            Some(cell), tab), Some(cell));
        // Clear disappears after filtering while the search field remains.
        assert_eq!(tray_reflow_focus(&old, provider, &[(search, new_rect), (cell, old_rect)],
            Some(cell), tab), Some(search));
        // If the layout moved but the target is already visible, do not steal it.
        assert_eq!(tray_reflow_focus(&old, Some(cell), &[(cell, new_rect)], Some(cell), tab), None);
        assert!(!exact_cell(Some(&old), 18, draft, cell, new_rect));
        assert!(!exact_cell(Some(&old), 18, draft, search, new_rect));
        // No old search, selection or touch ownership survives a switched chat,
        // Back with no active tray, or a backwards/pass-discontinuous clock.
        assert!(current_tray_cursor(Some(old.clone()), other, 18, true).is_none());
        assert!(current_tray_cursor(Some(old.clone()), scope, 18, false).is_none());
        assert!(current_tray_cursor(Some(old.clone()), scope, 16, true).is_none());
        assert!(current_tray_cursor(Some(old.clone()), scope, 19, true).is_none());
        assert!(current_tray_cursor(Some(old), scope, 18, true).is_some());
    }


    #[test]
    fn m49w_long_recent_after_empty_alias_search_inserts_only_current_canonical_token() {
        use egui::{Event, TouchPhase};
        // The two names share 63 ASCII characters; their exact case and
        // suffix distinguish them even if compact fallback labels truncate.
        let prefix = format!("Unknown_{}", "Ab".repeat(27) + "X");
        let old_name = format!("{prefix}A");
        let current_name = format!("{prefix}B");
        assert_eq!(old_name.len(), 64);
        let row = |alias: &str, name: &str| model::InventoryItem {
            name: alias.to_owned(), kind: "Emoticon".into(),
            market_hash_name: format!("{alias} - :{name}:"), ..Default::default()
        };
        let old_row = row("Unfamiliar Aurora Red", &old_name);
        let current_row = row("Unfamiliar Aurora Blue", &current_name);
        let inv = |items: Vec<model::InventoryItem>| model::Inventory {
            total: items.len() as u32, items, ..Default::default()
        };
        let old_inv = inv(vec![old_row, current_row.clone()]);
        let new_inv = inv(vec![current_row]);
        let old = PickerItem::Emoticon { name: old_name.clone() };
        let current = PickerItem::Emoticon { name: current_name.clone() };
        let confirmed = vec![old_name];
        assert_eq!(matching_items(Some(&old_inv), &confirmed, "aurora red"), vec![old.clone()]);
        assert!(matching_items(Some(&new_inv), &confirmed, "aurora red").is_empty());
        assert_eq!(matching_items(Some(&new_inv), &confirmed, "aurora blue"), vec![current.clone()]);

        let scope = Id::unique("m49w-synthetic-held-recent");
        let tab = TrayTab::Recent;
        let mut history = TrayHistory::default();
        history.bind(Some(Id::unique("m49w-synthetic-owner")));
        history.remember(&current);
        history.remember(&old);
        let project = |inv, query: &str| {
            let mut available = matching_items(Some(inv), &confirmed, query);
            if normalize_query(query).is_empty() {
                available.extend(history.inventory_extras(&available, Some(inv), &confirmed));
            }
            history.items(tab, &available)
        };
        let before = project(&old_inv, "");
        let empty = project(&new_inv, "aurora red");
        let after = project(&new_inv, "");
        assert_eq!(before, vec![old.clone(), current.clone()]);
        assert!(empty.is_empty());
        assert_eq!(after, vec![current.clone()]);

        for dpr in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(dpr);
            let mut textures = FrameTextures::default();
            let (layout, scale) = fixture_tray_layout();
            let rect = Rect::from_min_size(pos2(42.0, 80.0), vec2(60.0, 52.0));
            let id = |item| cell_id(scope, tab, item);
            assert_ne!(id(&old), id(&current));
            let touch = |phase| Event::Touch {
                device_id: egui::TouchDeviceId(7), id: egui::TouchId(18),
                phase, pos: rect.center(), force: None,
            };
            let draft_id = Id::unique("m49w-multiline-draft");
            let make_stamp = |query, items: &[PickerItem]|
                tray_projection_stamp(tray_input_stamp(draft_id, query, false, items, true, dpr), items);

            let initial = "前行\nabc\n末行";
            let mut draft = initial.to_owned();
            let mut osk = OskState::default();
            osk.caret = 6; // after the ASCII word, before the newline
            let mut prior: Option<TrayCursor> = None;
            let mut committed = None;
            for (items, query, events, expected) in [
                (&before, "", vec![], None),
                (&before, "", vec![touch(TouchPhase::Start)], None),
                (&empty, "aurora red", vec![], None),
                (&after, "", vec![touch(TouchPhase::End)], None),
                (&after, "", vec![touch(TouchPhase::Start)], None),
                (&after, "", vec![touch(TouchPhase::End)], Some(id(&current))),
                (&after, "", vec![touch(TouchPhase::End)], None),
            ] {
                let stamp = make_stamp(query, items);
                let controls = items.iter().enumerate().map(|(n, item)|
                    (id(item), rect.translate(vec2(n as f32 * 64.0, 0.0))))
                    .collect::<Vec<_>>();
                let mut release = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(layout.bounds), events, ..Default::default()
                }, |ui| {
                    let frame = ui.ctx().cumulative_frame_nr();
                    let stable = prior.as_ref().filter(|p| p.matches_paint(frame, stamp, (layout, scale), tab, &controls));
                    let mut tap = stable.map_or_else(VisibleTap::default, |p| p.tap);
                    let raw = if let Some(p) = stable { tap.cell_gesture(ui, &p.painted).0 } else { None };
                    release = ui.input(|i| native_popup_release(raw, &i.raw.events))
                        .filter(|&key| controls.iter().any(|&(candidate, r)| key == candidate
                            && exact_cell(prior.as_ref(), frame, stamp, key, r)));
                    let mut painted = controls.clone();
                    finish_tray_input(&mut painted, &mut tap, release.is_some(), false);
                    prior = Some(TrayCursor { scope, frame, layout: (layout, scale), tab,
                        item: items.first().cloned(), selection: TrayAnchors::default(),
                        focus: items.first().map(id).or(Some(tab_id(scope, tab))),
                        painted, draft: stamp, tap, inventory_requested_at: None });
                });
                textures.finish(&mut output);
                assert_eq!(release, expected);
                if let Some(key) = release {
                    assert!(committed.is_none());
                    let token = items.iter().find(|item| id(item) == key).unwrap().token();
                    assert!(insert_token(&mut osk, &mut draft, &token));
                    committed = Some(token);
                } else if committed.is_none() {
                    assert_eq!((&*draft, osk.caret), (initial, 6));
                }
            }
            assert_eq!(committed, Some(format!(":{current_name}:")));
            assert_eq!(draft, format!("前行\nabc :{current_name}:\n末行"));
            assert_eq!(osk.caret, 73);
            let names = steam_text::parse(&draft, Mode::Chat).into_iter().filter_map(|piece|
                match piece { Piece::Emoticon(name, _) => Some(name), _ => None })
                .collect::<Vec<_>>();
            assert_eq!(names, vec![current_name.clone()]);
        }
    }

    #[test]
    fn w52_quick_emote_scale_owned_beyond_strip_and_explicit_removal() {
        let rows = (0..=MAX_OWNED_EMOTICONS).map(|i| model::InventoryItem {
            name: format!(":synthetic_inventory_{i}:"),
            kind: "Emoticon".into(),
            ..Default::default()
        }).collect::<Vec<_>>();
        let mut inventory = model::Inventory {
            total: rows.len() as u32, items: rows, ..Default::default()
        };
        let removed_name = format!("synthetic_inventory_{MAX_OWNED_EMOTICONS}");
        let picked = PickerItem::Emoticon { name: removed_name.clone() };
        let confirmed_before_removal = vec![removed_name.clone()];
        let base = collect_items_from_inventory(Some(&inventory));
        assert!(!base.contains(&picked));
        assert_eq!(matching_items(Some(&inventory), &[], &removed_name), vec![picked.clone()]);
        let mut history = TrayHistory::default();
        history.bind(Some(Id::new("synthetic-owner")));
        history.remember(&picked);
        history.toggle_favorite(&picked);
        let extras = history.inventory_extras(&base, Some(&inventory), &[]);
        assert_eq!(extras, vec![picked.clone()]);
        assert_eq!(history.items(TrayTab::Recent, &extras), vec![picked.clone()]);
        assert_eq!(history.items(TrayTab::Favorites, &extras), vec![picked.clone()]);

        let _ = inventory.items.pop();
        inventory.total = inventory.items.len() as u32;
        assert!(matching_items(Some(&inventory), &confirmed_before_removal, &removed_name).is_empty());
        assert!(history.inventory_extras(&base, Some(&inventory), &confirmed_before_removal).is_empty());
        let empty = model::Inventory::default();
        assert!(matching_items(Some(&empty), &confirmed_before_removal, &removed_name).is_empty());
        let failed = model::Inventory { error: Some("fixture".into()), ..Default::default() };
        assert_eq!(matching_items(Some(&failed), &confirmed_before_removal, &removed_name), vec![picked]);
        history.bind(Some(Id::new("other-owner")));
        assert!(history.inventory_extras(&base, None, &confirmed_before_removal).is_empty());
    }

    #[test]
    fn w52_quick_emote_scale_native_touch_selects_one_final_cell() {
        use egui::{Event, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let scope = Id::new("synthetic-friend-visit");
        let other_scope = Id::new("synthetic-other-visit");
        let steam = PickerItem::Emoticon { name: "synthetic_long_steam_name".into() };
        let emoji = PickerItem::Emoji { glyph: "❤️", file: Some("fixture".into()) };
        let a = cell_id(scope, TrayTab::All, &steam);
        let b = cell_id(scope, TrayTab::All, &emoji);
        let other = cell_id(other_scope, TrayTab::All, &emoji);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 300.0));
        let ar = Rect::from_min_size(pos2(20.0, 30.0), vec2(70.0, 52.0));
        let br = ar.translate(vec2(80.0, 0.0));
        let exact = [(a, ar), (b, br)];
        let switched = [(a, ar), (other, br)];
        let removed = [(a, ar)];
        let touch = |phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(7), id: egui::TouchId(13), phase, pos, force: None,
        };
        let projected = Event::PointerButton {
            pos: br.center(), button: egui::PointerButton::Primary,
            pressed: false, modifiers: egui::Modifiers::NONE,
        };
        let mut tap = VisibleTap::default();
        for (events, targets, expected) in [
            (vec![touch(TouchPhase::Start, br.center())], exact.as_slice(), None),
            (vec![touch(TouchPhase::End, ar.center())], exact.as_slice(), None),
            (vec![touch(TouchPhase::Start, br.center())], exact.as_slice(), None),
            (vec![touch(TouchPhase::End, br.center())], switched.as_slice(), None),
            (vec![touch(TouchPhase::Start, br.center())], exact.as_slice(), None),
            (vec![touch(TouchPhase::End, br.center())], removed.as_slice(), None),
            (vec![touch(TouchPhase::Start, br.center())], exact.as_slice(), None),
            (vec![touch(TouchPhase::End, br.center()), projected], exact.as_slice(), None),
            (vec![touch(TouchPhase::Start, br.center())], exact.as_slice(), None),
            (vec![touch(TouchPhase::Move, br.center() - vec2(0.0, 20.0)),
                touch(TouchPhase::End, br.center())], exact.as_slice(), None),
            (vec![touch(TouchPhase::Start, br.center())], exact.as_slice(), None),
            (vec![touch(TouchPhase::End, br.center())], exact.as_slice(), Some(b)),
        ] {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                let release = tap.cell_gesture(ui, targets).0;
                let native = ui.input(|input| native_popup_release(release, &input.raw.events));
                assert_eq!(native, expected);
                if let Some(id) = native {
                    assert!(chosen_cell(Some(id), b, true, true).1);
                    assert!(!chosen_cell(Some(id), a, true, true).1);
                    assert!(!chosen_cell(Some(id), b, true, false).1);
                }
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w52_quick_emote_scale_grid_keeps_usable_hits_and_partial_tail() {
        for base in [1.0, 1.42, 1.5] {
            for (w, h) in [(620.0, 340.0), (430.0, 225.0), (190.0, 120.0)] {
                let bounds = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
                let s = picker_scale(base, w, h).unwrap();
                let layout = tray_layout(bounds, s).unwrap();
                let gap = 6.0 * s;
                let grid_w = w - 2.0 * (14.0 * s).min(w * 0.1);
                let width = (grid_w - gap * (layout.cols - 1) as f32) / layout.cols as f32;
                assert!(width + 0.001 >= paint::MIN_HIT_TARGET_PX);
                assert!(tray_cell_height(s) >= paint::MIN_HIT_TARGET_PX);
                if w == 620.0 { assert_eq!(layout.cols, TRAY_COLS); }
                let end = layout.cols * 2;
                let count = end + 1;
                assert_eq!(tray_next(end, count, layout.cols, Dir::Down), Some(0));
                assert_eq!(tray_next(0, count, layout.cols, Dir::Up), Some(end));
                assert_eq!(tray_next(end, count, layout.cols, Dir::Right), Some(0));
            }
        }
    }

    #[test]
    fn w53_native_emote_drag_pages_the_live_tray_without_inserting() {
        use egui::{Event, Modifiers, PointerButton, RawInput, TouchPhase::*};

        // Use the real painter and draft route in an isolated offline-preview
        // process. Its image loader and demo client cannot use real services.
        const CHILD: &str = "AURORA_W53_EMOTE_TOUCH_FRAMES_CHILD";
        const DONE: &str = "W53_EMOTE_TOUCH_FRAMES_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_native_emote_drag_pages_the_live_tray_without_inserting");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"]
            {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        // Pack the future before polling: its heap-owned app outlives every
        // draw, but no SteamApp-sized construction slot lives on the draw stack.
        let mut frame = w53_emote_drag_fixture_frame(|| {
            let ctx = egui::Context::default();
            crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx), None)
        }, |app| {
            assert!(app.demo);
            app.state = client::State::default();
            app.state.steam_id = 41;
            app.state.launch_epoch = 17;
            let collection = collect_items(&app.state);
            let (capture, mut commands) = tokio::sync::mpsc::unbounded_channel();
            let demo_client = std::mem::replace(&mut app.client, client::Client::from_sender(capture));
            for (lang, scale, target) in [
                (i18n::Lang::English, 1.0, ChatTarget::Friend(42)),
                (i18n::Lang::SimplifiedChinese, 1.42, ChatTarget::Group(43, 44)),
                (i18n::Lang::SimplifiedChinese, 1.5, ChatTarget::Friend(42)),
            ] {
                tray_case(app, &collection, &mut commands, lang, scale, target);
            }
            app.client = demo_client;
            w53_emote_drag_quick_chat_case(app);
        });
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(std::future::Future::poll(frame.as_mut(), &mut cx).is_ready());
        drop(frame);
        println!("{DONE}");

        // Keep the tray-frame locals separate from app creation and the sibling
        // Quick Chat scenario, without changing the runner's default stack.
        #[inline(never)]
        fn tray_case(
            app: &mut crate::app::SteamApp, collection: &[PickerItem],
            commands: &mut tokio::sync::mpsc::UnboundedReceiver<client::Command>,
            lang: i18n::Lang, scale: f32, target: ChatTarget,
        ) {
            i18n::set_language(lang);
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            // These text-only fixture Contexts do not install a network image loader.
            ui::install_fonts_with(&ctx, false);
            let mut textures = FrameTextures::default();
            let mut bp = w53_emote_drag_panel(target, "fixture ");
            bp.chat_emoticon_picker = true;
            bp.focus.current = Some(first_item_id());
            let original = bp.drafts.text.clone();
            let view = Rect::from_min_size(pos2(20.0, 12.0), vec2(510.0, 325.0));
            let screen = Rect::from_min_max(Pos2::ZERO, pos2(560.0, 360.0));
            let cache = Id::unique(("bp-chat-picker-cursor", bp.in_game(), egui::ViewportId::ROOT));
            let history = Id::unique(("bp-chat-picker-history", egui::ViewportId::ROOT));
            let shoulders = std::cell::Cell::new((false, false));
            let density = std::cell::Cell::new(1.0);
            let confirm = std::cell::Cell::new(false);
            let stock = std::cell::RefCell::new(None::<model::Inventory>);
            let mut paint = |bp: &mut BigPicture, events: Vec<Event>| {
                let (lb, rb) = shoulders.replace((false, false));
                let inventory_key = (41, STEAM_COMMUNITY_APP_ID, STEAM_COMMUNITY_CONTEXT_ID);
                if let Some(inventory) = stock.borrow_mut().take() {
                    app.state.inventories.insert(inventory_key, inventory);
                }
                let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                let mut actions = Vec::new();
                let mut raw = RawInput { screen_rect: Some(screen), time: Some(now),
                    events, focused: true, ..Default::default() };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(density.get());
                let mut out = ctx.run_ui(raw, |ui| {
                    bp.focus.begin(ui, None, confirm.replace(false));
                    let f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                        s: scale, view, pad: 0.0, now, x: false, y: false,
                        lt: false, rt: false, lb, rb, start: false, stick_scroll: 0.0 };
                    draw_tray(bp, ui, &f, view.left(), view.right(), view.bottom(), view.top(), true);
                });
                textures.finish(&mut out);
                assert!(actions.is_empty());
                let (cursor, recent) = ctx.data(|d| (d.get_temp::<TrayCursor>(cache),
                    d.get_temp::<TrayHistory>(history).unwrap_or_default().recent));
                (cursor, recent)
            };
            let touch = |phase, pos| Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None,
            };
            let project = |pressed, pos| Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let first = paint(&mut bp, vec![]).0.unwrap();
            let capacity = first.layout.0.cols * first.layout.0.max_rows;
            let key = |i: usize| cell_id(first.scope, TrayTab::All, &collection[i]);
            let rect = first.painted.iter().find(|(id, _)| *id == key(0)).unwrap().1;
            let start = pos2(rect.center().x, rect.bottom() - 4.0);
            let up = start - vec2(0.0, 24.0);
            assert!(rect.contains(up));
            let unchanged = |bp: &BigPicture, cursor: &TrayCursor, recent: &[PickerItem], idx| {
                assert_eq!(bp.drafts.text, original);
                assert!(bp.chat_emoticon_picker && recent.is_empty());
                assert_eq!(cursor.item.as_ref(), Some(&collection[idx]));
                assert_eq!(cursor.focus, Some(key(idx)));
            };
            // Same-cell movement including End without intervening Move.
            paint(&mut bp, vec![touch(Start, start)]);
            let (page, recent) = paint(&mut bp, vec![touch(End, up)]);
            unchanged(&bp, &page.unwrap(), &recent, capacity);
            // A cross-cell foldback cancels, even with the projected click.
            let second = paint(&mut bp, vec![]).0.unwrap();
            let next_rect = second.painted.iter().find(|(id, _)| *id == key(capacity)).unwrap().1;
            let low = pos2(next_rect.center().x, next_rect.bottom() - 4.0);
            paint(&mut bp, vec![touch(Start, low), project(true, low)]);
            let (page, recent) = paint(&mut bp, vec![touch(Move, low + vec2(next_rect.width() + 10.0, 0.0)),
                touch(Move, low), touch(End, low), project(false, low)]);
            unchanged(&bp, &page.unwrap(), &recent, capacity);
            // A vertical crossing turns exactly one page, and a projected release
            // at the top edge cannot activate the newly painted layout.
            let high = pos2(next_rect.center().x, next_rect.top() + 4.0);
            let end = high + vec2(0.0, next_rect.height() + 12.0);
            paint(&mut bp, vec![touch(Start, high), project(true, high)]);
            let (page, recent) = paint(&mut bp, vec![touch(Move, end), touch(End, end), project(false, end)]);
            unchanged(&bp, &page.unwrap(), &recent, 0);
            // New light taps may select once, and never produce a Send.
            paint(&mut bp, vec![]);
            let tap = rect.center();
            paint(&mut bp, vec![touch(Start, tap)]);
            let (_, recent) = paint(&mut bp, vec![touch(End, tap + vec2(0.0, 2.0))]);
            assert_eq!(bp.drafts.text, format!("{original}{}", collection[0].token()));
            assert_eq!(recent, vec![collection[0].clone()]);
            assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
            assert!(!bp.chat_emoticon_picker);
            assert!(bp.drafts.take_send(41, target, true, false).is_none());

            disabled_steam_grid_contact_cases(&mut bp, &ctx, 41, target, collection,
                |bp, events| paint(bp, events).0);
            assert!(commands.try_recv().is_err(), "paging must not dispatch a client command");

            drop(bp);

            // A fresh visit can remember a non-first token in All while visiting
            // empty Favorites, then survive an empty query and a live inventory
            // replacement during physical contact. No fixture edits the draft.
            let inventory = |second: &str| model::Inventory {
                steam_id: 41, app_id: STEAM_COMMUNITY_APP_ID, context_id: STEAM_COMMUNITY_CONTEXT_ID,
                items: ["fixture_first", second].into_iter().map(|name| model::InventoryItem {
                    name: format!(":{name}:"), kind: "Emoticon".into(), ..Default::default()
                }).collect(),
                total: 2, error: None,
            };
            density.set(1.42);
            stock.replace(Some(inventory("fixture_second")));
            let mut bp = w53_emote_drag_panel(target, &original);
            bp.chat_emoticon_picker = true;
            bp.focus.current = Some(first_item_id());
            let first = paint(&mut bp, vec![]).0.unwrap();
            let second = PickerItem::Emoticon { name: "fixture_second".into() };
            let second_id = cell_id(first.scope, TrayTab::All, &second);
            bp.focus.current = Some(second_id);
            let current = paint(&mut bp, vec![]).0.unwrap();
            assert_eq!(current.item.as_ref(), Some(&second));
            // A density change must preserve the card that actually owned focus.
            // Run this probe before tab/search inputs can legitimately move it.
            assert_eq!(current.focus, Some(second_id));
            // Focus changes during the cell paint; its Favorite action was
            // built for the prior item. Paint the new action before pressing,
            // so the density probe starts with matching consecutive controls.
            let settled = paint(&mut bp, vec![]).0.unwrap();
            assert_eq!(settled.item.as_ref(), Some(&second));
            assert_eq!(settled.focus, Some(second_id));
            assert!(settled.painted.iter().any(|(id, _)| *id == favorite_id(settled.scope, &second)));
            assert_eq!(ctx.pixels_per_point(), 1.42);
            let cell = settled.painted.iter().find(|(id, _)| *id == second_id).unwrap().1;
            let at = cell.center();

            // Density can change while logical bounds, selected item and
            // cell rectangle all stay fixed. Old physical contact must retire.
            let (pressed, recent_before) = paint(&mut bp, vec![touch(Start, at)]);
            assert!(pressed.unwrap().tap.armed.is_some());
            density.set(1.5);
            let (after, recent_after) = paint(&mut bp, vec![touch(End, at)]);
            let after = after.expect("stale touch must keep the picker open");
            assert_eq!(ctx.pixels_per_point(), 1.5);
            assert_eq!(after.item.as_ref(), Some(&second));
            assert_eq!(after.focus, Some(second_id));
            assert_eq!(after.painted.iter().find(|(id, _)| *id == second_id).unwrap().1, cell);
            assert!(after.tap.armed.is_none());
            assert_eq!(bp.drafts.text, original);
            assert_eq!(recent_before, recent_after);

            // A confirm based on the last painted density is equally stale.
            density.set(1.42);
            confirm.set(true);
            let (after, recent_after) = paint(&mut bp, vec![]);
            let after = after.expect("stale confirm must keep the picker open");
            assert_eq!(ctx.pixels_per_point(), 1.42);
            assert_eq!(after.item.as_ref(), Some(&second));
            assert_eq!(after.focus, Some(second_id));
            assert_eq!(bp.drafts.text, original);
            assert_eq!(recent_before, recent_after);

            shoulders.set((false, true));
            let empty = paint(&mut bp, vec![]).0.unwrap();
            assert_eq!(empty.tab, TrayTab::Favorites);
            assert!(empty.item.is_none());
            shoulders.set((true, false));
            let current = paint(&mut bp, vec![]).0.unwrap();
            assert_eq!(current.tab, TrayTab::All);
            assert_eq!(current.item.as_ref(), Some(&second));
            if current.layout.0.search {
                bp.drafts.emoticon_search.query = "fixture_first".into();
                let filtered = paint(&mut bp, vec![]).0.unwrap();
                let filtered_id = cell_id(first.scope, TrayTab::All,
                    &PickerItem::Emoticon { name: "fixture_first".into() });
                assert_eq!(filtered.item.as_ref().unwrap().token(), ":fixture_first:");
                bp.drafts.emoticon_search.remember_token(filtered_id);
                bp.drafts.emoticon_search.begin_edit();
                paint(&mut bp, vec![]);
                bp.drafts.emoticon_search.query.clear();
                bp.drafts.emoticon_search.finish_edit();
                let cleared = paint(&mut bp, vec![]).0.unwrap();
                assert_eq!(cleared.item.as_ref(), Some(&second));
                assert_eq!(cleared.focus, Some(second_id));

                bp.drafts.emoticon_search.query = "fixture_no_match".into();
                let empty = paint(&mut bp, vec![]).0.unwrap();
                assert!(empty.item.is_none());
                assert_eq!(empty.focus, Some(first.scope.with("emoticon-search")));
                assert!(empty.painted.iter().all(|(id, _)| *id != second_id));
                bp.drafts.emoticon_search.query.clear();
            }
            let current = paint(&mut bp, vec![]).0.unwrap();
            assert_eq!(current.item.as_ref(), Some(&second));
            if current.layout.0.search {
                assert_eq!(current.focus, Some(first.scope.with("emoticon-search")));
            }
            let at = current.painted.iter().find(|(id, _)| *id == second_id).unwrap().1.center();
            let (pressed, recent_before) = paint(&mut bp, vec![touch(Start, at)]);
            assert!(pressed.unwrap().tap.armed.is_some());
            stock.replace(Some(inventory("fixture_replacement")));
            let (after, recent_after) = paint(&mut bp, vec![touch(End, at)]);
            let after = after.unwrap();
            let replacement = PickerItem::Emoticon { name: "fixture_replacement".into() };
            let replacement_id = cell_id(first.scope, TrayTab::All, &replacement);
            assert_eq!(after.painted.iter().find(|(id, _)| *id == replacement_id).unwrap().1.center(), at);
            assert!(after.tap.armed.is_none());
            assert_eq!(bp.drafts.text, original);
            assert_eq!(recent_before, recent_after);
            let _ = paint(&mut bp, vec![]);
            paint(&mut bp, vec![touch(Start, at)]);
            let (after, recent) = paint(&mut bp, vec![touch(End, at)]);
            assert!(after.is_none() && !bp.chat_emoticon_picker);
            assert_eq!(bp.drafts.text, format!("{original}{}", replacement.token()));
            assert_eq!(recent.first(), Some(&replacement));
            assert_eq!(recent.iter().filter(|item| *item == &replacement).count(), 1);
            assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
            assert!(bp.drafts.take_send(41, target, true, false).is_none());
            assert!(commands.try_recv().is_err(), "refreshed tray must not dispatch a client command");

            // Host B after reopening must restore the existing composer
            // anchor, not a filtered editor or an ordinal on the old page.
            bp.drafts.text = "合成前缀 fixture".into();
            bp.osk.caret = 3;
            let chat_input = super::super::chat_input_id();
            bp.focus.current = Some(chat_input);
            assert!(!toggle_from_composer(&mut bp, &ctx, target, true, true, false));
            paint(&mut bp, vec![]);
            bp.back(2.0);
            assert_eq!(bp.focus.current, Some(chat_input));
            assert_eq!(bp.drafts.text, "合成前缀 fixture");
            assert_eq!(bp.osk.caret, 3);
            assert!(!bp.chat_emoticon_picker);
            assert!(commands.try_recv().is_err(), "Back must stay local");

            // Leave the synthetic stock local to this case/language.
            drop(paint);
            app.state.inventories.remove(&(41, STEAM_COMMUNITY_APP_ID, STEAM_COMMUNITY_CONTEXT_ID));
        }
    }

    // Construct and visit on this same thread. The one immediately ready await
    // makes the real app a field of the pinned frame, not a by-value caller
    // slot under SteamApp::new. The separate packer returns before polling.
    #[inline(never)]
    fn w53_emote_drag_fixture_frame<T>(
        make: impl FnOnce() -> T, visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value);
        })
    }

    // Only the handle stays in a tray/Quick Chat frame while painting or
    // backing out. Even an unoptimized default constructor has returned.
    #[inline(never)]
    fn w53_emote_drag_panel(target: ChatTarget, text: &str) -> Box<BigPicture> {
        let mut bp = Box::<BigPicture>::default();
        bp.active = true;
        bp.open(super::super::super::Page::Chat(target), 1.0);
        bp.chat_for = Some(target);
        bp.drafts.bind(41);
        bp.drafts.select(Some(target));
        bp.drafts.text = text.into();
        bp.osk.caret = text.chars().count();
        bp
    }

    #[inline(never)]
    fn w53_emote_drag_quick_chat_case(app: &mut crate::app::SteamApp) {
        use egui::{Event, RawInput, TouchPhase::*};

        // Switch only the UI fixture flag, not the offline demo client. Drive
        // the sibling's real Quick Chat painter with the synthetic reader.
        app.demo = false;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.link = client::Link::Online;
        app.state.friends.insert(42, model::Relationship::Friend);
        let target = ChatTarget::Friend(42);
        let set = crate::bigpicture::osk_prefs::quick_chat::synthetic_snapshot(41, 1, "fixture phrase");
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 300.0));
        let view = Rect::from_min_max(pos2(20.0, 15.0), pos2(520.0, 280.0));
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts_with(&ctx, false);
        let mut textures = FrameTextures::default();
        let mut bp = w53_emote_drag_panel(target, "fixture ");
        let base = bp.drafts.text.clone();
        let slot = super::super::quick_chat::slot_id(target, 0);
        let mut quick_frame = |bp: &mut BigPicture, events: Vec<Event>, open: bool| {
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
            let mut actions = Vec::new();
            let mut opened = false;
            let mut drawn = false;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(now),
                events, focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                bp.drafts.observe_reader(ui.ctx(), &app.state, 1, bp.page_focus_epoch, target, true);
                if open {
                    let cursor = osk::ActivityCursor::capture(&bp.drafts.text, bp.osk.caret, None, false);
                    opened = bp.drafts.begin_quick_chat(ui.ctx(), &app.state, target, set.clone(), cursor, false);
                    bp.chat_emoticon_picker = opened;
                    bp.focus.redirect_direction(slot);
                }
                if bp.drafts.quick_chat_open() {
                    let f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                        s: 1.5, view, pad: 0.0, now, x: false, y: false,
                        lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                    drawn = super::super::quick_chat::draw(bp, ui, &f, target, &set,
                        view.left(), view.right(), view.bottom(), view.top()).is_some();
                }
            });
            textures.finish(&mut out);
            assert!(actions.is_empty());
            assert!(!open || opened);
            (drawn, bp.focus.focused().map(|(rect, _)| rect))
        };
        quick_frame(&mut bp, vec![], false);
        quick_frame(&mut bp, vec![], true);
        let second_slot = super::super::quick_chat::slot_id(target, 1);
        bp.focus.redirect_direction(second_slot);
        let (drawn, rect) = quick_frame(&mut bp, vec![], false);
        assert!(drawn);
        let rect = rect.unwrap();
        bp.focus.redirect_direction(slot);
        quick_frame(&mut bp, vec![], false);
        let touch = |phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None,
        };
        let start = rect.center();
        let drag = start + vec2(24.0, 0.0);
        assert!(rect.contains(drag));
        quick_frame(&mut bp, vec![touch(Start, start)], false);
        quick_frame(&mut bp, vec![touch(Move, drag), touch(End, start)], false);
        assert!(bp.drafts.quick_chat_open());
        assert_eq!(bp.drafts.text, base);
        assert_eq!(bp.focus.current, Some(slot));
        quick_frame(&mut bp, vec![touch(Start, start)], false);
        quick_frame(&mut bp, vec![touch(End, start)], false);
        // The real chooser focuses the exact second cell only for the
        // fresh tap. The test profile deliberately has no writable QuickSet
        // snapshot; the existing isolated draft test covers insertion/undo.
        assert_eq!(bp.focus.current, Some(second_slot));
        assert_eq!(bp.drafts.text, base);
        assert!(bp.drafts.quick_chat_open());
        assert!(bp.drafts.take_send(41, target, true, false).is_none());
    }

    #[test]
    fn w52_picker_wheel_visits_long_collection_by_finite_pages() {
        use egui::{Event, Modifiers, MouseWheelSource as Source, MouseWheelUnit, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let wheel = |y, x, source, phase, modifiers| Event::MouseWheel {
            unit: MouseWheelUnit::Line, delta: vec2(x, y), source, phase, modifiers,
        };
        let plain = |y| wheel(y, 0.0, Source::Wheel, TouchPhase::Move, Modifiers::NONE);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 360.0));
        let grid = Rect::from_min_size(pos2(20.0, 180.0), vec2(500.0, 160.0));
        // egui itself does not accept NaN input; exercise our parser directly.
        assert_eq!(tray_wheel_direction(&[plain(f32::NAN)]), None);
        let count = 55;
        let capacity = 6;
        let mut index = 4;
        let mut steps = vec![
            (vec![wheel(-4.0, 0.0, Source::Momentum, TouchPhase::Move, Modifiers::NONE)], 4),
            (vec![wheel(-4.0, 0.0, Source::Wheel, TouchPhase::Move, Modifiers::CTRL)], 4),
            (vec![wheel(-4.0, 0.0, Source::Wheel, TouchPhase::End, Modifiers::NONE)], 4),
            (vec![wheel(-1.0, 3.0, Source::Wheel, TouchPhase::Move, Modifiers::NONE)], 4),
            (vec![Event::PointerMoved(pos2(20.0, 20.0)), plain(-1.0)], 4),
            (vec![plain(-1.0), plain(1.0)], 4),
            (vec![plain(-1.0), plain(-1.0)], 10),
        ];
        for next in [16, 22, 28, 34, 40, 46, 52, 54, 54] {
            steps.push((vec![plain(-1.0)], next));
        }
        steps.push((vec![plain(1.0)], 48));
        let contact = |phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(2), phase, pos, force: None,
        };
        let at = grid.center();
        steps.push((vec![contact(TouchPhase::Start, at)], 48));
        steps.push((vec![contact(TouchPhase::Move, at + vec2(0.0, 35.0)),
            contact(TouchPhase::End, at + vec2(0.0, 35.0))], 42));
        let mut tap = VisibleTap::default();
        let target = [(Id::new("paging-aperture-cell"), grid.shrink(15.0))];
        for (mut events, expected) in steps {
            if !matches!(events.first(), Some(Event::PointerMoved(_))) {
                events.insert(0, Event::PointerMoved(grid.center()));
            }
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                let gesture = tap.gesture(ui, &target, PopupTouch::Page(grid));
                if let Some(next) = gesture.next_page.or_else(|| tray_wheel_on_grid(ui, grid))
                    && let Some(dest) = tray_wheel_index(index, count, capacity, next)
                { index = dest; }
                assert_eq!(index, expected);
            });
            textures.finish(&mut output);
        }
        assert_eq!(tray_wheel_index(0, 0, 6, true), None);
        assert_eq!(tray_wheel_index(0, 2, 0, true), None);
        for s in [1.0, 1.42, 1.5] {
            let (h, gap) = (52.0 * s, 6.0 * s);
            assert_eq!(tray_grid_height(19, 18, 6, h, gap), 3.0 * h + 2.0 * gap);
            assert_eq!(tray_grid_height(1, 18, 6, h, gap), h);
        }
    }

    // Runs inside the isolated real draw_tray drag fixture. Every call to
    // paint is a distinct frame, including the native Move and the late End.
    fn disabled_steam_grid_contact_cases(
        bp: &mut BigPicture, ctx: &egui::Context, owner: u64, target: ChatTarget,
        collection: &[PickerItem], mut paint: impl FnMut(&mut BigPicture, Vec<egui::Event>) -> Option<TrayCursor>,
    ) {
        use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, TouchPhase::*};
        let steam = PickerItem::Emoticon { name: "steamhappy".into() };
        assert_eq!(collection.first(), Some(&steam));
        let full = "a".repeat(MAX_DRAFT_CHARS);
        let recent = || ctx.data(|d| d.get_temp::<TrayHistory>(
            Id::unique(("bp-chat-picker-history", egui::ViewportId::ROOT)))).unwrap().recent;
        let contact = |id, phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(7), id: egui::TouchId(id), phase, pos, force: None,
        };
        let projected = |pressed, pos| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        for case in ["swipe", "stationary", "draft", "selection", "back", "reopen", "wheel", "second-contact"] {
            bp.chat_emoticon_picker = true;
            bp.focus.current = Some(first_item_id());
            bp.drafts.text.clone_from(&full);
            bp.osk.caret = 50;
            bp.osk.selected_all = false;
            paint(bp, vec![]);
            let c = paint(bp, vec![]).unwrap();
            let capacity = c.layout.0.cols * c.layout.0.max_rows;
            assert!(collection.len() > capacity);
            assert_eq!(c.item.as_ref(), Some(&steam));
            let sid = cell_id(c.scope, c.tab, &steam);
            let rect = c.painted.iter().find(|(id, _)| *id == sid).unwrap().1;
            let at = pos2(rect.center().x, rect.bottom() - 4.0);
            let up = at - vec2(0.0, 24.0);
            assert!(popup_fully_visible(rect, c.layout.0.bounds));
            let key = Id::unique(("bp-chat-picker-cursor", bp.in_game(), egui::ViewportId::ROOT))
                .with("test-registration-receipt");
            let receipt = ctx.data(|d| d.get_temp::<TrayRegistrationReceipt>(key)).unwrap();
            assert_eq!((receipt.scope, receipt.frame), (c.scope, c.frame));
            assert!(receipt.controls.iter().any(|(id, r, branch, response)|
                *id == sid && *r == rect && !branch && *response != Some(true)));
            assert!(insertion_plan(&bp.osk, &bp.drafts.text, &steam.token()).is_none());
            let before = recent();
            let start = paint(bp, vec![contact(13, Start, at), projected(true, at)]).unwrap();
            assert!(start.tap.armed.is_none(), "disabled Steam cell armed for insertion: {case}");
            assert_eq!(start.item.as_ref(), Some(&steam));
            if case != "stationary" {
                let moved = paint(bp, vec![contact(13, Move, up)]).unwrap();
                assert_eq!(moved.item.as_ref(), Some(&steam), "a Move cannot turn the page");
                assert!(moved.tap.armed.is_none());
            }
            match case {
                "draft" => bp.drafts.text.truncate(MAX_DRAFT_CHARS - steam.token().len() - 1),
                "selection" => bp.osk.selected_all = true,
                "back" => {
                    // The host publishes this exact frame fence before drawing the tray.
                    let frame = ctx.cumulative_frame_nr();
                    ctx.data_mut(|d| d.insert_temp(Id::unique("bp-chat-back-frame"), frame));
                }
                "reopen" => {
                    close_picker(bp, ctx, target, true);
                    assert!(!bp.chat_emoticon_picker);
                    bp.chat_emoticon_picker = true;
                    bp.focus.current = Some(first_item_id());
                }
                "wheel" => {
                    let c = paint(bp, vec![Event::PointerMoved(at), Event::MouseWheel {
                        unit: MouseWheelUnit::Line, delta: vec2(0.0, -1.0), source: MouseWheelSource::Wheel,
                        phase: Move, modifiers: Modifiers::NONE,
                    }]).unwrap();
                    assert_eq!(c.item.as_ref(), collection.get(capacity));
                }
                "second-contact" => {
                    paint(bp, vec![contact(19, Start, at)]);
                    paint(bp, vec![contact(19, End, at)]);
                }
                _ => {}
            }
            let expected = bp.drafts.text.clone();
            let end_at = if case == "stationary" { at } else { up };
            let c = paint(bp, vec![contact(13, End, end_at), projected(false, end_at)]).unwrap();
            let destination = if matches!(case, "swipe" | "wheel") { capacity } else { 0 };
            assert_eq!(c.item.as_ref(), collection.get(destination), "{case}");
            assert!(c.tap.armed.is_none() && c.tap.page_only.is_none());
            assert_eq!(bp.drafts.text, expected, "{case}");
            assert!(bp.chat_emoticon_picker && bp.drafts.take_send(owner, target, true, false).is_none());
            assert_eq!(recent(), before, "{case}");
            if case == "swipe" {
                let settled = paint(bp, vec![contact(13, End, end_at)]).unwrap();
                assert_eq!(settled.item.as_ref(), collection.get(capacity));
                assert_eq!(bp.drafts.text, full);
                assert!(bp.chat_emoticon_picker && recent() == before);
            }
            if case == "draft" {
                // The stale End was a no-op although the replacement now fits.
                // One fresh native tap inserts one whole token and its separator.
                paint(bp, vec![contact(14, Start, at)]);
                paint(bp, vec![contact(14, End, at)]);
                assert_eq!(bp.drafts.text, format!("{} {}{}", &expected[..50], steam.token(), &expected[50..]));
                assert_eq!(bp.drafts.text.chars().count(), MAX_DRAFT_CHARS);
                assert!(!bp.chat_emoticon_picker);
                assert_eq!(recent().first(), Some(&steam));
                assert!(bp.drafts.take_send(owner, target, true, false).is_none());
            }
        }
    }

    #[test]
    fn w53_friend_emoticon_full_draft_reports_capacity_without_arm() {
        use super::super::super::Page;
        use egui::{Event, Key, Modifiers, TouchPhase};

        // Real app/frame fixture in an isolated profile. The only command
        // receiver is a local channel; no account, inventory request or send.
        const CHILD: &str = "AURORA_W53_M33C_EMOJI_ROOM_CHILD";
        const DONE: &str = "W53_M33C_EMOJI_ROOM_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::w53_friend_emoticon_full_draft_reports_capacity_without_arm");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &name, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{out:?}");
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let app_ctx = egui::Context::default();
        let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(app_ctx), None);
        assert!(app.demo);
        app.demo = false;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(tx);
        let owner = 76_561_000_000_000_042;
        app.state = client::State::default();
        // State defaults to Online; exercise the offline picker with a synthetic link event.
        app.state.apply(&client::Event::Link(client::Link::Offline));
        app.state.steam_id = owner;
        app.state.launch_epoch = 37;
        app.state.phase = client::state::Phase::LoggedIn;
        assert!(!app.state.online());
        let target = ChatTarget::Friend(76_561_000_000_000_043);
        let steam = PickerItem::Emoticon { name: "steamhappy".to_owned() };
        let base = "\u{1f44d}";
        let tone = "\u{1f44d}\u{1f3fd}";
        let english = i18n::Lang::English;
        let chinese = i18n::Lang::SimplifiedChinese;
        let text_has = |out: &egui::FullOutput, expected: &str| {
            fn contains(shape: &egui::Shape, expected: &str) -> bool {
                match shape {
                    egui::Shape::Text(text) => text.galley.job.text == expected
                        && text.galley.rows.iter().any(|row| row.text() == expected),
                    egui::Shape::Vec(children) => children.iter().any(|s| contains(s, expected)),
                    _ => false,
                }
            }
            out.shapes.iter().any(|clipped| contains(&clipped.shape, expected))
        };
        let touch = |phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(7), id: egui::TouchId(13), phase, pos, force: None,
        };
        let enter = |pressed| Event::Key {
            key: Key::Enter, physical_key: Some(Key::Enter), pressed, repeat: false,
            modifiers: Modifiers::NONE,
        };
        let new_picker = |draft: String| {
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open(Page::Chat(target), 0.0);
            bp.chat_for = Some(target);
            bp.drafts.bind(owner);
            bp.drafts.select(Some(target));
            bp.drafts.text = draft;
            bp.osk.sync_target(Id::unique(("bp-osk-chat", target)), &bp.drafts.text);
            bp.osk.caret = 50;
            bp.chat_emoticon_picker = true;
            bp.focus.current = Some(first_item_id());
            bp
        };

        // This is a current-pass widget snapshot, not a read_response fallback
        // or an insertion-plan/registration-only surrogate. Keep both actual
        // egui and tray-side witnesses, tied to the frame and viewport.
        struct FriendPaint {
            frame: u64,
            viewport: egui::ViewportId,
            pass: usize,
            widgets: std::collections::HashMap<Id, (Rect, Rect, bool, bool)>,
            receipt: Option<TrayRegistrationReceipt>,
        }
        impl FriendPaint {
            fn widget(&self, id: Id) -> (Rect, Rect, bool, bool) {
                *self.widgets.get(&id).unwrap_or_else(|| panic!(
                    "missing current-pass widget {id:?} frame={} viewport={:?} pass={}",
                    self.frame, self.viewport, self.pass))
            }

            fn enabled(&self, id: Id) -> bool {
                let (rect, interact_rect, enabled, visible) = self.widget(id);
                assert!(visible && rect.is_positive() && rect.is_finite()
                    && interact_rect.is_positive() && interact_rect.is_finite(),
                    "invalid current widget {id:?}: {:?}", self.widget(id));
                let receipt = self.receipt.as_ref().expect("current tray registration receipt");
                assert_eq!(receipt.frame, self.frame);
                let mut matching = receipt.controls.iter().filter(|(key, _, _, _)| *key == id);
                let (_, logical_rect, branch, response) = matching.next().expect("same widget tray registration");
                assert!(matching.next().is_none(), "ambiguous current tray registration {id:?}");
                assert!(interact_rect.intersects(*logical_rect), "current hit geometry no longer matches {id:?}");
                assert_eq!((*branch, *response == Some(true)), (enabled, enabled));
                enabled
            }
        }

        for language in [english, chinese] {
            i18n::set_language(language);
            let limit = t!("Character limit");
            for scale in [1.0, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let mut textures = FrameTextures::default();
                let bounds = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 380.0));
                let step = |bp: &mut BigPicture, textures: &mut FrameTextures, app: &mut crate::app::SteamApp,
                    events: Vec<Event>, pad_confirm: bool| {
                    let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                    let mut actions = Vec::new();
                    let mut captured = None;
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds),
                        time: Some(now), focused: true, events, ..Default::default() }, |ui| {
                        let login = app.qam_identity_epochs().0;
                        let visit = bp.page_focus_epoch;
                        bp.drafts.observe_reader(ui.ctx(), &app.state, login, visit, target, app.state.online());
                        let confirm = pad_confirm || ui.input(|i| i.key_pressed(Key::Enter));
                        bp.focus.begin(ui, None, confirm);
                        let f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                            s: scale, view: bounds, pad: 0.0, now, x: false, y: false, lb: false, rb: false,
                            lt: false, rt: false, start: false, stick_scroll: 0.0 };
                        draw_tray(bp, ui, &f, bounds.left(), bounds.right(), bounds.bottom(), bounds.top(), true);
                        bp.focus.end(&[], button_id());
                        // Capture after the real draw and focus registration,
                        // before run_ui ends/rotates the current pass. Never call
                        // another Context API inside the viewport/data closures.
                        let frame = ui.ctx().cumulative_frame_nr();
                        let viewport = ui.ctx().viewport_id();
                        let pass = ui.ctx().current_pass_index();
                        let key = Id::unique(("bp-chat-picker-cursor", bp.in_game(), viewport))
                            .with("test-registration-receipt");
                        let receipt = ui.ctx().data(|d| d.get_temp::<TrayRegistrationReceipt>(key));
                        let widgets = ui.ctx().viewport(|v| {
                            let current = &v.this_pass.widgets;
                            current.layers().flat_map(|(_, layer)| layer.iter())
                                .filter_map(|candidate| current.get(candidate.id))
                                .map(|w| (w.id, (w.rect, w.interact_rect, w.enabled, w.visible)))
                                .collect()
                        });
                        captured = Some(FriendPaint { frame, viewport, pass, widgets, receipt });
                    });
                    textures.finish(&mut output);
                    // The one persistent texture consumer must finish the real
                    // output even when any new proof/assertion fails.
                    let captured = captured.expect("real Friend paint was executed");
                    assert_eq!(captured.viewport, egui::ViewportId::ROOT);
                    assert_eq!(captured.pass, 0);
                    assert!(actions.is_empty());
                    (output, captured)
                };
                let cursor = |bp: &BigPicture| ctx.data(|d| d.get_temp::<TrayCursor>(
                    Id::unique(("bp-chat-picker-cursor", bp.in_game(), egui::ViewportId::ROOT)))).unwrap();
                let rect = |c: &TrayCursor, id| c.painted.iter().find(|(key, _)| *key == id).unwrap().1;
                // Retain the old reading only as a diagnostic comparator. Its
                // fallback can't prove a present, enabled or disabled widget.
                let post_enabled = |id| ctx.read_response(id).map(|r| (r.enabled(), r.rect));

                let mut bp = new_picker("a".repeat(MAX_DRAFT_CHARS - 1));
                let original = bp.drafts.text.clone();
                let _ = step(&mut bp, &mut textures, &mut app, vec![], false);
                let (output, paint) = step(&mut bp, &mut textures, &mut app, vec![], false);
                let c = cursor(&bp);
                let sid = cell_id(c.scope, TrayTab::All, &steam);
                let at = rect(&c, sid).center();
                assert_eq!(bp.focus.current, Some(sid)); // still browsable
                assert!(text_has(&output, limit) && !paint.enabled(sid));
                // Both controller confirm and physical Enter hit the actual tray.
                for (events, pad) in [(vec![], true), (vec![enter(true)], false),
                    (vec![enter(false)], false)]
                {
                    let (output, paint) = step(&mut bp, &mut textures, &mut app, events, pad);
                    assert!(text_has(&output, limit) && !paint.enabled(sid));
                    assert_eq!(bp.drafts.text, original);
                    assert!(bp.chat_emoticon_picker && cursor(&bp).tap.armed.is_none());
                }

                // Favorites are independent of inserting the selected item.
                bp.focus.current = Some(favorite_id(c.scope, &steam));
                let _ = step(&mut bp, &mut textures, &mut app, vec![], true);
                let key = Id::unique(("bp-chat-picker-history", egui::ViewportId::ROOT));
                assert!(ctx.data(|d| d.get_temp::<TrayHistory>(key)).unwrap().favorites.contains(&steam));
                bp.focus.current = Some(sid);
                let _ = step(&mut bp, &mut textures, &mut app, vec![], false);
                // The bare token would now fit exactly, but its required
                // separator still keeps this insertion disabled.
                bp.drafts.text.truncate(MAX_DRAFT_CHARS - steam.token().len());
                let (out, paint) = step(&mut bp, &mut textures, &mut app, vec![], false);
                assert!(text_has(&out, limit) && !paint.enabled(sid));
                let (_, blocked_paint) = step(&mut bp, &mut textures, &mut app,
                    vec![touch(TouchPhase::Start, at)], false);
                assert!(!blocked_paint.enabled(sid));
                let blocked_post = post_enabled(sid);
                assert!(cursor(&bp).tap.armed.is_none());
                bp.drafts.text.truncate(MAX_DRAFT_CHARS - steam.token().len() - 1);
                let has_room = bp.drafts.text.clone();
                let before_recovery = cursor(&bp);
                let (output, paint) = step(&mut bp, &mut textures, &mut app,
                    vec![touch(TouchPhase::End, at)], false);
                let current = cursor(&bp);
                let receipt = paint.receipt.as_ref().expect("current recovered tray receipt");
                let actual: Vec<_> = receipt.controls.iter().filter(|(id, _, _, _)| *id == sid).collect();
                let plan = insertion_plan(&bp.osk, &bp.drafts.text, &steam.token());
                // Preserve the frozen assertion against the actual widget in
                // the recovered frame, with no intervening warm-up. The old
                // post-pass response is diagnostic only, in both directions.
                let recovered_post = post_enabled(sid);
                let recovered_enabled = paint.enabled(sid);
                eprintln!("Friend disabled->enabled language={} scale={scale} sid={sid:?} old_post={blocked_post:?}->{recovered_post:?} actual={:?}->{:?}",
                    i18n::language().steam_name(), blocked_paint.widget(sid), paint.widget(sid));
                assert!(recovered_enabled && !text_has(&output, limit),
                    "language={} scale={scale} plan={plan:?} focus={:?} actual={actual:?} widget={:?} post={recovered_post:?} limit={} current={:?} receipt={:?}",
                    i18n::language().steam_name(), bp.focus.current, paint.widget(sid), text_has(&output, limit),
                    (current.frame, current.scope), (receipt.frame, receipt.scope));
                assert_eq!((paint.viewport, paint.frame), (blocked_paint.viewport, blocked_paint.frame + 1));
                assert_eq!(paint.frame, current.frame);
                assert_eq!(blocked_paint.receipt.as_ref().unwrap().scope, receipt.scope);
                assert_eq!(current.frame, before_recovery.frame + 1);
                assert_eq!((receipt.frame, receipt.scope), (current.frame, current.scope));
                let box_now = rect(&current, sid);
                assert!(popup_fully_visible(box_now, current.layout.0.bounds));
                assert_eq!(plan, Some((50, true)));
                assert_eq!(actual, vec![&(sid, box_now, true, Some(true))]);
                assert_eq!(bp.drafts.text, has_room);
                assert!(bp.chat_emoticon_picker && current.tap.armed.is_none());
                // No old release may activate a now-fitting cell. A fresh
                // complete touch does, atomically including the separator.
                let _ = step(&mut bp, &mut textures, &mut app, vec![touch(TouchPhase::Start, at)], false);
                assert!(cursor(&bp).tap.armed.is_some());
                let _ = step(&mut bp, &mut textures, &mut app, vec![touch(TouchPhase::End, at)], false);
                assert_eq!(bp.drafts.text, format!("{} {}{}", &has_room[..50], steam.token(), &has_room[50..]));
                assert_eq!(bp.drafts.text.chars().count(), MAX_DRAFT_CHARS);
                assert!(!bp.chat_emoticon_picker);

                // A full 4096-scalar draft still permits an exact physical
                // selection replacement at the left boundary, separator included.
                let mut bp = new_picker("a".repeat(MAX_DRAFT_CHARS));
                bp.osk.observe_chat_selection_surface(&ctx, target);
                ctx.input_mut(|i| i.events = vec![Event::Key {
                    key: Key::ArrowRight, physical_key: Some(Key::ArrowRight), pressed: true,
                    repeat: false, modifiers: Modifiers::SHIFT,
                }; steam.token().len() + 1]);
                osk::edit_chat_physical(&mut bp.osk, &mut bp.drafts.text, &ctx, false, target);
                assert_eq!(bp.osk.chat_selection_range(&bp.drafts.text), Some(50..50 + steam.token().len() + 1));
                let _ = step(&mut bp, &mut textures, &mut app, vec![], false);
                let (_, paint) = step(&mut bp, &mut textures, &mut app, vec![], false);
                let c = cursor(&bp);
                assert!(paint.enabled(cell_id(c.scope, c.tab, &steam)));
                let _ = step(&mut bp, &mut textures, &mut app, vec![], true);
                assert!(!bp.chat_emoticon_picker);
                assert_eq!(bp.drafts.text.chars().count(), MAX_DRAFT_CHARS);
                assert_eq!(&bp.drafts.text[50..50 + steam.token().len() + 1], " :steamhappy:");

                // One remaining scalar is enough for the base glyph, never
                // for a two-scalar tone. The family opener stays functional.
                let mut bp = new_picker("a".repeat(MAX_DRAFT_CHARS - 1));
                let _ = step(&mut bp, &mut textures, &mut app, vec![], false);
                let _ = step(&mut bp, &mut textures, &mut app, vec![], false);
                assert!(cursor(&bp).layout.0.search);
                bp.drafts.emoticon_search.query = base.into();
                let _ = step(&mut bp, &mut textures, &mut app, vec![], false);
                let c = cursor(&bp);
                let base_id = cell_id(c.scope, c.tab, &picker_emoji(base));
                bp.focus.current = Some(base_id);
                let (_, paint) = step(&mut bp, &mut textures, &mut app, vec![], false);
                assert!(paint.enabled(base_id));
                let _ = step(&mut bp, &mut textures, &mut app, vec![], true);
                assert!(bp.drafts.emoticon_variants.is_some());
                let _ = step(&mut bp, &mut textures, &mut app, vec![], false);
                let c = cursor(&bp);
                let variants = c.scope.with(("variants", base));
                let tone_id = cell_id(variants, c.tab, &picker_emoji(tone));
                let tone_center = rect(&c, tone_id).center();
                let (touch_out, paint) = step(&mut bp, &mut textures, &mut app,
                    vec![touch(TouchPhase::Start, tone_center)], false);
                assert!(text_has(&touch_out, limit) && !paint.enabled(tone_id)
                    && cursor(&bp).tap.armed.is_none());
                let _ = step(&mut bp, &mut textures, &mut app,
                    vec![touch(TouchPhase::End, tone_center)], false);
                bp.focus.current = Some(tone_id);
                let (out, paint) = step(&mut bp, &mut textures, &mut app, vec![], true);
                assert!(!paint.enabled(tone_id) && text_has(&out, limit));
                assert!(paint.enabled(cell_id(variants, c.tab, &picker_emoji(base))));
                assert!(bp.chat_emoticon_picker && bp.drafts.emoticon_variants.is_some());
                assert_eq!(bp.drafts.text, original);
                assert!(rx.try_recv().is_err(), "picker must not dispatch a client command");

                // Independent reverse transition, after all original gestures:
                // add exactly one scalar at the same ordinary Friend picker
                // visit. These are two different capacity states, not a wait
                // for the old response to catch up.
                let mut bp = new_picker(has_room.clone());
                let (out, ready_paint) = step(&mut bp, &mut textures, &mut app, vec![], false);
                let ready = cursor(&bp);
                let same = cell_id(ready.scope, ready.tab, &steam);
                assert_eq!(ready.tab, TrayTab::All);
                assert_eq!(ready.item.as_ref(), Some(&steam));
                assert_eq!(ready.focus, Some(same));
                assert!(ready_paint.enabled(same) && !text_has(&out, limit));
                // A fresh reader paints and registers cells, but cannot lend
                // this frame's geometry to a later confirm or touch.
                assert!(!bp.drafts.accepts_picker_edge(target, ready.frame));
                assert!(ready.painted.is_empty() && ready.tap.armed.is_none());
                let ready_post = post_enabled(same);
                bp.drafts.text.push('a');
                let full = bp.drafts.text.clone();
                let (out, full_paint) = step(&mut bp, &mut textures, &mut app, vec![], false);
                let current = cursor(&bp);
                let full_post = post_enabled(same);
                eprintln!("Friend enabled->disabled language={} scale={scale} sid={same:?} old_post={ready_post:?}->{full_post:?} actual={:?}->{:?}",
                    i18n::language().steam_name(), ready_paint.widget(same), full_paint.widget(same));
                assert!(!full_paint.enabled(same) && text_has(&out, limit));
                assert_eq!((current.scope, current.tab), (ready.scope, ready.tab));
                assert_eq!(cell_id(current.scope, current.tab, &steam), same);
                // Compare the real layouts and hit regions, not the cursor's
                // intentionally empty input witness on the opening paint.
                let (ready_rect, ready_hit, ..) = ready_paint.widget(same);
                let (full_rect, full_hit, ..) = full_paint.widget(same);
                assert_eq!((full_rect, full_hit), (ready_rect, ready_hit));
                let registered_rect = |paint: &FriendPaint| paint.receipt.as_ref().unwrap().controls
                    .iter().find(|(id, ..)| *id == same).unwrap().1;
                let current_rect = rect(&current, same);
                assert_eq!((registered_rect(&ready_paint), registered_rect(&full_paint)), (current_rect, current_rect));
                assert!(popup_fully_visible(current_rect, current.layout.0.bounds));
                assert_eq!(ready_paint.frame, ready.frame);
                assert_eq!((full_paint.viewport, full_paint.frame), (ready_paint.viewport, ready_paint.frame + 1));
                assert_eq!(full_paint.frame, current.frame);
                assert_eq!(bp.drafts.text, full);
                assert!(bp.chat_emoticon_picker && current.tap.armed.is_none());
                assert!(rx.try_recv().is_err(), "reverse capacity transition must not dispatch a client command");
            }
        }
        println!("{DONE}");
    }


    #[test]
    fn w52_picker_missing_emoji_mapping_retains_the_atomic_multiline_edit() {
        let glyph = "\u{1f44d}\u{1f3fd}";
        let missing = picker_emoji_with(glyph, |_| None);
        let prefix_only = picker_emoji_with(glyph, |_| Some((4, "wrong-base-picture".to_owned())));
        assert_eq!(missing, prefix_only);
        assert!(matches!(&missing, PickerItem::Emoji { file: None, .. }));
        assert!(matches!(picker_emoji_with(glyph, |_| Some((glyph.len(), "exact".into()))),
            PickerItem::Emoji { file: Some(_), .. }));
        assert_eq!(missing.token(), glyph);
        let original = "\u{4e0a}\u{884c}\n\u{4e2d}\u{2764}\u{fe0f}\u{6587}\n\u{672b}";
        let mut text = original.to_owned();
        let mut osk = OskState::default();
        osk.caret = 5; // inside the existing heart + VS16; retain that cluster
        assert!(insert_token(&mut osk, &mut text, &missing.token()));
        assert_eq!(text, "\u{4e0a}\u{884c}\n\u{4e2d}\u{2764}\u{fe0f}\u{1f44d}\u{1f3fd}\u{6587}\n\u{672b}");
        assert_eq!(osk.caret, 8);
        assert!(osk::delete_before_caret(&mut osk, &mut text, false));
        assert_eq!(text, original);
        assert_eq!(osk.caret, 6);
    }

    #[test]
    fn m36t_current_scalar_capacity_requires_whole_phrase_or_sticker_and_separator() {
        // Both delimiter forms share the exact atomic planner. A recovered
        // scalar changes eligibility, not old contact ownership. Count scalars,
        // not UTF-8 bytes, and retain the original caret and text on refusal.
        for token in [":steamhappy:", "\u{02d0}portal2\u{02d0}"] {
            let mut osk = OskState::default();
            osk.caret = 50;
            let count = token.chars().count();
            let mut text = format!("{}{}", "a".repeat(50), "\u{4e2d}".repeat(MAX_DRAFT_CHARS - 50 - count));
            let before = text.clone();
            assert_eq!(insertion_plan(&osk, &text, token), None);
            assert!(!insert_token(&mut osk, &mut text, token));
            assert_eq!((text.as_str(), osk.caret), (before.as_str(), 50));
            text.pop();
            assert_eq!(insertion_plan(&osk, &text, token), Some((50, true)));
            assert!(insert_token(&mut osk, &mut text, token));
            assert_eq!(text.chars().count(), MAX_DRAFT_CHARS);
            assert_eq!(&text[50..51 + token.len()], format!(" {token}"));
            assert_eq!(osk.caret, 51 + count);
            assert!(!insert_token(&mut osk, &mut text, "x"));
        }
    }

    #[test]
    fn w37_picker_recent_is_admitted_only_if_atomic_caret_insert_fits() {
        let mut osk = OskState::default();
        let mut text = "hello".to_owned();
        osk.caret = 3;
        let token = ":steamhappy:";
        assert!(token_fits(&osk, &text, token));
        assert!(insert_token(&mut osk, &mut text, token));
        assert_eq!(text, "hel :steamhappy:lo");
        let mut full = "x".repeat(MAX_DRAFT_CHARS - 1);
        osk.caret = full.len();
        assert!(!token_fits(&osk, &full, token));
        assert!(!insert_token(&mut osk, &mut full, token));
        assert_eq!(full.len(), MAX_DRAFT_CHARS - 1);
    }


    #[test]
    fn m52d_favorited_recent_tone_outlives_mru_eviction_only_in_its_category() {
        let bases = collect_items_from_inventory(None);
        let mut history = TrayHistory::default();
        let owner = Id::new((42_u64, 1_u64));
        history.bind(Some(owner));
        let base = picker_emoji("\u{1f44d}");
        let tone = picker_emoji("\u{1f44d}\u{1f3fd}");
        let other_tone = picker_emoji("\u{1f44d}\u{1f3ff}");
        let project = |history: &TrayHistory, tab: TrayTab, available: &[PickerItem]| {
            if tab == TrayTab::All { return history.items(tab, available); }
            let expanded: Vec<_> = available.iter().cloned()
                .chain(history.variant_extras(available)).collect();
            history.items(tab, &expanded)
        };

        // Successful insertion enters Recent, where the actual tray exposes
        // Favorite. Selecting another tone must not borrow this favorite.
        history.remember(&tone);
        history.remember(&other_tone);
        history.toggle_favorite(&tone);
        assert_eq!(project(&history, TrayTab::Recent, &bases), vec![other_tone.clone(), tone.clone()]);
        assert_eq!(project(&history, TrayTab::Favorites, &bases), vec![tone.clone()]);
        assert!(!project(&history, TrayTab::All, &bases).contains(&tone));
        assert_eq!(history.variant_extras(&bases).iter().filter(|item| *item == &tone).count(), 1);

        // Exact production MRU limit, not a synthetic direct deletion.
        for item in bases.iter().take(MAX_OWNED_EMOTICONS) {
            history.remember(item);
        }
        assert_eq!(history.recent.len(), MAX_OWNED_EMOTICONS);
        assert!(!history.recent.contains(&tone));
        assert!(!history.recent.contains(&other_tone));
        assert!(history.favorites.contains(&tone));
        assert_eq!(project(&history, TrayTab::Favorites, &bases), vec![tone.clone()]);
        assert!(!project(&history, TrayTab::Recent, &bases).contains(&tone));
        assert!(!project(&history, TrayTab::All, &bases).contains(&tone));
        assert_eq!(history.variant_extras(&[base.clone()]), vec![tone.clone()]);
        assert!(history.variant_extras(&[picker_emoji("\u{1f44e}")]).is_empty());

        // Explicit removal after eviction works and another login cannot
        // project stale favorites even though the exact parent exists.
        history.toggle_favorite(&tone);
        assert!(project(&history, TrayTab::Favorites, &bases).is_empty());
        history.remember(&tone);
        history.toggle_favorite(&tone);
        history.bind(Some(Id::new((42_u64, 2_u64))));
        assert!(history.variant_extras(&bases).is_empty());
        assert!(project(&history, TrayTab::Favorites, &bases).is_empty());
        assert!(project(&history, TrayTab::Recent, &bases).is_empty());
    }

    #[test]
    fn m52d_missing_art_token_keeps_distinct_cell_and_draft_plan_on_partial_tail() {
        let base = "\u{1f44d}";
        let tone = "\u{1f44d}\u{1f3fd}";
        let missing = picker_emoji_with(tone, |_| None);
        let base_item = picker_emoji(base);
        assert_eq!(missing.token(), tone);
        assert_eq!(picker_emoji_with(tone, |_| Some((base.len(), "base".into()))), missing);
        let scope = Id::new("m52d-synthetic-picker");
        assert_ne!(cell_id(scope, TrayTab::Recent, &missing), cell_id(scope, TrayTab::Recent, &base_item));
        assert_ne!(cell_id(scope, TrayTab::Recent, &missing), cell_id(scope, TrayTab::Favorites, &missing));
        for scale in [1.0, 1.42, 1.5] {
            let scale = picker_scale(scale, 430.0, 225.0).unwrap();
            let layout = tray_layout(Rect::from_min_size(Pos2::ZERO, vec2(430.0, 225.0)), scale).unwrap();
            let cap = layout.cols * layout.max_rows;
            let count = cap + 1;
            assert_eq!(tray_wheel_index(cap - 1, count, cap, true), Some(cap));
            assert_eq!(tray_next(cap, count, layout.cols, Dir::Right), Some(0));
            assert_eq!(tray_grid_height(count, cap, layout.cols, tray_cell_height(scale), 6.0 * scale),
                tray_grid_height(cap, cap, layout.cols, tray_cell_height(scale), 6.0 * scale));
        }
        assert_eq!(insertion_plan_with((2, 2, false), &missing.token()), Some((2, false)));
        assert_eq!(insertion_plan_with((2, 1, false), &missing.token()), None);
    }

    #[test]
    fn m56d_empty_recent_scope_reopen_arbitrates_one_release() {
        use super::super::super::{chat_drafts::EmoticonSearch, ChatTarget, focus::Hit};
        use egui::{Event, TouchPhase};
        let token = |name: &str| PickerItem::Emoticon { name: name.into() };
        let a = token("fixture_a");
        let b = token("fixture_b");
        let c = token("fixture_c");
        let tab = TrayTab::Recent;
        let row = |name: &str| model::InventoryItem {
            name: format!(":{name}:"), kind: "Emoticon".into(), ..Default::default()
        };
        let inventory = model::Inventory {
            total: 3, items: vec![row("fixture_a"), row("fixture_b"), row("fixture_c")], ..Default::default()
        };
        let available = matching_items(Some(&inventory), &[], "");
        let empty = matching_items(Some(&inventory), &[], "no-result-fixture");
        assert!(empty.is_empty());
        let scope_a = EmoticonSearch::scope(7, 11, 13, ChatTarget::Friend(17), 19, true);
        let scope_b = EmoticonSearch::scope(7, 11, 13, ChatTarget::Group(23, 29), 20, true);
        assert_ne!(scope_a, scope_b);
        for scale in [1.0_f32, 1.5] {
            for projected in [false, true] {
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(scale);
                let mut textures = FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 500.0));
                let layout = (tray_layout(screen, scale).unwrap(), scale);
                let mut history = TrayHistory::default();
                let owner = Id::unique("m56d-synthetic-owner");
                history.bind(Some(owner));
                for item in [&c, &b, &a] { history.remember(item); }
                let recent = history.items(tab, &available);
                assert_eq!(recent, vec![a.clone(), b.clone(), c.clone()]);
                let mut moved = history.clone();
                for item in [&a,&b,&c] { moved.remember(item); }
                let reflow = moved.items(tab, &available);
                assert_eq!(reflow, vec![c.clone(), b.clone(), a.clone()]);
                let none = history.items(tab, &empty);
                assert!(none.is_empty());
                let mut search = EmoticonSearch::default();
                let mut anchors = TrayAnchors::default();
                anchors.remember(false, tab, &recent, &b, true);
                let size = vec2(75.0, 48.0) * scale;
                let rect0 = Rect::from_min_size(pos2(30.0, 150.0), size);
                let rect = rect0.translate(vec2(size.x + 8.0, 0.0));

                let only = vec![(cell_id(scope_a, tab, &b), rect)];
                let base = tray_input_stamp(Id::unique("same synthetic composition"), "", false,
                    &available, true, scale);
                let before = tray_projection_stamp(base, &recent);
                let after = tray_projection_stamp(base, &reflow);
                let held_cursor = TrayCursor { scope:scope_a, frame:88, layout, tab,
                    item:Some(b.clone()), selection:anchors.clone(), focus:Some(only[0].0),
                    painted:only.clone(), draft:before, tap:VisibleTap::default(), inventory_requested_at:None };
                assert!(held_cursor.matches_paint(89,before,layout,tab,&only));
                assert!(!held_cursor.matches_paint(89,after,layout,tab,&only),
                    "MRU change outside the visible page still retires the old paint receipt");
                assert!(!exact_cell(Some(&held_cursor),89,after,only[0].0,rect));
                assert!(opened_tray_cursor(Some(held_cursor.clone()),scope_b,89,true,false).is_none());
                assert!(opened_tray_cursor(Some(held_cursor.clone()),scope_a,89,false,false).is_none());
                assert!(opened_tray_cursor(Some(held_cursor.clone()),scope_a,89,true,true).is_none());
                assert!(opened_tray_cursor(Some(held_cursor),scope_a,89,true,false).is_some());
                assert_eq!(chosen_cell(Some(only[0].0),cell_id(scope_a,tab,&a),true,true),(false,false));
                let at = rect.center();
                let contact = |serial, phase| Event::Touch {
                    device_id: egui::TouchDeviceId(4), id: egui::TouchId(serial),
                    phase, pos: at, force: None,
                };
                let events_for = |serial, phase| {
                    let mut events = vec![contact(serial, phase)];
                    if projected {
                        if phase == TouchPhase::Start { events.push(Event::PointerMoved(at)); }
                        events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary,
                            pressed: phase == TouchPhase::Start, modifiers: Default::default() });
                    }
                    events
                };
                let mut old_draft = String::from("synthetic A");
                let mut new_draft = String::from("synthetic B");
                let mut osk = OskState::default();
                osk.caret = new_draft.chars().count();
                let mut prior: Option<TrayCursor> = None;
                let mut committed = Vec::new();
                // Replay at draw_tray's real registration/activation boundary.
                // Controller A is a synthetic Focus activation hint; response,
                // native touch identity and popup witness are actual egui/source.
                for (scope, items, query, active, reopened, controller_a, events, expected) in [
                    (scope_a, &recent, "", true, true, false, vec![], false),
                    (scope_a, &recent, "", true, false, false, events_for(1, TouchPhase::Start), false),
                    // b remains at exactly the same id and rect after MRU reorder.
                    (scope_a, &reflow, "", true, false, true, events_for(1, TouchPhase::End), false),
                    (scope_a, &none, "no-result-fixture", true, false, true, vec![], false),
                    (scope_a, &reflow, "", true, false, true, vec![], false),
                    (scope_a, &reflow, "", true, false, false, events_for(2, TouchPhase::Start), false),
                    // Changed conversation, retained old End+A cannot select B.
                    (scope_b, &reflow, "", true, false, true, events_for(2, TouchPhase::End), false),
                    (scope_b, &reflow, "", true, false, false, events_for(3, TouchPhase::Start), false),
                    (scope_b, &reflow, "", false, false, true, events_for(3, TouchPhase::End), false),
                    // Adjacent same-scope reopening is an independent picker.
                    (scope_b, &reflow, "", true, true, true, vec![], false),
                    (scope_b, &reflow, "", true, false, false, events_for(4, TouchPhase::Start), false),
                    // Fresh native-only or projected touch End and A coincide.
                    (scope_b, &reflow, "", true, false, true, events_for(4, TouchPhase::End), true),
                    (scope_b, &reflow, "", false, false, true, events_for(4, TouchPhase::End), false),
                ] {
                    let mut accepted = None;
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), events, focused: true, ..Default::default()
                    }, |ui| {
                        let frame = ui.ctx().cumulative_frame_nr();
                        let previous = opened_tray_cursor(prior.take(), scope, frame, active, reopened);
                        if active { search.observe(scope, frame, reopened); } else { search.retire(ui.ctx()); }
                        if !query.is_empty() {
                            search.remember_token(cell_id(scope, tab, &b));
                            search.begin_edit();
                            search.query = query.into();
                            search.queue_back();
                            assert!(search.take_back());
                            search.finish_edit();
                            assert_eq!(search.take_restore(scope, frame, &[], scope.with("emoticon-search")),
                                Some(scope.with("emoticon-search")));
                            assert!(anchors.current(true).choose(tab, items, None).is_none());
                        } else if active {
                            search.query.clear();
                            assert_eq!(anchors.unfiltered_anchor(tab, items), Some(&b));
                        }
                        let controls = if active { items.iter().enumerate().map(|(n, item)|
                            (cell_id(scope, tab, item), rect0.translate(vec2(n as f32 * (size.x+8.0),0.0))))
                            .collect::<Vec<_>>() } else { Vec::new() };
                        let composition = Id::unique(("m56d-synthetic-composition", scope));
                        let stamp = tray_projection_stamp(
                            tray_input_stamp(composition, query, false, &available, true, scale), items);
                        let stable = previous.as_ref().filter(|p|
                            p.matches_paint(frame, stamp, layout, tab, &controls));
                        let mut tap = stable.map_or_else(VisibleTap::default, |p| p.tap);
                        let release = if stable.is_some() {
                            tap.cell_gesture(ui, &controls).0
                        } else { None };
                        let native = ui.input(|input| native_popup_release(release, &input.raw.events));
                        let final_focus = native.or_else(|| active.then_some(cell_id(scope, tab, &b)));
                        if expected {
                            assert_eq!(release, Some(cell_id(scope, tab, &b)));
                            assert_eq!(native.is_some(), !projected);
                        }
                        for &(id, rect) in &controls {
                            let response = ui.interact(rect, id, egui::Sense::click());
                            let activated = response.clicked_by(egui::PointerButton::Primary)
                                || (controller_a && native.is_none() && final_focus == Some(id));
                            let hit = Hit { focused: final_focus == Some(id), activated,
                                response: Some(response), glow: 0.0 };
                            let native_hit = native == Some(id)
                                && hit.response.as_ref().is_some_and(|response| response.enabled());
                            let allow = stable.is_some() && exact_cell(previous.as_ref(), frame, stamp, id, rect);
                            let selected = chosen_cell(final_focus, id,
                                native_hit || current_popup_activation(&hit, id, release), allow).1;
                            if selected {
                                let item = items.iter().find(|item| cell_id(scope, tab, item) == id).unwrap();
                                assert!(accepted.replace(item.token()).is_none(), "one physical release+A is one cell");
                            }
                        }
                        let mut painted = controls;
                        finish_tray_input(&mut painted, &mut tap, accepted.is_some() || !active, false);
                        if accepted.is_some() {
                            assert!(painted.is_empty());
                            assert_eq!(tap, VisibleTap::default());
                        }
                        prior = active.then_some(TrayCursor { scope, frame, layout, tab,
                            item: items.iter().find(|item| **item==b).cloned(),
                            selection: anchors.clone(), focus: final_focus, painted, draft: stamp, tap,
                            inventory_requested_at: None });
                    });
                    textures.finish(&mut output);
                    assert_eq!(accepted.is_some(), expected);
                    if let Some(item) = accepted {
                        assert_eq!(scope, scope_b);
                        assert!(insert_token(&mut osk, &mut new_draft, &item));
                        committed.push(item);
                    }
                    assert_eq!(old_draft, "synthetic A");
                    if committed.is_empty() { assert_eq!(new_draft, "synthetic B"); }
                }
                assert_eq!(committed, vec![b.token()]);
                assert_eq!(new_draft, "synthetic B :fixture_b:");
                // No request/send path has participated; drafts are synthetic
                // local strings and the exact insertion primitive only.
                old_draft.clear();
            }
        }
    }
}
