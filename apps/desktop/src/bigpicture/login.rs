//! Fullscreen Big Picture & Steam Deck pre-login experience:
//! first-launch language picker, saved accounts switcher, sign-in form + QR,
//! Steam Guard verification, connection error / offline recovery, and signing-in splash.

use super::focus::{Dir, Place};
use super::input::Press;
use super::nav_sound::{self, Cue};
use super::osk;
pub(crate) use super::osk::{Key as OskKey, OskState, apply_key, draw_desktop};
use super::paint::{self, Kind};
use super::steam_skin::SpPalette;
use super::steam_ui::{modals::zoo, primitives as sp_prim, settings_paint};
use super::{BigPicture, Frame};
use crate::app::SteamApp;
use crate::login::LoginField;
use client::{Guard, state::Phase};
use egui::{Align2, Color32, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use std::time::{Duration, Instant};
use ui::{Theme, icons, widgets as w};

const FORGET_CONFIRM_SECS: f64 = 4.0;
const LOGIN_FORM_CONTAINER_BG: Color32 = Color32::from_rgb(0x18, 0x1A, 0x21);
const LOGIN_FORM_CONTAINER_RADIUS_CSS: f32 = 4.0;
const LOGIN_FORM_CONTAINER_PAD_Y_CSS: f32 = 24.0;
const LOGIN_FORM_CONTAINER_PAD_X_CSS: f32 = 32.0;

/// Login is rendered before the ordinary BigPicture frame publishes native
/// accessibility state. Publish the same text preference independently of
/// the responsive geometry and merge the same reduced-motion sources.
fn publish_login_motion(
    ctx: &egui::Context,
    prefs: &crate::app::Prefs,
    acc: &super::system::accessibility::AccessibilityConfig,
) {
    let (reduced, _, _) = super::merged_decky_live_accessibility(prefs, acc);
    paint::set_reduced_motion_ctx(ctx, reduced);
    settings_paint::publish_native_text_scale(ctx, acc.ui_text_scale_pct);
}

/// Desktop sign-in can render without a preceding native launcher frame.
pub(crate) fn desktop_recovery_text_scale(bp: &mut BigPicture) -> f32 {
    settings_paint::text_scale_factor(bp.settings.ensure_accessibility_loaded().ui_text_scale_pct)
}

/// Decorative animation has no authority over a login attempt or its
/// deadline. A covered/background window is painted in a steady pose.
#[derive(Clone, Copy)]
struct LoginMotion {
    animate: bool,
}

impl LoginMotion {
    fn current(ui: &Ui) -> Self {
        Self {
            animate: !paint::is_reduced_motion_ctx(ui.ctx())
                && super::handoff::focused(ui.ctx())
                && ui.is_visible() && ui.is_enabled(),
        }
    }

    fn in_rect(self, ui: &Ui, rect: Rect) -> Self {
        Self { animate: self.animate && rect.is_positive()
            && rect.intersect(ui.clip_rect()).is_positive() }
    }

    fn caret_time(self, now: f64) -> f64 {
        if self.animate { now } else { 0.0 }
    }

    fn guard_caret(self, now: f64, editing: bool, selected_all: bool) -> bool {
        editing && !selected_all && (!self.animate || (now * 2.0).fract() < 0.55)
    }

    fn typing_delay(self, typing: bool) -> Option<Duration> {
        (self.animate && typing).then_some(Duration::from_millis(500))
    }

    fn progress(self, now: f64) -> (f32, Option<Duration>) {
        if self.animate {
            ((now * 0.75).fract() as f32, Some(Duration::from_millis(16)))
        } else {
            (0.5, None)
        }
    }
}

#[derive(Clone, Copy)]
struct LoginInk {
    text: Color32,
    dim: Color32,
    faint: Color32,
    accent: Color32,
    danger: Color32,
    away: Color32,
}

impl LoginInk {
    fn new(steam_skin: bool, t: &Theme) -> Self {
        if steam_skin {
            Self {
                text: SpPalette::HIGH_EMPHASIS,
                dim: SpPalette::GREYNEUTRAL_11,
                faint: SpPalette::GREYNEUTRAL_10,
                accent: SpPalette::BLUE_8,
                danger: SpPalette::DESTRUCTIVE_RED,
                away: SpPalette::AMBER,
            }
        } else {
            Self {
                text: t.text,
                dim: t.text_dim,
                faint: t.text_faint,
                accent: t.accent,
                danger: t.danger,
                away: t.away,
            }
        }
    }
}

/// Login obeys `SteamHeaderGroup::Hidden` (`0px` top bar) under SteamGameMode,
/// while keeping AuroraDefault's 84px brand bar intact.
fn login_header_height(steam_skin: bool, s: f32) -> f32 {
    if steam_skin { 0.0 } else { 84.0 * s }
}

// An interrupted authentication attempt resets the engine's remember flag.
// On opt-out, put a cancellation barrier *before* setting the new policy:
// the outgoing QR attempt then cannot consume the password attempt's policy.
// LoginForm ignores unsolicited LoginCancelled acknowledgements.
fn interactive_commands(remember: bool, command: client::Command) -> impl Iterator<Item = client::Command> {
    (!remember).then_some(client::Command::CancelLogin).into_iter()
        .chain([client::Command::SetRememberLogin(remember), command])
}

fn send_interactive(app: &SteamApp, cmd: client::Command) {
    for command in interactive_commands(app.login.remember_me(), cmd) {
        app.client.send(command);
    }
}

// A stalled request is cancelled through LoginForm so that late results must
// clear its existing acknowledgement barrier. Never keep an account name,
// token, QR challenge or password in an egui timer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SignInWait { RequestQr, ScanQr, Saved(model::SteamId) }

impl SignInWait {
    fn current(form: &crate::login::LoginForm, phase: &Phase) -> Option<Self> {
        use crate::login::LoginQr;
        if form.cancelling || form.loading_offline || form.connection_error.is_some()
            || matches!(phase, Phase::LoggedIn | Phase::Guard(_)) { return None; }
        if form.signing_in.is_some() {
            return form.saved_focus.filter(|id| *id != 0).map(Self::Saved);
        }
        if form.submitted { return None; }
        match &form.qr {
            LoginQr::Waiting => Some(Self::RequestQr),
            LoginQr::Ready { .. } | LoginQr::Unreadable => Some(Self::ScanQr),
            _ => None,
        }
    }

    fn limit(self) -> Duration {
        Duration::from_secs(match self { Self::ScanQr => 300, _ => 120 })
    }
}

#[derive(Clone, Copy)]
struct SignInClock { kind: SignInWait, since: Instant, frame: u64 }

impl SignInClock {
    fn remaining(clock: &mut Option<Self>, kind: Option<SignInWait>, now: Instant, frame: u64) -> Option<Duration> {
        let Some(kind) = kind else { *clock = None; return None };
        // Returning to this UI after another page, changing account, or receiving
        // the QR raster starts a new interval; never inherit a prior owner's timeout.
        if clock.as_ref().is_none_or(|old| old.kind != kind || frame.saturating_sub(old.frame) > 1) {
            *clock = Some(Self { kind, since: now, frame });
        }
        let entry = clock.as_mut()?;
        entry.frame = frame;
        Some(kind.limit().saturating_sub(now.saturating_duration_since(entry.since)))
    }
}

fn poll_sign_in_deadline(bp: &mut BigPicture, app: &mut SteamApp, ctx: &egui::Context) {
    let kind = SignInWait::current(&app.login, &app.state.phase);
    let frame = ctx.cumulative_frame_nr();
    let key = Id::unique("bp-login-attempt-deadline");
    let wait = ctx.data_mut(|data| {
        let mut clock = data.get_temp::<SignInClock>(key);
        let wait = SignInClock::remaining(&mut clock, kind, Instant::now(), frame);
        if let Some(clock) = clock.filter(|_| wait != Some(Duration::ZERO)) {
            data.insert_temp(key, clock);
        } else {
            data.remove::<SignInClock>(key);
        }
        wait
    });
    if wait == Some(Duration::ZERO) {
        let cmd = app.login.cancel_login();
        retire_login_ui(bp, app);
        app.client.send(cmd);
        ctx.request_repaint();
    } else if let Some(wait) = wait {
        ctx.request_repaint_after(wait);
    }
}

// The UI only needs the QR variant. Do not clone the raw challenge into a
// frame snapshot, and erase the rendered copy whenever the form replaces it.
impl Drop for crate::login::LoginQr {
    fn drop(&mut self) {
        if let Self::Ready { dark, .. } = self {
            dark.fill(false);
            std::hint::black_box(dark.as_slice());
        }
    }
}

fn frame_phase(phase: &Phase) -> Phase {
    match phase {
        Phase::Qr(_) => Phase::Qr(String::new()),
        other => other.clone(),
    }
}

fn wipe_qr_challenge(phase: &mut Phase) {
    if let Phase::Qr(challenge) = phase {
        crate::login::wipe_secret(challenge);
    }
}

fn retire_picker_draft(form: &mut crate::login::LoginForm) {
    crate::login::wipe_secret(&mut form.account);
    crate::login::wipe_secret(&mut form.password);
    crate::login::wipe_secret(&mut form.code);
    form.show_password = false;
    form.password_error = None;
    form.connection_error = None;
    form.qr = Default::default();
    form.bp_osk_open = false;
    form.osk_field = None;
    form.osk = Default::default();
}

fn retire_login_ui(bp: &mut BigPicture, app: &mut SteamApp) {
    app.login.retire_ui_input();
    super::pin_modal::retire_session(bp);
    wipe_qr_challenge(&mut app.state.phase);
    app.state.last_error = None;
    app.state.guard_error = None;
    bp.osk = Default::default();
    bp.focus.current = None;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginScreen {
    Language,
    Guard,
    ConnectionError,
    Splash,
    Saved,
    Form,
}

// Non-secret presentation fence, separate from the actor's authorization.
// No focus, pointer release or keyboard edge may select a replacement
// screen/form until that exact new visit has been painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoginInputPaint {
    visit: u64,
    screen: LoginScreen,
    first: u64,
    last: u64,
}
impl LoginInputPaint {
    fn observe(old: Option<Self>, visit: u64, screen: LoginScreen, frame: u64) -> (Self, bool) {
        let fresh = old.filter(|p| p.visit == visit && p.screen == screen
            && frame >= p.last && frame - p.last <= 1);
        let next = fresh.map_or(Self { visit, screen, first: frame, last: frame },
            |p| Self { last: frame, ..p });
        (next, fresh.is_some() && frame > next.first)
    }
}

fn login_enter_isolated(enter: bool, armed: bool, retargeted: bool, other_action: bool,
    pointer_edge: bool) -> bool {
    enter && armed && !retargeted && !other_action && !pointer_edge
}

fn exit_bp_id() -> Id {
    Id::unique("bp-login-exit")
}
fn lang_chip_id(i: usize) -> Id {
    Id::unique(("bp-login-lang", i))
}
fn lang_continue_id() -> Id {
    Id::unique("bp-login-lang-go")
}
fn guard_code_id() -> Id {
    Id::unique("bp-login-guard-code")
}
fn guard_go_id() -> Id {
    Id::unique("bp-login-guard-go")
}
fn guard_cancel_id() -> Id {
    Id::unique("bp-login-guard-cancel")
}
fn err_retry_id() -> Id {
    Id::unique("bp-login-err-retry")
}
fn err_offline_id() -> Id {
    Id::unique("bp-login-err-offline")
}
fn err_cancel_id() -> Id {
    Id::unique("bp-login-err-cancel")
}
// The same rendered scope is used by the host's focus entry, the card,
// and the input fence. A new recovery visit is never the previous card
// just because account and offline readiness look identical.
type RecoveryScope=(u64,Option<u64>,bool);
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct RecoveryPaint {scope:RecoveryScope,first_frame:u64}
impl RecoveryPaint {
    fn observe(previous:Option<Self>,scope:RecoveryScope,frame:u64)->Self {
        previous.filter(|p|p.scope==scope&&p.first_frame<=frame)
            .unwrap_or(Self{scope,first_frame:frame})
    }
    fn armed(self,scope:RecoveryScope,frame:u64)->bool {
        self.scope==scope && frame>self.first_frame
    }
}
fn recovery_paint_key(ctx:&egui::Context)->Id {
    Id::new(("bp-login-recovery-scope",ctx.viewport_id()))
}

// viewport_id accesses Context state itself. Resolve the viewport before
// taking the data lock, including on ordinary no-input sign-in frames.
fn clear_recovery_paint(ctx: &egui::Context) {
    let marker = recovery_paint_key(ctx);
    let layout = recovery_layout_key(ctx);
    ctx.data_mut(|d| {
        d.remove::<RecoveryPaint>(marker);
        d.remove::<RecoveryLayoutPaint>(layout);
    });
}

fn read_recovery_paint(ctx: &egui::Context) -> Option<RecoveryPaint> {
    let marker = recovery_paint_key(ctx);
    ctx.data(|d| d.get_temp(marker))
}
fn preferred_recovery_id(scope:RecoveryScope)->Id {
    (if scope.1.is_none() {err_cancel_id()} else if scope.2 {err_offline_id()}else{err_retry_id()}).with(scope)
}
fn err_auto_id() -> Id {
    Id::unique("bp-login-err-auto")
}
fn splash_cancel_id() -> Id {
    Id::unique("bp-login-splash-cancel")
}
fn splash_offline_id() -> Id {
    Id::unique("bp-login-splash-offline")
}
fn splash_scope(app: &mut SteamApp) -> RecoveryScope {
    let owner = app.login.signing_in.as_deref()
        .and_then(|account| crate::offline_ui::recovery_account(app, account))
        .map(|account| account.steam_id);
    (app.login.splash_recovery_visit(), owner, owner.is_some() && app.login.can_start_offline_now())
}

fn preferred_splash_id(scope: RecoveryScope) -> Id {
    (if scope.2 { splash_offline_id() } else { splash_cancel_id() }).with(scope)
}

// Hold the current rendered choice until a new focused frame, not just until
// whatever recovery/connecting state happened to exist when input began.
fn recovery_actions_armed(ui: &Ui, bp: &BigPicture, scope: RecoveryScope) -> bool {
    let ctx = ui.ctx();
    read_recovery_paint(ctx).is_some_and(|w| w.armed(scope, ctx.cumulative_frame_nr()))
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && super::handoff::focused(ctx) && ui.is_enabled() && ui.is_visible()
        && bp.focus.last_dir.is_none() && !bp.focus.moved
}

// The action's physical footprint may change while its account/visit and
// logical focus ids stay the same. Keep action admission separate from focus,
// and drain a pointer contact that crossed a replacement through its release.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RecoveryLayoutStamp {
    screen: LoginScreen,
    scope: RecoveryScope,
    scale: u32,
    dpr: u32,
    clip: Rect,
    rows: [Option<Rect>; 4],
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RecoveryLayoutPaint {
    stamp: RecoveryLayoutStamp,
    first: u64,
    last: u64,
    drain_contact: bool,
}

impl RecoveryLayoutPaint {
    fn observe(
        prior: Option<Self>,
        stamp: RecoveryLayoutStamp,
        frame: u64,
        pointer_down: bool,
        pointer_edge: bool,
    ) -> (Self, bool) {
        let continuous = prior.filter(|p| {
            p.stamp == stamp && frame >= p.last && frame - p.last <= 1
        });
        let retiring = continuous.is_none() || continuous.is_some_and(|p| p.drain_contact);
        let first = continuous.map_or(frame, |p| p.first);
        let next = Self { stamp, first, last: frame, drain_contact: retiring && pointer_down };
        let armed = frame > first && !(retiring && (pointer_down || pointer_edge));
        (next, armed)
    }
}

fn recovery_layout_key(ctx: &egui::Context) -> Id {
    Id::new(("bp-login-recovery-layout", ctx.viewport_id()))
}

fn recovery_layer_can_act(ui: &Ui) -> bool {
    let layer = ui.layer_id();
    ui.is_visible() && ui.is_enabled()
        && ui.memory(|m| m.top_modal_layer().is_none_or(|top| top == layer))
}

fn recovery_layout_armed(
    ui: &Ui,
    screen: LoginScreen,
    scope: RecoveryScope,
    scale: f32,
    clip: Rect,
    rows: [Option<Rect>; 4],
) -> bool {
    let ctx = ui.ctx();
    let key = recovery_layout_key(ctx);
    if !recovery_layer_can_act(ui) || !super::handoff::focused(ctx) {
        ctx.data_mut(|d| d.remove::<RecoveryLayoutPaint>(key));
        return false;
    }
    if ctx.current_pass_index() != 0 || ctx.will_discard() {
        return false;
    }
    let stamp = RecoveryLayoutStamp {
        screen, scope, scale: scale.to_bits(), dpr: ctx.pixels_per_point().to_bits(), clip, rows,
    };
    let frame = ctx.cumulative_frame_nr();
    let (down, edge) = ui.input(|i| {
        (i.pointer.any_down(), i.pointer.any_pressed() || i.pointer.any_released())
    });
    let armed = ctx.data_mut(|d| {
        let (next, armed) = RecoveryLayoutPaint::observe(d.get_temp(key), stamp, frame, down, edge);
        d.insert_temp(key, next);
        armed
    });
    if !armed && !down {
        ctx.request_repaint();
    }
    armed
}

fn recovery_button_id(scope: RecoveryScope, base: Id, back: bool) -> Option<Id> {
    (scope.1.is_some() || back).then(|| base.with(scope))
}

fn saved_tile_id(owner: Option<u64>, offline: bool) -> Id {
    Id::unique(("bp-login-saved", owner, offline))
}

fn saved_picker_reason(
    notice: Option<crate::login::RecoveryNotice>,
    status: Option<crate::offline_ui::SignInNotice>,
) -> Option<&'static str> {
    notice.map(crate::login::RecoveryNotice::label)
        .or_else(|| status.map(crate::offline_ui::SignInNotice::label))
}

fn saved_picker_banner(p: &egui::Painter, center: egui::Pos2, avail_w: f32, s: f32, ink: Color32, reason: &str) -> Rect {
    let error = format!("{}  {reason}", icons::WARNING);
    let font = w::font(18.0 * s);
    let width = paint::text_width(p, &error, font.clone()).min(avail_w);
    paint::wrapped(p, center - vec2(width * 0.5, 0.0), &error, font, ink, width, 3)
}

// Unfocused login passes reset Focus. They cannot consume the return
// request from Back or a failed offline pick before a visible frame.
fn saved_return_owner(pending: &mut Option<u64>, available: impl Iterator<Item = u64>, visible: bool) -> Option<u64> {
    let owner = (*pending)?;
    if owner == 0 || available.filter(|&id| id == owner).count() != 1 {
        *pending = None;
        return None;
    }
    if visible { *pending = None; }
    Some(owner)
}

// The Back/Offline control may itself take focus before activation. Keep
// the last uniquely rendered tile only within this picker and viewport.
fn saved_anchor_key(ctx: &egui::Context) -> Id {
    Id::new(("bp-login-saved-picker-anchor", ctx.viewport_id()))
}

fn saved_anchor_owner(
    owners: impl Iterator<Item = u64> + Clone,
    current: Option<Id>,
    offline: bool,
    previous: Option<u64>,
) -> Option<u64> {
    let focused = owners.clone().find(|&id| current == Some(saved_tile_id(Some(id), offline)));
    let mut pending = focused.or(previous);
    saved_return_owner(&mut pending, owners, false)
}

fn clear_saved_anchor(ctx: &egui::Context) {
    let key = saved_anchor_key(ctx);
    ctx.data_mut(|d| d.remove::<u64>(key));
}

// Reserve space for one complete owner tile, including its account name and
// removal warning. Navigation and painting must agree about column count.
fn saved_layout(width: f32, height: f32, requested: f32, error: bool) -> (f32, bool) {
    let extra = if error { 104.0 } else { 0.0 }; // three error lines plus gap
    let compact = height < (182.0 + 248.0 + 12.0 + extra) * requested;
    let required = if compact { 126.0 + 154.0 } else { 182.0 + 248.0 };
    let scale = requested.min(width.max(1.0) / 360.0).min(height.max(1.0) / (required + 12.0 + extra));
    (scale, compact)
}

fn saved_columns(width: f32, scale: f32) -> usize {
    (((width + 22.0 * scale) / (226.0 * scale)).floor() as usize).max(1)
}

/// Hovering a still visible account must not scroll it away under the pointer.
fn saved_first_row(previous: usize, focused: Option<usize>, rows: usize, visible: usize) -> usize {
    let start = previous.min(rows.saturating_sub(visible));
    match focused {
        Some(row) if row < start => row,
        Some(row) if row >= start + visible => row + 1 - visible,
        _ => start,
    }
}

/// Centered, short final rows are offset from full rows. Navigate by row,
/// not by distance to a clipped tile that may be behind the fixed header.
fn saved_adjacent(index: usize, count: usize, columns: usize, up: bool) -> Option<usize> {
    if columns == 0 || index >= count { return None; }
    let start = index / columns * columns;
    let next = if up { start.checked_sub(columns)? } else { start.saturating_add(columns) };
    if next >= count {
        return Some(index);
    }
    let from = (count - start).min(columns);
    let to = (count - next).min(columns);
    let column = index - start + (columns - from) / 2;
    Some(next + column.saturating_sub((columns - to) / 2).min(to - 1))
}

fn saved_vertical_target(app: &SteamApp, current: Id, width: f32, scale: f32, dir: Dir) -> Option<Id> {
    if !matches!(dir, Dir::Up | Dir::Down) {
        return None;
    }
    let offline = app.login.offline_picker();
    let count = app.saved.len() + usize::from(!offline);
    let tile = |i: usize| saved_tile_id(app.saved.get(i).map(|a| a.steam_id), offline);
    let index = (0..count).find(|&i| tile(i) == current)?;
    let next = saved_adjacent(index, count, saved_columns(width, scale), dir == Dir::Up);
    Some(next.map_or_else(|| Id::unique(("bp-login-offline", offline)), tile))
}

fn saved_forget_id(i: u64) -> Id {
    Id::unique(("bp-login-forget", i))
}
fn form_account_id() -> Id {
    Id::unique("bp-login-account")
}
fn form_password_id() -> Id {
    Id::unique("bp-login-password")
}
fn form_remember_id() -> Id {
    Id::unique("bp-login-remember")
}
fn form_signin_id() -> Id {
    Id::unique("bp-login-signin")
}
fn form_osk_btn_id() -> Id {
    Id::unique("bp-login-osk-btn")
}
fn form_saved_btn_id() -> Id {
    Id::unique("bp-login-saved-btn")
}
fn form_qr_refresh_id() -> Id {
    Id::unique("bp-login-qr-refresh")
}
pub fn show(app: &mut SteamApp, ui: &mut Ui) {
    let mut bp = std::mem::take(&mut app.bigpicture);
    publish_login_motion(ui.ctx(), &app.prefs, bp.settings.ensure_accessibility_loaded());
    show_inner(&mut bp, app, ui);
    bp.queued.append(&mut app.bigpicture.queued);
    app.bigpicture = bp;
}

#[cfg(test)]
#[test]
fn c02_account_switch_and_logout_wipe_secrets_and_reset_qr_state() {
    use crate::login::{LoginForm, LoginQr};
    // Entirely synthetic. Do not touch the credential store or dispatch a login.
    let mut form = LoginForm::default();
    form.password = "fixture-password".into();
    form.code = "fixture-guard".into();
    form.receive_qr("fixture-old");
    let mut phase = Phase::Qr("fixture-old".into());
    assert!(matches!(frame_phase(&phase), Phase::Qr(s) if s.is_empty()));
    retire_picker_draft(&mut form);
    wipe_qr_challenge(&mut phase);
    assert!(form.password.is_empty() && form.code.is_empty());
    assert!(matches!(form.qr, LoginQr::Idle));
    assert!(matches!(phase, Phase::Qr(ref s) if s.is_empty()));
    form.password = "fixture-logout".into();
    form.code = "second-code".into();
    assert!(form.admit_event(&client::Event::LoggedOut { reason: "fixture".into() }));
    assert!(form.password.is_empty() && form.code.is_empty());
}

#[cfg(test)]
#[test]
fn qr_refresh_password_retry_and_switch_respect_the_current_storage_choice() {
    use crate::login::{LoginForm, RememberAction};
    use client::{Command, Event};

    let mut form = LoginForm::default();
    form.set_remember_me(false);
    let first = form.request_qr(&Phase::LoggedOut, false).unwrap();
    let commands: Vec<_> = interactive_commands(form.remember_me(), first).collect();
    assert!(matches!(commands.as_slice(),
        [Command::CancelLogin, Command::SetRememberLogin(false), Command::LoginQr]));
    form.receive_qr("old-challenge");
    form.on_failed("The login session expired, try again", false);
    let refresh = form.request_qr(&Phase::LoggedOut, true).unwrap();
    let commands: Vec<_> = interactive_commands(form.remember_me(), refresh).collect();
    assert!(matches!(commands.as_slice(),
        [Command::CancelLogin, Command::SetRememberLogin(false), Command::LoginQr]));
    assert!(!form.admit_event(&Event::QrChallenge { url: "old-challenge".into() }));
    assert!(form.admit_event(&Event::QrChallenge { url: "fresh-challenge".into() }));
    assert!(form.request_qr(&Phase::LoggedOut, true).is_none());

    form.account = "old-user".into();
    form.password = "first fixture".into();
    let _ = form.submit_password();
    form.on_failed("Wrong password", false);
    assert!(form.password_error.is_some() && form.password.is_empty());
    form.password = "retry fixture".into();
    let retry = form.submit_password();
    let commands: Vec<_> = interactive_commands(form.remember_me(), retry).collect();
    assert!(matches!(commands.as_slice(),
        [Command::CancelLogin, Command::SetRememberLogin(false), Command::LoginPassword { account, .. }]
        if account == "old-user"));
    let persistent: Vec<_> = interactive_commands(true, Command::LoginQr).collect();
    assert!(matches!(persistent.as_slice(), [Command::SetRememberLogin(true), Command::LoginQr]));
    assert_eq!(form.remember_action_for(&Event::LoggedIn { steam_id: 1, account: "old-user".into() }),
        RememberAction::PurgeAndMarkEphemeral);

    form.code = "ABCDE".into();
    assert!(matches!(form.cancel_login(), Command::CancelLogin));
    assert!(form.code.is_empty() && !form.remember_me());
    assert!(!form.admit_event(&Event::LoggedIn { steam_id: 1, account: "old-user".into() }));
    assert!(form.admit_event(&Event::LoginCancelled));
    form.password_error = Some("previous error".into());
    assert!(form.begin_saved("next-user".into(), 2, None, false).is_some());
    retire_picker_draft(&mut form);
    assert_eq!(form.signing_in.as_deref(), Some("next-user"));
    assert!(form.account.is_empty() && form.password.is_empty() && form.code.is_empty());
    assert!(form.password_error.is_none() && !form.bp_osk_open && !form.show_password);
}

#[cfg(test)]
#[test]
fn stalled_qr_and_saved_token_cancel_without_consuming_the_next_accounts_result() {
    use crate::login::{LoginForm, RememberAction};
    use client::{Command, Event};
    let start = Instant::now();
    let mut clock = None;
    let mut form = LoginForm::default();
    form.set_remember_me(false);
    assert!(form.request_qr(&Phase::LoggedOut, false).is_some());
    let q = SignInWait::current(&form, &Phase::LoggedOut);
    assert_eq!(SignInClock::remaining(&mut clock, q, start, 1), Some(Duration::from_secs(120)));
    form.receive_qr("fixture-old");
    let q = SignInWait::current(&form, &Phase::Qr(String::new()));
    assert_eq!(SignInClock::remaining(&mut clock, q, start, 2), Some(Duration::from_secs(300)));
    assert_eq!(SignInClock::remaining(&mut clock, q, start + Duration::from_secs(300), 3), Some(Duration::ZERO));
    assert!(matches!(form.cancel_login(), Command::CancelLogin));
    assert!(!form.admit_event(&Event::LoggedIn { steam_id: 11, account: "old".into() }));
    assert!(!form.remember_me() && form.admit_event(&Event::LoginCancelled));
    assert!(form.begin_saved("old".into(), 11, None, false).is_some());
    let saved = SignInWait::current(&form, &Phase::LoggedOut);
    assert_eq!(SignInClock::remaining(&mut clock, saved, start, 4), Some(Duration::from_secs(120)));
    assert_eq!(SignInClock::remaining(&mut clock, saved, start + Duration::from_secs(120), 5), Some(Duration::ZERO));
    assert!(matches!(form.cancel_login(), Command::CancelLogin));
    assert!(!form.admit_event(&Event::LoggedIn { steam_id: 11, account: "old".into() }));
    assert!(form.admit_event(&Event::LoginCancelled));
    let mut auto = Some("old".to_owned());
    let mut offline = true;
    let mut error = Some("old".to_owned());
    crate::login::isolate_forgotten_account(&mut form, &mut auto, &mut offline, &mut error, "old", 11, 1);
    retire_picker_draft(&mut form);
    assert!(auto.is_none() && !offline && error.is_none() && form.saved_focus.is_none());
    assert!(form.begin_saved("new".into(), 12, None, false).is_some());
    let new = SignInWait::current(&form, &Phase::LoggedOut);
    assert_eq!(SignInClock::remaining(&mut clock, new, start + Duration::from_secs(121), 6), Some(Duration::from_secs(120)));
    assert!(!form.admit_event(&Event::LoggedIn { steam_id: 11, account: "old".into() }));
    assert!(form.admit_event(&Event::LoggedIn { steam_id: 12, account: "new".into() }));
    let mut fresh = LoginForm::default();
    fresh.set_remember_me(false);
    assert!(fresh.request_qr(&Phase::LoggedOut, false).is_some());
    assert_eq!(fresh.remember_action_for(&Event::LoggedIn { steam_id: 12, account: "new".into() }), RememberAction::PurgeAndMarkEphemeral);
}

fn show_inner(bp: &mut BigPicture, app: &mut SteamApp, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let _nav_frame = nav_sound::input_frame(&ctx);
    bp.sync_skin_with_ctx(&ctx);
    let steam_skin = bp.is_steam_skin();
    let t = if steam_skin {
        let mut st = super::steam_skin_modals::steam_surface_theme(&app.prefs.theme);
        st.bg = super::steam_skin::SpPalette::GREYNEUTRAL_2;
        st.surface = super::steam_skin::SpPalette::GREYNEUTRAL_3;
        st.raised = super::steam_skin::SpPalette::GREYNEUTRAL_6;
        st
    } else {
        app.prefs.theme.clone()
    };
    let screen = ui.max_rect();
    let now = ctx.input(|i| i.time);

    bp.osk.restore_function_key(&ctx);
    bp.ensure_fullscreen(&ctx, now);
    bp.sys_status = bp.system.snapshot(false, Some(&ctx));
    let s = bp.compute_scale(&ctx, screen, app.prefs.bigpicture_scale);
    let deck_like = bp.system.is_steam_deck() || bp.is_deck_preview();
    let pad = super::side_pad(screen, s, deck_like, super::layout_zoom(&ctx));
    let pad_mode = bp.effective_pad_mode(app.prefs.bigpicture_hints);

    let mut leave_bp = false;
    ctx.input_mut(|i| {
        if i.consume_key(egui::Modifiers::SHIFT, egui::Key::Escape)
            || i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::B)
            || i.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::B)
        {
            leave_bp = true;
        }
    });
    if leave_bp {
        clear_recovery_paint(&ctx);
        clear_saved_anchor(&ctx);
        bp.leave(&ctx);
        ctx.request_repaint();
        return;
    }

    // There is no authenticated PIN grant on any login screen, even when a
    // previous screen disappeared without delivering its own close callback.
    super::pin_modal::retire_session(bp);
    poll_sign_in_deadline(bp, app, &ctx);
    if app.login.cancelling {
        clear_recovery_paint(&ctx);
        clear_saved_anchor(&ctx);
        // Retire queued buttons with this page, not with the next account.
        let _ = bp.drain_pad_and_keys(&ctx, false);
        bp.focus.pause_frame();
        if steam_skin {
            sp_prim::sp_radial_backdrop(ui.painter(), screen, Color32::from_rgb(0x18, 0x22, 0x30), SpPalette::GREYNEUTRAL_2, (0.5, 0.25), false);
        } else {
            bp.paint_backdrop(ui, &t, screen);
        }
        let cancel_ink = LoginInk::new(steam_skin, &t);
        paint::line(ui.painter(), screen.center(), Align2::CENTER_CENTER, t!("Cancelling sign-in…"), w::font(24.0 * s), cancel_ink.dim, screen.width());
        return;
    }

    // Never compose account names, passwords or Guard codes into candidates.
    bp.osk.allow_pinyin(false);
    let phase = frame_phase(&app.state.phase);
    let splash = crate::login::wants_splash(app) && app.ask_language.is_none();
    let show_form = crate::login::shows_form(app);
    let screen_kind = if app.ask_language.is_some() {
        LoginScreen::Language
    } else if matches!(phase, Phase::Guard(_)) {
        LoginScreen::Guard
    } else if app.login.connection_error.is_some() {
        LoginScreen::ConnectionError
    } else if splash {
        LoginScreen::Splash
    } else if !show_form {
        LoginScreen::Saved
    } else {
        LoginScreen::Form
    };

    let input_key = Id::new(("bp-login-input-visit", ctx.viewport_id()));
    let frame = ctx.cumulative_frame_nr();
    let visit = app.login.ui_input_visit();
    let focused = super::handoff::focused(&ctx)
        && (!matches!(screen_kind, LoginScreen::ConnectionError | LoginScreen::Splash)
            || recovery_layer_can_act(ui));
    let input_armed = ctx.data_mut(|d| {
        if !focused {
            d.remove::<LoginInputPaint>(input_key);
            return false;
        }
        let (next, armed) = LoginInputPaint::observe(d.get_temp(input_key), visit, screen_kind, frame);
        d.insert_temp(input_key, next);
        armed
    });
    if !input_armed {
        clear_recovery_paint(&ctx);
        // Reset old geometry and keyboard cursor/selection, not the user's
        // newly authorized draft or the current saved-owner focus request.
        bp.focus = Default::default();
        bp.osk = Default::default();
        if focused { ctx.request_repaint(); }
    }

    // Track initial field selection when entering Form or Guard.
    if screen_kind == LoginScreen::Form
        && !matches!(app.login.osk_field, Some(LoginField::Account | LoginField::Password))
    {
        app.login.osk_field = Some(if app.login.account.is_empty() {
            LoginField::Account
        } else {
            LoginField::Password
        });
    } else if screen_kind == LoginScreen::Guard
        && app.login.osk_field != Some(LoginField::GuardCode)
    {
        app.login.osk_field = Some(LoginField::GuardCode);
        if let Phase::Guard(guards) = &phase {
            let has_code = guards.iter().any(|g| g.needs_code());
            let has_confirm = guards
                .iter()
                .any(|g| matches!(g, Guard::DeviceConfirmation | Guard::EmailConfirmation));
            if has_code && !has_confirm && (deck_like || bp.system.has_touchscreen()) {
                app.login.bp_osk_open = true;
            }
        }
    }

    if !matches!(screen_kind, LoginScreen::Form | LoginScreen::Guard)
        || (screen_kind == LoginScreen::Form && !app.login.password_form_editable())
    {
        app.login.bp_osk_open = false;
    }
    if screen_kind != LoginScreen::Saved {
        clear_saved_anchor(&ctx);
        app.login.bp_forget_confirm = None;
    } else if let Some((_, _, expires)) = app.login.bp_forget_confirm {
        if now >= expires {
            app.login.bp_forget_confirm = None;
        }
    }

    // Sync active field with focus when OSK is closed on the Form screen.
    if screen_kind == LoginScreen::Form && !app.login.bp_osk_open {
        if bp.focus.current == Some(form_account_id()) {
            app.login.osk_field = Some(LoginField::Account);
        } else if bp.focus.current == Some(form_password_id()) {
            app.login.osk_field = Some(LoginField::Password);
        }
    }

    let guard_has_code = matches!(&phase, Phase::Guard(g) if g.iter().any(|x| x.needs_code()));
    if screen_kind == LoginScreen::Guard && !guard_has_code {
        app.login.bp_osk_open = false;
    }
    let focused_on_field = match screen_kind {
        LoginScreen::Form => {
            app.login.bp_osk_open
                || matches!(
                    bp.focus.current,
                    Some(id) if id == form_account_id() || id == form_password_id()
                )
                || bp.focus.current.is_none()
        }
        LoginScreen::Guard if guard_has_code => {
            app.login.bp_osk_open
                || bp.focus.current == Some(guard_code_id())
                || bp.focus.current.is_none()
        }
        _ => false,
    };
    let typing = input_armed && focused_on_field
        && match screen_kind {
            LoginScreen::Form => app.login.password_form_editable(),
            LoginScreen::Guard => guard_has_code,
            _ => false,
        };

    let active_target = match screen_kind {
        LoginScreen::Form => Some(if app.login.osk_field == Some(LoginField::Password) {
            form_password_id()
        } else {
            form_account_id()
        }),
        LoginScreen::Guard if guard_has_code => Some(guard_code_id()),
        _ => None,
    };
    if let Some(tid) = active_target {
        let cur = match screen_kind {
            LoginScreen::Guard => &app.login.code,
            LoginScreen::Form if app.login.osk_field == Some(LoginField::Password) => &app.login.password,
            _ => &app.login.account,
        };
        bp.osk.sync_target(tid, cur);
    }

    let mut field_retargeted = false;
    if typing {
        let guard_code = screen_kind == LoginScreen::Guard;
        loop {
            let password = app.login.osk_field == Some(LoginField::Password);
            let copy_allowed = !guard_code && !password;
            let field = if guard_code {
                &mut app.login.code
            } else if password {
                &mut app.login.password
            } else {
                &mut app.login.account
            };
            let (_, tab) = osk::edit_physical_segment(
                &mut bp.osk, field, &ctx, app.login.bp_osk_open, guard_code, copy_allowed,
                screen_kind == LoginScreen::Form,
            );
            if tab == 0 {
                break;
            }
            field_retargeted = true;
            if password {
                app.login.osk_field = Some(LoginField::Account);
                bp.focus.current = Some(form_account_id());
                bp.osk.sync_target(form_account_id(), &app.login.account);
            } else {
                app.login.osk_field = Some(LoginField::Password);
                bp.focus.current = Some(form_password_id());
                bp.osk.sync_target(form_password_id(), &app.login.password);
            }
        }
    }

    let nav_sounds = nav_sound::set_input_policy(
        &ctx, bp.nav_sound_policy(app).with_local_enabled(super::handoff::focused(&ctx)),
    );
    let _owned_cues = nav_sound::mute_generic_focus_cues(&ctx);
    let mut presses = bp.drain_pad_and_keys(&ctx, typing);
    if !input_armed { presses.clear(); }
    // Under SteamGameMode (`SteamHeaderGroup::Hidden`), Exit Big Picture lives in `.BasicFooter` (`Start`).
    if steam_skin && !app.login.bp_osk_open && presses.iter().any(|(p, _)| *p == Press::Start) {
        clear_recovery_paint(&ctx);
        clear_saved_anchor(&ctx);
        nav_sound::play_with_policy(Cue::Back, nav_sounds);
        bp.leave(&ctx);
        ctx.request_repaint();
        return;
    }
    // Back owns this batch. In particular B+A must not submit an old form,
    // and B+B must not queue a second cancellation against the next login.
    if !app.login.bp_osk_open && presses.iter().any(|(p, _)| *p == Press::B) {
        let leaving = match screen_kind {
            LoginScreen::Guard | LoginScreen::Splash => {
                app.client.send(app.login.cancel_login());
                true
            }
            LoginScreen::ConnectionError => {
                // Retire only the exact current card after the actual Back
                // action was accepted. A stale/unadmitted card is not a
                // successful cancellation or reason to clear its error.
                let accepted=app.login.connection_error.clone().zip(app.login.connection_visit())
                    .is_some_and(|(err,visit)|crate::offline_ui::choose_connection(
                        app,&err,visit,crate::offline_ui::ConnectionChoice::Back));
                if !accepted {
                    bp.focus.pause_frame();
                    ctx.request_repaint();
                    return;
                }
                true
            }
            LoginScreen::Form if !app.saved.is_empty() => {
                if let Some(cmd) = app.login.back_to_saved() {
                    app.client.send(cmd);
                }
                true
            }
            LoginScreen::Form if app.login.submitted || matches!(app.login.qr,
                crate::login::LoginQr::Waiting | crate::login::LoginQr::Ready { .. } | crate::login::LoginQr::Unreadable) => {
                app.client.send(app.login.cancel_login());
                true
            }
            LoginScreen::Saved => {
                if app.login.bp_forget_confirm.take().is_some() {
                    nav_sound::play_with_policy(Cue::Back, nav_sounds);
                } else if app.login.offline_picker() {
                    nav_sound::play_with_policy(Cue::Back, nav_sounds);
                    let key = saved_anchor_key(&ctx);
                    let previous = ctx.data(|d| d.get_temp(key));
                    app.login.saved_focus = saved_anchor_owner(
                        app.saved.iter().map(|account| account.steam_id), bp.focus.current, true, previous,
                    );
                    app.login.toggle_offline();
                    app.state.last_error = None;
                    ctx.request_repaint();
                }
                bp.focus.pause_frame();
                ctx.request_repaint();
                return;
            }
            _ => false,
        };
        if leaving {
            nav_sound::play_with_policy(Cue::Back, nav_sounds);
            retire_login_ui(bp, app);
            bp.focus.pause_frame();
            ctx.request_repaint();
            return;
        }
    }
    if screen_kind == LoginScreen::Form && let Some(cmd) = app.login.request_qr(&phase, false) {
        send_interactive(app, cmd);
    }

    let mut dir: Option<Dir> = None;
    let mut press = false;
    let (mut x, mut y, mut lt, mut rt) = (false, false, false, false);
    let mut physical_enter = false;
    let mut osk_input = super::osk::OskInput::default();
    let was_osk_open = app.login.bp_osk_open;

    if app.login.bp_osk_open {
        for (p, from_keys) in presses {
            match p {
                Press::Move(_) => {
                    nav_sound::play_with_policy(Cue::FocusMove, nav_sounds);
                }
                Press::A | Press::X | Press::Y | Press::Start => {
                    nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
                }
                Press::B => {
                    nav_sound::play_with_policy(Cue::Back, nav_sounds);
                }
                Press::Lb | Press::Rb => {
                    nav_sound::play_with_policy(Cue::TabSwitch, nav_sounds);
                }
                _ => {}
            }
            osk_input.handle_press(p, from_keys);
        }
    } else {
        for (p, from_keys) in presses {
            match p {
                Press::Move(d) => dir = Some(d),
                Press::A
                    if from_keys
                        && ((screen_kind == LoginScreen::Form
                            && bp.focus.current == Some(form_password_id())
                            && !app.login.account.trim().is_empty()
                            && !app.login.password.is_empty())
                            || (screen_kind == LoginScreen::Guard
                                && bp.focus.current == Some(guard_code_id())
                                && app.login.code.trim().len() == 5)) =>
                {
                    nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
                    physical_enter = true;
                }
                Press::A => {
                    nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
                    press = true;
                }
                Press::ToggleOsk if (screen_kind == LoginScreen::Form && app.login.password_form_editable())
                    || (screen_kind == LoginScreen::Guard && guard_has_code) => {
                    nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
                    app.login.bp_osk_open = true;
                    bp.osk.reset_focus();
                }
                Press::X => {
                    nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
                    x = true;
                }
                Press::Y => {
                    nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
                    y = true;
                }
                Press::Lt => {
                    nav_sound::play_with_policy(Cue::TabSwitch, nav_sounds);
                    lt = true;
                }
                Press::Rt => {
                    nav_sound::play_with_policy(Cue::TabSwitch, nav_sounds);
                    rt = true;
                }
                _ => {}
            }
        }
    }

    let pointer_edge = ctx.input(|i| i.events.iter().any(|e| matches!(e,
        egui::Event::PointerButton { .. } | egui::Event::Touch { .. })));
    let opened_osk = !was_osk_open && app.login.bp_osk_open;
    physical_enter = login_enter_isolated(physical_enter, input_armed, field_retargeted,
        dir.is_some() || press || x || y || lt || rt || opened_osk || app.login.bp_osk_open,
        pointer_edge);
    if opened_osk {
        // Do not route the remaining same-batch A/Enter into the newly
        // opened keyboard. It belongs to the old form/field.
        dir = None; press = false; x = false; y = false; lt = false; rt = false;
        osk_input = Default::default();
    }
    // Guard resolves Enter after polling the Cancel button.
    if physical_enter && screen_kind == LoginScreen::Form {
        let busy = !app.login.password_form_editable();
        if let Some(cmd) = crate::login::apply_form_osk_key(&mut app.login, super::osk::Key::Go, busy) {
            send_interactive(app, cmd);
        } else if !app.login.bp_osk_open && app.login.osk_field == Some(LoginField::Password) {
            bp.focus.current = Some(form_password_id());
        }
    }

    // ---- Draw ----
    if steam_skin {
        sp_prim::sp_radial_backdrop(ui.painter(), screen, Color32::from_rgb(0x18, 0x22, 0x30), SpPalette::GREYNEUTRAL_2, (0.5, 0.25), false);
    } else {
        bp.paint_backdrop(ui, &t, screen);
    }

    let top_h = login_header_height(steam_skin, s);
    let hint_h = if steam_skin {
        super::steam_ui::chrome::reserved_footer_height(bp, ui, screen, s)
    } else {
        68.0 * s
    };
    let view = Rect::from_min_max(
        pos2(screen.left(), screen.top() + top_h),
        pos2(screen.right(), screen.bottom() - hint_h),
    );

    // Local cache/queue failures can exist without an actor error. Size
    // navigation and paint from exactly the same prioritized notice.
    let saved_reason = if screen_kind == LoginScreen::Saved {
        saved_picker_reason(app.login.recovery_notice, app.login.sign_in_notice)
    } else { None };
    let (saved_scale, compact) = saved_layout(view.width() - 2.0 * pad, view.height(), s, saved_reason.is_some());
    let splash_recovery = (screen_kind == LoginScreen::Splash).then(|| splash_scope(app));
    if !input_armed || app.login.bp_osk_open {
        bp.focus.pause_frame();
    } else {
        let saved = screen_kind == LoginScreen::Saved;
        let row = if saved {
            dir.zip(bp.focus.current).and_then(|(d, id)| saved_vertical_target(app, id, view.width() - 2.0 * pad, saved_scale, d))
        } else {
            None
        };
        if saved && (dir.is_some() || app.login.saved_focus.is_some()) {
            // Pressing A/X while a row changes must not sign in or remove a different owner.
            press = false;
            x = false;
        }
        if let Some(target) = row {
            bp.focus.current = Some(target);
            bp.focus.by_pointer = false;
            dir = None;
        }
        if matches!(screen_kind, LoginScreen::ConnectionError | LoginScreen::Splash) {
            let marker=recovery_paint_key(&ctx);
            let scope=if screen_kind == LoginScreen::Splash {
                splash_recovery
            } else {
                app.login.connection_visit().zip(app.login.connection_error.as_ref())
                    .map(|(visit,err)|(visit,crate::offline_ui::recovery_account(app,&err.account).map(|a|a.steam_id),err.offline_ready))
            };
            if let Some(scope)=scope.filter(|_|super::handoff::focused(&ctx) && ui.is_enabled() && ui.is_visible()) {
                let frame=ctx.cumulative_frame_nr();
                let witness=ctx.data_mut(|d|{
                    let witness=RecoveryPaint::observe(d.get_temp(marker),scope,frame);
                    d.insert_temp(marker,witness);witness
                });
                if !witness.armed(scope,frame) {
                    bp.focus.current=Some(if screen_kind == LoginScreen::Splash {
                        preferred_splash_id(scope)
                    } else {
                        preferred_recovery_id(scope)
                    });
                    bp.focus.by_pointer=false;
                    // The changed scope is presented before any A/release
                    // from the earlier sign-in or recovery frame can act.
                    dir=None;press=false;
                    ctx.request_repaint();
                } else if dir.is_some() {
                    press=false;
                }
            } else {
                dir=None;press=false;bp.focus.current=None;
                ctx.data_mut(|d|d.remove::<RecoveryPaint>(marker));
            }
        } else {
            clear_recovery_paint(&ctx);
        }
        bp.focus.begin(ui, dir, press);
        bp.focus.moved |= row.is_some();
        if bp.focus.moved {
            nav_sound::play_with_policy(Cue::FocusMove, nav_sounds);
        }
    }

    // AuroraDefault top bar only; SteamGameMode obeys `SteamHeaderGroup::Hidden` (`0px` top bar).
    if !steam_skin {
        let bar = Rect::from_min_size(screen.min, vec2(screen.width(), top_h));
        if header_bar(bp, ui, &t, s, bar, pad) {
            clear_saved_anchor(&ctx);
            nav_sound::play_with_policy(Cue::Back, nav_sounds);
            bp.leave(&ctx);
            ctx.request_repaint();
            return;
        }
    }

    let mut actions = Vec::new();
    let mut f = Frame {
        app,
        actions: &mut actions,
        t: t.clone(),
        s,
        view,
        pad,
        now,
        x,
        y,
        lt,
        rt,
        lb: false,
        rb: false,
        start: false,
        stick_scroll: 0.0,
    };

    let preferred = match screen_kind {
        LoginScreen::Language => draw_language(bp, ui, &mut f),
        LoginScreen::Guard => {
            if let Phase::Guard(guards) = &phase {
                if f.app.login.bp_osk_open {
                    let keyboard_top = screen.bottom() - osk::overlay_height(screen, s, &bp.osk);
                    f.view.max.y = f.view.bottom().min(keyboard_top);
                }
                draw_guard(bp, ui, &mut f, guards, physical_enter)
            } else {
                None
            }
        }
        LoginScreen::ConnectionError => draw_connection_error(bp, ui, &mut f),
        LoginScreen::Splash => splash_recovery.and_then(|scope| draw_splash(bp, ui, &mut f, scope)),
        LoginScreen::Saved => {
            f.s = saved_scale;
            draw_saved(bp, ui, &mut f, compact, press, saved_reason)
        }
        LoginScreen::Form => {
            // Measure the actual side-by-side form against its visible
            // height, including the docked keyboard when it owns input.
            // System bars, hints and the keyboard keep their original scale.
            if f.app.login.bp_osk_open {
                let keyboard_top = screen.bottom() - osk::overlay_height(screen, s, &bp.osk);
                f.view.max.y = f.view.bottom().min(keyboard_top);
            }
            draw_form(bp, ui, &mut f, &phase)
        }
    };

    if !f.app.login.bp_osk_open {
        let first: Vec<Id> = preferred.into_iter().collect();
        let fallback = if steam_skin {
            first.first().copied().unwrap_or_else(exit_bp_id)
        } else {
            exit_bp_id()
        };
        bp.focus.end(&first, fallback);
        if !steam_skin {
            bp.focus.paint_ring(ui, &t, s, 12.0 * s, view);
        }

        let hints = build_hints(screen_kind, &f, steam_skin);
        if steam_skin {
            super::steam_ui::chrome::draw_footer_items(bp, ui, s, screen, pad_mode, now, &hints);
        } else {
            let left_note = t!("Not affiliated with Valve.");
            bp.draw_hint_bar_items(ui, &t, s, screen, pad, pad_mode, now, left_note, &hints);
        }
    } else {
        let go_label = if screen_kind == LoginScreen::Form
            && f.app.login.osk_field == Some(LoginField::Password)
        {
            t!("Sign in")
        } else {
            t!("Continue")
        };
        bp.osk.hover_haptics = f.app.prefs.osk_touchpad_haptics;
        // Account text may use the normal policy; don't emit cues for secrets.
        let _ = nav_sound::set_input_policy(
            &ctx, nav_sounds.with_local_enabled(
                screen_kind == LoginScreen::Form && f.app.login.osk_field == Some(LoginField::Account),
            ),
        );
        let overlay_actions = osk::draw_overlay(&mut bp.osk, ui, &t, s, screen, now, go_label, osk_input);
        let isolated_submit = input_armed && overlay_actions.as_slice() == [osk::OverlayAction::Submit];
        for action in overlay_actions.into_iter().filter(|_| input_armed) {
            ctx.request_repaint();
            bp.osk.queue_function_key(action);
            let max_chars = (screen_kind == LoginScreen::Guard).then_some(5);
            let uppercase = screen_kind == LoginScreen::Guard;
            let copy_allowed = screen_kind == LoginScreen::Form
                && f.app.login.osk_field != Some(LoginField::Password);
            let outcome = {
                let target = match screen_kind {
                    LoginScreen::Guard => &mut f.app.login.code,
                    _ if f.app.login.osk_field == Some(LoginField::Password) => &mut f.app.login.password,
                    _ => &mut f.app.login.account,
                };
                let out = super::osk::apply_overlay_action(&mut bp.osk, target, action, max_chars, uppercase);
                if out.copy && copy_allowed {
                    ctx.copy_text(target.clone());
                }
                if out.cut && copy_allowed {
                    osk::delete_before_caret(&mut bp.osk, target, false);
                }
                out
            };
            if outcome.request_paste {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
            if outcome.tab_dir != 0 && screen_kind == LoginScreen::Form {
                if f.app.login.osk_field == Some(LoginField::Password) {
                    f.app.login.osk_field = Some(LoginField::Account);
                    bp.focus.current = Some(form_account_id());
                    bp.osk.sync_target(form_account_id(), &f.app.login.account);
                } else {
                    f.app.login.osk_field = Some(LoginField::Password);
                    bp.focus.current = Some(form_password_id());
                    bp.osk.sync_target(form_password_id(), &f.app.login.password);
                }
            }
            if outcome.submitted && isolated_submit && outcome.tab_dir == 0 && !outcome.hide {
                let busy = !f.app.login.password_form_editable();
                match screen_kind {
                    LoginScreen::Form => {
                        if let Some(cmd) = crate::login::apply_form_osk_key(&mut f.app.login, super::osk::Key::Go, busy) {
                            send_interactive(f.app, cmd);
                            f.app.login.bp_osk_open = false;
                        } else if f.app.login.osk_field == Some(LoginField::Password) {
                            bp.osk.sync_target(form_password_id(), &f.app.login.password);
                        }
                    }
                    LoginScreen::Guard => {
                        if let Some(cmd) = crate::login::apply_guard_osk_key(&mut f.app.login, super::osk::Key::Go) {
                            f.app.client.send(cmd);
                            f.app.login.bp_osk_open = false;
                        }
                    }
                    _ => {}
                }
            }
            if outcome.hide {
                f.app.login.bp_osk_open = false;
                bp.focus.current = Some(match screen_kind {
                    LoginScreen::Guard => guard_code_id(),
                    _ if f.app.login.osk_field == Some(LoginField::Password) => form_password_id(),
                    _ => form_account_id(),
                });
            }
            if !f.app.login.bp_osk_open {
                break;
            }
        }
    }

    // Battery-friendly repaint scheduling (never unconditional idle loop).
    if let Some(delay) = LoginMotion::current(ui).typing_delay(typing) {
        ctx.request_repaint_after(delay);
    }
    if let Some((_, _, expires)) = f.app.login.bp_forget_confirm {
        let wait = (expires - now).max(0.05);
        ctx.request_repaint_after(Duration::from_secs_f64(wait));
    }
    ctx.request_repaint_after(Duration::from_secs(
        bp.sys_status.secs_until_next_minute.clamp(1, 60),
    ));
}

fn header_bar(bp: &mut BigPicture, ui: &mut Ui, t: &Theme, s: f32, bar: Rect, pad: f32) -> bool {
    let p = ui.painter().clone();
    w::gradient(&p, bar, t.bg.gamma_multiply(0.92), t.bg.gamma_multiply(0.0), false);

    // Left: logo + brand.
    let logo_r = Rect::from_center_size(
        pos2(bar.left() + pad + 18.0 * s, bar.center().y),
        vec2(36.0 * s, 36.0 * s),
    );
    let mut logo_ui = ui.new_child(egui::UiBuilder::new().max_rect(logo_r));
    w::logo(&mut logo_ui, t, 36.0 * s);
    p.text(
        pos2(logo_r.right() + 12.0 * s, bar.center().y),
        Align2::LEFT_CENTER,
        i18n::BRAND,
        w::font_bold(24.0 * s),
        t.text,
    );

    // Right: Exit Big Picture button, clock, battery, controller icon.
    let mut rx = bar.right() - pad;
    let exit_label = format!("{}  {}", icons::DESKTOP, t!("Exit Big Picture"));
    let exit_font = w::font_semibold(17.0 * s);
    let exit_w = paint::text_width(&p, &exit_label, exit_font.clone()) + 34.0 * s;
    let exit_h = (44.0 * s).max(44.0);
    let exit_r = Rect::from_min_size(pos2(rx - exit_w, bar.center().y - exit_h / 2.0), vec2(exit_w, exit_h));
    let exit_hit = bp.focus.item(ui, exit_bp_id(), exit_r, bar, Place::Bar);
    let exit_shown = paint::grow(exit_r, 1.0 + 0.03 * exit_hit.glow);
    let exit_fill = w::mix(
        w::mix(t.raised, Color32::WHITE, 0.05),
        t.accent.gamma_multiply(0.32),
        exit_hit.glow,
    );
    p.rect_filled(exit_shown, paint::radius(exit_h / 2.0), exit_fill);
    p.rect_stroke(
        exit_shown,
        paint::radius(exit_h / 2.0),
        Stroke::new(1.0 * s, w::mix(t.border, t.accent, exit_hit.glow * 0.7)),
        StrokeKind::Inside,
    );
    p.text(exit_shown.center(), Align2::CENTER_CENTER, exit_label, exit_font, t.text);
    if exit_hit.focused {
        bp.focus.ring_around(exit_shown, exit_h / 2.0);
    }
    rx = exit_r.left() - 20.0 * s;

    if !bp.sys_status.clock.is_empty() {
        let cr = p.text(
            pos2(rx, bar.center().y),
            Align2::RIGHT_CENTER,
            &bp.sys_status.clock,
            w::font_semibold(19.0 * s),
            t.text,
        );
        rx = cr.left() - 16.0 * s;
    }

    let battery = bp.sys_status.battery_display(icons::LIGHTNING);
    if let Some(label) = battery {
        let pct = bp.sys_status.battery_percent;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let alert = bp.sys_status.battery_alert();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let alert = false;
        let color = if alert {
            t.danger
        } else if bp.sys_status.battery_charging {
            t.play
        } else if pct.is_some_and(|v| v <= 15) {
            t.danger
        } else if pct.is_some_and(|v| v <= 30) {
            t.away
        } else {
            t.text_dim
        };
        let br = p.text(
            pos2(rx, bar.center().y),
            Align2::RIGHT_CENTER,
            label,
            w::font_semibold(17.0 * s),
            color,
        );
        rx = br.left() - 14.0 * s;
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let width = bp.sys_status.paint_wifi(&p, pos2(rx, bar.center().y), s, t.text_dim);
        if width > 0.0 { rx -= width + 12.0 * s; }
    }
    if bp.pads > 0 {
        p.text(
            pos2(rx, bar.center().y),
            Align2::RIGHT_CENTER,
            icons::CONTROLLER,
            w::font(22.0 * s),
            t.text_dim,
        );
    }

    exit_hit.activated
}

fn build_hints(screen: LoginScreen, f: &Frame, steam_skin: bool) -> Vec<(Press, String)> {
    let mut hints = Vec::with_capacity(5);
    if steam_skin {
        hints.push((Press::Start, t!("Exit Big Picture").into()));
    }
    hints.push((Press::A, t!("Select").into()));
    match screen {
        LoginScreen::Saved => {
            if f.app.login.offline_picker() {
                hints.push((Press::B, t!("Back").into()));
            } else if f.app.login.bp_forget_confirm.is_some() {
                hints.push((Press::B, t!("Cancel").into()));
                hints.push((Press::X, t!("Remove from this PC").into()));
            } else if !f.app.saved.is_empty() {
                hints.push((Press::Y, t!("Start offline once").into()));
                hints.push((Press::X, t!("Remove").into()));
            }
        }
        LoginScreen::Guard | LoginScreen::Splash | LoginScreen::ConnectionError => {
            hints.push((Press::B, t!("Cancel").into()));
        }
        LoginScreen::Form if !f.app.saved.is_empty() => {
            hints.push((Press::B, t!("Back").into()));
        }
        LoginScreen::Form if f.app.login.submitted => {
            hints.push((Press::B, t!("Cancel").into()));
        }
        _ => {}
    }
    hints
}

fn pill_btn(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: Option<&str>,
    label: &str,
    kind: Kind,
) -> bool {
    if bp.is_steam_skin() {
        let idle = match kind {
            Kind::Play => zoo::ZooButtonState::PrimaryGreen,
            Kind::Primary => zoo::ZooButtonState::PrimaryBlue,
            Kind::Muted => zoo::ZooButtonState::MutedSecondary,
            Kind::Secondary | Kind::Danger => zoo::ZooButtonState::Idle,
        };
        let hit = zoo::zoo_focus_button(
            ui,
            &mut bp.focus,
            id,
            rect,
            f.view,
            icon,
            label,
            idle,
            matches!(kind, Kind::Danger),
            true,
            f.s,
        );
        if hit.activated {
            nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
        }
        return hit.activated;
    }
    let hit = bp.focus.item(ui, id, rect, f.view, Place::Page);
    let shown = paint::pill(ui, &f.t, rect, icon, label, kind, &hit, f.s, None);
    if hit.focused {
        bp.focus.ring_around(shown, shown.height() / 2.0);
    }
    if hit.activated {
        nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
    }
    hit.activated
}

fn compact_btn(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: Option<&str>,
    label: &str,
    active: bool,
) -> bool {
    if bp.is_steam_skin() {
        let idle = if active {
            zoo::ZooButtonState::PrimaryBlue
        } else {
            zoo::ZooButtonState::Idle
        };
        let hit = zoo::zoo_focus_button(ui, &mut bp.focus, id, rect, f.view, icon, label, idle, false, true, f.s);
        if hit.activated {
            nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
        }
        return hit.activated;
    }
    let s = f.s;
    let p = ui.painter();
    let hit = bp.focus.item(ui, id, rect, f.view, Place::Page);
    let shown = paint::grow(rect, 1.0 + 0.03 * hit.glow);
    let r = shown.height() / 2.0;
    let base = if active { f.t.accent.gamma_multiply(0.28) } else { f.t.raised };
    let fill = w::mix(base, f.t.accent.gamma_multiply(0.42), hit.glow);
    p.rect_filled(shown, paint::radius(r), fill);
    p.rect_stroke(
        shown,
        paint::radius(r),
        Stroke::new(1.2 * s, if active { f.t.accent } else { w::mix(f.t.border, f.t.accent, hit.glow) }),
        StrokeKind::Inside,
    );
    let text = match icon {
        Some(i) if !label.is_empty() => format!("{i}  {label}"),
        Some(i) => i.to_string(),
        None => label.to_string(),
    };
    let font = w::font_semibold(17.0 * s);
    paint::line(p, shown.center(), Align2::CENTER_CENTER, &text, font, f.t.text, (shown.width() - 20.0 * s).max(20.0));
    if hit.focused {
        bp.focus.ring_around(shown, r);
    }
    if hit.activated {
        nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
    }
    hit.activated
}

#[allow(clippy::too_many_arguments)]
fn text_box(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    value: &str,
    placeholder: &str,
    masked: bool,
    active: bool,
    caret: usize,
    selected_all: bool,
) -> (bool, bool) {
    let s = f.s;
    let p = ui.painter();
    let hit = bp.focus.item(ui, id, rect, f.view, Place::Page);
    let caret_time = LoginMotion::current(ui).in_rect(ui, rect).caret_time(f.now);
    let shown_val: std::borrow::Cow<'_, str> = if masked {
        std::borrow::Cow::Owned("•".repeat(value.chars().count()))
    } else {
        std::borrow::Cow::Borrowed(value)
    };
    if bp.is_steam_skin() {
        if hit.focused {
            bp.focus.hide_ring();
        }
        let white_fill = hit.focused || active;
        zoo::paint_zoo_text_input(p, rect, "", "", white_fill, s);
        let inner = rect.shrink2(vec2(zoo::TEXT_INPUT_PAD_X_CSS * s, zoo::TEXT_INPUT_PAD_Y_CSS * s));
        let mut ft = f.t.clone();
        ft.text = if white_fill { zoo::TEXT_INPUT_FOCUSED_INK } else { SpPalette::FIELD_LABEL };
        ft.text_faint = if white_fill { SpPalette::GREYNEUTRAL_10 } else { zoo::TEXT_INPUT_PLACEHOLDER_INK };
        ft.accent = SpPalette::BLUE_8;
        super::osk::paint_single_line_field(p, inner, &shown_val, placeholder, w::font_semibold(20.0 * s), &ft, caret_time, active, caret, selected_all);
        return (hit.activated, hit.focused);
    }
    let r = 12.0 * s;
    let fill = w::mix(f.t.surface, f.t.raised, 0.4 + 0.4 * hit.glow);
    p.rect_filled(rect, paint::radius(r), fill);
    let border_col = if active {
        f.t.accent
    } else {
        w::mix(f.t.border, f.t.accent, hit.glow * 0.8)
    };
    p.rect_stroke(rect, paint::radius(r), Stroke::new(if active { 2.0 * s } else { 1.2 * s }, border_col), StrokeKind::Inside);

    let inner = rect.shrink2(vec2(18.0 * s, 10.0 * s));
    super::osk::paint_single_line_field(p, inner, &shown_val, placeholder, w::font_semibold(21.0 * s), &f.t, caret_time, active, caret, selected_all);
    if hit.focused {
        bp.focus.ring_around(rect, r);
    }
    (hit.activated, hit.focused)
}

// ---------- 1. Language picker ----------

fn draw_language(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) -> Option<Id> {
    let Some(mut pick) = f.app.ask_language else { return None };
    let s = f.s;
    let p = ui.painter();
    let card_w = (f.view.width() - 2.0 * f.pad).min(560.0 * s);
    let left = f.view.center().x - card_w * 0.5;
    let langs = i18n::Lang::ALL;
    let chip_h = (56.0 * s).max(42.0);
    let gap = 12.0 * s;
    let go_h = (58.0 * s).max(42.0);
    let total_h = 90.0 * s + langs.len() as f32 * (chip_h + gap) + 18.0 * s + go_h;
    let mut y = (f.view.center().y - total_h * 0.5).max(f.view.top() + 12.0 * s);

    let steam_skin = bp.is_steam_skin();
    let ink = LoginInk::new(steam_skin, &f.t);
    paint::line(
        p,
        pos2(f.view.center().x, y),
        Align2::CENTER_TOP,
        &t!("Welcome to {brand}", brand = i18n::BRAND),
        w::font_bold(34.0 * s),
        ink.text,
        card_w,
    );
    y += 46.0 * s;
    paint::line(
        p,
        pos2(f.view.center().x, y),
        Align2::CENTER_TOP,
        t!("Choose your language. You can change it later in Settings."),
        w::font(19.0 * s),
        ink.dim,
        card_w,
    );
    y += 44.0 * s;

    let mut preferred = None;
    for (i, lang) in langs.iter().enumerate() {
        let on = pick == *lang;
        let id = lang_chip_id(i);
        if on {
            preferred = Some(id);
        }
        let r = Rect::from_min_size(pos2(left, y), vec2(card_w, chip_h));
        let hit = bp.focus.item(ui, id, r, f.view, Place::Page);
        if steam_skin {
            if hit.focused {
                bp.focus.hide_ring();
            }
            let p = ui.painter();
            zoo::paint_context_menu_row(p, r, lang.native_name(), hit.focused, true, false, s);
            if on && !hit.focused {
                p.rect_filled(
                    Rect::from_min_size(r.min, vec2((3.0 * s).max(2.0), r.height())),
                    egui::CornerRadius::ZERO,
                    SpPalette::BLUE_8,
                );
            }
            p.line_segment(
                [pos2(r.left(), r.bottom()), pos2(r.right(), r.bottom())],
                Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
            );
            if on {
                p.text(
                    pos2(r.right() - 20.0 * s, r.center().y),
                    Align2::RIGHT_CENTER,
                    icons::CHECK,
                    w::font_bold(18.0 * s),
                    if hit.focused { zoo::CONTEXT_MENU_FOCUSED_INK } else { SpPalette::BLUE_8 },
                );
            }
        } else {
            let shown = paint::grow(r, 1.0 + 0.025 * hit.glow);
            let fill = if on {
                w::mix(f.t.accent.gamma_multiply(0.24), f.t.accent.gamma_multiply(0.38), hit.glow)
            } else {
                w::mix(f.t.raised, f.t.surface_hover, hit.glow)
            };
            ui.painter().rect_filled(shown, paint::radius(14.0 * s), fill);
            ui.painter().rect_stroke(
                shown,
                paint::radius(14.0 * s),
                Stroke::new(if on { 2.0 * s } else { 1.0 * s }, if on { f.t.accent } else { f.t.border }),
                StrokeKind::Inside,
            );
            ui.painter().text(
                pos2(shown.left() + 24.0 * s, shown.center().y),
                Align2::LEFT_CENTER,
                lang.native_name(),
                w::font_semibold(21.0 * s),
                f.t.text,
            );
            if on {
                ui.painter().text(
                    pos2(shown.right() - 22.0 * s, shown.center().y),
                    Align2::RIGHT_CENTER,
                    icons::CHECK,
                    w::font_bold(20.0 * s),
                    f.t.accent,
                );
            }
            if hit.focused {
                bp.focus.ring_around(shown, 14.0 * s);
            }
        }
        if hit.activated {
            nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
            pick = *lang;
            i18n::set_language(*lang);
        }
        y += chip_h + gap;
    }

    f.app.ask_language = Some(pick);
    y += 14.0 * s;
    let go_w = paint::pill_width(ui, true, t!("Continue"), s).max(240.0 * s);
    let go_r = Rect::from_min_size(pos2(f.view.center().x - go_w * 0.5, y), vec2(go_w, go_h));
    if pill_btn(bp, ui, f, lang_continue_id(), go_r, Some(icons::ARROW_RIGHT), t!("Continue"), Kind::Primary) {
        i18n::set_language(pick);
        f.app.prefs.language = Some(pick.code().to_string());
        f.app.prefs.language_asked = true;
        f.app.ask_language = None;
    }

    preferred.or(Some(lang_continue_id()))
}

// ---------- 2. Steam Guard ----------

// Keep the actions above the hint strip or keyboard. Drop decorative space
// before reducing text. Both confirmation and code may be offered at once.
fn guard_layout(width: f32, height: f32, requested: f32, confirm: bool, code: bool, error: bool, keyboard: bool) -> (bool, f32) {
    let normal = 36.0 + 56.0 + 48.0 + if confirm { 84.0 } else { 0.0 }
        + if code { 28.0 + 70.0 + 10.0 + if error { 72.0 } else { 0.0 } } else { 12.0 }
        + 54.0 + 12.0;
    let compact = keyboard || height < normal * requested;
    let needed = if compact {
        10.0 + 38.0 + if confirm { 60.0 } else { 0.0 }
            + if code { 28.0 + 58.0 + 10.0 + if error { 72.0 } else { 0.0 } } else { 12.0 }
            + 54.0 + 12.0
    } else {
        normal
    };
    (compact, requested.min(width.max(1.0) / 400.0).min(height.max(1.0) / needed))
}

#[cfg(test)]
#[test]
fn guard_actions_fit_above_keyboard_and_short_window_footer() {
    for (height, keyboard) in [(364.0, false), (210.0, true), (480.0, false)] {
        let (compact, s) = guard_layout(772.0, height, 1.35, true, true, true, keyboard);
        assert!(compact);
        assert!((10.0 + 38.0 + 60.0 + 28.0 + 58.0 + 10.0 + 26.0 + 54.0) * s < height);
    }
    assert_eq!(guard_layout(1184.0, 648.0, 1.0, true, true, true, false), (false, 1.0));
}

fn paint_login_wait_indicator(ui: &mut Ui, p: &egui::Painter, rect: Rect, s: f32, accent: Color32) {
    if LoginMotion::current(ui).in_rect(ui, rect).animate {
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.add(egui::Spinner::new().size(20.0 * s).color(accent));
        });
    } else {
        p.text(rect.center(), Align2::CENTER_CENTER, icons::CLOCK, w::font(20.0 * s), accent);
    }
}

fn draw_guard(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, guards: &[Guard], enter: bool) -> Option<Id> {
    let p = ui.painter().clone();
    let code = guards.iter().find(|g| g.needs_code());
    let confirm = guards.iter().find(|g| matches!(g, Guard::DeviceConfirmation | Guard::EmailConfirmation));
    let osk_open = code.is_some() && f.app.login.bp_osk_open;

    let (compact, s) = guard_layout(f.view.width() - 2.0 * f.pad, f.view.height(), f.s,
        confirm.is_some(), code.is_some(), f.app.state.guard_error.is_some(), osk_open);
    f.s = s;
    let col_w = (f.view.width() - 2.0 * f.pad).min(if compact { 820.0 * s } else { 640.0 * s });
    let left = f.view.center().x - col_w * 0.5;
    let mut y = f.view.top() + if compact { 10.0 * s } else { 36.0 * s };

    let steam_skin = bp.is_steam_skin();
    let ink = LoginInk::new(steam_skin, &f.t);
    if !compact {
        p.text(pos2(f.view.center().x, y), Align2::CENTER_TOP, icons::SHIELD, w::font(48.0 * s), ink.accent);
        y += 56.0 * s;
    }
    paint::line(
        &p,
        pos2(f.view.center().x, y),
        Align2::CENTER_TOP,
        t!("Steam Guard"),
        w::font_bold(if compact { 28.0 * s } else { 34.0 * s }),
        ink.text,
        col_w,
    );
    y += if compact { 38.0 * s } else { 48.0 * s };

    if let Some(c) = confirm {
        let card_h = if compact { 50.0 * s } else { 66.0 * s };
        let card = Rect::from_min_size(pos2(left, y), vec2(col_w, card_h));
        if steam_skin {
            zoo::paint_field_card(&p, card, false, s);
            p.rect_filled(
                Rect::from_min_size(card.min, vec2((3.0 * s).max(2.0), card.height())),
                egui::CornerRadius::ZERO,
                SpPalette::BLUE_8,
            );
        } else {
            p.rect_filled(card, paint::radius(14.0 * s), f.t.raised);
            p.rect_stroke(card, paint::radius(14.0 * s), Stroke::new(1.0 * s, f.t.border), StrokeKind::Inside);
        }
        let spin_r = Rect::from_center_size(pos2(card.left() + 28.0 * s, card.center().y), vec2(22.0 * s, 22.0 * s));
        paint_login_wait_indicator(ui, &p, spin_r, s, ink.accent);
        let msg = match c {
            Guard::DeviceConfirmation => t!("Approve this sign-in in the Steam Mobile App."),
            _ => t!("Open the confirmation link Steam emailed you."),
        };
        paint::line(&p, pos2(spin_r.right() + 14.0 * s, card.center().y), Align2::LEFT_CENTER, msg, w::font(18.0 * s), ink.text, col_w - 72.0 * s);
        y += card_h + if compact { 10.0 * s } else { 18.0 * s };
    }

    if let Some(c) = code {
        let hint = match c {
            Guard::EmailCode { hint } if !hint.is_empty() => t!("Enter the code Steam emailed to {email}", email = hint),
            Guard::EmailCode { .. } => t!("Enter the code Steam emailed you").to_string(),
            _ => t!("Enter the code from the Steam Mobile App").to_string(),
        };
        let prompt = if confirm.is_some() { t!("Or type a code instead:").to_string() } else { hint };
        paint::line(&p, pos2(f.view.center().x, y), Align2::CENTER_TOP, &prompt, w::font(18.0 * s), ink.dim, col_w);
        y += 28.0 * s;

        let box_w = col_w.min(360.0 * s);
        let box_h = if compact { 58.0 * s } else { 70.0 * s };
        let code_r = Rect::from_min_size(pos2(f.view.center().x - box_w * 0.5, y), vec2(box_w, box_h));
        let hit = bp.focus.item(ui, guard_code_id(), code_r, f.view, Place::Page);
        let steam_white_code = steam_skin && (hit.focused || osk_open);
        if steam_skin {
            if hit.focused {
                bp.focus.hide_ring();
            }
            zoo::paint_zoo_text_input(&p, code_r, "", "", steam_white_code, s);
        } else {
            p.rect_filled(code_r, paint::radius(14.0 * s), w::mix(f.t.surface, f.t.raised, 0.5 + 0.4 * hit.glow));
            p.rect_stroke(
                code_r,
                paint::radius(14.0 * s),
                Stroke::new(if osk_open || hit.focused { 2.0 * s } else { 1.2 * s }, if osk_open { f.t.accent } else { w::mix(f.t.border, f.t.accent, hit.glow) }),
                StrokeKind::Inside,
            );
        }
        // 5-slot display.
        let entered = f.app.login.code.chars().take(5).count();
        let editing = osk_open || hit.focused;
        let slot_w = (box_w - 32.0 * s) / 5.0;
        let slot_start = code_r.left() + 16.0 * s;
        let dot_ink = if steam_white_code { zoo::TEXT_INPUT_FOCUSED_INK } else { ink.text };
        let line_ink = if steam_white_code { SpPalette::GREYNEUTRAL_10 } else { ink.faint };
        for idx in 0..5 {
            let sx = slot_start + (idx as f32 + 0.5) * slot_w;
            let sy = code_r.center().y;
            if idx < entered {
                if editing && bp.osk.selected_all {
                    let selected = Rect::from_center_size(pos2(sx, sy), vec2(slot_w, box_h - 12.0 * s));
                    p.rect_filled(selected, 3.0, ink.accent.gamma_multiply(0.30));
                }
                p.text(pos2(sx, sy), Align2::CENTER_CENTER, "•", w::font_bold(30.0 * s), dot_ink);
            } else {
                let underline = Rect::from_center_size(pos2(sx, sy + 14.0 * s), vec2(slot_w * 0.55, 2.5 * s));
                p.rect_filled(underline, paint::radius(1.0), line_ink);
            }
        }
        if LoginMotion::current(ui).in_rect(ui, code_r)
            .guard_caret(f.now, editing, bp.osk.selected_all) {
            let x = slot_start + bp.osk.caret.min(entered) as f32 * slot_w;
            p.vline(x, (code_r.top() + 12.0 * s)..=(code_r.bottom() - 12.0 * s), Stroke::new(2.0 * s, ink.accent));
        }
        if !steam_skin && hit.focused {
            bp.focus.ring_around(code_r, 14.0 * s);
        }
        if hit.activated || (!osk_open && hit.focused && f.x) {
            f.app.login.bp_osk_open = !f.app.login.bp_osk_open;
            if f.app.login.bp_osk_open {
                bp.osk.reset_focus();
            }
        }
        y += box_h + 10.0 * s;

        if let Some(e) = &f.app.state.guard_error {
            let (message, galley, height) = login_error_galley(&p, e, col_w, s, ink.danger);
            paint::line_galley(&p.with_clip_rect(f.view), pos2(f.view.center().x, y),
                Align2::CENTER_TOP, &message, galley, ink.danger);
            y += height;
        }

        let ready = f.app.login.code.trim().len() == 5;
        let avail_btn_h = (f.view.bottom() - y).max(24.0);
        let btn_h = (if osk_open { 46.0 * s } else { 54.0 * s }).max(42.0_f32.min(avail_btn_h));
        let go_w = paint::pill_width(ui, false, t!("Continue"), s).max(170.0 * s);
        let cancel_w = paint::pill_width(ui, false, t!("Cancel"), s).max(150.0 * s);
        let gap = 16.0 * s;
        let row_w = go_w + cancel_w + gap;
        let bx = f.view.center().x - row_w * 0.5;
        let go_r = Rect::from_min_size(pos2(bx, y), vec2(go_w, btn_h));
        let cancel_r = Rect::from_min_size(pos2(bx + go_w + gap, y), vec2(cancel_w, btn_h));
        let go = pill_btn(bp, ui, f, guard_go_id(), go_r, None, t!("Continue"), if ready { Kind::Primary } else { Kind::Muted });
        let cancel = pill_btn(bp, ui, f, guard_cancel_id(), cancel_r, None, t!("Cancel"), Kind::Secondary);
        if let Some(cmd) = crate::login::guard_choice(&mut f.app.login, ready && (go || enter), cancel) {
            f.app.login.bp_osk_open = false;
            if matches!(cmd, client::Command::CancelLogin) {
                retire_login_ui(bp, f.app);
            }
            f.app.client.send(cmd);
            ui.ctx().request_repaint();
        }
        Some(guard_code_id())
    } else {
        y += 12.0 * s;
        let cancel_w = paint::pill_width(ui, false, t!("Cancel"), s).max(180.0 * s);
        let cancel_h = (54.0 * s).max(42.0);
        let cancel_r = Rect::from_min_size(pos2(f.view.center().x - cancel_w * 0.5, y), vec2(cancel_w, cancel_h));
        if pill_btn(bp, ui, f, guard_cancel_id(), cancel_r, None, t!("Cancel"), Kind::Secondary) {
            retire_login_ui(bp, f.app);
            f.app.client.send(f.app.login.cancel_login());
            ui.ctx().request_repaint();
        }
        Some(guard_cancel_id())
    }
}

// ---------- 3. Connection error ----------

// Keep the locally sanitized primary diagnostic legible, including
// ordinary translated multiline errors. Pathologically large diagnostic
// payloads must not make Retry/Back unreadably tiny.
fn recovery_reason(sanitized:&str)->String {
    const MAX_CHARS:usize=480;
    if let Some((end,_))=sanitized.char_indices().nth(MAX_CHARS) {
        format!("{}…",&sanitized[..end])
    }else{sanitized.to_owned()}
}

struct RecoveryControls {
    top: f32,
    buttons: Vec<Rect>,
    button_text: Vec<std::sync::Arc<egui::Galley>>,
    notice: Rect,
    copy: RecoveryCopy,
}

impl RecoveryControls {
    fn scroll_limit(&self, view: Rect) -> f32 {
        (self.notice.bottom() - view.bottom()).max(0.0)
    }
}

struct RecoveryCopy {
    galleys: Vec<std::sync::Arc<egui::Galley>>,
    tops: [f32; 4],
    header: f32,
    notice: f32,
}

fn wrapped_login_text(
    p: &egui::Painter, label: &str, font: egui::FontId, color: Color32, width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, color, width.max(1.0));
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

fn recovery_copy(
    p: &egui::Painter, s: f32, ts: f32, width: f32, labels: [&str; 4],
    notice: &str, offline_ready: bool, steam_skin: bool, ink: &LoginInk,
) -> RecoveryCopy {
    let fonts = [w::font_bold(30.0 * ts), w::font(18.0 * ts), w::font(15.0 * ts), w::font_semibold(20.0 * ts)];
    let colors = [ink.text, ink.dim, ink.faint, ink.text];
    let mut tops = [0.0; 4];
    let min_tops = [50.0, 90.0, 136.0, 161.0];
    let mut bottom = 0.0_f32;
    let galleys = labels.into_iter().zip(fonts).zip(colors).enumerate().map(|(i, ((label, font), color))| {
        let galley = wrapped_login_text(p, label, font, color, width);
        let top = (min_tops[i] * s).max(bottom + 3.0 * s);
        tops[i] = top;
        bottom = top + galley.size().y;
        galley
    }).collect();
    let notice_w = if offline_ready {
        if steam_skin { width - (zoo::TOGGLE_WIDTH_CSS + 3.0 * zoo::CARD_PAD_CSS) * s } else { width - 68.0 * s }
    } else { width };
    let notice_g = wrapped_login_text(p, notice, w::font(if steam_skin && offline_ready { 16.0 * ts } else { 17.0 * ts }), ink.faint, notice_w);
    RecoveryCopy { galleys, tops, header: (198.0 * s).max(bottom + 10.0 * s),
        notice: (78.0 * s).max(notice_g.size().y + 12.0 * s).max(44.0) }
}

fn recovery_controls_for_copy(
    p: &egui::Painter, view: Rect, width: f32, s: f32, text_factor: f32, actions: &[String],
    labels: [&str; 4], notice: &str, offline_ready: bool, steam_skin: bool, ink: &LoginInk,
) -> RecoveryControls {
    let ts = s * text_factor;
    let col = width.min(980.0 * s).max(1.0);
    let copy = recovery_copy(p, s, ts, col, labels, notice, offline_ready, steam_skin, ink);
    let font = w::font_semibold(17.0 * ts);
    let pad = 15.0 * s;
    let gap = 12.0 * s;
    let natural: Vec<_> = actions.iter().map(|label| {
        (p.layout_no_wrap(label.clone(), font.clone(), Color32::PLACEHOLDER).size().x + 2.0 * pad).max(44.0)
    }).collect();
    let total = natural.iter().sum::<f32>() + gap * actions.len().saturating_sub(1) as f32;
    let stacked = total > col;
    let group = if stacked { natural.iter().copied().fold(320.0 * s, f32::max).min(col) } else { total };
    let widths = natural.into_iter().map(|width| if stacked { group } else { width }).collect::<Vec<_>>();
    let button_text: Vec<_> = actions.iter().zip(&widths).map(|(label, width)| {
        wrapped_login_text(p, label, font.clone(), Color32::PLACEHOLDER, width - 2.0 * pad)
    }).collect();
    let heights: Vec<_> = button_text.iter().map(|g| (g.size().y + 16.0 * s).max(56.0 * s).max(44.0)).collect();
    let action_h = if stacked {
        heights.iter().sum::<f32>() + gap * actions.len().saturating_sub(1) as f32
    } else { heights.iter().copied().fold(0.0_f32, f32::max) };
    let total_h = copy.header + action_h + gap + copy.notice + gap;
    let top = view.top() + ((view.height() - total_h) * 0.5).max(gap);
    let mut x = view.center().x - group * 0.5;
    let mut y = top + copy.header;
    let buttons = widths.into_iter().zip(heights).map(|(width, height)| {
        let height = if stacked { height } else { action_h };
        let rect = Rect::from_min_size(pos2(x, y), vec2(width, height));
        if stacked { y += height + gap } else { x += width + gap }
        rect
    }).collect();
    let notice = Rect::from_min_size(
        pos2(view.center().x - col * 0.5, top + copy.header + action_h + gap),
        vec2(col, copy.notice),
    );
    RecoveryControls { top, buttons, button_text, notice, copy }
}

/// One viewport-layer input route. Run before registering descendant clicks so
/// the scroll gesture's own hit does not replace the narrower click widgets.
fn login_scroll_delta(ui: &Ui, id: Id, clip: Rect, enabled: bool) -> (f32, bool) {
    if !enabled || !clip.is_positive() || !recovery_layer_can_act(ui)
        || !super::handoff::focused(ui.ctx()) || ui.ctx().will_discard() || ui.ctx().current_pass_index() != 0
    { return (0.0, false); }
    let drag = ui.interact(clip, id, egui::Sense::drag());
    let wheel = ui.input(|i| {
        if i.pointer.hover_pos().is_some_and(|p| clip.contains(p)) { i.smooth_scroll_delta.y } else { 0.0 }
    });
    let delta = wheel + if drag.dragged() { drag.drag_delta().y } else { 0.0 };
    (if delta.is_finite() { delta } else { 0.0 }, wheel.abs() > 0.0 || drag.dragged() || drag.drag_stopped())
}

fn recovery_reveal(offset: f32, limit: f32, clip: Rect, row: Rect) -> f32 {
    if row.top() - offset < clip.top() {
        (row.top() - clip.top()).clamp(0.0, limit)
    } else if row.bottom() - offset > clip.bottom() {
        (row.bottom() - clip.bottom()).clamp(0.0, limit)
    } else { offset }
}

#[derive(Clone, Copy, Debug, Default)]
struct RecoveryScroll {
    offset: f32,
    focus: Option<(Id, Rect)>,
}

impl RecoveryScroll {
    fn update(
        &mut self, clip: Rect, limit: f32, scroll: f32, scrolling: bool,
        focus: Option<(Id, Rect)>, moved: bool, by_pointer: bool,
    ) -> f32 {
        self.offset = (self.offset.clamp(0.0, limit) - scroll).clamp(0.0, limit);
        // Entry and reflow can assign a focus target without a directional
        // move. Reveal that painted row once, but don't undo manual scrolling
        // over a stable controller focus or chase a pointer hover.
        if !scrolling && (moved || (!by_pointer && self.focus != focus)) {
            if let Some((_, row)) = focus {
                self.offset = recovery_reveal(self.offset, limit, clip, row);
            }
        }
        self.focus = focus;
        self.offset
    }
}

fn paint_recovery_action(
    ui: &Ui, t: &Theme, p: &egui::Painter, rect: Rect, hit: &super::focus::Hit,
    galley: std::sync::Arc<egui::Galley>, steam: bool, kind: Kind, enabled: bool, s: f32,
) {
    let primary = matches!(kind, Kind::Primary);
    let color = if steam {
        let state = if !enabled { zoo::ZooButtonState::Disabled }
            else if hit.focused { zoo::ZooButtonState::Focused }
            else if primary { zoo::ZooButtonState::PrimaryBlue } else { zoo::ZooButtonState::Idle };
        zoo::paint_zoo_button(p, rect, "", state, s);
        if !enabled { SpPalette::FIELD_LABEL } else if hit.focused { SpPalette::GREYNEUTRAL_2 } else { SpPalette::HIGH_EMPHASIS }
    } else {
        let kind = if enabled { kind } else { Kind::Muted };
        paint::pill(ui, t, rect, None, "", kind, hit, s, None);
        if !enabled { t.text_faint } else if primary { t.on_accent } else { t.text }
    };
    p.galley(rect.center() - galley.size() * 0.5, galley, color);
}

fn draw_connection_error(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) -> Option<Id> {
    use crate::offline_ui::ConnectionChoice as Choice;
    let err = f.app.login.connection_error.clone()?;
    let visit = f.app.login.connection_visit()?;
    let who = crate::offline_ui::recovery_account(f.app, &err.account);
    let scope = (visit, who.map(|account| account.steam_id), err.offline_ready);
    let can_retry = who.is_some();
    let retry = if err.offline_ready { Kind::Secondary } else { Kind::Primary };
    let mut buttons = vec![
        (err_retry_id(), Some(icons::REFRESH), t!("Retry connection"), retry, Choice::Retry),
    ];
    if err.offline_ready {
        buttons.push((err_offline_id(), Some(icons::PLUGS), t!("Start in offline mode"), Kind::Primary, Choice::Offline));
    }
    buttons.push((err_cancel_id(), None, t!("Cancel"), Kind::Secondary, Choice::Back));

    let action_copy: Vec<_> = buttons.iter().map(|(_, icon, label, _, _)| {
        icon.map_or_else(|| label.to_string(), |icon| format!("{icon}  {label}"))
    }).collect();
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let prior_clip = ui.clip_rect();
    let clip = prior_clip.intersect(f.view);
    let p = ui.painter().with_clip_rect(clip);
    let steam_skin = bp.is_steam_skin();
    let ink = LoginInk::new(steam_skin, &f.t);
    let subtitle = crate::offline_ui::connection_recovery_label(&f.app.login, can_retry);
    // No private actor diagnostic or stale account name on this surface.
    let name = who.map_or("", |a| if a.persona_name.is_empty() {
        a.account_name.as_str()
    } else { a.persona_name.as_str() });
    let labels=[t!("Connection error"),subtitle,"",name];
    let notice_label=if err.offline_ready {
        t!("Next time, start in offline mode by itself when Steam can't be reached")
    } else if matches!(f.app.login.recovery_notice,Some(crate::login::RecoveryNotice::CacheUnavailable|crate::login::RecoveryNotice::AccountChanged)) {
        f.app.login.recovery_notice.map(crate::login::RecoveryNotice::label).unwrap_or(t!("Unavailable"))
    } else {t!("Offline mode needs one online sign-in on this PC first.")};
    let s = f.s.max(0.01);
    let factor = settings_paint::text_scale_factor(settings_paint::native_text_scale_pct(ui.ctx()));
    let ts = s * factor;
    let layout = recovery_controls_for_copy(&p, f.view, width, s, factor, &action_copy, labels, notice_label, err.offline_ready, steam_skin, &ink);
    let key = Id::new(("bp-login-recovery-scroll", ui.ctx().viewport_id()));
    let state_key = (scope, s.to_bits(), factor.to_bits(), clip);
    let limit = layout.scroll_limit(clip);
    let mut position = ui.ctx().data(|d| d.get_temp::<((RecoveryScope, u32, u32, Rect), RecoveryScroll)>(key))
        .filter(|(stamp, _)| *stamp == state_key).map_or_else(RecoveryScroll::default, |(_, position)| position);
    let (scroll, scrolling) = login_scroll_delta(ui, key.with((scope, factor.to_bits())), clip, limit > 0.0);
    let focused = bp.focus.current.and_then(|current| {
        buttons.iter().zip(&layout.buttons).find_map(|((id, _, _, _, action), rect)| {
            (Some(current) == recovery_button_id(scope, *id, *action == Choice::Back)).then_some((current, *rect))
        }).or_else(|| {
            (err.offline_ready && Some(current) == recovery_button_id(scope, err_auto_id(), false))
                .then_some((current, layout.notice))
        })
    });
    let offset = position.update(clip, limit, scroll, scrolling, focused, bp.focus.moved, bp.focus.by_pointer);
    ui.ctx().data_mut(|d| d.insert_temp(key, (state_key, position)));
    let shift = vec2(0.0, -offset);
    let col_w = layout.notice.width();
    let cx = f.view.center().x;
    p.text(pos2(cx, layout.top - offset), Align2::CENTER_TOP, icons::PLUGS, w::font(40.0 * s), ink.away);
    for (((label, top), galley), color) in labels.into_iter().zip(layout.copy.tops).zip(layout.copy.galleys)
        .zip([ink.text, ink.dim, ink.faint, ink.text])
    {
        paint::line_galley(&p, pos2(cx, layout.top + top - offset), Align2::CENTER_TOP, label, galley, color);
    }

    let mut rows = [None; 4];
    for (slot, rect) in rows[..3].iter_mut().zip(layout.buttons.iter().copied()) {
        *slot = Some(rect.translate(shift));
    }
    let notice = layout.notice.translate(shift);
    rows[3] = err.offline_ready.then_some(notice);
    let layout_armed = recovery_layout_armed(ui, LoginScreen::ConnectionError, scope, ts, clip, rows);
    let armed = !scrolling && layout_armed && recovery_actions_armed(ui, bp, scope);
    ui.set_clip_rect(clip);

    let mut actions = crate::offline_ui::ConnectionActions::default();
    for (((id, _, _, kind, action), rect), galley) in buttons.into_iter().zip(layout.buttons).zip(layout.button_text) {
        let rect = rect.translate(shift);
        let action_id = recovery_button_id(scope, id, action == Choice::Back);
        let hit = action_id.map_or_else(|| super::focus::Hit { focused: false, activated: false, glow: 0.0, response: None },
            |id| bp.focus.item(ui, id, rect, clip, Place::Page));
        paint_recovery_action(ui, &f.t, &p, rect, &hit, galley, steam_skin, kind, action_id.is_some(), s);
        if hit.focused && clip.contains_rect(rect) {
            if steam_skin { bp.focus.hide_ring(); }
            else { bp.focus.ring_around(rect, rect.height() * 0.5); }
        }
        if hit.activated && armed && rect.is_positive() && clip.contains_rect(rect) {
            actions.record(action);
        }
    }

    let mut toggle_auto = false;
    if err.offline_ready {
        let row_r = notice;
        let hit = if let Some(id) = recovery_button_id(scope, err_auto_id(), false) {
            bp.focus.item(ui, id, row_r, f.view, Place::Page)
        } else {
            super::focus::Hit { focused: false, activated: false, glow: 0.0, response: None }
        };
        let label = notice_label;
        if steam_skin {
            if hit.focused {
                bp.focus.hide_ring();
            }
            zoo::paint_field_card(&p, row_r, hit.focused, s);
            let toggle_w = zoo::TOGGLE_WIDTH_CSS * s;
            let toggle_h = zoo::TOGGLE_HEIGHT_CSS * s;
            let toggle_r = Rect::from_min_size(
                pos2(row_r.right() - zoo::CARD_PAD_CSS * s - toggle_w, row_r.center().y - toggle_h * 0.5),
                vec2(toggle_w, toggle_h),
            );
            zoo::paint_zoo_toggle(
                &p,
                toggle_r,
                zoo::ZooToggleState {
                    on: f.app.prefs.auto_offline,
                    focused: hit.focused,
                    disabled: !can_retry,
                },
                if f.app.prefs.auto_offline { 1.0 } else { 0.0 },
                s,
            );
            let text_w = (toggle_r.left() - row_r.left() - zoo::CARD_PAD_CSS * 2.0 * s).max(1.0);
            let font = w::font(16.0 * ts);
            let ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
            let mut job=egui::text::LayoutJob::simple(label.to_owned(),font,ink,text_w);
            job.wrap.break_anywhere=true;
            let galley=p.layout_job(job);
            paint::line_galley(&p,pos2(row_r.left()+zoo::CARD_PAD_CSS*s,row_r.center().y),Align2::LEFT_CENTER,label,galley,ink);
        } else {
            p.rect_filled(row_r, paint::radius(12.0 * s), w::mix(f.t.surface, f.t.raised, 0.4 + 0.5 * hit.glow));
            let check_r = Rect::from_center_size(pos2(row_r.left() + 26.0 * s, row_r.center().y), vec2(26.0 * s, 26.0 * s));
            let accent = if can_retry { f.t.accent } else { f.t.text_faint };
            p.rect_filled(check_r, paint::radius(7.0 * s), if f.app.prefs.auto_offline { accent } else { f.t.surface });
            p.rect_stroke(check_r, paint::radius(7.0 * s), Stroke::new(1.5 * s, accent), StrokeKind::Inside);
            if f.app.prefs.auto_offline {
                p.text(check_r.center(), Align2::CENTER_CENTER, icons::CHECK, w::font(20.0 * s), f.t.on_accent);
            }
            let width = (col_w - 68.0 * s).max(1.0);
            let font = w::font(17.0 * ts);
            let mut job=egui::text::LayoutJob::simple(label.to_owned(),font,f.t.text_dim,width);
            job.wrap.break_anywhere=true;
            let galley=p.layout_job(job);
            paint::line_galley(&p,pos2(check_r.right()+14.0*s,row_r.center().y),Align2::LEFT_CENTER,label,galley,f.t.text_dim);
            if hit.focused {
                bp.focus.ring_around(row_r, 12.0 * s);
            }
        }
        toggle_auto = can_retry && hit.activated && armed && ui.is_enabled() && ui.is_visible()
            && row_r.is_positive() && clip.contains_rect(row_r);
    } else {
        let font=w::font(17.0 * ts);
        let mut job=egui::text::LayoutJob::simple(notice_label.to_owned(),font,ink.faint,col_w.max(1.0));
        job.wrap.break_anywhere=true;
        let galley=p.layout_job(job);
        paint::line_galley(&p,pos2(cx,notice.top()),Align2::CENTER_TOP,notice_label,galley,ink.faint);
    }

    ui.set_clip_rect(prior_clip);
    if let Some(choice) = actions.choice() {
        nav_sound::play_input_cue(ui.ctx(), if choice == Choice::Back { Cue::Back } else { Cue::Confirm }, true);
        if crate::offline_ui::choose_connection(f.app, &err, visit, choice) {
            retire_login_ui(bp,f.app);
        }
        ui.ctx().request_repaint();
    } else if actions.is_empty() && toggle_auto {
        nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, true);
        let value = !f.app.prefs.auto_offline;
        crate::offline_ui::set_auto_offline_for_card(f.app, &err, visit, value);
        ui.ctx().request_repaint();
    }
    Some(preferred_recovery_id(scope))
}

#[cfg(test)]
#[test]
fn w51_recovery_account_loss_prefers_cancel_and_replacement_requires_new_paint() {
    let initial = (12, Some(7), true);
    let missing = (12, None, true);
    let replaced = (12, Some(8), true);
    let previous = RecoveryPaint::observe(None, initial, 10);
    assert_eq!(preferred_recovery_id(missing), err_cancel_id().with(missing));
    let stale = RecoveryPaint::observe(Some(previous), missing, 12);
    assert!(!stale.armed(missing, 12));
    assert!(!stale.armed(initial, 13));
    let refreshed = RecoveryPaint::observe(Some(stale), replaced, 14);
    assert!(!refreshed.armed(replaced, 14));
    assert!(refreshed.armed(replaced, 15));
    assert_ne!(preferred_recovery_id(initial), preferred_recovery_id(replaced));
}

#[cfg(test)]
#[test]
fn w45_recovery_scope_retires_same_account_new_visit_and_entry_press() {
    let old=(12,Some(7),true);
    let new=(13,Some(7),true);
    let first=RecoveryPaint::observe(None,old,20);
    assert!(!first.armed(old,20));
    assert!(first.armed(old,21));
    let second=RecoveryPaint::observe(Some(first),new,21);
    assert_ne!(preferred_recovery_id(old),preferred_recovery_id(new));
    assert_eq!(preferred_recovery_id(new),err_offline_id().with(new));
    assert!(!second.armed(new,21));
    assert!(!second.armed(old,22));
    assert!(second.armed(new,22));
    let unavailable=(13,Some(7),false);
    assert!(!RecoveryPaint::observe(Some(second),unavailable,22).armed(unavailable,22));
    assert_eq!(preferred_recovery_id(unavailable),err_retry_id().with(unavailable));
}

#[cfg(test)]
#[test]
fn w50_recovery_paint_read_and_clear_do_not_reenter_context_lock() {
    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let ctx = ui.ctx();
        let scope = (12, Some(7), true);
        let frame = ctx.cumulative_frame_nr();
        let witness = RecoveryPaint::observe(None, scope, frame);
        let marker = recovery_paint_key(ctx);
        let other = Id::new(("bp-login-recovery-scope",
            egui::ViewportId::from_hash_of("w50-other-login-viewport")));
        assert_ne!(marker, other);
        // Ordinary splash/form/saved drawing clears even when there was
        // never a recovery card. That no-input path must not lock itself.
        clear_recovery_paint(ctx);
        assert_eq!(read_recovery_paint(ctx), None);
        ctx.data_mut(|d| {
            d.insert_temp(marker, witness);
            d.insert_temp(other, witness);
        });
        assert_eq!(read_recovery_paint(ctx), Some(witness));
        assert!(!read_recovery_paint(ctx).unwrap().armed(scope, frame));
        assert!(read_recovery_paint(ctx).unwrap().armed(scope, frame + 1));
        clear_recovery_paint(ctx);
        assert_eq!(read_recovery_paint(ctx), None);
        assert_eq!(ctx.data(|d| d.get_temp::<RecoveryPaint>(other)), Some(witness));
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
}

#[cfg(test)]
#[test]
fn w45_recovery_multilingual_reason_and_controls_fit_at_150_percent() {
    let ctx=egui::Context::default();
    ui::install_fonts(&ctx);
    let view=Rect::from_min_size(pos2(0.0,25.0),vec2(770.0,360.0));
    let reason="Connexion indisponible temporairement. Повторите попытку, сохранив текущие настройки. ".repeat(3);
    let labels=["Connection error","请检查连接并重试",reason.as_str(),"Synthetic account"];
    let notice="La próxima vez, iniciar automáticamente sin conexión si no se puede contactar con Steam.";
    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
        let ink=LoginInk::new(true,&Theme::default());
        let actions = ["Réessayer la connexion", "Démarrer en mode hors connexion", "Annuler"].map(str::to_owned);
        let layout = recovery_controls_for_copy(ui.painter(), view, view.width()-12.0, 1.0,
            1.5, &actions, labels, notice, true, true, &ink);
        for row in layout.buttons.iter().chain(std::iter::once(&layout.notice)) {
            assert!(row.height() >= 44.0);
            let offset = recovery_reveal(0.0, layout.scroll_limit(view), view, *row);
            assert!(view.contains_rect(row.translate(vec2(0.0, -offset))));
        }
        let copy = &layout.copy;
        for (i,g) in copy.galleys.iter().enumerate() {
            assert_eq!(g.job.text,labels[i]);
            assert!(!g.elided);
            assert!(layout.top+copy.tops[i]+g.size().y<=layout.buttons[0].top()+0.1);
        }
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    assert_eq!(recovery_reason(&reason),reason);
    let bounded=recovery_reason(&"错".repeat(700));
    assert_eq!(bounded.chars().count(),481);
    assert!(bounded.ends_with('…'));
}

#[cfg(test)]
#[test]
fn connection_recovery_keeps_back_reachable_with_long_labels() {
    let ctx = egui::Context::default();
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(772.0, 364.0));
    let actions = [
        "Verbindung mit den bereits gespeicherten Einstellungen erneut versuchen",
        "Bitte mit den bestätigten lokalen Einstellungen im Offline-Modus starten",
        "Abbrechen",
    ].map(str::to_owned);
    let mut focus = super::focus::Focus::default();
    let ids = [err_retry_id(), err_offline_id(), err_cancel_id()];
    focus.current = Some(ids[0]);
    for (dir, press, target) in [
        (None, false, ids[0]), (Some(Dir::Down), false, ids[1]),
        (Some(Dir::Down), false, ids[2]), (None, true, ids[2]),
    ] {
        let mut selected = None;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            focus.begin(ui, dir, press);
            let ink = LoginInk::new(true, &Theme::default());
            let layout = recovery_controls_for_copy(ui.painter(), view, view.width(), 1.0, 1.35,
                &actions, ["Verbindungsfehler", "", "", ""], "Offline", true, true, &ink);
            let target_row = layout.buttons[ids.iter().position(|id| *id == target).unwrap()];
            let scroll = recovery_reveal(0.0, layout.scroll_limit(view), view, target_row);
            assert!(view.contains_rect(target_row.translate(vec2(0.0, -scroll))));
            for (id, &rect) in ids.into_iter().zip(&layout.buttons) {
                let rect = rect.translate(vec2(0.0, -scroll));
                if focus.item(ui, id, rect, view, Place::Page).activated {
                    selected = Some(id);
                }
            }
            focus.item(ui, err_auto_id(), layout.notice.translate(vec2(0.0, -scroll)), view, Place::Page);
            focus.end(&ids, exit_bp_id());
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        assert_eq!(focus.current, Some(target));
        assert_eq!(selected, press.then_some(ids[2]));
    }
}

#[cfg(test)]
#[test]
fn m43f_recovery_reveals_returned_focus_without_overriding_manual_scroll() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(310.0, 190.0));
    let mut checked = None;
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
        let actions = [
            "Verbindung mit den gespeicherten Einstellungen erneut versuchen",
            "Mit den lokalen Einstellungen im Offline-Modus starten",
            "Abbrechen",
        ].map(str::to_owned);
        let labels = [
            "Connection error",
            "Die Verbindung ist vorübergehend nicht verfügbar. Bitte prüfen Sie Ihre Verbindung und versuchen Sie es erneut.",
            "",
            "",
        ];
        let ink = LoginInk::new(true, &Theme::default());
        let layout = recovery_controls_for_copy(ui.painter(), clip, clip.width(), 1.0, 1.5,
            &actions, labels, "Offline", true, true, &ink);
        let limit = layout.scroll_limit(clip);
        let retry = layout.buttons[0];
        let back = layout.buttons[2];
        let first = Some((err_retry_id().with((12_u64, Some(7_u64), false)), retry));
        let returned = Some((err_cancel_id().with((13_u64, None::<u64>, false)), back));
        let mut scroll = RecoveryScroll::default();
        let first_offset = scroll.update(clip, limit, 0.0, false, first, false, false);
        let manual = scroll.update(clip, limit, limit, true, first, false, false);
        let stable = scroll.update(clip, limit, 0.0, false, first, false, false);
        let restored = scroll.update(clip, limit, 0.0, false, returned, false, false);
        let displaced = back.translate(vec2(0.0, 24.0));
        let reflow = scroll.update(clip, limit, 0.0, false, Some((returned.unwrap().0, displaced)),
            false, false);
        let hover = scroll.update(clip, limit, 0.0, false, first, false, true);
        let moved = scroll.update(clip, limit, 0.0, false, first, true, false);
        checked = Some((retry, back, displaced, first_offset, manual, stable, restored, reflow, hover, moved));
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    let (retry, back, displaced, first, manual, stable, restored, reflow, hover, moved) = checked.unwrap();
    assert!(!clip.contains_rect(retry), "short view must reproduce the clipped preferred button");
    assert!(clip.contains_rect(retry.translate(vec2(0.0, -first))));
    assert_eq!(manual, 0.0);
    assert_eq!(stable, manual, "a later neutral frame must preserve deliberate manual scrolling");
    assert!(clip.contains_rect(back.translate(vec2(0.0, -restored))));
    assert!(clip.contains_rect(displaced.translate(vec2(0.0, -reflow))));
    assert!(reflow > restored, "a shifted, newly clipped row must be revealed without another D-pad edge");
    assert_eq!(hover, reflow, "pointer hover does not auto-scroll");
    assert!(clip.contains_rect(retry.translate(vec2(0.0, -moved))));
}

// ---------- 4. Signing-in splash ----------

fn splash_action_layout(
    view: Rect,
    pad: f32,
    s: f32,
    y: f32,
    offline_w: Option<f32>,
    cancel_w: f32,
) -> (Option<Rect>, Rect) {
    let btn_h = 52.0 * s;
    let max_w = (view.width() - 2.0 * pad).max(1.0);
    let Some(off_w) = offline_w else {
        let cw = cancel_w.min(max_w);
        return (None, Rect::from_min_size(pos2(view.center().x - cw * 0.5, y), vec2(cw, btn_h)));
    };
    let gap = 16.0 * s;
    if off_w + gap + cancel_w <= max_w {
        let total = off_w + gap + cancel_w;
        let left = view.center().x - total * 0.5;
        let off_r = Rect::from_min_size(pos2(left, y), vec2(off_w, btn_h));
        let cancel_r = Rect::from_min_size(pos2(off_r.right() + gap, y), vec2(cancel_w, btn_h));
        (Some(off_r), cancel_r)
    } else {
        let w = off_w.max(cancel_w).min(max_w);
        let left = view.center().x - w * 0.5;
        let off_r = Rect::from_min_size(pos2(left, y), vec2(w, btn_h));
        let cancel_r = Rect::from_min_size(pos2(left, off_r.bottom() + 12.0 * s), vec2(w, btn_h));
        (Some(off_r), cancel_r)
    }
}

struct SplashLayout {
    scale: f32,
    top: f32,
    title: std::sync::Arc<egui::Galley>,
    title_y: f32,
    notice: Option<(std::sync::Arc<egui::Galley>, f32)>,
    bar: Rect,
    offline: Option<Rect>,
    cancel: Rect,
}

fn splash_layout(
    p: &egui::Painter,
    view: Rect,
    pad: f32,
    requested: f32,
    has_avatar: bool,
    title: &str,
    notice: Option<&str>,
    offline_width: Option<f32>,
    cancel_width: f32,
    ink: &LoginInk,
) -> SplashLayout {
    let width = (view.width() - 2.0 * pad).max(1.0);
    let height = view.height().max(1.0);
    let mut scale = requested
        .min(width / offline_width.unwrap_or(0.0).max(cancel_width))
        .min(height / 282.0);
    let cx = view.center().x;
    loop {
        let wrap = |text: &str, font, color, max_rows| {
            let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width);
            job.wrap.break_anywhere = true;
            job.wrap.max_rows = max_rows;
            job.wrap.overflow_character = Some('…');
            p.layout_job(job)
        };
        let title_y = if has_avatar { 118.0 } else { 108.0 } * scale;
        let heading = wrap(title, w::font_bold(28.0 * scale), ink.text, 2);
        let title_bottom = title_y + heading.size().y;
        let notice_y = title_bottom + 6.0 * scale;
        let wrapped_notice = notice.map(|label| wrap(label, w::font(15.0 * scale), ink.faint, 3));
        let copy_bottom = wrapped_notice.as_ref().map_or(title_bottom, |g| notice_y + g.size().y);
        let bar_y = (title_y + 50.0 * scale).max(copy_bottom + 10.0 * scale);
        let (offline, cancel) = splash_action_layout(
            view, pad, scale, bar_y + 38.0 * scale,
            offline_width.map(|width| width * scale), cancel_width * scale,
        );
        let used = cancel.bottom() + 24.0 * scale;
        if used <= height || scale <= 0.01 {
            let top = view.center().y - cancel.bottom() * 0.5;
            let offset = vec2(0.0, top);
            let bar_w = width.min(420.0 * scale);
            return SplashLayout {
                scale, top, title: heading, title_y: top + title_y,
                notice: wrapped_notice.map(|g| (g, top + notice_y)),
                bar: Rect::from_min_size(pos2(cx - bar_w * 0.5, top + bar_y), vec2(bar_w, 8.0 * scale)),
                offline: offline.map(|r| r.translate(offset)),
                cancel: cancel.translate(offset),
            };
        }
        // Use measured text and the actual stacked row count to fit the
        // whole block. No fixed strip is shared by the title and the notice.
        scale *= (height / used).min(0.97);
    }
}

fn splash_heading(name: Option<&str>, loading_offline: bool, connecting: bool) -> String {
    if loading_offline {
        let mode = t!("Offline mode");
        name.map_or_else(|| mode.to_owned(), |name| format!("{mode} · {name}"))
    } else if let Some(name) = name {
        t!("Signing in as {name}", name = name).into()
    } else if connecting {
        t!("Connecting to Steam…").into()
    } else {
        t!("Signing in…").into()
    }
}

fn paint_login_progress(ui: &Ui, p: &egui::Painter, bar: Rect, s: f32,
    t: &Theme, steam_skin: bool, now: f64,
) {
    let (phase, redraw) = LoginMotion::current(ui).in_rect(ui, bar).progress(now);
    if let Some(delay) = redraw {
        ui.ctx().request_repaint_after(delay);
    }
    if steam_skin {
        zoo::paint_zoo_progress_bar(p, bar, None, phase, s);
    } else {
        let width = bar.width();
        p.rect_filled(bar, paint::radius(4.0 * s), Color32::from_white_alpha(28));
        let segment = if redraw.is_none() {
            Rect::from_center_size(bar.center(), vec2(width * 0.5, bar.height()))
        } else {
            let segment_width = width * 0.36;
            let x = bar.left() - segment_width + (width + segment_width) * phase;
            Rect::from_min_max(pos2(x.max(bar.left()), bar.top()),
                pos2((x + segment_width).min(bar.right()), bar.bottom()))
        };
        if segment.is_positive() {
            w::gradient(&p.with_clip_rect(segment), bar, t.accent, t.accent_2, true);
        }
    }
}

fn draw_splash(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, scope: RecoveryScope) -> Option<Id> {
    let who = f.app.login.signing_in.as_deref()
        .and_then(|account| crate::offline_ui::recovery_account(f.app, account));
    let can_offline = scope.2;
    let name = who.map(|acc| if acc.persona_name.is_empty() { acc.account_name.as_str() } else { acc.persona_name.as_str() });
    let title = splash_heading(name, f.app.login.loading_offline, f.app.state.phase == Phase::Connecting);
    let notice = f.app.login.recovery_notice.map(crate::login::RecoveryNotice::label);
    let offline_width = can_offline.then(|| (paint::pill_width(ui, true, t!("Start in offline mode"), f.s) / f.s).max(220.0));
    let cancel_width = (paint::pill_width(ui, false, t!("Cancel"), f.s) / f.s).max(180.0);
    let p = ui.painter().clone();
    let steam_skin = bp.is_steam_skin();
    let ink = LoginInk::new(steam_skin, &f.t);
    let layout = splash_layout(&p, f.view, f.pad, f.s, who.is_some(), &title, notice,
        offline_width, cancel_width, &ink);
    f.s = layout.scale;
    let s = f.s;
    let y = layout.top;
    match &who {
        Some(acc) => {
            let av_r = Rect::from_center_size(pos2(f.view.center().x, y + 48.0 * s), vec2(96.0 * s, 96.0 * s));
            if steam_skin {
                let cr = paint::radius(zoo::CARD_RADIUS_CSS * s);
                if f.app.login.loading_offline || !w::paint_cover(ui, av_r, &model::art::avatar_full(acc.avatar_hash.as_deref()), cr) {
                    p.rect_filled(av_r, cr, SpPalette::GREYNEUTRAL_6);
                }
                p.rect_stroke(av_r, cr, Stroke::new(2.0 * s, SpPalette::BLUE_8), StrokeKind::Outside);
            } else {
                if f.app.login.loading_offline || !w::paint_cover(ui, av_r, &model::art::avatar_full(acc.avatar_hash.as_deref()), paint::radius(48.0 * s)) {
                    p.circle_filled(av_r.center(), 48.0 * s, f.t.raised);
                }
                p.circle_stroke(av_r.center(), 50.0 * s, Stroke::new(2.5 * s, f.t.accent));
            }
        }
        None => {
            let lr = Rect::from_center_size(pos2(f.view.center().x, y + 42.0 * s), vec2(84.0 * s, 84.0 * s));
            let mut logo_ui = ui.new_child(egui::UiBuilder::new().max_rect(lr));
            w::logo(&mut logo_ui, &f.t, 84.0 * s);
        }
    }
    paint::line_galley(&p, pos2(f.view.center().x, layout.title_y), Align2::CENTER_TOP,
        &title, layout.title, ink.text);
    if let (Some(label), Some((galley, y))) = (notice, layout.notice) {
        paint::line_galley(&p, pos2(f.view.center().x, y), Align2::CENTER_TOP,
            label, galley, ink.faint);
    }
    paint_login_progress(ui, &p, layout.bar, s, &f.t, steam_skin, f.now);
    let (offline_r, cancel_r) = (layout.offline, layout.cancel);
    let scoped_offline = splash_offline_id().with(scope);
    let scoped_cancel = splash_cancel_id().with(scope);
    let clip = ui.clip_rect().intersect(f.view);
    let layout_armed = recovery_layout_armed(ui, LoginScreen::Splash, scope, s, clip,
        [offline_r, Some(cancel_r), None, None]);
    let armed = layout_armed && recovery_actions_armed(ui, bp, scope);
    let offline_clicked = offline_r.is_some_and(|r| {
        pill_btn(bp, ui, f, scoped_offline, r, Some(icons::PLUGS), t!("Start in offline mode"), Kind::Primary)
            && armed && r.is_positive() && clip.contains_rect(r)
    });
    let cancel_clicked = pill_btn(bp, ui, f, scoped_cancel, cancel_r, None, t!("Cancel"), Kind::Secondary)
        && armed && cancel_r.is_positive() && clip.contains_rect(cancel_r);
    if cancel_clicked {
        retire_login_ui(bp, f.app);
        f.app.client.send(f.app.login.cancel_login());
        ui.ctx().request_repaint();
    } else if offline_clicked && !bp.focus.moved {
        if crate::offline_ui::choose_splash_offline(f.app) {
            bp.focus.current = None;
        }
        ui.ctx().request_repaint();
    }
    Some(preferred_splash_id(scope))
}

#[cfg(test)]
#[test]
fn w52_login_motion_merges_current_preferences_and_stops_only_decorative_repaints() {
    let ctx=egui::Context::default();
    ui::install_fonts(&ctx);
    let theme=Theme::default();
    let view=Rect::from_min_size(pos2(0.0,0.0),vec2(900.0,600.0));
    let field=Rect::from_min_size(pos2(36.0,40.0),vec2(280.0,40.0));
    let waiter=Rect::from_min_size(pos2(40.0,140.0),vec2(32.0,32.0));
    let bar=Rect::from_min_size(pos2(40.0,200.0),vec2(320.0,12.0));
    let fallback_bar=bar.translate(vec2(0.0,30.0));
    let mut frame=0.0;
    for (instant,accessibility) in [(false,false),(true,false),(false,true),(true,true),(false,false)] {
        let mut prefs=crate::app::Prefs::default();
        prefs.bigpicture_instant_menus=instant;
        let mut cfg=super::system::accessibility::AccessibilityConfig::default();
        cfg.reduced_motion=accessibility;

        // Same viewport transitions from foreground to background and resumes.
        // Use the real published merge and the real draw paths without a
        // SteamApp, credentials, auth flow, asset request or disk access.
        for focused in [true,false,true] {
            let should_animate=focused && !(instant||accessibility);
            let mut centers=Vec::new();
            for now in [0.75,0.875] {
                frame+=1.0;
                let mut raw=egui::RawInput{screen_rect:Some(view),focused,time:Some(frame),..Default::default()};
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused=Some(focused);
                let mut out=ctx.run_ui(raw,|ui| {
                    publish_login_motion(ui.ctx(),&prefs,&cfg);
                    assert_eq!(paint::is_reduced_motion_ctx(ui.ctx()),instant||accessibility);
                    let motion=LoginMotion::current(ui);
                    assert_eq!(motion.animate,should_animate);
                    assert_eq!(motion.typing_delay(true),should_animate.then_some(Duration::from_millis(500)));
                    assert_eq!(motion.typing_delay(false),None);
                    assert_eq!(motion.guard_caret(0.875,true,false),!should_animate);
                    assert!(!motion.guard_caret(now,false,false));
                    assert!(!motion.guard_caret(now,true,true));
                    let (phase,delay)=motion.progress(now);
                    assert_eq!(phase,if should_animate {(now*0.75).fract() as f32}else{0.5});
                    assert_eq!(delay,should_animate.then_some(Duration::from_millis(16)));
                    assert!(!motion.in_rect(ui,bar.translate(vec2(0.0,2000.0))).animate);
                    let p=ui.painter().clone();
                    // Same shared text painter and caret time used by both login fields.
                    osk::paint_single_line_field(&p,field,"synthetic","",w::font_semibold(20.0),
                        &theme,motion.caret_time(now),true,3,false);
                    paint_login_wait_indicator(ui,&p,waiter,1.0,theme.accent);
                    paint_login_progress(ui,&p,bar,1.0,&theme,true,now);
                    paint_login_progress(ui,&p,fallback_bar,1.0,&theme,false,now);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let caret=out.shapes.iter().find_map(|c| match &c.shape {
                    egui::Shape::LineSegment{stroke,..} if stroke.width==2.5 => Some(stroke.color),
                    _=>None,
                }).expect("actual login field caret stroke");
                // Both chosen times fall in the original dim blink half.
                assert_eq!(caret,theme.accent.gamma_multiply(if should_animate {0.25}else{1.0}));
                let clock=out.shapes.iter().any(|c| matches!(&c.shape,egui::Shape::Text(t)
                    if t.galley.job.text==icons::CLOCK));
                assert_eq!(clock,!should_animate);
                let center=out.shapes.iter().find_map(|c| match &c.shape {
                    egui::Shape::Rect(r) if r.fill==zoo::PROGRESS_BAR_FILL_BG && r.rect.intersects(bar)
                        => Some(r.rect.center().x),
                    _=>None,
                }).expect("actual visible progress segment");
                centers.push(center);
                assert!(out.shapes.iter().any(|c| matches!(&c.shape,egui::Shape::Rect(r)
                    if r.rect==fallback_bar && r.fill==Color32::from_white_alpha(28))));
            }
            assert_eq!(centers[0]!=centers[1],should_animate);
        }
    }
}

#[cfg(test)]
#[test]
fn w52_splash_wraps_notice_above_reachable_actions() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let title = "Offline mode · A long synthetic display name with unbroken_chars";
    let notice = "Connexion hors ligne indisponible pour ce compte. 请检查本地缓存后重试。";
    for (width, height, scale) in [(960.0, 500.0, 1.0), (480.0, 400.0, 1.25),
        (420.0, 372.0, 1.42), (375.0, 342.0, 1.5)] {
        let view = Rect::from_min_size(pos2(6.0, 15.0), vec2(width, height));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let ink = LoginInk::new(true, &Theme::default());
            for offline_width in [Some(280.0), None] {
                let layout = splash_layout(ui.painter(), view, 20.0, scale, true, title,
                    Some(notice), offline_width, 180.0, &ink);
                let (reason, reason_y) = layout.notice.as_ref().unwrap();
                assert_eq!(reason.job.text, notice);
                assert!(!reason.elided);
                assert!(layout.title_y + layout.title.size().y < *reason_y);
                assert!(*reason_y + reason.size().y < layout.bar.top());
                assert!(layout.bar.bottom() < layout.cancel.top());
                assert!(view.contains_rect(layout.bar) && view.contains_rect(layout.cancel));
                if let Some(offline) = layout.offline {
                    assert!(view.contains_rect(offline));
                    assert!(layout.bar.bottom() < offline.top());
                    assert!(!offline.intersects(layout.cancel));
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }
}

#[cfg(test)]
#[test]
fn w52_splash_recovery_requires_the_current_paint_and_reports_offline_loading() {
    let prior = (21, Some(7), true);
    let same_owner_new_visit = (22, Some(7), true);
    let offline_loading = (22, Some(7), false);
    let old = RecoveryPaint::observe(None, prior, 10);
    assert!(old.armed(prior, 11));
    let new = RecoveryPaint::observe(Some(old), same_owner_new_visit, 11);
    assert!(!new.armed(prior, 12));
    assert!(!new.armed(same_owner_new_visit, 11));
    assert!(new.armed(same_owner_new_visit, 12));
    assert_ne!(preferred_splash_id(prior), preferred_splash_id(same_owner_new_visit));
    let loading = RecoveryPaint::observe(Some(new), offline_loading, 12);
    assert!(!loading.armed(offline_loading, 12));
    assert_eq!(preferred_splash_id(offline_loading), splash_cancel_id().with(offline_loading));
    assert_eq!(splash_heading(Some("Fixture"), true, true), format!("{} · Fixture", t!("Offline mode")));
    assert_eq!(splash_heading(None, true, true), t!("Offline mode"));
    assert_eq!(splash_heading(None, false, true), t!("Connecting to Steam…"));
}

#[cfg(test)]
#[test]
fn w52_relogin_reflow_retires_old_contacts_and_accepts_new_input() {
    let first = RecoveryLayoutStamp {
        screen: LoginScreen::ConnectionError,
        scope: (42, Some(7), true),
        scale: 1.0_f32.to_bits(),
        dpr: 1.0_f32.to_bits(),
        clip: Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0)),
        rows: [Some(Rect::from_min_size(pos2(40.0, 200.0), vec2(200.0, 56.0))), None, None, None],
    };
    let mut moved = first;
    moved.rows[0] = first.rows[0].map(|r| r.translate(vec2(100.0, 0.0)));
    for next in [
        moved,
        RecoveryLayoutStamp { scale: 1.42_f32.to_bits(), ..first },
        RecoveryLayoutStamp { dpr: 1.5_f32.to_bits(), ..first },
        RecoveryLayoutStamp { clip: first.clip.shrink(10.0), ..first },
        RecoveryLayoutStamp { scope: (42, Some(8), true), ..first },
        RecoveryLayoutStamp { screen: LoginScreen::Splash, ..first },
    ] {
        let (painted, armed) = RecoveryLayoutPaint::observe(None, first, 10, false, false);
        assert!(!armed);
        let (held, armed) = RecoveryLayoutPaint::observe(Some(painted), first, 11, true, true);
        assert!(armed);
        let (reflow, armed) = RecoveryLayoutPaint::observe(Some(held), next, 12, true, false);
        assert!(!armed);
        let (more_held, armed) = RecoveryLayoutPaint::observe(Some(reflow), next, 13, true, false);
        assert!(!armed);
        let (released, armed) = RecoveryLayoutPaint::observe(Some(more_held), next, 14, false, true);
        assert!(!armed);
        let (fresh, armed) = RecoveryLayoutPaint::observe(Some(released), next, 15, true, true);
        assert!(armed);
        assert!(RecoveryLayoutPaint::observe(Some(fresh), next, 16, false, true).1);
    }
    let (old, _) = RecoveryLayoutPaint::observe(None, first, 20, false, false);
    assert!(!RecoveryLayoutPaint::observe(Some(old), first, 22, false, true).1,
        "an unpainted/covered frame cannot lend its action witness");
    assert!(!RecoveryLayoutPaint::observe(Some(old), first, 20, false, true).1,
        "a same-frame repaint cannot re-arm the entry gesture");
}

#[cfg(test)]
#[test]
fn w52_recovery_without_an_owner_has_only_the_back_focus_target() {
    let ready = (21, Some(7), true);
    for base in [err_retry_id(), err_offline_id(), err_auto_id()] {
        assert_eq!(recovery_button_id(ready, base, false), Some(base.with(ready)));
        assert_eq!(recovery_button_id((21, None, true), base, false), None);
    }
    let lost = (21, None, true);
    assert_eq!(recovery_button_id(lost, err_cancel_id(), true), Some(preferred_recovery_id(lost)));
}

// ---------- 5. Saved accounts picker ----------

/// Page arrows use their actual minimum target width, not its scaled-only
/// estimate. Account actions are separate non-overlapping targets.
fn saved_pager_reservation(width: f32, s: f32, paging: bool) -> (f32, f32, f32) {
    let page = (46.0 * s).max(44.0);
    let gap = 10.0 * s;
    let reserve = 2.0 * (page + gap);
    let room = if paging && width >= reserve + 44.0 { width - reserve } else { width };
    (room.max(1.0), page, gap)
}

fn saved_card_targets(rect: Rect, clip: Rect, s: f32, removable: bool) -> (Rect, Option<Rect>) {
    if !removable { return (rect, None); }
    let size = (42.0 * s).max(44.0).min(rect.width()).min(rect.height() * 0.5);
    let remove = Rect::from_min_size(pos2(rect.right() - size, rect.top()), vec2(size, size));
    let mut login = rect;
    // Never let an unavailable/cropped remove target become a sign-in hit.
    login.min.y = remove.bottom();
    (login, (size >= 44.0 && clip.contains_rect(rect) && clip.contains_rect(remove)).then_some(remove))
}

fn saved_remove_pointer_id(owner: u64, rect: Rect) -> Id {
    saved_forget_id(owner).with([
        rect.min.x.to_bits(), rect.min.y.to_bits(), rect.max.x.to_bits(), rect.max.y.to_bits(),
    ])
}

fn saved_scroll_rows(
    first: usize, max: usize, carry: f32, delta: f32, stride: f32,
) -> (usize, f32) {
    let total = carry - delta;
    let rows = (total / stride).trunc() as isize;
    let next = first.saturating_add_signed(rows).min(max);
    let remainder = if (next == 0 && total < 0.0) || (next == max && total > 0.0) {
        0.0
    } else { total - rows as f32 * stride };
    (next, remainder)
}

fn draw_saved(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, compact: bool, press: bool, reason: Option<&str>) -> Option<Id> {
    let initial_focus = bp.focus.current;
    let anchor_key = saved_anchor_key(ui.ctx());
    let previous_anchor = ui.ctx().data(|d| d.get_temp(anchor_key));
    let s = f.s;
    let factor = settings_paint::text_scale_factor(settings_paint::native_text_scale_pct(ui.ctx()));
    let ts = s * factor;
    let steam_skin = bp.is_steam_skin();
    let ink = LoginInk::new(steam_skin, &f.t);
    let p = ui.painter().clone();
    let avail_w = (f.view.width() - 2.0 * f.pad).max(1.0);
    let mut y = f.view.top() + if compact { 6.0 } else { 28.0 } * s;

    let title = wrapped_login_text(&p, t!("Who's playing?"), w::font_bold(if compact { 27.0 * ts } else { 38.0 * ts }), ink.text, avail_w);
    let title_h = title.size().y;
    p.galley(pos2(f.view.center().x - title.size().x * 0.5, y), title, ink.text);
    y += ((if compact { 36.0 } else { 48.0 }) * s).max(title_h + 5.0 * s);
    let offline = f.app.login.offline_picker();
    let hint = if offline && f.app.saved.is_empty() {
        t!("Offline mode needs one online sign-in on this PC first.")
    } else if offline {
        t!("Choose an account for this offline session.")
    } else {
        t!("Choose an account to sign in.")
    };
    let hint = wrapped_login_text(&p, hint, w::font(if compact { 17.0 * ts } else { 20.0 * ts }), ink.dim, avail_w);
    let hint_h = hint.size().y;
    p.galley(pos2(f.view.center().x - hint.size().x * 0.5, y), hint, ink.dim);
    y += ((if compact { 26.0 } else { 36.0 }) * s).max(hint_h + 6.0 * s);
    let toggle_id = Id::unique(("bp-login-offline", offline));
    let count = f.app.saved.len() + usize::from(!offline);
    let per_row = saved_columns(avail_w, s);
    let rows = count.div_ceil(per_row);
    let (toggle_room, page_sz, page_gap) = saved_pager_reservation(avail_w, s, rows > 1);
    let label = if offline { t!("Back") } else { t!("Start offline once") };
    let toggle_width = (348.0 * s).max(120.0 * s).min(toggle_room);
    let toggle_text = wrapped_login_text(&p, &format!("{}  {label}", icons::PLUGS), w::font_semibold(17.0 * ts),
        Color32::PLACEHOLDER, toggle_width - 16.0 * s);
    let toggle_h = (46.0 * s).max(44.0).max(toggle_text.size().y + 12.0 * s);
    let toggle_rect = Rect::from_center_size(pos2(f.view.center().x, y + toggle_h * 0.5), vec2(toggle_width, toggle_h));
    let toggle_clip = ui.clip_rect().intersect(f.view);
    let toggle_hit = bp.focus.item(ui, toggle_id, toggle_rect, toggle_clip, Place::Page);
    let toggle = toggle_hit.activated && toggle_clip.contains_rect(toggle_rect);
    let kind = if offline { Kind::Primary } else { Kind::Secondary };
    paint_recovery_action(ui, &f.t, &p.with_clip_rect(toggle_clip), toggle_rect, &toggle_hit, toggle_text, steam_skin, kind, true, s);
    if toggle_hit.focused {
        if steam_skin { bp.focus.hide_ring(); }
        else { bp.focus.ring_around(toggle_rect, toggle_rect.height() * 0.5); }
    }
    y += (if compact { 50.0 } else { 56.0 } * s).max(toggle_h + 6.0);

    if let Some(reason) = reason {
        let bounds = saved_picker_banner(&p, pos2(f.view.center().x, y), avail_w, ts, ink.danger, reason);
        y = bounds.bottom() + 8.0 * s;
    }
    y += if compact { 8.0 } else { 14.0 } * s;

    let tile = vec2((204.0 * s).min(avail_w), ((if compact { 154.0 } else { 248.0 }) * s).max(88.0) + 68.0 * (ts - s));
    let (avatar_y, avatar_size) = if compact { (44.0, 64.0) } else { (86.0, 124.0) };
    let gap = 22.0 * s;
    let accounts = f.app.saved.clone();
    let restored = saved_return_owner(&mut f.app.login.saved_focus, accounts.iter().map(|a| a.steam_id),
        super::handoff::focused(ui.ctx()) && ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard());
    if let Some(owner) = restored {
        bp.focus.current = Some(saved_tile_id(Some(owner), offline));
    }
    let prior_clip = ui.clip_rect();
    let clip = Rect::from_min_max(pos2(f.view.left(), y), f.view.max).intersect(prior_clip);
    let visible_rows = (((clip.height() + gap) / (tile.y + gap)).floor() as usize).max(1);
    let focused_row = (0..count).position(|i| {
        bp.focus.current == Some(saved_tile_id(accounts.get(i).map(|a| a.steam_id), offline))
    }).map(|i| i / per_row);
    let mut first_row = saved_first_row(f.app.login.saved_first_row, focused_row, rows, visible_rows);
    // D-pad already traverses clipped rows. Give touch and mouse users a
    // way to reach those same accounts without adding stops to that route.
    let scroll_key = Id::new(("bp-login-saved-scroll", ui.ctx().viewport_id()));
    let epoch = (offline, s.to_bits(), ts.to_bits(), clip);
    let scroll = login_scroll_delta(ui, scroll_key.with((offline, ts.to_bits())), clip, rows > visible_rows);
    let mut paged = scroll.1;
    if scroll.1 {
        let carry = ui.ctx().data(|d| d.get_temp::<((bool, u32, u32, Rect), f32)>(scroll_key))
            .filter(|(stamp, _)| *stamp == epoch).map_or(0.0, |(_, carry)| carry);
        let (next, carry) = saved_scroll_rows(first_row, rows.saturating_sub(visible_rows),
            carry, scroll.0, (tile.y * 0.22).clamp(24.0, 54.0));
        ui.ctx().data_mut(|d| d.insert_temp(scroll_key, (epoch, carry)));
        f.app.login.bp_forget_confirm = None;
        if next != first_row {
            let target = if next < first_row { next } else { next + visible_rows - 1 };
            first_row = next;
            bp.focus.current = Some(saved_tile_id(accounts.get(target * per_row).map(|a| a.steam_id), offline));
            ui.ctx().request_repaint();
        }
    }
    if rows > visible_rows && avail_w >= 2.0 * (page_sz + page_gap) + 44.0 {
        let page_offset = page_sz * 0.5 + page_gap;
        for (up, icon, x) in [
            (true, icons::CARET_UP, toggle_rect.left() - page_offset),
            (false, icons::CARET_DOWN, toggle_rect.right() + page_offset),
        ] {
            let rect = Rect::from_center_size(pos2(x, toggle_rect.center().y), vec2(page_sz, page_sz));
            let enabled = if up { first_row > 0 } else { first_row + visible_rows < rows };
            let id = Id::unique(("bp-login-page", offline, up));
            if !toggle_clip.contains_rect(rect) { continue; }
            let response = ui.interact(rect, id.with((rect.center().x.to_bits(), rect.center().y.to_bits())), egui::Sense::click());
            if steam_skin {
                let st = if !enabled {
                    zoo::ZooButtonState::Disabled
                } else if response.hovered() {
                    zoo::ZooButtonState::Focused
                } else {
                    zoo::ZooButtonState::Idle
                };
                zoo::paint_zoo_button(&p, rect, icon, st, s);
            } else {
                let color = if !enabled { f.t.text_faint } else if response.hovered() { f.t.accent } else { f.t.text };
                p.rect_filled(rect, paint::radius(12.0 * s), f.t.raised);
                p.text(rect.center(), Align2::CENTER_CENTER, icon, w::font(24.0 * s), color);
            }
            if enabled && response.clicked() && !paged {
                nav_sound::play_input_cue(ui.ctx(), Cue::FocusMove, ui.is_enabled() && ui.is_visible());
                first_row = if up { first_row - 1 } else { first_row + 1 };
                let target = if up { first_row } else { first_row + visible_rows - 1 };
                bp.focus.current = Some(saved_tile_id(accounts.get(target * per_row).map(|a| a.steam_id), offline));
                f.app.login.bp_forget_confirm = None;
                paged = true;
                ui.ctx().request_repaint();
            }
        }
    }
    f.app.login.saved_first_row = first_row;
    let grid_h = rows as f32 * tile.y + (rows.saturating_sub(1)) as f32 * gap;
    let rem_h = (f.view.bottom() - y).max(tile.y);
    if grid_h < rem_h {
        y += (rem_h - grid_h) * 0.35;
    }

    use crate::login::{SavedPick, single_pick};
    let mut picks = Vec::new();
    let mut focused_account = None;
    let mut pointer_forget = false;
    ui.set_clip_rect(clip);
    let p = p.with_clip_rect(clip);

    for row_idx in first_row..rows.min(first_row + visible_rows) {
        let start = row_idx * per_row;
        let end = (start + per_row).min(count);
        let row_count = end - start;
        let row_w = row_count as f32 * tile.x + (row_count.saturating_sub(1)) as f32 * gap;
        let mut rx = f.view.center().x - row_w * 0.5;

        for i in start..end {
            let rect = Rect::from_min_size(pos2(rx, y), tile);
            let tid = saved_tile_id(accounts.get(i).map(|a| a.steam_id), offline);
            let (login_rect, remove_rect) = saved_card_targets(rect, clip, s, !offline && accounts.get(i).is_some());
            let hit = bp.focus.item(ui, tid, login_rect, clip, Place::Page);
            rx += tile.x + gap;
            if steam_skin && hit.focused {
                bp.focus.hide_ring();
            }
            let shown = if steam_skin {
                paint::grow(rect, 1.0 + 0.03 * hit.glow)
            } else {
                paint::grow(rect, 1.0 + 0.05 * hit.glow)
            };
            let r = if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 16.0 * s };
            let avatar_r = if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 14.0 * s };

            if let Some(acc) = accounts.get(i) {
                let armed = f
                    .app
                    .login
                    .bp_forget_confirm
                    .as_ref()
                    .is_some_and(|(name, id, expires)| name == &acc.account_name && *id == acc.steam_id && f.now < *expires);
                if hit.focused {
                    focused_account = Some((&acc.account_name, acc.steam_id));
                }
                if steam_skin {
                    // Official SteamOS `UserContainer`: sharp `#3D4450` `r=2px` square card
                    // with crisp `2px` white highlight border & elevation on focus.
                    if hit.focused {
                        zoo::paint_button_focus_shadow(&p, shown, s);
                    }
                    p.rect_filled(shown, paint::radius(r), SpPalette::GREYNEUTRAL_8);
                    let border_col = if armed {
                        SpPalette::DESTRUCTIVE_RED
                    } else if hit.focused {
                        SpPalette::FOCUS_BG
                    } else {
                        SpPalette::GREYNEUTRAL_9
                    };
                    p.rect_stroke(
                        shown,
                        paint::radius(r),
                        Stroke::new(if armed || hit.focused { (2.0 * s).max(2.0) } else { 1.0 }, border_col),
                        StrokeKind::Inside,
                    );
                } else {
                    paint::shadow(&p, shown, r, s, 0.25 + 0.55 * hit.glow, Color32::from_black_alpha(180));
                    p.rect_filled(shown, paint::radius(r), w::mix(f.t.raised, f.t.surface_hover, hit.glow * 0.6));
                    p.rect_stroke(
                        shown,
                        paint::radius(r),
                        Stroke::new(if armed || hit.focused { 2.0 * s } else { 1.2 * s }, if armed { f.t.danger } else { w::mix(f.t.border, f.t.accent, hit.glow) }),
                        StrokeKind::Inside,
                    );
                }

                let pic = Rect::from_center_size(pos2(shown.center().x, shown.top() + avatar_y * s), vec2(avatar_size * s, avatar_size * s));
                if offline {
                    p.text(pic.center(), Align2::CENTER_CENTER, icons::PLUGS, w::font(48.0 * s), if steam_skin { SpPalette::BLUE_8 } else { f.t.accent });
                } else if !w::paint_cover(ui, pic, &model::art::avatar_full(acc.avatar_hash.as_deref()), paint::radius(avatar_r)) {
                    paint::skeleton(ui, &f.t, pic, paint::radius(avatar_r));
                }

                let name = if acc.persona_name.is_empty() { &acc.account_name } else { &acc.persona_name };
                let name_ink = if steam_skin { SpPalette::HIGH_EMPHASIS } else { f.t.text };
                let sub_ink = if steam_skin { SpPalette::GREYNEUTRAL_11 } else { f.t.text_faint };
                paint::line(&p, pos2(shown.center().x, pic.bottom() + 24.0 * ts), Align2::CENTER_CENTER, name, w::font_semibold(19.0 * ts), name_ink, shown.width() - 20.0 * s);
                if armed {
                    paint::line(&p, pos2(shown.center().x, pic.bottom() + 50.0 * ts), Align2::CENTER_CENTER, t!("Remove from this PC"), w::font_semibold(14.0 * ts), if steam_skin { SpPalette::DESTRUCTIVE_RED } else { f.t.danger }, shown.width() - 16.0 * s);
                } else {
                    paint::line(&p, pos2(shown.center().x, pic.bottom() + 50.0 * ts), Align2::CENTER_CENTER, &acc.account_name, w::font(15.0 * ts), sub_ink, shown.width() - 20.0 * s);
                }

                if offline {
                    if !steam_skin && hit.focused {
                        bp.focus.ring_around(shown, r);
                    }
                    if hit.activated && clip.contains_rect(rect) && !bp.focus.moved && restored.is_none() {
                        nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
                        picks.push(SavedPick::Login(acc.account_name.clone(), acc.steam_id));
                    }
                    continue;
                }
                // Direct touch/mouse remove icon on top-right corner of the tile.
                let x_resp = remove_rect.map(|xr| ui.interact(xr, saved_remove_pointer_id(acc.steam_id, xr), egui::Sense::click()));
                let x_hover = x_resp.as_ref().is_some_and(|r| r.hovered());
                let x_clicked = x_resp.as_ref().is_some_and(|r| r.clicked());
                if let Some(xr) = remove_rect.filter(|_| hit.focused || x_hover || armed) {
                    let xbg = if armed || x_hover {
                        if steam_skin { SpPalette::DESTRUCTIVE_RED } else { f.t.danger }
                    } else if steam_skin {
                        SpPalette::GREYNEUTRAL_2
                    } else {
                        f.t.surface
                    };
                    if steam_skin {
                        let badge = Rect::from_center_size(xr.center(), vec2(28.0 * s, 28.0 * s));
                        p.rect_filled(badge, paint::radius(zoo::BUTTON_RADIUS_CSS * s), xbg);
                    } else {
                        p.circle_filled(xr.center(), 15.0 * s, xbg);
                    }
                    p.text(xr.center(), Align2::CENTER_CENTER, if armed { icons::TRASH } else { icons::X }, w::font(14.0 * s), Color32::WHITE);
                }
                if x_clicked {
                    pointer_forget = true;
                    bp.focus.current = Some(tid);
                    nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
                    picks.push(SavedPick::Forget(acc.account_name.clone(), acc.steam_id));
                } else if hit.activated && clip.contains_rect(rect) {
                    nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
                    picks.push(SavedPick::Login(acc.account_name.clone(), acc.steam_id));
                }
            } else {
                if steam_skin {
                    if hit.focused {
                        zoo::paint_button_focus_shadow(&p, shown, s);
                    }
                    p.rect_filled(shown, paint::radius(r), SpPalette::GREYNEUTRAL_8);
                    p.rect_stroke(
                        shown,
                        paint::radius(r),
                        Stroke::new(if hit.focused { (2.0 * s).max(2.0) } else { 1.0 }, if hit.focused { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_9 }),
                        StrokeKind::Inside,
                    );
                } else {
                    p.rect_filled(shown, paint::radius(r), w::mix(f.t.raised, f.t.surface_hover, hit.glow * 0.6));
                    p.rect_stroke(shown, paint::radius(r), Stroke::new(1.2 * s, w::mix(f.t.border, f.t.accent, hit.glow)), StrokeKind::Inside);
                }
                let pic = Rect::from_center_size(pos2(shown.center().x, shown.top() + avatar_y * s), vec2(avatar_size * s, avatar_size * s));
                p.rect_filled(pic, paint::radius(avatar_r), if steam_skin { SpPalette::GREYNEUTRAL_2 } else { f.t.surface });
                p.text(pic.center(), Align2::CENTER_CENTER, icons::PLUS, w::font(44.0 * s), if steam_skin { if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::BLUE_8 } } else { w::mix(f.t.text_dim, f.t.accent, hit.glow) });
                paint::line(&p, pos2(shown.center().x, pic.bottom() + 26.0 * ts), Align2::CENTER_CENTER, t!("Add account"), w::font_semibold(19.0 * ts), if steam_skin { if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL } } else { f.t.text_dim }, shown.width() - 20.0 * s);
                if hit.activated && clip.contains_rect(rect) {
                    nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
                    picks.push(SavedPick::Add);
                }
            }

            if !steam_skin && hit.focused {
                bp.focus.ring_around(shown, r);
            }
        }
        y += tile.y + gap;
    }

    ui.set_clip_rect(prior_clip);
    let owners = accounts.iter().map(|account| account.steam_id);
    let prior_anchor = saved_anchor_owner(owners.clone(), initial_focus, offline, previous_anchor);
    let anchor = saved_anchor_owner(owners, bp.focus.current, offline, prior_anchor);
    if super::handoff::focused(ui.ctx()) && ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard() {
        ui.ctx().data_mut(|d| {
            if let Some(owner) = anchor {
                d.insert_temp(anchor_key, owner);
            } else {
                d.remove::<u64>(anchor_key);
            }
        });
    }
    if paged {
        // Never dispatch a simultaneous A/X against the newly exposed row.
        return bp.focus.current;
    }

    if !offline && f.x && let Some((name, id)) = focused_account {
        picks.push(SavedPick::Forget(name.clone(), id));
    }
    // A mouse hover can redirect a controller edge before Focus::item
    // reaches the intended tile. Do not arm or act on that other identity.
    if (pointer_forget && (press || f.x))
        || ((press || f.x) && initial_focus != bp.focus.current)
        || ((toggle || f.y) && !picks.is_empty())
        || picks.len() > 1
        || bp.focus.moved
        || restored.is_some()
    {
        f.app.login.bp_forget_confirm = None;
        return bp.focus.current;
    }
    let pick = single_pick(picks, false)
        .filter(|pick| pick.owns_row(f.app.saved.iter().map(|a| (a.account_name.as_str(), a.steam_id))));

    // Disarm if focus moved away from the armed account.
    if let Some((name, owner, _)) = &f.app.login.bp_forget_confirm {
        if focused_account != Some((name, *owner))
            && !matches!(&pick, Some(SavedPick::Forget(a, id)) if a == name && id == owner)
        {
            f.app.login.bp_forget_confirm = None;
        }
    }

    if toggle || (!offline && f.y && f.app.login.bp_forget_confirm.is_none()) {
        f.app.login.saved_focus = anchor;
        f.app.login.toggle_offline();
        f.app.state.last_error = None;
        ui.ctx().request_repaint();
    } else if let Some(SavedPick::Forget(account, owner)) = pick {
        let confirmed = f
            .app
            .login
            .bp_forget_confirm
            .as_ref()
            .is_some_and(|(a, id, expires)| a == &account && *id == owner && f.now < *expires);
        if confirmed {
            clear_saved_anchor(ui.ctx());
            crate::login::forget_saved_account(f.app, &account, owner);
            retire_picker_draft(&mut f.app.login);
            retire_login_ui(bp, f.app);
            ui.ctx().request_repaint();
        } else {
            f.app.login.bp_forget_confirm = Some((account, owner, f.now + FORGET_CONFIRM_SECS));
        }
    } else if let Some(SavedPick::Login(account, owner)) = pick {
        if crate::login::queue_saved_pick(f.app, account, owner) {
            clear_saved_anchor(ui.ctx());
            retire_picker_draft(&mut f.app.login);
            retire_login_ui(bp, f.app);
        }
        ui.ctx().request_repaint();
    } else if matches!(pick, Some(SavedPick::Add)) {
        clear_saved_anchor(ui.ctx());
        f.app.login.open_add_account();
        retire_login_ui(bp, f.app);
    }

    (count > 0).then(|| saved_tile_id(accounts.get(first_row * per_row).map(|a| a.steam_id), offline)).or(Some(toggle_id))
}

#[cfg(test)]
#[test]
fn m29h_login_offline_and_account_picker_scale_scroll_hit() {
    use egui::{Event, Modifiers, PointerButton, RawInput};
    for (size, s) in [(vec2(800.0, 600.0), 0.75), (vec2(1280.0, 720.0), 1.5)] {
        for factor in [1.0, 1.25, 1.5] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), size);
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let cases = [
                "Erneut versuchen und gespeicherte Einstellungen beibehalten",
                "接続を確認し、設定を変更せずにもう一度お試しください",
                "请检查连接后重试并保留当前设置",
            ];
            let labels = [cases[0], cases[1], "", cases[2]];
            let buttons = cases.map(str::to_owned);
            let available = view.width() - 48.0;
            let (toggle, page, gap) = saved_pager_reservation(available, s, true);
            assert!(toggle + 2.0 * (page + gap) <= available + 0.01);
            assert!(page >= 44.0);

            let rows = (7_usize).div_ceil(saved_columns(available, s));
            let (first, residual) = saved_scroll_rows(0, rows.saturating_sub(1), 0.0, -95.0, 45.0);
            assert_eq!(first, 2.min(rows.saturating_sub(1)));
            assert!(residual.is_finite());

            let tile = Rect::from_min_size(pos2(112.0, 90.0), vec2(204.0 * s, 170.0 * s));
            let (login, remove) = saved_card_targets(tile, view, s, true);
            let remove = remove.unwrap();
            assert!(!login.intersect(remove).is_positive());
            let clipped = Rect::from_min_max(pos2(view.left(), tile.top() + 1.0), view.max);
            assert!(saved_card_targets(tile, clipped, s, true).1.is_none());
            assert_eq!(saved_card_targets(tile, view, s, false), (tile, None));

            let p = remove.center();
            let clicked = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let touch = |phase| Event::Touch { device_id: egui::TouchDeviceId(4), id: egui::TouchId(1), phase, pos: p, force: None };
            for (events, expected) in [
                (Vec::new(), false),
                (vec![Event::PointerMoved(p), clicked(true), touch(egui::TouchPhase::Start)], false),
                (vec![clicked(false), touch(egui::TouchPhase::End)], true),
            ] {
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), events, ..Default::default() }, |ui| {
                    let layout = recovery_controls_for_copy(ui.painter(), view, available, s, factor,
                        &buttons, labels, cases[0], true, true, &LoginInk::new(true, &Theme::default()));
                    assert!(layout.button_text.iter().all(|g| !g.elided));
                    assert!(layout.buttons.iter().all(|r| r.height() >= 44.0 && r.left() >= view.left() && r.right() <= view.right()));
                    let back = layout.buttons[2];
                    let offset = recovery_reveal(0.0, layout.scroll_limit(view), view, back);
                    assert!(view.contains_rect(back.translate(vec2(0.0, -offset))));
                    let login_hit = ui.interact(login, Id::new("synthetic-login-body"), egui::Sense::click());
                    let remove_hit = ui.interact(remove, saved_remove_pointer_id(17, remove), egui::Sense::click());
                    assert!(!login_hit.clicked(), "remove cannot sign in to the synthetic account");
                    assert_eq!(remove_hit.clicked(), expected);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w52_saved_back_and_pointer_toggle_restore_the_exact_visible_owner() {
    let online_owner = saved_tile_id(Some(42), false);
    let offline_back = Id::unique(("bp-login-offline", true));
    let anchor = saved_anchor_owner([7, 42, 8].into_iter(), Some(online_owner), false, None);
    assert_eq!(anchor, Some(42));
    let returned = saved_anchor_owner([7, 8, 42].into_iter(), Some(offline_back), true, anchor);
    assert_eq!(returned, Some(42));
    let new_focus = saved_tile_id(Some(8), true);
    assert_eq!(saved_anchor_owner([7, 8, 42].into_iter(), Some(new_focus), true, anchor), Some(8));
    for owners in [[7, 8, 9], [42, 7, 42]] {
        assert_eq!(saved_anchor_owner(owners.into_iter(), Some(offline_back), true, anchor), None);
    }
    // The restored identity is last after the refresh and can’t remain on
    // the prior page when the visible-column budget falls to one.
    let columns = saved_columns(320.0, 1.5);
    assert_eq!(columns, 1);
    assert_eq!(saved_first_row(0, Some(2 / columns), 3, 1), 2);
}

#[cfg(test)]
#[test]
fn w52_offline_return_preserves_only_the_same_saved_tile_through_blur() {
    let mut pending = Some(42);
    for _ in 0..2 {
        assert_eq!(saved_return_owner(&mut pending, [7, 42].into_iter(), false), Some(42));
        assert_eq!(pending, Some(42));
    }
    assert_eq!(saved_return_owner(&mut pending, [42, 7].into_iter(), true), Some(42));
    assert_eq!(saved_return_owner(&mut pending, [42, 7].into_iter(), true), None);
    for stale in [[7, 8], [42, 42]] {
        let mut pending = Some(42);
        assert_eq!(saved_return_owner(&mut pending, stale.into_iter(), false), None);
        assert_eq!(pending, None);
    }
}

#[cfg(test)]
#[test]
fn w52_expired_offline_picker_back_and_empty_account_list_keep_safe_copy() {
    use crate::offline_ui::SignInNotice::Expired;
    let mut login = crate::login::LoginForm::default();
    login.sign_in_notice = Some(Expired);
    login.saved_focus = Some(42);
    login.toggle_offline();
    assert!(login.offline_picker());
    // Same B route as the UI: do not re-target an invalid/missing owner.
    login.saved_focus = saved_anchor_owner([42].into_iter(), Some(saved_tile_id(Some(42), true)), true, None);
    login.toggle_offline();
    assert!(!login.offline_picker());
    assert_eq!(login.saved_focus, Some(42));
    assert_eq!(saved_picker_reason(None, login.sign_in_notice), Some(Expired.label()));

    // The account may disappear while the offline picker is up. No active
    // tile remains, but the notice and explicit Back route still work.
    login.toggle_offline();
    assert_eq!(saved_return_owner(&mut login.saved_focus, std::iter::empty(), true), None);
    login.toggle_offline();
    assert!(!login.offline_picker());
    assert_eq!(login.saved_focus, None);
    assert_eq!(saved_picker_reason(None, login.sign_in_notice), Some(Expired.label()));
}

#[cfg(test)]
#[test]
fn w52_expired_offline_picker_paints_localized_notice_and_room_for_back_at_150() {
    use crate::offline_ui::SignInNotice::*;
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 618.0));
    let (s, compact) = saved_layout(view.width(), view.height(), 1.5, true);
    assert_eq!(s, 1.5);
    assert!(compact);
    for lang in i18n::Lang::ALL {
        for status in [Expired, Interrupted, Restored] {
            let reason = i18n::tr_for_language(lang, status.key());
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                let back_y = (6.0 + 36.0 + 26.0) * s;
                let back_h = (46.0 * s).max(42.0);
                let back = Rect::from_min_size(pos2(39.0, back_y), vec2(348.0 * s, back_h));
                let banner_top = back_y + (50.0 * s).max(back_h + 6.0);
                let banner = saved_picker_banner(ui.painter(), pos2(view.center().x, banner_top),
                    view.width(), s, Color32::WHITE, reason);
                assert!(view.contains_rect(back));
                assert!(view.contains_rect(banner) && back.bottom() < banner.top());
                assert!(banner.bottom() + (8.0 + 8.0 + 154.0) * s <= view.bottom());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                if t.galley.job.text.contains(reason) && !t.galley.elided)));
        }
    }
}

#[cfg(test)]
#[test]
fn w52_local_offline_notice_precedes_old_error_and_reserves_a_complete_tile() {
    use crate::login::RecoveryNotice::*;
    for notice in [QueueRejected, CacheUnavailable, AccountChanged] {
        let text = saved_picker_reason(Some(notice), None);
        assert_eq!(text.as_deref(), Some(notice.label()));
        assert_eq!(saved_picker_reason(Some(notice), Some(crate::offline_ui::SignInNotice::Expired)), text);
    }
    assert_eq!(saved_picker_reason(None, None), None);
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let reason = "Connexion hors ligne indisponible. Повторите попытку. 请重试。";
    for (scale, height) in [(1.0, 412.0), (1.25, 515.0), (1.42, 585.0), (1.5, 618.0), (1.5, 364.0)] {
        let width = if height == 364.0 { 380.0 } else { 400.0 * scale };
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
        let (s, compact) = saved_layout(view.width(), view.height(), scale,
            saved_picker_reason(Some(CacheUnavailable), None).is_some());
        assert!(compact);
        if height > 364.0 { assert_eq!(s, scale); }
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let top = (6.0 + 36.0 + 26.0) * s + (50.0 * s).max((46.0 * s).max(42.0) + 6.0);
            let banner = saved_picker_banner(ui.painter(), pos2(view.center().x, top), view.width(), s,
                Color32::WHITE, reason);
            assert!(view.contains_rect(banner));
            assert!(banner.bottom() + (8.0 + 8.0 + 154.0) * s <= view.bottom());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
            if t.galley.job.text.contains(reason) && t.galley.rows.len() > 1 && !t.galley.elided)));
    }
}

#[cfg(test)]
#[test]
fn saved_grid_stays_still_on_hover_and_clamps_when_accounts_change() {
    assert_eq!(saved_first_row(1, Some(1), 5, 2), 1);
    assert_eq!(saved_first_row(1, Some(3), 5, 2), 2);
    assert_eq!(saved_first_row(2, Some(1), 5, 2), 1);
    assert_eq!(saved_first_row(3, None, 1, 2), 0);
    assert_eq!(saved_first_row(3, None, 0, 1), 0);
}

#[cfg(test)]
#[test]
fn saved_account_error_keeps_identity_and_remove_warning_visible() {
    let (s, compact) = saved_layout(772.0, 364.0, 1.35, true);
    assert!(compact);
    assert!((126.0 + 104.0 + 154.0) * s < 364.0);
    let cols = saved_columns(772.0, s);
    assert_eq!(cols, 3);
    assert_eq!(saved_adjacent(1, 8, cols, false), Some(4));
    assert_eq!(saved_layout(1184.0, 648.0, 1.0, true), (1.0, false));
}

#[cfg(test)]
#[test]
fn saved_account_grid_visits_hidden_rows_before_the_fixed_header() {
    let cols = saved_columns(1184.0, 1.0);
    assert_eq!(cols, 5);
    assert_eq!(saved_adjacent(12, 16, cols, true), Some(7));
    assert_eq!(saved_adjacent(7, 16, cols, true), Some(2));
    assert_eq!(saved_adjacent(2, 16, cols, true), None);
    assert_eq!(saved_adjacent(14, 16, cols, false), Some(15));
    assert_eq!(saved_adjacent(15, 16, cols, true), Some(12));
    assert_eq!(saved_adjacent(15, 16, cols, false), Some(15));
    assert_eq!(saved_adjacent(2, 3, 1, true), Some(1));
    // A single centered tile in a four-column grid used to jump to
    // the toggle instead of the preceding row.
    assert_eq!(saved_adjacent(8, 9, 4, true), Some(5));
    assert_eq!(saved_adjacent(8, 8, 4, true), None);
    assert_eq!(saved_adjacent(0, 0, 0, false), None);
}

// ---------- 6. Sign-in form + QR ----------

#[cfg(test)]
mod qr_failure_tests {
    use crate::login::{QrFailure, qr_failure};

    #[test]
    fn no_saved_sign_in_and_no_connection_never_claim_expiry() {
        for message in [
            "request timed out", "no Steam servers available", "disconnected from Steam",
            "websocket: connection failed", "http: failed", "io: connection refused",
            "Steam is temporarily unavailable (detail)", "Server busy, try again",
        ] {
            assert_eq!(qr_failure(Some(message), false), QrFailure::FirstConnection);
            assert_eq!(qr_failure(Some(message), true), QrFailure::Connection);
        }
    }

    #[test]
    fn only_an_explicit_expiry_can_report_an_expired_code() {
        for has_saved in [false, true] {
            assert_eq!(qr_failure(Some("The login session expired, try again"), has_saved), QrFailure::Expired);
            assert_eq!(qr_failure(Some("The login session expired, try again (detail)"), has_saved), QrFailure::Expired);
            assert_eq!(qr_failure(Some("Login cancelled"), has_saved), QrFailure::Cancelled);
            for msg in [None, Some(""), Some("Unknown failure"), Some("The login session expired, try again later")] {
                assert_eq!(qr_failure(msg, has_saved), QrFailure::Other);
            }
        }
    }
}

fn login_form_scale(width: f32, height: f32, requested: f32) -> f32 {
    // 360 + 48 + 320 for fields, gap, QR. The last button ends at 404
    // with an error row. Keep a little room for the focus ring.
    requested.min(width.max(1.0) / 740.0).min(height.max(1.0) / 416.0)
}

fn login_form_scale_for_skin(width: f32, height: f32, requested: f32, steam_skin: bool) -> f32 {
    if !steam_skin {
        return login_form_scale(width, height, requested);
    }
    // Account for official `#181A21` `FormContainer` padding (`24px 32px` -> +64w, +48h).
    requested
        .min(width.max(1.0) / (740.0 + 2.0 * LOGIN_FORM_CONTAINER_PAD_X_CSS))
        .min(height.max(1.0) / (416.0 + 2.0 * LOGIN_FORM_CONTAINER_PAD_Y_CSS))
}

struct LoginFormMeasure {
    scale: f32,
    pad_y: f32,
    total_w: f32,
    form_w: f32,
    error: Option<(String, std::sync::Arc<egui::Galley>, f32)>,
    remember_h: f32,
    sign_h: f32,
    secondary_h: f32,
    qr_card_h: f32,
    form_extent: f32,
    content_h: f32,
    top: f32,
}

fn login_form_measure(p: &egui::Painter, width: f32, height: f32, requested: f32,
    steam_skin: bool, osk_open: bool, error: Option<&str>, color: Color32) -> LoginFormMeasure {
    let measure = |s: f32| {
        let pad_x = if steam_skin { LOGIN_FORM_CONTAINER_PAD_X_CSS * s } else { 0.0 };
        let pad_y = if steam_skin { LOGIN_FORM_CONTAINER_PAD_Y_CSS * s } else { 0.0 };
        let total_w = (width-2.0*pad_x).max(1.0).min(if steam_skin {920.0*s}else{1000.0*s});
        let form_w = (total_w-368.0*s).max(360.0*s);
        let error = error.map(|e| login_error_galley(p,e,form_w,s,color));
        let error_h = error.as_ref().map_or(4.0*s, |(_,_,h)| *h);
        let remember_h = if height >= 440.0 && !osk_open { (42.0*s).max(42.0) } else {32.0*s};
        let sign_h = (52.0*s).max(42.0);
        let secondary_h = (46.0*s).max(42.0);
        // Exact draws: heading, two fields, remember, error, two actions.
        // The former CSS-only estimate missed the two physical hit floors.
        let form_extent = 244.0*s + remember_h + error_h + sign_h + secondary_h;
        // QR refresh is centered 42 CSS below the 224-CSS image. Its hit
        // floor is the same as the left secondary button. Keep the original
        // card height unless this measured control requires more.
        let qr_card_h = (370.0*s).max((if steam_skin {314.0}else{324.0})*s + secondary_h*0.5);
        let qr_extent = qr_card_h + if steam_skin {0.0}else{12.0*s};
        // Preserve the existing stock 404-CSS content extent and its 16-CSS
        // no-error bottom breathing room, only expanding for measured ink
        // and actual controls. The outer fitter scales this measured extent.
        let content_h = (404.0*s).max(form_extent+16.0*s).max(qr_extent);
        let min_top = pad_y + if osk_open {14.0*s}else{12.0*s};
        let top = if osk_open {min_top}else{((height-content_h)*0.5).max(min_top)};
        LoginFormMeasure { scale:s,pad_y,total_w,form_w,error,remember_h,sign_h,secondary_h,
            qr_card_h,form_extent,content_h,top }
    };
    let fits = |m: &LoginFormMeasure| m.top + m.content_h + m.pad_y <= height;
    let base = login_form_scale_for_skin(width, height, requested, steam_skin);
    let initial = measure(base);
    if fits(&initial) { return initial; }
    // Re-measure the actual shaped error for every candidate instead of
    // assuming linear text metrics. Bisection is bounded and only needed
    // when the requested form does not fit.
    let mut lo = 0.0;
    let mut hi = base;
    let mut best = None;
    for _ in 0..14 {
        let mid = (lo+hi)*0.5;
        let candidate = measure(mid);
        if fits(&candidate) { lo=mid;best=Some(candidate); }
        else {hi=mid;}
    }
    // A physically impossible viewport cannot shrink below the existing
    // minimum action sizes. Retain the original layout in that case; the
    // existing complete-visible-hit fence still forbids clipped submission.
    best.unwrap_or(initial)
}

fn login_error_galley(p: &egui::Painter, error: &str, width: f32, s: f32,
    color: Color32) -> (String, std::sync::Arc<egui::Galley>, f32) {
    let message = format!("{}  {}", icons::WARNING, recovery_reason(&crate::login::login_error_text(error)));
    // Native text T is independent of responsive form scale. Shape the
    // actual larger diagnostic during every fitter pass, not after placing
    // the sign-in and secondary actions.
    let factor = settings_paint::text_scale_factor(settings_paint::native_text_scale_pct(p.ctx()));
    let mut job = egui::text::LayoutJob::simple(message.clone(), w::font(16.0 * s * factor), color, width.max(1.0));
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = 3;
    job.wrap.overflow_character = Some('…');
    let galley = p.layout_job(job);
    let height = (26.0 * s).max(galley.size().y + 5.0 * s);
    (message, galley, height)
}

fn login_form_container_rect(left: f32, top_y: f32, total_w: f32, content_h: f32, s: f32) -> Rect {
    let pad_x = LOGIN_FORM_CONTAINER_PAD_X_CSS * s;
    let pad_y = LOGIN_FORM_CONTAINER_PAD_Y_CSS * s;
    Rect::from_min_max(
        pos2(left - pad_x, top_y - pad_y),
        pos2(left + total_w + pad_x, top_y + content_h + pad_y),
    )
}

fn paint_steam_form_container(p: &egui::Painter, rect: Rect, s: f32) {
    let cr = paint::radius(LOGIN_FORM_CONTAINER_RADIUS_CSS * s);
    p.rect_filled(rect, cr, LOGIN_FORM_CONTAINER_BG);
    p.rect_stroke(rect, cr, Stroke::new(1.0, SpPalette::FIELD_SEPARATOR), StrokeKind::Inside);
}

#[cfg(test)]
#[test]
fn w47_login_input_visit_blocks_old_screen_and_mixed_enter() {
    let (first, armed) = LoginInputPaint::observe(None, 10, LoginScreen::Form, 1);
    assert!(!armed);
    let (same, armed) = LoginInputPaint::observe(Some(first), 10, LoginScreen::Form, 1);
    assert!(!armed);
    let (live, armed) = LoginInputPaint::observe(Some(same), 10, LoginScreen::Form, 2);
    assert!(armed && login_enter_isolated(true, armed, false, false, false));
    assert!(!login_enter_isolated(true, armed, true, false, false)); // Tab then Enter
    assert!(!login_enter_isolated(true, armed, false, true, false)); // toggle/direction
    assert!(!login_enter_isolated(true, armed, false, false, true)); // QR pointer edge
    let (next, armed) = LoginInputPaint::observe(Some(live), 11, LoginScreen::Form, 3);
    assert!(!armed && !login_enter_isolated(true, armed, false, false, false));
    let (splash, armed) = LoginInputPaint::observe(Some(next), 11, LoginScreen::Splash, 4);
    assert!(!armed);
    let (_, armed) = LoginInputPaint::observe(Some(splash), 11, LoginScreen::Splash, 8);
    assert!(!armed, "hidden visit cannot reuse an input witness");
}

#[cfg(test)]
#[test]
fn w47_long_login_error_is_measured_before_short_form_actions() {
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let text = "Fixture extremely long diagnostic without any real account or credentials ".repeat(6);
        for steam in [false, true] {
            for requested in [1.0, 1.25, 1.42, 1.5] {
                for (width, height) in [(772.0,364.0),(640.0,320.0),(1184.0,648.0)] {
                    let measured = login_form_measure(ui.painter(),width,height,requested,steam,false,Some(&text),Color32::WHITE);
                    let s = measured.scale;
                    let (_,galley,error_h) = measured.error.as_ref().unwrap();
                    assert!(galley.rows.len() > 1 && galley.rows.len() <= 3);
                    assert!(galley.size().x <= measured.form_w + 1.0 && *error_h >= galley.size().y);
                    assert!(measured.content_h + 2.0*measured.pad_y <= height);
                    assert!(measured.sign_h >= 42.0 && measured.secondary_h >= 42.0);
                    // Independently reconstruct the original actual draw order;
                    // the fitter must preserve all controls and their hit floors.
                    let bottom = measured.top + 50.0*s + 22.0*s + 54.0*s + 12.0*s
                        + 22.0*s + 54.0*s + 10.0*s + measured.remember_h + 8.0*s
                        + *error_h + measured.sign_h + 12.0*s + measured.secondary_h;
                    assert!(bottom <= height, "short form controls must fit");
                    assert!(bottom <= measured.top + measured.content_h);
                    assert!(measured.top + measured.content_h + measured.pad_y <= height);
                    // The same fitter is used when the visible container is
                    // reduced by the keyboard and top-aligned.
                    let keyboard = login_form_measure(ui.painter(),width,height,requested,steam,true,Some(&text),Color32::WHITE);
                    assert!(keyboard.top + keyboard.form_extent <= height);
                    assert!(keyboard.top + keyboard.content_h + keyboard.pad_y <= height);
                }
            }
        }
    });
    crate::test_textures::finish_frame(&ctx, &mut output);
}


#[cfg(test)]
#[test]
fn m56w_form_error_text_scale_remeasures_ink_before_actions() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let mut checks = Vec::new();
    // Synthetic multilingual feedback; never use an actor/account payload.
    for text in [
        "Bitte versuchen Sie es erneut. Die Verbindung konnte nicht hergestellt werden. ".repeat(4),
        "接続に失敗しました。もう一度お試しください。通信が途切れています。".repeat(5),
        "当前连接暂时不可用。请稍后重新尝试，所有本地设置均保持不变。".repeat(5),
    ] {
        for pct in [100_u8, 125, 150, 100] {
            settings_paint::publish_native_text_scale(&ctx, pct);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let painter = ui.painter();
                for steam in [false, true] {
                    for osk in [false, true] {
                        for (width, height) in [(640.0, 320.0), (772.0, 364.0), (1184.0, 648.0)] {
                            let m = login_form_measure(painter, width, height, 1.5, steam, osk, Some(&text), Color32::WHITE);
                            let s = m.scale;
                            let (_, g, error_h) = m.error.as_ref().unwrap();
                            // The measured galley is the actual draw_form paint input.
                            let error_top = m.top + 232.0*s + m.remember_h;
                            let sign_top = error_top + *error_h;
                            let sign = Rect::from_min_size(pos2(0.0, sign_top), vec2(m.form_w, m.sign_h));
                            let secondary = Rect::from_min_size(pos2(0.0, sign.bottom()+12.0*s), vec2(m.form_w, m.secondary_h));
                            let error_ink = Rect::from_min_size(pos2(0.0, error_top),g.size());
                            painter.galley(error_ink.min - g.rect.min.to_vec2(), g.clone(), Color32::WHITE);
                            checks.push((pct, steam, osk, width, height,
                                g.job.sections[0].format.font_id.size / s,
                                g.rows.len(), error_ink.right(), m.form_w,
                                error_ink.bottom(), sign.top(),
                                secondary.bottom(), m.top+m.content_h,
                                m.top+m.content_h+m.pad_y,
                                m.sign_h, m.secondary_h));
                        }
                    }
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }
    assert_eq!(checks.len(), 144);
    for (pct, steam, osk, width, height, nominal, rows, ink_right, form_w, ink_bottom,
        sign_top, sec_bottom, content_bottom, outer_bottom, sign_h, sec_h) in checks {
        assert!((nominal-16.0*f32::from(pct)/100.0).abs() < 0.001,
            "native text scale lost: {pct}% nominal {nominal}, skin {steam}, keyboard {osk}, {width}x{height}");
        assert!(rows > 1 && rows <= 3);
        assert!(ink_right <= form_w+1.0 && ink_bottom <= sign_top);
        assert!(sec_bottom <= content_bottom && outer_bottom <= height);
        assert!(sign_h >= 42.0 && sec_h >= 42.0);
    }
}

#[cfg(test)]
#[test]
fn qr_form_fits_refresh_and_saved_account_buttons_in_short_views() {
    for (w, h, requested) in [(772.0, 364.0, 1.35), (640.0, 320.0, 1.0), (1184.0, 648.0, 1.0)] {
        let s = login_form_scale(w, h, requested);
        assert!(s <= requested && 728.0 * s <= w && 404.0 * s < h);
    }
    assert_eq!(login_form_scale(1184.0, 648.0, 1.0), 1.0);
}

fn draw_form(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, phase: &Phase) -> Option<Id> {
    let steam_skin = bp.is_steam_skin();
    let ink = LoginInk::new(steam_skin, &f.t);
    let p = ui.painter().clone();
    let busy = !f.app.login.password_form_editable();
    let ready = !f.app.login.account.trim().is_empty() && !f.app.login.password.is_empty();
    let osk_open = f.app.login.bp_osk_open;

    // Measure the exact paint inputs once outside Context data locks. The
    // same geometry drives every field, action and the enclosing QR panel.
    let measured = login_form_measure(&p, f.view.width()-2.0*f.pad, f.view.height(), f.s,
        steam_skin, osk_open, f.app.login.sign_in_notice.map(crate::offline_ui::SignInNotice::key)
            .or(f.app.login.password_error.as_deref()), ink.danger);
    f.s = measured.scale;
    let s = measured.scale;
    let total_w = measured.total_w;
    let form_w = measured.form_w;
    let qr_col_w = 320.0 * s;
    let col_gap = 48.0 * s;
    let left = f.view.center().x - total_w * 0.5;
    let right_x = left + form_w + col_gap;
    let content_h = measured.content_h;
    let top_y = f.view.top() + measured.top;
    let error = measured.error;

    if steam_skin {
        // Official `sp.js@374255` `FormContainer` (`bg=#181A21`, `r=4px`, `pad=24px 32px`)
        // wrapping BOTH left `LoginForm` and right `QRSection` (`SideBySide`).
        let container = login_form_container_rect(left, top_y, total_w, content_h, s);
        paint_steam_form_container(&p, container, s);
        let div_x = left + form_w + col_gap * 0.5;
        p.vline(
            div_x,
            (top_y + 8.0 * s)..=(top_y + content_h - 8.0 * s),
            Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
    }

    // Left column: account, password, remember me, sign in, keyboard toggle, saved accounts.
    let mut y = top_y;
    let mut form_retargeted = false;
    paint::line(&p, pos2(left, y), Align2::LEFT_TOP, t!("Sign in"), w::font_bold(36.0 * s), ink.text, form_w);
    y += 50.0 * s;

    paint::line(&p, pos2(left, y), Align2::LEFT_TOP, t!("Sign in with account name"), w::font_medium(17.0 * s), ink.dim, form_w);
    y += 22.0 * s;
    let acc_r = Rect::from_min_size(pos2(left, y), vec2(form_w, 54.0 * s));
    let acc_active = f.app.login.osk_field != Some(LoginField::Password)
        && (osk_open || bp.focus.current == Some(form_account_id()));
    let (acc_act, acc_foc) = {
        let fr: &Frame = &*f;
        let acc_caret = if acc_active { bp.osk.caret } else { fr.app.login.account.chars().count() };
        text_box(bp, ui, fr, form_account_id(), acc_r, &fr.app.login.account, t!("Account"), false, acc_active, acc_caret, acc_active && bp.osk.selected_all)
    };
    if !busy && (acc_act || (!osk_open && acc_foc && f.x)) {
        form_retargeted = true;
        f.app.login.osk_field = Some(LoginField::Account);
        f.app.login.bp_osk_open = true;
        bp.osk.reset_focus();
    }
    y += 54.0 * s + 12.0 * s;

    paint::line(&p, pos2(left, y), Align2::LEFT_TOP, t!("Password"), w::font_medium(17.0 * s), ink.dim, form_w);
    y += 22.0 * s;
    let pass_r = Rect::from_min_size(pos2(left, y), vec2(form_w, 54.0 * s));
    let pass_active = f.app.login.osk_field == Some(LoginField::Password)
        && (osk_open || bp.focus.current == Some(form_password_id()));
    let (pass_act, pass_foc) = {
        let fr: &Frame = &*f;
        let pass_caret = if pass_active { bp.osk.caret } else { fr.app.login.password.chars().count() };
        text_box(bp, ui, fr, form_password_id(), pass_r, &fr.app.login.password, t!("Password"), true, pass_active, pass_caret, pass_active && bp.osk.selected_all)
    };
    if !busy && (pass_act || (!osk_open && pass_foc && f.x)) {
        form_retargeted = true;
        f.app.login.osk_field = Some(LoginField::Password);
        f.app.login.bp_osk_open = true;
        bp.osk.reset_focus();
    }
    y += 54.0 * s + 10.0 * s;

    let rem_h = measured.remember_h;
    let rem_r = Rect::from_min_size(pos2(left, y), vec2(form_w, rem_h));
    let rem_hit = bp.focus.item(ui, form_remember_id(), rem_r, f.view, Place::Page);
    let remember = f.app.login.remember_me();
    if steam_skin {
        if rem_hit.focused {
            bp.focus.hide_ring();
        }
        zoo::paint_field_card(&p, rem_r, rem_hit.focused, s);
        let box_r = Rect::from_center_size(pos2(rem_r.left() + 20.0 * s, rem_r.center().y), vec2(zoo::CHECKBOX_SIZE_CSS * s, zoo::CHECKBOX_SIZE_CSS * s));
        zoo::paint_zoo_checkbox(&p, box_r, remember, rem_hit.focused, s);
        paint::line(
            &p,
            pos2(box_r.right() + 12.0 * s, rem_r.center().y),
            Align2::LEFT_CENTER,
            t!("Remember me"),
            w::font_medium(16.0 * s),
            if rem_hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL },
            (form_w - 48.0 * s).max(40.0),
        );
    } else {
        p.rect_filled(rem_r, paint::radius(9.0 * s), w::mix(f.t.surface, f.t.raised, 0.25 + 0.5 * rem_hit.glow));
        let box_r = Rect::from_center_size(pos2(rem_r.left() + 18.0 * s, rem_r.center().y), vec2(20.0 * s, 20.0 * s));
        p.rect_filled(box_r, paint::radius(5.0 * s), if remember { f.t.accent } else { f.t.surface });
        p.rect_stroke(box_r, paint::radius(5.0 * s), Stroke::new(1.5 * s, f.t.accent), StrokeKind::Inside);
        if remember {
            p.text(box_r.center(), Align2::CENTER_CENTER, icons::CHECK, w::font(15.0 * s), f.t.on_accent);
        }
        paint::line(&p, pos2(box_r.right() + 12.0 * s, rem_r.center().y), Align2::LEFT_CENTER, t!("Remember me"), w::font_medium(16.0 * s), f.t.text_dim, (form_w - 48.0 * s).max(40.0));
        if rem_hit.focused {
            bp.focus.ring_around(rem_r, 9.0 * s);
        }
    }
    if rem_hit.activated && !bp.focus.moved && !busy {
        form_retargeted = true;
        nav_sound::play_input_cue(ui.ctx(), Cue::Confirm, ui.is_enabled() && ui.is_visible());
        f.app.login.toggle_remember_me();
        f.app.client.send(client::Command::SetRememberLogin(f.app.login.remember_me()));
    }
    y += rem_h + 8.0 * s;

    if let Some((message, galley, height)) = error {
        paint::line_galley(&p.with_clip_rect(f.view), pos2(left, y),
            Align2::LEFT_TOP, &message, galley, ink.danger);
        y += height;
    } else {
        y += 4.0 * s;
    }

    let sign_label = if busy { t!("Signing in…") } else { t!("Sign in") };
    let sign_h = measured.sign_h;
    let sign_r = Rect::from_min_size(pos2(left, y), vec2(form_w, sign_h));
    let sign_kind = if ready && !busy { Kind::Primary } else { Kind::Muted };
    let sign_clicked = pill_btn(bp, ui, f, form_signin_id(), sign_r, None, sign_label, sign_kind);
    y += sign_h + 12.0 * s;

    // Secondary action row: Keyboard toggle + Saved accounts.
    let sec_h = measured.secondary_h;
    let mut kbd_w = (paint::text_width(&p, t!("Keyboard"), w::font_semibold(17.0 * s)) + 38.0 * s).max(140.0 * s);
    if !f.app.saved.is_empty() {
        kbd_w = kbd_w.min(form_w * 0.45);
    }
    let kbd_r = Rect::from_min_size(pos2(left, y), vec2(kbd_w, sec_h));
    if compact_btn(bp, ui, f, form_osk_btn_id(), kbd_r, None, t!("Keyboard"), osk_open) && !busy {
        form_retargeted = true;
        f.app.login.bp_osk_open = !f.app.login.bp_osk_open;
        if f.app.login.bp_osk_open {
            bp.osk.reset_focus();
        }
    }
    if !f.app.saved.is_empty() {
        let saved_w = (paint::text_width(&p, t!("Saved accounts"), w::font_semibold(17.0 * s)) + 44.0 * s)
            .max(180.0 * s).min(form_w - kbd_w - 12.0 * s);
        let saved_r = Rect::from_min_size(pos2(kbd_r.right() + 12.0 * s, y), vec2(saved_w, sec_h));
        if compact_btn(bp, ui, f, form_saved_btn_id(), saved_r, Some(icons::USERS), t!("Saved accounts"), false) {
            if let Some(cmd) = f.app.login.back_to_saved() {
                f.app.client.send(cmd);
            }
            retire_login_ui(bp, f.app);
            ui.ctx().request_repaint();
            return None;
        }
    }

    // Right column: QR section (embedded inside `FormContainer` on SteamGameMode;
    // standalone card on AuroraDefault).
    let card_r = Rect::from_min_size(pos2(right_x, top_y + if steam_skin { 0.0 } else { 12.0 * s }), vec2(qr_col_w, if steam_skin { content_h } else { measured.qr_card_h }));
    let qr_inner_r = if steam_skin { zoo::CARD_RADIUS_CSS * s } else { 14.0 * s };
    if steam_skin {
        paint::line(
            &p,
            pos2(card_r.center().x, card_r.top() + 14.0 * s),
            Align2::CENTER_TOP,
            t!("Or sign in with QR"),
            w::font_bold(17.0 * s),
            SpPalette::BLUE_8,
            qr_col_w - 16.0 * s,
        );
    } else {
        p.rect_filled(card_r, paint::radius(18.0 * s), f.t.raised.gamma_multiply(0.85));
        p.rect_stroke(card_r, paint::radius(18.0 * s), Stroke::new(1.0 * s, f.t.border), StrokeKind::Inside);
        paint::line(&p, pos2(card_r.center().x, card_r.top() + 24.0 * s), Align2::CENTER_TOP, t!("Or sign in with QR"), w::font_semibold(19.0 * s), f.t.text, qr_col_w - 24.0 * s);
    }
    let qr_side = 224.0 * s;
    let qr_top = card_r.top() + if steam_skin { 48.0 * s } else { 58.0 * s };
    let qr_r = Rect::from_center_size(pos2(card_r.center().x, qr_top + qr_side * 0.5), vec2(qr_side, qr_side));
    let issue = f.app.login.qr.failure();
    match issue {
        Some(reason) => {
            p.rect_filled(qr_r, paint::radius(qr_inner_r), if steam_skin { SpPalette::GREYNEUTRAL_2 } else { f.t.surface });
            let (title, detail) = reason.labels();
            let center = qr_r.center() - vec2(0.0, if detail.is_some() { 38.0 * s } else { 0.0 });
            let icon = if detail.is_some() { icons::PLUGS } else { icons::QR };
            p.text(center - vec2(0.0, 18.0 * s), Align2::CENTER_CENTER, icon, w::font(44.0 * s), ink.faint);
            let font = w::font_medium(15.0 * s);
            let width = paint::text_width(&p, title, font.clone()).min(qr_side - 20.0 * s);
            paint::wrapped(&p, center + vec2(-width * 0.5, 12.0 * s), title, font, ink.dim, width, 2);
            if let Some(text) = detail {
                let at = pos2(qr_r.left() + 12.0 * s, qr_r.center().y + 18.0 * s);
                paint::wrapped(&p, at, text, w::font(15.0 * s), ink.dim, qr_side - 24.0 * s, 4);
            }
        }
        None if f.app.login.qr.visible(phase) => {
            crate::login::draw_qr(ui, &f.app.login.qr, qr_r);
        }
        None => paint::skeleton(ui, &f.t, qr_r, paint::radius(qr_inner_r)),
    }

    if issue.is_some() && !f.app.login.submitted {
        let ref_h = (46.0 * s).max(42.0);
        let ref_r = Rect::from_center_size(pos2(card_r.center().x, qr_r.bottom() + 42.0 * s), vec2(qr_col_w - 32.0 * s, ref_h));
        if compact_btn(bp, ui, f, form_qr_refresh_id(), ref_r, Some(icons::REFRESH), t!("Get a new code"), false)
            && !bp.focus.moved && let Some(cmd) = f.app.login.request_qr(phase, true)
        {
            form_retargeted = true;
            wipe_qr_challenge(&mut f.app.state.phase);
            f.app.state.last_error = None;
            bp.focus.current = None;
            send_interactive(f.app, cmd);
            ui.ctx().request_repaint();
        }
    } else if f.app.login.qr.visible(phase) {
        paint::wrapped(
            &p,
            pos2(card_r.left() + 24.0 * s, qr_r.bottom() + 18.0 * s),
            t!("Use the Steam Mobile App to sign in with a QR code"),
            w::font(15.0 * s),
            ink.dim,
            qr_col_w - 48.0 * s,
            2,
        );
    }

    // Draw all mutually exclusive choices first. Saved accounts returns
    // early, QR refresh/field change takes its own edge, and a clipped or
    // moved button is never a password submission.
    if sign_clicked && ready && !busy && !form_retargeted && !bp.focus.moved
        && f.app.login.password_form_editable() && !f.app.login.bp_osk_open
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && super::handoff::focused(ui.ctx()) && ui.clip_rect().intersect(f.view).contains_rect(sign_r)
    {
        let cmd = f.app.login.submit_password();
        send_interactive(f.app, cmd);
    }
    Some(if f.app.login.account.is_empty() {
        form_account_id()
    } else {
        form_password_id()
    })
}

#[cfg(test)]
mod login_focus_safety_tests {
    use super::*;

    #[test]
    fn splash_offline_and_cancel_controls_stay_focusable_and_within_view() {
        let ctx = egui::Context::default();
        for (view, pad, s, y, off_w, cancel_w, move_dir) in [
            (Rect::from_min_size(pos2(0.0, 0.0), vec2(772.0, 364.0)), 24.0, 1.0, 260.0, 240.0, 180.0, Dir::Right),
            (Rect::from_min_size(pos2(0.0, 0.0), vec2(380.0, 364.0)), 24.0, 0.9, 220.0, 260.0, 180.0, Dir::Down),
        ] {
            let (Some(off_r), cancel_r) = splash_action_layout(view, pad, s, y, Some(off_w), cancel_w) else {
                panic!("expected offline button rect");
            };
            assert!(view.contains_rect(off_r), "offline rect out of view: {off_r:?} not in {view:?}");
            assert!(view.contains_rect(cancel_r), "cancel rect out of view: {cancel_r:?} not in {view:?}");
            let mut focus = super::super::focus::Focus::default();
            let ids = [splash_offline_id(), splash_cancel_id()];
            for (dir, press, expected_focus, expected_selected) in [
                (None, false, ids[0], None),
                (Some(move_dir), false, ids[1], None),
                (None, true, ids[1], Some(ids[1])),
            ] {
                let mut selected = None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    focus.begin(ui, dir, press);
                    if focus.item(ui, ids[0], off_r, view, Place::Page).activated {
                        selected = Some(ids[0]);
                    }
                    if focus.item(ui, ids[1], cancel_r, view, Place::Page).activated {
                        selected = Some(ids[1]);
                    }
                    focus.end(&ids, exit_bp_id());
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                assert_eq!(focus.current, Some(expected_focus));
                assert_eq!(selected, expected_selected);
            }
        }
    }

    #[test]
    fn cancelling_guard_or_refreshing_qr_lands_on_safe_focusable_control() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        let mut focus = super::super::focus::Focus::default();
        focus.current = Some(guard_cancel_id());
        // Simulating Guard/QR cancel clearing stale focus before returning to the form.
        focus.current = None;
        let acc_r = Rect::from_min_size(pos2(40.0, 100.0), vec2(360.0, 54.0));
        let pass_r = Rect::from_min_size(pos2(40.0, 180.0), vec2(300.0, 54.0));
        let rem_r = Rect::from_min_size(pos2(40.0, 250.0), vec2(360.0, 32.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, form_account_id(), acc_r, view, Place::Page);
            focus.item(ui, form_password_id(), pass_r, view, Place::Page);
            focus.item(ui, form_remember_id(), rem_r, view, Place::Page);
            focus.end(&[form_password_id()], exit_bp_id());
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        assert_eq!(focus.current, Some(form_password_id()));
    }

    #[test]
    fn re3_login_group_d_0px_header_unified_footer_form_container_and_zero_steam_ring() {
        // 1. Group D 0px header under SteamGameMode; 84px preserved under AuroraDefault.
        assert_eq!(login_header_height(true, 1.5), 0.0);
        assert_eq!(login_header_height(false, 1.5), 126.0);

        // 2. SpPalette ink projection eliminates Aurora theme color leaks under SteamGameMode.
        let theme = Theme::default();
        let steam_ink = LoginInk::new(true, &theme);
        assert_eq!(steam_ink.text, SpPalette::HIGH_EMPHASIS);
        assert_eq!(steam_ink.dim, SpPalette::GREYNEUTRAL_11);
        assert_eq!(steam_ink.faint, SpPalette::GREYNEUTRAL_10);
        assert_eq!(steam_ink.accent, SpPalette::BLUE_8);
        assert_eq!(steam_ink.danger, SpPalette::DESTRUCTIVE_RED);
        assert_eq!(steam_ink.away, SpPalette::AMBER);

        // 3. Official `#181A21` `FormContainer` (`r=4px`, `pad=24px 32px`) wraps SideBySide cleanly.
        let s = login_form_scale_for_skin(1184.0, 648.0, 1.0, true);
        assert_eq!(s, 1.0);
        let container = login_form_container_rect(100.0, 80.0, 920.0, 404.0, s);
        assert_eq!(container.left(), 68.0);
        assert_eq!(container.right(), 1052.0);
        assert_eq!(container.top(), 56.0);
        assert_eq!(container.bottom(), 508.0);

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_steam_form_container(ui.painter(), container, 1.0);
            // Unified `.BasicFooter` height under SteamGameMode is 41.5 CSS px * (1920 / 1353.5) (~58.87px).
            let mut bp = BigPicture::default();
            bp.skin.set_skin(super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
            let footer_h = super::super::steam_ui::chrome::reserved_footer_height(&mut bp, ui, screen, 1.77);
            let expected_footer_h = 41.5 * (screen.width() / 1353.5);
            assert!((footer_h - expected_footer_h).abs() < 0.05);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Rect(r)
            if r.rect == container && r.fill == LOGIN_FORM_CONTAINER_BG
                && r.corner_radius == paint::radius(LOGIN_FORM_CONTAINER_RADIUS_CSS))));

        // 4. AuroraDefault retains header_bar + focus ring; SteamGameMode gates out paint_ring completely.
        let count_ring_strokes = |steam_skin: bool| -> usize {
            let run_once = |allow_ring: bool| -> usize {
                let ctx = egui::Context::default();
                let mut bp = BigPicture::default();
                if steam_skin {
                    bp.skin.set_skin(super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
                }
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
                let top_h = login_header_height(steam_skin, 1.0);
                let view = Rect::from_min_max(pos2(0.0, top_h), pos2(1280.0, 652.0));
                let other_id = Id::unique("bp-login-other-focus");
                let other_rect = Rect::from_min_size(pos2(40.0, 120.0), vec2(240.0, 54.0));
                bp.focus.current = Some(other_id);
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                    if !steam_skin {
                        let bar = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, top_h));
                        let _ = header_bar(&mut bp, ui, &theme, 1.0, bar, 24.0);
                    }
                    bp.focus.item(ui, other_id, other_rect, view, Place::Page);
                    bp.focus.end(&[other_id], other_id);
                    if allow_ring && !steam_skin {
                        bp.focus.paint_ring(ui, &theme, 1.0, 12.0, view);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                output
                    .shapes
                    .iter()
                    .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                    .count()
            };
            run_once(true) - run_once(false)
        };
        assert_eq!(count_ring_strokes(true), 0, "SteamGameMode Login must emit zero outer focus rings");
        assert!(count_ring_strokes(false) > 0, "AuroraDefault Login keeps its outer focus ring");
    }
}

#[cfg(test)]
#[test]
fn m46u_back_then_expired_code_refresh_retires_the_old_presentation() {
    use crate::login::{QrFailure, qr_failure};

    let ctx = egui::Context::default();
    let restore = (13, None, false);
    let lost = (12, Some(7), false);
    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(480.0, 320.0));
    let back = Rect::from_min_max(pos2(32.0, 210.0), pos2(196.0, 256.0));
    let mut input_witness = None;
    let mut old_recovery = None;
    let mut layout_witness = None;

    // Error card, then the same form with an explicitly expired code;
    // requesting a replacement changes the form visit, not its screen kind.
    for (visit, screen, input_expected) in [
        (12, LoginScreen::ConnectionError, false),
        (12, LoginScreen::ConnectionError, true),
        (13, LoginScreen::Form, false),
        (13, LoginScreen::Form, true),
        (14, LoginScreen::Form, false),
        (14, LoginScreen::Form, true),
        (15, LoginScreen::ConnectionError, false),
    ] {
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            let frame = ctx.cumulative_frame_nr();
            let (next, armed) = LoginInputPaint::observe(input_witness, visit, screen, frame);
            input_witness = Some(next);
            assert_eq!(armed, input_expected);
            if !armed {
                clear_recovery_paint(ctx);
            }
            match (screen, visit) {
                (LoginScreen::ConnectionError, 12) => {
                    let marker = recovery_paint_key(ctx);
                    let recovered = RecoveryPaint::observe(read_recovery_paint(ctx), lost, frame);
                    ctx.data_mut(|d| d.insert_temp(marker, recovered));
                    assert_eq!(recovered.armed(lost, frame), input_expected);
                    assert_eq!(preferred_recovery_id(lost), err_retry_id().with(lost));
                    assert_eq!(qr_failure(Some("request timed out"), false), QrFailure::FirstConnection);
                    old_recovery = Some(recovered);
                }
                (LoginScreen::Form, 13) => {
                    assert_eq!(read_recovery_paint(ctx), None);
                    let expired = qr_failure(Some("The login session expired, try again"), false);
                    assert_eq!(expired, QrFailure::Expired);
                    assert_ne!(expired.labels().0, QrFailure::FirstConnection.labels().0);
                    assert!(!login_enter_isolated(true, armed, false, false, true),
                        "a pointer edge on the refresh control cannot also submit the form");
                }
                (LoginScreen::Form, 14) => {
                    assert_eq!(read_recovery_paint(ctx), None);
                    assert_eq!(login_enter_isolated(true, armed, false, false, false), input_expected);
                }
                (LoginScreen::ConnectionError, 15) => {
                    assert_eq!(read_recovery_paint(ctx), None);
                    assert!(!old_recovery.unwrap().armed(restore, frame));
                    assert_eq!(preferred_recovery_id(restore), err_cancel_id().with(restore));
                    assert_eq!(recovery_button_id(restore, err_retry_id(), false), None);
                }
                _ => unreachable!(),
            }
            if screen == LoginScreen::ConnectionError {
                let scope = if visit == 12 { lost } else { restore };
                let stamp = RecoveryLayoutStamp {
                    screen, scope, scale: 1.0_f32.to_bits(), dpr: 1.0_f32.to_bits(),
                    clip, rows: [Some(back), None, None, None],
                };
                // The end of a contact from the previous viewport visit
                // is not an action on the replacement recovery screen.
                let (next, hit_armed) = RecoveryLayoutPaint::observe(
                    layout_witness, stamp, frame, false, visit == 15,
                );
                layout_witness = Some(next);
                assert_eq!(hit_armed, input_expected);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }
}
