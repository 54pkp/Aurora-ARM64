//! System tray icon. On Windows, right-click opens our own menu window
//! (styled like the app) instead of the plain Windows menu. On Linux the icon
//! is a StatusNotifierItem with the desktop's own menu (tray_linux.rs): a
//! menu window can't be placed at the cursor on Wayland.
//!
//! The menu window is created once and then kept alive hidden, so it opens
//! instantly; it repaints on its own (it doesn't wait for the main window),
//! and it sizes itself to its contents so every item, Exit included, shows
//! at any UI zoom.

use crate::app::SteamApp;
use egui::{Align2, Color32, CornerRadius, Pos2, Sense, Stroke, Ui, Vec2, ViewportBuilder, ViewportId, pos2, vec2};
use i18n::t;
use model::{Persona, PersonaState};
use std::sync::{Arc, Mutex, mpsc};
#[cfg(windows)]
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use ui::{Theme, icons, widgets as w};

#[derive(Debug, Clone, Copy)]
pub enum TrayCmd {
    Show,
    /// Right-click at this screen position (physical pixels; Windows only).
    #[cfg_attr(not(windows), allow(dead_code))]
    Menu(f64, f64),
    Page(&'static str),
    Friends,
    Status(PersonaState),
    Exit,
}

/// One gesture's opaque token. Deliberately neither Clone nor Debug: the
/// callback transfers it to this one show attempt; retries never own one.
pub(crate) enum ActivationToken {
    Absent,
    Invalid,
    Valid(String),
}

pub(crate) fn valid_activation_token(token: &str) -> bool {
    !token.is_empty() && !token.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl ActivationToken {
    pub(crate) fn classify(token: Option<String>) -> Self {
        match token {
            None => Self::Absent,
            Some(token) if valid_activation_token(&token) => Self::Valid(token),
            Some(_) => Self::Invalid,
        }
    }
}

/// A transport receipt, not proof the compositor granted focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivationDispatch {
    InvalidToken,
    NotDispatched,
    /// Existing one-shot frame handoff, consumed by the next remap attempt.
    QueuedForReattach,
    Dispatched,
    /// The request was accepted locally, but flush did not confirm delivery.
    DispatchUnconfirmed,
}

impl ActivationDispatch {
    pub(crate) fn allows_attention_fallback(self) -> bool {
        matches!(self, Self::InvalidToken | Self::NotDispatched)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivationRoute {
    Attached,
    Detached,
}

fn route_activation(
    wayland: bool,
    attached: bool,
    token: ActivationToken,
    dispatch: impl FnOnce(ActivationRoute, String) -> ActivationDispatch,
) -> ActivationDispatch {
    match token {
        ActivationToken::Invalid => ActivationDispatch::InvalidToken,
        ActivationToken::Absent => ActivationDispatch::NotDispatched,
        ActivationToken::Valid(token) if !valid_activation_token(&token) => ActivationDispatch::InvalidToken,
        ActivationToken::Valid(_) if !wayland => ActivationDispatch::NotDispatched,
        ActivationToken::Valid(token) => dispatch(
            if attached { ActivationRoute::Attached } else { ActivationRoute::Detached },
            token,
        ),
    }
}

/// Keep failure before enqueue distinct from uncertain delivery after enqueue.
pub(crate) fn finish_activation_dispatch(
    accepted: bool,
    flush: impl FnOnce() -> bool,
) -> ActivationDispatch {
    if !accepted {
        ActivationDispatch::NotDispatched
    } else if flush() {
        ActivationDispatch::Dispatched
    } else {
        ActivationDispatch::DispatchUnconfirmed
    }
}

pub struct TrayEvent {
    pub command: TrayCmd,
    pub(crate) activation_token: ActivationToken,
    // Capture at the gesture, before waiting for the host's token.
    pub(crate) requested_at: std::time::Instant,
}

impl From<TrayCmd> for TrayEvent {
    fn from(command: TrayCmd) -> Self {
        Self { command, activation_token: ActivationToken::Absent, requested_at: std::time::Instant::now() }
    }
}

const MENU_W: f32 = 270.0;
const MENU_ID: &str = "tray-menu";

/// What the menu shows, copied from the app each frame.
#[derive(Clone, Default)]
struct MenuData {
    signed_in: bool,
    name: String,
    me: Persona,
    online: usize,
    download: Option<String>,
    theme: Theme,
}

/// Shared between the app and the menu window (which paints on its own).
#[derive(Default)]
struct MenuState {
    open: bool,
    /// Bottom-right corner, at the cursor (logical points).
    anchor: Pos2,
    had_focus: bool,
    /// Measured content height.
    height: f32,
    data: MenuData,
}

pub struct Tray {
    #[cfg(windows)]
    _icon: Option<TrayIcon>,
    #[cfg(target_os = "linux")]
    linux: Option<crate::tray_linux::LinuxTray>,
    #[cfg(target_os = "linux")]
    activator: Option<crate::wayland_activate::Activator>,
    wayland: bool,
    rx: mpsc::Receiver<TrayEvent>,
    tx: Arc<Mutex<mpsc::Sender<TrayEvent>>>,
    menu: Arc<Mutex<MenuState>>,
    /// The menu window exists (created on first use, then kept hidden).
    created: bool,
}

impl Tray {
    /// A pure in-memory fixture for the offline test host. Never register a
    /// native icon/event handler or construct a Linux tray/activator, even if
    /// registration would fail. Both channels and menu state are per-instance.
    #[cfg(test)]
    pub(crate) fn for_offline_test() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            #[cfg(windows)]
            _icon: None,
            #[cfg(target_os = "linux")]
            linux: None,
            #[cfg(target_os = "linux")]
            activator: None,
            wayland: false,
            rx,
            tx: Arc::new(Mutex::new(tx)),
            menu: Arc::new(Mutex::new(MenuState { height: 400.0, ..Default::default() })),
            created: false,
        }
    }

    pub fn new(cc: &eframe::CreationContext) -> Self {
        let ctx = &cc.egui_ctx;
        let (tx, rx) = mpsc::channel();
        #[cfg(windows)]
        let icon = {
            let icon = TrayIconBuilder::new()
                .with_tooltip(i18n::BRAND)
                .with_icon(tray_icon::Icon::from_rgba(ui::brand::icon_rgba(32), 32, 32).expect("valid icon"))
                .build()
                .map_err(|e| tracing::warn!("tray icon unavailable: {e}"))
                .ok();
            let (events_tx, repaint) = (tx.clone(), ctx.clone());
            TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                let cmd = match e {
                    TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } => Some(TrayCmd::Show),
                    TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => Some(TrayCmd::Show),
                    TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Up, position, .. } => Some(TrayCmd::Menu(position.x, position.y)),
                    _ => None,
                };
                if let Some(cmd) = cmd {
                    let _ = events_tx.send(cmd.into());
                    repaint.request_repaint_of(ViewportId::ROOT);
                }
            }));
            icon
        };
        #[cfg(target_os = "linux")]
        let (linux, activator, wayland) = {
            use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
            let wayland = cc.display_handle().is_ok_and(|d| matches!(d.as_raw(), RawDisplayHandle::Wayland(_)));
            let activator = wayland.then(|| crate::wayland_activate::Activator::new(cc)).flatten();
            (crate::tray_linux::LinuxTray::spawn(tx.clone(), ctx.clone(), wayland), activator, wayland)
        };
        #[cfg(not(target_os = "linux"))]
        let wayland = false;
        let _ = ctx;
        let menu = MenuState { height: 400.0, ..Default::default() };
        Self {
            #[cfg(windows)]
            _icon: icon,
            #[cfg(target_os = "linux")]
            linux,
            #[cfg(target_os = "linux")]
            activator,
            wayland,
            rx,
            tx: Arc::new(Mutex::new(tx)),
            menu: Arc::new(Mutex::new(menu)),
            created: false,
        }
    }

    /// A tray icon is showing, so the window can go to the tray.
    pub fn available(&self) -> bool {
        #[cfg(windows)]
        {
            self._icon.is_some()
        }
        #[cfg(target_os = "linux")]
        {
            self.linux.as_ref().is_some_and(|l| l.available())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            false
        }
    }

    /// The main window is a Wayland window.
    pub fn wayland(&self) -> bool {
        self.wayland
    }

    pub(crate) fn activate_window(&self, frame: &mut eframe::Frame, token: ActivationToken) -> ActivationDispatch {
        #[cfg(target_os = "linux")]
        {
            route_activation(self.wayland, frame.is_window_attached(), token, |route, token| {
                match route {
                    ActivationRoute::Attached => self.activator.as_ref().map_or(
                        ActivationDispatch::NotDispatched,
                        |activator| activator.activate(frame, &token),
                    ),
                    ActivationRoute::Detached => {
                        frame.set_window_activation_token(token);
                        ActivationDispatch::QueuedForReattach
                    }
                }
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = frame;
            route_activation(false, false, token, |_, _| unreachable!("non-Wayland activation"))
        }
    }

    /// Open the menu with its bottom-right corner at `at` (for previews).
    pub fn open_menu(&self, at: Pos2) {
        let mut m = self.menu.lock().unwrap();
        m.anchor = at;
        m.open = true;
        m.had_focus = false;
    }

    pub fn poll(&mut self, ctx: &egui::Context) -> Vec<TrayEvent> {
        let mut out = Vec::new();
        for event in self.rx.try_iter() {
            match event.command {
                TrayCmd::Menu(x, y) => {
                    let ppp = ctx.native_pixels_per_point().unwrap_or(1.0);
                    let mut m = self.menu.lock().unwrap();
                    m.anchor = pos2(x as f32 / ppp, y as f32 / ppp);
                    m.open = true;
                    m.had_focus = false;
                    ctx.request_repaint_of(ViewportId::from_hash_of(MENU_ID));
                }
                _ => out.push(event),
            }
        }
        out
    }
}

#[cfg(test)]
mod offline_tests {
    use super::*;

    #[test]
    fn m40l_tray_activation_routes_only_valid_current_gesture_tokens() {
        use ActivationDispatch::*;
        for input in ["", " ", "\t", "synthetic\0token", "synthetic\n", "synthetic\u{0085}token", "synthetic token"] {
            assert!(matches!(ActivationToken::classify(Some(input.into())), ActivationToken::Invalid));
        }
        for token in [ActivationToken::Invalid, ActivationToken::Valid(" ".into())] {
            assert_eq!(route_activation(true, true, token, |_, _| panic!("invalid token routed")), InvalidToken);
        }
        assert_eq!(route_activation(true, true, ActivationToken::Absent, |_, _| panic!("absent token routed")), NotDispatched);
        assert_eq!(route_activation(false, true, ActivationToken::classify(Some("synthetic".into())), |_, _| panic!("non-Wayland")), NotDispatched);
        let mut calls = 0;
        let receipt = route_activation(true, false, ActivationToken::classify(Some("synthetic-click".into())), |route, token| {
            calls += 1;
            assert_eq!(route, ActivationRoute::Detached);
            assert_eq!(token, "synthetic-click");
            QueuedForReattach
        });
        assert_eq!(receipt, QueuedForReattach);
        assert_eq!(calls, 1);
        // A subsequent retry contains no token, not a clone or stale handoff.
        assert_eq!(route_activation(true, false, ActivationToken::Absent, |_, _| panic!("retry reused token")), NotDispatched);
        for result in [NotDispatched, Dispatched, DispatchUnconfirmed] {
            assert_eq!(route_activation(true, true, ActivationToken::classify(Some("synthetic-fresh".into())), |route, _| {
                assert_eq!(route, ActivationRoute::Attached);
                result
            }), result);
        }
        assert!(InvalidToken.allows_attention_fallback());
        assert!(NotDispatched.allows_attention_fallback());
        assert!(!QueuedForReattach.allows_attention_fallback());
        assert!(!Dispatched.allows_attention_fallback());
        assert!(!DispatchUnconfirmed.allows_attention_fallback());
    }

    #[test]
    fn m40l_activation_dispatch_distinguishes_rejection_and_uncertain_flush() {
        use ActivationDispatch::*;
        assert_eq!(finish_activation_dispatch(false, || panic!("unsent request flushed")), NotDispatched);
        assert_eq!(finish_activation_dispatch(true, || false), DispatchUnconfirmed);
        assert_eq!(finish_activation_dispatch(true, || true), Dispatched);
    }

    #[test]
    fn offline_tray_has_no_platform_resources_and_independent_memory() {
        // Read only the real fixture fields/capability queries. Never call
        // new/show/open_menu/poll/activate_window or any platform operation.
        let assert_inert = |tray: &Tray| {
            #[cfg(windows)]
            assert!(tray._icon.is_none());
            #[cfg(target_os = "linux")]
            {
                assert!(tray.linux.is_none());
                assert!(tray.activator.is_none());
            }
            assert!(!tray.available());
            assert!(!tray.wayland());
            assert!(!tray.created);
            assert_eq!(Arc::strong_count(&tray.tx), 1);
            assert_eq!(Arc::strong_count(&tray.menu), 1);
            assert!(matches!(tray.rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            let menu = tray.menu.lock().unwrap();
            assert!(!menu.open && !menu.had_focus);
            assert_eq!(menu.height, 400.0);
            assert!(!menu.data.signed_in);
            assert!(menu.data.name.is_empty() && menu.data.download.is_none());
            assert_eq!(menu.data.online, 0);
        };
        let first = Tray::for_offline_test();
        let second = Tray::for_offline_test();
        assert_inert(&first);
        assert_inert(&second);
        assert!(!Arc::ptr_eq(&first.tx, &second.tx));
        assert!(!Arc::ptr_eq(&first.menu, &second.menu));
        drop(first);
        assert_inert(&second);
        drop(second);
    }
}

/// Keep the menu window alive (hidden when closed) and feed it fresh data.
pub fn show(app: &mut SteamApp, ctx: &egui::Context) {
    // Linux: the desktop draws the menu; just keep its contents current.
    // (A "hidden" viewport would show there as an empty black window.)
    #[cfg(target_os = "linux")]
    {
        let d = snapshot(app);
        let info = crate::tray_linux::MenuInfo { signed_in: d.signed_in, name: d.name, state: d.me.state, online: d.online, download: d.download, language: format!("{:?}", i18n::language()) };
        if let Some(l) = &mut app.tray.linux {
            l.set_info(info);
        }
    }
    if !cfg!(windows) {
        return;
    }
    let open = {
        let mut m = app.tray.menu.lock().unwrap();
        m.data = snapshot(app);
        m.open
    };
    // Created hidden right away, so even the first right-click is instant.
    app.tray.created = true;
    let (pos, size) = {
        let m = app.tray.menu.lock().unwrap();
        let size = vec2(MENU_W, m.height);
        (pos2((m.anchor.x - size.x).max(0.0), (m.anchor.y - size.y).max(0.0)), size)
    };
    let builder = ViewportBuilder::default()
        .with_title(i18n::BRAND)
        .with_decorations(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_resizable(false)
        .with_visible(open)
        .with_position(pos)
        .with_inner_size(size);
    let (menu, tx) = (app.tray.menu.clone(), app.tray.tx.clone());
    ctx.show_viewport_deferred(ViewportId::from_hash_of(MENU_ID), builder, move |ui, _| {
        let mut m = menu.lock().unwrap();
        if !m.open {
            return;
        }
        let focused = ui.input(|i| i.viewport().focused);
        if !m.had_focus {
            if focused == Some(true) {
                m.had_focus = true;
            } else {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                ui.ctx().request_repaint();
            }
        }
        let mut close = (m.had_focus && focused == Some(false)) || ui.input(|i| i.key_pressed(egui::Key::Escape));
        let data = m.data.clone();
        let t = data.theme.clone();
        let mut picked = None;
        let mut used = 0.0;
        // Fill the whole window (Windows rounds its corners itself); a rounded
        // shape inside a see-through window left light edges at the corners.
        egui::CentralPanel::default().frame(egui::Frame::new().fill(t.chrome)).show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter().rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(8.0)).layout(egui::Layout::top_down(egui::Align::Min)));
            picked = contents(&data, &mut c, &t);
            used = c.min_rect().height() + 20.0;
        });
        // Fit the window to what was drawn (UI zoom, languages…).
        if (used - m.height).abs() > 1.0 {
            m.height = used;
            ui.ctx().request_repaint_of(ViewportId::ROOT);
        }
        if let Some(cmd) = picked {
            let _ = tx.lock().unwrap().send(cmd.into());
            close = true;
        }
        if close {
            m.open = false;
            ui.ctx().request_repaint_of(ViewportId::ROOT);
        }
    });
}

fn snapshot(app: &SteamApp) -> MenuData {
    let me = app.state.persona(app.state.steam_id);
    MenuData {
        signed_in: app.state.steam_id != 0,
        name: if app.state.persona_name.is_empty() { me.name.clone() } else { app.state.persona_name.clone() },
        me,
        online: app.state.online_friend_count(),
        download: app.state.downloads.values().find(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)).map(|d| {
            let pct = d.disk_done as f64 * 100.0 / d.disk_total.max(1) as f64;
            format!("{pct:.0}%")
        }),
        theme: app.prefs.theme.clone(),
    }
}

fn contents(d: &MenuData, ui: &mut Ui, t: &Theme) -> Option<TrayCmd> {
    let mut picked = None;
    // Who's signed in, and status dots.
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        if d.signed_in {
            w::avatar(ui, t, &model::art::avatar(d.me.avatar_hash.as_deref()), 34.0, Some(crate::shell::status_color(t, &d.me)));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(w::text_semibold(&d.name, 14.0, t.text));
                ui.label(w::text(i18n::tr_dyn(d.me.state.label()), 12.0, crate::shell::status_color(t, &d.me)));
            });
        } else {
            w::logo(ui, t, 26.0);
            ui.label(w::text_semibold("Aurora", 14.0, t.text));
        }
    });
    if d.signed_in {
        ui.add_space(6.0);
        // Statuses in a 2×2 grid, with their full names.
        let states = [(PersonaState::Online, t.online), (PersonaState::Away, t.away), (PersonaState::Busy, t.danger), (PersonaState::Invisible, t.text_faint)];
        for pair in states.chunks(2) {
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                let cell = (ui.available_width() - 8.0) / 2.0;
                for (s, color) in pair {
                    let on = d.me.state == *s;
                    let (r, resp) = ui.allocate_exact_size(vec2(cell, 26.0), Sense::click());
                    let hover = resp.hovered();
                    ui.painter().rect_filled(r, CornerRadius::same(13), if on { color.gamma_multiply(0.2) } else if hover { t.surface_hover } else { t.raised });
                    ui.painter().circle_filled(pos2(r.left() + 12.0, r.center().y), 4.0, *color);
                    let label = i18n::tr_dyn(s.label());
                    ui.painter().text(pos2(r.left() + 22.0, r.center().y), Align2::LEFT_CENTER, &label, w::font_medium(11.5), if on { t.text } else { t.text_dim });
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        picked = Some(TrayCmd::Status(*s));
                    }
                }
            });
        }
    }
    ui.add_space(6.0);
    separator(ui, t);
    let items: [(&str, &str, TrayCmd); 7] = [
        (icons::STORE, t!("Store"), TrayCmd::Page("store")),
        (icons::BOOKS, t!("Library"), TrayCmd::Page("library")),
        (icons::CHATS, t!("Community"), TrayCmd::Page("community_home")),
        (icons::USERS, t!("Friends"), TrayCmd::Friends),
        (icons::USER_CIRCLE, t!("Profile"), TrayCmd::Page("profile")),
        (icons::DOWNLOAD, t!("Downloads"), TrayCmd::Page("downloads")),
        (icons::GEAR, t!("Settings"), TrayCmd::Page("settings")),
    ];
    for (icon, label, cmd) in items {
        let extra = match cmd {
            TrayCmd::Friends => (d.online > 0).then(|| t!("{n} online", n = d.online)),
            TrayCmd::Page("downloads") => d.download.clone(),
            _ => None,
        };
        if row(ui, t, icon, label, extra.as_deref(), t.text) {
            picked = Some(cmd);
        }
    }
    separator(ui, t);
    if row(ui, t, icons::POWER, t!("Exit Aurora"), None, t.danger) {
        picked = Some(TrayCmd::Exit);
    }
    picked
}

fn separator(ui: &mut Ui, t: &Theme) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
    ui.painter().hline(r.x_range().shrink(6.0), r.center().y, Stroke::new(1.0, t.border));
}

fn row(ui: &mut Ui, t: &Theme, icon: &str, label: &str, extra: Option<&str>, color: Color32) -> bool {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.08);
    if hover > 0.0 {
        ui.painter().rect_filled(r, CornerRadius::same(6), t.surface_hover.gamma_multiply(hover));
    }
    let p = ui.painter();
    p.text(pos2(r.left() + 16.0, r.center().y), Align2::CENTER_CENTER, icon, w::font(15.0), if color == t.text { t.accent } else { color });
    p.text(pos2(r.left() + 34.0, r.center().y), Align2::LEFT_CENTER, label, w::font_medium(13.5), color);
    if let Some(extra) = extra {
        p.text(pos2(r.right() - 10.0, r.center().y), Align2::RIGHT_CENTER, extra, w::font(12.0), t.text_dim);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}
