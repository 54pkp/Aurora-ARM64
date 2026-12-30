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

pub(super) fn forum(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, forum: &str) {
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
            if data.topics.is_empty() {
                if page == 1 && data.total == 0 {
                    w::empty(ui, t, icons::CHATS, t!("No discussions yet"), t!("Nobody has started a topic here."));
                } else {
                    ui.label(w::text(t!("No results"), 13.0, t.text_dim));
                }
            }
            for topic in &data.topics {
                if parent(&topic.url).and_then(|v| v.app()) == Some(app) && ui.push_id(topic.id, |ui| topic_row(io, ui, t, topic)).inner {
                    hv.thread_origin = hv.current().cloned().map(|v| (topic.url.clone(), v));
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
        post(hv, ui, t, io, &data.op, None, true);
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
    let first = u64::from(page - 1) * u64::from(data.page_size.max(1));
    if data.posts.is_empty() && data.total>0 && page<=pages {
        ui.label(w::text(i18n::tr_dyn("No comments are visible on this page."),13.0,t.text_dim));
    }
    for (i, p) in data.posts.iter().enumerate() {
        post(hv, ui, t, io, p, Some(first + i as u64 + 1), false);
        ui.add_space(8.0);
    }
    if page <= pages && let Some(p) = reader_pager(io, ui, t, page, pages) {
        hv.pages.insert(url.to_string(), p);
    }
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

/// One post: author, time, number and the text.
fn post(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, p: &hub::Post, number: Option<u64>, op: bool) {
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
            let painted=ui.scope(|ui|rich::show(ui,t,&doc,14.0));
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
                out.textures_delta.clear();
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
