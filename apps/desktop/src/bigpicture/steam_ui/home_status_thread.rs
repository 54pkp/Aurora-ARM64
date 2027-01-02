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

// Per viewport, retain one verified visit's numeric geometry only. No strings,
// destinations, galleys, or access/gesture witnesses live in this cache.
#[derive(Clone, Copy, PartialEq, Eq)]
struct MetricKey {
    scope: Id,
    revision: u64,
    count: usize,
    width: u32,
    scale: u32,
    pixels_per_point: u32,
    read_step: u32,
    linked: bool,
}

struct RowMetric {
    top: f32,
    height: f32,
    after: f32,
    first_stop: usize,
    first_link: usize,
    has_links: bool,
}

struct ThreadGeometry {
    key: MetricKey,
    // Weak identities preserve the exact ordered fallback faces (including
    // changes at equal size), without keeping a replaced custom font alive.
    faces: Vec<std::sync::Weak<egui::FontData>>,
    rows: Vec<RowMetric>,
    stops: Vec<(Id, Rect)>,
    height: f32,
}

#[cfg(test)]
#[derive(Default, Clone, Copy, Debug)]
struct RowWork { measured: usize, layouts: usize, painted: usize, pointers: usize }

#[cfg(test)]
thread_local! { static ROW_WORK: std::cell::Cell<RowWork> = std::cell::Cell::new(RowWork::default()); }

macro_rules! row_work {
    ($field:ident) => {
        #[cfg(test)]
        ROW_WORK.with(|c| { let mut n = c.get(); n.$field += 1; c.set(n); });
    };
}

// The root readers advance revision on content receipts and include identity,
// language and the exact visit in scope. Their existing admission independently
// supplies an empty slice when the lease isn't current; nothing here grants it.
fn thread_geometry(ui: &Ui, p: &egui::Painter, key: MetricKey,
    rows: &[FriendThreadComment], width: f32, s: f32, step: f32,
) -> std::sync::Arc<ThreadGeometry> {
    use std::sync::{Arc, Weak};
    let cache = Id::unique(("expanded-thread-row-geometry", ui.ctx().viewport_id()));
    let faces = ui.ctx().fonts(|f| {
        let d = f.definitions();
        d.families.get(&egui::FontFamily::Proportional).into_iter().flatten()
            .filter_map(|name| d.font_data.get(name)).map(Arc::downgrade).collect::<Vec<_>>()
    });
    if let Some(g) = ui.ctx().data(|d| d.get_temp::<Arc<ThreadGeometry>>(cache))
        && g.key == key && g.faces.len() == faces.len()
        && g.faces.iter().zip(&faces).all(|(a,b)| Weak::ptr_eq(a,b))
    {
        return g;
    }
    let mut g = ThreadGeometry { key, faces, rows: Vec::with_capacity(rows.len()),
        stops: Vec::new(), height: 0.0 };
    for row in rows {
        let top = g.height;
        let links = if key.linked { comment_links(row) } else { Vec::new() };
        row_work!(measured);
        let galley = if links.is_empty() {
            paint::wrapped_galley(p, &row.text, w::font(22.0*s), Color32::WHITE, width, usize::MAX)
        } else {
            linked_galley(p, &row.text, &links, width, s)
        };
        row_work!(layouts);
        let height = galley.size().y;
        let first_stop = g.stops.len();
        let mut at = 0.0;
        let mut part = 0;
        while at < height {
            let h = (height-at).min(step);
            g.stops.push((key.scope.with((row.id, part)),
                Rect::from_min_size(pos2(0.0,top+at), vec2(width,h))));
            at += h;
            part += 1;
        }
        let first_link = g.stops.len();
        for link in &links {
            for (fragment, rect) in link_fragments(&galley, &row.text, link, pos2(0.0, top)).into_iter().enumerate() {
                g.stops.push((comment_link_id(key.scope,key.revision,row,link,fragment), rect));
            }
        }
        g.height = top + height + 18.0*s + 14.0*s;
        g.rows.push(RowMetric { top, height, after: g.height, first_stop, first_link, has_links: !links.is_empty() });
    }
    let g = Arc::new(g);
    // Both production readers cap pages at 240 validated, bounded-length rows.
    // Never retain a larger ad hoc input, or reuse a saturated revision.
    ui.ctx().data_mut(|d| {
        if rows.len() <= 240 && key.revision != u64::MAX { d.insert_temp(cache, g.clone()); }
        else { d.remove::<Arc<ThreadGeometry>>(cache); }
    });
    g
}

/// Read-only observer of the same comment layout the painter will use.
pub(in crate::bigpicture) struct CommentGeometry<'a> {
    rows: &'a [FriendThreadComment],
    metrics: &'a [RowMetric],
    stops: &'a [(Id, Rect)],
    left: f32,
    top: f32,
    width: f32,
    pub(in crate::bigpicture) bounds: Rect,
}

impl CommentGeometry<'_> {
    pub(in crate::bigpicture) fn rows(&self) -> Option<impl Iterator<Item = (u64, Rect)> + '_> {
        (self.bounds.is_finite() && self.bounds.is_positive() && self.left < self.bounds.right()
            && self.left + self.width > self.bounds.left()).then(|| self.rows.iter().zip(self.metrics).map(|(row, m)|
            (row.id, Rect::from_min_size(pos2(self.left, self.top + m.top), vec2(self.width, m.height)))))
    }

    pub(in crate::bigpicture) fn content_top(&self) -> f32 { self.top }

    // Only passive reading stops are eligible, never a link or action.
    pub(in crate::bigpicture) fn visible_reading_stop(
        &self, comment: u64, shift: f32, preferred: Option<Id>,
    ) -> Option<Id> {
        let mut matches = self.rows.iter().enumerate().filter(|(_, row)| row.id == comment);
        let (idx, _) = matches.next()?;
        if matches.next().is_some() { return None; }
        let metric = self.metrics.get(idx)?;
        let offset = vec2(self.left, self.top + shift);
        let visible = || self.stops[metric.first_stop..metric.first_link].iter()
            .filter(move |(_, rect)| rect.translate(offset).intersect(self.bounds).is_positive())
            .map(|(id, _)| *id);
        preferred.filter(|id| visible().any(|visible| visible == *id))
            .or_else(|| visible().next())
    }
}

type CommentReflow<'a> = Option<&'a mut dyn FnMut(&mut BigPicture, &Ui, &CommentGeometry<'_>) -> f32>;

#[allow(clippy::too_many_arguments)]
fn draw_comment_rows(
    bp: &mut BigPicture, ui: &Ui, left: f32, top: f32, width: f32, s: f32, bounds: Rect,
    scope: Id, revision: u64, linked: bool, active: bool, rows: &[FriendThreadComment],
    activate: &mut impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
    reflow: CommentReflow<'_>,
) -> (f32, Option<Action>, f32) {
    let p = ui.painter().with_clip_rect(bounds);
    let step = (bounds.height()*0.45).max(24.0*s);
    let key = MetricKey { scope, revision, count: rows.len(), width: width.to_bits(),
        scale: s.to_bits(), pixels_per_point: ui.ctx().pixels_per_point().to_bits(), read_step: step.to_bits(), linked };
    let g = thread_geometry(ui, &p, key, rows, width, s, step);
    let shift = reflow.map_or(0.0, |reflow| reflow(bp, ui, &CommentGeometry {
        rows, metrics: &g.rows, stops: &g.stops, left, top, width, bounds,
    }));
    let top = top + shift;
    let (first, end) = if bounds.is_positive() && left <= bounds.right() && left+width >= bounds.left() {
        (g.rows.partition_point(|r| r.after < bounds.top()-top),
         g.rows.partition_point(|r| r.top <= bounds.bottom()-top))
    } else { (0,0) };
    let stop_at = |i| g.rows.get(i).map_or(g.stops.len(), |r: &RowMetric| r.first_stop);
    let offset = vec2(left,top);
    let passive = |bp: &mut BigPicture, stops: &[(Id,Rect)]| {
        bp.focus.passive_page_geometry(ui, stops.iter().map(|&(id,r)| (id,r.translate(offset))));
    };
    passive(bp, &g.stops[..stop_at(first)]);
    let mut output = None;
    for (i, row) in (first..end).zip(&rows[first..end]) {
        let metric = &g.rows[i];
        let origin = pos2(left, top+metric.top);
        passive(bp, &g.stops[metric.first_stop..metric.first_link]);
        if metric.has_links {
            // Only visible current text can supply an action; geometry is not
            // an authorization nor a cache of comment bodies/URLs.
            let links = comment_links(row);
            let galley = linked_galley(&p, &row.text, &links, width, s);
            row_work!(layouts);
            p.galley(origin,galley.clone(),Color32::WHITE);
            for link in links {
                let fragments = link_fragments(&galley,&row.text,&link,origin);
                let fully_visible = !fragments.is_empty() && fragments.iter().all(|r| bounds.contains_rect(*r));
                for (fragment,rect) in fragments.into_iter().enumerate() {
                    let id = comment_link_id(scope,revision,row,&link,fragment);
                    if link_hit(bp,ui,id,rect,bounds,&row.text[link.start..link.end],
                        active && fully_visible,activate) && output.is_none() {
                        output = Some(Action::Link(link.clone()));
                    }
                }
            }
        } else {
            paint::wrapped(&p, origin, &row.text, w::font(22.0*s), Color32::WHITE, width, usize::MAX);
            row_work!(layouts);
        }
        row_work!(painted);
        p.hline(left..=left+width, origin.y+metric.height+18.0*s,
            egui::Stroke::new(1.0, Color32::from_white_alpha(36)));
    }
    // Offscreen links have logical D-pad coordinates but no interact/gesture
    // call. Detail's existing contiguous-frame, exact-geometry witness rejects
    // a release after any missing frame (even at the same scroll position).
    passive(bp, &g.stops[stop_at(end)..]);
    (top+g.height, output, shift)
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
    if enabled && hit.response.is_some() { row_work!(pointers); }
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
    draw_with_prefix(bp,ui,f,top,scope,revision,stage,rows,has_next,active,true,false,prefix,activate,None)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw_detail_scoped_with_prefix(
    bp: &mut BigPicture, ui: &mut Ui, f: &Frame, top: f32, scope: Id, revision: u64,
    stage: Stage, rows: &[FriendThreadComment], has_next: bool, active: bool, links_active: bool,
    prefix: impl FnOnce(&mut BigPicture, &Ui, &Frame, f32, f32, f32, Rect) -> f32,
    activate: impl FnMut(&BigPicture, &Ui, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
    mut reflow: impl FnMut(&mut BigPicture, &Ui, &CommentGeometry<'_>) -> f32,
) -> (f32, Option<Action>) {
    draw_with_prefix(bp,ui,f,top,scope,revision,stage,rows,has_next,active,true,links_active,
        prefix,activate,Some(&mut reflow))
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
    mut reflow: impl FnMut(&mut BigPicture, &Ui, &CommentGeometry<'_>) -> f32,
) -> (f32, Option<Action>) {
    draw_with_prefix(bp,ui,f,top,scope,revision,stage,rows,has_next,active,true,false,prefix,activate,Some(&mut reflow))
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
    reflow: CommentReflow<'_>,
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
    let (bottom, mut output, shift) = draw_comment_rows(bp,ui,left,y,width,s,bounds,scope,revision,
        detail_links && stage.has_verified_content(),active,rows,&mut activate,reflow);
    y = bottom;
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
    ((y - top - shift + 36.0 * s).max(f.view.height()), output)
}

#[cfg(test)]
pub(in crate::bigpicture) fn draw_home_reply_return_rows_for_test(
    bp: &mut BigPicture, ui: &mut Ui, scope: Id, revision: u64, rows: &[FriendThreadComment],
    view: Rect, scale: f32, top: f32,
    mut observe: impl FnMut(&mut BigPicture, &Ui, &CommentGeometry<'_>) -> f32,
) {
    // Exercise the same wrapping, layout cache and passive focus stops as Home,
    // without creating an app, account, client, or network transport.
    let _ = draw_comment_rows(bp, ui, 16.0, top, view.width() - 32.0, scale, view,
        scope, revision, false, true, rows, &mut |_, _, _, _, _, _, _, _| false, Some(&mut observe));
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

// Kept beside the shared production row painter; Detail's test supplies its
// actual private gesture admission, not a synthetic "always accepts" closure.
#[cfg(test)]
pub(in crate::bigpicture::steam_ui) fn replay_bounded_comment_stream(
    mut admit: impl FnMut(&Ui, Id, u64, Id, Rect, Rect, &crate::bigpicture::focus::Hit, bool, bool) -> bool,
) {
    use crate::bigpicture::focus::Dir;
    struct Seen {
        height: f32, current: Option<Id>, rect: Option<Rect>,
        links: Vec<(Id,Rect)>, action: Option<Action>, work: RowWork,
    }

    for s in [1.0_f32,1.42,1.5] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        let mut rows: Vec<_> = (1_u64..=240).map(|id| {
            let link = if id == 1 { "https://store.steampowered.com/app/42/\n" }
                else if id % 8 == 0 { "steam://open/games/details/43\n" }
                else { "" };
            FriendThreadComment { id, author: 1, timestamp: id as _,
                text: format!("{link}{id} {}\nhttps://example.invalid/literal",
                    "Long mixed \u{4e2d}\u{6587} lecture longue \u{0447}\u{0438}\u{0442}\u{0430}\u{0442}\u{044c} words ".repeat(4 + id as usize % 7)) }
        }).collect();
        let scope = Id::new(("fixture-visit",1));
        let other = Id::new(("fixture-visit",2));
        let view = Rect::from_min_size(egui::Pos2::ZERO,vec2(390.0,710.0));
        let width = 354.0;
        // Independent all-row reference: the old reading extent used actual
        // mixed galleys, not a count/average-height placeholder.
        let mut expected = 0.0;
        let mut reference = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
            expected = 0.0;
            for r in &rows {
                let links = comment_links(r);
                let g = if links.is_empty() {
                    paint::wrapped_galley(ui.painter(), &r.text, w::font(22.0*s), Color32::WHITE,width,usize::MAX)
                } else { linked_galley(ui.painter(), &r.text, &links, width, s) };
                expected = expected + g.size().y + 18.0*s + 14.0*s;
            }
        });
        textures.finish(&mut reference);

        let mut replay = |data: &[FriendThreadComment], visit: Id, rev: u64, w: f32, y: f32, linked: bool,
            target: Option<Id>, direction: Option<Dir>, events: Vec<egui::Event>| {
            if let Some(target) = target { bp.focus.current = Some(target); }
            let mut seen = Seen { height:0.0,current:None,rect:None,links:vec![],action:None,work:RowWork::default() };
            ROW_WORK.with(|c| c.set(RowWork::default()));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(view),focused:true,events,..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.by_pointer=false;
                bp.recording_fresh_a=false;
                bp.focus.begin(ui,direction,false);
                seen.links.clear();
                let (bottom, action, _) = draw_comment_rows(&mut bp,ui,16.0,y,w,s,view,visit,rev,linked,true,data,
                    &mut |_,ui,id,r,clip,hit,enabled,controller| {
                        if enabled && hit.response.is_some() {
                            assert!(clip.contains_rect(r));
                            seen.links.push((id,r));
                        }
                        admit(ui,visit,rev,id,r,clip,hit,enabled,controller)
                    }, None);
                if action.is_some() { seen.action = action; }
                seen.height=bottom-y;
                if let Some(first)=data.first() {
                    let first=visit.with((first.id,0));
                    let last=visit.with((data.last().unwrap().id,0));
                    assert!(bp.focus.exists(first) && bp.focus.exists(last), "full logical geometry");
                    bp.focus.end(&[first],last);
                }
                seen.current=bp.focus.current;
                seen.rect=bp.focus.focused().map(|(r,_)|r);
            });
            textures.finish(&mut out);
            seen.work=ROW_WORK.with(|c| c.get());
            seen
        };
        let cold=replay(&rows,scope,1,width,8.0,true,None,None,vec![]);
        assert_eq!(cold.work.measured,rows.len());
        assert!((cold.height-expected).abs()<0.125);
        let warm=replay(&rows,scope,1,width,8.0,true,None,None,vec![]);
        let bounded=|r:&Seen| {
            assert_eq!(r.work.measured,0);
            assert!(r.work.painted>0 && r.work.painted<20, "{:?}",r.work);
            assert_eq!(r.work.layouts,r.work.painted);
            assert!(r.work.pointers<20, "{:?}",r.work);
        };
        bounded(&warm);
        assert!(warm.work.pointers>0 && !warm.links.is_empty());
        let (old_id,button)=warm.links[0];
        let click=|pressed| egui::Event::PointerButton { pos:button.center(),button:egui::PointerButton::Primary,
            pressed,modifiers:egui::Modifiers::NONE };
        let down=replay(&rows,scope,1,width,8.0,true,None,None,
            vec![egui::Event::PointerMoved(button.center()),click(true)]);
        assert!(down.action.is_none());
        let tail_id=scope.with((240_u64,0));
        let off=replay(&rows,scope,1,width,8.0,true,Some(tail_id),None,vec![]);
        assert_eq!(off.current,Some(tail_id));
        let off_rect=off.rect.expect("offscreen target still has coordinates");
        assert!(off_rect.top()>view.bottom());
        let up=replay(&rows,scope,1,width,8.0,true,None,Some(Dir::Up),vec![]);
        assert_ne!(up.current,Some(tail_id));
        assert!(up.rect.unwrap().center().y<off_rect.center().y);
        let tail_y=8.0+24.0-off_rect.top();
        let tail=replay(&rows,scope,1,width,tail_y,true,Some(tail_id),None,vec![]);
        bounded(&tail);
        assert!((tail.height-warm.height).abs()<0.125);
        assert!((tail.rect.unwrap().top()-24.0).abs()<0.125);
        assert!(!tail.links.iter().any(|&(id,_)|id==old_id));
        let up_after_gap=replay(&rows,scope,1,width,8.0,true,None,None,vec![click(false)]);
        assert!(up_after_gap.action.is_none(),"old contact left the viewport");
        let down=replay(&rows,scope,1,width,8.0,true,None,None,vec![click(true)]);
        assert!(down.action.is_none());
        let fresh=replay(&rows,scope,1,width,8.0,true,None,None,vec![click(false)]);
        let Some(Action::Link(link))=fresh.action else {panic!("fresh complete link press/release")};
        assert_eq!(link.destination(),("store","app:42"));
        assert!(link.is_current(&rows));

        // A reflow, a new same-length revision, and the same contents on a
        // new visit must each invalidate the numeric index. No old URL is kept.
        let narrow=replay(&rows,scope,1,218.0,8.0,true,None,None,vec![]);
        assert_eq!(narrow.work.measured,240);
        assert!(narrow.height>warm.height);
        rows[0].text="replacement words for a multiline literal ".repeat(42);
        let changed=replay(&rows,scope,2,218.0,8.0,true,None,None,vec![]);
        assert_eq!(changed.work.measured,240);
        assert_ne!(changed.height,narrow.height);
        assert!(!link.is_current(&rows));
        assert!(!changed.links.iter().any(|&(id,_)| id==old_id));
        let new_visit=replay(&rows,other,2,218.0,8.0,true,None,None,vec![]);
        assert_eq!(new_visit.work.measured,240);
        assert_eq!(new_visit.height,changed.height);
        // Home draws all text as literal and never installs Detail link hits.
        let home=replay(&rows,other,2,width,8.0,false,None,None,vec![]);
        let home_tail_id=other.with((240_u64,0));
        let home_warm=replay(&rows,other,2,width,8.0,false,Some(home_tail_id),None,vec![]);
        bounded(&home_warm);
        assert_eq!(home_warm.work.pointers,0);
        let home_tail=replay(&rows,other,2,width,32.0-home_warm.rect.unwrap().top(),false,Some(home_tail_id),None,vec![]);
        bounded(&home_tail);
        assert!(home_tail.links.is_empty() && home_tail.action.is_none());
        assert!((home_tail.height-home.height).abs()<0.125);
        let hidden=replay(&[],other,2,width,8.0,false,None,None,vec![]);
        assert_eq!((hidden.work.painted,hidden.work.pointers),(0,0));
        assert_eq!(hidden.height,0.0);
    }
}

#[cfg(test)]
#[test]
fn w53_m47f_home_long_thread_retains_reading_focus_across_receipt_and_reopen() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let mut bp = BigPicture::default();
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(352.0, 326.0));
    let scale = 1.5;
    let width = view.width() - 32.0;
    let first_visit = Id::unique(("home-status-thread-test", 1));
    let next_visit = Id::unique(("home-status-thread-test", 2));
    let row = |id: u64, text: String| FriendThreadComment {
        id,
        author: 1,
        timestamp: id as _,
        text,
    };
    let head = row(
        81,
        "Current reading comment with enough words to wrap. ".repeat(11),
    );
    let older = row(82, "An older comment arrived asynchronously.".into());
    let first_id = first_visit.with((81_u64, 0));
    let next_id = next_visit.with((81_u64, 0));
    let mut frame = |scope: Id,
                     revision,
                     rows: &[FriendThreadComment],
                     start: Option<Id>,
                     long_parent: bool,
                     open: bool| {
        let heading = scope.with("heading");
        if let Some(id) = start {
            bp.focus.current = Some(id);
        }
        let mut result = (None, None, None, false, false, false, false);
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(view),
                focused: true,
                ..Default::default()
            },
            |ui| {
                ui.set_clip_rect(view);
                bp.focus.by_pointer = false;
                bp.focus.begin(ui, None, false);
                reader_stop(
                    &mut bp,
                    ui,
                    heading,
                    Rect::from_min_size(pos2(16.0, 0.0), vec2(width, 30.0)),
                );
                let mut visible = None;
                let mut moved_past_single_line = false;
                let mut fresh_tail_present = false;
                if open {
                    // The parent post is a wrapping prefix above the production
                    // rows; scroll far enough that its final lines remain shown.
                    let body = if long_parent {
                        "A long Home activity body with mixed width words. ".repeat(12)
                    } else {
                        "A short parent post.".into()
                    };
                    let prefix = paint::wrapped(
                        ui.painter(),
                        pos2(16.0, 36.0),
                        &body,
                        w::font(22.0 * scale),
                        Color32::WHITE,
                        width,
                        usize::MAX,
                    );
                    let shift = (prefix.bottom() - 80.0).max(0.0);
                    let _ = draw_comment_rows(
                        &mut bp,
                        ui,
                        16.0,
                        prefix.bottom() + 12.0,
                        width,
                        scale,
                        view,
                        scope,
                        revision,
                        false,
                        true,
                        rows,
                        &mut |_, _, _, _, _, _, _, _| false,
                        Some(&mut |bp, _, geometry| {
                            visible = geometry.visible_reading_stop(81, -shift, bp.focus.current);
                            if let Some(g) = geometry.rows() {
                                for (id, rect) in g {
                                    moved_past_single_line |= id == 81 && rect.height() > 70.0;
                                    fresh_tail_present |= id == 82;
                                }
                            }
                            -shift
                        }),
                    );
                }
                bp.focus.end(&[heading], heading);
                result = (
                    bp.focus.current,
                    bp.focus.focused().map(|(r, _)| r),
                    visible,
                    bp.focus.exists(first_id),
                    bp.focus.exists(next_id),
                    moved_past_single_line,
                    fresh_tail_present,
                );
            },
        );
        textures.finish(&mut output);
        result
    };
    let empty = frame(first_visit, 1, &[], None, false, true);
    assert_eq!(empty.0, Some(first_visit.with("heading")));
    assert!(empty.2.is_none() && !empty.3);

    let opened = frame(
        first_visit,
        2,
        std::slice::from_ref(&head),
        Some(first_id),
        false,
        true,
    );
    assert_eq!((opened.0, opened.2), (Some(first_id), Some(first_id)));
    let before = frame(
        first_visit,
        2,
        std::slice::from_ref(&head),
        None,
        true,
        true,
    );
    assert_eq!((before.0, before.2), (Some(first_id), Some(first_id)));
    assert!(before.1.unwrap().intersect(view).is_positive() && before.5 && !before.6);

    let receipt = [head, older];
    assert_eq!(
        history_receipt_focus(
            first_visit,
            Stage::LoadingOlder,
            1,
            Stage::Ready,
            &receipt,
            false
        ),
        None
    );
    assert_eq!(
        history_receipt_focus(
            first_visit,
            Stage::LoadingOlder,
            1,
            Stage::Ready,
            &receipt,
            true
        ),
        Some(first_visit.with((82_u64, 0)))
    );
    let after = frame(first_visit, 3, &receipt, None, true, true);
    assert_eq!((after.0, after.1, after.2), (before.0, before.1, before.2));
    assert!(
        after.6,
        "new receipt rebuilt the geometry without replacing the focused comment"
    );

    let closed = frame(first_visit, 3, &[], None, false, false);
    assert!(!closed.3 && closed.2.is_none());
    assert_ne!(closed.0, Some(first_id));
    let reopened = frame(next_visit, 3, &receipt, Some(next_id), true, true);
    assert_eq!((reopened.0, reopened.2), (Some(next_id), Some(next_id)));
    assert!(!reopened.3 && reopened.4 && reopened.5);
    let closed_again = frame(next_visit, 3, &[], None, false, false);
    assert_eq!(closed_again.0, Some(next_visit.with("heading")));
    assert!(!closed_again.3 && !closed_again.4 && closed_again.2.is_none());
}


#[cfg(test)]
#[test]
fn m53h_shared_comment_rows_do_not_share_history_return_focus_across_visits() {
    let a=Id::new(("synthetic-home-reader",7u64,1u64));
    let b=Id::new(("synthetic-detail-reader",7u64,1u64));
    let rows=[
        FriendThreadComment{id:7,author:1,timestamp:3,text:"first".into()},
        FriendThreadComment{id:42,author:1,timestamp:3,text:"same timestamp".into()},
    ];
    assert_ne!(history_anchor(a), history_anchor(b));
    let focus=|scope|history_receipt_focus(scope,Stage::LoadingOlder,1,Stage::Ready,&rows,true);
    assert_eq!(focus(a),Some(a.with((42u64,0))));
    assert_eq!(focus(b),Some(b.with((42u64,0))));
    assert_ne!(focus(a),focus(b));
    assert_eq!(history_receipt_focus(b,Stage::LoadingOlder,1,Stage::Changed,&rows,true),Some(b.with("heading")));
    assert_eq!(history_receipt_focus(b,Stage::LoadingOlder,1,Stage::Ready,&rows,false),None);
}
