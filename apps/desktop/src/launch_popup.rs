//! The small "Launching <game>…" window Steam shows when a game is started
//! from outside the main window (desktop shortcut, steam:// link, tray).

use crate::app::SteamApp;
use crate::bigpicture::nav_sound::{self, Cue, PlaybackPolicy};
use crate::bigpicture::steam_skin_modals::{SteamModalPalette, steam_surface_theme};
use client::Command;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Sense, Stroke, StrokeKind, vec2};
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
    Failed { message: String, preformatted: bool },
}

pub struct LaunchPopup {
    pub app_id: AppId,
    pub name: String,
    pub since: f64,
    pub stage: Stage,
    focus: PopupFocus,
}

impl LaunchPopup {
    pub fn new(app_id: AppId, name: String, now: f64) -> Self {
        Self {
            app_id,
            name,
            since: now,
            stage: Stage::Launching,
            focus: PopupFocus::default(),
        }
    }
}

/// Self-contained gamepad/keyboard focus state for LaunchPopup cards.
/// Always defaults to the safe `Close` action so a stray confirm press
/// never accidentally cancels an active launch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PopupFocus {
    current: ProgressAction,
    opened_frame: Option<u64>,
}

impl PopupFocus {
    fn sync(&mut self, can_cancel: bool, frame: u64) -> bool {
        let opened = *self.opened_frame.get_or_insert(frame);
        if !can_cancel && self.current == ProgressAction::Cancel {
            self.current = ProgressAction::Close;
        }
        frame > opened
    }

    fn move_dir(&mut self, step: isize, can_cancel: bool) -> bool {
        let before = self.current;
        self.current = if !can_cancel || step < 0 {
            ProgressAction::Close
        } else {
            ProgressAction::Cancel
        };
        self.current != before
    }

    fn handle_keys(
        &mut self,
        ctx: &egui::Context,
        can_cancel: bool,
        armed: bool,
    ) -> (bool, Option<ProgressAction>) {
        let (left, right, tab, confirm, back) = ctx.input_mut(|i| {
            let left = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft)
                || i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
            let right = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)
                || i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
            let tab = i.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
            let confirm = armed
                && (i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                    || i.consume_key(egui::Modifiers::NONE, egui::Key::Space));
            let back = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            (left, right, tab, confirm, back)
        });
        let mut moved = false;
        if left {
            moved |= self.move_dir(-1, can_cancel);
        } else if right {
            moved |= self.move_dir(1, can_cancel);
        } else if tab && can_cancel {
            self.current = match self.current {
                ProgressAction::Close => ProgressAction::Cancel,
                ProgressAction::Cancel => ProgressAction::Close,
            };
            moved = true;
        }
        let action = if back {
            Some(ProgressAction::Close)
        } else if confirm {
            Some(self.current)
        } else {
            None
        };
        (moved, action)
    }
}

fn nav_policy(app: &SteamApp) -> PlaybackPolicy {
    PlaybackPolicy {
        ui_nav_sounds: app.prefs.ui_nav_sounds,
        do_not_disturb: app.prefs.do_not_disturb,
        system_muted: false,
        volume_percent: None,
    }
}

/// Draw a gamepad- and touch-friendly pill button (`>= 48*s` logical height)
/// without taking egui's keyboard focus memory.
fn popup_pill_button(
    ui: &mut egui::Ui,
    t: &ui::Theme,
    label: &str,
    danger: bool,
    focused: bool,
    enabled: bool,
    s: f32,
) -> egui::Response {
    let font = w::font_bold((15.0 * s).max(14.0));
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font.clone(), t.text);
    let btn_h = (48.0 * s).max(48.0);
    let btn_w = (galley.size().x + 36.0 * s).max(112.0 * s).min(ui.available_width().max(80.0));
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(btn_w, btn_h), sense);
    let p = ui.painter();
    let radius = CornerRadius::same((btn_h * 0.5).min(255.0) as u8);
    let base_fill = if danger {
        t.danger.gamma_multiply(if enabled { 0.88 } else { 0.35 })
    } else {
        t.raised
    };
    let fill = if focused || resp.hovered() {
        w::mix(base_fill, if danger { t.danger } else { t.accent }, if focused { 0.28 } else { 0.14 })
    } else {
        base_fill
    };
    let stroke_col = if focused {
        t.accent
    } else if danger {
        t.danger.gamma_multiply(0.75)
    } else {
        t.border
    };
    p.rect_filled(rect, radius, fill);
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(if focused { 2.0 * s } else { 1.0 * s }, stroke_col),
        StrokeKind::Inside,
    );
    if focused {
        let outer = rect.expand(3.0 * s);
        let outer_r = CornerRadius::same(((btn_h * 0.5) + 3.0 * s).min(255.0) as u8);
        p.rect_stroke(outer, outer_r, Stroke::new(2.5 * s, t.accent), StrokeKind::Outside);
    }
    let text_col = if danger {
        Color32::WHITE
    } else if enabled {
        t.text
    } else {
        t.text_dim
    };
    p.text(rect.center(), Align2::CENTER_CENTER, label, font, text_col);
    resp
}

fn has_external_url_or_non_drm_marker(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("steam://")
        || lower.contains("external url")
        || lower.contains("uri handler")
        || lower.contains("non-drm")
}

fn is_preformatted_offline_prompt(error: &str) -> bool {
    let trimmed = error.trim();
    trimmed.starts_with("当前处于离线模式，")
        && trimmed.contains("普通本地启动不会切到官方 Steam。")
}

/// Format a launch failure error into `(translated_raw_error, optional_localized_guidance)`.
/// Ordinary local/environment faults never request an official Steam handoff.
fn format_launch_failure_copy(error: &str, zh_cn: bool) -> (String, Option<String>) {
    if is_preformatted_offline_prompt(error) {
        return (error.trim().to_owned(), None);
    }
    let raw = i18n::tr_dyn(error).trim().to_owned();
    let diag = client::diagnose_ordinary_launch_error(error);
    if diag.fault == client::OrdinaryLaunchFault::ExternalUrlOrNonDrmError
        && !has_external_url_or_non_drm_marker(error)
    {
        return (raw, None);
    }
    let candidate = if zh_cn {
        client::localized_launch_guidance_zh(&diag)
    } else {
        diag.recovery
    };
    let candidate = candidate.trim().to_owned();
    let guidance = if candidate.is_empty()
        || raw == candidate
        || raw.contains(&candidate)
        || error.trim().contains(&candidate)
    {
        None
    } else {
        Some(candidate)
    };
    (raw, guidance)
}

fn format_launch_failure_for_stage(error: &str, preformatted: bool, zh_cn: bool) -> (String, Option<String>) {
    if preformatted {
        return (error.trim().to_owned(), None);
    }
    format_launch_failure_copy(error, zh_cn)
}

fn steam_pill_button(
    ui: &mut egui::Ui,
    pal: &SteamModalPalette,
    label: &str,
    danger: bool,
    focused: bool,
    enabled: bool,
    s: f32,
) -> egui::Response {
    let font = w::font_bold((15.0 * s).max(14.0));
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font.clone(), pal.button_text);
    let btn_h = (48.0 * s).max(48.0);
    let btn_w = (galley.size().x + 36.0 * s).max(112.0 * s).min(ui.available_width().max(80.0));
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(btn_w, btn_h), sense);
    let p = ui.painter();
    let radius = CornerRadius::same(6);
    let (fill, text_col, stroke_col) = if !enabled {
        (pal.disabled_fill, pal.disabled_text, pal.card_border)
    } else if focused {
        (
            pal.button_focused_fill,
            pal.button_focused_text,
            if danger { pal.destructive_accent } else { pal.accent_blue },
        )
    } else if danger {
        let base = pal.destructive_accent.gamma_multiply(0.88);
        let f = if resp.hovered() {
            w::mix(base, pal.destructive_accent, 0.24)
        } else {
            base
        };
        (f, pal.button_text, pal.destructive_accent)
    } else {
        let f = if resp.hovered() {
            w::mix(pal.button_fill, pal.accent_blue, 0.16)
        } else {
            pal.button_fill
        };
        (f, pal.button_text, pal.card_border)
    };
    p.rect_filled(rect, radius, fill);
    p.rect_stroke(
        rect,
        radius,
        Stroke::new(if focused { 2.0 * s } else { 1.0 * s }, stroke_col),
        StrokeKind::Inside,
    );
    if focused {
        let outer = rect.expand(3.0 * s);
        let outer_r = CornerRadius::same(9);
        p.rect_stroke(
            outer,
            outer_r,
            Stroke::new(2.5 * s, if danger { pal.destructive_accent } else { pal.accent_blue }),
            StrokeKind::Outside,
        );
    }
    p.text(rect.center(), Align2::CENTER_CENTER, label, font, text_col);
    resp
}

/// In Big Picture the separate, always-on-top viewport cannot consume
/// launcher pad events. Keep the error visible until explicitly dismissed.
pub(crate) fn show_failure(app: &mut SteamApp, ctx: &egui::Context, dismiss: bool) {
    let Some(LaunchPopup {
        app_id,
        name,
        stage: Stage::Failed { message: error, preformatted },
        ..
    }) = &app.launch_popup else { return };
    let preformatted = *preformatted;
    if !preformatted && is_stale_or_cancelled_launch_error(error) {
        app.launch_popup = None;
        ctx.request_repaint();
        return;
    }
    let steam_skin = crate::bigpicture::is_steam_skin_ctx(ctx);
    let t = app.prefs.theme.clone();
    let policy = nav_policy(app);
    let screen = ctx.content_rect();
    let s = app.bigpicture.compute_scale(ctx, screen, app.prefs.bigpicture_scale);
    let card_w = (screen.width() - 64.0 * s).clamp(300.0, 540.0 * s);
    let app_id = *app_id;
    let name = name.clone();
    let zh_cn = i18n::language() == i18n::Lang::SimplifiedChinese;
    let (headline, guidance) = format_launch_failure_for_stage(error, preformatted, zh_cn);
    let mut close = false;
    let modal_id = egui::Id::unique(("bp-launch-failure", app_id));
    let modal = if steam_skin {
        let pal = SteamModalPalette::steam_deck();
        egui::Modal::new(modal_id)
            .backdrop_color(pal.backdrop)
            .frame(
                egui::Frame::new()
                    .fill(pal.card_surface)
                    .stroke(Stroke::new(1.0, pal.card_border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same((24.0 * s).round().clamp(16.0, 36.0) as i8)),
            )
            .show(ctx, |ui| {
                ui.set_width(card_w);
                ui.label(w::text_bold(&name, (20.0 * s).max(18.0), pal.header_text));
                ui.add_space(6.0 * s);
                ui.add(egui::Label::new(w::text(&headline, (15.5 * s).max(14.5), pal.destructive_accent)).wrap());
                if let Some(guide) = &guidance {
                    ui.add_space(10.0 * s);
                    egui::Frame::new()
                        .fill(pal.warning_surface)
                        .stroke(Stroke::new(1.0, pal.card_border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(
                            (12.0 * s).round().clamp(8.0, 20.0) as i8,
                            (10.0 * s).round().clamp(6.0, 16.0) as i8,
                        ))
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(w::text(guide, (14.0 * s).max(13.0), pal.body_text)).wrap());
                        });
                }
                ui.add_space(14.0 * s);
                let resp = steam_pill_button(ui, &pal, t!("Close"), false, true, true, s);
                close = resp.clicked();
            })
    } else {
        w::modal(ctx, modal_id).show(ctx, |ui| {
            ui.set_width(card_w);
            ui.label(w::text_bold(&name, (20.0 * s).max(18.0), t.text));
            ui.add_space(6.0 * s);
            ui.add(egui::Label::new(w::text(&headline, (15.5 * s).max(14.5), t.danger)).wrap());
            if let Some(guide) = &guidance {
                ui.add_space(8.0 * s);
                ui.add(egui::Label::new(w::text(guide, (14.0 * s).max(13.0), t.text_dim)).wrap());
            }
            ui.add_space(14.0 * s);
            let resp = popup_pill_button(ui, &t, t!("Close"), false, true, true, s);
            close = resp.clicked();
        })
    };
    let key_dismiss = ctx.input_mut(|i| {
        i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
            || i.consume_key(egui::Modifiers::NONE, egui::Key::Space)
            || i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
    });
    if dismiss || close || key_dismiss || modal.should_close() {
        nav_sound::play_with_policy(Cue::Back, policy);
        app.launch_popup = None;
        ctx.request_repaint();
    }
}

// ARM Big Picture owns one fullscreen surface. Progress must not become
// a second Wayland toplevel or a modal that takes the game's pad input.
pub(crate) fn show_progress(app: &mut SteamApp, ctx: &egui::Context) {
    let Some(p) = &app.launch_popup else { return };
    if matches!(p.stage, Stage::Failed { .. }) {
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
    let app_id = p.app_id;
    let preparation = app.launch_progress.for_app(app_id);
    let screen = ctx.content_rect();
    let s = app.bigpicture.compute_scale(ctx, screen, app.prefs.bigpicture_scale);
    let reduced_motion = app.prefs.bigpicture_instant_menus;
    let policy = nav_policy(app);
    let frame = ctx.cumulative_frame_nr();
    let focused = crate::bigpicture::handoff::focused(ctx);

    let (moved, action) = {
        let Some(p) = app.launch_popup.as_mut() else { return };
        let preparing = matches!(p.stage, Stage::Launching);
        let can_cancel = preparing && preparation == Preparation::Local;
        let armed = p.focus.sync(can_cancel, frame);
        let (moved, key_action) = if focused {
            p.focus.handle_keys(ctx, can_cancel, armed)
        } else {
            (false, None)
        };
        let click_action = progress_card_scaled(
            ctx,
            &app.prefs.theme,
            p,
            preparation,
            s,
            reduced_motion,
            Some(p.focus.current),
        );
        (moved, key_action.or(click_action))
    };
    if moved {
        nav_sound::play_with_policy(Cue::FocusMove, policy);
        ctx.request_repaint();
    }
    match action {
        Some(ProgressAction::Cancel) => {
            nav_sound::play_with_policy(Cue::Back, policy);
            app.client.send(Command::cancel_launch(app_id));
            app.launch_popup = None;
        }
        Some(ProgressAction::Close) => {
            nav_sound::play_with_policy(Cue::Back, policy);
            app.launch_popup = None;
        }
        None => return,
    }
    ctx.request_repaint();
}

/// Returns `true` when `msg` represents an expired, duplicate, or cancelled
/// launch/handoff request (`G03.04` / `G03.05` / `G04.06`) that should
/// auto-dismiss any pending launch popup instead of blocking Big Picture focus.
fn is_stale_or_cancelled_launch_error(msg: &str) -> bool {
    let lower = msg.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("launch request expired")
        || lower.contains("already handled")
        || lower.contains("duplicate launch")
        || lower.contains("launch cancelled")
        || lower.contains("launch canceled")
        || lower.contains("handoff cancelled")
        || lower.contains("handoff canceled")
        || lower.contains("handoff expired")
}

/// Auto-dismisses a stale/cancelled `LaunchPopup` when an expired/duplicate
/// launch or handoff cancellation error arrives (`G03.04` / `G03.05` / `G04.06`).
pub(crate) fn dismiss_if_stale_or_cancelled(app: &mut SteamApp, msg: &str) -> bool {
    if !is_stale_or_cancelled_launch_error(msg) {
        return false;
    }
    if app.launch_popup.as_ref().is_some_and(|p| matches!(p.stage, Stage::Launching)) {
        app.launch_popup = None;
    }
    true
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
        Stage::Launching if launching.is_none() && playing.is_some_and(|id| id != p.app_id) => Some(0.0),
        Stage::Launching => Some(p.since + 45.0),
        Stage::Running(at) if playing == Some(p.app_id) => Some(at + 2.5),
        Stage::Running(_) => Some(0.0),
        Stage::Failed { .. } => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProgressAction {
    #[default]
    Close,
    Cancel,
}

#[cfg(test)]
fn progress_card(
    ctx: &egui::Context, t: &ui::Theme, popup: &LaunchPopup, preparation: Preparation,
) -> Option<ProgressAction> {
    progress_card_scaled(ctx, t, popup, preparation, 1.0, false, Some(popup.focus.current))
}

fn progress_card_scaled(
    ctx: &egui::Context,
    t: &ui::Theme,
    popup: &LaunchPopup,
    preparation: Preparation,
    s: f32,
    reduced_motion: bool,
    focused_action: Option<ProgressAction>,
) -> Option<ProgressAction> {
    use egui::PointerButton::Primary;

    let steam_skin = crate::bigpicture::is_steam_skin_ctx(ctx);
    let pal = steam_skin.then(SteamModalPalette::steam_deck);
    let steam_t = steam_skin.then(|| steam_surface_theme(t));
    let theme = steam_t.as_ref().unwrap_or(t);

    let preparing = matches!(popup.stage, Stage::Launching);
    let can_cancel = preparing && preparation == Preparation::Local;
    let focused = crate::bigpicture::handoff::focused(ctx);
    let mut action = None;
    let width = (ctx.content_rect().width() - 64.0).clamp(1.0, 480.0 * s);
    egui::Area::new(egui::Id::unique(("bp-launch-progress", popup.app_id)))
        .anchor(egui::Align2::CENTER_TOP, vec2(0.0, (56.0 * s).min(64.0)))
        .order(egui::Order::Foreground)
        .default_size(vec2(width + 38.0, 128.0 * s))
        .fade_in(false)
        .movable(false)
        .show(ctx, |ui| {
            let frame = if let Some(pal) = pal {
                egui::Frame::new()
                    .fill(pal.card_surface)
                    .stroke(Stroke::new(1.0, pal.card_border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same((16.0 * s).round().clamp(12.0, 24.0) as i8))
            } else {
                w::card(t).stroke(Stroke::new(1.0, t.border))
            };
            frame.show(ui, |ui| {
                ui.set_width(width);
                ui.add(egui::Label::new(w::text_bold(&popup.name, (18.0 * s).max(16.0), theme.text)).truncate());
                ui.add_space(6.0 * s);
                ui.horizontal_wrapped(|ui| {
                    if preparing {
                        if reduced_motion {
                            ui.label(w::text(icons::CLOCK, (16.0 * s).max(15.0), theme.accent));
                        } else {
                            ui.add(egui::Spinner::new().size((20.0 * s).max(18.0)).color(theme.accent));
                        }
                    } else {
                        ui.label(w::text(icons::CHECK, (16.0 * s).max(15.0), theme.play));
                    }
                    if preparing && preparation == Preparation::Steam {
                        ui.label(w::text(t!("Steam is starting the game. Closing this message won’t cancel the launch."), (14.5 * s).max(13.5), theme.text_dim));
                    } else if preparing {
                        ui.label(w::text(t!("Preparing to launch…"), (14.5 * s).max(13.5), theme.text_dim));
                    } else {
                        ui.label(w::text(t!("Running"), (14.5 * s).max(13.5), theme.play));
                    }
                });
                ui.add_space(10.0 * s);
                ui.horizontal_wrapped(|ui| {
                    let close_focused = focused && focused_action == Some(ProgressAction::Close);
                    let close_resp = if let Some(pal) = pal {
                        steam_pill_button(ui, &pal, t!("Close"), false, close_focused, focused, s)
                    } else {
                        popup_pill_button(ui, t, t!("Close"), false, close_focused, focused, s)
                    };
                    if close_resp.clicked_by(Primary) {
                        action = Some(ProgressAction::Close);
                    }
                    if can_cancel {
                        let cancel_focused = focused && focused_action == Some(ProgressAction::Cancel);
                        let cancel_resp = if let Some(pal) = pal {
                            steam_pill_button(ui, &pal, t!("Cancel"), true, cancel_focused, focused, s)
                        } else {
                            popup_pill_button(ui, t, t!("Cancel"), true, cancel_focused, focused, s)
                        };
                        if cancel_resp.clicked_by(Primary) {
                            action = Some(ProgressAction::Cancel);
                        }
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
        Stage::Failed { .. } => false,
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
                            Some(Stage::Failed { message, preformatted }) => {
                                let label = if *preformatted {
                                    format!("{}  {}", icons::WARNING, message.trim())
                                } else {
                                    format!("{}  {}", icons::WARNING, i18n::tr_dyn(message.as_str()))
                                };
                                ui.add(egui::Label::new(w::text(label, 13.0, t.danger)).wrap());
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
        popup.stage = Stage::Failed { message: "fixture".into(), preformatted: false };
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

    #[test]
    fn popup_focus_navigates_close_and_cancel_and_guards_opening_frame() {
        let mut focus = PopupFocus::default();
        assert_eq!(focus.current, ProgressAction::Close);
        // Opening frame is not yet armed against forwarded Enter presses.
        assert!(!focus.sync(true, 10));
        assert!(focus.sync(true, 11));

        // Navigating right moves to Cancel when local preparation allows it.
        assert!(focus.move_dir(1, true));
        assert_eq!(focus.current, ProgressAction::Cancel);
        assert!(!focus.move_dir(1, true));
        // Navigating left returns to Close.
        assert!(focus.move_dir(-1, true));
        assert_eq!(focus.current, ProgressAction::Close);

        // If Cancel becomes unavailable (e.g. Steam handoff / Running), focus falls back to Close.
        assert!(focus.move_dir(1, true));
        assert_eq!(focus.current, ProgressAction::Cancel);
        assert!(focus.sync(false, 12));
        assert_eq!(focus.current, ProgressAction::Close);
        assert!(!focus.move_dir(1, false));
    }

    #[test]
    fn stale_and_cancelled_launch_errors_auto_clear_without_blocking_focus() {
        for msg in [
            "Launch request expired or already handled.",
            "Launch cancelled by user",
            "launch canceled",
            "Steam handoff expired before confirmation",
            "Duplicate launch request ignored",
        ] {
            assert!(is_stale_or_cancelled_launch_error(msg), "expected stale/cancel classification for: {msg}");
        }
        for normal in [
            "",
            "Missing executable",
            "Proton runtime failed to initialize",
            "Steam didn't start the game.",
        ] {
            assert!(!is_stale_or_cancelled_launch_error(normal), "unexpected stale/cancel classification for: {normal}");
        }

        // A stale Launching popup auto-expires immediately once another game is running.
        let popup = LaunchPopup::new(42, "Stale Game".into(), 10.0);
        assert_eq!(progress_deadline(&popup, None, Some(99)), Some(0.0));
        assert_eq!(progress_deadline(&popup, Some(42), Some(99)), None);
    }

    #[test]
    fn format_launch_failure_copy_localizes_ordinary_faults_without_steam_handoff() {
        let cases = [
            ("Executable not found in game files", "可执行文件"),
            ("SD card /run/media/mmcblk0p1 appmanifest missing", "SD 卡"),
            ("The selected Proton version 'Proton 9.0' is not installed", "Proton"),
            ("Cannot launch while offline: network unavailable", "离线"),
        ];
        for (raw_err, zh_marker) in cases {
            let diag = client::diagnose_ordinary_launch_error(raw_err);
            assert!(!diag.should_request_steam_handoff);
            assert!(!diag.may_start_steam_or_host);
            assert!(!diag.mutates_steam_vdf);

            let (zh_head, zh_guide) = format_launch_failure_copy(raw_err, true);
            assert!(!zh_head.is_empty());
            let zh_guide = zh_guide.unwrap_or_else(|| panic!("expected zh guidance for: {raw_err}"));
            assert!(zh_guide.contains(zh_marker), "expected '{zh_marker}' in '{zh_guide}'");

            let (en_head, en_guide) = format_launch_failure_copy(raw_err, false);
            assert!(!en_head.is_empty());
            let en_guide = en_guide.unwrap_or_else(|| panic!("expected en guidance for: {raw_err}"));
            assert!(!en_guide.is_empty());
            let lower_en = en_guide.to_ascii_lowercase();
            assert!(!lower_en.contains("launching official steam"));
            assert!(!lower_en.contains("open official steam"));
        }

        // Generic non-URL errors must not receive a misleading external-URL hint.
        let generic = "Unexpected exit code 127";
        let (zh_head, zh_guide) = format_launch_failure_copy(generic, true);
        assert_eq!(zh_head, generic);
        assert_eq!(zh_guide, None);
        let (en_head, en_guide) = format_launch_failure_copy(generic, false);
        assert_eq!(en_head, generic);
        assert_eq!(en_guide, None);

        // Actual external-URL errors still receive localized URL guidance.
        let url_err = "Failed to open external url https://example.com";
        let (_, zh_url_guide) = format_launch_failure_copy(url_err, true);
        assert!(zh_url_guide.as_deref().is_some_and(|g| g.contains("外部链接")));
        let (_, en_url_guide) = format_launch_failure_copy(url_err, false);
        assert!(en_url_guide.as_deref().is_some_and(|g| !g.is_empty()));

        // Deduplicate when raw error already contains the guidance.
        let offline_zh = client::offline_launch_prompt("TUNIC").full_message();
        assert_eq!(format_launch_failure_copy(&offline_zh, true).1, None);
        let offline_en = client::diagnose_ordinary_launch_error(
            "Cannot launch while offline: network unavailable",
        )
        .full_message();
        assert_eq!(format_launch_failure_copy(&offline_en, false).1, None);
    }

    #[test]
    fn offline_prompt_with_diagnostic_keywords_in_title_skips_secondary_guidance() {
        let titles = [
            "Proton Prefix Runner http://example.com",
            "Proton 9.0",
            "Prefix Builder",
            "Executable Arena",
            "Steam Link http://example.com",
        ];
        for title in titles {
            let prompt = client::offline_launch_prompt(title);
            assert!(!prompt.should_request_steam_handoff);
            assert!(!prompt.may_start_steam_or_host);
            assert!(!prompt.mutates_steam_vdf);
            let formatted = prompt.full_message();

            for zh_cn in [true, false] {
                let (head, guidance) = format_launch_failure_copy(&formatted, zh_cn);
                assert_eq!(head, formatted.trim());
                assert_eq!(
                    guidance, None,
                    "unexpected secondary guidance for offline title '{title}' (zh_cn={zh_cn})"
                );
                let lower = head.to_ascii_lowercase();
                assert!(!lower.contains("launching official steam"));
                assert!(!lower.contains("open official steam"));

                let (stage_head, stage_guidance) =
                    format_launch_failure_for_stage(&formatted, true, zh_cn);
                assert_eq!(stage_head, formatted.trim());
                assert_eq!(
                    stage_guidance, None,
                    "preformatted stage must skip secondary guidance for '{title}' (zh_cn={zh_cn})"
                );
            }
        }

        // Preformatted English offline messages with diagnostic keywords also bypass re-diagnosis.
        let preformatted_en = "Offline: Proton Prefix Executable http://example.com";
        for zh_cn in [true, false] {
            let (head, guidance) = format_launch_failure_for_stage(preformatted_en, true, zh_cn);
            assert_eq!(head, preformatted_en);
            assert_eq!(guidance, None);
        }

        // Non-preformatted raw errors still receive localized diagnostic guidance.
        let raw_proton = "The selected Proton version 'Proton 9.0' is not installed";
        for zh_cn in [true, false] {
            let (_, guidance) = format_launch_failure_for_stage(raw_proton, false, zh_cn);
            assert!(guidance.is_some(), "expected raw error guidance when preformatted=false");
        }
    }
}
