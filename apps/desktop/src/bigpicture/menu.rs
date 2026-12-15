//! Big Picture's main and power menus.

use super::focus::{Dir, Focus, Hit, Place, Scroller, ease};
use super::input::Press;
use super::{BigPicture, Frame, Page, Tab, paint, quick_access};
use client::Command;
use egui::{Align2, Color32, Id, Rangef, Rect, Sense, Stroke, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, DownloadPhase, DownloadStatus, Persona, PersonaState, SteamId};
use ui::{Theme, icons, widgets as w};

const OPEN_SECS: f32 = 0.28;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Main,
    Power,
    ConfirmLeave { from_power: bool },
    ConfirmQuit,
    ConfirmStop(AppId),
    ConfirmSignOut,
}

impl View {
    fn parent(self) -> Option<Self> {
        match self {
            Self::Main => None,
            Self::Power | Self::ConfirmStop(_) | Self::ConfirmLeave { from_power: false } => Some(Self::Main),
            Self::ConfirmLeave { from_power: true } => Some(Self::Power),
            Self::ConfirmQuit | Self::ConfirmSignOut => Some(Self::Power),
        }
    }

    fn confirm_id(self) -> Option<Id> {
        Some(match self {
            Self::ConfirmLeave { from_power } => Id::unique(("bp-leave", from_power)),
            Self::ConfirmQuit => menu_id("confirm-quit"),
            Self::ConfirmSignOut => menu_id("confirm-signout"),
            Self::ConfirmStop(id) => Id::unique(("bp-stop", id)),
            _ => return None,
        })
    }

    fn default_item(self) -> Id {
        menu_id(match self {
            Self::Main => "home",
            Self::Power => "back",
            _ => "cancel",
        })
    }
}

/// Bind the visible question to the account and game that were shown.
/// A changed download warning must also be seen before it can be accepted.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Review {
    account: SteamId,
    playing: Option<AppId>,
    quit_download: Option<AppId>,
}

// Review exactly the item named in the warning, not progress or queue length.
fn quit_download(state: &client::State) -> Option<AppId> {
    active_downloads(state).map(|d| d.app_id).min().or_else(|| state.download_queue.first().copied())
}

pub struct Menu {
    pad_target: Option<Id>,
    key_down: Option<(egui::Key, f64)>,
    key_requested: bool,
    reviewed: Option<Review>,
    cancelled: bool,
    view: View,
    focus: Focus,
    scroll: Scroller,
    opened: f64,
    closing: Option<f64>,
    dir: Option<Dir>,
    press: bool,
    stick: f32,
}

#[derive(PartialEq, Eq)]
pub enum Outcome {
    None,
    LeaveBigPicture,
}

impl Menu {
    pub fn new(now: f64) -> Self {
        let mut focus = Focus::default();
        focus.current = Some(View::Main.default_item());
        Self {
            view: View::Main,
            pad_target: None,
            key_down: None,
            key_requested: false,
            reviewed: None,
            cancelled: false,
            focus,
            scroll: Scroller::default(),
            opened: now,
            closing: None,
            dir: None,
            press: false,
            stick: 0.0,
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn on_home(&self) -> bool {
        self.view == View::Main && self.closing.is_none() && self.focus.current == Some(menu_id("home"))
    }

    fn set_view(&mut self, view: View) {
        self.pad_target = None;
        self.key_down = None;
        self.key_requested = false;
        self.reviewed = None;
        self.view = view;
        self.focus = Focus::default();
        self.focus.current = Some(view.default_item());
        self.scroll = Scroller::default();
        self.dir = None;
        self.press = false;
        self.stick = 0.0;
    }

    fn on_confirm(&self) -> bool {
        self.view.confirm_id().is_some_and(|id| self.focus.current == Some(id))
    }

    // The launcher receives a second, owner-checked release from ConfirmHold.
    // Never turn the initial down edge into a destructive action.
    pub(super) fn capture_pad(&mut self, press: Press) -> bool {
        self.pad_target = None;
        if press != Press::A || !self.on_confirm() {
            return false;
        }
        if self.reviewed.is_some() && !self.cancelled && self.closing.is_none() {
            self.pad_target = self.focus.current;
        }
        true
    }

    pub(super) fn release_pad(&mut self, elapsed: Option<std::time::Duration>) -> bool {
        self.pad_target.take().is_some_and(|id| Some(id) == self.focus.current)
            && self.on_confirm()
            && elapsed.is_some_and(|d| d <= std::time::Duration::from_millis(650))
    }

    fn keyboard(&mut self, now: f64, events: &[egui::Event]) {
        let requested = std::mem::take(&mut self.key_requested);
        if !self.on_confirm() || self.dir.is_some() || self.cancelled {
            self.key_down = None;
            return;
        }
        // input::keyboard consumes mapped key presses. Match against the
        // original events so Enter cannot release a held Space or vice versa.
        let mut accept = false;
        for event in events {
            let egui::Event::Key { key, pressed, repeat, modifiers, .. } = *event else { continue };
            if !matches!(key, egui::Key::Enter | egui::Key::Space) {
                continue;
            }
            if repeat || modifiers.any() || (pressed && (self.key_down.is_some() || accept || !requested)) {
                self.key_down = None;
                return;
            }
            if pressed {
                self.key_down = Some((key, now));
            } else if let Some((original, start)) = self.key_down.take() {
                accept = key == original && (0.0..=0.65).contains(&(now - start));
            }
        }
        self.press |= accept;
    }

    // A Back event may have already changed the view in this draw.
    fn dismiss_outside(&mut self, now: f64) -> bool {
        if self.cancelled || self.closing.is_some() {
            return false;
        }
        self.cancelled = true;
        if let Some(parent) = self.view.parent().filter(|_| self.view != View::Power) {
            self.set_view(parent);
        } else {
            self.closing = Some(now);
        }
        true
    }

    pub(super) fn ask_leave(&mut self) {
        self.set_view(View::ConfirmLeave { from_power: false });
    }

    pub(super) fn blur(&mut self) {
        self.set_view(if self.view.confirm_id().is_some() { self.view.parent().unwrap() } else { self.view });
        self.cancelled = true;
    }

    // One draw separates a new prompt from confirmation. No idle timer.
    fn review(&mut self, state: Review, in_game: bool) -> bool {
        if self.view.confirm_id().is_none() {
            return false;
        }
        let invalid = match self.view {
            View::ConfirmStop(id) => state.playing != Some(id),
            _ => in_game,
        };
        if invalid || self.reviewed.is_some_and(|old| old != state) {
            self.blur();
            return false;
        }
        self.reviewed.replace(state).is_some()
    }

    fn take_navigation(&mut self, active: bool) -> (Option<Dir>, bool) {
        let dir = self.dir.take().filter(|_| active);
        // A separate input() call can still belong to the same rendered frame.
        let press = std::mem::take(&mut self.press) && active && dir.is_none();
        (dir, press)
    }

    pub(super) fn back_label(&self) -> &'static str {
        if self.view == View::Main { t!("Close") } else { t!("Back") }
    }

    pub fn input(&mut self, presses: &[(Press, bool)], now: f64) -> Outcome {
        if self.closing.is_some() {
            return Outcome::None;
        }
        for (p, keyboard) in presses {
            match p {
                Press::Move(d) => {
                    self.pad_target = None;
                    self.key_down = None;
                    self.dir = Some(*d);
                }
                Press::A if *keyboard && self.on_confirm() => {
                    self.key_requested = true;
                }
                Press::A => self.press = true,
                Press::Scroll(delta) => self.stick += f32::from(*delta),
                Press::Guide if self.view == View::Main && !self.cancelled
                    && !presses.iter().any(|(key, _)| matches!(key, Press::B | Press::Start)) => {
                    return Outcome::LeaveBigPicture;
                }
                Press::B | Press::Guide | Press::Start => {
                    if let Some(parent) = self.view.parent() {
                        self.set_view(parent);
                        self.cancelled = true;
                    } else {
                        self.closing = Some(now);
                    }
                    return Outcome::None;
                }
                _ => {}
            }
        }
        Outcome::None
    }
}

fn menu_id(key: &str) -> Id {
    Id::unique(("bp-menu", key))
}

pub fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect) {
    let Some(mut menu) = bp.menu.take() else {
        return;
    };
    let (t, s, now) = (f.t.clone(), f.s, f.now);
    let Some((e, animating)) = drawer_position(now, menu.opened, menu.closing, OPEN_SECS, f.app.prefs.bigpicture_instant_menus) else {
        ui.ctx().request_repaint();
        return;
    };
    if animating {
        ui.ctx().request_repaint();
    }
    let width = (560.0 * s).min(screen.width() * 0.92);
    if bp.surface == super::PictureSurface::Drawer
        && retracted(menu.closing.is_some(), e, width, ui.ctx().pixels_per_point())
    {
        ui.ctx().request_repaint();
        return;
    }
    let (panel, outside) = drawer_panel(ui, &t, screen, width, s, e, "bp-menu");

    let focused = !bp.chat_input_blocked && ui.input(|i| {
        i.viewport().focused != Some(false) && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
    });
    if !focused {
        menu.blur();
    }
    if focused && outside && menu.dismiss_outside(now) {
        ui.ctx().request_repaint();
    }
    let pad = (28.0 * s).min(width * 0.12);
    let header_height = (106.0 * s).min(panel.height() * 0.4);
    let header = Rect::from_min_max(panel.min, pos2(panel.right(), panel.top() + header_height));
    ui.painter().hline(header.x_range(), header.bottom(), Stroke::new(1.0, t.surface_hover));

    let download = if menu.view == View::ConfirmQuit { quit_download(&f.app.state) } else { None };
    let ready = menu.review(Review {
        account: f.app.state.steam_id,
        playing: f.app.state.playing,
        quit_download: download,
    }, bp.in_game());
    let cancelled = std::mem::take(&mut menu.cancelled);
    let active = !cancelled && focused && menu.closing.is_none();
    let footer = menu_footer(panel, s, menu.view);
    let viewport = Rect::from_min_max(pos2(panel.left(), header.bottom()), footer.right_top());
    let body_clip = viewport.intersect(screen);
    let body_ui = clipped_child(ui, viewport, body_clip);
    let top = viewport.top() - menu.scroll.pos;
    ui.input(|i| menu.keyboard(now, &i.raw.events));
    let (dir, press) = menu.take_navigation(active);
    let previous = menu.focus.current;
    menu.focus.begin_drawer(ui, dir, press, |_| false, menu.view == View::Main);
    let span = Rangef::new(panel.left() + pad, panel.right() - pad);
    let header_clicked = user_header(bp, &mut menu.focus, ui, f, header.shrink2(vec2(pad, 0.0)), header.intersect(screen), active && menu.view.confirm_id().is_none());
    let mut rows = DrawerRows {
        ui: &body_ui,
        theme: &t,
        focus: &mut menu.focus,
        clip: body_clip,
        span,
        y: top + 16.0 * s,
        s,
        active,
        place: Place::Page,
        open_style: false,
    };
    let mut action = match menu.view {
        View::Main => main_rows(&mut rows, &f.app.state),
        View::Power => power_rows(&mut rows, bp.is_windowed(), bp.in_game()),
        view => confirm_rows(&mut rows, f, view, download, ready && dir.is_none(), press.then_some(previous).flatten()),
    };
    if header_clicked && action.is_none() && f.app.state.steam_id != 0 {
        action = Some(MenuAction::Page(Page::Profile(f.app.state.steam_id)));
    }
    let height = rows.y - top + 10.0 * s;
    if menu.view == View::Main && footer.is_positive() {
        let clip = footer.intersect(screen);
        let footer_ui = clipped_child(ui, footer, clip);
        footer_ui.painter().hline(footer.x_range(), footer.top(), Stroke::new(1.0, t.surface_hover));
        let mut footer_rows = DrawerRows {
            ui: &footer_ui, theme: &t, focus: &mut menu.focus, clip, span,
            y: footer.top() + 12.0 * s, s, active, place: Place::Bar, open_style: false,
        };
        if footer_exit(&mut footer_rows, bp.in_game()) {
            action = Some(if bp.in_game() {
                MenuAction::Leave
            } else {
                MenuAction::View(View::ConfirmLeave { from_power: false })
            });
        }
    }
    let default = menu.view.default_item();
    menu.focus.end(&[default], default);
    scroll_body(
        &body_ui,
        &menu.focus,
        &mut menu.scroll,
        viewport,
        height,
        std::mem::take(&mut menu.stick) * 44.0 * s,
        active,
    );
    menu.focus.paint_ring(ui, &t, s, 10.0 * s, body_clip);

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if f.app.resume.as_ref().is_some_and(|m| m.preparing() || m.has_pending()) {
        // A sleep event can arrive between frame input and dispatch.
        ui.ctx().request_repaint();
        return;
    }
    match action.filter(|_| active) {
        Some(MenuAction::View(view)) => {
            menu.set_view(view);
            ui.ctx().request_repaint();
        }
        Some(MenuAction::Tab(tab)) => {
            bp.switch_tab(tab, now, true);
            menu.closing = Some(now);
        }
        Some(MenuAction::Page(page)) => {
            bp.open(page, now);
            menu.closing = Some(now);
        }
        Some(MenuAction::QuickAccess) => {
            bp.open_quick_access(ui.ctx(), quick_access::Section::System, now);
            return;
        }
        Some(MenuAction::Fullscreen) => bp.toggle_fullscreen(ui.ctx()),
        Some(MenuAction::Leave) => {
            bp.leave(ui.ctx());
            ui.ctx().request_repaint();
            return;
        }
        Some(MenuAction::Stop(id)) => {
            if f.app.state.playing == Some(id) {
                f.app.client.send(Command::StopGame { app_id: id });
            }
            menu.set_view(View::Main);
            ui.ctx().request_repaint();
        }
        Some(MenuAction::SignOut) => {
            bp.leave(ui.ctx());
            if !f.app.demo {
                f.app.client.send(Command::LogOut);
            }
            ui.ctx().request_repaint();
            return;
        }
        Some(MenuAction::Quit) => {
            // Only confirm_rows can emit Quit. The download warning, if
            // applicable, was part of the same reviewed question.
            f.app.exiting = true;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        None => {}
    }
    if active && menu.closing.is_some() {
        ui.ctx().request_repaint();
    }
    bp.menu = Some(menu);
}

enum MenuAction {
    View(View),
    Tab(Tab),
    Page(Page),
    QuickAccess,
    Fullscreen,
    Leave,
    Stop(AppId),
    SignOut,
    Quit,
}

fn main_rows(rows: &mut DrawerRows<'_>, state: &client::State) -> Option<MenuAction> {
    let mut action = None;
    if let Some(id) = state.playing {
        running_game(rows, state, id);
        if rows.button(menu_id("game"), icons::PLAY, t!("Game details"), "", false) {
            action = Some(MenuAction::Page(Page::Game(id)));
        }
        if rows.button(menu_id("stop"), icons::STOP, t!("Stop game"), "", true) {
            action = Some(MenuAction::View(View::ConfirmStop(id)));
        }
        rows.separator();
    }
    let downloads = active_downloads(state).count()
        + state.download_queue
            .iter()
            .filter(|id| !state.downloads.get(id).is_some_and(is_active_download))
            .count();
    let online = state
        .friends
        .iter()
        .filter(|(id, relation)| {
            **relation == model::Relationship::Friend && state.personas.get(id).is_some_and(friend_is_online)
        })
        .count();
    let downloads = (downloads > 0).then(|| downloads.to_string()).unwrap_or_default();
    let online = t!("{n} online", n = online);
    for (key, icon, tab, value) in [
        ("home", icons::HOUSE, Tab::Home, ""),
        ("library", icons::BOOKS, Tab::Library, ""),
        ("store", icons::STORE, Tab::Store, ""),
        ("downloads", icons::DOWNLOAD, Tab::Downloads, downloads.as_str()),
        ("friends", icons::USERS, Tab::Friends, online.as_str()),
    ] {
        if rows.button(menu_id(key), icon, tab.label(), value, false) {
            action = Some(MenuAction::Tab(tab));
        }
    }
    if state.steam_id != 0
        && rows.button(menu_id("profile"), icons::USER_CIRCLE, t!("Profile"), "", false)
    {
        action = Some(MenuAction::Page(Page::Profile(state.steam_id)));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if state.online() && state.playing.is_none()
        && let Some(owner) = super::identity::viewer(state)
        && rows.button(menu_id("broadcasts"), icons::MONITOR, t!("Broadcasts"), t!("Community"), false)
    {
        action = Some(MenuAction::Page(Page::Broadcasts(owner, None)));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if state.playing.is_none() && (state.online() || state.hub.news.values().any(Result::is_ok))
        && let Some(owner) = super::identity::viewer(state)
        && rows.button(menu_id("community-news"), icons::NOTE, t!("News"), t!("Community"), false)
    {
        let games = crate::builtin::community_home::pad_news_games(state);
        let view = super::screens::community_news::View::Games(games.into());
        action = Some(MenuAction::Page(Page::CommunityNews(owner, view)));
    }
    if rows.button(menu_id("quick-access"), icons::SLIDERS, t!("Quick Access"), "", false) {
        action = Some(MenuAction::QuickAccess);
    }
    if rows.button(menu_id("settings"), icons::GEAR, t!("Settings"), "", false) {
        action = Some(MenuAction::Page(Page::Settings));
    }
    rows.separator();
    if rows.button(menu_id("power"), icons::POWER, t!("Power"), icons::CARET_RIGHT, false) {
        action = Some(MenuAction::View(View::Power));
    }
    action
}

fn menu_footer(panel: Rect, s: f32, view: View) -> Rect {
    let height = if view == View::Main { (74.0 * s).min(panel.height() * 0.5) } else { 0.0 };
    Rect::from_min_max(pos2(panel.left(), panel.bottom() - height), panel.max)
}

fn footer_exit(rows: &mut DrawerRows<'_>, in_game: bool) -> bool {
    let (icon, label) = if in_game { (icons::PLAY, t!("Return to game")) } else { (icons::DESKTOP, t!("Exit Big Picture")) };
    rows.button(menu_id("leave"), icon, label, "", false)
}

fn power_rows(rows: &mut DrawerRows<'_>, windowed: bool, in_game: bool) -> Option<MenuAction> {
    rows.heading(t!("Power"));
    if in_game {
        // The overlay owns no desktop window or login session.
        rows.note(t!("Session and desktop controls are available from the launcher after the game closes."));
        if footer_exit(rows, true) {
            return Some(MenuAction::Leave);
        }
        return rows.button(menu_id("back"), icons::BACK, t!("Back"), "", false).then_some(MenuAction::View(View::Main));
    }
    let mut action = None;
    let fullscreen = if windowed { t!("Off") } else { t!("On") };
    for (key, icon, label, danger, result) in [
        ("leave", icons::DESKTOP, t!("Exit Big Picture"), false, MenuAction::View(View::ConfirmLeave { from_power: true })),
        ("fullscreen", icons::MONITOR, t!("Fullscreen"), false, MenuAction::Fullscreen),
        ("signout", icons::SIGN_OUT, t!("Sign out of account"), true, MenuAction::View(View::ConfirmSignOut)),
        ("quit", icons::POWER, t!("Quit Aurora"), true, MenuAction::View(View::ConfirmQuit)),
        ("back", icons::BACK, t!("Back"), false, MenuAction::View(View::Main)),
    ] {
        let value = if key == "fullscreen" { fullscreen } else { "" };
        if rows.button(menu_id(key), icon, label, value, danger) {
            action = Some(result);
        }
    }
    action
}

fn confirm_rows(
    rows: &mut DrawerRows<'_>, f: &Frame<'_>, view: View, download: Option<AppId>, ready: bool, pressed: Option<Id>,
) -> Option<MenuAction> {
    let (title, label, icon, action) = match view {
        View::ConfirmLeave { .. } => (t!("Exit Big Picture?"), t!("Exit Big Picture"), icons::DESKTOP, MenuAction::Leave),
        View::ConfirmQuit if download.is_none() => (t!("Quit Aurora?"), t!("Quit Aurora"), icons::POWER, MenuAction::Quit),
        View::ConfirmQuit => (t!("A download is in progress"), t!("Exit anyway"), icons::POWER, MenuAction::Quit),
        View::ConfirmStop(id) => (t!("Stop game"), t!("Stop game"), icons::STOP, MenuAction::Stop(id)),
        View::ConfirmSignOut => (t!("Sign out of account"), t!("Sign out"), icons::SIGN_OUT, MenuAction::SignOut),
        _ => unreachable!(),
    };
    rows.heading(title);
    match (view, download) {
        (View::ConfirmQuit, Some(id)) => {
            let game = game_name(&f.app.state, id);
            rows.note(&t!(
                "{game} is still downloading. If you exit, it continues the next time you open Aurora.",
                game = game
            ));
        }
        (View::ConfirmStop(id), _) => rows.note(&game_name(&f.app.state, id)),
        (View::ConfirmSignOut, _) if !f.app.demo => {
            if let Some(who) = super::identity::current(&f.app.state) {
                rows.note(&who);
                rows.note(t!("To switch accounts, sign out and choose another account on the sign-in screen."));
            }
        }
        _ => {}
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if view == View::ConfirmQuit {
        rows.note(t!("Quitting Aurora may also end this game mode session."));
    }
    let cancel = rows.button(menu_id("cancel"), icons::BACK, t!("Cancel"), "", false);
    let id = view.confirm_id()?;
    let rect = rows.next_rect(50.0);
    let hit = rows.tile(id, rect);
    rows.button_text(rect, icon, label, "", rows.theme.danger);
    let tapped = hit.response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let confirm = ready && hit.activated && (tapped || pressed == Some(id));
    if cancel { view.parent().map(MenuAction::View) } else { confirm.then_some(action) }
}

fn user_header(bp: &BigPicture, focus: &mut Focus, ui: &Ui, f: &Frame<'_>, rect: Rect, clip: Rect, active: bool) -> bool {
    let s = f.s;
    let me = f.app.state.me();
    let color = me.map_or(f.t.text_dim, |p| crate::shell::status_color(&f.t, p));
    let bounds = rect.shrink2(vec2(0.0, (10.0 * s).min(rect.height() * 0.2)));
    let hit = (active && f.app.state.steam_id != 0).then(|| {
        focus.item(ui, menu_id("user-header"), bounds, if active { clip } else { Rect::NOTHING }, Place::Bar)
    });
    if let Some(hit) = &hit {
        if hit.glow > 0.0 {
            ui.painter().rect_filled(bounds, paint::radius(12.0 * s), f.t.surface_hover.gamma_multiply(hit.glow));
        }
        if hit.focused {
            focus.ring_around_clipped(bounds, 12.0 * s, clip);
        }
    }
    let av = Rect::from_center_size(pos2(rect.left() + 32.0 * s, rect.center().y), vec2(58.0 * s, 58.0 * s));
    avatar(ui, &f.t, av, me.and_then(|p| p.avatar_hash.as_deref()), color, s);
    let p = ui.painter();
    let x = av.right() + 16.0 * s;
    let width = (rect.right() - 116.0 * s - x).max(0.0);
    paint::line(
        p,
        pos2(x, av.center().y - 2.0 * s),
        Align2::LEFT_BOTTOM,
        &f.app.state.persona_name,
        w::font_bold(25.0 * s),
        f.t.text,
        width,
    );
    if let Some(me) = me {
        let status = crate::shell::status_text(&f.app.state, me);
        paint::line(
            p,
            pos2(x, av.center().y + 2.0 * s),
            Align2::LEFT_TOP,
            &status,
            w::font_medium(17.0 * s),
            color,
            width,
        );
    }
    let battery = bp.sys_status.battery_display(icons::LIGHTNING);
    let align = if battery.is_some() { Align2::RIGHT_BOTTOM } else { Align2::RIGHT_CENTER };
    p.text(pos2(rect.right(), av.center().y), align, &bp.sys_status.clock, w::font_semibold(20.0 * s), f.t.text);
    if let Some(battery) = battery {
        p.text(
            pos2(rect.right(), av.center().y + 3.0 * s),
            Align2::RIGHT_TOP,
            battery,
            w::font_medium(17.0 * s),
            f.t.text_dim,
        );
    }
    hit.is_some_and(|hit| {
        if let Some(response) = hit.response {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        hit.activated
    })
}

pub(super) fn is_active_download(d: &DownloadStatus) -> bool {
    !matches!(d.phase, DownloadPhase::Done | DownloadPhase::Failed)
}

pub(super) fn active_downloads(state: &client::State) -> impl Iterator<Item = &DownloadStatus> {
    state.downloads.values().filter(|d| is_active_download(d))
}

pub(super) fn friend_is_online(p: &Persona) -> bool {
    p.in_game() || !matches!(p.state, PersonaState::Offline | PersonaState::Invisible)
}

pub(super) fn friend_unread(state: &client::State, id: SteamId) -> usize {
    state.unread.get(&id).copied().unwrap_or_default()
}

pub(super) fn game_name(state: &client::State, id: AppId) -> String {
    state.app_name(id).map(str::to_owned).unwrap_or_else(|| id.to_string())
}

pub(super) fn avatar(ui: &Ui, t: &Theme, rect: Rect, hash: Option<&str>, color: Color32, s: f32) {
    let radius = rect.width() / 2.0;
    if !w::paint_cover(ui, rect, &model::art::avatar_full(hash), paint::radius(radius)) {
        ui.painter().circle_filled(rect.center(), radius, t.raised);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::USER, w::font(0.9 * radius), t.text_faint);
    }
    ui.painter().circle_stroke(rect.center(), radius + s, Stroke::new(2.0 * s, color));
}

pub(super) fn running_game(rows: &mut DrawerRows<'_>, state: &client::State, id: AppId) {
    let s = rows.s;
    let rect = rows.next_rect(66.0);
    let p = rows.ui.painter();
    p.rect_filled(rect, paint::radius(10.0 * s), rows.theme.raised);
    let x = rect.left() + 16.0 * s;
    paint::line(
        p,
        pos2(x, rect.top() + 11.0 * s),
        Align2::LEFT_TOP,
        t!("Running game"),
        w::font_semibold(15.0 * s),
        rows.theme.in_game,
        rect.width() - 32.0 * s,
    );
    paint::line(
        p,
        pos2(x, rect.bottom() - 10.0 * s),
        Align2::LEFT_BOTTOM,
        &game_name(state, id),
        w::font_bold(23.0 * s),
        rows.theme.text,
        rect.width() - 32.0 * s,
    );
}

/// None releases the layer without waiting for another animation frame.
/// Immediate mode still goes through the normal confirm/back navigation.
pub(super) fn drawer_position(now: f64, opened: f64, closing: Option<f64>, secs: f32, instant: bool) -> Option<(f32, bool)> {
    if instant {
        return closing.is_none().then_some((1.0, false));
    }
    let animating = now - closing.unwrap_or(opened) < f64::from(secs);
    if closing.is_some() && !animating {
        return None;
    }
    let extent = drawer_extent(now, opened, closing, secs);
    Some((extent, animating))
}

fn drawer_extent(now: f64, opened: f64, closing: Option<f64>, secs: f32) -> f32 {
    let open = ease(((closing.unwrap_or(now) - opened) as f32) / secs);
    open * closing.map_or(1.0, |at| 1.0 - ease((now - at) as f32 / secs))
}

// The in-game layer covers the entire output. Stop keeping it mapped for
// the tail of a cubic slide once no panel pixel centre is covered and both
// the scrim (u8 alpha) and the shadow are gone. Leave the opening intact.
pub(super) fn retracted(closing: bool, extent: f32, width: f32, ppp: f32) -> bool {
    closing
        && (0.0..1.0 / 150.0).contains(&extent)
        && width > 0.0
        && ppp > 0.0
        && extent * width * ppp < 0.5
}

pub(super) fn drawer_panel(ui: &Ui, t: &Theme, screen: Rect, width: f32, s: f32, e: f32, key: &str) -> (Rect, bool) {
    let panel = Rect::from_min_size(pos2(screen.right() - width * e, screen.top()), vec2(width, screen.height()));
    let outside = Rect::from_min_max(screen.min, pos2(panel.left(), screen.bottom()));
    let p = ui.painter().with_clip_rect(screen);
    p.rect_filled(screen, 0.0, Color32::from_black_alpha((150.0 * e) as u8));
    paint::shadow(&p, panel, 0.0, s, e, Color32::from_black_alpha(200));
    p.rect_filled(panel, 0.0, t.chrome);
    let edge = Rect::from_min_size(panel.min, vec2(3.0 * s, panel.height()));
    w::gradient(&p, edge, t.accent, t.accent_2, false);
    let visible = panel.intersect(screen);
    if visible.is_positive() {
        ui.interact(visible, Id::unique((key, "panel")), Sense::click());
    }
    let clicked = ui.interact(outside, Id::unique((key, "outside")), Sense::click()).clicked();
    (panel, clicked)
}

pub(super) fn clipped_child(ui: &mut Ui, bounds: Rect, clip: Rect) -> Ui {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
    child.set_clip_rect(clip);
    child
}

pub(super) fn scroll_body(
    ui: &Ui,
    focus: &Focus,
    scroll: &mut Scroller,
    viewport: Rect,
    height: f32,
    stick: f32,
    active: bool,
) {
    if active {
        let wheel = if ui.rect_contains_pointer(viewport.intersect(ui.clip_rect())) {
            ui.input(|i| i.smooth_scroll_delta.y)
        } else {
            0.0
        };
        scroll.target += stick - wheel;
        scroll.follow_drawer(focus, viewport, wheel != 0.0 || stick != 0.0);
    }
    scroll.clamp(height, viewport.height());
    let pos = scroll.pos;
    if !scroll.step(ui) && pos != scroll.pos {
        ui.ctx().request_repaint();
    }
    let view = viewport.height();
    if view > 0.0 && height > view {
        let thumb = (view * view / height).clamp(view.min(24.0), view);
        let offset = (pos / (height - view)).clamp(0.0, 1.0) * (view - thumb);
        let rect = Rect::from_min_size(pos2(viewport.right() - 8.0, viewport.top() + offset), vec2(3.0, thumb));
        ui.painter().rect_filled(rect, 2.0, Color32::from_white_alpha(76));
    }
}

pub(super) struct DrawerRows<'a> {
    pub ui: &'a Ui,
    pub theme: &'a Theme,
    pub focus: &'a mut Focus,
    pub clip: Rect,
    pub span: Rangef,
    pub y: f32,
    pub s: f32,
    pub active: bool,
    pub place: Place,
    /// Open/airy visual mode (used by Quick Access): calmer surface fills and wider breathing room.
    pub open_style: bool,
}

impl DrawerRows<'_> {
    pub fn next_rect(&mut self, height: f32) -> Rect {
        let gap = if self.open_style { 10.0 } else { 8.0 };
        let rect = Rect::from_min_size(pos2(self.span.min, self.y), vec2(self.span.span(), height * self.s));
        self.y = rect.bottom() + gap * self.s;
        rect
    }

    pub fn gap(&mut self, amount: f32) {
        self.y += amount * self.s;
    }

    pub fn caption(&mut self, label: &str) {
        self.y += 6.0 * self.s;
        let rect = Rect::from_min_size(pos2(self.span.min + 4.0 * self.s, self.y), vec2(self.span.span() - 8.0 * self.s, 26.0 * self.s));
        paint::line(
            self.ui.painter(),
            rect.left_center(),
            Align2::LEFT_CENTER,
            label,
            w::font_semibold(15.5 * self.s),
            self.theme.text_faint,
            rect.width(),
        );
        self.y = rect.bottom() + 6.0 * self.s;
    }

    pub fn tile(&mut self, id: Id, rect: Rect) -> Hit {
        let clip = if self.active { self.clip } else { Rect::NOTHING };
        let hit = self.focus.item(self.ui, id, rect, clip, self.place);
        let radius = if self.open_style { 12.0 * self.s } else { 10.0 * self.s };
        let idle = if self.open_style {
            Color32::from_white_alpha(9)
        } else {
            self.theme.surface
        };
        let active_bg = if self.open_style {
            w::mix(self.theme.raised, self.theme.accent.gamma_multiply(0.22), 0.25)
        } else {
            self.theme.surface_hover
        };
        self.ui.painter().rect_filled(rect, paint::radius(radius), w::mix(idle, active_bg, hit.glow));
        if hit.focused {
            self.focus.ring_around_clipped(rect, radius, self.clip);
        }
        hit
    }

    pub fn button(&mut self, id: Id, icon: &str, label: &str, value: &str, danger: bool) -> bool {
        let h = if self.open_style { 56.0 } else { 50.0 };
        let r = self.next_rect(h);
        let hit = self.tile(id, r);
        let color = if danger { self.theme.danger } else { self.theme.text };
        self.button_text(r, icon, label, value, color);
        hit.activated
    }

    pub fn button_text(&self, r: Rect, icon: &str, label: &str, value: &str, color: Color32) {
        let s = self.s;
        let p = self.ui.painter();
        let pad_x = if self.open_style { 18.0 * s } else { 16.0 * s };
        p.text(pos2(r.left() + pad_x, r.center().y), Align2::LEFT_CENTER, icon, w::font(23.0 * s), color);
        let value_width = paint::text_width(p, value, w::font_medium(18.0 * s)).min(r.width() * 0.36);
        let x = r.left() + pad_x + 36.0 * s;
        paint::line(
            p,
            pos2(x, r.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font_semibold(20.5 * s),
            color,
            (r.width() - (pad_x * 2.0 + 48.0 * s) - value_width).max(0.0),
        );
        if !value.is_empty() {
            paint::line(
                p,
                pos2(r.right() - pad_x, r.center().y),
                Align2::RIGHT_CENTER,
                value,
                w::font_medium(18.0 * s),
                self.theme.text_dim,
                value_width,
            );
        }
    }

    pub fn heading(&mut self, label: &str) {
        let rect = self.next_rect(34.0);
        paint::line(
            self.ui.painter(),
            pos2(rect.left() + 2.0 * self.s, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font_bold(24.0 * self.s),
            self.theme.text,
            rect.width(),
        );
    }

    pub fn note(&mut self, text: &str) {
        let r = paint::wrapped(
            self.ui.painter(),
            pos2(self.span.min + 4.0 * self.s, self.y),
            text,
            w::font(17.5 * self.s),
            self.theme.text_dim,
            (self.span.span() - 8.0 * self.s).max(40.0),
            4,
        );
        self.y = r.bottom() + 16.0 * self.s;
    }

    pub fn separator(&mut self) {
        let h = if self.open_style { 22.0 } else { 12.0 };
        let r = self.next_rect(h);
        self.ui.painter().hline(r.x_range().shrink(4.0 * self.s), r.center().y, Stroke::new(1.0, Color32::from_white_alpha(20)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_layer_respects_physical_pixels_and_transparency() {
        assert!(!retracted(false, 0.0, 560.0, 1.0));
        assert!(!retracted(true, 0.01, 20.0, 1.0));
        assert!(!retracted(true, 0.001, 500.0, 1.0));
        assert!(!retracted(true, 0.0005, 500.0, 2.0));
        assert!(retracted(true, 0.0005, 500.0, 1.0));
        assert!(!retracted(true, f32::NAN, 500.0, 1.0));
        assert!(!retracted(true, 0.0001, 500.0, 0.0));
        for (width, secs) in [(560.0, 0.28), (660.0, 0.24)] {
            let close = |elapsed| drawer_extent(1.0 + elapsed, 0.0, Some(1.0), secs);
            assert!(!retracted(true, close(f64::from(secs) * 0.88), width, 1.0));
            assert!(retracted(true, close(f64::from(secs) * 0.92), width, 1.0));
        }
    }

    #[test]
    fn instant_drawers_open_fully_and_release_on_the_close_event() {
        for secs in [0.24, 0.28] {
            assert_eq!(drawer_position(0.0, 0.0, None, secs, true), Some((1.0, false)));
            assert_eq!(drawer_position(0.0, 0.0, Some(0.0), secs, true), None);
            assert_eq!(drawer_position(0.0, 0.0, None, secs, false), Some((0.0, true)));
            let (fraction, animating) = drawer_position(0.1, 0.0, None, secs, false).unwrap();
            assert!(fraction > 0.0 && fraction < 1.0 && animating);
            assert_eq!(drawer_position(1.0, 0.0, None, secs, false), Some((1.0, false)));
            assert_eq!(drawer_position(2.0, 0.0, Some(1.0), secs, false), None);
        }
    }

    #[test]
    fn instant_drawers_are_opt_in_and_survive_preference_reload() {
        let mut prefs: crate::app::Prefs = serde_json::from_str("{}").unwrap();
        assert!(!prefs.bigpicture_instant_menus);
        prefs.bigpicture_instant_menus = true;
        let encoded = serde_json::to_string(&prefs).unwrap();
        assert!(serde_json::from_str::<crate::app::Prefs>(&encoded).unwrap().bigpicture_instant_menus);
    }

    #[test]
    fn quit_confirmation_focuses_cancel() {
        let mut menu = Menu::new(0.0);
        menu.set_view(View::Power);
        menu.focus.current = Some(menu_id("quit"));
        menu.set_view(View::ConfirmQuit);
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
    }

    #[test]
    fn guide_cancels_each_confirmation_without_exiting() {
        for (view, parent) in
            [(View::ConfirmQuit, View::Power), (View::ConfirmSignOut, View::Power), (View::ConfirmStop(42), View::Main)]
        {
            let mut menu = Menu::new(0.0);
            menu.set_view(view);
            assert!(menu.input(&[(Press::Guide, false), (Press::A, false)], 1.0) == Outcome::None);
            assert_eq!(menu.view, parent);
            assert!(!menu.press);
            assert!(menu.closing.is_none());
        }
    }

    #[test]
    fn back_returns_from_power_before_closing() {
        let mut menu = Menu::new(0.0);
        menu.set_view(View::Power);
        menu.input(&[(Press::B, false)], 1.0);
        assert_eq!(menu.view, View::Main);
        assert!(menu.closing.is_none());
        menu.input(&[(Press::B, false)], 2.0);
        assert!(menu.closing.is_some());
    }
}

// Replay the real offline event order and pad menu without a client, a
// controller reader, a display, a game process or the layer test socket.
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn offline_pad_reaches_settings_and_game_details() {
    use client::{Event, Link, State, state::Phase};

    for size in [vec2(1280.0, 720.0), vec2(1920.0, 1080.0)] {
        let mut state = State::default();
        state.apply(&Event::Link(Link::Offline));
        assert!(state.phase != Phase::LoggedIn);
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        assert!(state.phase == Phase::LoggedIn && !state.online());

        let ctx = egui::Context::default();
        // Bind the menu's named weights to embedded egui fonts. No font discovery.
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font_medium(18.0), w::font_semibold(21.0), w::font_bold(23.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        let mut bp = BigPicture::default();
        assert!(bp.handle_pad_press(&ctx, Press::Guide, true, false));
        assert!(bp.active && !bp.in_game() && bp.queued.is_empty());
        assert_eq!(bp.page(), Page::Tab(Tab::Home));

        let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
        let s = super::scale(screen, 1.0, None, 1.0, true);
        let panel = Rect::from_min_size(screen.min, vec2(560.0 * s, size.y));
        let clip = Rect::from_min_max(pos2(0.0, 106.0 * s), menu_footer(panel, s, View::Main).right_top());
        let theme = Theme::default();
        let draw = |bp: &mut BigPicture, menu: &mut Menu, state: &State, key: Option<Press>| {
            if let Some(key) = key {
                assert!(!bp.handle_pad_press(&ctx, key, true, state.playing.is_some()));
                let presses = bp.drain_presses(Vec::new(), 1.0);
                assert_eq!(presses, [(key, false)]);
                assert!(menu.input(&presses, 1.0) == Outcome::None);
            }
            let active = !std::mem::take(&mut menu.cancelled) && menu.closing.is_none();
            let mut nav = Some(menu.take_navigation(active));
            let mut action = None;
            let _ = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let clip = Rect::from_min_max(clip.min, menu_footer(panel, s, menu.view).right_top());
                let (dir, press) = nav.take().unwrap_or_default();
                menu.focus.begin_drawer(ui, dir, press, |_| false, menu.view == View::Main);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut menu.focus, clip,
                    span: panel.x_range().shrink(28.0 * s), y: clip.top() + 16.0 * s,
                    s, active, place: Place::Page, open_style: false,
                };
                let picked = match menu.view {
                    View::Main => main_rows(&mut rows, state),
                    View::Power => power_rows(&mut rows, false, false),
                    _ => panic!("unexpected confirmation"),
                };
                if let Some(picked) = picked {
                    assert!(action.replace(picked).is_none());
                }
                let home = menu.view.default_item();
                menu.focus.end(&[home], home);
            });
            action
        };

        let origin = Id::unique("fixture-home-tile");
        bp.focus.current = Some(origin);
        let settings = ["library", "store", "downloads", "friends", "profile", "quick-access", "settings"];
        for (dir, path, target) in [
            (Dir::Down, settings.as_slice(), Page::Settings),
            (Dir::Up, &["stop", "game"][..], Page::Game(42)),
        ] {
            if target == Page::Game(42) {
                state.apply(&Event::GameStarted { app_id: 42 });
            }
            bp.open_menu(0.0);
            let mut menu = bp.menu.take().unwrap();
            assert!(draw(&mut bp, &mut menu, &state, None).is_none());
            assert!(menu.on_home());
            for key in path {
                assert!(draw(&mut bp, &mut menu, &state, Some(Press::Move(dir))).is_none());
                assert_eq!(menu.focus.current, Some(menu_id(key)));
            }
            if target == Page::Settings {
                // Continue from the real Settings row with the same menu and focus.
                // Inspect actions only. Never run the launcher's action dispatcher.
                assert!(draw(&mut bp, &mut menu, &state, Some(Press::Move(Dir::Down))).is_none());
                assert_eq!(menu.focus.current, Some(menu_id("power")));
                let Some(MenuAction::View(View::Power)) = draw(&mut bp, &mut menu, &state, Some(Press::A)) else {
                    panic!("expected the power submenu");
                };
                menu.set_view(View::Power);
                assert!(draw(&mut bp, &mut menu, &state, None).is_none());
                assert_eq!(menu.focus.current, Some(menu_id("back")));
                assert!(!bp.handle_pad_press(&ctx, Press::B, true, false));
                let first = bp.drain_presses(Vec::new(), 1.1);
                assert_eq!(first, [(Press::B, false)]);
                assert!(menu.input(&first, 1.1) == Outcome::None);
                assert!(!menu.dismiss_outside(1.1));
                assert!(menu.on_home() && menu.cancelled);
                assert!(draw(&mut bp, &mut menu, &state, None).is_none());
                assert!(menu.on_home() && !menu.cancelled);
                assert_eq!(bp.page(), Page::Tab(Tab::Home));
                assert_eq!(bp.focus.current, Some(origin));
                assert!(bp.active && menu.closing.is_none());
                for key in settings {
                    assert!(draw(&mut bp, &mut menu, &state, Some(Press::Move(Dir::Down))).is_none());
                    assert_eq!(menu.focus.current, Some(menu_id(key)));
                }
            }
            let (rect, place) = menu.focus.focused().unwrap();
            assert_eq!(place, Place::Page);
            assert!(clip.contains_rect(rect));
            let Some(MenuAction::Page(page)) = draw(&mut bp, &mut menu, &state, Some(Press::A)) else {
                panic!("confirm must open the focused page");
            };
            assert_eq!(page, target);
            bp.open(page, 2.0);
            assert_eq!(bp.page(), target);
            assert!(!bp.handle_pad_press(&ctx, Press::B, true, state.playing.is_some()));
            let back = bp.drain_presses(Vec::new(), 3.0);
            assert_eq!(back, [(Press::B, false)]);
            bp.back(3.0);
            assert!(bp.active && !bp.in_game() && !state.online());
            assert_eq!(bp.page(), Page::Tab(Tab::Home));
            assert_eq!(bp.focus.current, Some(origin));
        }
    }
}

#[cfg(test)]
#[test]
fn main_menu_footer_keeps_exit_visible_and_selectable() {
    let ctx = egui::Context::default();
    let panel = Rect::from_min_size(egui::Pos2::ZERO, vec2(560.0, 800.0));
    let mut focus = Focus::default();
    focus.current = Some(menu_id("user-header"));
    for (dir, press) in [(None, false), (Some(Dir::Up), true)] {
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(panel), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, dir, press, |_| false, true);
            focus.item(ui, menu_id("user-header"), Rect::from_min_size(panel.min, vec2(550.0, 88.0)), panel, Place::Bar);
            let power = Rect::from_min_size(pos2(0.0, 1100.0), vec2(550.0, 50.0));
            focus.item(ui, menu_id("power"), power, panel, Place::Page);
            let footer = menu_footer(panel, 1.25, View::Main);
            assert!(panel.contains_rect(footer) && footer.height() > 50.0);
            let mut rows = DrawerRows {
                ui, theme: &Theme::default(), focus: &mut focus, clip: footer,
                span: footer.x_range().shrink(28.0), y: footer.top() + 12.0 * 1.25,
                s: 1.25, active: true, place: Place::Bar, open_style: false,
            };
            assert_eq!(footer_exit(&mut rows, false), press);
            if press {
                assert_eq!(focus.current, Some(menu_id("leave")));
                let (rect, place) = focus.focused().unwrap();
                assert_eq!(place, Place::Bar);
                assert!(footer.contains_rect(rect));
            }
        });
        output.textures_delta.clear();
    }
}

#[cfg(test)]
mod power_tests {
    use super::*;
    use std::time::Duration;

    const STATE: Review = Review { account: 7, playing: Some(42), quit_download: None };

    fn shown(view: View) -> Menu {
        let mut m = Menu::new(0.0);
        m.set_view(view);
        assert_eq!(m.focus.current, Some(menu_id("cancel")));
        assert!(!m.review(STATE, false));
        assert!(m.review(STATE, false));
        m.focus.current = view.confirm_id();
        m
    }

    #[test]
    fn navigation_and_activation_cannot_share_a_draw() {
        for reverse in [false, true] {
            for split in [false, true] {
                let mut m = shown(View::ConfirmQuit);
                m.focus.current = Some(menu_id("cancel"));
                let mut keys = [(Press::Move(Dir::Down), false), (Press::A, false)];
                if reverse {
                    keys.reverse();
                }
                for chunk in keys.chunks(if split { 1 } else { 2 }) {
                    m.input(chunk, 1.0);
                }
                assert_eq!(m.take_navigation(true), (Some(Dir::Down), false));
                assert_eq!(m.take_navigation(true), (None, false));
            }
        }
    }

    #[test]
    fn cancel_and_stale_target_reject_late_release() {
        for view in [
            View::ConfirmLeave { from_power: true },
            View::ConfirmLeave { from_power: false },
            View::ConfirmQuit,
            View::ConfirmSignOut,
            View::ConfirmStop(42),
        ] {
            for key in [Press::B, Press::Guide, Press::Start] {
                let mut m = shown(view);
                assert!(m.capture_pad(Press::A));
                m.input(&[(key, false)], 1.0);
                m.input(&[(Press::A, false)], 1.0);
                assert!(m.cancelled);
                assert_eq!(m.view, view.parent().unwrap());
                assert!(!m.release_pad(Some(Duration::from_millis(50))));
                assert_eq!(m.take_navigation(false), (None, false));
            }
            for next in [Review { account: 9, ..STATE }, Review { playing: Some(55), ..STATE }] {
                let mut m = shown(view);
                m.capture_pad(Press::A);
                assert!(!m.review(next, false));
                assert!(m.cancelled);
                assert!(!m.release_pad(Some(Duration::from_millis(10))));
            }
        }
    }

    #[test]
    fn release_is_single_short_and_bound_to_the_original_focus() {
        for (delay, allowed) in
            [(None, false), (Some(10), true), (Some(650), true), (Some(651), false), (Some(2000), false)]
        {
            let mut m = shown(View::ConfirmSignOut);
            assert!(m.capture_pad(Press::A));
            assert_eq!(m.release_pad(delay.map(Duration::from_millis)), allowed);
            assert!(!m.release_pad(Some(Duration::from_millis(1))));
        }
        let mut m = shown(View::ConfirmSignOut);
        m.capture_pad(Press::A);
        m.focus.current = Some(menu_id("cancel"));
        assert!(!m.release_pad(Some(Duration::from_millis(30))));
        let mut m = shown(View::ConfirmQuit);
        m.capture_pad(Press::A);
        m.blur();
        assert_eq!(m.view, View::Power);
        assert_eq!(m.focus.current, Some(menu_id("back")));
        assert!(!m.release_pad(Some(Duration::from_millis(30))));
    }

    #[test]
    fn keyboard_repeat_never_renews_the_short_press() {
        let mut m = shown(View::ConfirmQuit);
        use egui::Key::{Enter, Space};
        let event = |key, pressed, repeat| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };
        for (release, repeat, elapsed, accepted) in [
            (Enter, true, 0.2, false),
            (Space, false, 0.1, false),
            (Enter, false, 1.0, false),
            (Enter, false, 0.1, true),
        ] {
            m.input(&[(Press::A, true)], 1.0);
            m.keyboard(1.0, &[event(Enter, true, false)]);
            assert!(!m.take_navigation(true).1);
            if repeat {
                m.keyboard(1.1, &[event(Enter, true, true)]);
            }
            m.keyboard(1.0 + elapsed, &[event(release, false, false)]);
            assert_eq!(m.take_navigation(true).1, accepted);
            m.keyboard(2.1, &[event(release, false, false)]);
            assert!(!m.take_navigation(true).1);
        }
    }

    #[test]
    fn back_and_outside_click_only_cancel_one_layer() {
        for view in [View::ConfirmQuit, View::ConfirmSignOut, View::ConfirmStop(42),
                     View::ConfirmLeave { from_power: false }, View::ConfirmLeave { from_power: true }] {
            let mut m = shown(view);
            assert!(m.capture_pad(Press::A));
            m.input(&[(Press::B, false)], 1.0);
            assert!(!m.dismiss_outside(1.0));
            assert_eq!(m.view, view.parent().unwrap());
            assert_eq!(m.focus.current, Some(m.view.default_item()));
            assert!(m.closing.is_none());
            assert!(!m.release_pad(Some(Duration::from_millis(50))));
            assert!(std::mem::take(&mut m.cancelled));
            assert!(m.dismiss_outside(2.0));
            assert_eq!(m.closing, Some(2.0));
        }
    }

    #[test]
    fn back_wins_over_guide_in_either_order() {
        let mut presses = [(Press::Guide, false), (Press::B, true)];
        for _ in 0..2 {
            let mut m = Menu::new(0.0);
            assert!(m.input(&presses, 1.0) == Outcome::None);
            assert_eq!(m.closing, Some(1.0));
            presses.reverse();
        }
    }

    #[test]
    fn guide_release_from_launcher_only_opens_cancel_focused_question() {
        let mut menu = Menu::new(0.0);
        assert!(menu.input(&[(Press::Guide, false)], 1.0) == Outcome::LeaveBigPicture);
        menu.ask_leave();
        assert_eq!(menu.view, View::ConfirmLeave { from_power: false });
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
        assert!(!menu.review(STATE, false));
        assert!(menu.input(&[(Press::Guide, false)], 1.1) == Outcome::None);
        assert_eq!(menu.view, View::Main);
    }

    #[test]
    fn changed_download_rejects_held_or_released_quit() {
        for released in [false, true] {
            let mut m = Menu::new(0.0);
            m.set_view(View::ConfirmQuit);
            let first = Review { quit_download: Some(7), ..STATE };
            assert!(!m.review(first, false));
            assert!(m.review(first, false));
            m.focus.current = m.view.confirm_id();
            assert!(m.capture_pad(Press::A));
            if released {
                assert!(m.release_pad(Some(Duration::from_millis(40))));
                m.input(&[(Press::A, false)], 1.0);
            }
            assert!(!m.review(Review { quit_download: Some(8), ..STATE }, false));
            assert!(m.cancelled && m.view == View::Power);
            assert_eq!(m.focus.current, Some(menu_id("back")));
            assert!(!m.release_pad(Some(Duration::from_millis(50))));
            assert_eq!(m.take_navigation(true), (None, false));
        }
    }

    #[test]
    fn quit_warning_tracks_active_item_then_queue_head() {
        let mut state = client::State::default();
        assert_eq!(quit_download(&state), None);
        state.download_queue = vec![9, 8];
        assert_eq!(quit_download(&state), Some(9));
        for app_id in [6, 4] {
            state.downloads.insert(app_id, DownloadStatus { app_id, phase: DownloadPhase::Downloading, ..Default::default() });
        }
        assert_eq!(quit_download(&state), Some(4));
        state.downloads.get_mut(&4).unwrap().downloaded += 1;
        assert_eq!(quit_download(&state), Some(4));
        state.downloads.get_mut(&4).unwrap().phase = DownloadPhase::Done;
        assert_eq!(quit_download(&state), Some(6));
        state.downloads.get_mut(&6).unwrap().phase = DownloadPhase::Failed;
        assert_eq!(quit_download(&state), Some(9));
    }

    #[test]
    fn newly_started_download_and_layer_reject_old_quit() {
        let mut m = shown(View::ConfirmQuit);
        assert!(!m.review(Review { quit_download: Some(9), ..STATE }, false));
        assert!(m.cancelled);
        let mut m = shown(View::ConfirmQuit);
        assert!(!m.review(STATE, true));
        assert!(m.cancelled);
        let mut m = shown(View::ConfirmStop(42));
        assert!(m.review(STATE, true));
    }
}
