//! Steam Support: help topics, per-game help with fixes we can do right here
//! (verify files, update, open the folder), and your support requests with
//! their full conversations. Steam has no API for creating or answering
//! requests, so those steps open the matching page on help.steampowered.com.

use client::{Command, support::{ReadHandle, ReadTarget}};
use egui::{Align, Align2, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use model::{AppId, art};
use ui::{Theme, icons, widgets as w};

const HELP: &str = "https://help.steampowered.com/en/wizard/";

#[derive(Default)]
pub struct Support {
    owner: Option<model::SteamId>,
    bound: bool,
    game: Option<AppId>,
    search: String,
    open_ticket: Option<String>,
    requested: bool,
    read_scope: Option<(model::SteamId, u64)>,
    list_read: Option<ReadHandle>,
    detail_read: Option<ReadHandle>,
}

fn clean_name(name: &str) -> String {
    name.chars().filter(|c| !matches!(*c, '\u{feff}' | '\u{061c}' | '\u{200e}' | '\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() { ' ' } else { c }).take(160).collect::<String>()
        .split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Keep the numeric topic visible even if a translated title is clipped.
/// Contradictory local copies cannot identify the title by themselves.
pub(crate) fn support_game_label<'a>(app: AppId, account_name: Option<&str>, names: impl Iterator<Item = &'a str>) -> String {
    let mut name = clean_name(account_name.unwrap_or_default());
    if name.is_empty() {
        for local in names {
            let local = clean_name(local);
            if local.is_empty() {
                continue;
            }
            if !name.is_empty() && name != local {
                return format!("#{app}");
            }
            name = local;
        }
    }
    if name.is_empty() { format!("#{app}") } else { format!("#{app}  ·  {name}") }
}

fn game_rank(app: AppId, name: &str, query: &str) -> Option<u8> {
    if app == 0 {
        return None;
    }
    if query.is_empty() {
        return Some(0);
    }
    let digits = query.strip_prefix('#').unwrap_or(query);
    if digits.parse::<u32>().ok() == Some(app) {
        return Some(0);
    }
    let title = name.to_lowercase();
    if title == query {
        Some(1)
    } else if title.starts_with(query) {
        Some(2)
    } else {
        title.contains(query).then_some(3)
    }
}

fn two_column_widths(available: f32) -> Option<(f32, f32)> {
    const SIDE: f32 = 380.0;
    const GAP: f32 = 20.0;
    const MIN_MAIN: f32 = 360.0;
    let main = available - SIDE - GAP;
    (main >= MIN_MAIN).then_some((main, SIDE))
}

fn current_owner(steam_id: model::SteamId, account: &str) -> Option<model::SteamId> {
    (steam_id != 0 && account != "demo").then_some(steam_id)
}

fn can_read(ctx: &Ctx) -> bool {
    ctx.state.support_read_scope().is_some()
}

impl Support {
    fn sync_account(&mut self, current: Option<model::SteamId>) -> bool {
        if !self.bound {
            self.owner = current;
            self.bound = true;
            return false;
        }
        if self.owner != current {
            *self = Self { owner: current, bound: true, ..Self::default() };
            return true;
        }
        false
    }

    fn clear_reads(&mut self) {
        self.list_read = None;
        self.detail_read = None;
        self.requested = false;
    }

    fn sync_read_scope(&mut self, scope: Option<(model::SteamId, u64)>) {
        if self.read_scope != scope {
            self.clear_reads();
            self.read_scope = scope;
        }
    }

    fn open_detail(&mut self, id: Option<String>) {
        self.detail_read = None;
        self.open_ticket = id;
    }

    fn request_list(&mut self, ctx: &Ctx) {
        self.sync_read_scope(ctx.state.support_read_scope());
        let Some((owner, epoch)) = self.read_scope else { return; };
        if self.list_read.is_some() { return; }
        let Some(handle) = ReadHandle::new(owner, epoch, ReadTarget::List) else { return; };
        let read = handle.request().clone();
        self.requested = true;
        self.list_read = Some(handle);
        ctx.send(Command::LoadScopedSupport { read, url: None });
    }

    fn request_detail(&mut self, ctx: &Ctx, id: String, url: String) -> bool {
        self.sync_read_scope(ctx.state.support_read_scope());
        let Some((owner, epoch)) = self.read_scope else { return false; };
        if self.detail_read.is_some() { return false; }
        let Some(handle) = ReadHandle::new(owner, epoch, ReadTarget::Ticket(id)) else { return false; };
        let read = handle.request().clone();
        self.detail_read = Some(handle);
        ctx.send(Command::LoadScopedSupport { read, url: Some(url) });
        true
    }

    fn sync_read_completions(&mut self, state: &client::State) {
        if self.list_read.as_ref().is_some_and(|h| state.support_read_finished(h.request())) {
            self.list_read = None;
        }
        if self.detail_read.as_ref().is_some_and(|h| state.support_read_finished(h.request())) {
            self.detail_read = None;
        }
    }
}

impl Extension for Support {
    fn manifest(&self) -> Manifest {
        Manifest { id: "support", name: "Support", author: "Aurora", description: "Steam Support", core: true, ..Manifest::DEFAULT }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("support", "Support", icons::INFO).hidden().order(970)]
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        // "game:570" opens help for one game.
        self.game = arg.and_then(|a| a.strip_prefix("game:")).and_then(|a| a.parse().ok()).filter(|id| *id != 0);
        self.search.clear();
        // "ticket:HTGDW5X4C6B4HT" (from a notification) opens that request.
        self.clear_reads();
        self.open_detail(arg
            .and_then(|a| a.strip_prefix("ticket:"))
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(String::from));
    }

    fn on_event(&mut self, event: &client::Event, ctx: &mut Ctx) {
        if let client::Event::LoggedIn { steam_id, account } = event {
            self.sync_account(current_owner(*steam_id, account));
        } else if super::community_home::viewer_changed(&mut self.owner, event)
            || matches!(event, client::Event::LoginCancelled)
        {
            *self = Self { bound: true, ..Self::default() };
        }
        self.sync_read_scope(ctx.state.support_read_scope());
        self.sync_read_completions(ctx.state);
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        self.sync_account(current_owner(ctx.state.steam_id, &ctx.state.account));
        self.sync_read_scope(ctx.state.support_read_scope());
        self.sync_read_completions(ctx.state);
        let t = ctx.theme.clone();
        if !self.requested {
            self.request_list(ctx);
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            w::centered(ui, 1100.0, 28.0, |ui| {
                ui.add_space(24.0);
                ui.label(w::text_bold(t!("Steam Support"), 28.0, t.text));
                ui.label(w::text(t!("Fix common problems right here, or get in touch with Steam Support."), 14.0, t.text_dim));
                if client::STANDALONE_ARM {
                    ui.add(egui::Label::new(w::text(format!("{}  {}", icons::EXTERNAL,
                        t!("Marked links open in your browser. Check the Steam account there before replying or requesting a refund.")), 13.0, t.text_dim)).wrap());
                }
                ui.add_space(18.0);
                if let Some(id) = self.open_ticket.clone() {
                    self.conversation(ui, &t, ctx, &id);
                    return;
                }
                if let Some((main, side)) = two_column_widths(ui.available_width()) {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(vec2(main, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(main);
                            match self.game {
                                Some(app) => self.game_help(ui, &t, ctx, app),
                                None => self.topics(ui, &t, ctx),
                            }
                        });
                        ui.add_space(20.0);
                        ui.allocate_ui_with_layout(vec2(side, 0.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(side);
                            self.tickets(ui, &t, ctx);
                        });
                    });
                } else {
                    match self.game {
                        Some(app) => self.game_help(ui, &t, ctx, app),
                        None => self.topics(ui, &t, ctx),
                    }
                    ui.add_space(14.0);
                    self.tickets(ui, &t, ctx);
                }
            });
            ui.add_space(30.0);
        });
    }
}

fn card(ui: &mut Ui, t: &Theme, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(t.surface).stroke(Stroke::new(1.0, t.border)).corner_radius(t.corner()).inner_margin(Margin::same(16)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}

/// A clickable row with an icon, title and wrapping detail.
fn option(ui: &mut Ui, t: &Theme, icon: &str, title: &str, sub: &str, external: bool) -> bool {
    const LEFT_PAD: f32 = 40.0;
    const RIGHT_MARGIN: f32 = 14.0;
    const MARK_GAP: f32 = 10.0;
    const LINE_GAP: f32 = 3.0;
    const VERT_PAD: f32 = 18.0;
    let row_w = ui.available_width().max(1.0);
    let mark = if external { icons::EXTERNAL } else { icons::CARET_RIGHT };
    let mark_galley = ui.painter().layout_no_wrap(mark.to_owned(), w::font(13.0), t.text_faint);
    let right_pad = RIGHT_MARGIN + mark_galley.size().x + MARK_GAP;
    let text_w = (row_w - LEFT_PAD - right_pad).max(1.0);
    let title_galley = ui.painter().layout(title.to_owned(), w::font_semibold(14.0), t.text, text_w);
    let sub_galley = ui.painter().layout(sub.to_owned(), w::font(12.0), t.text_dim, text_w);
    let title_h = title_galley.size().y;
    let content_h = title_h + if sub.is_empty() { 0.0 } else { LINE_GAP + sub_galley.size().y };
    let row_h = (content_h + VERT_PAD).max(54.0);
    let (r, resp) = ui.allocate_exact_size(vec2(row_w, row_h), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    let p = ui.painter();
    p.rect_filled(r, t.corner_small(), w::mix(t.surface, t.surface_hover, hover));
    p.text(pos2(r.left() + 18.0, r.center().y), Align2::CENTER_CENTER, icon, w::font(18.0), t.accent);
    let text_left = r.left() + LEFT_PAD;
    let text_right = (r.right() - right_pad).max(text_left);
    let text_clip = ui.clip_rect().intersect(Rect::from_min_max(pos2(text_left, r.top()), pos2(text_right, r.bottom())));
    let text_p = p.with_clip_rect(text_clip);
    let top_y = r.center().y - content_h * 0.5;
    text_p.galley(pos2(text_left, top_y), title_galley, t.text);
    if !sub.is_empty() {
        text_p.galley(pos2(text_left, top_y + title_h + LINE_GAP), sub_galley, t.text_dim);
    }
    let mark_x = r.right() - RIGHT_MARGIN - mark_galley.size().x;
    let mark_y = r.center().y - mark_galley.size().y * 0.5;
    p.with_clip_rect(ui.clip_rect().intersect(r))
        .galley(pos2(mark_x, mark_y), mark_galley, t.text_faint);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let resp = if external { resp.on_hover_text(t!("Opens in your browser")) } else { resp };
    resp.clicked()
}

impl Support {
    fn topics(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        card(ui, t, |ui| {
            ui.label(w::text_bold(t!("Help with a game"), 17.0, t.text));
            ui.add_space(6.0);
            w::search(ui, t, &mut self.search, &t!("Find a game you own"), ui.available_width().min(360.0));
            ui.add_space(8.0);
            let q = self.search.trim().to_lowercase();
            let mut games: Vec<_> = crate::builtin::entries(ctx.state, ctx.local).into_iter().filter_map(|entry| {
                let name = if entry.name.trim().is_empty() {
                    entry.installed.map_or("", |game| game.name.as_str())
                } else {
                    entry.name
                };
                let rank = game_rank(entry.app_id, name, &q)?;
                let last = entry.installed.and_then(|g| g.last_played);
                Some((rank, std::cmp::Reverse(last.unwrap_or(0)), entry.app_id, last))
            }).collect();
            games.sort_unstable();
            let shown = &games[..games.len().min(8)];
            if shown.is_empty() {
                ui.label(w::text(t!("No games match."), 13.0, t.text_faint));
            }
            for &(_, _, app, last) in shown {
                let name = support_game_label(app, ctx.state.app_name(app),
                    ctx.local.games.iter().filter(|g| g.app_id == app).map(|g| g.name.as_str()));
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::hover());
                let id = ui.make_persistent_id(("support-topic", self.owner, app));
                let resp = ui.interact(r, id, Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, t.corner_small(), t.surface_hover);
                }
                let img = Rect::from_min_size(r.min + vec2(6.0, 5.0), vec2(86.0, 40.0));
                w::image_or_skeleton(ui, t, img, &art::header(app), CornerRadius::same(4));
                let text = ui.painter().with_clip_rect(ui.clip_rect().intersect(r));
                text.text(pos2(img.right() + 12.0, r.top() + 17.0), Align2::LEFT_CENTER, &name, w::font_semibold(14.0), t.text);
                let sub = last.map(|l| t!("last played {when}", when = ui::ago(l))).unwrap_or_default();
                text.text(pos2(img.right() + 12.0, r.top() + 35.0), Align2::LEFT_CENTER, sub, w::font(12.0), t.text_dim);
                if resp.on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.game = Some(app);
                }
            }
        });
        ui.add_space(14.0);
        card(ui, t, |ui| {
            ui.label(w::text_bold(t!("Other topics"), 17.0, t.text));
            ui.add_space(6.0);
            let topics = [
                (icons::CART, t!("Purchases"), t!("Charges, refunds, gifts and pending transactions"), "HelpWithPurchase"),
                (icons::SHIELD, t!("My account"), t!("Account details, Steam Guard, stolen accounts"), "HelpWithAccount"),
                (icons::KEY, t!("I can't sign in"), t!("Forgotten password, lost Steam Guard codes"), "HelpWithLogin"),
                (icons::SWAP, t!("Trading, gifting and the Market"), t!("Trade holds, items, Community Market listings"), "HelpWithTrading"),
                (icons::DESKTOP, t!("Steam Deck and hardware"), t!("Steam Deck, controllers, Steam Link"), "HelpWithHardware"),
            ];
            for (icon, title, sub, path) in topics {
                if option(ui, t, icon, title, sub, true) {
                    crate::links::open_support(ui.ctx(), &format!("{HELP}{path}"));
                }
                ui.add_space(4.0);
            }
            ui.add_space(4.0);
            if option(ui, t, icons::STOREFRONT, t!("My market listings"), t!("See and remove items you're selling"), false) {
                ctx.navigate("inventory", Some("listings".into()));
            }
        });
    }

    fn game_help(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app: AppId) {
        let name = support_game_label(app, ctx.state.app_name(app),
            ctx.local.games.iter().filter(|g| g.app_id == app).map(|g| g.name.as_str()));
        let mut local = ctx.local.games.iter().filter(|g| g.app_id == app);
        let installed = local.next().cloned();
        let ambiguous = local.next().is_some();
        if w::button(ui, t, Some(icons::ARROW_LEFT), t!("All topics"), w::Kind::Ghost, w::Size::Sm).clicked() {
            self.game = None;
        }
        ui.add_space(8.0);
        card(ui, t, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(184.0, 69.0), Sense::hover());
                w::image_or_skeleton(ui, t, r, &art::header(app), t.corner_small());
                ui.vertical(|ui| {
                    ui.add(egui::Label::new(w::text_bold(&name, 20.0, t.text)).wrap());
                    match &installed {
                        Some(_) if ambiguous => ui.label(w::text(t!("Unknown"), 13.0, t.text_dim)),
                        Some(g) if g.state != model::InstallState::Installed => {
                            ui.label(w::text(i18n::tr_dyn(g.state.label()), 13.0, t.text_dim))
                        }
                        Some(g) => ui.label(w::text(t!("Installed · {time} played", time = ui::playtime(g.playtime_minutes.unwrap_or(0))), 13.0, t.text_dim)),
                        None => ui.label(w::text(t!("Not installed"), 13.0, t.text_dim)),
                    };
                });
            });
        });
        ui.add_space(14.0);
        card(ui, t, |ui| {
            ui.label(w::text_bold(t!("Try these first"), 17.0, t.text));
            ui.label(w::text(t!("Most problems with a game are fixed by one of these."), 12.5, t.text_dim));
            ui.add_space(8.0);
            if installed.is_some() {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let verify_hint = t!("Check installed files without starting a download");
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let verify_hint = t!("Find and repair missing or damaged files");
                if option(ui, t, icons::CHECK, t!("Verify game files"), verify_hint, false) {
                    ctx.navigate("library", Some(format!("verify:{app}")));
                }
                ui.add_space(4.0);
                if option(ui, t, icons::REFRESH, t!("Check for updates"), t!("Download the latest version of the game"), false) {
                    ctx.navigate("library", Some(format!("update:{app}")));
                }
                ui.add_space(4.0);
                if !ambiguous && option(ui, t, icons::FOLDER, t!("Open the game's folder"), t!("See the installed files"), false) {
                    if let Some(g) = &installed {
                        local::open_folder(&g.install_dir);
                    }
                }
                ui.add_space(4.0);
                if option(ui, t, icons::GEAR, t!("Reset launch options"), t!("Clear custom launch options that may stop it starting"), false) {
                    ctx.navigate("library", Some(format!("resetargs:{app}")));
                }
                ui.add_space(4.0);
                if option(ui, t, icons::TRASH, t!("Reinstall the game"), t!("Uninstall it, then install it again"), false) {
                    ctx.navigate("library", Some(format!("uninstall:{app}")));
                }
            } else if option(ui, t, icons::DOWNLOAD, t!("Install the game"), t!("Download it to this PC"), false) {
                ctx.navigate("library", Some(format!("install:{app}")));
            }
            ui.add_space(4.0);
            if option(ui, t, icons::CHATS, t!("Ask the community"), t!("The game's discussion forums"), false) {
                ctx.navigate("discussions", Some(app.to_string()));
            }
        });
        ui.add_space(14.0);
        card(ui, t, |ui| {
            ui.label(w::text_bold(t!("Contact Steam Support"), 17.0, t.text));
            ui.label(w::text(t!("Refunds, purchase problems and anything else about this game."), 12.5, t.text_dim));
            ui.add_space(8.0);
            if option(ui, t, icons::COINS, t!("Request a refund"), t!("Usually possible within 14 days of purchase and under 2 hours played"), true) {
                crate::links::open_support(ui.ctx(), &format!("{HELP}HelpWithGame/?appid={app}"));
            }
            ui.add_space(4.0);
            if option(ui, t, icons::INFO, t!("Other problems with this game"), t!("Steam Support's help for this game"), true) {
                crate::links::open_support(ui.ctx(), &format!("{HELP}HelpWithGame/?appid={app}"));
            }
        });
    }

    fn tickets(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        card(ui, t, |ui| {
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("Your support requests"), 17.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, icons::REFRESH, t!("Refresh"), false, 0).clicked() {
                        self.request_list(ctx);
                    }
                });
            });
            ui.add_space(6.0);
            match &ctx.state.support_tickets {
                None if !can_read(ctx) => {
                    ui.label(w::text(t!("You're offline"), 13.0, t.text_dim));
                }
                None => {
                    for _ in 0..3 {
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
                        w::skeleton(ui, t, r.shrink2(vec2(0.0, 4.0)), t.corner_small());
                    }
                }
                Some(Err(_)) if self.list_read.is_some() => {
                    ui.spinner();
                }
                Some(Err(e)) => {
                    ui.add(egui::Label::new(w::text(t!("Couldn't load your requests: {error}", error = i18n::tr_dyn(e)), 12.5, t.text_faint)).wrap());
                }
                Some(Ok(list)) if list.is_empty() => {
                    ui.label(w::text(t!("You haven't contacted Steam Support yet."), 13.0, t.text_faint));
                }
                Some(Ok(list)) => {
                    let list = list.clone();
                    for tk in list {
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(1.0), 56.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, t.corner_small(), t.surface_hover);
                        }
                        let img = Rect::from_min_size(r.min + vec2(6.0, 10.0), vec2(36.0, 36.0));
                        match &tk.icon {
                            Some(u) => w::image_or_skeleton(ui, t, img, u, CornerRadius::same(4)),
                            None => w::placeholder(ui, t, img, "", CornerRadius::same(4)),
                        }
                        let x = img.right() + 10.0;
                        let p = ui.painter();
                        let color = if tk.open { t.online } else { t.text_faint };
                        let status_galley = p.layout_no_wrap(tk.status.clone(), w::font_semibold(11.5), color);
                        let right_edge = (r.right() - 8.0).max(x);
                        let status_x = (right_edge - status_galley.size().x).max(x);
                        let title_right = (status_x - 8.0).max(x);
                        let width = (title_right - x).max(1.0);
                        let title = p.layout(tk.title.clone(), w::font_semibold(13.0), t.text, width);
                        let first = title.rows.first().map(|row| row.text()).unwrap_or_default();
                        let title_clip = ui.clip_rect().intersect(Rect::from_min_max(pos2(x, r.top()), pos2(title_right, r.bottom())));
                        p.with_clip_rect(title_clip)
                            .text(pos2(x, r.top() + 18.0), Align2::LEFT_CENTER, first, w::font_semibold(13.0), t.text);
                        let row_clip = ui.clip_rect().intersect(Rect::from_min_max(pos2(x, r.top()), pos2(right_edge, r.bottom())));
                        p.with_clip_rect(row_clip)
                            .text(pos2(x, r.top() + 37.0), Align2::LEFT_CENTER, format!("{} · {}", tk.area, tk.updated), w::font(12.0), t.text_dim);
                        let status_y = r.top() + 18.0 - status_galley.size().y * 0.5;
                        p.with_clip_rect(row_clip)
                            .galley(pos2(status_x, status_y), status_galley, color);
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&tk.title).clicked() {
                            self.open_detail(Some(tk.id.clone()));
                        }
                    }
                }
            }
            ui.add_space(6.0);
            if ui.link(w::text(format!("{}  {}", icons::EXTERNAL, t!("All requests on Steam Support")), 12.5, t.accent)).clicked() {
                crate::links::open_support(ui.ctx(), &format!("{HELP}HelpRequests"));
            }
        });
    }

    fn conversation(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: &str) {
        self.sync_read_scope(ctx.state.support_read_scope());
        self.sync_read_completions(ctx.state);
        // Notifications give the code without dashes; the list has them.
        let plain = |s: &str| s.replace('-', "");
        let code = plain(id);
        let ticket = ctx.state.support_tickets.as_ref().and_then(|r| r.as_ref().ok())
            .and_then(|l| l.iter().find(|x| !code.is_empty() && plain(&x.id) == code)).cloned();
        ui.horizontal(|ui| {
            if w::button(ui, t, Some(icons::ARROW_LEFT), t!("Back"), w::Kind::Ghost, w::Size::Sm).clicked() {
                self.open_detail(None);
            }
            if let Some(tk) = &ticket {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if tk.open { t!("Reply on Steam Support") } else { t!("Open on Steam Support") };
                    if w::button(ui, t, Some(icons::EXTERNAL), label, w::Kind::Secondary, w::Size::Sm).clicked() {
                        crate::links::open_support(ui.ctx(), &tk.url);
                    }
                });
            }
        });
        ui.add_space(8.0);
        if self.open_ticket.is_none() {
            return;
        }
        let Some(tk) = ticket else {
            if !can_read(ctx) {
                ui.label(w::text(t!("You're offline"), 13.0, t.text_dim));
            } else if self.list_read.is_some() {
                ui.spinner();
            } else {
                ui.label(w::text(t!("This support request is unavailable."), 14.0, t.text_dim));
                if w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    self.request_list(ctx);
                }
            }
            return;
        };
        ui.label(w::text_bold(&tk.title, 22.0, t.text));
        ui.label(w::text(format!("{} · {} · {}", tk.area, tk.status, tk.id), 13.0, t.text_dim));
        ui.add_space(12.0);
        let online = can_read(ctx);
        let messages = ctx.state.support_messages.get(&tk.id);
        let pending = self.detail_read.as_ref().is_some_and(|read|
            matches!(read.request().target(), ReadTarget::Ticket(id) if id == &tk.id));
        // The service can return message headers with no renderable body.
        // Use the same parsed blocks for retry eligibility and for display.
        let parsed = messages.and_then(|result| result.as_ref().ok())
            .filter(|_| !pending)
            .map(|messages| messages.iter().map(|m| (m, store::html::parse(&m.html))).collect::<Vec<_>>());
        let retryable = matches!(messages, Some(Err(_)))
            || parsed.as_ref().is_some_and(|messages| messages.iter().all(|(_, blocks)| blocks.is_empty()));
        let retry = retryable && online && !pending
            && w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Sm).clicked();
        if online && (messages.is_none() || retry) && self.request_detail(ctx, tk.id, tk.url) {
            ui.spinner();
            return;
        }
        match messages {
            None if !online => {
                ui.label(w::text(t!("You're offline"), 13.0, t.text_dim));
            }
            None => {
                ui.spinner();
            }
            Some(_) if pending => {
                ui.spinner();
            }
            Some(Err(e)) => {
                ui.label(w::text(i18n::tr_dyn(e), 13.0, t.text_faint));
            }
            Some(Ok(messages)) if messages.is_empty() => {
                ui.label(w::text(t!("No readable messages. Open the request on Steam Support."), 14.0, t.text_dim));
            }
            Some(Ok(_)) => {
                let width = ui.available_width();
                for (m, blocks) in parsed.into_iter().flatten() {
                    let fill = if m.from_steam { t.surface } else { t.raised };
                    egui::Frame::new()
                        .fill(fill)
                        .stroke(Stroke::new(1.0, if m.from_steam { t.accent.gamma_multiply(0.4) } else { t.border }))
                        .corner_radius(t.corner())
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            ui.set_width((width - 34.0).max(1.0));
                            let who = if m.from_steam { format!("{}  {}", icons::SHIELD, m.header) } else { m.header.clone() };
                            ui.label(w::text_semibold(who, 12.5, if m.from_steam { t.accent } else { t.text_dim }));
                            ui.add_space(6.0);
                            if blocks.is_empty() {
                                ui.label(w::text(t!("No readable messages. Open the request on Steam Support."), 14.0, t.text_dim));
                            } else {
                                crate::builtin::store::blocks(ui, t, &blocks, (width - 40.0).max(1.0));
                            }
                        });
                    ui.add_space(10.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_topic_keeps_the_numeric_target_even_for_conflicting_names() {
        assert_eq!(support_game_label(42, Some("  "), ["Game", "Other"].into_iter()), "#42");
        assert_eq!(support_game_label(42, None, ["Game", "Game"].into_iter()), "#42  ·  Game");
        assert_eq!(support_game_label(42, Some("Long\nName"), ["Other"].into_iter()), "#42  ·  Long Name");
        assert_eq!(game_rank(42, "Game", "#42"), Some(0));
        assert_eq!(game_rank(0, "Game", ""), None);
        assert!(two_column_widths(640.0).is_none() && two_column_widths(860.0).is_some());
    }

    #[test]
    fn support_topic_rebind_discards_the_prior_account_and_drafts() {
        let mut page = Support::default();
        page.on_navigate("support", Some("game:42"));
        assert!(!page.sync_account(Some(7)));
        assert_eq!(page.game, Some(42));
        page.search = "draft".into();
        assert!(page.sync_account(Some(8)));
        assert!(page.game.is_none() && page.search.is_empty());
        page.on_navigate("support", Some("game:0"));
        assert!(page.game.is_none());
        page.on_navigate("support", Some("ticket:Hi-Ab"));
        assert_eq!(page.open_ticket.as_deref(), Some("Hi-Ab"));
        assert!(page.sync_account(None) && page.open_ticket.is_none());
    }

    struct PaintedText {
        text: String,
        rect: Rect,
        clip: Rect,
        rows: usize,
    }

    fn collect_texts(frame: &egui::FullOutput) -> Vec<PaintedText> {
        fn walk(clip: Rect, shape: &egui::epaint::Shape, out: &mut Vec<PaintedText>) {
            match shape {
                egui::epaint::Shape::Text(text) => {
                    out.push(PaintedText {
                        text: text.galley.text().to_owned(),
                        rect: text.galley.rect.translate(text.pos.to_vec2()),
                        clip,
                        rows: text.galley.rows.len(),
                    });
                }
                egui::epaint::Shape::Vec(shapes) => {
                    for s in shapes {
                        walk(clip, s, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &frame.shapes {
            walk(clipped.clip_rect, &clipped.shape, &mut out);
        }
        out
    }

    fn has_spinner_path(frame: &egui::FullOutput) -> bool {
        fn walk(shape: &egui::epaint::Shape) -> bool {
            match shape {
                egui::epaint::Shape::Path(path) => !path.closed && path.points.len() >= 4,
                egui::epaint::Shape::Vec(shapes) => shapes.iter().any(walk),
                _ => false,
            }
        }
        frame.shapes.iter().any(|clipped| walk(&clipped.shape))
    }

    fn raw_input(size: egui::Vec2, click: Option<(egui::Pos2, bool)>) -> egui::RawInput {
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        if let Some((pos, pressed)) = click {
            raw.events = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
        }
        raw
    }

    fn online_state() -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 76561198000000042, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 76561198000000042, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        state
    }

    fn fixture_receipt(state: &mut client::State, target: ReadTarget, result: client::support::ReadResult) -> client::Event {
        let (owner, epoch) = state.support_read_scope().expect("fixture has a live request scope");
        let hold = ReadHandle::new(owner, epoch, target).unwrap();
        let read = hold.request().clone();
        state.apply(&client::Event::SupportReadStarted { read: read.clone() });
        let event = client::Event::SupportReadFinished { read, result };
        state.apply(&event);
        event
    }

    #[test]
    fn w53_builtin_support_option_and_tickets_clip_and_reflow_across_locales() {
        let egui = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&egui);
        let theme = Theme::default();
        let local = local::LocalState::default();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();

        let locales = [
            (i18n::Lang::English, "Waiting for Steam Support response"),
            (i18n::Lang::SimplifiedChinese, "等待客服团队进一步回复"),
            (i18n::Lang::Russian, "Ожидает ответа службы поддержки"),
            (i18n::Lang::French, "En attente de réponse du support"),
            (i18n::Lang::Spanish, "Esperando respuesta del soporte"),
        ];

        for (lang, status_label) in locales {
            crate::builtin::with_language(lang, || {
                let mut state = online_state();
                let ticket = model::SupportTicket {
                    id: "HT-LONG-53".into(),
                    title: "TK53 ExtremelyLongUnbrokenSupportTicketTitleForNarrowLayoutClipCheck".into(),
                    area: "Synthetic Very Long Localized Support Area Name For Overflow Testing".into(),
                    icon: None,
                    status: status_label.into(),
                    open: true,
                    updated: "Oct 31, 2026".into(),
                    url: "https://help.steampowered.com/en/wizard/HelpRequest/HT-LONG-53".into(),
                };
                fixture_receipt(&mut state, ReadTarget::List, client::support::ReadResult::List(Ok(vec![ticket.clone()])));

                for width in [760.0_f32, 860.0_f32] {
                    let mut page = Support::default();
                    let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                    let mut out = egui.run_ui(raw_input(vec2(width, 1600.0), None), |ui| {
                        page.page("support", ui, &mut ctx);
                    });
                    textures.finish(&mut out);

                    let texts = collect_texts(&out);
                    let marks: Vec<&PaintedText> = texts
                        .iter()
                        .filter(|item| item.text == icons::EXTERNAL || item.text == icons::CARET_RIGHT)
                        .collect();
                    assert!(marks.len() >= 6, "expected option trailing marks for {lang:?} at {width}px");

                    let option_subs = [
                        t!("Charges, refunds, gifts and pending transactions"),
                        t!("Trade holds, items, Community Market listings"),
                        t!("See and remove items you're selling"),
                    ];
                    for sub in option_subs {
                        let painted = texts
                            .iter()
                            .find(|item| item.text == sub)
                            .unwrap_or_else(|| panic!("missing option subtitle {sub:?} for {lang:?} at {width}px"));
                        let visible = painted.rect.intersect(painted.clip);
                        assert!(visible.is_positive(), "option subtitle should be visible for {lang:?} at {width}px");
                        assert!(
                            painted.clip.right() <= width + 0.5 && visible.right() <= painted.clip.right() + 0.5,
                            "option subtitle overflowed viewport for {lang:?} at {width}px"
                        );
                        let row_mark = marks
                            .iter()
                            .find(|m| m.rect.center().y >= painted.clip.top() && m.rect.center().y <= painted.clip.bottom())
                            .unwrap_or_else(|| panic!("missing row mark for subtitle {sub:?} ({lang:?} @ {width}px)"));
                        assert!(
                            painted.clip.right() <= row_mark.rect.left() - 1.0
                                && visible.right() <= row_mark.rect.left() - 1.0,
                            "option subtitle overlapped right icon for {lang:?} at {width}px: clip_right={} vis_right={} mark_left={}",
                            painted.clip.right(),
                            visible.right(),
                            row_mark.rect.left(),
                        );
                        if painted.rows > 1 {
                            assert!(
                                painted.rect.bottom() <= painted.clip.bottom() + 0.5,
                                "wrapped option subtitle clipped vertically for {lang:?} at {width}px"
                            );
                        }
                    }

                    let status_item = texts
                        .iter()
                        .find(|item| item.text == status_label)
                        .unwrap_or_else(|| panic!("missing ticket status for {lang:?} at {width}px"));
                    let title_item = texts
                        .iter()
                        .find(|item| item.text.starts_with("TK53"))
                        .unwrap_or_else(|| panic!("missing ticket title for {lang:?} at {width}px"));
                    let expected_meta = format!("{} · {}", ticket.area, ticket.updated);
                    let meta_item = texts
                        .iter()
                        .find(|item| item.text == expected_meta)
                        .unwrap_or_else(|| panic!("missing ticket metadata line for {lang:?} at {width}px"));

                    let title_vis = title_item.rect.intersect(title_item.clip);
                    assert!(
                        title_item.clip.right() <= status_item.rect.left() - 1.0
                            && title_vis.right() <= status_item.rect.left() - 1.0,
                        "ticket title overlapped status for {lang:?} at {width}px: title_clip={} status_left={}",
                        title_item.clip.right(),
                        status_item.rect.left(),
                    );
                    let meta_vis = meta_item.rect.intersect(meta_item.clip);
                    assert!(
                        meta_item.clip.right() <= status_item.clip.right() + 0.5
                            && meta_vis.right() <= width + 0.5,
                        "ticket metadata line overflowed card for {lang:?} at {width}px: meta_clip={} status_clip={}",
                        meta_item.clip.right(),
                        status_item.clip.right(),
                    );
                }
            });
        }

        // Conversation width clamping must not panic in ultra-narrow containers.
        let mut state = online_state();
        let ticket = model::SupportTicket {
            id: "HT-NARROW-1".into(),
            title: "Narrow conversation".into(),
            area: "Account".into(),
            status: "Open".into(),
            open: true,
            updated: "Today".into(),
            url: "https://help.steampowered.com/en/wizard/HelpRequest/HT-NARROW-1".into(),
            ..Default::default()
        };
        fixture_receipt(&mut state, ReadTarget::List, client::support::ReadResult::List(Ok(vec![ticket])));
        fixture_receipt(&mut state, ReadTarget::Ticket("HT-NARROW-1".into()), client::support::ReadResult::Ticket(Ok(vec![model::SupportMessage {
                from_steam: true,
                header: "Support".into(),
                html: "<p>Synthetic reply body</p>".into(),
            }])));
        let mut page = Support::default();
        page.on_navigate("support", Some("ticket:HT-NARROW-1"));
        let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        let mut out = egui.run_ui(raw_input(vec2(20.0, 400.0), None), |ui| {
            page.conversation(ui, &theme, &mut ctx, "HT-NARROW-1");
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w53_builtin_support_ticket_retry_loading_and_empty_ticket_arg() {
        let egui = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&egui);
        let theme = Theme::default();
        let local = local::LocalState::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();

        let mut state = online_state();
        let err_event = fixture_receipt(&mut state, ReadTarget::List,
            client::support::ReadResult::List(Err("synthetic timeout".into())));

        let mut page = Support::default();
        page.on_navigate("support", Some("ticket:"));
        assert!(page.open_ticket.is_none(), "empty ticket: arg must not open detail page");
        page.on_navigate("support", Some("ticket:   "));
        assert!(page.open_ticket.is_none(), "whitespace-only ticket: arg must not open detail page");
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            page.on_event(&err_event, &mut ctx);
            page.requested = true;
            let mut out = egui.run_ui(raw_input(vec2(860.0, 900.0), None), |ui| {
                page.page("support", ui, &mut ctx);
            });
            textures.finish(&mut out);
            let texts = collect_texts(&out);
            assert!(
                texts.iter().any(|item| item.text == t!("Help with a game")),
                "empty ticket: must stay on main support page"
            );
            assert!(
                !texts.iter().any(|item| item.text == t!("This support request is unavailable.")),
                "empty ticket: must not enter unavailable conversation view"
            );
            assert!(
                texts.iter().any(|item| item.text.contains("synthetic timeout")),
                "initial error should be shown before retry"
            );

            let refresh_pos = texts
                .iter()
                .find(|item| item.text == icons::REFRESH)
                .expect("refresh icon button must be painted")
                .rect
                .center();
            let mut press = egui.run_ui(raw_input(vec2(860.0, 900.0), Some((refresh_pos, true))), |ui| {
                page.page("support", ui, &mut ctx);
            });
            textures.finish(&mut press);
            let mut release = egui.run_ui(raw_input(vec2(860.0, 900.0), Some((refresh_pos, false))), |ui| {
                page.page("support", ui, &mut ctx);
            });
            textures.finish(&mut release);
        }

        assert!(page.list_read.is_some(), "clicking refresh after failure must enter listing state");
        let Command::LoadScopedSupport { read, url: None } = rx.try_recv()
            .expect("clicking refresh after failure must emit a scoped list command") else { panic!("expected list command"); };
        assert_eq!(read.target(), &ReadTarget::List);
        assert!(rx.try_recv().is_err(), "only one list retry");
        state.apply(&client::Event::SupportReadStarted { read: read.clone() });

        // While retry is in flight, stale error must be replaced by a loading indicator.
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let mut out = egui.run_ui(raw_input(vec2(860.0, 900.0), None), |ui| {
                page.page("support", ui, &mut ctx);
            });
            textures.finish(&mut out);
            let texts = collect_texts(&out);
            assert!(
                !texts.iter().any(|item| item.text.contains("synthetic timeout")),
                "stale error must not remain visible while retrying"
            );
            assert!(
                has_spinner_path(&out),
                "retry loading state must render spinner indicator"
            );
        }

        // Once tickets arrive, listing clears and the ticket list renders.
        let ok_event = client::Event::SupportReadFinished { read, result: client::support::ReadResult::List(Ok(vec![model::SupportTicket {
            id: "HT-OK-99".into(),
            title: "Recovered ticket".into(),
            area: "Purchases".into(),
            status: "Open".into(),
            open: true,
            updated: "Now".into(),
            url: "https://help.steampowered.com/en/wizard/HelpRequest/HT-OK-99".into(),
            ..Default::default()
        }])) };
        state.apply(&ok_event);
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            page.on_event(&ok_event, &mut ctx);
            let mut out = egui.run_ui(raw_input(vec2(860.0, 900.0), None), |ui| {
                page.page("support", ui, &mut ctx);
            });
            textures.finish(&mut out);
            assert!(page.list_read.is_none());
            let texts = collect_texts(&out);
            assert!(texts.iter().any(|item| item.text == "Recovered ticket"));
        }
    }

    #[test]
    fn w53_support_unreadable_detail_retries_only_online_and_once() {
        let egui = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&egui);
        let theme = Theme::default();
        let local = local::LocalState::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let id = "HT-EMPTY-53";
        let url = "https://help.steampowered.com/en/wizard/HelpRequest/HT-EMPTY-53";
        let mut page = Support::default();
        page.on_navigate("support", Some("ticket:HT-EMPTY-53"));
        let mut state = online_state();
        fixture_receipt(&mut state, ReadTarget::List, client::support::ReadResult::List(Ok(vec![model::SupportTicket {
            id: id.into(), title: "Synthetic support request".into(), url: url.into(),
            ..Default::default()
        }])));
        fixture_receipt(&mut state, ReadTarget::Ticket(id.into()),
            client::support::ReadResult::Ticket(Ok(vec![model::SupportMessage {
                from_steam: true, header: "Synthetic author".into(), html: "<p>&nbsp;</p>".into(),
            }])));
        let offline = client::Event::Link(client::Link::Offline);
        state.apply(&offline);

        let mut render = |page: &mut Support, state: &client::State, event: Option<&client::Event>, click| {
            let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            if let Some(event) = event {
                page.on_event(event, &mut ctx);
            }
            let mut out = egui.run_ui(raw_input(vec2(860.0, 640.0), click), |ui| {
                page.conversation(ui, &theme, &mut ctx, id);
            });
            textures.finish(&mut out);
            collect_texts(&out)
        };

        let retry_label = t!("Try again");
        let has_retry = |texts: &[PaintedText]| texts.iter().any(|item| item.text.ends_with(retry_label));
        let offline_texts = render(&mut page, &state, Some(&offline), None);
        assert!(!has_retry(&offline_texts));
        let offline_back = offline_texts.iter().find(|item| item.text.ends_with(t!("Back")))
            .expect("Back must stay available offline").rect.center();
        render(&mut page, &state, None, Some((offline_back, true)));
        render(&mut page, &state, None, Some((offline_back, false)));
        assert!(page.open_ticket.is_none(), "Back must leave the offline detail");
        assert!(rx.try_recv().is_err(), "offline detail and Back must not enqueue work");
        page.on_navigate("support", Some("ticket:HT-EMPTY-53"));

        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch { owner: 76561198000000042, epoch: 2 });
        let online_texts = render(&mut page, &state, None, None);
        assert!(online_texts.iter().any(|item| item.text == t!("No readable messages. Open the request on Steam Support.")));
        let retry = online_texts.iter().find(|item| item.text.ends_with(retry_label))
            .expect("a rendered unreadable body must expose retry after reconnect").rect.center();
        render(&mut page, &state, None, Some((retry, true)));
        render(&mut page, &state, None, Some((retry, false)));
        let Command::LoadScopedSupport { read, url: Some(got_url) } =
            rx.try_recv().expect("retry must emit one offline-fixture read command")
        else { panic!("expected a read-only request for the current ticket"); };
        assert_eq!(read.target(), &ReadTarget::Ticket(id.into()));
        assert_eq!(got_url, url);
        state.apply(&client::Event::SupportReadStarted { read: read.clone() });
        assert!(!has_retry(&render(&mut page, &state, None, None)));
        assert!(rx.try_recv().is_err(), "pending detail must not duplicate the read");

        let recovered = client::Event::SupportReadFinished {
            read,
            result: client::support::ReadResult::Ticket(Ok(vec![model::SupportMessage {
                from_steam: true, header: "Synthetic author".into(), html: "<p>Recovered body.</p>".into(),
            }])),
        };
        state.apply(&recovered);
        let texts = render(&mut page, &state, Some(&recovered), None);
        assert!(!has_retry(&texts), "readable content must not offer the empty-detail retry");
        assert!(texts.iter().any(|item| item.text.contains("Recovered body.")));
        assert!(page.detail_read.is_none());
        let back = texts.iter().find(|item| item.text.ends_with(t!("Back"))).expect("Back stays available").rect.center();
        render(&mut page, &state, None, Some((back, true)));
        render(&mut page, &state, None, Some((back, false)));
        assert!(page.open_ticket.is_none(), "Back must leave the detail");
        assert!(rx.try_recv().is_err(), "Back must not submit or enqueue a read");
    }

    struct ReadFixture {
        state: client::State,
        theme: Theme,
        local: local::LocalState,
        client: client::Client,
        rx: tokio::sync::mpsc::UnboundedReceiver<Command>,
        registry: extensions::Registry,
        actions: Vec<extensions::Action>,
    }

    impl ReadFixture {
        fn new() -> Self {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            Self { state: online_state(), theme: Theme::default(), local: local::LocalState::default(),
                client: client::Client::from_sender(tx), rx, registry: extensions::Registry::default(), actions: Vec::new() }
        }

        fn ctx(&mut self) -> Ctx<'_> {
            Ctx::new(&self.state, &self.local, &self.theme, 1.0, &self.client, &mut self.registry, &mut self.actions)
        }

        fn deliver(&mut self, page: &mut Support, event: client::Event) {
            self.state.apply(&event);
            page.on_event(&event, &mut self.ctx());
        }

        fn begin(&mut self, page: &mut Support, target: ReadTarget) -> client::support::ReadRequest {
            let wanted_url = match &target {
                ReadTarget::List => { page.request_list(&self.ctx()); None }
                ReadTarget::Ticket(id) => {
                    let url = format!("{HELP}HelpRequest/{id}");
                    assert!(page.request_detail(&self.ctx(), id.clone(), url.clone()));
                    Some(url)
                }
            };
            let Command::LoadScopedSupport { read, url } = self.rx.try_recv().expect("real Support read command")
            else { panic!("expected Support read command"); };
            assert_eq!(read.target(), &target);
            assert_eq!(url, wanted_url);
            self.deliver(page, client::Event::SupportReadStarted { read: read.clone() });
            read
        }

        fn finish(&mut self, page: &mut Support, read: client::support::ReadRequest, result: client::support::ReadResult) {
            self.deliver(page, client::Event::SupportReadFinished { read, result });
        }
    }

    // Preserve the independently useful older cross-ID, game and no-hit route
    // regression, now with the real request/State/observer contract.
    #[test]
    fn w53_support_distinct_late_receipts_do_not_replace_new_route() {
        use client::support::ReadResult;
        let mut f = ReadFixture::new();
        let mut page = Support::default();
        page.on_navigate("support", Some("ticket:OLD"));
        let old_list = f.begin(&mut page, ReadTarget::List);
        let old = f.begin(&mut page, ReadTarget::Ticket("OLD".into()));

        page.on_navigate("support", Some("game:123"));
        page.search = "unmatched synthetic search".into();
        f.finish(&mut page, old.clone(), ReadResult::Ticket(Ok(Vec::new())));
        assert_eq!(page.game, Some(123));
        assert!(page.open_ticket.is_none());
        assert_eq!(page.search, "unmatched synthetic search");
        assert!(page.detail_read.is_none());
        f.finish(&mut page, old_list.clone(), ReadResult::List(Ok(Vec::new())));
        assert!(page.list_read.is_none());
        assert_eq!(page.game, Some(123));
        assert!(page.open_ticket.is_none());
        assert_eq!(page.search, "unmatched synthetic search");

        f.deliver(&mut page, client::Event::Link(client::Link::Offline));
        f.deliver(&mut page, client::Event::Link(client::Link::Online));
        f.deliver(&mut page, client::Event::LaunchEpoch { owner: 76561198000000042, epoch: 2 });
        page.on_navigate("support", Some("ticket:NEW"));
        let current = f.begin(&mut page, ReadTarget::Ticket("NEW".into()));
        f.finish(&mut page, old, ReadResult::Ticket(Err("late synthetic failure".into())));
        assert_eq!(page.open_ticket.as_deref(), Some("NEW"));
        assert!(page.game.is_none());
        assert!(page.detail_read.is_some(), "a distinct late reply must not finish the new detail");
        f.finish(&mut page, old_list, ReadResult::List(Err("late synthetic list failure".into())));
        assert_eq!(page.open_ticket.as_deref(), Some("NEW"));
        assert!(page.detail_read.is_some());
        f.finish(&mut page, current, ReadResult::Ticket(Ok(Vec::new())));
        assert_eq!(page.open_ticket.as_deref(), Some("NEW"));
        assert!(page.detail_read.is_none());
        assert!(f.rx.try_recv().is_err(), "route/event reduction must not issue another command");
        assert!(f.actions.is_empty(), "late replies must not enqueue navigation");
    }

    #[test]
    fn w53_support_same_id_reentry_read_order_is_independent_per_lane() {
        use client::support::ReadResult;
        for old_first in [true, false] {
            let mut f = ReadFixture::new();
            let mut page = Support::default();
            let target = ReadTarget::Ticket("HT-SAME".into());
            page.on_navigate("support", Some("ticket:HT-SAME"));
            let old_list = f.begin(&mut page, ReadTarget::List);
            let old_detail = f.begin(&mut page, target.clone());
            // B/Back retires only the conversation. A new outside visit
            // retires the list as well, even if the selected ticket ID is identical.
            page.open_detail(None);
            assert!(page.detail_read.is_none() && page.list_read.is_some());
            page.on_navigate("support", Some("ticket:HT-SAME"));
            let new_list = f.begin(&mut page, ReadTarget::List);
            let new_detail = f.begin(&mut page, target);
            let old_list_out = ReadResult::List(Err("retired list".into()));
            let old_detail_out = ReadResult::Ticket(Err("retired detail".into()));
            if old_first {
                f.finish(&mut page, old_detail.clone(), old_detail_out.clone());
                f.finish(&mut page, old_list.clone(), old_list_out.clone());
                assert!(page.list_read.is_some() && page.detail_read.is_some());
                assert!(f.state.support_tickets.is_none() && !f.state.support_messages.contains_key("HT-SAME"));
            }
            f.finish(&mut page, new_list.clone(), ReadResult::List(Ok(Vec::new())));
            assert!(page.list_read.is_none() && page.detail_read.is_some(), "list completion cannot finish detail");
            f.finish(&mut page, new_detail.clone(), ReadResult::List(Err("wrong result kind".into())));
            assert!(page.detail_read.is_some(), "a wrong result kind cannot consume the request");
            f.finish(&mut page, new_detail.clone(), ReadResult::Ticket(Ok(vec![model::SupportMessage {
                header: "fresh detail".into(), html: "<p>fresh</p>".into(), from_steam: true,
            }])));
            assert!(page.detail_read.is_none());
            f.finish(&mut page, old_list, old_list_out);
            f.finish(&mut page, old_detail, old_detail_out);
            f.finish(&mut page, new_detail, ReadResult::Ticket(Err("duplicate".into())));
            assert!(matches!(&f.state.support_tickets, Some(Ok(rows)) if rows.is_empty()));
            assert_eq!(f.state.support_messages["HT-SAME"].as_ref().unwrap()[0].header, "fresh detail");
            assert_eq!(page.open_ticket.as_deref(), Some("HT-SAME"));
            assert!(f.rx.try_recv().is_err() && f.actions.is_empty());
        }
    }

    #[test]
    fn w53_support_history_back_preserves_no_hit_search_and_game_origin() {
        crate::builtin::with_language(i18n::Lang::English, || {
            for origin in [None, Some("game:123")] {
                let egui = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&egui);
                let theme = Theme::default();
                let local = local::LocalState::default();
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let client = client::Client::from_sender(tx);
                let mut registry = extensions::Registry::default();
                let mut actions = Vec::new();
                let mut state = online_state();
                let id = "HT-ROUTE-53";
                let title = "Synthetic history route";
                fixture_receipt(&mut state, ReadTarget::List, client::support::ReadResult::List(Ok(vec![model::SupportTicket {
                    id: id.into(), title: title.into(), area: "Fixture".into(),
                    ..Default::default()
                }])));
                let offline = client::Event::Link(client::Link::Offline);
                state.apply(&offline);
                let mut page = Support::default();
                page.on_navigate("support", origin);
                page.search = "no-hit-53".into();
                let mut render = |page: &mut Support, event: Option<&client::Event>, click| {
                    let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                    if let Some(event) = event {
                        page.on_event(event, &mut ctx);
                    }
                    let mut out = egui.run_ui(raw_input(vec2(1280.0, 1400.0), click), |ui| {
                        page.page("support", ui, &mut ctx);
                    });
                    textures.finish(&mut out);
                    collect_texts(&out)
                };
                let parent = render(&mut page, Some(&offline), None);
                let parent_label = if origin.is_some() { t!("All topics") } else { t!("No games match.") };
                assert!(parent.iter().any(|p| p.text.ends_with(parent_label)));
                let history = parent.iter().find(|p| p.text == title)
                    .expect("synthetic history row on origin").rect.center();
                render(&mut page, None, Some((history, true)));
                render(&mut page, None, Some((history, false)));
                assert_eq!(page.open_ticket.as_deref(), Some(id), "real history row activation");
                let detail = render(&mut page, None, None);
                assert!(detail.iter().any(|p| p.text == t!("You're offline")));
                let back = detail.iter().find(|p| p.text.ends_with(t!("Back")))
                    .expect("offline Back stays available").rect.center();
                render(&mut page, None, Some((back, true)));
                render(&mut page, None, Some((back, false)));
                assert!(page.open_ticket.is_none());
                let restored = render(&mut page, None, None);
                assert!(restored.iter().any(|p| p.text.ends_with(parent_label)));
                assert_eq!(page.game, origin.map(|_| 123));
                assert_eq!(page.search, "no-hit-53");
                assert!(rx.try_recv().is_err(), "offline route and Back must not enqueue a read or write");
                assert!(actions.is_empty(), "local Back returns to its origin rather than external navigation");
            }
        });
    }
}
