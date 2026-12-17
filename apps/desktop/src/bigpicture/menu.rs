//! Big Picture's main and power menus.

use super::focus::{Dir, Focus, Hit, Place, Scroller, ease};
use super::input::Press;
use super::steam_skin_modals::{self, SteamModalPalette};
use super::steam_skin_switch::ActiveSkin;
use super::system::power::{
    ACTIONS as POWER_ACTIONS, Availability, Blocked, Failure, Outcome as PowerOutcome, PowerAction, PowerStatus,
    effective_availability,
};
use super::{BigPicture, Frame, Page, Tab, paint, quick_access};
use client::Command;
use egui::{Align2, Color32, CornerRadius, Id, Rangef, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::{AppId, DownloadPhase, DownloadStatus, Persona, PersonaState, SteamId};
use ui::{Theme, icons, widgets as w};

const OPEN_SECS: f32 = 0.28;
const STEAM_OPEN_SECS: f32 = 0.22;
const STEAM_DRAWER_BASE_WIDTH: f32 = 320.0;
const STEAM_ROW_HEIGHT: f32 = 44.0;
const STEAM_ICON_SIZE: f32 = 20.0;
const STEAM_FONT_SIZE: f32 = 18.0;

// Verified sp.css neutral-grey palette tokens for the Left Steam Menu drawer.
const STEAM_SCRIM_RGB: (u8, u8, u8) = (0x06, 0x0a, 0x0e);
const STEAM_SCRIM_MAX_ALPHA: f32 = 184.0; // 72% opacity (#060a0eb8)
const STEAM_DRAWER_BG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
const STEAM_ELEVATED_BG: Color32 = Color32::from_rgb(0x17, 0x1d, 0x25);
const STEAM_HOVER_BG: Color32 = Color32::from_rgb(0x2d, 0x32, 0x3d);
const STEAM_DIVIDER: Color32 = Color32::from_rgb(0x3d, 0x44, 0x50);
const STEAM_TEXT_IDLE: Color32 = Color32::from_rgb(0xb8, 0xbc, 0xbf);
const STEAM_TEXT_DIM: Color32 = Color32::from_rgb(0x8b, 0x92, 0x9a);
const STEAM_FOCUS_BG: Color32 = Color32::from_rgb(0xff, 0xff, 0xff);
const STEAM_FOCUS_FG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
const STEAM_ACCENT_BLUE: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);
const STEAM_IN_GAME_GREEN: Color32 = Color32::from_rgb(0x59, 0xbf, 0x40);
const STEAM_DANGER: Color32 = Color32::from_rgb(0xd9, 0x41, 0x26);

/// Which viewport edge a slide-over drawer anchors to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DrawerEdge {
    Left,
    Right,
}

/// Returns `true` when `ActiveSkin::SteamGameMode` is active in `egui::Context`
/// temp storage (published by `BigPicture::show`). Defaults to `false`
/// (`ActiveSkin::AuroraDefault`) for zero regression.
pub(super) fn is_steam_skin(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        if let Some(skin) = d.get_temp::<ActiveSkin>(Id::unique("aurora_active_skin")) {
            return skin.is_steam_game_mode();
        }
        if let Some(skin) = d.get_temp::<ActiveSkin>(Id::NULL) {
            return skin.is_steam_game_mode();
        }
        d.get_temp::<bool>(Id::unique("aurora_steam_skin_active")).unwrap_or(false)
    })
}

pub(super) fn steam_drawer_width(screen: Rect, s: f32) -> f32 {
    (STEAM_DRAWER_BASE_WIDTH * s).min(screen.width() * 0.92)
}

fn steam_row_height(s: f32) -> f32 {
    paint::row_height(STEAM_ROW_HEIGHT, s)
}

fn steam_modal_button_height(s: f32) -> f32 {
    paint::row_height(46.0, s)
}

pub(super) fn steam_modal_card_rect(screen: Rect, s: f32, content_height: f32) -> Rect {
    let margin = 24.0 * s;
    let max_w = (screen.width() - margin * 2.0).max(240.0);
    let card_w = (460.0 * s).min(max_w);
    let max_h = (screen.height() - margin * 2.0).max(160.0);
    let min_h = (220.0 * s).min(max_h);
    let card_h = content_height.clamp(min_h, max_h);
    Rect::from_center_size(screen.center(), vec2(card_w, card_h))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Main,
    Power,
    /// Lock/sleep/restart/shut down live on their own page so the existing
    /// Power page keeps its rows and Back visible. No host action lives in
    /// the in-game drawing, which has no launcher session.
    SystemPower,
    ConfirmLeave { from_power: bool },
    ConfirmQuit,
    ConfirmStop(AppId),
    ConfirmSignOut,
    ConfirmSystem(PowerAction),
}

impl View {
    fn parent(self) -> Option<Self> {
        match self {
            Self::Main => None,
            Self::Power | Self::ConfirmStop(_) | Self::ConfirmLeave { from_power: false } => Some(Self::Main),
            Self::ConfirmLeave { from_power: true } => Some(Self::Power),
            Self::ConfirmQuit | Self::ConfirmSignOut | Self::SystemPower => Some(Self::Power),
            Self::ConfirmSystem(_) => Some(Self::SystemPower),
        }
    }

    fn confirm_id(self) -> Option<Id> {
        Some(match self {
            Self::ConfirmLeave { from_power } => Id::unique(("bp-leave", from_power)),
            Self::ConfirmQuit => menu_id("confirm-quit"),
            Self::ConfirmSignOut => menu_id("confirm-signout"),
            Self::ConfirmStop(id) => Id::unique(("bp-stop", id)),
            Self::ConfirmSystem(action) => Id::unique(("bp-system", action)),
            _ => return None,
        })
    }

    fn default_item(self) -> Id {
        menu_id(match self {
            Self::Main => "home",
            Self::Power | Self::SystemPower => "back",
            _ => "cancel",
        })
    }
}

/// Bind the visible question to the account and game that were shown.
/// A changed download warning must also be seen before it can be accepted.
/// A system action is additionally bound to the current availability, so a
/// capability/authorization change revokes an old prompt.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Review {
    account: SteamId,
    playing: Option<AppId>,
    quit_download: Option<AppId>,
    active_download_count: usize,
    power: Option<PowerReview>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PowerReview {
    action: PowerAction,
    availability: Option<Availability>,
}

// Review the warned download item and the active/queued download count so a
// newly started download always invalidates a stale confirmation even when the
// minimum active AppId stays the same.
fn quit_download(state: &client::State) -> Option<AppId> {
    active_downloads(state).map(|d| d.app_id).min().or_else(|| state.download_queue.first().copied())
}

fn active_download_count(state: &client::State) -> usize {
    active_downloads(state).count()
        + state
            .download_queue
            .iter()
            .filter(|id| !state.downloads.get(id).is_some_and(is_active_download))
            .count()
}

fn confirmation_download(view: View, state: &client::State) -> (Option<AppId>, usize) {
    match view {
        View::ConfirmQuit | View::ConfirmSignOut => (quit_download(state), active_download_count(state)),
        // Locking the session does not interrupt a download, so it neither
        // warns nor binds the confirmation to download state.
        View::ConfirmSystem(action) if action != PowerAction::Lock => {
            (quit_download(state), active_download_count(state))
        }
        _ => (None, 0),
    }
}

fn review_snapshot(view: View, state: &client::State, power: &PowerStatus) -> (Review, Option<AppId>) {
    let (download, download_count) = confirmation_download(view, state);
    let power_review = match view {
        View::ConfirmSystem(action) => {
            Some(PowerReview { action, availability: power.confirm_availability(action) })
        }
        _ => None,
    };
    let review = Review {
        account: state.steam_id,
        playing: state.playing,
        quit_download: download,
        active_download_count: download_count,
        power: power_review,
    };
    (review, download)
}

pub struct Menu {
    pad_target: Option<Id>,
    key_down: Option<(egui::Key, f64)>,
    key_requested: bool,
    reviewed: Option<Review>,
    cancelled: bool,
    parent_focus: Option<Id>,
    navigated: bool,
    view: View,
    focus: Focus,
    scroll: Scroller,
    opened: f64,
    closing: Option<f64>,
    dir: Option<Dir>,
    press: bool,
    stick: f32,
    nav_sounds: bool,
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
            parent_focus: None,
            navigated: false,
            focus,
            scroll: Scroller::default(),
            opened: now,
            closing: None,
            dir: None,
            press: false,
            stick: 0.0,
            nav_sounds: true,
        }
    }

    fn capture_parent_focus(&mut self, current: Option<Id>) {
        if self.parent_focus.is_none() {
            self.parent_focus = current;
        }
    }

    fn restore_parent_focus(&self, target: &mut Option<Id>) {
        if !self.navigated
            && let Some(id) = self.parent_focus
        {
            *target = Some(id);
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

    /// Leave the current view for its parent. The system submenu and its
    /// prompts remember the row that opened them; existing confirmations keep
    /// their default-item behaviour. Returns false from Main (drawer closes).
    fn leave_to_parent(&mut self) -> bool {
        let Some(parent) = self.view.parent() else { return false };
        let restore = match self.view {
            View::ConfirmSystem(action) => Some(power_row_id(action)),
            View::SystemPower => Some(menu_id("system")),
            _ => None,
        };
        self.set_view(parent);
        if let Some(id) = restore {
            self.focus.current = Some(id);
        }
        true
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
        // Outside clicks close the drawer from the top-level pages; a
        // confirmation or the system submenu only steps back one layer.
        if matches!(self.view, View::Main | View::Power | View::SystemPower) {
            self.closing = Some(now);
        } else {
            self.leave_to_parent();
        }
        true
    }

    pub(super) fn ask_leave(&mut self) {
        self.set_view(View::ConfirmLeave { from_power: false });
    }

    pub(super) fn blur(&mut self) {
        if self.view.confirm_id().is_some() {
            self.leave_to_parent();
        } else {
            // Safe default on focus loss outside a prompt (unchanged).
            self.set_view(self.view);
        }
        self.cancelled = true;
    }

    // One draw separates a new prompt from confirmation. No idle timer.
    fn review(&mut self, state: Review, in_game: bool) -> bool {
        if self.view.confirm_id().is_none() {
            return false;
        }
        let invalid = match self.view {
            View::ConfirmStop(id) => state.playing != Some(id),
            View::ConfirmSystem(action) => {
                in_game
                    || state.power.is_none_or(|power| {
                        power.action != action
                            || !power.availability.is_some_and(Availability::is_available)
                    })
            }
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
                    super::nav_sound::play(super::nav_sound::Cue::FocusMove, self.nav_sounds);
                }
                Press::A if *keyboard && self.on_confirm() => {
                    self.key_requested = true;
                    super::nav_sound::play(super::nav_sound::Cue::Confirm, self.nav_sounds);
                }
                Press::A => {
                    self.press = true;
                    super::nav_sound::play(super::nav_sound::Cue::Confirm, self.nav_sounds);
                }
                Press::Scroll(delta) => self.stick += f32::from(*delta),
                Press::Guide if self.view == View::Main && !self.cancelled
                    && !presses.iter().any(|(key, _)| matches!(key, Press::B | Press::Start)) => {
                    super::nav_sound::play(super::nav_sound::Cue::Back, self.nav_sounds);
                    return Outcome::LeaveBigPicture;
                }
                Press::B | Press::Guide | Press::Start => {
                    super::nav_sound::play(super::nav_sound::Cue::Back, self.nav_sounds);
                    if self.leave_to_parent() {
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

/// Gate switching from Big Picture to Desktop Mode behind Family View PIN.
///
/// Returns `true` when `RestrictedSurface::DesktopSwitch` is locked, emitting
/// the localized prompt toast and opening the `Unlock` PIN modal instead of
/// leaving Big Picture unguarded. Never gates in-game "Return to game".
fn gate_desktop_switch(bp: &mut BigPicture, actions: &mut Vec<Action>, now_secs: u64) -> bool {
    if bp.in_game() {
        return false;
    }
    if !bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::DesktopSwitch) {
        return false;
    }
    actions.push(Action::Toast(
        t!("Enter PIN to switch to Desktop").to_owned(),
    ));
    bp.open_pin_modal(super::pin_modal::PinModalPurpose::Unlock, now_secs);
    true
}

pub fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect) {
    let Some(mut menu) = bp.menu.take() else {
        return;
    };
    menu.nav_sounds = f.app.prefs.ui_nav_sounds;
    menu.capture_parent_focus(bp.focus.current);
    let steam_skin = is_steam_skin(ui.ctx());
    let (t, s, now) = (f.t.clone(), f.s, f.now);
    let open_secs = if steam_skin { STEAM_OPEN_SECS } else { OPEN_SECS };
    let Some((e, animating)) = drawer_position(now, menu.opened, menu.closing, open_secs, f.app.prefs.bigpicture_instant_menus) else {
        menu.restore_parent_focus(&mut bp.focus.current);
        ui.ctx().request_repaint();
        return;
    };
    if animating {
        ui.ctx().request_repaint();
    }
    let width = if steam_skin {
        steam_drawer_width(screen, s)
    } else {
        (560.0 * s).min(screen.width() * 0.92)
    };
    if bp.surface == super::PictureSurface::Drawer
        && retracted(menu.closing.is_some(), e, width, ui.ctx().pixels_per_point())
    {
        menu.restore_parent_focus(&mut bp.focus.current);
        ui.ctx().request_repaint();
        return;
    }

    let focused = !bp.chat_input_blocked && ui.input(|i| {
        i.viewport().focused != Some(false) && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
    });
    if !focused {
        menu.blur();
    }

    // Capability queries only run when this page is reachable; a snapshot is
    // read-only and never starts a bus operation by itself.
    let mut power = bp.power.snapshot();
    if menu.view == View::SystemPower && power.supported && !power.loading && power.capabilities.is_none() {
        bp.power.probe();
        power = bp.power.snapshot();
    }
    let (review_state, download) = review_snapshot(menu.view, &f.app.state, &power);
    let ready = menu.review(review_state, bp.in_game());
    let cancelled = std::mem::take(&mut menu.cancelled);
    let active = !cancelled && focused && menu.closing.is_none();

    let action = if steam_skin {
        if menu.view == View::Main {
            show_steam_drawer(bp, &mut menu, ui, f, screen, width, e, focused, active)
        } else {
            show_steam_modal(bp, &mut menu, ui, f, screen, e, focused, active, download, ready, &power)
        }
    } else {
        let (panel, outside) = drawer_panel_on_edge(ui, &t, screen, width, s, e, "bp-menu", DrawerEdge::Left);
        if focused && outside && menu.dismiss_outside(now) {
            ui.ctx().request_repaint();
        }
        let pad = (28.0 * s).min(width * 0.12);
        let header_height = (106.0 * s).min(panel.height() * 0.4);
        let header = Rect::from_min_max(panel.min, pos2(panel.right(), panel.top() + header_height));
        ui.painter().hline(header.x_range(), header.bottom(), Stroke::new(1.0, t.surface_hover));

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
            View::Power => power_rows(&mut rows, bp.is_windowed(), bp.in_game(), &power),
            View::SystemPower => system_power_rows(&mut rows, &power),
            view => confirm_rows(
                &mut rows,
                f,
                view,
                download,
                ready && dir.is_none(),
                press.then_some(previous).flatten(),
                &power,
            ),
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
        action
    };

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if f.app.resume.as_ref().is_some_and(|m| m.preparing() || m.has_pending()) {
        // A sleep event can arrive between frame input and dispatch.
        ui.ctx().request_repaint();
        return;
    }
    match action.filter(|_| active) {
        Some(MenuAction::View(view)) => {
            if matches!(view, View::ConfirmLeave { .. })
                && gate_desktop_switch(bp, f.actions, super::pin_modal::current_unix_secs())
            {
                ui.ctx().request_repaint();
                return;
            }
            if view == View::SystemPower {
                bp.power.probe();
            }
            if matches!(view, View::ConfirmSystem(_)) {
                bp.power.clear_outcome();
            }
            // Cancel/blur/stale paths derive the restored row from the view.
            menu.set_view(view);
            ui.ctx().request_repaint();
        }
        Some(MenuAction::Cancel) => {
            menu.leave_to_parent();
            ui.ctx().request_repaint();
        }
        Some(MenuAction::System(action)) => {
            if !bp.power.perform(action) {
                // The snapshot changed between review and dispatch, or a
                // request is already in flight. Never execute a stale confirm;
                // refresh the page instead.
                bp.power.probe();
            }
            // Keep focus on the action row while the request is pending and
            // after its result arrives; backing out to Power restores the
            // System power entry.
            menu.set_view(View::SystemPower);
            menu.focus.current = Some(power_row_id(action));
            ui.ctx().request_repaint();
        }
        Some(MenuAction::Tab(tab)) => {
            if tab == Tab::Store
                && bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Store)
            {
                bp.switch_tab(tab, now, true);
                ui.ctx().request_repaint();
                return;
            }
            menu.navigated = true;
            bp.switch_tab(tab, now, true);
            menu.closing = Some(now);
        }
        Some(MenuAction::Page(page)) => {
            let restricted = match &page {
                Page::Settings => {
                    bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings)
                }
                Page::StoreApp(_) | Page::Cart | Page::DiscoveryQueue(_) | Page::Market(_) => {
                    bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Store)
                }
                _ => false,
            };
            if restricted {
                bp.open(page, now);
                ui.ctx().request_repaint();
                return;
            }
            menu.navigated = true;
            bp.open(page, now);
            menu.closing = Some(now);
        }
        Some(MenuAction::QuickAccess) => {
            bp.open_quick_access(ui.ctx(), quick_access::Section::System, now);
            return;
        }
        Some(MenuAction::Fullscreen) => bp.toggle_fullscreen(ui.ctx()),
        Some(MenuAction::Leave) => {
            if gate_desktop_switch(bp, f.actions, super::pin_modal::current_unix_secs()) {
                ui.ctx().request_repaint();
                return;
            }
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
            // If an active or queued download is running, delegate to SteamApp's
            // unified exit-confirmation guard (Contract D / L08.14) instead of
            // quitting immediately.
            if BigPicture::has_active_downloads(&f.app.state) {
                f.app.request_exit(ui.ctx());
                ui.ctx().request_repaint();
                return;
            }
            // Only confirm_rows can emit Quit.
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
    /// Leave the current page/prompt for its parent, restoring remembered
    /// focus (used by Cancel and the System power page's Back row).
    Cancel,
    /// Queue a user-confirmed system action.
    System(PowerAction),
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
    let downloads = active_download_count(state);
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

fn power_action_label(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => t!("Lock"),
        PowerAction::Sleep => t!("Sleep"),
        PowerAction::Restart => t!("Restart"),
        PowerAction::ShutDown => t!("Shut down"),
    }
}

fn power_action_icon(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => icons::LOCK,
        PowerAction::Sleep => icons::CLOCK,
        PowerAction::Restart => icons::REFRESH,
        PowerAction::ShutDown => icons::POWER,
    }
}

fn power_row_id(action: PowerAction) -> Id {
    menu_id(match action {
        PowerAction::Lock => "sys-lock",
        PowerAction::Sleep => "sys-sleep",
        PowerAction::Restart => "sys-restart",
        PowerAction::ShutDown => "sys-shut-down",
    })
}

fn power_question(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => t!("Lock this session?"),
        PowerAction::Sleep => t!("Put this device to sleep?"),
        PowerAction::Restart => t!("Restart this device?"),
        PowerAction::ShutDown => t!("Shut down this device?"),
    }
}

fn power_consequence(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Lock => t!("The system will be asked to lock this session."),
        PowerAction::Sleep => t!("The device will sleep until you wake it."),
        PowerAction::Restart => t!("All apps and games will close and the device will restart."),
        PowerAction::ShutDown => t!("All apps and games will close and the device will turn off."),
    }
}

// These are the only user-visible causes. A refusal is never described as a
// completed action and never suggests bypassing polkit or inhibitors.
fn blocked_reason(blocked: Blocked) -> &'static str {
    match blocked {
        Blocked::Unsupported => t!("This device does not support this action."),
        Blocked::LockUnsupported => t!("This session does not support screen locking."),
        Blocked::LockHandlerMissing => t!("This session has no verified screen lock handler."),
        Blocked::NotPermitted => t!("System policy does not allow this action."),
        Blocked::Inhibited => t!("Another program is blocking this action."),
        Blocked::NoSession => t!("Aurora is not running in a login session."),
        Blocked::LoginUnavailable => t!("The system login service is not available."),
        Blocked::Timeout => t!("The system did not respond in time."),
        Blocked::Unknown => t!("The system returned an unexpected reply."),
    }
}

fn failure_reason(failure: Failure) -> &'static str {
    match failure {
        Failure::Blocked(blocked) => blocked_reason(blocked),
        Failure::AuthorizationRequired => {
            t!("Administrator authorization is required, but no authorization prompt is available.")
        }
        Failure::AuthorizationCancelled => t!("Authorization was cancelled."),
        Failure::NotAuthorized => {
            t!("The system refused the request. Authorization may be required, or another program may be blocking it.")
        }
        Failure::Failed => t!("The system could not complete the request."),
        Failure::OutcomeUnknown => {
            t!("The request was sent, but the system did not confirm whether it completed.")
        }
    }
}

fn power_rows(rows: &mut DrawerRows<'_>, windowed: bool, in_game: bool, power: &PowerStatus) -> Option<MenuAction> {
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
    ] {
        let value = if key == "fullscreen" { fullscreen } else { "" };
        if rows.button(menu_id(key), icon, label, value, danger) {
            action = Some(result);
        }
    }
    // Host power actions are separate from quitting Aurora and only exist
    // where a Linux logind implementation is compiled in.
    if power.supported {
        rows.separator();
        if power.indeterminate.is_some() {
            rows.note(t!(
                "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
            ));
        } else if power.in_flight.is_some() {
            rows.note(t!("The request may still be sent and complete even if you leave this page; do not send it again."));
        }
        if rows.button(menu_id("system"), icons::POWER, t!("System power"), icons::CARET_RIGHT, false) {
            action = Some(MenuAction::View(View::SystemPower));
        }
    }
    for (key, icon, label, danger, result) in [
        ("quit", icons::POWER, t!("Quit Aurora"), true, MenuAction::View(View::ConfirmQuit)),
        ("back", icons::BACK, t!("Back"), false, MenuAction::View(View::Main)),
    ] {
        if rows.button(menu_id(key), icon, label, "", danger) {
            action = Some(result);
        }
    }
    action
}

fn system_power_rows(rows: &mut DrawerRows<'_>, power: &PowerStatus) -> Option<MenuAction> {
    rows.heading(t!("System power"));
    let mut action = None;
    // Back is first and default-focused: reasons and outcome notes can make
    // this page taller than one viewport at large UI scales.
    if rows.button(menu_id("back"), icons::BACK, t!("Back"), "", false) {
        action = Some(MenuAction::Cancel);
    }
    if let Some(_action) = power.indeterminate {
        rows.note(t!(
            "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
        ));
        return action;
    }
    if power.in_flight.is_some() {
        rows.note(t!("Waiting for the system…"));
        rows.note(t!("The request may still be sent and complete even if you leave this page; do not send it again."));
        // Keep the action row that owns focus addressable without drawing or
        // offering it. This preserves focus restoration when the result
        // arrives, while ensuring a pending action cannot be selected again.
        for kind in POWER_ACTIONS {
            if rows.focus.current == Some(power_row_id(kind)) {
                let rect = rows.next_rect(50.0);
                let _ = rows.tile(power_row_id(kind), rect);
            }
        }
        return action;
    } else if power.loading || power.capabilities.is_none() {
        rows.note(t!("Checking what system power actions are available…"));
    } else {
        match power.outcome {
            Some(PowerOutcome::Accepted(_)) => rows.note(t!("Request sent.")),
            Some(PowerOutcome::Failed(_, failure)) => {
                rows.note(&t!("The request was not completed: {reason}", reason = failure_reason(failure)));
            }
            Some(PowerOutcome::Unknown(_)) => rows.note(t!(
                "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
            )),
            None => {}
        }
    }
    if power.loading {
        return action;
    }
    let Some(capabilities) = &power.capabilities else { return action };
    let values = POWER_ACTIONS.map(|kind| effective_availability(kind, capabilities.actions[kind.index()]));
    let all_blocked_alike = values.first().copied().filter(|first| {
        matches!(first, Availability::Blocked(_)) && values.iter().all(|value| value == first)
    });
    if let Some(Availability::Blocked(blocked)) = all_blocked_alike {
        // A bus/login failure applies to every row; say it once.
        rows.note(blocked_reason(blocked));
        return action;
    }
    for kind in POWER_ACTIONS {
        if effective_availability(kind, capabilities.actions[kind.index()]).is_available()
            && rows.button(power_row_id(kind), power_action_icon(kind), power_action_label(kind), "", false)
        {
            action = Some(MenuAction::View(View::ConfirmSystem(kind)));
        }
    }
    for kind in POWER_ACTIONS {
        if let Availability::Blocked(blocked) = effective_availability(kind, capabilities.actions[kind.index()]) {
            rows.note(&t!("{action} isn't available: {reason}", action = power_action_label(kind), reason = blocked_reason(blocked)));
        }
    }
    action
}

fn confirm_rows(
    rows: &mut DrawerRows<'_>, f: &Frame<'_>, view: View, download: Option<AppId>, ready: bool, pressed: Option<Id>,
    power: &PowerStatus,
) -> Option<MenuAction> {
    let (title, label, icon, action) = match view {
        View::ConfirmLeave { .. } => (t!("Exit Big Picture?"), t!("Exit Big Picture"), icons::DESKTOP, MenuAction::Leave),
        View::ConfirmQuit if download.is_none() => (t!("Quit Aurora?"), t!("Quit Aurora"), icons::POWER, MenuAction::Quit),
        View::ConfirmQuit => (t!("A download is in progress"), t!("Exit anyway"), icons::POWER, MenuAction::Quit),
        View::ConfirmStop(id) => (t!("Stop game"), t!("Stop game"), icons::STOP, MenuAction::Stop(id)),
        View::ConfirmSignOut => (t!("Sign out of account"), t!("Sign out"), icons::SIGN_OUT, MenuAction::SignOut),
        View::ConfirmSystem(action) => {
            (power_question(action), power_action_label(action), power_action_icon(action), MenuAction::System(action))
        }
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
        (View::ConfirmSignOut, _) => {
            if !f.app.demo
                && let Some(who) = super::identity::current(&f.app.state)
            {
                rows.note(&who);
                rows.note(t!("To switch accounts, sign out and choose another account on the sign-in screen."));
            }
            if download.is_some() {
                rows.note(t!("A download is in progress. It may be interrupted."));
            }
        }
        (View::ConfirmSystem(action), _) => {
            rows.note(power_consequence(action));
            if power.confirm_availability(action) == Some(Availability::Challenge) {
                rows.note(t!("The system may ask you to authorize this action."));
            }
            if download.is_some() && action != PowerAction::Lock {
                rows.note(t!("A download is in progress. It may be interrupted."));
            }
            if matches!(action, PowerAction::Restart | PowerAction::ShutDown) && f.app.state.playing.is_some() {
                rows.note(t!("A game is running. It will be closed."));
            }
            if action == PowerAction::Sleep && f.app.state.playing.is_some() {
                rows.note(t!("A game is running. It will be suspended."));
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
    if cancel { Some(MenuAction::Cancel) } else { confirm.then_some(action) }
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
    let duration = super::motion_duration(secs, instant);
    if duration <= 0.0 {
        return closing.is_none().then_some((1.0, false));
    }
    let animating = now - closing.unwrap_or(opened) < f64::from(duration);
    if closing.is_some() && !animating {
        return None;
    }
    let extent = drawer_extent(now, opened, closing, duration);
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

pub(super) fn drawer_panel_rects(screen: Rect, width: f32, extent: f32, edge: DrawerEdge) -> (Rect, Rect) {
    let e = extent.clamp(0.0, 1.0);
    match edge {
        DrawerEdge::Left => {
            let panel = Rect::from_min_size(
                pos2(screen.left() - width * (1.0 - e), screen.top()),
                vec2(width, screen.height()),
            );
            let outside = Rect::from_min_max(
                pos2(panel.right().max(screen.left()), screen.top()),
                screen.max,
            );
            (panel, outside)
        }
        DrawerEdge::Right => {
            let panel = Rect::from_min_size(
                pos2(screen.right() - width * e, screen.top()),
                vec2(width, screen.height()),
            );
            let outside = Rect::from_min_max(
                screen.min,
                pos2(panel.left().min(screen.right()), screen.bottom()),
            );
            (panel, outside)
        }
    }
}

pub(super) fn drawer_panel_on_edge(
    ui: &Ui,
    t: &Theme,
    screen: Rect,
    width: f32,
    s: f32,
    e: f32,
    key: &str,
    edge: DrawerEdge,
) -> (Rect, bool) {
    let (panel, outside) = drawer_panel_rects(screen, width, e, edge);
    let p = ui.painter().with_clip_rect(screen);
    p.rect_filled(screen, 0.0, Color32::from_black_alpha((150.0 * e) as u8));
    paint::shadow(&p, panel, 0.0, s, e, Color32::from_black_alpha(200));
    p.rect_filled(panel, 0.0, t.chrome);
    let accent_edge = match edge {
        DrawerEdge::Left => Rect::from_min_size(pos2(panel.right() - 3.0 * s, panel.top()), vec2(3.0 * s, panel.height())),
        DrawerEdge::Right => Rect::from_min_size(panel.min, vec2(3.0 * s, panel.height())),
    };
    w::gradient(&p, accent_edge, t.accent, t.accent_2, false);
    let visible = panel.intersect(screen);
    if visible.is_positive() {
        ui.interact(visible, Id::unique((key, "panel")), Sense::click());
    }
    let clicked = outside.is_positive()
        && ui.interact(outside, Id::unique((key, "outside")), Sense::click()).clicked();
    (panel, clicked)
}

pub(super) fn drawer_panel(ui: &Ui, t: &Theme, screen: Rect, width: f32, s: f32, e: f32, key: &str) -> (Rect, bool) {
    drawer_panel_on_edge(ui, t, screen, width, s, e, key, DrawerEdge::Right)
}

fn paint_steam_gradient_divider(painter: &egui::Painter, rect: Rect, s: f32) {
    let x0 = rect.left() + rect.width() * 0.12;
    let xm = rect.center().x;
    let x1 = rect.left() + rect.width() * 0.88;
    let h = (2.0 * s).max(1.0);
    let top = rect.center().y - h * 0.5;
    w::gradient(
        painter,
        Rect::from_min_max(pos2(x0, top), pos2(xm, top + h)),
        Color32::TRANSPARENT,
        STEAM_DIVIDER,
        true,
    );
    w::gradient(
        painter,
        Rect::from_min_max(pos2(xm, top), pos2(x1, top + h)),
        STEAM_DIVIDER,
        Color32::TRANSPARENT,
        true,
    );
}

fn steam_left_drawer_panel(ui: &Ui, screen: Rect, width: f32, s: f32, e: f32, key: &str) -> (Rect, bool) {
    let (panel, outside) = drawer_panel_rects(screen, width, e, DrawerEdge::Left);
    let p = ui.painter().with_clip_rect(screen);
    let scrim_alpha = (STEAM_SCRIM_MAX_ALPHA * e.clamp(0.0, 1.0)).round() as u8;
    p.rect_filled(
        screen,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(STEAM_SCRIM_RGB.0, STEAM_SCRIM_RGB.1, STEAM_SCRIM_RGB.2, scrim_alpha),
    );
    p.rect_filled(panel, CornerRadius::ZERO, STEAM_DRAWER_BG);
    p.vline(panel.right(), panel.y_range(), Stroke::new(1.0 * s, STEAM_DIVIDER));
    let visible = panel.intersect(screen);
    if visible.is_positive() {
        ui.interact(visible, Id::unique((key, "steam-panel")), Sense::click());
    }
    let clicked = outside.is_positive()
        && ui.interact(outside, Id::unique((key, "steam-outside")), Sense::click()).clicked();
    (panel, clicked)
}

struct SteamDrawerRows<'a> {
    ui: &'a Ui,
    focus: &'a mut Focus,
    clip: Rect,
    span: Rangef,
    y: f32,
    s: f32,
    active: bool,
    place: Place,
}

impl SteamDrawerRows<'_> {
    fn next_rect(&mut self, height: f32) -> Rect {
        self.next_rect_px(height * self.s)
    }

    fn next_rect_px(&mut self, height_px: f32) -> Rect {
        let rect = Rect::from_min_size(pos2(self.span.min, self.y), vec2(self.span.span(), height_px));
        self.y = rect.bottom() + 2.0 * self.s;
        rect
    }

    fn divider(&mut self) {
        let rect = self.next_rect(14.0);
        paint_steam_gradient_divider(self.ui.painter(), rect, self.s);
    }

    fn running_game(&mut self, state: &client::State, id: AppId) {
        let s = self.s;
        let rect = Rect::from_min_size(
            pos2(self.span.min + 16.0 * s, self.y + 4.0 * s),
            vec2((self.span.span() - 32.0 * s).max(40.0), 58.0 * s),
        );
        self.y = rect.bottom() + 8.0 * s;
        let p = self.ui.painter();
        p.rect_filled(rect, paint::radius(4.0 * s), STEAM_ELEVATED_BG);
        p.rect_stroke(rect, paint::radius(4.0 * s), Stroke::new(1.0 * s, STEAM_DIVIDER), StrokeKind::Inside);
        let x = rect.left() + 14.0 * s;
        let w_max = (rect.width() - 28.0 * s).max(20.0);
        paint::line(
            p,
            pos2(x, rect.top() + 10.0 * s),
            Align2::LEFT_TOP,
            t!("Running game"),
            w::font_semibold(12.5 * s),
            STEAM_IN_GAME_GREEN,
            w_max,
        );
        paint::line(
            p,
            pos2(x, rect.bottom() - 10.0 * s),
            Align2::LEFT_BOTTOM,
            &game_name(state, id),
            w::font_bold(17.0 * s),
            STEAM_FOCUS_BG,
            w_max,
        );
    }

    fn item(&mut self, id: Id, icon: &str, label: &str, value: &str, danger: bool) -> bool {
        let s = self.s;
        let rect = self.next_rect_px(steam_row_height(s));
        let clip = if self.active { self.clip } else { Rect::NOTHING };
        let hit = self.focus.item(self.ui, id, rect, clip, self.place);
        let p = self.ui.painter();
        let bg = if hit.focused {
            STEAM_FOCUS_BG
        } else if hit.glow > 0.0 {
            STEAM_HOVER_BG.gamma_multiply(hit.glow)
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            p.rect_filled(rect, paint::radius(2.0 * s), bg);
        }
        if hit.focused {
            let bar = Rect::from_min_size(rect.min, vec2(3.0 * s, rect.height()));
            p.rect_filled(bar, CornerRadius::ZERO, STEAM_ACCENT_BLUE);
        }
        let fg = if hit.focused {
            STEAM_FOCUS_FG
        } else if danger {
            STEAM_DANGER
        } else if hit.glow > 0.0 {
            STEAM_FOCUS_BG
        } else {
            STEAM_TEXT_IDLE
        };
        let value_fg = if hit.focused { STEAM_FOCUS_FG } else { STEAM_TEXT_DIM };
        let pad_left = 30.0 * s;
        let pad_right = 24.0 * s;
        p.text(
            pos2(rect.left() + pad_left, rect.center().y),
            Align2::LEFT_CENTER,
            icon,
            w::font(STEAM_ICON_SIZE * s),
            fg,
        );
        let value_width = if value.is_empty() {
            0.0
        } else {
            paint::text_width(p, value, w::font_medium(14.0 * s)).min(rect.width() * 0.30)
        };
        let label_x = rect.left() + pad_left + 32.0 * s;
        let label_w = (rect.right() - pad_right - value_width - label_x - 8.0 * s).max(0.0);
        paint::line(
            p,
            pos2(label_x, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font_medium(STEAM_FONT_SIZE * s),
            fg,
            label_w,
        );
        if !value.is_empty() {
            paint::line(
                p,
                pos2(rect.right() - pad_right, rect.center().y),
                Align2::RIGHT_CENTER,
                value,
                w::font_medium(14.0 * s),
                value_fg,
                value_width,
            );
        }
        hit.activated
    }
}

fn steam_drawer_header(bp: &BigPicture, focus: &mut Focus, ui: &Ui, f: &Frame<'_>, rect: Rect, clip: Rect, active: bool) -> bool {
    let s = f.s;
    let me = f.app.state.me();
    let presence = me.map_or(STEAM_TEXT_DIM, |p| {
        if p.in_game() {
            Color32::from_rgb(0x90, 0xba, 0x3c)
        } else if friend_is_online(p) {
            Color32::from_rgb(0x57, 0xcb, 0xde)
        } else {
            Color32::from_rgb(0x89, 0x89, 0x89)
        }
    });
    let hit = (active && f.app.state.steam_id != 0).then(|| {
        focus.item(ui, menu_id("user-header"), rect, if active { clip } else { Rect::NOTHING }, Place::Bar)
    });
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    if let Some(h) = &hit {
        if h.focused {
            ui.painter().rect_filled(rect, CornerRadius::ZERO, STEAM_FOCUS_BG);
            ui.painter().rect_filled(Rect::from_min_size(rect.min, vec2(3.0 * s, rect.height())), CornerRadius::ZERO, STEAM_ACCENT_BLUE);
        } else if h.glow > 0.0 {
            ui.painter().rect_filled(rect, CornerRadius::ZERO, STEAM_HOVER_BG.gamma_multiply(h.glow));
        }
    }
    let pad_left = 24.0 * s;
    let av = Rect::from_center_size(pos2(rect.left() + pad_left + 18.0 * s, rect.center().y), vec2(36.0 * s, 36.0 * s));
    avatar(ui, &f.t, av, me.and_then(|p| p.avatar_hash.as_deref()), presence, s);
    let p = ui.painter();
    let x = av.right() + 12.0 * s;
    let name_fg = if focused { STEAM_FOCUS_FG } else { STEAM_FOCUS_BG };
    let status_fg = if focused { STEAM_FOCUS_FG } else { presence };
    let clock_fg = if focused { STEAM_FOCUS_FG } else { STEAM_TEXT_DIM };
    let width = (rect.right() - 72.0 * s - x).max(0.0);
    paint::line(
        p,
        pos2(x, av.center().y - 1.0 * s),
        Align2::LEFT_BOTTOM,
        &f.app.state.persona_name,
        w::font_semibold(16.0 * s),
        name_fg,
        width,
    );
    if let Some(me) = me {
        let status = crate::shell::status_text(&f.app.state, me);
        paint::line(
            p,
            pos2(x, av.center().y + 2.0 * s),
            Align2::LEFT_TOP,
            &status,
            w::font(13.0 * s),
            status_fg,
            width,
        );
    }
    p.text(
        pos2(rect.right() - 20.0 * s, av.center().y),
        Align2::RIGHT_CENTER,
        &bp.sys_status.clock,
        w::font_medium(14.0 * s),
        clock_fg,
    );
    hit.is_some_and(|h| {
        if let Some(response) = h.response {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        h.activated
    })
}

fn steam_drawer_sections(panel: Rect, s: f32) -> (Rect, Rect, Rect) {
    let header_h = (64.0 * s).min(panel.height() * 0.25);
    let header = Rect::from_min_max(panel.min, pos2(panel.right(), panel.top() + header_h));
    let footer_h = (56.0 * s)
        .max(paint::MIN_HIT_TARGET_PX + (12.0 * s).max(12.0))
        .min(panel.height() * 0.25);
    let footer = Rect::from_min_max(pos2(panel.left(), panel.bottom() - footer_h), panel.max);
    let viewport = Rect::from_min_max(pos2(panel.left(), header.bottom()), footer.right_top());
    (header, viewport, footer)
}

pub(super) fn paint_vertical_scroll_fades(
    painter: &egui::Painter,
    viewport: Rect,
    scroll_pos: f32,
    content_height: f32,
    fade_height: f32,
    bg: Color32,
) {
    if !viewport.is_positive() {
        return;
    }
    let max_scroll = (content_height - viewport.height()).max(0.0);
    if max_scroll <= 1.0 {
        return;
    }
    let fade_h = fade_height.min(viewport.height() * 0.25);
    if fade_h <= 0.0 {
        return;
    }
    if scroll_pos > 1.0 {
        let top_rect = Rect::from_min_max(viewport.min, pos2(viewport.right(), viewport.top() + fade_h));
        w::gradient(painter, top_rect, bg, Color32::TRANSPARENT, false);
    }
    if scroll_pos < max_scroll - 1.0 {
        let bottom_rect = Rect::from_min_max(pos2(viewport.left(), viewport.bottom() - fade_h), viewport.max);
        w::gradient(painter, bottom_rect, Color32::TRANSPARENT, bg, false);
    }
}

fn show_steam_drawer(
    bp: &BigPicture,
    menu: &mut Menu,
    ui: &mut Ui,
    f: &Frame<'_>,
    screen: Rect,
    width: f32,
    e: f32,
    focused: bool,
    active: bool,
) -> Option<MenuAction> {
    let (s, now) = (f.s, f.now);
    let (panel, outside) = steam_left_drawer_panel(ui, screen, width, s, e, "bp-menu");
    if focused && outside && menu.dismiss_outside(now) {
        ui.ctx().request_repaint();
    }
    let (header, viewport, footer) = steam_drawer_sections(panel, s);
    let body_clip = viewport.intersect(screen);
    let body_ui = clipped_child(ui, viewport, body_clip);
    let top = viewport.top() - menu.scroll.pos;

    ui.input(|i| menu.keyboard(now, &i.raw.events));
    let (dir, press) = menu.take_navigation(active);
    menu.focus.begin_drawer(ui, dir, press, |_| false, true);

    let header_clicked = steam_drawer_header(bp, &mut menu.focus, ui, f, header, header.intersect(screen), active);
    paint_steam_gradient_divider(
        ui.painter(),
        Rect::from_min_max(pos2(panel.left(), header.bottom() - 2.0 * s), pos2(panel.right(), header.bottom() + 2.0 * s)),
        s,
    );

    let span = Rangef::new(panel.left(), panel.right());
    let mut rows = SteamDrawerRows {
        ui: &body_ui,
        focus: &mut menu.focus,
        clip: body_clip,
        span,
        y: top + 6.0 * s,
        s,
        active,
        place: Place::Page,
    };

    let mut action = steam_main_rows(&mut rows, &f.app.state, bp.in_game());
    if header_clicked && action.is_none() && f.app.state.steam_id != 0 {
        action = Some(MenuAction::Page(Page::Profile(f.app.state.steam_id)));
    }
    let height = rows.y - top + 18.0 * s;
    paint_vertical_scroll_fades(body_ui.painter(), viewport, menu.scroll.pos, height, 20.0 * s, STEAM_DRAWER_BG);

    if footer.is_positive() {
        let clip = footer.intersect(screen);
        let footer_ui = clipped_child(ui, footer, clip);
        paint_steam_gradient_divider(
            footer_ui.painter(),
            Rect::from_min_max(pos2(footer.left(), footer.top()), pos2(footer.right(), footer.top() + 4.0 * s)),
            s,
        );
        let mut footer_rows = SteamDrawerRows {
            ui: &footer_ui,
            focus: &mut menu.focus,
            clip,
            span,
            y: footer.top() + 6.0 * s,
            s,
            active,
            place: Place::Bar,
        };
        let (icon, label) = if bp.in_game() {
            (icons::PLAY, t!("Return to game"))
        } else {
            (icons::DESKTOP, t!("Exit Big Picture"))
        };
        if footer_rows.item(menu_id("leave"), icon, label, "", false) {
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
    action
}

fn steam_main_rows(rows: &mut SteamDrawerRows<'_>, state: &client::State, in_game: bool) -> Option<MenuAction> {
    let mut action = None;
    if let Some(id) = state.playing {
        rows.running_game(state, id);
        let resume_label = if in_game {
            t!("Resume")
        } else {
            t!("Game details")
        };
        if rows.item(menu_id("game"), icons::PLAY, resume_label, "", false) {
            action = Some(if in_game { MenuAction::Leave } else { MenuAction::Page(Page::Game(id)) });
        }
        if rows.item(
            menu_id("controller"),
            icons::CONTROLLER,
            t!("Controller settings"),
            "",
            false,
        ) {
            action = Some(MenuAction::Page(Page::Controller(id)));
        }
        if rows.item(
            menu_id("stop"),
            icons::STOP,
            t!("Stop game"),
            "",
            true,
        ) {
            action = Some(MenuAction::View(View::ConfirmStop(id)));
        }
        rows.divider();
    }

    let downloads = active_download_count(state);
    let online = state
        .friends
        .iter()
        .filter(|(id, relation)| {
            **relation == model::Relationship::Friend && state.personas.get(id).is_some_and(friend_is_online)
        })
        .count();
    let downloads = (downloads > 0).then(|| downloads.to_string()).unwrap_or_default();
    let online = (online > 0).then(|| online.to_string()).unwrap_or_default();

    // Exact Steam Game Mode menu order:
    // Home · Library · Store · Friends & Chat · Media · Downloads · Settings · [divider] · Power
    if rows.item(menu_id("home"), icons::HOUSE, Tab::Home.label(), "", false) {
        action = Some(MenuAction::Tab(Tab::Home));
    }
    if rows.item(menu_id("library"), icons::BOOKS, Tab::Library.label(), "", false) {
        action = Some(MenuAction::Tab(Tab::Library));
    }
    if rows.item(menu_id("store"), icons::STORE, Tab::Store.label(), "", false) {
        action = Some(MenuAction::Tab(Tab::Store));
    }
    if rows.item(
        menu_id("friends"),
        icons::USERS,
        t!("Friends & Chat"),
        online.as_str(),
        false,
    ) {
        action = Some(MenuAction::Tab(Tab::Friends));
    }
    if rows.item(menu_id("media"), icons::IMAGE, t!("Screenshots"), "", false) {
        #[cfg(target_os = "linux")]
        {
            action = Some(MenuAction::Page(Page::Media(state.playing.unwrap_or(0))));
        }
        #[cfg(not(target_os = "linux"))]
        {
            action = Some(MenuAction::Tab(Tab::Library));
        }
    }
    if rows.item(menu_id("downloads"), icons::DOWNLOAD, Tab::Downloads.label(), downloads.as_str(), false) {
        action = Some(MenuAction::Tab(Tab::Downloads));
    }
    if rows.item(menu_id("settings"), icons::GEAR, t!("Settings"), "", false) {
        action = Some(MenuAction::Page(Page::Settings));
    }
    rows.divider();
    if rows.item(menu_id("power"), icons::POWER, t!("Power"), icons::CARET_RIGHT, false) {
        action = Some(MenuAction::View(View::Power));
    }
    action
}

struct SteamModalRows<'a> {
    ui: &'a Ui,
    focus: &'a mut Focus,
    palette: &'a SteamModalPalette,
    clip: Rect,
    span: Rangef,
    y: f32,
    s: f32,
    active: bool,
}

impl SteamModalRows<'_> {
    fn next_rect(&mut self, height: f32) -> Rect {
        self.next_rect_px(height * self.s)
    }

    fn next_rect_px(&mut self, height_px: f32) -> Rect {
        let rect = Rect::from_min_size(pos2(self.span.min, self.y), vec2(self.span.span(), height_px));
        self.y = rect.bottom() + 8.0 * self.s;
        rect
    }

    fn heading(&mut self, label: &str) {
        let rect = self.next_rect(32.0);
        paint::line(
            self.ui.painter(),
            pos2(rect.left(), rect.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font_bold(22.0 * self.s),
            self.palette.header_text,
            rect.width(),
        );
    }

    fn note(&mut self, text: &str) {
        let r = paint::wrapped(
            self.ui.painter(),
            pos2(self.span.min, self.y),
            text,
            w::font(15.0 * self.s),
            self.palette.body_text,
            self.span.span().max(40.0),
            4,
        );
        self.y = r.bottom() + 12.0 * self.s;
    }

    fn warning_banner(&mut self, text: &str) {
        let s = self.s;
        let est_h = (52.0 * s).max(40.0);
        let rect = Rect::from_min_size(pos2(self.span.min, self.y), vec2(self.span.span(), est_h));
        steam_skin_modals::paint_download_warning_banner(self.ui.painter(), rect, text, s, self.palette);
        self.y = rect.bottom() + 12.0 * s;
    }

    fn separator(&mut self) {
        let rect = self.next_rect(12.0);
        paint_steam_gradient_divider(self.ui.painter(), rect, self.s);
    }

    fn tile(&mut self, id: Id, rect: Rect, danger: bool) -> Hit {
        let clip = if self.active { self.clip } else { Rect::NOTHING };
        let hit = self.focus.item(self.ui, id, rect, clip, Place::Page);
        let p = self.ui.painter();
        let bg = if hit.focused {
            self.palette.button_focused_fill
        } else if hit.glow > 0.0 {
            w::mix(self.palette.button_fill, STEAM_DIVIDER, hit.glow)
        } else {
            self.palette.button_fill
        };
        let r = paint::radius(4.0 * self.s);
        p.rect_filled(rect, r, bg);
        if danger && !hit.focused {
            let dot_r = 3.5 * self.s;
            p.circle_filled(pos2(rect.left() + 14.0 * self.s, rect.center().y), dot_r, self.palette.destructive_accent);
        }
        hit
    }

    fn button_label(&self, rect: Rect, icon: &str, label: &str, value: &str, focused: bool, danger: bool) {
        let s = self.s;
        let p = self.ui.painter();
        let fg = if focused {
            self.palette.button_focused_text
        } else if danger {
            self.palette.destructive_accent
        } else {
            self.palette.button_text
        };
        let value_fg = if focused { self.palette.button_focused_text } else { self.palette.body_text };
        let pad_x = if danger && !focused { 26.0 * s } else { 16.0 * s };
        p.text(pos2(rect.left() + pad_x, rect.center().y), Align2::LEFT_CENTER, icon, w::font(18.0 * s), fg);
        let value_w = if value.is_empty() {
            0.0
        } else {
            paint::text_width(p, value, w::font_medium(15.0 * s)).min(rect.width() * 0.34)
        };
        let x = rect.left() + pad_x + 28.0 * s;
        let max_w = (rect.right() - 16.0 * s - value_w - x).max(0.0);
        paint::line(p, pos2(x, rect.center().y), Align2::LEFT_CENTER, label, w::font_semibold(16.5 * s), fg, max_w);
        if !value.is_empty() {
            paint::line(
                p,
                pos2(rect.right() - 16.0 * s, rect.center().y),
                Align2::RIGHT_CENTER,
                value,
                w::font_medium(15.0 * s),
                value_fg,
                value_w,
            );
        }
    }

    fn button(&mut self, id: Id, icon: &str, label: &str, value: &str, danger: bool) -> bool {
        let rect = self.next_rect_px(steam_modal_button_height(self.s));
        let hit = self.tile(id, rect, danger);
        self.button_label(rect, icon, label, value, hit.focused, danger);
        hit.activated
    }
}

fn estimated_steam_modal_height(view: View, s: f32, power: &PowerStatus, has_download: bool, in_game: bool) -> f32 {
    match view {
        View::Power => {
            if in_game {
                270.0 * s
            } else if power.supported {
                470.0 * s
            } else {
                400.0 * s
            }
        }
        View::SystemPower => 440.0 * s,
        _ => {
            let base = 260.0 * s;
            if has_download { base + 84.0 * s } else { base + 36.0 * s }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn show_steam_modal(
    bp: &BigPicture,
    menu: &mut Menu,
    ui: &mut Ui,
    f: &Frame<'_>,
    screen: Rect,
    e: f32,
    focused: bool,
    active: bool,
    download: Option<AppId>,
    ready: bool,
    power: &PowerStatus,
) -> Option<MenuAction> {
    let (s, now) = (f.s, f.now);
    let palette = SteamModalPalette::steam_deck();
    let est_h = estimated_steam_modal_height(menu.view, s, power, download.is_some(), bp.in_game());
    let card_rect = steam_modal_card_rect(screen, s, est_h);

    let p = ui.painter().with_clip_rect(screen);
    steam_skin_modals::paint_modal_shell(&p, screen, card_rect, s, e, &palette);

    // Backdrop sits behind the card; clicking outside the card steps back one layer.
    let backdrop_resp = ui.interact(screen, Id::unique("bp-steam-modal-backdrop"), Sense::click());
    let card_resp = ui.interact(card_rect, Id::unique("bp-steam-modal-card"), Sense::click());
    let outside = backdrop_resp.clicked() && !card_resp.clicked() && !ui.rect_contains_pointer(card_rect);
    if focused && outside && menu.dismiss_outside(now) {
        ui.ctx().request_repaint();
    }

    let pad = 24.0 * s;
    let viewport = card_rect.shrink2(vec2(pad, pad));
    let body_clip = viewport.intersect(screen);
    let body_ui = clipped_child(ui, viewport, body_clip);
    let top = viewport.top() - menu.scroll.pos;

    ui.input(|i| menu.keyboard(now, &i.raw.events));
    let (dir, press) = menu.take_navigation(active);
    let previous = menu.focus.current;
    menu.focus.begin_drawer(ui, dir, press, |_| false, false);

    let mut rows = SteamModalRows {
        ui: &body_ui,
        focus: &mut menu.focus,
        palette: &palette,
        clip: body_clip,
        span: viewport.x_range(),
        y: top,
        s,
        active,
    };

    let action = match menu.view {
        View::Power => steam_power_modal_rows(&mut rows, bp.is_windowed(), bp.in_game(), power),
        View::SystemPower => steam_system_power_modal_rows(&mut rows, power),
        view => steam_confirm_modal_rows(
            &mut rows,
            f,
            view,
            download,
            ready && dir.is_none(),
            press.then_some(previous).flatten(),
            power,
        ),
    };

    let height = rows.y - top + 6.0 * s;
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
    action
}

fn steam_power_modal_rows(rows: &mut SteamModalRows<'_>, windowed: bool, in_game: bool, power: &PowerStatus) -> Option<MenuAction> {
    rows.heading(t!("Power"));
    if in_game {
        rows.note(t!("Session and desktop controls are available from the launcher after the game closes."));
        if rows.button(menu_id("leave"), icons::PLAY, t!("Return to game"), "", false) {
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
    ] {
        let value = if key == "fullscreen" { fullscreen } else { "" };
        if rows.button(menu_id(key), icon, label, value, danger) {
            action = Some(result);
        }
    }
    if power.supported {
        rows.separator();
        if power.indeterminate.is_some() {
            rows.note(t!(
                "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
            ));
        } else if power.in_flight.is_some() {
            rows.note(t!("The request may still be sent and complete even if you leave this page; do not send it again."));
        }
        if rows.button(menu_id("system"), icons::POWER, t!("System power"), icons::CARET_RIGHT, false) {
            action = Some(MenuAction::View(View::SystemPower));
        }
    }
    for (key, icon, label, danger, result) in [
        ("quit", icons::POWER, t!("Quit Aurora"), true, MenuAction::View(View::ConfirmQuit)),
        ("back", icons::BACK, t!("Back"), false, MenuAction::View(View::Main)),
    ] {
        if rows.button(menu_id(key), icon, label, "", danger) {
            action = Some(result);
        }
    }
    action
}

fn steam_system_power_modal_rows(rows: &mut SteamModalRows<'_>, power: &PowerStatus) -> Option<MenuAction> {
    rows.heading(t!("System power"));
    let mut action = None;
    if rows.button(menu_id("back"), icons::BACK, t!("Back"), "", false) {
        action = Some(MenuAction::Cancel);
    }
    if power.indeterminate.is_some() {
        rows.note(t!(
            "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
        ));
        return action;
    }
    if power.in_flight.is_some() {
        rows.note(t!("Waiting for the system…"));
        rows.note(t!("The request may still be sent and complete even if you leave this page; do not send it again."));
        for kind in POWER_ACTIONS {
            if rows.focus.current == Some(power_row_id(kind)) {
                let rect = rows.next_rect(46.0);
                let _ = rows.tile(power_row_id(kind), rect, false);
            }
        }
        return action;
    } else if power.loading || power.capabilities.is_none() {
        rows.note(t!("Checking what system power actions are available…"));
    } else {
        match power.outcome {
            Some(PowerOutcome::Accepted(_)) => rows.note(t!("Request sent.")),
            Some(PowerOutcome::Failed(_, failure)) => {
                rows.note(&t!("The request was not completed: {reason}", reason = failure_reason(failure)));
            }
            Some(PowerOutcome::Unknown(_)) => rows.note(t!(
                "The request was sent, but the system did not confirm whether it completed. It may still complete; do not repeat it. Restart Aurora before trying another system power action."
            )),
            None => {}
        }
    }
    if power.loading {
        return action;
    }
    let Some(capabilities) = &power.capabilities else { return action };
    let values = POWER_ACTIONS.map(|kind| effective_availability(kind, capabilities.actions[kind.index()]));
    let all_blocked_alike = values.first().copied().filter(|first| {
        matches!(first, Availability::Blocked(_)) && values.iter().all(|value| value == first)
    });
    if let Some(Availability::Blocked(blocked)) = all_blocked_alike {
        rows.note(blocked_reason(blocked));
        return action;
    }
    for kind in POWER_ACTIONS {
        if effective_availability(kind, capabilities.actions[kind.index()]).is_available()
            && rows.button(power_row_id(kind), power_action_icon(kind), power_action_label(kind), "", matches!(kind, PowerAction::Restart | PowerAction::ShutDown))
        {
            action = Some(MenuAction::View(View::ConfirmSystem(kind)));
        }
    }
    for kind in POWER_ACTIONS {
        if let Availability::Blocked(blocked) = effective_availability(kind, capabilities.actions[kind.index()]) {
            rows.note(&t!("{action} isn't available: {reason}", action = power_action_label(kind), reason = blocked_reason(blocked)));
        }
    }
    action
}

fn steam_confirm_modal_rows(
    rows: &mut SteamModalRows<'_>,
    f: &Frame<'_>,
    view: View,
    download: Option<AppId>,
    ready: bool,
    pressed: Option<Id>,
    power: &PowerStatus,
) -> Option<MenuAction> {
    let (title, label, icon, action) = match view {
        View::ConfirmLeave { .. } => (t!("Exit Big Picture?"), t!("Exit Big Picture"), icons::DESKTOP, MenuAction::Leave),
        View::ConfirmQuit if download.is_none() => (t!("Quit Aurora?"), t!("Quit Aurora"), icons::POWER, MenuAction::Quit),
        View::ConfirmQuit => (t!("A download is in progress"), t!("Exit anyway"), icons::POWER, MenuAction::Quit),
        View::ConfirmStop(id) => (t!("Stop game"), t!("Stop game"), icons::STOP, MenuAction::Stop(id)),
        View::ConfirmSignOut => (t!("Sign out of account"), t!("Sign out"), icons::SIGN_OUT, MenuAction::SignOut),
        View::ConfirmSystem(action) => {
            (power_question(action), power_action_label(action), power_action_icon(action), MenuAction::System(action))
        }
        _ => unreachable!(),
    };
    rows.heading(title);
    match (view, download) {
        (View::ConfirmQuit, Some(id)) => {
            let game = game_name(&f.app.state, id);
            rows.warning_banner(&t!(
                "{game} is still downloading. If you exit, it continues the next time you open Aurora.",
                game = game
            ));
        }
        (View::ConfirmStop(id), _) => rows.note(&game_name(&f.app.state, id)),
        (View::ConfirmSignOut, _) => {
            if !f.app.demo
                && let Some(who) = super::identity::current(&f.app.state)
            {
                rows.note(&who);
                rows.note(t!("To switch accounts, sign out and choose another account on the sign-in screen."));
            }
            if download.is_some() {
                rows.warning_banner(t!("A download is in progress. It may be interrupted."));
            }
        }
        (View::ConfirmSystem(action), _) => {
            rows.note(power_consequence(action));
            if power.confirm_availability(action) == Some(Availability::Challenge) {
                rows.note(t!("The system may ask you to authorize this action."));
            }
            if download.is_some() && action != PowerAction::Lock {
                rows.warning_banner(t!("A download is in progress. It may be interrupted."));
            }
            if matches!(action, PowerAction::Restart | PowerAction::ShutDown) && f.app.state.playing.is_some() {
                rows.note(t!("A game is running. It will be closed."));
            }
            if action == PowerAction::Sleep && f.app.state.playing.is_some() {
                rows.note(t!("A game is running. It will be suspended."));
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
    let rect = rows.next_rect(46.0);
    let hit = rows.tile(id, rect, true);
    rows.button_label(rect, icon, label, "", hit.focused, true);
    let tapped = hit.response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let confirm = ready && hit.activated && (tapped || pressed == Some(id));
    if cancel { Some(MenuAction::Cancel) } else { confirm.then_some(action) }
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
    fn quit_download_detects_active_paused_and_queued_and_ignores_finished() {
        let mut state = client::State::default();
        assert_eq!(quit_download(&state), None);

        state.downloads.insert(
            10,
            DownloadStatus { app_id: 10, phase: DownloadPhase::Done, ..Default::default() },
        );
        state.downloads.insert(
            11,
            DownloadStatus { app_id: 11, phase: DownloadPhase::Failed, ..Default::default() },
        );
        assert_eq!(quit_download(&state), None);

        state.download_queue.push(42);
        assert_eq!(quit_download(&state), Some(42));

        state.downloads.insert(
            17,
            DownloadStatus { app_id: 17, phase: DownloadPhase::Downloading, paused: true, ..Default::default() },
        );
        assert_eq!(quit_download(&state), Some(17));

        let mut menu = Menu::new(0.0);
        menu.set_view(View::ConfirmQuit);
        assert_eq!(menu.focus.current, Some(menu_id("cancel")));
        let first_review = Review {
            account: 7,
            playing: None,
            quit_download: quit_download(&state),
            active_download_count: active_download_count(&state),
            power: None,
        };
        // First frame must be reviewed before confirmation can succeed.
        assert!(!menu.review(first_review, false));
        assert!(menu.review(first_review, false));
        // Canceling via B returns to Power without exiting.
        menu.input(&[(Press::B, false)], 1.0);
        assert_eq!(menu.view, View::Power);
        assert!(menu.closing.is_none());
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

    #[test]
    fn left_drawer_slides_from_x_zero_and_right_drawer_stays_on_right_edge() {
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0));
        let width = steam_drawer_width(screen, 1.0);
        assert!((width - 320.0).abs() < 0.01);

        let (closed_l, out_closed_l) = drawer_panel_rects(screen, width, 0.0, DrawerEdge::Left);
        assert!((closed_l.right() - 0.0).abs() < 0.01);
        assert!((closed_l.left() - -320.0).abs() < 0.01);
        assert_eq!(out_closed_l, screen);

        let (mid_l, out_mid_l) = drawer_panel_rects(screen, width, 0.5, DrawerEdge::Left);
        assert!((mid_l.left() - -160.0).abs() < 0.01);
        assert!((mid_l.right() - 160.0).abs() < 0.01);
        assert!((out_mid_l.left() - 160.0).abs() < 0.01);

        let (open_l, out_open_l) = drawer_panel_rects(screen, width, 1.0, DrawerEdge::Left);
        assert!((open_l.left() - 0.0).abs() < 0.01);
        assert!((open_l.right() - 320.0).abs() < 0.01);
        assert!((out_open_l.left() - 320.0).abs() < 0.01);
        assert!((out_open_l.right() - 1920.0).abs() < 0.01);

        let (open_r, out_open_r) = drawer_panel_rects(screen, 380.0, 1.0, DrawerEdge::Right);
        assert!((open_r.right() - 1920.0).abs() < 0.01);
        assert!((open_r.left() - (1920.0 - 380.0)).abs() < 0.01);
        assert!((out_open_r.right() - open_r.left()).abs() < 0.01);
    }

    #[test]
    fn menu_captures_and_restores_parent_focus_unless_navigated() {
        let origin = Id::unique("parent-tile");
        let mut menu = Menu::new(0.0);
        menu.capture_parent_focus(Some(origin));
        // Subsequent frames must not overwrite the captured origin.
        menu.capture_parent_focus(Some(Id::unique("other-tile")));
        assert_eq!(menu.parent_focus, Some(origin));

        let mut bp_focus = None;
        menu.restore_parent_focus(&mut bp_focus);
        assert_eq!(bp_focus, Some(origin));

        // When the menu navigated to a new tab/page, closing must not clobber the new focus.
        let new_target = Id::unique("new-page-focus");
        let mut bp_focus_after_nav = Some(new_target);
        menu.navigated = true;
        menu.restore_parent_focus(&mut bp_focus_after_nav);
        assert_eq!(bp_focus_after_nav, Some(new_target));
    }

    #[test]
    fn steam_skin_detection_defaults_to_aurora_and_tracks_active_skin() {
        let ctx = egui::Context::default();
        assert!(!is_steam_skin(&ctx));

        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        assert!(is_steam_skin(&ctx));

        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault));
        assert!(!is_steam_skin(&ctx));
    }

    #[test]
    fn steam_modal_card_is_centered_and_bounded_at_720p_and_1080p() {
        for (w, h, s) in [(1280.0, 720.0, 1.0), (1920.0, 1080.0, 1.35)] {
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(w, h));
            let card = steam_modal_card_rect(screen, s, 400.0 * s);
            assert!(screen.contains_rect(card));
            assert!((card.center().x - screen.center().x).abs() < 0.5);
            assert!((card.center().y - screen.center().y).abs() < 0.5);
            assert!((card.width() - (460.0 * s).min(w - 48.0 * s)).abs() < 0.5);
        }
    }

    #[test]
    fn steam_drawer_width_scales_from_320px_and_clamps_narrow_viewports() {
        let wide = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0));
        assert!((steam_drawer_width(wide, 1.0) - 320.0).abs() < 0.01);
        assert!((steam_drawer_width(wide, 1.25) - 400.0).abs() < 0.01);

        let narrow = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 600.0));
        assert!((steam_drawer_width(narrow, 1.0) - 300.0 * 0.92).abs() < 0.01);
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
            let power = bp.power.snapshot();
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
                    View::Power => power_rows(&mut rows, false, false, &power),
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

    const STATE: Review = Review {
        account: 7,
        playing: Some(42),
        quit_download: None,
        active_download_count: 0,
        power: None,
    };

    fn review_for(view: View) -> Review {
        let power = match view {
            View::ConfirmSystem(action) => {
                Some(PowerReview { action, availability: Some(Availability::Ready) })
            }
            _ => None,
        };
        Review { power, ..STATE }
    }

    fn shown(view: View) -> Menu {
        let state = review_for(view);
        let mut m = Menu::new(0.0);
        m.set_view(view);
        assert_eq!(m.focus.current, Some(menu_id("cancel")));
        assert!(!m.review(state, false));
        assert!(m.review(state, false));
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

    #[test]
    fn system_power_views_have_safe_defaults_and_parents() {
        assert_eq!(View::SystemPower.parent(), Some(View::Power));
        assert_eq!(View::SystemPower.default_item(), menu_id("back"));
        let mut ids = std::collections::HashSet::new();
        for action in POWER_ACTIONS {
            let view = View::ConfirmSystem(action);
            assert_eq!(view.parent(), Some(View::SystemPower));
            assert_eq!(view.default_item(), menu_id("cancel"));
            assert!(view.confirm_id().is_some());
            assert!(ids.insert(view.confirm_id().unwrap()), "each system action needs its own confirm id");
        }
        assert_eq!(ids.len(), POWER_ACTIONS.len());
    }

    #[test]
    fn system_confirmation_needs_a_fresh_ready_capability() {
        for action in POWER_ACTIONS {
            let view = View::ConfirmSystem(action);
            let ready = Review {
                power: Some(PowerReview { action, availability: Some(Availability::Ready) }),
                ..STATE
            };
            let challenge = Review {
                power: Some(PowerReview { action, availability: Some(Availability::Challenge) }),
                ..STATE
            };
            let blocked = Review {
                power: Some(PowerReview { action, availability: Some(Availability::Blocked(Blocked::NotPermitted)) }),
                ..STATE
            };
            let loading = Review {
                power: Some(PowerReview { action, availability: None }),
                ..STATE
            };
            let mut m = Menu::new(0.0);
            m.set_view(view);
            // One draw separates the question from confirmation.
            assert!(!m.review(ready, false));
            assert!(m.review(ready, false));
            // A changed capability revokes the prompt and restores the row.
            assert!(!m.review(challenge, false));
            assert!(m.cancelled);
            assert_eq!(m.view, View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            for invalid in [blocked, loading] {
                let mut m = Menu::new(0.0);
                m.set_view(view);
                assert!(!m.review(invalid, false));
                assert!(m.cancelled && m.view == View::SystemPower);
                assert_eq!(m.focus.current, Some(power_row_id(action)));
            }
            // The in-game layer never owns host power.
            let mut m = Menu::new(0.0);
            m.set_view(view);
            assert!(!m.review(ready, true));
            assert!(m.cancelled && m.view == View::SystemPower);
            // Another action's capability cannot satisfy this prompt.
            let other = if action == PowerAction::Lock { PowerAction::Sleep } else { PowerAction::Lock };
            let mismatch = Review {
                power: Some(PowerReview { action: other, availability: Some(Availability::Ready) }),
                ..STATE
            };
            let mut m = Menu::new(0.0);
            m.set_view(view);
            assert!(!m.review(mismatch, false));
            assert!(m.cancelled && m.view == View::SystemPower);
        }
    }

    #[test]
    fn system_confirm_cancel_and_blur_restore_the_opening_row() {
        for action in POWER_ACTIONS {
            let state = Review {
                power: Some(PowerReview { action, availability: Some(Availability::Ready) }),
                ..STATE
            };
            let open = |m: &mut Menu| {
                m.set_view(View::Power);
                m.set_view(View::SystemPower);
                m.set_view(View::ConfirmSystem(action));
                assert!(!m.review(state, false));
                assert!(m.review(state, false));
                m.focus.current = m.view.confirm_id();
            };
            // B returns to the action row; a second back restores the System
            // power entry on the Power page.
            let mut m = Menu::new(0.0);
            open(&mut m);
            assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
            assert_eq!(m.view, View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            assert!(m.cancelled && m.closing.is_none());
            assert!(m.input(&[(Press::B, false)], 2.0) == Outcome::None);
            assert_eq!(m.view, View::Power);
            assert_eq!(m.focus.current, Some(menu_id("system")));
            assert!(m.closing.is_none());
            // Blur behaves like cancel for the prompt.
            let mut m = Menu::new(0.0);
            open(&mut m);
            m.blur();
            assert_eq!(m.view, View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            assert!(m.cancelled);
            // Outside click steps back one layer from a prompt, but closes the
            // drawer from the System power page like the Power page.
            let mut m = Menu::new(0.0);
            open(&mut m);
            assert!(m.dismiss_outside(3.0));
            assert_eq!(m.view, View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            assert!(m.closing.is_none());
            let mut m = Menu::new(0.0);
            m.set_view(View::Power);
            m.set_view(View::SystemPower);
            assert!(m.dismiss_outside(4.0));
            assert_eq!(m.closing, Some(4.0));
        }
    }

    #[test]
    fn system_confirm_cancels_without_leaking_a_release() {
        for action in POWER_ACTIONS {
            for key in [Press::B, Press::Guide, Press::Start] {
                let state = Review {
                    power: Some(PowerReview { action, availability: Some(Availability::Ready) }),
                    ..STATE
                };
                let mut m = Menu::new(0.0);
                m.set_view(View::ConfirmSystem(action));
                assert!(!m.review(state, false));
                assert!(m.review(state, false));
                m.focus.current = m.view.confirm_id();
                assert!(m.capture_pad(Press::A));
                m.input(&[(key, false)], 1.0);
                m.input(&[(Press::A, false)], 1.0);
                assert!(m.cancelled);
                assert_eq!(m.view, View::SystemPower);
                assert_eq!(m.focus.current, Some(power_row_id(action)));
                assert!(!m.release_pad(Some(Duration::from_millis(50))));
                assert_eq!(m.take_navigation(false), (None, false));
            }
        }
    }

    #[test]
    fn download_and_game_changes_revoke_a_system_confirmation() {
        for action in [PowerAction::Sleep, PowerAction::Restart, PowerAction::ShutDown] {
            let base = |download, playing| Review {
                playing,
                quit_download: download,
                power: Some(PowerReview { action, availability: Some(Availability::Ready) }),
                ..STATE
            };
            let mut m = Menu::new(0.0);
            m.set_view(View::ConfirmSystem(action));
            assert!(!m.review(base(Some(7), Some(42)), false));
            assert!(m.review(base(Some(7), Some(42)), false));
            // A different download item revokes the old prompt.
            assert!(!m.review(base(Some(8), Some(42)), false));
            assert!(m.cancelled && m.view == View::SystemPower);
            assert_eq!(m.focus.current, Some(power_row_id(action)));
            // A game starting or ending revokes it too.
            let mut m = Menu::new(0.0);
            m.set_view(View::ConfirmSystem(action));
            assert!(!m.review(base(None, Some(42)), false));
            assert!(m.review(base(None, Some(42)), false));
            assert!(!m.review(base(None, None), false));
            assert!(m.cancelled && m.view == View::SystemPower);
        }
    }

    #[test]
    fn system_confirm_rejects_stale_pad_release_like_existing_prompts() {
        let ready = Review {
            power: Some(PowerReview { action: PowerAction::Restart, availability: Some(Availability::Ready) }),
            ..STATE
        };
        let mut m = Menu::new(0.0);
        m.set_view(View::ConfirmSystem(PowerAction::Restart));
        assert!(!m.review(ready, false));
        assert!(m.review(ready, false));
        m.focus.current = m.view.confirm_id();
        assert!(m.capture_pad(Press::A));
        assert!(!m.release_pad(Some(Duration::from_millis(651))));
        assert!(m.capture_pad(Press::A));
        assert!(m.release_pad(Some(Duration::from_millis(120))));
        // A capability change between press and release revokes the prompt.
        assert!(m.capture_pad(Press::A));
        let changed = Review {
            power: Some(PowerReview { action: PowerAction::Restart, availability: Some(Availability::Challenge) }),
            ..STATE
        };
        assert!(!m.review(changed, false));
        assert!(m.cancelled);
        assert!(!m.release_pad(Some(Duration::from_millis(20))));
        assert_eq!(m.focus.current, Some(power_row_id(PowerAction::Restart)));
    }

    #[test]
    fn new_download_or_increased_active_count_invalidates_stale_power_and_exit_confirmations() {
        let mut power = PowerStatus::default();
        power.supported = true;
        power.capabilities = Some(super::super::system::power::Capabilities {
            actions: [Availability::Ready; 4],
        });

        for (view, expected_parent) in [
            (View::ConfirmQuit, View::Power),
            (View::ConfirmSignOut, View::Power),
            (View::ConfirmSystem(PowerAction::Sleep), View::SystemPower),
            (View::ConfirmSystem(PowerAction::Restart), View::SystemPower),
            (View::ConfirmSystem(PowerAction::ShutDown), View::SystemPower),
        ] {
            // 1. Start with one active download (App 4). Review and move focus to Confirm.
            let mut state = client::State::default();
            state.steam_id = 7;
            state.downloads.insert(
                4,
                DownloadStatus {
                    app_id: 4,
                    phase: DownloadPhase::Downloading,
                    downloaded: 100,
                    ..Default::default()
                },
            );
            let mut m = Menu::new(0.0);
            m.set_view(view);
            assert_eq!(m.focus.current, Some(menu_id("cancel")));
            let (first, dl) = review_snapshot(view, &state, &power);
            assert_eq!(dl, Some(4));
            assert_eq!(first.active_download_count, 1);
            assert!(!m.review(first, false));
            assert!(m.review(first, false));

            // Normal byte-progress ticks on App 4 must NOT invalidate the open confirmation.
            state.downloads.get_mut(&4).unwrap().downloaded += 500;
            let (progressed, _) = review_snapshot(view, &state, &power);
            assert!(m.review(progressed, false));

            m.focus.current = view.confirm_id();
            assert!(m.capture_pad(Press::A));

            // 2. A second download (App 10) starts while the confirmation is open.
            // Even though min AppId is still 4, active_download_count increases 1 -> 2,
            // so the stale confirmation must be invalidated and held press rejected.
            state.downloads.insert(
                10,
                DownloadStatus {
                    app_id: 10,
                    phase: DownloadPhase::Downloading,
                    ..Default::default()
                },
            );
            let (second, dl2) = review_snapshot(view, &state, &power);
            assert_eq!(dl2, Some(4));
            assert_eq!(second.active_download_count, 2);
            assert!(!m.review(second, false));
            assert!(m.cancelled);
            assert_eq!(m.view, expected_parent);
            assert!(!m.release_pad(Some(Duration::from_millis(20))));

            // 3. Reopening the confirmation resets focus safely to Cancel with the updated download state.
            m.set_view(view);
            assert_eq!(m.focus.current, Some(menu_id("cancel")));
        }

        // 4. Starting a download from zero also invalidates an open ConfirmQuit / ConfirmSignOut / ConfirmSystem.
        let mut state = client::State::default();
        state.steam_id = 7;
        let mut m = Menu::new(0.0);
        m.set_view(View::ConfirmQuit);
        let (idle, dl0) = review_snapshot(View::ConfirmQuit, &state, &power);
        assert_eq!(dl0, None);
        assert!(!m.review(idle, false));
        assert!(m.review(idle, false));
        m.focus.current = View::ConfirmQuit.confirm_id();
        assert!(m.capture_pad(Press::A));
        state.download_queue.push(99);
        let (queued, dl1) = review_snapshot(View::ConfirmQuit, &state, &power);
        assert_eq!(dl1, Some(99));
        assert_eq!(queued.active_download_count, 1);
        assert!(!m.review(queued, false));
        assert!(m.cancelled && m.view == View::Power);
        assert!(!m.release_pad(Some(Duration::from_millis(20))));

        // 5. Locking the session does not interrupt downloads, so its review snapshot
        // does not bind to download state and stays valid when a download starts
        // (once a verified lock handler reports Lock as Ready).
        let mut lock_menu = Menu::new(0.0);
        lock_menu.set_view(View::ConfirmSystem(PowerAction::Lock));
        let mut lock_state = client::State::default();
        lock_state.steam_id = 7;
        let (mut before_lock, dl_lock0) = review_snapshot(View::ConfirmSystem(PowerAction::Lock), &lock_state, &power);
        assert_eq!(dl_lock0, None);
        assert_eq!(before_lock.active_download_count, 0);
        assert_eq!(
            before_lock.power.and_then(|p| p.availability),
            Some(Availability::Blocked(Blocked::LockHandlerMissing))
        );
        before_lock.power = Some(PowerReview {
            action: PowerAction::Lock,
            availability: Some(Availability::Ready),
        });
        assert!(!lock_menu.review(before_lock, false));
        assert!(lock_menu.review(before_lock, false));
        lock_state.download_queue.push(55);
        let (mut after_lock, dl_lock1) = review_snapshot(View::ConfirmSystem(PowerAction::Lock), &lock_state, &power);
        assert_eq!(dl_lock1, None);
        assert_eq!(after_lock.active_download_count, 0);
        after_lock.power = Some(PowerReview {
            action: PowerAction::Lock,
            availability: Some(Availability::Ready),
        });
        assert!(lock_menu.review(after_lock, false));
    }

    #[test]
    fn reduced_motion_collapses_menu_and_modal_durations_while_restoring_focus() {
        // Explicit 0s or reduced-motion flag both collapse slide/fade to instant completion.
        assert_eq!(drawer_position(0.0, 0.0, None, OPEN_SECS, true), Some((1.0, false)));
        assert_eq!(drawer_position(0.0, 0.0, None, 0.0, false), Some((1.0, false)));
        assert_eq!(drawer_position(0.0, 0.0, Some(0.0), OPEN_SECS, true), None);
        assert_eq!(drawer_position(0.0, 0.0, Some(0.0), 0.0, false), None);

        // Backing out of confirmation modal overlays still restores exact parent row focus
        // before collapsing the main menu drawer to closed on the final Back press.
        let mut m = Menu::new(1.0);
        m.set_view(View::ConfirmSystem(PowerAction::Sleep));
        assert_eq!(m.focus.current, Some(menu_id("cancel")));

        assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(m.view, View::SystemPower);
        assert_eq!(m.focus.current, Some(power_row_id(PowerAction::Sleep)));
        assert!(m.closing.is_none());

        assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(m.view, View::Power);
        assert_eq!(m.focus.current, Some(menu_id("system")));
        assert!(m.closing.is_none());

        assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert_eq!(m.view, View::Main);
        assert_eq!(m.focus.current, Some(menu_id("home")));
        assert!(m.closing.is_none());

        assert!(m.input(&[(Press::B, false)], 1.0) == Outcome::None);
        assert!(m.closing.is_some());
        assert_eq!(drawer_position(1.0, m.opened, m.closing, OPEN_SECS, true), None);
    }

    #[test]
    fn steam_row_and_modal_button_heights_enforce_44px_floor() {
        assert!(steam_row_height(0.67) >= 44.0);
        assert!(steam_modal_button_height(0.67) >= 44.0);
        assert!(steam_row_height(1.0) >= STEAM_ROW_HEIGHT);
        assert!(steam_modal_button_height(1.0) >= 46.0);
    }

    #[test]
    fn steam_left_menu_fits_all_seven_primary_rows_without_footer_clipping() {
        // Odin 3 1920x1080 @ s = 2.07 and 1280x720 @ s = 1.0
        for (height, s) in [(1080.0_f32, 2.07_f32), (720.0_f32, 1.0_f32)] {
            let panel = Rect::from_min_size(pos2(0.0, 0.0), vec2(steam_drawer_width(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, height)), s), height));
            let (header, viewport, footer) = steam_drawer_sections(panel, s);
            assert!(header.is_positive());
            assert!(footer.is_positive());
            let row_pitch = steam_row_height(s) + 2.0 * s;
            let seven_rows_bottom = viewport.top() + 6.0 * s + 7.0 * row_pitch;
            assert!(
                seven_rows_bottom <= viewport.bottom(),
                "7 primary Steam menu rows ({seven_rows_bottom}) must fit inside viewport bottom ({}) at h={height}, s={s}",
                viewport.bottom()
            );
        }
    }

    #[test]
    fn desktop_switch_is_gated_by_family_pin_when_locked() {
        use super::super::system::family_pin::{
            LockScreenPolicy, PinCode, PinLockController, PinLockRecord, PinVerifyOutcome,
        };

        let mut bp = BigPicture::default();
        let mut actions = Vec::new();

        // Unconfigured PIN allows switching to Desktop unblocked.
        assert!(!gate_desktop_switch(&mut bp, &mut actions, 100));
        assert!(actions.is_empty());
        assert!(!bp.pin_modal_open());

        // Configure and lock PIN with Desktop switch protection enabled.
        let code = PinCode::from_digits("2580").expect("valid pin");
        let rec = PinLockRecord::with_salt(&code, "0011223344556677", LockScreenPolicy::default());
        bp.pin_controller = Some(PinLockController::from_record(rec));
        bp.menu = Some(Menu::new(0.0));

        assert!(gate_desktop_switch(&mut bp, &mut actions, 200));
        assert!(bp.pin_modal_open());
        assert!(bp.menu.is_none());
        assert!(matches!(
            actions.as_slice(),
            [Action::Toast(msg)] if msg == t!("Enter PIN to switch to Desktop")
        ));

        // Disabling both lock_on_desktop_switch and restrict_store_and_settings allows switch.
        bp.close_pin_modal();
        actions.clear();
        bp.pin_controller_mut().set_policy(LockScreenPolicy {
            lock_on_wake: true,
            lock_on_login: true,
            lock_on_desktop_switch: false,
            restrict_store_and_settings: false,
        });
        assert!(!gate_desktop_switch(&mut bp, &mut actions, 201));
        assert!(actions.is_empty());
        assert!(!bp.pin_modal_open());

        // Re-enable policy, then unlock with PIN -> Desktop switch proceeds cleanly.
        bp.pin_controller_mut().set_policy(LockScreenPolicy::default());
        assert_eq!(
            bp.pin_controller_mut().verify_pin(&code, 202),
            PinVerifyOutcome::Unlocked
        );
        assert!(!gate_desktop_switch(&mut bp, &mut actions, 203));
        assert!(actions.is_empty());
        assert!(!bp.pin_modal_open());
    }

    #[test]
    fn steam_left_menu_footer_has_at_least_6px_bottom_clearance_at_1280x720() {
        for (screen_size, s) in [
            (vec2(1280.0, 720.0), 0.67_f32),
            (vec2(1280.0, 720.0), 1.0_f32),
            (vec2(1920.0, 1080.0), 1.5_f32),
        ] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), screen_size);
            let panel = Rect::from_min_size(pos2(0.0, 0.0), vec2(steam_drawer_width(screen, s), screen.height()));
            let (_header, _viewport, footer) = steam_drawer_sections(panel, s);
            let exit_top = footer.top() + 6.0 * s;
            let exit_bottom = exit_top + steam_row_height(s);
            let clearance = footer.bottom() - exit_bottom;
            assert!(
                clearance >= 6.0 - 1e-3,
                "Left Steam Menu Exit row must have >= 6px bottom clearance at {screen_size:?} s={s}, got {clearance:.2}px"
            );
        }
    }
}
