//! Discussions: a game's forums with their topics, and threads with pages.
//! Reading only; replying and starting topics are left to Steam for now.

use super::{HubTab, HubView, Io, View, columns, reader_error, reader_pager, rich};
use client::hub::{self, ReaderPage, ReaderTarget};
use egui::{Align, Align2, CornerRadius, Layout, Sense, Ui, vec2};
use i18n::t;
use model::AppId;
use ui::{Theme, icons, widgets as w};

pub(super) fn page_key(view: &View) -> Option<String> {
    match view {
        View::Hub { app, tab: HubTab::Discussions } => Some(format!("forum{app}/")),
        View::Forum { app, forum } => Some(format!("forum{app}/{forum}")),
        View::Thread(url) => Some(url.clone()),
        _ => None,
    }
}

// Steam's default discussions view selects the first indexed forum.
fn canonical_forum_path(path: &str) -> &str {
    if path.is_empty() { "discussions/0/" } else { path }
}

fn subforum_target<'a>(active: &str, row: &'a hub::Forum) -> Option<&'a str> {
    let target = canonical_forum_path(&row.path);
    (canonical_forum_path(active) != target).then_some(target)
}

fn page_count(total: u64, size: u32) -> u32 {
    total.div_ceil(u64::from(size.max(1))).clamp(1, u32::MAX as u64) as u32
}

// Do not convert external, relative or query-bearing links into requests.
fn parent(url: &str) -> Option<View> {
    let path = url.strip_prefix("https://steamcommunity.com/app/")?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (app, tail) = path.split_once('/')?;
    if !digits(app) {
        return None;
    }
    let app = app.parse::<AppId>().ok().filter(|id| *id != 0)?;
    let (kind, rest) = tail.split_once('/')?;
    let valid_topic = |s: &str| digits(s) && s.bytes().any(|b| b != b'0');
    let forum = match (kind, rest.split_once('/')) {
        ("discussions" | "tradingforum" | "eventcomments", Some((n, topic))) if digits(n) && valid_topic(topic) => format!("{kind}/{n}/"),
        ("tradingforum" | "eventcomments", None) if valid_topic(rest) => format!("{kind}/"),
        _ => return None,
    };
    Some(View::Forum { app, forum })
}

/// The response's ID and the actual routed topic must agree. An ambiguous
/// row must not provide an actionable focus/return anchor.
fn topic_identity(app: AppId, topic: &hub::Topic) -> Option<u64> {
    if topic.id == 0 || parent(&topic.url).and_then(|view| view.app()) != Some(app) {
        return None;
    }
    let (_, number) = topic.url.trim_end_matches('/').rsplit_once('/')?;
    (number.parse::<u64>().ok()? == topic.id).then_some(topic.id)
}

fn unique_topics(app: AppId, topics: &[hub::Topic]) -> Vec<&hub::Topic> {
    let mut observed = std::collections::HashSet::new();
    let mut ambiguous = std::collections::HashSet::new();
    for id in topics.iter().filter_map(|topic| topic_identity(app, topic)) {
        if !observed.insert(id) {
            ambiguous.insert(id);
        }
    }
    topics.iter().filter(|topic|
        topic_identity(app, topic).is_some_and(|id| !ambiguous.contains(&id))
    ).collect()
}

// A return exists only for one admitted topic route, one parent page and one
// authenticated reader visit. Loading/error frames must not spend it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TopicReturnPhase { Opening, Reading, Returning }

pub(super) struct TopicReturn {
    origin: View,
    id: u64,
    url: String,
    page: u32,
    owner: model::SteamId,
    generation: u64,
    language: String,
    visit: Option<super::ReaderVisit>,
    scroll: f32,
    row_y: f32,
    phase: TopicReturnPhase,
}

impl TopicReturn {
    fn capture(origin: View, topic: &hub::Topic, page: u32, io: &Io, scroll: f32, row_y: f32) -> Option<Self> {
        let (owner, generation) = super::native_reader_owner(io.state)?;
        if !scroll.is_finite() || !row_y.is_finite() { return None; }
        Some(Self {
            origin, id: topic.id, url: topic.url.clone(), page, owner, generation,
            language: io.lang(), visit: io.reader_visit, scroll: scroll.max(0.0), row_y,
            phase: TopicReturnPhase::Opening,
        })
    }

    pub(super) fn observe(&mut self, view: &View) -> bool {
        let origin = &self.origin == view;
        let thread = matches!(view, View::Thread(url) if *url == self.url);
        match (self.phase, origin, thread) {
            (TopicReturnPhase::Opening | TopicReturnPhase::Returning, true, _) => true,
            (TopicReturnPhase::Opening | TopicReturnPhase::Reading, _, true) => {
                self.phase = TopicReturnPhase::Reading;
                true
            }
            (TopicReturnPhase::Reading, true, _) => {
                self.phase = TopicReturnPhase::Returning;
                true
            }
            _ => false,
        }
    }

    pub(super) fn returning(&self) -> bool {
        self.phase == TopicReturnPhase::Returning
    }

    fn target(&self) -> Option<ReaderTarget> {
        let forum = match &self.origin {
            View::Forum { forum, .. } => forum.clone(),
            View::Hub { tab: HubTab::Discussions, .. } => String::new(),
            _ => return None,
        };
        Some(ReaderTarget::Topics { forum, page: self.page })
    }

    fn planned_scroll(&self, app: AppId, topics: &[hub::Topic]) -> TopicScroll {
        let exact = unique_topics(app, topics).into_iter()
            .any(|topic| topic.id == self.id && topic.url == self.url);
        TopicScroll {
            offset: if exact { self.scroll } else { 0.0 },
            row: exact.then(|| (self.id, self.url.clone(), self.row_y)),
        }
    }
}

pub(super) struct TopicScroll {
    pub(super) offset: f32,
    row: Option<(u64, String, f32)>,
}

pub(super) fn ready_return(hv: &mut HubView, ui: &Ui, io: &Io, view: &View) -> Option<TopicScroll> {
    let mark = hv.topic_return.as_ref()?;
    let app = view.app()?;
    let page = page_key(view).and_then(|key| hv.pages.get(&key).copied()).unwrap_or(1).max(1);
    if (mark.phase == TopicReturnPhase::Returning && (mark.origin != *view || mark.page != page))
        || mark.visit != io.reader_visit || mark.language != io.lang()
        || super::native_reader_owner(io.state) != Some((mark.owner, mark.generation))
    {
        hv.topic_return = None;
        return None;
    }
    if mark.phase != TopicReturnPhase::Returning || !ui.is_visible() || !ui.is_enabled() || ui.ctx().will_discard() {
        return None;
    }
    // Manual scrolling wins over a deferred return. A loading page cannot
    // restore (or erase) the recorded viewport just by being shorter.
    if io.reader_scroll != 0.0 || ui.input(|i| i.smooth_scroll_delta.y != 0.0 || i.pointer.any_down()) {
        hv.topic_return = None;
        return None;
    }
    let target = mark.target()?;
    let (ticket, since, state) = hv.reader_slots.get(&3)?;
    if ticket.app != app || ticket.app != mark.origin.app()? || ticket.target != target
        || ticket.owner != mark.owner || ticket.login_generation != mark.generation || ticket.language != mark.language
        || !{ let mut load = *state; load.accept_at(since.elapsed()) }
    {
        return None;
    }
    let Ok(ReaderPage::Topics(data)) = io.state.hub.reader(ticket)? else { return None; };
    hv.topic_return.take().map(|mark| mark.planned_scroll(app, &data.topics))
}

fn return_view(hv: &HubView, url: &str) -> Option<View> {
    let fallback = parent(url)?;
    if let Some((clicked, origin)) = &hv.thread_origin
        && clicked == url && origin.app() == fallback.app()
    {
        return Some(origin.clone());
    }
    Some(fallback)
}

// A removed last page can return either an error or an empty result.
// Never request another page until the reader explicitly chooses it.
fn previous(io: &mut Io, ui: &mut Ui, t: &Theme, page: u32, last: u32) -> Option<u32> {
    if page > 1 && super::reader_button(io, ui, t, Some(icons::CARET_LEFT), &t!("Previous")) {
        Some((page - 1).min(last.max(1)))
    } else {
        None
    }
}

pub(super) fn forum(
    hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, forum: &str,
    viewport_scroll: f32, restore: Option<&TopicScroll>,
) {
    let page_key = format!("forum{app}/{forum}");
    let page = hv.pages.get(&page_key).copied().unwrap_or(1).max(1);
    let target = ReaderTarget::Topics { forum: forum.to_owned(), page };
    let data = match hv.reader_page(io, app, target.clone(), false) {
        None => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            w::loading(ui, t, &t!("Loading…"));
            if let Some(p) = previous(io, ui, t, page, page) { hv.pages.insert(page_key, p); }
            return;
        }
        Some(Err(e)) => {
            if reader_error(io, ui, t, &e) { hv.reader_page(io, app, target, true); }
            if let Some(p) = previous(io, ui, t, page, page) { hv.pages.insert(page_key, p); }
            return;
        }
        Some(Ok(ReaderPage::Topics(p))) => p,
        Some(Ok(_)) => {
            if reader_error(io,ui,t,"This discussion isn't available.") {
                hv.reader_page(io,app,target,true);
            }
            return;
        },
    };
    let side = if io.overlay { 220.0 } else { 280.0 };
    columns(
        ui,
        side,
        hv,
        io,
        |ui, hv, io| {
            ui.horizontal(|ui| {
                ui.label(w::text_bold(if data.forum.is_empty() { t!("Discussions").to_string() } else { data.forum.clone() }, 20.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let from = (page as u64 - 1) * data.page_size as u64 + 1;
                    let to = from.saturating_add(data.topics.len().saturating_sub(1) as u64);
                    if !data.topics.is_empty() && to <= data.total {
                        ui.label(w::text(t!("Showing {from}–{to} of {total} topics", from = from, to = to, total = data.total), 12.0, t.text_faint));
                    }
                });
            });
            ui.add_space(6.0);
            let pages = page_count(data.total, data.page_size);
            let rows = unique_topics(app, &data.topics);
            if rows.is_empty() {
                if page == 1 && data.total == 0 {
                    w::empty(ui, t, icons::CHATS, t!("No discussions yet"), t!("Nobody has started a topic here."));
                } else {
                    ui.label(w::text(t!("No results"), 13.0, t.text_dim));
                }
                if super::reader_button(io, ui, t, Some(icons::REFRESH), &t!("Try again")) {
                    hv.reader_page(io, app, target.clone(), true);
                }
            }
            let viewport = ui.clip_rect();
            for topic in rows {
                let (open, bounds) = ui.push_id(("topic", topic.id, &topic.url), |ui| {
                    let top = ui.next_widget_position().y;
                    let open = topic_row(io, ui, t, topic);
                    (open, (top, ui.next_widget_position().y))
                }).inner;
                if let Some((id, url, y)) = restore.and_then(|plan| plan.row.as_ref())
                    && *id == topic.id && *url == topic.url
                    // If the native host must reveal a clipped focus row, let
                    // its existing exact-ID restore own that scroll request.
                    && (!io.native() || (bounds.0 >= viewport.top() && bounds.1 <= viewport.bottom()))
                    && let Some(delta) = row_scroll_delta(bounds.0 - viewport.top(), *y)
                {
                    ui.scroll_with_delta_animation(vec2(0.0, delta), egui::style::ScrollAnimation::none());
                }
                if open && let Some(origin) = hv.current().cloned() {
                    hv.topic_return = TopicReturn::capture(
                        origin.clone(), topic, page, io, viewport_scroll, bounds.0 - viewport.top(),
                    );
                    hv.thread_origin = Some((topic.url.clone(), origin));
                    io.go(View::Thread(topic.url.clone()));
                }
            }
            ui.add_space(10.0);
            let next = if page > pages { previous(io, ui, t, page, pages) } else { reader_pager(io, ui, t, page, pages) };
            if let Some(p) = next {
                hv.pages.insert(page_key.clone(), p);
            }
        },
        |ui, _hv, io| {
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(w::text_bold(t!("SUB FORUMS"), 11.0, t.text_faint));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(w::text_bold(t!("THREADS"), 11.0, t.text_faint));
                    });
                });
                ui.add_space(4.0);
                for f in &data.forums {
                    let target = subforum_target(forum, f);
                    let current = target.is_none();
                    if io.native() {
                    ui.push_id(("subforum-path",app,&f.path),|ui|{
                        let width=ui.available_width();
                        let label_width=(width-70.0).max(1.0);
                        let name=ui.painter().layout(f.name.clone(),w::font_medium(13.0),
                            if current {t.accent}else{t.text},label_width);
                        let height=(name.size().y+10.0).max(30.0);
                        let (r,resp)=ui.allocate_exact_size(vec2(width,height),Sense::click());
                        if current||resp.hovered(){
                            ui.painter().rect_filled(r,t.corner_small(),if current{t.accent.gamma_multiply(0.16)}else{t.surface_hover});
                        }
                        let label_rect=egui::Rect::from_min_size(egui::pos2(r.left()+8.0,r.top()),vec2(label_width,r.height()));
                        ui.painter().with_clip_rect(label_rect).galley(
                            egui::pos2(label_rect.left(),r.center().y-name.size().y/2.0),name,t.text);
                        ui.painter().text(egui::pos2(r.right()-8.0,r.center().y),Align2::RIGHT_CENTER,
                            super::files::group(f.threads),w::font(12.0),t.text_faint);
                        if let Some(path)=target && io.activate(ui,resp.on_hover_cursor(egui::CursorIcon::PointingHand)){
                            io.go(View::Forum{app,forum:path.to_owned()});
                        }
                    });
                    }else{
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
                    if current || resp.hovered() {
                        ui.painter().rect_filled(r, t.corner_small(), if current { t.accent.gamma_multiply(0.16) } else { t.surface_hover });
                    }
                    let name = ui.painter().layout(f.name.clone(), w::font_medium(13.0), if current { t.accent } else { t.text }, r.width() - 70.0);
                    ui.painter().galley(egui::pos2(r.left() + 8.0, r.center().y - name.size().y / 2.0), name, t.text);
                    ui.painter().text(egui::pos2(r.right() - 8.0, r.center().y), Align2::RIGHT_CENTER, super::files::group(f.threads), w::font(12.0), t.text_faint);
                    if let Some(path) = target && io.activate(ui, resp.on_hover_cursor(egui::CursorIcon::PointingHand)) {
                        io.go(View::Forum { app, forum: path.to_owned() });
                    }
                    }
                }
            });
            ui.add_space(10.0);
            ui.label(w::text(t!("Reading only for now: replying and starting topics happen on Steam."), 11.5, t.text_faint));
        },
    );
}

fn row_scroll_delta(current_y: f32, saved_y: f32) -> Option<f32> {
    let delta = saved_y - current_y;
    (delta.is_finite() && delta.abs() > 0.5).then_some(delta)
}

fn topic_galley(ui: &Ui, text: String, font: egui::FontId, color: egui::Color32, width: f32, rows: usize) -> std::sync::Arc<egui::Galley> {
    let mut job = if rows == 1 {
        egui::text::LayoutJob::simple_singleline(text, font, color)
    } else {
        egui::text::LayoutJob::simple(text, font, color, width)
    };
    job.wrap.max_width = width;
    job.wrap.max_rows = rows;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

/// One topic in the list. True when clicked.
fn topic_row(io: &mut Io, ui: &mut Ui, t: &Theme, topic: &hub::Topic) -> bool {
    let width = ui.available_width();
    let content = (width - 46.0).max(1.0);
    let meta_w = (content * 0.45).min(190.0);
    let text_w = (content - meta_w - 8.0).max(1.0);
    let title_text = if topic.pinned { format!("{}: {}", t!("Pinned"), topic.title) } else { topic.title.clone() };
    let title_font = if topic.pinned { w::font_semibold(14.0) } else { w::font_medium(14.0) };
    // Keep the localized pinned prefix when wrapping. Reserve separate
    // vertical space for the author so a second title line cannot cover it.
    let title = topic_galley(ui, title_text.clone(), title_font, t.text, text_w, 2);
    let author = topic_galley(ui, topic.author.clone(), w::font(12.0), t.text_faint, text_w, 1);
    let author_y = (8.0 + title.size().y + 3.0).max(48.0 - author.size().y);
    let height = author_y + author.size().y + 6.0;
    let (r, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let hover = resp.hovered();
    ui.painter().rect_filled(r, CornerRadius::same(3), if hover { t.surface_hover } else if topic.pinned { t.surface } else { t.bg });
    let icon = if topic.locked { icons::LOCK_SIMPLE } else if topic.pinned { icons::PUSH_PIN } else { icons::CHAT };
    ui.painter().text(egui::pos2(r.left() + 18.0, r.center().y), Align2::CENTER_CENTER, icon, w::font(16.0), if topic.pinned { t.accent } else { t.text_faint });
    let left = r.left() + 36.0;
    let text_rect = egui::Rect::from_min_size(egui::pos2(left, r.top()), vec2(text_w, height));
    let clip = ui.painter().with_clip_rect(text_rect);
    let clipped_text = title.elided || author.elided;
    clip.galley(egui::pos2(left, r.top() + 8.0), title, t.text);
    clip.galley(egui::pos2(left, r.top() + author_y), author, t.text_faint);

    // Keep replies and age in separate trailing cells. Localized age and
    // large counts must not draw through either the title or each other.
    let right = r.right() - 10.0;
    let age_text = (topic.last_post > 0).then(|| ui::ago(topic.last_post));
    let age_w = if age_text.is_some() { meta_w * 0.58 } else { 0.0 };
    let reply_w = (meta_w - age_w - if age_text.is_some() { 6.0 } else { 0.0 }).max(1.0);
    let reply_text = format!("{}  {}", icons::CHAT, topic.replies);
    let mut clipped_meta = false;
    let paint_meta = |right: f32, width: f32, text: &str, size: f32, color: egui::Color32| {
        let galley = topic_galley(ui, text.to_owned(), w::font(size), color, width, 1);
        let elided = galley.elided;
        let pos = egui::pos2(right - galley.size().x, r.center().y - galley.size().y / 2.0);
        let cell = egui::Rect::from_min_size(egui::pos2(right - width, r.top()), vec2(width, height));
        ui.painter().with_clip_rect(cell).galley(pos, galley, color);
        elided
    };
    let reply_right = if age_text.is_some() { right - age_w - 6.0 } else { right };
    clipped_meta |= paint_meta(reply_right, reply_w, &reply_text, 12.5, t.text_dim);
    if let Some(age) = &age_text {
        clipped_meta |= paint_meta(right, age_w.max(1.0), age, 12.0, t.text_faint);
    }

    ui.add_space(2.0);
    let resp = if clipped_text || clipped_meta {
        let mut tooltip = format!("{title_text}\n{}\n{reply_text}", topic.author);
        if let Some(age) = age_text {
            tooltip.push('\n');
            tooltip.push_str(&age);
        }
        if !topic.preview.is_empty() {
            tooltip.push_str("\n\n");
            tooltip.push_str(&topic.preview);
        }
        resp.on_hover_text(tooltip)
    } else if !topic.preview.is_empty() {
        resp.on_hover_text(&topic.preview)
    } else {
        resp
    };
    io.activate(ui, resp.on_hover_cursor(egui::CursorIcon::PointingHand))
}

pub(super) fn thread(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, url: &str) {
    let page = hv.pages.get(url).copied().unwrap_or(1).max(1);
    let Some(app) = parent(url).and_then(|v| v.app()) else {
        ui.label(w::text(t!("This discussion isn't available."), 14.0, t.text_dim));
        return;
    };
    let target = ReaderTarget::Thread { url: url.to_owned(), page };
    let data = hv.reader_page(io, app, target.clone(), false);
    let label = match &data {
        Some(Ok(ReaderPage::Thread(d))) if !d.forum.is_empty() => d.forum.clone(),
        _ => t!("Discussions").to_string(),
    };
    if let Some(back) = return_view(hv, url) {
        let response = ui.link(w::text(format!("{}  {label}", icons::CARET_LEFT), 13.0, t.accent));
        if io.activate(ui, response) {
            if io.overlay && hv.stack.iter().rev().nth(1) == Some(&back) {
                hv.stack.pop();
            } else {
                io.go(back);
            }
            return;
        }
    }
    let data = match data {
        None => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            w::loading(ui, t, &t!("Loading…"));
            if let Some(p) = previous(io, ui, t, page, page) { hv.pages.insert(url.to_string(), p); }
            return;
        }
        Some(Err(e)) => {
            if reader_error(io, ui, t, &e) { hv.reader_page(io, app, target, true); }
            if let Some(p) = previous(io, ui, t, page, page) { hv.pages.insert(url.to_string(), p); }
            return;
        }
        Some(Ok(ReaderPage::Thread(t))) => t,
        Some(Ok(_)) => {
            if reader_error(io,ui,t,"This discussion isn't available.") {
                hv.reader_page(io,app,target,true);
            }
            return;
        },
    };
    ui.horizontal(|ui| {
        if data.locked {
            ui.label(w::text(format!("{}  {}", icons::LOCK_SIMPLE, t!("Locked")), 12.5, t.text_faint));
        } else {
            // A viewer can lack reply permission on an open topic. A positive readback
            // does not authorize submitting through this read-only transport.
            let reason = if data.reply_permission == Some(false) { t!("Permission denied") } else { t!("Read only") };
            ui.label(w::text(format!("{}: {}", t!("Reply"), reason), 12.5, t.text_faint));
        }
    });
    ui.add_space(4.0);
    ui.add(egui::Label::new(w::text_bold(&data.title, if io.overlay { 19.0 } else { 24.0 }, t.text)).wrap());
    ui.add_space(10.0);
    if page == 1 {
        post(hv, ui, t, io, &data.op, None, true, None);
        ui.add_space(14.0);
    }
    let pages = page_count(u64::from(data.total), data.page_size);
    if page > pages {
        if data.posts.is_empty() {
            ui.label(w::text(t!("No results"), 13.0, t.text_dim));
        }
        if let Some(p) = previous(io, ui, t, page, pages) {
            hv.pages.insert(url.to_string(), p);
        }
    }
    ui.horizontal(|ui| {
        ui.label(w::text_bold(t!("{n} replies", n = data.total), 13.0, t.text_dim));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if page <= pages && let Some(p) = pager_compact(io, ui, t, page, pages) {
                hv.pages.insert(url.to_string(), p);
            }
        });
    });
    ui.add_space(6.0);
    if thread_replies(hv, ui, t, io, &data, page, i18n::tr(REPLY_WITHOUT_BODY)) {
        hv.reader_page(io, app, target, true);
    }
    if page <= pages && let Some(p) = reader_pager(io, ui, t, page, pages) {
        hv.pages.insert(url.to_string(), p);
    }
}

/// Paint the replies of a loaded page. Only the existing whole-page state can
/// offer a retry; an individual unreadable body is passive.
fn thread_replies(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, data: &hub::Thread, page: u32, empty_reply_label: &str) -> bool {
    if data.posts.is_empty() && data.total > 0 && page <= page_count(u64::from(data.total), data.page_size) {
        ui.label(w::text(i18n::tr_dyn("No comments are visible on this page."), 13.0, t.text_dim));
        return super::reader_button(io, ui, t, Some(icons::REFRESH), &t!("Try again"));
    }
    let first = u64::from(page - 1) * u64::from(data.page_size.max(1));
    for (i, p) in data.posts.iter().enumerate() {
        post(hv, ui, t, io, p, Some(first + i as u64 + 1), false, Some(empty_reply_label));
        ui.add_space(8.0);
    }
    false
}

fn pager_compact(io: &mut Io, ui: &mut Ui, t: &Theme, page: u32, pages: u32) -> Option<u32> {
    if pages <= 1 {
        return None;
    }
    let mut to = None;
    ui.add_enabled_ui(page < pages, |ui| {
        let go = w::icon_button(ui, t, icons::CARET_RIGHT, &t!("Next"), false, 0);
        if io.activate(ui, go) {
            to = Some(page + 1);
        }
    });
    ui.label(w::text(format!("{page} / {pages}"), 12.5, t.text_dim));
    ui.add_enabled_ui(page > 1, |ui| {
        let go = w::icon_button(ui, t, icons::CARET_LEFT, &t!("Previous"), false, 0);
        if io.activate(ui, go) {
            to = Some(page - 1);
        }
    });
    to
}

/// Partition the real body into viewport-sized reading destinations. A
/// passive stop can be clipped; the host scrolls it into view without A.
fn reading_segments(rect:egui::Rect,viewport:f32)->impl Iterator<Item=egui::Rect>{
    let valid=rect.is_finite()&&rect.is_positive()&&viewport.is_finite()&&viewport>0.0;
    let step=if valid{(viewport*0.45).max(24.0).min(viewport)}else{1.0};
    let mut y=rect.top();
    std::iter::from_fn(move||{
        if !valid||y>=rect.bottom(){return None;}
        let bottom=(y+step).min(rect.bottom());
        if bottom<=y{return None;}
        let segment=egui::Rect::from_min_max(egui::pos2(rect.left(),y),egui::pos2(rect.right(),bottom));
        y=bottom;
        Some(segment)
    })
}

const REPLY_WITHOUT_BODY: &str = "Some community content is unavailable.";

fn paint_native_post_body(ui: &mut Ui, t: &Theme, doc: &rich::Doc, empty_reply_label: Option<&str>) {
    if let Some(label) = empty_reply_label.filter(|_| !rich::has_visible_body(doc)) {
        ui.add(egui::Label::new(w::text(label, 13.0, t.text_dim)).wrap());
    } else {
        // The native reader has already stripped all links and filtered media.
        let _ = rich::show(ui, t, doc, 14.0);
    }
}

/// One post: author, time, number and the text.
fn post(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, p: &hub::Post, number: Option<u64>, op: bool, empty_reply_label: Option<&str>) {
    let fill = if op { t.surface } else { t.surface.gamma_multiply(0.6) };
    egui::Frame::new().fill(fill).corner_radius(t.corner_small()).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let avatar = p.avatar.as_ref().filter(|url| !io.native() || super::reader_image(url))
                .cloned().unwrap_or_else(|| model::art::avatar(None));
            let r = w::avatar(ui, t, &avatar, if op { 40.0 } else { 32.0 }, None);
            let name = ui.add(egui::Label::new(w::text_semibold(&p.name, 14.0, if op { t.accent } else { t.text })).sense(Sense::click()));
            if !io.native() && (r.clicked() || name.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()) && p.author != 0 {
                io.go(View::Page("profile".into(), Some(p.author.to_string())));
            }
            if p.time > 0 {
                ui.label(w::text(ui::ago(p.time), 12.0, t.text_faint)).on_hover_text(ui::date(p.time));
            }
            if let Some(n) = number {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(w::text(format!("#{n}"), 12.0, t.text_faint));
                });
            }
        });
        ui.add_space(6.0);
        let doc = super::reader_doc(io, &p.html);
        if io.native() {
            let painted = ui.scope(|ui| paint_native_post_body(ui, t, &doc, empty_reply_label));
            // Native links remain inert as before. Only actual measured text
            // layout supplies a passive reading stop, never a fake action.
            let rect=painted.response.rect;
            let viewport=ui.clip_rect().height();
            let scope=ui.make_persistent_id(("forum-reply-read",p.id,number,op));
            for (part,segment) in reading_segments(rect,viewport).enumerate(){
                let response=ui.interact(segment,scope.with(part),Sense::hover());
                io.reader_text_stop(ui,&response);
            }
        }else if let Some(click) = rich::show(ui, t, &doc, 14.0) {
            hv.follow(io, click);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPIC: &str = "https://steamcommunity.com/app/42/discussions/0/123/";

    #[test]
    fn m46v_late_thread_page_cannot_replace_empty_topic_or_spend_list_return() {
        use super::super::{ReaderAdmission, ReaderVisit, native_reader_owner, note_reader_login};
        use client::{Command, Event, Link, State, state::Phase};
        use client::hub::{Request, Response, TopicPage};

        const OTHER: &str = "https://steamcommunity.com/app/42/discussions/0/456/";
        const LIST_OFFSET: f32 = 284.0;
        let mut state = State::default();
        state.phase = Phase::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 991;
        state.account = "fixture-only".into();
        note_reader_login(&Event::LoggedIn { steam_id: state.steam_id, account: state.account.clone() }, &state);
        let (_, generation) = native_reader_owner(&state).expect("synthetic login");
        let visit = ReaderVisit { app: 42, generation, token: 7 };
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let theme = Theme::default();
        let no_input = |_: &Ui, _: &egui::Response| ReaderAdmission::None;
        let req = |commands: &[Command]| {
            commands.iter().find_map(|c| match c {
                Command::Hub(Request::Reader(ticket)) => Some(ticket.clone()),
                _ => None,
            })
        };
        let accept = |state: &mut State, ticket, data| {
            state.hub.apply(&Response::Reader { ticket, result: Ok(data) });
        };
        let mut hv = HubView::default();
        let list = parent(OTHER).unwrap();
        let from = View::Thread(TOPIC.into());
        let empty = View::Thread(OTHER.into());
        let topic = hub::Topic { id: 456, url: OTHER.into(), ..Default::default() };
        hv.open(list.clone(), true);
        hv.pages.insert(page_key(&list).unwrap(), 2);
        hv.open(from.clone(), false);
        hv.pages.insert(page_key(&from).unwrap(), 2);
        let from_body = hv.reader_body_identity().unwrap();

        let draw = |hv: &mut HubView, state: &State, url: &str| {
            let mut commands = Vec::new();
            let mut focus = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(720.0, 520.0))),
                ..Default::default()
            }, |ui| {
                let mut witness = |_: &Ui, r: &egui::Response| {
                    focus.push(r.id);
                    ReaderAdmission::None
                };
                let mut io = Io::new_witnessed_reader(state, visit, &mut witness, 0.0);
                let view = hv.current().unwrap().clone();
                hv.reader_scroll_area(ui, &view, Some(visit)).show(ui, |ui| {
                    thread(hv, ui, &theme, &mut io, url);
                });
                let (cmd, choice) = io.finish_reader(visit);
                assert!(choice.is_none());
                commands = cmd;
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let labels = out.shapes.into_iter().filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            }).collect::<Vec<_>>();
            (req(&commands), focus, labels)
        };

        let (old_ticket, _, _) = draw(&mut hv, &state, TOPIC);
        let old_ticket = old_ticket.expect("initial thread request");
        assert_eq!(old_ticket.target, ReaderTarget::Thread { url: TOPIC.into(), page: 2 });
        hv.stack.pop();
        let mut input = no_input;
        let io = Io::new_witnessed_reader(&state, visit, &mut input, 0.0);
        hv.topic_return = TopicReturn::capture(list.clone(), &topic, 2, &io, LIST_OFFSET, 62.0);
        hv.open(empty.clone(), false);
        assert_ne!(hv.reader_body_identity(), Some(from_body));

        let (new_ticket, _, _) = draw(&mut hv, &state, OTHER);
        let new_ticket = new_ticket.expect("fresh topic request");
        assert_eq!(new_ticket.target, ReaderTarget::Thread { url: OTHER.into(), page: 1 });
        let late = hub::Thread { title: "Old page two".into(), total: 16, page_size: 15,
            posts: vec![hub::Post { id: 1239, html: "Stale reply".into(), ..Default::default() }], ..Default::default() };
        accept(&mut state, old_ticket.clone(), ReaderPage::Thread(late));
        assert!(matches!(state.hub.reader(&old_ticket),
            Some(Ok(ReaderPage::Thread(old))) if old.title == "Old page two"));
        let (retry, _, labels) = draw(&mut hv, &state, OTHER);
        assert!(retry.is_none());
        assert!(!labels.iter().any(|s| s == "Old page two" || s == "Stale reply"));
        let zero = hub::Thread { title: "Current empty topic".into(), page_size: 15,
            op: hub::Post { id: 456, name: "Current author".into(), html: "Current original".into(), ..Default::default() },
            ..Default::default() };
        accept(&mut state, new_ticket, ReaderPage::Thread(zero));
        let (retry, focus, labels) = draw(&mut hv, &state, OTHER);
        assert!(retry.is_none() && !focus.is_empty());
        assert!(labels.iter().any(|s| s == "Current empty topic"));
        assert!(!labels.iter().any(|s| s == "Old page two" || s == "Stale reply" || s == "#16"));
        assert_eq!(hv.pages.get(OTHER).copied().unwrap_or(1), 1);

        hv.stack.pop();
        hv.observe_topic_return(&list);
        assert_eq!(hv.current(), Some(&list));
        let mut input = no_input;
        let mut io = Io::new_witnessed_reader(&state, visit, &mut input, 0.0);
        let list_target = ReaderTarget::Topics { forum: "discussions/0/".into(), page: 2 };
        assert!(hv.reader_page(&mut io, 42, list_target, false).is_none());
        let list_ticket = req(&io.cmds).unwrap();
        let check_return = |hv: &mut HubView, state: &State| {
            let mut input = no_input;
            let io = Io::new_witnessed_reader(state, visit, &mut input, 0.0);
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                result = ready_return(hv, ui, &io, &list);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            result
        };
        assert!(check_return(&mut hv, &state).is_none());
        let page = TopicPage { topics: vec![topic], total: 16, page_size: 15, ..Default::default() };
        accept(&mut state, list_ticket, ReaderPage::Topics(page));
        let after = check_return(&mut hv, &state).expect("only fresh list may restore");
        assert_eq!(after.offset, LIST_OFFSET);
        assert_eq!(after.row, Some((456, OTHER.into(), 62.0)));
        assert!(check_return(&mut hv, &state).is_none());
        note_reader_login(&Event::LoginCancelled, &state);
    }


    #[test]
    fn w53_forum_native_existing_reply_without_visible_body_is_honest() {
        use super::super::{ReaderAdmission, ReaderVisit};

        let posts = [
            hub::Post { id: 1, name: "U1".into(), html: "[previewyoutube=Synthetic01;full][/previewyoutube]".into(), ..Default::default() },
            hub::Post { id: 2, name: "U2".into(), html: "<p>&nbsp;</p><blockquote>  </blockquote>".into(), ..Default::default() },
            hub::Post {
                id: 3, name: "U3".into(),
                html: format!("{}Deep reply{}Quote tail{}", "<blockquote>".repeat(7), "</blockquote>", "</blockquote>".repeat(6)),
                ..Default::default()
            },
            hub::Post { id: 4, name: "U4".into(), html: "<p>Normal reply</p>".into(), ..Default::default() },
        ];
        // The input is truly media-only, not an already empty parsed document.
        assert!(rich::has_visible_body(&rich::parse(&posts[0].html)));
        let whole_page_hint = i18n::tr_dyn("No comments are visible on this page.");
        for label in [
            i18n::tr_for_language(i18n::Lang::SimplifiedChinese, REPLY_WITHOUT_BODY),
            "Der Inhalt dieser Antwort kann in dieser Ansicht momentan nicht angezeigt werden.",
        ] {
            assert_ne!(label, REPLY_WITHOUT_BODY);
            let thread = hub::Thread { posts: posts.to_vec(), total: posts.len() as u32, page_size: 15, locked: true, ..Default::default() };
            let empty = hub::Thread { total: 3, page_size: 15, locked: true, ..Default::default() };
            for zoom in [1.0, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.set_zoom_factor(zoom);
                let state = client::State::default();
                let t = Theme::default();
                let mut hv = HubView::default();
                let mut frame = |data: &hub::Thread, events| {
                    let mut panel = egui::Rect::NOTHING;
                    let mut stops = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(700.0, 720.0))),
                        events,
                        ..Default::default()
                    }, |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            ui.allocate_ui_with_layout(vec2(180.0, 0.0), Layout::top_down(Align::Min), |ui| {
                                ui.set_width(180.0);
                                panel = egui::Rect::from_min_size(ui.min_rect().min, vec2(180.0, 600.0));
                                ui.set_clip_rect(ui.clip_rect().intersect(panel));
                                let mut witness = |_: &Ui, response: &egui::Response| {
                                    if !response.sense.senses_click() {
                                        stops.push(response.rect);
                                    }
                                    ReaderAdmission::Pointer
                                };
                                let visit = ReaderVisit { app: 42, generation: 5, token: 7 };
                                let mut io = Io::new_witnessed_reader(&state, visit, &mut witness, 0.0);
                                assert!(!thread_replies(&mut hv, ui, &t, &mut io, data, 1, label));
                                assert!(io.actions.is_empty() && io.open.is_empty());
                                let (commands, choice) = io.finish_reader(visit);
                                assert!(commands.is_empty() && choice.is_none());
                            });
                        });
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    (out, panel, stops)
                };
                let (out, panel, stops) = frame(&thread, Vec::new());
                let locate = |needle: &str| out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == needle =>
                        Some((text, shape.clip_rect)),
                    _ => None,
                }).collect::<Vec<_>>();
                let hints = locate(label);
                assert_eq!(hints.len(), 2);
                let normal = locate("Normal reply");
                assert_eq!(normal.len(), 1);
                for (index, (text, clip)) in hints.iter().enumerate() {
                    let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                    assert!(!text.galley.elided);
                    if label.contains("Inhalt") {
                        assert!(text.galley.rows.len() > 1);
                    }
                    assert!(clip.expand(1.0).contains_rect(rect) && panel.expand(1.0).contains_rect(rect));
                    assert!(stops.iter().any(|stop| stop.expand(1.0).contains_rect(rect)));
                    let author = locate(&format!("U{}", index + 1));
                    let number = locate(&format!("#{}", index + 1));
                    assert_eq!((author.len(), number.len()), (1, 1));
                    assert!(number[0].0.pos.y < text.pos.y);
                }
                for number in ["U3", "#3", "U4", "#4"] {
                    assert_eq!(locate(number).len(), 1);
                }
                let deep = locate("Deep reply");
                let tail = locate("Quote tail");
                assert_eq!((deep.len(), tail.len()), (1, 1));
                assert!(hints[0].0.pos.y < hints[1].0.pos.y && hints[1].0.pos.y < deep[0].0.pos.y);
                assert!(deep[0].0.pos.y < tail[0].0.pos.y && tail[0].0.pos.y < normal[0].0.pos.y);
                assert!(locate(whole_page_hint.as_str()).is_empty());
                assert!(locate(i18n::tr("Try again")).is_empty());

                let pos = hints[0].0.pos + vec2(6.0, 6.0);
                for pressed in [true, false] {
                    let _ = frame(&thread, vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos, button: egui::PointerButton::Primary, pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ]);
                }
                let (out, _, stops) = frame(&empty, Vec::new());
                let labels = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                }).collect::<Vec<_>>();
                assert!(labels.contains(&whole_page_hint.as_str()));
                assert!(!labels.contains(&label) && !labels.contains(&"#1") && !labels.contains(&"Normal reply"));
                assert!(stops.is_empty());
            }
        }
    }

    #[test]
    fn w52_native_discussion_long_reply_read_stops_cover_actual_body_without_action() {
        for (height,viewport) in [(2000.0,710.0),(990.0,330.0),(50.0,180.0)]{
            let rect=egui::Rect::from_min_size(egui::pos2(30.0,45.0),vec2(280.0,height));
            let stops=reading_segments(rect,viewport).collect::<Vec<_>>();
            assert_eq!(stops.first().unwrap().top(),rect.top());
            assert_eq!(stops.last().unwrap().bottom(),rect.bottom());
            assert!(stops.iter().all(|r|rect.contains_rect(*r)&&r.height()<=viewport));
            assert!(stops.windows(2).all(|r|r[0].bottom()==r[1].top()));
        }
        assert_eq!(reading_segments(egui::Rect::NOTHING,300.0).count(),0);
    }

    #[test]
    fn escaped_chinese_thread_breadcrumb_preserves_label_and_parent_route() {
        let page = r#"<div class="forum_op "><div class="topic">测试</div></div><script>InitializeForumTopic({"forum_display_name":"\u7efc\u5408\u8ba8\u8bba","forum_url":"https:\/\/steamcommunity.com\/app\/42\/discussions\/0\/"});</script>"#;
        let thread = hub::parse_thread(page).unwrap();
        assert_eq!(thread.forum, "综合讨论");
        assert_eq!(thread.forum_url, "https://steamcommunity.com/app/42/discussions/0/");
        assert_eq!(return_view(&HubView::default(), TOPIC), Some(View::Forum { app: 42, forum: "discussions/0/".into() }));
    }

    #[test]
    fn same_named_subforums_navigate_by_path() {
        let row = |path: &str| hub::Forum { name: "General".into(), path: path.into(), threads: 0 };
        let first = row("discussions/0/");
        let other = row("discussions/7/");
        let trading = row("tradingforum/");
        for active in ["", first.path.as_str()] {
            assert_eq!(subforum_target(active, &first), None);
            assert_eq!(subforum_target(active, &other), Some("discussions/7/"));
            assert_eq!(subforum_target(active, &trading), Some("tradingforum/"));
        }
        assert_eq!(subforum_target(&other.path, &other), None);
        assert_eq!(subforum_target(&other.path, &first), Some("discussions/0/"));
        assert_eq!(subforum_target(&trading.path, &trading), None);
    }

    #[test]
    fn discussion_entry_survives_desktop_reset() {
        let mut hv = HubView::default();
        let root = View::Hub { app: 42, tab: HubTab::Discussions };
        hv.open(root.clone(), true);
        hv.pages.insert(page_key(&root).unwrap(), 3);
        hv.thread_origin = Some((TOPIC.into(), root.clone()));
        hv.open(View::Thread(TOPIC.into()), true);
        assert_eq!(return_view(&hv, TOPIC), Some(root.clone()));
        hv.open(root, true);
        assert!(hv.thread_origin.is_none());
        assert_eq!(hv.pages["forum42/"], 3);
        assert_eq!(page_key(&View::Achievements { app: 42, friend: None }), None);
    }

    #[test]
    fn paged_topic_return_retires_on_route_change_and_only_matches_exact_row() {
        let origin = View::Forum { app: 42, forum: "discussions/0/".into() };
        let make = || TopicReturn {
            origin: origin.clone(),
            id: 123,
            url: TOPIC.to_owned(),
            page: 5,
            owner: 7,
            generation: 11,
            language: "english".into(),
            visit: None,
            scroll: 612.0,
            row_y: 52.0,
            phase: TopicReturnPhase::Opening,
        };
        let row = |id, url: &str| hub::Topic { id, url: url.into(), title: "Same title".into(), ..Default::default() };
        let mut mark = make();
        assert!(mark.observe(&origin));
        assert!(mark.phase == TopicReturnPhase::Opening);
        assert!(mark.observe(&View::Thread(TOPIC.into())));
        assert!(mark.observe(&origin));
        assert!(mark.phase == TopicReturnPhase::Returning);
        assert_eq!(mark.target(), Some(ReaderTarget::Topics { forum: "discussions/0/".into(), page: 5 }));
        let plan = mark.planned_scroll(42, &[row(191, "https://steamcommunity.com/app/42/discussions/0/191/"), row(123, TOPIC)]);
        assert_eq!(plan.offset, 612.0);
        assert_eq!(plan.row, Some((123, TOPIC.into(), 52.0)));
        assert_eq!(mark.planned_scroll(42, &[row(191, "https://steamcommunity.com/app/42/discussions/0/191/")]).offset, 0.0);
        assert!(mark.planned_scroll(42, &[row(123, TOPIC), row(123, TOPIC)]).row.is_none());
        assert!(!mark.observe(&View::Forum { app: 7, forum: "discussions/0/".into() }));
        assert_eq!(row_scroll_delta(92.0, 52.0), Some(-40.0));
        assert_eq!(row_scroll_delta(52.3, 52.0), None);
    }

    #[test]
    fn topic_routes_need_a_unique_confirmed_identity() {
        let row = |id, url: &str| hub::Topic { id, url: url.to_owned(), title: "Same title".into(), ..Default::default() };
        let rows = [
            row(123, TOPIC),
            row(456, "https://steamcommunity.com/app/42/discussions/0/456/"),
            row(1, "https://steamcommunity.com/app/7/discussions/0/1/"),
            row(789, "https://steamcommunity.com/app/42/discussions/0/11/"),
            row(456, "https://steamcommunity.com/app/42/discussions/9/456/"),
            row(0, "https://steamcommunity.com/app/42/discussions/0/100/"),
        ];
        assert_eq!(topic_identity(42, &rows[0]), Some(123));
        assert_eq!(topic_identity(42, &rows[1]), Some(456));
        assert_eq!(topic_identity(42, &rows[2]), None);
        assert_eq!(topic_identity(42, &rows[3]), None);
        assert_eq!(topic_identity(42, &rows[5]), None);
        assert_eq!(unique_topics(42, &rows).iter().map(|topic| topic.id).collect::<Vec<_>>(), [123]);
        assert!(unique_topics(7, &rows[..2]).is_empty());
    }

    #[test]
    fn discussion_parent_never_repairs_external_or_decorated_urls() {
        for url in ["/app/42/discussions/0/123/", "https://example.org/app/42/discussions/0/123/",
            "https://steamcommunity.com/app/42/store/0/1/", &format!("{TOPIC}?q=1"), &format!("{TOPIC}#anchor")]
        {
            assert!(parent(url).is_none());
        }
        let mut hv = HubView::default();
        hv.thread_origin = Some((TOPIC.into(), View::Forum { app: 7, forum: String::new() }));
        assert_eq!(return_view(&hv, TOPIC), Some(View::Forum { app: 42, forum: "discussions/0/".into() }));
    }

    #[test]
    fn w51_topic_row_keeps_long_pinned_title_author_and_metadata_separate() {
        let topic = hub::Topic {
            title: "合成测试：跨行长标题与 unicode 🙂 ".repeat(24),
            author: "很长的作者显示名称 ".repeat(12),
            replies: u32::MAX,
            last_post: 1_700_000_000,
            pinned: true,
            ..Default::default()
        };
        let expected_title = format!("{}: {}", t!("Pinned"), topic.title);
        let reply = format!("{}  {}", icons::CHAT, topic.replies);
        let age = ui::ago(topic.last_post);
        for width in [245.0, 680.0] {
            for zoom in [1.0, 1.25, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.set_zoom_factor(zoom);
                let state = client::State::default();
                let theme = Theme::default();
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 400.0))),
                    ..Default::default()
                }, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(width);
                            let mut io = Io::new(&state, false);
                            assert!(!topic_row(&mut io, ui, &theme, &topic));
                        });
                    });
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let drawn = |label: &str| {
                    out.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => Some((text, s.clip_rect)),
                        _ => None,
                    }).expect("topic text was drawn")
                };
                let (title, title_clip) = drawn(&expected_title);
                let (author, _) = drawn(&topic.author);
                let (_, replies_clip) = drawn(&reply);
                let (_, age_clip) = drawn(&age);
                assert_eq!(title.galley.rows.len(), 2);
                assert!(title.galley.elided);
                assert_eq!(author.galley.rows.len(), 1);
                assert!(title.pos.y + title.galley.size().y <= author.pos.y);
                assert!(author.pos.y + author.galley.size().y <= title_clip.bottom());
                assert!(title_clip.right() <= replies_clip.left());
                assert!(replies_clip.right() <= age_clip.left());
            }
        }
    }

    #[test]
    fn discussion_counts_never_wrap() {
        assert_eq!(page_count(0, 0), 1);
        assert_eq!(page_count(16, 15), 2);
        assert_eq!(page_count(u64::MAX, 1), u32::MAX);
    }
}
