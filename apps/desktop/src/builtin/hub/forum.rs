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
        Some(Ok(_)) => return,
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
            });
            ui.add_space(10.0);
            ui.label(w::text(t!("Reading only for now: replying and starting topics happen on Steam."), 11.5, t.text_faint));
        },
    );
}

/// One topic in the list. True when clicked.
fn topic_row(io: &mut Io, ui: &mut Ui, t: &Theme, topic: &hub::Topic) -> bool {
    let width = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(width, 54.0), Sense::click());
    let hover = resp.hovered();
    ui.painter().rect_filled(r, CornerRadius::same(3), if hover { t.surface_hover } else if topic.pinned { t.surface } else { t.bg });
    let icon = if topic.locked { icons::LOCK_SIMPLE } else if topic.pinned { icons::PUSH_PIN } else { icons::CHAT };
    ui.painter().text(egui::pos2(r.left() + 18.0, r.center().y), Align2::CENTER_CENTER, icon, w::font(16.0), if topic.pinned { t.accent } else { t.text_faint });
    let right_w = 190.0;
    let text_w = (width - 40.0 - right_w).max(80.0);
    let mut title = topic.title.clone();
    if topic.pinned {
        title = format!("{}: {title}", t!("Pinned"));
    }
    let g = ui.painter().layout_no_wrap(title, if topic.pinned { w::font_semibold(14.0) } else { w::font_medium(14.0) }, t.text);
    let g = if g.size().x > text_w { ui.painter().layout(topic.title.clone(), w::font_medium(14.0), t.text, text_w) } else { g };
    let clip = ui.painter().with_clip_rect(egui::Rect::from_min_size(egui::pos2(r.left() + 36.0, r.top()), vec2(text_w, r.height())));
    clip.galley(egui::pos2(r.left() + 36.0, r.top() + 8.0), g, t.text);
    clip.text(egui::pos2(r.left() + 36.0, r.bottom() - 12.0), Align2::LEFT_CENTER, &topic.author, w::font(12.0), t.text_faint);
    // Replies and last post on the right.
    let x = r.right() - 10.0;
    ui.painter().text(egui::pos2(x - 110.0, r.center().y), Align2::RIGHT_CENTER, format!("{}  {}", icons::CHAT, topic.replies), w::font(12.5), t.text_dim);
    if topic.last_post > 0 {
        ui.painter().text(egui::pos2(x, r.center().y), Align2::RIGHT_CENTER, ui::ago(topic.last_post), w::font(12.0), t.text_faint);
    }
    ui.add_space(2.0);
    let resp = if topic.preview.is_empty() { resp } else { resp.on_hover_text(&topic.preview) };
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
        Some(Ok(_)) => return,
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
        if let Some(click) = rich::show(ui, t, &doc, 14.0) {
            hv.follow(io, click);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPIC: &str = "https://steamcommunity.com/app/42/discussions/0/123/";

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
    fn discussion_counts_never_wrap() {
        assert_eq!(page_count(0, 0), 1);
        assert_eq!(page_count(16, 15), 2);
        assert_eq!(page_count(u64::MAX, 1), u32::MAX);
    }
}
