//! Shared files: the hub's All / Screenshots / Artwork / Videos / News tabs,
//! the guide list, and the page of one Workshop item, screenshot or guide.

use std::collections::HashSet;

use super::{FILM, HubTab, HubView, IMAGES, Io, ListState, NEWSPAPER, THUMBS_DOWN, View, author, columns, error, file_query, pager, rich, stars};
use super::{GuideAction, ReaderAction, ReaderHit, guide_entry_matches};
use client::Command;
use client::hub::{self, FileEntry, FileKind, Request};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Stroke, Ui, vec2};
use i18n::t;
use model::AppId;
use ui::{Theme, icons, widgets as w};

/// Steam's standard guide categories (the tag values stay in English).
const GUIDE_CATEGORIES: [&str; 17] = [
    "Achievements",
    "Characters",
    "Classes",
    "Co-op",
    "Crafting",
    "Game Modes",
    "Gameplay Basics",
    "Loot",
    "Maps or Levels",
    "Modding or Configuration",
    "Multiplayer",
    "Secrets",
    "Story or Lore",
    "Trading",
    "Walkthroughs",
    "Weapons",
    "Workshop",
];

fn category_label(tag: &str) -> String {
    match tag {
        "Achievements" => t!("Achievements"),
        "Characters" => t!("Characters"),
        "Classes" => t!("Classes"),
        "Co-op" => t!("Co-op"),
        "Crafting" => t!("Crafting"),
        "Game Modes" => t!("Game Modes"),
        "Gameplay Basics" => t!("Gameplay Basics"),
        "Loot" => t!("Loot"),
        "Maps or Levels" => t!("Maps or Levels"),
        "Modding or Configuration" => t!("Modding or Configuration"),
        "Multiplayer" => t!("Multiplayer"),
        "Secrets" => t!("Secrets"),
        "Story or Lore" => t!("Story or Lore"),
        "Trading" => t!("Trading"),
        "Walkthroughs" => t!("Walkthroughs"),
        "Weapons" => t!("Weapons"),
        "Workshop" => t!("Workshop"),
        other => return other.to_string(),
    }
    .to_string()
}

fn kind_label(kind: FileKind) -> String {
    match kind {
        FileKind::Screenshots => t!("Screenshot"),
        FileKind::Art => t!("Artwork"),
        FileKind::Videos => t!("Video"),
        FileKind::Guides => t!("Guide"),
        FileKind::Items | FileKind::Collections => t!("Workshop"),
    }
    .to_string()
}

fn tab_kind(tab: HubTab) -> FileKind {
    match tab {
        HubTab::Artwork => FileKind::Art,
        HubTab::Videos => FileKind::Videos,
        HubTab::Guides => FileKind::Guides,
        HubTab::Workshop => FileKind::Items,
        _ => FileKind::Screenshots,
    }
}

// A failed second page must never retry the already loaded first page.
// Preserve the original language, filters, kind and page together.
struct FailedFiles {
    query: hub::FileQuery,
    error: String,
}

impl FailedFiles {
    fn remember(first: &mut Option<Self>, query: hub::FileQuery, error: &str) {
        first.get_or_insert_with(|| Self { query, error: error.to_owned() });
    }

    fn show(self, hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io) {
        if error(ui, t, &self.error) && ui.ctx().current_pass_index() == 0 {
            hv.retry(io, Request::Files(self.query));
        }
    }
}

#[cfg(test)]
#[test]
fn hub_files_retry_keeps_the_first_failed_query_intact() {
    let mut failed = None;
    let list = ListState::default();
    let query = |page| file_query(42, FileKind::Art, &list, 24, page, "schinese".into());
    FailedFiles::remember(&mut failed, query(2), "page two");
    FailedFiles::remember(&mut failed, query(3), "page three");
    let failure = failed.unwrap();
    assert_eq!(failure.error, "page two");
    assert_eq!(failure.query.key(), query(2).key());
    assert_ne!(failure.query.key(), query(1).key());
}

fn append_file_page(items: &mut Vec<FileEntry>, seen: &mut HashSet<u64>, page: &[FileEntry]) {
    items.extend(page.iter().filter(|entry| seen.insert(entry.id)).cloned());
}

fn has_more_file_pages(pages: u32, per_page: u32, total: u64) -> bool {
    pages < u32::MAX && u64::from(pages.max(1)) * u64::from(per_page) < total
}

/// Load `pages` pages of a query (for "load more" lists); returns what's loaded.
fn load_pages(hv: &mut HubView, io: &mut Io, app: AppId, kind: FileKind, l: &ListState, per_page: u32, pages: u32) -> (Vec<FileEntry>, u64, bool, Option<FailedFiles>) {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut total = 0;
    let mut loading = false;
    let mut err = None;
    for page in 1..=pages.max(1) {
        let q = file_query(app, kind, l, per_page, page, io.lang());
        let key = q.key();
        match io.state.hub.files.get(&key) {
            Some(Ok(p)) => {
                total = p.total;
                append_file_page(&mut items, &mut seen, &p.items);
            }
            Some(Err(e)) => FailedFiles::remember(&mut err, q, e),
            None => {
                loading = true;
                hv.ask(io, key, false, || Request::Files(q));
            }
        }
    }
    (items, total, loading, err)
}

pub(super) fn hub_tab(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, tab: HubTab) {
    match tab {
        HubTab::All => all(hv, ui, t, io, app),
        HubTab::News => news(hv, ui, t, io, app),
        HubTab::Screenshots | HubTab::Artwork | HubTab::Videos => media_tab(hv, ui, t, io, app, tab),
        // These have their own pages.
        HubTab::Guides => guides(hv, ui, t, io, app),
        HubTab::Discussions | HubTab::Workshop => {}
    }
}

/// The default SteamGameMode All tab reads only public screenshots and artwork
/// through scoped native Reader receipts. The full workshop/browser routes and
/// mutation-capable item renderer are deliberately not available here.
pub(super) fn public_media_all(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId) {
    for kind in [FileKind::Screenshots, FileKind::Art] {
        ui.push_id(("public-media-section", app, kind), |ui| {
            public_media_section(hv, ui, t, io, app, kind);
        });
        ui.add_space(18.0);
    }
}

fn public_media_retry(ui: &mut Ui, t: &Theme, io: &mut Io, ticket: hub::ReaderTicket) {
    let button = w::button(ui, t, Some(icons::REFRESH), &t!("Try again"), w::Kind::Secondary, w::Size::Sm);
    if let Some(hit) = io.media_hit(ui, &button) {
        io.offer_reader(hit, ReaderAction::MediaRetry { ticket });
    }
}

fn public_media_section(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, kind: FileKind) {
    ui.label(w::text_semibold(kind_label(kind), 20.0, t.text));
    ui.add_space(6.0);
    let (ticket, page) = match hv.read_public_media(io, app, kind) {
        None => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            return w::loading(ui, t, &t!("Loading…"));
        }
        Some(Err(message)) => {
            ui.label(w::text(i18n::tr_dyn(&message), 14.0, t.text_dim));
            if let Some(ticket) = hv.active_media_ticket(kind) {
                ui.horizontal_wrapped(|ui| {
                    public_media_retry(ui, t, io, ticket.clone());
                    let current = hv.media_page_number(app, kind);
                    if current > 1 {
                        let back = w::button(ui, t, Some(icons::CARET_LEFT), &t!("Previous"), w::Kind::Secondary, w::Size::Sm);
                        if let Some(hit) = io.media_hit(ui, &back) {
                            io.offer_reader(hit, ReaderAction::MediaPage { page: current - 1, ticket });
                        }
                    }
                });
            }
            return;
        }
        Some(Ok(receipt)) => receipt,
    };
    if page.genuine_empty() {
        ui.label(w::text(t!("Nothing here yet"), 15.0, t.text_dim));
    } else if page.items.is_empty() {
        // Rejected/malformed/missing rows or a live list shrinking on a later
        // page are not evidence that this community has never shared anything.
        ui.label(w::text(t!("No public content on this page."), 15.0, t.text_dim));
    } else {
        let gap = 14.0;
        let width = ui.available_width().max(1.0);
        let cols = (((width + gap) / (240.0 + gap)).floor() as usize).clamp(1, 4);
        let cw = ((width - gap * (cols - 1) as f32) / cols as f32).max(1.0);
        for row in page.items.chunks(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for entry in row {
                    ui.push_id(("public-media-card", app, kind, page.page, entry.id), |ui| {
                        ui.vertical(|ui| {
                            if let Some(hit) = public_media_card(ui, t, io, entry, cw) {
                                io.offer_reader(hit, ReaderAction::MediaOpen { entry: entry.clone(), ticket: ticket.clone() });
                            }
                        });
                    });
                }
            });
            ui.add_space(gap);
        }
    }
    if page.incomplete {
        ui.label(w::text(t!("Some community content is unavailable."), 14.0, t.text_dim));
        public_media_retry(ui, t, io, ticket.clone());
    }
    let max_page = page.total.div_ceil(hub::PUBLIC_MEDIA_PAGE_SIZE).clamp(1, hub::PUBLIC_MEDIA_MAX_PAGE);
    if page.page > 1 || page.next_page().is_some() {
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(page.page > 1, |ui| {
                let resp = w::button(ui, t, Some(icons::CARET_LEFT), &t!("Previous"), w::Kind::Secondary, w::Size::Sm);
                if let Some(hit) = io.media_hit(ui, &resp) {
                    io.offer_reader(hit, ReaderAction::MediaPage { page: page.page - 1, ticket: ticket.clone() });
                }
            });
            // The total may have shrunk; don't invent a page count.
            let caption = if page.page > max_page { t!("Page {page}", page = page.page) }
                else { t!("Page {page} of {pages}", page = page.page, pages = max_page) };
            ui.label(w::text(caption, 13.0, t.text_dim));
            ui.add_enabled_ui(page.next_page().is_some(), |ui| {
                let resp = w::button(ui, t, Some(icons::CARET_RIGHT), &t!("Next"), w::Kind::Secondary, w::Size::Sm);
                if let Some(hit) = io.media_hit(ui, &resp)
                    && let Some(next) = page.next_page()
                {
                    io.offer_reader(hit, ReaderAction::MediaPage { page: next, ticket: ticket.clone() });
                }
            });
        });
    }
}

fn public_media_picture(ui: &Ui, t: &Theme, rect: Rect, url: &str) {
    if !ui.is_rect_visible(rect) { return; }
    // Defence at the actual loader boundary. No link, raw URL, profile or
    // unverified image is handed to a browser or any other handler.
    if hub::public_media_url(url).is_none() || !super::reader_image(url) {
        w::placeholder(ui, t, rect, &t!("Image unavailable"), t.corner_small());
        return;
    }
    ui.painter().rect_filled(rect, t.corner_small(), t.raised);
    if !w::paint_contain(ui, rect, url, Align2::CENTER_CENTER) {
        match w::image_state(ui, url) {
            w::ImageState::Loading => w::skeleton(ui, t, rect, t.corner_small()),
            _ => w::placeholder(ui, t, rect, &t!("Image unavailable"), t.corner_small()),
        }
    }
}

fn public_media_card(ui: &mut Ui, t: &Theme, io: &mut Io, entry: &hub::PublicMediaEntry, width: f32) -> Option<ReaderHit> {
    egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).show(ui, |ui| {
        ui.set_width(width);
        let title = if entry.title.trim().is_empty() { kind_label(entry.kind) } else { entry.title.clone() };
        let (rect, response) = ui.allocate_exact_size(vec2(width, (width * 9.0 / 16.0).max(1.0)), Sense::click());
        public_media_picture(ui, t, rect, &entry.preview);
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.hovered() {
            ui.painter().rect_stroke(rect, t.corner_small(), Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
        }
        let hit = io.media_hit(ui, &response);
        ui.add(egui::Label::new(w::text_semibold(title, 14.0, t.text)).truncate());
        hit
    }).inner
}

pub(super) fn public_media_detail(ui: &mut Ui, t: &Theme, io: &mut Io, selection: &super::MediaSelection) {
    let entry = &selection.entry;
    let title = if entry.title.trim().is_empty() { kind_label(entry.kind) } else { entry.title.clone() };
    let back = w::button(ui, t, Some(icons::BACK), &t!("Back"), w::Kind::Secondary, w::Size::Sm);
    if let Some(hit) = io.media_hit(ui, &back) {
        io.offer_reader(hit, ReaderAction::MediaClose { ticket: selection.ticket.clone() });
    }
    ui.add_space(8.0);
    ui.label(w::text_semibold(title, 22.0, t.text));
    ui.label(w::text(kind_label(entry.kind), 14.0, t.text_dim));
    let width = ui.available_width().max(1.0);
    let h = (width * 9.0 / 16.0).clamp(1.0, 460.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    public_media_picture(ui, t, rect, &entry.image);
}

/// The hub's front: this week's most popular of everything, mixed like Steam's.
fn all(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId) {
    let l = ListState::default();
    let sets = [(FileKind::Screenshots, 12), (FileKind::Art, 8), (FileKind::Guides, 4), (FileKind::Videos, 4), (FileKind::Items, 4)];
    let mut lists: Vec<(FileKind, Vec<FileEntry>)> = Vec::new();
    let mut loading = false;
    let mut failed = None;
    for (kind, n) in sets {
        let (items, _, busy, error) = load_pages(hv, io, app, kind, &l, n, 1);
        failed = failed.or(error);
        loading |= busy;
        lists.push((kind, items));
    }
    // Interleave: two screenshots, then one of the others, and so on.
    let mut mixed: Vec<(FileKind, FileEntry)> = Vec::new();
    let mut idx = vec![0usize; lists.len()];
    loop {
        let before = mixed.len();
        for (i, take) in [(0, 2), (1, 1), (2, 1), (0, 1), (3, 1), (1, 1), (4, 1)] {
            for _ in 0..take {
                if let Some(e) = lists[i].1.get(idx[i]) {
                    mixed.push((lists[i].0, e.clone()));
                    idx[i] += 1;
                }
            }
        }
        if mixed.len() == before {
            break;
        }
    }
    ui.horizontal(|ui| {
        ui.label(w::caption_text(&t, t!("MOST POPULAR THIS WEEK")));
    });
    ui.add_space(4.0);
    if mixed.is_empty() && failed.is_none() {
        if loading {
            w::loading(ui, t, &t!("Loading…"));
        } else {
            w::empty(ui, t, icons::USERS, t!("Nothing here yet"), t!("This game's community hasn't shared anything yet."));
        }
        return;
    }
    if !mixed.is_empty() {
        grid(hv, ui, t, io, &mixed, 300.0);
    }
    if let Some(failure) = failed {
        failure.show(hv, ui, t, io);
    }
}

fn grid(_hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, items: &[(FileKind, FileEntry)], card_w: f32) {
    let gap = 14.0;
    let cols = (((ui.available_width() + gap) / (card_w + gap)).floor() as usize).max(1);
    let cw = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
    for row in items.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (kind, e) in row {
                if ui.vertical(|ui| card(ui, t, io, *kind, e, cw)).inner {
                    io.go(View::Item(e.id));
                }
            }
        });
        ui.add_space(gap);
    }
}

/// One tile of shared content: picture, title, author, votes.
fn card(ui: &mut Ui, t: &Theme, io: &mut Io, kind: FileKind, e: &FileEntry, width: f32) -> bool {
    let mut open = false;
    egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).show(ui, |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 4.0;
        let (img, resp) = ui.allocate_exact_size(vec2(width, width * 9.0 / 16.0), Sense::click());
        if ui.is_rect_visible(img) {
            let radius = CornerRadius { nw: t.corner_small().nw, ne: t.corner_small().ne, sw: 0, se: 0 };
            let url = e
                .preview
                .as_deref()
                .and_then(|u| crate::links::validate_http_url(u).map(|_| u.to_string()))
                .or_else(|| e.image.as_deref().and_then(|u| crate::links::validate_http_url(u).map(|_| u.to_string())))
                .or_else(|| e.youtube.as_deref().and_then(crate::links::valid_youtube_id).map(|y| format!("https://img.youtube.com/vi/{y}/hqdefault.jpg")));
            match &url {
                Some(u) => w::image_or_skeleton(ui, t, img, u, radius),
                None => w::placeholder(ui, t, img, &e.title, radius),
            }
            if e.spoiler {
                ui.painter().rect_filled(img, radius, Color32::from_black_alpha(230));
                ui.painter().text(img.center(), Align2::CENTER_CENTER, t!("Spoiler"), w::font_semibold(15.0), t.text_dim);
            }
            if kind == FileKind::Videos {
                ui.painter().circle_filled(img.center(), 22.0, Color32::from_black_alpha(170));
                ui.painter().text(img.center(), Align2::CENTER_CENTER, icons::PLAY, w::font(18.0), Color32::WHITE);
            }
            // What it is, top left.
            let label = kind_label(kind);
            let g = ui.painter().layout_no_wrap(label.to_uppercase(), w::font_bold(10.0), Color32::WHITE);
            let chip = Rect::from_min_size(img.min + vec2(8.0, 8.0), g.size() + vec2(12.0, 6.0));
            ui.painter().rect_filled(chip, CornerRadius::same(3), Color32::from_black_alpha(170));
            ui.painter().galley(chip.min + vec2(6.0, 3.0), g, Color32::WHITE);
            if resp.hovered() {
                ui.painter().rect_stroke(img, radius, Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
            }
        }
        open |= resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
        egui::Frame::new().inner_margin(egui::Margin { left: 10, right: 10, top: 4, bottom: 10 }).show(ui, |ui| {
            ui.set_width((width - 20.0).max(0.0));
            let title = if e.title.trim().is_empty() { e.description.lines().next().unwrap_or_default().to_string() } else { e.title.clone() };
            if !title.trim().is_empty() && ui.add(egui::Label::new(w::text_semibold(title, 13.5, t.text)).truncate().sense(Sense::click())).clicked() {
                open = true;
            }
            if kind == FileKind::Guides || kind == FileKind::Items {
                stars(ui, t, e.votes_up, e.votes_down, 11.5);
            }
            ui.horizontal(|ui| {
                author(ui, t, io, e.creator, "", 20.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if e.comments > 0 {
                        ui.label(w::text(format!("{}  {}", icons::CHAT, e.comments), 11.5, t.text_faint));
                    }
                    ui.label(w::text(format!("{}  {}", icons::THUMBS_UP, e.votes_up), 11.5, t.text_faint));
                });
            });
        });
    });
    open
}

/// Popular / newest controls shared by the media tabs and guides.
fn sort_bar(ui: &mut Ui, t: &Theme, l: &mut ListState, sorts: &[(u32, String)]) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        for (sort, label) in sorts {
            if w::chip(ui, t, label, l.sort == *sort && l.submitted.is_empty()).clicked() {
                l.sort = *sort;
                l.submitted.clear();
                l.search.clear();
                changed = true;
            }
        }
        if l.sort == 3 && l.submitted.is_empty() {
            ui.add_space(6.0);
            let before = l.days;
            w::segmented(ui, t, &mut l.days, &[(1, &t!("Today")), (7, &t!("Week")), (30, &t!("Month")), (90, &t!("3 months")), (365, &t!("Year"))]);
            changed |= before != l.days;
        }
    });
    changed
}

fn media_tab(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, tab: HubTab) {
    let kind = tab_kind(tab);
    let mut l = hv.lists.entry((app, tab)).or_default().clone();
    let sorts = [(3, t!("Most popular").to_string()), (1, t!("Most recent").to_string()), (0, t!("Most liked").to_string())];
    if sort_bar(ui, t, &mut l, &sorts) {
        l.page = 1;
    }
    hv.lists.insert((app, tab), l.clone());
    ui.add_space(10.0);
    let per = 24;
    let pages = l.page.max(1);
    let (items, total, loading, err) = load_pages(hv, io, app, kind, &l, per, pages);
    if items.is_empty() {
        if let Some(failure) = err {
            failure.show(hv, ui, t, io);
        } else if loading {
            w::loading(ui, t, &t!("Loading…"));
        } else {
            let icon = match kind {
                FileKind::Videos => FILM,
                FileKind::Art => IMAGES,
                _ => icons::CAMERA,
            };
            w::empty(ui, t, icon, t!("Nothing here yet"), t!("This game's community hasn't shared anything yet."));
        }
        return;
    }
    let mixed: Vec<(FileKind, FileEntry)> = items.into_iter().map(|e| (kind, e)).collect();
    grid(hv, ui, t, io, &mixed, 280.0);
    if let Some(failure) = err {
        failure.show(hv, ui, t, io);
    } else if loading || has_more_file_pages(pages, per, total) {
        ui.vertical_centered(|ui| {
            if loading {
                ui.add(egui::Spinner::new().color(t.accent));
            } else if w::button(ui, t, Some(icons::CARET_DOWN), t!("Show more"), w::Kind::Secondary, w::Size::Md).clicked() {
                if let Some(l) = hv.lists.get_mut(&(app, tab)) {
                    l.page += 1;
                }
            }
        });
    }
}

/// The game's news, newest first; a post opens right here.
fn news(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId) {
    let owner = io.state.steam_id;
    let lang = io.lang();
    let demo = io.state.account == "demo";
    let online = io.state.online() && io.state.phase == client::state::Phase::LoggedIn && !demo;
    let read = io.state.hub.news_read(owner, app, &lang, hub::NEWS_LIST, demo);
    if let Some(wait) = read.wait.or(read.retry_wait) {
        ui.ctx().request_repaint_after(wait.min(std::time::Duration::from_secs(60)));
    }
    if read.wait.is_some() && online {
        return w::loading(ui, t, t!("Loading…"));
    }
    let list = match read.result.as_deref() {
        None if online => {
            if let Some(request) = io.state.hub.request_news(owner, app, &lang, hub::NEWS_LIST, false) {
                io.send(Command::Hub(request));
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(15));
            }
            return w::loading(ui, t, t!("Loading…"));
        }
        None => return w::empty(ui, t, NEWSPAPER, t!("Steam offline"), t!("This page needs a connection to Steam.")),
        Some(Err(e)) => {
            if read.region {
                w::empty(ui, t, NEWSPAPER, t!("Article unavailable"), t!("Steam reports that this content is restricted in your region."));
            } else if online && read.can_retry() {
                if error(ui, t, e) {
                    if let Some(request) = io.state.hub.request_news(owner, app, &lang, hub::NEWS_LIST, true) {
                        io.send(Command::Hub(request));
                    }
                }
            } else {
                w::empty(ui, t, NEWSPAPER, t!("Couldn't load news"), t!("Check back later."));
            }
            return;
        }
        Some(Ok(l)) if l.is_empty() => return w::empty(ui, t, NEWSPAPER, t!("No news yet"), t!("This game hasn't posted any news.")),
        Some(Ok(l)) => l,
    };
    for n in list.iter().take(hub::NEWS_LIST as usize) {
        let open = hv.news_open.as_deref() == Some(n.id.as_str());
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let head = ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(w::text_bold(n.feed.to_uppercase(), 10.5, t.accent));
                    ui.add(egui::Label::new(w::text_bold(&n.title, 17.0, t.text)).wrap());
                    let by = if n.author.is_empty() { ui::date(n.time) } else { format!("{} · {}", ui::date(n.time), n.author) };
                    ui.label(w::text(by, 12.0, t.text_faint));
                });
            });
            let toggle = head.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            ui.add_space(6.0);
            let doc = rich::parse(&n.contents);
            if open {
                if let Some(click) = rich::show(ui, t, &doc, 14.0) {
                    hv.follow(io, click);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if w::button(ui, t, Some(icons::CARET_UP), t!("Show less"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        hv.news_open = None;
                    }
                    if n.external && !n.url.is_empty() && w::button(ui, t, Some(icons::EXTERNAL), t!("Read on the original site"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        crate::links::open_http(&n.url);
                    }
                });
            } else {
                // First picture and a few lines, like Steam's news list.
                let img = doc.blocks.iter().find_map(|b| if let rich::Block::Image(u) = b { Some(u.clone()) } else { None });
                ui.horizontal_top(|ui| {
                    if let Some(u) = &img {
                        let (r, _) = ui.allocate_exact_size(vec2(200.0, 112.0), Sense::hover());
                        w::image_or_skeleton(ui, t, r, u, CornerRadius::same(4));
                        ui.add_space(10.0);
                    }
                    let plain = hub::strip_tags(&n.contents.replace("[", "<").replace("]", ">"));
                    let short: String = plain.chars().take(320).collect();
                    ui.add(egui::Label::new(w::text(if plain.len() > short.len() { format!("{short}…") } else { short }, 13.0, t.text_dim)).wrap());
                });
                ui.add_space(6.0);
                if w::button(ui, t, Some(icons::CARET_DOWN), t!("Read more"), w::Kind::Ghost, w::Size::Sm).clicked() || toggle {
                    hv.news_open = Some(n.id.clone());
                }
            }
        });
        ui.add_space(10.0);
    }
}

/// A game's guides: sort, time range, search, categories, like Steam's.
pub(super) fn guides(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId) {
    let mut l = hv.lists.entry((app, HubTab::Guides)).or_default().clone();
    let mut changed = false;
    let sorts = [(3, t!("Most popular").to_string()), (0, t!("Top rated").to_string()), (1, t!("Most recent").to_string()), (21, t!("Recently updated").to_string())];
    let search = |ui: &mut Ui, l: &mut ListState, width: f32| {
        let r = w::search(ui, t, &mut l.search, &t!("Search guides"), width);
        r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
    };
    // Search beside the sorts when there's room, under them otherwise.
    if io.native() {
        native_guide_controls(hv, ui, t, io, &mut l, &sorts);
    } else {
        if ui.available_width() >= 1150.0 {
            ui.horizontal(|ui| {
                changed |= sort_bar(ui, t, &mut l, &sorts);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if search(ui, &mut l, 260.0) {
                        l.submitted = l.search.trim().to_string();
                        changed = true;
                    }
                });
            });
        } else {
            changed |= sort_bar(ui, t, &mut l, &sorts);
            ui.add_space(4.0);
            if search(ui, &mut l, 300.0) {
                l.submitted = l.search.trim().to_string();
                changed = true;
            }
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            ui.label(w::caption_text(t, t!("CATEGORY")));
            for tag in GUIDE_CATEGORIES {
                let on = l.tags.contains(tag);
                if w::chip(ui, t, &category_label(tag), on).clicked() {
                    if on { l.tags.remove(tag); } else { l.tags.insert(tag.to_owned()); }
                    changed = true;
                }
            }
            ui.add_space(8.0);
            changed |= w::toggle_chip(ui, t, &t!("Only in my language"), &mut l.my_language).clicked();
        });
    }
    if changed {
        l.page = 1;
    }
    hv.lists.insert((app, HubTab::Guides), l.clone());
    ui.add_space(12.0);
    let per = 20;
    let q = file_query(app, FileKind::Guides, &l, per, l.page, io.lang());
    let target = hub::ReaderTarget::Guides(q);
    let page = match hv.reader_page(io, app, target.clone(), false) {
        None => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            return w::loading(ui, t, &t!("Loading…"));
        }
        Some(Err(e)) => {
            if super::reader_error(io, ui, t, &e) {
                if io.native() {
                    if let Some(hit) = io.reader_hit.take() {
                        io.offer_reader(hit, ReaderAction::Filter(GuideAction::Retry));
                    }
                } else {
                    hv.reader_page(io, app, target, true);
                }
            }
            return;
        }
        Some(Ok(hub::ReaderPage::Guides(page))) => page,
        Some(Ok(_)) => return,
    };
    let pages = page.total.div_ceil(per as u64).clamp(1, 1000) as u32;
    let mut seen = HashSet::new();
    let items: Vec<_> = page.items.iter().filter(|entry| {
        !io.native() || (guide_entry_matches(app, entry) && seen.insert((entry.id, entry.creator)))
    }).collect();
    if items.is_empty() {
        w::empty(ui, t, icons::BOOKS, t!("No guides found"), t!("Try another category or search."));
    } else {
        let gap = 14.0;
        let card_w = 240.0;
        let cols = (((ui.available_width() + gap) / (card_w + gap)).floor() as usize).max(1);
        let cw = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
        for row in items.chunks(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &g in row {
                    let picked = ui.push_id(("reader_guide", g.id, g.creator), |ui| {
                        ui.vertical(|ui| guide_tile(ui, t, io, g, cw)).inner
                    }).inner;
                    if let Some(picked) = picked { hv.open_guide(io, g, picked); }
                }
            });
            ui.add_space(gap);
        }
    }
    if io.native() {
        native_guide_pager(ui, t, io, l.page, pages);
    } else if let Some(next) = super::reader_pager(io, ui, t, l.page, pages)
        && let Some(saved) = hv.lists.get_mut(&(app, HubTab::Guides))
    {
        saved.page = next;
    }
}

fn guide_search_editor(
    ui: &mut Ui, t: &Theme, query: &mut String, labels: (&str, &str, &str),
) -> (egui::Response, egui::Response, egui::Response) {
    let (hint, search, cancel) = labels;
    let available = ui.available_width().min(ui.clip_rect().right() - ui.next_widget_position().x);
    let button_pad = t.native_metrics.map(|m| m.padding[1].max(m.padding[3])).unwrap_or(12.0);
    let button_width = |label: &str| ui.painter().layout_no_wrap(
        label.to_owned(), w::font_medium(13.0), t.text,
    ).size().x + 2.0 * button_pad;
    let spare = available - button_width(search) - button_width(cancel)
        - 2.0 * ui.spacing().item_spacing.x - 1.0;
    let buttons = |ui: &mut Ui| (
        w::button(ui, t, None, search, w::Kind::Secondary, w::Size::Sm),
        w::button(ui, t, None, cancel, w::Kind::Ghost, w::Size::Sm),
    );
    if spare >= 160.0 {
        ui.horizontal(|ui| {
            let field = w::search(ui, t, query, hint, spare.min(300.0));
            let (submit, cancel) = buttons(ui);
            (field, submit, cancel)
        }).inner
    } else {
        let field = w::search(ui, t, query, hint, available.clamp(0.0, 300.0));
        // Wrapped rows must advance even when two long translated buttons
        // cannot share a line. Register their original response IDs.
        let (submit, cancel) = ui.horizontal_wrapped(buttons).inner;
        (field, submit, cancel)
    }
}

#[test]
fn w53_native_guide_search_actions_remain_fully_visible_on_narrow_translated_rows() {
    for scale in [1.0, 1.42, 1.5] {
        for width in [360.0, 480.0, 640.0] {
            for labels in [
                ("Search guides", "Search", "Cancel"),
                ("搜索指南", "搜索", "取消"),
                ("Rechercher des guides", "Rechercher", "Annuler"),
                ("Buscar guías", "Buscar", "Cancelar"),
                ("Искать руководства", "Поиск", "Отмена"),
            ] {
                let ctx = egui::Context::default();
                let mut query = String::from("offline fixture");
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width / scale, 320.0));
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let clip = ui.clip_rect();
                        let (field, submit, cancel) = guide_search_editor(ui, &Theme::default(), &mut query, labels);
                        assert!(clip.contains_rect(field.rect));
                        for button in [&submit, &cancel] {
                            assert!(button.rect.is_positive() && clip.contains_rect(button.rect)
                                && button.interact_rect.contains_rect(button.rect), "{labels:?} {width} {scale}");
                        }
                        assert!(!submit.rect.intersects(cancel.rect));
                    });
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
            }
        }
    }
}

fn native_guide_controls(
    hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, l: &mut ListState, sorts: &[(u32, String)],
) {
    let editing = hv.guide_edit.is_some();
    ui.add_enabled_ui(!editing, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (sort, label) in sorts {
                let response = w::nav_tab(ui, t, label, *sort == l.sort, 34.0);
                io.guide_control(ui, response, GuideAction::Sort(*sort));
            }
        });
        if l.sort == 3 && l.submitted.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for (days, label) in [(1, t!("Today")), (7, t!("Week")), (30, t!("Month")),
                    (90, t!("3 months")), (365, t!("Year"))]
                {
                    let response = w::chip(ui, t, &label, l.days == days);
                    io.guide_control(ui, response, GuideAction::Days(days));
                }
            });
        }
    });
    if let Some(edit) = &mut hv.guide_edit {
        let (response, submit, cancel) = guide_search_editor(
            ui, t, &mut l.search, (t!("Search guides"), t!("Search"), t!("Cancel")),
        );
        if ui.is_enabled() && std::mem::take(&mut edit.focus_field) {
            response.request_focus();
        }
        let armed = response.has_focus() || response.lost_focus();
        let key = |want| armed && ui.input(|i| i.events.iter().any(|event| {
            matches!(event, egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
                if *key == want && modifiers.is_none())
        }));
        if ui.is_enabled() {
            if key(egui::Key::Escape) { io.guide_key(GuideAction::CancelSearch); }
            else if key(egui::Key::Enter) { io.guide_key(GuideAction::SubmitSearch); }
        }
        io.guide_control(ui, submit, GuideAction::SubmitSearch);
        io.guide_control(ui, cancel, GuideAction::CancelSearch);
    } else {
        let label = if l.submitted.is_empty() { t!("Search guides") } else { l.submitted.as_str() };
        let search = w::button(ui, t, Some(icons::SEARCH), label, w::Kind::Secondary, w::Size::Sm);
        io.guide_control(ui, search, GuideAction::EditSearch);
    }

    ui.add_space(6.0);
    ui.add_enabled_ui(!editing, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            ui.label(w::caption_text(t, t!("CATEGORY")));
            for tag in GUIDE_CATEGORIES {
                let response = w::chip(ui, t, &category_label(tag), l.tags.contains(tag));
                io.guide_control(ui, response, GuideAction::Category(tag));
            }
            ui.add_space(8.0);
            // This widget mutates its argument on a click. Stage the value so
            // pointer and controller both use the same winning action.
            let mut painted = l.my_language;
            let language = w::toggle_chip(ui, t, &t!("Only in my language"), &mut painted);
            io.guide_control(ui, language, GuideAction::Language);
        });
    });
}

fn native_guide_pager(ui: &mut Ui, t: &Theme, io: &mut Io, page: u32, pages: u32) {
    if pages <= 1 && page <= 1 { return; }
    ui.horizontal(|ui| {
        ui.add_enabled_ui(page > 1, |ui| {
            let previous = w::button(ui, t, Some(icons::CARET_LEFT), t!("Previous"), w::Kind::Secondary, w::Size::Sm);
            io.guide_control(ui, previous, GuideAction::Page(page.saturating_sub(1).min(pages)));
        });
        ui.label(w::text(t!("Page {page} of {pages}", page = page, pages = pages), 13.0, t.text_dim));
        ui.add_enabled_ui(page < pages, |ui| {
            let next = w::button(ui, t, Some(icons::CARET_RIGHT), t!("Next"), w::Kind::Secondary, w::Size::Sm);
            io.guide_control(ui, next, GuideAction::Page(page + 1));
        });
    });
}

fn guide_tile(ui: &mut Ui, t: &Theme, io: &mut Io, g: &FileEntry, width: f32) -> Option<ReaderHit> {
    let native = io.reader_visit;
    let r = egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).show(ui, |ui| {
        ui.set_width(width);
        ui.set_min_height(width * 0.56 + 128.0);
        let sense = if native.is_some() { Sense::hover() } else { Sense::click() };
        let (img, cover) = ui.allocate_exact_size(vec2(width, width * 0.56), sense);
        if ui.is_rect_visible(img) {
            let radius = CornerRadius { nw: t.corner_small().nw, ne: t.corner_small().ne, sw: 0, se: 0 };
            match &g.preview {
                Some(u) if !io.native() || super::reader_image(u) => w::image_or_skeleton(ui, t, img, u, radius),
                _ => w::placeholder(ui, t, img, &g.title, radius),
            }
        }
        let title = egui::Frame::new().inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
            ui.set_width((width - 20.0).max(0.0));
            ui.spacing_mut().item_spacing.y = 3.0;
            let title = ui.add(egui::Label::new(w::text_semibold(&g.title, 14.0, t.text)).truncate().sense(sense));
            author(ui, t, io, g.creator, "", 18.0);
            stars(ui, t, g.votes_up, g.votes_down, 12.0);
            let desc: String = g.description.chars().take(140).collect();
            ui.add(egui::Label::new(w::text(desc, 12.0, t.text_faint)).wrap());
            title
        }).inner;
        if let Some(visit) = native {
            // Register one witnessed row for cover and title. Scope its ID
            // to the exact card/visit, not the grid position after reflow.
            let id = egui::Id::new(("native-guide-card", visit.app, visit.generation, visit.token, g.id, g.creator));
            let response = ui.interact(img.union(title.rect), id, Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            io.hit(ui, &response)
        } else {
            let cover = cover.on_hover_cursor(egui::CursorIcon::PointingHand);
            let mut hit = io.hit(ui, &cover);
            guide_title_hit(&mut hit, cover.id, title.clicked());
            hit
        }
    });
    if r.response.hovered() {
        ui.painter().rect_stroke(r.response.rect, t.corner_small(), Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    }
    r.inner
}

fn guide_title_hit(open: &mut Option<ReaderHit>, cover: egui::Id, clicked: bool) {
    if open.is_none() && clicked {
        *open = Some(ReaderHit { source: super::ReaderSource::Pointer, anchor: Some(cover) });
    }
}

// ---------- one item ----------

pub(super) struct ScopedWorkshopPage {
    ticket: hub::WorkshopItemTicket,
    deadline: std::time::Instant,
    result: Option<Result<hub::Item, hub::WorkshopItemFailure>>,
    show_all_notes: bool,
    vote_prefill: ScopedVotePrefill,
}

enum ScopedVotePrefill {
    Idle,
    Pending(std::time::Instant, tokio::sync::oneshot::Receiver<client::workshop::VoteResult>),
    Read(Option<bool>),
}

impl ScopedVotePrefill {
    fn start(&mut self, ticket: &hub::WorkshopItemTicket, now: std::time::Instant) -> Option<Command> {
        use client::workshop::{VoteOp, VoteRequest, VoteScope, WORKSHOP_VOTE_TIMEOUT};
        if !matches!(self, Self::Idle) { return None; }
        let (request, reply) = VoteRequest::new(VoteScope {
            owner: ticket.owner,
            launch_epoch: ticket.launch_epoch,
            app: ticket.app_id,
            item: ticket.file_id,
            detail_attempt: ticket.attempt,
        }, VoteOp::Read)?;
        *self = Self::Pending(now + WORKSHOP_VOTE_TIMEOUT, reply);
        Some(Command::WorkshopVote(request))
    }

    fn poll(&mut self, now: std::time::Instant) {
        use client::workshop::{UserVote, VoteDirection};
        use tokio::sync::oneshot::error::TryRecvError;
        let observed = match self {
            Self::Pending(deadline, _) if now >= *deadline => None,
            Self::Pending(_, reply) => match reply.try_recv() {
                Ok(Ok(UserVote::Voted(VoteDirection::Up))) => Some(true),
                Ok(Ok(UserVote::Voted(VoteDirection::Down))) => Some(false),
                Err(TryRecvError::Empty) => return,
                _ => None,
            },
            _ => return,
        };
        *self = Self::Read(observed);
    }

    fn value(&self) -> Option<bool> {
        match self { Self::Read(value) => *value, _ => None }
    }
}

impl ScopedWorkshopPage {
    fn scope_current(&self, state: &client::State, app: AppId, file: u64) -> bool {
        super::workshop_ready(state, app)
            && state.phase == client::state::Phase::LoggedIn
            && self.ticket.owner == state.steam_id
            && self.ticket.launch_epoch != 0
            && self.ticket.launch_epoch == state.launch_epoch
            && self.ticket.language == i18n::language().steam_name()
            && self.ticket.app_id == app && self.ticket.file_id == file
    }

    pub(super) fn accept(
        &mut self, state: &client::State, ticket: &hub::WorkshopItemTicket,
        result: &Result<hub::Item, hub::WorkshopItemFailure>, now: std::time::Instant,
    ) {
        if self.ticket != *ticket || self.result.is_some() || now >= self.deadline
            || !self.scope_current(state, ticket.app_id, ticket.file_id)
        {
            return;
        }
        self.result = Some(match result {
            Ok(item) if item.entry.app_id == ticket.app_id && item.entry.id == ticket.file_id
                && item.file_type == 0 && !item.banned && !item.entry.mature && !item.entry.spoiler =>
                Ok(item.clone()),
            Ok(_) => Err(hub::WorkshopItemFailure::Rejected),
            Err(why) => Err(*why),
        });
    }
}

#[test]
fn m26l_workshop_detail_only_paints_the_first_exact_current_receipt() {
    let now = std::time::Instant::now();
    let mut state = client::State::default();
    state.steam_id = 41;
    state.account = "test".to_owned();
    state.phase = client::state::Phase::LoggedIn;
    state.link = client::Link::Online;
    state.launch_epoch = 5;
    let ticket = hub::WorkshopItemTicket {
        owner: 41, launch_epoch: 5, app_id: 11, file_id: 7, attempt: 31,
        language: i18n::language().steam_name().to_owned(),
    };
    let page = || ScopedWorkshopPage {
        ticket: ticket.clone(), deadline: now + std::time::Duration::from_secs(2), result: None,
        show_all_notes: false, vote_prefill: ScopedVotePrefill::Idle,
    };
    let item = |app_id, id| hub::Item {
        entry: hub::FileEntry { app_id, id, title: "Current title".into(), ..Default::default() },
        ..Default::default()
    };
    let mut detail = page();
    let allowed = Ok(item(11, 7));
    for stale in [
        hub::WorkshopItemTicket { owner: 42, ..ticket.clone() },
        hub::WorkshopItemTicket { launch_epoch: 4, ..ticket.clone() },
        hub::WorkshopItemTicket { app_id: 12, ..ticket.clone() },
        hub::WorkshopItemTicket { file_id: 8, ..ticket.clone() },
        hub::WorkshopItemTicket { attempt: 30, ..ticket.clone() },
        hub::WorkshopItemTicket { language: String::new(), ..ticket.clone() },
    ] {
        detail.accept(&state, &stale, &allowed, now);
    }
    detail.accept(&state, &ticket, &allowed, detail.deadline);
    assert!(detail.result.is_none());
    state.launch_epoch = 6;
    detail.accept(&state, &ticket, &allowed, now);
    assert!(detail.result.is_none());
    state.launch_epoch = 5;
    detail.accept(&state, &ticket, &allowed, now);
    assert!(matches!(detail.result, Some(Ok(ref value)) if value.entry.title == "Current title"));

    let mut denied = page();
    denied.accept(&state, &ticket, &Err(hub::WorkshopItemFailure::Private), now);
    denied.accept(&state, &ticket, &allowed, now);
    assert!(matches!(denied.result, Some(Err(hub::WorkshopItemFailure::Private))));

    for wrong in [item(12, 7), item(11, 8), hub::Item { banned: true, ..item(11, 7) }] {
        let mut detail = page();
        detail.accept(&state, &ticket, &Ok(wrong), now);
        assert!(matches!(detail.result, Some(Err(hub::WorkshopItemFailure::Rejected))));
    }
}

#[test]
fn m26o_workshop_prefill_never_crosses_item_or_reopen_attempt() {
    let now = std::time::Instant::now();
    let mut state = client::State::default();
    state.steam_id = 41;
    state.account = "test".to_owned();
    state.phase = client::state::Phase::LoggedIn;
    state.link = client::Link::Online;
    state.launch_epoch = 5;
    let a = hub::WorkshopItemTicket {
        owner: 41, launch_epoch: 5, app_id: 11, file_id: 7, attempt: 31,
        language: i18n::language().steam_name().to_owned(),
    };
    let b = hub::WorkshopItemTicket { file_id: 8, attempt: 32, ..a.clone() };
    let a_again = hub::WorkshopItemTicket { attempt: 33, ..a.clone() };
    let page = |ticket| ScopedWorkshopPage {
        ticket, deadline: now + std::time::Duration::from_secs(2), result: None,
        show_all_notes: false, vote_prefill: ScopedVotePrefill::Idle,
    };
    let receipt = |id, vote, note: &str| Ok(hub::Item {
        entry: hub::FileEntry { app_id: 11, id, ..Default::default() },
        my_vote: vote,
        change_notes: vec![hub::ChangeNote { time: 1, text: note.to_owned() }],
        change_total: 1,
        ..Default::default()
    });
    let unscoped_a = receipt(7, Some(true), "old A");
    let mut first = page(a.clone());
    first.accept(&state, &a, &unscoped_a, now);
    assert!(first.result.is_some());
    first.show_all_notes = true;
    use client::workshop::{UserVote, VoteDirection};
    let (old_tx, old_rx) = tokio::sync::oneshot::channel();
    let deadline = now + std::time::Duration::from_secs(1);
    first.vote_prefill = ScopedVotePrefill::Pending(deadline, old_rx);
    drop(first);
    assert!(old_tx.send(Ok(UserVote::Voted(VoteDirection::Up))).is_err());

    let mut current = page(b.clone());
    current.accept(&state, &a, &unscoped_a, now);
    assert!(current.result.is_none());
    assert!(!current.show_all_notes && current.vote_prefill.value().is_none());
    current.accept(&state, &b, &receipt(8, None, "current B"), now);
    current.accept(&state, &a, &unscoped_a, now);
    assert!(matches!(current.vote_prefill.start(&b, now), Some(Command::WorkshopVote(_))));
    assert!(current.vote_prefill.start(&b, now).is_none(), "one read per visit");
    let (fresh_tx, fresh_rx) = tokio::sync::oneshot::channel();
    current.vote_prefill = ScopedVotePrefill::Pending(deadline, fresh_rx);
    assert!(fresh_tx.send(Ok(UserVote::Voted(VoteDirection::Down))).is_ok());
    current.vote_prefill.poll(now);
    assert_eq!(current.vote_prefill.value(), Some(false));
    let Some(Ok(current)) = current.result else { panic!("exact receipt should survive"); };
    assert_eq!(current.change_notes[0].text, "current B");

    let mut reopened = page(a_again.clone());
    reopened.accept(&state, &a, &unscoped_a, now);
    assert!(reopened.result.is_none());
    assert!(reopened.vote_prefill.value().is_none());
    reopened.accept(&state, &a_again, &receipt(7, None, "reopened A"), now);
    let (late_tx, late_rx) = tokio::sync::oneshot::channel();
    reopened.vote_prefill = ScopedVotePrefill::Pending(deadline, late_rx);
    assert!(late_tx.send(Ok(UserVote::Voted(VoteDirection::Up))).is_ok());
    reopened.vote_prefill.poll(deadline);
    assert_eq!(reopened.vote_prefill.value(), None, "deadline is exclusive");
    let Some(Ok(reopened)) = reopened.result else { panic!("fresh attempt should be accepted"); };
    assert_eq!(reopened.change_notes[0].text, "reopened A");
}

pub(super) fn scoped_workshop_item(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, id: u64) {
    use hub::WorkshopItemFailure::{Hidden, Missing, Private, Rejected, TimedOut, Unavailable};
    let state = io.state;
    let can_read = id != 0 && super::workshop_ready(state, app)
        && state.phase == client::state::Phase::LoggedIn && state.launch_epoch != 0;
    if !can_read || hv.scoped_workshop_item.as_ref().is_some_and(|page| !page.scope_current(state, app, id)) {
        hv.scoped_workshop_item = None;
        hv.lightbox = None;
        hv.media.remove(&id);
        hv.reader_slots.clear();
    }
    if !can_read {
        ui.add_space(20.0);
        ui.label(w::text(t!("Unavailable"), 14.0, t.text_dim));
        return;
    }

    let now = std::time::Instant::now();
    if hv.scoped_workshop_item.is_none() && ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard() {
        let Some(attempt) = super::super::workshop::next_workshop_item_attempt() else { return };
        let ticket = hub::WorkshopItemTicket {
            owner: state.steam_id, launch_epoch: state.launch_epoch, app_id: app, file_id: id,
            language: io.lang(), attempt,
        };
        hv.scoped_workshop_item = Some(ScopedWorkshopPage {
            ticket: ticket.clone(), deadline: now + hub::WORKSHOP_ITEM_READ_TIMEOUT + std::time::Duration::from_secs(3),
            result: None, show_all_notes: false, vote_prefill: ScopedVotePrefill::Idle,
        });
        io.send(Command::Hub(Request::WorkshopItem { ticket }));
    }
    let Some(page) = hv.scoped_workshop_item.as_mut() else { return };
    if page.result.is_none() && now >= page.deadline {
        page.result = Some(Err(TimedOut));
    }
    let attempt = page.ticket.attempt;
    match page.result.clone() {
        None => {
            ui.ctx().request_repaint_after(page.deadline.saturating_duration_since(now));
            ui.add_space(20.0);
            w::loading(ui, t, &t!("Loading…"));
        }
        Some(Err(why)) => {
            let message = match why {
                TimedOut => "Workshop item lookup timed out.",
                Missing => "This item doesn't exist or was removed.",
                Private => "This item is private or friends-only.",
                Hidden | Rejected | Unavailable => "Unavailable",
            };
            if error(ui, t, message) && !ui.ctx().will_discard() {
                hv.scoped_workshop_item = None;
            }
        }
        Some(Ok(it)) => {
            if ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard()
                && let Some(read) = page.vote_prefill.start(&page.ticket, now)
            {
                io.send(read);
            }
            page.vote_prefill.poll(now);
            if matches!(&page.vote_prefill, ScopedVotePrefill::Pending(..)) {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            // Existing membership controls still require independent actor,
            // visit and mutation receipts; this read does not grant a write.
            ui.push_id(("desktop-workshop-item", app, id, attempt), |ui| {
                paint_item(hv, ui, t, io, &it, true);
            });
        }
    }
}

pub(super) fn item(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, id: u64) {
    let have = io.state.hub.items.contains_key(&id);
    let lang = io.lang();
    hv.ask(io, format!("item{id}"), have, || Request::Item { file_id: id, language: lang.clone() });
    let it = match io.state.hub.items.get(&id) {
        None => {
            ui.add_space(20.0);
            return w::loading(ui, t, &t!("Loading…"));
        }
        Some(Err(e)) => {
            if error(ui, t, e) {
                hv.retry(io, Request::Item { file_id: id, language: lang });
            }
            return;
        }
        Some(Ok(it)) => it.clone(),
    };
    if it.entry.id != id { return; }
    paint_item(hv, ui, t, io, &it, false);
}

fn paint_item(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, it: &hub::Item, scoped_workshop: bool) {
    let e = &it.entry;
    let id = e.id;
    ui.add_space(14.0);
    // Mature content stays hidden until asked for.
    if e.mature && !hv.mature_ok.contains(&id) {
        ui.vertical_centered(|ui| {
            ui.add_space(50.0);
            ui.label(w::text(icons::EYE_SLASH, 40.0, t.text_faint));
            ui.label(w::text_semibold(t!("This item may contain mature content"), 18.0, t.text));
            ui.label(w::text(t!("Steam flagged it as possibly showing nudity or sexual content."), 13.5, t.text_dim));
            ui.add_space(10.0);
            if w::button(ui, t, Some(icons::EYE), t!("Show it anyway"), w::Kind::Secondary, w::Size::Md).clicked() {
                hv.mature_ok.insert(id);
            }
        });
        return;
    }
    let guide = matches!(it.file_type, 9 | 10);
    // Breadcrumb: game › section.
    ui.horizontal(|ui| {
        let game = if it.app_name.is_empty() { io.state.app_name(e.app_id).unwrap_or_default().to_string() } else { it.app_name.clone() };
        if ui.link(w::text(&game, 13.0, t.accent)).clicked() {
            io.go(View::Hub { app: e.app_id, tab: HubTab::All });
        }
        ui.label(w::text("›", 13.0, t.text_faint));
        let (label, to) = match it.file_type {
            9 | 10 => (t!("Guides").to_string(), View::Guides(e.app_id)),
            5 => (t!("Screenshots").to_string(), View::Hub { app: e.app_id, tab: HubTab::Screenshots }),
            3 => (t!("Artwork").to_string(), View::Hub { app: e.app_id, tab: HubTab::Artwork }),
            4 => (t!("Videos").to_string(), View::Hub { app: e.app_id, tab: HubTab::Videos }),
            _ => (t!("Workshop").to_string(), View::Page("workshop".into(), Some(e.app_id.to_string()))),
        };
        if ui.link(w::text(label, 13.0, t.accent)).clicked() {
            io.go(to);
        }
    });
    ui.add_space(2.0);
    let title = if e.title.is_empty() { kind_label(match it.file_type { 5 => FileKind::Screenshots, 3 => FileKind::Art, _ => FileKind::Items }) } else { e.title.clone() };
    ui.add(egui::Label::new(w::text_bold(title, if io.overlay { 20.0 } else { 26.0 }, t.text)).wrap());
    ui.horizontal_wrapped(|ui| {
        author(ui, t, io, e.creator, "", 26.0);
        ui.label(w::text(format!("·  {}", t!("Posted {date}", date = ui::date(e.created))), 12.5, t.text_faint));
        if e.updated > e.created + 60 {
            ui.label(w::text(format!("·  {}", t!("Updated {date}", date = ui::date(e.updated))), 12.5, t.text_faint));
        }
    });
    ui.add_space(12.0);
    if guide {
        return guide_body(hv, ui, t, io, it);
    }
    let side = if io.overlay { 260.0 } else { 320.0 };
    columns(
        ui,
        side,
        hv,
        io,
        |ui, hv, io| {
            media(hv, ui, t, io, it);
            if !it.description.trim().is_empty() {
                ui.add_space(14.0);
                ui.label(w::caption_text(&t, t!("DESCRIPTION")));
                ui.add_space(4.0);
                let doc = rich::parse(&it.description);
                if let Some(click) = rich::show(ui, t, &doc, 14.0) {
                    hv.follow(io, click);
                }
            }
            if !it.change_notes.is_empty() {
                ui.add_space(18.0);
                change_notes(hv, ui, t, it, scoped_workshop);
            }
            ui.add_space(18.0);
            comments(hv, ui, t, io, e);
        },
        |ui, hv, io| item_side(hv, ui, t, io, it, scoped_workshop),
    );
}

// The detail has separate primary and additional media. A preview without
// an image URL can still have a valid video, including when the primary
// thumbnail is absent.
fn detail_previews(it: &hub::Item) -> Vec<hub::Preview> {
    let image = |url: &str| crate::links::validate_http_url(url).is_some();
    let primary = it.entry.image.as_deref().filter(|url| image(url))
        .or_else(|| it.entry.preview.as_deref().filter(|url| image(url)));
    let full_first = matches!(it.file_type, 3 | 5)
        && it.entry.image.as_deref().is_some_and(image);
    let replaced_thumbnail = it.entry.preview.as_deref().filter(|_| full_first);

    let mut previews = Vec::new();
    let mut images = HashSet::new();
    let mut videos = HashSet::new();
    let mut push = |url: Option<&str>, youtube: Option<&str>| {
        if let Some(id) = youtube.and_then(crate::links::valid_youtube_id) {
            if videos.insert(id.to_owned()) {
                previews.push(hub::Preview { url: None, youtube: Some(id.to_owned()) });
            }
        } else if let Some(url) = url.filter(|url| image(url)).map(str::trim) {
            if images.insert(url.to_owned()) {
                previews.push(hub::Preview { url: Some(url.to_owned()), youtube: None });
            }
        }
    };
    if full_first {
        push(primary, None);
    }
    for preview in &it.previews {
        // Only omit the actual replaced thumbnail, never a video sharing
        // that thumbnail (or having no image URL of its own).
        let url = preview.url.as_deref();
        let youtube = preview.youtube.as_deref().and_then(crate::links::valid_youtube_id);
        if youtube.is_none() && url.is_some()
            && url.map(str::trim) == replaced_thumbnail.map(str::trim)
        {
            continue;
        }
        push(url, youtube);
    }
    if !full_first {
        push(primary, None);
    }
    push(None, it.entry.youtube.as_deref());
    previews
}

/// Big picture or video with a strip of thumbnails, like Steam's item page.
fn media(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, it: &hub::Item) {
    let previews = detail_previews(it);
    if previews.is_empty() {
        return;
    }
    let sel = hv.media.get(&it.entry.id).copied().unwrap_or(0).min(previews.len() - 1);
    let wdt = ui.available_width();
    let (big, resp) = ui.allocate_exact_size(vec2(wdt, (wdt * 9.0 / 16.0).min(560.0)), Sense::click());
    ui.painter().rect_filled(big, t.corner_small(), Color32::BLACK);
    let p = &previews[sel];
    match (&p.youtube, &p.url) {
        (Some(y), _) => {
            if let Some(yt) = crate::links::valid_youtube_id(y) {
                w::paint_contain(ui, big, &format!("https://img.youtube.com/vi/{yt}/hqdefault.jpg"), Align2::CENTER_CENTER);
                ui.painter().circle_filled(big.center(), 34.0, if resp.hovered() { t.accent } else { Color32::from_black_alpha(170) });
                ui.painter().text(big.center(), Align2::CENTER_CENTER, icons::PLAY, w::font(28.0), Color32::WHITE);
                if resp.on_hover_text(t!("Watch on YouTube")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    crate::links::open_youtube(yt);
                }
            }
        }
        (None, Some(u)) => {
            if !w::paint_contain(ui, big, u, Align2::CENTER_CENTER) {
                w::skeleton(ui, t, big, t.corner_small());
            }
            if resp.on_hover_cursor(egui::CursorIcon::ZoomIn).clicked() && crate::links::validate_http_url(u).is_some() {
                hv.lightbox = Some(u.clone());
            }
        }
        _ => {}
    }
    if previews.len() > 1 {
        ui.add_space(6.0);
        egui::ScrollArea::horizontal().id_salt(("media-strip", it.entry.id)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for (i, p) in previews.iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(112.0, 63.0), Sense::click());
                    let thumb = p
                        .youtube
                        .as_deref()
                        .and_then(crate::links::valid_youtube_id)
                        .map(|y| format!("https://img.youtube.com/vi/{y}/default.jpg"))
                        .or_else(|| p.url.as_deref().and_then(|u| crate::links::validate_http_url(u).map(|_| u.to_string())))
                        .unwrap_or_default();
                    w::image_or_skeleton(ui, t, r, &thumb, CornerRadius::same(3));
                    if p.youtube.is_some() {
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, icons::PLAY, w::font(18.0), Color32::WHITE);
                    }
                    if i == sel {
                        ui.painter().rect_stroke(r, CornerRadius::same(3), Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
                    } else if resp.hovered() {
                        ui.painter().rect_stroke(r, CornerRadius::same(3), Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        hv.media.insert(it.entry.id, i);
                    }
                }
            });
        });
    }
    let _ = io;
}

fn change_notes(hv: &mut HubView, ui: &mut Ui, t: &Theme, it: &hub::Item, scoped_workshop: bool) {
    let show_all = if scoped_workshop {
        let Some(page) = hv.scoped_workshop_item.as_mut() else { return };
        &mut page.show_all_notes
    } else {
        &mut hv.show_all_notes
    };
    ui.horizontal(|ui| {
        ui.label(w::caption_text(&t, t!("CHANGE NOTES")));
        ui.label(w::text(t!("{n} in total", n = it.change_total.max(it.change_notes.len() as u32)), 11.5, t.text_faint));
    });
    ui.add_space(4.0);
    let shown = if *show_all { it.change_notes.len() } else { 3 };
    for n in it.change_notes.iter().take(shown) {
        egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::text_semibold(t!("Update: {date}", date = ui::date(n.time)), 13.0, t.text));
            if !n.text.trim().is_empty() {
                if scoped_workshop {
                    // Notes are display-only. Do not resolve links or embedded images.
                    ui.add(egui::Label::new(w::text(&n.text, 13.0, t.text)).wrap());
                } else {
                    let doc = rich::parse(&n.text);
                    rich::show(ui, t, &doc, 13.0);
                }
            }
        });
        ui.add_space(6.0);
    }
    if it.change_notes.len() > 3 {
        let label = if *show_all { t!("Show less") } else { t!("Show all") };
        if w::button(ui, t, None, label, w::Kind::Ghost, w::Size::Sm).clicked() {
            *show_all = !*show_all;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DependencyStatus {
    Subscribed,
    Missing,
    Unavailable,
    Unconfirmed,
}

fn dependency_status(state: &client::State, dep: &FileEntry) -> DependencyStatus {
    if dep.id == 0 {
        return DependencyStatus::Unavailable;
    }
    if let Some(cached) = state.hub.items.get(&dep.id) {
        match cached {
            Err(_) => return DependencyStatus::Unavailable,
            Ok(item) if item.banned => return DependencyStatus::Unavailable,
            Ok(item) if item.entry.app_id != dep.app_id => return DependencyStatus::Unconfirmed,
            Ok(item) => {
                return match super::scoped_subscription(state.steam_id, dep.app_id, dep.id).or(Some(item.subscribed)) {
                    Some(true) => DependencyStatus::Subscribed,
                    _ => DependencyStatus::Missing,
                };
            }
        }
    }
    match super::scoped_subscription(state.steam_id, dep.app_id, dep.id) {
        Some(true) => DependencyStatus::Subscribed,
        Some(false) => DependencyStatus::Missing,
        None => DependencyStatus::Unconfirmed,
    }
}

fn missing_dependency_count(state: &client::State, required: &[FileEntry]) -> usize {
    required.iter().filter(|dep| dependency_status(state, dep) != DependencyStatus::Subscribed).count()
}

fn dependency_art_fallbacks(parent_app: AppId, dep: &FileEntry) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(u) = dep.preview.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        urls.push(u.to_string());
    }
    let app = if dep.app_id != 0 { dep.app_id } else { parent_app };
    if app != 0 {
        urls.push(model::art::capsule(app));
        urls.push(model::art::header(app));
    }
    urls
}

#[derive(Clone, Copy)]
struct SubscriptionFollow {
    wanted: bool,
    remaining: u8,
    next_at: f64,
}

#[derive(Clone, Default)]
struct MembershipWatch {
    confirmed: Option<bool>,
    requested: bool,
    failed: bool,
    waiting: Option<(hub::MembershipTicket, f64)>,
    follow: Option<SubscriptionFollow>,
}

impl MembershipWatch {
    fn dispatch(&mut self, io: &mut Io, target: hub::MembershipTarget, list: hub::MembershipList,
                now: f64, favorite: Option<bool>) {
        let Some(ticket) = io.state.hub.membership_ticket(target, list) else { return; };
        self.requested = true;
        self.failed = false;
        self.waiting = Some((ticket, now + 9.0));
        io.send(Command::Hub(Request::FileMembership { ticket, set_favorite: favorite }));
    }

    fn resolve(&mut self, verified: Option<bool>, now: f64) {
        self.waiting = None;
        if let Some(mut follow) = self.follow.take() {
            // An admitted subscription command isn't an acknowledgement.
            // Re-read its exact membership without ever retrying the write.
            if verified != Some(follow.wanted) && follow.remaining > 0 {
                follow.next_at = now + 0.5;
                self.follow = Some(follow);
                return;
            }
            self.failed = verified != Some(follow.wanted);
        } else {
            self.failed = verified.is_none();
        }
        self.confirmed = verified;
    }

    fn busy(&self) -> bool { self.waiting.is_some() || self.follow.is_some() }

    fn poll(&mut self, io: &mut Io, target: hub::MembershipTarget, list: hub::MembershipList, now: f64) {
        if !self.requested {
            self.dispatch(io, target, list, now, None);
            return;
        }
        if let Some((ticket, until)) = self.waiting {
            if let Some(receipt) = io.state.hub.membership_receipt(&ticket) {
                self.resolve(receipt.as_ref().ok().copied(), now);
            } else if now >= until {
                self.resolve(None, now);
            }
        }
        if self.waiting.is_none()
            && let Some(follow) = self.follow.as_mut()
            && now >= follow.next_at
        {
            follow.remaining = follow.remaining.saturating_sub(1);
            self.dispatch(io, target, list, now, None);
        }
    }
}

#[derive(Clone, Default)]
struct PaintedMembership {
    key: Option<(hub::MembershipTarget, u64, egui::Id)>,
    // Session identity witness only; never substitutes for membership authority.
    connection_generation: Option<std::sync::Weak<()>>,
    subscription: MembershipWatch,
    favorite: MembershipWatch,
}

fn membership_controls(ui: &mut Ui, t: &Theme, io: &mut Io, it: &hub::Item, kind: FileKind,
                       subscriptions: bool) {
    use hub::MembershipList::{Favorites, Subscriptions};
    let cls = egui::Id::new(("aurora-scoped-file-membership-v1", io.overlay));
    let entry = &it.entry;
    let key = hub::MembershipTarget {
        owner: io.state.steam_id, app: entry.app_id, file: entry.id, creator: entry.creator, kind,
    };
    if !key.is_valid() || !super::workshop_ready(io.state, key.app)
        || io.state.phase != client::state::Phase::LoggedIn || it.banned
    {
        ui.ctx().data_mut(|d| { d.remove::<PaintedMembership>(cls); });
        if subscriptions {
            ui.label(w::text(t!("Subscription status unavailable"), 13.0, t.text_dim));
        }
        ui.label(w::text(t!("Favorites status unavailable"), 13.0, t.text_dim));
        return;
    }
    let scope = (key, io.state.hub.membership_epoch(), ui.id());
    let now = ui.input(|i| i.time);
    let generation = io.state.inventory_access.as_ref().map(std::sync::Arc::downgrade);
    let mut view = ui.ctx().data(|d| d.get_temp::<PaintedMembership>(cls))
        .filter(|v| v.key == Some(scope) && match (&v.connection_generation, &generation) {
            (Some(previous), Some(current)) => previous.ptr_eq(current),
            (None, None) => true,
            _ => false,
        })
        .unwrap_or_else(|| PaintedMembership {
            key: Some(scope), connection_generation: generation, ..Default::default()
        });

    if subscriptions {
        let watch = &mut view.subscription;
        watch.poll(io, key, Subscriptions, now);
        if watch.busy() {
            ui.label(w::text(t!("Checking subscription…"), 13.0, t.text_dim));
        } else {
            if watch.failed {
                ui.label(w::text(t!("Subscription change not confirmed"), 13.0, t.text_dim));
            }
            match watch.confirmed {
                Some(on) => {
                    let label = if on { t!("Unsubscribe") } else { t!("Subscribe") };
                    if on { ui.label(w::text(t!("Subscribed"), 13.0, t.text_dim)); }
                    let style = if on { w::Kind::Danger } else { w::Kind::Primary };
                    let mut button = w::button(ui, t, Some(if on { icons::TRASH } else { icons::PLUS }), label, style, w::Size::Sm);
                    if on { button = button.on_hover_text(t!("Unsubscribe and keep local files")); }
                    if button.clicked() && !ui.ctx().will_discard()
                        && let Some(command) = super::begin_workshop_change(key.owner, key.app, key.file, !on)
                    {
                        // The scoped actor preserves local files. Membership re-reads
                        // remain independent; accepting a command is not confirmation.
                        io.send(command);
                        watch.confirmed = None;
                        watch.failed = false;
                        watch.follow = Some(SubscriptionFollow { wanted: !on, remaining: 3, next_at: now + 0.5 });
                    }
                }
                None => {
                    ui.label(w::text(t!("Subscription status unconfirmed"), 13.0, t.text_dim));
                    if w::button(ui, t, Some(icons::REFRESH), t!("Check subscription"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        watch.dispatch(io, key, Subscriptions, now, None);
                    }
                }
            }
        }
        ui.add_space(8.0);
    }
    let watch = &mut view.favorite;
    watch.poll(io, key, Favorites, now);
    if watch.busy() {
        ui.label(w::text(t!("Checking favorites…"), 13.0, t.text_dim));
    } else {
        if watch.failed {
            ui.label(w::text(t!("Favorites status unconfirmed"), 13.0, t.text_dim));
        }
        let label = if watch.confirmed == Some(true) { t!("Remove from favorites") } else { t!("Add to favorites") };
        // Even if unknown, Add is an explicit action, not a toggle based on a
        // fabricated negative. Removal always needs a positive current proof.
        if w::button(ui, t, Some(icons::HEART), label, w::Kind::Ghost, w::Size::Sm).clicked() {
            let desired = watch.confirmed != Some(true);
            watch.confirmed = None;
            watch.dispatch(io, key, Favorites, now, Some(desired));
        }
        if watch.failed && w::button(ui, t, Some(icons::REFRESH), t!("Check favorites"), w::Kind::Ghost, w::Size::Sm).clicked()
            && !watch.busy()
        {
            watch.dispatch(io, key, Favorites, now, None);
        }
    }
    if view.subscription.busy() || view.favorite.busy() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
    ui.ctx().data_mut(|d| d.insert_temp(cls, view));
}

/// Subscribe, rate, favorite, stats, tags and required items.
fn item_side(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, it: &hub::Item, scoped_workshop: bool) {
    let e = &it.entry;
    let workshop = it.file_type == 0;
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        membership_controls(ui, t, io, it, FileKind::Items, workshop);
        let prefill = if scoped_workshop {
            hv.scoped_workshop_item.as_ref().and_then(|p| p.vote_prefill.value())
        } else {
            it.my_vote
        };
        if rating(ui, t, io, it, prefill) && scoped_workshop
            && let Some(page) = hv.scoped_workshop_item.as_mut()
        {
            // An explicit later action retires the initial read, not confirms a new vote.
            page.vote_prefill = ScopedVotePrefill::Read(None);
        }
    });
    ui.add_space(12.0);
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::Grid::new(("item-stats", e.id)).num_columns(2).spacing(vec2(14.0, 5.0)).show(ui, |ui| {
            let mut row = |k: String, v: String| {
                ui.label(w::text(k, 12.5, t.text_faint));
                ui.label(w::text_semibold(v, 12.5, t.text));
                ui.end_row();
            };
            if e.size > 0 {
                row(t!("File size").to_string(), ui::bytes(e.size));
            }
            row(t!("Posted").to_string(), ui::date(e.created));
            if e.updated > e.created {
                row(t!("Updated").to_string(), ui::date(e.updated));
            }
            if e.views > 0 {
                row(t!("Unique visitors").to_string(), group(e.views));
            }
            if workshop {
                row(t!("Current subscribers").to_string(), group(e.subscriptions));
                if it.lifetime_subscriptions > 0 {
                    row(t!("Total unique subscribers").to_string(), group(it.lifetime_subscriptions));
                }
            }
            row(t!("Current favorites").to_string(), group(e.favorited));
        });
    });
    if !e.tags.is_empty() {
        ui.add_space(12.0);
        ui.label(w::caption_text(&t, t!("TAGS")));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
            for tag in &e.tags {
                w::pill(ui, tag, t.text_dim, t.raised);
            }
        });
    }
    if !it.required.is_empty() {
        ui.add_space(12.0);
        let missing = missing_dependency_count(io.state, &it.required);
        ui.horizontal(|ui| {
            ui.label(w::caption_text(&t, t!("REQUIRED ITEMS")));
            if missing > 0 {
                w::pill(ui, &t!("{n} missing", n = missing), t.danger, t.danger.gamma_multiply(0.15));
            }
        });
        ui.label(w::text(t!("This item needs all of these to work."), 12.0, t.text_dim));
        ui.add_space(4.0);
        for r in &it.required {
            let status = dependency_status(io.state, r);
            let (badge_label, badge_color) = match status {
                DependencyStatus::Subscribed => (t!("Subscribed"), t.play),
                DependencyStatus::Missing => (t!("Missing"), t.danger),
                DependencyStatus::Unavailable => (t!("Unavailable"), t.danger),
                DependencyStatus::Unconfirmed => (t!("Not confirmed"), t.away),
            };
            let title_text = if r.title.trim().is_empty() {
                format!("#{}", r.id)
            } else {
                r.title.clone()
            };
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(row, t.corner_small(), t.surface_hover);
            }
            let img = Rect::from_min_size(row.min + vec2(4.0, 6.0), vec2(38.0, 38.0));
            let urls = dependency_art_fallbacks(e.app_id, r);
            let refs: Vec<&str> = urls.iter().map(String::as_str).collect();
            if !w::paint_cover_first(ui, img, &refs, CornerRadius::same(3)) {
                w::placeholder(ui, t, img, "", CornerRadius::same(3));
            }
            let badge_galley = ui.painter().layout_no_wrap(badge_label.to_string(), w::font_medium(11.0), badge_color);
            let badge_w = badge_galley.size().x + 12.0;
            let badge_rect = Rect::from_min_size(
                egui::pos2(row.right() - badge_w - 4.0, row.center().y - 10.0),
                vec2(badge_w, 20.0),
            );
            ui.painter().rect_filled(badge_rect, CornerRadius::same(10), badge_color.gamma_multiply(0.15));
            ui.painter().galley(
                egui::pos2(badge_rect.left() + 6.0, badge_rect.center().y - badge_galley.size().y / 2.0),
                badge_galley,
                badge_color,
            );
            let title_max_w = (badge_rect.left() - img.right() - 14.0).max(40.0);
            let galley = ui.painter().layout(title_text, w::font_medium(13.0), t.text, title_max_w);
            ui.painter().galley(egui::pos2(img.right() + 8.0, row.center().y - galley.size().y / 2.0), galley, t.text);
            if r.id != 0 && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                if scoped_workshop {
                    if r.app_id == e.app_id && !r.mature && !r.spoiler {
                        io.go(View::WorkshopFile { app: e.app_id, id: r.id });
                    }
                } else {
                    io.go(View::Item(r.id));
                }
            }
        }
    }
    let _ = hv;
}

/// Stars, rating count and your thumbs up / down.
fn rating(ui: &mut Ui, t: &Theme, io: &mut Io, it: &hub::Item, prefill: Option<bool>) -> bool {
    let e = &it.entry;
    stars(ui, t, e.votes_up, e.votes_down, 15.0);
    ui.label(w::text(t!("{n} ratings", n = group((e.votes_up + e.votes_down) as u64)), 12.0, t.text_faint));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(w::text(t!("Rate:"), 12.5, t.text_dim));
        let up = prefill == Some(true);
        let down = prefill == Some(false);
        let sent_up = w::icon_button(ui, t, icons::THUMBS_UP, &t!("Rate up"), up, 0).clicked() && !up;
        if sent_up {
            io.send(Command::Hub(Request::Vote { file_id: e.id, up: true }));
        }
        let sent_down = w::icon_button(ui, t, THUMBS_DOWN, &t!("Rate down"), down, 0).clicked() && !down;
        if sent_down {
            io.send(Command::Hub(Request::Vote { file_id: e.id, up: false }));
        }
        sent_up || sent_down
    }).inner
}

/// 12,345 style numbers.
pub(super) fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Comments under an item or guide, ten at a time, from one exact page receipt.
fn comments(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, entry: &hub::FileEntry) {
    let id = entry.id;
    let key = format!("comments{}/{}/{id}", entry.app_id, entry.creator);
    let start = hv.pages.get(&key).copied().unwrap_or(0);
    let page = start / 10 + 1;
    let target = hub::ReaderTarget::Comments { file_id: id, creator: entry.creator, start };
    ui.label(w::caption_text(t, t!("COMMENTS")));
    ui.add_space(4.0);
    if entry.app_id == 0 || id == 0 || entry.creator == 0 {
        ui.label(w::text(t!("Comments aren't available"), 13.0, t.text_faint));
        return;
    }
    let data = match hv.reader_page(io, entry.app_id, target.clone(), false) {
        None => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            w::loading(ui, t, &t!("Loading…"));
            if let Some(p) = super::reader_pager(io, ui, t, page, page) {
                hv.pages.insert(key, (p - 1).saturating_mul(10));
            }
            return;
        }
        Some(Err(e)) => {
            if super::reader_error(io, ui, t, &e) { hv.reader_page(io, entry.app_id, target, true); }
            if let Some(p) = super::reader_pager(io, ui, t, page, page) {
                hv.pages.insert(key, (p - 1).saturating_mul(10));
            }
            return;
        }
        Some(Ok(hub::ReaderPage::Comments(c))) => c,
        Some(Ok(_)) => return,
    };
    if data.items.is_empty() {
        let msg = if page == 1 && data.total == 0 { t!("No comments yet.") } else { t!("No results") };
        ui.label(w::text(msg, 13.0, t.text_faint));
    }
    for c in &data.items {
        ui.horizontal_top(|ui| {
            match &c.avatar {
                Some(u) if !io.native() || super::reader_image(u) => w::avatar(ui, t, u, 34.0, None),
                _ => w::avatar(ui, t, &model::art::avatar(None), 34.0, None),
            };
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    if ui.add(egui::Label::new(w::text_semibold(&c.name, 13.0, t.text)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !io.native() {
                        io.go(View::Page("profile".into(), Some(c.author.to_string())));
                    }
                    ui.label(w::text(ui::ago(c.time), 11.5, t.text_faint));
                });
                let doc = super::reader_doc(io, &c.html);
                if let Some(click) = rich::show(ui, t, &doc, 13.0) { hv.follow(io, click); }
            });
        });
        ui.add_space(8.0);
    }
    if let Some(p) = super::reader_pager(io, ui, t, page, data.total.div_ceil(10).max(1)) {
        hv.pages.insert(key, (p - 1).saturating_mul(10));
    }
}

// ---------- guides ----------

pub(super) fn native_guide(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, entry: hub::FileEntry) {
    let scale = rich::native_guide_scale(ui);
    ui.add(egui::Label::new(w::text_bold(&entry.title, 24.0 * scale, t.text)).wrap());
    author(ui, t, io, entry.creator, "", 26.0);
    ui.add_space(8.0);
    let guide = hub::Item { description: entry.description.clone(), entry, ..Default::default() };
    guide_body(hv, ui, t, io, &guide);
}

fn guide_section_id(jump_slot: egui::Id, ordinal: usize, section: &hub::Section) -> egui::Id {
    jump_slot.with((ordinal, &section.title, &section.html))
}

fn guide_index(
    ui: &mut Ui, t: &Theme, io: &mut Io, sections: &[hub::Section],
    native_slot: Option<egui::Id>, scale: f32,
) -> Option<usize> {
    let mut jump = None;
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(w::caption_text(t, t!("GUIDE INDEX")));
        ui.add_space(4.0);
        for (i, section) in sections.iter().enumerate() {
            let label = egui::Label::new(w::text(&section.title, 13.0 * scale, t.text_dim));
            if let Some(slot) = native_slot {
                // One measured in-article control per exact section. The
                // full wrapped text and its click geometry share one row.
                let text = ui.add(label.wrap());
                let id = guide_section_id(slot, i, section).with("index-row");
                let response = ui.interact(text.rect, id, Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                rich::begin_guide_index_hit(ui, id);
                let hit = io.hit(ui, &response);
                let pointer = rich::take_guide_index_hit(ui, id);
                if hit.is_some_and(|h| matches!(h.source, super::ReaderSource::Confirm) || pointer) {
                    jump = Some(i);
                }
            } else {
                let r = ui.add(label.truncate().sense(Sense::click()));
                if io.activate(ui, r.on_hover_cursor(egui::CursorIcon::PointingHand)) {
                    jump = Some(i);
                }
            }
        }
    });
    jump
}

fn guide_body(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, it: &hub::Item) {
    let id = it.entry.id;
    let app = it.entry.app_id;
    let target = hub::ReaderTarget::Guide { file_id: id, creator: it.entry.creator };
    let guide = match hv.reader_page(io, app, target.clone(), false) {
        None => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            None
        }
        Some(Err(e)) => {
            if super::reader_error(io, ui, t, &e) { hv.reader_page(io, app, target, true); }
            return;
        }
        Some(Ok(hub::ReaderPage::Guide(g))) => Some(g),
        Some(Ok(_)) => return,
    };
    let native_slot = io.reader_visit.map(|visit| egui::Id::new((
        "native-guide-section", visit.app, visit.generation, visit.token, id, it.entry.creator,
    )));
    let scale = if native_slot.is_some() { rich::native_guide_scale(ui) } else { 1.0 };
    let inline_index = native_slot.is_some() && ui.available_width() <= 820.0;
    let frame = ui.ctx().cumulative_frame_nr();
    let pending = native_slot.and_then(|slot| {
        if !ui.is_enabled() || !ui.is_visible() || ui.ctx().will_discard() {
            return None;
        }
        ui.data_mut(|d| {
            let jump = d.get_temp::<(u64, egui::Id)>(slot)?;
            if jump.0 == frame {
                return None;
            }
            d.remove::<(u64, egui::Id)>(slot);
            (jump.0.checked_add(1) == Some(frame)).then_some(jump)
        })
    });
    let side = if io.overlay { 230.0 } else { 290.0 };
    let mut inline_jump = None;
    let mut side_jump = None;
    columns(
        ui,
        side,
        hv,
        io,
        |ui, hv, io| {
            // Overview, like the top of Steam's guide page.
            egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let narrow = native_slot.is_some() && ui.available_width() < 300.0 * scale;
                let overview = |ui: &mut Ui| {
                    if let Some(p) = &it.entry.preview && (!io.native() || super::reader_image(p)) {
                        let size = (96.0 * scale).min(ui.available_width().max(1.0));
                        let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
                        w::image_or_skeleton(ui, t, r, p, CornerRadius::same(4));
                        ui.add_space(8.0);
                    }
                    ui.vertical(|ui| {
                        stars(ui, t, it.entry.votes_up, it.entry.votes_down, 14.0);
                        let overview = guide.as_ref().map(|g| g.overview.clone()).filter(|o| !o.is_empty()).unwrap_or_else(|| it.description.clone());
                        let doc = super::reader_doc(io, &overview);
                        if native_slot.is_some() {
                            rich::show_native_guide(ui, t, &doc, 14.0 * scale);
                        } else if let Some(click) = rich::show(ui, t, &doc, 14.0) {
                            hv.follow(io, click);
                        }
                    });
                };
                if narrow { ui.vertical(overview); } else { ui.horizontal_top(overview); }
            });
            ui.add_space(14.0);
            let Some(g) = &guide else {
                w::loading(ui, t, &t!("Loading…"));
                return;
            };
            if inline_index && !g.sections.is_empty() {
                inline_jump = guide_index(ui, t, io, &g.sections, native_slot, scale);
                ui.add_space(12.0);
            }
            for (i, s) in g.sections.iter().enumerate() {
                let r = egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if !s.title.is_empty() {
                        ui.add(egui::Label::new(w::text_bold(&s.title, 19.0 * scale, t.text)).wrap());
                        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                        ui.painter().rect_filled(line, CornerRadius::ZERO, t.border);
                        ui.add_space(6.0);
                    }
                    let doc = super::reader_doc(io, &s.html);
                    if native_slot.is_some() {
                        rich::show_native_guide(ui, t, &doc, 14.5 * scale);
                    } else if let Some(click) = rich::show(ui, t, &doc, 14.5) {
                        hv.follow(io, click);
                    }
                });
                if let Some(slot) = native_slot {
                    if ui.is_enabled() && pending.is_some_and(|(_, target)| target == guide_section_id(slot, i, s)) {
                        r.response.scroll_to_me(Some(Align::TOP));
                    }
                } else if hv.scroll_to == Some(i) {
                    r.response.scroll_to_me(Some(Align::TOP));
                    hv.scroll_to = None;
                }
                ui.add_space(12.0);
            }
            ui.add_space(8.0);
            comments(hv, ui, t, io, &it.entry);
        },
        |ui, _hv, io| {
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !io.native() {
                    rating(ui, t, io, it, it.my_vote);
                    ui.add_space(8.0);
                }
                membership_controls(ui, t, io, it, FileKind::Guides, false);
            });
            ui.add_space(12.0);
            if !inline_index && let Some(g) = &guide && !g.sections.is_empty() {
                side_jump = guide_index(ui, t, io, &g.sections, native_slot, scale);
                ui.add_space(12.0);
            }
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new(("guide-stats", id)).num_columns(2).spacing(vec2(14.0, 5.0)).show(ui, |ui| {
                    let e = &it.entry;
                    for (k, v) in [
                        (t!("Unique visitors").to_string(), group(e.views)),
                        (t!("Current favorites").to_string(), group(e.favorited)),
                        (t!("Posted").to_string(), ui::date(e.created)),
                        (t!("Updated").to_string(), ui::date(e.updated)),
                    ] {
                        ui.label(w::text(k, 12.5, t.text_faint));
                        ui.label(w::text_semibold(v, 12.5, t.text));
                        ui.end_row();
                    }
                });
            });
            if !it.entry.tags.is_empty() {
                ui.add_space(12.0);
                ui.label(w::caption_text(&t, t!("CATEGORY")));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                    for tag in &it.entry.tags {
                        w::pill(ui, &category_label(tag), t.text_dim, t.raised);
                    }
                });
            }
        },
    );
    if let Some(index) = inline_jump.or(side_jump) {
        if let Some(slot) = native_slot {
            if let Some(section) = guide.as_ref().and_then(|g| g.sections.get(index)) {
                ui.data_mut(|d| d.insert_temp(slot, (frame, guide_section_id(slot, index, section))));
                ui.ctx().request_repaint();
            }
        } else {
            hv.scroll_to = Some(index);
        }
    }
}

// ---------- someone's files ----------

pub(super) fn kind_title(kind: FileKind) -> String {
    match kind {
        FileKind::Screenshots => t!("Screenshots"),
        FileKind::Art => t!("Artwork"),
        FileKind::Videos => t!("Videos"),
        FileKind::Guides => t!("Guides"),
        FileKind::Items | FileKind::Collections => t!("Workshop items"),
    }
    .to_string()
}

/// Steam's controls on someone's files page: one game or all, their own
/// files or their favorites, and the order.
fn user_filter_bar(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, user: model::SteamId, kind: FileKind, name: &str, filter: &mut hub::UserFilter) {
    // The games they've shared this kind of file of (Steam's menu).
    let lang = io.lang();
    let have = io.state.hub.user_file_games.contains_key(&(user, kind));
    hv.ask(io, format!("usergames{user}/{kind:?}"), have, || Request::UserFileGames { steam_id: user, kind, language: lang });
    let games: Vec<(AppId, String)> = match io.state.hub.user_file_games.get(&(user, kind)) {
        Some(Ok(g)) => g.clone(),
        _ => Vec::new(),
    };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        let current = match filter.app_id {
            0 => t!("All games").to_string(),
            app => games.iter().find(|(a, _)| *a == app).map(|(_, n)| n.clone()).or_else(|| io.state.app_name(app).map(String::from)).unwrap_or_else(|| t!("App {id}", id = app).to_string()),
        };
        let r = w::button(ui, t, Some(icons::CONTROLLER), &format!("{current}  {}", icons::CARET_DOWN), w::Kind::Secondary, w::Size::Sm);
        egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(280.0).show(|ui| {
            let width = ui.available_width();
            w::search(ui, t, &mut hv.user_game_search, t!("Find a game"), width);
            ui.add_space(4.0);
            w::menu_spacing(ui);
            if w::menu_item(ui, t, icons::CONTROLLER, t!("All games")).clicked() {
                filter.app_id = 0;
                ui.close();
            }
            let q = hv.user_game_search.trim().to_lowercase();
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for (app, game) in games.iter().filter(|(_, n)| q.is_empty() || n.to_lowercase().contains(&q)) {
                    if w::menu_item(ui, t, if *app == filter.app_id { icons::CHECK } else { "" }, game).clicked() {
                        filter.app_id = *app;
                        ui.close();
                    }
                }
            });
        });
        ui.add_space(12.0);
        ui.label(w::text(t!("Show:"), 13.0, t.text_dim));
        w::segmented(ui, t, &mut filter.favorites, &[(false, &t!("By {name}", name = name)), (true, &t!("{name}'s favorites", name = name))]);
        ui.add_space(12.0);
        for sort in hub::UserSort::ALL {
            let label = match sort {
                hub::UserSort::MostPopular => t!("Most popular"),
                hub::UserSort::Newest => t!("Newest first"),
                hub::UserSort::Oldest => t!("Oldest first"),
            };
            if w::chip(ui, t, label, filter.sort == sort).clicked() {
                filter.sort = sort;
            }
        }
    });
}

/// What one person shared or favorited, like their screenshots page.
pub(super) fn user_files(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, user: model::SteamId, kind: FileKind) {
    let p = io.state.persona(user);
    ui.add_space(16.0);
    ui.horizontal(|ui| {
        if w::avatar(ui, t, &model::art::avatar(p.avatar_hash.as_deref()), 48.0, None).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            io.go(View::Page("profile".into(), Some(user.to_string())));
        }
        ui.vertical(|ui| {
            ui.label(w::text_bold(&p.name, 22.0, t.text));
            ui.label(w::text(kind_title(kind), 13.5, t.text_dim));
        });
    });
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(2.0, 4.0);
        for k in [FileKind::Screenshots, FileKind::Art, FileKind::Videos, FileKind::Items, FileKind::Guides] {
            if w::nav_tab(ui, t, &kind_title(k), k == kind, 32.0).clicked() && k != kind {
                io.go(View::UserFiles { user, kind: k });
            }
        }
    });
    ui.add_space(10.0);
    let before = hv.user_filters.get(&(user, kind)).copied().unwrap_or_default();
    let mut filter = before;
    user_filter_bar(hv, ui, t, io, user, kind, &p.name, &mut filter);
    hv.user_filters.insert((user, kind), filter);
    let page_key = format!("user{user}/{kind:?}");
    if filter != before {
        hv.pages.insert(page_key.clone(), 1);
    }
    ui.add_space(12.0);
    let lang = io.lang();
    paint_user_file_page(hv, ui, t, io, user, kind, filter, page_key, &lang);
}

fn paint_user_file_page(
    hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, user: model::SteamId,
    kind: FileKind, filter: hub::UserFilter, page_key: String, lang: &str,
) {
    let page = hv.pages.get(&page_key).copied().unwrap_or(1);
    let key = |page| hub::localized_user_files_key(user, kind, filter, page, lang);
    let req = |page| Request::UserFiles { steam_id: user, kind, filter, page, language: lang.to_owned() };
    let current_key = key(page);
    let have = io.state.hub.files.contains_key(&current_key);
    hv.ask(io, current_key.clone(), have, || req(page));
    let data = match io.state.hub.files.get(&current_key) {
        None => return w::loading(ui, t, &t!("Loading…")),
        Some(Err(e)) if e == "private" => return w::empty(ui, t, icons::LOCK_SIMPLE, t!("This profile is private"), t!("Only their friends can see this.")),
        Some(Err(e)) => {
            if error(ui, t, e) {
                hv.retry(io, req(page));
            }
            return;
        }
        Some(Ok(d)) => d.clone(),
    };
    let pages = u32::try_from(data.total.div_ceil(hub::USER_PAGE as u64)).unwrap_or(u32::MAX).max(1);
    if data.items.is_empty() && page > pages {
        // Only a successful response for this exact query can prove that
        // its current page fell beyond the tail. Reuse the scoped request
        // gate and persist the clamp, so the abandoned page is not retried.
        hv.pages.insert(page_key, pages);
        let last_key = key(pages);
        let have = io.state.hub.files.contains_key(&last_key);
        hv.ask(io, last_key, have, || req(pages));
        ui.ctx().request_repaint();
        return w::loading(ui, t, &t!("Loading…"));
    }
    if data.items.is_empty() {
        if page == 1 && data.total == 0 {
            return w::empty(ui, t, icons::CAMERA, t!("Nothing here yet"), t!("Nothing shared here yet."));
        }
        ui.label(w::text(t!("No results"), 13.0, t.text_dim));
    } else {
        let mixed: Vec<_> = data.items.into_iter().map(|entry| (kind, entry)).collect();
        grid(hv, ui, t, io, &mixed, 280.0);
    }
    if let Some(p) = pager(ui, t, page, pages) {
        hv.pages.insert(page_key, p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_center(output: &egui::FullOutput, matches: impl Fn(&str) -> bool) -> Option<egui::Pos2> {
        fn find(shape: &egui::Shape, matches: &impl Fn(&str) -> bool) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if matches(text.galley.text()) => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, matches)),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|shape| find(&shape.shape, &matches))
    }

    fn pointer_at(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn w53_user_files_keeps_navigation_on_empty_locale_or_shrunk_tail() {
        let user = 17;
        let kind = FileKind::Art;
        let filter = hub::UserFilter { app_id: 42, ..Default::default() };
        let other = hub::UserFilter { app_id: 43, ..filter };
        let page_key = format!("user{user}/{kind:?}");
        let key = |filter, page, language| hub::localized_user_files_key(user, kind, filter, page, language);
        let en = "english";
        let zh = "schinese";
        let receipt = |title: &str, app_id, total| Ok(hub::FilePage {
            total,
            items: vec![FileEntry { id: app_id as u64, title: title.to_owned(), app_id, ..Default::default() }],
        });
        for zoom in [1.0, 1.5] {
            let mut state = client::State::default();
            state.hub.files.insert(key(filter, 4, en), receipt("English tail", 42, 4 * hub::USER_PAGE as u64));
            state.hub.files.insert(key(filter, 4, zh), Ok(hub::FilePage { total: 1, items: Vec::new() }));
            state.hub.files.insert(key(other, 1, zh), receipt("Other app", 43, 1));
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.set_zoom_factor(zoom);
            let theme = Theme::default();
            let mut hv = HubView::default();
            hv.pages.insert(page_key.clone(), 4);
            let draw = |hv: &mut HubView, state: &client::State, filter, lang: &str, time, events| {
                let mut io = Io::new(state, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    events, time: Some(time),
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 950.0))),
                    ..Default::default()
                }, |ui| {
                    egui::CentralPanel::default().show(ui, |ui|
                        paint_user_file_page(hv, ui, &theme, &mut io, user, kind, filter, page_key.clone(), lang));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (out, io.cmds)
            };
            let _ = draw(&mut hv, &state, filter, en, 0.0, vec![]);
            let (before, cmds) = draw(&mut hv, &state, filter, en, 0.1, vec![]);
            assert!(cmds.is_empty() && text_center(&before, |s| s == "English tail").is_some());
            let (clamped, cmds) = draw(&mut hv, &state, filter, zh, 0.2, vec![]);
            assert_eq!(hv.pages.get(&page_key), Some(&1));
            assert!(text_center(&clamped, |s| matches!(s, "English tail" | "Other app")).is_none());
            assert!(matches!(cmds.as_slice(), [Command::Hub(Request::UserFiles {
                steam_id: 17, kind: FileKind::Art, filter: actual, page: 1, language,
            })] if *actual == filter && language == zh));
            assert!(draw(&mut hv, &state, filter, zh, 0.3, vec![]).1.is_empty());

            state.hub.files.insert(key(filter, 1, zh), receipt("Current app", 42, 1));
            let (first, _) = draw(&mut hv, &state, filter, zh, 0.4, vec![]);
            assert!(text_center(&first, |s| s == "Current app").is_some());
            assert!(text_center(&first, |s| s == "Other app").is_none());
            let (other_page, _) = draw(&mut hv, &state, other, zh, 0.5, vec![]);
            assert!(text_center(&other_page, |s| s == "Other app").is_some());
            assert!(text_center(&other_page, |s| s == "Current app").is_none());

            state.hub.files.insert(key(filter, 2, zh), Ok(hub::FilePage {
                total: 3 * hub::USER_PAGE as u64, items: Vec::new(),
            }));
            hv.pages.insert(page_key.clone(), 2);
            let _ = draw(&mut hv, &state, filter, zh, 0.6, vec![]);
            let (middle, cmds) = draw(&mut hv, &state, filter, zh, 0.7, vec![]);
            assert!(cmds.is_empty());
            assert!(text_center(&middle, |s| s == t!("No results")).is_some());
            assert!(text_center(&middle, |s| s == t!("Nothing shared here yet.")).is_none());
            let prev = text_center(&middle, |s| s.ends_with(t!("Previous"))).expect("previous button");
            let next = text_center(&middle, |s| s.ends_with(t!("Next"))).expect("next button");
            let _ = draw(&mut hv, &state, filter, zh, 0.8, vec![egui::Event::PointerMoved(prev), pointer_at(prev, true)]);
            let _ = draw(&mut hv, &state, filter, zh, 0.9, vec![pointer_at(prev, false)]);
            assert_eq!(hv.pages.insert(page_key.clone(), 2), Some(1));
            let _ = draw(&mut hv, &state, filter, zh, 1.0, vec![]);
            let _ = draw(&mut hv, &state, filter, zh, 1.1, vec![egui::Event::PointerMoved(next), pointer_at(next, true)]);
            let _ = draw(&mut hv, &state, filter, zh, 1.2, vec![pointer_at(next, false)]);
            assert_eq!(hv.pages.insert(page_key.clone(), 1), Some(3));

            for (index, (response, expected)) in [
                (Ok(hub::FilePage::default()), t!("Nothing shared here yet.").to_string()),
                (Err("private".into()), t!("This profile is private").to_string()),
                (Err("Synthetic failure".into()), "Synthetic failure".to_owned()),
            ].into_iter().enumerate() {
                state.hub.files.insert(key(filter, 1, zh), response);
                let (out, cmds) = draw(&mut hv, &state, filter, zh, 2.0 + index as f64, vec![]);
                assert!(cmds.is_empty());
                assert!(text_center(&out, |s| s == expected).is_some(), "{expected}");
            }
        }
    }

    #[test]
    fn w53_file_detail_keeps_valid_video_without_primary_thumbnail() {
        let full = "https://example.invalid/full.png";
        let other = "https://example.invalid/other.png";
        let image = |url: &str| hub::Preview { url: Some(url.to_owned()), youtube: None };
        let video = || hub::Preview { url: None, youtube: Some("fixture_001".into()) };
        let item = hub::Item {
            file_type: 3,
            entry: FileEntry { id: 91, app_id: 42, image: Some(full.into()), ..Default::default() },
            previews: vec![image(full), video(), image(other), video(), image("file:///bad.png")],
            ..Default::default()
        };
        let previews = detail_previews(&item);
        assert_eq!(previews.len(), 3);
        assert_eq!(previews[0].url.as_deref(), Some(full));
        assert_eq!(previews[1].youtube.as_deref(), Some("fixture_001"));
        assert_eq!(previews[2].url.as_deref(), Some(other));
        let thumb = "https://example.invalid/thumb.png";
        let with_thumbnail = hub::Item {
            entry: FileEntry { preview: Some(thumb.into()), ..item.entry.clone() },
            previews: vec![
                image(thumb), hub::Preview { url: Some(thumb.into()), ..video() }, image(other),
            ],
            ..item.clone()
        };
        assert_eq!(detail_previews(&with_thumbnail).len(), 3);
        let next_item = hub::Item {
            entry: FileEntry { id: 92, app_id: 43, image: Some(other.into()), ..Default::default() },
            previews: vec![video(), image(full)],
            ..item.clone()
        };

        for zoom in [1.0, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.set_zoom_factor(zoom);
            let state = client::State::default();
            let theme = Theme::default();
            let mut hv = HubView::default();
            let draw = |hv: &mut HubView, item: &hub::Item, time, events| {
                let mut io = Io::new(&state, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    events, time: Some(time),
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 950.0))),
                    ..Default::default()
                }, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| media(hv, ui, &theme, &mut io, item));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!(io.cmds.is_empty() && io.open.is_empty());
                out
            };
            let _ = draw(&mut hv, &item, 0.0, vec![]);
            let before = draw(&mut hv, &item, 0.1, vec![]);
            let video_thumb = text_center(&before, |s| s == icons::PLAY).expect("visible video thumbnail");
            let img_thumb = video_thumb - vec2(118.0, 0.0);
            let _ = draw(&mut hv, &item, 0.2, vec![egui::Event::PointerMoved(video_thumb), pointer_at(video_thumb, true)]);
            let _ = draw(&mut hv, &item, 0.3, vec![pointer_at(video_thumb, false)]);
            assert_eq!(hv.media.get(&item.entry.id), Some(&1));
            let video_frame = draw(&mut hv, &item, 0.4, vec![]);
            let play = text_center(&video_frame, |s| s == icons::PLAY).expect("main play affordance");
            assert!(play.y + 80.0 < video_thumb.y);
            let _ = draw(&mut hv, &item, 0.5, vec![egui::Event::PointerMoved(img_thumb), pointer_at(img_thumb, true)]);
            let _ = draw(&mut hv, &item, 0.6, vec![pointer_at(img_thumb, false)]);
            assert_eq!(hv.media.get(&item.entry.id), Some(&0));
            let image_frame = draw(&mut hv, &item, 0.7, vec![]);
            let after = text_center(&image_frame, |s| s == icons::PLAY).expect("video stays in the strip");
            assert!((after.y - video_thumb.y).abs() < 2.0);
            hv.media.insert(item.entry.id, 1);
            let _ = draw(&mut hv, &next_item, 0.8, vec![]);
            let fresh = draw(&mut hv, &next_item, 0.9, vec![]);
            let next_play = text_center(&fresh, |s| s == icons::PLAY).expect("other file's video stays in strip");
            assert!((next_play.y - video_thumb.y).abs() < 2.0);
            assert_eq!(hv.media.get(&next_item.entry.id), None);
            assert!(hv.lightbox.is_none());
        }
    }

    #[test]
    fn w52_native_guide_section_identity_rejects_reordered_or_replaced_content() {
        let guide = egui::Id::new(("test guide", 42_u32, 17_u64));
        let section = hub::Section { title: "Same heading".into(), html: "<b>First</b>".into() };
        let replacement = hub::Section { title: section.title.clone(), html: "<b>Second</b>".into() };
        let before = guide_section_id(guide, 0, &section);
        assert_eq!(before, guide_section_id(guide, 0, &section));
        assert_ne!(before, guide_section_id(guide, 0, &replacement));
        assert_ne!(before, guide_section_id(guide, 1, &section));
        assert_ne!(before, guide_section_id(guide.with("other visit"), 0, &section));
    }

    #[test]
    fn guide_title_uses_cover_anchor_and_preserves_existing_hit() {
        let cover = egui::Id::new("cover");
        let mut open = None;

        guide_title_hit(&mut open, cover, false);
        assert!(open.is_none());

        guide_title_hit(&mut open, cover, true);
        let hit = open.as_ref().expect("clicked guide title opens reader");
        assert!(matches!(hit.source, super::super::ReaderSource::Pointer));
        assert_eq!(hit.anchor, Some(cover));

        guide_title_hit(&mut open, egui::Id::new("other"), true);
        assert_eq!(open.unwrap().anchor, Some(cover));
    }

    #[test]
    fn w52_native_guide_title_uses_the_single_witness_and_return_id() {
        for (width, zoom) in [(240.0, 1.0), (385.0, 1.5)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.set_zoom_factor(zoom);
            let theme = Theme::default();
            let state = client::State::default();
            let visit = super::super::ReaderVisit { app: 42, generation: 5, token: 7 };
            let guide = FileEntry {
                id: 91, app_id: 42, creator: 17, title: "Synthetic guide title".into(),
                ..Default::default()
            };
            let card = egui::Id::new(("native-guide-card", visit.app, visit.generation,
                visit.token, guide.id, guide.creator));
            let draw = |events: Vec<egui::Event>, time: f64| {
                let mut rows = Vec::new();
                let mut hit = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    events,
                    time: Some(time),
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 1000.0))),
                    ..Default::default()
                }, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        rows.clear();
                        let mut register = |_: &Ui, r: &egui::Response| {
                            rows.push((r.id, r.rect));
                            false
                        };
                        let mut io = Io::new_reader(&state, visit, &mut register, 0.0);
                        hit = guide_tile(ui, &theme, &mut io, &guide, width);
                    });
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (out, rows, hit)
            };
            let _ = draw(Vec::new(), 0.0);
            let (paint, rows, hit) = draw(Vec::new(), 0.1);
            assert!(hit.is_none());
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].0, card);
            let title = paint.shapes.iter().filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == guide.title.as_str() =>
                    Some(text.pos + text.galley.size() * 0.5),
                _ => None,
            }).max_by(|a, b| a.y.total_cmp(&b.y)).expect("saw the title below the cover");
            assert!(title.y > rows[0].1.top() + width * 0.56);
            assert!(rows[0].1.contains(title));
            let event = |pressed| egui::Event::PointerButton {
                pos: title, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let (_, down_rows, down) = draw(vec![egui::Event::PointerMoved(title), event(true)], 0.2);
            assert_eq!(down_rows, rows);
            assert!(down.is_none());
            let (_, up_rows, up) = draw(vec![event(false)], 0.3);
            assert_eq!(up_rows, rows);
            let picked = up.expect("title release selects the witnessed card");
            assert_eq!(picked.anchor, Some(card));
            assert!(matches!(picked.source, super::super::ReaderSource::Pointer));
        }
    }

    #[test]
    fn overlapping_file_pages_keep_first_entry_and_server_order() {
        let entry = |id, title: &str| FileEntry { id, title: title.into(), ..Default::default() };
        let (mut items, mut seen) = (Vec::new(), HashSet::new());
        append_file_page(&mut items, &mut seen, &[entry(3, "A"), entry(1, "B")]);
        append_file_page(&mut items, &mut seen, &[entry(1, "later B"), entry(2, "C")]);
        let visible: Vec<_> = items.iter().map(|e| (e.id, e.title.as_str())).collect();
        assert_eq!(visible, [(3, "A"), (1, "B"), (2, "C")]);
    }

    #[test]
    fn overlapping_file_pages_stop_at_requested_capacity() {
        // [A, B], [B, C] yield only three cards but consume four server slots.
        assert!(has_more_file_pages(1, 2, 4));
        assert!(!has_more_file_pages(2, 2, 4));
        assert!(has_more_file_pages(2, 2, 5));
        assert!(!has_more_file_pages(3, 2, 5));
        assert!(!has_more_file_pages(u32::MAX, 24, u64::MAX));
    }

    #[test]
    fn required_dependencies_report_subscribed_missing_unavailable_and_unconfirmed() {
        super::super::clear_subscribed();
        let mut state = client::State::default();
        state.steam_id = 41;
        state.account = "alice".into();

        // Cached subscribed dependency
        state.hub.items.insert(
            101,
            Ok(hub::Item {
                entry: FileEntry { id: 101, app_id: 11, title: "Core Lib".into(), ..Default::default() },
                subscribed: true,
                ..Default::default()
            }),
        );
        // Cached unsubscribed dependency
        state.hub.items.insert(
            102,
            Ok(hub::Item {
                entry: FileEntry { id: 102, app_id: 11, title: "Assets".into(), ..Default::default() },
                subscribed: false,
                ..Default::default()
            }),
        );
        // Cached banned/unavailable dependency
        state.hub.items.insert(
            103,
            Ok(hub::Item {
                entry: FileEntry { id: 103, app_id: 11, title: "Removed".into(), ..Default::default() },
                banned: true,
                ..Default::default()
            }),
        );
        // Failed lookup dependency
        state.hub.items.insert(104, Err("not found".into()));

        let deps = vec![
            FileEntry { id: 101, app_id: 11, title: "Core Lib".into(), ..Default::default() },
            FileEntry { id: 102, app_id: 11, title: "Assets".into(), ..Default::default() },
            FileEntry { id: 103, app_id: 11, title: "Removed".into(), ..Default::default() },
            FileEntry { id: 104, app_id: 11, title: "Broken".into(), ..Default::default() },
            FileEntry { id: 105, app_id: 11, title: "Uncached".into(), ..Default::default() },
            FileEntry { id: 0, app_id: 11, title: String::new(), ..Default::default() },
        ];

        assert_eq!(dependency_status(&state, &deps[0]), DependencyStatus::Subscribed);
        assert_eq!(dependency_status(&state, &deps[1]), DependencyStatus::Missing);
        assert_eq!(dependency_status(&state, &deps[2]), DependencyStatus::Unavailable);
        assert_eq!(dependency_status(&state, &deps[3]), DependencyStatus::Unavailable);
        assert_eq!(dependency_status(&state, &deps[4]), DependencyStatus::Unconfirmed);
        assert_eq!(dependency_status(&state, &deps[5]), DependencyStatus::Unavailable);
        assert_eq!(missing_dependency_count(&state, &deps), 5);

        // Session subscribe for active account updates dependency 105 to Subscribed.
        let Command::WorkshopMutation(ticket) = super::super::begin_workshop_change(41, 11, 105, true).unwrap() else { panic!() };
        assert!(super::super::SUBSCRIBED.lock().unwrap().as_mut().unwrap()
            .finish(41, ticket, true, std::time::Instant::now()));
        assert_eq!(dependency_status(&state, &deps[4]), DependencyStatus::Subscribed);
        assert_eq!(missing_dependency_count(&state, &deps), 4);

        // Switching account ignores account 41's session subscription cache.
        state.steam_id = 42;
        assert_eq!(dependency_status(&state, &deps[4]), DependencyStatus::Unconfirmed);
        super::super::clear_subscribed();
    }

    #[test]
    fn dependency_art_fallbacks_include_base_capsule_and_header() {
        let dep = FileEntry {
            id: 101,
            app_id: 0,
            preview: Some("https://cdn.example/mod_schinese.jpg".into()),
            ..Default::default()
        };
        let urls = dependency_art_fallbacks(440, &dep);
        assert_eq!(urls.len(), 3);
        assert_eq!(urls[0], "https://cdn.example/mod_schinese.jpg");
        assert_eq!(urls[1], model::art::capsule(440));
        assert_eq!(urls[2], model::art::header(440));
    }
}

#[cfg(test)]
#[test]
fn ui_w15_subscription_confirmation_never_retries_the_mutation_or_defaults_to_false() {
    let mut watch = MembershipWatch {
        confirmed: None, requested: true, follow: Some(SubscriptionFollow {
            wanted: true, remaining: 1, next_at: 2.0,
        }), ..Default::default()
    };
    watch.resolve(Some(false), 3.0);
    assert!(watch.busy());
    assert_eq!(watch.confirmed, None);
    watch.follow.as_mut().unwrap().remaining = 0;
    watch.resolve(None, 4.0);
    assert!(!watch.busy());
    assert!(watch.failed);
    assert_eq!(watch.confirmed, None);
}
