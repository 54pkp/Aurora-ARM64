//! Shared chat message rendering: selectable text with clickable URLs,
//! copy / link context actions, inline Steam/YouTube media previews,
//! click-to-load external images, and an in-app image lightbox.

use crate::links;
use crate::sized_images;
use egui::{Align, Align2, Color32, CornerRadius, Key, Layout, Margin, Rect, Sense, Stroke, Ui, vec2};
use i18n::t;
use model::{ChatMedia, ChatMediaKind};
use std::collections::HashSet;
use ui::{Theme, icons, widgets as w};

const IMAGE_PREVIEW_FPS: f32 = 24.0;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChatLightbox {
    url: String,
    label: Option<String>,
    group: Option<GroupMediaWitness>,
}

/// A private room's preview admission is tied to the actually painted view.
/// Do not put owner, room or message data in egui's Debug ID cache.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct GroupPreviewScope {
    pub owner: u64,
    pub login: u64,
    pub group: u64,
    pub room: u64,
    pub viewport: egui::ViewportId,
}

impl std::fmt::Debug for GroupPreviewScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GroupPreviewScope(REDACTED)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct GroupPreviewVisit {
    scope: GroupPreviewScope,
    generation: u64,
    policy: Option<crate::app::ChatInlinePolicy>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GroupMediaWitness {
    visit: GroupPreviewVisit,
    message: egui::Id,
}

#[derive(Clone, Default)]
struct GroupPreviewState {
    visit: Option<GroupPreviewVisit>,
    generation: u64,
    policy: Option<crate::app::ChatInlinePolicy>,
    paint: Option<(u64, u64)>,
    presented: HashSet<(egui::Id, String)>,
    revealed: HashSet<(egui::Id, String)>,
}

impl GroupPreviewState {
    fn observe(&mut self, scope: Option<GroupPreviewScope>, frame: u64, pass: u64) -> Option<GroupPreviewVisit> {
        let continuous = self.paint.is_some_and(|(old, _)| old == frame || old.checked_add(1) == Some(frame));
        if scope.is_none() || !continuous || self.visit.map(|v| v.scope) != scope {
            self.presented.clear();
            self.revealed.clear();
            self.visit = None;
            if let Some(scope) = scope && let Some(generation) = self.generation.checked_add(1) {
                self.generation = generation;
                self.visit = Some(GroupPreviewVisit { scope, generation, policy: self.policy });
            }
        }
        if self.paint != Some((frame, pass)) { self.presented.clear(); }
        self.paint = Some((frame, pass));
        self.visit
    }

    fn current(&self, witness: GroupMediaWitness, paint: (u64, u64), url: &str) -> bool {
        self.visit == Some(witness.visit) && self.paint == Some(paint)
            && self.presented.contains(&(witness.message, url.to_owned()))
    }
}

fn group_preview_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("group-chat-preview", viewport))
}

fn preview_paint(ctx: &egui::Context) -> (u64, u64) {
    (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr())
}

pub(super) fn observe_group_preview(ctx: &egui::Context, scope: Option<GroupPreviewScope>) -> Option<GroupPreviewVisit> {
    let viewport = ctx.viewport_id();
    let key = group_preview_key(viewport);
    let (frame, pass) = preview_paint(ctx);
    let scope = scope.filter(|s| s.viewport == viewport && s.owner != 0 && s.login != 0
        && s.group != 0 && s.room != 0);
    observe_preview_scope(ctx, scope, key, frame, pass)
}

/// Direct conversations occupy the same viewport lease but never use a
/// nonzero group ID. This prevents a same-URL reveal crossing into a room.
pub(super) fn observe_direct_preview(ctx: &egui::Context, owner: u64, login: u64, peer: u64,
    current: bool) -> Option<GroupPreviewVisit> {
    let viewport = ctx.viewport_id();
    let (frame, pass) = preview_paint(ctx);
    let scope = (current && owner != 0 && login != 0 && peer != 0 && peer != owner)
        .then_some(GroupPreviewScope { owner, login, group: 0, room: peer, viewport });
    observe_preview_scope(ctx, scope, group_preview_key(viewport), frame, pass)
}

fn observe_preview_scope(ctx: &egui::Context, scope: Option<GroupPreviewScope>,
    key: egui::Id, frame: u64, pass: u64) -> Option<GroupPreviewVisit>
{
    let policy = inline_policy(ctx);
    ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<GroupPreviewState>(key);
        if state.policy != policy {
            state.visit = None;
            state.presented.clear();
            state.revealed.clear();
            state.policy = policy;
        }
        state.observe(scope, frame, pass)
    })
}

fn present_group_image(ctx: &egui::Context, witness: GroupMediaWitness, url: &str) -> bool {
    if !inline_enabled(ctx) { return false; }
    let key = group_preview_key(ctx.viewport_id());
    let paint = preview_paint(ctx);
    ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<GroupPreviewState>(key);
        if state.visit != Some(witness.visit) || state.paint != Some(paint) { return false; }
        state.presented.insert((witness.message, url.to_owned()));
        state.revealed.contains(&(witness.message, url.to_owned()))
    })
}

fn group_image_current(ctx: &egui::Context, witness: GroupMediaWitness, url: &str) -> bool {
    if !inline_enabled(ctx) { return false; }
    let key = group_preview_key(ctx.viewport_id());
    let paint = preview_paint(ctx);
    ctx.data_mut(|d| d.get_temp_mut_or_default::<GroupPreviewState>(key).current(witness, paint, url))
}

fn reveal_group_image(ctx: &egui::Context, witness: GroupMediaWitness, url: &str) {
    if !inline_enabled(ctx) { return; }
    let key = group_preview_key(ctx.viewport_id());
    let paint = preview_paint(ctx);
    ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<GroupPreviewState>(key);
        if state.current(witness, paint, url) {
            state.revealed.insert((witness.message, url.to_owned()));
        }
    });
}

// egui records Debug representations of ID inputs in debug builds.
// Keep private invite codes and launch arguments out of that global cache.
pub(crate) fn invite_tag(value: &str) -> u64 {
    use std::hash::{BuildHasher, RandomState};
    static HASHER: std::sync::LazyLock<RandomState> = std::sync::LazyLock::new(RandomState::new);
    HASHER.hash_one(value)
}

// Only for messages with a structured game invite. Render the card once,
// retaining surrounding prose without displaying raw launch arguments.
pub(crate) fn replace_game_links(text: &str, caption: &str) -> Option<String> {
    let (before, mut link) = text.split_once("steam://run/")?;
    let mut body = String::from(before);
    body.push_str(caption);
    loop {
        let rest = &link[link.find(char::is_whitespace).unwrap_or(link.len())..];
        let Some((between, next)) = rest.split_once("steam://run/") else {
            body.push_str(rest);
            return Some(body);
        };
        body.push_str(between);
        link = next;
    }
}

fn lightbox_id(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("aurora_chat_image_lightbox", viewport))
}

fn image_review_error_id(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("chat-image-review-error", viewport))
}

fn close_lightbox(ctx: &egui::Context, id: egui::Id) {
    ctx.data_mut(|d| d.remove::<Option<ChatLightbox>>(id));
    ctx.request_repaint();
}

fn lightbox_image_failed(ui: &Ui, url: &str) -> bool {
    if matches!(ui.ctx().try_load_bytes(url), Ok(egui::load::BytesPoll::Pending { .. })) {
        return false;
    }
    w::image_state(ui, url) == w::ImageState::Missing
}

fn revealed_id() -> egui::Id {
    // Remove old unscoped consent from a previously painted context.
    egui::Id::unique("aurora_chat_revealed_images")
}

fn inline_policy_id() -> egui::Id {
    egui::Id::unique("aurora_chat_inline_policy")
}

fn inline_policy(ctx: &egui::Context) -> Option<crate::app::ChatInlinePolicy> {
    ctx.data(|d| d.get_temp(inline_policy_id()))
}

/// Called with actual current preferences before each ROOT, detached and
/// overlay paint. Revision changes also retire hidden viewports which
/// skipped the disabled frame; no old lightbox or consent can revive.
pub(crate) fn sync_inline_policy(ctx: &egui::Context, policy: crate::app::ChatInlinePolicy) {
    ctx.data_mut(|d| {
        if d.get_temp::<crate::app::ChatInlinePolicy>(inline_policy_id()) != Some(policy) {
            d.remove_by_type::<Option<ChatLightbox>>();
            d.remove_by_type::<GroupPreviewState>();
            d.remove::<HashSet<String>>(revealed_id());
            d.insert_temp(inline_policy_id(), policy);
        }
    });
}

fn inline_enabled(ctx: &egui::Context) -> bool {
    inline_policy(ctx).is_some_and(|policy| policy.enabled)
}

pub(crate) fn clear_account_ui(ctx: &egui::Context) {
    egui::Popup::close_all(ctx);
    let current_viewport = ctx.viewport_id();
    ctx.data_mut(|data| {
        // The main and detached Friends windows share an egui context.
        data.remove_by_type::<Option<ChatLightbox>>();
        data.remove_by_type::<GroupPreviewState>();
        data.remove::<HashSet<String>>(revealed_id());
        data.remove_by_type::<super::group_chat::PendingInvite>();
        // Attachments and pickers have one temporary key per scope and recipient.
        // TextEdit stores undo history separately from the draft string.
        data.remove_by_type::<egui::text_edit::TextEditState>();
        data.remove_by_type::<client::ChatAttachment>();
        data.remove_by_type::<super::chat_image_picker::ImagePicker>();
        data.remove_by_type::<super::chat_image_picker::ImageDrafts>();
        data.remove_by_type::<super::chat_image_picker::AttachmentPaint>();
        for viewport in [
            current_viewport,
            egui::ViewportId::ROOT,
            egui::ViewportId::from_hash_of("friends-window"),
        ] {
            data.remove::<egui::Id>(image_review_error_id(viewport));
        }
    });
}

/// Byte width of one complete chat media token. Use the renderer's emoji
/// matcher so FE0F, skin tones and ZWJ sequences stay on one side of a cut.
pub(crate) fn chat_token_len(s: &str) -> Option<usize> {
    let first = s.chars().next()?;
    if !matches!(first, ':' | 'ː') {
        return ui::steam_text::emoji_at(s).map(|(n, _)| n);
    }
    let inner = &s[first.len_utf8()..];
    let len = inner.bytes().take(65)
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')).count();
    ((2..=64).contains(&len) && inner[len..].starts_with(first)
        && inner[..len].bytes().any(|b| b.is_ascii_alphabetic())).then_some(len + 2 * first.len_utf8())
}

/// Steam's explicit U+02D0 delimiter is unambiguous even when a sender puts
/// it directly after an ASCII word. Never reinterpret a code span or a link.
pub(crate) fn chat_pieces(text: &str) -> Vec<ui::steam_text::Piece> {
    chat_token_pieces(text, ui::steam_text::parse(text, ui::steam_text::Mode::Chat))
}

fn chat_token_pieces(text: &str, parsed: Vec<ui::steam_text::Piece>) -> Vec<ui::steam_text::Piece> {
    use ui::steam_text::Piece;
    if !text.contains('ː') { return parsed; }
    let mut out = Vec::with_capacity(parsed.len());
    for piece in parsed {
        match piece {
            Piece::Text(s, style) if !style.code && style.link.is_none() && s.contains('ː') => {
                let mut start = 0;
                let mut scanned = 0;
                while let Some(delta) = s[scanned..].find('ː') {
                    let at = scanned + delta;
                    if let Some(n) = chat_token_len(&s[at..]) {
                        if start < at { out.push(Piece::Text(s[start..at].to_owned(), style.clone())); }
                        let delim = 'ː'.len_utf8();
                        out.push(Piece::Emoticon(s[at + delim..at + n - delim].to_owned(), style.clone()));
                        start = at + n;
                        scanned = start;
                    } else {
                        scanned = at + 'ː'.len_utf8();
                    }
                }
                if start < s.len() { out.push(Piece::Text(s[start..].to_owned(), style)); }
            }
            other => out.push(other),
        }
    }
    out
}

fn short_url_label(url: &str) -> String {
    let trimmed = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let mut end = 0;
    let mut left = 36;
    while let Some(ch) = trimmed[end..].chars().next() {
        let n = chat_token_len(&trimmed[end..]).unwrap_or(ch.len_utf8());
        let chars = trimmed[end..end + n].chars().count();
        if chars > left { return format!("{}…", &trimmed[..end]); }
        left -= chars;
        end += n;
    }
    trimmed.to_owned()
}

/// Text placed on the clipboard when copying a chat message.
pub fn copy_text(text: &str, media: &[ChatMedia]) -> String {
    if !text.trim().is_empty() {
        text.to_string()
    } else {
        media
            .iter()
            .map(|m| if m.kind == ChatMediaKind::Sticker {
                format!("[{}]", model::chat::received_sticker_key(m).unwrap_or("sticker"))
            } else { m.url.clone() })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn clean_inline_label(raw: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            space = !out.is_empty();
        } else if !ch.is_control() && ch != '\u{feff}' {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// Compact preview string for toast notifications or friend sidebar summaries.
pub fn toast_preview(text: &str, media: &[ChatMedia]) -> String {
    let compact = clean_inline_label(text);
    if !compact.is_empty() {
        return compact;
    }
    for m in media {
        if links::validate_http_url(&m.url).is_none() {
            continue;
        }
        return match m.kind {
            ChatMediaKind::Image => t!("[Image]").to_string(),
            ChatMediaKind::Video => t!("[Video]").to_string(),
            ChatMediaKind::Sticker => format!("[{}]", model::chat::received_sticker_key(m).unwrap_or("sticker")),
            ChatMediaKind::Link => m
                .label
                .as_deref()
                .map(clean_inline_label)
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| m.url.clone()),
        };
    }
    String::new()
}

/// Collect up to 4 unique validated `http(s)://` URLs referenced by a message.
pub fn collect_urls(text: &str, media: &[ChatMedia]) -> Vec<String> {
    let mut urls = Vec::new();
    for (_, u) in model::chat::find_http_urls(text) {
        if links::validate_http_url(&u).is_some() && !urls.contains(&u) {
            urls.push(u);
            if urls.len() >= 4 {
                return urls;
            }
        }
    }
    for m in media {
        if m.kind != ChatMediaKind::Sticker && links::validate_http_url(&m.url).is_some() && !urls.contains(&m.url) {
            urls.push(m.url.clone());
            if urls.len() >= 4 {
                return urls;
            }
        }
    }
    urls
}

#[cfg(test)]
fn open_lightbox(ctx: &egui::Context, url: String, label: Option<String>) {
    let id = lightbox_id(ctx.viewport_id());
    ctx.data_mut(|d| d.insert_temp(id, Some(ChatLightbox { url, label, group: None })));
}

fn open_group_lightbox(ctx: &egui::Context, witness: GroupMediaWitness, url: String, label: Option<String>) {
    if inline_enabled(ctx) && group_image_current(ctx, witness, &url) {
        let id = lightbox_id(ctx.viewport_id());
        ctx.data_mut(|d| d.insert_temp(id, Some(ChatLightbox { url, label, group: Some(witness) })));
    }
}

fn media_context_menu(resp: egui::Response, url: &str) {
    let url_owned = url.to_string();
    resp.context_menu(move |ui| {
        if ui.button(format!("{}  {}", icons::LINK, t!("Copy link"))).clicked() {
            ui.ctx().copy_text(url_owned.clone());
            ui.close();
        }
        if ui.button(format!("{}  {}", icons::EXTERNAL, t!("Open in browser"))).clicked() {
            links::open_http(&url_owned);
            ui.close();
        }
    });
}

// Carets snap to the nearest insertion point, including the next character.
// Only activate a link when the pointer is over one of its actual glyphs.
fn message_byte_at(galley: &egui::Galley, point: egui::Vec2) -> Option<usize> {
    let mut first = 0;
    for row in &galley.rows {
        if row.min_y() <= point.y && point.y < row.max_y() {
            let x = point.x - row.pos.x;
            let column = row.glyphs.iter().position(|glyph| glyph.pos.x <= x && x < glyph.max_x())?;
            return galley.text().char_indices().nth(first + column).map(|(byte, _)| byte);
        }
        first += row.char_count_including_newline().0;
    }
    None
}

/// Render selectable chat message text with highlighted, clickable `http(s)://` links
/// and inline Steam emoticons/stickers.
pub fn render_message_text(
    ui: &mut Ui,
    t: &Theme,
    text: &str,
    _media: &[ChatMedia],
    text_color: Color32,
) -> egui::Response {
    let pieces = chat_token_pieces(text, ui::steam_text::parse_received_text(text));
    if ui::steam_text::has_inline_media(&pieces) {
        let mut clicked = None;
        let inner = ui.scope(|ui| {
            // The shared renderer reserves a rounded square: 2.6x for an
            // emoticon/emoji-only row of up to three, 1.35x for mixed text.
            // A vertical ScrollArea cannot expose pixels past its right edge.
            use ui::steam_text::Piece;
            let pictures = pieces.iter().filter(|piece| {
                matches!(piece, Piece::Emoticon(..) | Piece::Emoji(..))
            }).count();
            let enlarged = (1..=3).contains(&pictures) && pieces.iter().all(|piece| {
                match piece {
                    Piece::Text(s, _) => s.trim().is_empty(),
                    Piece::Emoticon(..) | Piece::Emoji(..) => true,
                    _ => false,
                }
            });
            let slot_scale = if enlarged { 2.6 } else { 1.35 };
            let width = ui.available_width().floor().max(1.0);
            let size = if (14.0_f32 * slot_scale).round() <= width {
                14.0
            } else {
                // Leave one point for rounded fallback glyph/slot geometry.
                (width - 1.0).max(1.0) / slot_scale
            };
            clicked = ui::steam_text::show_pieces(ui, t, &pieces, size, text_color);
        });
        if let Some(url) = clicked {
            if links::validate_http_url(&url).is_some() {
                links::open_http(&url);
            }
        }
        let id = ui.make_persistent_id(("chat-steam-text", invite_tag(text)));
        return ui.interact(inner.response.rect, id, Sense::click());
    }

    let url_hits: Vec<(std::ops::Range<usize>, String)> = model::chat::find_http_urls(text)
        .into_iter()
        .filter(|(_, u)| links::validate_http_url(u).is_some())
        .collect();

    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = ui.available_width().max(1.0);
    let mut link_spans: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut cursor = 0;

    let plain_fmt = egui::text::TextFormat {
        font_id: w::font(14.0),
        color: text_color,
        ..Default::default()
    };
    let link_fmt = egui::text::TextFormat {
        font_id: w::font(14.0),
        color: t.accent,
        underline: Stroke::new(1.0, t.accent),
        ..Default::default()
    };

    for (range, url) in url_hits {
        if range.start > cursor {
            job.append(&text[cursor..range.start], 0.0, plain_fmt.clone());
        }
        let start = job.text.len();
        job.append(&text[range.clone()], 0.0, link_fmt.clone());
        let end = job.text.len();
        link_spans.push((start..end, url));
        cursor = range.end;
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, plain_fmt);
    }

    // Share a single layout between the selectable label and pointer hit testing.
    let linked = (!link_spans.is_empty()).then(|| ui.painter().layout_job(job.clone()));
    let resp = ui
        .scope(|ui| {
            ui.style_mut().interaction.selectable_labels = true;
            let label = match &linked {
                Some(galley) => egui::Label::new(galley.clone()),
                None => egui::Label::new(job).wrap(),
            };
            ui.add(label.selectable(true))
        })
        .inner;

    if let Some(galley) = linked {
        if let Some(pos) = resp.hover_pos() {
            let hovered_url = message_byte_at(&galley, pos - resp.rect.min).and_then(|byte| {
                link_spans
                    .iter()
                    .find(|(range, _)| range.contains(&byte))
                    .map(|(_, u)| u.clone())
            });
            if let Some(url) = hovered_url {
                let no_drag = ui.input(|i| {
                    match (i.pointer.press_origin(), i.pointer.interact_pos()) {
                        (Some(a), Some(b)) => a.distance(b) <= 4.0,
                        _ => true,
                    }
                });
                let link_resp = resp
                    .clone()
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(&url);
                if no_drag && link_resp.clicked()
                    && let Some(url) = links::validate_http_url(&url)
                {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url.as_str()));
                }
                return link_resp;
            }
        }
    }
    resp
}

/// Add `Copy message`, `Copy link`, and `Open in browser` entries to a context menu.
pub fn context_menu_items(ui: &mut Ui, _t: &Theme, text: &str, media: &[ChatMedia]) {
    let copy_val = copy_text(text, media);
    if !copy_val.is_empty()
        && ui
            .button(format!("{}  {}", icons::COPY, t!("Copy message")))
            .clicked()
    {
        ui.ctx().copy_text(copy_val);
        ui.close();
    }
    let urls = collect_urls(text, media);
    let many = urls.len() > 1;
    for url in urls {
        let suffix = if many {
            format!(" ({})", short_url_label(&url))
        } else {
            String::new()
        };
        if ui
            .button(format!("{}  {}{}", icons::LINK, t!("Copy link"), suffix))
            .clicked()
        {
            ui.ctx().copy_text(url.clone());
            ui.close();
        }
        if ui
            .button(format!("{}  {}{}", icons::EXTERNAL, t!("Open in browser"), suffix))
            .clicked()
        {
            links::open_http(&url);
            ui.close();
        }
    }
}

/// Render inline media previews (trusted images, click-to-load external images,
/// YouTube video cards, and masked `[url=...]` link chips) below message text.
pub(super) fn render_direct_media(ui: &mut Ui, t: &Theme, text: &str, media: &[ChatMedia],
    visit: Option<GroupPreviewVisit>, message: egui::Id)
{
    render_media_with_scope(ui, t, text, media, visit.map(|visit| GroupMediaWitness { visit, message }));
}

pub(super) fn render_group_media(ui: &mut Ui, t: &Theme, text: &str, media: &[ChatMedia],
    visit: Option<GroupPreviewVisit>, message: egui::Id, live: bool) {
    render_media_with_scope(ui, t, text, media, visit.filter(|_| live).map(|visit| GroupMediaWitness { visit, message }));
}

fn render_media_with_scope(ui: &mut Ui, t: &Theme, text: &str, media: &[ChatMedia], group: Option<GroupMediaWitness>) {
    if media.is_empty() {
        return;
    }
    let enabled = inline_enabled(ui.ctx());
    let ppp = ui.ctx().pixels_per_point();

    for m in media {
        if links::validate_http_url(&m.url).is_none() {
            continue;
        }
        match m.kind {
            // Legacy desktop callers lack a preview-policy ticket; retain the model text instead.
            ChatMediaKind::Sticker => {},
            // Older caches may have classified a user-provided sticker URL as
            // an Image. Do not let that stale classification enter HTTP/lightbox.
            ChatMediaKind::Image if model::chat::is_sticker_resource_url(&m.url) => {},
            ChatMediaKind::Image => {
                // No loader, preview or reveal affordance on disabled or
                // unbound visits. Only the existing validated link action.
                if !enabled || group.is_none() {
                    media_link_fallback(ui, t, m);
                    continue;
                }
                let witness = group.expect("checked visit");
                ui.add_space(4.0);
                let revealed_here = present_group_image(ui.ctx(), witness, &m.url);
                if !group_image_current(ui.ctx(), witness, &m.url) { continue; }
                if m.trusted || revealed_here {
                    let width = ui.available_width().clamp(1.0, 320.0);
                    let sized = sized_images::inline_url(&m.url, width, 240.0, ppp);
                    let r = w::picture_fit_width(ui, t, &sized, width, 240.0, IMAGE_PREVIEW_FPS);
                    let clicked = r
                        .clone()
                        .on_hover_cursor(egui::CursorIcon::ZoomIn)
                        .on_hover_text(&m.url)
                        .clicked();
                    if clicked {
                        open_group_lightbox(ui.ctx(), witness, m.url.clone(), m.label.clone());
                    }
                    media_context_menu(r, &m.url);
                } else {
                    let host = model::chat::url_host(&m.url).unwrap_or("external");
                    let card_max_w = ui.available_width().clamp(1.0, 320.0);
                    egui::Frame::new()
                        .fill(t.surface)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_max_width((card_max_w - 22.0).max(1.0));
                            ui.horizontal_top(|ui| {
                                ui.label(w::text(icons::IMAGE, 16.0, t.text_dim));
                                ui.vertical(|ui| {
                                    ui.set_max_width(ui.available_width().max(1.0));
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.add(egui::Label::new(w::text_medium(host, 13.0, t.text)).truncate());
                                    ui.horizontal_wrapped(|ui| {
                                        if w::button(ui, t, None, t!("Load image"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                            if inline_enabled(ui.ctx()) {
                                                reveal_group_image(ui.ctx(), witness, &m.url);
                                            }
                                        }
                                        if w::button(ui, t, Some(icons::EXTERNAL), t!("Open in browser"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                            links::open_http(&m.url);
                                        }
                                    });
                                });
                            });
                        });
                }
            }
            ChatMediaKind::Video => {
                // Preserve the original supported video host/ID admission.
                let Some(video_id) = model::chat::youtube_id_from_url(&m.url) else { continue };
                if links::valid_youtube_id(&video_id).is_none() { continue; }
                if !enabled || group.is_none() {
                    media_link_fallback(ui, t, m);
                    continue;
                }
                let witness = group.expect("checked visit");
                present_group_image(ui.ctx(), witness, &m.url);
                if !group_image_current(ui.ctx(), witness, &m.url) { continue; }
                if let Some(id) = model::chat::youtube_id_from_url(&m.url) {
                    if links::valid_youtube_id(&id).is_some() {
                        ui.add_space(4.0);
                        let thumb = format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg");
                        let wdt = ui.available_width().min(320.0);
                        let hgt = (wdt * 9.0 / 16.0).round();
                        let (rect, resp) = ui.allocate_exact_size(vec2(wdt, hgt), Sense::click());
                        w::image_or_skeleton(ui, t, rect, &thumb, t.corner_small());
                        let hover = resp.hovered();
                        ui.painter().circle_filled(
                            rect.center(),
                            22.0,
                            if hover { t.accent } else { Color32::from_black_alpha(180) },
                        );
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            icons::PLAY,
                            w::font(18.0),
                            Color32::WHITE,
                        );
                        if resp
                            .clone()
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(&m.url)
                            .clicked()
                        {
                            links::open_youtube(&id);
                        }
                        media_context_menu(resp, &m.url);
                    }
                }
            }
            ChatMediaKind::Link => {
                if let Some(label) = m.label.as_deref().map(clean_inline_label).filter(|l| !l.is_empty()) {
                    if !text.contains(&m.url) {
                        ui.add_space(3.0);
                        let chip = ui
                            .add(
                                egui::Button::new(w::text(format!("{}  {label}", icons::LINK), 12.5, t.accent))
                                    .fill(t.surface)
                                    .stroke(Stroke::new(1.0, t.border))
                                    .corner_radius(t.corner_small()),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(&m.url);
                        if chip.clicked() {
                            if let Some(url) = links::validate_http_url(&m.url) {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(url.as_str()));
                            }
                        }
                        media_context_menu(chip, &m.url);
                    }
                }
            }
        }
    }
}

fn media_link_fallback(ui: &mut Ui, t: &Theme, media: &ChatMedia) {
    if links::validate_http_url(&media.url).is_none() { return; }
    ui.add_space(3.0);
    let label = media.label.as_deref().map(clean_inline_label)
        .filter(|s| !s.is_empty()).unwrap_or_else(|| short_url_label(&media.url));
    ui.horizontal_wrapped(|ui| {
        let response = ui.add(egui::Label::new(w::text(format!("{}  {label}", icons::LINK), 12.5, t.accent))
            .wrap().sense(Sense::click()))
            .on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&media.url);
        if response.clicked() {
            if media.kind == ChatMediaKind::Video
                && let Some(id) = model::chat::youtube_id_from_url(&media.url)
                && links::valid_youtube_id(&id).is_some() {
                links::open_youtube(&id);
            } else {
                links::open_http(&media.url);
            }
        }
        media_context_menu(response, &media.url);
    });
}

pub(super) fn lightbox_open(ctx: &egui::Context) -> bool {
    if !inline_enabled(ctx) { return false; }
    let id = lightbox_id(ctx.viewport_id());
    ctx.data(|d| d.get_temp::<Option<ChatLightbox>>(id)).flatten()
        .is_some_and(|lb| lb.group.is_none_or(|witness| group_image_current(ctx, witness, &lb.url)))
}

fn lightbox_card_size(screen: egui::Vec2) -> egui::Vec2 {
    let margin_x = if screen.x < 520.0 { 24.0 } else { 64.0 };
    let margin_y = if screen.y < 360.0 { 24.0 } else { 64.0 };
    let card_w = (screen.x - margin_x).min(1100.0).max(screen.x.min(280.0)).max(1.0);
    let card_h = (screen.y - margin_y).min(860.0).max(screen.y.min(220.0)).max(1.0);
    vec2(card_w, card_h)
}

/// Render the active chat image lightbox, if one was opened in this viewport context.
pub fn show_lightbox(ctx: &egui::Context, t: &Theme) {
    let id = lightbox_id(ctx.viewport_id());
    if !inline_enabled(ctx) {
        let had = ctx.data_mut(|d| {
            let had = d.get_temp::<Option<ChatLightbox>>(id).flatten().is_some();
            d.remove::<Option<ChatLightbox>>(id);
            had
        });
        if had {
            ctx.request_repaint();
        }
        return;
    }
    let Some(lb) = ctx
        .data(|d| d.get_temp::<Option<ChatLightbox>>(id))
        .flatten()
    else {
        return;
    };
    if lb.group.is_some_and(|witness| !group_image_current(ctx, witness, &lb.url)) {
        // The prior view was left, the room was revoked, or the source
        // message is gone. Never paint/fetch/copy/open its stale preview.
        close_lightbox(ctx, id);
        return;
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
        || links::validate_http_url(&lb.url).is_none()
    {
        close_lightbox(ctx, id);
        return;
    }

    let screen = ctx.content_rect();
    let mut close = false;
    egui::Area::new(id.with("area"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let bg = ui.allocate_rect(screen, Sense::click());
            ui.painter()
                .rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(210));

            let card_size = lightbox_card_size(screen.size());
            let card_rect = Rect::from_center_size(screen.center(), card_size);
            let card_resp = ui
                .scope_builder(egui::UiBuilder::new().max_rect(card_rect), |ui| {
                    egui::Frame::new()
                        .fill(t.chrome)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(t.corner())
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            let inner_w = (card_size.x - 30.0).max(1.0);
                            ui.set_width(inner_w);
                            let draw_title = |ui: &mut Ui| {
                                let title = match lb.label.as_deref().map(clean_inline_label).filter(|s| !s.is_empty()) {
                                    Some(label) => w::text_semibold(label, 14.0, t.text),
                                    None => w::text_medium(short_url_label(&lb.url), 13.5, t.text_dim),
                                };
                                ui.add(egui::Label::new(title).truncate());
                            };
                            let mut actions = |ui: &mut Ui| {
                                if w::button(ui, t, Some(icons::X), t!("Close"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                    close = true;
                                }
                                if w::button(ui, t, Some(icons::COPY), t!("Copy link"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                    ui.ctx().copy_text(lb.url.clone());
                                }
                                if w::button(ui, t, Some(icons::EXTERNAL), t!("Open in browser"), w::Kind::Primary, w::Size::Sm).clicked() {
                                    links::open_http(&lb.url);
                                }
                            };
                            if inner_w < 540.0 {
                                draw_title(ui);
                                ui.horizontal_wrapped(actions);
                            } else {
                                ui.horizontal(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        actions(ui);
                                        ui.with_layout(Layout::left_to_right(Align::Center), draw_title);
                                    });
                                });
                            }
                            ui.add_space(10.0);
                            let img_h = (card_rect.bottom() - 15.0 - ui.cursor().top()).max(1.0);
                            let avail = vec2(ui.available_width().max(1.0), img_h);
                            let (img_rect, _) = ui.allocate_exact_size(avail, Sense::hover());
                            if !w::paint_contain_animated(ui, img_rect, &lb.url, Align2::CENTER_CENTER, IMAGE_PREVIEW_FPS) {
                                if lightbox_image_failed(ui, &lb.url) {
                                    if avail.x >= 48.0 && avail.y >= 32.0 {
                                        w::placeholder(ui, t, img_rect, t!("Image unavailable"), t.corner_small());
                                    }
                                } else if avail.x >= 32.0 && avail.y >= 32.0 {
                                    ui.put(
                                        Rect::from_center_size(img_rect.center(), vec2(32.0, 32.0)),
                                        egui::Spinner::new().size(28.0).color(t.accent),
                                    );
                                }
                            }
                        });
                })
                .response;

            if bg.clicked() && !card_resp.contains_pointer() {
                close = true;
            }
        });

    if close {
        close_lightbox(ctx, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_preview_stays_in_its_viewport_and_clears_on_account_change() {
        let ctx = egui::Context::default();
        let root = lightbox_id(egui::ViewportId::ROOT);
        let friends = lightbox_id(egui::ViewportId::from_hash_of("friends-window"));
        let sample = ChatLightbox { url: "fixture".into(), label: None, group: None };
        ctx.data_mut(|d| d.insert_temp(friends, Some(sample.clone())));
        assert!(ctx.data(|d| d.get_temp::<Option<ChatLightbox>>(root)).is_none());
        ctx.data_mut(|d| d.insert_temp(root, Some(sample)));
        clear_account_ui(&ctx);
        for id in [root, friends] {
            assert!(ctx.data(|d| d.get_temp::<Option<ChatLightbox>>(id)).is_none());
        }
    }

    #[test]
    fn w52_access_chat_group_preview_reveal_is_exact_room_visit_message_and_current_paint() {
        let scope = GroupPreviewScope { owner: 7, login: 9, group: 42, room: 2, viewport: egui::ViewportId::ROOT };
        let mut state = GroupPreviewState::default();
        let first = state.observe(Some(scope), 1, 1).unwrap();
        let a = egui::Id::new("fixture-a");
        let b = egui::Id::new("fixture-b");
        let url = "https://example.invalid/synthetic.png";
        let witness = GroupMediaWitness { visit: first, message: a };
        state.presented.insert((a, url.into()));
        state.revealed.insert((a, url.into()));
        assert!(state.current(witness, (1,1), url));
        assert!(!state.current(GroupMediaWitness { message: b, ..witness }, (1,1), url));
        assert!(!state.revealed.contains(&(b,url.into())));
        assert_eq!(state.observe(Some(scope), 1, 2), Some(first));
        assert!(!state.current(witness, (1,2), url));
        // Deleted or absent source is not presented in the new pass.
        assert_eq!(state.observe(Some(scope), 2, 3), Some(first));
        assert!(!state.current(witness, (2,3), url));
        let changed = state.observe(Some(GroupPreviewScope {room: 3, ..scope}), 2, 4).unwrap();
        assert_ne!(changed, first);
        assert!(state.revealed.is_empty());
        assert!(!state.current(witness, (2,4), url));
        let reopened = state.observe(Some(scope), 4, 5).unwrap();
        assert_ne!(reopened, first);
        assert!(state.revealed.is_empty());
        assert!(state.observe(None, 4, 6).is_none());
        assert!(!state.current(witness, (4,6), url));
    }

    #[test]
    fn w52_access_chat_leaving_group_closes_scoped_lightbox_before_any_media_draw() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let t = Theme::default();
        let scope = GroupPreviewScope {owner: 7, login: 9, group: 42, room: 2, viewport: egui::ViewportId::ROOT};
        let url = "https://example.invalid/group-fixture.png";
        let mut out = ctx.run_ui(Default::default(), |ui| {
            sync_inline_policy(ui.ctx(), crate::app::Prefs::default().chat_inline_policy());
            let visit = observe_group_preview(ui.ctx(), Some(scope)).unwrap();
            let witness = GroupMediaWitness {visit, message: egui::Id::new("fixture-msg")};
            assert!(!present_group_image(ui.ctx(), witness, url));
            reveal_group_image(ui.ctx(), witness, url);
            assert!(present_group_image(ui.ctx(), witness, url));
            open_group_lightbox(ui.ctx(), witness, url.into(), None);
            assert!(lightbox_open(ui.ctx()));
            // No lightbox paint or network: only state/receipt setup.
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            // The group view did not repaint. The actual lightbox entry
            // must retire before it can request any image or link action.
            show_lightbox(ui.ctx(), &t);
            assert!(!lightbox_open(ui.ctx()));
            assert!(ui.ctx().data(|d| d.get_temp::<Option<ChatLightbox>>(lightbox_id(ui.ctx().viewport_id()))).is_none());
        });
        textures.finish(&mut out);
    }

    #[derive(Default)]
    struct InlineLoadWitness {
        bytes: std::sync::atomic::AtomicUsize,
        image: std::sync::atomic::AtomicUsize,
        texture: std::sync::atomic::AtomicUsize,
    }
    impl InlineLoadWitness {
        fn counts(&self) -> [usize; 3] {
            use std::sync::atomic::Ordering::Relaxed;
            [self.bytes.load(Relaxed), self.image.load(Relaxed), self.texture.load(Relaxed)]
        }
    }
    impl egui::load::BytesLoader for InlineLoadWitness {
        fn id(&self) -> &str { "w52-chat-inline-fixture-bytes" }
        fn load(&self, _: &egui::Context, _: &str) -> egui::load::BytesLoadResult {
            self.bytes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err(egui::load::LoadError::NotSupported)
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }
    impl egui::load::ImageLoader for InlineLoadWitness {
        fn id(&self) -> &str { "w52-chat-inline-fixture-image" }
        fn load(&self, _: &egui::Context, _: &str, _: egui::load::SizeHint) -> egui::load::ImageLoadResult {
            self.image.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(egui::load::ImagePoll::Pending { size: None })
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }
    impl egui::load::TextureLoader for InlineLoadWitness {
        fn id(&self) -> &str { "w52-chat-inline-fixture-texture" }
        fn load(&self, _: &egui::Context, _: &str, _: egui::TextureOptions,
            _: egui::load::SizeHint) -> egui::load::TextureLoadResult {
            self.texture.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(egui::load::TexturePoll::Pending { size: None })
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    #[test]
    fn w52_chat_inline_preference_defaults_and_persists_without_runtime_receipts() {
        let mut prefs: crate::app::Prefs = serde_json::from_str("{}").unwrap();
        let original = prefs.chat_inline_policy();
        assert!(original.enabled);
        assert!(prefs.set_chat_inline_policy(original, false));
        let encoded = serde_json::to_value(&prefs).unwrap();
        assert_eq!(encoded.get("chat_disable_inline_media").and_then(|v| v.as_bool()), Some(true));
        assert!(encoded.get("chat_inline_policy_revision").is_none());
        let restored: crate::app::Prefs = serde_json::from_value(encoded).unwrap();
        assert!(!restored.chat_inline_policy().enabled);
        assert_eq!(restored.chat_inline_policy().revision, original.revision);
    }

    #[test]
    fn w52_chat_inline_policy_stops_loaders_and_retires_hidden_context_consent() {
        let mut prefs = crate::app::Prefs::default();
        let first = prefs.chat_inline_policy();
        assert!(first.enabled);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let hidden = egui::Context::default();
        let mut hidden_textures = crate::test_textures::FrameTextures::default();
        let loader = std::sync::Arc::new(InlineLoadWitness::default());
        for c in [&ctx, &hidden] {
            c.add_bytes_loader(loader.clone());
            c.add_image_loader(loader.clone());
            c.add_texture_loader(loader.clone());
            sync_inline_policy(c, first);
        }
        let t = Theme::default();
        let image = ChatMedia { kind: ChatMediaKind::Image,
            url: "https://example.invalid/offline-fixture.png".into(), label: Some("Synthetic long media label 中文".repeat(5)), trusted: false };
        let trusted = ChatMedia { trusted: true, ..image.clone() };
        let video = ChatMedia { kind: ChatMediaKind::Video,
            url: "https://youtu.be/aaaaaaaaaaa".into(), label: None, trusted: true };
        let message = egui::Id::new("synthetic-msg");
        let mut old = None;
        for (c, cache) in [(&ctx, &mut textures), (&hidden, &mut hidden_textures)] {
            let mut out = c.run_ui(Default::default(), |ui| {
                if ui.ctx().current_pass_index() != 0 { return; }
                let visit = observe_direct_preview(ui.ctx(), 7, 9, 42, true).unwrap();
                let witness = GroupMediaWitness { visit, message };
                assert!(!present_group_image(ui.ctx(), witness, &image.url));
                let before = loader.counts();
                render_direct_media(ui, &t, "", std::slice::from_ref(&image), Some(visit), message);
                assert_eq!(loader.counts(), before); // no prior untrusted consent
                reveal_group_image(ui.ctx(), witness, &image.url);
                assert!(present_group_image(ui.ctx(), witness, &image.url));
                open_group_lightbox(ui.ctx(), witness, image.url.clone(), None);
                assert!(lightbox_open(ui.ctx()));
                if std::ptr::eq(c, &ctx) { old = Some(witness); }
            });
            cache.finish(&mut out);
        }
        let before = loader.counts();
        assert!(prefs.set_chat_inline_policy(first, false));
        let disabled = prefs.chat_inline_policy();
        assert!(!disabled.enabled);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            sync_inline_policy(ui.ctx(), disabled);
            let visit = observe_direct_preview(ui.ctx(), 7, 9, 42, true).unwrap();
            render_direct_media(ui, &t, "", &[trusted.clone(), image.clone(), video.clone()], Some(visit), message);
            assert!(!lightbox_open(ui.ctx()));
            show_lightbox(ui.ctx(), &t);
            assert!(!group_image_current(ui.ctx(), old.unwrap(), &image.url));
        });
        textures.finish(&mut out);
        assert_eq!(loader.counts(), before);
        assert!(prefs.set_chat_inline_policy(disabled, true));
        let reopened = prefs.chat_inline_policy();
        assert_ne!(first, reopened);
        assert!(!prefs.set_chat_inline_policy(first, false)); // stale setting receipt
        for (c, cache) in [(&ctx, &mut textures), (&hidden, &mut hidden_textures)] {
            let mut out = c.run_ui(Default::default(), |ui| {
                if ui.ctx().current_pass_index() != 0 { return; }
                // Hidden context never observed the disabled frame.
                sync_inline_policy(ui.ctx(), reopened);
                let visit = observe_direct_preview(ui.ctx(), 7, 9, 42, true).unwrap();
                let witness = GroupMediaWitness { visit, message };
                assert!(!lightbox_open(ui.ctx()));
                assert!(!present_group_image(ui.ctx(), witness, &image.url));
                render_direct_media(ui, &t, "", std::slice::from_ref(&image), Some(visit), message);
                assert_eq!(loader.counts(), before);
                reveal_group_image(ui.ctx(), witness, &image.url);
                assert!(present_group_image(ui.ctx(), witness, &image.url));
                let changed = observe_direct_preview(ui.ctx(), 7, 9, 43, true).unwrap();
                assert_ne!(visit, changed);
                assert!(!group_image_current(ui.ctx(), witness, &image.url));
                assert!(!present_group_image(ui.ctx(), GroupMediaWitness {visit: changed, message}, &image.url));
                assert!(observe_direct_preview(ui.ctx(), 7, 9, 43, false).is_none());
            });
            cache.finish(&mut out);
        }
        assert_eq!(loader.counts(), before);
        // A fresh trusted image and supported video can still request via
        // the original renderer; this is an offline synthetic loader only.
        let mut out = ctx.run_ui(Default::default(), |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            let scope = GroupPreviewScope { owner:7, login:9, group:42, room:2, viewport:ui.ctx().viewport_id() };
            let visit = observe_group_preview(ui.ctx(), Some(scope)).unwrap();
            render_group_media(ui, &t, "", &[trusted.clone(), video.clone()], Some(visit), message, true);
            assert!(loader.counts()[0] > before[0] || loader.counts()[2] > before[2]);
            let calls = loader.counts();
            render_group_media(ui, &t, "", &[trusted.clone(), video.clone()], None, message, false);
            assert_eq!(loader.counts(), calls);
            observe_group_preview(ui.ctx(), None);
            assert!(!group_image_current(ui.ctx(), GroupMediaWitness {visit, message}, &image.url));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn multiline_link_hit_uses_glyphs_not_the_nearest_caret() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let prefix = "中文🙂\n]";
            let text = format!("{prefix}https://example.invalid/x");
            let galley = ui.painter().layout_job(egui::text::LayoutJob::simple(
                text.clone(), egui::FontId::proportional(14.0), Color32::WHITE, 700.0,
            ));
            let row = galley.rows.last().unwrap();
            let y = row.rect().center().y;
            let right_half = |index: usize| {
                let glyph = &row.glyphs[index];
                vec2(row.pos.x + glyph.pos.x + glyph.advance_width * 0.75, y)
            };
            assert_eq!(message_byte_at(&galley, right_half(0)), Some(prefix.len() - 1));
            assert_eq!(message_byte_at(&galley, right_half(row.glyphs.len() - 1)), Some(text.len() - 1));
            assert_eq!(message_byte_at(&galley, vec2(row.rect().right() + 20.0, y)), None);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn group_card_keeps_prose_without_repeating_launch_links() {
        let text = "🙂\nsteam://run/9//+connect_lobby%207 后见 steam://run/9\n再见";
        assert_eq!(replace_game_links(text, "").as_deref(), Some("🙂\n 后见 \n再见"));
        assert_eq!(replace_game_links(text, "卡片").as_deref(), Some("🙂\n卡片 后见 \n再见"));
        assert_eq!(replace_game_links("普通消息", ""), None);
    }

    #[test]
    fn escape_closes_only_the_chat_preview_before_overlay_exit() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        for open in [true, false] {
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::Escape, physical_key: None, pressed: true,
                    repeat: false, modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                if ui.ctx().current_pass_index() != 0 { return; }
                sync_inline_policy(ui.ctx(), crate::app::Prefs::default().chat_inline_policy());
                if open { open_lightbox(ui.ctx(), "fixture".into(), None); }
                show_lightbox(ui.ctx(), &theme);
                assert!(!lightbox_open(ui.ctx()));
                assert_eq!(ui.input(|i| i.key_pressed(Key::Escape)), !open);
            });
            textures.finish(&mut out);
        }
    }

    fn collect_shape_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, Rect)> {
        let mut found = Vec::new();
        let mut stack: Vec<&egui::Shape> = shapes.iter().map(|s| &s.shape).collect();
        while let Some(shape) = stack.pop() {
            match shape {
                egui::Shape::Text(text) => {
                    found.push((
                        text.galley.job.text.clone(),
                        Rect::from_min_size(text.pos, text.galley.size()),
                    ));
                }
                egui::Shape::Vec(children) => stack.extend(children.iter()),
                _ => {}
            }
        }
        found
    }

    struct LightboxOutcomeLoader {
        fail_url: &'static str,
        pending_url: &'static str,
    }

    impl egui::load::BytesLoader for LightboxOutcomeLoader {
        fn id(&self) -> &str { "m29yg-lightbox-outcome-bytes" }
        fn load(&self, _: &egui::Context, uri: &str) -> egui::load::BytesLoadResult {
            if uri == self.fail_url {
                Err(egui::load::LoadError::Loading("HTTP 404".into()))
            } else if uri == self.pending_url {
                Ok(egui::load::BytesPoll::Pending { size: None })
            } else {
                Err(egui::load::LoadError::NotSupported)
            }
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    impl egui::load::TextureLoader for LightboxOutcomeLoader {
        fn id(&self) -> &str { "m29yg-lightbox-outcome-texture" }
        fn load(
            &self,
            _: &egui::Context,
            uri: &str,
            _: egui::TextureOptions,
            _: egui::load::SizeHint,
        ) -> egui::load::TextureLoadResult {
            let base = w::parse_sized(uri).map_or(uri, |(url, ..)| url);
            if base == self.fail_url {
                Err(egui::load::LoadError::Loading("HTTP 404".into()))
            } else if base == self.pending_url {
                Ok(egui::load::TexturePoll::Pending { size: None })
            } else {
                Err(egui::load::LoadError::NotSupported)
            }
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    #[test]
    fn m29yg_lightbox_close_button_and_backdrop_request_repaint() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        for via_button in [true, false] {
            let ctx = egui::Context::default();
            let loader = std::sync::Arc::new(LightboxOutcomeLoader {
                fail_url: "https://example.invalid/m29yg-close-settled.png",
                pending_url: "https://example.invalid/m29yg-close-unused.png",
            });
            ctx.add_bytes_loader(loader.clone());
            ctx.add_texture_loader(loader);
            sync_inline_policy(&ctx, crate::app::Prefs::default().chat_inline_policy());
            open_lightbox(&ctx, "https://example.invalid/m29yg-close-settled.png".into(), None);

            // Settle initial layout passes so repaint_delay is no longer zero before clicking.
            let mut close_center = None;
            let mut settled = false;
            for step in 0..5 {
                let raw = egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(step as f64 * 0.1),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| show_lightbox(ui.ctx(), &theme));
                crate::test_textures::finish_frame(&ctx, &mut out);
                let texts = collect_shape_texts(&out.shapes);
                close_center = texts
                    .iter()
                    .find(|(text, _)| text.contains(t!("Close")))
                    .map(|(_, rect)| rect.center());
                let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
                if delay == std::time::Duration::MAX {
                    settled = true;
                    break;
                }
            }
            assert!(settled, "failed-image lightbox must settle before click");
            assert!(lightbox_open(&ctx));

            let click_pos = if via_button {
                close_center.expect("Close button label painted")
            } else {
                egui::pos2(8.0, 8.0)
            };

            let mut press_out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0),
                    events: vec![
                        egui::Event::PointerMoved(click_pos),
                        egui::Event::PointerButton {
                            pos: click_pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |ui| show_lightbox(ui.ctx(), &theme),
            );
            crate::test_textures::finish_frame(&ctx, &mut press_out);

            let mut release_out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.1),
                    events: vec![
                        egui::Event::PointerMoved(click_pos),
                        egui::Event::PointerButton {
                            pos: click_pos,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |ui| show_lightbox(ui.ctx(), &theme),
            );
            crate::test_textures::finish_frame(&ctx, &mut release_out);
            let close_delay = release_out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;

            assert!(!lightbox_open(&ctx));
            assert!(
                close_delay.is_zero(),
                "closing lightbox (via_button={via_button}) must request immediate repaint"
            );

            // The scheduled follow-up frame must render without the lightbox.
            let mut cleared_out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.2),
                    ..Default::default()
                },
                |ui| show_lightbox(ui.ctx(), &theme),
            );
            crate::test_textures::finish_frame(&ctx, &mut cleared_out);
            let texts_after = collect_shape_texts(&cleared_out.shapes);
            assert!(texts_after.is_empty());
        }
    }

    #[test]
    fn m29yg_lightbox_failed_image_stops_spinner_and_keeps_actions() {
        const FAIL_URL: &str = "https://example.invalid/m29yg-failed-preview.png";
        const PENDING_URL: &str = "https://example.invalid/m29yg-pending-preview.png";
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        let loader = std::sync::Arc::new(LightboxOutcomeLoader {
            fail_url: FAIL_URL,
            pending_url: PENDING_URL,
        });

        // Permanent failure must show localized placeholder, preserve actions,
        // and converge to finite idle frames without Spinner repaints.
        let fail_ctx = egui::Context::default();
        fail_ctx.add_bytes_loader(loader.clone());
        fail_ctx.add_texture_loader(loader.clone());
        sync_inline_policy(&fail_ctx, crate::app::Prefs::default().chat_inline_policy());
        open_lightbox(&fail_ctx, FAIL_URL.into(), None);

        let mut last_delay = std::time::Duration::ZERO;
        let mut last_texts = Vec::new();
        for step in 0..5 {
            let mut out = fail_ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(step as f64 * 0.1),
                    ..Default::default()
                },
                |ui| show_lightbox(ui.ctx(), &theme),
            );
            crate::test_textures::finish_frame(&fail_ctx, &mut out);
            last_delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            last_texts = collect_shape_texts(&out.shapes);
            if last_delay == std::time::Duration::MAX {
                break;
            }
        }
        assert_eq!(
            last_delay,
            std::time::Duration::MAX,
            "failed lightbox image must not keep Spinner repainting"
        );
        assert!(last_texts.iter().any(|(s, _)| s.contains(t!("Image unavailable"))));
        assert!(last_texts.iter().any(|(s, _)| s.contains(t!("Close"))));
        assert!(last_texts.iter().any(|(s, _)| s.contains(t!("Copy link"))));
        assert!(last_texts.iter().any(|(s, _)| s.contains(t!("Open in browser"))));

        // Pending image still animates the loading Spinner without failure text.
        let pending_ctx = egui::Context::default();
        pending_ctx.add_bytes_loader(loader.clone());
        pending_ctx.add_texture_loader(loader);
        sync_inline_policy(&pending_ctx, crate::app::Prefs::default().chat_inline_policy());
        open_lightbox(&pending_ctx, PENDING_URL.into(), None);
        let mut pending_out = pending_ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.1),
                ..Default::default()
            },
            |ui| show_lightbox(ui.ctx(), &theme),
        );
        crate::test_textures::finish_frame(&pending_ctx, &mut pending_out);
        let pending_delay = pending_out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        let pending_texts = collect_shape_texts(&pending_out.shapes);
        assert!(pending_delay.is_zero(), "pending lightbox image should animate Spinner");
        assert!(!pending_texts.iter().any(|(s, _)| s.contains(t!("Image unavailable"))));
    }

    #[test]
    fn m29yg_clear_account_ui_clears_image_review_error_across_viewports() {
        let ctx = egui::Context::default();
        let root_err = image_review_error_id(egui::ViewportId::ROOT);
        let friends_err = image_review_error_id(egui::ViewportId::from_hash_of("friends-window"));
        let current = egui::ViewportId::from_hash_of("m29yg-detached-chat");
        let current_err = image_review_error_id(current);
        let unrelated = egui::Id::unique("m29yg-unrelated-temp-id");
        let sample = egui::Id::new("synthetic-attachment");
        ctx.data_mut(|d| {
            d.insert_temp(root_err, sample);
            d.insert_temp(friends_err, sample);
            d.insert_temp(current_err, sample);
            d.insert_temp(unrelated, sample);
        });
        let mut input = egui::RawInput { viewport_id: current, ..Default::default() };
        input.viewports.entry(current).or_default().parent = Some(egui::ViewportId::ROOT);
        let mut out = ctx.run_ui(input, |ui| {
            assert_eq!(ui.ctx().viewport_id(), current);
            clear_account_ui(ui.ctx());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(ctx.data(|d| d.get_temp::<egui::Id>(root_err)).is_none());
        assert!(ctx.data(|d| d.get_temp::<egui::Id>(friends_err)).is_none());
        assert!(ctx.data(|d| d.get_temp::<egui::Id>(current_err)).is_none());
        assert_eq!(ctx.data(|d| d.get_temp::<egui::Id>(unrelated)), Some(sample));
    }

    #[test]
    fn chat_message_and_preview_keep_complete_media_boundaries() {
        use ui::steam_text::Piece;
        let pieces = chat_pieces("hiːportal2ː中文:happy:❤️‍🔥🙂‍↔️!");
        let names: Vec<_> = pieces.iter().filter_map(|p| match p { Piece::Emoticon(n, _) => Some(n.as_str()), _ => None }).collect();
        let glyphs: Vec<_> = pieces.iter().filter_map(|p| match p { Piece::Emoji(_, g, _) => Some(g.as_str()), _ => None }).collect();
        assert_eq!(names, ["portal2", "happy"]);
        assert_eq!(glyphs, ["❤️‍🔥", "🙂‍↔️"]);
        assert!(chat_pieces("http://example.test/aːportal2ː").iter().all(|p| !matches!(p, Piece::Emoticon(..))));
        let prefix = "x".repeat(35);
        assert_eq!(short_url_label(&format!("{prefix}🙂‍↔️end")), format!("{prefix}…"));
    }

    #[test]
    fn copy_and_preview_fall_back_to_media() {
        let img = ChatMedia {
            kind: ChatMediaKind::Image,
            url: "https://images.steamusercontent.com/ugc/1/shot.png".into(),
            label: None,
            trusted: true,
        };
        assert_eq!(copy_text("hello", std::slice::from_ref(&img)), "hello");
        assert_eq!(
            copy_text("", std::slice::from_ref(&img)),
            "https://images.steamusercontent.com/ugc/1/shot.png"
        );
        assert_eq!(toast_preview("", &[img]), "[Image]");
    }

    #[test]
    fn collect_urls_deduplicates_and_filters_schemes() {
        let text = "check https://store.steampowered.com/app/620 and javascript:alert(1)";
        let media = vec![
            ChatMedia {
                kind: ChatMediaKind::Link,
                url: "https://store.steampowered.com/app/620".into(),
                label: Some("Portal 2".into()),
                trusted: false,
            },
            ChatMedia {
                kind: ChatMediaKind::Image,
                url: "file:///etc/passwd".into(),
                label: None,
                trusted: false,
            },
            ChatMedia {
                kind: ChatMediaKind::Video,
                url: "https://youtu.be/dQw4w9WgXcQ".into(),
                label: None,
                trusted: true,
            },
        ];
        assert_eq!(
            collect_urls(text, &media),
            vec![
                "https://store.steampowered.com/app/620".to_string(),
                "https://youtu.be/dQw4w9WgXcQ".to_string(),
            ]
        );
    }

    #[test]
    fn chat_render_draws_selectable_links_and_lightbox() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let t = Theme::default();
        let media = vec![ChatMedia {
            kind: ChatMediaKind::Link,
            url: "https://store.steampowered.com/app/620".into(),
            label: Some("Store page".into()),
            trusted: true,
        }];
        sync_inline_policy(&ctx, crate::app::Prefs::default().chat_inline_policy());
        open_lightbox(&ctx, "https://images.steamusercontent.com/ugc/1/shot.png".into(), None);
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let r = render_message_text(ui, &t, "see https://example.com/a for info", &media, t.text);
            r.context_menu(|ui| context_menu_items(ui, &t, "see https://example.com/a for info", &media));
            let emo = render_message_text(ui, &t, "你好:steamhappy::steamsad: test https://example.com/b", &[], t.text);
            assert!(emo.rect.width() > 0.0 && emo.rect.height() > 0.0);
            render_direct_media(ui, &t, "see https://example.com/a for info", &media,
                None, egui::Id::new("fixture-link"));
            show_lightbox(ui.ctx(), &t);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m46v_narrow_chat_scroll_keeps_inline_media_and_wrapped_text_inside() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let url = format!("https://example.invalid/{}", "abcd".repeat(40));
        let mixed = format!("first line\n:synthetic_smile: {url}\nlast line");
        // Mimic a narrow chat column behind the direct/group avatar gutter.
        // No loader is installed: all inline media enters its offline fallback.
        for body_width in [24.0, 31.0, 48.0, 112.0, 16.0] {
            for text in [":synthetic_smile:", "\u{1f3ae}\u{1f60a}", mixed.as_str()] {
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(44.0 + body_width, 1600.0),
                    )),
                    ..Default::default()
                };
                let mut bounds = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                            .show(ui, |ui| {
                                egui::Frame::new().inner_margin(egui::Margin {
                                    left: 44, ..egui::Margin::ZERO
                                }).show(ui, |ui| {
                                    let row = render_message_text(ui, &theme, text, &[], Color32::WHITE);
                                    bounds = Some((row.rect, ui.clip_rect()));
                                });
                            });
                    });
                });
                textures.finish(&mut out);
                let (row, clip) = bounds.unwrap();
                assert!(row.is_positive() && row.right() <= clip.right() + 0.5,
                    "chat row overflow at {body_width} pt: row={row:?} clip={clip:?}");
                if text == mixed {
                    let painted = collect_shape_texts(&out.shapes);
                    let first = painted.iter().find(|(s, _)| s == "first line").unwrap().1;
                    let link = painted.iter().find(|(s, _)| s == &url).unwrap().1;
                    let last = painted.iter().find(|(s, _)| s == "last line").unwrap().1;
                    assert!(first.top() < link.top() && link.bottom() <= last.top());
                    assert!(link.height() > first.height() && link.right() <= clip.right() + 0.5);
                } else if body_width >= 72.0 || (body_width >= 48.0 && text.starts_with(':')) {
                    assert!((row.height() - 36.0).abs() <= 0.5);
                }
            }
        }
    }


    #[test]
    fn compact_chat_preview_keeps_clipboard_and_invites_separate() {
        let original = "  你好\r\n\tHello\u{feff}\0  👋  ";
        assert_eq!(toast_preview(original, &[]), "你好 Hello 👋");
        assert_eq!(copy_text(original, &[]), original);
        let invite = "出发 steam://run/7//+connect;参数,more 晚安";
        assert_eq!(replace_game_links(invite, "卡片").as_deref(), Some("出发 卡片 晚安"));
    }

    #[test]
    fn compact_chat_image_card_fits_viewport() {
        for screen in [vec2(230.0, 170.0), vec2(384.0, 260.0), vec2(1920.0, 1080.0)] {
            let card = lightbox_card_size(screen);
            assert!(card.x > 0.0 && card.y > 0.0 && card.x <= screen.x && card.y <= screen.y);
        }
        assert_eq!(lightbox_card_size(vec2(800.0, 600.0)), vec2(736.0, 536.0));
    }
}
