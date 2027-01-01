//! Main window chrome: top navigation, friends drawer, status bar, toasts.

use ui::widgets::EditMenu;
use i18n::t;
use crate::app::SteamApp;
use client::Command;
use egui::{Align, Align2, Layout, Margin, Rect, Sense, Stroke, Ui, vec2};
use extensions::{Action, Env, Placement};
use model::{Persona, PersonaState, art};
use ui::{Theme, icons, widgets as w};

/// Header height: a 56 px bar holding 36 px controls.
const TOP_BAR: f32 = 56.0;
const CTRL: f32 = w::CONTROL_LG;

#[allow(dead_code)]
pub fn show(app: &mut SteamApp, ui: &mut Ui, actions: &mut Vec<Action>) {
    show_with_theme(app, ui, actions, None, None, None, None, None);
}

#[allow(clippy::too_many_arguments)]
pub fn show_with_theme(
    app: &mut SteamApp,
    ui: &mut Ui,
    actions: &mut Vec<Action>,
    resolved: Option<&themes::ResolvedTheme>,
    bg_tex: Option<&egui::TextureHandle>,
    logo_tex: Option<&egui::TextureHandle>,
    mut paint_bg: Option<&mut dyn FnMut(&egui::Painter, Rect)>,
    mut paint_chrome: Option<&mut dyn FnMut(&egui::Painter, Rect)>,
) {
    if let Some(res) = resolved {
        if !res.layout.shell.is_empty() {
            crate::theme_renderer::render_shell(app, ui, actions, res, bg_tex, logo_tex, paint_bg, paint_chrome);
            return;
        }
    }

    let t = app.prefs.theme.clone();
    let wr = crate::chrome::window_rounding(ui.ctx());
    let top_round = egui::CornerRadius { nw: wr.nw, ne: wr.ne, sw: 0, se: 0 };
    let bot_round = egui::CornerRadius { nw: 0, ne: 0, sw: wr.sw, se: wr.se };

    egui::Panel::top("topbar")
        .exact_size(TOP_BAR)
        .resizable(false)
        .frame(egui::Frame::new().fill(t.chrome).corner_radius(top_round).inner_margin(Margin { left: 10, right: 0, top: 0, bottom: 0 }))
        .show(ui, |ui| {
            if let Some(f) = paint_chrome.as_deref_mut() {
                f(ui.painter(), ui.max_rect());
            }
            top_bar(app, ui, &t, actions);
        });

    egui::Panel::bottom("statusbar")
        .exact_size(34.0)
        .resizable(false)
        .frame(egui::Frame::new().fill(t.chrome).corner_radius(bot_round).inner_margin(Margin::symmetric(16, 0)))
        .show(ui, |ui| status_bar(app, ui, &t));

    if app.prefs.friends_open && app.prefs.page != "community" {
        egui::Panel::right("friends")
            .exact_size(290.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(t.chrome).inner_margin(Margin { left: 14, right: 10, top: 16, bottom: 8 }))
            .show(ui, |ui| friends_drawer(app, ui, &t, actions));
    }

    egui::CentralPanel::default().frame(egui::Frame::new().fill(t.bg)).show(ui, |ui| {
        let panel_rect = ui.max_rect();
        if let (Some(tex), Some(res)) = (bg_tex, resolved) {
            crate::theme_renderer::paint_background_texture(ui, panel_rect, tex, res.background_fit, res.background_opacity, res.background_tint);
        }
        if let Some(f) = paint_bg.as_deref_mut() {
            f(ui.painter(), panel_rect);
        }
        show_active_page(app, ui, &t, actions);
    });
}

/// Compact single-column library view (`View -> Small Mode`).
pub fn show_small_mode(app: &mut SteamApp, ui: &mut Ui, actions: &mut Vec<Action>) {
    let t = app.prefs.theme.clone();
    let wr = crate::chrome::window_rounding(ui.ctx());
    let top_round = egui::CornerRadius { nw: wr.nw, ne: wr.ne, sw: 0, se: 0 };

    egui::Panel::top("small-topbar")
        .exact_size(TOP_BAR)
        .resizable(false)
        .frame(egui::Frame::new().fill(t.chrome).corner_radius(top_round).inner_margin(Margin { left: 8, right: 6, top: 0, bottom: 0 }))
        .show(ui, |ui| {
            let rect = ui.max_rect();
            crate::chrome::drag_area(ui, rect.expand2(vec2(8.0, 0.0)), true);
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                app_menu(app, ui, &t, actions);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    crate::chrome::window_buttons(ui, &t, TOP_BAR, true);
                    if w::icon_button_sized(ui, &t, icons::GRID, t!("Large Mode"), false, 0, CTRL).clicked() {
                        actions.push(Action::ToggleSmallMode);
                    }
                    if w::icon_button_sized(ui, &t, icons::MONITOR, t!("Big Picture mode"), false, 0, CTRL).clicked() {
                        actions.push(Action::EnterBigPicture);
                    }
                    let unread = app.state.total_unread();
                    if w::icon_button_sized(ui, &t, icons::USERS, t!("Friends"), app.friends_window.open, unread, CTRL).clicked() {
                        app.friends_window.open = !app.friends_window.open;
                    }
                });
            });
        });

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(t.bg).inner_margin(Margin::symmetric(10, 8)))
        .show(ui, |ui| {
            let env = Env {
                state: &app.state,
                local: &app.local,
                theme: &app.prefs.theme,
                zoom: app.prefs.zoom,
                client: &app.client,
                actions: &mut *actions,
            };
            app.registry.with_ext::<crate::builtin::library::Library, _>("library", env, |lib, mut cx| {
                lib.show_small_mode(ui, &t, &mut cx);
            });
        });
}

pub(crate) fn show_active_page(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>) {
    let page = app.prefs.page.clone();
    // Offline: pages that need Steam say so instead.
    if crate::offline_ui::page(app, ui, &page) {
        return;
    }
    if page == "downloads" {
        crate::offline_ui::downloads_notice(app, ui, t);
    }
    let env = Env {
        state: &app.state,
        local: &app.local,
        theme: &app.prefs.theme,
        zoom: app.prefs.zoom,
        client: &app.client,
        actions: &mut *actions,
    };
    if !app.registry.show_page(&page, ui, env) {
        w::empty(ui, t, icons::WARNING, t!("Something went wrong"), &page);
    }
}

fn top_bar(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>) {
    let rect = ui.max_rect();
    // Empty parts of the bar move the window (we draw our own title bar).
    crate::chrome::drag_area(ui, rect.expand2(vec2(10.0, 0.0)), true);
    ui.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(4.0);
        app_menu(app, ui, t, actions);
        ui.add_space(6.0);

        let pages = app.registry.pages();
        let current = app.prefs.page.clone();
        for p in pages.iter().filter(|p| p.placement == Placement::Main) {
            let icon = (!p.icon.is_empty()).then_some(p.icon.as_str());
            let tab = w::nav_tab_icon(ui, t, icon, &i18n::tr_dyn(&p.title), current == p.id, TOP_BAR);
            if tab.clicked() {
                actions.push(Action::Navigate { page: p.id.clone(), arg: None });
            }
            let items = tab_menu_items(app, &p.id);
            if let Some((page, arg)) = hover_menu(ui, t, egui::Id::unique(("tab-menu", &p.id)), &tab, &items) {
                actions.push(Action::Navigate { page, arg });
            }
        }
        let plugin_pages: Vec<_> = pages.iter().filter(|p| p.placement == Placement::Apps).collect();
        if !plugin_pages.is_empty() {
            let active = plugin_pages.iter().any(|p| p.id == current);
            let resp = w::nav_tab_icon(ui, t, Some(icons::PLUGS), &format!("{} {}", t!("Plugins"), icons::CARET_DOWN), active, TOP_BAR);
            egui::Popup::menu(&resp).width(220.0).show(|ui| {
                for p in &plugin_pages {
                    let label = format!("{}   {}", p.icon, p.title);
                    if ui.add(egui::Button::selectable(current == p.id, w::text_medium(label, 14.0, t.text)).min_size(vec2(200.0, 34.0))).clicked() {
                        actions.push(Action::Navigate { page: p.id.clone(), arg: None });
                    }
                }
            });
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            crate::chrome::window_buttons(ui, t, TOP_BAR, true);
            ui.add_space(6.0);
            account_menu(app, ui, t, actions);
            crate::offline_ui::badge(app, ui, t);
            // Like Steam: no wallet button while it's empty.
            if let Some((balance, currency)) = app.state.wallet.filter(|(b, _)| *b > 0 || app.state.wallet_pending > 0) {
                wallet_button(ui, t, balance, currency, app.state.wallet_pending, actions);
            }
            let unread = app.state.total_unread();
            if w::icon_button_sized(ui, t, icons::MONITOR, t!("Big Picture mode"), false, 0, CTRL).clicked() {
                app.bigpicture.enter(ui.ctx());
            }
            notifications_button(app, ui, t, actions);
            let fr = w::icon_button_sized(ui, t, icons::USERS, t!("Friends"), app.prefs.friends_open, unread, CTRL);
            if fr.clicked() {
                app.prefs.friends_open = !app.prefs.friends_open;
            }
            friends_hover(app, ui, t, &fr, actions);
        });
    });
}

/// One entry of a header tab's hover menu: icon, label, page, page argument.
pub(crate) type MenuEntry = (&'static str, String, &'static str, Option<String>);

/// Shortcuts into a page, like Steam's menus under STORE / LIBRARY /
/// COMMUNITY / your name. `None` entries are separators.
pub(crate) fn tab_menu_items(app: &SteamApp, page: &str) -> Vec<Option<MenuEntry>> {
    let e = |icon, label: &str, page, arg: Option<String>| Some((icon, label.to_string(), page, arg));
    let me = app.state.steam_id;
    match page {
        "store" => vec![
            e(icons::SPARKLE, t!("Featured"), "store", None),
            e(icons::SLIDERS, t!("Browse"), "store", Some("browse".into())),
            None,
            e(icons::TAG, t!("Specials"), "store", Some("section:specials".into())),
            e(icons::FIRE, t!("Top sellers"), "store", Some("section:top_sellers".into())),
            e(icons::STAR, t!("New releases"), "store", Some("section:new_releases".into())),
            e(icons::CALENDAR, t!("Coming soon"), "store", Some("section:coming_soon".into())),
            None,
            e(icons::HEART, t!("Wishlist"), "store", Some("wishlist".into())),
            e(icons::CART, t!("Cart"), "store", Some("cart".into())),
        ],
        "library" => vec![
            e(icons::HOUSE, t!("Home"), "library", None),
            e(icons::DOWNLOAD, t!("Downloads"), "downloads", None),
            None,
            e(icons::RESTORE, t!("Restore game backup…"), "library", Some("restore".into())),
        ],
        crate::builtin::community_home::PAGE => vec![
            e(icons::HOUSE, t!("Home"), crate::builtin::community_home::PAGE, None),
            e(icons::LIGHTNING, t!("Friends activity"), crate::builtin::community_home::PAGE, Some("friends".into())),
            e(icons::GLOBE, t!("Explore"), crate::builtin::community_home::PAGE, Some("explore".into())),
            e(icons::NOTE, t!("Developers"), crate::builtin::community_home::PAGE, Some("developers".into())),
            e(icons::CHATS, t!("Discussions"), crate::builtin::community_home::PAGE, Some("discussions".into())),
            None,
            e(icons::USERS, t!("Friends"), "community", None),
            e(icons::CUBE, t!("Workshop"), "workshop", None),
            e(icons::BACKPACK, t!("Inventory"), "inventory", None),
        ],
        "profile" => vec![
            e(icons::USER_CIRCLE, t!("My profile"), "profile", None),
            e(icons::CONTROLLER, t!("Games"), "profile", Some(format!("{me}/games"))),
            e(icons::BACKPACK, t!("Inventory"), "inventory", None),
        ],
        _ => Vec::new(),
    }
}

/// A menu that opens while `anchor` is hovered (after a short delay, so
/// passing over the tab doesn't open it) and stays open while the pointer
/// is on the tab or the menu. Returns the entry clicked.
pub(crate) fn hover_menu(ui: &mut Ui, t: &Theme, id: egui::Id, anchor: &egui::Response, items: &[Option<MenuEntry>]) -> Option<(String, Option<String>)> {
    if items.is_empty() {
        return None;
    }
    let now = ui.input(|i| i.time);
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let menu_rect: Option<Rect> = ui.data(|d| d.get_temp(id.with("rect")));
    let over_menu = pointer.zip(menu_rect).is_some_and(|(p, r)| r.expand(8.0).contains(p));
    // The tab's own pill plus the strip down to the menu, so moving onto
    // the menu never crosses a gap.
    let pill = Rect::from_center_size(anchor.rect.center(), vec2(anchor.rect.width(), w::CONTROL_LG));
    let bridge = Rect::from_min_max(pill.left_top(), egui::pos2(pill.right(), anchor.rect.bottom() + 6.0));
    let over_tab = anchor.hovered() || pointer.is_some_and(|p| bridge.contains(p)) || over_menu;
    let mut since: Option<f64> = ui.data(|d| d.get_temp(id));
    if over_tab {
        since.get_or_insert(now);
        ui.data_mut(|d| d.insert_temp(id.with("left"), now));
    } else {
        let left: f64 = ui.data(|d| d.get_temp(id.with("left"))).unwrap_or(0.0);
        if now - left > 0.2 {
            since = None;
        }
    }
    ui.data_mut(|d| match since {
        Some(s) => {
            d.insert_temp(id, s);
        }
        None => {
            d.remove::<f64>(id);
        }
    });
    let Some(start) = since else {
        ui.data_mut(|d| d.remove::<Rect>(id.with("rect")));
        return None;
    };
    if now - start < 0.25 {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
        return None;
    }
    let mut picked = None;
    let pos = egui::pos2(pill.left(), pill.bottom() + 6.0);
    let area = egui::Area::new(id.with("area")).order(egui::Order::Foreground).fixed_pos(pos).show(ui.ctx(), |ui| {
        egui::Frame::new()
            .fill(t.chrome)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(t.corner())
            .shadow(egui::Shadow { offset: [0, 10], blur: 28, spread: 0, color: egui::Color32::from_black_alpha(130) })
            .inner_margin(Margin::same(6))
            .show(ui, |ui| {
                ui.set_width(210.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                for item in items {
                    match item {
                        None => {
                            ui.add_space(3.0);
                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                            ui.painter().hline(r.x_range().shrink(6.0), r.center().y, Stroke::new(1.0, t.border));
                            ui.add_space(3.0);
                        }
                        Some((icon, label, page, arg)) => {
                            if w::menu_item(ui, t, icon, label).clicked() {
                                picked = Some((page.to_string(), arg.clone()));
                            }
                        }
                    }
                }
            });
    });
    ui.data_mut(|d| d.insert_temp(id.with("rect"), area.response.rect));
    if picked.is_some() {
        // Close right away; it reopens only on a fresh hover.
        ui.data_mut(|d| {
            d.remove::<f64>(id);
            d.remove::<Rect>(id.with("rect"));
            d.insert_temp(id.with("left"), 0.0f64);
        });
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
    picked
}

/// Hovering the friends button shows a quick friends list, like Steam's,
/// with a way into the undocked Friends & Chat window.
pub(crate) fn friends_hover(app: &mut SteamApp, ui: &mut Ui, t: &Theme, button: &egui::Response, actions: &mut Vec<Action>) {
    let id = egui::Id::unique("friends-hover");
    let now = ui.input(|i| i.time);
    let mut since: Option<f64> = ui.data(|d| d.get_temp(id));
    let popup_rect: Option<Rect> = ui.data(|d| d.get_temp(id.with("rect")));
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let over_popup = pointer.zip(popup_rect).is_some_and(|(p, r)| r.expand(6.0).contains(p));
    let bridge = Rect::from_min_max(button.rect.left_top(), egui::pos2(button.rect.right(), button.rect.bottom() + 8.0));
    let over_button = button.hovered() || pointer.is_some_and(|p| bridge.contains(p));
    if over_button || over_popup {
        since.get_or_insert(now);
        ui.data_mut(|d| d.insert_temp(id.with("left"), now));
    } else if pointer.is_none() {
        since = None;
    } else {
        let left: f64 = ui.data(|d| d.get_temp(id.with("left"))).unwrap_or(0.0);
        if now - left > 0.25 {
            since = None;
        }
    }
    ui.data_mut(|d| {
        match since {
            Some(s) => {
                d.insert_temp(id, s);
            }
            None => d.remove::<f64>(id),
        }
    });
    // Short delay so passing over the button doesn't open it.
    let Some(start) = since else {
        ui.data_mut(|d| d.remove::<Rect>(id.with("rect")));
        return;
    };
    if now - start < 0.35 {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    let pos = egui::pos2(button.rect.right() - 300.0, button.rect.bottom() + 6.0);
    let area = egui::Area::new(id.with("area")).order(egui::Order::Foreground).fixed_pos(pos).show(ui.ctx(), |ui| {
        egui::Frame::new()
            .fill(t.chrome)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(t.corner())
            .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: egui::Color32::from_black_alpha(140) })
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(300.0);
                let online: Vec<_> = app
                    .state
                    .friend_refs()
                    .into_iter()
                    .filter_map(|(_, p)| p.filter(|p| p.state != PersonaState::Offline).cloned())
                    .collect();
                ui.horizontal(|ui| {
                    ui.label(w::text_bold(t!("Friends"), 15.0, t.text));
                    ui.label(w::text(t!("{n} online", n = online.len()), 12.5, t.online));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::icon_button(ui, t, icons::EXTERNAL, t!("Open Friends & Chat"), false, 0).clicked() {
                            app.friends_window.open = true;
                        }
                    });
                });
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                    let groups: Vec<_> = app
                        .state
                        .group_list()
                        .into_iter()
                        .map(|g| {
                            (
                                g.id,
                                app.state.group_display_name(g),
                                g.avatar_url.clone(),
                                g.unread_count(),
                                g.default_text_channel_id(),
                                g.active_member_count.max(g.members.len() as u32),
                            )
                        })
                        .collect();
                    if online.is_empty() && groups.is_empty() {
                        ui.label(w::text(t!("No friends online"), 13.0, t.text_faint));
                    }
                    for p in &online {
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
                        if !ui.is_rect_visible(r) {
                            continue;
                        }
                        if resp.hovered() {
                            ui.painter().rect_filled(r, t.corner_small(), t.surface_hover);
                        }
                        let av = Rect::from_min_size(r.min + vec2(4.0, 5.0), vec2(32.0, 32.0));
                        if !w::paint_cover(ui, av, &art::avatar(p.avatar_hash.as_deref()), egui::CornerRadius::same(4)) {
                            w::skeleton(ui, t, av, egui::CornerRadius::same(4));
                        }
                        let color = status_color(t, p);
                        ui.painter().circle_filled(av.right_bottom() - vec2(1.0, 1.0), 4.5, color);
                        let unread = app.state.unread.get(&p.steam_id).copied().unwrap_or(0);
                        let text_right = if unread > 0 { r.right() - 26.0 } else { r.right() - 6.0 };
                        let text_rect = Rect::from_min_max(egui::pos2(av.right() + 10.0, r.top() + 3.0), egui::pos2(text_right, r.bottom() - 3.0));
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(Layout::top_down(Align::Min)));
                        child.spacing_mut().item_spacing.y = 0.0;
                        child.add(egui::Label::new(w::text_semibold(p.display_name(), 13.0, if p.in_game() { t.in_game } else { t.text })).truncate());
                        let status = status_text(&app.state, p);
                        child.add(egui::Label::new(w::text(&status, 11.5, color)).truncate());
                        if unread > 0 {
                            let c = egui::pos2(r.right() - 12.0, r.center().y);
                            ui.painter().circle_filled(c, 8.0, t.accent);
                            ui.painter().text(c, Align2::CENTER_CENTER, unread.to_string(), w::font_bold(10.0), egui::Color32::WHITE);
                        }
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("Send a message")).clicked() {
                            // Chat in the undocked window, like Steam.
                            app.friends_window.open = true;
                            app.friends_window.chat = Some(crate::builtin::group_chat::ChatTarget::Friend(p.steam_id));
                            app.client.send(Command::LoadHistory { friend: p.steam_id });
                            actions.push(Action::MarkRead(p.steam_id));
                        }
                    }
                    if !groups.is_empty() {
                        if !online.is_empty() {
                            ui.add_space(6.0);
                        }
                        ui.label(w::text_semibold(t!("Group chats"), 11.5, t.text_dim));
                        ui.add_space(2.0);
                        for (gid, name, avatar_url, unread, default_ch, count) in groups {
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(r, t.corner_small(), t.surface_hover);
                            }
                            let av = Rect::from_min_size(r.min + vec2(4.0, 4.0), vec2(32.0, 32.0));
                            let radius = egui::CornerRadius::same(7);
                            if !avatar_url.as_deref().is_some_and(|u| w::paint_cover(ui, av, u, radius)) {
                                ui.painter().rect_filled(av, radius, w::mix(t.raised, t.accent, 0.25));
                                let init: String = name.chars().filter(|c| c.is_alphanumeric()).take(2).collect();
                                ui.painter().text(av.center(), Align2::CENTER_CENTER, init.to_uppercase(), w::font_bold(12.0), t.text);
                            }
                            let text_right = if unread > 0 { r.right() - 26.0 } else { r.right() - 6.0 };
                            let text_rect = Rect::from_min_max(egui::pos2(av.right() + 10.0, r.top() + 3.0), egui::pos2(text_right, r.bottom() - 3.0));
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(Layout::top_down(Align::Min)));
                            child.spacing_mut().item_spacing.y = 0.0;
                            child.add(egui::Label::new(w::text_semibold(&name, 13.0, t.text)).truncate());
                            child.add(egui::Label::new(w::text(t!("{n} members", n = count), 11.5, t.text_dim)).truncate());
                            if unread > 0 {
                                let c = egui::pos2(r.right() - 12.0, r.center().y);
                                ui.painter().circle_filled(c, 8.0, t.accent);
                                ui.painter().text(c, Align2::CENTER_CENTER, unread.min(99).to_string(), w::font_bold(10.0), egui::Color32::WHITE);
                            }
                            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("Open group chat")).clicked() {
                                app.friends_window.open = true;
                                app.friends_window.chat = Some(crate::builtin::group_chat::ChatTarget::Group(gid));
                                app.friends_window.group_ui.chat_id = default_ch;
                                if let Some(cid) = default_ch {
                                    app.client.send(Command::LoadGroupHistory { group_id: gid, chat_id: cid, before: None });
                                    // The focused feed acknowledges only after the latest message is visible.
                                }
                            }
                        }
                    }
                });
                ui.separator();
                if ui.add(egui::Button::new(w::text_medium(format!("{}   {}", icons::USERS, t!("All friends")), 13.0, t.accent)).frame(false)).clicked() {
                    actions.push(Action::Navigate { page: "community".into(), arg: None });
                }
            });
    });
    ui.data_mut(|d| d.insert_temp(id.with("rect"), area.response.rect));
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
}

/// A friend-request notice is historical; only the current inbox and accepted
/// relationship snapshot can establish its present target or identify its sender.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FriendRequestNotice {
    Summary,
    Pending(u64),
    Accepted(u64),
    Unresolved,
}

fn friend_request_notice(state: &client::State, n: &model::Notification) -> FriendRequestNotice {
    use FriendRequestNotice::*;
    let Some(id) = n.from else { return Summary };
    let demo = state.account == "demo" && state.phase == client::state::Phase::LoggedIn
        && state.notifications.is_some();
    if id == 0 || id == state.steam_id || state.steam_id == 0
        || !(state.notification_live() || demo)
        || n.id == 0
        || !state.notifications.as_ref().is_some_and(|inbox| inbox.items.iter().any(|row|
            row.id == n.id && row.kind == 5 && row.from == Some(id) && row.time == n.time))
    {
        return Unresolved;
    }
    match state.friends.get(&id) {
        Some(model::Relationship::RequestRecipient) => Pending(id),
        Some(model::Relationship::Friend) => Accepted(id),
        _ => Unresolved,
    }
}

impl FriendRequestNotice {
    fn person(self) -> Option<u64> {
        match self {
            Self::Pending(id) | Self::Accepted(id) => Some(id),
            _ => None,
        }
    }

    fn text(self, state: &client::State) -> String {
        let name = self.person().and_then(|id| state.personas.get(&id).filter(|p| p.steam_id == id))
            .map(|p| p.name.as_str()).filter(|name| !name.is_empty()).unwrap_or(t!("Someone"));
        let event = t!("{name} sent you a friend request", name = name);
        match self {
            Self::Pending(_) => format!("{event} · {}", t!("Pending")),
            Self::Accepted(_) => format!("{event} · {}", t!("Friends")),
            Self::Unresolved => format!("{event} · {}", t!("Unknown")),
            Self::Summary => event,
        }
    }
}

/// Icon and plain-language text for a notification. Covers every type
/// Steam defines (ESteamNotificationType).
pub fn notification_text(state: &client::State, n: &model::Notification) -> (&'static str, String) {
    let who = || n.from.map(|id| state.persona(id).name).filter(|s| !s.is_empty()).unwrap_or_else(|| t!("Someone").to_string());
    let game_of = |id: Option<model::AppId>| id.filter(|a| *a != 0 && *a != 753).and_then(|a| state.app_name(a).map(String::from)).or_else(|| n.text.clone());
    let game = |id: Option<model::AppId>| game_of(id).unwrap_or_else(|| t!("a game").to_string());
    let s = |x: &str| x.to_string();
    let (icon, text) = match n.kind {
        1 => (icons::BELL, t!("Test notification").to_string()),
        2 => match game_of(n.app_id) {
            Some(g) if n.from.is_some() => (icons::GIFT, t!("{name} sent you {game} as a gift", name = who(), game = g)),
            Some(g) => (icons::GIFT, t!("You received {game} as a gift", game = g)),
            None if n.from.is_some() => (icons::GIFT, t!("{name} sent you a gift", name = who())),
            None => (icons::GIFT, s(t!("You received a gift"))),
        },
        3 if n.from == Some(state.steam_id) || n.from.is_none() => (icons::CHAT, s(t!("New comment on your profile"))),
        3 => (icons::CHAT, t!("{name} replied in a discussion you follow", name = who())),
        4 if n.app_id == Some(753) && n.source_app.is_some_and(|a| a != 0) => (icons::BACKPACK, t!("New item from {game}", game = game(n.source_app))),
        4 if n.app_id == Some(753) => (icons::BACKPACK, s(t!("New item in your Steam inventory"))),
        4 => (icons::BACKPACK, t!("New item in your {game} inventory", game = game(n.app_id))),
        // Friend request translations begin with the verified public name.
        // Do not apply the generic sentence-capitalization fallback to it.
        5 => return (icons::USER_PLUS, friend_request_notice(state, n).text(state)),
        6 => (icons::TAG, s(t!("A big Steam sale has started"))),
        7 => (icons::DOWNLOAD, t!("{game} is ready to preload", game = game(n.app_id))),
        8 => (icons::HEART, t!("{game} from your wishlist is on sale", game = game(n.app_id))),
        9 => (icons::SWAP, t!("{name} sent you a trade offer", name = who())),
        10 => (icons::BELL, n.text.clone().unwrap_or_else(|| s(t!("New Steam notification")))),
        11 => (icons::INFO, s(t!("Steam Support replied to your request"))),
        12 => (icons::CONTROLLER, t!("It's your turn in {game}", game = game(n.app_id))),
        13 => (icons::CHATS, t!("New message from {name}", name = who())),
        14 => (icons::SHIELD, s(t!("You have a message from Steam moderators"))),
        15 => (icons::USERS_THREE, t!("{name} asked to use a feature", name = who())),
        16 => (icons::USERS_THREE, t!("{name} invited you to their Steam Family", name = who())),
        17 => (icons::CART, t!("{name} asked you to buy {game}", name = who(), game = game(n.app_id))),
        18 => (icons::CLOCK, t!("{name} asked for more playtime", name = who())),
        19 => (icons::CART, t!("Your request to buy {game} was answered", game = game(n.app_id))),
        20 => (icons::USERS_THREE, s(t!("Your feature request was answered"))),
        21 => (icons::CLOCK, s(t!("Your playtime request was answered"))),
        22 => (icons::BOOKS, t!("{game} was added to your library", game = game(n.app_id))),
        23 => (icons::SEND, s(t!("Sent to your phone"))),
        24 => (icons::CAMERA, t!("Your {game} clip is ready", game = game(n.app_id))),
        25 => (icons::KEY, s(t!("Someone is signing in to your account. Check the Steam Mobile app."))),
        26 => (icons::SHIELD, s(t!("Something is waiting for you to confirm in the Steam Mobile app"))),
        27 => (icons::CALENDAR, t!("{game} has a new event", game = game(n.app_id))),
        28 => (icons::CONTROLLER, t!("You're invited to the {game} playtest", game = game(n.app_id))),
        29 => (icons::WARNING, s(t!("A trade was reversed"))),
        30 => (icons::SHIELD, s(t!("Steam took action on content you reported"))),
        _ => (icons::BELL, n.text.clone().unwrap_or_else(|| s(t!("New Steam notification")))),
    };
    // "{game} ..." can open with the lowercase fallback "a game".
    let mut chars = text.chars();
    let text = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or(text);
    (icon, text)
}

/// Preview text for a notification, redacting sender details for chat
/// notifications when privacy mode (`hide_chat_previews`) is enabled.
pub fn notification_preview_text(state: &client::State, n: &model::Notification, private: bool) -> (&'static str, String) {
    if private && n.kind == 13 {
        return (icons::CHATS, t!("New chat messages").to_string());
    }
    notification_text(state, n)
}

#[derive(Debug)]
enum NotificationTarget {
    Action(Action),
    Web(String),
    None,
}

fn notification_steam_url(n: &model::Notification) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&n.data).ok()?;
    let url = v.get("url").and_then(|u| u.as_str()).map(str::trim)?;
    if url.starts_with("https://steamcommunity.com/") {
        Some(url.to_string())
    } else {
        None
    }
}

fn notification_target(state: &client::State, n: &model::Notification) -> NotificationTarget {
    let nav = |page: &str, arg: Option<String>| NotificationTarget::Action(Action::Navigate { page: page.into(), arg });
    let web = |url: String| NotificationTarget::Web(url);
    let me = state.steam_id;
    let app = n.app_id.filter(|a| *a != 0 && *a != 753);
    match n.kind {
        2 => {
            if me != 0 {
                web(format!("https://steamcommunity.com/profiles/{me}/inventory/#pending_gifts"))
            } else {
                NotificationTarget::None
            }
        }
        3 => {
            if let Some(url) = notification_steam_url(n).filter(|u| u.contains("/discussions/") || u.contains("/app/")) {
                nav("thread", Some(url))
            } else if n.from.is_some_and(|id| id != me) {
                match app {
                    Some(a) => nav("discussions", Some(a.to_string())),
                    None => nav("profile", (me != 0).then(|| me.to_string())),
                }
            } else {
                nav("profile", (me != 0).then(|| me.to_string()))
            }
        }
        4 => nav("inventory", Some(format!("{me}/{}", n.app_id.filter(|a| *a != 0).unwrap_or(753)))),
        5 => match friend_request_notice(state, n) {
            FriendRequestNotice::Accepted(id) => nav("profile", Some(id.to_string())),
            _ if me != 0 => nav("community", Some("invites".into())),
            _ => NotificationTarget::None,
        },
        6 => nav("store", None),
        7 | 12 | 22 | 24 => nav("library", app.map(|a| a.to_string())),
        8 => nav("store", Some(app.map_or_else(|| "wishlist".to_string(), |a| format!("app:{a}")))),
        9 | 29 => {
            if me != 0 {
                web(format!("https://steamcommunity.com/profiles/{me}/tradeoffers/"))
            } else {
                NotificationTarget::None
            }
        }
        11 => nav("support", n.ticket.as_ref().map(|t| format!("ticket:{t}"))),
        13 => match n.from {
            Some(id) => NotificationTarget::Action(Action::OpenChat(id)),
            None => nav("community", None),
        },
        15..=21 => nav("settings", Some("family".into())),
        25 | 26 => nav("settings", Some("security".into())),
        27 => match app {
            Some(a) => nav("hub", Some(format!("{a}/news"))),
            None => nav("store", None),
        },
        28 => nav("store", app.map(|a| format!("app:{a}"))),
        _ => NotificationTarget::None,
    }
}

// Demo rows may demonstrate native navigation, never open an external account.
fn active_notification_target(state: &client::State, n: &model::Notification) -> NotificationTarget {
    if state.notification_live() {
        return notification_target(state, n);
    }
    if state.account == "demo" && state.phase == client::state::Phase::LoggedIn && state.notifications.is_some()
        && let target @ NotificationTarget::Action(_) = notification_target(state, n)
    {
        return target;
    }
    NotificationTarget::None
}

/// Close the drawer only for a native action or an accepted handoff.
pub(crate) fn open_notification(ctx: &egui::Context, state: &client::State, n: &model::Notification, actions: &mut Vec<Action>) -> bool {
    dispatch_notification(state, n, actions, |url, ticket| crate::links::open_notification_page(ctx, url, ticket))
}

fn dispatch_notification(
    state: &client::State, n: &model::Notification, actions: &mut Vec<Action>,
    open: impl FnOnce(&str, &std::sync::Weak<()>) -> bool,
) -> bool {
    match active_notification_target(state, n) {
        NotificationTarget::Action(a) => {
            actions.push(a);
            true
        }
        NotificationTarget::Web(url) => state.notification_access.as_ref().is_some_and(|ticket| open(&url, ticket)),
        NotificationTarget::None => false,
    }
}

/// The picture for a notification: which game it's about or who sent it,
/// with the kind of notification as a small badge, like Steam's.
fn notification_picture(ui: &Ui, t: &Theme, state: &client::State, n: &model::Notification, icon: &str, rect: Rect, private: bool) {
    notification_picture_scaled(ui, t, state, n, icon, rect, 1.0, private);
}

pub(crate) fn notification_picture_scaled(ui: &Ui, t: &Theme, state: &client::State, n: &model::Notification, icon: &str, rect: Rect, s: f32, private: bool) {
    let radius = egui::CornerRadius::same((6.0 * s).round().clamp(4.0, 255.0) as u8);
    let game = match n.kind {
        4 if n.app_id == Some(753) => n.source_app,
        5 => None,
        _ => n.app_id,
    }
    .filter(|a| *a != 0 && *a != 753);
    let person = if n.kind == 5 {
        friend_request_notice(state, n).person()
            .filter(|id| state.personas.get(id).is_some_and(|p| p.steam_id == *id))
    } else if private && n.kind == 13 {
        None
    } else {
        n.from.filter(|id| *id != state.steam_id)
    };
    // People first where the person is the point; the game otherwise.
    let person_first = matches!(n.kind, 3 | 5 | 9 | 13 | 15 | 16 | 18);
    let draw_person = |id: u64| w::paint_cover(ui, rect, &art::avatar(state.persona(id).avatar_hash.as_deref()), radius);
    // Portrait library art crops well to a square; fall back to the header.
    let draw_game = |app: model::AppId| w::paint_cover(ui, rect, &art::capsule(app), radius) || w::paint_cover(ui, rect, &art::header(app), radius);
    let drawn = match (person, game) {
        (Some(p), _) if person_first => draw_person(p),
        (_, Some(g)) => draw_game(g),
        (Some(p), None) => draw_person(p),
        (None, None) => false,
    };
    let p = ui.painter();
    if !drawn {
        p.rect_filled(rect, radius, t.raised);
        p.text(rect.center(), Align2::CENTER_CENTER, icon, w::font(20.0 * s), if n.read { t.text_dim } else { t.accent });
        return;
    }
    // Kind badge in the corner.
    let c = rect.right_bottom() - vec2(3.0 * s, 3.0 * s);
    p.circle_filled(c, 10.5 * s, t.chrome);
    p.circle_filled(c, 8.8 * s, if n.read { t.raised } else { t.accent });
    p.text(c, Align2::CENTER_CENTER, icon, w::font(10.5 * s), if n.read { t.text_dim } else { t.on_accent });
}

/// Only an action actually admitted by the existing native/web receiver may
/// have a companion read. Explicit Mark all does not depend on a row open.
pub(crate) fn notification_read_after_open(accepted: bool, status: client::NotificationReadStatus) -> bool {
    accepted && notification_read_ready(status)
}

pub(crate) fn notification_read_ready(status: client::NotificationReadStatus) -> bool {
    use client::NotificationReadStatus as Read;
    matches!(status, Read::Unread | Read::Failed)
}

pub(crate) fn notification_read_note(status: client::NotificationReadStatus) -> Option<&'static str> {
    use client::NotificationReadStatus as Read;
    match status {
        Read::Pending => Some(t!("Pending")),
        Read::Failed => Some(t!("Readback unavailable")),
        _ => None,
    }
}

#[derive(Clone)]
struct BellScope {
    owner: u64,
    epoch: u64,
    refresh: u64,
    ticket: Option<std::sync::Weak<()>>,
}

impl BellScope {
    fn capture(state: &client::State, demo: bool) -> Option<Self> {
        let ticket = if demo && state.account == "demo" && state.phase == client::state::Phase::LoggedIn {
            // The existing demo may show native navigation, never a real read.
            None
        } else if !demo && state.notification_live() && state.launch_epoch != 0 && state.notification_refresh != 0 {
            Some(state.notification_access.clone()?)
        } else {
            return None;
        };
        Some(Self { owner: state.steam_id, epoch: state.launch_epoch, refresh: state.notification_refresh, ticket })
    }

    fn same(&self, other: &Self) -> bool {
        self.owner == other.owner && self.epoch == other.epoch && self.refresh == other.refresh
            && match (&self.ticket, &other.ticket) {
                (Some(a), Some(b)) => a.ptr_eq(b) && b.strong_count() != 0,
                (None, None) => true,
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BellKey {
    MarkAll,
    Summary(i32),
    Notice(u64),
}

const BELL_VISIBLE_WINDOW: usize = 40;

fn bell_notice_key(data: &model::Notifications, id: u64) -> Option<BellKey> {
    (id != 0 && data.items.iter().filter(|other| other.id == id).take(2).count() == 1)
        .then_some(BellKey::Notice(id))
}

fn bell_visible_order<'a>(data: &'a model::Notifications) -> Vec<&'a model::Notification> {
    let mut indexed: Vec<(usize, &'a model::Notification)> = data.items.iter().enumerate().collect();
    indexed.sort_by(|(idx_a, a), (idx_b, b)| b.time.cmp(&a.time).then_with(|| idx_a.cmp(idx_b)));
    indexed.into_iter().map(|(_, n)| n).collect()
}

fn bell_visible_items<'a>(data: &'a model::Notifications, limit: usize) -> Vec<&'a model::Notification> {
    bell_visible_order(data).into_iter().take(limit).collect()
}

fn bell_unread_cohort_visible(data: &model::Notifications, limit: usize) -> bool {
    if limit == 0 || data.items.is_empty() {
        return false;
    }
    let mut seen = std::collections::HashSet::with_capacity(data.items.len());
    for item in &data.items {
        if item.id == 0 || !seen.insert(item.id) {
            return false;
        }
    }
    let ordered = bell_visible_order(data);
    if ordered.iter().skip(limit).any(|n| !n.read) {
        return false;
    }
    let visible_unread = ordered.iter().take(limit).filter(|n| !n.read).count();
    visible_unread > 0 && usize::try_from(data.unread).ok() == Some(visible_unread)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BellContact {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BellDown {
    contact: BellContact,
    at: egui::Pos2,
}

fn bell_contact_edges(
    events: &[egui::Event], rect: Rect, prior: Option<BellDown>, stable: bool,
) -> (Option<BellDown>, bool) {
    use egui::{Event, PointerButton, TouchPhase};
    if !stable {
        return (None, false);
    }
    let touch = prior.is_some_and(|p| matches!(p.contact, BellContact::Touch(..)))
        || events.iter().any(|e| matches!(e, Event::Touch { .. }));
    let mut down = prior;
    let mut released = false;
    let within = |p: BellDown, pos| rect.contains(pos) && p.at.distance(pos) <= 12.0;
    for event in events {
        match *event {
            Event::WindowFocused(false) => return (None, false),
            Event::Touch { device_id, id, phase, pos, .. } => {
                let contact = BellContact::Touch(device_id, id);
                match phase {
                    TouchPhase::Start if down.is_none() && !released && rect.contains(pos) => {
                        down = Some(BellDown { contact, at: pos });
                    }
                    TouchPhase::Move if down.is_some_and(|p| p.contact == contact && within(p, pos)) => {}
                    TouchPhase::End if !released && down.is_some_and(|p| p.contact == contact && within(p, pos)) => {
                        down = None;
                        released = true;
                    }
                    _ => return (None, false),
                }
            }
            Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } if !touch => {
                if pressed && down.is_none() && !released && rect.contains(pos) {
                    down = Some(BellDown { contact: BellContact::Mouse, at: pos });
                } else if !pressed && !released && down.is_some_and(|p| within(p, pos)) {
                    down = None;
                    released = true;
                } else {
                    return (None, false);
                }
            }
            Event::PointerMoved(pos) if !touch && down.is_some_and(|p| !within(p, pos)) => return (None, false),
            Event::PointerGone if !touch && down.is_some() => return (None, false),
            _ => {}
        }
    }
    (down, released)
}

#[derive(Clone, Copy)]
struct BellRowWitness {
    key: BellKey,
    rect: Rect,
    clip: Rect,
    focused: bool,
    down: Option<BellDown>,
}

impl BellRowWitness {
    fn continues(self, key: BellKey, rect: Rect, clip: Rect) -> bool {
        self.key == key && self.rect == rect && self.clip == clip
    }
}

#[derive(Clone)]
struct BellHistory {
    frame: u64,
    visit: u64,
    scope: BellScope,
    rows: Vec<BellRowWitness>,
    open_failed: Option<BellKey>,
}

impl BellHistory {
    fn continues(&self, frame: u64, scope: &BellScope, toggle: bool) -> bool {
        !toggle && self.frame.checked_add(1) == Some(frame) && self.scope.same(scope)
    }
}

fn bell_full_rect(rect: Rect, clip: Rect) -> bool {
    [rect.min.x, rect.min.y, rect.max.x, rect.max.y, clip.min.x, clip.min.y, clip.max.x, clip.max.y]
        .into_iter().all(f32::is_finite)
        && rect.is_positive() && clip.is_positive() && clip.contains_rect(rect)
}

struct BellFrame {
    prior: Option<BellHistory>,
    next: Option<BellHistory>,
    consumed: bool,
}

impl BellFrame {
    fn new(frame: u64, scope: Option<BellScope>, prior: Option<BellHistory>, toggle: bool) -> Self {
        let prior = prior.filter(|last| scope.as_ref().is_some_and(|scope| last.continues(frame, scope, toggle)));
        let next = scope.map(|scope| BellHistory {
            frame,
            visit: prior.as_ref().map_or(frame, |last| last.visit),
            scope,
            rows: Vec::new(),
            open_failed: prior.as_ref().and_then(|last| last.open_failed),
        });
        Self { prior, next, consumed: false }
    }

    fn visit(&self) -> u64 {
        self.next.as_ref().map_or(0, |next| next.visit)
    }

    fn open_failed(&self, key: BellKey) -> bool {
        self.next.as_ref().is_some_and(|next| next.open_failed == Some(key))
    }

    fn note_open(&mut self, key: BellKey, accepted: bool) {
        if let Some(next) = &mut self.next {
            next.open_failed = (!accepted).then_some(key);
        }
    }

    fn activate(&mut self, ui: &Ui, key: BellKey, response: &egui::Response) -> bool {
        let Some(next) = &mut self.next else { return false };
        let rect = response.rect;
        let clip = ui.clip_rect().intersect(ui.ctx().content_rect());
        if !ui.is_enabled() || !ui.is_visible() || ui.opacity() < 0.99
            || ui.ctx().will_discard() || !response.enabled() || response.interact_rect != rect || !bell_full_rect(rect, clip) {
            return false;
        }
        let old = self.prior.as_ref()
            .and_then(|last| last.rows.iter().find(|w| w.continues(key, rect, clip)));
        let (down, released, keyboard_ok) = ui.input(|i| {
            let (down, released) = bell_contact_edges(&i.events, rect, old.and_then(|w| w.down), old.is_some());
            let pointer = i.pointer.primary_down() || i.pointer.primary_pressed() || i.pointer.primary_released()
                || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
            let stale_key = i.events.iter().any(|e| matches!(e,
                egui::Event::Key { key: egui::Key::Enter | egui::Key::Space, repeat: true, .. }
                | egui::Event::WindowFocused(false)));
            (down, released, !pointer && !stale_key)
        });
        let pointer_click = response.clicked_by(egui::PointerButton::Primary);
        let focused = response.has_focus();
        let keyboard_click = response.clicked() && !pointer_click && keyboard_ok && focused && old.is_some_and(|w| w.focused);
        let accept = !self.consumed && ((pointer_click && released) || keyboard_click);
        next.rows.push(BellRowWitness { key, rect, clip, focused, down });
        self.consumed |= accept;
        accept
    }
}

/// The bell: Steam notifications with an unread badge.
fn notifications_button(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>) {
    let Some(data) = app.state.notifications.as_ref() else { return };
    let waiting = data.pending_gifts + data.pending_friends + data.confirmations;
    let badge = (data.unread + waiting) as usize;
    let r = w::icon_button_sized(ui, t, icons::BELL, t!("Notifications"), false, badge, CTRL);
    notifications_popup(app, &r, t, actions);
}

pub(crate) fn notifications_popup(app: &mut SteamApp, r: &egui::Response, t: &Theme, actions: &mut Vec<Action>) {
    let Some(data) = app.state.notifications.as_ref() else { return };
    if let Some(target) = notifications_popup_inner(app, r, t, data, actions) {
        // Records Pending only if the engine actually admits the read; the
        // inbox badge always comes from the later authoritative readback.
        let _ = app.client.request_notification_read(&mut app.state, target);
        r.ctx.request_repaint();
    }
}

fn notifications_popup_inner(
    app: &SteamApp,
    r: &egui::Response,
    t: &Theme,
    data: &model::Notifications,
    actions: &mut Vec<Action>,
) -> Option<Option<u64>> {
    use client::NotificationReadStatus as Read;
    let ctx = &r.ctx;
    let cache = egui::Id::new(("desktop-bell-history", ctx.viewport_id(), r.id));
    let first = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let window_focused = ctx.input(|i| i.raw.focused && i.viewport().focused != Some(false) && i.viewport().minimized != Some(true));
    let scope = if first && window_focused && r.enabled() && !app.exiting {
        BellScope::capture(&app.state, app.demo)
    } else {
        None
    };
    let prior = ctx.data(|d| d.get_temp::<BellHistory>(cache));
    let mut frame = BellFrame::new(ctx.cumulative_frame_nr(), scope, prior, r.clicked());
    let row_ids = cache.with(frame.visit());
    let mut read_request: Option<Option<u64>> = None;
    let mut open = None;
    let visible_items = bell_visible_items(data, BELL_VISIBLE_WINDOW);
    let cohort_visible = bell_unread_cohort_visible(data, BELL_VISIBLE_WINDOW);
    let shown = egui::Popup::from_toggle_button_response(r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(380.0).show(|ui| {
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("Notifications"), 16.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let status = app.state.notification_read_status(None);
                    if notification_read_ready(status) && cohort_visible {
                        let label = if status == Read::Failed { t!("Retry") } else { t!("Mark all as read") };
                        let link = ui.push_id(row_ids.with(BellKey::MarkAll), |ui| ui.link(w::text(label, 12.5, t.accent))).inner;
                        let link = if status == Read::Failed { link.on_hover_text(t!("Readback unavailable")) } else { link };
                        if frame.activate(ui, BellKey::MarkAll, &link) { read_request = Some(None); }
                        if status == Read::Failed {
                            ui.label(w::text(t!("Readback unavailable"), 11.5, t.text_dim));
                        }
                    } else if let Some(note) = notification_read_note(status) {
                        ui.label(w::text(note, 12.5, t.text_dim));
                    }
                });
            });
            // Summary rows remain local to their existing gift/friend/security
            // targets. They have a kind identity but never a read ID.
            let mut summary = Vec::new();
            if data.pending_gifts > 0 {
                summary.push((icons::GIFT, t!("{n} gifts waiting for you", n = data.pending_gifts), 2));
            }
            if data.pending_friends > 0 {
                summary.push((icons::USER_PLUS, t!("{n} friend requests", n = data.pending_friends), 5));
            }
            if data.confirmations > 0 {
                summary.push((icons::SHIELD, t!("{n} confirmations waiting in the Steam Mobile app", n = data.confirmations), 26));
            }
            for (icon, text, kind) in summary {
                let key = BellKey::Summary(kind);
                let resp = ui.push_id(row_ids.with(key), |ui| {
                    ui.add(egui::Button::new(w::text_semibold(format!("{icon}  {text}"), 13.0, t.accent)).frame(false))
                }).inner;
                if frame.activate(ui, key, &resp) {
                    open = Some(key);
                }
                if frame.open_failed(key) {
                    ui.label(w::text(t!("Notifications unavailable"), 11.5, t.text_dim));
                }
            }
            ui.separator();
            if data.items.is_empty() {
                ui.label(w::text(t!("You're all caught up."), 13.0, t.text_faint));
                return;
            }
            egui::ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                let private = app.prefs.hide_chat_previews;
                for (idx, &n) in visible_items.iter().enumerate() {
                    let key = bell_notice_key(data, n.id);
                    let (icon, text) = notification_preview_text(&app.state, n, private);
                    // Up to two lines of text, then authoritative read status/time.
                    let width = ui.available_width().max(1.0);
                    let mut job = egui::text::LayoutJob::simple(text.clone(), w::font_medium(13.0), if n.read { t.text_dim } else { t.text }, (width - 86.0).max(1.0));
                    job.wrap.max_rows = 2;
                    job.wrap.overflow_character = Some('…');
                    let galley = ui.painter().layout_job(job);
                    let h = (galley.size().y + 34.0).max(58.0);
                    let (_, rect) = ui.allocate_space(vec2(width, h));
                    let resp = if let Some(key) = key {
                        ui.interact(rect, row_ids.with(key), Sense::click())
                    } else {
                        ui.interact(rect, row_ids.with(("inert", idx)), Sense::hover())
                    };
                    if resp.hovered() {
                        ui.painter().rect_filled(rect, t.corner_small(), t.surface_hover);
                    }
                    let status = app.state.notification_read_status(Some(n.id));
                    if let Some(key) = key {
                        if frame.activate(ui, key, &resp) {
                            open = Some(key);
                        }
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(text);
                    }
                    let note = if key.is_some_and(|k| frame.open_failed(k)) {
                        Some(t!("Notifications unavailable"))
                    } else if key.is_some() {
                        notification_read_note(status)
                    } else {
                        None
                    };
                    let age = ui::ago(n.time);
                    let age = match note { Some(note) => format!("{note} · {age}"), None => age };
                    let color = if n.read { t.text_dim } else { t.text };
                    notification_picture(ui, t, &app.state, n, icon, Rect::from_min_size(rect.min + vec2(6.0, 7.0), vec2(44.0, 44.0)), private);
                    let p = ui.painter();
                    let text_h = galley.size().y;
                    p.galley(egui::pos2(rect.left() + 60.0, rect.top() + 9.0), galley, color);
                    p.text(egui::pos2(rect.left() + 60.0, rect.top() + 14.0 + text_h), Align2::LEFT_TOP, age, w::font(11.5), t.text_faint);
                    if !n.read {
                        p.circle_filled(egui::pos2(rect.right() - 12.0, rect.center().y), 4.0, t.accent);
                    }
                }
            });
        });
    });
    let keep = first && shown.is_some() && !ctx.will_discard();
    // Resolve a single witnessed intent after the popup's final geometry, not
    // while iterating mutable row ordinals or in a discarded layout pass.
    if keep {
        match open {
            Some(key @ BellKey::Notice(id)) if bell_notice_key(data, id) == Some(key) => {
                if let Some(n) = data.items.iter().find(|n| n.id == id) {
                    let accepted = open_notification(ctx, &app.state, n, actions);
                    let status = app.state.notification_read_status(Some(id));
                    if !app.demo && notification_read_after_open(accepted, status) {
                        read_request = Some(Some(id));
                    }
                    frame.note_open(key, accepted);
                    if accepted { egui::Popup::close_all(ctx); }
                    ctx.request_repaint();
                }
            }
            Some(key @ BellKey::Summary(kind)) => {
                let row = model::Notification { kind, ..Default::default() };
                frame.note_open(key, open_notification(ctx, &app.state, &row, actions));
                ctx.request_repaint();
            }
            _ => {}
        }
    } else {
        read_request = None;
    }
    if first {
        ctx.data_mut(|d| {
            if let Some(next) = frame.next.filter(|_| keep) {
                d.insert_temp(cache, next);
            } else {
                d.remove::<BellHistory>(cache);
            }
        });
    }
    read_request
}

/// Wallet balance in the top bar; click for pending funds and wallet actions.
pub(crate) fn wallet_button(ui: &mut Ui, t: &Theme, balance: i64, currency: i32, pending: i64, actions: &mut Vec<Action>) {
    let mut label = model::format_money(balance, currency);
    if pending > 0 {
        label = format!("{label}  ·  +{}", model::format_money(pending, currency));
    }
    let r = ui.add(egui::Button::new(w::text_medium(label, 13.0, t.text)).fill(t.raised).stroke(Stroke::NONE).corner_radius(t.corner_small()).min_size(vec2(0.0, CTRL)));
    let r = r.on_hover_text(t!("Steam Wallet"));
    egui::Popup::menu(&r).show(|ui| {
        ui.set_width(300.0);
        // Menus justify their text; the notes read better left-aligned.
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
        ui.label(w::caption_text(t, t!("Steam Wallet")));
        ui.label(w::text_bold(model::format_money(balance, currency), 24.0, t.text));
        ui.label(w::text(t!("Available to spend"), 12.5, t.text_dim));
        if pending > 0 {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(w::text(icons::CLOCK, 14.0, t.away));
                ui.label(w::text_semibold(t!("Pending: {amount}", amount = model::format_money(pending, currency)), 13.5, t.away));
            });
            ui.add(egui::Label::new(w::text(t!("Money from recent Market sales or refunds that Steam hasn't released yet. It's added to your balance automatically."), 12.0, t.text_dim)).wrap());
        }
        ui.add_space(6.0);
        ui.add(egui::Label::new(w::text(t!("Wallet funds can be spent in the Store and on the Community Market. They can't be withdrawn."), 12.0, t.text_faint)).wrap());
        });
        ui.separator();
        let item = |ui: &mut Ui, icon: &str, label: &str| w::menu_item(ui, t, icon, label).clicked();
        if item(ui, icons::PLUS, t!("Add funds…")) {
            crate::links::open_http("https://store.steampowered.com/steamaccount/addfunds");
        }
        if item(ui, icons::TAG, t!("Redeem a Steam Wallet code…")) {
            crate::links::open_http("https://store.steampowered.com/account/redeemwalletcode");
        }
        if item(ui, icons::STOREFRONT, t!("My market listings")) {
            actions.push(Action::Navigate { page: "inventory".into(), arg: Some("listings".into()) });
        }
        if item(ui, icons::SCROLL, t!("Purchase history")) {
            actions.push(Action::Navigate { page: "settings".into(), arg: Some("history".into()) });
        }
    });
}

/// The logo is a menu, like Steam's "Steam" menu.
fn app_menu(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>) {
    let galley = ui.painter().layout_no_wrap(i18n::BRAND.into(), w::font_bold(15.0), t.text);
    let (rect, resp) = ui.allocate_exact_size(vec2(24.0 + 8.0 + galley.size().x + 28.0, CTRL), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect_filled(rect, t.corner_small(), w::mix(egui::Color32::TRANSPARENT, t.surface_hover, hover));
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(rect.min + vec2(6.0, (CTRL - 24.0) / 2.0), vec2(24.0, 24.0))));
    w::logo(&mut c, t, 24.0);
    ui.painter().galley(egui::pos2(rect.left() + 38.0, rect.center().y - galley.size().y / 2.0), galley, t.text);
    ui.painter().text(rect.right_center() - vec2(10.0, 0.0), Align2::CENTER_CENTER, icons::CARET_DOWN, w::font(12.0), t.text_faint);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    egui::Popup::menu(&resp).width(320.0).show(|ui| {
        let item = |ui: &mut Ui, icon: &str, label: &str| w::menu_item(ui, t, icon, label).clicked();
        let view = w::submenu_item(ui, t, icons::EYE, t!("View"));
        egui::containers::menu::SubMenu::new().show(ui, &view, |ui| {
            ui.set_min_width(230.0);
            w::menu_spacing(ui);
            let sub_item = |ui: &mut Ui, icon: &str, label: &str| {
                let clicked = w::menu_item(ui, t, icon, label).clicked();
                if clicked {
                    ui.close();
                }
                clicked
            };
            if sub_item(ui, icons::BOOKS, t!("Library")) {
                actions.push(Action::Navigate { page: "library".into(), arg: None });
            }
            if sub_item(ui, icons::EYE_SLASH, t!("Hidden Games")) {
                actions.push(Action::Navigate { page: "library".into(), arg: Some("hidden".into()) });
            }
            if sub_item(ui, icons::SPEAKER_HIGH, t!("Soundtracks")) {
                actions.push(Action::Navigate { page: "library".into(), arg: Some("soundtracks".into()) });
            }
            if sub_item(ui, icons::DOWNLOAD, t!("Downloads")) {
                actions.push(Action::Navigate { page: "downloads".into(), arg: None });
            }
            w::menu_separator(ui, t);
            let (mode_icon, mode_label) = if app.prefs.small_mode {
                (icons::GRID, t!("Large Mode"))
            } else {
                (icons::LIST, t!("Small Mode"))
            };
            if sub_item(ui, mode_icon, mode_label) {
                actions.push(Action::ToggleSmallMode);
            }
            if sub_item(ui, icons::MONITOR, t!("Big Picture Mode")) {
                actions.push(Action::EnterBigPicture);
            }
            w::menu_separator(ui, t);
            if sub_item(ui, icons::USERS, t!("Friends List")) {
                app.friends_window.open = true;
            }
            if sub_item(ui, icons::CLOCK, t!("Players")) {
                actions.push(Action::Navigate { page: "community".into(), arg: Some("players".into()) });
            }
            if sub_item(ui, icons::GLOBE, t!("Game Servers")) {
                actions.push(Action::Navigate { page: "servers".into(), arg: None });
            }
            if sub_item(ui, icons::CAMERA, t!("Screenshots")) {
                actions.push(Action::Navigate { page: "screenshots".into(), arg: None });
            }
            if sub_item(ui, icons::BACKPACK, t!("Inventory")) {
                actions.push(Action::Navigate { page: "inventory".into(), arg: None });
            }
            if sub_item(ui, icons::NOTE, t!("Update News")) {
                actions.push(Action::Navigate { page: "library".into(), arg: Some("news".into()) });
            }
            w::menu_separator(ui, t);
            if sub_item(ui, icons::GEAR, t!("Settings")) {
                actions.push(Action::Navigate { page: "settings".into(), arg: None });
            }
        });
        ui.separator();
        if item(ui, icons::GEAR, t!("Settings")) {
            actions.push(Action::Navigate { page: "settings".into(), arg: None });
        }
        if item(ui, icons::DOWNLOAD, t!("Downloads")) {
            actions.push(Action::Navigate { page: "downloads".into(), arg: None });
        }
        if item(ui, icons::MONITOR, t!("Big Picture mode")) {
            app.bigpicture.enter(ui.ctx());
        }
        if item(ui, icons::INFO, t!("Steam Support")) {
            actions.push(Action::Navigate { page: "support".into(), arg: None });
        }
        ui.separator();
        if item(ui, icons::KEY, t!("Activate a product…")) {
            let ctx = ui.ctx();
            let session_id = activation_session_id(ctx);
            ctx.data_mut(|d| d.remove::<ActivationSession>(session_id));
            if let Some(activation) = app.activate.as_mut() {
                crate::login::wipe_secret(&mut activation.key);
            }
            app.activate = Some(Default::default());
        }
        if item(ui, icons::TAG, t!("Redeem a Steam Wallet code…")) {
            crate::links::open_http("https://store.steampowered.com/account/redeemwalletcode");
        }
        if item(ui, icons::PLUGS, t!("Plugins")) {
            actions.push(Action::Navigate { page: "settings".into(), arg: Some("plugins".into()) });
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if item(ui, icons::INFO, t!("About Aurora")) {
            actions.push(crate::updater::about());
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if item(ui, icons::REFRESH, t!("Check for Aurora updates…")) {
            crate::updater::check(ui.ctx().clone(), true);
        }
        ui.separator();
        if item(ui, icons::USERS, t!("Switch account…")) {
            app.client.send(Command::LogOut);
        }
        if item(ui, icons::POWER, t!("Exit")) {
            app.request_exit(ui.ctx());
        }
    });
}

/// "Activate a product" dialog (product keys).
pub fn activate_dialog(app: &mut SteamApp, ctx: &egui::Context) {
    let t = app.prefs.theme.clone();
    let flight_id = egui::Id::unique("desktop-activation-flight");
    let scope = (app.state.steam_id, app.qam_identity_epochs().0);
    let online = scope.0 != 0 && app.state.online()
        && app.state.phase == client::state::Phase::LoggedIn && !app.demo;
    let mut flight = ctx.data(|d| d.get_temp::<ActivationFlight>(flight_id))
        .filter(|flight| flight.scope == scope);
    let Some(dlg) = &mut app.activate else {
        // An account reset drops the model and its editor. A dismissed but
        // unresolved request, by contrast, keeps its model until a receipt.
        let session_id = activation_session_id(ctx);
        ctx.data_mut(|d| {
            d.remove::<ActivationSession>(session_id);
            d.remove::<ActivationFlight>(flight_id);
        });
        return;
    };
    if let Some(current) = &mut flight {
        if dlg.result.is_some() {
            if current.hidden {
                app.activate = None;
                ctx.data_mut(|d| d.remove::<ActivationFlight>(flight_id));
                return;
            }
            flight = None;
        } else if current.hidden && dlg.busy {
            return;
        } else {
            // Explicit open while the request is unresolved: expose Close,
            // but do not let a fresh editor replace this pending request.
            current.hidden = false;
        }
    }
    let mut issued = false;
    let close = draw_activate_dialog(ctx, &t, dlg, online, flight.is_some(), |key| {
        issued = true;
        app.client.send(Command::ActivateKey { key });
    });
    if issued || flight.is_some() {
        ctx.data_mut(|d| d.insert_temp(flight_id, ActivationFlight { scope, hidden: close }));
    } else {
        ctx.data_mut(|d| d.remove::<ActivationFlight>(flight_id));
    }
    if close {
        crate::login::wipe_secret(&mut dlg.key);
        if !issued && flight.is_none() {
            app.activate = None;
        }
    }
}

#[derive(Clone, Copy)]
struct ActivationFlight {
    scope: (model::SteamId, u64),
    hidden: bool,
}

#[derive(Clone)]
struct ActivationSession {
    return_focus: Option<egui::Id>,
    submitted: bool,
    opened_frame: u64,
    receipt: Option<Result<Vec<String>, String>>,
}

fn activation_session_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("activate-product-focus", ctx.viewport_id()))
}

fn finish_activation_dialog(ctx: &egui::Context, session: ActivationSession) {
    let session_id = activation_session_id(ctx);
    ctx.data_mut(|d| d.remove::<ActivationSession>(session_id));
    ctx.memory_mut(|m| {
        if let Some(focused) = m.focused() { m.surrender_focus(focused); }
        if let Some(id) = session.return_focus { m.request_focus(id); }
    });
}

#[cfg(test)]
fn show_activate_dialog(
    ctx: &egui::Context,
    t: &Theme,
    dlg: &mut crate::app::Activate,
    on_activate: impl FnOnce(String),
) -> bool {
    draw_activate_dialog(ctx, t, dlg, true, false, on_activate)
}

fn draw_activate_dialog(
    ctx: &egui::Context,
    t: &Theme,
    dlg: &mut crate::app::Activate,
    online: bool,
    pending: bool,
    on_activate: impl FnOnce(String),
) -> bool {
    use crate::bigpicture::activate_product::{
        ActivationRejection, activation_result_editable, local_key_hint, valid_key_draft,
    };
    let modal_id = egui::Id::unique("activate");
    let layer = egui::LayerId::new(egui::Order::Foreground, modal_id);
    let top = ctx.memory(|m| m.top_modal_layer().is_none_or(|id| id == layer));
    let session_id = activation_session_id(ctx);
    let field = egui::Id::unique("activate-product-key-input");
    let close_face = modal_id.with("close-face");
    let frame = ctx.cumulative_frame_nr();
    let previous = ctx.data(|d| d.get_temp::<ActivationSession>(session_id));
    let opening = previous.is_none();
    let mut session = previous.unwrap_or_else(|| ActivationSession {
        return_focus: ctx.memory(|m| m.focused()).filter(|id| *id != field),
        submitted: false,
        opened_frame: frame,
        receipt: None,
    });
    if opening {
        dlg.busy = pending;
    }
    // Accept the first receipt belonging to this editor, then retain it even
    // if an untagged late event overwrites the shared application model.
    if session.submitted && session.receipt.is_none() {
        session.receipt = dlg.result.take();
    }
    dlg.result = session.receipt.clone();
    let editable = !pending && !dlg.busy && activation_result_editable(dlg.result.as_ref());
    if dlg.result.is_some() && !editable {
        crate::login::wipe_secret(&mut dlg.key);
        if ctx.memory(|m| m.has_focus(field)) {
            ctx.memory_mut(|m| m.surrender_focus(field));
        }
    }
    // Decide before the TextEdit processes this frame's text/Enter. A nested
    // popup still owns its own back action; do not navigate the page behind it.
    if top && !egui::Popup::is_any_open(ctx) {
        let cancel = ctx.input_mut(|i| {
            let escape = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            escape || i.pointer.button_pressed(egui::PointerButton::Extra1)
                || i.pointer.button_pressed(egui::PointerButton::Extra2)
        });
        if cancel {
            finish_activation_dialog(ctx, session);
            return true;
        }
    }
    let mut close = false;
    let mut activate_key: Option<String> = None;
    let modal = ui::widgets::modal(ctx, modal_id).show(ctx, |ui| {
        let aperture = ctx.content_rect();
        let width = (aperture.width() - 48.0).clamp(40.0, 460.0);
        ui.set_width(width);
        egui::ScrollArea::vertical()
            .id_salt(modal_id.with(session.opened_frame))
            .max_height((aperture.height() - 120.0).max(0.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.set_max_width(width);
                ui.label(w::text(icons::KEY, 28.0, t.accent));
                ui.label(w::text_bold(t!("Activate a product on Steam"), 20.0, t.text));
                ui.add_space(4.0);
                ui.label(w::text(t!("Enter a product key from a retail box, a bundle or a gift email."), 13.5, t.text_dim));
                ui.add_space(10.0);
                if editable {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut dlg.key).id(field).hint_text("XXXXX-XXXXX-XXXXX").font(w::font_semibold(18.0)).desired_width(f32::INFINITY).margin(vec2(12.0, 10.0)),
                    );
                    if opening && top { edit.request_focus(); }
                    if edit.changed() {
                        session.submitted = false;
                        session.receipt = None;
                        dlg.result = None;
                    }
                    edit.with_edit_menu();
                }
                match &dlg.result {
                    Some(Ok(items)) => {
                        ui.label(w::text(format!("{}  {}", icons::CHECK, t!("Activated!")), 14.0, t.play));
                        for item in items {
                            ui.label(w::text(format!("•  {item}"), 13.5, t.text));
                        }
                    }
                    Some(Err(error)) => {
                        let refusal = ActivationRejection::from_receipt(error);
                        let color = if refusal == ActivationRejection::Unconfirmed { t.text_dim } else { t.danger };
                        ui.label(w::text(format!("{}  {}", icons::WARNING, refusal.label()), 13.5, color));
                    }
                    None if pending || dlg.busy => {
                        let message = if online { t!("Activating…") } else { t!("Not confirmed") };
                        ui.label(w::text(message, 13.5, t.text_dim));
                    }
                    None => {
                        if let Some(reason) = local_key_hint(&dlg.key) {
                            ui.label(w::text(reason, 13.5, t.danger));
                        }
                    }
                }
                if !online {
                    ui.label(w::text(t!("Offline"), 13.5, t.text_dim));
                }
            });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let ready = online && !pending && !dlg.busy && dlg.result.is_none()
                && top && frame > session.opened_frame && valid_key_draft(&dlg.key);
            let activate = ui.add_enabled_ui(ready, |ui| w::button(ui, t, None, t!("Activate"), w::Kind::Primary, w::Size::Md)).inner;
            if ready && activate.clicked() && ui.clip_rect().contains_rect(activate.rect) {
                activate_key = Some(dlg.key.trim().to_string());
            }
            if pending || dlg.busy {
                ui.add(egui::Spinner::new().color(t.accent));
            }
            let close_button = ui.push_id(close_face, |ui| w::button(ui, t, None, t!("Close"), w::Kind::Secondary, w::Size::Md)).inner;
            close = close_button.clicked();
        });
    });
    if close || (!modal.any_popup_open && modal.should_close()) {
        finish_activation_dialog(ctx, session);
        return true;
    }
    if !dlg.busy && !pending && let Some(key) = activate_key {
        // Set before dispatch; redraws/held inputs cannot submit another command.
        dlg.busy = true;
        dlg.result = None;
        session.submitted = true;
        session.receipt = None;
        ctx.data_mut(|d| d.insert_temp(session_id, session));
        on_activate(key);
    } else {
        ctx.data_mut(|d| d.insert_temp(session_id, session));
    }
    false
}

fn account_menu(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>) {
    let me = app.state.me().cloned().unwrap_or_default();
    let name = if app.state.persona_name.is_empty() { &app.state.account } else { &app.state.persona_name };
    let short: String = if name.chars().count() > 16 { name.chars().take(15).chain(std::iter::once('…')).collect() } else { name.clone() };
    let color = status_color(t, &me);
    // Painted as one fixed-size widget so it behaves inside right-to-left layouts.
    // NEVKO's account button: avatar and name in one filled 32 px control,
    // the name in the status color (blue online, green in game).
    let name_color = if me.in_game() { t.in_game } else if me.state == PersonaState::Offline { t.text } else { color };
    let name_g = ui.painter().layout_no_wrap(short, w::font_medium(13.5), name_color);
    let (rect, resp) = ui.allocate_exact_size(vec2(6.0 + 24.0 + 8.0 + name_g.size().x + 28.0, CTRL), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect_filled(rect, t.corner_small(), w::mix(t.raised, t.surface_hover, hover));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(rect.min + vec2(6.0, (CTRL - 24.0) / 2.0), vec2(24.0, 24.0))));
    // Square, rounded like the rest of the controls.
    w::avatar_rounded(&mut child, t, &art::avatar(me.avatar_hash.as_deref()), 24.0, Some(color), t.corner_small());
    let p = ui.painter();
    p.galley(egui::pos2(rect.left() + 38.0, rect.center().y - name_g.size().y / 2.0), name_g, name_color);
    p.text(rect.right_center() - vec2(12.0, 0.0), Align2::CENTER_CENTER, icons::CARET_DOWN, w::font(12.0), t.text_faint);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    account_menu_popup(app, &resp, t, &me, actions);
}

pub(crate) fn account_menu_popup(app: &mut SteamApp, resp: &egui::Response, t: &Theme, me: &Persona, actions: &mut Vec<Action>) {
    egui::Popup::menu(resp).width(250.0).show(|ui| {
        // Every row is a full-width menu row: icon column at 18 px, text at
        // 36 px, same height and hover, so nothing sits against the border.
        ui.spacing_mut().item_spacing.y = 2.0;
        crate::offline_ui::account_items(app, ui, t);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.label(w::caption_text(t, t!("Status")));
        });
        ui.add_space(2.0);
        for s in PersonaState::SELECTABLE {
            // A colored dot per status, like Steam's.
            let on = me.state == s;
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
            if on || resp.hovered() {
                ui.painter().rect_filled(r, t.corner_small(), if on { w::active_fill(t) } else { t.surface_hover });
            }
            let probe = model::Persona { state: s, ..Default::default() };
            ui.painter().circle_filled(egui::pos2(r.left() + 18.0, r.center().y), 4.5, status_color(t, &probe));
            ui.painter().text(egui::pos2(r.left() + 36.0, r.center().y), Align2::LEFT_CENTER, i18n::tr_dyn(s.label()), w::font_medium(13.5), if on { t.text } else { w::mix(t.text_dim, t.text, 0.6) });
            if on {
                ui.painter().text(egui::pos2(r.right() - 14.0, r.center().y), Align2::RIGHT_CENTER, icons::CHECK, w::font(13.0), t.accent);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                app.client.send(Command::SetPersonaState(s));
            }
        }
        ui.separator();
        if w::menu_item(ui, t, icons::USER_CIRCLE, t!("View profile")).clicked() {
            actions.push(Action::Navigate { page: "profile".into(), arg: None });
        }
        if w::menu_item(ui, t, icons::GEAR, t!("Settings")).clicked() {
            actions.push(Action::Navigate { page: "settings".into(), arg: None });
        }
        ui.separator();
        if w::menu_item(ui, t, icons::SIGN_OUT, t!("Sign out of account")).clicked() {
            app.client.send(Command::LogOut);
        }
        if w::menu_item_tinted(ui, t, icons::POWER, t!("Exit Aurora"), Some(t.danger)).clicked() {
            app.request_exit(ui.ctx());
        }
    });
}

fn status_bar(app: &mut SteamApp, ui: &mut Ui, t: &Theme) {
    let bar = ui.max_rect();
    // Left: offline note and the game being played.
    ui.horizontal_centered(|ui| {
        crate::offline_ui::status_note(app, ui, t);
        if let Some(id) = app.state.playing {
            let name = app.state.app_name(id).unwrap_or("").to_string();
            ui.label(w::text(format!("{}  {}", icons::CONTROLLER, t!("Playing {game}", game = name)), 12.5, t.in_game));
            if cfg!(windows) {
                ui.label(w::text(t!("· Shift+Tab opens the overlay"), 12.5, t.text_faint));
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = format!("{}  {}", icons::CHATS, t!("Friends & Chat"));
            let r = ui.add(egui::Label::new(w::text_medium(label, 12.5, t.text_dim)).sense(Sense::click()));
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                app.friends_window.open = !app.friends_window.open;
            }
        });
    });
    downloads_control(app, ui, t, bar);
}

/// Center of the bottom bar, like Steam's "Manage downloads": the game
/// downloading and a thin progress line, nothing else. Numbers (percent,
/// queue) are in the tooltip and on the Downloads page.
pub(crate) fn downloads_control(app: &mut SteamApp, ui: &mut Ui, t: &Theme, bar: Rect) {
    let active = app.state.downloads.values().find(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)).cloned();
    let waiting = app.state.download_queue.iter().filter(|id| active.as_ref().is_none_or(|d| d.app_id != **id)).count();
    let progress = active.as_ref().map(|d| (d.disk_done as f64 / d.disk_total.max(1) as f64).clamp(0.0, 1.0) as f32);
    let label = match &active {
        Some(d) => app.state.app_name(d.app_id).unwrap_or("").to_string(),
        None => t!("Downloads").to_string(),
    };
    let paused = active.as_ref().is_some_and(|d| d.paused);
    let galley = ui.painter().layout_no_wrap(label, w::font_medium(12.5), egui::Color32::PLACEHOLDER);
    let width = (galley.size().x + 52.0).clamp(160.0, 340.0);
    let rect = Rect::from_center_size(bar.center(), vec2(width, 26.0));
    let resp = ui.interact(rect, ui.scope_id().with("downloads-control"), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    let p = ui.painter();
    if hover > 0.0 {
        p.rect_filled(rect, t.corner_small(), t.raised.gamma_multiply(hover));
    }
    let busy = active.is_some();
    let icon_c = if busy && !paused { t.accent } else { t.text_dim };
    let text_c = if busy { w::mix(t.text_dim, t.text, 0.6 + 0.4 * hover) } else { w::mix(t.text_dim, t.text, hover) };
    // Icon and name centered together; long names are cut to fit.
    let text_w = galley.size().x.min(width - 44.0);
    let left = rect.center().x - (text_w + 22.0) / 2.0;
    let y = rect.center().y - if busy { 1.5 } else { 0.0 };
    p.text(egui::pos2(left + 7.0, y), Align2::CENTER_CENTER, if paused { "\u{E39E}" } else { icons::DOWNLOAD }, w::font(13.0), icon_c);
    let clip = Rect::from_min_max(egui::pos2(left + 22.0, rect.top()), egui::pos2(left + 22.0 + text_w, rect.bottom()));
    ui.painter_at(clip).galley(egui::pos2(left + 22.0, y - galley.size().y / 2.0), galley, text_c);
    if let Some(f) = progress {
        let track = Rect::from_min_size(egui::pos2(rect.left() + 10.0, rect.bottom() - 4.0), vec2(rect.width() - 20.0, 2.0));
        p.rect_filled(track, egui::CornerRadius::same(1), t.raised);
        let fill = Rect::from_min_size(track.min, vec2(track.width() * f, track.height()));
        p.rect_filled(fill, egui::CornerRadius::same(1), if paused { t.text_faint } else { t.accent });
    }
    let tip = match (&active, progress) {
        (Some(_), Some(f)) => {
            let pct = format!("{:.0}", f * 100.0);
            let state = if paused { t!("Paused at {pct}%", pct = pct) } else { t!("{pct}% downloaded", pct = pct) };
            if waiting > 0 { format!("{state} · {}", t!("+{n} queued", n = waiting)) } else { state }
        }
        _ if waiting > 0 => t!("{n} queued", n = waiting),
        _ => t!("Nothing in the queue").to_string(),
    };
    if resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        app.navigate("downloads".into(), None);
    }
}

/// One read-only projection for the remote QAM/menu presence and ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteFriendPresence {
    Unknown,
    Offline(Option<u64>),
    Visible { state: PersonaState, playing: bool },
}

pub(crate) fn remote_friend_presence(state: &client::State, p: &Persona) -> RemoteFriendPresence {
    use RemoteFriendPresence::*;
    if !state.online() || state.phase != client::state::Phase::LoggedIn
        || state.steam_id == 0 || p.steam_id == 0 || p.steam_id == state.steam_id
    {
        return Unknown;
    }
    match p.state {
        // Never infer an invisible friend's location/game or even advertise invisibility.
        PersonaState::Invisible => Offline(None),
        PersonaState::Offline => Offline(p.last_logoff.filter(|&t| t > 0)),
        visible => Visible { state: visible, playing: p.in_game() },
    }
}

impl RemoteFriendPresence {
    pub(crate) fn online(self) -> bool {
        matches!(self, Self::Visible { .. })
    }

    pub(crate) fn playing(self) -> bool {
        matches!(self, Self::Visible { playing: true, .. })
    }

    pub(crate) fn fingerprint(self) -> (u32, bool, Option<u64>) {
        match self {
            Self::Unknown => (u32::MAX, false, None),
            Self::Offline(last) => (PersonaState::Offline.as_u32(), false, last),
            Self::Visible { state, playing } => (state.as_u32(), playing, None),
        }
    }

    pub(crate) fn color(self, t: &Theme) -> egui::Color32 {
        match self {
            Self::Unknown | Self::Offline(_) => t.text_faint,
            Self::Visible { playing: true, .. } => t.in_game,
            Self::Visible { state: PersonaState::Busy, .. } => t.danger,
            Self::Visible { state: PersonaState::Away | PersonaState::Snooze, .. } => t.away,
            Self::Visible { .. } => t.online,
        }
    }

    pub(crate) fn text(self, state: &client::State, p: &Persona) -> String {
        match self {
            Self::Unknown => t!("Unknown").into(),
            Self::Offline(Some(t)) => t!("Last online {when}", when = ui::ago(t)),
            Self::Offline(None) => t!("Offline").into(),
            Self::Visible { playing: true, .. } => playing_status_text(state, p),
            Self::Visible { state, .. } => i18n::tr_dyn(state.label()),
        }
    }
}

pub fn status_color(t: &Theme, p: &Persona) -> egui::Color32 {
    if p.in_game() {
        return t.in_game;
    }
    match p.state {
        PersonaState::Offline | PersonaState::Invisible => t.text_faint,
        PersonaState::Busy => t.danger,
        PersonaState::Away | PersonaState::Snooze => t.away,
        _ => t.online,
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn join_friend(app: &SteamApp, friend: &Persona, id: model::AppId, args: String, actions: &mut Vec<Action>) {
    let state = &app.state;
    let failed = || Action::Toast(t!("Unable to join. Check your friend's game and try again.").into());
    if app.demo || state.phase != client::state::Phase::LoggedIn || state.link != client::Link::Online
        || state.steam_id == 0 || state.launching.is_some()
        || state.playing.is_some_and(|active| active != id)
        || app.overlay.game.is_some_and(|(active, _)| active != id || state.playing != Some(id))
    {
        actions.push(failed());
        return;
    }
    let dir = if state.playing == Some(id) {
        None
    } else if let Some(g) = app.local.games.iter().find(|g| g.app_id == id) {
        if !matches!(g.state, model::InstallState::Installed | model::InstallState::UpdateRequired) || !g.install_dir.is_dir() {
            actions.push(failed());
            return;
        }
        Some(g.install_dir.clone())
    } else {
        let name = state.app_name(id).unwrap_or_else(|| t!("the game"));
        actions.push(Action::Toast(t!("Install {game} to join {name}.", game = name, name = friend.display_name())));
        return;
    };
    if !app.client.join_friend(state.steam_id, friend.steam_id, id, args, dir) {
        actions.push(failed());
    }
}

/// What a friend can be invited to while you play, like Steam's friend menu.
#[derive(Clone, Debug, PartialEq)]
pub enum Invite {
    /// The game's matchmaking lobby.
    Lobby(model::AppId, u64),
    /// The game itself, with its join string (rich presence `connect`).
    Game(model::AppId, String),
    /// Just start the game (it says nothing about how to join).
    Play(model::AppId),
}

/// The invites that make sense right now, best first, with their labels.
pub fn invite_options(state: &client::State) -> Vec<(Invite, String)> {
    if !state.online() || state.steam_id == 0 { return Vec::new(); }
    let Some(app) = state.playing else { return Vec::new() };
    let mut out = Vec::new();
    if let Some(lobby) = state.game_lobby {
        out.push((Invite::Lobby(app, lobby), t!("Invite to lobby").to_string()));
    }
    if let Some(connect) = state.game_connect.clone() {
        out.push((Invite::Game(app, connect), t!("Invite to game").to_string()));
    }
    if out.is_empty() {
        let game = state.app_name(app).unwrap_or_default().to_string();
        out.push((Invite::Play(app), t!("Invite to play {game}", game = game).to_string()));
    }
    out
}

/// Send an invite. Lobby invites are Steam's own (every client shows them).
/// The others are a `steam://run` link with the join arguments: Steam
/// strips invite markup that doesn't come from its own client, and any Steam
/// client opens the link. Ours shows it as an invite card.
pub fn send_invite(app: &mut SteamApp, to: &Persona, invite: Invite, actions: &mut Vec<Action>) {
    let friend = to.steam_id;
    if app.demo || friend == 0 || friend == app.state.steam_id
        || app.state.friends.get(&friend) != Some(&model::Relationship::Friend)
        || !invite_options(&app.state).iter().any(|(current, _)| current == &invite)
    {
        actions.push(Action::Toast(t!("Invitation unavailable. Check your connection and game.").into()));
        return;
    }
    let game = |id| app.state.app_name(id).unwrap_or_default().to_string();
    match invite {
        Invite::Lobby(app_id, lobby) => app.client.send(Command::InviteToLobby { owner: app.state.steam_id, app_id, lobby, friend }),
        Invite::Game(app_id, connect) => {
            let link = model::GameInvite { app_id, connect }.link();
            let text = t!("Join me in {game}! {link}", game = game(app_id), link = link).to_string();
            if !app.client.queue_chat_text(app.state.steam_id, Command::SendMessage { to: friend, text }) {
                actions.push(Action::Toast(t!("Invitation unavailable. Check your connection and game.").into()));
                return;
            }
        }
        Invite::Play(app_id) => {
            let link = model::GameInvite { app_id, connect: String::new() }.link();
            let text = t!("Play {game} with me! {link}", game = game(app_id), link = link).to_string();
            if !app.client.queue_chat_text(app.state.steam_id, Command::SendMessage { to: friend, text }) {
                actions.push(Action::Toast(t!("Invitation unavailable. Check your connection and game.").into()));
                return;
            }
        }
    }
    actions.push(Action::Toast(t!("Invitation requested for {name}", name = to.name)));
}

/// Where a game opens: your library if you own it, else its store page.
pub fn game_page(state: &client::State, app: model::AppId) -> Action {
    let owned = state.apps.as_ref().is_some_and(|a| a.contains_key(&app));
    if owned {
        Action::Navigate { page: "library".into(), arg: Some(app.to_string()) }
    } else {
        Action::Navigate { page: "store".into(), arg: Some(format!("app:{app}")) }
    }
}

fn playing_status_text(state: &client::State, p: &Persona) -> String {
    let game = p.game_app_id.and_then(|id| state.app_name(id).map(String::from)).or_else(|| p.game_name.clone());
    let mut line = t!("Playing {game}", game = game.unwrap_or_else(|| t!("a game").to_string()));
    if let Some(rich) = &p.rich_status {
        line = format!("{line} · {rich}");
    }
    line
}

pub fn status_text(state: &client::State, p: &Persona) -> String {
    // The account's own selected status is not a remote presence projection.
    if p.steam_id != 0 && p.steam_id != state.steam_id
        && matches!(p.state, PersonaState::Offline | PersonaState::Invisible)
    {
        return remote_friend_presence(state, p).text(state, p);
    }
    if p.in_game() {
        return playing_status_text(state, p);
    }
    match (p.state, p.last_logoff) {
        (PersonaState::Offline, Some(t)) if t > 0 => t!("Last online {when}", when = ui::ago(t)),
        (s, _) => i18n::tr_dyn(s.label()),
    }
}

pub(crate) fn friends_drawer(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>) {
    let list = app.state.friend_list();
    let online = list.iter().filter(|p| p.state != PersonaState::Offline).count();
    ui.horizontal(|ui| {
        ui.label(w::text_bold(t!("Friends"), 17.0, t.text));
        ui.label(w::text(t!("{n} online", n = online), 13.0, t.text_dim));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                app.prefs.friends_open = false;
            }
        });
    });
    ui.add_space(6.0);
    let width = ui.available_width() - 4.0;
    w::search(ui, t, &mut app.friend_filter, t!("Search friends"), width);
    ui.add_space(10.0);
    crate::offline_ui::friends_notice(app, ui, t);
    friend_list(app, ui, t, actions, &list, None);
}

/// Shared presentation rules for the authenticated custom friend roster.
pub(crate) mod friend_category_projection {
    use std::collections::{BTreeMap, BTreeSet};
    use crate::app::FriendCategoryPrefs;

    pub(crate) type Revision = (u64,u64,u64,u64);

    // The authenticated actor's first transport uses generation 0. Unknown is
    // represented by no snapshot, not by the transport's first generation.
    pub(crate) fn valid_revision((owner, login, _, revision): Revision) -> bool {
        owner != 0 && login != 0 && revision != 0
    }

    #[derive(Clone,PartialEq,Eq)]
    pub(crate) struct Group {
        pub id:i32,
        pub name:String,
        pub members:Vec<u64>,
    }

    #[derive(Clone,Copy)]
    pub(crate) struct Member {
        pub sid:u64,
        /// Only a real current persona can prove Offline/Invisible.
        pub offline:Option<bool>,
        /// Current actual named game group bypasses the ordinary-list exclusion.
        pub game_block:bool,
    }

    #[derive(Clone,Default)]
    pub(crate) struct Projection {
        pub groups:Vec<Group>,
        pub ordinary:BTreeSet<u64>,
    }

    pub(crate) fn project(
        revision:Option<Revision>, groups:&[Group], members:&[Member],
        prefs:FriendCategoryPrefs, sort_status:bool, searching:bool,
    )->Projection {
        let roster:BTreeMap<_,_>=members.iter().filter(|m|m.sid!=0).map(|m|(m.sid,*m)).collect();
        let fallback=||Projection {groups:Vec::new(),ordinary:roster.keys().copied().collect()};
        if searching || !revision.is_some_and(valid_revision) {return fallback();}
        let mut group_ids=BTreeSet::new();
        if groups.iter().any(|group|!group_ids.insert(group.id)) {return fallback();}
        let mut classified=BTreeSet::new();
        let mut visible=Vec::new();
        for group in groups {
            let found:BTreeSet<_>=group.members.iter().copied().filter(|id|roster.contains_key(id)).collect();
            classified.extend(found.iter().copied());
            let mut ids:Vec<_>=found.into_iter().filter(|id|
                !(prefs.hide_offline_in_categories&&roster[id].offline==Some(true))).collect();
            if !ids.is_empty(){visible.push(Group{id:group.id,name:group.name.clone(),members:std::mem::take(&mut ids)});}
        }
        let ordinary=roster.values().filter(|member|{
            if !classified.contains(&member.sid)||member.offline.is_none()||!sort_status||member.game_block
                ||!prefs.hide_categorized_in_main {return true;}
            prefs.hide_offline_in_categories && member.offline==Some(true)
        }).map(|m|m.sid).collect();
        Projection{groups:visible,ordinary}
    }

}

#[derive(Clone, Copy)]
enum FriendRowStyle {
    Standard,
    CompactFavorite,
    Category(friend_category_projection::Revision, i32),
}

impl FriendRowStyle {
    fn compact(self) -> bool {
        matches!(self, Self::CompactFavorite)
    }

    fn row_id(self, parent: egui::Id, state: &client::State, peer: model::SteamId) -> egui::Id {
        let id = friend_row_id(parent, state, peer);
        match self {
            Self::Standard => id,
            Self::CompactFavorite => id.with("compact-favorite"),
            Self::Category(revision, group) => id.with(("friend-category", revision, group)),
        }
    }
}

struct FriendSection<'a> {
    title: std::borrow::Cow<'static, str>,
    style: FriendRowStyle,
    rows: Vec<&'a Persona>,
}

fn desktop_friend_owner(state: &client::State, demo: bool) -> Option<model::SteamId> {
    (!demo && state.launch_epoch != 0).then(|| crate::offline_ui::session_owner(state)).flatten()
}

type DesktopFriendCategories = (friend_category_projection::Revision, Vec<friend_category_projection::Group>);

fn desktop_friend_categories(state: &client::State) -> Option<DesktopFriendCategories> {
    let snapshot = state.friend_groups_snapshot()?;
    Some((snapshot.revision_key(), snapshot.groups().iter().map(|group| friend_category_projection::Group {
        id: group.id(), name: group.name().to_owned(), members: group.members().to_vec(),
    }).collect()))
}

fn friend_sections<'a>(
    state: &client::State,
    prefs: &crate::app::Prefs,
    list: &'a [Persona],
    filter: &str,
    desktop_owner: Option<model::SteamId>,
    categories: Option<&DesktopFriendCategories>,
) -> Vec<FriendSection<'a>> {
    use friend_category_projection as category;
    let mut groups = [
        FriendSection { title: t!("Favorites").into(),
            style: if prefs.favorite_friends_compact(desktop_owner) {
                FriendRowStyle::CompactFavorite
            } else {
                FriendRowStyle::Standard
            },
            rows: Vec::new() },
        FriendSection { title: t!("In game").into(), style: FriendRowStyle::Standard, rows: Vec::new() },
        FriendSection { title: t!("Online").into(), style: FriendRowStyle::Standard, rows: Vec::new() },
        FriendSection { title: t!("Offline").into(), style: FriendRowStyle::Standard, rows: Vec::new() },
    ];
    // Search is a flat match against the original roster, never a view of
    // filtered custom categories. The pins remain a separately styled section.
    let plan = categories.filter(|(revision, _)| filter.is_empty() && state.online()
        && Some(revision.0) == desktop_owner && revision.1 == state.launch_epoch
    ).map(|(revision, groups)| {
        let members: Vec<_> = list.iter().map(|p| {
            let real = state.personas.get(&p.steam_id).filter(|q| q.steam_id == p.steam_id);
            let offline = real.and_then(|q| match q.state {
                PersonaState::Offline | PersonaState::Invisible => Some(true),
                _ if (1..=6).contains(&q.state.as_u32()) => Some(false),
                _ => None,
            });
            category::Member { sid: p.steam_id, offline,
                game_block: real.is_some_and(|q| remote_friend_presence(state, q).playing()) }
        }).collect();
        (*revision, category::project(Some(*revision), groups, &members,
            prefs.friend_category_prefs(desktop_owner), true, false))
    });
    for p in list {
        if !filter.is_empty()
            && !model::contains_ignore_case(&p.name, filter)
            && !p.nickname.as_ref().is_some_and(|n| model::contains_ignore_case(n, filter))
        {
            continue;
        }
        // A pinned friend is not part of the ordinary online/offline section.
        let section = if prefs.is_favorite_friend(state.steam_id, p.steam_id) {
            0
        } else {
            if plan.as_ref().is_some_and(|(_, plan)| !plan.ordinary.contains(&p.steam_id)) {
                continue;
            }
            let presence = remote_friend_presence(state, p);
            if presence.playing() { 1 } else if presence.online() { 2 } else { 3 }
        };
        groups[section].rows.push(p);
    }
    let [favorites, in_game, online, offline] = groups;
    let mut sections = vec![favorites];
    if let Some((revision, plan)) = plan {
        let order: std::collections::BTreeMap<_, _> = list.iter().enumerate()
            .map(|(idx, p)| (p.steam_id, idx)).collect();
        for mut group in plan.groups {
            group.members.sort_unstable_by_key(|id| order[id]);
            sections.push(FriendSection { title: group.name.into(),
                style: FriendRowStyle::Category(revision, group.id),
                rows: group.members.into_iter().map(|id| &list[order[&id]]).collect() });
        }
    }
    sections.extend([in_game, online, offline]);
    sections.retain(|section| !section.rows.is_empty());
    sections
}

fn paint_friend_sections(
    ui: &mut Ui,
    t: &Theme,
    empty: bool,
    sections: &[FriendSection<'_>],
    mut row: impl FnMut(&mut Ui, &Persona, FriendRowStyle, egui::Rangef) -> bool,
) -> Option<model::SteamId> {
    let mut clicked = None;
    egui::ScrollArea::vertical().id_salt("friend-list").auto_shrink([false, false]).show(ui, |ui| {
        // Capture the visible column before any heading can expand egui's soft
        // layout bounds. Clip X only: rows still reserve height offscreen.
        let available = ui.available_rect_before_wrap().intersect(ui.clip_rect());
        let column = egui::Rangef::new(available.left(), available.right().max(available.left()));
        if empty {
            ui.label(w::text(t!("Loading friends…"), 13.0, t.text_faint));
        }
        for section in sections {
            ui.add_space(4.0);
            if matches!(section.style, FriendRowStyle::Category(..)) {
                // Reserve the count before allocating the truncating name. An
                // unbounded, centered horizontal layout can claim the whole
                // remaining viewport and push its own rows outside the clip.
                let top = ui.next_widget_position().y;
                let header = Rect::from_x_y_ranges(column, top..=top + ui.spacing().interact_size.y);
                ui.advance_cursor_after_rect(header);
                if header.is_positive() {
                    let mut child = ui.new_child(egui::UiBuilder::new()
                        .max_rect(header).layout(Layout::right_to_left(Align::Center)));
                    child.set_clip_rect(header.intersect(ui.clip_rect()));
                    child.label(w::text(section.rows.len().to_string(), 12.0, t.text_dim));
                    if child.available_width() > 0.0 {
                        child.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(w::text_medium(section.title.as_ref(), 12.0, t.text_dim)).truncate())
                                .on_hover_text(section.title.as_ref());
                        });
                    }
                }
            } else {
                w::caption(ui, t, &format!("{} · {}", section.title, section.rows.len()));
            }
            ui.add_space(2.0);
            for p in &section.rows {
                if row(ui, p, section.style, column) && clicked.is_none() {
                    clicked = Some(p.steam_id);
                }
            }
            ui.add_space(8.0);
        }
    });
    clicked
}

/// Grouped friend list, shared by the drawer and the Community page.
/// Returns the friend that was clicked.
pub fn friend_list(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>, list: &[Persona], selected: Option<u64>) -> Option<u64> {
    friend_list_inner(app, ui, t, actions, list, selected, false)
}

pub(crate) fn desktop_friend_list(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>, list: &[Persona], selected: u64) -> Option<u64> {
    friend_list_inner(app, ui, t, actions, list, Some(selected), true)
}

fn friend_list_inner(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>, list: &[Persona], selected: Option<u64>, desktop: bool) -> Option<u64> {
    let filter = app.friend_filter.trim().to_lowercase();
    let owner = if desktop { desktop_friend_owner(&app.state, app.demo) } else { None };
    let categories = if owner.is_some() && filter.is_empty() { desktop_friend_categories(&app.state) } else { None };
    let sections = friend_sections(&app.state, &app.prefs, list, &filter, owner, categories.as_ref());
    let label = if desktop {
        FriendRowLabel::Desktop { owner, nickname_parens: app.prefs.friends_nickname_parens }
    } else {
        FriendRowLabel::Shared
    };
    let clicked = paint_friend_sections(ui, t, list.is_empty(), &sections, |ui, p, style, column| {
        friend_row(app, ui, t, p, actions, selected == Some(p.steam_id), style, column, label)
    });
    if let Some(id) = clicked && selected.is_none() {
        actions.push(Action::OpenChat(id));
    }
    clicked
}

#[derive(Clone, Copy)]
enum FriendRowLabel {
    Shared,
    Desktop { owner: Option<model::SteamId>, nickname_parens: bool },
}

impl FriendRowLabel {
    fn name(self, state: &client::State, row: &Persona) -> String {
        match self {
            Self::Shared => row.display_name(),
            Self::Desktop { owner, nickname_parens } => {
                use crate::bigpicture::steam_skin_views::friend_display_name;

                // A row snapshot supplies the peer identity, not a private
                // nickname. Read nicknames only from the current accepted roster.
                let current = if owner == desktop_friend_owner(state, false) && owner.is_some()
                    && state.friends.get(&row.steam_id) == Some(&model::Relationship::Friend)
                {
                    state.personas.get(&row.steam_id).filter(|p| p.steam_id == row.steam_id)
                } else {
                    None
                };
                match current {
                    Some(persona) => friend_display_name(persona, true, nickname_parens),
                    None => friend_display_name(row, false, nickname_parens),
                }
            }
        }
    }
}

fn friend_row_id(parent: egui::Id, state: &client::State, peer: model::SteamId) -> egui::Id {
    parent.with(("friend-row", state.steam_id, state.launch_epoch,
        state.connection_attempt_floor, state.connection_attempt, peer))
}

fn current_friend_row_game(state: &client::State, p: &Persona, presence: RemoteFriendPresence) -> Option<model::AppId> {
    p.game_app_id.filter(|&app| app != 0 && presence.playing()
        && state.friends.get(&p.steam_id) == Some(&model::Relationship::Friend))
}

fn paint_friend_avatar(ui: &mut Ui, t: &Theme, url: &str, size: f32, status: egui::Color32) {
    let (_, rect) = ui.allocate_space(egui::Vec2::splat(size));
    if !ui.is_rect_visible(rect) {
        return;
    }
    let radius = egui::CornerRadius::same((size / 2.0) as u8);
    if !w::paint_cover(ui, rect, url, radius) {
        ui.painter().rect_filled(rect, radius, t.surface_hover);
    }
    let r = (size * 0.14).max(4.0);
    let center = rect.right_bottom() - egui::Vec2::splat(r * 0.9);
    ui.painter().circle_filled(center, r + 2.0, t.chrome);
    ui.painter().circle_filled(center, r, status);
}

fn friend_pointer_within_hit(response: &egui::Response) -> bool {
    // egui deliberately picks nearby widgets when no widget is directly hit.
    // Don't activate a row/link from a pointer outside its visible hit rect.
    // Keyboard/accessibility activation has no interaction pointer.
    response.interact_pointer_pos().is_none_or(|pos| response.interact_rect.contains(pos))
}

fn friend_clicked(response: &egui::Response) -> bool {
    response.clicked() && friend_pointer_within_hit(response)
}

fn paint_friend_row(
    ui: &mut Ui, t: &Theme, state: &client::State, p: &Persona,
    actions: &mut Vec<Action>, selected: bool, style: FriendRowStyle, column: egui::Rangef,
    label: FriendRowLabel,
) -> Option<(egui::Response, String, Option<model::AppId>)> {
    // A rename, sort/filter or presence-bucket transition cannot hand a
    // pressed row (or its nested game link/context menu) to a different peer.
    let compact = style.compact();
    let top = ui.next_widget_position().y;
    let height = if compact { 32.0 } else { 48.0 };
    let rect = Rect::from_x_y_ranges(column, top..=top + height);
    ui.advance_cursor_after_rect(rect);
    if !rect.is_positive() {
        return None;
    }
    let row_id = style.row_id(ui.id(), state, p.steam_id);
    let resp = ui.interact(rect, row_id, Sense::click());
    if !ui.is_rect_visible(rect) && !resp.context_menu_opened() {
        return None;
    }
    let presence = remote_friend_presence(state, p);
    let offline = !presence.online();
    let color = presence.color(t);
    let game = current_friend_row_game(state, p, presence);
    let name = label.name(state, p);
    let status = if presence.online() && state.is_typing(p.steam_id) { t!("typing…").to_string() } else { presence.text(state, p) };
    let unread = state.unread.get(&p.steam_id).copied().unwrap_or(0);

    // The whole row lights up wherever the pointer is in it (also over the
    // game link inside it), and clearly enough to see on the dark list.
    let pointer_in = ui.rect_contains_pointer(rect) || resp.context_menu_opened();
    let hover = ui.ctx().animate_bool_with_time(resp.id, pointer_in, 0.1);
    if selected {
        ui.painter().rect_filled(rect, t.corner_small(), t.accent.gamma_multiply(0.18));
    } else if hover > 0.0 {
        ui.painter().rect_filled(rect, t.corner_small(), w::mix(egui::Color32::TRANSPARENT, t.surface_hover, hover));
    }
    // Leave room on the right for the unread badge, so text never runs under it.
    let mut inner = rect.shrink2(vec2(6.0_f32.min(rect.width() / 2.0), if compact { 2.0 } else { 6.0 }));
    if unread > 0 {
        inner.max.x = (inner.right() - 26.0).max(inner.left());
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
    child.set_clip_rect(inner.intersect(ui.clip_rect()));
    // Paint the avatar without an inner click sense so the row's own stable
    // row_id owns clicks and context menus across the full row hit area.
    paint_friend_avatar(&mut child, t, &art::avatar(p.avatar_hash.as_deref()), if compact { 24.0 } else { 36.0 }, color);
    child.add_space(4.0);
    child.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.add_space(1.0);
        let nc = if offline { t.text_faint } else if presence.playing() { t.in_game } else { t.text };
        ui.add(egui::Label::new(w::text_medium(&name, if compact { 12.0 } else { 14.0 }, nc)).truncate().selectable(false));
        // The game is a link to its page.
        let label = ui.add(egui::Label::new(w::text(&status, if compact { 10.0 } else { 12.0 }, if offline { t.text_faint } else if presence.playing() { t.in_game } else { t.text_dim })).truncate().selectable(false));
        let link_rect = label.rect.intersect(ui.clip_rect());
        if let Some(target) = game && link_rect.is_positive() {
            let r = ui.interact(link_rect, row_id.with(("game-link", target)), Sense::click());
            // The game is a link of its own: underlined while the pointer is
            // on it, so it's clear a click opens the game, not the chat.
            if r.hovered() {
                ui.painter().hline(r.rect.x_range(), r.rect.bottom() - 1.0, Stroke::new(1.0, t.in_game));
            }
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("Open the game's page"));
            if friend_clicked(&r) {
                actions.push(game_page(state, target));
            }
        }
    });
    if unread > 0 {
        let c = rect.right_center() - vec2(16.0_f32.min(rect.width() / 2.0), 0.0);
        let painter = ui.painter().with_clip_rect(rect);
        painter.circle_filled(c, 9.0, t.accent);
        painter.text(c, Align2::CENTER_CENTER, unread.min(99).to_string(), w::font_bold(10.0), t.on_accent);
    }

    Some((resp, name, game))
}

fn friend_row(app: &mut SteamApp, ui: &mut Ui, t: &Theme, p: &Persona, actions: &mut Vec<Action>, selected: bool,
    style: FriendRowStyle, column: egui::Rangef, label: FriendRowLabel,
) -> bool {
    let Some((resp, name, game)) = paint_friend_row(ui, t, &app.state, p, actions, selected, style, column, label) else {
        return false;
    };
    let persona = p;
    let vp = ui.ctx().viewport_id();
    let mut menu = egui::Popup::context_menu(&resp);
    if !friend_pointer_within_hit(&resp) {
        // Keep an existing menu alive, but don't open it from clipped space.
        menu = menu.open_memory(None);
    }
    menu.show(|ui| {
        ui.label(w::text_semibold(&name, 14.0, t.text));
        let show_profile = match label {
            FriendRowLabel::Shared => persona.nickname.is_some() && !persona.name.is_empty(),
            FriendRowLabel::Desktop { .. } => persona.nickname.as_deref() == Some(name.as_str())
                && !persona.name.trim().is_empty() && persona.name.trim() != name.trim(),
        };
        if show_profile {
            ui.label(w::text(&persona.name, 12.0, t.text_dim));
        }
        ui.separator();
        if ui.button(format!("{}  {}", icons::CHAT, t!("Send a message"))).clicked() {
            actions.push(Action::OpenChat(persona.steam_id));
            ui.close();
        }
        // In a game: join them, see their server, watch their broadcast, like Steam.
        if let Some(game) = game {
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let game_name = app.state.app_name(game).map(String::from).unwrap_or_else(|| t!("the game").to_string());
            ui.separator();
            if let Some(args) = persona.join_args() {
                let join = ui.push_id(("friend-join", game, args.as_str()), |ui| {
                    ui.button(format!("{}  {}", icons::PLAY, t!("Join game"))).on_hover_text(&args)
                }).inner;
                if join.clicked() {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    join_friend(app, persona, game, args, actions);
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    match app.local.games.iter().find(|g| g.app_id == game) {
                        Some(g) => {
                            app.client.send(Command::Launch { app_id: game, install_dir: g.install_dir.clone(), args: client::LaunchArgs::connect(args) });
                            actions.push(Action::Toast(t!("Joining {name} in {game}…", name = persona.display_name(), game = game_name)));
                        }
                        None => actions.push(Action::Toast(t!("Install {game} to join {name}.", game = game_name, name = persona.display_name()))),
                    }
                    ui.close();
                }
            }
            if let Some(addr) = persona.server.clone() {
                if ui.button(format!("{}  {}", icons::INFO, t!("View server info"))).clicked() {
                    app.client.send(Command::QueryServer { addr: addr.clone() });
                    app.friend_dialog = Some((vp, FriendDialog::Server { name: persona.display_name(), game, addr }));
                    ui.close();
                }
            }
            if persona.broadcasting && ui.button(format!("{}  {}", icons::EYE, t!("Watch game"))).on_hover_text(t!("Opens their Steam broadcast")).clicked() {
                crate::links::open_http(&format!("https://steamcommunity.com/broadcast/watch/{}", persona.steam_id));
                ui.close();
            }
            if ui.button(format!("{}  {}", icons::CONTROLLER, t!("View game info"))).clicked() {
                actions.push(game_page(&app.state, game));
                ui.close();
            }
        }
        // While you're in a game: invite them to it, its lobby or its match.
        for (invite, label) in invite_options(&app.state) {
            if ui.button(format!("{}  {}", icons::USER_PLUS, label)).clicked() {
                send_invite(app, persona, invite, actions);
                ui.close();
            }
        }
        ui.separator();
        if ui.button(format!("{}  {}", icons::USER_CIRCLE, t!("View profile"))).clicked() {
            actions.push(Action::Navigate { page: "profile".into(), arg: Some(persona.steam_id.to_string()) });
            ui.close();
        }
        if ui.button(format!("{}  {}", icons::BACKPACK, t!("Inventory"))).clicked() {
            actions.push(Action::Navigate { page: "inventory".into(), arg: Some(persona.steam_id.to_string()) });
            ui.close();
        }
        let invitable_groups: Vec<_> = app
            .state
            .group_list()
            .into_iter()
            .filter(|g| g.effective_permissions(model::steam_id_to_account(app.state.steam_id)).can_invite)
            .map(|g| (g.id, app.state.group_display_name(g), g.default_text_channel_id()))
            .collect();
        ui.menu_button(format!("{}  {}", icons::USER_PLUS, t!("Invite to group chat")), |ui| {
            for (gid, gname, cid) in &invitable_groups {
                if ui.add_enabled(app.state.online() && !app.demo, egui::Button::new(gname.as_str())).clicked() {
                    app.client.send(Command::InviteToChatGroup {
                        owner: app.state.steam_id,
                        group_id: *gid,
                        chat_id: *cid,
                        friend: persona.steam_id,
                    });
                    actions.push(Action::Toast(t!("Invitation requested for {name}", name = persona.display_name())));
                    ui.close();
                }
            }
            if !invitable_groups.is_empty() {
                ui.separator();
            }
            if ui.button(format!("{}  {}", icons::PLUS, t!("New group chat with {name}", name = persona.display_name()))).clicked() {
                app.client.send(Command::CreateChatGroup {
                    name: None,
                    invitees: vec![persona.steam_id],
                });
                ui.close();
            }
        });
        ui.menu_button(format!("{}  {}", icons::GEAR, t!("Manage")), |ui| {
            if ui.button(t!("Add nickname…")).clicked() {
                app.friend_dialog = Some((vp, FriendDialog::Nickname { id: persona.steam_id, text: persona.nickname.clone().unwrap_or_default() }));
                ui.close();
            }
            if persona.nickname.is_some() && ui.button(t!("Remove nickname")).clicked() {
                app.client.send(Command::SetNickname { steam_id: persona.steam_id, nickname: None });
                ui.close();
            }
            let is_fav = app.prefs.is_favorite_friend(app.state.steam_id, persona.steam_id);
            if ui.button(if is_fav { t!("Remove from Favorites") } else { t!("Add to Favorites") }).clicked() {
                app.prefs.toggle_favorite_friend(app.state.steam_id, persona.steam_id);
                ui.close();
            }
            if ui.button(t!("Copy SteamID")).clicked() {
                ui.ctx().copy_text(persona.steam_id.to_string());
                ui.close();
            }
            ui.separator();
            if ui.button(w::text(t!("Remove friend…"), 13.5, t.danger)).clicked() {
                app.friend_dialog = Some((vp, FriendDialog::Remove { id: persona.steam_id, name: persona.display_name() }));
                ui.close();
            }
            if ui.button(w::text(t!("Block all communication…"), 13.5, t.danger)).clicked() {
                app.friend_dialog = Some((vp, FriendDialog::Block { id: persona.steam_id, name: persona.display_name() }));
                ui.close();
            }
        });
        let env = Env {
            state: &app.state,
            local: &app.local,
            theme: &app.prefs.theme,
            zoom: app.prefs.zoom,
            client: &app.client,
            actions: &mut *actions,
        };
        app.registry.friend_menu(&persona, ui, env);
    });
    friend_clicked(&resp.on_hover_cursor(egui::CursorIcon::PointingHand))
}

#[derive(Clone, Copy)]
pub(crate) struct ToastInsets {
    pub(crate) bottom: f32,
    pub(crate) launcher_keyboard: bool,
}
impl From<f32> for ToastInsets {
    fn from(bottom: f32) -> Self { Self { bottom, launcher_keyboard: false } }
}

pub(crate) fn toasts(
    app: &mut SteamApp,
    ctx: &egui::Context,
    bottom_inset: ToastInsets,
    toast_scale: f32,
    steam_skin: bool,
    notice_rect: Option<egui::Rect>,
) {
    let now = ctx.input(|i| i.time);
    if let Some(message) = crate::links::take_page_error(ctx) {
        tracing::warn!(error = %message, "Page link error");
        let localized = crate::builtin::library::format_generic_io_error(&message);
        app.toast(now, localized, "");
    }
    // A page link failure above may have added feedback. Only then can an
    // actually empty stack skip the policy read and remaining paint work.
    let Some(corner) = toast_corner_if_present(&app.toasts,
        crate::bigpicture::system::notif_rules::live_policy_corner) else { return; };
    let hide_chat_previews = app.prefs.hide_chat_previews;
    let t = app.prefs.theme.clone();
    let reduced = steam_skin && !app.toasts.is_empty()
        && crate::bigpicture::steam_skin_overlay::toast_reduced_motion(&mut app.bigpicture, &app.prefs);
    render_toasts(
        &mut app.toasts,
        ctx,
        &t,
        bottom_inset,
        toast_scale,
        steam_skin,
        reduced,
        hide_chat_previews,
        corner,
        now,
        notice_rect,
    );
}

fn toast_corner_if_present(toasts: &[crate::app::Toast],
    read: impl FnOnce() -> crate::bigpicture::system::notif_rules::ToastCorner)
    -> Option<crate::bigpicture::system::notif_rules::ToastCorner>
{
    (!toasts.is_empty()).then(read)
}

#[cfg(test)]
#[test]
fn w52_empty_toast_stack_skips_policy_lookup_until_feedback_exists() {
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let calls = std::cell::Cell::new(0);
    let read = || { calls.set(calls.get() + 1); ToastCorner::BottomLeft };
    let mut cards = Vec::new();
    for _ in 0..120 {
        assert_eq!(toast_corner_if_present(&cards, read), None);
    }
    assert_eq!(calls.get(), 0);
    // A synthetic feedback row (including one produced by a link error) must
    // still request the current corner before painting.
    cards.push(crate::app::Toast::feedback_for_test("Fixture", "", 10.0));
    assert_eq!(toast_corner_if_present(&cards, read), Some(ToastCorner::BottomLeft));
    assert_eq!(calls.get(), 1);
}

fn toast_top_inset_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("toast-avoid-bottom-controls", ctx.viewport_id()))
}

pub(crate) fn set_toast_top_inset(ctx: &egui::Context, inset: Option<f32>) {
    let key = toast_top_inset_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| match inset {
        Some(value) => { d.insert_temp(key, (pass, value)); }
        None => d.remove::<(u64, f32)>(key),
    });
}

pub(crate) fn toast_top_inset(ctx: &egui::Context) -> Option<f32> {
    let key = toast_top_inset_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, f32)>(key))
        .filter(|(at, value)| *at == pass && value.is_finite())
        .map(|(_, value)| value)
}

/// A short reason for a native shell action that was not accepted. The
/// calling consumer owns the current visit, capability and busy readback;
/// unknown supervision is not permission to issue lifecycle commands.
pub(crate) fn native_shell_action_reason(
    scope_current: bool, link: client::Link, requires_online: bool,
    requires_supervisor: bool, supervised: bool, busy: bool,
) -> Option<&'static str> {
    if !scope_current { Some(t!("Action no longer available")) }
    else if busy { Some(t!("Busy")) }
    else if requires_online && link!=client::Link::Online {
        Some(if matches!(link,client::Link::Reconnecting{..}) {t!("Reconnecting…")}else{t!("Steam offline")})
    } else if requires_supervisor && !supervised { Some(t!("Client supervisor unavailable")) }
    else { None }
}

#[cfg(test)]
#[test]
fn w14_native_shell_short_reasons_never_treat_missing_scope_as_permission() {
    use client::Link;
    assert!(native_shell_action_reason(false,Link::Online,false,false,false,false).is_some());
    assert!(native_shell_action_reason(true,Link::Online,false,true,false,false).is_some());
    assert!(native_shell_action_reason(true,Link::Online,false,false,true,true).is_some());
    assert!(native_shell_action_reason(true,Link::Offline,true,false,true,false).is_some());
    assert!(native_shell_action_reason(true,Link::Offline,false,false,false,false).is_none());
    assert!(native_shell_action_reason(true,Link::Online,true,true,true,false).is_none());
}

/// Ownership receipt for the chrome actually painted in this viewport and pass.
#[derive(Clone, Copy)]
struct SteamChromeFootprint {
    pass: u64,
    rect: egui::Rect,
    text_factor: f32,
    focused: Option<egui::Rect>,
    blocking_editor: bool,
}

fn steam_chrome_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("w12-steam-chrome-footprint", ctx.viewport_id()))
}

pub(crate) fn set_steam_chrome_footprint(
    ctx: &egui::Context,
    rect: egui::Rect,
    text_factor: f32,
    focused: Option<egui::Rect>,
    blocking_editor: bool,
) {
    let key = steam_chrome_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    let rect = rect.intersect(ctx.content_rect());
    ctx.data_mut(|d| {
        if rect.is_finite() && rect.is_positive() {
            d.insert_temp(key, SteamChromeFootprint {
                pass,
                rect,
                text_factor: text_factor.clamp(1.0, 1.5),
                focused: focused.filter(|r| r.is_finite() && r.is_positive()),
                blocking_editor,
            });
        } else {
            d.remove::<SteamChromeFootprint>(key);
        }
    });
}

fn steam_chrome_footprint(ctx: &egui::Context) -> Option<SteamChromeFootprint> {
    // Resolve the viewport key outside the Context read lock too: a queued
    // writer can otherwise block the nested read of the same lock.
    let key = steam_chrome_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<SteamChromeFootprint>(key))
        .filter(|stamp| stamp.pass == pass)
}

pub(crate) fn steam_footer_safe_rect(ctx: &egui::Context) -> Option<egui::Rect> {
    steam_chrome_footprint(ctx).map(|stamp| stamp.rect)
}

pub(crate) fn steam_notice_text_factor(ctx: &egui::Context) -> f32 {
    steam_chrome_footprint(ctx).map_or(1.0, |stamp| stamp.text_factor)
}

/// Same expiry and original age for ROOT and native consumers; expiry never
/// restarts when a banner is moved, clipped or no longer occluded.
pub(crate) fn steam_notice_elapsed_deadline(until: f64, now: f64) -> Option<u32> {
    let duration = crate::app::Toast::DURATION_MS;
    let start = until - f64::from(duration) / 1000.0;
    (until.is_finite() && now.is_finite() && start <= now && now < until)
        .then(|| (((now - start) * 1000.0) as u32).min(duration - 1))
}

pub(crate) fn steam_notice_elapsed_ms(toast: &crate::app::Toast, now: f64) -> Option<u32> {
    steam_notice_elapsed_deadline(toast.until, now)
}

pub(crate) fn coalesce_feedback(toasts: &mut Vec<crate::app::Toast>, now: f64) {
    // Prefer the first still-current deadline. Do not merge chat, downloads,
    // or inbox items merely because preview privacy renders the same text.
    let mut seen = std::collections::HashSet::new();
    let mut replay_seen = std::collections::HashSet::new();
    let mut shot_seen = std::collections::HashSet::new();
    toasts.retain(|toast| {
        if !(toast.until.is_finite() && toast.until > now) {
            return false;
        }
        if let Some(key) = toast.replay_feedback_key() {
            // Match the verified receipt, never localized text or duration.
            replay_seen.insert(key)
        } else if let Some(key) = toast.screenshot_feedback_key() {
            shot_seen.insert(key)
        } else if toast.is_admitted_named_screenshot() {
            // The local writer's actual named receipt was already admitted
            // once by the receipt log; no guessed ID or localized-text merge.
            true
        } else {
            !toast.is_feedback() || seen.insert((toast.is_screenshot(), toast.title.clone(), toast.body.clone()))
        }
    });
}

/// The requested corner never changes with the page. The current header
/// receipt (or a protected page's existing header hint) sets the top floor.
fn notice_header_inset(viewport: Rect, header: Option<Rect>, hint: Option<f32>, gap: f32) -> Option<f32> {
    header.filter(|r| r.is_finite() && r.is_positive()).map(|r| r.intersect(viewport))
        .filter(|r| r.is_finite() && r.is_positive())
        .map(|r| (r.bottom() - viewport.top() + gap).max(4.0))
        .or_else(|| hint.filter(|n| n.is_finite() && *n >= 0.0))
}

fn notice_in_requested_half(viewport: Rect, rect: Rect, side: egui::Align) -> bool {
    match side {
        egui::Align::Min => rect.center().y < viewport.center().y,
        egui::Align::Max => rect.center().y > viewport.center().y,
        egui::Align::Center => true,
    }
}

fn protected_notice_slot(
    viewport: egui::Rect,
    lower: f32,
    leading_floor: f32,
    preferred: egui::Rect,
    blocked: &[egui::Rect],
    gap: f32,
    required_side: Option<egui::Align>,
) -> Option<egui::Rect> {
    use egui::{Rect, pos2};
    let safe = Rect::from_min_max(pos2(viewport.left() + 4.0, leading_floor),
        pos2(viewport.right() - 4.0, lower));
    if !safe.is_finite() || !safe.is_positive() || !preferred.is_finite()
        || !preferred.is_positive() || !gap.is_finite() || gap < 0.0
        || preferred.width() > safe.width() || preferred.height() > safe.height() {
        return None;
    }
    let pin = |x: f32, y: f32| Rect::from_min_size(pos2(
        x.clamp(safe.left(), (safe.right() - preferred.width()).max(safe.left())),
        y.clamp(safe.top(), (safe.bottom() - preferred.height()).max(safe.top())),
    ), preferred.size());
    let first = pin(preferred.left(), preferred.top());
    let blocked: Vec<_> = blocked.iter().copied().filter(|r| r.is_finite() && r.is_positive())
        .map(|r| r.expand(gap)).filter(|r| r.intersects(safe)).collect();
    let clear = |r: Rect| required_side.is_none_or(|side| notice_in_requested_half(viewport, r, side))
        && blocked.iter().all(|b| !r.shrink(0.01).intersects(*b));
    if clear(first) { return Some(first); }
    // Split the usable bounds at the actual obstacles. The closest clear
    // position can require both axes, not just moving out of one row.
    let mut xs = vec![first.left(), safe.left(), safe.right() - preferred.width()];
    let mut ys = vec![first.top(), safe.top(), safe.bottom() - preferred.height()];
    // The requested half adds a valid search boundary, not a smaller clip or
    // an artificial obstacle. The complete card may cross the midpoint.
    let mid = viewport.center().y - preferred.height() * 0.5;
    match required_side {
        Some(egui::Align::Min) => ys.push(pin(first.left(), mid - 0.02).top()),
        Some(egui::Align::Max) => ys.push(pin(first.left(), mid + 0.02).top()),
        _ => {}
    }
    for r in &blocked {
        xs.extend([pin(r.left() - preferred.width(), first.top()).left(), pin(r.right(), first.top()).left()]);
        ys.extend([pin(first.left(), r.top() - preferred.height()).top(), pin(first.left(), r.bottom()).top()]);
    }
    xs.sort_by(f32::total_cmp); xs.dedup();
    ys.sort_by(f32::total_cmp); ys.dedup();
    let dx = |x: f32| (x - first.left()).powi(2);
    let dy = |y: f32| (y - first.top()).powi(2);
    xs.sort_by(|a,b| dx(*a).total_cmp(&dx(*b)));
    ys.sort_by(|a,b| dy(*a).total_cmp(&dy(*b)));
    let mut best = None;
    let mut distance = f32::INFINITY;
    for x in xs {
        let x_distance = dx(x);
        if x_distance >= distance { break; }
        for &y in &ys {
            let d = x_distance + dy(y);
            if d >= distance { break; }
            let r = pin(x, y);
            if clear(r) {
                distance = d;
                best = Some(r);
                break;
            }
        }
    }
    best
}

/// ROOT and shell publish/use a same-viewport, same-frame rectangle only.
fn level_hud_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("toast-level-hud", ctx.viewport_id()))
}

pub(crate) fn set_level_hud_exclusion(ctx: &egui::Context, rect: Option<egui::Rect>) {
    let pass = ctx.cumulative_pass_nr();
    let key = level_hud_key(ctx);
    ctx.data_mut(|d| match rect {
        Some(r) => { d.insert_temp(key, (pass, r)); }
        None => d.remove::<(u64, egui::Rect)>(key),
    });
}

pub(crate) fn level_hud_exclusion(ctx: &egui::Context) -> Option<egui::Rect> {
    let key = level_hud_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, egui::Rect)>(key))
        .filter(|(at, rect)| *at == pass && rect.is_finite() && rect.is_positive())
        .map(|(_, rect)| rect)
}

fn avoid_level_hud(
    viewport: egui::Rect, preferred: egui::Rect, hud: egui::Rect, gap: f32,
) -> Option<egui::Rect> {
    use egui::{Rect, pos2};
    let blocked = hud.expand(gap);
    if !preferred.intersects(blocked) { return None; }
    let limit = viewport.shrink(4.0);
    if !limit.is_positive() { return None; }
    let scale_safe = vec2(preferred.width().min(limit.width()), preferred.height().min(limit.height()));
    let pin = |x: f32, y: f32| pos2(x.clamp(limit.left(), (limit.right() - scale_safe.x).max(limit.left())),
        y.clamp(limit.top(), (limit.bottom() - scale_safe.y).max(limit.top())));
    let fitted = [
        pin(blocked.left() - scale_safe.x, preferred.top()),
        pin(blocked.right(), preferred.top()),
        pin(preferred.left(), blocked.top() - scale_safe.y),
        pin(preferred.left(), blocked.bottom()),
    ].into_iter().map(|at| Rect::from_min_size(at, scale_safe))
        .filter(|r| !r.shrink(0.01).intersects(blocked))
        .min_by(|a,b| a.min.distance_sq(preferred.min).total_cmp(&b.min.distance_sq(preferred.min)));
    if fitted.is_some() { return fitted; }
    // No complete slot: clip oldest/long rows at the edge of the largest
    // clear band, not on top of the live hardware readback.
    let above = (blocked.top() - limit.top()).max(0.0);
    let below = (limit.bottom() - blocked.bottom()).max(0.0);
    let (y, available) = if above >= below { (limit.top(), above) } else { (blocked.bottom(), below) };
    let x = pin(preferred.left(), y).x;
    Some(Rect::from_min_size(pos2(x, y), vec2(scale_safe.x, available.min(scale_safe.y))))
}

// A shortened clear band is evidence of available room, not permission to
// paint a partially clipped card. The caller can try a shorter whole prefix.
fn full_hud_notice_slot(viewport: Rect, preferred: Rect, hud: Rect, gap: f32) -> Option<Rect> {
    let slot = avoid_level_hud(viewport, preferred, hud, gap).unwrap_or(preferred);
    (slot.is_positive() && viewport.contains_rect(slot)
        && slot.width() + 0.01 >= preferred.width()
        && slot.height() + 0.01 >= preferred.height()
        && !slot.shrink(0.01).intersects(hud.expand(gap))).then_some(slot)
}

fn corner_hud_notice_slot(
    viewport: Rect, lower: f32, floor: f32, preferred: Rect, hud: Rect, gap: f32, side: egui::Align,
) -> Option<Rect> {
    let limit = Rect::from_min_max(egui::pos2(viewport.left(), floor), egui::pos2(viewport.right(), lower));
    if limit.contains_rect(preferred) && !preferred.intersects(hud.expand(gap)) {
        return Some(preferred);
    }
    let fit = |side| protected_notice_slot(viewport, lower, floor, preferred, &[hud], gap, side);
    fit(Some(side)).or_else(|| fit(None))
        .or_else(|| full_hud_notice_slot(limit, preferred, hud, gap))
}

#[derive(Clone, Copy, Debug)]
struct ToastVisuals {
    scale: f32,
    width: f32,
    anchor: Align2,
    anchor_offset: egui::Vec2,
    margin: Margin,
    title_size: f32,
    body_size: f32,
    bar_inset_x: f32,
    bar_width: f32,
    bar_inset_y: f32,
    bar_radius: u8,
    card_gap: f32,
    fill: egui::Color32,
    border: egui::Color32,
    text: egui::Color32,
    text_dim: egui::Color32,
    accent: egui::Color32,
    corner_radius: egui::CornerRadius,
}

impl ToastVisuals {
    fn compute(
        t: &Theme,
        viewport_width: f32,
        bottom_inset: f32,
        toast_scale: f32,
        steam_skin: bool,
        corner: crate::bigpicture::system::notif_rules::ToastCorner,
        top_inset: Option<f32>,
    ) -> Self {
        use crate::bigpicture::system::notif_rules::ToastCorner;
        let ts = toast_scale.clamp(1.0, 2.2);
        // Frame margins and stroke are outside set_width(); include both in
        // the actual viewport budget rather than allowing a narrow overflow.
        let outer_padding = (22.0 * ts).round() + (16.0 * ts).round() + 4.0;
        let max_w = (viewport_width - 40.0 * ts - outer_padding).max(1.0);
        let width = (320.0 * ts).min(max_w);
        let top = top_inset.filter(|n| steam_skin && n.is_finite() && *n >= 0.0)
            .unwrap_or(48.0 * ts);
        let (anchor, x_off, y_off) = match corner {
            ToastCorner::BottomRight => (Align2::RIGHT_BOTTOM, -20.0 * ts, -(48.0 * ts).max(bottom_inset)),
            ToastCorner::TopRight => (Align2::RIGHT_TOP, -20.0 * ts, top),
            ToastCorner::TopLeft => (Align2::LEFT_TOP, 20.0 * ts, top),
            ToastCorner::BottomLeft => (Align2::LEFT_BOTTOM, 20.0 * ts, -(48.0 * ts).max(bottom_inset)),
        };
        let margin = Margin {
            left: (22.0 * ts).round().clamp(1.0, 120.0) as i8,
            right: (16.0 * ts).round().clamp(1.0, 120.0) as i8,
            top: (12.0 * ts).round().clamp(1.0, 120.0) as i8,
            bottom: (12.0 * ts).round().clamp(1.0, 120.0) as i8,
        };
        let (fill, border, text, text_dim, accent, corner_radius) = if steam_skin {
            use crate::bigpicture::steam_skin::SpPalette;
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::GREYNEUTRAL_12,
                SpPalette::BLUE_8,
                egui::CornerRadius::same((4.0 * ts).round().clamp(1.0, 32.0) as u8),
            )
        } else {
            (t.raised, t.border, t.text, t.text_dim, t.accent, t.corner())
        };
        Self {
            scale: ts,
            width,
            anchor,
            anchor_offset: vec2(x_off, y_off),
            margin,
            title_size: 15.5 * ts,
            body_size: 14.0 * ts,
            bar_inset_x: 9.0 * ts,
            bar_width: (3.0 * ts).max(2.0),
            bar_inset_y: 10.0 * ts,
            bar_radius: (2.0 * ts).round().clamp(1.0, 16.0) as u8,
            card_gap: 8.0 * ts,
            fill,
            border,
            text,
            text_dim,
            accent,
            corner_radius,
        }
    }
}

/// The oldest hidden preview cannot affect the four cards actually painted.
fn painted_keyboard_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("w15-osk-painted-rect", ctx.viewport_id()))
}

/// Register only a region already painted by the active keyboard owner.
/// Multiple pieces (for example the web preview and key panel) share a pass.
pub(crate) fn reserve_keyboard_rect(ctx: &egui::Context, rect: Rect) {
    let rect = rect.intersect(ctx.content_rect());
    if !rect.is_finite() || !rect.is_positive() {
        return;
    }
    let pass = ctx.cumulative_pass_nr();
    let key = painted_keyboard_key(ctx);
    ctx.data_mut(|data| {
        let combined = data.get_temp::<(u64, Rect)>(key)
            .filter(|(stamp, _)| *stamp == pass)
            .map_or(rect, |(_, previous)| previous.union(rect));
        data.insert_temp(key, (pass, combined));
    });
}

/// The clipped keyboard region actually drawn in this viewport and pass.
/// Consumers must read this after the keyboard paint; absence is not an estimate.
pub(crate) fn painted_keyboard_rect(ctx: &egui::Context) -> Option<Rect> {
    let key = painted_keyboard_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|data| data.get_temp::<(u64, Rect)>(key))
        .filter(|(stamp, _)| *stamp == pass)
        .map(|(_, rect)| rect)
}

/// Actual paint only. Viewport and both frame/pass counters isolate surfaces
/// within their lifetime; the input hook also retires recreated viewport IDs.
#[derive(Clone, Copy)]
struct ToastPaintFootprint {
    frame: u64,
    pass: u64,
    rect: Rect,
}

#[derive(Clone)]
struct ToastStorageCapacity {
    frame: u64,
    pass: u64,
    rects: Vec<Rect>,
}

#[derive(Clone)]
struct ToastFormFootprint {
    frame: u64,
    pass: u64,
    first: Option<Rect>,
    switches: Vec<Rect>,
}

fn notice_header_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("launcher-notice-header", viewport))
}

fn notice_form_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("launcher-notice-form", viewport))
}

fn settings_target_notice_key(viewport: egui::ViewportId, popup: bool) -> egui::Id {
    egui::Id::unique(("w52-protected-settings-target", viewport, popup))
}

/// Display-only keyboard Settings witnesses. Never publish these as the
/// live OSK receipt (which owns input and can alter the available body).
#[derive(Clone, Copy, Debug, Hash)]
pub(crate) enum KeyboardNoticeRegion {
    PreviewKeys, PreviewBack, PreviewSample, Dropdown,
}
impl KeyboardNoticeRegion {
    const ALL: [Self; 4] = [Self::PreviewKeys, Self::PreviewBack, Self::PreviewSample, Self::Dropdown];
    fn key(self, viewport: egui::ViewportId) -> egui::Id {
        egui::Id::unique(("w52-keyboard-notice-region", viewport, self))
    }
}

pub(crate) fn set_keyboard_notice_region(ctx: &egui::Context, region: KeyboardNoticeRegion, rect: Option<Rect>) {
    let key = region.key(ctx.viewport_id());
    // Replace current paint, never union with a previous layout in this pass.
    ctx.data_mut(|data| data.remove::<ToastPaintFootprint>(key));
    if let Some(rect) = rect.filter(|r| !ctx.will_discard() && r.is_finite() && r.is_positive()) {
        reserve_toast_paint_rect(ctx, key, rect);
    }
}

pub(crate) fn painted_keyboard_notice_regions(ctx: &egui::Context) -> [Option<Rect>; 4] {
    let viewport = ctx.viewport_id();
    KeyboardNoticeRegion::ALL.map(|region| current_toast_paint_rect(ctx, region.key(viewport)))
}

fn storage_capacity_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("w52-protected-storage-capacity", viewport))
}

fn qam_panel_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("w50-painted-qam-panel", viewport))
}

fn left_drawer_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("m29l-painted-left-drawer", viewport))
}

fn controller_notice_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("w50-protected-controller-row", viewport))
}

/// The read-only Desktop/Gamepad selector is one small band. Keep its
/// actual visible union separate from shoulders, overview help/gear and
/// the much larger lower mapping-row witness.
fn controller_view_tabs_notice_key(viewport:egui::ViewportId)->egui::Id {
    egui::Id::unique(("w52-protected-controller-view-tabs",viewport))
}

/// One desktop source label and its two independent hit targets. Keep the
/// gaps free and do not infer a footprint from tab selection or focus.
#[derive(Clone, Copy, Debug, Hash)]
pub(crate) enum ControllerViewEmpty {
    Status,
    Back,
    Browse,
}

impl ControllerViewEmpty {
    const ALL: [Self; 3] = [Self::Status, Self::Back, Self::Browse];

    fn key(self, viewport: egui::ViewportId) -> egui::Id {
        egui::Id::unique(("w52-protected-controller-view-empty", viewport, self))
    }
}

/// The actual help button, either painted shoulder hint, Browse arrow and
/// overview device gear are independent. Their intervening gaps are free.
#[derive(Clone, Copy, Debug, Hash)]
pub(crate) enum ControllerNoticeTop {
    Help,
    LeftShoulder,
    RightShoulder,
    BrowseArrow,
    DeviceGear,
}

impl ControllerNoticeTop {
    const ALL: [Self; 5] = [Self::Help, Self::LeftShoulder, Self::RightShoulder, Self::BrowseArrow, Self::DeviceGear];
}

fn controller_top_notice_key(viewport: egui::ViewportId, control: ControllerNoticeTop) -> egui::Id {
    egui::Id::unique(("w52-protected-controller-top", viewport, control))
}

/// egui may remove a dead non-root viewport and later reuse its ID, resetting
/// both counters while the Context's typed data survives. Retire only the
/// incoming viewport's receipts at the actual start of every pass (including
/// discarded paint passes), before that viewport can consume any old geometry.
struct ToastPaintLifecycle;

impl egui::plugin::Plugin for ToastPaintLifecycle {
    fn debug_name(&self) -> &'static str {
        "toast-paint-footprints"
    }

    fn input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let qam = qam_panel_key(input.viewport_id);
        let controller = controller_notice_key(input.viewport_id);
        let controller_view_tabs=controller_view_tabs_notice_key(input.viewport_id);
        let controller_view_empty = ControllerViewEmpty::ALL.map(|control| control.key(input.viewport_id));
        let controller_top = ControllerNoticeTop::ALL.map(|control| controller_top_notice_key(input.viewport_id, control));
        let storage = storage_capacity_key(input.viewport_id);
        let header = notice_header_key(input.viewport_id);
        let form = notice_form_key(input.viewport_id);
        let settings_targets = [false, true].map(|popup| settings_target_notice_key(input.viewport_id, popup));
        let keyboard_regions = KeyboardNoticeRegion::ALL.map(|region| region.key(input.viewport_id));
        ctx.data_mut(|data| {
            data.remove::<ToastPaintFootprint>(qam);
            data.remove::<ToastPaintFootprint>(left_drawer_key(input.viewport_id));
            data.remove::<ToastPaintFootprint>(controller);
            data.remove::<ToastPaintFootprint>(controller_view_tabs);
            for key in controller_view_empty { data.remove::<ToastPaintFootprint>(key); }
            for key in controller_top { data.remove::<ToastPaintFootprint>(key); }
            data.remove::<ToastStorageCapacity>(storage);
            data.remove::<ToastPaintFootprint>(header);
            data.remove::<ToastFormFootprint>(form);
            for key in settings_targets { data.remove::<ToastPaintFootprint>(key); }
            for key in keyboard_regions { data.remove::<ToastPaintFootprint>(key); }
        });
    }
}

fn reserve_toast_paint_rect(ctx: &egui::Context, key: egui::Id, rect: Rect) {
    if !rect.is_finite() || !rect.is_positive() { return; }
    let rect = rect.intersect(ctx.content_rect());
    if !rect.is_finite() || !rect.is_positive() { return; }
    record_toast_paint_rect(ctx, key, rect);
}

// The settings row producer can also attest that its current logical target
// has no visible pixels. That must supersede the un-clipped footer fallback.
fn record_toast_paint_rect(ctx: &egui::Context, key: egui::Id, rect: Rect) {
    // Register before the first publication. begin_pass takes a fresh plugin
    // snapshot, so even the next layout pass of this frame retires this receipt.
    if ctx.plugin_opt::<ToastPaintLifecycle>().is_none() {
        ctx.add_plugin(ToastPaintLifecycle);
    }
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let rect = d.get_temp::<ToastPaintFootprint>(key)
            .filter(|previous| previous.frame == frame && previous.pass == pass)
            .map_or(rect, |previous| previous.rect.union(rect));
        d.insert_temp(key, ToastPaintFootprint { frame, pass, rect });
    });
}

fn current_toast_paint_rect(ctx: &egui::Context, key: egui::Id) -> Option<Rect> {
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<ToastPaintFootprint>(key))
        .filter(|stamp| stamp.frame == frame && stamp.pass == pass)
        .map(|stamp| stamp.rect)
}

/// Only the actual clipped launcher chrome painter publishes this receipt.
pub(crate) fn set_launcher_notice_header(ctx: &egui::Context, rect: Rect) {
    reserve_toast_paint_rect(ctx, notice_header_key(ctx.viewport_id()), rect);
}

fn painted_launcher_notice_header(ctx: &egui::Context) -> Option<Rect> {
    current_toast_paint_rect(ctx, notice_header_key(ctx.viewport_id()))
}

/// Geometry only: first real visible card and individually painted switches.
/// No focus/item registration, action or policy changes.
pub(crate) fn protect_visible_form_field(ctx: &egui::Context, first: Option<Rect>, switch: Option<Rect>) {
    let viewport = ctx.content_rect();
    let clipped = |r: Rect| {
        if !r.is_finite() { return None; }
        let r = r.intersect(viewport);
        (r.is_finite() && r.is_positive()).then_some(r)
    };
    let first = first.and_then(clipped);
    let switch = switch.and_then(clipped);
    if first.is_none() && switch.is_none() { return; }
    if ctx.plugin_opt::<ToastPaintLifecycle>().is_none() {
        ctx.add_plugin(ToastPaintLifecycle);
    }
    let key = notice_form_key(ctx.viewport_id());
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let mut stamp = d.get_temp::<ToastFormFootprint>(key)
            .filter(|old| old.frame == frame && old.pass == pass)
            .unwrap_or(ToastFormFootprint { frame, pass, first: None, switches: Vec::new() });
        if stamp.first.is_none() { stamp.first = first; }
        if let Some(rect) = switch.filter(|r| !stamp.switches.contains(r)) {
            // Visible tracks only; if pathological geometry produces an
            // excess, conservatively protect their union in the last slot.
            if stamp.switches.len() < 32 {
                stamp.switches.push(rect);
            } else if let Some(last) = stamp.switches.last_mut() {
                *last = last.union(rect);
            }
        }
        d.insert_temp(key, stamp);
    });
}

fn painted_notice_form(ctx: &egui::Context) -> Option<ToastFormFootprint> {
    let key = notice_form_key(ctx.viewport_id());
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<ToastFormFootprint>(key))
        .filter(|stamp| stamp.frame == frame && stamp.pass == pass)
}

/// The settings painter supplies only the actual clipped current target. A
/// popup supersedes background form focus; its true paint bounds also protect
/// the current controls and Cancel even though they use a separate Focus.
pub(crate) fn protect_visible_settings_target(ctx: &egui::Context, clipped: Rect) {
    let clipped = if clipped.is_finite() { clipped.intersect(ctx.content_rect()) } else { Rect::NOTHING };
    let visible = if clipped.is_finite() && clipped.is_positive() { clipped } else { Rect::NOTHING };
    record_toast_paint_rect(ctx, settings_target_notice_key(ctx.viewport_id(), false), visible);
}

pub(crate) fn protect_visible_settings_popup(ctx: &egui::Context, clipped: Rect) {
    reserve_toast_paint_rect(ctx, settings_target_notice_key(ctx.viewport_id(), true), clipped);
}

fn painted_settings_notice_target(ctx: &egui::Context, popup: bool) -> Option<Rect> {
    current_toast_paint_rect(ctx, settings_target_notice_key(ctx.viewport_id(), popup))
}

pub(crate) fn reserve_qam_panel_rect(ctx: &egui::Context, rect: Rect) {
    reserve_toast_paint_rect(ctx, qam_panel_key(ctx.viewport_id()), rect);
}

pub(crate) fn painted_qam_panel_rect(ctx: &egui::Context) -> Option<Rect> {
    current_toast_paint_rect(ctx, qam_panel_key(ctx.viewport_id()))
}

/// Geometry only, from the drawer's actual clipped paint in this pass.
pub(crate) fn reserve_left_drawer_rect(ctx: &egui::Context, rect: Rect) {
    reserve_toast_paint_rect(ctx, left_drawer_key(ctx.viewport_id()), rect);
}

pub(crate) fn painted_left_drawer_rect(ctx: &egui::Context) -> Option<Rect> {
    current_toast_paint_rect(ctx, left_drawer_key(ctx.viewport_id()))
}

/// Called by the actual visible controller row painter, including unavailable
/// rows which must not fabricate a focus response merely to avoid a notice.
pub(crate) fn protect_visible_controller_row(ctx: &egui::Context, clipped: egui::Rect) {
    reserve_toast_paint_rect(ctx, controller_notice_key(ctx.viewport_id()), clipped);
}

pub(crate) fn painted_controller_notice_row(ctx: &egui::Context) -> Option<Rect> {
    current_toast_paint_rect(ctx, controller_notice_key(ctx.viewport_id()))
}

/// Geometry from each actually painted/registered visible View selector.
/// Uses the existing per-viewport/per-frame/per-pass union and retirement;
/// a selection/focus bit is neither required nor sufficient.
pub(crate) fn protect_visible_controller_view_tabs(ctx:&egui::Context,clipped:Rect) {
    reserve_toast_paint_rect(ctx,controller_view_tabs_notice_key(ctx.viewport_id()),clipped);
}

pub(crate) fn painted_controller_view_tabs(ctx:&egui::Context)->Option<Rect> {
    current_toast_paint_rect(ctx,controller_view_tabs_notice_key(ctx.viewport_id()))
}

pub(crate) fn protect_visible_controller_view_empty(
    ctx: &egui::Context, control: ControllerViewEmpty, clipped: Rect,
) {
    reserve_toast_paint_rect(ctx, control.key(ctx.viewport_id()), clipped);
}

pub(crate) fn painted_controller_view_empty(ctx: &egui::Context) -> [Option<Rect>; 3] {
    ControllerViewEmpty::ALL.map(|control| current_toast_paint_rect(ctx, control.key(ctx.viewport_id())))
}

pub(crate) fn protect_visible_controller_top(ctx: &egui::Context, control: ControllerNoticeTop, clipped: Rect) {
    reserve_toast_paint_rect(ctx, controller_top_notice_key(ctx.viewport_id(), control), clipped);
}

pub(crate) fn painted_controller_notice_top(ctx: &egui::Context) -> [Option<Rect>; 5] {
    let viewport = ctx.viewport_id();
    ControllerNoticeTop::ALL.map(|control| current_toast_paint_rect(ctx, controller_top_notice_key(viewport, control)))
}

// Ordinary Launcher Library only. ROOT's frame/pass counters cannot be reused
// by a reopened child viewport. A fresh paint replaces (never unions) the two
// badges, including an entirely hidden rail.
type LibraryShoulders = (u64, u64, [Option<Rect>; 2]);

pub(crate) fn publish_library_shoulders(ctx: &egui::Context, mut shoulders: [Option<Rect>; 2]) {
    if ctx.viewport_id() != egui::ViewportId::ROOT { return; }
    let viewport = ctx.content_rect();
    shoulders = shoulders.map(|r| r.map(|r| r.intersect(viewport))
        .filter(|r| r.is_finite() && r.is_positive()));
    let stamp = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr(), shoulders);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("library-shoulder-paint"), stamp));
}

pub(crate) fn painted_library_shoulders(ctx: &egui::Context) -> [Option<Rect>; 2] {
    if ctx.viewport_id() != egui::ViewportId::ROOT { return [None; 2]; }
    let (frame, pass) = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
    ctx.data(|d| d.get_temp::<LibraryShoulders>(egui::Id::unique("library-shoulder-paint")))
        .filter(|r| (r.0, r.1) == (frame, pass)).map_or([None; 2], |r| r.2)
}

/// Remove only y intervals that meet this column's actual horizontal entry
/// sweep. Prefer the configured edge if the entire stack fits; otherwise keep
/// the largest contiguous band for the existing complete-prefix policy.
pub(crate) fn clear_library_toast_column(
    column: Rect, corner: Align2, dx: f32, gap: f32, wanted: f32,
    controls: impl Iterator<Item = Rect>,
) -> Rect {
    let sweep = column.union(column.translate(vec2(dx, 0.0)));
    let mut cuts: Vec<_> = controls.map(|r| r.expand(gap).intersect(sweep))
        .filter(|r| r.is_positive()).collect();
    if cuts.is_empty() { return column; }
    cuts.sort_by(|a, b| a.top().total_cmp(&b.top()));
    let mut lo = column.top();
    let mut best = (lo, lo);
    let mut best_fit = false;
    let top = corner.y() == egui::Align::Min;
    let mut consider = |lo: f32, hi: f32| {
        if hi <= lo { return; }
        let fits = hi - lo >= wanted;
        if (fits && !best_fit) || (fits == best_fit && if fits {
            if top { lo < best.0 || best.0 == best.1 } else { hi > best.1 }
        } else {
            hi - lo > best.1 - best.0 || (!top && hi - lo == best.1 - best.0)
        }) {
            best = (lo, hi);
            best_fit = fits;
        }
    };
    for cut in cuts {
        consider(lo, cut.top());
        lo = lo.max(cut.bottom());
    }
    consider(lo, column.bottom());
    Rect::from_min_max(egui::pos2(column.left(), best.0), egui::pos2(column.right(), best.1))
}

/// A single ROOT System switch, registered only by its actual clipped paint.
/// ROOT cannot be recreated as a child viewport; the existing frame/pass
/// stamp retires this receipt whenever the row is not painted again.
pub(crate) fn protect_visible_clock_toggle(ctx: &egui::Context, clipped: Rect) {
    if ctx.viewport_id() == egui::ViewportId::ROOT {
        reserve_toast_paint_rect(ctx, egui::Id::unique("w52-protected-clock-toggle"), clipped);
    }
}

pub(crate) fn painted_clock_toggle(ctx: &egui::Context) -> Option<Rect> {
    if ctx.viewport_id() != egui::ViewportId::ROOT { return None; }
    current_toast_paint_rect(ctx, egui::Id::unique("w52-protected-clock-toggle"))
}

#[test]
fn w52_clock_toggle_avoidance_uses_existing_notice_solver() {
    let viewport = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1920.0, 1080.0));
    let preferred = Rect::from_min_max(egui::pos2(1134.0, 854.0), egui::pos2(1878.0, 950.0));
    let visible = Rect::from_min_max(egui::pos2(1791.0, 877.0), egui::pos2(1845.0, 910.0));
    let clear = protected_notice_slot(viewport, 994.0, 452.0, preferred, &[visible], 8.0, None)
        .expect("visible clock toggle has a clear notice slot");
    assert_eq!(clear.size(), preferred.size());
    assert!(!clear.shrink(0.01).intersects(visible.expand(8.0)));
    assert!(viewport.contains_rect(clear) && clear.bottom() <= 994.0);
    assert_eq!(protected_notice_slot(viewport, 994.0, 452.0, preferred, &[], 8.0, None), Some(preferred));
}

/// Actual clipped, nonempty amount ink from the shared storage row painter.
pub(crate) fn protect_visible_storage_capacity(ctx: &egui::Context, rect: Rect) {
    if !rect.is_finite() || !rect.is_positive() { return; }
    let rect = rect.intersect(ctx.content_rect());
    if !rect.is_finite() || !rect.is_positive() { return; }
    if ctx.plugin_opt::<ToastPaintLifecycle>().is_none() {
        ctx.add_plugin(ToastPaintLifecycle);
    }
    let key = storage_capacity_key(ctx.viewport_id());
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let mut stamp = d.get_temp::<ToastStorageCapacity>(key)
            .filter(|old| old.frame == frame && old.pass == pass)
            .unwrap_or(ToastStorageCapacity { frame, pass, rects: Vec::new() });
        if !stamp.rects.contains(&rect) {
            stamp.rects.push(rect);
            d.insert_temp(key, stamp);
        }
    });
}

pub(crate) fn painted_storage_capacity_rects(ctx: &egui::Context) -> Vec<Rect> {
    let key = storage_capacity_key(ctx.viewport_id());
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<ToastStorageCapacity>(key))
        .filter(|stamp| stamp.frame == frame && stamp.pass == pass)
        .map_or_else(Vec::new, |stamp| stamp.rects)
}

pub(crate) fn qam_notice_left_region(viewport: Rect, panel: Rect, gap: f32) -> Option<Rect> {
    if !viewport.is_finite() || !viewport.is_positive() || !panel.is_finite()
        || !panel.is_positive() || !gap.is_finite() || gap < 0.0 { return None; }
    let panel = panel.intersect(viewport);
    if !panel.is_positive() { return None; }
    let free = Rect::from_min_max(viewport.min,
        egui::pos2((panel.left() - gap).min(viewport.right()), viewport.bottom()));
    free.is_positive().then_some(free)
}

fn keyboard_notice_bounds(viewport: Rect, keyboard: Option<Rect>) -> (f32, f32) {
    let (mut top, mut bottom) = (viewport.top(), viewport.bottom());
    if let Some(keyboard) = keyboard {
        // A dock is edge-anchored during its whole visible animation. A
        // centered/custom region is handled by the normal collision search.
        if keyboard.top() <= viewport.top() + 1.0 {
            top = keyboard.bottom() + 8.0;
        }
        if keyboard.bottom() >= viewport.bottom() - 1.0 {
            bottom = keyboard.top() - 8.0;
        }
    }
    (top, bottom)
}

#[test]
fn w15_keyboard_regions_are_pass_local_and_reserve_either_dock() {
    use egui::pos2;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
    let top = Rect::from_min_max(pos2(40.0, -5.0), pos2(900.0, 165.0));
    let band = Rect::from_min_max(pos2(40.0, 165.0), pos2(900.0, 220.0));
    let bottom = Rect::from_min_max(pos2(40.0, 370.0), view.max);
    let mut run = |time, mut f: Option<&mut dyn FnMut(&egui::Context)>| {
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(view),
                time: Some(time),
                ..Default::default()
            },
            |ui| {
                if let Some(f) = f.as_deref_mut() {
                    f(ui.ctx());
                }
            },
        );
        textures.finish(&mut out);
    };
    run(1.0, Some(&mut |ctx| {
        reserve_keyboard_rect(ctx, top);
        reserve_keyboard_rect(ctx, band);
        let live = painted_keyboard_rect(ctx).unwrap();
        assert_eq!(live, top.intersect(view).union(band));
        assert_eq!(keyboard_notice_bounds(view, Some(live)), (228.0, 540.0));
    }));
    run(2.0, Some(&mut |ctx| {
        assert_eq!(painted_keyboard_rect(ctx), None);
        reserve_keyboard_rect(ctx, bottom);
        assert_eq!(keyboard_notice_bounds(view, painted_keyboard_rect(ctx)), (0.0, 362.0));
    }));
}

#[test]
fn w50_m4_shell_context_footprints_read_only_current_pass() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let other = egui::Context::default();
    let view = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(960.0, 540.0));
    let footer = Rect::from_min_max(egui::pos2(0.0, 480.0), view.max);
    let focus = Rect::from_min_max(egui::pos2(10.0, 400.0), egui::pos2(70.0, 440.0));
    let top = Rect::from_min_max(egui::pos2(40.0, -5.0), egui::pos2(900.0, 160.0));
    let band = Rect::from_min_max(egui::pos2(40.0, 160.0), egui::pos2(900.0, 200.0));
    let mut out = ctx.run_ui(egui::RawInput {
        screen_rect: Some(view), time: Some(1.0), ..Default::default()
    }, |ui| {
        let ctx = ui.ctx();
        assert!(steam_chrome_footprint(ctx).is_none());
        assert!(painted_keyboard_rect(ctx).is_none());
        set_steam_chrome_footprint(ctx, footer, 1.42, Some(focus), true);
        let stamp = steam_chrome_footprint(ctx).unwrap();
        assert_eq!(stamp.pass, ctx.cumulative_pass_nr());
        assert_eq!(stamp.rect, footer.intersect(ctx.content_rect()));
        assert_eq!(stamp.focused, Some(focus));
        assert!(stamp.blocking_editor);
        assert_eq!(steam_footer_safe_rect(ctx), Some(stamp.rect));
        assert_eq!(steam_notice_text_factor(ctx), 1.42);
        reserve_keyboard_rect(ctx, top);
        reserve_keyboard_rect(ctx, band);
        assert_eq!(painted_keyboard_rect(ctx),
            Some(top.intersect(ctx.content_rect()).union(band.intersect(ctx.content_rect()))));
        assert!(steam_chrome_footprint(&other).is_none());
        assert!(painted_keyboard_rect(&other).is_none());
        set_steam_chrome_footprint(ctx, Rect::NOTHING, 1.0, None, false);
        assert!(steam_chrome_footprint(ctx).is_none());
        assert_eq!(steam_notice_text_factor(ctx), 1.0);
        // Leave a valid old stamp to prove that a new pass does not revive it.
        set_steam_chrome_footprint(ctx, footer, 1.42, Some(focus), true);
    });
    textures.finish(&mut out);
    let mut out = ctx.run_ui(egui::RawInput {
        screen_rect: Some(view), time: Some(2.0), ..Default::default()
    }, |ui| {
        let ctx = ui.ctx();
        assert!(steam_footer_safe_rect(ctx).is_none());
        assert!(painted_keyboard_rect(ctx).is_none());
        assert_eq!(steam_notice_text_factor(ctx), 1.0);
    });
    textures.finish(&mut out);
}

fn toast_expiry_delay(visible: impl Iterator<Item = f64>, now: f64) -> Option<std::time::Duration> {
    visible.filter(|until| *until > now).min_by(f64::total_cmp)
        .map(|until| std::time::Duration::from_secs_f64((until - now).clamp(0.016, 60.0)))
}

#[cfg(test)]
#[test]
fn w36b_visible_toast_timer_chooses_one_deadline_and_clamps() {
    use std::time::Duration;
    assert_eq!(toast_expiry_delay([0.0, -1.0].into_iter(), 1.0), None);
    assert_eq!(toast_expiry_delay([3.0, 4.0, 7.0].into_iter(), 1.0), Some(Duration::from_secs(2)));
    assert_eq!(toast_expiry_delay([1.001].into_iter(), 1.0), Some(Duration::from_millis(16)));
    assert_eq!(toast_expiry_delay([101.].into_iter(), 1.0), Some(Duration::from_secs(60)));
}

fn toast_is_current(toast: &crate::app::Toast, now: f64, steam_motion: bool) -> bool {
    if steam_motion {
        steam_notice_elapsed_ms(toast, now).is_some()
    } else {
        toast.until.is_finite() && toast.until > now
    }
}

/// Preserve existing newest-first order within the chosen slots. During a
/// mixed burst with at least two slots, reserve one receipt per competing
/// download/screenshot/friend source before filling spare slots by recency.
pub(crate) fn select_visible_toasts(
    toasts: &[crate::app::Toast], now: f64, count: usize, steam_motion: bool,
) -> Vec<&crate::app::Toast> {
    let current = || toasts.iter().enumerate().rev()
        .filter(move |(_, toast)| toast_is_current(toast, now, steam_motion));
    let newest: Vec<_> = current().take(count.saturating_add(1)).collect();
    if count < 2 || newest.len() <= count {
        return newest.into_iter().take(count).map(|(_, toast)| toast).collect();
    }

    let mut selected = Vec::with_capacity(count);
    let mut sources = [false; 3];
    for (index, toast) in current() {
        let source = if toast.is_download_complete() { 0 }
            else if toast.is_screenshot() { 1 }
            else if toast.is_friend_presence() { 2 }
            else { continue; };
        if !sources[source] {
            sources[source] = true;
            selected.push((index, toast));
            if selected.len() == count || sources.iter().all(|seen| *seen) { break; }
        }
    }
    // Reservation is for competition, not promotion of a single source
    // ahead of an unrelated notice. Leave the old behavior in that case.
    if selected.len() < 2 {
        return newest.into_iter().take(count).map(|(_, toast)| toast).collect();
    }
    for (index, toast) in newest {
        if selected.len() == count { break; }
        if !selected.iter().any(|(picked, _)| *picked == index) {
            selected.push((index, toast));
        }
    }
    selected.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    selected.into_iter().map(|(_, toast)| toast).collect()
}

/// Only the live notices admitted to this renderer participate. The app has
/// already retired disallowed account/transport receipts, and this same pass
/// coalesces feedback before either painter sees it.
pub(crate) fn live_toast_count(toasts: &[crate::app::Toast], now: f64) -> usize {
    toasts.iter().filter(|toast| steam_notice_elapsed_ms(toast, now).is_some()).count()
}

const TOAST_OVERFLOW_COPY: i18n::PluralForms = i18n::PluralForms {
    one: "{n} more notification",
    few: "{n} more notifications|few",
    many: "{n} more notifications",
    other: "{n} more notifications",
};

/// A passive count, never a toast/Area/response. A complete line may use the
/// remaining space after the already-selected receipts, but cannot move or
/// evict one. The fit includes the galley's ink, not only its logical bounds.
pub(crate) fn paint_toast_overflow_count(
    painter: &egui::Painter, omitted: usize, safe: Rect, stack: Rect,
    anchor: egui::Align2, gap: f32, text_size: f32,
    fill: egui::Color32, text: egui::Color32, blocked: &[Rect],
) -> bool {
    if omitted == 0 || !stack.is_finite() || !stack.is_positive() { return false; }
    let safe = safe.intersect(painter.clip_rect());
    let galley = painter.layout_no_wrap(TOAST_OVERFLOW_COPY.format(omitted as u64),
        w::font_semibold(text_size), text);
    let ink = galley.rect.union(galley.mesh_bounds);
    let pad = vec2(8.0, 4.0) * (text_size / 14.0).clamp(1.0, 2.2);
    let size = ink.size() + 2.0 * pad;
    let x = if anchor.x() == egui::Align::Min { stack.left() } else { stack.right() - size.x };
    let y = if anchor.y() == egui::Align::Min { stack.bottom() + gap }
        else { stack.top() - gap - size.y };
    let slot = Rect::from_min_size(egui::pos2(x, y), size);
    if !safe.is_positive() || !slot.is_finite() || !slot.is_positive()
        || !safe.contains_rect(slot)
        || blocked.iter().any(|r| r.is_finite() && r.is_positive() && r.expand(gap).intersects(slot))
    {
        return false;
    }
    painter.rect_filled(slot, egui::CornerRadius::same(4), fill);
    painter.galley(slot.min + pad - ink.min.to_vec2(), galley, text);
    true
}

fn measured_toast_stack(
    ctx: &egui::Context, viewport: Rect, v: &ToastVisuals,
    toasts: &[&crate::app::Toast], hide_chat_previews: bool,
) -> Rect {
    let height = ctx.fonts_mut(|fonts| {
        toasts.iter().map(|toast| {
            let (title, body) = toast.display_parts(hide_chat_previews);
            let title_h = fonts.layout(title, w::font_semibold(v.title_size), v.text, v.width).size().y;
            let body_h = if body.is_empty() { 0.0 } else {
                fonts.layout(body, w::font(v.body_size), v.text_dim, v.width).size().y + 4.0
            };
            title_h + body_h + f32::from(v.margin.top) + f32::from(v.margin.bottom) + v.card_gap + 6.0
        }).sum::<f32>()
    });
    let outer_w = v.width + f32::from(v.margin.left) + f32::from(v.margin.right) + 4.0;
    let anchor = v.anchor.pos_in_rect(&viewport) + v.anchor_offset;
    v.anchor.anchor_size(anchor, vec2(outer_w, height))
}

#[allow(clippy::too_many_arguments)]
fn render_toasts(
    toasts: &mut Vec<crate::app::Toast>,
    ctx: &egui::Context,
    t: &Theme,
    insets: impl Into<ToastInsets>,
    toast_scale: f32,
    steam_skin: bool,
    reduced: bool,
    hide_chat_previews: bool,
    corner: crate::bigpicture::system::notif_rules::ToastCorner,
    now: f64,
    notice_rect: Option<egui::Rect>,
) {
    if steam_skin {
        coalesce_feedback(toasts, now);
    } else {
        toasts.retain(|t| t.until.is_finite() && t.until > now);
    }
    if toasts.is_empty() { return; }
    let ToastInsets { bottom: bottom_inset, launcher_keyboard } = insets.into();
    let viewport = ctx.content_rect();
    let leading = toast_top_inset(ctx).filter(|n| steam_skin && n.is_finite());
    let chrome = steam_skin.then(|| steam_chrome_footprint(ctx)).flatten();
    let footer_top = steam_skin.then(|| steam_footer_safe_rect(ctx)).flatten()
        .map(|footer| footer.top() - 8.0);
    let keyboard = painted_keyboard_rect(ctx);
    let (keyboard_top_floor, keyboard_bottom_limit) = keyboard_notice_bounds(viewport, keyboard);
    let limit_bottom = (viewport.bottom() - bottom_inset).min(footer_top.unwrap_or(viewport.bottom()))
        .min(keyboard_bottom_limit);
    let header = steam_skin.then(|| painted_launcher_notice_header(ctx)).flatten();
    let header_inset = notice_header_inset(viewport, header, leading, 8.0 * toast_scale.clamp(1.0, 2.2));
    let mut v = ToastVisuals::compute(
        t, viewport.width(), bottom_inset.max(viewport.bottom() - limit_bottom),
        toast_scale, steam_skin, corner, header_inset,
    );
    let text_factor = if steam_skin { steam_notice_text_factor(ctx) } else { 1.0 };
    v.title_size *= text_factor;
    v.body_size *= text_factor;

    let protected = leading.is_some();
    // In the protected forms, use the original deadline even if there is no
    // free location. Never keep a displaced feedback card alive awaiting room.
    if chrome.is_some_and(|c| c.blocking_editor) {
        if let Some(delay) = toast_expiry_delay(toasts.iter().map(|toast| toast.until), now) {
            ctx.request_repaint_after(delay);
        }
        return;
    }
    let hud = steam_skin.then(|| level_hud_exclusion(ctx)).flatten();
    // The active ROOT banner hands over its actual clipped paint rect from
    // this pass. Never consult cached Areas or reserve an unpainted banner.
    let notice = notice_rect.filter(|rect| rect.is_finite()).map(|rect| rect.intersect(viewport))
        .filter(|rect| rect.is_finite() && rect.is_positive());
    let qam = steam_skin.then(|| painted_qam_panel_rect(ctx)).flatten();
    let left_drawer = steam_skin.then(|| painted_left_drawer_rect(ctx)).flatten();
    let controller = steam_skin.then(|| painted_controller_notice_row(ctx)).flatten();
    let controller_view_tabs=steam_skin.then(||painted_controller_view_tabs(ctx)).flatten();
    let controller_view_empty = if steam_skin { painted_controller_view_empty(ctx) } else { [None; 3] };
    let controller_top = if steam_skin { painted_controller_notice_top(ctx) } else { [None; 5] };
    let clock = steam_skin.then(|| painted_clock_toggle(ctx)).flatten();
    let storage = if steam_skin { painted_storage_capacity_rects(ctx) } else { Vec::new() };
    let settings_popup = steam_skin.then(|| painted_settings_notice_target(ctx, true)).flatten();
    let settings_target = steam_skin.then(|| painted_settings_notice_target(ctx, false)).flatten();
    let keyboard_regions = if steam_skin { painted_keyboard_notice_regions(ctx) } else { [None; 4] };
    let keyboard_modal = keyboard_regions.iter().any(Option::is_some);
    // An actual settings popup has its own focus/input owner. The underlying
    // form, even when still drawn, no longer owns a focused target.
    let form = (steam_skin && settings_popup.is_none() && !keyboard_modal).then(|| painted_notice_form(ctx)).flatten();
    let form_first = form.as_ref().and_then(|f| f.first);
    let switches = form.as_ref().map_or(&[][..], |f| f.switches.as_slice());
    let focused = if settings_popup.is_some() || keyboard_modal { None } else { settings_target.or_else(|| chrome.and_then(|c| c.focused)) }
        .filter(|r| r.is_finite()).map(|r| r.intersect(viewport))
        .filter(|r| r.is_finite() && r.is_positive())
        // Both actual tab hit slots already belong to the same union. A
        // redundant focused-tab edge would otherwise split the solver's
        // search widths differently when LB/RB changes selection.
        .filter(|r| !controller_view_tabs.is_some_and(|tabs|tabs.contains_rect(*r))
            && !controller_view_empty.iter().flatten().any(|control| control.contains_rect(*r)));
    let base_scoped = protected || notice.is_some() || keyboard.is_some() || qam.is_some() || settings_popup.is_some() || keyboard_modal;
    // egui Area first rounds its fixed origin to UI coordinates, then to
    // physical pixels and UI coordinates again. Reserve that displacement
    // (and the frame layout's UI rounding) *inside* the clear rectangle.
    // Otherwise a fractional solver boundary can cut off the card's border.
    let area_rounding = 0.5 / ctx.pixels_per_point() + 2.0 * egui::emath::GUI_ROUNDING;
    let selection = |count| select_visible_toasts(toasts, now, count, steam_skin);
    let preferred_stack = |v: &ToastVisuals, count|
        measured_toast_stack(ctx, viewport, v, &selection(count), hide_chat_previews)
            .expand(area_rounding);
    let anchor = v.anchor;
    let notice_pose = |toast: &crate::app::Toast| steam_notice_elapsed_ms(toast, now)
        .and_then(|elapsed| crate::bigpicture::steam_skin_overlay::SteamToastPose::for_frame(
            ctx, elapsed, crate::app::Toast::DURATION_MS, anchor, reduced));
    // Use the same actual complete HUD-fit prefix for the row collision
    // prediction and final paint, rather than predicting a displaced stack
    // with another nearest-slot policy.
    let hud_fit = if !base_scoped {
        hud.and_then(|hud| (1..=4.min(toasts.len())).rev().find_map(|n| {
            corner_hud_notice_slot(viewport, limit_bottom,
                keyboard_top_floor.max(viewport.top() + header_inset.unwrap_or(0.0)),
                preferred_stack(&v, n), hud, v.card_gap, anchor.y()).map(|slot| (n, slot))
        }))
    } else { None };
    // For the desktop empty state, decide from the full entry sweep,
    // not this animation tick: an overlapping notice should not switch
    // between left/right slots as it slides or as either action gains focus.
    let shoulders = if steam_skin { painted_library_shoulders(ctx) } else { [None; 2] };
    let dx = crate::bigpicture::steam_skin_overlay::SteamToastPose::entry_dx(anchor, reduced);
    let floor = (viewport.top() + header_inset.unwrap_or(4.0)).max(keyboard_top_floor);
    let rail_collision = !base_scoped && shoulders.iter().any(Option::is_some)
        && (hud.is_none() || hud_fit.is_some()) && {
            let placed = hud_fit.map(|(_, r)| r).unwrap_or_else(|| preferred_stack(&v, 4));
            let sweep = placed.union(placed.translate(vec2(dx, 0.0))).expand(v.card_gap);
            shoulders.iter().flatten().any(|r| r.intersects(sweep))
        };
    // A colliding rail need not turn a fitting four-card burst into one
    // scoped card. Keep the original selection, x anchor and animated travel.
    let hud_fit = if rail_collision {
        (1..=hud_fit.map_or(4, |(n, _)| n).min(toasts.len())).rev().find_map(|n| {
            let preferred = preferred_stack(&v, n);
            let column = Rect::from_min_max(egui::pos2(preferred.left(), floor),
                egui::pos2(preferred.right(), limit_bottom));
            let clear = clear_library_toast_column(column, anchor, dx, v.card_gap, preferred.height(),
                shoulders.iter().copied().flatten().chain(hud));
            if clear.height() < preferred.height() { return None; }
            let y = preferred.top().clamp(clear.top(), (clear.bottom() - preferred.height()).max(clear.top()));
            // Measurement reserves four stroke points. Area's actual frame
            // uses two strokes; keep its right inset when only y is moved.
            let x = preferred.left() + if anchor.x() == egui::Align::Max {
                4.0 - 2.0 * v.scale.clamp(1.0, 2.0)
            } else { 0.0 };
            Some((n, Rect::from_min_size(egui::pos2(x, y), preferred.size())))
        })
    } else { hud_fit };
    let desktop_collision = controller_view_empty.iter().any(Option::is_some) && {
        let placed = hud_fit.map(|(_, slot)| slot).unwrap_or_else(|| preferred_stack(&v, 4));
        let dx = crate::bigpicture::steam_skin_overlay::SteamToastPose::entry_dx(anchor,reduced);
        let sweep = placed.union(placed.translate(vec2(dx, 0.0))).expand(v.card_gap);
        controller_view_empty.iter().flatten().any(|rect| sweep.intersects(*rect))
    };
    let motion = (!base_scoped && (controller.is_some() || controller_top.iter().any(Option::is_some)
        || controller_view_tabs.is_some() || clock.is_some() || !storage.is_empty()
        || form_first.is_some() || !switches.is_empty() || focused.is_some())).then(|| {
        let placed = hud_fit.map(|(_, slot)| slot).unwrap_or_else(|| preferred_stack(&v, 4));
        selection(hud_fit.map_or(4, |(count, _)| count)).into_iter().filter_map(notice_pose)
            .fold(placed, |bounds, pose| bounds.union(placed.translate(vec2(pose.dx, 0.0))))
            .expand(v.card_gap)
    });
    let row_collision = motion.is_some_and(|motion| controller.into_iter()
        .chain(controller_top.iter().copied().flatten()).chain(controller_view_tabs).chain(clock)
        .chain(form_first).chain(focused).chain(switches.iter().copied()).any(|row| motion.intersects(row)));
    let storage_collision = motion.is_some_and(|motion| storage.iter().any(|rect| motion.intersects(*rect)));
    // A clear configured corner keeps its ordinary stack and motion. Use
    // the whole entry sweep to avoid crossing the drawer at another tick.
    let left_collision = !base_scoped && left_drawer.is_some_and(|drawer| {
        let placed = hud_fit.map(|(_, slot)| slot).unwrap_or_else(|| preferred_stack(&v, 4));
        let dx = crate::bigpicture::steam_skin_overlay::SteamToastPose::entry_dx(anchor, reduced);
        placed.union(placed.translate(vec2(dx, 0.0))).expand(v.card_gap).intersects(drawer)
    });
    let needs_slot = base_scoped || row_collision || storage_collision || desktop_collision || left_collision
        || (rail_collision && hud_fit.is_none());
    let leading_floor = (viewport.top() + header_inset.unwrap_or(4.0)).max(keyboard_top_floor);
    let blocked: Vec<_> = hud.into_iter().chain(notice).chain(focused).chain(settings_popup).chain(keyboard)
        .chain(qam).chain(left_drawer).chain(controller).chain(controller_top.iter().copied().flatten())
        .chain(keyboard_regions.iter().copied().flatten()).chain(controller_view_tabs).chain(controller_view_empty.iter().copied().flatten())
        .chain(shoulders.iter().copied().flatten()).chain(clock).chain(form_first)
        .chain(switches.iter().copied()).chain(storage.iter().copied()).collect();
    let slot_viewport = match qam {
        Some(panel) => qam_notice_left_region(viewport, panel, v.card_gap),
        None => Some(viewport),
    };
    // A visible keyboard is not by itself a one-card limit. Keep a complete
    // ordinary launcher stack at its chosen x anchor when even its entry
    // sweep clears the current obstacles. Other owners keep the scoped path.
    let keyboard_stack = (launcher_keyboard && steam_skin && keyboard.is_some() && !protected
        && !keyboard_modal && notice.is_none() && qam.is_none() && settings_popup.is_none())
        .then(|| (2..=4.min(toasts.len())).rev().find_map(|n| {
            let rect = preferred_stack(&v, n);
            if rect.left() < viewport.left() || rect.right() > viewport.right()
                || rect.height() > limit_bottom - leading_floor { return None; }
            let top = rect.top().clamp(leading_floor, (limit_bottom - rect.height()).max(leading_floor));
            let slot = rect.translate(vec2(0.0, top - rect.top()));
            let sweep = slot.union(slot.translate(vec2(dx, 0.0))).intersect(viewport);
            blocked.iter().all(|r| !r.expand(v.card_gap).intersect(sweep).is_positive())
                .then_some((n, slot, sweep))
        })).flatten();
    let scoped_slot = needs_slot && keyboard_stack.is_none();
    let scoped_motion = scoped_slot && steam_skin;
    let mut count = keyboard_stack.map_or(if scoped_slot { 1 } else { 4 }, |(n, _, _)| n);
    let mut moved = keyboard_stack.map(|(_, slot, _)| slot);
    let mut scoped_toast = None;
    let mut scoped_pose = None;
    if scoped_slot {
        if let Some(slot_viewport) = slot_viewport {
            let can_narrow = !storage.is_empty() || protected || left_drawer.is_some()
                || keyboard_modal || settings_popup.is_some() || settings_target.is_some_and(|r| r.is_positive())
                || controller_top.iter().any(Option::is_some) || controller_view_tabs.is_some()
                || controller_view_empty.iter().any(Option::is_some);
            let mut narrower_widths = None;
            let side = Some(anchor.y());
            // Protected Settings/Properties have one slot, not a queue of
            // deferred notices. Try the newest *complete* fit in the current
            // pass, without changing any candidate's age or admission.
            let candidates = toasts.iter().rev()
                .filter(|toast| toast_is_current(toast, now, steam_skin))
                .take(if protected { usize::MAX } else { 1 });
            for toast in candidates {
                let pose = scoped_motion.then(|| notice_pose(toast)).flatten();
                let offset = vec2(if desktop_collision { 0.0 }
                    else { pose.as_ref().map_or(0.0, |pose| pose.dx) }, 0.0);
                let fit = |visual: &ToastVisuals, required_side| {
                    let preferred = measured_toast_stack(ctx, viewport, visual, &[toast], hide_chat_previews)
                        .expand(area_rounding).translate(offset);
                    protected_notice_slot(slot_viewport, limit_bottom, leading_floor,
                        preferred, &blocked, visual.card_gap, required_side)
                };
                // Exhaust the same-half widths, then the opposite half for
                // this candidate before trying an older notice.
                let mut chosen = fit(&v, side).map(|slot| (v, slot));
                let mut fallback = chosen.is_none().then(|| fit(&v, None).map(|slot| (v, slot))).flatten();
                if chosen.is_none() && can_narrow {
                    let widths = narrower_widths.get_or_insert_with(|| {
                        // Same geometry for every candidate; still remeasure
                        // the selected notice's complete copy at each width.
                        let padding = f32::from(v.margin.left) + f32::from(v.margin.right) + 4.0;
                        let min_width = (120.0 * v.scale).min(v.width);
                        let left = storage.iter().map(|r| r.left()).fold(slot_viewport.right(), f32::min)
                            - slot_viewport.left() - v.card_gap - 4.0 - padding;
                        let right = slot_viewport.right()
                            - storage.iter().map(|r| r.right()).fold(slot_viewport.left(), f32::max)
                            - v.card_gap - 4.0 - padding;
                        let mut edges = blocked.iter().flat_map(|r| [
                            r.left() - slot_viewport.left() - v.card_gap - 4.0 - padding,
                            slot_viewport.right() - r.right() - v.card_gap - 4.0 - padding,
                        ]).filter(|w| w.is_finite() && *w >= min_width && *w < v.width).collect::<Vec<_>>();
                        if let Some(tabs) = controller_view_tabs {
                            // At 150% the gap between the tab union and a
                            // shoulder can be narrower than the side width.
                            let pad = 2.0 * v.card_gap + 4.0 + padding;
                            edges.extend(blocked.iter().flat_map(|r| [
                                tabs.left() - r.right() - pad, r.left() - tabs.right() - pad,
                            ]).filter(|w| w.is_finite() && *w >= min_width && *w < v.width));
                        }
                        edges.sort_by(|a,b| b.total_cmp(a));
                        edges.dedup();
                        edges.truncate(12);
                        let mut widths = vec![left, right, v.width * 0.75, v.width * 0.5, min_width];
                        widths.extend(edges);
                        widths.retain(|width| width.is_finite() && *width >= min_width && *width < v.width);
                        widths.sort_by(|a,b| b.total_cmp(a));
                        widths.dedup();
                        widths
                    });
                    for &width in widths.iter() {
                        let mut trial = v;
                        trial.width = width;
                        if let Some(clear) = fit(&trial, side) {
                            chosen = Some((trial, clear));
                            break;
                        }
                        if fallback.is_none() {
                            fallback = fit(&trial, None).map(|slot| (trial, slot));
                        }
                    }
                }
                if let Some((visual, clear)) = chosen.or(fallback) {
                    v = visual;
                    moved = Some(clear);
                    scoped_toast = Some(toast);
                    scoped_pose = pose;
                    break;
                }
            }
        }
    } else if keyboard_stack.is_none() && (hud.is_some() || rail_collision) {
        // The measured selection and paint use the same slot budget, with
        // the same corner priority as protected forms and controller rows.
        if let Some((n, slot)) = hud_fit {
            count = n;
            moved = Some(slot);
        } else {
            count = 0;
        }
    }
    if count == 0 || (scoped_slot && moved.is_none()) {
        if let Some(delay) = toast_expiry_delay(selection(if count == 0 { 4 } else { count }).into_iter().map(|toast| toast.until), now) {
            ctx.request_repaint_after(delay);
        }
        return;
    }
    // Keep foreground rendering passive: put a collided stack in the
    // nearest real clear region, without adding a focus or mouse target.
    let toast_id = egui::Id::unique("toasts");
    let stroke_width = v.scale.clamp(1.0, 2.0);
    let area = egui::Area::new(toast_id)
        .fade_in(!steam_skin)
        .interactable(false)
        .order(egui::Order::Foreground);
    let area = if let Some(clear) = moved {
        // The complete measured slot already respects the viewport and every
        // obstacle. Do not allow Area's previous size to move this origin
        // back across its clip when the card width or count changes.
        area.fixed_pos(clear.min + vec2(area_rounding, area_rounding))
            .constrain(false)
    } else {
        let mut offset = v.anchor_offset;
        if steam_skin && v.anchor.x() == egui::Align::Max {
            // Area::anchor uses last frame's width. On the first frame after
            // a narrow protected slot retires, paint is already full width.
            // Keep its right border at the configured inset on that frame.
            if let Some(last) = ctx.memory(|m| m.area_rect(toast_id)) {
                let outer_width = v.width + f32::from(v.margin.left)
                    + f32::from(v.margin.right) + 2.0 * stroke_width;
                offset.x -= (outer_width - last.width()).max(0.0);
            }
        }
        area.anchor(v.anchor, offset)
    };
    let visible = scoped_toast.map_or_else(|| selection(count), |toast| vec![toast]);
    let mut drawn = 0usize;
    let mut painted = Rect::NOTHING;
    let paint_clip = keyboard_stack.map(|(_, _, sweep)| sweep).or(moved);
    area.show(ctx, |ui| {
            if let Some(clear) = paint_clip { ui.set_clip_rect(ui.clip_rect().intersect(clear)); }
            for &toast in &visible {
                if moved.is_some_and(|clear| ui.cursor().top() >= clear.bottom()) { break; }
                let (title, body) = toast.display_parts(hide_chat_previews);
                let paint_card = |ui: &mut egui::Ui| {
                    let card = egui::Frame::new()
                        .fill(v.fill)
                        .stroke(Stroke::new(stroke_width, v.border))
                        .corner_radius(v.corner_radius)
                        .shadow(egui::Shadow {
                            offset: [0, (8.0 * v.scale).round().clamp(1.0, 120.0) as i8],
                            blur: (24.0 * v.scale).round().clamp(1.0, 255.0) as u8,
                            spread: 0,
                            color: egui::Color32::from_black_alpha(120),
                        })
                        .inner_margin(v.margin)
                        .show(ui, |ui| {
                            ui.set_width(v.width);
                            ui.label(w::text_semibold(title, v.title_size, v.text));
                            if !body.is_empty() {
                                ui.add(egui::Label::new(w::text(body, v.body_size, v.text_dim)).wrap());
                            }
                        });
                    // Accent bar inside the card, sized to it once the text is laid out.
                    let r = card.response.rect;
                    let bar = Rect::from_min_max(
                        egui::pos2(r.left() + v.bar_inset_x, r.top() + v.bar_inset_y),
                        egui::pos2(r.left() + v.bar_inset_x + v.bar_width, r.bottom() - v.bar_inset_y),
                    );
                    ui.painter().rect_filled(bar, egui::CornerRadius::same(v.bar_radius), v.accent);
                    r
                };
                if steam_skin {
                    use crate::bigpicture::steam_skin_overlay::SteamToastPose;
                    let pose = if scoped_motion {
                        scoped_pose.as_ref().map(|pose| (0.0, pose.alpha))
                    } else {
                        steam_notice_elapsed_ms(toast, now).and_then(|elapsed|
                            SteamToastPose::for_frame(ctx, elapsed, crate::app::Toast::DURATION_MS, v.anchor, reduced))
                            .map(|pose| (pose.dx, pose.alpha))
                    };
                    if let Some((dx, alpha)) = pose {
                        let tr = egui::emath::TSTransform::from_translation(vec2(dx, 0.0));
                        ui.with_visual_transform(tr, |ui| {
                            ui.multiply_opacity(alpha);
                            let rect = paint_card(ui);
                            let clip = paint_clip.unwrap_or(viewport).intersect(viewport);
                            if ui.is_visible() && alpha > 0.0
                                && rect.translate(vec2(dx, 0.0)).intersect(clip).is_positive()
                            {
                                drawn += 1;
                                // Place the passive footer against the settled
                                // stack, not its changing horizontal pose.
                                painted = painted.union(rect);
                            }
                        });
                    }
                } else {
                    paint_card(ui);
                }
                ui.add_space(v.card_gap);
            }
        });
    let summarized = if steam_skin && ctx.viewport_id() == egui::ViewportId::ROOT && drawn != 0
        && let Some(region) = slot_viewport
    {
        let safe = Rect::from_min_max(
            egui::pos2(region.left() + 4.0, leading_floor),
            egui::pos2(region.right() - 4.0, limit_bottom),
        );
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, toast_id));
        paint_toast_overflow_count(&painter, live_toast_count(toasts, now).saturating_sub(drawn),
            safe, painted, anchor, v.card_gap, v.body_size, v.fill, v.text, &blocked)
    } else { false };
    let delay = if summarized {
        toast_expiry_delay(toasts.iter().filter(|toast| steam_notice_elapsed_ms(toast, now).is_some())
            .map(|toast| toast.until), now)
    } else {
        toast_expiry_delay(visible.iter().map(|toast| toast.until), now)
    };
    if let Some(delay) = delay {
        crate::perf_trace::wake(crate::perf_trace::Wake::Toast);
        ctx.request_repaint_after(delay);
    }
}

#[cfg(test)]
#[test]
fn m45s_launcher_osk_stack_tracks_this_pass_and_original_deadlines() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    use ToastCorner::{BottomRight, TopRight};
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 620.0));
    let theme = Theme::default();
    let focus = egui::Id::unique("m45s-synthetic-root-input");
    let mut field = String::new();
    let mut cards = vec![Toast::feedback_for_test("Feedback", "", 6.0),
        Toast::download_complete_for_test("Download", "", 6.0),
        Toast::saved_screenshot_for_test("Screenshot", "", 6.0)];
    let names = ["Feedback", "Download", "Screenshot"];
    let viewport = std::cell::Cell::new(screen);
    let contact = std::cell::Cell::new(None::<(egui::Pos2, bool)>);
    let clicks = std::cell::Cell::new(0);
    fn card_frame(shape: &egui::Shape, ink: Rect) -> Option<Rect> {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| card_frame(s, ink)),
            egui::Shape::Rect(r) if r.stroke.width > 0.0 && r.fill.a() > 0
                && r.rect.expand(0.01).contains_rect(ink) => Some(r.rect),
            _ => None,
        }
    }
    let mut frame = |now: f64, corner, top: bool, height: f32, protected: bool, blocked: bool| {
        let screen = viewport.get();
        let events = contact.take().map_or_else(Vec::new, |(pos, pressed)| vec![
            egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            },
        ]);
        let kb = (height > 0.0).then(|| {
            let y = if top { 0.0 } else { screen.bottom() - height };
            Rect::from_min_size(egui::pos2(0.0, y), vec2(screen.width(), height))
        });
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), events,
            ..Default::default() }, |ui| {
            // The launcher underneath, not the foreground notification, owns this click.
            let hit = Rect::from_min_max(screen.center_top(), screen.max);
            if ui.interact(hit, egui::Id::unique("m45s-underlying-launcher"), egui::Sense::click()).clicked() {
                clicks.set(clicks.get() + 1);
            }
            let edit = ui.add(egui::TextEdit::singleline(&mut field).id(focus));
            edit.request_focus();
            let ctx = ui.ctx();
            set_toast_top_inset(ctx, protected.then_some(48.0));
            let footer = Rect::from_min_max(egui::pos2(0.0, screen.bottom() - 40.0), screen.max);
            set_steam_chrome_footprint(ctx, footer, 1.0, None, blocked);
            if let Some(kb) = kb { ui.painter().rect_filled(kb, 0, theme.raised); reserve_keyboard_rect(ctx, kb); }
            let insets = crate::app::bigpicture_toast_insets(ctx, 48.0, 1.0, kb.map(|_| 385.0), true);
            render_toasts(&mut cards, ctx, &theme, insets, 1.0, true, false, false, corner, now, None);
            assert_eq!(ctx.memory(|m| m.focused()), Some(focus));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut found = Vec::new();
        for shape in &out.shapes {
            if let egui::Shape::Text(ink) = &shape.shape
                && names.contains(&ink.galley.job.text.as_str()) {
                let text = ink.galley.mesh_bounds.translate(ink.pos.to_vec2());
                assert!(!ink.galley.elided);
                if now >= 1.31 {
                    let (card, clip) = out.shapes.iter().find_map(|s| card_frame(&s.shape, text)
                        .map(|card| (card, s.clip_rect))).expect("actual painted frame");
                    assert!(shape.clip_rect.expand(0.1).contains_rect(text) && clip.expand(0.1).contains_rect(card));
                    assert!(screen.contains_rect(card) && !kb.is_some_and(|k| k.intersect(card).is_positive()));
                }
                found.push(text);
            }
        }
        assert!(cards.iter().all(|t| t.until == 6.0));
        found
    };
    frame(1.01, TopRight, false, 210.0, false, false);
    let entering = frame(1.15, TopRight, false, 210.0, false, false);
    let turning = frame(1.20, BottomRight, true, 230.0, false, false);
    assert_eq!(turning.len(), 3);
    let upper = frame(1.35, TopRight, false, 210.0, false, false);
    assert_eq!(upper.len(), 3);
    assert_eq!(entering.len(), 3);
    assert!(entering[0].left() > upper[0].left() + 1.0, "configured entry motion was lost");
    assert!(upper.iter().all(|r| r.center().x > screen.center().x && r.center().y < screen.center().y));
    contact.set(Some((upper[0].center(), true)));
    frame(1.40, TopRight, false, 210.0, false, false);
    contact.set(Some((upper[0].center(), false)));
    frame(1.45, TopRight, false, 210.0, false, false);
    assert_eq!(clicks.get(), 1, "toast intercepted a launcher click");
    let lower = frame(1.50, BottomRight, true, 230.0, false, false);
    assert_eq!(lower.len(), 3);
    assert!(lower.iter().all(|r| r.center().x > screen.center().x && r.center().y > screen.center().y));
    assert!(frame(1.6, TopRight, false, 535.0, false, false).len() < 3);
    viewport.set(Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 235.0)));
    assert!(frame(1.65, TopRight, false, 150.0, false, false).len() < 3);
    viewport.set(screen);
    assert!(frame(1.7, TopRight, false, 160.0, true, false).len() <= 1);
    assert!(frame(1.8, TopRight, false, 160.0, false, true).is_empty());
    assert_eq!(frame(2.0, TopRight, false, 200.0, false, false).len(), 3);
    assert!(frame(6.01, BottomRight, false, 0.0, false, false).is_empty());
    assert!(cards.is_empty());
}

#[cfg(test)]
#[test]
fn w53_protected_toast_uses_newest_complete_fit_without_restarting_deadlines() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;

    fn framed_card(shape: &egui::Shape, ink: Rect) -> Option<Rect> {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| framed_card(shape, ink)),
            egui::Shape::Rect(rect) if rect.stroke.width > 0.0 && rect.fill.a() > 0
                && rect.rect.expand(0.01).contains_rect(ink) => Some(rect.rect),
            _ => None,
        }
    }

    let theme = Theme::default();
    for (scale, width, reduced, short, recent, line) in [
        (1.0, 1280.0, true, ("Ready", "Saved"), "Friend now playing", "A long status update"),
        (1.42, 620.0, false, ("设置就绪", "已保存"), "好友正在游戏", "这是完整的长状态说明"),
        (1.5, 560.0, false, ("Ready", "Saved"), "New status update", "The current setting was saved"),
    ] {
        let long = [line; 16].join("\n");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 980.0));
        let header = Rect::from_min_max(screen.min, egui::pos2(width, 48.0));
        let footer = Rect::from_min_max(egui::pos2(0.0, 940.0), screen.max);
        let form = Rect::from_min_max(egui::pos2(0.0, 224.0), egui::pos2(width, 820.0));
        let focus_id = egui::Id::unique("w53-protected-fit-focus");
        let mut editor = String::new();
        let mut toasts = vec![
            Toast::feedback_for_test(short.0, short.1, 5.0),
            Toast::feedback_for_test(recent, long.as_str(), 6.0),
            Toast::feedback_for_test("Not started yet", "Do not paint", 12.0),
        ];
        let mut paint = |now, obstacle: Option<Rect>, editor_open| {
            let mut focus_ok = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                let focus = ui.add(egui::TextEdit::singleline(&mut editor).id(focus_id));
                focus.request_focus();
                let ctx = ui.ctx();
                set_toast_top_inset(ctx, Some(48.0));
                set_launcher_notice_header(ctx, header);
                set_steam_chrome_footprint(ctx, footer, 1.0, Some(focus.rect), editor_open);
                if let Some(rect) = obstacle {
                    ui.painter().rect_filled(rect, 0.0, theme.raised);
                    protect_visible_form_field(ctx, Some(rect), None);
                }
                render_toasts(&mut toasts, ctx, &theme, 40.0, scale, true, reduced,
                    true, ToastCorner::TopRight, now, None);
                focus_ok = ctx.memory(|mem| mem.focused()) == Some(focus_id);
            });
            textures.finish(&mut out);
            assert!(focus_ok, "passive toast must keep focus at {scale} / {now}");
            for &excluded in &["Not started yet", "Do not paint"] {
                assert!(!out.shapes.iter().any(|s| matches!(&s.shape,
                    egui::Shape::Text(t) if t.galley.job.text == excluded)));
            }
            let find = |title, body| {
                let ink = |copy: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == copy => {
                        let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                        assert!(!text.galley.elided && shape.clip_rect.expand(0.01).contains_rect(ink));
                        assert!(!obstacle.is_some_and(|rect| ink.intersects(rect)));
                        Some(ink)
                    }
                    _ => None,
                });
                match (ink(title), ink(body)) {
                    (Some(title_ink), Some(body_ink)) => {
                        let (card, clip) = out.shapes.iter().find_map(|shape|
                            framed_card(&shape.shape, title_ink.union(body_ink))
                                .map(|rect| (rect, shape.clip_rect))).expect("complete actual toast card");
                        assert!(clip.expand(0.01).contains_rect(card));
                        assert!(card.top() >= header.bottom() && card.bottom() <= footer.top());
                        assert!(!obstacle.is_some_and(|rect| card.intersects(rect)));
                        true
                    }
                    (None, None) => false,
                    _ => panic!("partial toast at {scale} / {now}"),
                }
            };
            (find(short.0, short.1), find(recent, long.as_str()))
        };
        // Warm the real Area before requiring visible paint.
        let _ = paint(1.02, Some(form), false);
        assert_eq!(paint(1.10, Some(form), false), (true, false), "short fits; long does not");
        assert_eq!(paint(2.0, None, false), (false, true), "newest still wins when it fits");
        assert_eq!(paint(2.2, Some(screen), false), (false, false), "no complete slot");
        assert_eq!(paint(2.4, Some(form), true), (false, false), "editor occlusion wins");
        assert_eq!(paint(3.0, Some(form), false), (true, false), "unexpired short can reappear");
        assert_eq!(paint(5.0, Some(form), false), (false, false), "expired short cannot return");
        assert_eq!(paint(5.3, None, false), (false, true), "long retains its original deadline");
        assert_eq!(paint(6.0, None, false), (false, false), "both original deadlines passed");
        drop(paint);
        assert_eq!(toasts.iter().map(|toast| toast.until).collect::<Vec<_>>(), [12.0]);
    }
}

#[cfg(test)]
#[test]
fn w53_launcher_overflow_count_tracks_admitted_live_undrawn_receipts() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 680.0));
    let footer = Rect::from_min_max(egui::pos2(0.0, 620.0), screen.max);
    let protected = Rect::from_min_size(egui::pos2(40.0, 100.0), vec2(150.0, 48.0));
    let mut queue = vec![Toast::feedback_for_test("oldest", "", 3.0),
        Toast::feedback_for_test("oldest", "", 4.0)];
    queue.extend((1..=4).map(|n| Toast::feedback_for_test(format!("receipt {n}"), "", 5.0)));
    queue.push(Toast::chat_for_test("private fixture sender", "private fixture text", 5.0));
    // This record never belonged to the current frame. The same production
    // age check used for card selection also excludes it from the fold.
    queue.push(Toast::feedback_for_test("not started", "", 10.0));

    for (now, scale, obstacle, cards, omitted) in [
        (1.0, 1.0, None, 4, 2),
        (1.1, 1.0, None, 4, 2),
        (2.0, 1.5, Some(protected), 1, 5),
        (2.1, 1.5, Some(protected), 1, 5),
        (2.2, 1.5, Some(screen), 0, 0),
        (3.5, 1.0, None, 4, 1),
        (3.6, 1.0, None, 4, 1),
    ] {
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(now), ..Default::default()
        }, |ui| {
            set_steam_chrome_footprint(ui.ctx(), footer, scale, None, false);
            let prior = ui.ctx().memory(|m| m.focused());
            render_toasts(&mut queue, ui.ctx(), &Theme::default(), 48.0, scale, true, true,
                true, ToastCorner::TopRight, now, obstacle);
            assert_eq!(ui.ctx().memory(|m| m.focused()), prior);
        });
        textures.with_frame(&mut out, |frame, out| {
            // The first frame for a given Area may legitimately size only.
            if now == 1.0 || now == 2.0 || now == 3.5 { return; }
            let texts: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some((&t.galley.job.text, t.visual_bounding_rect())),
                _ => None,
            }).collect();
            let expected = TOAST_OVERFLOW_COPY.format(omitted);
            assert!(!texts.iter().any(|(t, _)| t.contains("private fixture") || t.as_str() == "not started"));
            assert_eq!(texts.iter().filter(|(t, _)| t.starts_with("receipt ")
                || t.as_str() == "oldest" || t.as_str() == i18n::tr_dyn("New chat messages")).count(), cards);
            if omitted == 0 {
                assert!((1..=6).all(|n| !texts.iter().any(|(t, _)| **t == TOAST_OVERFLOW_COPY.format(n))));
            } else {
                let ink = texts.iter().find(|(t, _)| **t == expected).expect("measured passive count").1;
                assert!(ink.is_positive() && screen.contains_rect(ink) && ink.bottom() < footer.top());
                if let Some(obstacle) = obstacle { assert!(!ink.intersects(obstacle)); }
                assert!(ctx.tessellate(out.shapes.clone(), out.pixels_per_point).iter().any(|primitive|
                    matches!(&primitive.primitive, egui::epaint::Primitive::Mesh(mesh)
                        if !mesh.indices.is_empty() && frame.image(mesh.texture_id).is_some())));
            }
        });
    }
    assert_eq!(queue.iter().map(|toast| toast.until).collect::<Vec<_>>(), [5.0; 5].into_iter()
        .chain([10.0]).collect::<Vec<_>>());

    use i18n::Lang::*;
    assert_eq!(TOAST_OVERFLOW_COPY.format_for_language(SimplifiedChinese, 5), "还有 5 条通知");
    assert_eq!(TOAST_OVERFLOW_COPY.format_for_language(French, 1), "1 notification de plus");
    assert_eq!(TOAST_OVERFLOW_COPY.format_for_language(French, 2), "2 notifications de plus");
    assert_eq!(TOAST_OVERFLOW_COPY.format_for_language(Russian, 22), "Ещё 22 уведомления");
}

// Test-only entry to the exact production solver/Area painter. The View
// fixture publishes real tab geometry before calling it, not fake obstacles.
#[cfg(test)]
pub(crate) fn render_controller_view_toasts_for_test(
    toasts:&mut Vec<crate::app::Toast>,ctx:&egui::Context,scale:f32,reduced:bool,now:f64,
) {
    render_toasts(toasts,ctx,&Theme::default(),48.0,scale,true,reduced,true,
        crate::bigpicture::system::notif_rules::ToastCorner::TopRight,now,None);
}

#[cfg(test)]
#[test]
fn w52_notice_corner_prefers_complete_requested_half_before_nearer_opposite() {
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 1000.0));
    let rect = |l, t, r, b| Rect::from_min_max(egui::pos2(l, t), egui::pos2(r, b));
    let preferred = rect(1080.0, 88.0, 1580.0, 268.0);
    let crowd = rect(800.0, 88.0, 1600.0, 500.0);
    let old = protected_notice_slot(view, 932.0, 88.0, preferred, &[crowd], 8.0, None).unwrap();
    let upper = protected_notice_slot(view, 932.0, 88.0, preferred, &[crowd], 8.0, Some(egui::Align::Min)).unwrap();
    assert_eq!(old.min, egui::pos2(1080.0, 508.0));
    assert_eq!(upper.min, egui::pos2(292.0, 88.0));
    assert_eq!(upper.size(), preferred.size());
    assert!(notice_in_requested_half(view, upper, egui::Align::Min));
    assert!(upper.left() >= 4.0 && upper.top() >= 88.0 && !upper.shrink(0.01).intersects(crowd.expand(8.0)));
    assert_eq!(corner_hud_notice_slot(view, 932.0, 88.0, preferred, crowd, 8.0, egui::Align::Min), Some(upper));

    // Reflect the exact obstacle geometry: a bottom choice must not jump to
    // the upper half solely because the vertical displacement is shorter.
    let reflect = |r: Rect| rect(r.left(), 1000.0-r.bottom(), r.right(), 1000.0-r.top());
    let bottom = reflect(preferred);
    let lower_crowd = reflect(crowd);
    let lower = protected_notice_slot(view, 912.0, 68.0, bottom, &[lower_crowd], 8.0, Some(egui::Align::Max)).unwrap();
    assert_eq!(lower, reflect(upper));
    assert!(notice_in_requested_half(view, lower, egui::Align::Max));
    assert_eq!(corner_hud_notice_slot(view, 912.0, 68.0, bottom, lower_crowd, 8.0, egui::Align::Max), Some(lower));

    // Genuine crowding: all of the upper half is occupied. An opposite-side
    // whole card is still valid; a full cover is not a drawing permission.
    let no_upper = rect(0.0, 0.0, 1600.0, 500.0);
    assert!(protected_notice_slot(view, 932.0, 88.0, preferred, &[no_upper], 8.0, Some(egui::Align::Min)).is_none());
    let fallback = protected_notice_slot(view, 932.0, 88.0, preferred, &[no_upper], 8.0, None).unwrap();
    assert_eq!(fallback.size(), preferred.size());
    assert!(fallback.top() >= 508.0 && fallback.bottom() <= 932.0);
    assert!(protected_notice_slot(view, 932.0, 88.0, preferred, &[view], 8.0, None).is_none());
}

#[cfg(test)]
#[test]
fn w52_settings_target_toast_follows_actual_scroll_popup_replacement_and_expiry() {
    use crate::app::Toast;
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_ui::{gap5_picker, primitives::SpDropdownOutcome};
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let r = |l, t, right, b| Rect::from_min_max(egui::pos2(l, t), egui::pos2(right, b));
    let screen = r(0.0, 0.0, 1280.0, 820.0);
    let footer = r(0.0, 760.0, 1280.0, 820.0);
    let header = r(0.0, 0.0, 1280.0, 60.0);
    let first = r(40.0, 110.0, 370.0, 154.0);
    let body = r(420.0, 80.0, 1250.0, 754.0);
    let names = ["Option 01", "Option 02", "Option 03", "Option 04", "Option 05",
        "Option 06", "Option 07", "Option 08", "Option 09", "Option 10", "Option 11",
        "Option 12", "Option 13", "Option 14", "Cancel"];
    fn card_of(shape: &egui::Shape, ink: Rect) -> Option<Rect> {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| card_of(s, ink)),
            egui::Shape::Rect(rect) if rect.stroke.width > 0.0 && rect.fill.a() > 0
                && rect.rect.expand(0.01).contains_rect(ink) => Some(rect.rect),
            _ => None,
        }
    }
    // Explicit 100%, actual Odin Auto 1.42 and explicit 150%, with their
    // physical pixel rounding (including the fractional-DPR card boundary).
    for (scale, ppp) in [(1.0, 1.0), (1.42, 1.42), (1.5, 1.42)] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let theme = Theme::default();
        let mut root_focus = Focus::default();
        let mut popup_focus = Focus::default();
        let row_id = egui::Id::unique("anonymous-settings-fixture");
        let popup_id = egui::Id::unique("anonymous-position-fixture");
        let mut cards = vec![Toast::chat_for_test("Fixture contact A", "Anonymous activity A", 5.0)];
        let mut frame = |cards: &mut Vec<Toast>, root_focus: &mut Focus, popup_focus: &mut Focus,
                     now, row: Option<(Rect, Rect)>, popup, reduced, title: &str, text: &str| {
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
            let mut protected = None;
            let mut out = ctx.run_ui(raw, |ui| {
                assert_eq!(painted_settings_notice_target(ui.ctx(), false), None);
                assert_eq!(painted_settings_notice_target(ui.ctx(), true), None);
                set_toast_top_inset(ui.ctx(), Some(header.bottom()));
                set_launcher_notice_header(ui.ctx(), header);
                ui.painter().rect_filled(first, 0, egui::Color32::DARK_GRAY);
                protect_visible_form_field(ui.ctx(), Some(first), None);
                root_focus.begin_drawer(ui, None, false, |_| false, false);
                if let Some((logical, clip)) = row {
                    root_focus.current = Some(row_id);
                    let hit = root_focus.item(ui, row_id, logical, clip, Place::Bar);
                    assert!(hit.focused && !hit.activated);
                    let visible = logical.intersect(clip).intersect(ui.clip_rect());
                    if visible.is_finite() && visible.is_positive() {
                        ui.painter().with_clip_rect(visible).rect_filled(logical, 2, egui::Color32::WHITE);
                    }
                    protect_visible_settings_target(ui.ctx(), visible);
                    let expected = if visible.is_finite() && visible.is_positive() { visible } else { Rect::NOTHING };
                    assert_eq!(painted_settings_notice_target(ui.ctx(), false), Some(expected));
                    if expected.is_positive() { protected = Some(expected); }
                }
                // The ordinary footer has only the logical underlying row,
                // precisely the old fallback when that row is clipped or the
                // native listbox is the actual current input owner.
                set_steam_chrome_footprint(ui.ctx(), footer, 1.0, row.map(|(logical, _)| logical), false);
                if popup {
                    popup_focus.begin_drawer(ui, None, false, |_| false, false);
                    assert_eq!(gap5_picker::show_settings_options(ui, popup_focus, body, popup_id,
                        &names, Some(0), scale, scale, Some(names.len() - 1)), SpDropdownOutcome::Open);
                    let card = painted_settings_notice_target(ui.ctx(), true).expect("actual listbox paint");
                    let selected = popup_focus.focused().expect("current native option").0;
                    assert!(card.contains_rect(selected));
                    protected = Some(card);
                }
                let before = (root_focus.current, popup_focus.current);
                render_toasts(cards, ui.ctx(), &theme, 48.0, scale, true, reduced, false,
                    ToastCorner::TopRight, now, None);
                assert_eq!((root_focus.current, popup_focus.current), before);
            });
            textures.finish(&mut out);
            let ink = |wanted: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == wanted => {
                    assert!(!t.galley.elided);
                    let ink = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                    assert!(shape.clip_rect.expand(0.01).contains_rect(ink));
                    Some(ink)
                }
                _ => None,
            });
            let paint = match (ink(title), ink(text)) {
                (Some(a), Some(b)) => {
                    let (card, clip) = out.shapes.iter().find_map(|shape|
                        card_of(&shape.shape, a.union(b)).map(|card| (card, shape.clip_rect)))
                        .expect("complete background behind both real anonymous lines");
                    assert!(clip.expand(0.01).contains_rect(card));
                    assert!(screen.contains_rect(card));
                    if let Some(target) = protected {
                        assert!(!card.intersects(target), "current control covered at {scale}: {card:?} / {target:?}");
                        assert!(!clip.shrink(0.01).intersects(target));
                    }
                    Some(card)
                }
                (None, None) => None,
                _ => panic!("partial anonymous toast"),
            };
            (paint, protected)
        };
        let title = "Fixture contact A";
        let text = "Anonymous activity A";
        let _ = frame(&mut cards, &mut root_focus, &mut popup_focus, 0.5, None, false, true, title, text);
        let normal = frame(&mut cards, &mut root_focus, &mut popup_focus, 1.0, None, false, true, title, text)
            .0.expect("ordinary complete card");
        let row = r(normal.left()-70.0, normal.top()+8.0, normal.right()-8.0, normal.top()+42.0);
        assert!(normal.intersects(row));
        let clipped = r(row.left(), row.top()+12.0, row.right(), row.bottom()+10.0);
        let moved = frame(&mut cards, &mut root_focus, &mut popup_focus, 1.5, Some((row, clipped)), false, true, title, text);
        assert!(moved.0.is_some() && moved.1.is_some_and(|actual| actual == row.intersect(clipped)));
        let empty = r(row.left(), row.bottom()+5.0, row.right(), row.bottom()+10.0);
        let retired = frame(&mut cards, &mut root_focus, &mut popup_focus, 2.0, Some((row, empty)), false, true, title, text)
            .0.expect("offscreen logical focus must not retain the avoidance");
        assert_eq!(retired, normal);
        let (paint, popup) = frame(&mut cards, &mut root_focus, &mut popup_focus, 2.5,
            Some((row, empty)), true, true, title, text);
        assert!(normal.intersects(popup.expect("real native listbox intersects the old corner")));
        assert!(paint.is_some(), "complete card fits outside real listbox");
        cards.push(Toast::chat_for_test("Fixture contact B", "Anonymous activity B", 7.0));
        assert!(frame(&mut cards, &mut root_focus, &mut popup_focus, 3.0, Some((row, empty)),
            true, false, "Fixture contact B", "Anonymous activity B").0.is_some());
        assert_eq!(cards.iter().map(|card| card.until).collect::<Vec<_>>(), vec![5.0, 7.0]);
        let restored = frame(&mut cards, &mut root_focus, &mut popup_focus, 5.5, None,
            false, true, "Fixture contact B", "Anonymous activity B").0.expect("new toast returns to anchor");
        assert!(restored.right() >= normal.right()-1.0 && restored.top() <= normal.top()+1.0);
        assert_eq!(cards.len(), 1);
        assert!(frame(&mut cards, &mut root_focus, &mut popup_focus, 7.0, None,
            false, true, "Fixture contact B", "Anonymous activity B").0.is_none());
        assert!(cards.is_empty());
    }
}

#[cfg(test)]
#[test]
fn w52_global_toast_corner_uses_actual_header_first_row_switch_and_hud() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner::{self, BottomLeft, BottomRight, TopLeft, TopRight};
    let theme = Theme::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 1000.0));
    let rect = |l, t, r, b| Rect::from_min_max(egui::pos2(l, t), egui::pos2(r, b));
    let header = rect(0.0, 0.0, 1600.0, 80.0);
    let first_row = rect(420.0, 104.0, 1580.0, 174.0);
    let hud = rect(1160.0, 85.0, 1580.0, 143.0);
    let clock = rect(1440.0, 842.0, 1550.0, 922.0);
    let other_switch = rect(1360.0, 510.0, 1550.0, 568.0);
    let footer = rect(0.0, 940.0, 1600.0, 1000.0);
    let title = "W52 synthetic notice";
    let body = "Long anonymous synthetic status text must still be fully visible without covering the current controls.";
    for (scale, corner) in [1.0, 1.25, 1.42, 1.5].into_iter().flat_map(|s|
        [ToastCorner::default(), BottomRight, TopLeft, BottomLeft].map(move |c| (s, c)))
    {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut cards = vec![Toast::feedback_for_test(title, body, 5.0)];
        let focus_id = egui::Id::unique("w52-synthetic-toast-form-focus");
        let mut draft = String::new();
        let mut frame = |now: f64, cover: bool| {
            let mut measured = Rect::NOTHING;
            let mut pixels_per_point = 0.0;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                assert!(painted_launcher_notice_header(ui.ctx()).is_none());
                assert!(painted_notice_form(ui.ctx()).is_none());
                let focus = ui.put(rect(460.0, 460.0, 900.0, 500.0),
                    egui::TextEdit::singleline(&mut draft).id(focus_id));
                focus.request_focus();
                set_toast_top_inset(ui.ctx(), Some(40.0)); // older hint is not actual header
                set_launcher_notice_header(ui.ctx(), header);
                protect_visible_form_field(ui.ctx(), Some(first_row), None);
                protect_visible_form_field(ui.ctx(), Some(other_switch), Some(other_switch)); // subsequent visible row
                protect_visible_clock_toggle(ui.ctx(), clock);
                set_level_hud_exclusion(ui.ctx(), Some(hud));
                set_steam_chrome_footprint(ui.ctx(), footer, scale, Some(focus.rect), false);
                let stamp = painted_notice_form(ui.ctx()).unwrap();
                assert_eq!(stamp.first, Some(first_row));
                assert_eq!(stamp.switches, vec![other_switch]);
                let viewport = ui.ctx().content_rect();
                let lower = (viewport.bottom() - 48.0).min(footer.top() - 8.0);
                let inset = notice_header_inset(viewport, Some(header), Some(40.0), 8.0 * scale);
                let mut visual = ToastVisuals::compute(&theme, viewport.width(),
                    48.0_f32.max(viewport.bottom() - lower), scale, true, corner, inset);
                visual.title_size *= steam_notice_text_factor(ui.ctx());
                visual.body_size *= steam_notice_text_factor(ui.ctx());
                measured = measured_toast_stack(ui.ctx(), viewport, &visual, &select_visible_toasts(&cards, now, 1, true), true);
                pixels_per_point = ui.ctx().pixels_per_point();
                render_toasts(&mut cards, ui.ctx(), &theme, 48.0, scale, true, true, true,
                    corner, now, cover.then_some(screen));
                assert_eq!(ui.ctx().memory(|m| m.focused()), Some(focus_id));
            });
            textures.finish(&mut out);
            let mut seen_title = None;
            let mut seen_body = false;
            for shape in &out.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    if text.galley.job.text == title || text.galley.job.text == body {
                        assert!(!text.galley.elided);
                        let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                        assert!(shape.clip_rect.expand(0.01).contains_rect(ink));
                        for blocked in [header, first_row, hud, clock, other_switch, footer] {
                            assert!(!shape.clip_rect.shrink(0.01).intersects(blocked));
                        }
                        assert!(shape.clip_rect.top() >= header.bottom() + 8.0 * scale - 0.02);
                        assert!(shape.clip_rect.bottom() <= footer.top() - 8.0 + 0.02);
                        if text.galley.job.text == title {
                            seen_title = Some(shape.clip_rect);
                        } else {
                            seen_body = true;
                        }
                    }
                }
            }
            seen_title.filter(|_| seen_body).map(|clip| (clip, measured, pixels_per_point))
        };
        let _ = frame(0.5, false);
        let (clip, measured, ppp) = frame(1.0, false).expect("a complete clear slot must be painted");
        assert!(measured.is_finite() && measured.is_positive() && ppp.is_finite() && ppp > 0.0);
        if matches!(corner, TopLeft | TopRight) {
            assert!(clip.center().y < screen.center().y,
                "upper choice is not forced to bottom: scale={scale}, ppp={ppp}, corner={corner:?}, measured={measured:?}, clip={clip:?}");
        } else {
            assert!(clip.center().y > screen.center().y,
                "explicit bottom choice stays nearest bottom: scale={scale}, ppp={ppp}, corner={corner:?}, measured={measured:?}, clip={clip:?}");
        }
        assert!(frame(2.0, true).is_none()); // no room; never draw above a full cover
        assert!(frame(3.0, false).is_some());
        assert!(frame(5.0, false).is_none()); // no deadline extension
        drop(frame);
        assert!(cards.is_empty());
    }
}

#[cfg(test)]
#[test]
fn w52_notice_header_form_footprints_follow_current_viewport_pass() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let root = egui::ViewportId::ROOT;
    let child = egui::ViewportId::from_hash_of("toast-header-form-isolated");
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0));
    let header = Rect::from_min_max(screen.min, egui::pos2(960.0, 65.0));
    let row = Rect::from_min_max(egui::pos2(400.0, 90.0), egui::pos2(920.0, 135.0));
    for (vp, paint) in [(root, true), (child, false), (child, true), (root, false), (child, false)] {
        let mut raw = egui::RawInput { viewport_id: vp, screen_rect: Some(screen),
            time: Some(1.0), ..Default::default() };
        if vp != root {
            raw.viewports.insert(vp, egui::ViewportInfo { parent: Some(root), ..Default::default() });
        }
        let mut out = ctx.run_ui(raw, |ui| {
            assert!(painted_launcher_notice_header(ui.ctx()).is_none());
            assert!(painted_notice_form(ui.ctx()).is_none());
            assert_eq!(painted_controller_notice_top(ui.ctx()), [None; 5]);
            assert!(painted_controller_view_tabs(ui.ctx()).is_none());
            if paint {
                set_launcher_notice_header(ui.ctx(), header);
                protect_visible_form_field(ui.ctx(), Some(row), Some(row));
                let left = Rect::from_min_max(egui::pos2(20.0, 84.0), egui::pos2(64.0, 120.0));
                let right = Rect::from_min_max(egui::pos2(896.0, 84.0), egui::pos2(940.0, 120.0));
                protect_visible_controller_top(ui.ctx(), ControllerNoticeTop::LeftShoulder, left);
                protect_visible_controller_top(ui.ctx(), ControllerNoticeTop::RightShoulder, right);
                protect_visible_controller_top(ui.ctx(), ControllerNoticeTop::Help, Rect::NOTHING);
                assert_eq!(painted_controller_notice_top(ui.ctx()), [None, Some(left), Some(right), None, None]);
                let left_tab=Rect::from_min_max(egui::pos2(330.0,86.0),egui::pos2(480.0,130.0));
                let right_tab=Rect::from_min_max(egui::pos2(490.0,86.0),egui::pos2(640.0,130.0));
                protect_visible_controller_view_tabs(ui.ctx(),left_tab);
                protect_visible_controller_view_tabs(ui.ctx(),right_tab);
                protect_visible_controller_view_tabs(ui.ctx(),Rect::NOTHING);
                assert_eq!(painted_controller_view_tabs(ui.ctx()),Some(left_tab.union(right_tab)));
                assert_eq!(painted_controller_notice_top(ui.ctx()), [None, Some(left), Some(right), None, None]);
                assert!(painted_controller_notice_row(ui.ctx()).is_none(),"independent tabs are not the lower-row union");
                protect_visible_form_field(ui.ctx(), Some(Rect::NOTHING), Some(Rect::NOTHING));
                assert_eq!(painted_launcher_notice_header(ui.ctx()), Some(header));
                let f = painted_notice_form(ui.ctx()).unwrap();
                assert_eq!(f.first, Some(row));
                assert_eq!(f.switches, vec![row]);
            }
        });
        textures.finish(&mut out);
    }
}

#[cfg(test)]
#[test]
fn w50_toast_paint_receipts_isolate_same_context_viewports_and_retire_after_pass() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let root = egui::ViewportId::ROOT;
    let other = egui::ViewportId::from_hash_of("w50-toast-another-viewport");
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0));
    let panel = Rect::from_min_max(egui::pos2(540.0, 0.0), egui::pos2(960.0, 500.0));
    let row = Rect::from_min_max(egui::pos2(20.0, 350.0), egui::pos2(700.0, 430.0));
    for (vp, now, qam, controller) in [
        (root, 1.0, Some(panel), None),
        (other, 1.0, None, Some(row)),
        (root, 2.0, None, None),
        (other, 2.0, None, None),
    ] {
        let mut raw = egui::RawInput { viewport_id: vp, screen_rect: Some(view),
            time: Some(now), ..Default::default() };
        if vp != root {
            raw.viewports.insert(vp, egui::ViewportInfo { parent: Some(root), ..Default::default() });
        }
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx();
            assert_eq!(ctx.viewport_id(), vp);
            assert!(painted_qam_panel_rect(ctx).is_none());
            assert!(painted_controller_notice_row(ctx).is_none());
            if let Some(panel) = qam { reserve_qam_panel_rect(ctx, panel); }
            if let Some(row) = controller { protect_visible_controller_row(ctx, row); }
            // Invalid/no visible pixels cannot publish or overwrite a valid receipt.
            reserve_qam_panel_rect(ctx, Rect::NOTHING);
            protect_visible_controller_row(ctx, Rect::NOTHING);
            assert_eq!(painted_qam_panel_rect(ctx), qam);
            assert_eq!(painted_controller_notice_row(ctx), controller);
        });
        textures.finish(&mut out);
    }
}

#[cfg(test)]
#[test]
fn w50_toast_paint_receipts_both_surfaces_retire_on_recreated_viewport() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let root = egui::ViewportId::ROOT;
    let other = egui::ViewportId::from_hash_of("w50-toast-recreated-viewport");
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0));
    let panel = Rect::from_min_max(egui::pos2(540.0, 0.0), egui::pos2(960.0, 500.0));
    let row = Rect::from_min_max(egui::pos2(20.0, 350.0), egui::pos2(700.0, 430.0));
    for (vp, paint) in [(root, false), (other, true), (root, false), (other, false)] {
        let mut raw = egui::RawInput {
            viewport_id: vp,
            screen_rect: Some(view),
            ..Default::default()
        };
        if vp != root {
            raw.viewports.insert(vp, egui::ViewportInfo {
                parent: Some(root), ..Default::default()
            });
        }
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx();
            assert_eq!(ctx.viewport_id(), vp);
            assert!(painted_qam_panel_rect(ctx).is_none());
            assert!(painted_controller_notice_row(ctx).is_none());
            if paint {
                reserve_qam_panel_rect(ctx, panel);
                protect_visible_controller_row(ctx, row);
                assert_eq!(painted_qam_panel_rect(ctx), Some(panel));
                assert_eq!(painted_controller_notice_row(ctx), Some(row));
            }
        });
        textures.finish(&mut out);
    }
}

#[cfg(test)]
#[test]
fn w50_toast_paint_receipts_retire_across_actual_multipass_but_union_within_pass() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.options_mut(|opts| opts.max_passes = std::num::NonZeroUsize::new(2).unwrap());
    let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0));
    let panel = Rect::from_min_max(egui::pos2(540.0, 0.0), egui::pos2(960.0, 500.0));
    let panel_suffix = Rect::from_min_max(egui::pos2(500.0, 20.0), egui::pos2(750.0, 480.0));
    let row = Rect::from_min_max(egui::pos2(20.0, 350.0), egui::pos2(700.0, 430.0));
    let mut passes = 0;
    let mut out = ctx.run_ui(egui::RawInput {
        screen_rect: Some(view), ..Default::default()
    }, |ui| {
        let ctx = ui.ctx();
        assert_eq!(ctx.current_pass_index(), passes);
        assert!(painted_qam_panel_rect(ctx).is_none());
        assert!(painted_controller_notice_row(ctx).is_none());
        assert!(painted_settings_notice_target(ctx, false).is_none());
        assert!(painted_settings_notice_target(ctx, true).is_none());
        if passes == 0 {
            reserve_qam_panel_rect(ctx, panel);
            reserve_qam_panel_rect(ctx, panel_suffix);
            protect_visible_controller_row(ctx, row);
            protect_visible_settings_target(ctx, Rect::NOTHING);
            assert_eq!(painted_settings_notice_target(ctx, false), Some(Rect::NOTHING));
            protect_visible_settings_target(ctx, row);
            protect_visible_settings_popup(ctx, panel);
            assert_eq!(painted_settings_notice_target(ctx, false), Some(row));
            assert_eq!(painted_settings_notice_target(ctx, true), Some(panel));
            assert_eq!(painted_qam_panel_rect(ctx), Some(panel.union(panel_suffix)));
            assert_eq!(painted_controller_notice_row(ctx), Some(row));
            ctx.request_discard("verify discarded toast paint receipts retire");
        } else {
            reserve_qam_panel_rect(ctx, panel_suffix);
            assert_eq!(painted_qam_panel_rect(ctx), Some(panel_suffix));
            assert!(painted_controller_notice_row(ctx).is_none());
        }
        passes += 1;
    });
    textures.finish(&mut out);
    assert_eq!(passes, 2);
    assert!(painted_qam_panel_rect(&ctx).is_none());
    assert!(painted_controller_notice_row(&ctx).is_none());
    assert!(painted_settings_notice_target(&ctx, false).is_none());
    assert!(painted_settings_notice_target(&ctx, true).is_none());
}

#[cfg(test)]
#[test]
fn m29l_left_drawer_toasts_replay_real_paint_and_keep_deadline() {
    use crate::app::Toast;
    use crate::bigpicture::focus::{Focus, Scroller};
    use crate::bigpicture::steam_ui::main_menu::{
        MainMenuModel, MainMenuRoute, MainMenuScope, MainMenuSelection,
        build_idle_menu_rows, draw_with_shortcut,
    };
    use crate::bigpicture::system::notif_rules::ToastCorner::{BottomLeft, TopLeft, TopRight};

    let title = "Fixture notice";
    let body = "Original deadline";
    let theme = Theme::default();
    let model = MainMenuModel {
        active_route: MainMenuRoute::Home,
        running_game: None,
        settings_update_pending: false,
    };
    let rows = build_idle_menu_rows(&model);
    for (width, scale, corner, expect_room) in [
        (1280.0, 1.0, TopLeft, true),
        (1280.0, 1.0, BottomLeft, true),
        (640.0, 1.42, BottomLeft, true),
        (340.0, 1.42, TopLeft, false),
        (1280.0, 1.0, TopRight, true),
    ] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 720.0));
        let aperture = Rect::from_min_max(egui::pos2(0.0, 24.0), screen.max - vec2(0.0, 36.0));
        let mut cards = vec![Toast::feedback_for_test(title, body, 5.0)];
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let mut frame = |now, extent: Option<f32>, reduced| {
            let mut drawer = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                ..Default::default()
            }, |ui| {
                assert!(painted_left_drawer_rect(ui.ctx()).is_none());
                if let Some(extent) = extent {
                    focus.begin_drawer(ui, None, false, |_| false, true);
                    let (action, _) = draw_with_shortcut(
                        &mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                        ui, screen, scale, extent, 0.0, false, true, false, false,
                        &model, None, None, Some(aperture), true,
                    );
                    assert!(action.is_none());
                }
                drawer = painted_left_drawer_rect(ui.ctx());
                render_toasts(&mut cards, ui.ctx(), &theme, 48.0, scale, true,
                    reduced, true, corner, now, None);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let painted = |label: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    Some((text.pos.x, shape.clip_rect, ink))
                }
                _ => None,
            });
            if extent == Some(1.0) && width >= 640.0 {
                assert!(painted(&rows[0].label).is_some(), "actual Home row");
                assert!(painted(&rows[7].label).is_some(), "actual Power row");
            }
            let toast = painted(title);
            let details = painted(body);
            assert_eq!(toast.is_some(), details.is_some(), "complete notice or no notice");
            for (_, clip, ink) in [toast, details].into_iter().flatten() {
                assert!(ink.is_positive() && clip.expand(0.01).contains_rect(ink), "complete text ink");
            }
            (drawer, toast)
        };
        let _ = frame(0.1, None, true); // Let the toast Area measure once.
        let (_, baseline) = frame(0.2, None, true);
        let (baseline_x, _, _) = baseline.expect("unobstructed configured corner");
        let mut last_right = 0.0;
        for (now, extent) in [(0.28, 0.3), (0.40, 0.7), (0.65, 1.0)] {
            let (drawer, toast) = frame(now, Some(extent), false);
            let drawer = drawer.expect("real drawer geometry during the sweep");
            assert!(aperture.contains_rect(drawer));
            assert!(drawer.right() > last_right);
            last_right = drawer.right();
            if corner == TopRight {
                let (x, _, ink) = toast.expect("clear custom corner");
                assert!(!ink.intersects(drawer));
                if now >= 0.40 {
                    assert!((x - baseline_x).abs() < 4.0, "clear corner unchanged after entry");
                }
            } else if let Some((_, clip, ink)) = toast {
                assert!(!ink.intersects(drawer));
                assert!(clip.left() >= drawer.right(), "card clip must clear the drawer");
            } else if expect_room {
                panic!("available complete notice slot");
            }
            if extent == 1.0 && !expect_room {
                assert!(toast.is_none(), "no room must suppress paint");
            }
        }
        let (closing, toast) = frame(1.0, Some(0.45), false);
        let closing = closing.expect("visible closing strip");
        assert!(closing.right() < last_right);
        if let Some((_, _, ink)) = toast {
            assert!(!ink.intersects(closing));
        }
        assert!(frame(1.1, Some(0.0), true).0.is_none());
        let (drawer, restored) = frame(3.0, None, true);
        assert!(drawer.is_none());
        assert!((restored.expect("unexpired notice restored").0 - baseline_x).abs() < 4.0);
        assert!(frame(5.0, None, true).1.is_none());
        assert!(cards.is_empty(), "neither occlusion nor closing renews the deadline");
    }
}

#[test]
fn w50_qam_toast_actual_slot_avoids_panel_motion_and_restores_corner_without_new_ttl() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let theme = Theme::default();
    for (scale, width) in [(1.0, 1280.0), (1.3, 1600.0), (1.5, 1920.0), (1.42, 1920.0)] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let other = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, 980.0));
        let footer = Rect::from_min_max(egui::pos2(0.0, 900.0), screen.max);
        let slab = |left| Rect::from_min_max(egui::pos2(left, 0.0), egui::pos2(width + 200.0, 900.0));
        let mut cards = vec![Toast::feedback_for_test("W50 QAM synthetic notice", "Original time", 5.0)];
        let editor = egui::Id::unique("w50-toast-existing-focus");
        let mut value = String::new();
        let mut frame = |now, panel: Option<Rect>, reduced| {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                let focus = ui.add(egui::TextEdit::singleline(&mut value).id(editor));
                focus.request_focus();
                if let Some(panel) = panel {
                    reserve_qam_panel_rect(ui.ctx(), panel);
                    assert_eq!(painted_qam_panel_rect(ui.ctx()), Some(panel.intersect(screen)));
                } else {
                    assert!(painted_qam_panel_rect(ui.ctx()).is_none());
                }
                assert!(painted_qam_panel_rect(&other).is_none());
                set_steam_chrome_footprint(ui.ctx(), footer, scale, Some(focus.rect), false);
                render_toasts(&mut cards, ui.ctx(), &theme, 48.0, scale, true,
                    reduced, true, ToastCorner::BottomRight, now, None);
                assert_eq!(ui.ctx().memory(|m| m.focused()), Some(editor));
            });
            textures.finish(&mut out);
            let painted = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "W50 QAM synthetic notice" => {
                    Some((text.pos.x, shape.clip_rect))
                }
                _ => None,
            });
            painted
        };
        let initial = slab(width * 0.85);
        let _ = frame(0.10, Some(initial), false); // Area warm-up
        for (now, panel) in [(0.15, initial), (0.5, slab(width * 0.60)), (1.0, slab(width * 0.82))] {
            let (x, clip) = frame(now, Some(panel), false).expect("complete left slot must paint");
            assert!(x < panel.left());
            assert!(clip.right() < panel.left());
            assert!(clip.bottom() <= footer.top() - 8.0);
        }
        assert!(frame(2.0, Some(slab(100.0)), true).is_none()); // too narrow: no painted card
        let _ = frame(3.0, None, true); // close; normal anchor remeasures
        let (x, _) = frame(4.0, None, true).expect("original corner restored before expiry");
        assert!(x > width * 0.60);
        assert!(frame(5.0, None, true).is_none());
        assert!(cards.is_empty());
    }
}

#[cfg(test)]
#[test]
fn w52_keyboard_notice_replacement_free_slot_and_same_deadline() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    use KeyboardNoticeRegion as R;
    for dpr in [1.0,1.42,1.5] {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme=Theme::default();
        let screen=Rect::from_min_size(egui::pos2(0.0,0.0), vec2(1200.0,900.0));
        let old=Rect::from_min_max(egui::pos2(640.0,0.0),egui::pos2(1200.0,280.0));
        let resized=Rect::from_min_max(egui::pos2(700.0,30.0),egui::pos2(1190.0,310.0));
        let back=Rect::from_min_max(egui::pos2(100.0,600.0),egui::pos2(230.0,660.0));
        let mut cards=vec![Toast::feedback_for_test("Synthetic keyboard notice","Same deadline",5.0)];
        let mut frame=|now, open:bool, clear:bool|{
            let mut raw=egui::RawInput{screen_rect:Some(screen),time:Some(now),..Default::default()};
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(dpr);
            let mut out=ctx.run_ui(raw,|ui|{
                assert_eq!(painted_keyboard_notice_regions(ui.ctx()),[None;4]);
                if open {
                    set_keyboard_notice_region(ui.ctx(),R::PreviewKeys,Some(old));
                    set_keyboard_notice_region(ui.ctx(),R::PreviewKeys,Some(resized));
                    set_keyboard_notice_region(ui.ctx(),R::PreviewBack,Some(back));
                    assert_eq!(painted_keyboard_notice_regions(ui.ctx()),[Some(resized),Some(back),None,None]);
                    if clear {
                        set_keyboard_notice_region(ui.ctx(),R::PreviewKeys,None);
                        set_keyboard_notice_region(ui.ctx(),R::PreviewBack,None);
                        assert_eq!(painted_keyboard_notice_regions(ui.ctx()),[None;4]);
                    }
                }
                let focus=ctx.memory(|mem|mem.focused());
                render_toasts(&mut cards,ui.ctx(),&theme,48.0,1.5,true,true,true,
                    ToastCorner::TopRight,now,None);
                assert_eq!(ctx.memory(|mem|mem.focused()),focus);
                assert!(painted_keyboard_rect(ui.ctx()).is_none());
            });
            textures.finish(&mut out);
            let result=out.shapes.iter().find_map(|shape|match &shape.shape{
                egui::Shape::Text(text) if text.galley.job.text=="Synthetic keyboard notice" =>
                    Some((text.pos,shape.clip_rect)),
                _=>None
            });
            result
        };
        let _=frame(0.5,false,false);
        let normal=frame(1.0,false,false).expect("normal toast").0;
        let (_,clip)=frame(2.0,true,false).expect("complete toast moved to available slot");
        assert!(!clip.shrink(0.01).intersects(resized) && !clip.shrink(0.01).intersects(back));
        let _=frame(3.0,true,true);
        assert_eq!(frame(4.0,false,false).expect("corner restored").0,normal);
        assert!(frame(5.0,false,false).is_none());
        assert!(cards.is_empty());
    }
}

#[cfg(test)]
#[test]
fn w50_controller_protected_painted_row_avoids_toast_without_focus_or_deadline_change() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let theme = Theme::default();
    let screen = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(1200.0, 900.0));
    let row = Rect::from_min_max(egui::pos2(560.0, 760.0), egui::pos2(1040.0, 854.0));
    let disjoint = row.translate(vec2(0.0, -600.0));
    let mut cards = vec![Toast::feedback_for_test("W50 controller synthetic", "Unchanged deadline", 5.0)];
    let mut frame = |now, protected_row: Option<Rect>| {
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(now), ..Default::default()
        }, |ui| {
            if let Some(row) = protected_row {
                protect_visible_controller_row(ui.ctx(), row);
                assert_eq!(painted_controller_notice_row(ui.ctx()), Some(row));
            } else {
                assert!(painted_controller_notice_row(ui.ctx()).is_none());
            }
            // Even the disabled gyro row owns no focus. Publishing its
            // actual paint must not create a focusable widget/response.
            let focus_before = ui.ctx().memory(|mem| mem.focused());
            render_toasts(&mut cards, ui.ctx(), &theme, 48.0, 1.0, true,
                true, true, ToastCorner::BottomRight, now, None);
            assert_eq!(ui.ctx().memory(|mem| mem.focused()), focus_before);
        });
        textures.finish(&mut out);
        let painted = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "W50 controller synthetic" =>
                Some((text.pos, shape.clip_rect)),
            _ => None,
        });
        painted
    };
    let _ = frame(0.5, None);
    let original = frame(1.0, None).expect("ordinary corner toast").0;
    let unchanged = frame(1.5, Some(disjoint)).expect("disjoint row keeps toast").0;
    assert_eq!(original, unchanged);
    let (_, clip) = frame(2.0, Some(row)).expect("collision has complete clear slot");
    assert!(!clip.shrink(0.01).intersects(row));
    assert!(frame(3.0, Some(screen)).is_none());
    let _ = frame(3.5, None);
    assert_eq!(frame(4.0, None).expect("row gone restores original").0, original);
    assert!(frame(5.0, None).is_none());
    assert!(cards.is_empty());
}

#[cfg(test)]
fn w52_controller_top_single_painted_control_avoids_toast(control: ControllerNoticeTop, gear: Option<Rect>) {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    #[derive(Clone, Copy, Debug)]
    struct Painted {
        card: Rect, card_clip: Rect, title_clip: Rect, body_clip: Rect,
        title_ink: Rect, body_ink: Rect,
    }
    // An egui Area starts with the viewport clip, not its actual card rect.
    // Read the actual framed background (possibly nested with its shadow)
    // that contains both real text meshes, not the unrelated broad clip.
    fn painted_card(shape: &egui::Shape, ink: Rect) -> Option<Rect> {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| painted_card(s, ink)),
            egui::Shape::Rect(r) if r.stroke.width > 0.0 && r.fill.a() > 0
                && r.rect.expand(0.01).contains_rect(ink) && r.rect.width() < 900.0 => Some(r.rect),
            _ => None,
        }
    }
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let theme = Theme::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
    let title = "Synthetic arrow collision";
    let body = "Same lifetime";
    let color = egui::Color32::from_rgb(211, 53, 137);
    let mut cards = vec![Toast::feedback_for_test(title, body, 5.0)];
    let focus_id = egui::Id::unique("w52-controller-top-existing-editor");
    let mut value = String::new();
    let mut frame = |cards: &mut Vec<Toast>, now, protected: Option<Rect>, reduced| {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
            assert_eq!(painted_controller_notice_top(ui.ctx()), [None; 5]);
            // UIW75's device gear is below the real taller launcher header;
            // use its observed public control region in the gear-only case.
            let header_bottom = if gear.is_some() { 183.0 } else { 60.0 };
            set_launcher_notice_header(ui.ctx(), Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1920.0, header_bottom)));
            set_steam_chrome_footprint(ui.ctx(), Rect::from_min_max(egui::pos2(0.0, 1010.0), screen.max), 1.0, None, false);
            let focus = ui.add(egui::TextEdit::singleline(&mut value).id(focus_id));
            focus.request_focus();
            if let Some(r) = protected {
                if gear.is_some() {
                    ui.painter().rect_filled(r, egui::CornerRadius::same(4), color);
                } else {
                    let a = egui::pos2(r.left() + 1.0, r.top() + 1.0);
                    let b = egui::pos2(r.right() - 1.0, r.center().y);
                    let c = egui::pos2(r.left() + 1.0, r.bottom() - 1.0);
                    let stroke = egui::Stroke::new(2.0, color);
                    ui.painter().line_segment([a, b], stroke);
                    ui.painter().line_segment([b, c], stroke);
                }
                protect_visible_controller_top(ui.ctx(), control, r);
                let mut expected = [None; 5];
                expected[if gear.is_some() { 4 } else { 3 }] = Some(r);
                assert_eq!(painted_controller_notice_top(ui.ctx()), expected);
            }
            let focused = ui.ctx().memory(|mem| mem.focused());
            render_toasts(cards, ui.ctx(), &theme, 48.0, 1.42, true, reduced, true, ToastCorner::TopRight, now, None);
            assert_eq!(ui.ctx().memory(|mem| mem.focused()), focused);
            assert_eq!(focused, Some(focus_id));
        });
        textures.finish(&mut out);
        // A real synthetic control shape is on screen; not merely an
        // arbitrary reservation with no actual paint receipt.
        if let Some(r) = protected {
            let mut count = 0;
            for shape in &out.shapes {
                let ink = match &shape.shape {
                    egui::Shape::Rect(rect) if gear.is_some() && rect.fill == color => Some(rect.rect),
                    egui::Shape::LineSegment { points, stroke } if gear.is_none() && stroke.color == color =>
                        Some(Rect::from_two_pos(points[0], points[1]).expand(stroke.width * 0.5)),
                    _ => None,
                };
                if let Some(ink) = ink {
                    assert!(r.expand(0.01).contains_rect(ink));
                    assert!(shape.clip_rect.expand(0.01).contains_rect(ink));
                    count += 1;
                }
            }
            assert_eq!(count, if gear.is_some() { 1 } else { 2 });
        }
        let text = |wanted: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == wanted => {
                assert!(!text.galley.elided);
                let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                assert!(shape.clip_rect.expand(0.01).contains_rect(ink));
                Some((ink, shape.clip_rect))
            }
            _ => None,
        });
        let title_paint = text(title);
        let body_paint = text(body);
        let found = match (title_paint, body_paint) {
            (Some((title_ink, title_clip)), Some((body_ink, body_clip))) => {
                let ink = title_ink.union(body_ink);
                let (card, card_clip) = out.shapes.iter().find_map(|shape|
                    painted_card(&shape.shape, ink).map(|r| (r, shape.clip_rect)))
                    .expect("actual framed card containing both real text meshes");
                assert!(card_clip.expand(0.01).contains_rect(card),
                    "complete framed card at {now}s, protected={protected:?}, reduced={reduced}, card={card:?}, clip={card_clip:?}, ppp={}", out.pixels_per_point);
                Some(Painted { card, card_clip, title_clip, body_clip, title_ink, body_ink })
            }
            (None, None) => None,
            _ => panic!("a toast must not paint only a partial title/body"),
        };
        found
    };
    let _ = frame(&mut cards, 0.5, None, true);
    let initial = frame(&mut cards, 1.0, None, true).expect("actual baseline toast");
    assert_eq!(initial.title_clip, screen, "unscoped Area clipping is the viewport, not the toast card");
    assert!(!initial.card.contains(initial.title_clip.center()));
    let obstacle = gear.unwrap_or_else(|| Rect::from_center_size(initial.card.center(), egui::vec2(16.0, 24.0)));
    assert!(initial.card.shrink(0.01).intersects(obstacle), "actual initial card must collide with the painted control");
    if gear.is_none() { assert!(initial.card.contains_rect(obstacle)); }
    let clear = |moved: Painted| {
        assert!(!moved.card.shrink(0.01).intersects(obstacle));
        // Preserve the original strict clip assertion, now only after
        // a genuine collision forces a clipped, displaced stack.
        assert!(!moved.title_clip.shrink(0.01).intersects(obstacle));
        assert!(!moved.body_clip.shrink(0.01).intersects(obstacle));
        assert!(!moved.card_clip.shrink(0.01).intersects(obstacle));
        assert!(!moved.title_ink.intersects(obstacle) && !moved.body_ink.intersects(obstacle));
        assert_ne!(initial.card, moved.card);
    };
    let moved = frame(&mut cards, 2.0, Some(obstacle), true).expect("actual toast outside the control");
    clear(moved);
    clear(frame(&mut cards, 2.1, Some(obstacle), false).expect("ordinary motion keeps the control clear"));
    let _ = frame(&mut cards, 3.0, None, true);
    let restored = frame(&mut cards, 4.0, None, true).expect("off page restores original placement");
    assert_eq!(restored.card, initial.card);
    assert_eq!(restored.title_clip, initial.title_clip);
    clear(frame(&mut cards, 4.75, Some(obstacle), false).expect("exit fade still protects the control"));
    assert!(frame(&mut cards, 5.0, None, true).is_none());
    assert!(cards.is_empty());
}

#[cfg(test)]
#[test]
fn w52_controller_actual_browse_arrow_alone_moves_toast_and_retires_off_page() {
    w52_controller_top_single_painted_control_avoids_toast(ControllerNoticeTop::BrowseArrow, None);
}

#[cfg(test)]
#[test]
fn w52_controller_actual_device_gear_alone_moves_toast_and_retires_off_page() {
    let gear = Rect::from_min_max(egui::pos2(1471.0, 258.0), egui::pos2(1528.0, 315.0));
    w52_controller_top_single_painted_control_avoids_toast(ControllerNoticeTop::DeviceGear, Some(gear));
}

#[cfg(test)]
#[test]
fn w52_controller_top_notice_avoids_help_and_both_hints_without_union_or_new_focus() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let theme = Theme::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
    let rect = |l,t,r,b| Rect::from_min_max(egui::pos2(l,t), egui::pos2(r,b));
    let header = rect(0.0, 0.0, 1920.0, 60.0);
    let help = rect(1472.0, 71.0, 1529.0, 114.0);
    let left = rect(36.0, 94.0, 84.0, 126.0);
    let right = rect(1840.0, 94.0, 1888.0, 126.0);
    let lower = rect(1050.0, 760.0, 1900.0, 844.0);
    let arrow = rect(1500.0, 255.0, 1521.0, 281.0);
    let footer = rect(0.0, 1010.0, 1920.0, 1080.0);
    let title = "W52 synthetic controller top";
    let body = "Complete status remains visible";
    let mut cards = vec![Toast::feedback_for_test(title, body, 5.0)];
    let mut frame = |now, protected| {
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(now), ..Default::default()
        }, |ui| {
            let ctx = ui.ctx();
            assert_eq!(painted_controller_notice_top(ctx), [None; 5]);
            assert_eq!(painted_controller_notice_row(ctx), None);
            set_launcher_notice_header(ctx, header);
            set_steam_chrome_footprint(ctx, footer, 1.0, None, false);
            if protected {
                protect_visible_controller_top(ctx, ControllerNoticeTop::Help, help);
                protect_visible_controller_top(ctx, ControllerNoticeTop::LeftShoulder, left);
                protect_visible_controller_top(ctx, ControllerNoticeTop::RightShoulder, right);
                protect_visible_controller_top(ctx, ControllerNoticeTop::BrowseArrow, arrow);
                protect_visible_controller_row(ctx, lower);
                assert_eq!(painted_controller_notice_top(ctx), [Some(help), Some(left), Some(right), Some(arrow), None]);
                assert_eq!(painted_controller_notice_row(ctx), Some(lower));
            }
            let before = ctx.memory(|mem| mem.focused());
            render_toasts(&mut cards, ctx, &theme, 48.0, 1.42, true, true, true,
                ToastCorner::TopRight, now, None);
            assert_eq!(ctx.memory(|mem| mem.focused()), before);
        });
        textures.finish(&mut out);
        let mut seen_title = None;
        let mut seen_body = false;
        for shape in &out.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                if text.galley.job.text == title || text.galley.job.text == body {
                    assert!(!text.galley.elided);
                    assert!(shape.clip_rect.expand(0.01).contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2())));
                    if protected {
                        for blocked in [help, left, right, arrow, lower, header, footer] {
                            assert!(!shape.clip_rect.shrink(0.01).intersects(blocked));
                        }
                    }
                    if text.galley.job.text == title {
                        seen_title = Some((text.pos, shape.clip_rect));
                    } else { seen_body = true; }
                }
            }
        }
        seen_title.filter(|_| seen_body)
    };
    let _ = frame(0.5, false);
    let original = frame(1.0, false).expect("original top corner").0;
    let (moved, clip) = frame(2.0, true).expect("whole card avoids independent real controller regions");
    assert_ne!(moved, original);
    assert!(clip.center().y < screen.center().y);
    // The giant union would cover this entire chosen slot; only real
    // rectangles are obstacles, so the usable gaps remain available.
    assert!(clip.intersects(help.union(left).union(right).union(lower)));
    let _ = frame(3.0, false);
    assert_eq!(frame(4.0, false).expect("original corner restored").0, original);
    assert!(frame(5.0, false).is_none());
    drop(frame);
    assert!(cards.is_empty());
}

#[cfg(test)]
#[test]
fn w52_storage_capacity_toast_preserves_visible_ink_focus_and_deadline() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let theme = Theme::default();
    for (scale, width) in [(1.0, 1280.0), (1.42, 1920.0), (1.5, 620.0)] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let other = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, 980.0));
        let footer = Rect::from_min_max(egui::pos2(0.0, 900.0), screen.max);
        let mut cards = vec![Toast::feedback_for_test("W52 storage fixture", "Original deadline", 5.0)];
        let editor = egui::Id::unique("w52-storage-existing-focus");
        let mut value = String::new();
        let mut frame = |now, amounts: &[Rect]| {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                let focus = ui.add(egui::TextEdit::singleline(&mut value).id(editor));
                focus.request_focus();
                assert!(painted_storage_capacity_rects(ui.ctx()).is_empty());
                for &amount in amounts {
                    protect_visible_storage_capacity(ui.ctx(), amount);
                    protect_visible_storage_capacity(ui.ctx(), amount);
                }
                protect_visible_storage_capacity(ui.ctx(), Rect::NOTHING);
                assert_eq!(painted_storage_capacity_rects(ui.ctx()), amounts);
                assert!(painted_storage_capacity_rects(&other).is_empty());
                set_steam_chrome_footprint(ui.ctx(), footer, scale, Some(focus.rect), false);
                render_toasts(&mut cards, ui.ctx(), &theme, 48.0, scale, true,
                    true, true, ToastCorner::BottomRight, now, None);
                assert_eq!(ui.ctx().memory(|m| m.focused()), Some(editor));
            });
            textures.finish(&mut out);
            let title = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "W52 storage fixture" => {
                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    assert!(shape.clip_rect.contains_rect(ink), "title must not be clipped");
                    Some((text.pos, shape.clip_rect))
                }
                _ => None,
            });
            let body = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "Original deadline" => {
                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    assert!(shape.clip_rect.contains_rect(ink), "body must not be clipped");
                    Some(ink)
                }
                _ => None,
            });
            title.zip(body)
        };
        let _ = frame(0.25, &[]);
        let original = frame(0.5, &[]).expect("normal corner paints both lines").0.0;
        let disjoint = Rect::from_min_max(egui::pos2(width * 0.76, 100.0), egui::pos2(width - 16.0, 140.0));
        assert_eq!(frame(1.0, &[disjoint]).expect("disjoint amount keeps notice").0.0, original);
        // Several real-size, separate labels down the right side. On the
        // narrow screen the full-width toast does not fit beside the column.
        let amounts: Vec<_> = (0..12).map(|i| Rect::from_min_max(
            egui::pos2(width * 0.73, 30.0 + i as f32 * 74.0),
            egui::pos2(width - 16.0, 66.0 + i as f32 * 74.0),
        )).collect();
        let ((_, clip), body) = frame(2.0, &amounts).expect("entire notice still paints");
        assert!(body.is_positive());
        assert!(amounts.iter().all(|r| !clip.shrink(0.01).intersects(*r)));
        assert!(clip.bottom() <= footer.top() - 8.0);
        let scrolled = [amounts[10].translate(vec2(0.0, -280.0)), amounts[11].translate(vec2(0.0, -280.0))];
        let (_, body) = frame(2.5, &scrolled).expect("scroll updates current geometry");
        assert!(body.is_positive() && scrolled.iter().all(|r| !body.intersects(*r)));
        let _ = frame(3.0, &[]);
        assert_eq!(frame(4.0, &[]).expect("leaving restores the corner").0.0, original);
        assert!(frame(5.0, &[]).is_none());
        assert!(cards.is_empty());
    }
}

#[cfg(test)]
#[test]
fn w21_root_toast_avoids_current_banner_hud_focus_and_keeps_original_expiry() {
    use crate::app::Toast;
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let theme = Theme::default();
    let screen = Rect::from_min_max(egui::pos2(6.0, 10.0), egui::pos2(524.0, 665.0));
    let banner = Rect::from_min_max(screen.min, egui::pos2(screen.right(), 166.0));
    let hud = Rect::from_min_max(egui::pos2(screen.left(), 190.0), egui::pos2(68.0, 224.0));
    let focus = Rect::from_min_max(egui::pos2(screen.left(), 244.0), egui::pos2(80.0, 283.0));
    let footer = Rect::from_min_max(egui::pos2(screen.left(), 588.0), screen.max);

    for steam in [true, false] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut cards = vec![Toast::feedback_for_test("W21 synthetic toast", "original deadline", 5.0)];
        let mut paint = |now, rect| {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                if steam {
                    set_steam_chrome_footprint(ui.ctx(), footer, 1.42, Some(focus), false);
                    set_level_hud_exclusion(ui.ctx(), Some(hud));
                }
                render_toasts(&mut cards, ui.ctx(), &theme, 48.0, 1.0, steam, true, true,
                    ToastCorner::TopLeft, now, rect);
            });
            textures.finish(&mut out);
            let clip = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == "W21 synthetic toast" => {
                    Some(shape.clip_rect)
                }
                _ => None,
            });
            clip
        };
        let _ = paint(1.0, Some(banner));
        let clip = paint(2.0, Some(banner)).expect("a clear region exists");
        assert!(!clip.shrink(0.01).intersects(banner));
        if steam {
            assert!(!clip.shrink(0.01).intersects(hud));
            assert!(!clip.shrink(0.01).intersects(focus));
            assert!(clip.bottom() <= footer.top() - 8.0);
        }
        assert!(paint(3.0, Some(screen)).is_none()); // No room, no overlay.
        assert!(paint(4.0, Some(banner)).is_some()); // Still within original TTL.
        assert!(paint(5.0, None).is_none()); // Clear slot cannot resurrect the expired toast.
        assert!(cards.is_empty());
    }
}

#[cfg(test)]
#[test]
fn w12_feedback_duplicate_keeps_original_expiry_and_privacy_categories_separate() {
    use crate::app::Toast;
    let mut cards = vec![
        Toast::feedback_for_test("fixture notice", "same", 5.0),
        Toast::feedback_for_test("fixture notice", "same", 8.0),
        Toast::chat_for_test("fixture notice", "same", 8.0),
        Toast::feedback_for_test("fixture notice", "different", 9.0),
    ];
    coalesce_feedback(&mut cards, 3.0);
    assert_eq!(cards.iter().map(|t| t.until).collect::<Vec<_>>(), [5.0, 8.0, 9.0]);
    assert_eq!(steam_notice_elapsed_ms(&cards[0], 3.0), Some(3000));
    assert_eq!(steam_notice_elapsed_ms(&cards[0], 5.0), None);
    coalesce_feedback(&mut cards, 5.0);
    assert_eq!(cards.iter().map(|t| t.until).collect::<Vec<_>>(), [8.0, 9.0]);
}

#[cfg(test)]
#[test]
fn w49_same_text_verified_replays_are_distinct_by_scoped_job_only() {
    use crate::app::{ReplayFeedbackKey, Toast};
    let first = ReplayFeedbackKey::new(11, 22, 33, 44, 1);
    let second = ReplayFeedbackKey::new(11, 22, 33, 44, 2);
    let replay = |key, until| Toast::replay_feedback_for_test(key, "fixture saved", "30000 ms", until);
    let mut cards = vec![
        replay(first, 5.0),
        replay(second, 6.0),
        Toast::replay_feedback_for_test(first, "different text", "different duration", 8.0),
        replay(ReplayFeedbackKey::new(12, 22, 33, 44, 1), 6.1),
        replay(ReplayFeedbackKey::new(11, 23, 33, 44, 1), 6.2),
        replay(ReplayFeedbackKey::new(11, 22, 34, 44, 1), 6.3),
        replay(ReplayFeedbackKey::new(11, 22, 33, 45, 1), 6.4),
        Toast::feedback_for_test("fixture saved", "30000 ms", 7.0),
        Toast::feedback_for_test("fixture saved", "30000 ms", 8.0),
        Toast::chat_for_test("fixture saved", "30000 ms", 8.0),
        replay(second, f64::NAN),
    ];
    coalesce_feedback(&mut cards, 3.0);
    assert_eq!(cards.iter().map(|t| t.until).collect::<Vec<_>>(), [5.0, 6.0, 6.1, 6.2, 6.3, 6.4, 7.0, 8.0]);
    assert!(cards[0].replay_feedback_key() == Some(first));
    assert!(cards[1].replay_feedback_key() == Some(second));
    assert_eq!(cards[0].display_parts(true), cards[1].display_parts(true));
    assert!(cards[6].is_feedback() && cards[6].replay_feedback_key().is_none());
    assert!(!cards[7].is_feedback());
    coalesce_feedback(&mut cards, 5.0);
    assert_eq!(cards.iter().map(|t| t.until).collect::<Vec<_>>(), [6.0, 6.1, 6.2, 6.3, 6.4, 7.0, 8.0]);
}

#[cfg(test)]
#[test]
fn w52_verified_screenshot_tickets_keep_independent_deadlines_without_text_identity() {
    use crate::app::{ScreenshotNoticeReceipt, Toast};
    use std::num::NonZeroU64;
    let launch = std::time::Instant::now();
    let ticket = |serial| ScreenshotNoticeReceipt::Ticket(NonZeroU64::new(serial).unwrap());
    let shot = |receipt, until| Toast::scoped_screenshot_for_test(
        7, 1, 4, launch, receipt, "Saved", "", until);
    let mut cards = vec![
        shot(ticket(1), 5.0),
        shot(ticket(2), 6.0),
        Toast::scoped_screenshot_for_test(7, 1, 4, launch, ticket(1), "Changed", "source", 8.0),
        Toast::scoped_screenshot_for_test(7, 1, 5, launch, ticket(1), "Saved", "", 6.1),
        Toast::scoped_screenshot_for_test(8, 1, 4, launch, ticket(1), "Saved", "", 6.2),
        shot(ScreenshotNoticeReceipt::AdmittedNamed, 6.3),
        shot(ScreenshotNoticeReceipt::AdmittedNamed, 6.4),
        shot(ScreenshotNoticeReceipt::Anonymous, 7.0),
        shot(ScreenshotNoticeReceipt::Anonymous, 8.0),
        Toast::chat_for_test("Saved", "", 8.0),
        Toast::download_complete_for_test("Saved", "", 8.0),
        shot(ticket(3), f64::NAN),
    ];
    coalesce_feedback(&mut cards, 3.0);
    assert_eq!(cards.iter().map(|t| t.until).collect::<Vec<_>>(),
        [5.0, 6.0, 6.1, 6.2, 6.3, 6.4, 7.0, 8.0, 8.0]);
    assert_ne!(cards[0].screenshot_feedback_key(), cards[1].screenshot_feedback_key());
    assert_eq!(cards[0].display_parts(true), cards[1].display_parts(true));
    assert_eq!(steam_notice_elapsed_ms(&cards[0], 3.0), Some(3000));
    assert_eq!(steam_notice_elapsed_ms(&cards[1], 3.0), Some(2000));
    coalesce_feedback(&mut cards, 5.0);
    assert_eq!(cards.iter().map(|t| t.until).collect::<Vec<_>>(),
        [6.0, 6.1, 6.2, 6.3, 6.4, 7.0, 8.0, 8.0]);
}

#[cfg(test)]
#[test]
fn w12_steam_chrome_exclusions_expire_even_at_an_identical_ui_time() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let view = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 500.0));
    let footer = egui::Rect::from_min_max(egui::pos2(0.0, 450.0), view.max);
    let raw = || egui::RawInput { screen_rect: Some(view), time: Some(5.0), ..Default::default() };
    let mut out = ctx.run_ui(raw(), |ui| {
        set_steam_chrome_footprint(ui.ctx(), footer, 1.3, None, false);
        set_toast_top_inset(ui.ctx(), Some(54.0));
        set_level_hud_exclusion(ui.ctx(), Some(footer));
        assert_eq!(steam_footer_safe_rect(ui.ctx()), Some(footer));
        assert_eq!(steam_notice_text_factor(ui.ctx()), 1.3);
        assert_eq!(toast_top_inset(ui.ctx()), Some(54.0));
    });
    textures.finish(&mut out);
    let mut out = ctx.run_ui(raw(), |ui| {
        assert_eq!(steam_footer_safe_rect(ui.ctx()), None);
        assert_eq!(steam_notice_text_factor(ui.ctx()), 1.0);
        assert_eq!(toast_top_inset(ui.ctx()), None);
        assert_eq!(level_hud_exclusion(ui.ctx()), None);
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w12_properties_notice_does_not_cover_leading_rows_footer_or_hud() {
    use crate::bigpicture::system::notif_rules::ToastCorner::*;
    use egui::{Rect, pos2, vec2};
    let viewport = Rect::from_min_size(pos2(34.0, 19.0), vec2(900.0, 550.0));
    let focus = Rect::from_min_max(pos2(560.0, 393.0), pos2(885.0, 465.0));
    let preferred = Rect::from_min_size(pos2(600.0, 420.0), vec2(300.0, 80.0));
    let shown = protected_notice_slot(viewport, 520.0, 250.0, preferred, &[focus], 8.0, None).unwrap();
    assert!(shown.top() >= 250.0 && shown.bottom() <= 520.0);
    assert!(!shown.intersects(focus));
    assert!(protected_notice_slot(viewport, 290.0, 250.0, preferred, &[], 8.0, None).is_none());
    let header = Rect::from_min_max(viewport.min, pos2(viewport.right(), viewport.top() + 74.0));
    let inset = notice_header_inset(viewport, Some(header), Some(40.0), 8.0).unwrap();
    assert_eq!(inset, 82.0);
    assert_eq!(notice_header_inset(viewport, None, Some(74.0), 8.0), Some(74.0));
    for (corner, anchor) in [(TopRight, Align2::RIGHT_TOP), (TopLeft, Align2::LEFT_TOP),
        (BottomRight, Align2::RIGHT_BOTTOM), (BottomLeft, Align2::LEFT_BOTTOM)] {
        let v = ToastVisuals::compute(&Theme::default(), viewport.width(), 48.0, 1.0, true, corner, Some(inset));
        assert_eq!(v.anchor, anchor);
        if matches!(corner, TopRight | TopLeft) { assert_eq!(v.anchor_offset.y, inset); }
    }
}

/// Dialogs opened from a friend's menu.
#[derive(Clone)]
pub enum FriendDialog {
    Nickname { id: model::SteamId, text: String },
    Server { name: String, game: model::AppId, addr: String },
    Remove { id: model::SteamId, name: String },
    Block { id: model::SteamId, name: String },
}

/// Draw the open friend dialog, in the window it was opened from.
pub fn friend_dialogs(app: &mut SteamApp, ctx: &egui::Context) {
    let Some((vp, dialog)) = app.friend_dialog.clone() else { return };
    if vp != ctx.viewport_id() {
        return;
    }
    let t = app.prefs.theme.clone();
    let mut close = false;
    let mut keep = dialog.clone();
    // Fits narrow windows too (the Friends window can be ~300 px wide).
    let width = (ctx.content_rect().width() - 64.0).clamp(220.0, 400.0);
    ui::widgets::modal(ctx, egui::Id::unique("friend-dialog")).show(ctx, |ui| {
        ui.set_width(width);
        match &mut keep {
            FriendDialog::Nickname { id, text } => {
                ui.label(w::text_bold(t!("Add a nickname"), 17.0, t.text));
                ui.label(w::text(t!("Only you see it. Steam keeps it on all your devices."), 12.5, t.text_dim));
                ui.add_space(8.0);
                let r = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY).hint_text(t!("Nickname"))).with_edit_menu();
                w::autofocus(&r, true);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let save = w::button(ui, &t, None, t!("Save"), w::Kind::Primary, w::Size::Sm).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if save {
                        let nick = text.trim().to_string();
                        app.client.send(Command::SetNickname { steam_id: *id, nickname: (!nick.is_empty()).then_some(nick) });
                        close = true;
                    }
                    if w::button(ui, &t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            FriendDialog::Server { name, game, addr } => {
                let game_name = app.state.app_name(*game).unwrap_or_default().to_string();
                ui.add(egui::Label::new(w::text_bold(t!("{name}'s server", name = name), 17.0, t.text)).wrap());
                ui.label(w::text(&game_name, 12.5, t.text_dim));
                ui.add_space(8.0);
                match app.state.servers.get(addr.as_str()) {
                    None => {
                        ui.label(w::text(t!("Asking the server…"), 13.0, t.text_dim));
                    }
                    Some(Err(e)) => {
                        let msg = crate::builtin::library::format_generic_io_error(e);
                        ui.label(w::text(msg, 13.0, t.text_dim));
                    }
                    Some(Ok(s)) => {
                        egui::Grid::new("server-info").num_columns(2).spacing(vec2(14.0, 6.0)).show(ui, |ui| {
                            for (k, v) in [
                                (t!("Name"), s.name.clone()),
                                (t!("Map"), s.map.clone()),
                                (t!("Players"), format!("{} / {}{}", s.players, s.max_players, if s.bots > 0 { format!(" (+{} bots)", s.bots) } else { String::new() })),
                                (t!("Ping"), format!("{} ms", s.ping_ms)),
                                (t!("Anti-cheat"), if s.vac { "VAC".to_string() } else { "—".to_string() }),
                                (t!("Password"), if s.password { t!("Yes").to_string() } else { t!("No").to_string() }),
                            ] {
                                ui.label(w::caption_text(&t, k));
                                ui.add(egui::Label::new(w::text(v, 13.0, t.text)).truncate());
                                ui.end_row();
                            }
                        });
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(w::text(addr.as_str(), 12.5, t.text_dim));
                    if ui.small_button(t!("Copy")).clicked() {
                        ui.ctx().copy_text(addr.clone());
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if let Some(g) = app.local.games.iter().find(|g| g.app_id == *game) {
                        if w::button(ui, &t, Some(icons::PLAY), t!("Join"), w::Kind::Primary, w::Size::Sm).clicked() {
                            app.client.send(Command::Launch { app_id: *game, install_dir: g.install_dir.clone(), args: client::LaunchArgs::connect(format!("+connect {addr}")) });
                            close = true;
                        }
                    }
                    if w::button(ui, &t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        app.client.send(Command::QueryServer { addr: addr.clone() });
                    }
                    if w::button(ui, &t, None, t!("Close"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            FriendDialog::Remove { id, name } => {
                ui.add(egui::Label::new(w::text_bold(t!("Remove {name} from your friends?", name = name), 17.0, t.text)).wrap());
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if w::button(ui, &t, None, t!("Remove friend"), w::Kind::Danger, w::Size::Sm).clicked() {
                        app.client.send(Command::RemoveFriend { steam_id: *id });
                        close = true;
                    }
                    if w::button(ui, &t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            FriendDialog::Block { id, name } => {
                ui.add(egui::Label::new(w::text_bold(t!("Block all communication with {name}?", name = name), 17.0, t.text)).wrap());
                ui.add(egui::Label::new(w::text(t!("They'll be removed from your friends and can't message you or invite you."), 12.5, t.text_dim)).wrap());
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if w::button(ui, &t, None, t!("Block"), w::Kind::Danger, w::Size::Sm).clicked() {
                        app.client.send(Command::BlockFriend { steam_id: *id, block: true });
                        close = true;
                    }
                    if w::button(ui, &t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
        }
    });
    if close {
        app.friend_dialog = None;
    } else if let Some((_, d)) = &mut app.friend_dialog {
        *d = keep;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state(me: u64) -> client::State {
        let mut s = client::State::default();
        s.steam_id = me;
        s
    }

    fn assert_nav(target: NotificationTarget, expected_page: &str, expected_arg: Option<&str>) {
        match target {
            NotificationTarget::Action(Action::Navigate { page, arg }) => {
                assert_eq!(page, expected_page);
                assert_eq!(arg.as_deref(), expected_arg);
            }
            other => panic!("expected Navigate({expected_page:?}, {expected_arg:?}), got {other:?}"),
        }
    }

    fn live_inbox() -> (client::State, std::sync::Arc<()>) {
        let mut state = client::State::default();
        let ticket = std::sync::Arc::new(());
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::Notifications(Default::default()));
        state.apply(&client::Event::NotificationAccess { owner: 7, ticket: std::sync::Arc::downgrade(&ticket) });
        (state, ticket)
    }

    #[test]
    fn stale_notifications_cannot_open_external_or_native_targets() {
        let (mut state, live) = live_inbox();
        let web = model::Notification { kind: 9, ..Default::default() };
        let local = model::Notification { kind: 15, ..Default::default() };
        assert!(matches!(active_notification_target(&state, &web), NotificationTarget::Web(_)));
        drop(live);
        for n in [&web, &local] {
            assert!(matches!(active_notification_target(&state, n), NotificationTarget::None));
        }
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "demo".into() });
        assert!(state.notifications.is_none());
        state.apply(&client::Event::Notifications(Default::default()));
        assert!(matches!(active_notification_target(&state, &web), NotificationTarget::None));
        assert_nav(active_notification_target(&state, &local), "settings", Some("family"));
    }

    #[test]
    fn w52_friend_request_notice_requires_the_live_current_inbox_and_relationship() {
        use FriendRequestNotice::*;
        use model::Relationship;
        let (mut state, live) = live_inbox();
        let friend = 75;
        let notice = model::Notification { id: 11, kind: 5, from: Some(friend), time: 10, ..Default::default() };
        let name = "fixture-requester";
        state.personas.insert(friend, Persona { steam_id: friend, name: name.into(), ..Default::default() });
        state.notifications.as_mut().unwrap().items.push(notice.clone());
        state.friends.insert(friend, Relationship::RequestRecipient);
        assert_eq!(friend_request_notice(&state, &notice), Pending(friend));
        assert!(notification_text(&state, &notice).1.contains(name));
        assert!(notification_text(&state, &notice).1.ends_with(t!("Pending")));
        assert_nav(active_notification_target(&state, &notice), "community", Some("invites"));

        state.friends.insert(friend, Relationship::Friend);
        assert_eq!(friend_request_notice(&state, &notice), Accepted(friend));
        assert!(notification_text(&state, &notice).1.ends_with(t!("Friends")));
        assert_nav(active_notification_target(&state, &notice), "profile", Some(&friend.to_string()));

        for relationship in [Some(Relationship::None), Some(Relationship::RequestInitiator),
            Some(Relationship::Blocked), Some(Relationship::Ignored), None]
        {
            match relationship {
                Some(rel) => { state.friends.insert(friend, rel); }
                None => { state.friends.remove(&friend); }
            }
            let projection = friend_request_notice(&state, &notice);
            assert_eq!(projection, Unresolved);
            assert_eq!(projection.person(), None);
            let (_, label) = notification_text(&state, &notice);
            assert!(!label.contains(name));
            assert!(label.ends_with(t!("Unknown")));
            assert_nav(active_notification_target(&state, &notice), "community", Some("invites"));
        }

        state.friends.insert(friend, Relationship::Friend);
        state.personas.get_mut(&friend).unwrap().steam_id = friend + 1;
        assert!(!notification_text(&state, &notice).1.contains(name));
        let old_notice = model::Notification { time: 9, ..notice.clone() };
        assert_eq!(friend_request_notice(&state, &old_notice), Unresolved);
        assert_nav(active_notification_target(&state, &old_notice), "community", Some("invites"));
        let summary = model::Notification { kind: 5, ..Default::default() };
        assert_eq!(friend_request_notice(&state, &summary), Summary);
        assert_nav(active_notification_target(&state, &summary), "community", Some("invites"));
        state.apply(&client::Event::Link(client::Link::Offline));
        assert_eq!(friend_request_notice(&state, &notice), Unresolved);
        assert!(matches!(active_notification_target(&state, &notice), NotificationTarget::None));

        drop(live);
        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "other-fixture".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::Notifications(Default::default()));
        let other_live = std::sync::Arc::new(());
        state.apply(&client::Event::NotificationAccess { owner: 8, ticket: std::sync::Arc::downgrade(&other_live) });
        state.friends.insert(friend, Relationship::Friend);
        assert_eq!(friend_request_notice(&state, &notice), Unresolved);
        assert_nav(active_notification_target(&state, &notice), "community", Some("invites"));
    }

    #[test]
    fn w52_friend_request_notice_preserves_public_name_case_in_all_languages() {
        use FriendRequestNotice::*;
        use model::Relationship;
        let mut state = client::State::default();
        let owner = 7;
        let friend = 75;
        let epoch = 12;
        let alias = "private-fixture-alias";
        let notice = model::Notification { id: 11, kind: 5, from: Some(friend), time: 10, ..Default::default() };
        let live = std::sync::Arc::new(());
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner, epoch });
        state.apply(&client::Event::NotificationSnapshot {
            owner, login_epoch: epoch, refresh: 1, ticket: std::sync::Arc::downgrade(&live),
            data: model::Notifications { items: vec![notice.clone()], ..Default::default() },
        });
        assert!(state.notification_live());
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                for name in ["fixture-requester", "éclair", "ßeta", "玩家"] {
                    state.apply(&client::Event::Personas(vec![Persona {
                        steam_id: friend, name: name.into(), nickname: Some(alias.into()), ..Default::default()
                    }]));
                    for (relationship, projection, suffix) in [
                        (Relationship::RequestRecipient, Pending(friend), t!("Pending")),
                        (Relationship::Friend, Accepted(friend), t!("Friends")),
                    ] {
                        state.apply(&client::Event::Friends(vec![(friend, relationship)]));
                        assert_eq!(friend_request_notice(&state, &notice), projection);
                        let (icon, text) = notification_text(&state, &notice);
                        let event = t!("{name} sent you a friend request", name = name);
                        assert_eq!(icon, icons::USER_PLUS);
                        assert_eq!(text, format!("{event} · {suffix}"));
                        assert!(text.contains(name));
                        assert!(!text.contains(alias));
                    }
                    let stale = model::Notification { time: 9, ..notice.clone() };
                    assert_eq!(friend_request_notice(&state, &stale), Unresolved);
                    let text = notification_text(&state, &stale).1;
                    assert!(!text.contains(name) && !text.contains(alias));
                    assert!(text.ends_with(t!("Unknown")));
                }
            });
        }

        // A retired live ticket cannot expose even the current cached public
        // name. Foreign owner/epoch and unauthenticated guests stay redacted.
        let name = "fixture-lower";
        let person = Persona { steam_id: friend, name: name.into(), nickname: Some(alias.into()), ..Default::default() };
        state.apply(&client::Event::Personas(vec![person.clone()]));
        drop(live);
        assert_eq!(friend_request_notice(&state, &notice), Unresolved);
        assert!(!notification_text(&state, &notice).1.contains(name));
        assert!(matches!(active_notification_target(&state, &notice), NotificationTarget::None));

        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "other-fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 8, epoch: 13 });
        let foreign = std::sync::Arc::new(());
        state.apply(&client::Event::NotificationSnapshot {
            owner, login_epoch: epoch, refresh: 2, ticket: std::sync::Arc::downgrade(&foreign),
            data: model::Notifications { items: vec![notice.clone()], ..Default::default() },
        });
        state.apply(&client::Event::Personas(vec![person.clone()]));
        state.apply(&client::Event::Friends(vec![(friend, Relationship::Friend)]));
        assert!(!state.notification_live());
        assert_eq!(friend_request_notice(&state, &notice), Unresolved);
        let text = notification_text(&state, &notice).1;
        assert!(!text.contains(name) && !text.contains(alias));

        let mut guest = client::State::default();
        guest.apply(&client::Event::Personas(vec![person]));
        guest.apply(&client::Event::Friends(vec![(friend, Relationship::Friend)]));
        guest.apply(&client::Event::Notifications(model::Notifications {
            items: vec![notice.clone()], ..Default::default()
        }));
        assert_eq!(friend_request_notice(&guest, &notice), Unresolved);
        let text = notification_text(&guest, &notice).1;
        assert!(!text.contains(name) && !text.contains(alias));
        assert!(matches!(active_notification_target(&guest, &notice), NotificationTarget::None));
    }

    #[test]
    fn w53_desktop_friends_uses_current_category_and_pin_prefs() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "synthetic".into();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_epoch = 9;
        let mut prefs = crate::app::Prefs::default();
        assert!(prefs.toggle_favorite_friend(7, 8));
        assert!(prefs.set_favorite_friends_compact(7, false, true));
        let mut list = Vec::new();
        for (sid, name, presence, game) in [
            (8, "Pinned", Some(PersonaState::Online), None),
            (9, "Online", Some(PersonaState::Online), None),
            (10, "Offline", Some(PersonaState::Offline), None),
            (11, "Awaiting persona", None, None),
            (12, "Playing", Some(PersonaState::Online), Some(123)),
            (13, "Uncategorized", Some(PersonaState::Online), None),
        ] {
            let p = Persona { steam_id: sid, name: name.into(),
                nickname: (sid == 9).then(|| "nickname match".into()),
                state: presence.unwrap_or(PersonaState::Offline), game_app_id: game, ..Default::default() };
            if presence.is_some() { state.personas.insert(sid, p.clone()); }
            state.friends.insert(sid, model::Relationship::Friend);
            list.push(p);
        }
        let groups = ((7, 9, 0, 1), vec![
            friend_category_projection::Group {
                id: 258, name: "同名分类 Very long desktop heading to truncate safely".into(),
                members: vec![8, 9, 9, 10, 11, 12, 99],
            },
            friend_category_projection::Group {
                id: 2, name: "同名分类 Very long desktop heading to truncate safely".into(),
                members: vec![9, 10],
            },
        ]);
        let owner = desktop_friend_owner(&state, false);
        assert_eq!(owner, Some(7));
        assert_eq!(desktop_friend_owner(&state, true), None);
        assert!(desktop_friend_categories(&state).is_none(), "test fixture cannot forge a client receipt");

        for (hide_offline, hide_categorized) in [(false, false), (true, false), (true, true), (false, true)] {
            let old = prefs.friend_category_prefs(owner);
            let _ = prefs.set_friend_category_pref(7, true, old.hide_offline_in_categories, hide_offline);
            let _ = prefs.set_friend_category_pref(7, false, old.hide_categorized_in_main, hide_categorized);
            let sections = friend_sections(&state, &prefs, &list, "", owner, Some(&groups));
            assert!(sections[0].style.compact());
            assert_eq!(sections[0].rows.iter().map(|p| p.steam_id).collect::<Vec<_>>(), [8]);
            let category = |id| sections.iter().find(|s|
                matches!(s.style, FriendRowStyle::Category(_, group) if id == group)).unwrap();
            let first: Vec<_> = category(258).rows.iter().map(|p| p.steam_id).collect();
            let second: Vec<_> = category(2).rows.iter().map(|p| p.steam_id).collect();
            assert_eq!(first, if hide_offline { vec![8, 9, 11, 12] } else { vec![8, 9, 10, 11, 12] });
            assert_eq!(second, if hide_offline { vec![9] } else { vec![9, 10] });
            let ordinary: std::collections::BTreeSet<_> = sections.iter().skip(1)
                .filter(|s| matches!(s.style, FriendRowStyle::Standard))
                .flat_map(|s| s.rows.iter().map(|p| p.steam_id)).collect();
            assert!(ordinary.contains(&11) && ordinary.contains(&12) && ordinary.contains(&13));
            assert_eq!(ordinary.contains(&9), !hide_categorized);
            assert_eq!(ordinary.contains(&10), hide_offline || !hide_categorized);
        }
        let search = friend_sections(&state, &prefs, &list, "nickname match", owner, Some(&groups));
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].rows[0].steam_id, 9);

        for scale in [1.0, 1.5] {
            // Real narrow-window layout and pointer input through the same
            // section and row painter; no auth client or external image loader.
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(276.0, 560.0));
            // Model a panel clipped inside the screen without shrinking its
            // soft layout width. Rows must fit the usable area, not just screen.
            let viewport = screen.shrink2(vec2(8.0, 0.0));
            let theme = Theme::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut time = 0.0;
            let mut frame = |state: &client::State, fixture: &DesktopFriendCategories, events| {
                let owner = desktop_friend_owner(state, false);
                let sections = friend_sections(state, &prefs, &list, "", owner, Some(fixture));
                let mut rows = Vec::new();
                let mut clicked = None;
                let mut actions = Vec::new();
                time += 0.02;
                let mut input = egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), focused: true, events,
                    ..Default::default()
                };
                // Native DPI keeps the input screen rect valid even on the first
                // frame; set_pixels_per_point would request a zoom from old input.
                input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
                let mut out = ctx.run_ui(input, |ui| {
                    ui.set_clip_rect(viewport.intersect(ui.clip_rect()));
                    rows.clear();
                    clicked = paint_friend_sections(ui, &theme, false, &sections, |ui, p, style, column| {
                        let Some((response, _, _)) = paint_friend_row(ui, &theme, state, p, &mut actions, false, style, column,
                            FriendRowLabel::Desktop { owner, nickname_parens: prefs.friends_nickname_parens })
                        else { return false; };
                        rows.push((p.steam_id, style, response.id, response.rect, ui.clip_rect(), response.interact_rect));
                        friend_clicked(&response)
                    });
                });
                textures.with_frame(&mut out, |frame, out| {
                    assert_eq!(out.pixels_per_point, scale);
                    for &(_, _, _, rect, clip, hit) in &rows {
                        assert!(screen.x_range().contains(rect.left())
                            && screen.x_range().contains(rect.right()));
                        assert!(viewport.x_range().contains(rect.left())
                            && viewport.x_range().contains(rect.right()));
                        assert_eq!(hit, rect.intersect(clip));
                    }
                    let meshes = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                    assert!(meshes.iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                        if !m.indices.is_empty())));
                    for p in meshes {
                        if let egui::epaint::Primitive::Mesh(m) = p.primitive {
                            assert!(frame.image(m.texture_id).is_some(), "draw needs uploaded texture");
                        }
                    }
                });
                assert!(actions.is_empty(), "friend row click must not send or navigate to a game");
                (rows, clicked)
            };
            let (rows, _) = frame(&state, &groups, vec![]);
            let (favorite_height, a, b) = (
                rows.iter().find(|row| row.1.compact()).unwrap().3.height(),
                rows.iter().find(|row| row.0 == 9 && matches!(row.1, FriendRowStyle::Category(_, 258)))
                    .expect("first category header must leave its friend row in view"),
                rows.iter().find(|row| row.0 == 9 && matches!(row.1, FriendRowStyle::Category(_, 2)))
                    .expect("second category header must leave its friend row in view"),
            );
            assert!(favorite_height < a.3.height());
            assert!(a.4.contains_rect(a.3) && b.4.contains_rect(b.3),
                "both category rows must be fully in the real viewport at {scale}");
            assert!(a.3.bottom() < b.3.top());
            assert_ne!(a.2, b.2, "same name, same person, different full category IDs");
            let at = b.3.left_center() + vec2(10.0, 0.0);
            let pointer = |pos, pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(frame(&state, &groups, vec![egui::Event::PointerMoved(at), pointer(at, true)]).1, None);
            assert_eq!(frame(&state, &groups, vec![pointer(at, false)]).1, Some(9));

            let edge = b.3.left_center() + vec2(1.0, 0.0);
            assert_eq!(frame(&state, &groups, vec![egui::Event::PointerMoved(edge), pointer(edge, true)]).1, None);
            assert_eq!(frame(&state, &groups, vec![pointer(edge, false)]).1, Some(9));
            let clipped = egui::pos2(viewport.left() - 4.0, edge.y);
            assert_eq!(frame(&state, &groups, vec![egui::Event::PointerMoved(clipped), pointer(clipped, true)]).1, None);
            assert_eq!(frame(&state, &groups, vec![pointer(clipped, false)]).1, None,
                "the clipped strip must not activate a friend row at {scale}");

            assert_eq!(frame(&state, &groups, vec![]).1, None);
            assert_eq!(frame(&state, &groups, vec![egui::Event::PointerMoved(at), pointer(at, true)]).1, None);
            state.link = client::Link::Offline;
            let (offline, clicked) = frame(&state, &groups, vec![pointer(at, false)]);
            assert!(offline.iter().all(|row| !matches!(row.1, FriendRowStyle::Category(..))));
            assert_eq!(clicked, None, "stale category release must not click an ordinary fallback row");
            state.link = client::Link::Online;
            let reconnected = ((7, 9, 1, 1), groups.1.clone());
            let (recovered, _) = frame(&state, &reconnected, vec![]);
            assert!(recovered.iter().any(|row| row.0 == 9
                && matches!(row.1, FriendRowStyle::Category(_, 2)) && row.2 != b.2));
        }
        state.steam_id = 15;
        let guest = friend_sections(&state, &prefs, &list, "",
            desktop_friend_owner(&state, false), Some(&groups));
        assert!(guest.iter().all(|s| matches!(s.style, FriendRowStyle::Standard)));
    }

    #[test]
    fn w53_desktop_friend_labels_follow_saved_pref_not_peer_identity() {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "synthetic-a".into() });
        state.link = client::Link::Online;
        state.launch_epoch = 9;
        let mut prefs = crate::app::Prefs::default();
        let person = |id, profile: &str, alias: &str, game| Persona {
            steam_id: id, name: profile.into(), nickname: Some(alias.into()),
            state: PersonaState::Online, game_app_id: game, ..Default::default()
        };
        for p in [
            person(8, "Alpha", "Shared", Some(730)),
            person(9, "Bravo", "Shared", None),
            person(10, "Same", "Same", None),
            person(11, "", "Only alias", None),
            person(12, "Public", "   ", None),
        ] {
            state.friends.insert(p.steam_id, model::Relationship::Friend);
            state.personas.insert(p.steam_id, p);
        }
        state.unread.insert(8, 7);
        let list = state.friend_list();

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(310.0, 440.0));
        let theme = Theme::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut time = 0.0;
        let mut frame = |state: &client::State, prefs: &crate::app::Prefs, list: &[Persona], events| {
            let owner = desktop_friend_owner(state, false);
            let label = FriendRowLabel::Desktop { owner, nickname_parens: prefs.friends_nickname_parens };
            let sections = friend_sections(state, prefs, list, "", owner, None);
            let mut rows = Vec::new();
            let mut clicked = None;
            let mut actions = Vec::new();
            time += 0.02;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), focused: true, events,
                ..Default::default()
            }, |ui| {
                rows.clear();
                clicked = paint_friend_sections(ui, &theme, list.is_empty(), &sections, |ui, p, style, column| {
                    let Some((response, name, game)) = paint_friend_row(ui, &theme, state, p, &mut actions,
                        false, style, column, label)
                    else { return false; };
                    rows.push((p.steam_id, response.id, response.interact_rect, name, game));
                    friend_clicked(&response)
                });
            });
            textures.finish(&mut out);
            assert!(actions.is_empty(), "row presses must not trigger a message or a game link");
            (rows, clicked)
        };
        let find_row = |rows: &[(u64, egui::Id, Rect, String, Option<model::AppId>)], id| {
            let (_, response_id, rect, name, game) = rows.iter().find(|r| r.0 == id).unwrap();
            (*response_id, *rect, name.clone(), *game)
        };
        let off = frame(&state, &prefs, &list, vec![]).0;
        assert_eq!(find_row(&off, 8).2, "Shared");
        assert_eq!(find_row(&off, 9).2, "Shared");
        prefs.friends_nickname_parens = true;
        let on = frame(&state, &prefs, &list, vec![]).0;
        let (id, hit, name, game) = find_row(&on, 8);
        assert_eq!(id, find_row(&off, 8).0);
        assert_eq!(game, Some(730));
        assert_eq!(name, "Alpha (Shared)");
        assert_eq!(find_row(&on, 9).2, "Bravo (Shared)");
        assert_eq!(find_row(&on, 10).2, "Same");
        assert_eq!(find_row(&on, 11).2, "Only alias");
        assert_eq!(find_row(&on, 12).2, "Public");
        assert_ne!(id, find_row(&on, 9).0);
        assert!(hit.is_positive());
        assert_eq!(state.unread.get(&8), Some(&7));

        let pos = hit.left_center() + vec2(10.0, 0.0);
        let pointer = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(&state, &prefs, &list,
            vec![egui::Event::PointerMoved(pos), pointer(true)]).1, None);
        // Revoke A while it is down and render its stale snapshot as a
        // negative control. The live roster must no longer return it.
        state.friends.remove(&8);
        let remaining = state.friend_list();
        assert!(!remaining.iter().any(|p| p.steam_id == 8));
        let (live, stale_release) = frame(&state, &prefs, &remaining, vec![pointer(false)]);
        assert_eq!(stale_release, None);
        let target = find_row(&live, 9).1.left_center() + vec2(10.0, 0.0);
        let target_pointer = |pressed| egui::Event::PointerButton {
            pos: target, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(&state, &prefs, &remaining,
            vec![egui::Event::PointerMoved(target), target_pointer(true)]).1, None);
        assert_eq!(frame(&state, &prefs, &remaining, vec![target_pointer(false)]).1, Some(9));
        assert_eq!(find_row(&frame(&state, &prefs, &list, vec![]).0, 8).2, "Alpha");

        let old_label = FriendRowLabel::Desktop { owner: Some(7), nickname_parens: true };
        let old_peer = list.iter().find(|p| p.steam_id == 9).unwrap();
        state.apply(&client::Event::LoggedIn { steam_id: 20, account: "synthetic-b".into() });
        state.launch_epoch = 10;
        state.friends.insert(9, model::Relationship::Friend);
        state.personas.insert(9, person(9, "Bravo", "New alias", None));
        assert_eq!(old_label.name(&state, old_peer), "Bravo");
        let (_, _, name, _) = find_row(&frame(&state, &prefs, &list, vec![]).0, 9);
        assert_eq!(name, "Bravo (New alias)");
    }

    #[test]
    fn w52_friend_rows_follow_peer_and_hide_join_for_stale_presence() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_epoch = 9;
        state.friends.insert(8, model::Relationship::Friend);
        state.friends.insert(9, model::Relationship::Friend);
        let parent = egui::Id::new("friend-list-fixture");
        let mut first = Persona { steam_id: 8, name: "same".into(), state: PersonaState::Online,
            game_app_id: Some(730), ..Default::default() };
        let second = Persona { steam_id: 9, name: "same".into(), state: PersonaState::Online,
            game_app_id: Some(570), ..Default::default() };
        let old_id = friend_row_id(parent, &state, first.steam_id);
        assert_ne!(old_id, friend_row_id(parent, &state, second.steam_id));
        first.name = "renamed".into();
        assert_eq!(old_id, friend_row_id(parent, &state, first.steam_id));
        assert_eq!(current_friend_row_game(&state, &first, remote_friend_presence(&state, &first)), Some(730));
        for hidden in [PersonaState::Offline, PersonaState::Invisible] {
            first.state = hidden;
            assert_eq!(current_friend_row_game(&state, &first, remote_friend_presence(&state, &first)), None);
            assert_eq!(current_friend_row_game(&state, &second, remote_friend_presence(&state, &second)), Some(570));
        }
        state.link = client::Link::Offline;
        assert_eq!(current_friend_row_game(&state, &second, remote_friend_presence(&state, &second)), None);
        state.link = client::Link::Online;
        state.connection_attempt_floor += 1;
        assert_ne!(old_id, friend_row_id(parent, &state, first.steam_id));
        state.friends.remove(&second.steam_id);
        assert_eq!(current_friend_row_game(&state, &second, remote_friend_presence(&state, &second)), None);
    }

    #[test]
    fn w52_remote_presence_hides_game_only_delta_without_changing_self_status() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.phase = client::state::Phase::LoggedIn;
        let theme = Theme::default();
        let mut p = Persona { steam_id: 8, state: PersonaState::Offline,
            game_name: Some("fixture-game".into()), rich_status: Some("fixture-rich".into()),
            ..Default::default() };
        for hidden in [PersonaState::Offline, PersonaState::Invisible] {
            p.state = hidden;
            let projected = remote_friend_presence(&state, &p);
            assert!(!projected.online() && !projected.playing());
            assert_eq!(projected.color(&theme), theme.text_faint);
            assert_eq!(projected.text(&state, &p), t!("Offline"));
            assert_eq!(status_text(&state, &p), t!("Offline"));
        }
        p.state = PersonaState::Away;
        let visible = remote_friend_presence(&state, &p);
        assert!(visible.online() && visible.playing());
        assert_eq!(visible.color(&theme), theme.in_game);
        assert!(visible.text(&state, &p).contains("fixture-rich"));
        p.game_name = None;
        assert_eq!(remote_friend_presence(&state, &p).color(&theme), theme.away);
        p.state = PersonaState::Busy;
        assert_eq!(remote_friend_presence(&state, &p).color(&theme), theme.danger);

        state.link = client::Link::Offline;
        p.game_name = Some("fixture-game".into());
        let unknown = remote_friend_presence(&state, &p);
        assert_eq!(unknown, RemoteFriendPresence::Unknown);
        assert_eq!(unknown.text(&state, &p), t!("Unknown"));
        assert_eq!(unknown.color(&theme), theme.text_faint);
        let me = Persona { steam_id: state.steam_id, state: PersonaState::Invisible, ..Default::default() };
        assert_eq!(status_text(&state, &me), i18n::tr_dyn(PersonaState::Invisible.label()));
        assert_eq!(status_color(&theme, &me), theme.text_faint);
    }

    #[test]
    fn w52_bell_contact_is_same_unique_visible_typed_row() {
        let row = Rect::from_min_size(egui::pos2(25.0, 35.0), vec2(220.0, 60.0));
        let clip = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(400.0, 240.0));
        let key = BellKey::Notice(41);
        let at = row.center();
        let pointer = |pressed, pos| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let (down, early) = bell_contact_edges(&[pointer(true, at)], row, None, true);
        assert!(down.is_some() && !early);
        let w = BellRowWitness {key, rect: row, clip, focused: false, down};
        assert!(bell_full_rect(row, clip) && w.continues(key, row, clip));
        assert_eq!(bell_contact_edges(&[pointer(false, at)], row, w.down, true), (None, true));
        assert!(!w.continues(BellKey::Notice(43), row, clip));
        assert!(!w.continues(key, row.translate(vec2(0.0, 60.0)), clip));
        let clipped = clip.intersect(Rect::from_min_max(clip.min, egui::pos2(400.0, 80.0)));
        assert!(!bell_full_rect(row, clipped));
        assert!(!w.continues(key, row, clipped));
        assert_eq!(bell_contact_edges(&[pointer(false, at)], row, None, false), (None, false));
        assert_eq!(bell_contact_edges(&[egui::Event::PointerMoved(at + vec2(16.0, 0.0)), pointer(false, at)], row, down, true), (None, false));
        assert_eq!(bell_contact_edges(&[egui::Event::WindowFocused(false), pointer(false, at)], row, down, true), (None, false));

        let mut inbox = model::Notifications::default();
        let n = model::Notification { id: 41, ..Default::default() };
        inbox.items.push(n.clone());
        assert_eq!(bell_notice_key(&inbox, 41), Some(key));
        inbox.items.push(n);
        assert_eq!(bell_notice_key(&inbox, 41), None);
        assert_eq!(bell_notice_key(&inbox, 0), None);
    }

    #[test]
    fn w52_bell_touch_witness_cannot_turn_drag_or_another_finger_into_open() {
        let row = Rect::from_min_size(egui::pos2(15.0, 18.0), vec2(220.0, 55.0));
        let pos = row.center();
        let touch = |phase, id, pos| egui::Event::Touch {
            device_id: egui::TouchDeviceId(8), id: egui::TouchId(id), phase, pos, force: None,
        };
        let mouse = egui::Event::PointerButton {pos, button: egui::PointerButton::Primary,
            pressed: false, modifiers: egui::Modifiers::NONE };
        use egui::TouchPhase::{Cancel, End, Move, Start};
        let (down, _) = bell_contact_edges(&[touch(Start, 7, pos)], row, None, true);
        assert!(down.is_some());
        assert_eq!(bell_contact_edges(&[touch(End, 7, pos), mouse.clone()], row, down, true), (None, true));
        assert_eq!(bell_contact_edges(&[mouse], row, down, true), (down, false));
        assert_eq!(bell_contact_edges(&[touch(End, 9, pos)], row, down, true), (None, false));
        assert_eq!(bell_contact_edges(&[touch(Cancel, 7, pos)], row, down, true), (None, false));
        assert_eq!(bell_contact_edges(&[touch(Move, 7, pos + vec2(0.0, 14.0)), touch(End, 7, pos)], row, down, true), (None, false));
        assert_eq!(bell_contact_edges(&[touch(End, 7, pos), touch(End, 7, pos)], row, down, true), (None, false));
    }

    #[test]
    fn w52_bell_popup_visit_drops_old_ticket_and_geometry() {
        let ticket = std::sync::Arc::new(());
        let new_ticket = std::sync::Arc::new(());
        let scope = BellScope { owner: 7, epoch: 12, refresh: 81, ticket: Some(std::sync::Arc::downgrade(&ticket)) };
        let history = BellHistory { frame: 9, visit: 6, scope: scope.clone(), rows: vec![], open_failed: Some(BellKey::Notice(41)) };
        assert!(history.continues(10, &scope, false));
        assert!(!history.continues(10, &scope, true));
        assert!(!history.continues(11, &scope, false));
        assert!(!history.continues(10, &BellScope { owner: 8, ..scope.clone() }, false));
        assert!(!history.continues(10, &BellScope { epoch: 13, ..scope.clone() }, false));
        assert!(!history.continues(10, &BellScope { refresh: 82, ..scope.clone() }, false));
        assert!(!history.continues(10, &BellScope { ticket: Some(std::sync::Arc::downgrade(&new_ticket)), ..scope.clone() }, false));
        let reopened = BellFrame::new(10, Some(scope.clone()), Some(history.clone()), true);
        assert_eq!(reopened.visit(), 10);
        assert!(!reopened.open_failed(BellKey::Notice(41)));
        drop(ticket);
        assert!(!history.continues(10, &scope, false));
    }

    #[test]
    fn w52_bell_receipt_matrix_is_independent_of_explicit_read() {
        use client::NotificationReadStatus as Read;
        for (status, ready) in [(Read::Unread, true), (Read::Failed, true),
            (Read::Pending, false), (Read::Read, false), (Read::Unknown, false)] {
            assert_eq!(notification_read_ready(status), ready);
            assert!(!notification_read_after_open(false, status));
            assert_eq!(notification_read_after_open(true, status), ready);
        }
    }

    #[test]
    fn w53_desktop_bell_mark_all_requires_all_unread_in_visible_window() {
        let notice = |id: u64, time: u64, read: bool| model::Notification {
            id,
            time,
            read,
            ..Default::default()
        };
        let inbox = |items: Vec<model::Notification>, unread: u32| model::Notifications {
            items,
            unread,
            ..Default::default()
        };

        // 1) All unread within the 40-item visible window (even with >40 total items when overflow is read).
        let mut within_items: Vec<_> = (1..=45)
            .map(|i| notice(i, 1_000 - i, i > 40 || i % 2 == 0))
            .collect();
        let within_unread = within_items.iter().filter(|n| !n.read).count() as u32;
        assert!(within_unread > 0);
        let within = inbox(within_items.clone(), within_unread);
        assert!(bell_unread_cohort_visible(&within, BELL_VISIBLE_WINDOW));
        assert_eq!(bell_visible_items(&within, BELL_VISIBLE_WINDOW).len(), 40);

        // 2) An unread notification outside the 40-item visible window blocks Mark all as read.
        within_items[40].read = false; // 41st newest item (rank 40, outside 0..40)
        let outside = inbox(within_items, within_unread + 1);
        assert!(!bell_unread_cohort_visible(&outside, BELL_VISIBLE_WINDOW));

        // 3) Unsorted / late-arriving high-timestamp unread at raw index >= 40 is pinned to top of visible window.
        let mut unsorted_items: Vec<_> = (1..=44)
            .map(|i| notice(i, 100 + i, true))
            .collect();
        unsorted_items.push(notice(999, 5_000, false)); // raw index 44, newest timestamp
        // Equal-timestamp stability check: raw index 45 vs 46 both have time 4_000.
        unsorted_items.push(notice(801, 4_000, false));
        unsorted_items.push(notice(802, 4_000, true));
        let unsorted = inbox(unsorted_items, 2);
        let visible = bell_visible_items(&unsorted, BELL_VISIBLE_WINDOW);
        assert_eq!(visible.len(), 40);
        assert_eq!(visible[0].id, 999);
        assert_eq!(visible[1].id, 801);
        assert_eq!(visible[2].id, 802);
        assert!(bell_unread_cohort_visible(&unsorted, BELL_VISIBLE_WINDOW));

        // 4) Duplicate ID (even inside the 40-item window) blocks Mark all as read and single-row key.
        let dup = inbox(vec![notice(42, 500, false), notice(42, 400, true)], 1);
        assert!(!bell_unread_cohort_visible(&dup, BELL_VISIBLE_WINDOW));
        assert_eq!(bell_notice_key(&dup, 42), None);

        // 5) Zero ID (unread or read) blocks Mark all as read and single-row key.
        let zero_unread = inbox(vec![notice(0, 500, false), notice(7, 400, true)], 1);
        assert!(!bell_unread_cohort_visible(&zero_unread, BELL_VISIBLE_WINDOW));
        assert_eq!(bell_notice_key(&zero_unread, 0), None);
        let zero_read = inbox(vec![notice(7, 500, false), notice(0, 400, true)], 1);
        assert!(!bell_unread_cohort_visible(&zero_read, BELL_VISIBLE_WINDOW));

        // 6) Declared unread count mismatch or empty/all-read inbox cannot enable Mark all as read.
        let count_mismatch = inbox(vec![notice(7, 500, false)], 2);
        assert!(!bell_unread_cohort_visible(&count_mismatch, BELL_VISIBLE_WINDOW));
        let all_read = inbox(vec![notice(7, 500, true)], 0);
        assert!(!bell_unread_cohort_visible(&all_read, BELL_VISIBLE_WINDOW));
        assert!(!bell_unread_cohort_visible(&model::Notifications::default(), BELL_VISIBLE_WINDOW));

        // 7) BellFrame two-frame witness continues to guard BellKey::MarkAll alongside cohort visibility.
        let ticket = std::sync::Arc::new(());
        let scope = BellScope { owner: 7, epoch: 12, refresh: 81, ticket: Some(std::sync::Arc::downgrade(&ticket)) };
        let rect = Rect::from_min_size(egui::pos2(240.0, 12.0), vec2(120.0, 22.0));
        let clip = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(400.0, 240.0));
        let at = rect.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (down, early) = bell_contact_edges(&[pointer(true)], rect, None, true);
        assert!(down.is_some() && !early);
        let witness = BellRowWitness { key: BellKey::MarkAll, rect, clip, focused: false, down };
        let history = BellHistory { frame: 20, visit: 18, scope: scope.clone(), rows: vec![witness], open_failed: None };
        assert!(history.continues(21, &scope, false));
        assert!(witness.continues(BellKey::MarkAll, rect, clip));
        assert_eq!(bell_contact_edges(&[pointer(false)], rect, witness.down, true), (None, true));
    }

    #[test]
    fn notification_browser_only_closes_for_accepted_handoffs() {
        let (state, live) = live_inbox();
        let mut actions = Vec::new();
        for kind in [2, 9, 29] {
            let n = model::Notification { kind, ..Default::default() };
            for accepted in [false, true] {
                let mut calls = 0;
                let close = dispatch_notification(&state, &n, &mut actions, |url, ticket| {
                    calls += 1;
                    assert!(url.starts_with("https://steamcommunity.com/"));
                    assert!(ticket.ptr_eq(&std::sync::Arc::downgrade(&live)));
                    accepted
                });
                assert_eq!((close, calls), (accepted, 1));
            }
        }
        drop(live);
        let stale = model::Notification { kind: 9, ..Default::default() };
        assert!(!dispatch_notification(&state, &stale, &mut actions, |_, _| panic!("stale inbox")));
        assert!(actions.is_empty());
    }

    #[test]
    fn family_notifications_route_natively_to_settings_family() {
        let (state, _live) = live_inbox();
        for kind in 15..=21 {
            let n = model::Notification { kind, ..Default::default() };
            assert_nav(notification_target(&state, &n), "settings", Some("family"));
            let mut actions = Vec::new();
            assert!(dispatch_notification(&state, &n, &mut actions, |_, _| panic!("native action")));
            assert_eq!(actions.len(), 1);
            match &actions[0] {
                Action::Navigate { page, arg } => {
                    assert_eq!(page, "settings");
                    assert_eq!(arg.as_deref(), Some("family"));
                }
                other => panic!("expected Navigate, got {other:?}"),
            }
        }
    }

    #[test]
    fn native_notifications_route_to_expected_pages_and_dialogs() {
        let me = 76561197960265729;
        let friend = 76561197960265828;
        let mut state = test_state(me);
        state.friends.insert(friend, model::Relationship::Friend);
        let requester = 76561197960265829;
        state.friends.insert(requester, model::Relationship::RequestRecipient);

        // Kind 3: profile comment vs discussion reply vs thread URL.
        assert_nav(
            notification_target(&state, &model::Notification { kind: 3, from: Some(me), ..Default::default() }),
            "profile",
            Some(&me.to_string()),
        );
        assert_nav(
            notification_target(&state, &model::Notification { kind: 3, from: Some(friend), app_id: Some(570), ..Default::default() }),
            "discussions",
            Some("570"),
        );
        assert_nav(
            notification_target(
                &state,
                &model::Notification {
                    kind: 3,
                    from: Some(friend),
                    data: r#"{"url":"https://steamcommunity.com/app/570/discussions/0/123/"}"#.into(),
                    ..Default::default()
                },
            ),
            "thread",
            Some("https://steamcommunity.com/app/570/discussions/0/123/"),
        );

        // Kind 4: inventory item (handles None and Some(0) cleanly).
        assert_nav(
            notification_target(&state, &model::Notification { kind: 4, app_id: Some(730), ..Default::default() }),
            "inventory",
            Some(&format!("{me}/730")),
        );
        assert_nav(
            notification_target(&state, &model::Notification { kind: 4, app_id: Some(0), ..Default::default() }),
            "inventory",
            Some(&format!("{me}/753")),
        );

        // Kind 5: use a current inbox receipt, not an unauthenticated roster fixture.
        let (mut inbox, _live) = live_inbox();
        inbox.friends.insert(friend, model::Relationship::Friend);
        inbox.friends.insert(requester, model::Relationship::RequestRecipient);
        let pending = model::Notification { id: 51, kind: 5, from: Some(requester), ..Default::default() };
        let accepted = model::Notification { id: 52, kind: 5, from: Some(friend), ..Default::default() };
        inbox.notifications.as_mut().unwrap().items.extend([pending.clone(), accepted.clone()]);
        assert_nav(
            notification_target(&inbox, &model::Notification { kind: 5, ..Default::default() }),
            "community",
            Some("invites"),
        );
        assert_nav(
            notification_target(&inbox, &pending),
            "community",
            Some("invites"),
        );
        assert_nav(
            notification_target(&inbox, &accepted),
            "profile",
            Some(&friend.to_string()),
        );

        // Kind 6: store sale.
        assert_nav(notification_target(&state, &model::Notification { kind: 6, ..Default::default() }), "store", None);

        // Kind 7, 12, 22, 24: library game page.
        for kind in [7, 12, 22, 24] {
            assert_nav(
                notification_target(&state, &model::Notification { kind, app_id: Some(1145360), ..Default::default() }),
                "library",
                Some("1145360"),
            );
        }

        // Kind 8: wishlist sale (specific app or wishlist page).
        assert_nav(
            notification_target(&state, &model::Notification { kind: 8, app_id: Some(1145360), ..Default::default() }),
            "store",
            Some("app:1145360"),
        );
        assert_nav(
            notification_target(&state, &model::Notification { kind: 8, ..Default::default() }),
            "store",
            Some("wishlist"),
        );

        // Kind 11: support ticket.
        assert_nav(
            notification_target(&state, &model::Notification { kind: 11, ticket: Some("HTDEMO".into()), ..Default::default() }),
            "support",
            Some("ticket:HTDEMO"),
        );

        // Kind 13: chat message (specific friend opens chat; missing sender opens community).
        match notification_target(&state, &model::Notification { kind: 13, from: Some(friend), ..Default::default() }) {
            NotificationTarget::Action(Action::OpenChat(id)) => assert_eq!(id, friend),
            other => panic!("expected OpenChat, got {other:?}"),
        }
        assert_nav(notification_target(&state, &model::Notification { kind: 13, ..Default::default() }), "community", None);

        // Kind 25, 26: Steam Guard sign-in / mobile confirmation alerts -> settings/security.
        for kind in [25, 26] {
            assert_nav(
                notification_target(&state, &model::Notification { kind, ..Default::default() }),
                "settings",
                Some("security"),
            );
        }

        // Kind 27: game event -> hub news (or store when app missing).
        assert_nav(
            notification_target(&state, &model::Notification { kind: 27, app_id: Some(570), ..Default::default() }),
            "hub",
            Some("570/news"),
        );
        assert_nav(notification_target(&state, &model::Notification { kind: 27, ..Default::default() }), "store", None);

        // Kind 28: playtest invite -> store app page.
        assert_nav(
            notification_target(&state, &model::Notification { kind: 28, app_id: Some(1145360), ..Default::default() }),
            "store",
            Some("app:1145360"),
        );
    }

    #[test]
    fn web_fallback_and_noop_notifications() {
        let me = 76561197960265729;
        let state = test_state(me);

        match notification_target(&state, &model::Notification { kind: 2, ..Default::default() }) {
            NotificationTarget::Web(url) => assert_eq!(url, format!("https://steamcommunity.com/profiles/{me}/inventory/#pending_gifts")),
            other => panic!("expected Web, got {other:?}"),
        }
        for kind in [9, 29] {
            match notification_target(&state, &model::Notification { kind, ..Default::default() }) {
                NotificationTarget::Web(url) => assert_eq!(url, format!("https://steamcommunity.com/profiles/{me}/tradeoffers/")),
                other => panic!("expected Web, got {other:?}"),
            }
        }
        for kind in [1, 10, 14, 23, 30, 999] {
            assert!(matches!(
                notification_target(&state, &model::Notification { kind, ..Default::default() }),
                NotificationTarget::None
            ));
        }
    }

    #[test]
    fn privacy_mode_redacts_chat_notification_preview_text() {
        let me = 76561197960265729;
        let sender = 76561197960265730;
        let mut state = test_state(me);
        state.personas.insert(sender, model::Persona {
            steam_id: sender,
            name: "SecretFriend".into(),
            ..Default::default()
        });
        let chat_notif = model::Notification {
            id: 55,
            kind: 13,
            from: Some(sender),
            ..Default::default()
        };

        let (_, visible) = notification_preview_text(&state, &chat_notif, false);
        assert!(visible.contains("SecretFriend"));

        let (_, redacted) = notification_preview_text(&state, &chat_notif, true);
        assert!(!redacted.contains("SecretFriend"));
        assert!(!redacted.is_empty());
    }

    #[test]
    fn w120_shell_only_steam_game_mode_moves_the_real_redacted_toast() {
        use crate::bigpicture::system::notif_rules::ToastCorner;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let mut cards = vec![crate::app::Toast::chat_for_test("PRIVATE-SENDER", "PRIVATE-BODY", 5.0)];
        let label = i18n::tr_dyn("New chat messages");
        let mut frame = |now, steam, reduced, corner| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO, vec2(1000.0, 700.0))), ..Default::default() }, |ui| {
                render_toasts(&mut cards, ui.ctx(), &theme, 48.0, 1.0, steam, reduced, true, corner, now, None);
            });
            textures.finish(&mut out);
            let mut x = None;
            for shape in &out.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    let text = &t.galley.job.text;
                    assert!(!text.contains("PRIVATE"));
                    if text == &label { x = Some(t.pos.x); }
                }
            }
            x
        };
        let _ = frame(0.5, true, false, ToastCorner::BottomRight);
        for (corner, sign) in [(ToastCorner::BottomRight, 1.0), (ToastCorner::TopLeft, -1.0)] {
            let _ = frame(0.5, true, false, corner);
            let rest = frame(0.5, true, false, corner).unwrap();
            let entering = frame(0.15, true, false, corner).unwrap();
            assert!((entering - rest - sign * 30.4381).abs() < 0.05);
            assert_eq!(frame(0.15, true, true, corner), Some(rest));
            let desktop = frame(0.5, false, false, corner).expect("desktop toast remains visible");
            assert_eq!(frame(0.15, false, false, corner), Some(desktop));
        }
    }

    #[test]
    fn live_toast_popups_redact_chat_body_and_never_steal_or_trap_focus() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let editor_id = egui::Id::unique("focused-chat-input");
        let mut toasts = vec![
            crate::app::Toast::chat_for_test("SecretSender", "Top secret message", 10.0),
            crate::app::Toast::feedback_for_test("Screenshot saved", "App 570", 10.0),
        ];

        // Use a real focusable widget; the first pass measures the foreground Area.
        let mut input = String::new();
        let mut frame = |now, focus| {
            let mut out = ctx.run_ui(egui::RawInput { time: Some(now), ..Default::default() }, |ui| {
                let editor = ui.add(egui::TextEdit::singleline(&mut input).id(editor_id));
                if focus { editor.request_focus(); }
                render_toasts(&mut toasts, ui.ctx(), &theme, 48.0, 1.0, false, false, true,
                    crate::bigpicture::system::notif_rules::ToastCorner::BottomRight, now, None);
            });
            textures.finish(&mut out);
            out
        };
        let _ = frame(0.5, true);
        let out = frame(1.0, false);
        let texts: Vec<&str> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(!texts.iter().any(|t| t.contains("SecretSender")));
        assert!(!texts.iter().any(|t| t.contains("Top secret message")));
        assert!(texts.iter().any(|t| t.contains(&i18n::tr_dyn("New chat messages"))));
        assert!(texts.iter().any(|t| t.contains("Screenshot saved")));
        assert!(texts.iter().any(|t| t.contains("App 570")));
        assert_eq!(ctx.memory(|m| m.focused()), Some(editor_id));

        // Dismiss/expire all toasts: focus must stay cleanly on the original widget.
        let _ = frame(12.0, false);
        assert!(toasts.is_empty());
        assert_eq!(ctx.memory(|m| m.focused()), Some(editor_id));
    }

    #[test]
    fn m29ye_activation_invalid_and_terminal_result_does_not_rearm() {
        fn shows(shape: &egui::epaint::Shape, text: &str) -> bool {
            match shape {
                egui::epaint::Shape::Text(shape) => shape.galley.text().contains(text),
                egui::epaint::Shape::Vec(shapes) => shapes.iter().any(|shape| shows(shape, text)),
                _ => false,
            }
        }
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let session_id = activation_session_id(&ctx);
        let mut dlg = crate::app::Activate { key: "BAD-!".into(), ..Default::default() };
        let mut commands = Vec::new();
        let enter = || egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut render = |dlg: &mut crate::app::Activate, online, events| {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0))),
                focused: true, events, ..Default::default()
            }, |ui| {
                draw_activate_dialog(ui.ctx(), &theme, dlg, online, false, |key| commands.push(key));
            });
            textures.finish(&mut out);
            out
        };
        let _ = render(&mut dlg, true, Vec::new());
        let _ = render(&mut dlg, true, vec![enter()]);
        assert!(!dlg.busy);

        // Model the service delivering a result to the production drawer
        // after one issued synthetic command, without using an account/client.
        let mut session = ctx.data(|d| d.get_temp::<ActivationSession>(session_id)).unwrap();
        session.submitted = true;
        ctx.data_mut(|d| d.insert_temp(session_id, session));
        dlg.key = "FIXTURE-ONLY".into();
        let confirmed = Ok(vec!["Visible synthetic product".into()]);
        dlg.result = Some(confirmed.clone());
        let out = render(&mut dlg, false, vec![enter()]);
        assert!(out.shapes.iter().any(|shape| shows(&shape.shape, "Visible synthetic product")));
        assert_eq!(dlg.result.as_ref(), Some(&confirmed));
        assert!(dlg.key.is_empty());

        dlg.result = Some(Err("late fixture".into()));
        let out = render(&mut dlg, true, vec![egui::Event::Text("ANOTHER".into()), enter()]);
        assert!(out.shapes.iter().any(|shape| shows(&shape.shape, "Visible synthetic product")));
        assert_eq!(dlg.result.as_ref(), Some(&confirmed));
        assert!(dlg.key.is_empty() && commands.is_empty());
    }

    #[test]
    fn activate_dialog_closes_on_escape_and_back_without_side_effects() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let mut dlg = crate::app::Activate {
            key: "AAAAA-BBBBB-CCCCC".into(),
            busy: false,
            result: None,
        };
        let mut activated = Vec::new();

        // First frame opens the modal cleanly without closing.
        let mut closed = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            closed = show_activate_dialog(ui.ctx(), &theme, &mut dlg, |k| activated.push(k));
        });
        textures.finish(&mut out);
        assert!(!closed);
        assert!(activated.is_empty());

        // Pressing Escape closes the modal cleanly, consumes Esc, and never activates the key.
        let esc_input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(esc_input, |ui| {
            closed = show_activate_dialog(ui.ctx(), &theme, &mut dlg, |k| activated.push(k));
            assert!(!ui.input(|i| i.key_pressed(egui::Key::Escape)));
        });
        textures.finish(&mut out);
        assert!(closed);
        assert!(!dlg.busy);
        assert!(activated.is_empty());
        assert!(ctx.memory(|m| m.focused()).is_none());

        // Mouse Back (Extra1) also closes cleanly without side effects.
        let back_input = egui::RawInput {
            events: vec![egui::Event::PointerButton {
                pos: egui::pos2(10.0, 10.0),
                button: egui::PointerButton::Extra1,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(back_input, |ui| {
            closed = show_activate_dialog(ui.ctx(), &theme, &mut dlg, |k| activated.push(k));
        });
        textures.finish(&mut out);
        assert!(closed);
        assert!(activated.is_empty());
    }

    #[test]
    fn focused_activation_editor_esc_closes_before_edit_or_command_and_leaves_subpopups_first() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let field = egui::Id::unique("activate-product-key-input");
        let popup = egui::Id::unique("activation-test-child");
        let mut dlg = crate::app::Activate { key: "NOT-A-REAL-PRODUCT-KEY".into(), busy: false, result: None };
        let mut commands = Vec::new();
        let mut closed = false;
        let esc = || egui::RawInput { events: vec![egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        }], ..Default::default() };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            closed = show_activate_dialog(ui.ctx(), &theme, &mut dlg, |k| commands.push(k));
            ui.memory_mut(|m| m.request_focus(field));
        });
        textures.finish(&mut out);
        assert!(!closed && ctx.memory(|m| m.has_focus(field)));

        let mut out = ctx.run_ui(esc(), |ui| {
            egui::Popup::open_id(ui.ctx(), popup);
            closed = show_activate_dialog(ui.ctx(), &theme, &mut dlg, |k| commands.push(k));
            egui::Popup::close_id(ui.ctx(), popup);
            ui.memory_mut(|m| m.request_focus(field));
        });
        textures.finish(&mut out);
        assert!(!closed && commands.is_empty());

        let mut input = esc();
        // Text edits and submit-like input in the same frame must never win the race.
        input.events.insert(0, egui::Event::Text("SHOULD-NOT-APPEAR".into()));
        input.events.push(egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        });
        let original = dlg.key.clone();
        let mut out = ctx.run_ui(input, |ui| {
            closed = show_activate_dialog(ui.ctx(), &theme, &mut dlg, |k| commands.push(k));
            assert!(!ui.input(|i| i.key_pressed(egui::Key::Escape)));
        });
        textures.finish(&mut out);
        assert!(closed && commands.is_empty());
        assert_eq!(dlg.key, original);
        assert!(!dlg.busy && ctx.memory(|m| m.focused()).is_none());

        dlg.busy = true;
        let mut out = ctx.run_ui(esc(), |ui| {
            closed = show_activate_dialog(ui.ctx(), &theme, &mut dlg, |k| commands.push(k));
        });
        textures.finish(&mut out);
        assert!(closed && !dlg.busy && commands.is_empty());
    }

    #[test]
    fn activation_back_restores_invoker_and_reopen_discards_stale_result() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let mut dlg = crate::app::Activate::default();
        let opener = egui::Id::unique("activation-invoker");
        let field = egui::Id::unique("activate-product-key-input");
        for button in [egui::PointerButton::Extra1, egui::PointerButton::Extra2] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.memory_mut(|m| m.request_focus(opener));
                dlg.busy = true;
                dlg.result = Some(Err("stale".into()));
                assert!(!show_activate_dialog(ui.ctx(), &theme, &mut dlg, |_| panic!("unexpected dispatch")));
                assert!(ui.memory(|m| m.has_focus(field)));
                assert!(!dlg.busy && dlg.result.is_none());
            });
            textures.finish(&mut out);
            let input = egui::RawInput { events: vec![
                egui::Event::Text("SHOULD-NOT-APPEAR".into()),
                egui::Event::PointerButton { pos: egui::pos2(12.0, 12.0), button, pressed: true, modifiers: egui::Modifiers::NONE },
            ], ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                assert!(show_activate_dialog(ui.ctx(), &theme, &mut dlg, |_| panic!("unexpected dispatch")));
                assert!(ui.memory(|m| m.has_focus(opener)));
                assert!(dlg.key.is_empty());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn default_settings_toast_clears_bottom_controls_and_respects_custom_corners() {
        use crate::bigpicture::system::notif_rules::ToastCorner::{BottomLeft, BottomRight, TopLeft, TopRight};
        let theme = Theme::default();
        for (width, height, scale) in [(800.0, 600.0, 1.0), (1920.0, 1080.0, 2.0)] {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height));
            let inset = crate::bigpicture::steam_ui::chrome::header_height(screen, scale) + 8.0 * scale;
            let layout = |steam, corner, hint| {
                ToastVisuals::compute(&theme, width, 48.0 * scale, scale, steam, corner, hint)
            };
            let auto = layout(true, crate::bigpicture::system::notif_rules::ToastCorner::default(), Some(inset));
            assert_eq!(auto.anchor, Align2::RIGHT_TOP);
            let toast = auto.anchor.anchor_size(screen.right_top() + auto.anchor_offset, vec2(auto.width, 64.0 * scale));
            assert_eq!(toast.top(), inset);
            let slider = Rect::from_min_max(
                egui::pos2(screen.center().x, height - 100.0 * scale), screen.right_bottom()
            );
            assert!(!toast.intersects(slider));
            assert_eq!(layout(true, BottomRight, None).anchor, Align2::RIGHT_BOTTOM);
            assert_eq!(layout(false, BottomRight, Some(inset)).anchor, Align2::RIGHT_BOTTOM);
            for (corner, anchor) in [(TopRight, Align2::RIGHT_TOP), (BottomLeft, Align2::LEFT_BOTTOM),
                (TopLeft, Align2::LEFT_TOP), (BottomRight, Align2::RIGHT_BOTTOM)] {
                let custom = layout(true, corner, Some(inset));
                let original = layout(true, corner, None);
                assert_eq!(custom.anchor, anchor);
                assert_eq!(custom.anchor, original.anchor);
                assert_eq!(custom.anchor_offset.x, original.anchor_offset.x);
                if matches!(corner, TopRight | TopLeft) {
                    assert_eq!(custom.anchor_offset.y, inset);
                } else {
                    assert_eq!(custom.anchor_offset.y, original.anchor_offset.y);
                }
            }
        }
    }

    #[test]
    fn toast_visuals_scale_with_dpi_clear_hint_bar_and_apply_steam_palette() {
        use crate::bigpicture::system::notif_rules::ToastCorner;
        let theme = Theme::default();

        // Desktop baseline (scale 1.0, Aurora theme).
        let desktop = ToastVisuals::compute(&theme, 1280.0, 48.0, 1.0, false, ToastCorner::BottomRight, None);
        assert!((desktop.scale - 1.0).abs() < 1e-4);
        assert!((desktop.width - 320.0).abs() < 1e-4);
        assert_eq!(desktop.anchor, Align2::RIGHT_BOTTOM);
        assert_eq!(desktop.anchor_offset, vec2(-20.0, -48.0));
        assert!((desktop.title_size - 15.5).abs() < 1e-4);
        assert!((desktop.body_size - 14.0).abs() < 1e-4);
        assert_eq!(desktop.fill, theme.raised);
        assert_eq!(desktop.accent, theme.accent);

        // Odin 3 Big Picture Steam skin (1920x1080, s ≈ 2.07, hint bar + 14*s inset).
        let steam_inset = 48.0 * 2.07 + 14.0 * 2.07;
        let steam = ToastVisuals::compute(&theme, 1920.0, steam_inset, 2.07, true, ToastCorner::BottomRight, None);
        assert!((steam.scale - 2.07).abs() < 1e-4);
        assert!((steam.width - 320.0 * 2.07).abs() < 1e-2);
        assert!((steam.anchor_offset.y + steam_inset).abs() < 1e-3);
        assert!(steam.anchor_offset.y <= -120.0);
        assert!((steam.title_size - 15.5 * 2.07).abs() < 1e-2);
        assert!((steam.body_size - 14.0 * 2.07).abs() < 1e-2);
        assert!(steam.margin.left > desktop.margin.left);
        assert!(steam.bar_width > desktop.bar_width);
        assert_eq!(steam.fill, crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_6);
        assert_eq!(steam.border, crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_8);
        assert_eq!(steam.text, crate::bigpicture::steam_skin::SpPalette::HIGH_EMPHASIS);
        assert_eq!(steam.text_dim, crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_12);
        assert_eq!(steam.accent, crate::bigpicture::steam_skin::SpPalette::BLUE_8);

        // Clamping checks: scale clamped to [1.0, 2.2] and width fits narrow viewports.
        let clamped_low = ToastVisuals::compute(&theme, 1280.0, 20.0, 0.5, false, ToastCorner::BottomRight, None);
        assert!((clamped_low.scale - 1.0).abs() < 1e-4);
        assert_eq!(clamped_low.anchor_offset.y, -48.0);

        let clamped_high = ToastVisuals::compute(&theme, 400.0, 200.0, 3.5, true, ToastCorner::BottomRight, None);
        assert!((clamped_high.scale - 2.2).abs() < 1e-4);
        assert!(clamped_high.width <= 400.0 - 40.0 * 2.2 + 1e-3);

        // Custom corners keep their explicit anchor, independent of the default.
        let top_right = ToastVisuals::compute(&theme, 1280.0, 48.0, 1.0, false, ToastCorner::TopRight, None);
        assert_eq!(top_right.anchor, Align2::RIGHT_TOP);
        assert!(top_right.anchor_offset.x < 0.0);
        assert!(top_right.anchor_offset.y > 0.0);

        for steam in [false, true] {
            let top_left = ToastVisuals::compute(&theme, 1280.0, 180.0, 2.0, steam, ToastCorner::TopLeft, Some(200.0));
            assert_eq!(top_left.anchor, Align2::LEFT_TOP);
            assert_eq!(top_left.anchor_offset, vec2(40.0, if steam { 200.0 } else { 96.0 }));
        }

        let bottom_left = ToastVisuals::compute(&theme, 1280.0, 48.0, 1.0, false, ToastCorner::BottomLeft, None);
        assert_eq!(bottom_left.anchor, Align2::LEFT_BOTTOM);
        assert!(bottom_left.anchor_offset.x > 0.0);
        assert!(bottom_left.anchor_offset.y < 0.0);
    }
}

#[cfg(test)]
#[test]
fn w52_shell_hud_shortened_band_is_not_a_complete_card_slot() {
    use egui::{Rect,pos2};
    let viewport = Rect::from_min_size(pos2(3.0,5.0),vec2(380.0,420.0));
    let hud = Rect::from_min_size(pos2(53.0,45.0),vec2(278.0,44.0));
    let burst = Rect::from_min_size(pos2(8.0,61.0),vec2(358.0,370.0));
    let truncated = avoid_level_hud(viewport,burst,hud,8.0).unwrap();
    assert!(truncated.height()<burst.height());
    assert!(full_hud_notice_slot(viewport,burst,hud,8.0).is_none());
    // The newest complete prefix can use the room beneath the same HUD.
    let card=Rect::from_min_size(burst.min,vec2(burst.width(),110.0));
    let slot=full_hud_notice_slot(viewport,card,hud,8.0).unwrap();
    assert_eq!(slot.size(),card.size());
    assert!(viewport.contains_rect(slot) && !slot.shrink(0.01).intersects(hud.expand(8.0)));
    assert!(slot.top()>=hud.bottom()+8.0);
}

#[cfg(test)]
#[test]
fn w11_toast_excludes_hud_at_expanded_text_size() {
    use egui::{Rect, pos2};
    let view = Rect::from_min_size(pos2(3.0, 5.0), vec2(380.0, 420.0));
    let hud = Rect::from_min_size(pos2(53.0, 45.0), vec2(278.0, 44.0));
    let preferred = Rect::from_min_size(pos2(8.0, 61.0), vec2(358.0, 310.0));
    let clear = avoid_level_hud(view, preferred, hud, 8.0).unwrap();
    assert!(view.contains_rect(clear));
    assert!(!clear.shrink(0.1).intersects(hud.expand(8.0)));
    let normal = preferred.translate(vec2(0.0, 76.0));
    assert!(avoid_level_hud(view, normal, hud, 8.0).is_none());
}
