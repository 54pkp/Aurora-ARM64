//! The small "Launching <game>…" window Steam shows when a game is started
//! from outside the main window (desktop shortcut, steam:// link, tray).

use crate::app::SteamApp;
use client::Command;
use egui::{Align, Color32, Layout, Margin, Sense, Stroke, vec2};
use i18n::t;
use model::{AppId, art};
use ui::{icons, widgets as w};

// LaunchMode immediately precedes one GameLaunching. The historical
// State::launch_modes cache must not disable cancellation on the next run.
#[derive(Default)]
pub(crate) struct LaunchProgress {
    next_steam: Option<AppId>,
    current: Option<(AppId, Preparation)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preparation {
    Pending,
    Local,
    Steam,
}

impl LaunchProgress {
    pub(crate) fn observe(&mut self, event: &client::Event, launching: Option<AppId>) {
        use client::{Event, LaunchMode};
        self.current = self.current.filter(|(app, _)| Some(*app) == launching);
        match event {
            Event::LaunchMode { app_id, mode } => {
                self.next_steam = matches!(mode, LaunchMode::OfficialSteam { .. } | LaunchMode::HeadlessHost { .. })
                    .then_some(*app_id);
            }
            Event::GameLaunching { app_id } => {
                let steam = self.next_steam.take() == Some(*app_id);
                self.current = Some((*app_id, if steam { Preparation::Steam } else { Preparation::Local }));
            }
            Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::LoginFailed(_)
            | Event::LoginCancelled | Event::ConnectionError { .. } => *self = Self::default(),
            _ => {}
        }
    }

    pub(crate) fn for_app(&self, app: AppId) -> Preparation {
        if self.next_steam == Some(app) {
            return Preparation::Steam;
        }
        match self.current {
            Some((id, stage)) if id == app => stage,
            _ => Preparation::Pending,
        }
    }
}

pub enum Stage {
    Launching,
    Running(f64),
    Failed(String),
}

pub struct LaunchPopup {
    pub app_id: AppId,
    pub name: String,
    pub since: f64,
    pub stage: Stage,
}

impl LaunchPopup {
    pub fn new(app_id: AppId, name: String, now: f64) -> Self {
        Self { app_id, name, since: now, stage: Stage::Launching }
    }
}

/// In Big Picture the separate, always-on-top viewport cannot consume
/// launcher pad events. Keep the error visible until explicitly dismissed.
pub(crate) fn show_failure(app: &mut SteamApp, ctx: &egui::Context, dismiss: bool) {
    let Some(LaunchPopup { app_id, name, stage: Stage::Failed(error), .. }) = &app.launch_popup else { return };
    let t = &app.prefs.theme;
    let mut close = false;
    let modal = w::modal(ctx, egui::Id::unique(("bp-launch-failure", *app_id))).show(ctx, |ui| {
        ui.set_width(440.0);
        ui.label(w::text_bold(name, 20.0, t.text));
        ui.add(egui::Label::new(w::text(i18n::tr_dyn(error.as_str()), 15.0, t.danger)).wrap());
        let button = w::button(ui, t, None, t!("Close"), w::Kind::Secondary, w::Size::Md);
        w::autofocus(&button, true);
        close = button.clicked();
    });
    if dismiss || close || modal.should_close() {
        app.launch_popup = None;
        ctx.request_repaint();
    }
}

// ARM Big Picture owns one fullscreen surface. Progress must not become
// a second Wayland toplevel or a modal that takes the game's pad input.
pub(crate) fn show_progress(app: &mut SteamApp, ctx: &egui::Context) {
    let Some(p) = &app.launch_popup else { return };
    if matches!(p.stage, Stage::Failed(_)) {
        return; // show_failure owns dismissal.
    }
    let now = ctx.input(|i| i.time);
    if let Some(until) = progress_deadline(p, app.state.launching, app.state.playing) {
        if now >= until {
            app.launch_popup = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(until - now));
    }
    let preparation = app.launch_progress.for_app(p.app_id);
    match progress_card(ctx, &app.prefs.theme, p, preparation) {
        Some(ProgressAction::Cancel) => {
            app.client.send(Command::cancel_launch(p.app_id));
            app.launch_popup = None;
        }
        Some(ProgressAction::Close) => app.launch_popup = None,
        None => return,
    }
    ctx.request_repaint();
}

pub(crate) fn expire_progress(app: &mut SteamApp, now: f64) {
    if app.launch_popup.as_ref()
        .and_then(|p| progress_deadline(p, app.state.launching, app.state.playing))
        .is_some_and(|until| now >= until)
    {
        app.launch_popup = None;
    }
}

// Don't lose the eventual failure dialog just because preparation took
// longer than 45 seconds. A live preparation wakes us through client events.
fn progress_deadline(p: &LaunchPopup, launching: Option<AppId>, playing: Option<AppId>) -> Option<f64> {
    match p.stage {
        Stage::Launching if launching == Some(p.app_id) => None,
        Stage::Launching => Some(p.since + 45.0),
        Stage::Running(at) if playing == Some(p.app_id) => Some(at + 2.5),
        Stage::Running(_) => Some(0.0),
        Stage::Failed(_) => None,
    }
}

#[derive(Debug, PartialEq)]
enum ProgressAction {
    Close,
    Cancel,
}

fn progress_card(
    ctx: &egui::Context, t: &ui::Theme, popup: &LaunchPopup, preparation: Preparation,
) -> Option<ProgressAction> {
    use egui::PointerButton::Primary;

    let preparing = matches!(popup.stage, Stage::Launching);
    let focused = crate::bigpicture::handoff::focused(ctx);
    let mut action = None;
    let width = (ctx.content_rect().width() - 64.0).clamp(1.0, 420.0);
    egui::Area::new(egui::Id::unique(("bp-launch-progress", popup.app_id)))
        .anchor(egui::Align2::CENTER_TOP, vec2(0.0, 64.0))
        .order(egui::Order::Foreground)
        .default_size(vec2(width + 38.0, 90.0))
        .fade_in(false)
        .movable(false)
        .show(ctx, |ui| {
            w::card(t).stroke(Stroke::new(1.0, t.border)).show(ui, |ui| {
                ui.set_width(width);
                ui.add(egui::Label::new(w::text_bold(&popup.name, 17.0, t.text)).truncate());
                ui.horizontal_wrapped(|ui| {
                    if preparing && preparation == Preparation::Steam {
                        ui.label(w::text(t!("Steam is starting the game. Closing this message won’t cancel the launch."), 14.0, t.text_dim));
                    } else if preparing {
                        ui.label(w::text(t!("Preparing to launch…"), 14.0, t.text_dim));
                    } else {
                        ui.label(w::text(t!("Running"), 14.0, t.play));
                    }
                    // Keep Big Picture navigation on the current page. Only
                    // a direct click/tap may act here, never a forwarded Enter.
                    if !focused {
                        ui.disable();
                    }
                    if w::button(ui, t, None, t!("Close"), w::Kind::Secondary, w::Size::Md).clicked_by(Primary) {
                        action = Some(ProgressAction::Close);
                    }
                    if preparing && preparation == Preparation::Local
                        && w::button(ui, t, None, t!("Cancel"), w::Kind::Danger, w::Size::Md).clicked_by(Primary)
                    {
                        action = Some(ProgressAction::Cancel);
                    }
                });
            });
        });
    action
}

pub fn show(app: &mut SteamApp, ctx: &egui::Context) {
    let Some(p) = &app.launch_popup else { return };
    let now = ctx.input(|i| i.time);
    // Close a moment after the game is up, or if nothing happened for a while.
    let done = match &p.stage {
        Stage::Running(at) => now - at > 2.5,
        Stage::Launching => now - p.since > 45.0,
        Stage::Failed(_) => false,
    };
    if done {
        app.launch_popup = None;
        return;
    }
    let t = app.prefs.theme.clone();
    let (app_id, name) = (p.app_id, p.name.clone());
    let builder = egui::ViewportBuilder::default()
        .with_title(t!("Launching {name}", name = name))
        .with_inner_size([440.0, 170.0])
        .with_resizable(false)
        .with_decorations(false)
        .with_always_on_top();
    let mut close = false;
    let mut stop = false;
    ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("launch-popup"), builder, |ui, _| {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.chrome).stroke(Stroke::new(1.0, t.border)).inner_margin(Margin::same(18)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(160.0, 75.0), Sense::hover());
                    w::image_or_skeleton(ui, &t, r, &art::header(app_id), t.corner_small());
                    ui.vertical(|ui| {
                        ui.label(w::text_bold(&name, 17.0, t.text));
                        ui.add_space(4.0);
                        match &app.launch_popup.as_ref().map(|p| &p.stage) {
                            Some(Stage::Launching) => {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new().color(t.accent));
                                    ui.label(w::text(t!("Preparing to launch…"), 13.5, t.text_dim));
                                });
                            }
                            Some(Stage::Running(_)) => {
                                ui.label(w::text(format!("{}  {}", icons::CHECK, t!("Running")), 13.5, t.play));
                            }
                            Some(Stage::Failed(e)) => {
                                ui.add(egui::Label::new(w::text(format!("{}  {}", icons::WARNING, i18n::tr_dyn(e.as_str())), 13.0, t.danger)).wrap());
                            }
                            None => {}
                        }
                    });
                });
                ui.with_layout(Layout::bottom_up(Align::Max), |ui| {
                    ui.horizontal(|ui| {
                        if w::button(ui, &t, None, t!("Close"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            close = true;
                        }
                        let launching = match app.launch_popup.as_ref().map(|p| &p.stage) {
                            Some(Stage::Launching) => true,
                            Some(Stage::Running(_)) => !client::STANDALONE_ARM,
                            _ => false,
                        };
                        if launching && w::button(ui, &t, Some(icons::STOP), t!("Cancel"), w::Kind::Danger, w::Size::Sm).clicked() {
                            stop = true;
                            close = true;
                        }
                    });
                });
            });
        let _ = Color32::TRANSPARENT;
    });
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
    if stop {
        app.client.send(Command::cancel_launch(app_id));
    }
    if close {
        app.launch_popup = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_only_offers_cancel_for_the_current_local_preparation() {
        use client::{Event, LaunchMode};
        let mut progress = LaunchProgress::default();
        let mut state = client::State::default();
        let mut step = |event| {
            state.apply(&event);
            progress.observe(&event, state.launching);
            (progress.for_app(42), progress.for_app(7))
        };
        use Preparation::{Local, Pending, Steam};
        assert_eq!(step(Event::GameLaunching { app_id: 42 }), (Local, Pending));
        assert_eq!(step(Event::SteamHandoffRequested {
            app_id: 42, request_id: 5, reason: "fixture".into(), by_preference: false,
        }), (Pending, Pending));
        for mode in [LaunchMode::OfficialSteam { anti_cheat: "fixture".into() }, LaunchMode::HeadlessHost { steam_drm: false }] {
            assert_eq!(step(Event::LaunchMode { app_id: 42, mode }), (Steam, Pending));
            assert_eq!(step(Event::GameLaunching { app_id: 42 }), (Steam, Pending));
            assert_eq!(step(Event::GameStopped { app_id: 7 }), (Steam, Pending));
            assert_eq!(step(Event::Error("fixture".into())), (Pending, Pending));
            assert_eq!(step(Event::GameLaunching { app_id: 42 }), (Local, Pending));
        }
        assert_eq!(step(Event::GameLaunching { app_id: 7 }), (Pending, Local));
        assert_eq!(step(Event::GameStarted { app_id: 7 }), (Pending, Pending));
        assert_eq!(step(Event::LoggedOut { reason: "fixture".into() }), (Pending, Pending));
    }

    #[test]
    fn progress_tracks_only_its_own_preparation_and_running_game() {
        let mut popup = LaunchPopup::new(42, "示例".into(), 1.0);
        assert_eq!(progress_deadline(&popup, None, None), Some(46.0));
        assert_eq!(progress_deadline(&popup, Some(42), None), None);
        assert_eq!(progress_deadline(&popup, Some(7), None), Some(46.0));
        popup.stage = Stage::Running(80.0);
        assert_eq!(progress_deadline(&popup, None, Some(42)), Some(82.5));
        assert_eq!(progress_deadline(&popup, None, None), Some(0.0));
        assert_eq!(progress_deadline(&popup, None, Some(7)), Some(0.0));
        popup.stage = Stage::Failed("fixture".into());
        assert_eq!(progress_deadline(&popup, None, None), None);
    }

    #[test]
    fn progress_uses_the_root_without_requesting_focus() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font_medium(14.0), w::font_bold(17.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        let theme = ui::Theme::default();
        let mut popup = LaunchPopup::new(42, "Test 游戏 ".repeat(16), 1.0);
        for (stage, preparation) in [
            (Stage::Launching, Preparation::Pending),
            (Stage::Launching, Preparation::Local),
            (Stage::Launching, Preparation::Steam),
            (Stage::Running(2.0), Preparation::Pending),
        ] {
            popup.stage = stage;
            for size in [vec2(1280.0, 720.0), vec2(480.0, 800.0)] {
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                for _ in 0..2 {
                    let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    let mut out = ctx.run_ui(raw, |_| {
                        assert_eq!(progress_card(&ctx, &theme, &popup, preparation), None);
                    });
                    out.textures_delta.clear();
                    assert_eq!(out.viewport_output.len(), 1);
                    assert!(out.viewport_output.contains_key(&egui::ViewportId::ROOT));
                    assert!(ctx.memory(|m| m.focused()).is_none());
                }
                let id = egui::Id::unique(("bp-launch-progress", popup.app_id));
                let card = ctx.memory(|m| m.area_rect(id)).unwrap();
                assert!(card.is_positive() && screen.contains_rect(card), "{card:?}");
            }
        }
    }
}
