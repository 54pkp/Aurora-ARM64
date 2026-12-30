//! Paint-only native status comments. All data/requests belong to the reader.
use crate::bigpicture::{BigPicture, Frame, focus::Place, paint};
use client::feed::FriendThreadComment;
use egui::{Color32, CornerRadius, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use ui::widgets as w;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum Stage {
    Initial, LoadingFirst, LoadingOlder, Ready, Empty, Filtered, Unknown, Error, Unavailable, Changed, Limit,
    OlderTimeout,
}

impl Stage {
    pub(in crate::bigpicture) fn retryable(self) -> bool {
        matches!(self, Self::Unknown | Self::Error | Self::Changed | Self::OlderTimeout)
    }

    pub(in crate::bigpicture) fn retries_older(self) -> bool { self == Self::OlderTimeout }

    pub(in crate::bigpicture) fn retains_on_older_timeout(
        self, has_cursor: bool, previous_access_current: bool,
    ) -> bool {
        self == Self::LoadingOlder && has_cursor && previous_access_current
    }

    pub(in crate::bigpicture) fn has_verified_content(self) -> bool {
        matches!(self, Self::Ready | Self::Empty | Self::Filtered | Self::Limit
            | Self::LoadingOlder | Self::OlderTimeout)
    }

    fn notice(self) -> Option<String> {
        Some(match self {
            Self::Initial | Self::LoadingFirst => t!("Loading…").into(),
            Self::LoadingOlder => i18n::tr_dyn("Loading older comments…"),
            Self::Empty => i18n::tr_dyn("No comments"),
            Self::Filtered => i18n::tr_dyn("No comments are visible on this page."),
            Self::Unknown => i18n::tr_dyn("Comment access or status could not be verified."),
            Self::Error => i18n::tr_dyn("Could not load comments."),
            Self::OlderTimeout => i18n::tr_dyn("Could not load older comments. Previously loaded comments are still shown."),
            Self::Unavailable => t!("Unavailable").into(),
            Self::Changed => i18n::tr_dyn("The comment thread changed. Reload it to continue."),
            Self::Limit => i18n::tr_dyn("Older comments aren’t shown here."),
            Self::Ready => return None,
        })
    }
}

pub(in crate::bigpicture) enum Action { Older, Retry, Link(CommentLink) }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::bigpicture) struct CommentLink {
    comment: u64,
    body: Id,
    start: usize,
    end: usize,
    page: String,
    arg: String,
}
impl CommentLink {
    pub(in crate::bigpicture) fn destination(&self) -> (&str, &str) { (&self.page, &self.arg) }
    pub(in crate::bigpicture) fn is_current(&self, rows: &[FriendThreadComment]) -> bool {
        let mut matching = rows.iter().filter(|row| row.id == self.comment);
        let Some(row) = matching.next() else { return false; };
        matching.next().is_none() && comment_links(row).contains(self)
    }
}

fn decimal(raw: &str) -> bool {
    !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) && raw.parse::<u64>().is_ok()
}
fn positive(raw: &str) -> bool { decimal(raw) && raw.parse::<u64>().is_ok_and(|id| id > 0) }
fn safe_name(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 128
        && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Comments do not inherit the generic link opener's browser, command,
/// launch, cart or inventory paths. Only native read destinations whose
/// exact syntax can be checked here are promoted from literal text.
fn native_comment_target(raw: &str) -> Option<(String, String)> {
    if raw.split('/').any(|segment| matches!(segment, "." | "..")) { return None; }
    if raw.len() > 512 || raw.contains(['\\', '%', '#', '@']) || raw.chars().any(char::is_control) {
        return None;
    }
    if let Some(rest) = raw.strip_prefix("steam://") {
        let parts: Vec<_> = rest.trim_end_matches('/').split('/').collect();
        if !matches!(parts.as_slice(),
            ["open" | "nav", "games", "details", id] if positive(id))
            && !matches!(parts.as_slice(), ["url", "SteamIDPage", id] if positive(id))
        { return None; }
    } else {
        let parsed = crate::links::safe_web_target(raw)?;
        if parsed.scheme() != "https" || parsed.port().is_some() { return None; }
        let host = parsed.host_str()?;
        let parts: Vec<_> = parsed.path().trim_matches('/').split('/').collect();
        let query = parsed.query();
        match (host, parts.as_slice()) {
            ("store.steampowered.com" | "www.store.steampowered.com", ["app", id]) if positive(id) && query.is_none() => (),
            ("store.steampowered.com" | "www.store.steampowered.com", ["app", id, slug]) if positive(id) && safe_name(slug) && query.is_none() => (),
            ("steamcommunity.com" | "www.steamcommunity.com", ["profiles", id]) if positive(id) && query.is_none() => (),
            ("steamcommunity.com" | "www.steamcommunity.com", ["id", name]) if safe_name(name) && query.is_none() => (),
            ("steamcommunity.com", ["app", id]) if positive(id) && query.is_none() => (),
            ("steamcommunity.com", ["app", id, "guides" | "workshop" | "discussions" | "screenshots" | "images" | "videos" | "allnews" | "news" | "achievements"])
                if positive(id) && query.is_none() => (),
            ("steamcommunity.com", ["app", id, "discussions", forum])
                if positive(id) && decimal(forum) && query.is_none() => (),
            ("steamcommunity.com", ["app", id, "discussions", forum, topic])
                if positive(id) && decimal(forum) && positive(topic) && query.is_none() => (),
            ("steamcommunity.com", ["sharedfiles" | "workshop", "filedetails"])
                if query.and_then(|q| q.strip_prefix("id=")).is_some_and(positive) => (),
            ("steamcommunity.com", ["workshop", "browse"])
                if query.and_then(|q| q.strip_prefix("appid=")).is_some_and(positive) => (),
            _ => return None,
        }
    }
    let (page, arg) = crate::links::in_app(raw)?;
    let arg = arg?;
    // Existing native navigator has explicit branches for these targets.
    match page.as_str() {
        "library" if arg.parse::<model::AppId>().is_ok_and(|id|
            id != 0 && !model::art::is_shortcut_app_id(id)) => (),
        "store" if arg.strip_prefix("app:").and_then(|id| id.parse::<model::AppId>().ok())
            .is_some_and(|id| id != 0 && !model::art::is_shortcut_app_id(id)) => (),
        "profile" if arg.strip_prefix("id:").is_some_and(safe_name)
            || arg.parse::<u64>().is_ok_and(|id|
                id == model::account_to_steam_id(model::steam_id_to_account(id)) && model::steam_id_to_account(id) != 0) => (),
        "hub" | "guides" | "discussions" | "workshop" | "achievements"
            if arg.split('/').next().and_then(|id| id.parse::<model::AppId>().ok())
                .is_some_and(|id| id != 0 && !model::art::is_shortcut_app_id(id)) => (),
        "workshop_item" if positive(&arg) => (),
        "thread" if arg.starts_with("https://steamcommunity.com/app/") => (),
        _ => return None,
    }
    Some((page, arg))
}

pub(in crate::bigpicture) fn comment_links(row: &FriendThreadComment) -> Vec<CommentLink> {
    let text = &row.text;
    let mut links = Vec::new();
    let mut start = 0;
    for (end, ch) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        if ch.is_whitespace() || matches!(ch, '(' | ')' | '<' | '>' | '"' | '\'' | '，' | '。' | '！' | '？' | '；' | '（' | '）' | '《' | '》' | '、') {
            if start < end {
                let token = text[start..end].trim_end_matches(['.', ',', ';', '!']);
                if let Some((page,arg)) = native_comment_target(token) {
                    links.push(CommentLink { comment: row.id, body: Id::new(text), start, end: start + token.len(), page, arg });
                }
            }
            start = end + ch.len_utf8();
        }
    }
    links
}

pub(in crate::bigpicture) fn linked_galley(p: &egui::Painter, text: &str, links: &[CommentLink], width: f32, s: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width.max(1.0);
    job.wrap.break_anywhere = true;
    let font = w::font(22.0*s);
    let format = |linked| egui::TextFormat { font_id: font.clone(),
        color: if linked { Color32::from_rgb(133, 196, 246) } else { Color32::WHITE },
        underline: if linked { egui::Stroke::new(1.0, Color32::from_rgb(133,196,246)) } else { egui::Stroke::NONE },
        line_height: Some((26.0*s).max(paint::MIN_HIT_TARGET_PX + 1.0)), ..Default::default() };
    let mut from = 0;
    for link in links {
        job.append(&text[from..link.start], 0.0, format(false));
        job.append(&text[link.start..link.end], 0.0, format(true));
        from = link.end;
    }
    job.append(&text[from..], 0.0, format(false));
    p.layout_job(job)
}

pub(in crate::bigpicture) fn link_fragments(galley: &egui::Galley, text: &str, link: &CommentLink, origin: egui::Pos2) -> Vec<Rect> {
    let from = text[..link.start].chars().count();
    let to = from + text[link.start..link.end].chars().count();
    let mut start = 0;
    let mut rects = Vec::new();
    for row in &galley.rows {
        let end = start + row.glyphs.len();
        let left = from.max(start);
        let right = to.min(end);
        if left < right {
            let x = |i| origin.x + row.pos.x + row.x_offset(egui::text::CCursor::new(i-start).index);
            let r = Rect::from_min_max(pos2(x(left), origin.y+row.min_y()), pos2(x(right), origin.y+row.max_y()));
            if r.is_finite() && r.is_positive() { rects.push(r); }
        }
        start = end + row.ends_with_newline as usize;
        if start >= to { break; }
    }
    rects
}

pub(in crate::bigpicture) fn comment_link_id(scope: Id, revision: u64, row: &FriendThreadComment,
    link: &CommentLink, fragment: usize) -> Id
{
    scope.with(("detail-comment-link", revision, row.id, Id::new(&row.text), link, fragment))
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn link_hit(bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect, bounds: Rect,
    label: &str, active: bool,
    activate: &mut impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
) -> bool {
    let enabled = active && bounds.contains_rect(rect) && rect.width() >= paint::MIN_HIT_TARGET_PX
        && rect.height() >= paint::MIN_HIT_TARGET_PX;
    let controller = enabled && bp.recording_fresh_a && bp.focus.controller_press_on(id)
        && bp.focus.last_dir.is_none() && !bp.focus.moved;
    if !enabled && bp.focus.current == Some(id) { bp.focus.take_press(); }
    let hit = bp.focus.item(ui,id,rect,if enabled { bounds } else { Rect::NOTHING },Place::Page);
    if let Some(response)=&hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, enabled, label));
    }
    if hit.focused && enabled { bp.focus.ring_around(rect, 0.0); }
    // Restrict gesture's floor/press witness to actual link ink row, never
    // expand into adjacent literal text. Hidden/clipped fragments retire it.
    activate(bp,ui,id,rect,bounds,&hit,enabled,controller)
}

fn reader_stop(bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect) {
    if !rect.is_finite() || !rect.is_positive() { return; }
    if bp.focus.current == Some(id) { bp.focus.take_press(); }
    if bp.focus.item(ui, id, rect, Rect::NOTHING, Place::Page).focused {
        bp.focus.hide_ring();
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, scope: Id, revision: u64,
    stage: Stage, rows: &[FriendThreadComment], has_next: bool, active: bool,
) -> (f32, Option<Action>) {
    draw_scoped(bp, ui, f, top, scope, revision, stage, rows, has_next, active,
        |_, _, _, rect, bounds, hit, active, _| active && hit.activated && bounds.contains_rect(rect))
}

/// The paint-only reader is shared; Detail supplies its stricter fresh
/// controller/touch witness without changing the existing Home admission.
#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw_scoped(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, scope: Id, revision: u64,
    stage: Stage, rows: &[FriendThreadComment], has_next: bool, active: bool,
    activate: impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
) -> (f32, Option<Action>) {
    draw_scoped_with_prefix(bp, ui, f, top, scope, revision, stage, rows, has_next, active,
        |_, _, _, _, _, y, _| y, activate)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw_scoped_with_prefix(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, scope: Id, revision: u64,
    stage: Stage, rows: &[FriendThreadComment], has_next: bool, active: bool,
    prefix: impl FnOnce(&mut BigPicture, &Ui, &Frame, f32, f32, f32, Rect) -> f32,
    activate: impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
) -> (f32, Option<Action>) {
    draw_with_prefix(bp,ui,f,top,scope,revision,stage,rows,has_next,active,true,false,prefix,activate)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw_detail_scoped_with_prefix(
    bp: &mut BigPicture, ui: &mut Ui, f: &Frame, top: f32, scope: Id, revision: u64,
    stage: Stage, rows: &[FriendThreadComment], has_next: bool, active: bool, links_active: bool,
    prefix: impl FnOnce(&mut BigPicture, &Ui, &Frame, f32, f32, f32, Rect) -> f32,
    activate: impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
) -> (f32, Option<Action>) {
    draw_with_prefix(bp,ui,f,top,scope,revision,stage,rows,has_next,active,true,links_active,prefix,activate)
}

/// Stable *focus* only for Home's exact thread visit. Action admission
/// continues to be witnessed independently against revision and geometry.
pub(in crate::bigpicture) fn history_anchor(scope: Id) -> Id { scope.with("friend-thread-history-anchor") }

/// A read receipt can reposition only the history control that still owns
/// focus. A user who has moved to the reply or a comment keeps that focus.
pub(in crate::bigpicture) fn history_receipt_focus(
    scope: Id, previous: Stage, previous_count: usize, stage: Stage,
    rows: &[FriendThreadComment], anchor_focused: bool,
) -> Option<Id> {
    if !anchor_focused || !matches!(previous, Stage::LoadingOlder | Stage::LoadingFirst) {
        return None;
    }
    if !stage.has_verified_content() { return Some(scope.with("heading")); }
    rows.get(previous_count).map(|row| scope.with((row.id, 0)))
        .or(Some(history_anchor(scope)))
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw_home_scoped_with_prefix(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, scope: Id, revision: u64,
    stage: Stage, rows: &[FriendThreadComment], has_next: bool, active: bool,
    prefix: impl FnOnce(&mut BigPicture, &Ui, &Frame, f32, f32, f32, Rect) -> f32,
    activate: impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
) -> (f32, Option<Action>) {
    draw_with_prefix(bp,ui,f,top,scope,revision,stage,rows,has_next,active,true,false,prefix,activate)
}

#[allow(clippy::too_many_arguments)]
fn draw_control(
    bp: &mut BigPicture, ui: &Ui, s: f32, dim: Color32, left: f32, y: f32, width: f32,
    bounds: Rect, id: Id, label: String, active: bool,
    activate: &mut impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
) -> (Rect, bool) {
    let p = ui.painter().with_clip_rect(bounds);
    let mut job = egui::text::LayoutJob::simple(label.clone(), w::font(19.0 * s), Color32::WHITE,
        (width - 20.0 * s).max(1.0));
    job.wrap.break_anywhere = true;
    let galley = p.layout_job(job);
    let height = (48.0 * s).max(galley.size().y + 16.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let rect = Rect::from_min_size(pos2(left, y), vec2(width, height));
    let controller = active && bp.recording_fresh_a && bp.focus.controller_press_on(id)
        && bp.focus.last_dir.is_none() && !bp.focus.moved;
    if !active && bp.focus.current == Some(id) { bp.focus.take_press(); }
    let hit = bp.focus.item(ui, id, rect, if active { bounds } else { Rect::NOTHING }, Place::Page);
    if let Some(response) = &hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, active, &label));
    }
    p.rect_filled(rect, CornerRadius::ZERO,
        if hit.focused && active { Color32::from_rgb(68, 100, 135) } else { Color32::from_rgb(42, 52, 68) });
    p.galley(rect.center() - galley.size() * 0.5, galley, if active { Color32::WHITE } else { dim });
    if hit.focused && active { bp.focus.ring_around(rect, 0.0); }
    let accepted = activate(bp, ui, id, rect, bounds, &hit, active, controller);
    (rect, accepted)
}

#[allow(clippy::too_many_arguments)]
fn draw_with_prefix(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, scope: Id, revision: u64,
    stage: Stage, rows: &[FriendThreadComment], has_next: bool, active: bool, stable_history:bool, detail_links:bool,
    prefix: impl FnOnce(&mut BigPicture, &Ui, &Frame, f32, f32, f32, Rect) -> f32,
    mut activate: impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
) -> (f32, Option<Action>) {
    let s = f.s;
    let width = (f.view.width() - 2.0 * f.pad).min(900.0 * s);
    if !width.is_finite() || width <= 0.0 || !s.is_finite() || s <= 0.0 {
        return (0.0, None);
    }
    let left = f.view.left() + ((f.view.width() - width) / 2.0);
    let bounds = f.view.intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(bounds);
    let id = scope.with("heading");
    let header = paint::wrapped(&p, pos2(left, top + 20.0 * s), t!("Comments"),
        w::font_bold(32.0 * s), Color32::WHITE, width, usize::MAX);
    reader_stop(bp, ui, id, Rect::from_min_max(header.min, pos2(left + width, header.bottom())));
    bp.preferred = Some(id);
    let mut y = prefix(bp, ui, f, left, width, header.bottom() + 24.0 * s, bounds);
    let mut output = None;
    for row in rows {
        let links = if detail_links && stage.has_verified_content() { comment_links(row) } else { Vec::new() };
        let origin = pos2(left,y);
        let galley = (!links.is_empty()).then(|| linked_galley(&p,&row.text,&links,width,s));
        let text = if let Some(galley) = &galley {
            p.galley(origin,galley.clone(),Color32::WHITE);
            Rect::from_min_size(origin,galley.size())
        } else {
            // Home and ordinary/unverified text keep the exact passive reader.
            paint::wrapped(&p, origin, &row.text, w::font(22.0 * s), Color32::WHITE, width, usize::MAX)
        };
        let step = (bounds.height() * 0.45).max(24.0 * s);
        let mut at = 0.0;
        let mut part = 0;
        while at < text.height() {
            let h = (text.height() - at).min(step);
            reader_stop(bp, ui, scope.with((row.id, part)),
                Rect::from_min_size(pos2(left, y + at), vec2(width, h)));
            at += h;
            part += 1;
        }
        if let Some(galley) = &galley {
            for link in links {
                let fragments = link_fragments(galley,&row.text,&link,origin);
                let fully_visible = !fragments.is_empty() && fragments.iter().all(|r| bounds.contains_rect(*r));
                for (fragment,rect) in fragments.into_iter().enumerate() {
                    let id = comment_link_id(scope,revision,row,&link,fragment);
                    if link_hit(bp,ui,id,rect,bounds,&row.text[link.start..link.end],
                        active && fully_visible,&mut activate) && output.is_none() {
                        output = Some(Action::Link(link.clone()));
                    }
                }
            }
        }
        y = text.bottom() + 18.0 * s;
        p.hline(left..=left + width, y, egui::Stroke::new(1.0, Color32::from_white_alpha(36)));
        y += 14.0 * s;
    }
    let control = if stage.retryable() { Some((Action::Retry, t!("Retry").into())) }
        else if has_next && matches!(stage, Stage::Ready | Stage::Filtered) {
            Some((Action::Older, i18n::tr_dyn("Load older comments")))
        } else { None };
    if let Some(notice) = stage.notice() {
        let notice_rect=paint::wrapped(&p,pos2(left,y),&notice,w::font(20.0*s),f.t.text_dim,
            width,usize::MAX);
        y=notice_rect.bottom()+10.0*s;
        if stable_history && control.is_none() && notice_rect.is_positive() {
            // Keep the actual pending/terminal notice as a passive focus
            // destination where the prior Load Older/Retry control lived.
            // It has no click/confirm path; retire its old gesture witness.
            let id=history_anchor(scope);
            let rect=Rect::from_min_max(notice_rect.min,pos2(left+width,notice_rect.bottom()));
            if bp.focus.current==Some(id){bp.focus.take_press();}
            let hit=bp.focus.item(ui,id,rect,Rect::NOTHING,Place::Page);
            if hit.focused {bp.focus.hide_ring();}
            let _=activate(bp,ui,id,rect,bounds,&hit,false,false);
        }
    }
    if let Some((action, label)) = control {
        let id = if stable_history {history_anchor(scope)}
            else{scope.with(("thread-button", stage as u8, revision))};
        let (rect, accepted) = draw_control(bp, ui, s, f.t.text_dim, left, y, width, bounds, id, label, active, &mut activate);
        if accepted && output.is_none() { output = Some(action); }
        y = rect.bottom();
    }
    ((y - top + 36.0 * s).max(f.view.height()), output)
}

#[cfg(test)]
#[test]
fn w52_status_notices_distinguish_unknown_zero_error_and_filtered() {
    let labels = [Stage::Empty, Stage::Filtered, Stage::Unknown, Stage::Error,
        Stage::Unavailable, Stage::LoadingFirst, Stage::LoadingOlder, Stage::Changed]
        .map(|s| s.notice().unwrap());
    let unique: std::collections::HashSet<_> = labels.iter().collect();
    assert_eq!(unique.len(), labels.len());
    assert!(!Stage::Empty.retryable());
    assert!(!Stage::Filtered.retryable());
    assert!(Stage::Error.retryable() && Stage::Changed.retryable() && Stage::Unknown.retryable());
}

#[cfg(test)]
#[test]
fn w53_history_timeout_keeps_content_only_with_a_live_older_cursor() {
    assert!(Stage::OlderTimeout.has_verified_content() && Stage::OlderTimeout.retryable());
    assert!(Stage::OlderTimeout.retries_older());
    for stage in [Stage::LoadingOlder, Stage::LoadingFirst, Stage::Ready, Stage::Changed, Stage::Unavailable] {
        for cursor in [false, true] {
            for access in [false, true] {
                assert_eq!(stage.retains_on_older_timeout(cursor, access),
                    stage == Stage::LoadingOlder && cursor && access);
            }
        }
    }
    assert!(!Stage::Changed.retries_older());
}

#[cfg(test)]
#[test]
fn w52_m27y_status_thread_controls_respect_min_hit_target_and_inactive_guard() {
    let scope = Id::new("w52-m27y-status-thread-control");
    let id = history_anchor(scope);
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
    for scale in [0.85_f32, 1.0, 1.42, 1.5] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(id);
        for (active, expected) in [(false, false), (true, true)] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.by_pointer = false;
                bp.recording_fresh_a = true;
                bp.focus.begin(ui, None, true);
                let (rect, accepted) = draw_control(
                    &mut bp, ui, scale, Color32::GRAY, 24.0, 60.0, 320.0, view,
                    id, "Load older comments".into(), active,
                    &mut |_, _, _, r, b, hit, act, ctrl| act && ctrl && hit.activated && b.contains_rect(r),
                );
                assert!(rect.height() >= paint::MIN_HIT_TARGET_PX, "min hit target at scale {scale}");
                assert_eq!(accepted, expected, "active={active} at scale {scale}");
                bp.focus.end(&[id], id);
            });
            textures.finish(&mut out);
        }
    }
}
