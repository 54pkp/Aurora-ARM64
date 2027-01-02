//! Drive game-mode drawers from App::logic, independently of the launcher's
//! background UI. The Wayland/EGL worker owns neither Steam state nor inputs
//! outside the short-lived layer. An SDL background event alone never grants
//! us ownership of the buttons that still belong to the game.
use super::{BigPicture, Device, Frame, Page, PictureSurface, Playback, Press, SteamApp, Tab, input, menu, nav_sound, qa_state, quick_access};
use super::focus_arbitrator::ForegroundLayer;
use crate::odin_layer::{self, TextRequestKey, Host, KeyboardTarget, Message};
use egui::{Context, Pos2, Rect, Vec2, ViewportId};
use extensions::Action;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}, mpsc};
use std::time::{Duration, Instant};
use crate::odin_sway::game_scaling;
use client::perf_profile::{NativePerfContext, NativePerfFeedback, NativePerfPhase, NativePerfTicket, ScalingMode, ScalingFilter, NativeTextureFilter};
mod bridge;
use bridge::{Bridge, CaptureEpoch};
use quick_access::chord_bridge::{ChordDebouncer, ChordTrigger};
use quick_access::web_input_guard::KeyboardRouteMode;
pub(crate) use bridge::guard;
pub(crate) mod controller_target;
mod damage;
mod gate;
mod game_keyboard;
pub(crate) use game_keyboard::SteamworksTextInputRequest;
use crate::odin_sway::text_target::Owner;
use crate::builtin::library::ShortcutRunLease;
use crate::overlay::{ManagedGameHudKey, ManagedShortcutHudKey, ManagedHudTarget, PerfOverlayLevel};

pub(crate) mod language_probe;
mod pinyin_probe;
mod plumber;
mod target_evdev;

const BRIDGE_RETRY_COOLDOWN: Duration = Duration::from_secs(2);
/// Target pixels-per-point for the in-game Odin layer (1280×720 logical over
/// 1920×1080 physical on Odin 3's 6" 367 PPI DSI-1 panel).
const ODIN_LAYER_PPP: f32 = 1.5;

#[derive(Default)]
struct BridgeRetry {
    next_attempt: Option<Instant>,
    warned: bool,
}

impl BridgeRetry {
    fn on_failure(&mut self, now: Instant) -> bool {
        self.next_attempt = Some(now + BRIDGE_RETRY_COOLDOWN);
        let should_warn = !self.warned;
        self.warned = true;
        should_warn
    }

    fn should_retry(&self, now: Instant) -> bool {
        self.next_attempt.is_some_and(|at| now >= at)
    }

    fn remaining(&self, now: Instant) -> Option<Duration> {
        self.next_attempt.map(|at| at.saturating_duration_since(now))
    }

    fn on_started(&mut self) {
        self.next_attempt = None;
        self.warned = false;
    }

    fn reset(&mut self) {
        self.next_attempt = None;
        self.warned = false;
    }
}

/// Use only the loaded, effective preference. The remembered manual restore
/// value is not the scale applied on an Auto visit, including the first drawer
/// frame after login (no Settings screen is necessary).
fn drawer_view_multiplier(settings: &mut super::settings::SettingsState, legacy: f32) -> f32 {
    settings.loaded_view_scale_multiplier(legacy)
}

#[cfg(test)]
#[test]
fn w16_first_native_drawer_uses_saved_auto_not_the_legacy_restore_value() {
    use super::system::{accessibility::AccessibilityConfig, display_ergonomics::ViewScalePreference};

    let mut settings = super::settings::SettingsState::default();
    settings.set_accessibility_for_test(AccessibilityConfig {
        ui_view_scale: Some(ViewScalePreference::Auto { restore: 1.5 }),
        ..Default::default()
    });
    assert_eq!(drawer_view_multiplier(&mut settings, 1.5), 1.0);

    settings.set_accessibility_for_test(AccessibilityConfig {
        ui_view_scale: Some(ViewScalePreference::Manual(1.5)),
        ..Default::default()
    });
    assert_eq!(drawer_view_multiplier(&mut settings, 1.0), 1.5);
}

fn layer_pixels_per_point(main: &Context) -> f32 {
    let main_ppp = main.pixels_per_point();
    if main_ppp.is_finite() && main_ppp >= ODIN_LAYER_PPP {
        main_ppp
    } else {
        ODIN_LAYER_PPP
    }
}

fn scale_input_event(event: egui::Event, ppp: f32) -> egui::Event {
    if !ppp.is_finite() || ppp <= 0.0 || (ppp - 1.0).abs() < f32::EPSILON {
        return event;
    }
    match event {
        egui::Event::PointerMoved(pos) => egui::Event::PointerMoved(Pos2::new(pos.x / ppp, pos.y / ppp)),
        egui::Event::PointerButton { pos, button, pressed, modifiers } => egui::Event::PointerButton {
            pos: Pos2::new(pos.x / ppp, pos.y / ppp),
            button,
            pressed,
            modifiers,
        },
        egui::Event::MouseWheel { unit, delta, phase, source, modifiers } => egui::Event::MouseWheel {
            unit,
            delta: delta / ppp,
            phase,
            source,
            modifiers,
        },
        other => other,
    }
}

// Private-layer deadlines need a logic wake, not a redraw of the covered
// ROOT window. The single task uses the app's existing timer runtime; it
// never owns Wayland input, submits a buffer, or grants a frame slot.
#[derive(Default)]
struct NativeRepaintState {
    visit: u64,
    active: bool,
    slot: bool,
    drawing: bool,
    deadline: Option<Instant>,
    urgent: bool,
    fired: bool,
}

impl NativeRepaintState {
    fn reset(&mut self, active: bool) {
        *self = Self {
            visit: self.visit.wrapping_add(1),
            active,
            ..Default::default()
        };
    }

    fn wake_ticket(&self) -> Option<(u64, Instant)> {
        (self.active && !self.drawing && (self.slot || self.urgent) && !self.fired)
            .then_some(self.deadline)
            .flatten()
            .map(|at| (self.visit, at))
    }

    fn offer(&mut self, now: Instant, delay: Duration) {
        let Some(at) = now.checked_add(delay).filter(|_| self.active) else {
            return;
        };
        self.deadline = Some(self.deadline.map_or(at, |old| old.min(at)));
        // One out-of-frame immediate readback may still need app logic
        // during backpressure. A paint's next frame is not such a readback.
        self.urgent |= !self.drawing && delay.is_zero();
    }

    fn fire(&mut self, ticket: (u64, Instant), now: Instant) -> bool {
        if self.wake_ticket() != Some(ticket) || ticket.1 > now {
            return false;
        }
        self.fired = true;
        true
    }

    fn due(&self, now: Instant) -> bool {
        self.active && self.deadline.is_some_and(|at| at <= now)
    }

    fn begin_frame(&mut self) {
        // A genuine drawable frame satisfies old requests. New callback
        // requests during this pass are recorded for the following frame.
        self.slot = false;
        self.drawing = true;
        self.deadline = None;
        self.urgent = false;
        self.fired = false;
    }

    fn finish_frame(&mut self, now: Instant, delay: Option<Duration>, retained_slot: bool) {
        if let Some(delay) = delay {
            self.offer(now, delay);
        }
        self.drawing = false;
        self.slot = retained_slot;
    }
}

#[derive(Default)]
struct NativeRepaint {
    state: Mutex<NativeRepaintState>,
    changed: tokio::sync::Notify,
}

impl NativeRepaint {
    fn with_state<R>(&self, f: impl FnOnce(&mut NativeRepaintState) -> R) -> R {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn change(&self, f: impl FnOnce(&mut NativeRepaintState)) {
        let changed = self.with_state(|state| {
            let before = state.wake_ticket();
            f(state);
            before != state.wake_ticket()
        });
        if changed {
            self.changed.notify_one();
        }
    }

    fn install(ctx: &Context, main: &Context, rt: &tokio::runtime::Runtime)
        -> (Arc<Self>, tokio::task::JoinHandle<()>)
    {
        let clock = Arc::<Self>::default();
        clock.change(|s| s.reset(true));
        let callback = Arc::clone(&clock);
        ctx.set_request_repaint_callback(move |request| {
            if request.viewport_id == ViewportId::ROOT {
                callback.change(|s| s.offer(Instant::now(), request.delay));
            }
        });
        let timer = Arc::clone(&clock);
        let wake = odin_layer::Wake::new(main);
        let task = rt.spawn(async move {
            loop {
                let change = timer.changed.notified();
                let ticket = timer.with_state(|s| s.wake_ticket());
                let Some(ticket) = ticket else {
                    change.await;
                    continue;
                };
                tokio::select! {
                    _ = change => {}
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(ticket.1)) => {
                        if timer.with_state(|s| s.fire(ticket, Instant::now())) {
                            wake.request();
                        }
                    }
                }
            }
        });
        (clock, task)
    }
}

// An egui Context outlives the native seat epoch when pooled. Releases from
// the old epoch are deliberately withheld by seat.rs. Reset InputState (also
// its private touch history and inertial wheel), not the context/texture store.
fn retire_native_seat_input(ctx: &Context, time: f64) {
    ctx.stop_dragging();
    ctx.input_mut(|i| {
        let ppp = i.pixels_per_point;
        *i = Default::default();
        i.time = time;
        i.pixels_per_point = ppp;
    });
}

fn set_drawer_seat_focus(raw: &mut egui::RawInput, keyboard_focus: Option<bool>) {
    let focused = keyboard_focus != Some(false);
    raw.focused = focused;
    raw.viewports.entry(ViewportId::ROOT).or_default().focused = Some(focused);
}

struct WarmLayer {
    host: Host,
    ctx: Context,
    weight_preset: ui::WeightPreset,
    repaint: Arc<NativeRepaint>,
    repaint_task: tokio::task::JoinHandle<()>,
}

impl Drop for WarmLayer {
    fn drop(&mut self) {
        self.repaint.change(|s| s.reset(false));
        self.repaint_task.abort();
    }
}

#[cfg(test)]
mod native_repaint_tests {
    use super::*;

    #[test]
    fn timed_repaint_is_one_shot_and_does_not_need_root_paint() {
        let start = Instant::now();
        let mut s = NativeRepaintState::default();
        s.reset(true);
        s.slot = true;
        s.offer(start, Duration::from_millis(20));
        let later = s.wake_ticket().unwrap();
        s.offer(start, Duration::from_millis(8));
        let early = s.wake_ticket().unwrap();
        assert_eq!(early.1, start + Duration::from_millis(8));
        assert!(!s.fire(early, start));
        assert!(!s.fire(later, later.1));
        assert!(s.fire(early, early.1));
        assert!(!s.fire(early, later.1));
        assert!(s.due(later.1));
        s.begin_frame();
        s.finish_frame(later.1, None, true);
        assert_eq!(s.wake_ticket(), None);
        assert!(!s.due(later.1));
    }

    #[test]
    fn presentation_backpressure_keeps_the_last_animation_request_without_polling() {
        let start = Instant::now();
        let ms = Duration::from_millis(8);
        let mut s = NativeRepaintState::default();
        s.reset(true);
        s.begin_frame();
        s.finish_frame(start, Some(ms), false);
        assert_eq!(s.wake_ticket(), None);
        assert!(s.due(start + ms * 20));
        // Only the caller's genuine Ready permits another frame.
        s.slot = true;
        s.begin_frame();
        assert!(!s.due(start + ms * 20));
        s.finish_frame(start + ms * 20, Some(ms), true);
        assert_eq!(s.wake_ticket().unwrap().1, start + ms * 21);
    }

    #[test]
    fn async_readback_and_warm_visit_replacement_do_not_replay_old_deadlines() {
        let start = Instant::now();
        let mut s = NativeRepaintState::default();
        s.reset(true);
        s.begin_frame();
        s.finish_frame(start, Some(Duration::ZERO), false);
        assert_eq!(s.wake_ticket(), None);
        s.offer(start, Duration::ZERO);
        let old = s.wake_ticket().unwrap();
        assert!(s.fire(old, start));
        s.offer(start, Duration::ZERO);
        assert_eq!(s.wake_ticket(), None);
        s.reset(false);
        s.offer(start, Duration::ZERO);
        assert!(!s.due(start));
        s.reset(true);
        s.slot = true;
        s.offer(start, Duration::ZERO);
        assert!(!s.fire(old, start));
        assert!(s.fire(s.wake_ticket().unwrap(), start));
    }
}

fn emulated_to_armada_target(
    device: client::pads::emulation::EmulatedDevice,
) -> controller_target::ArmadaControllerTarget {
    use client::pads::emulation::EmulatedDevice;
    use controller_target::ArmadaControllerTarget;
    match device {
        EmulatedDevice::DeckUhid => ArmadaControllerTarget::DeckUhid,
        EmulatedDevice::XboxSeries => ArmadaControllerTarget::XboxSeries,
        EmulatedDevice::Xbox360 => ArmadaControllerTarget::Xb360,
        EmulatedDevice::DualSense => ArmadaControllerTarget::Ds5,
    }
}

fn should_apply_game_virtual_target(
    desired: controller_target::ArmadaControllerTarget,
    baseline: controller_target::ArmadaControllerTarget,
) -> bool {
    desired != baseline
}

// Scope comes from the current actual Library launch list, never profile/AppID.
// A private or ambiguous root cannot request this cancel-only proof.
fn current_shortcut_battery_scope(app: &mut SteamApp) -> Option<odin_layer::ShortcutBatteryScope> {
    let Playback::Shortcut { serial, .. } = app.bigpicture.playback else { return None; };
    let owner = app.state.steam_id;
    let login = app.state.launch_epoch;
    let (account_generation, _) = app.qam_identity_epochs();
    if app.demo || app.exiting || !app.bigpicture.active || !app.state.online()
        || app.state.phase != client::state::Phase::LoggedIn || app.login.cancelling || app.login.signing_in.is_some()
        || app.state.playing.is_some() || app.state.launching.is_some()
        || app.bigpicture.shortcut_snapshot_owner != Some(owner)
        || owner == 0 || login == 0 || account_generation == 0 || serial == 0
        || app.bigpicture.odin.paused || app.bigpicture.osk_open() || app.bigpicture.pin_modal_open()
        || app.bigpicture.is_lock_screen_active() || app.recording_private_surface()
        || app.resume.as_ref().is_some_and(|m| m.has_pending())
    { return None; }
    let running = super::screens::with_library(app, &mut vec![], |library, _| library.running_shortcuts())?;
    let [one] = running.as_slice() else { return None; };
    if one.launch_id != serial || one.pid <= 1 { return None; }
    let birth = crate::odin_sway::text_target::shortcut_battery_birth(one.pid)?;
    let scope = odin_layer::ShortcutBatteryScope {
        owner, login, account_generation, serial, pid: one.pid, birth,
    };
    scope.valid().then_some(scope)
}

// Scope is a real Library lease, never the Shortcut performance profile's
// optional storage key. This owns no input, mic, recording or stop authority.
fn current_shortcut_hud_lease(app: &mut SteamApp, main: &Context) -> Option<ShortcutRunLease> {
    let Playback::Shortcut { serial, .. } = app.bigpicture.playback else { return None; };
    let owner = app.state.steam_id;
    let epoch = app.state.launch_epoch;
    if app.demo || app.exiting || !odin_session_active() || !app.bigpicture.active || !app.state.online()
        || app.state.phase != client::state::Phase::LoggedIn || app.login.cancelling || app.login.signing_in.is_some()
        || owner == 0 || epoch == 0 || serial == 0 || app.bigpicture.shortcut_snapshot_owner != Some(owner)
        || app.state.playing.is_some() || app.state.launching.is_some()
        || app.bigpicture.odin.paused || app.bigpicture.odin.drawer.is_some()
        || app.bigpicture.menu.is_some() || app.bigpicture.quick_access.is_some()
        || app.bigpicture.osk_open() || app.bigpicture.pin_modal_open() || app.bigpicture.is_lock_screen_active()
        || app.recording_private_surface() || app.overlay.recording_covers_game()
        || app.overlay.ingame.is_some() || !app.prefs.overlay_enabled
        || main.input(|i| i.raw.focused)
        || app.resume.as_ref().is_some_and(|m| m.has_pending()) { return None; }
    super::screens::with_library(app, &mut vec![], |library, _|
        library.shortcut_run_lease(owner, epoch, serial))?
        .filter(|lease| lease.is_live() && lease.owner == owner && lease.launch_epoch == epoch && lease.serial == serial)
}

fn same_shortcut_lease(a: &ShortcutRunLease, b: &ShortcutRunLease) -> bool {
    a.owner == b.owner && a.launch_epoch == b.launch_epoch && a.key == b.key
        && a.serial == b.serial && a.pid == b.pid && a.start_ticks == b.start_ticks
        && a.is_live() && b.is_live()
}

#[derive(Default)]
struct ShortcutHudProfileRead {
    scope: Option<(u64, u64, u64, Option<u32>)>,
    pending: Option<mpsc::Receiver<(client::perf_profile::ProfileStore, client::perf_profile::LoadStatus)>>,
    cached: Option<(Instant, client::perf_profile::ProfileStore)>,
    last: Option<Instant>,
}
impl ShortcutHudProfileRead {
    fn level(&mut self, rt: &tokio::runtime::Runtime, main: &Context, lease: &ShortcutRunLease,
        profile: Option<u32>) -> Option<PerfOverlayLevel> {
        use client::perf_profile::LoadStatus;
        let scope = (lease.owner, lease.launch_epoch, lease.serial, profile);
        if self.scope != Some(scope) {
            *self = Self { scope: Some(scope), ..Default::default() };
        }
        let now = Instant::now();
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok((store, status)) => {
                    self.pending = None;
                    self.cached = (status != LoadStatus::CorruptFallback).then_some((now, store));
                }
                Err(mpsc::TryRecvError::Disconnected) => { self.pending = None; self.cached = None; }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_none() && self.last.is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(2)) {
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            self.last = Some(now);
            let ctx = main.clone();
            rt.spawn_blocking(move || {
                if tx.send(client::perf_profile::read_local_profiles()).is_ok() {
                    crate::ingame::wake(&ctx, Duration::ZERO);
                }
            });
        }
        self.cached.as_ref().filter(|(at, _)| now.saturating_duration_since(*at) <= Duration::from_secs(4))
            // None means the real global profile, not a synthetic Steam ID.
            .map(|(_, store)| PerfOverlayLevel::from_profile_level(store.active_profile(profile).overlay_level))
    }
}

#[test]
fn w33_shortcut_hud_profile_none_is_real_global_not_a_steam_target() {
    let mut store = client::perf_profile::ProfileStore::default();
    store.global.overlay_level = client::perf_profile::OverlayLevel::Detailed;
    assert_eq!(PerfOverlayLevel::from_profile_level(store.active_profile(None).overlay_level),
        PerfOverlayLevel::DetailVertical);
    assert_eq!(Playback::Shortcut { serial: 7, profile: None }.profile(), None);
}

fn shortcut_battery_binding_matches(scope: Option<odin_layer::ShortcutBatteryScope>,
    expected: odin_layer::ShortcutBatteryScope, input: u64, expected_input: u64,
    original_capture: bool, current_capture: bool) -> bool {
    scope == Some(expected) && input != 0 && input == expected_input
        && original_capture && current_capture
}

struct ShortcutBatteryVisit {
    ticket: odin_layer::ShortcutBatteryTicket,
    capture: CaptureEpoch,
    pending_secs: Option<u8>,
}

impl ShortcutBatteryVisit {
    // Bridge capture has exactly one live Arc per guard: TAKING/RELEASED/
    // INVALIDATED revoke the preceding Arc, and socket exit revokes it too.
    // Keep the original clone; a replacement live epoch cannot resurrect it.
    fn current(&self, scope: Option<odin_layer::ShortcutBatteryScope>, input: u64,
        bridge: Option<&Bridge>, current_capture: Option<&CaptureEpoch>) -> bool {
        shortcut_battery_binding_matches(scope, self.ticket.scope, input, self.ticket.input,
            bridge.is_some_and(|b| b.accepts_capture(&self.capture)),
            bridge.is_some_and(|b| current_capture.is_some_and(|c| b.accepts_capture(c))))
    }

    fn request(&mut self, host: &mut Host, secs: u8, now: Instant) -> bool {
        let pending = self.ticket.pending(now);
        if !host.check_shortcut_battery(&self.ticket, now) { return false; }
        if !pending { self.pending_secs = Some(secs); }
        true
    }

    fn confirmed(&mut self, secs: Option<u8>, now: Instant) -> bool {
        if self.pending_secs.is_some_and(|old| secs.is_none_or(|new| new > old)) {
            self.ticket.revoke(); self.pending_secs = None; return false;
        }
        if self.ticket.take_verified(now) {
            return self.pending_secs.take().is_some() && secs.is_some();
        }
        if !self.ticket.pending(now) { self.pending_secs = None; }
        false
    }
}

impl Drop for ShortcutBatteryVisit {
    fn drop(&mut self) { self.ticket.revoke(); }
}

#[cfg(test)]
#[test]
fn w26_shortcut_battery_scope_never_accepts_a_replaced_launch_or_capture() {
    use odin_layer::ShortcutBatteryScope as S;
    let s = S { owner:1, login:2, account_generation:3, serial:4, pid:50, birth:6 };
    let check = |observed, epoch, old, new| shortcut_battery_binding_matches(observed, s, epoch, 7, old, new);
    assert!(check(Some(s), 7, true, true));
    for changed in [S{owner:9,..s}, S{login:9,..s}, S{account_generation:9,..s},
        S{serial:9,..s}, S{pid:90,..s}, S{birth:9,..s}] {
        assert!(!check(Some(changed), 7, true, true));
    }
    // Mixed/no launch has no scope; a recapture does not repair the original Arc.
    assert!(!check(None, 7, true, true));
    assert!(!check(Some(s), 8, true, true));
    assert!(!check(Some(s), 7, false, true));
    assert!(!check(Some(s), 7, true, false));
}

type KeyboardOwner = (model::SteamId, bool, u64);
const DRAFT_TTL: Duration = Duration::from_secs(60);
const MAX_RECOVERY_BYTES: usize = 4000;

struct RecoverableGameDraft {
    owner: KeyboardOwner,
    expires: Instant,
    text: String,
}

impl RecoverableGameDraft {
    fn capture(owner: Option<KeyboardOwner>, text: &str, is_password: bool, now: Instant) -> Option<Self> {
        if is_password || text.is_empty() || text.len() > MAX_RECOVERY_BYTES { return None; }
        Some(Self { owner: owner?, expires: now + DRAFT_TTL, text: text.to_owned() })
    }

    fn live(&self, owner: KeyboardOwner, now: Instant) -> bool {
        self.owner == owner && now < self.expires
    }

    fn consume(slot: &mut Option<Self>, owner: KeyboardOwner, now: Instant) -> Option<String> {
        let mut draft = slot.take()?;
        draft.live(owner, now).then(|| std::mem::take(&mut draft.text))
    }
}

impl std::fmt::Debug for RecoverableGameDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoverableGameDraft").finish_non_exhaustive()
    }
}

impl Drop for RecoverableGameDraft {
    fn drop(&mut self) { game_keyboard::wipe_draft(&mut self.text); }
}

#[derive(Default)]
pub(super) struct GameMenu {
    test: Option<mpsc::Receiver<ProbeEvent>>,
    enabled: bool,
    paused: bool,
    managed_entry_checked: bool,
    pub(super) handoff_login: super::handoff::LoginWatch,
    game: Playback,
    controller: Option<bridge::Bridge>,
    replay_queue: Vec<super::ReplayQueueStamp>,
    screenshot_queue: Vec<Option<crate::overlay::shot_route::PadStamp>>,
    target_guard: Option<controller_target::TargetSwitchGuard>,
    target_ready: Option<mpsc::Receiver<()>>,
    // Stamp on the suspend edge: the wake callback can run before another UI frame.
    target_wake_owner: Option<Playback>,
    drawer: Option<Drawer>,
    toast_layer: Option<ToastOverlay>,
    notice_clock: Option<NoticeClock>,
    managed_hud_context: Option<(ManagedSteamHudOutput, crate::odin_sway::game_input::ForegroundProof)>,
    managed_hud_owner: Option<(u64, u64, u32, u64)>,
    managed_shortcut_context: Option<(ManagedShortcutHudKey, ShortcutRunLease, Instant)>,
    shortcut_hud_profile: ShortcutHudProfileRead,
    managed_probe_failed: bool,
    managed_hook_bound: bool,
    gyro_observer: bool,
    cursor_sampler: crate::odin_sway::game_input::CursorSampler,
    game_scaling: game_scaling::Controller,
    native_scaling_context: Option<(u64, u64, u32, u64)>,
    native_scaling_drawer: Option<(u64, Context)>,
    native_scaling_intent: Option<(ScalingMode, ScalingFilter)>,
    native_scaling_root_selection: Option<(ScalingMode, ScalingFilter)>,
    native_scaling_panel_selection: Option<(ScalingMode, ScalingFilter)>,
    native_scaling_sent: bool,
    native_scaling_fresh: bool,
    native_scaling_filter_pending: bool,
    native_scaling_edit_owner: Option<game_scaling::NativeForegroundProof>,
    native_scaling_unapplied: bool,
    native_scaling_filter_revision: u64,
    native_scaling_wire_filter: Option<(game_scaling::Ticket, NativeTextureFilter)>,
    native_scaling_attempt: Option<game_scaling::Ticket>,
    native_scaling_success: Option<ScalingMode>,
    native_scaling_profile_started: bool,
    native_scaling_profile:
        Option<mpsc::Receiver<Option<client::perf_profile::PerformanceProfile>>>,
    native_scaling_canonical: Option<client::perf_profile::PerformanceProfile>,
    native_render_selected: Option<client::perf_profile::PerformanceProfile>,
    native_render_root_selection: Option<NativeRenderChoice>,
    native_render_panel_half: Option<NativeRenderHalfVisit>,
    native_scaling_last: Option<game_scaling::Status>,
    warm: Option<WarmLayer>,
    retry: BridgeRetry,
    // InputPlumber and the authenticated compositor can report the same edge.
    // Keep one host fence across map/teardown, not one per input source.
    overlay_debounce: ChordDebouncer,
    toast_retry: BridgeRetry,
    pending_text_replies: Vec<game_keyboard::SteamworksTextReply>,
    failed_draft: Option<RecoverableGameDraft>,
}

// Input ownership ends with playback, not with the compositor's Closed event.
// Drop the write end once; the existing guard handles EOF/profile rollback.
fn release_idle_controller<B>(target: Playback, controller: &mut Option<B>, drawer: Option<&mut Drawer>) {
    if target != Playback::Idle { return; }
    if let Some(drawer) = drawer {
        // Only cold, closing surfaces get a deadline. An intentionally live
        // demo drawer must not be closed simply for lacking a game controller.
        if drawer.closing && !drawer.warm {
            drawer.idle_close_deadline.get_or_insert_with(|| Instant::now() + IDLE_DRAWER_DRAIN);
        }
        // Its late finish must not retire/resync the next game's new guard.
        drawer.bridge_owned = false;
        drawer.bridge_capture = None;
        drawer.replacement_capture = None;
    }
    let Some(guard) = controller.take() else { return };
    drop(guard);
    tracing::info!("game_idle: controller released");
}

type NativeRenderProfile = client::perf_profile::PerformanceProfile;
type NativeRenderChoice = (bool, client::perf_profile::FpsLimit, bool);
type NativeRenderOwner = (u64, u64, u32, u64);

// A final drawer preference is not a receipt. Compare it only to the
// preceding half-rate value that ROOT actually selected for this visit,
// with the exact managed foreground and launch still in force.
#[derive(Clone, Copy)]
struct NativeRenderHalfVisit {
    owner: NativeRenderOwner,
    visit: u64,
    scope: crate::overlay::ManagedRenderScope,
    lease: (u64, u32),
    half: bool,
}
impl NativeRenderHalfVisit {
    fn new(owner: NativeRenderOwner, visit: u64, selected: NativeRenderProfile,
        intent: crate::overlay::ManagedRenderIntent) -> Option<Self>
    {
        let scope = intent.scope;
        (visit != 0 && owner.0 != 0 && owner.1 != 0 && owner.2 != 0 && owner.3 != 0
            && (scope.owner, scope.app_id, scope.playing_revision) == (owner.0, owner.2, owner.3)
            && scope.output_generation != 0 && scope.peer_pid > 1 && scope.peer_start_ticks != 0
            && intent.foreground_lease.0 != 0 && intent.foreground_lease.1 != 0
            && intent.half_rate == selected.half_rate_shading).then_some(Self {
                owner, visit, scope, lease: intent.foreground_lease, half: selected.half_rate_shading,
            })
    }

    fn matches(self, owner: NativeRenderOwner, visit: u64,
        intent: crate::overlay::ManagedRenderIntent) -> bool
    {
        self.owner == owner && self.visit == visit
            && self.scope == intent.scope && self.lease == intent.foreground_lease
    }
}

// Only the departing half-rate lane is reconciled. A newly mapped,
// authenticated drawer stays authoritative; ROOT's independently edited
// FPS/tearing and every non-shading field come from the existing selection.
fn departing_half_rate_profile(
    previous: Option<NativeRenderHalfVisit>, owner: NativeRenderOwner, visit: Option<u64>,
    departing: Option<NativeRenderProfile>, mapped: Option<NativeRenderProfile>,
    prior_root: Option<NativeRenderChoice>, root: Option<NativeRenderProfile>,
    selected: Option<NativeRenderProfile>, intent: Option<crate::overlay::ManagedRenderIntent>,
) -> Option<(NativeRenderProfile, NativeRenderHalfVisit)> {
    let previous = previous?;
    let mut selected = selected?;
    let current = intent?;
    if mapped.is_some() || !previous.matches(owner, visit?, current)
        || current.half_rate != selected.half_rate_shading
    { return None; }
    let delta = native_scaling_delta(Some(previous.half), Some(departing?.half_rate_shading), false)?;
    let old = selected.half_rate_shading;
    selected.half_rate_shading = choose_scale_lane(Some(previous.half), None, Some(delta), true,
        prior_root.map(|v| v.0), root.map(|p| p.half_rate_shading), Some(old))?;
    (selected.half_rate_shading != old).then_some((selected, previous))
}

fn choose_native_render_profile(
    panel: Option<NativeRenderProfile>,
    root: Option<NativeRenderProfile>,
    previous_root: Option<NativeRenderChoice>,
    accepted: Option<NativeRenderProfile>,
) -> Option<NativeRenderProfile> {
    if panel.is_some() { return panel; }
    let Some(saved) = accepted else { return root };
    let Some((mut root, (was_half, was_fps, was_tearing))) = root.zip(previous_root) else {
        return Some(saved);
    };
    let half_changed = root.half_rate_shading != was_half;
    let fps_changed = root.fps_limit != was_fps;
    let tearing_changed = root.allow_tearing != was_tearing;
    if !half_changed && !fps_changed && !tearing_changed {
        return Some(saved);
    }
    if !half_changed { root.half_rate_shading = saved.half_rate_shading; }
    if !fps_changed { root.fps_limit = saved.fps_limit; }
    if !tearing_changed { root.allow_tearing = saved.allow_tearing; }
    Some(root)
}

#[cfg(test)]
mod w20_render_intent_selection_tests {
    use super::*;
    use client::perf_profile::FpsLimit::{Fps24, Fps60, Off};

    #[test]
    fn mapped_drawer_wins_and_root_changes_only_its_edited_lane_after_close() {
        let root = NativeRenderProfile { half_rate_shading: false, fps_limit: Off, ..Default::default() };
        let native = NativeRenderProfile { half_rate_shading: true, fps_limit: Fps60, ..root };
        let root_choice = Some((false, Off, root.allow_tearing));
        let selected = choose_native_render_profile(Some(native), Some(root), root_choice, Some(root));
        assert_eq!(selected.map(|p| (p.half_rate_shading, p.fps_limit)), Some((true, Fps60)));
        let closed = choose_native_render_profile(None, Some(root), root_choice, selected);
        assert_eq!(closed.map(|p| (p.half_rate_shading, p.fps_limit)), Some((true, Fps60)));
        let edited = NativeRenderProfile { fps_limit: Fps24, ..root };
        let committed = choose_native_render_profile(None, Some(edited), root_choice, closed);
        assert_eq!(committed.map(|p| (p.half_rate_shading, p.fps_limit)), Some((true, Fps24)));
    }

    #[test]
    fn uiw36_fps_edit_does_not_overwrite_native_tearing_and_root_can_explicitly_restore() {
        let root = NativeRenderProfile { allow_tearing: false, half_rate_shading: false, fps_limit: Off, ..Default::default() };
        let native = NativeRenderProfile { allow_tearing: true, ..root };
        let fps = NativeRenderProfile { fps_limit: Fps24, ..root };
        let keep = choose_native_render_profile(None, Some(fps), Some((false, Off, false)), Some(native)).unwrap();
        assert!(keep.allow_tearing);
        assert_eq!(keep.fps_limit, Fps24);
        let restore = choose_native_render_profile(None, Some(fps), Some((false, Fps24, true)), Some(keep)).unwrap();
        assert!(!restore.allow_tearing);
    }

    const OWNER: NativeRenderOwner = (31, 32, 33, 34);
    fn render_intent(profile: NativeRenderProfile) -> crate::overlay::ManagedRenderIntent {
        crate::overlay::ManagedRenderIntent::from_profile(
            crate::overlay::ManagedRenderScope {
                owner: OWNER.0, app_id: OWNER.2, playing_revision: OWNER.3,
                output_generation: 35, peer_pid: 36, peer_start_ticks: 37,
            }, (38, 39), &profile, true, true)
    }

    #[test]
    fn w52_departing_half_rate_preserves_same_poll_root_fps_tearing_and_unrelated_fields() {
        for was_half in [false, true] {
            let root = NativeRenderProfile { half_rate_shading: was_half, fps_limit: Off,
                allow_tearing: false, ..Default::default() };
            let panel = NativeRenderProfile { fps_limit: Fps60, ..root };
            let witness = NativeRenderHalfVisit::new(OWNER, 40, panel, render_intent(panel)).unwrap();
            let closing = NativeRenderProfile { half_rate_shading: !was_half,
                sharpness: 2, ..panel };
            let root_now = NativeRenderProfile { fps_limit: Fps24,
                allow_tearing: true, sharpness: 4, ..root };
            let prior_root = Some((was_half, Off, false));
            // Existing teardown only consumes tearing from the departing
            // profile. ROOT's actual edit still wins FPS and tearing.
            let selected = choose_native_render_profile(None, Some(root_now), prior_root, Some(panel)).unwrap();
            let (updated, stamp) = departing_half_rate_profile(Some(witness), OWNER, Some(40),
                Some(closing), None, prior_root, Some(root_now), Some(selected),
                Some(render_intent(selected))).unwrap();
            assert_eq!(updated, NativeRenderProfile { half_rate_shading: !was_half, ..selected });
            assert_eq!(updated.fps_limit, Fps24);
            assert!(updated.allow_tearing);
            assert_eq!(updated.sharpness, root_now.sharpness);
            assert!(stamp.matches(OWNER, 40, render_intent(updated)));

            // A profile snapshot after close is not a newer ROOT edit; a
            // subsequent actual ROOT half-rate edit is still admitted.
            let root_choice = Some((was_half, Fps24, true));
            let closed = choose_native_render_profile(None, Some(root_now), root_choice, Some(updated)).unwrap();
            assert_eq!(closed, updated);
            let edited = NativeRenderProfile { half_rate_shading: !was_half, ..root_now };
            let accepted = choose_native_render_profile(None, Some(edited), root_choice, Some(closed)).unwrap();
            assert_eq!(accepted.half_rate_shading, !was_half);
            let restored = choose_native_render_profile(None, Some(root_now),
                Some((!was_half, Fps24, true)), Some(accepted)).unwrap();
            assert_eq!(restored.half_rate_shading, was_half);

            assert!(departing_half_rate_profile(None, OWNER, None, Some(closing), None,
                root_choice, Some(root_now), Some(closed), Some(render_intent(closed))).is_none());
        }
    }

    #[test]
    fn w52_departing_half_rate_requires_previous_current_view_and_exact_render_lease() {
        let before = NativeRenderProfile { half_rate_shading: true, ..Default::default() };
        let after = NativeRenderProfile { half_rate_shading: false, ..before };
        let current = render_intent(before);
        let witness = NativeRenderHalfVisit::new(OWNER, 40, before, current).unwrap();
        let try_depart = |previous, owner, visit, departing, mapped, selected, intent|
            departing_half_rate_profile(previous, owner, visit, departing, mapped,
                Some((true, before.fps_limit, before.allow_tearing)), Some(before), selected, intent);
        assert!(try_depart(Some(witness), OWNER, Some(40), Some(after), None, Some(before), Some(current)).is_some());
        assert!(try_depart(None, OWNER, Some(40), Some(after), None, Some(before), Some(current)).is_none());
        assert!(try_depart(Some(witness), OWNER, None, Some(after), None, Some(before), Some(current)).is_none());
        assert!(try_depart(Some(witness), OWNER, Some(40), None, None, Some(before), Some(current)).is_none());
        assert!(try_depart(Some(witness), OWNER, Some(40), Some(after), None, None, Some(current)).is_none());
        assert!(try_depart(Some(witness), OWNER, Some(40), Some(after), None, Some(before), None).is_none());
        assert!(try_depart(Some(witness), OWNER, Some(40), Some(before), None, Some(before), Some(current)).is_none());
        // A new mapped view and a repeated/foreign close never consume old
        // visit data. The later view gets its own freshly accepted baseline.
        assert!(try_depart(Some(witness), OWNER, Some(40), Some(after), Some(before), Some(before), Some(current)).is_none());
        assert!(try_depart(Some(witness), OWNER, Some(41), Some(after), None, Some(before), Some(current)).is_none());
        let reopened = NativeRenderHalfVisit::new(OWNER, 41, before, current).unwrap();
        assert!(try_depart(Some(reopened), OWNER, Some(40), Some(after), None, Some(before), Some(current)).is_none());
        assert!(try_depart(Some(reopened), OWNER, Some(41), Some(after), None, Some(before), Some(current)).is_some());
        for owner in [(30,32,33,34), (31,30,33,34), (31,32,30,34), (31,32,33,30)] {
            assert!(try_depart(Some(witness), owner, Some(40), Some(after), None, Some(before), Some(current)).is_none());
        }
        for n in 0..8 {
            let mut wrong = current;
            match n {
                0 => wrong.scope.owner += 1,
                1 => wrong.scope.app_id += 1,
                2 => wrong.scope.playing_revision += 1,
                3 => wrong.scope.output_generation += 1,
                4 => wrong.scope.peer_pid += 1,
                5 => wrong.scope.peer_start_ticks += 1,
                6 => wrong.foreground_lease.0 += 1,
                _ => wrong.foreground_lease.1 += 1,
            }
            assert!(try_depart(Some(witness), OWNER, Some(40), Some(after), None, Some(before), Some(wrong)).is_none());
            // The post-selection authority recheck is the exact same binding.
            assert!(!witness.matches(OWNER, 40, wrong));
        }
        let wrong_half = render_intent(after);
        assert!(try_depart(Some(witness), OWNER, Some(40), Some(after), None, Some(before), Some(wrong_half)).is_none());
        assert!(NativeRenderHalfVisit::new(OWNER, 40, after, current).is_none());
        assert!(NativeRenderHalfVisit::new(OWNER, 0, before, current).is_none());
        assert!(NativeRenderHalfVisit::new(OWNER, 40, before,
            crate::overlay::ManagedRenderIntent { foreground_lease: (0, 39), ..current }).is_none());
    }
}

fn native_scaling_delta<T: Copy + Eq>(previous: Option<T>, current: Option<T>, reattached: bool) -> Option<T> {
    (!reattached).then_some(current).flatten()
        .filter(|mode| previous.is_some_and(|old| old != *mode))
}

fn choose_scale_lane<T: Copy + Eq>(prior_panel:Option<T>, panel:Option<T>, departing:Option<T>,
    reattached:bool, prior_root:Option<T>, root:Option<T>, selected:Option<T>) -> Option<T> {
    native_scaling_delta(prior_panel,panel,reattached)
        .or_else(|| native_scaling_delta(prior_panel,departing,false))
        .or_else(|| native_scaling_delta(prior_root,root,false))
        .or(selected).or(panel).or(root)
}

fn authorized_scale_edit<T: Copy + Eq>(live: Option<T>, sources: impl IntoIterator<Item = (bool, Option<T>)>) -> Option<T> {
    let live = live?;
    let mut observed = false;
    for (changed, owner) in sources {
        if changed {
            observed = true;
            if owner != Some(live) { return None; }
        }
    }
    observed.then_some(live)
}

#[test]
fn w52_scale_live_edit_uses_only_the_surface_seen_by_changed_views() {
    let a = (1, 2, 3); // connection, output, resource
    let b = (2, 2, 3);
    assert_eq!(authorized_scale_edit(Some(a), [(true, Some(a)), (false, Some(b))]), Some(a));
    assert_eq!(authorized_scale_edit(Some(a), [(true, Some(a)), (true, Some(a))]), Some(a));
    assert_eq!(authorized_scale_edit(None, [(true, Some(a))]), None);
    assert_eq!(authorized_scale_edit(Some(b), [(true, Some(a))]), None);
    assert_eq!(authorized_scale_edit(Some(a), [(true, None)]), None);
    assert_eq!(authorized_scale_edit(Some(b), [(true, Some(a)), (true, Some(b))]), None);
    assert_eq!(authorized_scale_edit(Some(b), [(false, Some(b))]), None);
}

fn keep_scale_filter_intent(pending: bool, edited: bool, version: u32) -> bool {
    // Zero is an unknown capability, not a negotiated legacy peer.
    (pending || edited) && !matches!(version, 1 | 2)
}

fn scale_filter_ticket(status: game_scaling::Status) -> Option<game_scaling::Ticket> {
    match status {
        game_scaling::Status::Ready(ticket) | game_scaling::Status::Pending { ticket, .. } => Some(ticket),
        game_scaling::Status::Applied(receipt) => Some(receipt.ticket),
        game_scaling::Status::Failed { retry_ready, .. } => retry_ready,
        _ => None,
    }
}

fn same_scale_filter_lease(old: game_scaling::Ticket, now: game_scaling::Ticket) -> bool {
    old.connection_generation == now.connection_generation && old.output_generation == now.output_generation
        && old.resource_generation == now.resource_generation
}

fn scale_wire_filter(selected: ScalingFilter, owned_filter: bool) -> Option<NativeTextureFilter> {
    NativeTextureFilter::for_selection(selected).or(owned_filter.then_some(NativeTextureFilter::Native))
}

fn scale_retry_ready(status: game_scaling::Status, desired: game_scaling::Mode) -> Option<game_scaling::Ticket> {
    match status {
        game_scaling::Status::Ready(ticket) => Some(ticket),
        game_scaling::Status::Failed { failure, retry_ready } if failure.mode == desired => retry_ready,
        _ => None,
    }
}

// First selection is one launch-scoped intent. A worker reattachment is
// observational only; subsequent submissions require actual selection change
// (which retires this intent) or a single fresh Retry action.
fn should_issue_scale(status: game_scaling::Status, desired: game_scaling::Mode,
    previously_sent: bool, explicit_retry: bool) -> bool {
    scale_retry_ready(status, desired).is_some()
        && (!previously_sent || explicit_retry)
}

#[cfg(test)]
#[test]
fn w52_uncertain_filter_edit_survives_until_v3_and_cannot_clear_another_lease() {
    use game_scaling::Ticket;
    let first = Ticket { connection_generation: 7, output_generation: 11, resource_generation: 13, seq: 17 };
    let pending = keep_scale_filter_intent(false, true, 0);
    assert!(pending && keep_scale_filter_intent(pending, false, 0));
    assert!(keep_scale_filter_intent(pending, false, 3));
    assert!(!keep_scale_filter_intent(pending, false, 1));
    assert!(!keep_scale_filter_intent(pending, false, 2));
    assert!(!keep_scale_filter_intent(false, false, 3));
    assert!(same_scale_filter_lease(first, Ticket { seq: 0, ..first }));
    assert!(!same_scale_filter_lease(first, Ticket { connection_generation: 8, ..first }));
    assert!(!same_scale_filter_lease(first, Ticket { output_generation: 12, ..first }));
    assert!(!same_scale_filter_lease(first, Ticket { resource_generation: 14, ..first }));
    assert_eq!(scale_wire_filter(ScalingFilter::Nearest, false), Some(NativeTextureFilter::Nearest));
    for delegated in [ScalingFilter::Integer, ScalingFilter::Fsr] {
        assert_eq!(scale_wire_filter(delegated, false), None);
        assert_eq!(scale_wire_filter(delegated, true), Some(NativeTextureFilter::Native));
    }
}

#[cfg(test)]
#[test]
fn w29_native_scaling_one_shot_requires_current_ready_and_explicit_retry() {
    use game_scaling::{Failure, FailureKind, Mode, Status, Ticket};
    let ready = Ticket { connection_generation: 1, output_generation: 2, resource_generation: 3, seq: 0 };
    let q = Ticket { seq: 1, ..ready };
    let replacement = Ticket { connection_generation: 2, output_generation: 4, resource_generation: 5, seq: 0 };
    assert!(should_issue_scale(Status::Ready(ready), Mode::Fit, false, false));
    assert!(!should_issue_scale(Status::Ready(replacement), Mode::Fit, true, false));
    assert!(should_issue_scale(Status::Ready(replacement), Mode::Fit, true, true));
    for kind in [FailureKind::Rejected, FailureKind::TimedOut, FailureKind::Unconfirmed] {
        let failure = Failure { ticket: q, mode: Mode::Fit, kind };
        let without = Status::Failed { failure, retry_ready: None };
        assert!(!should_issue_scale(without, Mode::Fit, true, true));
        let with = Status::Failed { failure, retry_ready: Some(replacement) };
        assert!(!should_issue_scale(with, Mode::Fit, true, false));
        assert!(should_issue_scale(with, Mode::Fit, true, true));
        assert!(!should_issue_scale(with, Mode::Fill, true, true));
    }
    assert!(!should_issue_scale(Status::Pending { ticket: q, mode: Mode::Fit }, Mode::Fit, true, true));
    assert!(!should_issue_scale(Status::ProviderUnavailable, Mode::Fit, true, true));
    assert_eq!(native_scaling_delta(Some(ScalingMode::Fit), Some(ScalingMode::Fill), true), None);
    assert_eq!(native_scaling_delta(None, Some(ScalingMode::Fit), false), None);
    assert_eq!(choose_scale_lane(Some(ScalingFilter::Linear), Some(ScalingFilter::Nearest), None, false,
        Some(ScalingFilter::Linear), Some(ScalingFilter::Linear), Some(ScalingFilter::Linear)),Some(ScalingFilter::Nearest));
    assert_eq!(choose_scale_lane(Some(ScalingMode::Auto), Some(ScalingMode::Auto), None, false,
        Some(ScalingMode::Fit), Some(ScalingMode::Fit), Some(ScalingMode::Fit)),Some(ScalingMode::Fit));
    assert_eq!(native_scaling_delta(Some(ScalingMode::Fit), Some(ScalingMode::Fill), false), Some(ScalingMode::Fill));
    assert_eq!(native_scaling_delta(Some(ScalingMode::Fill), Some(ScalingMode::Fit), false), Some(ScalingMode::Fit));
}

// Keep the two genuine generation domains separate even if their integer
// values coincide. An authenticated private game-output observation is not a
// passive layer's presentation receipt, and vice versa.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
enum ManagedSteamHudOutput {
    Native(u64),
    Hook {
        connection: u64,
        output: u32,
        resource: u32,
        peer: u32,
        birth: u64,
    },
}

impl ManagedSteamHudOutput {
    fn from_hook(proof: game_scaling::NativeForegroundProof) -> Self {
        Self::Hook {
            connection: proof.connection_generation,
            output: proof.output_generation,
            resource: proof.resource_generation,
            peer: proof.peer_pid,
            birth: proof.peer_start_ticks,
        }
    }

    fn path(self) -> crate::overlay::ManagedGameHudPath {
        match self {
            Self::Native(_) => crate::overlay::ManagedGameHudPath::NativeLayer,
            Self::Hook { .. } => crate::overlay::ManagedGameHudPath::Hook,
        }
    }

    fn generation(self) -> u64 {
        match self {
            Self::Native(output) => output,
            Self::Hook { output, .. } => u64::from(output),
        }
    }
}

fn clear_steam_hud_binding(overlay: &mut crate::overlay::Overlay, main: &Context) {
    overlay.set_managed_game_hud_path(main, None);
    overlay.sync_managed_game_hud(main, None, None, false);
}

fn hook_hud_output(
    bound: bool,
    retiring_native: bool,
    proof: Option<ManagedSteamHudOutput>,
) -> Option<ManagedSteamHudOutput> {
    // The retiring passive surface may still have a buffer on screen.
    // Do not expose the hook HUD until that host reports Hidden/Closed.
    proof.filter(|proof| bound && !retiring_native && matches!(proof,
        ManagedSteamHudOutput::Hook { connection, output, resource, peer, birth }
            if *connection != 0 && *output != 0 && *resource != 0 && *peer > 1 && *birth != 0))
}

impl GameMenu {
    fn live_hook_hud_output(&self, (owner, login, app, launch): (u64, u64, u32, u64))
        -> Option<ManagedSteamHudOutput>
    {
        let scope = game_scaling::Scope::new(owner, login, app, launch)?;
        // Read the existing authenticated native foreground observer only.
        // Do not create a surface, issue a scaling request, or use a cached
        // Apply result; the sealed proof includes current output and peer.
        self.game_scaling.native_foreground(scope).map(ManagedSteamHudOutput::from_hook)
    }

    /// Returns true when the source/generation changed, including transitions
    /// between equal numeric keys. Fence the old overlay before publishing.
    fn replace_managed_hud_context(
        &mut self,
        next: Option<(ManagedSteamHudOutput, crate::odin_sway::game_input::ForegroundProof)>,
    ) -> bool {
        let changed = self.managed_hud_context.as_ref().map(|(output, _)| *output)
            != next.as_ref().map(|(output, _)| *output);
        self.managed_hud_context = next;
        changed
    }

    fn retire_bridge_passive_hud(&mut self, main: &Context, overlay: &mut crate::overlay::Overlay) {
        if let Some(mut toast) = self.toast_layer.take() {
            toast.close();
            toast.retire_managed_hud(main, overlay, true);
        } else {
            // A receipt can outlive the passive worker, even on the early-return path.
            clear_steam_hud_binding(overlay, main);
            overlay.sync_managed_shortcut_hud(main, None, None, false);
        }
        self.managed_hud_context = None;
        self.managed_shortcut_context = None;
    }

    pub(super) fn managed_game_hud_context(&self) -> Option<(u64, bool)> {
        let (output, proof) = self.managed_hud_context.as_ref()?;
        let permitted = self.managed_hud_owner.is_some_and(|scope| {
            proof.matches(scope) && match output {
                ManagedSteamHudOutput::Native(generation) => *generation != 0 && !self.managed_hook_bound,
                ManagedSteamHudOutput::Hook { .. } => self.managed_hook_bound
                    && self.live_hook_hud_output(scope) == Some(*output),
            }
        });
        permitted.then_some((output.generation(), true))
    }
    /// The only public shortcut HUD context: exact same live launch and
    /// current passive-output readback. Never manufacture one from a profile.
    pub(super) fn managed_shortcut_hud_context(&self) -> Option<ManagedShortcutHudKey> {
        let (key, lease, at) = self.managed_shortcut_context.as_ref()?;
        (at.elapsed() <= Duration::from_millis(600) && key.matches_lease(lease)).then_some(*key)
    }
    /// Validated compositor geometry for the current native scaling scope.
    pub(super) fn managed_game_scaling_status(&self, scope: game_scaling::Scope) -> game_scaling::Status {
        self.game_scaling.status(scope)
    }

    fn fence_managed_game_scaling(&mut self, ctx: &Context) {
        crate::overlay::sync_managed_render(ctx, None);
        crate::overlay::select_wayland_tearing(ctx, None);
        self.game_scaling.revoke();
        self.native_render_selected = None;
        self.native_render_root_selection = None;
        self.native_render_panel_half = None;
        let panel = self.native_scaling_drawer.take();
        if let Some((owner, _, app, playing_revision)) = self.native_scaling_context.take() {
            let context = NativePerfContext { owner, app, playing_revision };
            super::quick_access::perf_profile::publish_native_scaling(ctx, context, None);
            if let Some((visit, panel)) = panel {
                crate::overlay::unbind_wayland_tearing_drawer(&panel, visit);
                super::quick_access::perf_profile::retire_native_perf_drawer(&panel, context, visit);
                super::quick_access::perf_profile::publish_native_scaling(&panel, context, None);
            }
        }
        self.native_scaling_intent = None;
        self.native_scaling_fresh = false;
        self.native_scaling_filter_pending = false;
        self.native_scaling_edit_owner = None;
        self.native_scaling_unapplied = false;
        self.native_scaling_filter_revision = 0;
        self.native_scaling_wire_filter = None;
        self.native_scaling_root_selection = None;
        self.native_scaling_panel_selection = None;
        self.native_scaling_sent = false;
        self.native_scaling_attempt = None;
        self.native_scaling_success = None;
        self.native_scaling_profile_started = false;
        self.native_scaling_profile = None;
        self.native_scaling_canonical = None;
        self.native_scaling_last = None;
    }

    fn sync_managed_game_scaling(
        &mut self, ctx: &Context, rt: &tokio::runtime::Runtime, owned: Option<(u64, u64, u32, u64)>,
    ) {
        use super::quick_access::perf_profile::{
            NativeFilterCommit, NativeScaleRetry, NativeScalingView, native_drawer_filter_revision,
            native_scale_edit_owner,
            native_perf_selection_for_login, publish_native_scaling, publish_native_scaling_view, retire_native_perf_drawer,
            take_native_scaling_retry,
        };
        use client::perf_profile::{LoadStatus, default_profiles_path, load_from_path};
        let Some((owner, login, app, playing_revision)) = owned else {
            self.fence_managed_game_scaling(ctx);
            return;
        };
        let Some(scope) = game_scaling::Scope::new(owner, login, app, playing_revision) else {
            self.fence_managed_game_scaling(ctx);
            return;
        };
        let key = (owner, login, app, playing_revision);
        let context = NativePerfContext { owner, app, playing_revision };
        if self.native_scaling_context != Some(key) {
            self.fence_managed_game_scaling(ctx);
            self.native_scaling_context = Some(key);
        }

        // A warm renderer can reuse its egui Context across visits. The
        // actual mapped drawer instance and its birth login/game own its
        // selection; an old or closing layer is not authoritative.
        let panel = self.drawer.as_ref()
            .filter(|d| d.mapped && !d.closing && d.native_instance != 0
                && d.native_perf_birth == Some(key))
            .and_then(|d| d.runtime.as_ref().map(|rt| (d.native_instance, rt.ctx.clone())));
        let changed_panel = panel.as_ref().map(|(id, _)| *id)
            != self.native_scaling_drawer.as_ref().map(|(id, _)| *id);
        let previous_half = self.native_render_panel_half.take();
        let departing_visit = changed_panel.then(|| self.native_scaling_drawer.as_ref().map(|(visit, _)| *visit)).flatten();
        let mut drawer_filter_edit = false;
        let mut departing_edit_owner = None;
        let departing_intent = if changed_panel {
            let previous = self.native_scaling_drawer.take().and_then(|(visit, old)| {
                drawer_filter_edit = native_drawer_filter_revision(&old, context, login, visit)
                    .is_some_and(|revision| revision != self.native_scaling_filter_revision);
                let saved = native_perf_selection_for_login(&old, context, Some(login), Some(visit));
                departing_edit_owner = native_scale_edit_owner(&old, context, login, Some(visit));
                crate::overlay::unbind_wayland_tearing_drawer(&old, visit);
                retire_native_perf_drawer(&old, context, visit);
                if saved.is_some() { publish_native_scaling(&old, context, None); }
                saved
            });
            self.native_scaling_drawer = panel;
            self.native_scaling_filter_revision = 0;
            previous
        } else {
            None
        };
        if let Some(revision) = self.native_scaling_drawer.as_ref().and_then(|(visit, panel)|
            native_drawer_filter_revision(panel, context, login, *visit))
        {
            // A -> B -> A can happen between producer polls; the actual
            // drawer revision still invalidates A's old sample.
            drawer_filter_edit |= revision != self.native_scaling_filter_revision;
            self.native_scaling_filter_revision = revision;
        }
        let panel_profile = self.native_scaling_drawer.as_ref().and_then(|(visit, panel)| {
            native_perf_selection_for_login(panel, context, Some(login), Some(*visit))
        });
        let root_profile = native_perf_selection_for_login(ctx, context, Some(login), None);
        let pair = |p: &NativeRenderProfile| (p.scaling_mode,p.scaling_filter);
        let panel_now = panel_profile.as_ref().map(pair);
        let root_now = root_profile.as_ref().map(pair);
        let departed = departing_intent.as_ref().map(pair);
        // Merge just the lane actually edited. A stale drawer snapshot that
        // changes only Pixel must not revert ROOT's independently chosen Fit.
        let pp = self.native_scaling_panel_selection;
        let pr = self.native_scaling_root_selection;
        let selected = self.native_scaling_intent;
        let chosen = choose_scale_lane(pp.map(|v| v.0),panel_now.map(|v| v.0),departed.map(|v| v.0),
            changed_panel,pr.map(|v| v.0),root_now.map(|v| v.0),selected.map(|v| v.0))
            .zip(choose_scale_lane(pp.map(|v| v.1),panel_now.map(|v| v.1),departed.map(|v| v.1),
                changed_panel,pr.map(|v| v.1),root_now.map(|v| v.1),selected.map(|v| v.1)));
        let panel_changed = !changed_panel && pp.zip(panel_now).is_some_and(|(old, new)| old != new);
        let departed_changed = pp.zip(departed).is_some_and(|(old, new)| old != new);
        let root_changed = pr.zip(root_now).is_some_and(|(old, new)| old != new);
        let panel_edit_owner = self.native_scaling_drawer.as_ref()
            .and_then(|(visit, panel)| native_scale_edit_owner(panel, context, login, Some(*visit)));
        let root_edit_owner = native_scale_edit_owner(ctx, context, login, None);
        let drawer_edit_owner = if changed_panel && departing_intent.is_some() {
            departing_edit_owner
        } else {
            panel_edit_owner
        };
        if changed_panel || panel_now.is_some() { self.native_scaling_panel_selection = panel_now; }
        if root_now.is_some() { self.native_scaling_root_selection = root_now; }
        let previous_root = self.native_render_root_selection;
        if let Some(root) = root_profile.as_ref() {
            self.native_render_root_selection = Some((root.half_rate_shading, root.fps_limit, root.allow_tearing));
        }
        // A ROOT snapshot is not a newer intent merely because a panel
        // closed. Only actual changes to its independent lanes can replace
        // the last accepted native selection after the drawer departs.
        let mut last_render = self.native_render_selected.take();
        if let (Some(last), Some(departing)) = (last_render.as_mut(), departing_intent.as_ref()) {
            // Its last edit can land on the frame in which the mapped drawer closes.
            last.allow_tearing = departing.allow_tearing;
        }
        self.native_render_selected = choose_native_render_profile(
            panel_profile, root_profile, previous_root, last_render,
        );
        if self.native_render_selected.is_none() && !self.native_scaling_profile_started {
            self.native_scaling_profile_started = true;
            let (send, recv) = mpsc::sync_channel(1);
            self.native_scaling_profile = Some(recv);
            let wake = ctx.clone();
            let _ = rt.spawn_blocking(move || {
                // Canonical launch policy is only intent. Never use
                // an unread/corrupt snapshot or an environment hint as proof.
                let (store, status) = load_from_path(&default_profiles_path());
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let saved = client::odin_display::saved_scaling_for_managed_launch(app);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let saved = None;
                let profile = (!matches!(status, LoadStatus::CorruptFallback))
                    .then(|| store.launch_profile(Some(app), saved));
                let _ = send.try_send(profile);
                wake.request_repaint();
            });
        }
        if let Some(recv) = &self.native_scaling_profile {
            match recv.try_recv() {
                Ok(value) => {
                    self.native_scaling_canonical = value;
                    self.native_scaling_profile = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.native_scaling_profile = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        // The read-only native foreground observation is active even before a
        // scale preference resolves. The render owner does not depend on an
        // Apply/result for scaling. No stale cached geometry on failed proof.
        self.game_scaling
            .sync_foreground(Some(scope), Instant::now());
        let mut render_profile = self.native_render_selected.or(self.native_scaling_canonical);
        let selected = chosen.or(self
            .native_scaling_canonical
            .as_ref()
            .map(pair));
        let scale_change =
            selected.is_some_and(|v| self.native_scaling_intent.is_some_and(|old| old.0 != v.0));
        let mut intent = if scale_change {
            // Fence sibling readback during a policy edit. Scaling itself
            // stays on the exact authenticated resource, not a replacement worker.
            None
        } else {
            render_profile.as_ref().and_then(|profile| self.game_scaling.managed_render_intent(scope, profile))
        };
        if let Some((next, previous)) = departing_half_rate_profile(previous_half, key,
            departing_visit, departing_intent, panel_profile, previous_root, root_profile,
            self.native_render_selected, intent)
        {
            // Rebuild via the existing authority lookup, not by editing the
            // already issued intent. A reconfigure/loss between the two
            // lookups withdraws this frame, and cannot retain the late edit.
            intent = self.game_scaling.managed_render_intent(scope, &next)
                .filter(|fresh| previous.matches(key, previous.visit, *fresh)
                    && fresh.half_rate == next.half_rate_shading);
            if intent.is_some() {
                self.native_render_selected = Some(next);
                render_profile = Some(next);
            }
        }
        // Retire the old visit even if its final preference/readback is
        // missing. Never lend its last value to a new visit or resource.
        self.native_render_panel_half = self.native_scaling_drawer.as_ref().and_then(|(visit, _)|
            NativeRenderHalfVisit::new(key, *visit, panel_profile?, intent?));
        let profile = render_profile.as_ref();
        crate::overlay::sync_managed_render(ctx, intent.map(|intent| (login, intent)));
        crate::overlay::select_wayland_tearing(ctx,
            intent.zip(profile).map(|(intent, p)| (login, intent.scope, p.allow_tearing)));
        if let Some((visit, panel)) = self.native_scaling_drawer.as_ref() {
            if let Some(intent) = intent {
                crate::overlay::bind_wayland_tearing_drawer(ctx, panel, *visit);
                crate::overlay::publish_managed_render_feedback(ctx, panel, login, Some(*visit), intent);
            } else {
                crate::overlay::unbind_wayland_tearing_drawer(panel, *visit);
                retire_native_perf_drawer(panel, context, *visit);
            }
        }
        let Some(selection @ (selected, selected_filter)) = selected else { return; };
        let old = self.native_scaling_intent.replace(selection);
        let filter_edit = drawer_filter_edit || old.is_some_and(|v| v.1 != selected_filter);
        let live_owner = self.game_scaling.native_foreground(scope);
        let edit_owner = authorized_scale_edit(live_owner, [
            (panel_changed, panel_edit_owner),
            (departed_changed, departing_edit_owner),
            (root_changed, root_edit_owner),
            (drawer_filter_edit, drawer_edit_owner),
        ]);
        // The initial saved launch policy may wait for its first Ready. A
        // live edit may only wait on its original authenticated foreground.
        // In particular, a same-app surface replacement is not a new click.
        if self.native_scaling_edit_owner.is_some() && self.native_scaling_edit_owner != live_owner {
            self.native_scaling_edit_owner = None;
            self.native_scaling_fresh = false;
            self.native_scaling_filter_pending = false;
            self.native_scaling_sent = true;
        }
        if scale_change || filter_edit {
            self.native_scaling_edit_owner = edit_owner;
            self.native_scaling_unapplied = true;
            self.native_scaling_sent = true;
            self.native_scaling_fresh = edit_owner.is_some() && (scale_change || self.native_scaling_fresh);
            self.native_scaling_filter_pending = edit_owner.is_some()
                && keep_scale_filter_intent(self.native_scaling_filter_pending, filter_edit, 0);
        }
        if scale_change {
            self.native_scaling_last = None;
            self.native_scaling_attempt = None;
            publish_native_scaling(ctx, context, None);
            if let Some((_, panel)) = &self.native_scaling_drawer {
                publish_native_scaling(panel, context, None);
            }
        }
        let desired = match selected {
            ScalingMode::Auto => game_scaling::Mode::Auto,
            ScalingMode::Integer => game_scaling::Mode::Integer,
            ScalingMode::Fit => game_scaling::Mode::Fit,
            ScalingMode::Stretch => game_scaling::Mode::Stretch,
            ScalingMode::Fill => game_scaling::Mode::Fill,
        };
        self.game_scaling.sync_foreground(Some(scope), Instant::now());
        let map_ticket = |t: game_scaling::Ticket| NativePerfTicket {
            context, connection_generation: t.connection_generation,
            output_generation: u64::from(t.output_generation),
            resource_generation: u64::from(t.resource_generation),
            request_id: u64::from(t.seq),
        };
        let before = self.managed_game_scaling_status(scope);
        // Preserve queued actions through a transient gate lock. A legacy
        // peer never gets a geometry Apply merely because the filter changed.
        if before == game_scaling::Status::Checking { return; }
        let (wire_version, permission) = self.game_scaling.texture_support(scope);
        self.native_scaling_filter_pending = keep_scale_filter_intent(
            self.native_scaling_filter_pending, false, wire_version);
        let filter_authorized = wire_version >= 3 && permission == Some(true);
        let current_ticket = scale_filter_ticket(before);
        let owns_filter = self.native_scaling_wire_filter.zip(current_ticket).is_some_and(|((old, filter), now)|
            filter != NativeTextureFilter::Native && same_scale_filter_lease(old, now));
        let wire_filter = filter_authorized.then(||
            scale_wire_filter(selected_filter, self.native_scaling_filter_pending && owns_filter)).flatten();
        if filter_authorized && current_ticket.is_some() && wire_filter.is_none() {
            // Delegated FSR/Integer with no owned native override to clear
            // cannot make a lone geometry call.
            self.native_scaling_filter_pending = false;
        }
        let filter_fresh = self.native_scaling_filter_pending && wire_filter.is_some();
        let fresh = self.native_scaling_fresh || filter_fresh;
        if let game_scaling::Status::Failed { failure, .. } = before
            && failure.mode == desired && !self.native_scaling_fresh
            && self.native_scaling_attempt.is_none_or(|t| t == failure.ticket) {
            self.native_scaling_attempt = Some(failure.ticket);
            self.native_scaling_sent = true;
        }
        let retry_offer = |status, attempted: bool, attempt: Option<game_scaling::Ticket>| {
            let ready = scale_retry_ready(status, desired)?;
            let attempt = attempt.filter(|_| attempted)?;
            Some(NativeScaleRetry { ready: map_ticket(ready), attempt: map_ticket(attempt), desired: selected })
        };
        let offer = retry_offer(before, self.native_scaling_sent, self.native_scaling_attempt);
        // Always drain both current view queues. A stale click for a retired
        // output/resource or old attempt cannot authorize a later Ready.
        let root_retry = take_native_scaling_retry(ctx, context, login, None, offer);
        let panel_retry = self.native_scaling_drawer.as_ref().is_some_and(|(visit, panel)|
            take_native_scaling_retry(panel, context, login, Some(*visit), offer));
        let fresh_ready = fresh && self.native_scaling_edit_owner.is_some()
            && matches!(before, game_scaling::Status::Applied(_) | game_scaling::Status::Ready(_)
                | game_scaling::Status::Failed { retry_ready: Some(_), .. });
        // Unknown texture capability does not block an independent
        // geometry edit/Retry, and cannot itself cause a legacy Apply.
        if fresh_ready || should_issue_scale(before, desired, self.native_scaling_sent, root_retry || panel_retry) {
            let expected = if fresh_ready {
                self.native_scaling_edit_owner
            } else {
                self.game_scaling.native_foreground(scope)
            }.filter(|proof| scale_filter_ticket(before).is_some_and(|ticket| proof.owns_ticket(ticket)));
            match self.game_scaling.request_filtered(scope, desired, wire_filter, fresh, expected) {
                Ok(game_scaling::Submission::Sent(ticket)) => {
                    self.native_scaling_sent = true;
                    self.native_scaling_attempt = Some(ticket);
                    self.native_scaling_fresh = false;
                    self.native_scaling_wire_filter = wire_filter.map(|filter| (ticket, filter));
                    if filter_fresh { self.native_scaling_filter_pending = false; }
                }
                Ok(game_scaling::Submission::AlreadyApplied(r)) => {
                    self.native_scaling_sent = true;
                    self.native_scaling_attempt = Some(r.ticket);
                    self.native_scaling_fresh = false;
                    self.native_scaling_wire_filter = wire_filter.map(|filter| (r.ticket, filter));
                }
                Err(game_scaling::Blocked::TransportFailed) => {
                    // A send failure may follow admission; don't replay it.
                    self.native_scaling_fresh = false;
                    if filter_fresh { self.native_scaling_filter_pending = false; }
                    self.native_scaling_sent = true;
                }
                Err(_) => {}
            }
        }
        let status = self.managed_game_scaling_status(scope);
        let mut unconfirmed = false;
        let receipt = match status {
            game_scaling::Status::Ready(ticket) => Some((ticket, NativePerfPhase::Ready)),
            game_scaling::Status::Pending { ticket, mode } if mode == desired && self.native_scaling_attempt == Some(ticket) =>
                Some((ticket, NativePerfPhase::Pending)),
            game_scaling::Status::Applied(r) if r.mode == desired && r.commit != 0 && self.native_scaling_attempt == Some(r.ticket) => {
                if !self.native_scaling_fresh && !self.native_scaling_filter_pending
                    && wire_filter == r.filter.map(|readback| readback.requested)
                    && (wire_filter.is_none() || r.filter.is_some_and(|receipt|
                        receipt.configured == wire_filter && receipt.sampled == wire_filter))
                {
                    self.native_scaling_unapplied = false;
                }
                self.native_scaling_success = Some(selected);
                Some((r.ticket, NativePerfPhase::Applied { sequence: u64::from(r.commit) }))
            }
            game_scaling::Status::Failed { failure, .. } if failure.mode == desired && !self.native_scaling_fresh && self.native_scaling_attempt == Some(failure.ticket) => {
                self.native_scaling_attempt = Some(failure.ticket);
                self.native_scaling_sent = true;
                let phase = match failure.kind {
                    game_scaling::FailureKind::Rejected => NativePerfPhase::Rejected,
                    game_scaling::FailureKind::TimedOut => NativePerfPhase::TimedOut,
                    game_scaling::FailureKind::Unconfirmed => {
                        unconfirmed = true;
                        NativePerfPhase::Unavailable
                    }
                };
                Some((failure.ticket, phase))
            }
            // Lock-busy is not a revoke. Do not retire a pending honest receipt.
            game_scaling::Status::Checking => return,
            _ => None,
        };
        let feedback = receipt.map(|(t, phase)| NativePerfFeedback {
            ticket: map_ticket(t), desired: selected, phase,
        });
        let sampled_filter = if !self.native_scaling_filter_pending
            && let game_scaling::Status::Applied(r) = status
            && self.native_scaling_attempt == Some(r.ticket)
            && wire_filter == r.filter.map(|readback| readback.requested)
            && r.mode == desired && filter_authorized
        {
            NativeFilterCommit::from_applied(context, r)
        } else { None };
        let view = NativeScalingView {
            retry: retry_offer(status, self.native_scaling_sent, self.native_scaling_attempt),
            previous_success: self.native_scaling_success,
            unconfirmed,
            awaiting_application: self.native_scaling_unapplied,
            sampled_filter,
        };
        publish_native_scaling_view(ctx, context, login, None, selected, feedback, view);
        if let Some((visit, panel)) = &self.native_scaling_drawer {
            let accepted = publish_native_scaling_view(panel, context, login, Some(*visit), selected, feedback, view);
            if accepted && (changed_panel || self.native_scaling_last != Some(status)) {
                panel.request_repaint();
            }
        }
        self.native_scaling_last = Some(status);
    }

    pub(super) fn has_unbridged_drawer(&self) -> bool {
        self.unbridged_pad_owner().is_some()
    }

    pub(super) fn unbridged_pad_owner(&self) -> Option<u64> {
        self.drawer.as_ref().filter(|d| d.accepts_unbridged_pad(self.controller.is_some()))
            .map(|d| d.native_instance)
    }

    /// Native input is owned by one drawer instance. A mapped bridge
    /// transition and every cancelled/focus-lost edge retire the old hold.
    pub(super) fn cancel_native_pad(&mut self) {
        if let Some(drawer) = &mut self.drawer {
            drawer.cancel_native_pad();
        }
    }

    pub(super) fn push_unbridged_pad_edge(&mut self, down: bool, start: Option<Instant>,
        sampled_at: Instant, owner: u64, app_id: u32, revision: u64) {
        if !self.has_unbridged_drawer() { self.cancel_native_pad(); return; }
        let Some(drawer) = self.drawer.as_mut() else { return; };
        if !drawer.mapped || drawer.keyboard_focus != Some(true) || drawer.native_instance == 0
            || owner == 0 || app_id == 0 || revision == 0
            || Instant::now().saturating_duration_since(sampled_at) > Duration::from_millis(250)
        {
            drawer.cancel_native_pad();
            return;
        }
        let Some(menu) = drawer.sheet.menu.as_mut() else { return; };
        if menu.native_pad_edge(down, start, sampled_at, drawer.native_instance, owner, app_id, revision) {
            // Only the validated dangerous release may enqueue an A.
            drawer.unbridged_presses.push(Press::A);
        }
    }

    pub(super) fn recording_uncovered(&self) -> bool {
        self.drawer.is_none() && self.toast_layer.is_none() && !self.paused
    }

    pub(super) fn recording_cover_is_menu(&self) -> bool {
        self.drawer.as_ref().is_some_and(|drawer| drawer.editor.is_none()
            && drawer.osk_after_close.is_none() && !self.recording_private_cover())
    }

    pub(super) fn recording_private_cover(&self) -> bool {
        self.paused || self.drawer.as_ref().is_some_and(|drawer| {
            drawer.editor.is_some() || drawer.osk_after_close.is_some()
                || drawer.sheet.pin_modal_open() || drawer.sheet.cloud_conflict.is_open()
                || drawer.sheet.activate_product.is_open() || drawer.sheet.launch_dialog
        })
    }

    #[cfg(test)]
    fn push_unbridged_pad_press(&mut self, press: Press) {
        self.push_unbridged_pad_press_with_direction(press, false);
    }

    pub(super) fn push_unbridged_pad_press_with_direction(&mut self, press: Press, fresh: bool) {
        if self.has_unbridged_drawer() && let Some(drawer) = &mut self.drawer {
            if press == Press::B { drawer.cancel_native_pad(); }
            if press == Press::A && drawer.sheet.menu.as_ref().is_some_and(|menu| menu.native_pad_blocks_press()) {
                return;
            }
            drawer.fresh_unbridged_direction = (fresh && drawer.unbridged_presses.is_empty())
                .then_some(press);
            drawer.unbridged_presses.push(press);
        }
    }

    #[cfg(test)]
    fn take_unbridged_pad_presses(&mut self) -> Vec<Press> {
        self.take_unbridged_pad_presses_with_direction().0
    }

    fn take_unbridged_pad_presses_with_direction(&mut self) -> (Vec<Press>, Option<Press>) {
        let eligible = self.has_unbridged_drawer();
        let Some(drawer) = &mut self.drawer else { return (Vec::new(), None) };
        let mut keys = std::mem::take(&mut drawer.unbridged_presses);
        let fresh = drawer.fresh_unbridged_direction.take();
        if !eligible { drawer.cancel_native_pad(); return (Vec::new(), None); }
        if keys.contains(&Press::B) {
            drawer.cancel_native_pad();
            keys.clear();
            keys.push(Press::B);
        } else if keys.iter().any(|k| matches!(k,Press::Move(_)|Press::Guide|Press::QuickAccess|Press::ToggleOsk)) {
            // No A may target a row or panel selected by the same unresolved
            // native batch (old physical hold cannot transfer to new focus).
            drawer.cancel_native_pad();
            keys.retain(|k| *k != Press::A);
        }
        let fresh = fresh.filter(|&press| keys.as_slice() == [press]);
        (keys, fresh)
    }

    // This is about the actual game/overlay lifetime, not whether InputPlumber
    // was enabled or ever started. Return the one edge that needs RETIRE.
    fn sync_drawer_lifetime(&mut self, playing: Playback, can_open_overlay: bool) -> bool {
        if can_open_overlay && playing != Playback::Idle { return false; }
        self.warm = None; // dropping the parked Host closes its worker
        let Some(drawer) = &mut self.drawer else { return false };
        drawer.disallow_warm();
        if can_open_overlay { return false; } // idle demo probe may own a cold drawer
        drawer.osk_after_close = None;
        if drawer.closing { return false; }
        if let Some(reply) = drawer.close(None) {
            self.pending_text_replies.push(reply);
        }
        drawer.bridge_owned
    }

    // An old worker keeps its private event channel while it tears down. Revoke
    // that drawer's latch as well, so a delayed negative ACK cannot refill us.
    fn clear_recovery(&mut self) {
        self.failed_draft = None;
        if let Some(drawer) = &mut self.drawer { drawer.clear_commit(); }
    }

    fn recover_hotkey(&mut self, drawer: &mut Drawer) {
        if let Some(owner) = drawer.keyboard_owner
            && drawer.editor.is_some()
            && let Some(text) = RecoverableGameDraft::consume(&mut self.failed_draft, owner, Instant::now())
        {
            drawer.editor = Some(game_keyboard::Editor::with_recovered_draft(text));
        }
    }

    pub(super) fn switch_managed_desktop(
        &mut self, rt: &tokio::runtime::Runtime, launcher: &std::path::Path, handoff: &std::path::Path,
    ) -> bool {
        if self.paused { return false; } // Never roll back a sleep/other owner's pause.
        let mut did_pause = false;
        let result = super::system::power::request_managed_desktop_switch(launcher, handoff, || {
            self.invalidate_input(true);
            did_pause = true;
            super::system::power::desktop_mode_receipt(rt)
        });
        if did_pause && result.is_err() { self.invalidate_input(false); }
        result.is_ok()
    }

    pub(super) fn revoke_decky(&mut self) {
        if let Some(drawer) = &mut self.drawer
            && let Some(qa) = &mut drawer.sheet.quick_access
        {
            qa.revoke_decky();
            drawer.dirty = true;
        }
    }

    fn retire_trial(&mut self) {
        if self.target_guard.as_ref().is_some_and(|g| g.is_trial()) {
            drop(self.target_guard.take());
            controller_target::diagnostics::invalidate();
        }
    }

    fn sync_target_owner(&mut self, target: Playback, active: bool) {
        if target == Playback::Idle {
            if !active || self.paused { self.retire_trial(); }
            if self.target_guard.as_ref().is_some_and(|g| !g.is_trial()) { self.target_guard = None; }
        }
        if self.game != target || target == Playback::Idle { self.target_wake_owner = None; }
    }

    fn release_target_for_launch(&mut self) {
        self.retire_trial();
        self.target_guard = None; // restore old game after bridge pause, before new apply/fence
    }

    fn take_target_wake(&mut self, target: Playback) -> bool {
        !self.paused && self.target_wake_owner.take().is_some_and(|owner|
            owner != Playback::Idle && owner == target && owner == self.game)
    }

    pub(super) fn close_for_account_change(&mut self) {
        self.target_wake_owner = None;
        if let Some(wake) = self.target_guard.as_ref().and_then(|g| g.wake.as_ref()) { wake.cancel(); }
        self.retire_trial();
        self.game_scaling.revoke();
        self.clear_recovery();
        self.overlay_debounce = ChordDebouncer::default();
        self.handoff_login.retire();
        self.warm = None;
        if let Some(tl) = &mut self.toast_layer
            && !tl.closing
        {
            tl.close();
        }
        if let Some(drawer) = &mut self.drawer {
            drawer.osk_after_close = None;
            drawer.disallow_warm();
            drawer.sheet.drafts = Default::default();
            drawer.sheet.chat_layout_cache = None;
            drawer.sheet.osk.reset_focus();
            if !drawer.closing
                && let Some(reply) = drawer.close(None)
            {
                self.pending_text_replies.push(reply);
            }
        }
    }

    pub(super) fn enqueue_scoped_replay(&mut self, queued: super::ReplayQueueStamp) {
        // The physical reader already stamped this edge. Never restamp here,
        // and bound the secondary host handoff while a frame is in flight.
        if !self.paused && self.replay_queue.len() < 8 { self.replay_queue.push(queued); }
    }

    pub(super) fn enqueue_scoped_screenshot(&mut self, queued: Option<crate::overlay::shot_route::PadStamp>) {
        if !self.paused && self.screenshot_queue.len() < 8 { self.screenshot_queue.push(queued); }
    }

    pub(super) fn invalidate_input(&mut self, preparing: bool) {
        self.replay_queue.clear();
        self.screenshot_queue.clear();
        crate::overlay::revoke_pending_screenshot();
        self.game_scaling.revoke();
        self.clear_recovery();
        self.overlay_debounce = ChordDebouncer::default();
        if preparing {
            self.retire_trial();
            if let Some(wake) = self.target_guard.as_ref().and_then(|g| g.wake.as_ref()) {
                wake.cancel(); // invalidate a slow job from an earlier wake
                if !self.paused && self.game != Playback::Idle { self.target_wake_owner = Some(self.game); }
            }
        }
        self.paused = preparing;
        if preparing {
            self.warm = None;
        }
        if let Some(tl) = &mut self.toast_layer
            && !tl.closing
        {
            tl.close();
        }
        // Retain the receiver until the worker finishes tearing down EGL.
        // Queued input and plugin permissions are revoked immediately.
        if let Some(drawer) = &mut self.drawer {
            if preparing { drawer.disallow_warm(); }
            drawer.osk_after_close = None;
            drawer.sheet.system.invalidate_status();
            if !drawer.closing && let Some(reply) = drawer.close(None) {
                self.pending_text_replies.push(reply);
            }
        }
        if let Some(bridge) = &mut self.controller {
            // Re-open input only after the old surface is gone.
            bridge.invalidate(preparing || self.drawer.is_some()
                || self.target_wake_owner.is_some() || self.target_ready.is_some());
        }
    }

    pub(super) fn new(ctx: &Context) -> Self {
        Self {
            test: probe_keys(ctx),
            enabled: bridge::enabled(),
            ..Default::default()
        }
    }
}

enum ProbeEvent {
    Key(Press),
    PluginFixture,
    PanelInfo,
    Language(bool),
    Pinyin,
    Text(bool),
    ActivatePlugin,
}

// A small, one-way test port inside the disposable demo namespace only.
// Only Home, allowlisted previews and the ephemeral language fixture can be activated.
// No general confirm, text, account access, network, or system bus.
fn probe_keys(ctx: &Context) -> Option<mpsc::Receiver<ProbeEvent>> {
    use std::{env, os::unix::net::UnixDatagram, path::Path};
    if !["AURORA_ISOLATED_PROBE", "AURORA_WAYLAND_PROBE", "AURORA_MENU_PROBE"]
        .iter()
        .all(|k| env::var(k).as_deref() == Ok("1"))
        || env::var("XDG_RUNTIME_DIR").as_deref() != Ok("/tmp/run")
        || !["--demo", "--no-local", "--no-auto-login", "--separate"]
            .iter()
            .all(|k| env::args().any(|v| v == *k))
        || Path::new("/dev/input").exists()
        || Path::new("/run/dbus/system_bus_socket").exists()
    {
        return None;
    }
    let text = env::var("AURORA_TEXT_FIXTURE").as_deref() == Ok("1")
        && env::var("HOME").as_deref() == Ok("/tmp/home") && !Path::new("/dev/dri/card1").exists();
    let pinyin = env::var("AURORA_PINYIN_FIXTURE").as_deref() == Ok("1")
        && env::var("HOME").as_deref() == Ok("/tmp/home") && !Path::new("/dev/dri/card1").exists();
    let language = language_probe::enabled();
    let fixture = env::var("AURORA_DECKY_FIXTURE").as_deref() == Ok("1") && env::var("HOME").as_deref() == Ok("/tmp/home")
        && !Path::new("/dev/dri/card1").exists();
    let panel = env::var("AURORA_COLOR_FIXTURE").as_deref() == Ok("1")
        && !Path::new("/dev/dri/card1").exists() && Path::new("/app/color.json").is_file();
    let socket = UnixDatagram::bind("/tmp/run/aurora-menu-probe").ok()?;
    let (send, recv) = mpsc::sync_channel(8);
    let main = odin_layer::Wake::new(ctx);
    std::thread::Builder::new()
        .name("menu-test".into())
        .spawn(move || {
            let mut buf = [0; 16];
            while let Ok(len) = socket.recv(&mut buf) {
                let key = if fixture && &buf[..len]==b"activate" {
                    ProbeEvent::ActivatePlugin
                } else if text && &buf[..len] == b"text" {
                    ProbeEvent::Key(Press::ToggleOsk)
                } else if text && matches!(&buf[..len], b"compose" | b"insert") {
                    ProbeEvent::Text(&buf[..len] == b"insert")
                } else if pinyin && &buf[..len] == b"ime" {
                    ProbeEvent::Pinyin
                } else if language && matches!(&buf[..len],b"lang" | b"lang-up") {
                    ProbeEvent::Language(&buf[..len] == b"lang-up")
                } else if panel && &buf[..len] == b"panel" {
                    ProbeEvent::PanelInfo
                } else if fixture && &buf[..len] == b"plugin" {
                    ProbeEvent::PluginFixture
                } else {
                    ProbeEvent::Key(match &buf[..len] {
                        b"guide" => Press::Guide,
                        b"home" => Press::A,
                        b"quick" => Press::QuickAccess,
                        b"back" => Press::B,
                        b"next" => Press::Rb,
                        b"prev" => Press::Lb,
                        _ => continue,
                    })
                };
                if send.send(key).is_err() {
                    break;
                }
                main.request();
            }
        })
        .ok()?;
    Some(recv)
}

struct OskHandoff {
    owner: Owner,
    capture: Option<CaptureEpoch>,
}

impl OskHandoff {
    fn is_live(&self) -> bool {
        self.capture.as_ref().is_none_or(CaptureEpoch::is_live)
    }
}

// Bound only the UI receiver lifetime. The layer worker still performs its
// own Wayland/EGL rollback; expiry is not a compositor acknowledgement.
const IDLE_DRAWER_DRAIN: Duration = Duration::from_millis(750);

fn next_native_drawer_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_update(std::sync::atomic::Ordering::Relaxed,
        std::sync::atomic::Ordering::Relaxed, |n| n.checked_add(1)).unwrap_or(0)
}

fn qam_epoch_id()->egui::Id {egui::Id::new("aurora.odin.qam-configure-generation")}
pub(super) fn qam_configure_generation(ctx:&Context)->Option<u64> {
    ctx.data(|d|d.get_temp::<u64>(qam_epoch_id())).filter(|g|*g!=0)
}
fn clear_qam_configure_generation(ctx:&Context) {
    quick_access::perf_profile::retire_native_refresh_retry(ctx);
    ctx.data_mut(|d|{d.remove_temp::<u64>(qam_epoch_id());});
    super::publish_qam_configure_generation(ctx,None);
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DismissFocusScope {
    app_id: u32,
    owner: KeyboardOwner,
    launch_epoch: u64,
    session: (u64, u64),
    wake: u64,
}

impl DismissFocusScope {
    fn current(app: &SteamApp, playback: Playback) -> Option<Self> {
        let Playback::Steam(app_id) = playback else { return None; };
        let owner = Drawer::keyboard_epoch(app);
        if app_id == 0 || app.state.playing != Some(app_id) || owner.0 == 0 || !owner.1
            || app.demo || app.exiting || app.resume.as_ref().is_some_and(|r| r.has_pending())
        {
            return None;
        }
        Some(Self {
            app_id,
            owner,
            launch_epoch: app.state.launch_epoch,
            session: app.qam_identity_epochs(),
            wake: crate::odin_resume::recovery::global_wake_epoch(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingDismissFocus {
    scope: DismissFocusScope,
    ticket: u64,
}

struct Drawer {
    runtime: Option<WarmLayer>,
    // The visible sheet/editor is cleared by close(), before late worker ACKs.
    // Keep this visit's logical owner until that worker actually retires.
    root_focus_layer: ForegroundLayer,
    warm: bool,
    parked: bool,
    bridge_owned: bool,
    bridge_capture: Option<CaptureEpoch>,
    // Keep the inherited capture only until the replacement's first MAPPED.
    replacement_capture: Option<CaptureEpoch>,
    size: Option<[u32; 2]>,
    input_epoch:u64,
    slot: bool,
    submitted: bool,
    mapped: bool,
    closing: bool,
    idle_close_deadline: Option<Instant>,
    osk_after_close: Option<OskHandoff>,
    dirty: bool,
    color_output: Option<super::color_pass::native_drawer::PaintOutput>,
    hud_timer: super::level_hud::LayerHudTimer,
    hud_wake: Option<Instant>,
    last_notice_state: Option<(NativeToastSignature, super::system::notif_rules::ToastCorner, Option<u8>)>,
    replay_notice_pending: Option<Option<NativeReplayNotice>>,
    replay_notice_visible: Option<NativeReplayNotice>,
    events: Vec<egui::Event>,
    keys: Vec<Press>,
    fresh_queued_direction: Option<Press>,
    fresh_unbridged_direction: Option<Press>,
    native_decky_input: input::NativeDeckyInputDrain,
    native_web_exclusive: bool,
    // Owned by this particular drawer, never by a later game, panel or reader.
    unbridged_presses: Vec<Press>,
    native_instance: u64,
    native_perf_birth: Option<(u64, u64, u32, u64)>,
    // The initial QAM key is replayed after Configure. Do not prime it twice.
    levels_primed_on_open: bool,
    pending_since: Option<Instant>,
    sheet: Box<BigPicture>,
    qa_qam: qa_state::LayerQam,
    keyboard_focus: Option<bool>,
    keyboard_withdrawn: bool,
    navigation: Option<odin_layer::Navigation>,
    navigation_owner: Option<KeyboardOwner>,
    shortcut_battery: Option<ShortcutBatteryVisit>,
    switched_window_revision: Option<u64>,
    // Fence text drafts to the same account *and* game launch, even on a
    // rapid restart with the same AppID and window title.
    keyboard_owner: Option<KeyboardOwner>,
    sound_owner: Option<(qa_state::LayerEpoch, Playback)>,
    keyboard_open_sound: bool,
    // Single-flight, on this drawer's private non-pooled keyboard worker.
    pending_commit_draft: Option<RecoverableGameDraft>,
    commit_waiting: bool,
    commit_refused: bool,
    // Logical focus returns synchronously. The compositor ticket is separate.
    focus_returned_on_dismiss: bool,
    pending_dismiss_focus: Option<PendingDismissFocus>,
    worker_closed: bool,
    ime: pinyin_probe::Trial,
    editor: Option<game_keyboard::Editor>,
    trace: bool,
    tcg: bool,
    started: Instant,
    drawer_opened_at: Option<f64>,
    last_label: Option<&'static str>,
    damage: damage::Damage,
}

impl Drop for Drawer {
    fn drop(&mut self) {
        // Guard failure, compositor disconnect and app teardown may bypass
        // close(). Stop repaint forwarding and revoke the panel before Host
        // is dropped in field order.
        if let Some(rt) = &self.runtime {
            rt.repaint.change(|s| s.reset(false));
        }
        self.revoke_input();
    }
}

fn hotkey_keyboard_owner(probe: bool, playing: Playback) -> Option<Owner> {
    let enabled = std::env::var("AURORA_GAME_KEYBOARD").as_deref() != Ok("0");
    resolve_game_keyboard_owner(probe, playing, enabled)
}

fn steamworks_keyboard_owner(
    req: &SteamworksTextInputRequest,
    has_swaysock: bool,
) -> Option<Owner> {
    if req.floating || has_swaysock {
        Some(Owner::Game(req.app_id))
    } else {
        None
    }
}

pub(super) fn resolve_game_keyboard_owner(probe: bool, playing: Playback, osk_enabled: bool) -> Option<Owner> {
    if probe {
        return Some(Owner::Demo);
    }
    if !osk_enabled {
        return None;
    }
    if let Some(id) = playing.profile() {
        Some(Owner::Game(id))
    } else if matches!(playing, Playback::Shortcut { profile: None, .. }) {
        Some(Owner::Shortcut)
    } else {
        None
    }
}

fn prime_qam_open(press: Press, prime: impl FnOnce()) -> bool {
    if press != Press::QuickAccess { return false; }
    prime();
    true
}

/// A fresh or pooled runtime already primed before Configure consumes its first
/// queued QAM key. Later Guide -> QAM switches need a new sample.
fn prime_on_qam_frame(primed_on_open: &mut bool) -> bool {
    !std::mem::take(primed_on_open)
}

#[test]
fn pooled_reopen_primes_again_but_does_not_double_issue_the_open_key() {
    let mut samples = 0;
    for _visit in 0..2 { // cold open, then the same parked runtime shown again
        let mut primed = prime_qam_open(Press::QuickAccess, || samples += 1);
        assert!(!prime_on_qam_frame(&mut primed));
        assert!(prime_on_qam_frame(&mut primed)); // subsequent in-layer switch
    }
    assert_eq!(samples, 2);
    let mut guide = prime_qam_open(Press::Guide, || panic!("Guide must not prime"));
    assert!(prime_on_qam_frame(&mut guide));
}

fn overlay_trigger(key: Press) -> Option<ChordTrigger> {
    match key {
        Press::Guide => Some(ChordTrigger::Guide),
        Press::QuickAccess => Some(ChordTrigger::QuickAccess), // dedicated QAM or Guide+A
        Press::ToggleOsk => Some(ChordTrigger::Keyboard),     // Guide+X
        _ => None,
    }
}

enum DrawerEdge {
    Deliver,
    Consumed,
    Retired(Option<game_keyboard::SteamworksTextReply>),
}

fn acquire_drawer_bridge(bridge: &mut bridge::Bridge, already_mapped: bool) {
    bridge.acquire();
    // The target fence can finish after the unbridged drawer's first buffer.
    // Bridge queues MAPPED behind ACQUIRE if its bus reset is still in flight.
    if already_mapped { bridge.notify(plumber::MAPPED); }
}

impl Drawer {
    fn route_edge(&mut self, key: Press) -> DrawerEdge {
        if self.closing || self.editor.as_ref().is_some_and(game_keyboard::Editor::native_edge_fenced) {
            return DrawerEdge::Consumed;
        }
        let editor = self.editor.is_some();
        // Explicit Back can roll back the opening before the first buffer.
        // A mounted keyboard owns system chords: cancel the old transaction
        // and drain the chord; never re-dispatch it to a menu or the game.
        if (key == Press::B && (editor || !self.mapped))
            || (editor && self.mapped && overlay_trigger(key).is_some())
        {
            return DrawerEdge::Retired(self.close(None));
        }
        // Only the constructor's opening key is eligible before MAPPED.
        // Extra A/X/RT edges here refer to the preceding surface or capture.
        if !self.mapped { DrawerEdge::Consumed } else { DrawerEdge::Deliver }
    }

    fn accepts_unbridged_pad(&self, has_controller: bool) -> bool {
        !self.closing && !self.bridge_owned && !has_controller
    }

    fn claim_open_bridge<B>(&mut self, bridge: Option<&mut B>, acquire: impl FnOnce(&mut B, bool)) {
        // A guard-originated edge already owns capture. A compositor-originated
        // open needs the same explicit acquisition as a Steamworks keyboard.
        if !self.closing && !self.bridge_owned && let Some(bridge) = bridge {
            self.cancel_native_pad();
            self.bridge_owned = true;
            acquire(bridge, self.mapped);
        }
    }

    fn disallow_warm(&mut self) {
        if std::mem::take(&mut self.warm) && self.closing && let Some(rt) = &self.runtime {
            // An earlier user close may already have queued Hide. Upgrade it
            // to a full close without canceling a private text commit twice.
            rt.host.close();
        }
    }

    fn take_warm(&mut self) -> Option<WarmLayer> {
        if let Some(rt)=&self.runtime {
            retire_native_seat_input(&rt.ctx, 0.0);
            clear_qam_configure_generation(&rt.ctx);
            nav_sound::clear_input_policy(&rt.ctx);
        }
        self.runtime.take()
    }

    fn shields_native_decky_edges(&mut self) -> bool {
        self.native_decky_input.blocked() || self.native_web_exclusive
            || self.sheet.quick_access.as_mut().is_some_and(quick_access::QuickAccess::native_web_input_present)
    }

    /// Called only for the compositor's KeyboardFocus message. A withdrawn
    /// keyboard is not a loss of the pad-driven exclusive layer.
    fn keyboard_focus_changed(&mut self, focus: Option<bool>, main: &Context, seat: Option<&Context>,
        state: &client::State, now: Instant) -> Option<game_keyboard::SteamworksTextReply> {
        let withdrawn = self.keyboard_focus == Some(true) && focus.is_none();
        if focus == Some(true) { self.keyboard_withdrawn = false; }
        if withdrawn {
            self.keyboard_withdrawn = true;
            // The retired wl_keyboard cannot deliver its final releases. Do
            // not synthesize them as clicks or replay queued edges on the parent.
            self.retire_decky_seat_epoch(now);
            self.clear_keyboard_epoch_queue();
            super::input::revoke_voice_input(main);
        }
        if self.keyboard_focus != focus {
            self.keyboard_focus = focus;
            self.dirty = true;
            if withdrawn || focus == Some(false) {
                self.sheet.sync_native_help_scope(None);
                self.events.clear();
                if let Some(editor) = self.editor.as_mut() {
                    editor.note_native_focus_lost();
                }
                if let Some(ctx) = seat {
                    retire_native_seat_input(ctx, now.saturating_duration_since(self.started).as_secs_f64());
                }
            }
        }
        let mut reply = None;
        // Text-input-v3 editors and granted navigation have their own focus.
        if !self.closing && self.editor.is_none()
            && !self.navigation.as_ref().is_some_and(odin_layer::Navigation::granted)
        {
            if focus == Some(false) {
                super::input::revoke_voice_input(main);
                self.clear_keyboard_epoch_queue();
                self.qa_qam.clear();
                reply = self.close(None);
            }
            if let Some(qa) = &mut self.sheet.quick_access {
                qa.system_focus(focus != Some(false));
            }
            if focus != Some(true) && self.sheet.guard_decky(false, state) {
                self.fresh_queued_direction = None;
                self.keys.clear();
                self.events.clear();
                self.pending_since = None;
            }
            self.dirty = true;
        }
        reply
    }

    fn accepts_seat_event(&self, event: &egui::Event) -> bool {
        // wl_keyboard gives physical_key; the still-live navigation protocol
        // sends physical_key=None. Do not strand pad-only QAM navigation.
        !self.keyboard_withdrawn || !matches!(event, egui::Event::Key { physical_key: Some(_), .. })
    }

    fn clear_keyboard_epoch_queue(&mut self) {
        self.events.clear();
        self.fresh_queued_direction = None;
        self.keys.clear();
        self.fresh_unbridged_direction = None;
        self.unbridged_presses.clear();
        self.pending_since = None;
        self.cancel_native_pad();
    }

    fn note_decky_return(drain: &mut input::NativeDeckyInputDrain, returned: bool, now: Instant) {
        if returned { drain.arm(now); }
    }

    fn retire_decky_seat_epoch(&mut self, now: Instant) {
        // The worker retires held contacts/keys at Configure. Their old
        // releases cannot reach this drawer, so requiring them here can
        // permanently hold the Decky drain. Keep an already protected
        // handoff fenced for the new epoch, including its late Guide tail.
        let protected = !self.native_decky_input.permits(Press::Guide, false, now);
        self.native_decky_input = input::NativeDeckyInputDrain::default();
        if protected {
            self.native_decky_input.arm(now);
        }
    }

    fn cancel_native_pad(&mut self) {
        if let Some(menu) = self.sheet.menu.as_mut() { menu.cancel_native_pad(); }
        self.unbridged_presses.retain(|p| *p != Press::A);
        self.keys.retain(|p| *p != Press::A);
    }
    fn revoke_input(&mut self) {
        self.sheet.sync_native_help_scope(None);
        self.sheet.pointer_hint = None;
        if let Some(rt)=&self.runtime {
            super::steam_ui::chrome::retire_native_guide_footer(&rt.ctx);
            clear_qam_configure_generation(&rt.ctx);
            nav_sound::clear_input_policy(&rt.ctx);
        }
        self.shortcut_battery = None;
        self.sound_owner = None;
        self.keyboard_open_sound = false;
        self.input_epoch=0;
        self.cancel_native_pad();
        drop(self.sheet.quick_access.take());
        self.pending_since = None;
        self.fresh_queued_direction = None;
        self.keys.clear();
        self.fresh_unbridged_direction = None;
        self.unbridged_presses.clear();
        self.events.clear();
    }

    fn change_text_status(&mut self, status: odin_layer::text::Status) {
        if !self.editor.as_mut().is_some_and(|editor| editor.change(status)) {
            return;
        }
        // receive() can observe a field transition before draw() drains a
        // frame's queued controller/raw input. Those old confirmations and
        // edits must not operate on the newly activated field.
        let dismiss = |key: &Press| *key == Press::B || overlay_trigger(*key).is_some();
        self.fresh_queued_direction = None;
        self.fresh_unbridged_direction = None;
        self.keys.retain(dismiss);
        self.unbridged_presses.retain(dismiss);
        if self.keys.is_empty() { self.pending_since = None; }
        // The editor fenced its pointer state. Keep releases/motion so egui
        // can retire an old hold, but not old presses, Enter or text.
        self.events.retain(|event| super::osk::draft_escape_edge(event) || matches!(event,
            egui::Event::PointerMoved(_) | egui::Event::PointerGone
            | egui::Event::PointerButton { pressed: false, .. }
            | egui::Event::Key { pressed: false, .. }));
    }

    #[cfg(test)]
    fn enqueue_press(&mut self, main: &Context, key: Press, osk_owner: impl FnOnce() -> Option<Owner>) {
        self.enqueue_press_with_direction(main, key, false, osk_owner);
    }

    fn enqueue_press_with_direction(
        &mut self, main: &Context, key: Press, fresh: bool, osk_owner: impl FnOnce() -> Option<Owner>,
    ) {
        if self.closing || self.keys.len() > 16 {
            return;
        }
        if key == Press::ToggleOsk
            && self.editor.is_none()
            && self.sheet.surface == PictureSurface::Drawer
            && self.sheet.menu.is_some()
            && let Some(owner) = osk_owner()
        {
            let capture = if self.bridge_owned {
                let Some(epoch) = self.bridge_capture.as_ref().filter(|epoch| epoch.is_live()) else {
                    return;
                };
                Some(epoch.clone())
            } else {
                None
            };
            // Retire the old Wayland layer, but do not let a later capture
            // generation authorize this old chord.
            let reply = self.close(None);
            debug_assert!(reply.is_none());
            self.osk_after_close = Some(OskHandoff { owner, capture });
            return;
        }
        if self.mapped && self.pending_since.is_none() {
            self.pending_since = Some(Instant::now());
            main.request_repaint_after_for(if self.tcg { TCG_LIMIT } else { INPUT_LIMIT }, ViewportId::ROOT);
        }
        self.fresh_queued_direction = (fresh && self.keys.is_empty()).then_some(key);
        self.keys.push(key);
        self.dirty = true;
    }

    fn drain_chord_on_finish(&self, was_closing: bool) -> bool {
        // A synchronous replacement failure or an unexpected worker exit
        // before the first MAPPED must both drain the inherited chord.
        self.osk_after_close.is_some() || (!was_closing && self.replacement_capture.is_some())
    }

    fn release_root_focus(&self, root: &mut BigPicture) {
        if !self.focus_returned_on_dismiss {
            root.apply_focus_event(super::focus_arbitrator::FocusEvent::CloseNativeDrawer(self.root_focus_layer));
        }
    }

    // Shared by normal worker retirement and synchronous loss of the guard.
    // A known replacement window or a surviving navigation lease must not
    // trigger a second compositor focus command.
    fn game_return(&self, root: &BigPicture, playing: Playback, was_closing: bool,
        revision: u64, probe: bool) -> Option<(u32, bool)> {
        if self.focus_returned_on_dismiss || root.focus_arbitrator.active_layer().is_overlay() {
            return None;
        }
        let app_id = root.focus_arbitrator.active_game_for_focus_restore().or_else(|| playing.profile())?;
        let switched = was_closing && self.switched_window_revision == Some(revision);
        let refocus = !probe && !switched && !self.navigation.as_ref().is_some_and(odin_layer::Navigation::granted);
        Some((app_id, refocus))
    }

    fn finish_bridge_loss(mut self, root: &mut BigPicture, target: Playback,
        playing: Playback, revision: u64, probe: bool)
        -> (Option<game_keyboard::SteamworksTextReply>, Option<(u32, bool)>)
    {
        let was_closing = self.closing;
        if self.idle_close_deadline.is_some() && target != Playback::Idle {
            self.focus_returned_on_dismiss = true; // late teardown of a previous title
        }
        // close(None) below sends the one full close, even after an earlier Hide.
        self.warm = false;
        let reply = self.close(None);
        self.release_root_focus(root);
        (reply, self.game_return(root, playing, was_closing, revision, probe))
    }

    // Call only after the outgoing layer reports that it is gone. Replace,
    // rather than stack, the logical focus so closing the OSK returns to game.
    fn finish(
        &mut self,
        root: &mut BigPicture,
        can_open_overlay: bool,
        open_osk: impl FnOnce(Owner, bool) -> std::io::Result<Self>,
    ) -> std::io::Result<Option<Self>> {
        use super::focus_arbitrator::FocusEvent;
        self.release_root_focus(root);
        let Some(handoff) = self.osk_after_close.take().filter(|handoff| can_open_overlay && handoff.is_live()) else {
            return Ok(None);
        };
        let mut keyboard = open_osk(handoff.owner, self.bridge_owned)?;
        if !handoff.is_live() {
            // No frame has been submitted. Dropping the new host closes it
            // without publishing an OSK that lost capture during startup.
            return Ok(None);
        }
        keyboard.replacement_capture = handoff.capture;
        root.apply_focus_event(FocusEvent::OpenOsk);
        Ok(Some(keyboard))
    }

    fn clear_commit(&mut self) {
        self.pending_commit_draft = None;
        self.commit_waiting = false;
        self.commit_refused = false;
    }

    fn resolve_commit(&mut self, sent: bool) {
        if !std::mem::take(&mut self.commit_waiting) { return; }
        if sent { self.pending_commit_draft = None; } else { self.commit_refused = true; }
    }

    // Outer None = no new failure; inner None = show the existing notice but
    // never retain a password, protected field, oversized or expired payload.
    fn take_refusal(&mut self, owner: KeyboardOwner, now: Instant) -> Option<Option<RecoverableGameDraft>> {
        if !std::mem::take(&mut self.commit_refused) { return None; }
        let draft = self.pending_commit_draft.take();
        (self.keyboard_owner == Some(owner)).then(|| draft.filter(|d| d.live(owner, now)))
    }

    fn publish_refusal(&mut self, cache: &mut Option<RecoverableGameDraft>, main: &Context, app: &mut SteamApp) {
        let Some(draft) = self.take_refusal(Self::keyboard_epoch(app), Instant::now()) else { return; };
        *cache = draft;
        if let Some(d) = cache {
            main.request_repaint_after_for(d.expires.saturating_duration_since(Instant::now()), ViewportId::ROOT);
        }
        app.toast(main.input(|i| i.time), i18n::t!("Game keyboard"),
            i18n::t!("No text was inserted. Check the active field and try again."));
    }

    #[must_use]
    fn close(&mut self, submission: Option<game_keyboard::Submission>) -> Option<game_keyboard::SteamworksTextReply> {
        if self.trace { eprintln!("aurora-layer-step: close"); }
        self.qa_qam.clear();
        self.replay_notice_pending = None;
        self.replay_notice_visible = None;
        self.sheet.media.retire_native_replay();
        self.osk_after_close = None;
        self.drawer_opened_at = None;
        self.dirty = false;
        self.damage.reset();
        if let Some(rt) = &self.runtime {
            rt.repaint.change(|s| s.reset(false));
        }
        if let (Some(rt), Some((owner, _, app, playing_revision))) =
            (&self.runtime, self.native_perf_birth)
        {
            super::quick_access::perf_profile::retire_native_perf_drawer(
                &rt.ctx, NativePerfContext { owner, app, playing_revision }, self.native_instance,
            );
        }
        self.revoke_input();
        reset_drawer_sheet_on_close(&mut self.sheet);
        self.clear_commit();
        let (wayland_commit, vkbd_commit, reply, is_password) = match submission {
            Some(s) => (s.wayland_commit, s.virtual_keyboard_commit, s.steamworks_reply, s.is_password),
            None => (None, None, None, false),
        };
        let reply = reply.or_else(|| self.editor.as_mut().and_then(game_keyboard::Editor::cancel_steamworks_reply));
        self.editor = None;
        self.closing = true;
        if let Some((text, fallback)) = wayland_commit.map(|text| (text, false))
            .or_else(|| vkbd_commit.map(|text| (text, true)))
        {
            self.warm = false;
            self.pending_commit_draft = RecoverableGameDraft::capture(self.keyboard_owner, &text, is_password, Instant::now());
            self.commit_waiting = true;
            let queued = self.runtime.as_mut().is_some_and(|rt| if fallback {
                rt.host.commit_fallback_text(text)
            } else {
                rt.host.commit_text(text)
            });
            if !queued {
                self.resolve_commit(false);
                if let Some(rt) = &self.runtime { rt.host.close(); }
            }
            return reply;
        }
        if let Some(rt) = &mut self.runtime {
            if self.warm && rt.host.hide() {
                return reply;
            }
            self.warm = false;
            rt.host.close();
        }
        reply
    }

    fn open_steamworks_keyboard(
        main: &Context,
        app: &SteamApp,
        req: SteamworksTextInputRequest,
        bridge_owned: bool,
    ) -> std::io::Result<Self> {
        let mut warm_pool = None;
        let has_swaysock = std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty());
        let owner = steamworks_keyboard_owner(&req, has_swaysock);
        let floating = (req.floating && req.rect.is_some()).then(|| req.key());
        // Steamworks request kinds (including passwords) keep their existing
        // input policy. Only the manual native Guide+X editor opts in.
        let keyboard = owner.map(|owner| KeyboardTarget::steamworks(owner, floating));
        let mut drawer = Self::open(main, app, Press::ToggleOsk, keyboard, false, bridge_owned, &mut warm_pool)?;
        drawer.bind_steamworks_editor(req, Self::keyboard_epoch(app));
        Ok(drawer)
    }

    fn bind_steamworks_editor(&mut self, req: SteamworksTextInputRequest, owner: KeyboardOwner) {
        // The ordinary warm drawer queues its own opening key when there is
        // no layer keyboard target. In a callback-only modal (e.g. KWin
        // without SWAYSOCK), that ToggleOsk would cancel the new editor on
        // its first frame. The authenticated request is the opening action.
        self.fresh_queued_direction = None;
        self.keys.clear();
        self.root_focus_layer = ForegroundLayer::OnScreenKeyboard;
        self.keyboard_owner = Some(owner);
        self.keyboard_open_sound = true;
        self.editor = Some(game_keyboard::Editor::for_steamworks(req));
    }

    fn open(
        main: &Context,
        app: &SteamApp,
        press: Press,
        keyboard: Option<KeyboardTarget>,
        probe: bool,
        bridge_owned: bool,
        warm_pool: &mut Option<WarmLayer>,
    ) -> std::io::Result<Self> {
        let started = Instant::now();
        let trace = probe && std::env::var("AURORA_LAYER_TRACE").as_deref() == Ok("1");
        // Only the isolated CPU-emulated test guest gets a longer allowance.
        // The launcher probe already requires --demo, --no-local, no
        // auto-login, the private socket and no system bus or input devices.
        let tcg = trace
            && std::env::var("AURORA_MENU_TCG").as_deref() == Ok("1")
            && std::env::var("WAYLAND_DISPLAY").as_deref() == Ok("wayland-kwin-test")
            && std::env::var("HOME").as_deref() == Ok("/tmp/home")
            && !std::path::Path::new("/dev/dri").exists()
            && std::fs::read_to_string("/proc/cmdline")
                .is_ok_and(|s| s.split_ascii_whitespace().any(|arg| arg == "rdinit=/init"));
        let t = &app.prefs.theme;
        let target_ppp = layer_pixels_per_point(main);
        let warm = keyboard.is_none();
        let reused = if warm {
            warm_pool.take().and_then(|mut cached| {
                if cached.weight_preset != t.weight_preset {
                    return None;
                }
                loop {
                    match cached.host.events.try_recv() {
                        Ok(Message::Closed) | Err(mpsc::TryRecvError::Disconnected) => return None,
                        Err(mpsc::TryRecvError::Empty) => break,
                        Ok(_) => {}
                    }
                }
                retire_native_seat_input(&cached.ctx, 0.0);
                clear_qam_configure_generation(&cached.ctx);
                nav_sound::clear_input_policy(&cached.ctx);
                if !cached.host.show(trace) {
                    return None;
                }
                t.apply(&cached.ctx);
                cached.ctx.set_pixels_per_point(target_ppp);
                egui::Popup::close_all(&cached.ctx);
                cached.ctx.memory_mut(|m| m.stop_text_input());
                cached.repaint.change(|s| s.reset(true));
                Some(cached)
            })
        } else {
            None
        };
        let runtime = match reused {
            Some(cached) => cached,
            None => {
                let host = if warm {
                    Host::open_warm(main.clone(), trace)?
                } else {
                    Host::open(main.clone(), keyboard.clone(), trace)?
                };
                let ctx = Context::default();
                egui_extras::install_image_loaders(&ctx);
                ui::install_fonts_for_theme(&ctx, false, t.weight_preset, None);
                crate::image_cache::ImageCache::install(&ctx, app._rt.handle().clone());
                t.apply(&ctx);
                ctx.set_pixels_per_point(target_ppp);
                let (repaint, repaint_task) = NativeRepaint::install(&ctx, main, &app._rt);
                WarmLayer {
                    host,
                    ctx,
                    weight_preset: t.weight_preset,
                    repaint,
                    repaint_task,
                }
            }
        };
        let native_instance = next_native_drawer_id();
        super::quick_access::perf_profile::begin_native_perf_drawer(&runtime.ctx, native_instance);
        let native_perf_birth = app.state.playing.filter(|&app| app != 0)
            .filter(|_| app.state.online() && app.state.steam_id != 0
                && app.state.launch_epoch != 0 && app.state.playing_revision != 0)
            .map(|id| (app.state.steam_id, app.state.launch_epoch, id, app.state.playing_revision));
        // No audio permission here: this constructor can run while update()
        // has temporarily moved the real ROOT out of app.
        Ok(Self {
            runtime: Some(runtime),
            root_focus_layer: match press {
                Press::Guide => ForegroundLayer::LeftSteamMenu,
                Press::QuickAccess => ForegroundLayer::RightQam,
                _ => ForegroundLayer::OnScreenKeyboard,
            },
            warm,
            parked: false,
            bridge_owned,
            navigation: None,
            navigation_owner: None,
            shortcut_battery: None,
            bridge_capture: None,
            replacement_capture: None,
            switched_window_revision: None,
            size: None,
            input_epoch:0,
            slot: false,
            submitted: false,
            mapped: false,
            closing: false,
            idle_close_deadline: None,
            osk_after_close: None,
            dirty: true,
            color_output: None,
            hud_timer: Default::default(),
            hud_wake: None,
            last_notice_state: None,
            replay_notice_pending: None,
            replay_notice_visible: None,
            events: vec![],
            keys: if keyboard.is_some() { vec![] } else { vec![press] },
            fresh_queued_direction: None,
            fresh_unbridged_direction: None,
            unbridged_presses: Vec::new(),
            native_instance,
            native_perf_birth,
            levels_primed_on_open: false,
            pending_since: None,
            editor: keyboard.as_ref().map(|_| game_keyboard::Editor::for_game_layer()),
            sheet: Box::new(BigPicture::game_drawer()),
            qa_qam: Default::default(),
            keyboard_focus: None,
            keyboard_withdrawn: false,
            keyboard_owner: keyboard.as_ref().map(|_| Self::keyboard_epoch(app)),
            sound_owner: None,
            keyboard_open_sound: keyboard.is_some(),
            pending_commit_draft: None,
            commit_waiting: false,
            commit_refused: false,
            focus_returned_on_dismiss: false,
            pending_dismiss_focus: None,
            worker_closed: false,
            ime: Default::default(),
            trace,
            tcg,
            started,
            native_decky_input: input::NativeDeckyInputDrain::default(),
            native_web_exclusive: false,
            drawer_opened_at: None,
            last_label: None,
            damage: damage::Damage::default(),
        })
    }

    fn bind_sound_owner(&mut self, root: &BigPicture, app: &SteamApp) {
        let (owner, logged_in, _) = Self::keyboard_epoch(app);
        self.sound_owner = (root.active && !app.demo && !app.exiting && logged_in
            && owner != 0 && root.playback != Playback::Idle)
            .then(|| (qa_state::LayerEpoch::of(&app.state), root.playback));
    }

    fn keyboard_epoch(app: &SteamApp) -> (model::SteamId, bool, u64) {
        (app.state.steam_id, app.state.phase == client::state::Phase::LoggedIn, app.state.playing_revision)
    }

    fn native_battery_input_owner(&self, owner: KeyboardOwner, playing: Playback) -> bool {
        self.mapped && !self.closing && self.bridge_owned && self.editor.is_none() && owner.1 && owner.0 != 0
            && self.navigation_owner == Some(owner)
            && self.navigation.as_ref().is_some_and(|ticket| {
                ticket.live() && ticket.granted() && playing == Playback::Steam(ticket.game.1)
            })
    }

    fn reconcile_shortcut_battery(&mut self, scope: Option<odin_layer::ShortcutBatteryScope>, bridge: Option<&Bridge>) {
        let eligible = !self.closing && self.bridge_owned && self.editor.is_none()
            && self.navigation.is_none() && self.sheet.surface == PictureSurface::Drawer
            && !self.sheet.osk_open() && !self.sheet.pin_modal_open() && !self.sheet.is_lock_screen_active();
        if let Some(visit) = self.shortcut_battery.as_ref()
            && (!eligible || !visit.current(scope, self.input_epoch, bridge, self.bridge_capture.as_ref()))
        { self.shortcut_battery = None; }
        if eligible && !self.submitted && self.shortcut_battery.is_none()
            && let (Some(scope), Some(bridge), Some(capture)) = (scope, bridge, &self.bridge_capture)
            && bridge.accepts_capture(capture)
            && let Some(ticket) = odin_layer::ShortcutBatteryTicket::new(scope, self.input_epoch)
        {
            self.shortcut_battery = Some(ShortcutBatteryVisit {
                ticket, capture: capture.clone(), pending_secs: None,
            });
        }
    }

    fn shortcut_battery_input_owner(&self, scope: Option<odin_layer::ShortcutBatteryScope>, bridge: Option<&Bridge>) -> bool {
        self.mapped && !self.closing && self.bridge_owned && self.editor.is_none()
            && self.navigation.is_none() && self.keyboard_focus == Some(true)
            && self.sheet.surface == PictureSurface::Drawer
            && !self.sheet.osk_open() && !self.sheet.pin_modal_open() && !self.sheet.is_lock_screen_active()
            && self.shortcut_battery.as_ref().is_some_and(|visit| visit.ticket.ready()
                && visit.current(scope, self.input_epoch, bridge, self.bridge_capture.as_ref()))
    }

    fn request_shortcut_battery(&mut self, scope: Option<odin_layer::ShortcutBatteryScope>,
        bridge: Option<&Bridge>, secs: Option<u8>, main: &Context) -> bool {
        if !self.shortcut_battery_input_owner(scope, bridge) { return false; }
        let (Some(visit), Some(rt), Some(secs)) = (&mut self.shortcut_battery, &mut self.runtime, secs)
            else { return false; };
        let accepted = visit.request(&mut rt.host, secs, Instant::now());
        if accepted { self.dirty = true; main.request_repaint_after(Duration::from_millis(600)); }
        accepted
    }

    fn text_focus_ticket(&self) -> Option<u64> {
        self.runtime.as_ref().and_then(|rt| rt.host.keyboard_ticket())
    }

    fn begin_game_dismiss(&mut self, key: &TextRequestKey, pending: Option<PendingDismissFocus>) -> bool {
        let Some(editor) = self.editor.as_mut().filter(|ed| ed.matches_steamworks_request(key)) else {
            return false;
        };
        editor.dismiss_from_game();
        self.warm = false;
        let reply = self.close(None);
        debug_assert!(reply.is_none(), "game-initiated dismiss must not emit a duplicate TextInputReply");
        self.focus_returned_on_dismiss = true;
        self.pending_dismiss_focus = pending;
        true
    }

    fn finish_worker_exit(&mut self, exit: Result<Message, mpsc::TryRecvError>) {
        // Closed is sent after the worker drops this exact Wayland ticket.
        // Hidden, EOF and drain timeout are not substitute acknowledgments.
        self.worker_closed = matches!(exit, Ok(Message::Closed));
        self.resolve_commit(false);
        self.parked = false;
    }

    fn take_dismiss_focus(&mut self, root: &BigPicture, current: Option<DismissFocusScope>) -> Option<PendingDismissFocus> {
        if !self.worker_closed { return None; }
        let pending = self.pending_dismiss_focus.take()?;
        let game = ForegroundLayer::InGameActive { app_id: pending.scope.app_id };
        (current == Some(pending.scope) && root.active && root.focus_arbitrator.active_layer() == game
            && root.menu.is_none() && root.quick_access.is_none() && !root.osk_open()
            && !root.pin_modal_open() && !root.is_lock_screen_active() && !root.cloud_conflict.is_open()
            && !root.activate_product.is_open() && !root.launch_dialog && !root.guide_chord_sheet
            && root.game_gear_menu.is_none() && root.library_filter_drawer.is_none()
            && root.shortcut_picker.is_none() && !root.chat_input_blocked)
            .then_some(pending)
    }

    fn has_open_text_request(&self, key: &TextRequestKey) -> bool {
        !self.closing && self.editor.as_ref().is_some_and(|ed| {
            ed.matches_steamworks_request(key) && ed.label().is_some()
        })
    }

    fn receive(&mut self, main: &Context, app: &mut SteamApp) -> bool {
        let mut media = Vec::new();
        loop {
            let msg = match self.runtime.as_mut() {
                Some(rt) => rt.host.events.try_recv(),
                None => { self.resolve_commit(false); return false; }
            };
            match msg {
                Ok(Message::Hidden) => {
                    // A Hide sent before game exit is not the cold worker's
                    // teardown receipt. Keep its receiver until Closed/EOF.
                    if self.closing && !self.warm { continue; }
                    self.resolve_commit(false);
                    eprintln!("aurora-layer: drawer closed reason=hidden");
                    self.parked = self.warm;
                    return false;
                }
                exit @ (Ok(Message::Closed) | Err(mpsc::TryRecvError::Disconnected)) => {
                    self.finish_worker_exit(exit);
                    eprintln!("aurora-layer: drawer closed reason=closed_or_disconnected");
                    return false;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    // Consume only when this real mapped surface still owns
                    // keyboard focus after all buffered leave/configure events.
                    if self.mapped && !self.closing && self.editor.is_none()
                        && self.navigation.is_none() && self.keyboard_focus == Some(true)
                        && !self.sheet.is_lock_screen_active() && !self.sheet.pin_modal_open()
                    {
                        for (wake, ticket) in media {
                            if crate::odin_resume::Input::queued_native_edge_current(main, wake)
                                && super::soundtrack::dispatch_media_key(app, ticket)
                            {
                                self.dirty = true;
                                main.request_repaint();
                            }
                        }
                    }
                    return true;
                }
                Ok(Message::Configure(_, _)) if self.closing=>{
                    if let Some(rt)=&self.runtime {clear_qam_configure_generation(&rt.ctx);}
                }
                Ok(Message::Configure(size,epoch)) => {
                    media.clear();
                    if self.trace { eprintln!("aurora-layer-step: configure"); }
                    let first=self.input_epoch==0 && self.size.is_none();
                    if self.input_epoch != 0 && self.input_epoch != epoch {
                        self.retire_decky_seat_epoch(Instant::now());
                    }
                    self.input_epoch=epoch;
                    self.events.clear();
                    self.fresh_unbridged_direction = None;
                    self.unbridged_presses.clear();
                    self.pending_since=None;
                    self.cancel_native_pad();
                    if first {
                        self.keys.truncate(1);
                        self.fresh_queued_direction = None;
                        self.keys.retain(|k|overlay_trigger(*k).is_some());
                    } else {self.fresh_queued_direction = None; self.keys.clear();}
                    // A synthetic button-up can turn an old press into a click.
                    // Forget the previous seat without injecting any input.
                    if let Some(rt)=&self.runtime {
                        retire_native_seat_input(&rt.ctx, self.started.elapsed().as_secs_f64());
                        nav_sound::clear_input_policy(&rt.ctx);
                        rt.ctx.data_mut(|d|d.insert_temp(qam_epoch_id(),epoch));
                        super::publish_qam_configure_generation(&rt.ctx,Some(epoch));
                    }
                    super::input::revoke_voice_input(main);
                    // Readback may already have arrived before Configure; reset damage
                    // so the first drawable frame always samples the shared monitor.
                    self.size = Some(size);
                    self.replay_notice_pending = None;
                    self.replay_notice_visible = None;
                    self.sheet.media.retire_native_replay();
                    self.damage.reset();
                    self.dirty = true;
                }
                Ok(Message::Redraw) => {
                    self.qa_qam.redraw(); // The worker did not present that candidate.
                    self.replay_notice_pending = None;
                    self.replay_notice_visible = None;
                    self.damage.retry_rejected(&mut self.slot, &mut self.dirty);
                }
                Ok(Message::Ready) => {
                    if self.trace { eprintln!("aurora-layer-step: ready"); }
                    self.slot = true;
                    if self.submitted && !self.mapped {
                        self.mapped = true;
                        eprintln!("aurora-layer: drawer mapped");
                        // The first buffer is intentionally ungraded. Redraw
                        // on the first genuine map even with instant menus.
                        self.dirty |= self.navigation.as_ref().is_some_and(|route| {
                            route.live() && route.granted()
                        });
                    }
                    // Configure supplies an initial Ready with no pending QAM frame.
                    self.qa_qam.ready(qa_state::LayerEpoch::of(&app.state));
                    // Mirror the existing layer's actual Ready boundary. An
                    // unsubmitted/passive/failed candidate cannot arm a row.
                    if let Some(visible) = self.replay_notice_pending.take() {
                        self.dirty |= self.replay_notice_visible != visible;
                        self.replay_notice_visible = visible;
                    }
                }
                Ok(Message::NotInserted) => self.resolve_commit(false),
                Ok(Message::CommitSent) => self.resolve_commit(true),
                Ok(Message::FloatingPlacement { request, placement }) => {
                    if self.editor.as_mut().is_some_and(|editor| editor.set_floating_placement(&request, placement)) {
                        self.damage.reset();
                        self.dirty = true;
                    }
                }
                Ok(Message::Text(status)) => {
                    if status == odin_layer::text::Status::Protected { self.pending_commit_draft = None; }
                    self.change_text_status(status);
                    if let Some(editor) = &mut self.editor {
                        // A suspended output may never grant another frame to retire the keyboard.
                        if status == odin_layer::text::Status::Lost && editor.label().is_none() {
                            let sub = editor.take_submission();
                            if let Some(reply) = self.close(sub) {
                                send_steamworks_text_reply(&app.client, reply);
                            }
                        }
                        self.dirty = true;
                    }
                }
                Ok(Message::KeyboardFocus(focus)) => {
                    if focus != Some(true) { media.clear(); }
                    let seat = self.runtime.as_ref().map(|rt| rt.ctx.clone());
                    if let Some(reply) = self.keyboard_focus_changed(focus, main, seat.as_ref(),
                        &app.state, Instant::now()) {
                        send_steamworks_text_reply(&app.client, reply);
                    }
                }
                Ok(Message::MediaKey(epoch, wake, ticket)) if self.input_epoch != 0 && epoch == self.input_epoch
                    && self.mapped && !self.closing && self.keyboard_focus == Some(true) && self.editor.is_none()
                    && self.navigation.is_none() && app.soundtrack_media_unlocked()
                    && crate::odin_resume::Input::queued_native_edge_current(main, wake) => {
                    media.push((wake, ticket));
                }
                Ok(Message::InputStamped(epoch, e)) if self.input_epoch != 0 && epoch == self.input_epoch
                    && self.accepts_seat_event(&e) => {
                    let battery_edge = matches!(&e, egui::Event::Key {
                        key: egui::Key::Enter | egui::Key::Escape, pressed: true, repeat: false, ..
                    });
                    if battery_edge && !self.shields_native_decky_edges()
                        && self.native_battery_input_owner(Self::keyboard_epoch(app), app.state.playing.map_or(Playback::Idle, Playback::Steam))
                        && app.cancel_critical_battery_countdown() {
                        self.dirty = true;
                        main.request_repaint();
                    } else if !self.closing && self.editor.as_ref().is_some_and(|editor| !editor.native_edge_fenced())
                        && super::osk::draft_escape_edge(&e)
                    {
                        // Unlike a submit, fresh Escape does not need a frame slot.
                        if let Some(reply) = self.close(None) {
                            send_steamworks_text_reply(&app.client, reply);
                        }
                    } else if !self.closing && (self.mapped || self.editor.is_none()) {
                        self.events.push(e);
                        self.dirty = true;
                    }
                }
                Ok(Message::Input(_) | Message::InputStamped(..) | Message::MediaKey(..) | Message::ManagedHudPresented(_)
                    | Message::ManagedOutput{..} | Message::ShortcutHudObserved{..})=>{}
            }
        }
    }

    fn draw(
        &mut self,
        main: &Context,
        root: &mut BigPicture,
        app: &mut SteamApp,
        actions: &mut Vec<Action>,
        probe: bool,
        notice_now: f64,
        game_levels: bool,
        shortcut_scope: Option<odin_layer::ShortcutBatteryScope>,
        bridge: Option<&Bridge>,
        qam_window: Option<quick_access::NativeQamWindowScope>,
    ) -> bool {
        // An account change invalidates a game keyboard even while awaiting
        // EGL or a text commit. Ordinary menus retain their own focus.
        let owner = Self::keyboard_epoch(app);
        if self.keyboard_owner.is_some_and(|previous| previous != owner) {
            self.keyboard_owner = None;
            if let Some(reply) = self.close(None) {
                send_steamworks_text_reply(&app.client, reply);
            }
        }
        let qa_epoch = qa_state::LayerEpoch::of(&app.state);
        self.qa_qam.retain_epoch(qa_epoch);
        let was_mapped = self.mapped;
        if !self.receive(main, app) {
            self.qa_qam.clear();
            self.shortcut_battery = None;
            return false;
        }
        self.reconcile_shortcut_battery(shortcut_scope, bridge);
        // Worker only attests the same window. The one existing app guard
        // performs the action, after checking the current identity/capture again.
        if self.shortcut_battery_input_owner(shortcut_scope, bridge)
            && self.shortcut_battery.as_mut().is_some_and(|visit|
                visit.confirmed(app.native_critical_battery_remaining(), Instant::now()))
            && app.cancel_critical_battery_countdown()
        { self.dirty = true; main.request_repaint(); }
        if self.closing {
            if let Some(deadline) = self.idle_close_deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() { return false; }
                main.request_repaint_after_for(remaining, ViewportId::ROOT);
            }
            return true;
        }
        if let Some(qa) = &mut self.sheet.quick_access {
            qa.system_focus(self.keyboard_focus != Some(false));
        }
        if self.sheet.quick_access.is_some() && self.sheet.guard_decky(self.keyboard_focus != Some(false), &app.state) {
            self.fresh_queued_direction = None;
            self.keys.clear();
            self.events.clear();
            self.pending_since = None;
            self.dirty = true;
        }
        // A missed frame slot must not replay a burst of confirmations.
        // Keep the first-map allowance separate from normal interaction.
        let age = self.started.elapsed();
        if self.tcg && !was_mapped && self.mapped {
            eprintln!("aurora-layer-tcg: mapped {}", age.as_millis());
        }
        let expired = !was_mapped && age >= if self.tcg { TCG_LIMIT } else { Duration::from_secs(4) };
        let input_limit = if self.tcg { TCG_LIMIT } else { INPUT_LIMIT };
        if self.keys.len() > 16 || self.pending_since.is_some_and(|at| at.elapsed() >= input_limit) || expired {
            if self.trace {
                eprintln!("aurora-layer-step: {}", if expired { "map_limit" } else { "key_limit" });
            }
            if let Some(reply) = self.close(None) {
                send_steamworks_text_reply(&app.client, reply);
            }
            return true;
        }
        let Some([w, h]) = self.size else { return true };
        let root_now = main.input(|i| i.time);
        let hud_now = root.level_hud.presentation_time(root_now);
        let show_hud = root.level_hud.alive(hud_now);
        let drawer_skin = super::steam_skin_switch::ActiveSkin::SteamGameMode;
        // The private layer used to read these only after the dirty gate.
        // A quiet drawer/OSK could therefore keep old mirrored geometry until
        // its next timer or input. Read the very same loaded projection once
        // here, as the passive layer already does for DPI, and carry it to paint.
        let (merged_rm, merged_hc, merged_scale_pct) = super::merged_decky_live_accessibility(
            &app.prefs, root.settings.ensure_accessibility_loaded());
        let reduced = merged_rm;
        let target_ppp = layer_pixels_per_point(main);
        let view_multiplier = drawer_view_multiplier(&mut root.settings, app.prefs.bigpicture_scale);
        self.dirty |= self.damage.observe_drawer_presentation(target_ppp,view_multiplier,
            merged_rm,merged_hc,merged_scale_pct);
        let steam = drawer_skin.is_steam_game_mode();
        let (hud_changed, wait) = self.hud_timer.poll(
            &root.level_hud, hud_now, show_hud, reduced, steam);
        self.dirty |= hud_changed;
        let corner = super::system::notif_rules::live_policy().corner;
        let critical = game_levels.then(|| app.native_critical_battery_remaining()).flatten();
        let battery_owner = critical.is_some() && self.native_battery_input_owner(owner, root.playback);
        let shortcut_battery_owner = critical.is_some() && self.shortcut_battery_input_owner(shortcut_scope, bridge);
        let (notice_sig, notice_wait) = if self.editor.is_none() && self.sheet.surface != PictureSurface::Pages
            && app.overlay.ingame.is_none() {
            let notices: Vec<_> = visible_notices(&app.toasts, notice_now, direct_scanout_toast_suppressed()).collect();
            (native_notice_signature(&notices, app.prefs.hide_chat_previews, steam, reduced),
                native_notice_wait(&notices, steam, reduced, self.slot))
        } else { (Vec::new(), None) };
        let signature = (notice_sig, corner, critical);
        self.dirty |= self.last_notice_state.as_ref() != Some(&signature);
        self.last_notice_state = Some(signature);
        let wait = [wait, notice_wait, critical.map(|_| Duration::from_secs(1))].into_iter().flatten().min();
        let sound_front = !probe && root.active && !app.demo && !app.exiting
            && !root.pin_modal_open() && !root.is_lock_screen_active()
            && self.input_epoch != 0 && self.keyboard_focus != Some(false)
            && self.sound_owner == Some((qa_epoch, root.playback))
            && match root.playback {
                Playback::Idle => false,
                Playback::Steam(id) => app.state.playing == Some(id),
                _ => true,
            };
        let drawer_focus = self.keyboard_focus == Some(true)
            || self.navigation.as_ref().is_some_and(odin_layer::Navigation::granted)
            || self.bridge_capture.as_ref().is_some_and(CaptureEpoch::is_live);
        // Observe custody even with no present slot: an intervening cover,
        // disconnect or replacement launch permanently retires the old visit.
        let help_scope = (sound_front && drawer_focus && self.mapped && !self.closing
            && self.editor.is_none() && critical.is_none() && !root.recording_drawer_blocked()
            && !root.launch_modal_owns_input() && root.menu.is_none() && root.quick_access.is_none()
            && root.game_gear_menu.is_none() && root.library_filter_drawer.is_none()
            && !root.chat_emoticon_picker).then(||
                native_help_session(app, root.playback, self.native_instance, self.input_epoch)).flatten();
        self.sheet.sync_native_help_scope(help_scope);
        let Some(rt) = self.runtime.as_mut() else { return false };
        if let Some(at) = next_layer_wake(&mut self.hud_wake, Instant::now(), wait) {
            if !rt.host.wake_at(at) { return false; }
        }
        // Output revocation and a confirmed plan change can both wake ROOT
        // with no native input. Observe visible tint before the idle/slot gate.
        use super::color_pass::native_drawer::PaintOutput;
        let color_output = (!probe && !app.demo && !app.exiting && self.mapped
            && self.input_epoch != 0 && self.editor.is_none() && self.sheet.active
            && self.sheet.surface == PictureSurface::Drawer && root.playback != Playback::Idle
            && self.keyboard_focus != Some(false) && crate::odin_session::is_drm_session()
            && native_color_peer(self.navigation.as_ref(), app))
            .then(PaintOutput::capture);
        let color_plan = color_output.map(|_| root.settings.native_drawer_color_pass_plan(main, &rt.ctx));
        let color_output = color_output.zip(color_plan).map(|(out, plan)| out.with_plan(&plan));
        self.dirty |= PaintOutput::observe(&mut self.color_output, color_output);
        // Record the final due frame even across compositor backpressure.
        // Input/Configure/Ready still come from receive(); the timer owns
        // neither their stamps nor permission to submit another buffer.
        let repaint = Arc::clone(&rt.repaint);
        self.dirty |= repaint.with_state(|s| s.due(Instant::now()));
        if probe || !root.active || app.demo || app.exiting || !app.state.online() || self.closing
            || self.keyboard_focus == Some(false)
            || self.native_perf_birth.is_none_or(|(owner, login, id, revision)|
                (owner, login, Some(id), revision)
                    != (app.state.steam_id, app.state.launch_epoch, app.state.playing, app.state.playing_revision))
        {
            quick_access::perf_profile::retire_native_refresh_retry(&rt.ctx);
        }
        if !self.slot || !self.dirty {
            repaint.change(|s| s.slot = self.slot);
            return true;
        }
        let ctx = rt.ctx.clone();
        repaint.change(NativeRepaintState::begin_frame);
        self.dirty = false;
        if self.tcg && let Some(at) = self.pending_since {
            eprintln!("aurora-layer-tcg: key {}", at.elapsed().as_millis());
        }
        self.pending_since = None;
        ctx.set_pixels_per_point(target_ppp);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32 / target_ppp, h as f32 / target_ppp));
        let now = self.started.elapsed().as_secs_f64();
        let shield_now = Instant::now();
        let mut events = self.events.drain(..).map(|e| scale_input_event(e, target_ppp)).collect();
        self.native_decky_input.prepare_raw(&mut events, shield_now);
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(now),
            events,
            max_texture_side: Some(8192),
            ..Default::default()
        };
        let vp = raw.viewports.entry(ViewportId::ROOT).or_default();
        vp.native_pixels_per_point = Some(target_ppp);
        vp.monitor_size = Some(screen.size());
        set_drawer_seat_focus(&mut raw, self.keyboard_focus);
        // The root can keep receiving compositor frames while a layer is up.
        // Share the control worker but never share page stacks or egui ids.
        let replay_view = (sound_front && drawer_focus && !root.recording_drawer_blocked()
            && root.game_gear_menu.is_none() && root.library_filter_drawer.is_none()
            && !root.chat_emoticon_picker
            && self.native_battery_input_owner(owner, root.playback))
            .then(|| crate::app::NativeReplayView {
                instance: self.native_instance, input_epoch: self.input_epoch,
                owner: app.state.steam_id, login: app.qam_identity_epochs().0,
                launch_epoch: app.state.launch_epoch, app: app.state.playing.unwrap_or(0),
                session: app.state.playing_revision,
            }).filter(|view| view.matches(app));
        let visible_replay = self.replay_notice_visible.filter(|notice| Some(notice.view) == replay_view);
        let mut replay_notice_candidate = None;
        let bp = &mut *self.sheet;
        bp.chat_input_blocked = self.keyboard_focus == Some(false);
        std::mem::swap(&mut bp.system, &mut root.system);
        bp.pads = root.pads;
        bp.playback = root.playback;
        let hud_editor_current = sound_front && drawer_focus
            && self.native_perf_birth.is_some_and(|(owner, epoch, id, revision)| {
                (owner, epoch, Some(id), revision)
                    == (app.state.steam_id, app.state.launch_epoch, app.state.playing, app.state.playing_revision)
            });
        bp.managed_game_hud_profile.begin_sheet(&root.managed_game_hud_profile, hud_editor_current);
        bp.decky_pending = root.decky_pending;
        if probe && self.keys.is_empty() && self.events.is_empty() && let Some(key) = self.ime.before_frame(bp) {
            self.fresh_queued_direction = None;
            self.keys.push(key);
        }
        let mut transitioned = false;
        let mut qa_candidate = None;
        let mut out = ctx.run_ui(raw, |ui| {
            transitioned = false;
            qa_candidate = None;
            replay_notice_candidate = None;
            clear_native_replay_gate(ui.ctx());
            sync_drawer_skin_and_decky_prefs(
                bp,
                ui.ctx(),
                merged_rm,
                merged_hc,
                f32::from(merged_scale_pct) / 100.0,
            );
            let _skin_frame_guard = super::SteamSkinFrameGuard::enter(bp.is_steam_skin());
            // Paint the level HUD only after the real active child below.
            // Only its visible, target-matching slider can replace it.
            let critical_rect = critical.and_then(|secs| {
                let (cancel, rect) = SteamApp::paint_critical_battery_banner(ui.ctx(), &app.prefs.theme, secs,
                    battery_owner || shortcut_battery_owner);
                if cancel && battery_owner && app.cancel_critical_battery_countdown() { ui.ctx().request_repaint(); }
                else if cancel && shortcut_battery_owner
                    && let (Some(visit), Some(rt)) = (&mut self.shortcut_battery, &mut self.runtime)
                    && visit.request(&mut rt.host, secs, Instant::now())
                { main.request_repaint_after(Duration::from_millis(600)); }
                rect
            });
            let qa_front = bp.active && bp.playback != Playback::Idle && self.keyboard_focus != Some(false);
            // This is the real ROOT SystemMonitor temporarily in the sheet,
            // not the default bp or app.bigpicture shell. Get the current
            // snapshot before either a key handler or the OSK can play.
            if bp.surface != PictureSurface::Pages {
                bp.sys_status = bp.system.snapshot(sound_front || bp.quick_access.is_some(), Some(ui.ctx()));
            }
            if self.editor.is_some() || !sound_front || !drawer_focus {
                if let Some(qa) = bp.quick_access.as_mut() { qa.retire_group_visit(); }
            }
            if let Some(editor) = &mut self.editor {
                super::steam_ui::chrome::retire_native_guide_footer(ui.ctx());
                let editor_owned = sound_front && self.keyboard_owner == Some(owner)
                    && editor.qa_public_keys();
                let policy = nav_sound::set_input_policy(ui.ctx(),
                    drawer_sound_policy(bp.nav_sound_policy(app), editor_owned));
                // One opening event, not a cue on the next redraw when an
                // initially private, waiting, or unowned field becomes ready.
                if std::mem::take(&mut self.keyboard_open_sound) && self.keys.is_empty() {
                    nav_sound::play_with_policy(nav_sound::Cue::Confirm, policy);
                }
                if let Some(qa) = &mut bp.quick_access {
                    qa.capture_report_text(ui.ctx(), None);
                    qa.capture_receipt_text(ui.ctx(), None);
                }
                let s = bp.compute_scale(ui.ctx(), screen, view_multiplier);
                let editor_theme = super::steam_skin_switch::resolved_frame_theme(&app.prefs.theme, drawer_skin);
                // ctl_8b209bc6b71fcc6404: only this ordinary native keyboard
                // host can bind a same-frame Globe receipt to the current
                // authenticated root settings owner and actual game route.
                let globe_scope = |editor: &game_keyboard::Editor, closing: bool, keyboard_owner,
                    game_birth, native_instance: u64, input_epoch: u64, playback: Playback,
                    settings_locked: bool| {
                    let id = app.state.playing?;
                    let login = app.qam_identity_epochs().0;
                    (editor_owned && sound_front && drawer_focus && !closing && !settings_locked && bp.is_steam_skin()
                        && super::signed_recording_owner(app) == Some(app.state.steam_id)
                        && app.state.steam_id != 0 && login != 0 && app.state.launch_epoch != 0
                        && app.state.playing_revision != 0 && native_instance != 0 && input_epoch != 0
                        && keyboard_owner == Some(Self::keyboard_epoch(app))
                        && game_birth == Some((app.state.steam_id, app.state.launch_epoch, id, app.state.playing_revision))
                        && playback == Playback::Steam(id) && editor.globe_write_ordinary()
                        && !probe && !app.demo && !app.exiting && !qa_state::ui_enabled(ui.ctx())
                        && ui.is_visible() && ui.is_enabled() && super::handoff::focused(ui.ctx()) && ui.ctx().current_pass_index() == 0
                        && !ui.ctx().will_discard())
                        .then_some((app.state.steam_id, login, app.state.launch_epoch,
                            app.state.connection_attempt, app.state.connection_attempt_floor,
                            id, app.state.playing_revision, native_instance, input_epoch))
                };
                let globe_owner = globe_scope(editor, self.closing, self.keyboard_owner,
                    self.native_perf_birth, self.native_instance, self.input_epoch, root.playback,
                    root.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings));
                if globe_owner.is_some() { root.settings.sync_globe_context(main, ui.ctx()); }
                editor.frame(ui, screen, s, &editor_theme, now, &mut self.keys);
                if let Some(receipt) = editor.take_globe_switch(ui.ctx()) {
                    let current = globe_scope(editor, self.closing, self.keyboard_owner,
                        self.native_perf_birth, self.native_instance, self.input_epoch, root.playback,
                        root.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings));
                    match root.settings.commit_globe_layout(main, ui.ctx(), globe_owner.as_ref(), current.as_ref(), &receipt) {
                        Ok(Some(prefs)) => editor.accept_globe_confirmation(prefs),
                        Ok(None) => {},
                        Err(_) => actions.push(Action::Toast(i18n::t!("Keyboard setting save could not be confirmed.").into())),
                    }
                }
                root.level_hud.paint_frame(ui.ctx(), &overlay_hud_theme(&app.prefs.theme, drawer_skin),
                    hud_now, merged_rm, !show_hud, bp.is_steam_skin());
                if qa_front && editor.qa_visible() && qa_state::LayerLabels::enabled(ui.ctx()) {
                    let keys = editor.qa_public_keys().then(|| (editor.qa_language(), editor.qa_preedit_len()));
                    qa_candidate = qa_state::drawer_frame(qa_state::DrawerView::Keyboard(editor.qa_trigger(), keys), bp, &app.state, ui.ctx());
                }
                return;
            }
            if bp.surface == PictureSurface::Pages {
                super::steam_ui::chrome::retire_native_guide_footer(ui.ctx());
                if let Some(view) = replay_view.filter(|_| native_replay_uncovered(bp)) {
                    publish_native_replay_gate(ui.ctx(), view, None, notice_now, true);
                }
                // The normal page frame acquires its own same-pass policy.
                // A drawer that lost authority must never lend it its old one.
                let _mute = (!sound_front || !drawer_focus)
                    .then(|| nav_sound::mute_input_scope(ui.ctx()));
                let painted = (qa_front && qa_state::LayerLabels::enabled(ui.ctx())).then(|| qa_state::page_witness(bp));
                bp.queued.append(&mut self.keys);
                // A drawer can vanish without a final frame. Keep the session's
                // committed drafts on the launcher
                // between draws. Never transfer a one-frame submit request.
                root.drafts.cancel_confirmation();
                std::mem::swap(&mut root.drafts, &mut bp.drafts);
                bp.frame(app, ui, actions);
                // A page can mutate the app or open a cover in this same pass.
                if bp.native_help_return.is_some() || bp.native_help_pending.is_some() {
                    bp.sync_native_help_scope(help_scope.filter(|scope|
                        native_help_session(app, root.playback, self.native_instance, self.input_epoch)
                            == Some(*scope)));
                }
                if bp.finish_native_help_back(now, ui.ctx().cumulative_frame_nr()) {
                    self.drawer_opened_at = Some(now);
                    transitioned = true;
                    ui.ctx().request_repaint();
                }
                if show_hud {
                    let hidden = root.level_hud.same_target_slider_visible(ui.ctx(),
                        bp.quick_access.as_ref(), &bp.sys_status);
                    root.level_hud.paint_frame(ui.ctx(), &overlay_hud_theme(&app.prefs.theme, drawer_skin),
                        hud_now, merged_rm, hidden, bp.is_steam_skin());
                }
                bp.drafts.cancel_confirmation();
                std::mem::swap(&mut root.drafts, &mut bp.drafts);
                if let Some(before) = painted {
                    if before == qa_state::page_witness(bp) {
                        qa_candidate = qa_state::drawer_frame(qa_state::DrawerView::Pages, bp, &app.state, ui.ctx());
                    } else { ui.ctx().request_repaint(); }
                }
                return;
            }
            let receipt_owner = (!bp.chat_input_blocked && bp.menu.is_none() && !bp.pin_modal_open()
                && !bp.is_lock_screen_active() && app.state.phase == client::state::Phase::LoggedIn)
                .then_some(app.state.steam_id);
            let web_route = bp.quick_access.as_mut().map_or(KeyboardRouteMode::Normal, |qa| {
                qa.capture_report_text(ui.ctx(), receipt_owner);
                qa.capture_receipt_text(ui.ctx(), receipt_owner);
                qa.sync_web_input_shield(ui.ctx(), shield_now)
            });
            let web_exclusive = web_route == KeyboardRouteMode::WebDraftExclusive;
            if std::mem::replace(&mut self.native_web_exclusive, web_exclusive) && !web_exclusive
                && !self.native_decky_input.blocked()
            {
                self.native_decky_input.arm(shield_now);
            }
            let shielded = web_route != KeyboardRouteMode::Normal || self.native_decky_input.blocked();
            let report_input_owned = bp.quick_access.as_ref()
                .is_some_and(quick_access::QuickAccess::report_owns_input);
            let owned = sound_front && drawer_focus && !shielded && !report_input_owned
                && !bp.pin_modal_open() && !bp.is_lock_screen_active();
            let source = drawer_sound_policy(bp.nav_sound_policy(app), owned);
            let policy = nav_sound::set_input_policy(ui.ctx(), source);
            let physical = match web_route {
                _ if self.native_decky_input.blocked() => input::keyboard_post_close_drain(ui.ctx()),
                KeyboardRouteMode::WebDraftExclusive => input::keyboard_for_web_draft(ui.ctx()),
                KeyboardRouteMode::PostCloseDrain => input::keyboard_post_close_drain(ui.ctx()),
                KeyboardRouteMode::Normal => input::keyboard(ui.ctx(), false),
            };
            self.native_decky_input.observe_presses(&self.keys, shield_now);
            let saw_input = !physical.is_empty()
                || self.keys.iter().any(|&press| press != Press::QuickAccess);
            let edge = self.fresh_queued_direction.take();
            let fresh_direction = edge.filter(|&press|
                owned && !probe && physical.is_empty() && self.keys.as_slice() == [press]);
            let mut presses: Vec<_> = physical.into_iter().map(|p| (p, true)).collect();
            presses.extend(self.keys.drain(..).map(|p| (p, false)));
            if bp.quick_access.as_mut().is_some_and(|qa|
                qa.block_native_help_batch(ui.ctx().cumulative_frame_nr(), !presses.is_empty()))
            {
                // The page Back batch and every edge before the restored
                // row's complete neutral presentation belong to the old view.
                presses.clear();
            }
            let guide_osk_chord = presses.iter().any(|(press, _)| *press == Press::ToggleOsk);
            quick_access::app_volume_target::stamp_gain_direction(ui.ctx(), 0);
            let decky_back_scope = bp.quick_access.as_ref()
                .is_some_and(quick_access::QuickAccess::native_decky_back_scope);
            if let Some(qa) = bp.quick_access.as_ref() {
                qa.filter_web_shield_presses(ui.ctx(), shield_now, &mut presses);
                if decky_back_scope && let Some(back) = presses.iter().position(|&(press, _)| press == Press::B) {
                    // Keyboard and bridge inputs are separate drains. Back in
                    // either drain retires the old page before any native suffix.
                    presses[..=back].rotate_right(1);
                }
            }
            presses.retain(|&(press, keyboard)| self.native_decky_input.permits(press, keyboard, shield_now));
            // The native producer delivers singleton calls below. Give an
            // authenticated system close the whole old Decky batch, once.
            let decky_close = quick_access::decky_qam_close_edge(decky_back_scope, &presses);
            if let Some(close) = decky_close {
                presses.clear();
                presses.push(close);
            }
            // The controller drain alone cannot see the stamped seat Escape.
            // Snapshot the ordinary owner's eligibility after both shields, not
            // after another edge has switched the panel or retired the visit.
            let ordinary_back_scope = !shielded && !decky_back_scope && !report_input_owned
                && !battery_owner && !shortcut_battery_owner
                && self.mapped && self.input_epoch != 0 && qa_front && drawer_focus
                && bp.surface == PictureSurface::Drawer && !probe && !app.demo && !app.exiting
                && root.active && !root.pin_modal_open() && !root.is_lock_screen_active()
                && !bp.pin_modal_open() && !bp.is_lock_screen_active()
                && match bp.playback {
                    Playback::Steam(id) => app.state.playing == Some(id),
                    Playback::Idle => false,
                    _ => true,
                };
            prioritize_native_drawer_frame_back(&mut presses, bp, ordinary_back_scope);
            if !report_input_owned && let Some((_, from_keyboard)) = presses.last() {
                bp.device = if *from_keyboard { Device::Keyboard } else { Device::Pad };
            }
            // Snapshot presentation once for both delivery and ink. Real keyboard /
            // bridge input retains priority and is never synthesized from a touch.
            let guide_presentation = super::steam_ui::glyphs::PromptPresentation::capture(
                bp.device != Device::Keyboard, true, || (input::active_pad_glyph_family(), input::swapped_ab()));
            let guide_host = (ordinary_back_scope && sound_front && !self.closing && !saw_input
                && presses.is_empty() && critical.is_none() && app.overlay.ingame.is_none()
                && !root.recording_drawer_blocked() && !root.launch_modal_owns_input()
                && root.game_gear_menu.is_none() && root.library_filter_drawer.is_none()
                && !root.chat_emoticon_picker && super::handoff::focused(ui.ctx()))
                .then(|| egui::Id::new(((self.native_instance, self.input_epoch, app.state.steam_id,
                    app.qam_identity_epochs(), app.state.launch_epoch, app.state.playing, app.state.playing_revision),
                    (w, h, target_ppp.to_bits(), view_multiplier.to_bits(), merged_scale_pct, merged_hc))));
            super::steam_ui::chrome::drain_native_guide_footer(bp, ui, guide_host, guide_presentation, now, policy);
            // Capture the whole post-shield producer batch before consuming
            // any Guide; a same-batch ToggleOsk cannot become a reopen.
            let mut guide_batch = NativeGuideBatch::new(bp, &presses);
            // A filtered chord suffix never grants the preceding Guide a
            // permission which the whole physical/keyboard batch lacked.
            guide_batch.toggle_osk |= guide_osk_chord;
            let mut open_cued = false;
            let mut tab_cued = false;
            let instant_menus = super::paint::is_reduced_motion_ctx(ui.ctx()) || merged_rm;
            let was_open = bp.menu.is_some() || bp.quick_access.is_some();
            for (press, keyboard) in presses.iter().copied() {
                if !self.native_decky_input.permits(press, keyboard, shield_now) { continue; }
                if web_exclusive && press != Press::QuickAccess {
                    if drawer_focus && let Some(qa) = bp.quick_access.as_mut()
                        && qa.owns_web_text(ui.ctx(), receipt_owner)
                    {
                        qa.input_native_web_draft(press);
                    }
                    continue;
                }
                if native_report_blocks_menu(press, report_input_owned || bp.quick_access.as_ref()
                    .is_some_and(quick_access::QuickAccess::report_owns_input))
                    || matches!(press, Press::Guide | Press::Start) && bp.quick_access.as_ref()
                        .is_some_and(|qa| qa.blocks_menu_hijack(ui.ctx(), shield_now))
                {
                    continue;
                }
                if press == Press::Guide {
                    guide_batch.route(bp, ui.ctx(), keyboard, drawer_focus, now, instant_menus,
                        &mut self.drawer_opened_at, &mut open_cued, policy);
                    continue;
                }
                let before = native_drawer_side(bp.menu.is_some(), bp.quick_access.is_some());
                match press {
                    Press::Start if bp.menu.is_none() => {
                        let opened = drawer_open_timestamp(now, instant_menus);
                        bp.open_menu(opened);
                        let after = native_drawer_side(bp.menu.is_some(), bp.quick_access.is_some());
                        if commit_drawer_open(&mut self.drawer_opened_at, before, after,
                            NativeDrawerSide::Guide, opened)
                        {
                            play_drawer_cue_once(&mut open_cued, nav_sound::Cue::Confirm, policy, nav_sound::play_with_policy);
                        }
                    }
                    Press::QuickAccess if bp.quick_access.is_none() => {
                        if prime_on_qam_frame(&mut self.levels_primed_on_open) {
                            // This is the root monitor swapped into the sheet above.
                            bp.system.prime_drawer_levels(ui.ctx());
                        }
                        let opened = drawer_open_timestamp(now, instant_menus);
                        bp.open_quick_access(ui.ctx(), quick_access::Section::System, opened);
                        if bp.is_steam_skin()
                            && let Some(nav) = quick_access::NativeQamWindowScope::recall(main, qam_window)
                            && let Some(drawer) = bp.quick_access.as_mut()
                        {
                            drawer.restore_native_navigation(nav);
                        }
                        let after = native_drawer_side(bp.menu.is_some(), bp.quick_access.is_some());
                        if commit_drawer_open(&mut self.drawer_opened_at, before, after,
                            NativeDrawerSide::Qam, opened)
                        {
                            play_drawer_cue_once(&mut open_cued, nav_sound::Cue::Confirm, policy, nav_sound::play_with_policy);
                        }
                    }
                    Press::QuickAccess if bp.is_steam_skin()
                        && bp.quick_access.as_ref().is_some_and(|drawer| drawer.is_closing()) =>
                    {
                        let nav = quick_access::NativeQamWindowScope::recall(main, qam_window);
                        if let Some(drawer) = bp.quick_access.as_mut() {
                            drawer.reverse_native_close(now, nav);
                        }
                    }
                    _ if bp.menu.is_some() => {
                        if let Some(m) = &mut bp.menu {
                            // Menu owns the accepted edge and its local mute.
                            m.input_for_frame(&[(press, keyboard)], now, policy);
                        }
                    }
                    _ => {
                        if let Some(qa) = &mut bp.quick_access {
                            let before = qa.section;
                            qa.input(&[(press, keyboard)], now);
                            if decky_close == Some((press, keyboard)) && qa.is_closing() {
                                // Keep the existing raw/bridge neutral fence at
                                // the actual page departure, not a later paint.
                                self.native_decky_input.arm(shield_now);
                            }
                            if fresh_direction == Some(press) && !keyboard
                                && before == quick_access::Section::System && qa.section == before
                            {
                                use super::focus::Dir;
                                let delta = match press {
                                    Press::Move(Dir::Left) => -1,
                                    Press::Move(Dir::Right) => 1,
                                    _ => 0,
                                };
                                quick_access::app_volume_target::stamp_gain_direction(ui.ctx(), delta);
                            }
                            Self::note_decky_return(&mut self.native_decky_input, qa.take_native_decky_returned(), shield_now);
                            // Body controls own their accepted A/Back/focus
                            // sound. Only a real rail switch needs our cue.
                            if qa.section != before {
                                play_drawer_cue_once(&mut tab_cued, nav_sound::Cue::TabSwitch, policy, nav_sound::play_with_policy);
                            }
                        }
                    }
                }
            }
            let s = bp.compute_scale(ui.ctx(), screen, view_multiplier);
            use super::color_pass::native_drawer::{PaintStart, Side};
            let color_side = native_drawer_side(bp.menu.is_some(), bp.quick_access.is_some());
            let color_uncovered = |bp: &BigPicture| {
                bp.active && bp.playback != Playback::Idle && bp.surface == PictureSurface::Drawer
                    && !bp.chat_input_blocked && !bp.osk_open() && !bp.pin_modal_open()
                    && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open()
                    && !bp.activate_product.is_open() && !bp.launch_dialog && !bp.guide_chord_sheet
                    && bp.game_gear_menu.is_none() && bp.shortcut_picker.is_none()
            };
            let mut color_start = if color_output.is_some() && bp.is_steam_skin()
                && color_uncovered(bp) && native_color_peer(self.navigation.as_ref(), app)
            {
                color_side.and_then(|side| PaintStart::begin(ui, match side {
                    NativeDrawerSide::Guide => Side::Guide,
                    NativeDrawerSide::Qam => Side::Qam,
                }))
            } else { None };
            let mut color_panel = None;
            let view = root.settings.cached_view_scale_preference(app.prefs.bigpicture_scale);
            let t = app.prefs.theme.clone();
            let mut frame = Frame {
                app,
                actions,
                t,
                s,
                view: screen,
                pad: 40.0 * s,
                now,
                x: false,
                y: false,
                lt: false,
                rt: false,
                lb: false,
                rb: false,
                start: false,
                stick_scroll: 0.0,
            };
            if bp.menu.is_some() {
                let qa_labels = qa_front.then(|| qa_state::LayerLabels::begin(ui.ctx(), bp)).flatten();
                menu::show(bp, ui, &mut frame, screen);
                if color_side == Some(NativeDrawerSide::Guide)
                    && let Some(start) = color_start.take()
                {
                    let band = super::steam_ui::main_menu::compute_main_menu_layout(screen, s, true).bounds;
                    color_panel = start.finish(ui, band);
                }
                if let Some(revision) = bp.menu.as_ref().and_then(menu::Menu::switched_window_revision) {
                    self.switched_window_revision = Some(revision);
                }
                if qa_labels.is_some() && bp.menu.is_some() {
                    qa_state::record_render_readback(ui.ctx(), merged_scale_pct, view, s, s);
                    qa_candidate = qa_state::drawer_frame(qa_state::DrawerView::Guide, bp, &frame.app.state, ui.ctx());
                }
            }
            let mut qam_footer = None;
            let mut battery_footer = false;
            if let Some(qa) = &mut bp.quick_access {
                qa.observe_group_native_authority(root, frame.app, ui.ctx(),
                    sound_front && drawer_focus && !shielded && !self.native_decky_input.blocked());
                qa.set_native_web_body_shield(shielded || self.native_decky_input.blocked());
                let qa_labels = (bp.playback != Playback::Idle && qa_qam_frontmost(bp, self.keyboard_focus))
                    .then(|| qa_state::LayerLabels::begin(ui.ctx(), bp)).flatten();
                if let Some(view) = replay_view.filter(|_| native_replay_uncovered(bp))
                    && !self.native_decky_input.blocked() && !shielded
                    && qa_qam_frontmost(bp, self.keyboard_focus)
                    && let Some(notice) = visible_replay
                    && let Some(elapsed) = notice_elapsed(f64::from_bits(notice.until_bits), notice_now)
                    && (merged_rm || (300..NOTICE_MS - 300).contains(&elapsed))
                    && frame.app.native_replay_navigation(notice_now).is_some_and(|p|
                        p.key == notice.key && p.until.to_bits() == notice.until_bits)
                {
                    publish_native_replay_gate(ui.ctx(), view, Some(notice.key), notice_now, false);
                }
                // The real Ready slot paces this host. The painter alone owns the
                // live open/close/reverse phase and merged instant-motion policy.
                let paint = quick_access::show_with_native_paint(bp, ui, &mut frame, screen);
                quick_access::perf_profile::finish_native_refresh_retry_frame(ui.ctx(),
                    sound_front && drawer_focus && !shielded
                        && paint.as_ref().is_some_and(|p| p.can_publish(ui.ctx(), bp)));
                Self::note_decky_return(&mut self.native_decky_input,
                    bp.quick_access.as_mut().is_some_and(quick_access::QuickAccess::take_native_decky_returned), shield_now);
                qam_footer = paint.as_ref().and_then(|paint| paint.footer_for(ui.ctx()));
                battery_footer = qam_footer.is_some() && paint.as_ref().is_some_and(|paint| paint.battery_child);
                if color_side == Some(NativeDrawerSide::Qam)
                    && let Some(start) = color_start.take()
                    && paint.as_ref().is_some_and(|paint| paint.can_publish(ui.ctx(), bp))
                    && let Some((footer, _)) = qam_footer
                {
                    let band = Rect::from_min_max(screen.min, egui::pos2(screen.right(), footer.top()));
                    color_panel = start.finish(ui, band);
                }
                if sound_front && drawer_focus
                    && let Some(window) = qam_window
                    && let Some(nav) = paint.as_ref().and_then(|paint| paint.visible_navigation(ui.ctx(), bp))
                {
                    window.remember(main, nav);
                }
                // A retired, covered or replaced drawer cannot publish the
                // previous tab's witness or infer its page scale from picture s.
                if qa_labels.is_some() && qa_qam_frontmost(bp, self.keyboard_focus) {
                    if let Some(paint) = paint.filter(|paint| paint.can_publish(ui.ctx(), bp)) {
                        qa_state::record_render_readback(
                            ui.ctx(), paint.text_scale_pct, view, paint.picture_scale, paint.control_scale,
                        );
                    }
                    qa_candidate = qa_state::drawer_frame(qa_state::DrawerView::Qam, bp, &frame.app.state, ui.ctx());
                }
                drop(qa_labels);
            } else {
                quick_access::perf_profile::retire_native_refresh_retry(ui.ctx());
            }
            if let Some(panel) = color_panel
                && let Some((observed, plan)) = color_output.zip(color_plan)
                && native_drawer_side(bp.menu.is_some(), bp.quick_access.is_some()) == color_side
                && color_uncovered(bp) && !app.exiting && native_color_peer(self.navigation.as_ref(), app)
            {
                panel.paint(ui, &plan, observed, native_color_peer(self.navigation.as_ref(), app));
            }
            if let Some(wait) = self.native_decky_input.finish_paint(shield_now, saw_input) {
                ui.ctx().request_repaint_after(wait);
            }
            if bp.menu.is_some() || bp.quick_access.is_some() {
                let (pinned, opacity) = app.overlay.active_panel_pin_opacity();
                let game = match bp.playback { Playback::Steam(id) => Some(id), _ => None };
                let recording = super::recording_game_hud(app, bp, game);
                let mut overlay_status = (app.overlay.ingame.is_some() || pinned || recording.is_some())
                    .then(|| {
                        format_overlay_panel_status_with_recording(pinned, opacity, recording)
                    });
                if let Some(voice)=super::steam_ui::voice_projection(&app.state).label() {
                    overlay_status=Some(match overlay_status {
                        Some(current)=>format!("{current} · {voice}"),
                        None=>voice,
                    });
                }
                let footer = if menu::is_steam_skin(ui.ctx()) && bp.menu.is_some() && bp.quick_access.is_none() {
                    super::steam_ui::chrome::draw_native_guide_footer(bp, ui, s, screen,
                        f32::from(merged_scale_pct)/100.0, guide_host, guide_presentation, overlay_status.as_deref())
                } else {
                    let qam_select = bp.quick_access.as_ref().filter(|_| bp.menu.is_none())
                        .map(|qam| qam.help_guide_allows_select_hint(ui.ctx()));
                    paint_ingame_footer_hint_strip(
                        ui, screen, s, bp.device == Device::Keyboard,
                        qam_select, overlay_status.as_deref(), qam_footer, battery_footer,
                    )
                };
                let same_slider = root.level_hud.same_target_slider_visible(ui.ctx(),
                    bp.quick_access.as_ref(), &bp.sys_status);
                let hidden = !show_hud || same_slider;
                let occupied = root.level_hud.publish_exclusion(ui.ctx(), hud_now, hidden, bp.is_steam_skin());
                root.level_hud.paint_frame(ui.ctx(), &overlay_hud_theme(&app.prefs.theme, drawer_skin),
                    hud_now, merged_rm, hidden, bp.is_steam_skin());
                if app.overlay.ingame.is_none() && !app.toasts.is_empty()
                    && let Some(notice_screen) = drawer_notice_screen(
                        screen, bp.menu.is_some(), bp.quick_access.is_some(),
                        crate::shell::painted_qam_panel_rect(ui.ctx()),
                    )
                {
                    // The current QAM paint witness reserves exactly its own
                    // footer strip; no legacy 56px minimum on this path.
                    let calibrated = bp.menu.is_none() && qam_footer.is_some()
                        || menu::is_steam_skin(ui.ctx()) && bp.menu.is_some() && bp.quick_access.is_none();
                    let footer = if calibrated { footer } else { footer.max(56.0) };
                    let painted = paint_native_notice_stack(
                        ui, notice_screen, &app.toasts, notice_now, direct_scanout_toast_suppressed(),
                        &app.prefs.theme, app.prefs.hide_chat_previews, footer, corner, occupied,
                        critical_rect, steam, merged_rm, merged_scale_pct,
                    );
                    if let Some(view) = replay_view.filter(|_| native_replay_uncovered(bp))
                        && qa_qam_frontmost(bp, self.keyboard_focus)
                        && let Some((key, until_bits, rect)) = painted
                        && app.native_replay_navigation(notice_now).is_some_and(|p|
                            p.key == key && p.until.to_bits() == until_bits)
                    {
                        replay_notice_candidate = Some(NativeReplayNotice { view, key, until_bits, rect });
                    }
                }
            } else if was_open || self.drawer_opened_at.is_some() {
                // Also retire a drawer opened and closed in the same input batch.
                // Never sound a second Back on a later animation/layout pass.
                self.drawer_opened_at = None;
                nav_sound::clear_input_policy(ui.ctx());
            }
            if bp.surface == PictureSurface::Pages {
                // A drawer opened a tab, chat, settings or another page.
                // Repaint that page on this layer, even with the launcher
                // fully occluded. Do not present it as a new popup.
                transitioned = true;
                bp.menu = None;
                bp.quick_access = None;
                self.drawer_opened_at = None;
                ui.ctx().request_repaint();
            } else if bp.menu.is_some() || bp.quick_access.is_some() {
                // The painters own their motion and terminal frame. A recent
                // open alone is not a reason to redraw a settled layer.
                ui.ctx().request_repaint_after(Duration::from_secs(bp.sys_status.secs_until_next_minute.clamp(1, 60)));
            }
        });
        std::mem::swap(&mut bp.system, &mut root.system);
        root.managed_game_hud_profile.finish_sheet(&mut bp.managed_game_hud_profile);
        // A navigation/close/no-focus frame must not leave the last layer lease visible.
        if transitioned || qa_candidate.is_none() || !bp.active
            || bp.playback == Playback::Idle || self.keyboard_focus == Some(false) {
            self.qa_qam.clear();
            qa_candidate = None;
        }
        let label = if let Some(editor) = &self.editor {
            editor.label()
        } else if !bp.active {
            None
        } else if bp.menu.is_some() {
            Some("guide")
        } else if let Some(drawer) = &bp.quick_access {
            Some(match drawer.section {
                quick_access::Section::System => "system",
                quick_access::Section::Performance if probe => drawer.color_label(),
                quick_access::Section::Performance => "performance",
                quick_access::Section::Notifications => "notifications",
                quick_access::Section::Friends => "friends",
                quick_access::Section::Media => "media",
                quick_access::Section::Decky if probe => drawer.decky_label(),
                quick_access::Section::Decky => "decky",
            })
        } else if bp.surface == PictureSurface::Pages {
            Some(match bp.page() {
                Page::Tab(Tab::Home) => "home",
                Page::Tab(Tab::Library) if probe => self.ime.after_frame(bp),
                Page::Tab(Tab::Library) => "library",
                Page::Tab(Tab::Friends) => "people",
                Page::Tab(Tab::Downloads) => "downloads",
                Page::Tab(Tab::Store) => "store",
                Page::Settings => "settings",
                Page::GameManage(language_probe::APP) | Page::GameLanguage(language_probe::APP) if probe => language_probe::label(bp,app,actions),
                _ => "page",
            })
        } else {
            None
        };
        if probe && self.ime.running() {
            self.dirty = true;
            ctx.request_repaint();
        }
        if probe && !transitioned && self.last_label != label {
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: the pointer refers to writable timespec storage.
            if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 {
                eprintln!(
                    "aurora-layer-ui: {} {}",
                    label.unwrap_or("closed"),
                    i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec)
                );
            }
            eprintln!("aurora-layer-probe: {}", label.unwrap_or("closed"));
        }
        if !transitioned {
            self.last_label = label;
        }
        if drawer_should_close(
            self.editor.is_some(),
            bp.active,
            bp.surface,
            bp.menu.is_some(),
            bp.quick_access.is_some(),
        ) || label.is_none()
        {
            // The final UI pass never reaches the worker on this branch.
            // A pending atlas delta and an old warm painter/context cannot
            // be reused as a pair. Cold retirement drops both owners;
            // empty delta keeps the existing fast warm-close path.
            self.warm &= self.damage.discard_unsubmitted_close(&mut out.textures_delta);
            let submission = self.editor.as_mut().and_then(game_keyboard::Editor::take_submission);
            if let Some(reply) = self.close(submission) {
                send_steamworks_text_reply(&app.client, reply);
            }
            return true;
        }
        let repaint_delay = out.viewport_output.get(&ViewportId::ROOT)
            .map(|vp| vp.repaint_delay)
            .filter(|&delay| delay < Duration::from_secs(3600));
        let ppp = out.pixels_per_point;
        let primitives = ctx.tessellate(std::mem::take(&mut out.shapes), ppp);
        // Skip the completely transparent bootstrap frame when the opening
        // animation has not reached the visible part of the screen yet.
        let probe_label = if probe
            && !transitioned
            && primitives.iter().any(|item| match &item.primitive {
                egui::epaint::Primitive::Mesh(m) => m.vertices.iter().any(|v| {
                    v.color.a() > 220
                        && v.pos.x >= 0.0
                        && v.pos.x < screen.width()
                        && v.pos.y >= 0.0
                        && v.pos.y < screen.height()
                        && item.clip_rect.contains(v.pos)
                }),
                _ => false,
            }) {
            label
        } else {
            None
        };
        // Reuse the existing frame callback slot if we don't commit. A new
        // callback is only scheduled by the layer worker on submission.
        let idle = out.viewport_output.get(&ViewportId::ROOT)
            .is_none_or(|vp| vp.repaint_delay >= Duration::from_millis(40));
        // Identical public text can denote a different save. Require this
        // candidate's own submission/Ready, not another card's old pixels.
        if self.replay_notice_visible != replay_notice_candidate { self.damage.reset(); }
        let scene = self.damage.prepare_sized(primitives, ppp, [w, h], &out.textures_delta, probe_label, idle);
        if probe && idle {
            let causes = ctx.repaint_causes();
            let cause = causes.first().map(|c| (c.file.rsplit('/').next().unwrap_or("?"), c.line));
            eprintln!("aurora-layer-idle: {} {cause:?}", if scene.is_some() {"submit"} else {"unchanged"});
        }
        let Some(primitives) = scene else {
            // A native plugin can report different focus without new pixels.
            self.qa_qam.unchanged(self.mapped, qa_candidate);
            if self.replay_notice_visible != replay_notice_candidate { self.replay_notice_visible = None; }
            // Nothing was presented; this is still the old real slot.
            repaint.change(|s| s.finish_frame(Instant::now(), repaint_delay, true));
            return true;
        };
        self.slot = false;
        self.submitted = true;
        let floating_placement = self.editor.as_ref().and_then(game_keyboard::Editor::used_floating_placement);
        let submitted = self.runtime.as_mut().is_some_and(|rt| {
            rt.host.submit(odin_layer::Frame {
                navigation: self.navigation.clone(),
                shortcut_battery: self.shortcut_battery.as_ref().map(|v| v.ticket.clone()),
                input_epoch:self.input_epoch,
                managed_hud:None,
                layout_size: [w, h],
                floating_placement,
                primitives,
                probe_label,
                ppp,
                textures: out.textures_delta,
            })
        });
        if !submitted {
            self.warm = false;
            if let Some(reply) = self.close(None) {
                send_steamworks_text_reply(&app.client, reply);
            }
        } else {
            // While a buffer is in flight an expired animation deadline
            // remains pending, but does not spin the hidden root. Ready
            // will consume it once, or arm the remaining future interval.
            repaint.change(|s| s.finish_frame(Instant::now(), repaint_delay, false));
            self.qa_qam.submitted(qa_candidate);
            self.replay_notice_pending = Some(replay_notice_candidate);
            if self.trace {
                eprintln!("aurora-layer-step: sent_frame");
            }
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct NativeReplayNotice {
    view: crate::app::NativeReplayView,
    key: crate::app::ReplayFeedbackKey,
    until_bits: u64,
    rect: Rect,
}

#[derive(Clone, Copy)]
struct NativeReplayGate {
    view: crate::app::NativeReplayView,
    notice: Option<crate::app::ReplayFeedbackKey>,
    notice_now: f64,
    frame: u64,
    pass: u64,
    viewport: ViewportId,
    page: bool,
}

fn native_replay_gate_id() -> egui::Id { egui::Id::unique("native-reviewed-replay-destination") }

fn clear_native_replay_gate(ctx: &Context) {
    ctx.data_mut(|data| data.remove::<NativeReplayGate>(native_replay_gate_id()));
}

fn publish_native_replay_gate(ctx: &Context, view: crate::app::NativeReplayView,
    notice: Option<crate::app::ReplayFeedbackKey>, notice_now: f64, page: bool) {
    if ctx.will_discard() || ctx.current_pass_index() != 0 { return; }
    // Context getters take the same lock as data_mut. Stamp this viewport before borrowing data.
    let viewport = ctx.viewport_id();
    let gate = NativeReplayGate {
        view, notice, notice_now,
        frame: ctx.cumulative_frame_nr_for(viewport),
        pass: ctx.cumulative_pass_nr_for(viewport),
        viewport, page,
    };
    ctx.data_mut(|data| data.insert_temp(native_replay_gate_id(), gate));
}

fn native_help_session(app: &SteamApp, game: Playback, layer: u64, configure: u64)
    -> Option<super::NativeHelpScope>
{
    let (login, instance) = app.qam_identity_epochs();
    let exact_game = match game {
        Playback::Steam(id) => id != 0 && app.state.playing == Some(id)
            && app.state.playing_revision != 0 && instance != 0,
        Playback::Shortcut { serial, .. } => serial != 0 && app.state.playing.is_none(),
        _ => false,
    };
    (exact_game && layer != 0 && configure != 0 && app.overlay.ingame.is_none()
        && !app.demo && !app.exiting && app.state.online()
        && app.state.phase == client::state::Phase::LoggedIn && !app.login.cancelling
        && app.login.signing_in.is_none() && app.state.steam_id != 0 && login != 0
        && app.state.launch_epoch != 0 && app.state.launching.is_none())
        .then_some(super::NativeHelpScope { owner: app.state.steam_id, login,
            launch: app.state.launch_epoch, game, revision: app.state.playing_revision,
            instance, layer, configure })
}

fn native_replay_uncovered(bp: &BigPicture) -> bool {
    bp.active && !bp.chat_input_blocked && !bp.recording_drawer_blocked()
        && bp.menu.is_none() && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
        && !bp.chat_emoticon_picker
}

fn native_replay_gate(ctx: &Context, bp: &BigPicture, app: &SteamApp) -> Option<NativeReplayGate> {
    let gate = ctx.data(|data| data.get_temp::<NativeReplayGate>(native_replay_gate_id()))?;
    (gate.frame == ctx.cumulative_frame_nr() && gate.pass == ctx.cumulative_pass_nr()
        && gate.viewport == ctx.viewport_id() && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && native_replay_uncovered(bp) && gate.view.matches(app)
        && bp.playback == Playback::Steam(gate.view.app)).then_some(gate)
}

pub(super) fn native_replay_offer(ctx: &Context, bp: &BigPicture, app: &SteamApp)
    -> Option<(crate::app::NativeReplayView, crate::app::ReplayFeedbackKey, f64)> {
    let gate = native_replay_gate(ctx, bp, app)?;
    let key = gate.notice?;
    (!gate.page && bp.surface == PictureSurface::Drawer
        && bp.focus_arbitrator.active_layer() == super::focus_arbitrator::ForegroundLayer::RightQam
        && app.native_replay_navigation(gate.notice_now).is_some_and(|proof| proof.key == key))
        .then_some((gate.view, key, gate.notice_now))
}

pub(super) fn native_replay_page_current(ctx: &Context, bp: &BigPicture, app: &SteamApp,
    expected: crate::app::NativeReplayView) -> bool {
    native_replay_gate(ctx, bp, app).is_some_and(|gate|
        gate.page && gate.view == expected && bp.surface == PictureSurface::Pages)
}

fn qa_qam_frontmost(bp: &BigPicture, keyboard_focus: Option<bool>) -> bool {
    bp.active && bp.surface == PictureSurface::Drawer && bp.menu.is_none()
        && bp.quick_access.is_some() && keyboard_focus != Some(false)
}

const INPUT_LIMIT: Duration = Duration::from_secs(1);
const TCG_LIMIT: Duration = Duration::from_secs(60);

fn odin_session_active() -> bool {
    std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
        && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn has_visible_toasts(toasts: &[crate::app::Toast], main_now: f64) -> bool {
    toasts
        .iter()
        .any(|t| !main_now.is_finite() || !t.until.is_finite() || t.until > main_now)
}

fn can_open_toast_overlay(
    playback: Playback,
    toasts: &[crate::app::Toast],
    main_now: f64,
) -> bool {
    playback != Playback::Idle && has_visible_toasts(toasts, main_now)
}

fn drawer_should_close(
    editor_open: bool,
    bp_active: bool,
    surface: PictureSurface,
    has_menu: bool,
    has_quick_access: bool,
) -> bool {
    if editor_open {
        return false;
    }
    if !bp_active {
        return true;
    }
    match surface {
        PictureSurface::Pages => false,
        PictureSurface::Drawer => !has_menu && !has_quick_access,
        PictureSurface::Launcher => !has_menu && !has_quick_access,
    }
}

fn reset_drawer_sheet_on_close(sheet: &mut BigPicture) {
    sheet.sync_native_help_scope(None);
    sheet.pointer_hint = None;
    sheet.menu = None;
    sheet.quick_access = None;
    sheet.stack.clear();
    sheet.queued.clear();
    sheet.surface = PictureSurface::Drawer;
    sheet.active = false;
}

fn format_overlay_panel_status(pinned: bool, opacity: f32) -> String {
    let clamped = if opacity.is_finite() {
        opacity.clamp(0.20, 1.0)
    } else {
        1.0
    };
    let pct = (clamped * 100.0).round() as u32;
    let opacity_text = i18n::t!("Opacity: {pct}%", pct = pct);
    if pinned {
        format!(
            "{} · {} · {}",
            i18n::t!("Overlay panels"),
            i18n::t!("Pinned over game"),
            opacity_text
        )
    } else {
        format!("{} · {}", i18n::t!("Overlay panels"), opacity_text)
    }
}

fn format_overlay_panel_status_with_recording(
    pinned: bool,
    opacity: f32,
    recording: Option<crate::overlay::RecordingHud>,
) -> String {
    let base = format_overlay_panel_status(pinned, opacity);
    match recording {
        Some(status) => format!("{base} · {}", status.label()),
        None => base,
    }
}

/// Suppress full-screen `aurora-game-toast` Wayland `Layer::Overlay` during
/// dedicated Odin DRM direct-scanout sessions so transient toasts never force
/// GPU composition over a fullscreen game unless explicitly opted in.
fn direct_scanout_toast_suppressed() -> bool {
    crate::odin_session::is_drm_session()
        && std::env::var("AURORA_TOAST_ALLOW_COMPOSITION").as_deref() != Ok("1")
}

// The route is a read-only explanation, not evidence of presentation. Use
// the very same dedicated-session policy as the real passive layer: a
// connected Vulkan channel makes suppression inconclusive, not successful.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct DownloadPopupScanoutScope {
    owner: model::SteamId,
    login_epoch: u64,
    app: model::AppId,
    revision: u64,
}

fn download_popup_scanout_scope_for(
    active: bool, playing: Playback, current: Option<DownloadPopupScanoutScope>,
    ingame_connected: bool, dedicated: bool, suppressed: bool,
) -> Option<DownloadPopupScanoutScope> {
    current.filter(|game| active && dedicated && suppressed && !ingame_connected
        && game.owner != 0 && game.login_epoch != 0 && game.app != 0 && game.revision != 0
        && playing == Playback::Steam(game.app))
}

/// Recomputed on every settings render from the current sheet and live game.
/// A stale sheet, absent game, uncertain identity, recovered channel or
/// changed session cannot carry an old suppression reason forward.
pub(in crate::bigpicture) fn download_popup_scanout_scope(
    bp: &BigPicture, state: &client::State, active: bool, ingame_connected: bool,
) -> Option<DownloadPopupScanoutScope> {
    let current = state.playing.map(|app| DownloadPopupScanoutScope {
        owner: state.steam_id, login_epoch: state.launch_epoch, app, revision: state.playing_revision,
    });
    download_popup_scanout_scope_for(active, bp.playback, current, ingame_connected,
        odin_session_active(), direct_scanout_toast_suppressed())
}

fn sync_drawer_skin_and_decky_prefs(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    reduced_motion: bool,
    high_contrast: bool,
    bigpicture_scale: f32,
) {
    // A drawer is a secondary viewport, never a preference source. Repair
    // stale contexts before their first frame, preserving the root's model.
    let stale_skin = !super::steam_skin_switch::is_steam_skin_ctx(ctx);
    bp.skin.set_skin(super::steam_skin_switch::ActiveSkin::SteamGameMode);
    super::paint::set_reduced_motion_ctx(ctx, reduced_motion);
    let decky_scale_pct = if bigpicture_scale.is_finite() && bigpicture_scale > 0.0 {
        (bigpicture_scale * 100.0).round().clamp(100.0, 150.0) as u8
    } else {
        100_u8
    };
    ctx.data_mut(|d| {
        let rm_key = egui::Id::unique("aurora_decky_live_reduced_motion");
        let hc_key = egui::Id::unique("aurora_decky_live_high_contrast");
        let sc_key = egui::Id::unique("aurora_decky_live_scale_pct");
        let changed = stale_skin
            || d.get_temp::<bool>(rm_key) != Some(reduced_motion)
            || d.get_temp::<bool>(hc_key) != Some(high_contrast)
            || d.get_temp::<u8>(sc_key) != Some(decky_scale_pct);
        d.insert_temp(rm_key, reduced_motion);
        d.insert_temp(hc_key, high_contrast);
        d.insert_temp(sc_key, decky_scale_pct);
        if changed {
            let _ = d.remove_temp::<String>(egui::Id::unique("aurora_decky_live_theme_css"));
        }
    });
    bp.sync_skin_with_ctx(ctx);
}

fn has_visible_feedback_toasts(toasts: &[crate::app::Toast], main_now: f64) -> bool {
    toasts.iter().any(|toast| toast.until > main_now && toast.is_feedback())
}

// A feedback receipt is not a capture grant. Only the passive layer
// admission below may ignore a self-generated recording card, and only
// while the existing ROOT/native recording authority is live and uncovered.
fn recording_feedback_target(app: &SteamApp, now: f64) -> Option<super::ReplayQueueTarget> {
    // Ordinary/empty frames need neither a manager read nor a recording
    // identity lookup. The queued-card method is the existing typed owner.
    if !now.is_finite() || app.overlay.ingame.is_some()
        || !app.toasts.iter().any(|toast| toast.until > now
            && (toast.replay_feedback_key().is_some()
                || app.bigpicture.manual_transition_toast.as_ref().is_some_and(|card|
                    card.started && card.is_queued_card(toast))))
    {
        return None;
    }
    let target = super::replay_queue_target(app)?;
    if !super::recording_uncovered(app, &app.bigpicture, target.scope.app_id, now) {
        return None;
    }
    // Passive only: never initialize the manager or wait on its worker.
    // active_scope already verifies the actual active capture, consent and
    // fresh observed (account, app, session, exclusive output) lease.
    let manager = super::RecordingManager::try_global()?.try_lock().ok()?;
    (manager.active_scope().as_ref() == Some(&target.scope)).then_some(target)
}

fn same_recording_feedback_target<'a>(
    before: Option<&'a super::ReplayQueueTarget>,
    after: Option<&super::ReplayQueueTarget>,
) -> Option<&'a super::ReplayQueueTarget> {
    before.filter(|target| after == Some(*target))
}

// These are independent reasons to create a *new* passive layer, not a
// filtered notification queue. Existing hook/ROOT/drawer/native renderers,
// notification sound, expiry and verified Media navigation keep the originals.
// A normal card (including errors, screenshots and unrelated feedback) must
// still make the same admission decision it would without these receipts.
fn standalone_toast_candidates(
    toasts: &[crate::app::Toast],
    now: f64,
    state: &client::State,
    target: Option<&super::ReplayQueueTarget>,
    manual: Option<&super::ManualTransitionToast>,
) -> (bool, bool) {
    let target = target.filter(|target| {
        now.is_finite() && state.online() && state.phase == client::state::Phase::LoggedIn
            && target.scope.account == state.steam_id && target.scope.account != 0
            && target.scope.app_id != 0 && state.playing == Some(target.scope.app_id)
            && target.scope.session != 0 && target.scope.session == state.playing_revision
            && !target.scope.output.is_empty() && state.launching.is_none()
            && target.launch_epoch != 0 && target.launch_epoch == state.launch_epoch
    });
    let manual = target.and_then(|target| manual.filter(|card|
        card.started && card.current(Some(&target.scope), target.launch_epoch, true, now)));
    let mut visible = false;
    let mut feedback = false;
    for toast in toasts {
        let own = target.is_some() && toast.until.is_finite() && toast.until > now
            && (manual.is_some_and(|card| card.is_queued_card(toast))
                || toast.replay_feedback_key().is_some_and(|key| key.native_target(state, false)));
        if !own {
            let item = std::slice::from_ref(toast);
            visible |= has_visible_toasts(item, now);
            feedback |= has_visible_feedback_toasts(item, now);
        }
    }
    (visible, feedback)
}

#[allow(clippy::too_many_arguments)]
fn should_show_ingame_toast_layer(
    active: bool,
    playing: Playback,
    paused: bool,
    probe: bool,
    ingame_connected: bool,
    has_toasts: bool,
    has_feedback_toasts: bool,
    odin_session: bool,
    direct_scanout_suppressed: bool,
) -> bool {
    active
        && playing != Playback::Idle
        && !paused
        && !probe
        && !ingame_connected
        && odin_session
        && has_toasts
        && (!direct_scanout_suppressed || has_feedback_toasts)
}

// ROOT creates toast.until = ROOT time + 5 s. A fresh Wayland surface is not
// a fresh toast: interpolate ROOT time while it is parked, never restart it.
const NOTICE_MS: u32 = crate::app::Toast::DURATION_MS;
struct NoticeClock { root: f64, sampled: Instant }
impl NoticeClock {
    fn sample(&mut self, root: f64, at: Instant) -> f64 {
        let now = self.root + at.saturating_duration_since(self.sampled).as_secs_f64();
        if root.is_finite() && root > now { self.root = root; self.sampled = at; root } else { now }
    }
}

// The native QAM gate and its clock regression share ROOT's deadline
// calculation in the production ARM64 module, not a test-only adapter.
fn notice_elapsed(until: f64, now: f64) -> Option<u32> {
    crate::shell::steam_notice_elapsed_deadline(until, now)
}

// Both the drawer and the passive host arm native_notice_wait before their
// dirty/slot gate. Sampling the pose must not also arm an egui paint timer:
// it would survive backpressure and classify an unchanged tail as active.
fn native_notice_pose(elapsed: u32, anchor: egui::Align2, steam: bool, reduced: bool)
    -> Option<(f32, f32)> {
    if elapsed >= NOTICE_MS { return None; }
    if steam {
        let pose = super::steam_skin_overlay::SteamToastPose::sample(elapsed, NOTICE_MS, anchor, reduced)?;
        Some((pose.dx, pose.alpha))
    } else {
        let alpha = if reduced { 1.0 } else { super::steam_skin_overlay::toast_opacity(elapsed, NOTICE_MS) };
        Some((0.0, alpha))
    }
}

#[test]
fn w12_native_notice_wake_uses_original_300ms_phases_and_reduced_motion() {
    let native_notice_delay = |age, steam, reduced| {
        super::frame_pacer::native_notice_slot_wait(age, NOTICE_MS, steam, reduced, true)
    };
    let active = Some(super::frame_pacer::NATIVE_120HZ_INTERVAL);
    let d = |ms| Some(Duration::from_millis(ms));
    assert_eq!(native_notice_delay(0, true, false), active);
    assert_eq!(native_notice_delay(299, true, false), d(1));
    assert_eq!(native_notice_delay(300, true, false), d(4400));
    assert_eq!(native_notice_delay(4699, true, false), d(1));
    assert_eq!(native_notice_delay(4700, true, false), active);
    assert_eq!(native_notice_delay(4999, true, false), d(1));
    assert_eq!(native_notice_delay(5000, true, false), None);
    assert_eq!(native_notice_delay(125, true, true), d(4875));
    assert_eq!(native_notice_delay(249, false, false), d(1));
    assert_eq!(native_notice_delay(250, false, false), d(4_350));
    assert_eq!(native_notice_delay(4_600, false, false), active);
}

fn notice_copy(toast: &crate::app::Toast, private: bool) -> (String, String) {
    let (title, body) = toast.display_parts(private);
    // Match the main HUD's legacy, untyped chat-preview protection as well.
    let clean = title.replace(char::is_control, " ").split_whitespace().collect::<Vec<_>>().join(" ");
    if private && (matches!(clean.as_str(), "New message" | "New chat messages")
        || clean == i18n::tr_dyn("New message") || clean == i18n::tr_dyn("New chat messages")) {
        (clean, String::new())
    } else { (title, body) }
}

fn native_notice_source(toast: &crate::app::Toast) -> Option<usize> {
    if toast.replay_feedback_key().is_some() { Some(0) }
    else if toast.is_screenshot() { Some(1) }
    else if toast.is_download_complete() { Some(2) }
    else if toast.is_friend_presence() { Some(3) }
    else { None }
}

/// Reuse M29E's source-budget principle for native Wayland receipts:
/// preserve newest-first order, feedback_only, privacy, and original expiry,
/// reserving one slot per competing distinct source before filling spare slots
/// by recency. Never creates a new timer or mixes local achievement queues
/// into the global Toast budget.
fn select_visible_native_notices(
    toasts: &[crate::app::Toast], now: f64, feedback_only: bool, count: usize,
) -> Vec<(&crate::app::Toast, u32)> {
    let current = || toasts.iter().enumerate().rev()
        .filter(move |(_, t)| !feedback_only || t.is_feedback())
        .filter_map(move |(index, t)| Some((index, t, crate::shell::steam_notice_elapsed_ms(t, now)?)));
    let newest: Vec<_> = current().take(count.saturating_add(1)).collect();
    if count < 2 || newest.len() <= count {
        return newest.into_iter().take(count).map(|(_, t, elapsed)| (t, elapsed)).collect();
    }

    let mut selected = Vec::with_capacity(count);
    let mut sources = [false; 4];
    for (index, toast, elapsed) in current() {
        let Some(source) = native_notice_source(toast) else { continue; };
        if !sources[source] {
            sources[source] = true;
            selected.push((index, toast, elapsed));
            if selected.len() == count || sources.iter().all(|seen| *seen) { break; }
        }
    }
    // Reservation is for competition between distinct sources, never promoting
    // a single source ahead of unrelated notices.
    if selected.len() < 2 {
        return newest.into_iter().take(count).map(|(_, t, elapsed)| (t, elapsed)).collect();
    }
    for (index, toast, elapsed) in newest {
        if selected.len() == count { break; }
        if !selected.iter().any(|(picked, _, _)| *picked == index) {
            selected.push((index, toast, elapsed));
        }
    }
    selected.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    selected.into_iter().map(|(_, t, elapsed)| (t, elapsed)).collect()
}

fn visible_notices(toasts: &[crate::app::Toast], now: f64, feedback_only: bool)
    -> impl Iterator<Item = (&crate::app::Toast, u32)> {
    // Keep up to four simultaneous native receipts eligible under the source
    // budget; the geometry budget below reselects for actually fitting cards.
    // Never extend expiry.
    select_visible_native_notices(toasts, now, feedback_only, 4).into_iter()
}

type NativeToastSignature = Vec<(String, String, u64, u32)>;

fn native_notice_signature(notices: &[(&crate::app::Toast, u32)], private: bool, steam: bool, reduced: bool) -> NativeToastSignature {
    notices.iter().map(|(toast, elapsed)| {
        let (title, body) = notice_copy(toast, private);
        let motion_key = if reduced { u32::MAX } else if steam {
            if *elapsed < 300 || *elapsed >= NOTICE_MS - 300 { *elapsed } else { 300 }
        } else if *elapsed < 250 || *elapsed >= NOTICE_MS - 400 { *elapsed } else { 250 };
        (title, body, toast.until.to_bits(), motion_key)
    }).collect()
}

fn native_notice_wait(
    notices: &[(&crate::app::Toast, u32)], steam: bool, reduced: bool, drawable: bool,
) -> Option<Duration> {
    notices.iter().filter_map(|(_, elapsed)| {
        super::frame_pacer::native_notice_slot_wait(*elapsed, NOTICE_MS, steam, reduced, drawable)
    }).min()
}

// Only arm earlier deadlines. The worker keeps the earliest WakeAt: after a stale
// wake (e.g. key-repeat extended the HUD), re-arm the remaining interval once.
fn next_layer_wake(armed: &mut Option<Instant>, now: Instant, delay: Option<Duration>) -> Option<Instant> {
    if armed.is_some_and(|old| old <= now) { *armed = None; }
    let at = now.checked_add(delay?)?;
    if armed.is_none_or(|old| at + Duration::from_millis(1) < old) {
        *armed = Some(at);
        Some(at)
    } else { None }
}

use super::perf_hud_layout::{PassiveHudCadence, PASSIVE_HUD_SAMPLE};

// Root ticks, buffer callbacks and the passive worker's timer all reach the
// same painter. Only the sampled deadline, not every visit to draw(), can
// turn otherwise unchanged managed HUD telemetry into redraw work.
fn passive_hud_sample(next: &mut Option<Instant>, now: Instant, active: bool, interval: Duration)
    -> (bool, Option<Duration>)
{
    if !active {
        *next = None;
        return (false, None);
    }
    let due = next.is_none_or(|at| now >= at);
    if due {
        // Do not replay missed sample intervals when the layer was occluded.
        *next = now.checked_add(interval);
    }
    (due, next.map(|at| at.saturating_duration_since(now)))
}

// Coalesced sample intent bound to one managed key/output/level/wake/frame
// epoch. A sample that falls due while no Wayland buffer slot is free is
// observed once when its qualified HUD paint actually runs on Ready, never
// replaying missed cycles or measuring wall-clock wait, rebuilds, or toasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManagedHudSampleEpoch {
    key: ManagedHudTarget,
    output: u64,
    level: PerfOverlayLevel,
    wake: u64,
    frame_epoch: u64,
}

#[derive(Default)]
struct ManagedHudSampleState {
    cadence: PassiveHudCadence,
    next: Option<Instant>,
    pending: Option<ManagedHudSampleEpoch>,
    frame_epoch: u64,
}

impl ManagedHudSampleState {
    fn interval(&self) -> Duration {
        self.cadence.interval()
    }

    fn epoch(
        &self,
        managed: Option<(ManagedHudTarget, PerfOverlayLevel)>,
        output: Option<u64>,
        wake: u64,
    ) -> Option<ManagedHudSampleEpoch> {
        let (key, level) = managed?;
        let output = output.filter(|&generation| generation != 0 && generation == key.output_generation())?;
        level.is_visible().then_some(ManagedHudSampleEpoch {
            key,
            output,
            level,
            wake,
            frame_epoch: self.frame_epoch,
        })
    }

    fn clear_pending(&mut self) {
        self.pending = None;
    }

    fn retire_epoch(&mut self) {
        self.cadence = PassiveHudCadence::default();
        self.next = None;
        self.pending = None;
        self.frame_epoch = self.frame_epoch.wrapping_add(1);
    }

    fn poll(
        &mut self,
        epoch: Option<ManagedHudSampleEpoch>,
        now: Instant,
        probing: bool,
    ) -> (bool, Option<Duration>) {
        if self.pending != epoch {
            self.pending = None;
        }
        let active = epoch.is_some() || probing;
        let interval = if epoch.is_some() { self.interval() } else { PASSIVE_HUD_SAMPLE };
        let (due, delay) = passive_hud_sample(&mut self.next, now, active, interval);
        let sample_due = due && epoch.is_some();
        if sample_due {
            self.pending = epoch;
        }
        (sample_due, delay)
    }

    fn paint_sample_armed(&self, epoch: Option<ManagedHudSampleEpoch>) -> bool {
        epoch.is_some() && self.pending == epoch
    }

    fn consume_and_observe(
        &mut self,
        epoch: Option<ManagedHudSampleEpoch>,
        now: Instant,
        paint_cost: Duration,
        qualified: bool,
    ) -> bool {
        if !qualified || !self.paint_sample_armed(epoch) {
            return false;
        }
        self.pending = None;
        let prior = self.interval();
        self.cadence.observe(paint_cost);
        let interval = self.interval();
        if interval != prior {
            self.next = now.checked_add(interval);
            true
        } else {
            false
        }
    }

    fn delay_from(&self, now: Instant) -> Option<Duration> {
        self.next.map(|at| at.saturating_duration_since(now))
    }
}

#[test]
fn w40_passive_hud_ready_wakes_do_not_drive_a_render_loop() {
    let now = Instant::now();
    let mut next = None;
    assert_eq!(passive_hud_sample(&mut next, now, false, PASSIVE_HUD_SAMPLE), (false, None));
    assert_eq!(passive_hud_sample(&mut next, now, true, PASSIVE_HUD_SAMPLE), (true, Some(PASSIVE_HUD_SAMPLE)));
    for ms in [0, 3, 8, 16, 48, 120, 249] {
        let elapsed = Duration::from_millis(ms);
        assert_eq!(passive_hud_sample(&mut next, now + elapsed, true, PASSIVE_HUD_SAMPLE),
            (false, Some(PASSIVE_HUD_SAMPLE - elapsed)));
    }
    let late = now + Duration::from_secs(2);
    assert_eq!(passive_hud_sample(&mut next, late, true, PASSIVE_HUD_SAMPLE), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert_eq!(passive_hud_sample(&mut next, late, true, PASSIVE_HUD_SAMPLE), (false, Some(PASSIVE_HUD_SAMPLE)));
    assert_eq!(passive_hud_sample(&mut next, late, false, PASSIVE_HUD_SAMPLE), (false, None));
    assert_eq!(passive_hud_sample(&mut next, late, true, PASSIVE_HUD_SAMPLE), (true, Some(PASSIVE_HUD_SAMPLE)));

    // Waiting for Ready with a coalesced sample never schedules a zero-delay
    // wake, and repeated Ready wakes after consumption do not re-arm samples.
    let key = ManagedHudTarget::Steam(ManagedGameHudKey {
        app_id: 553420, launch_revision: 1, output_generation: 11,
    });
    let mut sample = ManagedHudSampleState::default();
    let mut armed = None;
    let probe_epoch = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 7);
    assert_eq!(sample.poll(None, now, true), (false, Some(PASSIVE_HUD_SAMPLE)));
    assert!(!sample.paint_sample_armed(None));
    assert!(!sample.paint_sample_armed(probe_epoch));
    sample.retire_epoch();
    let epoch = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 7);
    assert_eq!(sample.poll(epoch, now, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert_eq!(next_layer_wake(&mut armed, now, Some(PASSIVE_HUD_SAMPLE)), Some(now + PASSIVE_HUD_SAMPLE));
    assert!(!sample.consume_and_observe(epoch, now, Duration::from_millis(4), true));
    assert!(!sample.paint_sample_armed(epoch));

    let due = now + PASSIVE_HUD_SAMPLE;
    assert_eq!(sample.poll(epoch, due, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert_eq!(next_layer_wake(&mut armed, due, Some(PASSIVE_HUD_SAMPLE)), Some(due + PASSIVE_HUD_SAMPLE));
    // No slot yet: intermediate ticks keep the single coalesced intent without zero-delay wakes.
    for ms in [3, 16, 24] {
        let tick = due + Duration::from_millis(ms);
        let expected_delay = PASSIVE_HUD_SAMPLE - Duration::from_millis(ms);
        assert_eq!(sample.poll(epoch, tick, false), (false, Some(expected_delay)));
        assert_eq!(next_layer_wake(&mut armed, tick, Some(expected_delay)), None);
        assert!(sample.paint_sample_armed(epoch));
    }
    let ready = due + Duration::from_millis(25);
    assert_eq!(sample.poll(epoch, ready, false), (false, Some(Duration::from_millis(225))));
    assert_eq!(next_layer_wake(&mut armed, ready, Some(Duration::from_millis(225))), None);
    assert!(!sample.consume_and_observe(epoch, ready, Duration::from_millis(4), true));
    assert!(!sample.paint_sample_armed(epoch));
    for ms in [26, 40, 120, 249] {
        let tick = due + Duration::from_millis(ms);
        assert_eq!(sample.poll(epoch, tick, false), (false, Some(PASSIVE_HUD_SAMPLE - Duration::from_millis(ms))));
        assert!(!sample.paint_sample_armed(epoch));
    }
}

#[test]
fn w52_managed_hud_adaptive_deadline_ignores_old_wake_and_resets_target() {
    let start = Instant::now();
    let mut cadence = PassiveHudCadence::default();
    let mut next = None;
    assert!(passive_hud_sample(&mut next, start, true, cadence.interval()).0);
    cadence.observe(Duration::from_millis(20));
    next = start.checked_add(cadence.interval());
    let old_wake = start + PASSIVE_HUD_SAMPLE;
    assert_eq!(passive_hud_sample(&mut next, old_wake, true, cadence.interval()),
        (false, Some(PASSIVE_HUD_SAMPLE)));
    let due = start + Duration::from_millis(500);
    assert!(passive_hud_sample(&mut next, due, true, cadence.interval()).0);
    cadence.observe(Duration::from_millis(4));
    let due = due + cadence.interval();
    assert!(passive_hud_sample(&mut next, due, true, cadence.interval()).0);
    cadence.observe(Duration::from_millis(4));
    next = due.checked_add(cadence.interval());
    assert_eq!(passive_hud_sample(&mut next, due, true, cadence.interval()),
        (false, Some(PASSIVE_HUD_SAMPLE)));
    // Different game/output/level starts at once, never with the old deadline.
    cadence = PassiveHudCadence::default();
    next = None;
    assert!(passive_hud_sample(&mut next, due, true, cadence.interval()).0);

    // Late-buffer backoff moves the deadline from the actual paint, ignores
    // the stale 250ms wake, arms an earlier recovery wake, and clears pending
    // sample intent when target, level, output, Configure, or wake changes.
    let key = ManagedHudTarget::Steam(ManagedGameHudKey {
        app_id: 553420, launch_revision: 1, output_generation: 11,
    });
    let mut sample = ManagedHudSampleState::default();
    let mut armed = None;
    let mut wake_stamp = None;
    assert!(!passive_hud_wake_changed(&mut wake_stamp, true, 7));
    let epoch = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 7);
    assert!(sample.poll(epoch, start, false).0);
    assert!(!sample.consume_and_observe(epoch, start, Duration::from_millis(4), true));
    let due250 = start + PASSIVE_HUD_SAMPLE;
    assert_eq!(sample.poll(epoch, due250, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    let old_armed = due250 + PASSIVE_HUD_SAMPLE;
    assert_eq!(next_layer_wake(&mut armed, due250, Some(PASSIVE_HUD_SAMPLE)), Some(old_armed));
    let ready275 = due250 + Duration::from_millis(25);
    assert_eq!(sample.poll(epoch, ready275, false), (false, Some(Duration::from_millis(225))));
    assert!(sample.consume_and_observe(epoch, ready275, Duration::from_millis(20), true));
    assert_eq!(sample.interval(), Duration::from_millis(500));
    assert_eq!(sample.delay_from(ready275), Some(Duration::from_millis(500)));
    assert_eq!(next_layer_wake(&mut armed, ready275, sample.delay_from(ready275)), None);
    // Stale 500ms wake does not trigger a draw or arm a pending sample.
    assert_eq!(sample.poll(epoch, old_armed, false), (false, Some(Duration::from_millis(275))));
    assert!(!sample.paint_sample_armed(epoch));
    assert_eq!(next_layer_wake(&mut armed, old_armed, Some(Duration::from_millis(275))),
        Some(ready275 + Duration::from_millis(500)));

    // Two qualified <=8ms draws recover to 250ms and immediately arm the earlier wake.
    let rec1 = ready275 + Duration::from_millis(500);
    assert_eq!(sample.poll(epoch, rec1, false), (true, Some(Duration::from_millis(500))));
    assert_eq!(next_layer_wake(&mut armed, rec1, Some(Duration::from_millis(500))),
        Some(rec1 + Duration::from_millis(500)));
    assert!(!sample.consume_and_observe(epoch, rec1, Duration::from_millis(4), true));
    let rec2 = rec1 + Duration::from_millis(500);
    assert_eq!(sample.poll(epoch, rec2, false), (true, Some(Duration::from_millis(500))));
    assert_eq!(next_layer_wake(&mut armed, rec2, Some(Duration::from_millis(500))),
        Some(rec2 + Duration::from_millis(500)));
    assert!(sample.consume_and_observe(epoch, rec2, Duration::from_millis(4), true));
    assert_eq!(sample.interval(), PASSIVE_HUD_SAMPLE);
    assert_eq!(next_layer_wake(&mut armed, rec2, sample.delay_from(rec2)),
        Some(rec2 + PASSIVE_HUD_SAMPLE));

    // Pending sample cannot survive wake/target retirement or match an old epoch.
    let pending_due = rec2 + PASSIVE_HUD_SAMPLE;
    assert_eq!(sample.poll(epoch, pending_due, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert!(sample.paint_sample_armed(epoch));
    assert!(passive_hud_wake_changed(&mut wake_stamp, true, 8));
    let mut seq = Some(33);
    let mut ack = Some(32_u64);
    retire_managed_frame_epoch(&mut sample, &mut seq, &mut ack);
    assert_eq!(seq, None);
    assert_eq!(ack, None);
    assert!(!sample.paint_sample_armed(epoch));
    assert!(!sample.consume_and_observe(epoch, pending_due, Duration::from_millis(20), true));
    let next_epoch = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 8);
    assert_ne!(next_epoch, epoch);
    assert_eq!(sample.poll(next_epoch, pending_due, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert_eq!(sample.interval(), PASSIVE_HUD_SAMPLE);
}

#[test]
fn m29ye_late_buffer_consumes_one_cadence_sample() {
    let start = Instant::now();
    let key = ManagedHudTarget::Steam(ManagedGameHudKey {
        app_id: 553420, launch_revision: 1, output_generation: 11,
    });
    let mut sample = ManagedHudSampleState::default();
    let mut armed = None;
    let mut wake_stamp = None;

    assert!(!passive_hud_wake_changed(&mut wake_stamp, true, 7));
    let epoch = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 7);
    assert!(epoch.is_some());

    // Initial L4 passive draw at t=0ms succeeds cheaply (4ms) and consumes slot.
    assert_eq!(sample.poll(epoch, start, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert_eq!(next_layer_wake(&mut armed, start, Some(PASSIVE_HUD_SAMPLE)), Some(start + PASSIVE_HUD_SAMPLE));
    assert!(sample.paint_sample_armed(epoch));
    assert!(!sample.consume_and_observe(epoch, start, Duration::from_millis(4), true));
    assert!(!sample.paint_sample_armed(epoch));
    assert_eq!(sample.interval(), PASSIVE_HUD_SAMPLE);

    // t=250ms: due while no buffer slot is free -> coalesces one pending sample,
    // advances next to 500ms without a zero-delay wake, and waits for Ready.
    let t250 = start + Duration::from_millis(250);
    assert_eq!(sample.poll(epoch, t250, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert_eq!(next_layer_wake(&mut armed, t250, Some(PASSIVE_HUD_SAMPLE)),
        Some(start + Duration::from_millis(500)));
    assert!(sample.paint_sample_armed(epoch));
    // Short jitter before Ready keeps one pending sample and never arms a 0ms wake.
    let t260 = start + Duration::from_millis(260);
    assert_eq!(sample.poll(epoch, t260, false), (false, Some(Duration::from_millis(240))));
    assert_eq!(next_layer_wake(&mut armed, t260, Some(Duration::from_millis(240))), None);
    assert!(sample.paint_sample_armed(epoch));

    // t=275ms: Ready opens the slot. sample_due is false, yet the coalesced
    // epoch intent is consumed once at the qualified draw; synthetic 18ms CPU
    // paint cost (not the 25ms wall-clock wait) backs off to 500ms.
    let t275 = start + Duration::from_millis(275);
    assert_eq!(sample.poll(epoch, t275, false), (false, Some(Duration::from_millis(225))));
    assert_eq!(next_layer_wake(&mut armed, t275, Some(Duration::from_millis(225))), None);
    assert!(sample.paint_sample_armed(epoch));
    assert!(sample.consume_and_observe(epoch, t275, Duration::from_millis(18), true));
    assert_eq!(sample.interval(), Duration::from_millis(500));
    assert!(!sample.paint_sample_armed(epoch));
    assert_eq!(sample.delay_from(t275), Some(Duration::from_millis(500)));

    // Repeated Ready, short jitter, and notification-triggered redraws must not
    // re-count or falsely recover the backed-off 500ms interval.
    for ms in [276, 285, 310, 500] {
        let tick = start + Duration::from_millis(ms);
        let expected_delay = Duration::from_millis(775 - ms);
        assert_eq!(sample.poll(epoch, tick, false), (false, Some(expected_delay)));
        assert!(!sample.paint_sample_armed(epoch));
        assert!(!sample.consume_and_observe(epoch, tick, Duration::from_millis(2), true));
        assert_eq!(sample.interval(), Duration::from_millis(500));
    }

    // Two qualified <=8ms draws recover from 500ms back to 250ms; an empty/unqualified
    // draw (e.g. notification-only layout) or repeated Ready in between never counts.
    let t775 = start + Duration::from_millis(775);
    assert_eq!(sample.poll(epoch, t775, false), (true, Some(Duration::from_millis(500))));
    assert_eq!(next_layer_wake(&mut armed, t775, Some(Duration::from_millis(500))),
        Some(start + Duration::from_millis(1275)));
    let t790 = start + Duration::from_millis(790);
    assert_eq!(sample.poll(epoch, t790, false), (false, Some(Duration::from_millis(485))));
    // Unqualified draw (managed_draw == None) does not observe or consume.
    assert!(!sample.consume_and_observe(epoch, t790, Duration::from_millis(1), false));
    assert!(sample.paint_sample_armed(epoch));
    assert_eq!(sample.interval(), Duration::from_millis(500));
    // 1st qualified <=8ms draw at t=800ms.
    let t800 = start + Duration::from_millis(800);
    assert_eq!(sample.poll(epoch, t800, false), (false, Some(Duration::from_millis(475))));
    assert!(!sample.consume_and_observe(epoch, t800, Duration::from_millis(8), true));
    assert!(!sample.paint_sample_armed(epoch));
    assert_eq!(sample.interval(), Duration::from_millis(500));
    // Repeated Ready / short jitter after the 1st cheap sample cannot count as the 2nd.
    for ms in [805, 820, 900] {
        let tick = start + Duration::from_millis(ms);
        assert_eq!(sample.poll(epoch, tick, false), (false, Some(Duration::from_millis(1275 - ms))));
        assert!(!sample.consume_and_observe(epoch, tick, Duration::from_millis(2), true));
        assert_eq!(sample.interval(), Duration::from_millis(500));
    }

    // Multiple missed cycles while !slot coalesce into one sample, never replaying.
    let t1275 = start + Duration::from_millis(1275);
    assert_eq!(sample.poll(epoch, t1275, false), (true, Some(Duration::from_millis(500))));
    let t1775 = start + Duration::from_millis(1775);
    assert_eq!(sample.poll(epoch, t1775, false), (true, Some(Duration::from_millis(500))));
    assert_eq!(next_layer_wake(&mut armed, t1775, Some(Duration::from_millis(500))),
        Some(start + Duration::from_millis(2275)));
    // 2nd qualified <=8ms draw on late Ready at t=1800ms restores 250ms and arms earlier wake.
    let t1800 = start + Duration::from_millis(1800);
    assert_eq!(sample.poll(epoch, t1800, false), (false, Some(Duration::from_millis(475))));
    assert!(sample.consume_and_observe(epoch, t1800, Duration::from_millis(6), true));
    assert_eq!(sample.interval(), PASSIVE_HUD_SAMPLE);
    assert!(!sample.paint_sample_armed(epoch));
    assert_eq!(next_layer_wake(&mut armed, t1800, sample.delay_from(t1800)),
        Some(t1800 + PASSIVE_HUD_SAMPLE));
    // Subsequent Ready does not replay missed 1275ms/1775ms cycles.
    let t1810 = start + Duration::from_millis(1810);
    assert_eq!(sample.poll(epoch, t1810, false), (false, Some(Duration::from_millis(240))));
    assert!(!sample.paint_sample_armed(epoch));

    // Wall-clock delay waiting for Ready (40ms) is never treated as paint cost.
    let t2050 = start + Duration::from_millis(2050);
    assert_eq!(sample.poll(epoch, t2050, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    let t2090 = start + Duration::from_millis(2090);
    assert_eq!(sample.poll(epoch, t2090, false), (false, Some(Duration::from_millis(210))));
    assert!(!sample.consume_and_observe(epoch, t2090, Duration::from_millis(5), true));
    assert_eq!(sample.interval(), PASSIVE_HUD_SAMPLE);

    // Same key with new native-root resource retires pending sample and backoff.
    let t2300 = start + Duration::from_millis(2300);
    assert_eq!(sample.poll(epoch, t2300, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert!(sample.consume_and_observe(epoch, t2300, Duration::from_millis(18), true));
    assert_eq!(sample.interval(), Duration::from_millis(500));
    let t2800 = start + Duration::from_millis(2800);
    assert_eq!(sample.poll(epoch, t2800, false), (true, Some(Duration::from_millis(500))));
    assert!(sample.paint_sample_armed(epoch));
    let mut pending_seq = Some(41);
    let mut ack = Some(40_u64);
    retire_managed_frame_epoch(&mut sample, &mut pending_seq, &mut ack);
    assert_eq!(ack, None);
    assert!(!take_active_managed_hud_sequence(&mut pending_seq, 41));
    assert_eq!(sample.interval(), PASSIVE_HUD_SAMPLE);
    assert!(!sample.paint_sample_armed(epoch));
    assert!(!sample.consume_and_observe(epoch, t2800, Duration::from_millis(18), true));
    let replaced_resource = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 7);
    assert_ne!(replaced_resource, epoch);
    assert_eq!(sample.poll(replaced_resource, t2800, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    assert!(sample.consume_and_observe(replaced_resource, t2800, Duration::from_millis(18), true));
    assert_eq!(sample.interval(), Duration::from_millis(500));

    // Wake change clears pending sample and resets cadence at the same instant.
    let t3300 = start + Duration::from_millis(3300);
    assert_eq!(sample.poll(replaced_resource, t3300, false), (true, Some(Duration::from_millis(500))));
    assert!(sample.paint_sample_armed(replaced_resource));
    assert!(passive_hud_wake_changed(&mut wake_stamp, true, 8));
    pending_seq = Some(42);
    ack = Some(41);
    retire_managed_frame_epoch(&mut sample, &mut pending_seq, &mut ack);
    assert_eq!(ack, None);
    assert!(!take_active_managed_hud_sequence(&mut pending_seq, 42));
    assert_eq!(sample.interval(), PASSIVE_HUD_SAMPLE);
    assert!(!sample.paint_sample_armed(replaced_resource));
    let woken = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 8);
    assert_eq!(sample.poll(woken, t3300, false), (true, Some(PASSIVE_HUD_SAMPLE)));

    // Configure / Off / revocation / level replacement clear pending intent
    // and never treat a layer rebuild (epoch == None) as a HUD sample.
    sample.clear_pending();
    assert!(!sample.paint_sample_armed(woken));
    assert_eq!(sample.poll(None, t3300, false), (false, None));
    assert!(!sample.consume_and_observe(None, t3300, Duration::from_millis(25), true));
    assert_eq!(sample.epoch(Some((key, PerfOverlayLevel::Off)), Some(11), 8), None);
    assert_eq!(sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(12), 8), None);
    assert_eq!(sample.poll(woken, t3300, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    let level3 = sample.epoch(Some((key, PerfOverlayLevel::DetailVertical)), Some(11), 8);
    assert!(!sample.paint_sample_armed(level3));
    assert!(!sample.consume_and_observe(level3, t3300, Duration::from_millis(18), true));
    assert_eq!(sample.interval(), PASSIVE_HUD_SAMPLE);
}

fn overlay_hud_theme(base: &ui::Theme, skin: super::steam_skin_switch::ActiveSkin) -> ui::Theme {
    super::steam_skin_switch::resolved_frame_theme(base, skin)
}

#[test]
fn hud_host_arms_only_real_deadlines_and_recovers_after_repeated_keys() {
    let now = Instant::now();
    let mut armed = None;
    let t = Duration::from_secs(1);
    assert_eq!(next_layer_wake(&mut armed, now, Some(t)), Some(now + t));
    assert_eq!(next_layer_wake(&mut armed, now, Some(t)), None);
    assert_eq!(next_layer_wake(&mut armed, now, Some(t * 2)), None);
    assert_eq!(next_layer_wake(&mut armed, now + t, Some(t)), Some(now + t * 2));
    assert_eq!(next_layer_wake(&mut armed, now + t * 2, None), None);
}

#[test]
fn hud_on_both_layers_uses_active_frame_palette() {
    use super::steam_skin_switch::{ActiveSkin, resolved_frame_theme};
    let base = ui::Theme::daylight();
    for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
        let got = overlay_hud_theme(&base, skin);
        let expected = resolved_frame_theme(&base, skin);
        assert_eq!((got.raised, got.text, got.border, got.accent),
                   (expected.raised, expected.text, expected.border, expected.accent));
    }
}

/// Lightweight non-interactive (`KeyboardInteractivity::None`) `odin_layer`
/// surface for rendering in-game toast banners when `app.overlay.ingame` is
/// absent (e.g. OpenGL/SDL/Wayland games or failed `vk_overlay` attach).
struct ToastOverlay {
    host: Host,
    ctx: Context,
    size: Option<[u32; 2]>,
    input_epoch:u64,
    slot: bool,
    closing: bool,
    dirty: bool,
    configure_deadline: Instant,
    next_wake: Option<Instant>,
    managed_sample: ManagedHudSampleState,
    managed_wake: Option<u64>,
    game_series: game_scaling::HudSeriesCursor,
    last_ppp: Option<u32>,
    last_hud_text_factor: Option<u32>,
    last_notice_scale_pct: Option<u8>,
    last_managed_steam_hud_appearance: Option<super::perf_hud_layout::HudAppearance>,
    last_signature: NativeToastSignature,
    last_critical: Option<u8>,
    managed_output: Option<u64>,
    birth_owner: (u64, u64, Option<u32>, u64),
    // Unlike a numeric account/game tuple, this retires queued toast pixels
    // even on same-account reauthentication.
    birth_login: u64,
    managed_ack: Option<odin_layer::ManagedHudDraw>,
    managed_last: Option<(ManagedHudTarget, super::perf_hud_layout::PerfOverlayLevel)>,
    shortcut_visit: Option<ShortcutHudVisit>,
    managed_pending_sequence: Option<u64>,
    // Sticky for this host: a queued or displayed Steam HUD needs actual
    // surface retirement before a hook may take ownership.
    steam_hud_submitted: bool,
    last_corner: Option<super::system::notif_rules::ToastCorner>,
    hud_timer: super::level_hud::LayerHudTimer,
    damage: damage::Damage,
}

// The proof is issued by the same actual passive layer worker. The atomic
// token is cancel-only: coverage and scope loss revoke it synchronously,
// including before any worker request, rendering, or delayed feedback.
struct ShortcutHudVisit {
    lease: ShortcutRunLease,
    live: Arc<AtomicBool>,
    pending: Option<(u64, Instant)>,
    last_probe: Option<Instant>,
    last_completed: Option<u64>,
    proof: Option<(ManagedShortcutHudKey, Instant)>,
}
impl ShortcutHudVisit {
    fn new(lease: ShortcutRunLease) -> Self {
        Self { lease, live: Arc::new(AtomicBool::new(true)), pending: None, last_probe: None, last_completed: None, proof: None }
    }
    fn key(&self, output: Option<u64>) -> Option<(ManagedShortcutHudKey, Instant)> {
        let (key, at) = self.proof?;
        (self.live.load(Ordering::Acquire) && at.elapsed() <= Duration::from_millis(600)
            && output == Some(key.output_generation) && key.matches_lease(&self.lease)).then_some((key, at))
    }
    fn tick(&mut self, host: &mut Host, output: Option<u64>) -> bool {
        if !self.live.load(Ordering::Acquire) || !self.lease.is_live() { return false; }
        let now = Instant::now();
        if let Some((_, at)) = self.pending {
            if now.saturating_duration_since(at) <= Duration::from_millis(450) { return true; }
            self.pending = None;
            self.proof = None;
        }
        if output.is_none() || self.last_probe.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(200)) {
            return true;
        }
        let request = next_managed_draw_sequence();
        if !host.probe_shortcut_hud(request, self.lease.clone(), self.live.clone()) { return false; }
        self.last_probe = Some(now);
        self.pending = Some((request, now));
        true
    }
    fn observe(&mut self, request: u64, key: Option<ManagedShortcutHudKey>, output: Option<u64>) {
        // A compositor output/lease revocation may arrive after the
        // original successful observation. Match its exact request too.
        if key.is_none() && self.last_completed == Some(request) { self.proof = None; }
        let Some((expected, since)) = self.pending else { return; };
        if expected != request { return; }
        self.pending = None;
        self.last_completed = Some(request);
        if since.elapsed() > Duration::from_millis(450) || !self.live.load(Ordering::Acquire) {
            self.proof = None;
            return;
        }
        self.proof = key.filter(|k| output == Some(k.output_generation) && k.matches_lease(&self.lease))
            .map(|k| (k, since));
    }
    fn revoke(&mut self) {
        self.live.store(false, Ordering::Release);
        self.pending = None;
        self.proof = None;
    }
}
impl Drop for ShortcutHudVisit { fn drop(&mut self) { self.revoke(); } }

fn managed_target_level(overlay: &crate::overlay::Overlay, key: ManagedHudTarget) -> Option<PerfOverlayLevel> {
    match key {
        ManagedHudTarget::Steam(key) => overlay.managed_game_hud_layer(key),
        ManagedHudTarget::Shortcut(key) => overlay.managed_shortcut_hud_layer(key),
    }
}

// An empty, successfully submitted frame can retire a presentation without
// ending a still-authorized visit. A failed wake/series proof or a changed
// owner, level, or output is not an ordinary geometry miss.
fn current_managed_empty_frame(
    managed: Option<(ManagedHudTarget, PerfOverlayLevel)>,
    output: Option<u64>,
    painted: bool,
    invalidated: bool,
    selected: impl FnOnce(ManagedHudTarget) -> Option<PerfOverlayLevel>,
) -> Option<(ManagedHudTarget, PerfOverlayLevel)> {
    if painted || invalidated { return None; }
    let (key, level) = managed?;
    (output == Some(key.output_generation()) && selected(key) == Some(level)).then_some((key, level))
}

fn managed_shortcut_output_for_publication(
    output: Option<u64>,
    running: (u64, u64, Option<u32>, u64),
    live: (u64, u64, Option<u32>, u64),
    birth: (u64, u64, Option<u32>, u64),
    shortcut_live: bool,
) -> Option<u64> {
    // W33's separate Shortcut route never owns a Steam game. Share W22's
    // complete same-pass owner/worker-birth check before pairing output.
    if running.2.is_some() { return None; }
    managed_hud_output_for_publication(output, running, live, birth, shortcut_live)
}

impl Drop for ToastOverlay {
    fn drop(&mut self) {
        self.host.close();
    }
}

// The private output may have received a newer generation in this pass,
// but it cannot be exported by a worker born to another game/login.
fn managed_hud_owner_current(
    running: (u64, u64, Option<u32>, u64),
    live: (u64, u64, Option<u32>, u64),
    birth: (u64, u64, Option<u32>, u64),
) -> bool {
    live == running && birth == running
}

#[cfg(test)]
#[test]
fn w33_managed_hud_publication_requires_same_pass_owner_and_worker_birth() {
    let running = (7, 9, Some(42), 11);
    assert!(managed_hud_owner_current(running, running, running));
    for changed in [(8,9,Some(42),11),(7,10,Some(42),11),(7,9,Some(43),11),
        (7,9,None,11),(7,9,Some(42),12)] {
        assert!(!managed_hud_owner_current(running, changed, running));
        assert!(!managed_hud_owner_current(running, running, changed));
        assert!(!managed_hud_owner_current(running, changed, changed));
    }
}

fn managed_hud_output_for_publication(
    output: Option<u64>,
    running: (u64, u64, Option<u32>, u64),
    live: (u64, u64, Option<u32>, u64),
    birth: (u64, u64, Option<u32>, u64),
    foreground_live: bool,
) -> Option<u64> {
    output.filter(|_| foreground_live && managed_hud_owner_current(running, live, birth))
}

#[cfg(test)]
#[test]
fn w35_hook_first_needs_output_and_waits_for_native_retirement() {
    // Pure synthetic events, not a compositor or frame proof.
    let hook = ManagedSteamHudOutput::Hook {
        connection: 3, output: 11, resource: 5, peer: 13, birth: 17,
    };
    assert_eq!(hook_hud_output(true, false, None), None);
    assert_eq!(hook_hud_output(false, false, Some(hook)), None);
    assert_eq!(hook_hud_output(true, true, Some(hook)), None);
    assert_eq!(hook_hud_output(true, false, Some(hook)), Some(hook));
    let native = ManagedSteamHudOutput::Native(11);
    assert_eq!(hook.generation(), native.generation());
    assert_ne!(hook, native);
    assert_eq!(hook.path(), crate::overlay::ManagedGameHudPath::Hook);
    assert_eq!(native.path(), crate::overlay::ManagedGameHudPath::NativeLayer);
    assert_eq!(hook_hud_output(true, false, Some(native)), None);
    let invalid = ManagedSteamHudOutput::Hook {
        connection: 3, output: 0, resource: 5, peer: 13, birth: 17,
    };
    assert_eq!(hook_hud_output(true, false, Some(invalid)), None);
    // First hook with no layer, native handoff, cover/loss and return. A
    // retired draw sequence cannot acknowledge a new native visit even when
    // the two output-generation domains happen to share the same number.
    let mut pending = Some(21);
    assert_eq!(hook_hud_output(true, true, Some(hook)), None);
    assert!(!take_active_managed_hud_sequence(&mut pending, 20));
    pending = None;
    assert!(!take_active_managed_hud_sequence(&mut pending, 21));
    assert_eq!(hook_hud_output(true, false, Some(hook)), Some(hook));
    assert_eq!(hook_hud_output(false, false, Some(hook)), None);
    pending = Some(22);
    assert!(!take_active_managed_hud_sequence(&mut pending, 21));
    assert!(take_active_managed_hud_sequence(&mut pending, 22));
    for changed in [
        ManagedSteamHudOutput::Hook { connection: 4, output: 11, resource: 5, peer: 13, birth: 17 },
        ManagedSteamHudOutput::Hook { connection: 3, output: 12, resource: 5, peer: 13, birth: 17 },
        ManagedSteamHudOutput::Hook { connection: 3, output: 11, resource: 6, peer: 13, birth: 17 },
        ManagedSteamHudOutput::Hook { connection: 3, output: 11, resource: 5, peer: 13, birth: 18 },
    ] {
        assert_ne!(hook, changed);
    }
}

#[cfg(test)]
#[test]
fn w33_w22_managed_hud_publication_pairs_current_output_with_live_foreground() {
    let running = (7, 9, Some(42), 11);
    let changed = (7, 9, Some(42), 12);
    let publish = |output, live, birth, foreground| {
        managed_hud_output_for_publication(output, running, live, birth, foreground)
    };
    assert_eq!(publish(Some(8), running, running, true), Some(8));
    assert_eq!(publish(None, running, running, true), None);
    assert_eq!(publish(Some(8), running, running, false), None);
    assert_eq!(publish(Some(8), changed, running, true), None);
    assert_eq!(publish(Some(8), running, changed, true), None);
}

#[cfg(test)]
#[test]
fn m7_w33_shortcut_publication_requires_current_owner_birth_and_live_output() {
    let running = (7, 9, None, 11);
    let publish = |output, live, birth, shortcut_live| {
        managed_shortcut_output_for_publication(output, running, live, birth, shortcut_live)
    };
    assert_eq!(publish(Some(8), running, running, true), Some(8));
    assert_eq!(publish(Some(9), running, running, true), Some(9));
    assert_eq!(publish(None, running, running, true), None);
    assert_eq!(publish(Some(8), running, running, false), None);
    for changed in [(8,9,None,11),(7,10,None,11),(7,9,None,12),(7,9,Some(42),11)] {
        assert_eq!(publish(Some(8), changed, running, true), None);
        assert_eq!(publish(Some(8), running, changed, true), None);
        assert_eq!(publish(Some(8), changed, changed, true), None);
    }
    let steam = (7, 9, Some(42), 11);
    assert_eq!(managed_shortcut_output_for_publication(Some(8), steam, steam, steam, true), None);
    assert_eq!(managed_hud_output_for_publication(Some(8), steam, steam, steam, true), Some(8));
}

fn next_managed_draw_sequence()->u64 {
    static NEXT:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_update(Ordering::AcqRel,Ordering::Acquire,|v|v.checked_add(1)).unwrap_or(0)
}

fn take_active_managed_hud_sequence(pending: &mut Option<u64>, presented: u64) -> bool {
    if presented == 0 || *pending != Some(presented) {
        return false;
    }
    *pending = None;
    true
}

// A passive HUD presentation and sample deadline belong to the wake that
// armed them, independent of whether this level can observe an L4 frame series.
fn passive_hud_wake_changed(stamp: &mut Option<u64>, active: bool, wake: u64) -> bool {
    let previous = std::mem::replace(stamp, active.then_some(wake));
    active && previous.is_some_and(|old| old != wake)
}

// A changed native-root readback has a different presentation epoch even
// if the app/output/level key is the same. Retire only that local frame
// witness and sampling budget, not the HUD/Hook selection.
fn retire_managed_frame_epoch<T>(
    sample: &mut ManagedHudSampleState,
    pending: &mut Option<u64>,
    ack: &mut Option<T>,
) {
    sample.retire_epoch();
    *pending = None;
    *ack = None;
}

#[test]
fn w52_m24i_same_output_new_resource_retires_frame_ack_and_cadence() {
    let now = Instant::now();
    let key = ManagedHudTarget::Steam(ManagedGameHudKey {
        app_id: 7, launch_revision: 19, output_generation: 11,
    });
    let mut sample = ManagedHudSampleState::default();
    let old_epoch = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 7);
    assert!(sample.poll(old_epoch, now, false).0);
    assert!(sample.consume_and_observe(old_epoch, now, Duration::from_millis(20), true));
    let mut pending = Some(21);
    let mut ack = Some(20_u64);
    retire_managed_frame_epoch(&mut sample, &mut pending, &mut ack);
    assert_eq!(ack, None);
    assert!(!take_active_managed_hud_sequence(&mut pending, 21));
    assert!(!sample.paint_sample_armed(old_epoch));
    let new_epoch = sample.epoch(Some((key, PerfOverlayLevel::FullVertical)), Some(11), 7);
    assert_ne!(new_epoch, old_epoch);
    assert_eq!(sample.poll(new_epoch, now, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    pending = Some(22);
    assert!(!take_active_managed_hud_sequence(&mut pending, 21));
    assert!(take_active_managed_hud_sequence(&mut pending, 22));
}

#[test]
fn m26o_passive_hud_wake_retires_all_levels_without_replaying_history() {
    let now = Instant::now();
    let key = ManagedHudTarget::Steam(ManagedGameHudKey {
        app_id: 7, launch_revision: 19, output_generation: 11,
    });
    for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
        let mut wake = None;
        let mut sample = ManagedHudSampleState::default();
        assert!(!passive_hud_wake_changed(&mut wake, true, 7));
        let epoch7 = sample.epoch(Some((key, level)), Some(11), 7);
        assert!(sample.poll(epoch7, now, false).0);
        assert!(sample.consume_and_observe(epoch7, now, Duration::from_millis(16), true));
        let mut pending = Some(91);
        let mut ack = Some(90_u64);
        assert!(!passive_hud_wake_changed(&mut wake, true, 7));
        assert!(passive_hud_wake_changed(&mut wake, true, 8), "{level:?}, same monotonic instant");
        retire_managed_frame_epoch(&mut sample, &mut pending, &mut ack);
        assert_eq!(ack, None);
        assert!(!take_active_managed_hud_sequence(&mut pending, 91));
        assert!(!sample.paint_sample_armed(epoch7));
        let epoch8 = sample.epoch(Some((key, level)), Some(11), 8);
        assert_eq!(sample.poll(epoch8, now, false), (true, Some(PASSIVE_HUD_SAMPLE)));
        assert_eq!(sample.poll(epoch8, now, false), (false, Some(PASSIVE_HUD_SAMPLE)));
        assert!(!passive_hud_wake_changed(&mut wake, false, 8));
        assert_eq!(sample.poll(None, now, false), (false, None));
        let old_deadline = now + Duration::from_millis(500);
        assert!(!passive_hud_wake_changed(&mut wake, false, 9));
        assert_eq!(sample.poll(None, old_deadline, false), (false, None));
        assert!(!passive_hud_wake_changed(&mut wake, true, 9));
        let epoch9 = sample.epoch(Some((key, level)), Some(11), 9);
        assert_eq!(sample.poll(epoch9, old_deadline, false), (true, Some(PASSIVE_HUD_SAMPLE)));
    }
}

#[test]
fn m28o_empty_native_hud_frame_preserves_only_current_visit_deadline() {
    let key = ManagedHudTarget::Steam(ManagedGameHudKey {
        app_id: 7, launch_revision: 19, output_generation: 11,
    });
    let level = PerfOverlayLevel::FullVertical;
    let current = Some((key, level));
    let now = Instant::now();
    let mut deadline = None;
    assert!(passive_hud_sample(&mut deadline, now, true, PASSIVE_HUD_SAMPLE).0);
    for (output, painted, invalidated, live, expected) in [
        (Some(11), false, false, Some(level), current),
        (None, false, false, Some(level), None),
        (Some(12), false, false, Some(level), None),
        (Some(11), true, false, Some(level), None),
        (Some(11), false, true, Some(level), None),
        (Some(11), false, false, None, None),
        (Some(11), false, false, Some(PerfOverlayLevel::HorizontalBar), None),
    ] {
        assert_eq!(current_managed_empty_frame(current, output, painted, invalidated, |seen| {
            assert_eq!(seen, key);
            live
        }), expected);
    }
    // Resizes and ordinary empty clears retain a real monotonic deadline;
    // a ready callback cannot immediately turn this miss into a new sample.
    assert_eq!(passive_hud_sample(&mut deadline, now + Duration::from_millis(25), true, PASSIVE_HUD_SAMPLE),
        (false, Some(Duration::from_millis(225))));
}

#[test]
fn managed_hud_presentation_requires_a_matching_active_submission_once() {
    let mut pending = None;
    assert!(!take_active_managed_hud_sequence(&mut pending, 10));
    pending = Some(11);
    assert!(!take_active_managed_hud_sequence(&mut pending, 0));
    assert!(!take_active_managed_hud_sequence(&mut pending, 10));
    assert_eq!(pending, Some(11));
    assert!(take_active_managed_hud_sequence(&mut pending, 11));
    assert!(!take_active_managed_hud_sequence(&mut pending, 11));
    pending = Some(12);
    assert!(!take_active_managed_hud_sequence(&mut pending, 11));
    assert!(take_active_managed_hud_sequence(&mut pending, 12));
}

impl ToastOverlay {
    fn open(
        main: &Context,
        app: &SteamApp,
        playing: Playback,
        allow_scanout_bypass: bool,
        has_passive_feedback: bool,
        notice_now: f64,
        shortcut: Option<ShortcutRunLease>,
    ) -> std::io::Result<Self> {
        if playing == Playback::Idle || (!has_passive_feedback && !can_open_toast_overlay(playing, &app.toasts, notice_now)) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "toast overlay requires active game and visible notifications",
            ));
        }
        let host = if allow_scanout_bypass {
            Host::open_passive_feedback(main.clone(), false)?
        } else {
            Host::open_passive(main.clone(), false)?
        };
        let ctx = Context::default();
        let t = &app.prefs.theme;
        ui::install_fonts_for_theme(&ctx, false, t.weight_preset, None);
        t.apply(&ctx);
        ctx.set_pixels_per_point(layer_pixels_per_point(main));
        let birth_owner = (app.state.steam_id, app.state.launch_epoch, app.state.playing, app.state.playing_revision);
        Ok(Self::from_host(host, ctx, birth_owner, app.qam_identity_epochs().0, shortcut))
    }

    fn from_host(
        host: Host, ctx: Context, birth_owner: (u64, u64, Option<u32>, u64),
        birth_login: u64, shortcut: Option<ShortcutRunLease>,
    ) -> Self {
        let opened = Instant::now();
        Self {
            host,
            ctx,
            size: None,
            input_epoch:0,
            slot: false,
            closing: false,
            dirty: true,
            configure_deadline: opened + Duration::from_secs(4),
            next_wake: None,
            managed_sample: ManagedHudSampleState::default(),
            managed_wake: None,
            game_series: Default::default(),
            last_ppp: None,
            last_hud_text_factor: None,
            last_notice_scale_pct: None,
            last_managed_steam_hud_appearance: None,
            last_signature: Vec::new(),
            last_critical: None,
            managed_output: None,
            birth_owner,
            birth_login,
            managed_ack: None,
            managed_last: None,
            shortcut_visit: shortcut.map(ShortcutHudVisit::new),
            managed_pending_sequence: None,
            steam_hud_submitted: false,
            hud_timer: Default::default(),
            last_corner: None,
            damage: damage::Damage::default(),
        }
    }

    fn close(&mut self) {
        if !self.closing {
            self.closing = true;
            self.dirty = false;
            if let Some(visit) = self.shortcut_visit.as_mut() { visit.revoke(); }
            self.managed_sample.clear_pending();
            self.managed_ack = None;
            self.managed_pending_sequence = None;
            self.damage.reset();
            // Send Hide before closing wake so any queued Work::Render is
            // aborted without committing a buffer (W15.04).
            let _ = self.host.hide();
            self.host.close();
        }
    }

    fn retire_managed_hud(&mut self, main: &Context, overlay: &mut crate::overlay::Overlay, revoke_binding: bool) {
        if self.managed_last.take().is_some() || revoke_binding {
            self.managed_sample.retire_epoch();
            self.managed_wake = None;
            clear_steam_hud_binding(overlay, main);
            overlay.sync_managed_shortcut_hud(main, None, None, false);
        }
        self.managed_sample.clear_pending();
        self.managed_ack = None;
        self.managed_pending_sequence = None;
    }

    fn receive(&mut self, binding_reset: &mut bool) -> bool {
        loop {
            match self.host.events.try_recv() {
                Ok(Message::Closed | Message::Hidden) | Err(mpsc::TryRecvError::Disconnected) => {
                    return false;
                }
                Err(mpsc::TryRecvError::Empty) => return true,
                Ok(Message::Configure(size,epoch)) => {
                    *binding_reset |= self.managed_output.is_some();
                    self.input_epoch = epoch;
                    self.managed_sample.clear_pending();
                    self.managed_ack = None;
                    self.managed_pending_sequence = None;
                    self.managed_output = None;
                    if let Some(visit) = self.shortcut_visit.as_mut() { visit.proof = None; }
                    self.size = Some(size);
                    self.damage.reset();
                    self.dirty = true;
                }
                Ok(Message::Redraw) => {
                    self.managed_sample.clear_pending();
                    self.managed_ack = None;
                    self.managed_pending_sequence = None;
                    self.damage.retry_rejected(&mut self.slot, &mut self.dirty);
                }
                Ok(Message::Ready) => {
                    self.slot = true;
                }
                Ok(Message::ManagedOutput { generation, selected }) => {
                    let next = (selected && generation != 0).then_some(generation);
                    if self.managed_output != next {
                        *binding_reset |= self.managed_output.is_some();
                        self.managed_sample.clear_pending();
                        self.managed_ack = None;
                        self.managed_pending_sequence = None;
                        self.dirty = true;
                        self.damage.reset();
                    }
                    self.managed_output = next;
                    if let Some(visit) = self.shortcut_visit.as_mut() {
                        if visit.proof.is_some_and(|(key, _)| Some(key.output_generation) != next) {
                            visit.proof = None;
                        }
                    }
                }
                Ok(Message::ShortcutHudObserved { request, key }) => {
                    if let Some(visit) = self.shortcut_visit.as_mut() {
                        visit.observe(request, key, self.managed_output);
                    }
                }
                Ok(Message::ManagedHudPresented(draw)) => {
                    if !self.closing
                        && self.managed_output == Some(draw.key.output_generation())
                        && self.managed_last == Some((draw.key, draw.level))
                        && take_active_managed_hud_sequence(&mut self.managed_pending_sequence, draw.sequence)
                    {
                        self.managed_ack = Some(draw);
                    }
                }
                Ok(Message::Input(_) | Message::InputStamped(..) | Message::MediaKey(..) | Message::KeyboardFocus(_) | Message::Text(_)
                    | Message::FloatingPlacement { .. } | Message::NotInserted | Message::CommitSent) => {}
            }
        }
    }

    fn draw(&mut self, main: &Context, app: &mut SteamApp, hud: &super::level_hud::LevelHud,
        steam: bool, hud_text_factor: f32, notice_scale_pct: u8, reduced: bool, show_hud: bool, show_battery: bool,
        notice_now: f64, managed_key: Option<ManagedHudTarget>, battery: Option<f32>, managed_probe: bool,
        scaler: &game_scaling::Controller, steam_foreground: Option<game_scaling::Scope>) -> bool {
        let mut binding_reset = false;
        if !self.receive(&mut binding_reset) {
            self.retire_managed_hud(main, &mut app.overlay, managed_key.is_some());
            return false;
        }
        if self.closing {
            self.retire_managed_hud(main, &mut app.overlay, managed_key.is_some());
            return true;
        }
        if let Some(visit) = self.shortcut_visit.as_mut() {
            if !visit.tick(&mut self.host, self.managed_output) {
                self.retire_managed_hud(main, &mut app.overlay, true);
                self.close();
                return false;
            }
        }
        let live_owner = (app.state.steam_id, app.state.launch_epoch, app.state.playing, app.state.playing_revision);
        let managed_key = managed_key.filter(|key| self.birth_owner == live_owner && match *key {
            ManagedHudTarget::Steam(key) => live_owner.2 == Some(key.app_id) && self.shortcut_visit.is_none(),
            ManagedHudTarget::Shortcut(key) => live_owner.2.is_none() && live_owner.0 == key.owner && live_owner.1 == key.launch_epoch
                && self.shortcut_visit.as_ref().and_then(|v| v.key(self.managed_output)).is_some_and(|(k, _)| k == key),
        });
        let lost_binding = binding_reset
            || managed_key.is_some_and(|key| self.managed_output != Some(key.output_generation()));
        if lost_binding || (self.managed_last.is_some() && managed_key.is_none()) {
            // An unrelated passive feedback worker must not revoke a Hook
            // scope merely because its own surface/output changed. If the old
            // managed layer painted beside a live toast or warning, remove
            // those old HUD pixels even when the periodic sampler is inactive.
            if self.managed_last.is_some() {
                self.dirty = true;
                self.damage.reset();
            }
            self.retire_managed_hud(main, &mut app.overlay, lost_binding && managed_key.is_some());
        }
        let managed = managed_key.filter(|key| self.managed_output == Some(key.output_generation()))
            .and_then(|key| managed_target_level(&app.overlay, key).map(|level| (key, level)));
        let wake = crate::odin_resume::recovery::global_wake_epoch();
        let woke = passive_hud_wake_changed(&mut self.managed_wake, managed.is_some(), wake);
        if self.managed_last != managed || binding_reset || woke {
            self.game_series.clear();
            retire_managed_frame_epoch(&mut self.managed_sample,
                &mut self.managed_pending_sequence, &mut self.managed_ack);
            self.managed_last = managed;
            if woke && let Some((ManagedHudTarget::Steam(key), level)) = managed {
                app.overlay.retire_managed_game_hud_layer_presented(key, level);
            }
            self.dirty = true;
            self.damage.reset();
        }
        // Not a sampler: this only admits the existing broker for a live bare
        // Steam layer at L4. Hook, QAM, shortcut and probe paths confer no grant.
        let series_visit = match managed {
            Some((ManagedHudTarget::Steam(key), PerfOverlayLevel::FullVertical))
                if live_owner.2 == Some(key.app_id) && live_owner.3 == key.launch_revision =>
                    steam_foreground.map(|scope| (scope, key.output_generation)),
            _ => None,
        };
        let (armed, changed) = scaler.sync_hud_series(&mut self.game_series, series_visit, wake);
        if changed {
            // The native L4 resource/peer/wake may rotate while the visible
            // app/output/level key stays identical. Do not publish an ack
            // drained earlier in this draw from the retired foreground.
            retire_managed_frame_epoch(&mut self.managed_sample,
                &mut self.managed_pending_sequence, &mut self.managed_ack);
            if let Some((ManagedHudTarget::Steam(key),level))=managed {
                app.overlay.retire_managed_game_hud_layer_presented(key,level);
            }
            self.dirty = true;
            self.damage.reset();
        }
        if armed {
            crate::odin_sway::feedback::schedule_display_feedback(main, wake);
        }
        if let Some(draw) = self.managed_ack.take()
            && managed == Some((draw.key, draw.level))
            && crate::odin_resume::recovery::global_wake_epoch() == wake
        {
            match draw.key {
                ManagedHudTarget::Steam(key) => app.overlay.note_managed_game_hud_layer_presented(key, draw.level, draw.sequence),
                ManagedHudTarget::Shortcut(key) => app.overlay.note_managed_shortcut_hud_layer_presented(key, draw.level, draw.sequence),
            }
        }
        let now_instant = Instant::now();
        let root_now = main.input(|i| i.time);
        let main_now = notice_now;
        let critical = show_battery.then(|| app.native_critical_battery_remaining()).flatten();
        let suppressed = direct_scanout_toast_suppressed();
        let toasts: Vec<_> = if app.overlay.ingame.is_none() { visible_notices(&app.toasts, main_now, suppressed).collect() } else { Vec::new() };
        let hide_chat = app.prefs.hide_chat_previews;
        let corner = super::system::notif_rules::live_policy().corner;
        let sig = native_notice_signature(&toasts, hide_chat, steam, reduced);
        self.dirty |= self.last_signature != sig || self.last_corner != Some(corner) || self.last_critical != critical;
        self.last_signature = sig;
        self.last_corner = Some(corner);
        self.last_critical = critical;
        let has_renderable = !toasts.is_empty();
        // A settled toast has no animation-driven frames. Remeasure and paint
        // immediately when the committed text scale changes, without retiming it.
        self.dirty |= has_renderable && self.last_notice_scale_pct != Some(notice_scale_pct);
        let hud_now = hud.presentation_time(root_now);
        let hud_active = show_hud && hud.alive(hud_now);
        let (hud_changed, hud_delay) = self.hud_timer.poll(hud, hud_now, hud_active, reduced, steam);
        self.dirty |= hud_changed;
        let probing = managed_probe && (now_instant < self.configure_deadline
            || (binding_reset && self.managed_output.is_some()));
        if managed_probe && managed.is_none() && !probing && !has_renderable && !hud_active && critical.is_none() {
            self.close();
            return false;
        }
        if managed.is_none() && !probing && !hud_active && critical.is_none() && (!has_renderable || app.overlay.ingame.is_some()) {
            self.close();
            return true;
        }
        // The launcher's ROOT can be occluded: let the already-active worker
        // wake logic at the next fade/expiry, without forcing a surface swap.
        let sample_epoch = self.managed_sample.epoch(managed, self.managed_output, wake);
        let (sample_due, managed_delay) = self.managed_sample.poll(sample_epoch, now_instant, probing);
        // A transparent probe still wakes logic for its proof/deadline; only
        // live HUD samples need new meshes. Configure/output/retry stay dirty.
        self.dirty |= sample_due;
        let delay = [
            native_notice_wait(&toasts, steam, reduced, self.slot && self.size.is_some()),
            hud_delay,
            critical.map(|_| Duration::from_secs(1)),
            managed_delay,
        ].into_iter().flatten().min();
        if let Some(at) = next_layer_wake(&mut self.next_wake, now_instant, delay) {
            if !self.host.wake_at(at) {
                self.retire_managed_hud(main, &mut app.overlay, managed_key.is_some());
                self.close();
                return true;
            }
        }
        let Some([w, h]) = self.size else {
            if now_instant >= self.configure_deadline {
                self.retire_managed_hud(main, &mut app.overlay, managed_key.is_some());
                self.close();
            }
            return true;
        };
        let target_ppp = layer_pixels_per_point(main);
        let text_factor = if steam && (hud_active || managed.is_some()) { hud_text_factor } else { 1.0 };
        let managed_appearance = match managed {
            Some((ManagedHudTarget::Steam(_), level)) => {
                Some(crate::overlay::managed_hud_appearance(level, app.prefs.fps_counter, app.prefs.fps_high_contrast))
            }
            _ => None,
        };
        // A presentation change needs a new frame, not a new lease or sample epoch.
        self.dirty |= self.last_ppp != Some(target_ppp.to_bits())
            || self.last_hud_text_factor != Some(text_factor.to_bits())
            || self.last_managed_steam_hud_appearance != managed_appearance;
        if !self.slot || !self.dirty {
            return true;
        }
        self.dirty = false;
        self.last_ppp = Some(target_ppp.to_bits());
        self.last_hud_text_factor = Some(text_factor.to_bits());
        self.last_notice_scale_pct = Some(notice_scale_pct);
        self.last_managed_steam_hud_appearance = managed_appearance;
        self.ctx.set_pixels_per_point(target_ppp);
        let screen = Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(w as f32 / target_ppp, h as f32 / target_ppp),
        );
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(main_now),
            focused: false,
            events: Vec::new(),
            max_texture_side: Some(8192),
            ..Default::default()
        };
        let vp = raw.viewports.entry(ViewportId::ROOT).or_default();
        vp.native_pixels_per_point = Some(target_ppp);
        vp.monitor_size = Some(screen.size());
        vp.focused = Some(false);
        let t = &app.prefs.theme;
        let mut managed_draw=None;
        let mut managed_painted = false;
        let paint_started = self.managed_sample.paint_sample_armed(sample_epoch).then(Instant::now);
        let mut out = self.ctx.run_ui(raw, |ui| {
            super::publish_passive_hud_text_factor(ui.ctx(), text_factor);
            let critical_rect = critical.and_then(|secs| SteamApp::paint_critical_battery_banner(ui.ctx(), t, secs, false).1);
            let occupied = hud.publish_exclusion(ui.ctx(), hud_now, !hud_active, steam);
            managed_draw = None;
            managed_painted = false;
            if let Some((key, level)) = managed {
                // Mesh creation only proposes a draw. Only a matching actual
                // Presented event can reach note_managed_game_hud_layer_presented.
                // The output/generation gate above and each painter's current
                // lease/visibility check must both succeed before this cache read.
                let temperatures = |at, visible| crate::bigpicture::system::SystemStatus::cached_host_temperatures(at, visible);
                let painted = super::perf_hud_layout::with_native_passive_hud_paint(
                    ui, critical_rect, occupied, || match key {
                        ManagedHudTarget::Steam(key) => {
                            // Recheck the same current root immediately at the
                            // actual draw (not on surface configure/ack).
                            let history = series_visit.and_then(|(scope, layer)| {
                                scaler.hud_series_for_paint(&mut self.game_series, scope, layer, wake)
                            });
                            app.overlay.paint_managed_game_hud_layer(key, ui.ctx(), &app._rt,
                                battery, temperatures, history.as_ref(), managed_appearance.unwrap_or_default())
                        },
                        ManagedHudTarget::Shortcut(key) => app.overlay.paint_managed_shortcut_hud_layer(
                            key, ui.ctx(), battery, temperatures),
                    },
                );
                managed_painted = painted;
                managed_draw = painted.then(|| odin_layer::ManagedHudDraw { key, level, sequence: next_managed_draw_sequence() })
                    .filter(|draw| draw.sequence != 0);
            }
            if app.overlay.ingame.is_none() {
                let _ = paint_native_notice_stack(
                    ui, screen, &app.toasts, main_now, suppressed, t, hide_chat, 0.0,
                    corner, occupied, critical_rect, steam, reduced, notice_scale_pct,
                );
            }
            if hud_active {
                use super::steam_skin_switch::ActiveSkin;
                let skin = if steam { ActiveSkin::SteamGameMode } else { ActiveSkin::AuroraDefault };
                hud.paint_frame(ui.ctx(), &overlay_hud_theme(t, skin), hud_now, reduced, false, steam);
            }
        });
        // The native proof or wake can change while constructing the HUD.
        // That frame cannot become a current-root presentation receipt. Keep
        // the layer selection and the sticky Steam submission witness for
        // safe Hook handoff until the next authorized draw.
        let series_invalidated = self.game_series.paint_epoch_invalidated();
        let wake_invalidated = managed.is_some() && crate::odin_resume::recovery::global_wake_epoch() != wake;
        let retired_series_draw = (series_invalidated && managed_draw.is_some())
            || (wake_invalidated && managed_draw.as_ref()
                .is_some_and(|draw| matches!(draw.key, ManagedHudTarget::Steam(_))));
        if series_invalidated || wake_invalidated {
            retire_managed_frame_epoch(&mut self.managed_sample,
                &mut self.managed_pending_sequence, &mut self.managed_ack);
            if let Some((ManagedHudTarget::Steam(key),level))=managed {
                app.overlay.retire_managed_game_hud_layer_presented(key,level);
            }
            managed_draw=None;
            self.dirty=true;
            self.damage.reset();
        }
        let ppp = out.pixels_per_point;
        let primitives = self.ctx.tessellate(std::mem::take(&mut out.shapes), ppp);
        let prepared = self.damage.prepare_sized(primitives, ppp, [w, h], &out.textures_delta, None, true);
        if let Some(started) = paint_started
            && self.managed_sample.consume_and_observe(
                sample_epoch,
                now_instant,
                started.elapsed(),
                managed_draw.is_some(),
            )
        {
            // If recovering, arm the earlier deadline immediately. A
            // previously armed early wake during backoff is harmless.
            let after_paint = Instant::now();
            let delay = self.managed_sample.delay_from(after_paint);
            if let Some(at) = next_layer_wake(&mut self.next_wake, after_paint, delay) {
                if !self.host.wake_at(at) {
                    // The final pass never reaches the worker. Unlike Drawer,
                    // Toast always closes and retains no warm painter/context pair.
                    self.damage.discard_unsubmitted_close(&mut out.textures_delta);
                    self.retire_managed_hud(main, &mut app.overlay, managed_key.is_some());
                    self.close();
                    return true;
                }
            }
        }
        let Some(primitives) = prepared else {
            return true;
        };
        self.slot = false;
        let candidate_sequence = managed_draw.as_ref().map(|draw| draw.sequence);
        let steam_draw = retired_series_draw || managed_draw.as_ref().is_some_and(|draw|
            matches!(draw.key, ManagedHudTarget::Steam(_)));
        let submitted = self.host.submit(odin_layer::Frame {
            navigation: None,
            shortcut_battery: None,
            input_epoch: self.input_epoch,
            managed_hud: managed_draw,
            layout_size: [w, h],
            floating_placement: None,
            primitives,
            probe_label: None,
            ppp,
            textures: out.textures_delta,
        });
        if submitted {
            self.steam_hud_submitted |= steam_draw;
            self.managed_pending_sequence = candidate_sequence;
            if candidate_sequence.is_none() && !retired_series_draw {
                if let Some((key, level)) = current_managed_empty_frame(
                    managed, self.managed_output, managed_painted,
                    series_invalidated || wake_invalidated, |key| managed_target_level(&app.overlay, key),
                ) {
                    // The current output couldn't paint a complete reading.
                    // Withdraw only its old presented acknowledgement. Keep
                    // selection, generation and scheduled cadence so ROOT
                    // does not repeatedly rebind the same output after clear.
                    match key {
                        ManagedHudTarget::Steam(key) => app.overlay.retire_managed_game_hud_layer_presented(key, level),
                        ManagedHudTarget::Shortcut(key) => app.overlay.retire_managed_shortcut_hud_layer_presented(key, level),
                    }
                } else {
                    self.retire_managed_hud(main, &mut app.overlay, false);
                }
            }
        } else {
            self.retire_managed_hud(main, &mut app.overlay, managed_key.is_some());
            self.close();
        }
        true
    }
}

fn send_steamworks_text_reply(client: &client::Client, reply: game_keyboard::SteamworksTextReply) {
    client.send(client::Command::TextInputReply {
        key: reply.key,
        floating: reply.floating,
        submitted: reply.submitted,
        text: reply.text,
    });
}

fn flush_pending_text_replies(
    client: &client::Client,
    replies: &mut Vec<game_keyboard::SteamworksTextReply>,
) {
    for reply in replies.drain(..) {
        send_steamworks_text_reply(client, reply);
    }
}

fn publish_drawer_return(client: &client::Client, plan: Option<(u32, bool)>, focus_ticket: Option<u64>) {
    if let Some((app_id, refocus)) = plan {
        client.send(client::Command::OverlayActivated { app_id, active: false, user_initiated: true });
        if refocus {
            let _ = match focus_ticket {
                Some(ticket) => crate::odin_sway::text_target::restore_keyboard_focus_via_sway(Some(app_id), ticket),
                None => crate::odin_sway::text_target::restore_game_focus_via_sway(Some(app_id)),
            };
        }
    }
}

fn install_game_keyboard(root: &mut BigPicture, keyboard: Drawer) {
    if let Some(prev) = root.odin.drawer.replace(keyboard) {
        // A new worker replaces, rather than covers, the previous native
        // drawer. No intermediate deactivation/refocus while handing over.
        if prev.idle_close_deadline.is_none() {
            prev.release_root_focus(root);
        }
    }
    root.apply_focus_event(super::focus_arbitrator::FocusEvent::OpenOsk);
}

pub(crate) fn open_game_keyboard_for_request(
    app: &mut SteamApp,
    main: &Context,
    req: SteamworksTextInputRequest,
) -> bool {
    flush_pending_text_replies(&app.client, &mut app.bigpicture.odin.pending_text_replies);
    let app_id = req.app_id;
    tracing::debug!(
        app_id,
        pid = req.pid,
        request_id = req.request_id,
        floating = req.floating,
        "opening Steamworks game keyboard"
    );
    let bridge_owned = app.bigpicture.odin.controller.is_some();
    let epoch = Drawer::keyboard_epoch(app);
    if app.bigpicture.odin.drawer.as_ref().is_some_and(|prev| {
        prev.has_open_text_request(&req.key()) && prev.keyboard_owner == Some(epoch)
    }) {
        return true; // Retransmission of this exact callback is not a new field.
    }
    app.bigpicture.odin.clear_recovery();
    let replaced = app.bigpicture.odin.drawer.is_some();
    if let Some(prev) = &mut app.bigpicture.odin.drawer {
        // A new field supersedes the previous session. Never turn an old
        // locally queued confirmation into input for the new destination.
        if let Some(reply) = prev.close(None) {
            send_steamworks_text_reply(&app.client, reply);
        }
    }
    if replaced {
        // The old host's local ticket is revoked by close; also retire its
        // captured controller edges before ACQUIRE for the new editor. Reuse
        // the bridge's existing ordered RESYNC/INVALIDATED fence; no unpause.
        if !app.bigpicture.odin.paused && let Some(bridge) = &mut app.bigpicture.odin.controller {
            bridge.invalidate(false);
        }
        // The independent background queue admits only drawer chords. Those
        // already queued belong to the outgoing surface, not the new request.
        let _ = app.overlay.drain_sway_odin_presses();
    }
    match Drawer::open_steamworks_keyboard(main, app, req, bridge_owned) {
        Ok(mut drawer) => {
            drawer.bind_sound_owner(&app.bigpicture, app);
            if bridge_owned
                && let Some(bridge) = &mut app.bigpicture.odin.controller
            {
                bridge.acquire();
            }
            if let Some(tl) = &mut app.bigpicture.odin.toast_layer
                && !tl.closing
            {
                tl.close();
            }
            install_game_keyboard(&mut app.bigpicture, drawer);
            app.client.send(client::Command::OverlayActivated {
                app_id,
                active: true,
                user_initiated: false,
            });
            main.request_repaint_of(ViewportId::ROOT);
            true
        }
        Err(e) => {
            eprintln!("aurora-layer: steamworks keyboard failed to start: {e}");
            false
        }
    }
}

fn end_game_dismiss_logically(root: &mut BigPicture) -> Option<client::Command> {
    root.apply_focus_event(super::focus_arbitrator::FocusEvent::CloseNativeDrawer(ForegroundLayer::OnScreenKeyboard));
    let app_id = root.focus_arbitrator.active_game_for_focus_restore()?;
    Some(client::Command::OverlayActivated { app_id, active: false, user_initiated: false })
}

pub(crate) fn dismiss_game_keyboard_request(app: &mut SteamApp, key: &TextRequestKey) {
    let scope = if !app.bigpicture.odin.paused
        && app.bigpicture.focus_arbitrator.active_layer() == ForegroundLayer::OnScreenKeyboard
    {
        DismissFocusScope::current(app, app.bigpicture.playback).filter(|scope| scope.app_id == key.app_id)
    } else {
        None
    };
    let Some(drawer) = &mut app.bigpicture.odin.drawer else { return; };
    let retire_bridge = !drawer.closing && drawer.bridge_owned;
    let pending = scope.zip(drawer.text_focus_ticket()).map(|(scope, ticket)| PendingDismissFocus { scope, ticket });
    if !drawer.begin_game_dismiss(key, pending) { return; }
    if retire_bridge && let Some(bridge) = &mut app.bigpicture.odin.controller {
        bridge.notify(plumber::RETIRE);
    }
    if let Some(command) = end_game_dismiss_logically(&mut app.bigpicture) {
        app.client.send(command);
    }
}

// A keyboard binding is useful only for the mode already authorized by
// the recording manager. The worker stamps that publication, not whatever
// application happens to be in front when Odin drains the event.
fn armed_recording_key(app: &SteamApp) -> Option<(char, bool, u64)> {
    use super::input::menu_chords::Which;
    if app.demo || app.exiting || app.bigpicture.odin.paused || !app.bigpicture.active
        || app.resume.as_ref().is_some_and(|m| m.has_pending()) {
        return None;
    }
    let (publication, manual) = {
        let owner = super::replay_queue_owner().lock().ok()?;
        let publication = owner.guard_publication()?;
        let target = owner.target.as_ref()?;
        if app.state.launch_epoch != target.launch_epoch
            || app.qam_identity_epochs() != (target.login_generation, target.game_instance)
            || super::recording_identity(app) != Some(super::recording_scope_identity(&target.scope))
        {
            return None;
        }
        (publication, matches!(owner.intent, super::ReplayQueueIntent::Manual(_)))
    };
    let scope = crate::app::ScreenshotUiScope::current(&app.state)?;
    let view = app.prefs.menu_chord_view(Some(scope));
    if view.pending { return None; }
    let which = if manual { Which::Manual } else { Which::Recent };
    Some((view.pair.get(which)?.recording_symbol()?, manual, publication))
}

pub(crate) fn logic(app: &mut SteamApp, main: &Context) {
    // These paths can exit before a drawer is painted or a new frame is
    // observed. Cut the existing grant at the lifecycle edge, not on return.
    if !app.demo && (app.exiting || app.bigpicture.odin.paused
        || app.resume.as_ref().is_some_and(|m| m.has_pending()))
    {
        super::fence_recording_inactive(app);
    }
    let requested_recording_key = armed_recording_key(app);
    let (keyboard_clip, recording_key_failed) =
        app.overlay.recording_keys.update(requested_recording_key, &app._rt, main);
    // Resolve the real non-Steam launch independently from the Steam state.
    // No default AppId, input, recording, audio or stop target is inferred.
    let shortcut_lease = current_shortcut_hud_lease(app, main);
    let shortcut_profile = match app.bigpicture.playback {
        Playback::Shortcut { profile, .. } => profile,
        _ => None,
    };
    let shortcut_level = if let Some(lease) = shortcut_lease.as_ref() {
        app.bigpicture.odin.shortcut_hud_profile.level(&app._rt, main, lease, shortcut_profile)
    } else {
        app.bigpicture.odin.shortcut_hud_profile = Default::default();
        None
    };
    let shortcut_probe = shortcut_lease.is_some() && shortcut_level.is_some_and(|level| level.is_visible());
    let shortcut_live = || shortcut_probe && shortcut_lease.as_ref().is_some_and(ShortcutRunLease::is_live);
    let owner=app.state.steam_id;
    let login_epoch=app.state.launch_epoch;
    let playing_revision=app.state.playing_revision;
    let game=app.state.playing.filter(|id|*id!=0);
    // Keep the same actual owner/login/game/revision for both passive-layer
    // admission and publication after Receive() later in this logic pass.
    let running_owner=(owner,login_epoch,game,playing_revision);
    let running_login = app.qam_identity_epochs().0;
    let qam_active = app.bigpicture.active && !app.bigpicture.odin.paused
        && !app.resume.as_ref().is_some_and(|m| m.has_pending());
    let qam_window = quick_access::NativeQamWindowScope::current(main, app, qam_active);
    // Retire across account/window/resume changes even if no drawer is opened.
    quick_access::NativeQamWindowScope::retire(main, qam_window);
    let hud_session = qam_active.then(||
        quick_access::ManagedHudSession::current(app, app.bigpicture.playback)).flatten();
    app.bigpicture.managed_game_hud_profile.begin_pass(hud_session);
    let bare=!app.demo && !app.exiting && app.bigpicture.active && app.state.online()
        && owner!=0 && login_epoch!=0 && playing_revision!=0
        && game.is_some_and(|id|app.bigpicture.playback==Playback::Steam(id))
        && app.bigpicture.odin.drawer.is_none() && !app.bigpicture.odin.paused
        && !app.bigpicture.osk_open() && !app.bigpicture.pin_modal_open()
        && app.bigpicture.menu.is_none() && app.bigpicture.quick_access.is_none()
        && !app.recording_private_surface() && !app.overlay.recording_covers_game()
        && !main.input(|i|i.raw.focused)
        && !app.resume.as_ref().is_some_and(|m|m.has_pending());
    let owned=game.filter(|_|bare).map(|id|(owner,login_epoch,id,playing_revision));
    let hud_foreground = if let Some((owner,epoch,app_id,revision))=owned {
        // Single authenticated compositor observation for both consumers.
        // The HID lease still owns motion; this display proof grants none.
        let readback = crate::odin_sway::game_input::poll_readback(owner,epoch,app_id,revision,true);
        app.bigpicture.odin.gyro_observer=true;
        crate::ingame::wake(main,Duration::from_millis(25));
        readback.foreground
    } else {
        if std::mem::take(&mut app.bigpicture.odin.gyro_observer) {
            crate::odin_sway::game_input::revoke();
        }
        None
    };
    app.bigpicture.odin.cursor_sampler.sync(&app._rt, owned.zip(hud_foreground.as_ref())
        .filter(|_|odin_session_active()));
    let foreground_live = || owned.is_some_and(|scope|
        hud_foreground.as_ref().is_some_and(|proof| proof.matches(scope)));
    let hook_bound = owned.is_some_and(|(_, _, app_id, _)|
        app.overlay.ingame.as_ref().is_some_and(|session| session.is_active_for(Some(app_id))));
    {
    let bp = &mut app.bigpicture;
    if bp.odin.managed_hud_owner!=owned {
        bp.odin.managed_hud_owner=owned;
        bp.odin.managed_probe_failed=false;
        bp.odin.managed_hud_context=None;
        clear_steam_hud_binding(&mut app.overlay, main);
    }
    if bp.odin.managed_hook_bound != hook_bound {
        bp.odin.managed_hook_bound = hook_bound;
        bp.odin.managed_probe_failed = false;
    }
    // Close the old native HUD before a hook starts painting. A feedback-only
    // host has no competing HUD, so do not churn it on hook attachment.
    if let Some(layer)=bp.odin.toast_layer.as_mut() {
        let same_shortcut = match (&layer.shortcut_visit, shortcut_lease.as_ref().filter(|_| shortcut_probe)) {
            (None, None) => true,
            (Some(visit), Some(lease)) => same_shortcut_lease(&visit.lease, lease),
            _ => false,
        };
        if layer.birth_owner!=running_owner || layer.birth_login != running_login || !same_shortcut
            || (hook_bound && layer.steam_hud_submitted) {layer.close();}
    }
    let live_owner = (app.state.steam_id, app.state.launch_epoch, app.state.playing, app.state.playing_revision);
    bp.odin.managed_shortcut_context = bp.odin.toast_layer.as_ref().filter(|tl| !tl.closing)
        .and_then(|tl| {
            let output = managed_shortcut_output_for_publication(
                tl.managed_output, running_owner, live_owner, tl.birth_owner, shortcut_live(),
            )?;
            let visit = tl.shortcut_visit.as_ref()?;
            let (key, at) = visit.key(Some(output))?;
            shortcut_lease.as_ref().is_some_and(|lease| key.matches_lease(lease)).then(|| (key, visit.lease.clone(), at))
        });
    }
    app.overlay.sync_managed_shortcut_hud(main, app.bigpicture.odin.managed_shortcut_hud_context(),
        shortcut_level, shortcut_live());
    // This only proposes an owner/launch. The private scaler must prove live
    // native foreground/target independently of gyro and passive HUD output.
    // A visible QAM is not itself an input grant or a bare-game requirement.
    // It supplies intent while the scaler server independently rechecks the
    // actual game foreground at observe, request, and geometry commit.
    let scaling_candidate = odin_session_active() && !app.demo && !app.exiting
        && app.bigpicture.active && app.state.online() && !app.bigpicture.odin.paused
        && !app.bigpicture.osk_open() && !app.bigpicture.pin_modal_open()
        && !app.recording_private_surface() && !app.overlay.recording_covers_game()
        && !app.resume.as_ref().is_some_and(|m| m.has_pending())
        && app.bigpicture.odin.drawer.as_ref().is_none_or(|d| d.editor.is_none()
            && !d.sheet.osk_open() && !d.sheet.pin_modal_open());
    let scaling_game = game.filter(|id| scaling_candidate && app.bigpicture.playback == Playback::Steam(*id))
        .map(|id| (owner, login_epoch, id, playing_revision));
    app.bigpicture.odin.sync_managed_game_scaling(main, &app._rt, scaling_game);
    if scaling_game.is_some() {
        crate::ingame::wake(main, Duration::from_millis(25));
    }
    // A bound hook must not depend on ever mapping the toast surface.
    // Get the current sealed game-output observation from the already-running
    // native readback, even when its scaling Apply result is absent. The
    // passive native layer still uses its own compositor-entered output.
    let foreground_for_probe = foreground_live() && odin_session_active();
    let requested_hud_level=owned.filter(|_|foreground_for_probe)
        .and_then(|(_,_,id,_)|app.bigpicture.managed_game_hud_profile.level(&app._rt,main,id));
    let visible = requested_hud_level.is_some_and(|level| level.is_visible());
    let next_output = owned.filter(|_| foreground_for_probe && visible).and_then(|scope| {
        let odin = &app.bigpicture.odin;
        let retiring = odin.toast_layer.as_ref().is_some_and(|tl| tl.steam_hud_submitted);
        if hook_bound {
            hook_hud_output(hook_bound, retiring, odin.live_hook_hud_output(scope))
        } else if app.overlay.ingame.is_none() {
            odin.toast_layer.as_ref().filter(|tl| !tl.closing && tl.birth_owner == running_owner)
                .and_then(|tl| tl.managed_output.filter(|g| *g != 0))
                .map(ManagedSteamHudOutput::Native)
        } else {
            None
        }
    });
    let changed = app.bigpicture.odin.replace_managed_hud_context(next_output.zip(hud_foreground.clone()));
    if changed {
        clear_steam_hud_binding(&mut app.overlay, main);
    }
    let observed = app.bigpicture.odin.managed_game_hud_context();
    // Explicit route is a grant, not a prediction of whichever renderer
    // happens to attach later in this root tick. Never resurrect a previous
    // native key on a newly bound hook, or vice versa.
    let path = observed.filter(|(_, permit)| *permit)
        .and_then(|_| app.bigpicture.odin.managed_hud_context.as_ref())
        .map(|(output, _)| output.path());
    app.overlay.set_managed_game_hud_path(main, path);
    let foreground = owned.zip(observed).map(|((_,_,id,revision),(output,_))|(id,revision,output));
    super::sync_managed_game_hud(app, main, foreground, observed.is_some_and(|(_,permit)|permit));
    if !foreground_for_probe || requested_hud_level.is_some_and(|level| !level.is_visible()) || hook_bound {
        app.bigpicture.odin.managed_probe_failed=false;
    }
    // Only native drawing needs a bounded transparent map. The hook uses no
    // extra scene/layer/buffer and never fabricates a passive generation.
    let managed_probe=(visible && app.overlay.ingame.is_none()
        && !app.bigpicture.odin.managed_probe_failed) || shortcut_probe;
    let bp = &mut app.bigpicture;
    if bp.odin.handoff_login.observe(&app.state) {
        // Drop input collected while the old login still owned the view.
        bp.handoff_tap = None;
        bp.queued.clear();
        bp.modal_keys.clear();
        bp.pointer_hint = None;
    }
    if !bp.odin.managed_entry_checked {
        // A new managed process must not claim the controller on a stale
        // Plasma receipt. The wrapper owns cleanup; never unlink its markers.
        if !app.demo && crate::odin_session::is_drm_session()
            && std::env::var_os("AURORA_SESSION_HANDOFF").is_some()
            && super::system::power::managed_desktop_switch_target().is_none()
        { return; }
        bp.odin.managed_entry_checked = true;
    }
    app.bigpicture.sync_input_tuning(
        app.prefs.bigpicture_swap_ab,
        app.prefs.bigpicture_repeat,
        app.prefs.bigpicture_stick,
    );
    let playing = app.bigpicture.playback;
    let active = app.bigpicture.active && !app.demo && !app.exiting;
    let has_sway = app.overlay.has_sway_odin_presses();
    let has_replay = keyboard_clip.is_some() || !app.bigpicture.odin.replay_queue.is_empty()
        || !app.bigpicture.odin.screenshot_queue.is_empty();
    let odin_session = odin_session_active();
    let probe = app.bigpicture.odin.test.is_some() && app.demo;
    let main_now = main.input(|i| i.time);
    // One clock belongs to this active Odin session, not to the current
    // drawer or passive surface. Reopening cannot restart a notice.
    let notice_now = if active && playing != Playback::Idle && odin_session && !probe {
        let at = Instant::now();
        app.bigpicture.odin.notice_clock.get_or_insert_with(|| NoticeClock {
            root: if main_now.is_finite() { main_now } else { 0.0 }, sampled: at,
        }).sample(main_now, at)
    } else {
        app.bigpicture.odin.notice_clock = None;
        main_now
    };
    if main.viewport_id() == ViewportId::ROOT {
        // Reuse the sealed foreground observation already made for this exact
        // owner/launch. This does not grant input or change scanout policy.
        let notice_owner = owned.filter(|_| odin_session && !probe);
        let foreground = hud_foreground.as_ref().filter(|proof|
            notice_owner.is_some_and(|key| proof.matches(key))).cloned();
        app.observe_controller_native_route(notice_owner, foreground, notice_now);
    }
    if notice_now.is_finite() {
        if app.bigpicture.is_steam_skin() { crate::shell::coalesce_feedback(&mut app.toasts, notice_now); }
        else { app.toasts.retain(|t| t.until.is_finite() && t.until > notice_now); }
    }
    let toast_suppressed_for_scanout = direct_scanout_toast_suppressed();
    let early_recording_feedback = recording_feedback_target(app, main_now);
    let (has_toasts, has_feedback_toasts) = standalone_toast_candidates(
        &app.toasts, notice_now, &app.state, early_recording_feedback.as_ref(),
        app.bigpicture.manual_transition_toast.as_ref());
    let game_levels = active && playing != Playback::Idle && odin_session && !probe && !app.bigpicture.odin.paused;
    if game_levels {
        main.request_repaint_after_for(Duration::from_secs(4), ViewportId::ROOT);
        let bp = &mut app.bigpicture;
        let qam = bp.odin.drawer.as_ref().is_some_and(|d| d.sheet.quick_access.is_some());
        let now = bp.level_hud.presentation_time(main_now);
        if bp.level_hud.needs_audio_refresh(now) {
            bp.sys_status = bp.system.snapshot(true, Some(main));
            bp.level_hud.observe(&bp.sys_status, now, qam);
        }
    }
    let managed_key = owned.and_then(|(_, _, app_id, launch_revision)| app.bigpicture.odin
        .managed_game_hud_context().filter(|(_, permitted)| *permitted)
        .map(|(output_generation, _)| ManagedHudTarget::Steam(ManagedGameHudKey { app_id, launch_revision, output_generation })))
        .or_else(|| app.bigpicture.odin.managed_shortcut_hud_context().filter(|_| shortcut_live()).map(ManagedHudTarget::Shortcut));
    let managed_key = managed_key.filter(|_| game_levels && app.overlay.ingame.is_none());
    let managed_probe = managed_probe && game_levels;
    let has_managed_hud = managed_key.is_some_and(|key| managed_target_level(&app.overlay, key).is_some());
    let has_ingame_hud = managed_probe || has_managed_hud
        || (game_levels && app.bigpicture.level_hud.alive(app.bigpicture.level_hud.presentation_time(main_now)));
    let has_ingame_battery = game_levels && app.native_critical_battery_remaining().is_some();
    let has_ingame_toasts = should_show_ingame_toast_layer(
        active,
        playing,
        app.bigpicture.odin.paused,
        probe,
        app.overlay.ingame.is_some(),
        has_toasts,
        has_feedback_toasts,
        odin_session,
        toast_suppressed_for_scanout,
    );
    let current_owner = Drawer::keyboard_epoch(app);
    let mut state = &mut app.bigpicture.odin;
    let now = Instant::now();
    if playing == Playback::Idle || (!active && !probe) {
        state.clear_recovery();
    } else {
        if state.failed_draft.as_ref().is_some_and(|d| !d.live(current_owner, now)) {
            state.failed_draft = None;
        }
        if let Some(drawer) = &mut state.drawer
            && drawer.pending_commit_draft.as_ref().is_some_and(|d| !d.live(current_owner, now)) {
            drawer.pending_commit_draft = None;
        }
    }
    let target = if state.enabled && active { playing } else { Playback::Idle };
    let can_open_overlay = probe
        || target != Playback::Idle
        || (active && playing != Playback::Idle && odin_session);
    // Revoke input and the layer before any early return or drawer.draw().
    if state.sync_drawer_lifetime(playing, can_open_overlay) && let Some(bridge) = &mut state.controller {
        bridge.notify(plumber::RETIRE);
    }
    flush_pending_text_replies(&app.client, &mut state.pending_text_replies);
    let mut failed = false;
    let mut start_bridge = false;
    // Restore the target first on stop, then release the old bridge before
    // invalidate_input could wait for a PAUSE acknowledgement from a dying guard.
    state.sync_target_owner(target, active);
    if state.take_target_wake(target)
        && let Some(wake) = state.target_guard.as_ref().and_then(|g| g.wake.as_ref())
    {
        wake.queue();
        state.target_ready = plumber::target_fence(main);
        start_bridge = state.target_ready.is_none();
    }
    release_idle_controller(target, &mut state.controller, state.drawer.as_mut());
    if state.game != target && (!state.paused || target == Playback::Idle) {
        // The input guard owns the entire play session, not an individual
        // app id. Keep it alive during a hand-off so two profile restores
        // cannot race. Discard a stale drawer before showing another title.
        // The same bridge may still hold a queued QuickAccess from the
        // previous title. Require the guard's bus cutoff before dispatch.
        let paused = state.paused;
        // Keep an existing guard quiet until its new virtual outputs are ready.
        state.invalidate_input(paused || state.controller.is_some());
        state.paused = paused;
        state.target_wake_owner = None;
        state.target_ready = None;
        flush_pending_text_replies(&app.client, &mut state.pending_text_replies);
        state.game = target;
        state.retry.reset();
        state.toast_retry.reset();
        if target != Playback::Idle {
            state.release_target_for_launch();
            if let Some(app_id) = target.profile() {
                let desired =
                    emulated_to_armada_target(super::settings::game_input::virtual_target(app_id));
                let baseline = controller_target::read_previous_target_or_default(
                    std::path::Path::new(controller_target::ARMADA_CONTROLLER_CONF_PATH),
                );
                if should_apply_game_virtual_target(desired, baseline) {
                    state.target_guard = Some(plumber::apply_virtual_controller_target(desired));
                }
            }
            state.target_ready = plumber::target_fence(main);
            start_bridge = state.target_ready.is_none();
        }
    }
    if !state.paused && state.target_ready.as_ref().is_some_and(|rx| {
        !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty))
    }) {
        state.target_ready = None;
        start_bridge = true;
    }
    if start_bridge && let Some(bridge) = state.controller.as_mut() {
        bridge.invalidate(state.paused || state.drawer.is_some());
    }
    if target != Playback::Idle && !state.paused
        && state.controller.is_none() && state.target_ready.is_none()
        && (start_bridge || (state.drawer.is_none() && state.retry.should_retry(Instant::now())))
    {
        // Recover cleanly after an InputPlumber restart or transient guard exit
        // once the retry cooldown expires, instead of permanently killing Guide/QAM.
        match bridge::Bridge::start(main) {
            Ok(mut bridge) => {
                if let Some(drawer) = &mut state.drawer {
                    drawer.claim_open_bridge(Some(&mut bridge), acquire_drawer_bridge);
                }
                state.controller = Some(bridge);
                state.retry.on_started();
            }
            Err(e) => {
                eprintln!("aurora-menu-input: {e}");
                failed = true;
            }
        }
    }
    if !probe
        && state.controller.is_none()
        && state.drawer.is_none()
        && state.toast_layer.is_none()
        && !has_sway
        && !has_replay
        && !has_ingame_toasts
        && !has_ingame_hud
        && !failed
    {
        return;
    }
    let (unbridged_presses, fresh_unbridged) = state.take_unbridged_pad_presses_with_direction();
    let mut buttons: Vec<(Press, bool, Option<CaptureEpoch>, Option<super::ReplayQueueStamp>,
        Option<crate::overlay::shot_route::PadStamp>, bool)> =
        unbridged_presses.into_iter().map(|press|
            (press, false, None, None, None, fresh_unbridged == Some(press))).collect();
    buttons.extend(std::mem::take(&mut state.replay_queue).into_iter()
        .map(|queued| (Press::SaveClip, false, None, Some(queued), None, false)));
    let mut screenshot_requests = std::mem::take(&mut state.screenshot_queue);
    if probe && let Some(keys) = &state.test {
        for event in keys.try_iter() {
            match event {
                ProbeEvent::Key(key) => buttons.push((key, false, None, None, None, false)),
                ProbeEvent::ActivatePlugin => {
                    if let Some(drawer) = &mut state.drawer
                        && !drawer.closing
                        && drawer.keys.is_empty()
                        && drawer.sheet.quick_access.as_mut().is_some_and(quick_access::QuickAccess::preview_plugin)
                    {
                        drawer.dirty = true;
                    }
                }
                ProbeEvent::Text(finish) => {
                    if let Some(drawer) = &mut state.drawer
                        && !drawer.closing
                        && let Some(editor) = &mut drawer.editor
                    {
                        editor.preview(finish);
                        drawer.dirty = true;
                    }
                }
                ProbeEvent::Pinyin => {
                    if let Some(drawer) = &mut state.drawer {
                        pinyin_probe::Trial::start(drawer);
                    }
                }
                ProbeEvent::Language(up) => {
                    if let Some(drawer) = &mut state.drawer {
                        if up { language_probe::previous(drawer); } else { language_probe::advance(drawer); }
                    }
                }
                ProbeEvent::PanelInfo => {
                    if let Some(drawer) = &mut state.drawer
                        && drawer.last_label == Some("performance")
                        && !drawer.closing && drawer.keys.is_empty()
                        && drawer.sheet.quick_access.as_mut().is_some_and(quick_access::QuickAccess::preview_panel)
                    {
                        drawer.dirty = true;
                    }
                }
                ProbeEvent::PluginFixture => {
                    if let Some(drawer) = &mut state.drawer
                        && drawer.last_label == Some("decky")
                        && drawer
                            .sheet
                            .quick_access
                            .as_mut()
                            .is_some_and(quick_access::QuickAccess::open_demo_plugin)
                    {
                        drawer.dirty = true;
                    }
                }
            }
        }
    }
    let mut bridge_pressed = false;
    if let Some(bridge) = &mut state.controller {
        loop {
            let (press, capture, replay, screenshot, fresh) = match bridge.next_scoped_press_with_direction(app.prefs.bigpicture_swap_ab) {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(()) => {
                    failed = true;
                    break;
                }
            };
            bridge_pressed = true;
            buttons.push((press, true, capture, replay, screenshot, fresh));
        }
    }
    if failed {
        state.clear_recovery();
        // Drop input from the failed bridge. Sway ticks have their own
        // authenticated source and must still be drained on this wake.
        buttons.retain(|(_, from_bridge, _, _, _, _)| !*from_bridge);
        bridge_pressed = false;
        let failed_drawer = state.drawer.take_if(|drawer| drawer.bridge_owned);
        state.retire_bridge_passive_hud(main, &mut app.overlay);
        state.warm = None;
        state.controller = None;
        let warn = if target != Playback::Idle {
            let now = Instant::now();
            let warn = state.retry.on_failure(now);
            if let Some(delay) = state.retry.remaining(now) {
                main.request_repaint_after_for(delay, ViewportId::ROOT);
            }
            warn
        } else {
            false
        };
        let should_return = !has_sway && !has_replay && state.drawer.is_none();
        if let Some(retired) = failed_drawer {
            let focus_ticket = retired.text_focus_ticket();
            let (reply, plan) = retired.finish_bridge_loss(&mut app.bigpicture, target,
                playing, app.state.playing_revision, probe);
            if let Some(reply) = reply { send_steamworks_text_reply(&app.client, reply); }
            publish_drawer_return(&app.client, plan, focus_ticket);
        }
        if warn {
            app.toast(
                main.input(|i| i.time),
                i18n::t!("Controller"),
                i18n::t!("The in-game controller menu is unavailable. Check InputPlumber and its active profile."),
            );
        }
        if should_return {
            return;
        }
        state = &mut app.bigpicture.odin;
    }
    for press in app.overlay.drain_sway_odin_presses() {
        buttons.push((press, false, None, None, None, false));
    }
    // A wake scheduled while draining the bridge will invalidate the
    // drawer in SteamApp::logic. Never dispatch these keys in the meantime.
    if state.paused {
        // Still drain the closing surface until its worker confirms Closed.
        if bridge_pressed
            && state.drawer.is_none()
            && let Some(bridge) = &mut state.controller
        {
            bridge.notify(plumber::CLOSED);
        }
        buttons.clear();
        screenshot_requests.clear();
    }
    if app.resume.as_ref().is_some_and(|m| m.has_pending()) {
        if bridge_pressed
            && state.drawer.is_none()
            && let Some(bridge) = &mut state.controller
        {
            bridge.notify(plumber::CLOSED);
        }
        return;
    }
    if buttons.is_empty()
        && keyboard_clip.is_none()
        && screenshot_requests.is_empty()
        && state.drawer.is_none()
        && state.toast_layer.is_none()
        && !has_ingame_toasts
        && !has_ingame_hud
        && !has_ingame_battery
    {
        return;
    }
    // The root object is moved below. Snapshot real cover ownership before
    // temporarily replacing it with BigPicture::default for drawing.
    // End the mutable layer borrow before the read-only app/library snapshots.
    // A bare game frame never needs to poll the shortcut child.
    let check_shortcut = game_levels && (state.drawer.is_some()
        || buttons.iter().any(|(key, _, _, _, _, _)| overlay_trigger(*key).is_some()));
    let recording_visible = matches!(playing, Playback::Steam(app_id)
        if super::recording_uncovered(app, &app.bigpicture, app_id, main_now));
    let shortcut_scope = if check_shortcut { current_shortcut_battery_scope(app) } else { None };
    // The producer stamp survives the secondary Odin queue unchanged. An
    // opener/Back in either input source wins over all same-batch shots.
    let shot_cover_edge = buttons.iter().any(|(key, _, _, _, _, _)| matches!(*key, Press::B | Press::ForceQuitPrompt) || overlay_trigger(*key).is_some());
    // Keep authenticated keyboard events separate from raw pad presses.
    // Never forge a guard socket epoch, and never race a cover or pad action.
    if recording_key_failed && requested_recording_key.is_some()
        && requested_recording_key == armed_recording_key(app)
        && recording_visible && odin_session && !probe && !shot_cover_edge
    {
        app.toast(main_now, i18n::t!("Game Recording"),
            i18n::t!("The recording shortcut is unavailable."));
    }
    if let Some(stamp) = keyboard_clip {
        let allowed = super::recording_batch_entry_allowed(
            recording_visible && odin_session && !probe && !app.bigpicture.odin.paused
                && buttons.is_empty() && screenshot_requests.is_empty()
                && app.bigpicture.odin.drawer.is_none() && app.bigpicture.odin.toast_layer.is_none()
                && requested_recording_key == armed_recording_key(app),
            shot_cover_edge, super::input::menu_chords::guide_owns_frame(main, app.bigpicture.guide_chord_sheet));
        super::trigger_scoped_replay(app, main_now, allowed, stamp);
    }
    if !shot_cover_edge && recording_visible && odin_session && !probe {
        for queued in screenshot_requests { app.overlay.request_stamped_screenshot(queued); }
    } else if !screenshot_requests.is_empty() {
        crate::overlay::revoke_pending_screenshot();
        app.overlay.request_screenshot(); // denied intent/feedback only
    }
    // Snapshot the live recording identity while ROOT and the native layer
    // still have their real value. The drawing path below temporarily takes
    // both out of app; the default replacements must never supply this proof.
    let before_recording_feedback = recording_feedback_target(app, main_now);
    let mut bp = std::mem::take(&mut app.bigpicture);
    let mut layer = std::mem::take(&mut bp.odin);
    let mut actions = vec![];
    let mut bridge_instant_action = false;
    let opening=buttons.iter().any(|(key,_,_,_,_,_)|overlay_trigger(*key).is_some());
    if opening || layer.drawer.is_some() {
        super::input::revoke_voice_input(main);
        crate::odin_sway::game_input::revoke();
        layer.gyro_observer=false;
        layer.managed_hud_context=None;
        layer.managed_shortcut_context=None;
        clear_steam_hud_binding(&mut app.overlay, main);
        app.overlay.sync_managed_shortcut_hud(main,None,None,false);
        if let Some(tl) = layer.toast_layer.as_mut().filter(|tl| tl.shortcut_visit.is_some()) { tl.close(); }
    }
    if buttons.iter().any(|(key, _, _, _, _, _)| *key == Press::B) {
        let keep_qam = layer.drawer.as_mut().is_some_and(|drawer| {
            drawer.cancel_native_pad();
            drawer.native_decky_input.blocked() || drawer.native_web_exclusive
                || drawer.sheet.quick_access.as_ref().is_some_and(quick_access::QuickAccess::native_decky_back_scope)
        });
        let mut kept_back = false;
        buttons.retain(|(key, _, _, _, _, _)| match key {
            Press::B => !std::mem::replace(&mut kept_back, true),
            Press::QuickAccess => keep_qam,
            _ => false,
        });
    }
    for (key, from_bridge, capture, replay, screenshot, fresh) in buttons {
        let trigger = overlay_trigger(key);
        if from_bridge && (trigger.is_some() || capture.is_some())
            && !capture.as_ref().is_some_and(|epoch| {
                layer.controller.as_ref().is_some_and(|bridge| bridge.accepts_capture(epoch))
            })
        {
            continue;
        }
        let decky_owns_edge = matches!(key, Press::A | Press::B | Press::Guide | Press::Start | Press::ToggleOsk)
            && layer.drawer.as_mut().is_some_and(|drawer| {
                drawer.shields_native_decky_edges() || (key == Press::B && drawer.sheet.quick_access.as_ref()
                    .is_some_and(quick_access::QuickAccess::native_decky_back_scope))
            });
        if !decky_owns_edge && from_bridge && matches!(key, Press::A | Press::B) && game_levels
            && let Some(bridge) = layer.controller.as_ref()
            && capture.as_ref().is_some_and(|epoch| bridge.accepts_capture(epoch))
            && let Some(drawer) = layer.drawer.as_mut()
            && drawer.request_shortcut_battery(shortcut_scope, Some(bridge), app.native_critical_battery_remaining(), main)
        {
            // The edge is consumed by a cancel-only proof request, not a
            // successful cancellation. No generic input is enqueued.
            bridge_instant_action = true;
            continue;
        }
        if !decky_owns_edge && from_bridge && matches!(key, Press::A | Press::B)
            && game_levels && layer.controller.is_some()
            && capture.as_ref().is_none_or(|epoch| {
                layer.controller.as_ref().is_some_and(|bridge| bridge.accepts_capture(epoch))
            })
            && layer.drawer.as_ref().is_some_and(|drawer| drawer.native_battery_input_owner(current_owner, playing))
            && app.cancel_critical_battery_countdown()
        {
            bridge_instant_action = true;
            if let Some(drawer) = layer.drawer.as_mut() { drawer.dirty = true; }
            main.request_repaint();
            continue;
        }
        if matches!(key, Press::Guide | Press::Start | Press::ToggleOsk)
            && (decky_owns_edge || (key == Press::Guide && layer.drawer.as_ref()
                .is_some_and(|drawer| !drawer.native_decky_input.permits(key, false, Instant::now()))))
        {
            // No recording/OSK/menu side effect before the native Web shield.
            bridge_instant_action |= from_bridge;
            continue;
        }
        if trigger.is_some_and(|trigger| !layer.overlay_debounce.try_accept(trigger, Instant::now())) {
            bridge_instant_action |= from_bridge;
            continue;
        }
        if trigger.is_some() && (layer.drawer.is_some() || can_open_overlay) {
            // Input is already authenticated/debounced. The root UI and its
            // old drawer have been taken out of app above. Restore both for
            // the synchronous fence so it can distinguish an ordinary menu
            // from an existing editor/PIN/private cover and bind the real game.
            // Ordinary Guide/QAM seals once via ROOT; OSK/private edges revoke.
            std::mem::swap(&mut bp.odin, &mut layer);
            std::mem::swap(&mut app.bigpicture, &mut bp);
            super::fence_recording_cover(app, matches!(key, Press::Guide | Press::QuickAccess));
            std::mem::swap(&mut app.bigpicture, &mut bp);
            std::mem::swap(&mut bp.odin, &mut layer);
        }
        if matches!(key, Press::VolumeStep(_) | Press::VolumeMute | Press::BrightnessStep(_)) {
            if active && playing == Playback::Idle && !probe {
                // The launcher owns its system snapshot and paints its own passive HUD.
                bp.queued.push(key);
                main.request_repaint();
            } else if game_levels {
                let qam = layer.drawer.as_ref().is_some_and(|d| d.sheet.quick_access.is_some());
                let now = bp.level_hud.presentation_time(main_now);
                bp.apply_level_press(key, main, now, qam);
                bridge_instant_action |= from_bridge;
            }
            continue;
        }
        if key == Press::Screenshot {
            // Guard's ordered reader binds the screenshot hold at TAKING and
            // stamps at most once for that same live publication. A missing or
            // invalidated hold only retires capture, without requesting on B.
            if from_bridge {
                if let Some(stamp) = screenshot {
                    if !shot_cover_edge && recording_visible && odin_session
                        && !probe && layer.drawer.is_none() && layer.toast_layer.is_none() && !layer.paused
                    {
                        app.overlay.request_stamped_screenshot(Some(stamp));
                    } else {
                        app.overlay.request_screenshot(); // denied intent/feedback only
                    }
                }
                bridge_instant_action = true;
            } else {
                app.overlay.request_screenshot(); // unscoped intent/feedback only
            }
            continue;
        }
        if key == Press::B && !decky_owns_edge { app.recording_ui.cancel_unconfirmed(); }
        if key == Press::SaveClip {
            // Never admit an edge in the same batch as a cover opener, even
            // if the SaveClip arrived before the opener in that drain.
            let native_visible = odin_session && recording_visible && !opening && layer.drawer.is_none()
                && layer.toast_layer.is_none() && !layer.paused;
            let batch_allowed = super::recording_batch_entry_allowed(native_visible, shot_cover_edge,
                super::input::menu_chords::guide_owns_frame(main, bp.guide_chord_sheet));
            if let Some(queued) = replay {
                // Back, confirmation/force-quit and Guide cover win the whole
                // batch for both modes. Only Manual additionally requires the
                // original live authenticated guard capture epoch.
                let exact_manual=!queued.is_manual() || (from_bridge && !probe && !shot_cover_edge
                    && capture.as_ref().is_some_and(|epoch|
                        layer.controller.as_ref().is_some_and(|bridge|bridge.accepts_capture(epoch))));
                super::trigger_scoped_replay(app, main_now, batch_allowed&&exact_manual, queued);
            }
            if from_bridge {
                bridge_instant_action = true;
            }
            continue;
        }
        if let Some(drawer) = &mut layer.drawer {
            if from_bridge && drawer.idle_close_deadline.is_some() {
                // New guard, old surface: roll back this unmapped press, never
                // transfer ownership to teardown from a previous game.
                if capture.is_some() && let Some(bridge) = &mut layer.controller {
                    bridge.notify(plumber::CLOSED);
                }
                continue;
            }
            if from_bridge {
                drawer.cancel_native_pad();
                drawer.bridge_owned = true;
                drawer.bridge_capture = capture;
            }
            match drawer.route_edge(key) {
                DrawerEdge::Deliver => {}
                DrawerEdge::Consumed => {
                    bridge_instant_action |= from_bridge;
                    continue;
                }
                DrawerEdge::Retired(reply) => {
                    if let Some(reply) = reply { send_steamworks_text_reply(&app.client, reply); }
                    if drawer.bridge_owned && let Some(bridge) = &mut layer.controller {
                        // RETIRE before first MAPPED invokes the bridge's rollback fence.
                        bridge.notify(plumber::RETIRE);
                    }
                    continue;
                }
            }
            if probe
                && key == Press::A
                && (!drawer.keys.is_empty()
                    || drawer.last_label != Some("guide")
                    || !drawer.sheet.menu.as_ref().is_some_and(menu::Menu::on_home))
            {
                continue;
            }
            drawer.enqueue_press_with_direction(main, key, fresh, || {
                if can_open_overlay { hotkey_keyboard_owner(probe, playing) } else { None }
            });
        } else if can_open_overlay && matches!(key, Press::Guide | Press::QuickAccess | Press::ToggleOsk) {
            let keyboard = if key == Press::ToggleOsk {
                let Some(owner) = hotkey_keyboard_owner(probe, playing) else {
                    continue;
                };
                Some(owner)
            } else {
                None
            };
            match Drawer::open(main, app, key, keyboard.map(|owner| KeyboardTarget::hotkey(owner, probe)), probe, from_bridge, &mut layer.warm) {
                Ok(mut drawer) => {
                    drawer.bind_sound_owner(&bp, app);
                    drawer.claim_open_bridge(layer.controller.as_mut(), acquire_drawer_bridge);
                    eprintln!("aurora-layer: drawer opened kind={key:?} bridge={} from_bridge={from_bridge}", drawer.bridge_owned);
                    if let Some(rt) = drawer.runtime.as_ref() {
                        // Both cold and pooled runtimes arrive here, before the first layer buffer.
                        drawer.levels_primed_on_open = prime_qam_open(key, || bp.system.prime_drawer_levels(&rt.ctx));
                    }
                    if key == Press::ToggleOsk { layer.recover_hotkey(&mut drawer); }
                    drawer.bridge_capture = capture;
                    if let Some(tl) = &mut layer.toast_layer
                        && !tl.closing
                    {
                        tl.close();
                    }
                    layer.drawer = Some(drawer);
                    let focus_ev = match key {
                        Press::Guide => super::focus_arbitrator::FocusEvent::OpenLeftMenu,
                        Press::QuickAccess => super::focus_arbitrator::FocusEvent::OpenRightQam,
                        _ => super::focus_arbitrator::FocusEvent::OpenOsk,
                    };
                    bp.apply_focus_event(focus_ev);
                    if let Some(app_id) = bp.focus_arbitrator.overlay_active_for_game().or_else(|| playing.profile()) {
                        app.client.send(client::Command::OverlayActivated {
                            app_id,
                            active: true,
                            user_initiated: true,
                        });
                    }
                }
                Err(e) => {
                    eprintln!("aurora-layer: drawer open failed kind={key:?} bridge={from_bridge} error={e}");
                }
            }
        }
    }
    // Never leak InputPlumber InterceptMode = ON if drained bridge presses were
    // discarded without opening a drawer (Idle, disabled OSK, Screenshot, non-open key, or open failure).
    if bridge_pressed
        && layer.drawer.is_none()
        && let Some(bridge) = &mut layer.controller
    {
        bridge.notify(plumber::CLOSED);
    }
    if let Some(drawer) = &mut layer.drawer {
        let was_closing = drawer.closing;
        let was_mapped = drawer.mapped;
        let had_keys = !drawer.keys.is_empty();
        let bridge_owned = drawer.bridge_owned;
        if !was_closing && drawer.replacement_capture.as_ref().is_some_and(|epoch| {
            !layer.controller.as_ref().is_some_and(|bridge| bridge.accepts_capture(epoch))
        }) {
            // The helper can release capture after host creation but before
            // the replacement's first frame. Do not render that frame.
            if let Some(reply) = drawer.close(None) {
                send_steamworks_text_reply(&app.client, reply);
            }
        }
        // A programmatic Guide/QAM may arrive before the guard's ACQUIRE
        // readback. Defer the first buffer briefly without blocking egui.
        // Never upgrade an already-submitted Exclusive surface mid-flight.
        let mut wait_for_capture = false;
        if !drawer.closing && !drawer.submitted && drawer.editor.is_none() && drawer.navigation.is_none()
            && !probe && !layer.paused && can_open_overlay && bridge_owned
            && current_owner.1 && current_owner.0 != 0
            && let Playback::Steam(id) = playing
            && app.state.playing == Some(id)
            && let Some(bridge) = layer.controller.as_ref()
        {
            if let Some(ticket) = bridge.navigation((current_owner.0, id, current_owner.2), drawer.bridge_capture.as_ref()) {
                drawer.navigation = Some(ticket);
                drawer.navigation_owner = Some(current_owner);
            } else if drawer.bridge_capture.is_none() && drawer.started.elapsed() < Duration::from_millis(240) {
                main.request_repaint_after_for(Duration::from_millis(12), ViewportId::ROOT);
                wait_for_capture = true;
            }
        }
        if !drawer.closing && drawer.navigation.as_ref().is_some_and(|ticket| {
            !ticket.live() || !bridge_owned || layer.controller.is_none() || layer.paused || !can_open_overlay
                || drawer.navigation_owner != Some(current_owner) || playing != Playback::Steam(ticket.game.1) || app.state.playing != Some(ticket.game.1)
        }) && let Some(reply) = drawer.close(None) {
            send_steamworks_text_reply(&app.client, reply);
        }
        // A drawer may wait through several egui updates. Report a missing
        // ticket only once on the first actual in-game menu submission.
        let missing_ticket = !probe && !drawer.submitted && !drawer.closing && drawer.editor.is_none()
            && drawer.navigation.is_none() && matches!(playing, Playback::Steam(id) if app.state.playing == Some(id));
        let live = wait_for_capture || drawer.draw(main, &mut bp, app, &mut actions, probe, notice_now, game_levels,
            shortcut_scope, layer.controller.as_ref(), qam_window);
        if missing_ticket && drawer.submitted {
            eprintln!("aurora-layer: native menu navigation unavailable reason=ticket");
        }
        drawer.publish_refusal(&mut layer.failed_draft, main, app);
        if !live {
            let mut retired = layer.drawer.take().expect("the drawn drawer is still owned here");
            let focus_ticket = retired.text_focus_ticket();
            if retired.idle_close_deadline.is_some() && target != Playback::Idle {
                // This teardown belongs to the stopped title, not the new launch.
                retired.focus_returned_on_dismiss = true;
            }
            if let Some(reply) = retired
                .editor
                .as_mut()
                .and_then(game_keyboard::Editor::cancel_steamworks_reply)
            {
                send_steamworks_text_reply(&app.client, reply);
            }
            if retired.parked && !layer.paused && target != Playback::Idle {
                layer.warm = retired.take_warm();
            }
            let drain_chord = retired.drain_chord_on_finish(was_closing);
            let capture_current = retired.osk_after_close.as_ref().and_then(|handoff| handoff.capture.as_ref())
                .is_none_or(|epoch| layer.controller.as_ref().is_some_and(|bridge| bridge.accepts_capture(epoch)));
            match retired.finish(&mut bp, can_open_overlay && !layer.paused && capture_current, |owner, owned| {
                Drawer::open(main, app, Press::ToggleOsk, Some(KeyboardTarget::hotkey(owner, probe)), probe, owned, &mut layer.warm)
            }) {
                Ok(mut next) => {
                    if let Some(keyboard) = &mut next {
                        keyboard.bind_sound_owner(&bp, app);
                        layer.recover_hotkey(keyboard);
                    }
                    layer.drawer = next;
                }
                Err(e) => eprintln!("aurora-layer: failed to switch from menu to keyboard: {e}"),
            }
            // A successful handoff keeps the existing game overlay activation
            // and InputPlumber capture until the new keyboard closes.
            if layer.drawer.is_none() {
                publish_drawer_return(&app.client, retired.game_return(&bp,
                    playing, was_closing, app.state.playing_revision, probe), focus_ticket);
                let current = if !probe && !layer.paused && app.overlay.ingame.is_none() {
                    DismissFocusScope::current(app, playing)
                } else {
                    None
                };
                if let Some(pending) = retired.take_dismiss_focus(&bp, current) {
                    // This validates the original surface/seat and the same Home
                    // again, or leaves focus alone. Never search by AppID here.
                    let _ = crate::odin_sway::text_target::restore_keyboard_focus_via_sway(
                        Some(pending.scope.app_id), pending.ticket,
                    );
                }
                if bridge_owned
                    && let Some(bridge) = &mut layer.controller
                {
                    bridge.finish_drawer(!layer.paused && target != Playback::Idle, was_closing, drain_chord);
                }
            }
        } else if bridge_owned
            && let Some(bridge) = &mut layer.controller
        {
            if drawer.closing {
                if !was_closing {
                    bridge.notify(plumber::RETIRE);
                }
            } else if !was_mapped && drawer.mapped {
                let replacement = drawer.replacement_capture.take();
                if replacement.as_ref().is_none_or(|epoch| bridge.accepts_capture(epoch)) {
                    bridge.notify(plumber::MAPPED);
                } else {
                    if let Some(reply) = drawer.close(None) {
                        send_steamworks_text_reply(&app.client, reply);
                    }
                    bridge.notify(plumber::RETIRE);
                }
            } else if (was_mapped && had_keys && drawer.keys.is_empty())
                || (drawer.mapped && bridge_instant_action)
            {
                bridge.notify(plumber::ACK);
            }
        }
    }
    // Input/drawer work can have revoked or replaced the scope above.
    // Recheck using the actual ROOT/layer, as the synchronous cover fence
    // does above. A same-batch opener is not an uncovered recording frame.
    let after_recording_feedback = if before_recording_feedback.is_some() && !opening {
        std::mem::swap(&mut bp.odin, &mut layer);
        std::mem::swap(&mut app.bigpicture, &mut bp);
        let target = recording_feedback_target(app, main_now);
        std::mem::swap(&mut app.bigpicture, &mut bp);
        std::mem::swap(&mut bp.odin, &mut layer);
        target
    } else { None };
    let recording_feedback = same_recording_feedback_target(
        before_recording_feedback.as_ref(), after_recording_feedback.as_ref());
    let (has_toasts, has_feedback_toasts) = standalone_toast_candidates(
        &app.toasts, notice_now, &app.state, recording_feedback,
        bp.manual_transition_toast.as_ref());
    let show_hud = game_levels && layer.drawer.is_none() && bp.level_hud.alive(bp.level_hud.presentation_time(main_now));
    let show_battery = game_levels && layer.drawer.is_none() && app.native_critical_battery_remaining().is_some();
    let managed_foreground = !failed && game_levels && !opening && !layer.paused && layer.drawer.is_none()
        && app.overlay.ingame.is_none() && (foreground_live() || shortcut_live());
    if (managed_key.is_some() || managed_probe) && !managed_foreground {
        clear_steam_hud_binding(&mut app.overlay, main);
        app.overlay.sync_managed_shortcut_hud(main, None, None, false);
        if let Some(tl) = layer.toast_layer.as_mut().filter(|tl| tl.shortcut_visit.is_some()) { tl.close(); }
    }
    let managed_key=managed_key.filter(|_|managed_foreground);
    let managed_probe=managed_probe && managed_foreground;
    let has_managed_hud=managed_key.is_some_and(|key|managed_target_level(&app.overlay,key).is_some());
    let want_toast_layer = managed_probe || has_managed_hud || show_hud || show_battery || (layer.drawer.is_none()
        && should_show_ingame_toast_layer(
            active,
            playing,
            layer.paused,
            probe,
            app.overlay.ingame.is_some(),
            has_toasts,
            has_feedback_toasts,
            odin_session,
            toast_suppressed_for_scanout,
        ));
    if layer.toast_layer.is_none()
        && want_toast_layer
        && (managed_probe || has_managed_hud || show_hud || show_battery
            || can_open_toast_overlay(playing, &app.toasts, notice_now))
    {
        let now = Instant::now();
        if layer.toast_retry.should_retry(now) || layer.toast_retry.remaining(now).is_none() {
            let has_passive_feedback = show_hud || show_battery || has_managed_hud || managed_probe;
            let allow_scanout_bypass = toast_suppressed_for_scanout && (has_feedback_toasts || has_passive_feedback);
            let shortcut = shortcut_lease.as_ref().filter(|_| shortcut_live() && managed_foreground).cloned();
            match ToastOverlay::open(main, app, playing, allow_scanout_bypass, has_passive_feedback, notice_now, shortcut) {
                Ok(tl) => {
                    layer.toast_layer = Some(tl);
                    layer.toast_retry.on_started();
                }
                Err(e) => {
                    if layer.toast_retry.on_failure(now) {
                        eprintln!("aurora-toast-layer: failed to start: {e}");
                    }
                }
            }
        }
    }
    if let Some(tl) = &mut layer.toast_layer {
        if !want_toast_layer && !tl.closing {
            tl.close();
        }
        let closing = tl.closing;
        let hud_text_factor = bp.committed_perf_hud_text_factor();
        let accessibility = bp.settings.ensure_accessibility_loaded();
        let (reduced, _, notice_scale_pct) = super::merged_decky_live_accessibility(&app.prefs, accessibility);
        // Mapping may have taken time; a retired or expired worker may not
        // paint the managed HUD or acknowledge its first presentation.
        let paint_foreground = managed_foreground && (foreground_live() || shortcut_live())
            && (app.state.steam_id, app.state.launch_epoch, app.state.playing, app.state.playing_revision)
                == running_owner && !layer.paused && app.overlay.ingame.is_none();
        if (managed_key.is_some() || managed_probe) && !paint_foreground {
            clear_steam_hud_binding(&mut app.overlay, main);
            app.overlay.sync_managed_shortcut_hud(main, None, None, false);
            if tl.shortcut_visit.is_some() { tl.close(); }
        }
        let paint_key=managed_key.filter(|_|paint_foreground);
        let paint_probe=managed_probe && paint_foreground;
        if !tl.draw(main, app, &bp.level_hud, bp.is_steam_skin(), hud_text_factor, notice_scale_pct, reduced, show_hud,
            show_battery, notice_now, paint_key, bp.sys_status.battery_percent.map(f32::from), paint_probe,
            &layer.game_scaling, owned.filter(|_| paint_foreground && foreground_live() && !hook_bound)
                .and_then(|(owner,login,app,rev)| game_scaling::Scope::new(owner,login,app,rev))) {
            if paint_probe && !has_managed_hud { layer.managed_probe_failed = true; }
            if !closing {
                layer.toast_retry.on_failure(Instant::now());
            }
            layer.toast_layer = None;
        }
    }
    // Receive() may have changed the real output during this very logic
    // pass; the next root caller must see the new generation, not a stale one.
    let live_owner = (app.state.steam_id, app.state.launch_epoch, app.state.playing, app.state.playing_revision);
    let next_output = owned.filter(|_| !failed && visible && game_levels && !opening && !layer.paused
        && layer.drawer.is_none() && live_owner == running_owner && foreground_live())
        .and_then(|scope| {
            if hook_bound {
                let retiring = layer.toast_layer.as_ref().is_some_and(|tl| tl.steam_hud_submitted);
                hook_hud_output(hook_bound, retiring, layer.live_hook_hud_output(scope))
            } else if app.overlay.ingame.is_none() && managed_foreground {
                layer.toast_layer.as_ref().filter(|tl| !tl.closing)
                    .and_then(|tl| managed_hud_output_for_publication(
                        tl.managed_output, running_owner, live_owner, tl.birth_owner, foreground_live()))
                    .map(ManagedSteamHudOutput::Native)
            } else {
                None
            }
        });
    let mut wake_new_hud = false;
    if layer.replace_managed_hud_context(next_output.zip(hud_foreground)) {
        // Do not publish a new source until the next root sync (after
        // restoring BigPicture). But retire the prior scope immediately.
        clear_steam_hud_binding(&mut app.overlay, main);
        wake_new_hud = next_output.is_some();
    }
    let previous_shortcut = layer.managed_shortcut_context.as_ref().map(|(key, _, _)| *key);
    // The two contexts cannot substitute for one another. A new output
    // requires this visit's matching Shortcut proof after Receive(), just
    // as Steam requires the live authenticated foreground and worker birth.
    layer.managed_shortcut_context = layer.toast_layer.as_ref()
        .filter(|tl| managed_foreground && !layer.paused && layer.drawer.is_none()
            && app.overlay.ingame.is_none() && !tl.closing)
        .and_then(|tl| {
            let output = managed_shortcut_output_for_publication(
                tl.managed_output, running_owner, live_owner, tl.birth_owner, shortcut_live(),
            )?;
            let visit = tl.shortcut_visit.as_ref()?;
            let (key, at) = visit.key(Some(output))?;
            shortcut_lease.as_ref().is_some_and(|lease| key.matches_lease(lease)).then(|| (key, visit.lease.clone(), at))
        });
    if let Some((key, _, _)) = layer.managed_shortcut_context.as_ref() {
        wake_new_hud |= previous_shortcut != Some(*key);
    } else {
        app.overlay.sync_managed_shortcut_hud(main, None, None, false);
    }
    if wake_new_hud {
        // A proof received on this pass needs a fresh root admission pass
        // before its first paint, not a wait for the periodic sample clock.
        crate::ingame::wake(main, Duration::ZERO);
    }
    release_idle_controller(target, &mut layer.controller, layer.drawer.as_mut());
    if target == Playback::Idle && layer.drawer.is_none() {
        layer.warm = None;
        layer.retry.reset();
        if layer.toast_layer.is_none() {
            layer.toast_retry.reset();
        }
    }
    bp.odin = layer;
    app.bigpicture = bp;
    if !actions.is_empty() {
        app.apply_actions(main, actions);
    }
}

fn native_color_peer(navigation: Option<&odin_layer::Navigation>, app: &SteamApp) -> bool {
    // A grant was made on this real layer only after its Wayland fd and
    // current game were verified against managed Sway. Keyboard/bridge
    // focus and the warm pool alone prove neither.
    navigation.is_some_and(|route| {
        route.live() && route.granted()
            && (route.game.0, Some(route.game.1), route.game.2)
                == (app.state.steam_id, app.state.playing, app.state.playing_revision)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeDrawerSide { Guide, Qam }

fn native_drawer_side(has_menu: bool, has_qam: bool) -> Option<NativeDrawerSide> {
    match (has_menu, has_qam) {
        (true, false) => Some(NativeDrawerSide::Guide),
        (false, true) => Some(NativeDrawerSide::Qam),
        _ => None,
    }
}

fn native_report_blocks_menu(press: Press, report_owned: bool) -> bool {
    report_owned && matches!(press, Press::Guide | Press::Start)
}

// One qualified Guide edge belongs to this entire producer batch, not
// to each element. Snapshot reopen capability before any edge can close
// or replace its menu, and leave a Guide+X chord to the actual OSK route.
struct NativeGuideBatch<'a> {
    presses: &'a [(Press, bool)],
    toggle_osk: bool,
    reopen: bool,
    spent: bool,
}

impl<'a> NativeGuideBatch<'a> {
    fn new(bp: &BigPicture, presses: &'a [(Press, bool)]) -> Self {
        Self {
            presses,
            toggle_osk: presses.iter().any(|(press, _)| *press == Press::ToggleOsk),
            reopen: bp.menu.as_ref().is_some_and(|menu| menu.wants_guide_reopen(presses)),
            spent: false,
        }
    }

    fn route(&mut self, bp: &mut BigPicture, ctx: &egui::Context, keyboard: bool,
        drawer_focus: bool, now: f64, instant_menus: bool, clock: &mut Option<f64>,
        open_cued: &mut bool, policy: nav_sound::PlaybackPolicy)
    {
        if self.spent || self.toggle_osk || bp.quick_access.as_ref()
            .is_some_and(quick_access::QuickAccess::report_owns_input)
        {
            return;
        }
        self.spent = true;
        if drawer_focus && self.reopen && bp.menu.as_ref()
            .is_some_and(|menu| menu.wants_guide_reopen(self.presses))
        {
            bp.open_menu(now);
            play_drawer_cue_once(open_cued, nav_sound::Cue::Confirm, policy, nav_sound::play_with_policy);
            ctx.request_repaint();
        } else if bp.menu.is_none() {
            let before = native_drawer_side(bp.menu.is_some(), bp.quick_access.is_some());
            let opened = drawer_open_timestamp(now, instant_menus);
            bp.open_menu(opened);
            let after = native_drawer_side(bp.menu.is_some(), bp.quick_access.is_some());
            if commit_drawer_open(clock, before, after, NativeDrawerSide::Guide, opened) {
                play_drawer_cue_once(open_cued, nav_sound::Cue::Confirm, policy, nav_sound::play_with_policy);
            }
        } else if let Some(m) = &mut bp.menu {
            // Real menu owns the Back action/cue and closing timestamp.
            m.input_for_frame(&[(Press::B, keyboard)], now, policy);
        }
    }
}

// A still-retracting panel does not accept ordinary Back. Keep existing
// reopen/reversal semantics and do not borrow a temporary child or another side.
fn prioritize_native_drawer_frame_back(
    presses: &mut Vec<(Press, bool)>,
    sheet: &BigPicture,
    ordinary_scope: bool,
) {
    if !ordinary_scope {
        return;
    }
    let owns_back = match (sheet.menu.as_ref(), sheet.quick_access.as_ref()) {
        (Some(guide), None) => !guide.wants_guide_reopen(&[(Press::Guide, false)]),
        (None, Some(qam)) => !qam.is_closing(),
        _ => false,
    };
    if owns_back
        && let Some(back) = presses.iter().copied().find(|&(press, _)| press == Press::B)
    {
        // Back belongs to this owner and this drain only, whether translated
        // from Esc or supplied by the bridge. Do not re-target the suffix to
        // a newly revealed panel (or reopen one while this Back retracts it).
        presses.clear();
        presses.push(back);
    }
}

// A fresh timestamp belongs to an accepted new object, not to a press, a
// repeated same-side input, or the previous side's animation.
fn commit_drawer_open(
    stored: &mut Option<f64>, before: Option<NativeDrawerSide>, after: Option<NativeDrawerSide>,
    requested: NativeDrawerSide, opened: f64,
) -> bool {
    if before == Some(requested) || after != Some(requested) {
        return false;
    }
    *stored = Some(opened);
    true
}

fn drawer_open_timestamp(now: f64, instant_menus: bool) -> f64 {
    if instant_menus {
        (now - 1.0).min(0.0)
    } else {
        now
    }
}

fn drawer_sound_policy(policy: nav_sound::PlaybackPolicy, owned: bool) -> nav_sound::PlaybackPolicy {
    // A default/unavailable worker is not evidence that the speaker is
    // unmuted; avoid PlaybackPolicy's generic unknown-volume default here.
    if owned && policy.volume_percent.is_some() { policy } else { nav_sound::PlaybackPolicy::SILENT }
}

fn play_drawer_cue_once(
    used: &mut bool,
    cue: nav_sound::Cue,
    policy: nav_sound::PlaybackPolicy,
    enqueue: impl FnOnce(nav_sound::Cue, nav_sound::PlaybackPolicy) -> bool,
) {
    if !std::mem::replace(used, true) && policy.allows_playback() {
        enqueue(cue, policy);
    }
}

fn ingame_keyboard_footer_hints(qam: bool) -> Vec<(&'static str, &'static str)> {
    let mut hints = Vec::with_capacity(4);
    // Tab is RB (next section), never the QAM toggle. Leave it leftmost,
    // so a narrow footer keeps the three primary actions first.
    if qam {
        hints.push(("Tab", i18n::t!("Next")));
    }
    hints.extend([
        ("Enter", i18n::t!("Select")),
        ("Esc", i18n::t!("Back")),
        ("F2", i18n::t!("Quick Access")),
    ]);
    hints
}

#[cfg(test)]
#[test]
fn native_qam_battery_modal_paints_select_back_only_in_calibrated_strip() {
    let screen=Rect::from_min_size(egui::pos2(0.,0.),egui::vec2(1920.,1080.));
    let strip=Rect::from_min_max(egui::pos2(0.,1006.16),screen.max);
    let ctx=egui::Context::default(); ui::install_fonts(&ctx);
    let mut textures=crate::test_textures::FrameTextures::default();
    for keyboard in [true,false] {
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()}, |ui| {
            assert_eq!(paint_ingame_footer_hint_strip(ui,screen,1.9,keyboard,Some(true),None,
                Some((strip,1.846)),true),strip.height());
        });
        textures.with_frame(&mut out,|_,out| {
            assert!(out.shapes.iter().any(|entry| matches!(&entry.shape,egui::Shape::Rect(r) if r.rect==strip)));
            let labels:Vec<_>=out.shapes.iter().filter_map(|entry| match &entry.shape {
                egui::Shape::Text(t)=>Some(t.galley.text()),_=>None}).collect();
            for expected in if keyboard { ["Enter","Esc"] } else { ["A","B"] } { assert!(labels.contains(&expected)); }
            assert!(!labels.iter().any(|t|matches!(*t,"Tab"|"F2"|"STEAM")));
        });
    }
}

pub(super) fn paint_ingame_footer_hint_strip(
    ui: &egui::Ui,
    screen: Rect,
    s: f32,
    keyboard_mode: bool,
    qam_select: Option<bool>,
    overlay_status: Option<&str>,
    native_qam: Option<(Rect, f32)>,
    battery_child: bool,
) -> f32 {
    let qam = qam_select.is_some();
    let native = qam.then_some(native_qam).flatten();
    let (strip, s) = if let Some((strip, scale)) = native {
        // The matching QAM painter already clipped its panel to strip.top().
        // Paint the whole reserved strip even where compact hints cannot fit.
        (strip, scale)
    } else {
        let strip_h = (34.0 * s).clamp(28.0, 42.0);
        if screen.height() < strip_h * 4.0 || screen.width() < 240.0 {
            return 0.0;
        }
        (Rect::from_min_max(egui::pos2(screen.left(), screen.bottom() - strip_h), screen.max), s)
    };
    let strip_h = strip.height();
    let painter;
    let p = if native.is_some() {
        painter = ui.painter().with_clip_rect(strip);
        &painter
    } else {
        ui.painter()
    };
    p.rect_filled(
        strip,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(0x0e, 0x14, 0x1b, 224),
    );
    p.hline(
        strip.x_range(),
        strip.top(),
        egui::Stroke::new(1.0, egui::Color32::from_rgb(0x3d, 0x44, 0x50)),
    );
    let pad = [
        ("A", i18n::t!("Select")),
        ("B", i18n::t!("Back")),
        ("STEAM", i18n::t!("Menu")),
    ];
    let keyboard = keyboard_mode.then(|| ingame_keyboard_footer_hints(qam));
    let child = [(if keyboard_mode { "Enter" } else { "A" }, i18n::t!("Select")),
        (if keyboard_mode { "Esc" } else { "B" }, i18n::t!("Back"))];
    let hints = if battery_child && native.is_some() { &child[..] } else { keyboard.as_deref().unwrap_or(&pad) };
    let font_size = |base: f32, low: f32, high: f32| {
        if native.is_some() { (base * s).min(strip_h * 0.60).max(1.0) }
        else { (base * s).clamp(low, high) }
    };
    let font = ui::widgets::font_medium(font_size(12.5, 11.0, 15.0));
    let badge_font = ui::widgets::font_bold(font_size(11.5, 10.0, 14.0));
    let mut x = strip.right() - 18.0 * s;
    let cy = strip.center().y;
    for &(glyph, label) in hints.iter().rev() {
        if qam_select == Some(false) && matches!(glyph, "A" | "Enter") {
            continue; // No Help/discussion action under the current focus.
        }
        let label_galley = p.layout_no_wrap(
            label.to_string(),
            font.clone(),
            egui::Color32::from_rgb(0xb8, 0xbc, 0xbf),
        );
        let label_w = label_galley.size().x;
        let glyph_galley = p.layout_no_wrap(
            glyph.to_string(),
            badge_font.clone(),
            egui::Color32::from_rgb(0x0e, 0x14, 0x1b),
        );
        let badge_w = (glyph_galley.size().x + 12.0 * s).max(20.0 * s);
        let badge_h = if native.is_some() {
            (20.0 * s).min(strip_h * 0.70)
        } else {
            (20.0 * s).clamp(16.0, 24.0)
        };
        let total_w = badge_w + 6.0 * s + label_w;
        if x - total_w < strip.left() + 12.0 * s {
            break;
        }
        p.text(
            egui::pos2(x, cy),
            egui::Align2::RIGHT_CENTER,
            label,
            font.clone(),
            egui::Color32::from_rgb(0xb8, 0xbc, 0xbf),
        );
        let badge_right = x - label_w - 6.0 * s;
        let badge_rect = Rect::from_min_size(
            egui::pos2(badge_right - badge_w, cy - badge_h * 0.5),
            Vec2::new(badge_w, badge_h),
        );
        p.rect_filled(
            badge_rect,
            egui::CornerRadius::same(4),
            egui::Color32::from_rgb(0xff, 0xff, 0xff),
        );
        p.text(
            badge_rect.center(),
            egui::Align2::CENTER_CENTER,
            glyph,
            badge_font.clone(),
            egui::Color32::from_rgb(0x0e, 0x14, 0x1b),
        );
        x = badge_rect.left() - 16.0 * s;
    }
    if let Some(status) = overlay_status {
        let left_x = strip.left() + 18.0 * s;
        let avail_w = x - left_x - 12.0 * s;
        if avail_w > 80.0 * s {
            let status_galley = p.layout_no_wrap(
                status.to_string(),
                font,
                egui::Color32::from_rgb(0x1a, 0x9f, 0xff),
            );
            if status_galley.size().x <= avail_w {
                let pos = egui::pos2(left_x, cy - status_galley.size().y * 0.5);
                p.galley(pos, status_galley, egui::Color32::from_rgb(0x1a, 0x9f, 0xff));
            }
        }
    }
    strip_h
}

#[test]
fn m28li_native_help_select_ink_tracks_back_availability_for_pad_and_keyboard() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 540.0));
    for keyboard in [false, true] {
        for qam_select in [None, Some(true), Some(false)] {
            let mut heights = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                heights.push(paint_ingame_footer_hint_strip(ui, screen, 1.0, keyboard, qam_select, None, None, false));
            });
            textures.finish(&mut out);
            assert!(!heights.is_empty());
            for height in heights {
                assert!(height > 0.0);
            }
            let has = |label: &str| out.shapes.iter().any(|s|
                matches!(&s.shape, egui::Shape::Text(text) if text.galley.text() == label));
            assert_eq!(has(i18n::t!("Select")), qam_select != Some(false));
            assert_eq!(has(if keyboard { "Enter" } else { "A" }), qam_select != Some(false));
            assert!(has(i18n::t!("Back")));
        }
    }
}

fn ingame_notice_opacity(elapsed: u32, reduced: bool) -> f32 {
    if reduced {
        if elapsed < NOTICE_MS { 1.0 } else { 0.0 }
    } else {
        super::steam_skin_overlay::toast_opacity(elapsed, NOTICE_MS)
    }
}

const INGAME_TOAST_PAD_Y: f32 = 12.0;
const INGAME_TOAST_GAP: f32 = 10.0;

type ToastGalley = std::sync::Arc<egui::Galley>;

fn bounded_ingame_notice_text(
    p: &egui::Painter, text: &str, font: egui::FontId, color: egui::Color32,
    width: f32, rows: usize,
) -> ToastGalley {
    let mut chars = text.chars();
    let mut preview: String = chars.by_ref().take(2048).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    let mut job = egui::text::LayoutJob::simple(preview, font, color, width);
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

struct IngameNoticeLayout {
    title: [ToastGalley; 2],
    body: Option<[ToastGalley; 3]>,
}
impl IngameNoticeLayout {
    fn height(title: &ToastGalley, body: Option<&ToastGalley>) -> f32 {
        (2.0 * INGAME_TOAST_PAD_Y + title.size().y + body.map_or(0.0, |g| 4.0 + g.size().y)).max(46.0)
    }

    fn minimum_height(&self) -> f32 {
        Self::height(&self.title[0], None)
    }

    fn short_height(&self) -> Option<f32> {
        let title = &self.title[0];
        let body = self.body.as_ref().map(|g| &g[0]);
        (!title.elided && !body.is_some_and(|g| g.elided)).then(|| Self::height(title, body))
    }

    fn fit(&self, height: f32) -> Option<(&ToastGalley, Option<&ToastGalley>, f32)> {
        // Keep the source in the title. If possible retain a real body excerpt,
        // favoring the full title; don't replace the source with the message.
        if let Some(bodies) = &self.body {
            for title in self.title.iter().rev() {
                for body in bodies.iter().rev() {
                    let h = Self::height(title, Some(body));
                    if h <= height {
                        return Some((title, Some(body), h));
                    }
                }
            }
        }
        self.title.iter().rev().find_map(|title| {
            let h = Self::height(title, None);
            (h <= height).then_some((title, None, h))
        })
    }
}

fn ingame_notice_budget(
    remaining: f32, current_minimum: f32, later: impl Iterator<Item = (f32, Option<f32>)>,
) -> f32 {
    let mut spare = (remaining - current_minimum).max(0.0);
    let mut short_extras = 0.0;
    for (minimum, short) in later {
        let room = minimum + INGAME_TOAST_GAP;
        if room <= spare {
            spare -= room;
            short_extras += (short.unwrap_or(minimum) - minimum).max(0.0);
        }
    }
    // Never demote a fitting current title. Reserve minima first, then any
    // room needed to keep the following one-line short notices intact.
    remaining.min(current_minimum + (spare - short_extras).max(0.0))
}

// In the native drawer, the actual QAM footer witness shares the panel's
// horizontal extent. The painter-only toast cannot obscure actionable rows:
// use the free shade column and clip animated entry/exit to that column.
// Without a current QAM witness, no safe shade column is proven.
fn drawer_notice_screen(screen: Rect, guide: bool, qam: bool, panel: Option<Rect>) -> Option<Rect> {
    // The footer spans the whole output, not the QAM's moving left edge.
    // Even if a B-close retires the drawer state this pass, its already
    // painted pixels still own their real portion of this viewport.
    if !qam && panel.is_none() { return Some(screen); }
    if guide { return None; }
    let free = crate::shell::qam_notice_left_region(screen, panel?, 8.0)?;
    (free.width() >= 220.0).then_some(free)
}

fn ingame_notice_vertical_bounds(
    screen: Rect, footer: f32, left: f32, width: f32, avoids: [Option<Rect>; 3],
) -> (f32, f32) {
    let (mut lo, mut hi) = (screen.top() + 20.0, screen.bottom() - footer.max(20.0));
    for avoid in avoids.into_iter().flatten().filter(|r| {
        r.is_finite() && r.is_positive() && left < r.right() && r.left() < left + width
    }) {
        if avoid.center().y <= screen.center().y {
            lo = lo.max(avoid.bottom() + 8.0);
        } else {
            hi = hi.min(avoid.top() - 8.0);
        }
    }
    (lo, hi)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_ingame_toasts(
    ui: &egui::Ui, screen: Rect, toasts: &[crate::app::Toast], t: &ui::Theme,
    hide_chat_previews: bool, footer: f32, corner: super::system::notif_rules::ToastCorner,
    now: f64, occupied: Option<Rect>, reduced: bool,
) {
    let steam = menu::is_steam_skin(ui.ctx());
    let reduced = reduced || super::paint::is_reduced_motion_ctx(ui.ctx());
    let refs = select_native_notices_for_height(
        ui, screen, toasts, now, direct_scanout_toast_suppressed(),
        t, hide_chat_previews, footer, corner, occupied, None, steam, reduced, 100,
    );
    let _ = paint_ingame_toasts_scoped(ui, screen, &refs, t, hide_chat_previews, footer, corner, occupied, None, steam, reduced, 100);
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_ingame_toasts_refs(
    ui: &egui::Ui, screen: Rect, toasts: &[(&crate::app::Toast,u32)], t: &ui::Theme,
    hide_chat_previews: bool, footer: f32, corner: super::system::notif_rules::ToastCorner,
    occupied: Option<Rect>, reduced: bool,
) {
    let steam = menu::is_steam_skin(ui.ctx());
    let reduced = reduced || super::paint::is_reduced_motion_ctx(ui.ctx());
    let _ = paint_ingame_toasts_scoped(ui, screen, toasts, t, hide_chat_previews, footer, corner, occupied, None, steam, reduced, 100);
}

#[derive(Clone, Copy)]
struct NativeNoticeVisuals {
    fill: egui::Color32,
    border: egui::Color32,
    title: egui::Color32,
    body: egui::Color32,
    accent: egui::Color32,
    radius: egui::CornerRadius,
}

/// Native drawer and passive notification layer share the launcher toast
/// palette (shell::ToastVisuals), not the desktop theme or generic HUD surface.
/// Native cards use fixed logical metrics, so the canonical radius is 4
/// logical pixels here; the existing viewport DPR and pose supply scaling.
fn native_notice_visuals(t: &ui::Theme, steam: bool) -> NativeNoticeVisuals {
    if steam {
        use super::steam_skin::SpPalette;
        NativeNoticeVisuals {
            fill: SpPalette::GREYNEUTRAL_6,
            border: SpPalette::GREYNEUTRAL_8,
            title: SpPalette::HIGH_EMPHASIS,
            body: SpPalette::GREYNEUTRAL_12,
            accent: SpPalette::BLUE_8,
            radius: egui::CornerRadius::same(4),
        }
    } else {
        NativeNoticeVisuals {
            fill: egui::Color32::from_rgba_unmultiplied(t.raised.r(), t.raised.g(), t.raised.b(), 242),
            border: t.border,
            title: t.text,
            body: t.text_dim,
            accent: t.accent,
            radius: t.corner(),
        }
    }
}

fn ingame_notice_frame_geometry(
    ui: &egui::Ui, screen: Rect, footer: f32, corner: super::system::notif_rules::ToastCorner,
    occupied: Option<Rect>, critical: Option<Rect>,
) -> Option<(f32, f32, f32, f32, Rect)> {
    use super::system::notif_rules::ToastCorner;
    if screen.width() < 220.0 || screen.height() < 120.0 {
        return None;
    }
    let card_w = 340.0_f32.min(screen.width() - 40.0);
    let left_x = if matches!(corner, ToastCorner::TopLeft | ToastCorner::BottomLeft) {
        screen.left() + 20.0
    } else { screen.right() - 20.0 - card_w };
    // Use actual same-viewport/pass OSK and HUD geometry; the explicit
    // native battery rect takes precedence over its ROOT counterpart.
    let critical = critical.or_else(|| super::system::power::critical_countdown_rect(ui.ctx()));
    let (lo, hi) = ingame_notice_vertical_bounds(screen, footer, left_x, card_w, [
        occupied, critical, super::osk::painted_keyboard_rect(ui.ctx()),
    ]);
    if hi - lo < 46.0 {
        return None;
    }
    let clip = Rect::from_min_max(egui::pos2(screen.left(), lo), egui::pos2(screen.right(), hi))
        .intersect(ui.clip_rect());
    clip.is_positive().then_some((card_w, left_x, lo, hi, clip))
}

fn measure_ingame_notice_layouts(
    painter: &egui::Painter,
    toasts: &[(&crate::app::Toast, u32)],
    hide_chat_previews: bool,
    inner_w: f32,
    visuals: &NativeNoticeVisuals,
    text_scale_pct: u8,
) -> Vec<IngameNoticeLayout> {
    let text_factor = f32::from(text_scale_pct) / 100.0;
    let title_font = ui::widgets::font_semibold(15.0 * text_factor);
    let body_font = ui::widgets::font(13.5 * text_factor);
    // Redact before measurement so no private detail enters a galley/cache.
    toasts.iter().map(|&(toast, _)| {
        let (title, body) = notice_copy(toast, hide_chat_previews);
        IngameNoticeLayout {
            title: std::array::from_fn(|n| bounded_ingame_notice_text(
                painter, &title, title_font.clone(), visuals.title, inner_w, n + 1,
            )),
            body: (!body.is_empty()).then(|| std::array::from_fn(|n| bounded_ingame_notice_text(
                painter, &body, body_font.clone(), visuals.body, inner_w, n + 1,
            ))),
        }
    }).collect()
}

fn ingame_notice_fit_count(
    toasts: &[(&crate::app::Toast, u32)],
    layouts: &[IngameNoticeLayout],
    total_height: f32,
    anchor: egui::Align2,
    steam: bool,
    reduced: bool,
) -> usize {
    let mut used = 0.0_f32;
    let mut fitted = 0;
    for (i, (&(_, elapsed), layout)) in toasts.iter().zip(layouts).enumerate() {
        if native_notice_pose(elapsed, anchor, steam, reduced).is_none() {
            continue;
        }
        let available = total_height - used;
        let budget = ingame_notice_budget(
            available,
            layout.minimum_height(),
            layouts[i + 1..].iter().map(|l| (l.minimum_height(), l.short_height())),
        );
        let Some((_, _, card_h)) = layout.fit(budget) else {
            continue;
        };
        used += card_h + INGAME_TOAST_GAP;
        fitted += 1;
    }
    fitted
}

#[allow(clippy::too_many_arguments)]
fn select_native_notices_for_height<'a>(
    ui: &egui::Ui, screen: Rect, toasts: &'a [crate::app::Toast], now: f64,
    feedback_only: bool, t: &ui::Theme, hide_chat_previews: bool, footer: f32,
    corner: super::system::notif_rules::ToastCorner, occupied: Option<Rect>,
    critical: Option<Rect>, steam: bool, reduced: bool, text_scale_pct: u8,
) -> Vec<(&'a crate::app::Toast, u32)> {
    let notices = select_visible_native_notices(toasts, now, feedback_only, 4);
    if notices.len() <= 1 {
        return notices;
    }
    let Some((card_w, _, lo, hi, _)) = ingame_notice_frame_geometry(
        ui, screen, footer, corner, occupied, critical,
    ) else {
        return notices;
    };
    let inner_w = (card_w - 22.0 - 16.0).max(80.0);
    let visuals = native_notice_visuals(t, steam);
    let anchor = super::steam_skin_overlay::policy_toast_anchor(corner);
    let painter = ui.painter();
    let layouts = measure_ingame_notice_layouts(painter, &notices, hide_chat_previews, inner_w, &visuals, text_scale_pct);
    if ingame_notice_fit_count(&notices, &layouts, hi - lo, anchor, steam, reduced) == notices.len() {
        return notices;
    }
    // When less vertical room fits (e.g. narrow/150% viewport or active
    // HUD/footer), reselect for the smaller budget rather than letting
    // earlier screenshots push a distinct replay receipt off-screen.
    for count in (1..notices.len()).rev() {
        let fewer = select_visible_native_notices(toasts, now, feedback_only, count);
        let fewer_layouts = measure_ingame_notice_layouts(
            painter, &fewer, hide_chat_previews, inner_w, &visuals, text_scale_pct,
        );
        if ingame_notice_fit_count(&fewer, &fewer_layouts, hi - lo, anchor, steam, reduced) == fewer.len() {
            return fewer;
        }
    }
    select_visible_native_notices(toasts, now, feedback_only, 1)
}

/// Both native hosts use the same current percentage for height selection and
/// for the glyphs painted in the chosen cards. DPR and HUD sizing are separate.
#[allow(clippy::too_many_arguments)]
fn paint_native_notice_stack(
    ui: &egui::Ui, screen: Rect, toasts: &[crate::app::Toast], now: f64,
    feedback_only: bool, t: &ui::Theme, hide_chat_previews: bool, footer: f32,
    corner: super::system::notif_rules::ToastCorner, occupied: Option<Rect>,
    critical: Option<Rect>, steam: bool, reduced: bool, text_scale_pct: u8,
) -> Option<(crate::app::ReplayFeedbackKey, u64, Rect)> {
    let notices = select_native_notices_for_height(
        ui, screen, toasts, now, feedback_only, t, hide_chat_previews, footer,
        corner, occupied, critical, steam, reduced, text_scale_pct,
    );
    paint_ingame_toasts_scoped(ui, screen, &notices, t, hide_chat_previews, footer,
        corner, occupied, critical, steam, reduced, text_scale_pct)
}

#[allow(clippy::too_many_arguments)]
fn paint_ingame_toasts_scoped(
    ui: &egui::Ui, screen: Rect, toasts: &[(&crate::app::Toast,u32)], t: &ui::Theme,
    hide_chat_previews: bool, footer: f32, corner: super::system::notif_rules::ToastCorner,
    occupied: Option<Rect>, critical: Option<Rect>, steam: bool, reduced: bool, text_scale_pct: u8,
) -> Option<(crate::app::ReplayFeedbackKey, u64, Rect)> {
    use super::system::notif_rules::ToastCorner;
    if toasts.is_empty() {
        return None;
    }
    let Some((card_w, left_x, lo, hi, clip)) = ingame_notice_frame_geometry(
        ui, screen, footer, corner, occupied, critical,
    ) else {
        return None;
    };
    let mut visible_replay = None;
    let anchor = super::steam_skin_overlay::policy_toast_anchor(corner);
    let pad_left = 22.0;
    let pad_right = 16.0;
    let pad_y = INGAME_TOAST_PAD_Y;
    let inner_w = (card_w - pad_left - pad_right).max(80.0);
    let visuals = native_notice_visuals(t, steam);
    let from_top = matches!(corner, ToastCorner::TopRight | ToastCorner::TopLeft);
    let mut cursor_y = if from_top { lo } else { hi };
    let painter = ui.painter();
    let layouts = measure_ingame_notice_layouts(painter, toasts, hide_chat_previews, inner_w, &visuals, text_scale_pct);

    for (i, (&(toast, elapsed), layout)) in toasts.iter().zip(&layouts).enumerate() {
        let Some((dx, alpha)) = native_notice_pose(elapsed, anchor, steam, reduced) else { continue };
        let available = if from_top { hi - cursor_y } else { cursor_y - lo };
        let budget = ingame_notice_budget(available, layout.minimum_height(),
            layouts[i + 1..].iter().map(|l| (l.minimum_height(), l.short_height())));
        let Some((title_galley, body_galley, card_h)) = layout.fit(budget) else {
            // Skipping does not spend a slot of height or change expiry/order.
            continue;
        };
        let (top_y, bottom_y) = if from_top {
            let bottom = cursor_y + card_h;
            let top = cursor_y;
            cursor_y = bottom + INGAME_TOAST_GAP;
            (top, bottom)
        } else {
            let top = cursor_y - card_h;
            let bottom = cursor_y;
            cursor_y = top - INGAME_TOAST_GAP;
            (top, bottom)
        };
        let mut p = painter.with_clip_rect(clip);
        p.set_opacity(alpha);
        let right_x = left_x + card_w;
        let card_rect = Rect::from_min_max(
            egui::pos2(left_x, top_y),
            egui::pos2(right_x, bottom_y),
        ).translate(egui::vec2(dx, 0.0));
        if !card_rect.intersect(clip).is_positive() { continue; }
        p.rect_filled(card_rect, visuals.radius, visuals.fill);
        p.rect_stroke(
            card_rect,
            visuals.radius,
            egui::Stroke::new(1.0, visuals.border),
            egui::StrokeKind::Inside,
        );
        let bar_rect = Rect::from_min_max(
            egui::pos2(card_rect.left() + 9.0, card_rect.top() + 10.0),
            egui::pos2(card_rect.left() + 12.0, card_rect.bottom() - 10.0),
        );
        p.rect_filled(bar_rect, egui::CornerRadius::same(2), visuals.accent);
        let title_pos = egui::pos2(card_rect.left() + pad_left, card_rect.top() + pad_y);
        let title_h = title_galley.size().y;
        let text_clip = Rect::from_min_max(title_pos,
            egui::pos2(card_rect.right() - pad_right, card_rect.bottom() - pad_y));
        let text_painter = p.with_clip_rect(text_clip);
        text_painter.galley(title_pos, title_galley.clone(), visuals.title);
        if let Some(body_galley) = body_galley {
            let body_pos = egui::pos2(card_rect.left() + pad_left, title_pos.y + title_h + 4.0);
            text_painter.galley(body_pos, body_galley.clone(), visuals.body);
        }
        // A passive host may paint this too, but only Drawer consumes this
        // proof following an actual submission/Ready. No input is registered.
        if visible_replay.is_none() && steam && alpha >= 0.99 && clip.contains_rect(card_rect)
            && (reduced || (300..NOTICE_MS - 300).contains(&elapsed))
            && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            && let Some(key) = toast.replay_feedback_key()
        {
            visible_replay = Some((key, toast.until.to_bits(), card_rect));
        }
    }
    visible_replay
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w52_live_frame_back_sheet(side: NativeDrawerSide) -> BigPicture {
        let mut sheet = BigPicture::game_drawer();
        match side {
            NativeDrawerSide::Guide => sheet.open_menu(0.0),
            NativeDrawerSide::Qam => {
                sheet.quick_access = Some(quick_access::QuickAccess::new(
                    0.0,
                    quick_access::Section::System,
                ));
            }
        }
        sheet
    }

    #[test]
    fn w52_native_frame_back_matches_bridge_batch_on_both_drawers() {
        for (side, opener) in [
            (NativeDrawerSide::Guide, Press::QuickAccess),
            (NativeDrawerSide::Qam, Press::Guide),
        ] {
            let sheet = w52_live_frame_back_sheet(side);
            let raw = egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut checked = false;
            let mut observed = Vec::new();
            let mut output = ctx.run_ui(raw, |ui| {
                let keys = input::keyboard(ui.ctx(), false);
                let mut mixed: Vec<_> = keys.iter().copied().map(|press| (press, true)).collect();
                mixed.extend([(Press::A, false), (opener, false), (Press::B, false)]);
                prioritize_native_drawer_frame_back(&mut mixed, &sheet, true);
                observed.push((keys, mixed));
                checked = true;
            });
            textures.finish(&mut output);
            assert!(checked);
            for (keys, mixed) in observed {
                assert_eq!(keys, [Press::B]);
                assert_eq!(mixed, [(Press::B, true)]);
            }

            let mut bridge = vec![(opener, false), (Press::B, false), (Press::B, false)];
            prioritize_native_drawer_frame_back(&mut bridge, &sheet, true);
            assert_eq!(bridge, [(Press::B, false)]);
        }
    }

    #[test]
    fn w52_native_frame_back_cannot_claim_an_exempt_or_missing_owner() {
        let mut sheet = w52_live_frame_back_sheet(NativeDrawerSide::Qam);
        let blocked = [(Press::B, true), (Press::Guide, false)];
        // Shielded Decky, battery and missing-focus paths keep their own routing.
        let mut presses = blocked.to_vec();
        prioritize_native_drawer_frame_back(&mut presses, &sheet, false);
        assert_eq!(presses, blocked);

        // A shield/guard that already consumed Back must not lose the lone opener.
        let mut opener_only = vec![(Press::Guide, false)];
        prioritize_native_drawer_frame_back(&mut opener_only, &sheet, true);
        assert_eq!(opener_only, [(Press::Guide, false)]);

        // An ambiguous or not-yet-open shell cannot claim Back.
        sheet.menu = Some(menu::Menu::open_from(None, 0.0, true));
        prioritize_native_drawer_frame_back(&mut presses, &sheet, true);
        assert_eq!(presses, blocked);
        sheet.menu = None;
        sheet.quick_access = None;
        prioritize_native_drawer_frame_back(&mut presses, &sheet, true);
        assert_eq!(presses, blocked);
    }

    #[test]
    fn w52_native_frame_back_does_not_own_a_retracting_side_or_new_epoch() {
        for (side, opener) in [
            (NativeDrawerSide::Guide, Press::QuickAccess),
            (NativeDrawerSide::Qam, Press::Guide),
        ] {
            let mut drawer = test_drawer(None);
            *drawer.sheet = w52_live_frame_back_sheet(side);
            drawer.input_epoch = 4;
            let mut first = vec![(Press::B, true), (opener, false)];
            prioritize_native_drawer_frame_back(&mut first, &drawer.sheet, true);
            assert_eq!(first, [(Press::B, true)]);

            if let Some(guide) = drawer.sheet.menu.as_mut() {
                guide.input(&first, 1.0);
            }
            if let Some(qam) = drawer.sheet.quick_access.as_mut() {
                qam.close(1.0);
            }
            let reopen = [(Press::B, true), (opener, false)];
            let mut next_frame = reopen.to_vec();
            prioritize_native_drawer_frame_back(&mut next_frame, &drawer.sheet, true);
            assert_eq!(next_frame, reopen);

            // Configure/focus retirement is upstream of the merge. An old
            // batch is cleared, and no Back claim carries to the new stamp.
            drawer.keys.extend([Press::B, opener]);
            drawer.revoke_input();
            assert_eq!(drawer.input_epoch, 0);
            assert!(drawer.keys.is_empty());
            drawer.input_epoch = 5;
            *drawer.sheet = w52_live_frame_back_sheet(side);
            let mut fresh = vec![(opener, false)];
            prioritize_native_drawer_frame_back(&mut fresh, &drawer.sheet, true);
            assert_eq!(fresh, [(opener, false)]);
        }
    }

    #[test]
    fn w53_native_replay_gate_captures_current_viewport_before_borrowing_data() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let root = ViewportId::ROOT;
        let detail = ViewportId::from_hash_of("w53-detached-replay");
        let view = crate::app::NativeReplayView {
            instance: 1, input_epoch: 2, owner: 3, login: 4,
            launch_epoch: 5, app: 6, session: 7,
        };
        let key = crate::app::ReplayFeedbackKey::new(3, 6, 7, 5, 8);
        for (viewport, page) in [(root, true), (detail, false), (root, true)] {
            let mut input = egui::RawInput { viewport_id: viewport, ..Default::default() };
            if viewport != root {
                input.viewports.entry(viewport).or_default().parent = Some(root);
            }
            let mut out = ctx.run_ui(input, |ui| {
                let ctx = ui.ctx();
                assert_eq!(ctx.viewport_id(), viewport);
                let notice = (!page).then_some(key);
                let frame = ctx.cumulative_frame_nr();
                let pass = ctx.cumulative_pass_nr();
                publish_native_replay_gate(ctx, view, notice, 12.0, page);
                let gate = ctx.data(|data| data.get_temp::<NativeReplayGate>(native_replay_gate_id()))
                    .expect("the live first pass can publish its gate");
                assert_eq!((gate.viewport, gate.frame, gate.pass), (viewport, frame, pass));
                assert_eq!((gate.view, gate.notice, gate.notice_now, gate.page), (view, notice, 12.0, page));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_native_replay_notice_requires_fully_painted_settled_exact_card() {
        use super::super::system::notif_rules::ToastCorner;
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(640.0, 420.0));
        let key = crate::app::ReplayFeedbackKey::new(11, 22, 33, 44, 55);
        let toast = crate::app::Toast::replay_feedback_for_test(key, "Synthetic recording saved",
            "Synthetic public feedback", 10.0);
        let ordinary = crate::app::Toast::feedback_for_test("Synthetic notice", "", 10.0);
        for (item, elapsed, steam, reduced, expect) in [
            (&toast, 80, true, false, false),
            (&toast, 500, true, false, true),
            (&toast, NOTICE_MS - 30, true, false, false),
            (&ordinary, 500, true, true, false),
            (&toast, 500, false, true, false),
        ] {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                result = paint_ingame_toasts_scoped(ui, screen, &[(item, elapsed)], &theme,
                    false, 0.0, ToastCorner::TopLeft, None, None, steam, reduced, 100);
            });
            textures.finish(&mut out);
            assert_eq!(result.is_some(), expect);
            if let Some((presented_key, until, rect)) = result {
                assert_eq!(presented_key, key);
                assert_eq!(until, toast.until.to_bits());
                assert!(screen.contains_rect(rect));
            }
        }
        let mut clipped = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            clipped = paint_ingame_toasts_scoped(ui, screen, &[(&toast, 500)], &theme,
                false, 400.0, ToastCorner::BottomLeft, None, None, true, true, 100);
        });
        textures.finish(&mut out);
        assert!(clipped.is_none(), "unpainted geometry cannot authorize native navigation");
    }

    #[test]
    fn w53_native_notice_budget_keeps_distinct_recording_and_screenshot_receipts() {
        use super::super::system::notif_rules::ToastCorner;
        use crate::app::{ReplayFeedbackKey, Toast};

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                let ctx = Context::default();
                ui::install_fonts(&ctx);
                let theme = ui::Theme::default();
                let now = 10.0;
                let key = ReplayFeedbackKey::new(11, 22, 33, 44, 55);
                let toasts = vec![
                    Toast::saved_screenshot_for_test("Expired shot", "stale", 9.0),
                    Toast::download_complete_for_test(i18n::t!("Download complete"), "Synthetic game", 14.4),
                    Toast::replay_feedback_for_test(
                        key,
                        i18n::t!("Clip saved"),
                        i18n::t!("View in Recordings & Screenshots"),
                        14.5,
                    ),
                    Toast::saved_screenshot_for_test(i18n::t!("Screenshot saved"), "shot-1", 14.6),
                    Toast::saved_screenshot_for_test(i18n::t!("Screenshot saved"), "shot-2", 14.7),
                    Toast::saved_screenshot_for_test(i18n::t!("Screenshot saved"), "shot-3", 14.8),
                    Toast::saved_screenshot_for_test(i18n::t!("Screenshot saved"), "shot-4", 14.9),
                ];

                // Both feedback_only modes preserve recording + screenshot visibility,
                // never revive the expired receipt, and keep original expiry/waits.
                for feedback_only in [false, true] {
                    let selected: Vec<_> = visible_notices(&toasts, now, feedback_only).collect();
                    assert_eq!(selected.len(), 4);
                    assert!(selected.iter().all(|(t, _)| t.until > now));
                    assert!(selected.iter().any(|(t, _)| t.replay_feedback_key() == Some(key) && t.until == 14.5));
                    assert!(selected.iter().any(|(t, _)| t.is_screenshot() && t.until == 14.9));
                    if feedback_only {
                        assert!(selected.iter().all(|(t, _)| t.is_feedback()));
                    } else {
                        assert!(selected.iter().any(|(t, _)| t.is_download_complete()));
                    }
                    // Entering screenshots (shot-4/shot-3, elapsed < 300ms) stay on the
                    // original 300ms phase's 120Hz refresh grid, while reduced/blocked
                    // views keep the earliest original expiry without extending timers.
                    let wait = native_notice_wait(&selected, true, false, true)
                        .expect("entering screenshot receipt schedules a 120Hz phase sample");
                    let cadence = super::super::frame_pacer::NATIVE_120HZ_INTERVAL;
                    let expected_wait = selected.iter().filter_map(|(_, elapsed)| {
                        super::super::frame_pacer::native_notice_slot_wait(*elapsed, NOTICE_MS, true, false, true)
                    }).min().unwrap();
                    assert_eq!(wait, expected_wait);
                    assert!(wait >= cadence / 2 && wait < cadence * 2);
                    assert!(selected.iter().any(|(t, elapsed)| {
                        t.is_screenshot() && *elapsed < 300
                            && (Duration::from_millis(u64::from(*elapsed)) + wait).as_nanos()
                                % cadence.as_nanos() == 0
                    }));
                    let earliest_left = selected.iter().map(|(_, elapsed)| NOTICE_MS - *elapsed).min().unwrap();
                    assert_eq!(
                        native_notice_wait(&selected, true, true, true),
                        Some(Duration::from_millis(u64::from(earliest_left))),
                    );
                    assert_eq!(
                        native_notice_wait(&selected, true, false, false),
                        Some(Duration::from_millis(u64::from(earliest_left))),
                    );
                }
                let settled: Vec<_> = visible_notices(&toasts, 10.35, true).collect();
                assert!(
                    native_notice_wait(&settled, true, false, true)
                        .is_some_and(|d| d > Duration::from_secs(3)),
                    "settled notices must wait for the original 4700ms fade-out boundary",
                );

                // Narrow/150% viewport that fits only 2 cards vertically reselects
                // so both the newest screenshot and the settled replay receipt fit.
                for ppp in [1.0_f32, 1.5_f32] {
                    // Native monitor scale is a viewport property. A zoom
                    // change would temporarily replace the incoming screen
                    // rectangle with the previous viewport scaled by its ratio.
                    let raw_frame = |screen: Rect| {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        let viewport = raw.viewports.entry(ViewportId::ROOT).or_default();
                        viewport.native_pixels_per_point = Some(ppp);
                        viewport.monitor_size = Some(screen.size());
                        raw
                    };
                    let narrow_two = Rect::from_min_size(Pos2::ZERO, egui::vec2(280.0, 230.0));
                    let mut picked_two = Vec::new();
                    let mut hit_two = None;
                    let mut out = ctx.run_ui(raw_frame(narrow_two), |ui| {
                        let notices = select_native_notices_for_height(
                            ui, narrow_two, &toasts, now, true, &theme, true, 56.0,
                            ToastCorner::TopRight, None, None, true, false, 100,
                        );
                        picked_two = notices.iter().map(|(t, e)| (t.replay_feedback_key(), t.is_screenshot(), t.until, *e)).collect();
                        hit_two = paint_ingame_toasts_scoped(
                            ui, narrow_two, &notices, &theme, true, 56.0,
                            ToastCorner::TopRight, None, None, true, false, 100,
                        );
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert_eq!(out.pixels_per_point, ppp);
                    assert_eq!(ctx.content_rect(), narrow_two);
                    assert_eq!(picked_two.len(), 2, "narrow viewport should reselect to 2 fitting cards");
                    assert!(picked_two.iter().any(|(k, _, u, _)| *k == Some(key) && *u == 14.5));
                    assert!(picked_two.iter().any(|(_, shot, u, _)| *shot && *u == 14.9));
                    let (hit_key, hit_until, hit_rect) = hit_two.expect("fully painted settled replay card admits hit");
                    assert_eq!(hit_key, key);
                    assert_eq!(hit_until, 14.5_f64.to_bits());
                    assert!(narrow_two.contains_rect(hit_rect));

                    // Single-card height cannot fit both: newest screenshot wins and
                    // no false replay hit is fabricated.
                    let narrow_one = Rect::from_min_size(Pos2::ZERO, egui::vec2(280.0, 140.0));
                    let mut picked_one = Vec::new();
                    let mut hit_one = None;
                    let mut out = ctx.run_ui(raw_frame(narrow_one), |ui| {
                        let notices = select_native_notices_for_height(
                            ui, narrow_one, &toasts, now, true, &theme, true, 56.0,
                            ToastCorner::TopRight, None, None, true, false, 100,
                        );
                        picked_one = notices.iter().map(|(t, _)| (t.is_screenshot(), t.until)).collect();
                        hit_one = paint_ingame_toasts_scoped(
                            ui, narrow_one, &notices, &theme, true, 56.0,
                            ToastCorner::TopRight, None, None, true, false, 100,
                        );
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert_eq!(picked_one, [(true, 14.9)]);
                    assert!(hit_one.is_none(), "unpainted replay must never produce a hit");

                    // Non-steam surface still denies replay activation even when visible.
                    let mut non_steam_selected_replay = false;
                    let mut non_steam_hit = None;
                    let mut out = ctx.run_ui(raw_frame(narrow_two), |ui| {
                        let notices = select_native_notices_for_height(
                            ui, narrow_two, &toasts, now, true, &theme, true, 56.0,
                            ToastCorner::TopRight, None, None, false, true, 100,
                        );
                        non_steam_selected_replay = notices.iter().any(|(t, _)| t.replay_feedback_key() == Some(key));
                        non_steam_hit = paint_ingame_toasts_scoped(
                            ui, narrow_two, &notices, &theme, true, 56.0,
                            ToastCorner::TopRight, None, None, false, true, 100,
                        );
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert!(non_steam_selected_replay, "non-Steam frame must still exercise the replay receipt");
                    assert!(non_steam_hit.is_none());
                }

                // Once the replay receipt reaches its original expiry, it disappears
                // immediately without any extended display timer.
                let after_replay: Vec<_> = visible_notices(&toasts, 14.5, true).collect();
                assert_eq!(after_replay.len(), 4);
                assert!(after_replay.iter().all(|(t, _)| t.is_screenshot()));
                assert!(visible_notices(&toasts, 14.9, false).next().is_none());
            });
        }
    }

    #[test]
    fn w53_native_help_subpage_footer_hides_select_when_focus_has_no_action() {
        let ctx = Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(960.0, 540.0));
        for keyboard in [false, true] {
            for qam_select in [None, Some(true), Some(false)] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    assert!(paint_ingame_footer_hint_strip(ui, screen, 1.0, keyboard, qam_select, None, None, false) > 0.0);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let has = |label: &str| out.shapes.iter().any(|s|
                    matches!(&s.shape, egui::Shape::Text(text) if text.galley.text() == label));
                assert_eq!(has(i18n::t!("Select")), qam_select != Some(false));
                assert_eq!(has(if keyboard { "Enter" } else { "A" }), qam_select != Some(false));
                assert!(has(i18n::t!("Back")));
            }
        }
    }

    #[test]
    fn top_left_ingame_toasts_stack_down_without_overlapping() {
        use super::super::system::notif_rules::ToastCorner;
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let t = ui::Theme::default();
        let screen = Rect::from_min_size(egui::pos2(40.0, 60.0), egui::vec2(640.0, 420.0));
        let toasts = [
            crate::app::Toast::feedback_for_test("One", "", 10.0),
            crate::app::Toast::feedback_for_test("Two", "Extra text", 10.0),
            crate::app::Toast::feedback_for_test("Three", "", 10.0),
        ];
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_ingame_toasts(ui, screen, &toasts, &t, false, 95.0, ToastCorner::TopLeft, 7.0, None, false);
        });
        textures.finish(&mut output);
        let fill = native_notice_visuals(&t, menu::is_steam_skin(&ctx)).fill;
        let cards: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == fill => Some(r.rect),
            _ => None,
        }).collect();
        assert_eq!(cards.len(), 3);
        assert_eq!(cards[0].top(), screen.top() + 20.0);
        for card in &cards {
            assert_eq!(card.left(), screen.left() + 20.0);
            assert!(screen.contains_rect(*card));
        }
        for pair in cards.windows(2) {
            assert_eq!(pair[1].top(), pair[0].bottom() + 10.0);
            assert!(!pair[1].intersects(pair[0]));
        }
    }

    #[test]
    fn w37_upper_right_four_receipts_stay_on_shade_and_clip_motion() {
        use super::super::system::notif_rules::ToastCorner;
        use crate::app::Toast;
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let t = ui::Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(960.0, 540.0));
        let panel = Rect::from_min_max(egui::pos2(600.0, 0.0), egui::pos2(960.0, 500.0));
        let strip = Rect::from_min_max(egui::pos2(600.0, 500.0), screen.max);
        let free = drawer_notice_screen(screen, false, true, Some(panel)).unwrap();
        assert!(drawer_notice_screen(screen, false, true, None).is_none());
        assert!(drawer_notice_screen(screen, true, true, Some(panel)).is_none());
        assert_eq!(drawer_notice_screen(screen, true, false, None), Some(screen));
        assert_eq!(drawer_notice_screen(screen, false, false, Some(panel)), Some(free));
        let closing = panel.translate(egui::vec2(120.0, 0.0));
        assert!(drawer_notice_screen(screen, false, true, Some(closing)).unwrap().right() > free.right());
        let too_wide = Rect::from_min_max(egui::pos2(120.0, 0.0), screen.max);
        assert!(drawer_notice_screen(screen, false, true, Some(too_wide)).is_none());
        let notices = [
            Toast::feedback_for_test("Recording saved", "", 10.0),
            Toast::feedback_for_test("Offline", "", 10.0),
            Toast::feedback_for_test("Session expired", "", 10.0),
            Toast::feedback_for_test("Group voice", "", 10.0),
        ];
        let refs = visible_notices(&notices, 7.0, false).collect::<Vec<_>>();
        assert_eq!(refs.len(), 4);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_ingame_toasts_refs(ui, free, &refs, &t, true, 40.0, ToastCorner::TopRight, None, true);
        });
        textures.finish(&mut out);
        let fill = native_notice_visuals(&t, menu::is_steam_skin(&ctx)).fill;
        let cards: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == fill => Some(r.rect),
            _ => None,
        }).collect();
        assert_eq!(cards.len(), 4);
        assert!(cards.iter().all(|r| free.contains_rect(*r) && r.right() < strip.left()));
        assert!(cards.windows(2).all(|r| r[1].top() == r[0].bottom() + INGAME_TOAST_GAP));
        assert_eq!(visible_notices(&notices, 10.0, false).count(), 0);

        // Steam's entry/exit pose moves the card horizontally. Its clipped
        // pixels must still stay outside the actionable QAM column.
        for elapsed in [150, 4_850] {
            let moving = notices.iter().map(|t| (t, elapsed)).collect::<Vec<_>>();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let _ = paint_ingame_toasts_scoped(ui, free, &moving, &t, true, 40.0,
                    ToastCorner::TopRight, None, None, true, false, 100);
            });
            textures.finish(&mut out);
            let clips = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect.width() > 200.0 && r.rect.height() >= 46.0 => Some(s.clip_rect),
                _ => None,
            }).collect::<Vec<_>>();
            assert!(!clips.is_empty());
            assert!(clips.iter().all(|clip| clip.right() <= free.right()));
        }
    }

    #[test]
    fn no_hook_all_four_corners_avoid_the_active_hud_and_stay_in_bounds() {
        use super::super::system::notif_rules::ToastCorner::*;
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(egui::pos2(31.0, 42.0), egui::vec2(320.0, 240.0));
        let toast = crate::app::Toast::feedback_for_test("Receipt", "body", 10.0);
        for corner in [TopLeft, TopRight, BottomLeft, BottomRight] {
            let y = if matches!(corner, TopLeft | TopRight) { screen.top() + 14.0 } else { screen.bottom() - 58.0 };
            let hud = Rect::from_min_size(egui::pos2(screen.left() + 16.0, y), egui::vec2(260.0, 44.0));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_ingame_toasts_refs(ui, screen, &[(&toast, 500), (&toast, 500)], &theme, true, 0.0, corner, Some(hud), false);
            });
            textures.finish(&mut out);
            let bg = native_notice_visuals(&theme, menu::is_steam_skin(&ctx)).fill;
            let cards: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == bg => Some(r.rect), _ => None
            }).collect();
            assert!(!cards.is_empty());
            assert!(cards.iter().all(|r| screen.contains_rect(*r) && !r.intersects(hud)));
            assert!(cards.windows(2).all(|r| !r[0].intersects(r[1])));
        }
    }

    #[test]
    fn w17_tall_ingame_notice_keeps_short_followers_at_both_anchors() {
        use super::super::system::notif_rules::ToastCorner::*;
        use crate::app::Toast;
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(egui::pos2(30.0, 40.0), egui::vec2(460.0, 365.0));
        let hud = Rect::from_min_size(egui::pos2(48.0, 58.0), egui::vec2(425.0, 29.0));
        let dock = Rect::from_min_max(egui::pos2(30.0, 345.0), screen.max);
        let tall = Toast::feedback_for_test(
            format!("Source: {}", "verylongunbrokenword".repeat(200)),
            "\n".repeat(80) + "正文正文正文".repeat(100).as_str(), 10.0,
        );
        let follow_a = Toast::feedback_for_test("Short A", "First", 10.0);
        let follow_b = Toast::feedback_for_test("Short B", "Second", 10.0);
        for (corner, left) in [(TopLeft, true), (BottomRight, false)] {
            for scale in [1.0, 1.5] {
                let ctx = Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut countdown = None;
                let mut out = None;
                for _ in 0..2 {
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
                    let mut frame = ctx.run_ui(raw, |ui| {
                        egui::Area::new(egui::Id::unique("critical-battery-sleep-banner"))
                            .order(egui::Order::Foreground).fade_in(false)
                            .fixed_pos(egui::pos2(60.0, 92.0))
                            .show(ui.ctx(), |ui| { ui.allocate_space(egui::vec2(360.0, 36.0)); });
                        countdown = super::super::system::power::critical_countdown_rect(ui.ctx());
                        ui.painter().rect_filled(dock, 0.0, egui::Color32::GRAY);
                        crate::shell::reserve_keyboard_rect(ui.ctx(), dock);
                        paint_ingame_toasts_refs(ui, screen, &[(&tall, 42), (&follow_a, 55), (&follow_b, 99)],
                            &theme, false, 56.0, corner, Some(hud), true);
                    });
                    textures.finish(&mut frame);
                    out = Some(frame);
                }
                let out = out.unwrap();
                let countdown = countdown.expect("synthetic countdown already painted");
                assert_eq!(out.pixels_per_point, scale);
                let fill = native_notice_visuals(&theme, menu::is_steam_skin(&ctx)).fill;
                let cards: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(r) if r.fill == fill => Some(r.rect),
                    _ => None,
                }).collect();
                assert_eq!(cards.len(), 3, "tall head must not starve two eligible short cards");
                for r in &cards {
                    assert!(screen.contains_rect(*r));
                    assert!(r.bottom() <= screen.bottom() - 56.0);
                    assert!(!r.intersects(countdown) && !r.intersects(dock) && !r.intersects(hud));
                    assert!((r.left() - if left { screen.left() + 20.0 } else { screen.right() - 360.0 }).abs() < 0.1);
                }
                assert!(cards.windows(2).all(|pair| !pair[0].intersects(pair[1])));
                assert_eq!(cards[0].center().y < cards[2].center().y, left);
                let titles = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.job.text.starts_with("Source:")
                        || t.galley.job.text.starts_with("Short ") => Some(t),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(titles.len(), 3);
                assert!(titles[0].galley.elided && titles[0].galley.rows.len() <= 2);
                assert_eq!(titles[0].galley.job.wrap.overflow_character, Some('…'));
                assert_eq!(titles[1].galley.job.text, "Short A");
                assert_eq!(titles[2].galley.job.text, "Short B");
                assert!(!titles[1].galley.elided && !titles[2].galley.elided);
            }
        }
    }

    #[test]
    fn w26_native_notice_steam_palette_and_rounding_ignore_base_theme_in_shapes_and_mesh() {
        use super::super::{steam_skin::SpPalette, system::notif_rules::ToastCorner};
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(640.0, 420.0));
        let toast = crate::app::Toast::feedback_for_test("Fixture title", "Fixture body", 10.0);
        for theme in [ui::Theme::default(), ui::Theme::daylight()] {
            for steam in [true, false] {
                let ctx = Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let _ = paint_ingame_toasts_scoped(ui, screen, &[(&toast, 500)], &theme,
                        false, 0.0, ToastCorner::TopLeft, None, None, steam, true, 100);
                });
                textures.finish(&mut out);
                let (fill, border, title, body, accent, radius) = if steam {
                    (SpPalette::GREYNEUTRAL_6, SpPalette::GREYNEUTRAL_8,
                     SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_12, SpPalette::BLUE_8,
                     egui::CornerRadius::same(4))
                } else {
                    (egui::Color32::from_rgba_unmultiplied(theme.raised.r(), theme.raised.g(), theme.raised.b(), 242),
                     theme.border, theme.text, theme.text_dim, theme.accent, theme.corner())
                };
                let cards: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.fill == fill && r.rect.width() > 100.0 => Some(r),
                    _ => None,
                }).collect();
                assert_eq!(cards.len(), 1);
                assert_eq!(cards[0].corner_radius, radius);
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                    if r.stroke.color == border && r.rect.width() > 100.0 && r.corner_radius == radius)));
                let mesh = ctx.tessellate(out.shapes, out.pixels_per_point);
                for color in [fill, border, title, body, accent] {
                    assert!(mesh.iter().any(|p| match &p.primitive {
                        egui::epaint::Primitive::Mesh(m) => m.vertices.iter().any(|v| v.color == color),
                        _ => false,
                    }), "missing native notice mesh color {color:?}, steam={steam}");
                }
            }
        }
    }

    #[test]
    fn w17_ingame_notice_bounds_reject_no_room_instead_of_painting_over_footer() {
        use super::super::system::notif_rules::ToastCorner;
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(300.0, 150.0));
        let covers = Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(280.0, 122.0));
        let toast = crate::app::Toast::feedback_for_test("Nothing should appear", "", 10.0);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_ingame_toasts_refs(ui, screen, &[(&toast, 600)], &ui::Theme::default(),
                false, 70.0, ToastCorner::BottomLeft, Some(covers), false);
        });
        textures.finish(&mut out);
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == "Nothing should appear")));
        let (lo, hi) = ingame_notice_vertical_bounds(screen, 70.0, 20.0, 260.0, [Some(covers), None, None]);
        assert!(hi - lo < 46.0);
    }

    #[test]
    fn m43b_native_toast_text_scale_shapes_and_budgets_same_dpr() {
        use super::super::system::notif_rules::ToastCorner;
        use crate::app::Toast;

        let drawer_ctx = Context::default();
        let passive_ctx = Context::default();
        let mut drawer_textures = crate::test_textures::FrameTextures::default();
        let mut passive_textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&drawer_ctx);
        ui::install_fonts(&passive_ctx);
        let theme = ui::Theme::default();
        let copy = "A synthetic notification title requiring real wrapping";
        let body = "Independent detail about a synthetic event that wraps on a narrow card";
        let entries = [
            Toast::feedback_for_test(copy, body, 10.0),
            Toast::feedback_for_test("Completion", "Second receipt", 10.0),
            Toast::feedback_for_test("Screenshot", "Third receipt", 10.0),
            Toast::chat_for_test("PrivateSender", "PrivateBody", 10.0),
        ];
        let render = |ctx: &Context, textures: &mut crate::test_textures::FrameTextures,
                      scale, height, corner, now, private| {
            let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(340.0, height));
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.25);
            let focus_id = egui::Id::unique("m43b_toast_focus_witness");
            let mut witness = None;
            let mut out = ctx.run_ui(raw, |ui| {
                ui.interact(Rect::from_min_size(screen.min, egui::vec2(8.0, 8.0)),
                            focus_id, egui::Sense::click()).request_focus();
                let picked = select_native_notices_for_height(
                    ui, screen, &entries, now, false, &theme, private, 0.0, corner,
                    None, None, true, true, scale,
                );
                let expected = ingame_notice_frame_geometry(ui, screen, 0.0, corner, None, None)
                    .map_or(0, |(card_w, _, lo, hi, _)| {
                        let layouts = measure_ingame_notice_layouts(
                            ui.painter(), &picked, private, card_w - 38.0,
                            &native_notice_visuals(&theme, true), scale,
                        );
                        ingame_notice_fit_count(&picked, &layouts, hi - lo,
                            super::super::steam_skin_overlay::policy_toast_anchor(corner), true, true)
                    });
                let _ = paint_native_notice_stack(ui, screen, &entries, now, false, &theme,
                    private, 0.0, corner, None, None, true, true, scale);
                witness = Some((expected, ui.memory(|m| m.focused()) == Some(focus_id)));
            });
            textures.finish(&mut out);
            assert_eq!(out.pixels_per_point, 1.25);
            let (expected, focused) = witness.expect("actual native notice paint pass");
            assert!(focused, "notification painter must not take focus");
            let fill = native_notice_visuals(&theme, true).fill;
            let cards = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == fill => Some(rect.rect),
                _ => None,
            }).collect::<Vec<_>>();
            let text = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => {
                    let section = text.galley.job.sections.first()?;
                    Some((text.galley.job.text.clone(), section.format.font_id.clone(),
                          text.galley.rows.len(), text.galley.elided))
                }
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(cards.len(), expected, "height fit and actual painted cards diverged");
            assert!(cards.iter().all(|r| screen.contains_rect(*r)));
            (cards, text)
        };
        // Give the wrapping check enough room for the entire 150% stack:
        // otherwise the older toast may correctly keep two title rows but
        // fit only one body row. Test height pressure separately below.
        let wrapping_height = 520.0;
        for scale in [100, 150] {
            let drawer = render(&drawer_ctx, &mut drawer_textures, scale, wrapping_height,
                                ToastCorner::TopLeft, 7.0, false);
            let passive = render(&passive_ctx, &mut passive_textures, scale, wrapping_height,
                                 ToastCorner::TopLeft, 7.0, false);
            assert_eq!(drawer, passive);
            assert_eq!(drawer.0.len(), entries.len(), "wrapping fixture must fit all notices");
            let font_factor = f32::from(scale) / 100.0;
            assert!(drawer.1.iter().any(|(t, font, rows, _)| t == copy && *rows > 1
                && *font == ui::widgets::font_semibold(15.0 * font_factor)));
            assert!(drawer.1.iter().any(|(t, font, rows, _)| t == body && *rows > 1
                && *font == ui::widgets::font(13.5 * font_factor)));

            let drawer = render(&drawer_ctx, &mut drawer_textures, scale, 202.0,
                                ToastCorner::BottomRight, 7.0, true);
            let passive = render(&passive_ctx, &mut passive_textures, scale, 202.0,
                                 ToastCorner::BottomRight, 7.0, true);
            assert_eq!(drawer, passive);
            assert_eq!(drawer.0.len(), if scale == 100 { 3 } else { 2 });
            assert!(drawer.0.iter().all(|r| r.right() == 320.0));
            assert!(drawer.1.iter().all(|(copy, ..)| !copy.contains("Private")));
        }
        let expired = render(&passive_ctx, &mut passive_textures, 150, 235.0,
                             ToastCorner::BottomRight, 10.0, true);
        assert!(expired.0.is_empty() && expired.1.is_empty());
        assert!(entries.iter().all(|t| t.until == 10.0));
    }

    #[test]
    fn w17_private_ingame_notice_is_redacted_before_shaping_and_keeps_deadline() {
        use super::super::system::notif_rules::ToastCorner;
        use crate::app::Toast;
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(460.0, 340.0));
        let now = 7.0;
        let entries = [
            Toast::chat_for_test("Sealedsender123", "Sealedmessage456".repeat(50), 10.0),
            Toast::feedback_for_test("New message", "Legacysealed789".repeat(50), 10.0),
        ];
        let refs = visible_notices(&entries, now, false).collect::<Vec<_>>();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_ingame_toasts_refs(ui, screen, &refs, &ui::Theme::default(),
                true, 50.0, ToastCorner::TopLeft, None, true);
        });
        textures.finish(&mut out);
        let copy = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(copy, ["New message", i18n::tr_dyn("New chat messages").as_str()]);
        assert!(copy.iter().all(|text| !text.to_lowercase().contains("sealed")));
        assert_eq!((entries[0].until, entries[1].until), (10.0, 10.0));
        assert_eq!(visible_notices(&entries, 10.0, false).count(), 0);
        assert_eq!(ingame_notice_opacity(0, true), 1.0);
        assert_eq!(ingame_notice_opacity(NOTICE_MS, true), 0.0);
        assert!(ingame_notice_opacity(0, false) < 1.0);
    }

    #[test]
    fn w17_footer_hints_follow_real_tab_and_f2_keyboard_edges() {
        let qam_hints = ingame_keyboard_footer_hints(true);
        assert!(qam_hints.contains(&("Tab", i18n::t!("Next"))));
        assert!(qam_hints.contains(&("F2", i18n::t!("Quick Access"))));
        assert!(!ingame_keyboard_footer_hints(false).iter().any(|&(key, _)| key == "Tab"));
        for (key, expected) in [(egui::Key::Tab, Press::Rb), (egui::Key::F2, Press::QuickAccess)] {
            let raw = egui::RawInput { events: vec![egui::Event::Key {
                key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
            }], ..Default::default() };
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut observed = Vec::new();
            let mut out = ctx.run_ui(raw, |ui| {
                observed.push(input::keyboard(ui.ctx(), false));
            });
            textures.finish(&mut out);
            assert!(!observed.is_empty());
            for keys in observed {
                assert_eq!(keys, [expected]);
            }
        }
    }

    #[test]
    fn w17_notice_budget_reserves_short_text_but_never_invents_room() {
        assert_eq!(ingame_notice_budget(188.0, 46.0, [(46.0, Some(59.0)); 2].into_iter()), 50.0);
        // A candidate that physically exceeds this budget must be skipped;
        // the following minimum can still be placed against the unchanged cursor.
        assert_eq!(ingame_notice_budget(70.0, 75.0, [(46.0, Some(59.0))].into_iter()), 70.0);
        assert_eq!(ingame_notice_budget(70.0, 46.0, [].into_iter()), 70.0);
    }

    #[test]
    fn bridge_retry_enforces_cooldown_and_resets_after_recovery() {
        let mut retry = BridgeRetry::default();
        let t0 = Instant::now();
        assert!(!retry.should_retry(t0));

        // First failure schedules cooldown and emits one warning.
        assert!(retry.on_failure(t0));
        assert!(!retry.should_retry(t0 + Duration::from_secs(1)));
        assert!(retry.should_retry(t0 + BRIDGE_RETRY_COOLDOWN));

        // Repeated failure while InputPlumber is still down suppresses duplicate toasts.
        assert!(!retry.on_failure(t0 + BRIDGE_RETRY_COOLDOWN));
        assert!(!retry.should_retry(t0 + BRIDGE_RETRY_COOLDOWN + Duration::from_millis(500)));
        assert!(retry.should_retry(t0 + BRIDGE_RETRY_COOLDOWN * 2));

        // Successful restart clears cooldown and re-arms warning for future faults.
        retry.on_started();
        assert!(!retry.should_retry(t0 + BRIDGE_RETRY_COOLDOWN * 3));
        assert!(retry.on_failure(t0 + BRIDGE_RETRY_COOLDOWN * 3));
    }

    #[test]
    fn layer_ppp_and_input_event_scaling_match_150_percent_logical_viewport() {
        assert!((ODIN_LAYER_PPP - 1.5).abs() < f32::EPSILON);
        assert_eq!((1920.0 / ODIN_LAYER_PPP, 1080.0 / ODIN_LAYER_PPP), (1280.0, 720.0));

        let moved = scale_input_event(egui::Event::PointerMoved(Pos2::new(960.0, 540.0)), ODIN_LAYER_PPP);
        assert_eq!(moved, egui::Event::PointerMoved(Pos2::new(640.0, 360.0)));

        let click = scale_input_event(
            egui::Event::PointerButton {
                pos: Pos2::new(150.0, 300.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            ODIN_LAYER_PPP,
        );
        assert_eq!(
            click,
            egui::Event::PointerButton {
                pos: Pos2::new(100.0, 200.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }
        );
    }

    #[test]
    fn w53_ingame_guide_same_batch_dedupes_toggle_and_blocks_toggle_osk_reopen() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, deck_preview: true, ..Default::default() };
        bp.skin.set_skin(super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
        let policy = nav_sound::PlaybackPolicy { ui_nav_sounds: true, do_not_disturb: false,
            system_muted: false, volume_percent: Some(80) };
        let mut clock = None;
        let mut route = |bp: &mut BigPicture, presses: &[(Press, bool)], now| {
            let mut guide = NativeGuideBatch::new(bp, presses);
            let mut open_cued = false;
            let (_, cues) = nav_sound::record_test_cues(|| {
                for &(press, keyboard) in presses {
                    if native_report_blocks_menu(press, bp.quick_access.as_ref()
                        .is_some_and(quick_access::QuickAccess::report_owns_input)) { continue; }
                    if press == Press::Guide {
                        guide.route(bp, &ctx, keyboard, true, now, false, &mut clock, &mut open_cued, policy);
                    } else if let Some(m) = &mut bp.menu {
                        m.input_for_frame(&[(press, keyboard)], now, policy);
                    } else if let Some(qa) = &mut bp.quick_access {
                        qa.input(&[(press, keyboard)], now);
                    }
                }
            });
            cues
        };
        let double = [(Press::Guide, false), (Press::Guide, false)];
        let fresh = [(Press::Guide, false)];
        let closing = |bp: &BigPicture| bp.menu.as_ref().is_some_and(|m| m.wants_guide_reopen(&fresh));
        bp.open_menu(1.0);
        assert_eq!(route(&mut bp, &double, 1.1), vec![nav_sound::Cue::Back]);
        assert!(closing(&bp));
        assert!(route(&mut bp, &[(Press::Guide, false), (Press::ToggleOsk, false)], 1.2).is_empty());
        assert!(closing(&bp), "same-batch chord cannot reverse closing");
        assert_eq!(route(&mut bp, &fresh, 1.3), vec![nav_sound::Cue::Confirm]);
        assert!(bp.menu.is_some() && !closing(&bp), "fresh later batch may reverse smoothly");
        bp.menu = None;
        assert_eq!(route(&mut bp, &double, 1.4), vec![nav_sound::Cue::Confirm]);
        assert!(bp.menu.is_some() && !closing(&bp), "same-batch second Guide may not immediately close");

        bp.menu = None;
        let mut qam = quick_access::QuickAccess::new(1.5, quick_access::Section::System);
        qam.w53_test_open_report_editor(0);
        bp.quick_access = Some(qam);
        assert!(route(&mut bp, &[(Press::Guide, false), (Press::Start, false)], 1.6).is_empty());
        assert!(bp.menu.is_none() && bp.quick_access.as_ref().unwrap().report_owns_input());
        let _ = route(&mut bp, &[(Press::QuickAccess, false)], 1.7);
        assert!(bp.menu.is_none() && bp.quick_access.as_ref().unwrap().is_closing());
    }

    #[test]
    fn drawer_open_timestamp_respects_instant_menus() {
        let now = 12.5_f64;
        assert_eq!(drawer_open_timestamp(now, false), now);
        let snapped = drawer_open_timestamp(now, true);
        assert!(now - snapped >= 1.0);
    }

    #[test]
    fn w28_native_drawer_clock_changes_only_for_an_accepted_new_side() {
        use NativeDrawerSide::{Guide, Qam};
        let mut clock = None;
        assert_eq!(native_drawer_side(false, false), None);
        assert_eq!(native_drawer_side(true, true), None);
        assert_eq!(native_drawer_side(true, false), Some(Guide));
        assert_eq!(native_drawer_side(false, true), Some(Qam));
        assert!(commit_drawer_open(&mut clock, None, Some(Guide), Guide,
            drawer_open_timestamp(10.0, false)));
        assert_eq!(clock, Some(10.0));
        assert!(!commit_drawer_open(&mut clock, Some(Guide), Some(Guide), Guide, 11.0));
        assert!(!commit_drawer_open(&mut clock, Some(Guide), Some(Guide), Qam, 11.0));
        assert!(!commit_drawer_open(&mut clock, Some(Guide), None, Qam, 11.0));
        assert_eq!(clock, Some(10.0));
        assert!(commit_drawer_open(&mut clock, Some(Guide), Some(Qam), Qam, 11.0));
        assert_eq!(clock, Some(11.0));
        assert!(commit_drawer_open(&mut clock, Some(Qam), Some(Guide), Guide, 11.125));
        assert_eq!(clock, Some(11.125));
        let snapped = drawer_open_timestamp(12.0, true);
        assert!(commit_drawer_open(&mut clock, Some(Guide), Some(Qam), Qam, snapped));
        assert!(12.0 - clock.unwrap() >= 1.0);
    }

    #[test]
    fn w28_download_popup_scanout_requires_current_verified_blocked_route() {
        let game = DownloadPopupScanoutScope { owner: 7, login_epoch: 8, app: 100, revision: 9 };
        let check = |active, playing, current, connected, dedicated, suppressed| {
            download_popup_scanout_scope_for(active, playing, current, connected, dedicated, suppressed)
        };
        assert_eq!(check(true, Playback::Steam(100), Some(game), false, true, true), Some(game));
        assert_eq!(check(false, Playback::Steam(100), Some(game), false, true, true), None);
        assert_eq!(check(true, Playback::Steam(100), Some(game), true, true, true), None);
        assert_eq!(check(true, Playback::Steam(100), Some(game), false, true, false), None);
        assert_eq!(check(true, Playback::Steam(100), Some(game), false, false, true), None);
        assert_eq!(check(true, Playback::Idle, Some(game), false, true, true), None);
        assert_eq!(check(true, Playback::Multiple, Some(game), false, true, true), None);
        assert_eq!(check(true, Playback::Steam(100), None, false, true, true), None);
        assert_eq!(check(true, Playback::Steam(101), Some(game), false, true, true), None);
        assert_eq!(check(true, Playback::Steam(100), Some(DownloadPopupScanoutScope { owner: 0, ..game }),
            false, true, true), None);
        assert_eq!(check(true, Playback::Steam(100), Some(DownloadPopupScanoutScope { login_epoch: 0, ..game }),
            false, true, true), None);
        assert_eq!(check(true, Playback::Steam(100), Some(DownloadPopupScanoutScope { revision: 0, ..game }),
            false, true, true), None);
        let new_game = DownloadPopupScanoutScope { revision: 10, ..game };
        assert_eq!(check(true, Playback::Steam(100), Some(new_game), false, true, true), Some(new_game));
        assert_ne!(new_game, game);
        assert_eq!(check(true, Playback::Steam(100), Some(new_game), true, true, true), None);
    }

    fn w19_audible_drawer_policy() -> nav_sound::PlaybackPolicy {
        nav_sound::PlaybackPolicy {
            ui_nav_sounds: true, do_not_disturb: false, system_muted: false, volume_percent: Some(35),
        }
    }

    #[test]
    fn w19_odin_nav_audio_blocks_every_individual_gate_before_enqueue() {
        use nav_sound::Cue;
        let enabled = w19_audible_drawer_policy();
        let cases = [
            (nav_sound::PlaybackPolicy { ui_nav_sounds: false, ..enabled }, true),
            (nav_sound::PlaybackPolicy { do_not_disturb: true, ..enabled }, true),
            (nav_sound::PlaybackPolicy { system_muted: true, ..enabled }, true),
            (nav_sound::PlaybackPolicy { volume_percent: Some(0), ..enabled }, true),
            (nav_sound::PlaybackPolicy { volume_percent: None, ..enabled }, true),
            (enabled, false),
        ];
        for (source, owned) in cases {
            let mut used = false;
            let policy = drawer_sound_policy(source, owned);
            for cue in [Cue::Confirm, Cue::Back, Cue::TabSwitch] {
                play_drawer_cue_once(&mut used, cue, policy, |_, _| panic!("unowned or quiet cue enqueued"));
                used = false;
            }
        }
    }

    #[test]
    fn w19_odin_nav_audio_open_and_rail_cues_do_not_duplicate_or_replay() {
        use nav_sound::Cue;
        let policy = drawer_sound_policy(w19_audible_drawer_policy(), true);
        let mut opened = false;
        let mut switched = false;
        let mut queued = Vec::new();
        let mut fake_enqueue = |cue, current| {
            assert_eq!(current, policy);
            queued.push(cue);
            true
        };
        for _ in 0..2 {
            play_drawer_cue_once(&mut opened, Cue::Confirm, policy, &mut fake_enqueue);
            play_drawer_cue_once(&mut switched, Cue::TabSwitch, policy, &mut fake_enqueue);
        }
        assert_eq!(queued, vec![Cue::Confirm, Cue::TabSwitch]);

        let mut went_private = false;
        play_drawer_cue_once(&mut went_private, Cue::Confirm, nav_sound::PlaybackPolicy::SILENT, |_, _| false);
        play_drawer_cue_once(&mut went_private, Cue::Confirm, policy, |_, _| panic!("old opening replayed"));
    }

    #[test]
    fn w19_odin_nav_audio_independent_context_has_no_old_permission() {
        let root = Context::default();
        let drawer = Context::default();
        let mut root_textures = crate::test_textures::FrameTextures::default();
        let mut drawer_textures = crate::test_textures::FrameTextures::default();
        let enabled = w19_audible_drawer_policy();
        let mut root_checks = Vec::new();
        let mut drawer_checks = Vec::new();
        let mut root_out = root.run_ui(egui::RawInput::default(), |ui| {
            nav_sound::set_input_policy(ui.ctx(), enabled);
            let root_before = nav_sound::input_policy(ui.ctx());
            let mut drawer_out = drawer.run_ui(egui::RawInput::default(), |drawer_ui| {
                let ctx = drawer_ui.ctx();
                let drawer_before = nav_sound::input_policy(ctx);
                let mute = nav_sound::mute_input_scope(ctx);
                let muted = nav_sound::set_input_policy(ctx, enabled);
                drop(mute);
                drawer_checks.push((drawer_before, muted, nav_sound::input_policy(ctx)));
            });
            drawer_textures.finish(&mut drawer_out);
            root_checks.push((root_before, nav_sound::input_policy(ui.ctx())));
        });
        root_textures.finish(&mut root_out);
        assert!(!root_checks.is_empty() && !drawer_checks.is_empty());
        for (root_before, root_after) in root_checks {
            assert_eq!(root_before, enabled);
            assert_eq!(root_after, enabled);
        }
        for (drawer_before, muted, drawer_after) in drawer_checks {
            assert_eq!(drawer_before, nav_sound::PlaybackPolicy::SILENT);
            assert_eq!(muted, nav_sound::PlaybackPolicy::SILENT);
            assert_eq!(drawer_after, nav_sound::PlaybackPolicy::SILENT);
        }
    }

    #[test]
    fn ingame_toast_layer_gate_requires_active_game_no_vk_overlay_and_nonempty_toasts() {
        // Active Steam game, no vk_overlay, non-empty toasts, Odin session, not scanout-suppressed -> show toast layer.
        assert!(should_show_ingame_toast_layer(
            true,
            Playback::Steam(553420),
            false,
            false,
            false,
            true,
            false,
            true,
            false,
        ));
        // vk_overlay connected -> vk_overlay draws its own HUD toasts, never spawn odin_layer.
        assert!(!should_show_ingame_toast_layer(
            true,
            Playback::Steam(553420),
            false,
            false,
            true,
            true,
            true,
            true,
            false,
        ));
        // Dedicated DRM direct scanout session -> suppress passive Steam/Chat toasts.
        assert!(!should_show_ingame_toast_layer(
            true,
            Playback::Steam(553420),
            false,
            false,
            false,
            true,
            false,
            true,
            true,
        ));
        // Explicit user-initiated Feedback toast (e.g. screenshot receipt) bypasses direct-scanout suppression when vk_overlay is absent.
        assert!(should_show_ingame_toast_layer(
            true,
            Playback::Steam(553420),
            false,
            false,
            false,
            true,
            true,
            true,
            true,
        ));
        // Idle (Big Picture), paused, probe, empty toasts, or non-Odin session -> never spawn.
        assert!(!should_show_ingame_toast_layer(true, Playback::Idle, false, false, false, true, true, true, false));
        assert!(!should_show_ingame_toast_layer(true, Playback::Steam(553420), true, false, false, true, true, true, false));
        assert!(!should_show_ingame_toast_layer(true, Playback::Steam(553420), false, true, false, true, true, true, false));
        assert!(!should_show_ingame_toast_layer(true, Playback::Steam(553420), false, false, false, false, false, true, false));
        assert!(!should_show_ingame_toast_layer(true, Playback::Steam(553420), false, false, false, true, true, false, false));
        assert!(!should_show_ingame_toast_layer(false, Playback::Steam(553420), false, false, false, true, true, true, false));
    }

    #[test]
    fn w52_recording_feedback_does_not_create_its_own_cover_or_block_next_replay() {
        use crate::app::{ReplayFeedbackKey, Toast};
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 11;
        state.launch_epoch = 44;
        state.playing = Some(22);
        state.playing_revision = 33;
        let target = super::super::ReplayQueueTarget {
            scope: super::super::RecordingScope {
                account: 11, app_id: 22, session: 33, output: "synthetic-output".into(),
            },
            launch_epoch: 44, login_generation: 55, game_instance: 66,
        };
        let manual = super::super::ManualTransitionToast {
            scope: target.scope.clone(), login_epoch: 44, started: true,
            title: "Synthetic first frame", until: 10.0,
        };
        let first = Toast::feedback_for_test(manual.title, "", manual.until);
        let saved = Toast::replay_feedback_for_test(
            ReplayFeedbackKey::new(11, 22, 33, 44, 77), "Synthetic saved", "1500 ms", 10.0);
        let next = Toast::replay_feedback_for_test(
            ReplayFeedbackKey::new(11, 22, 33, 44, 78), "Synthetic saved", "1700 ms", 11.0);
        let candidates = |items: &[Toast], now, target| standalone_toast_candidates(
            items, now, &state, target, Some(&manual));
        let map_layer = |(visible, feedback), scanout| should_show_ingame_toast_layer(
            true, Playback::Steam(22), false, false, false, visible, feedback, true, scanout);
        for items in [&[first][..], &[saved, next][..]] {
            for scanout in [false, true] {
                assert!(!map_layer(candidates(items, 6.0, Some(&target)), scanout));
                // Losing the live capture scope is not permission to hide a
                // card; the original independent passive-layer route returns.
                assert!(map_layer(candidates(items, 6.0, None), scanout));
            }
            // Nothing consumes, retimes or changes the original notification.
            assert!(items.iter().all(|item| item.until >= 10.0));
        }
        // A subsequent real queue edge remains admissible while the same
        // uncovered native state and actual producer identity stay live.
        // The existing queue rejects it once a true cover retires the scope.
        let mut native = GameMenu::default();
        let mut queue = super::super::ReplayQueueOwner::default();
        queue.publish(Some(target.clone()));
        let t0 = Instant::now();
        let initial = queue.stamp(t0).unwrap();
        assert!(queue.admit(&initial, Some(&target), t0));
        let later = t0 + Duration::from_secs(2);
        assert!(native.recording_uncovered());
        queue.publish(Some(target.clone()));
        let fresh = queue.stamp(later).unwrap();
        assert!(queue.admit(&fresh, Some(&target), later));
        let later = later + Duration::from_secs(2);
        let obstructed = queue.stamp(later).unwrap();
        native.paused = true;
        assert!(!native.recording_uncovered());
        queue.publish(None);
        assert!(!queue.admit(&obstructed, None, later));
        let saved = Toast::replay_feedback_for_test(
            ReplayFeedbackKey::new(11, 22, 33, 44, 79), "Synthetic saved", "", 10.0);
        let unrelated = Toast::feedback_for_test("Synthetic other feedback", "", 10.0);
        assert!(map_layer(candidates(&[saved, unrelated], 6.0, Some(&target)), true));
        let ordinary = Toast::chat_for_test("Synthetic ordinary notice", "", 10.0);
        assert!(map_layer(candidates(&[ordinary], 6.0, Some(&target)), false));
        let lookalike = Toast::feedback_for_test(manual.title, "", 10.1);
        assert!(map_layer(candidates(&[lookalike], 6.0, Some(&target)), true));
        // Expiry, a replaced owner/login/game/output or lost live scope
        // cannot carry the pre-move exception into the post-draw decision.
        let mut changed = target.clone();
        changed.scope.output = "other-output".into();
        assert!(same_recording_feedback_target(Some(&target), Some(&changed)).is_none());
        changed = target.clone();
        changed.login_generation += 1;
        assert!(same_recording_feedback_target(Some(&target), Some(&changed)).is_none());
        changed = target.clone();
        changed.game_instance += 1;
        assert!(same_recording_feedback_target(Some(&target), Some(&changed)).is_none());
        assert!(same_recording_feedback_target(Some(&target), None).is_none());
        assert_eq!(same_recording_feedback_target(Some(&target), Some(&target)), Some(&target));
        for key in [
            ReplayFeedbackKey::new(11, 22, 32, 44, 77),
            ReplayFeedbackKey::new(11, 22, 33, 43, 77),
            ReplayFeedbackKey::new(12, 22, 33, 44, 77),
            ReplayFeedbackKey::new(11, 23, 33, 44, 77),
        ] {
            let stale = Toast::replay_feedback_for_test(key, "Synthetic old save", "", 10.0);
            assert!(map_layer(candidates(&[stale], 6.0, Some(&target)), true));
        }
        let expired = Toast::feedback_for_test(manual.title, "", 10.0);
        assert!(!map_layer(candidates(&[expired], 10.0, Some(&target)), true));
        let mut closed = manual;
        closed.started = false;
        let stop = Toast::feedback_for_test(closed.title, "", closed.until);
        assert_eq!(standalone_toast_candidates(&[stop], 6.0, &state, Some(&target),
            Some(&closed)), (true, true));
    }

    #[test]
    fn native_notice_elapsed_shares_root_deadline_and_rejects_invalid_clock() {
        let until = 105.0;
        for (now, expected) in [
            (99.5, None),
            (100.0, Some(0)),
            (100.5, Some(500)),
            (104.5, Some(4500)),
            (105.0, None),
            (105.5, None),
            (f64::NAN, None),
            (f64::INFINITY, None),
        ] {
            assert_eq!(notice_elapsed(until, now), expected);
            assert_eq!(notice_elapsed(until, now),
                crate::shell::steam_notice_elapsed_deadline(until, now));
        }
        assert_eq!(notice_elapsed(f64::NAN, 100.0), None);
    }

    #[test]
    fn m27v_worker_keeps_earliest_notice_expiry_and_rearms_on_real_ready() {
        use crate::app::Toast;
        let cards = [
            Toast::feedback_for_test("First", "", 105.0),
            Toast::feedback_for_test("Second", "", 109.5),
        ];
        let start = Instant::now();
        let mut clock = NoticeClock { root: 104.75, sampled: start };
        let ms = Duration::from_millis;
        let mut wait = |elapsed, drawable| {
            let now = clock.sample(104.75, start + ms(elapsed));
            let visible: Vec<_> = visible_notices(&cards, now, false).collect();
            native_notice_wait(&visible, true, false, drawable)
        };
        let mut armed = None;
        let expiry = start + ms(250);
        assert_eq!(next_layer_wake(&mut armed, start, wait(0, false)), Some(expiry));
        let ready = start + ms(125);
        assert_eq!(next_layer_wake(&mut armed, ready, wait(125, false)), None);
        let active = wait(125, true).unwrap();
        assert!(active > Duration::ZERO && active < ms(17));
        assert_eq!(next_layer_wake(&mut armed, ready, Some(active)), Some(ready + active));
        // Both expiries pass while covered; a later Ready starts no timer.
        assert_eq!(wait(4_750, true), None);
        assert_eq!(next_layer_wake(&mut armed, start + ms(4_750), None), None);
        assert_eq!(armed, None);
    }

    #[test]
    fn parked_clock_preserves_original_fade_and_expires_each_notice() {
        use crate::app::Toast;
        let at = Instant::now();
        let mut clock = NoticeClock { root: 100.0, sampled: at };
        assert_eq!(notice_elapsed(105.0, clock.sample(100.0, at)), Some(0));
        assert_eq!(notice_elapsed(105.0, clock.sample(100.0, at + Duration::from_millis(125))), Some(125));
        assert_eq!(notice_elapsed(105.0, clock.sample(105.5, at + Duration::from_secs(1))), None);
        let cards = [Toast::feedback_for_test("New message", "secret", 110.0),
            Toast::chat_for_test("other", "secret", 110.0)];
        let visible: Vec<_> = visible_notices(&cards, 106.0, true).collect();
        assert_eq!(visible.len(), 1);
        assert_eq!(notice_copy(visible[0].0, true).1, "");
        assert_eq!(notice_copy(&cards[1], true).1, "");
        assert!(visible_notices(&cards, 110.0, false).next().is_none());
    }

    #[test]
    fn emulated_device_maps_exhaustively_to_armada_targets_and_skips_noop_switch() {
        use client::pads::emulation::EmulatedDevice;
        use controller_target::ArmadaControllerTarget;

        assert_eq!(emulated_to_armada_target(EmulatedDevice::DeckUhid), ArmadaControllerTarget::DeckUhid);
        assert_eq!(emulated_to_armada_target(EmulatedDevice::XboxSeries), ArmadaControllerTarget::XboxSeries);
        assert_eq!(emulated_to_armada_target(EmulatedDevice::Xbox360), ArmadaControllerTarget::Xb360);
        assert_eq!(emulated_to_armada_target(EmulatedDevice::DualSense), ArmadaControllerTarget::Ds5);

        assert!(!should_apply_game_virtual_target(
            ArmadaControllerTarget::DeckUhid,
            ArmadaControllerTarget::DeckUhid,
        ));
        assert!(should_apply_game_virtual_target(
            ArmadaControllerTarget::Ds5,
            ArmadaControllerTarget::DeckUhid,
        ));
        assert!(should_apply_game_virtual_target(
            ArmadaControllerTarget::Xb360,
            ArmadaControllerTarget::DeckUhid,
        ));
    }

    #[test]
    fn toast_overlay_idle_and_expired_suppression_guard() {
        let live = crate::app::Toast::feedback_for_test("Achievement", "Unlocked", 20.0);
        let expired = crate::app::Toast::feedback_for_test("Old", "Expired", 5.0);

        // Idle playback never spawns a toast overlay even with live toasts (W15.04).
        assert!(!can_open_toast_overlay(Playback::Idle, std::slice::from_ref(&live), 10.0));
        // Empty toast queue never spawns a toast overlay.
        assert!(!can_open_toast_overlay(Playback::Steam(553420), &[], 10.0));
        // Only expired toasts never spawn a toast overlay.
        assert!(!can_open_toast_overlay(
            Playback::Steam(553420),
            std::slice::from_ref(&expired),
            10.0,
        ));
        // Active game with at least one unexpired toast is allowed.
        assert!(can_open_toast_overlay(
            Playback::Steam(553420),
            &[expired, live],
            10.0,
        ));
    }

    #[test]
    fn multi_page_close_teardown_resets_drawer_surface_and_queues() {
        let mut sheet = BigPicture::game_drawer();
        assert_eq!(sheet.surface, PictureSurface::Drawer);
        assert!(drawer_should_close(false, true, sheet.surface, false, false));
        assert!(!drawer_should_close(false, true, sheet.surface, true, false));

        // Transition into multi-page navigation inside the in-game drawer (W15.03).
        sheet.switch_tab(Tab::Library, 0.1, true);
        sheet.open(Page::Settings, 0.2);
        sheet.queued.push(Press::B);
        assert_eq!(sheet.surface, PictureSurface::Pages);
        assert!(!drawer_should_close(false, sheet.active, sheet.surface, false, false));

        // Backing out to close sets active=false -> drawer must tear down immediately.
        sheet.back(0.3);
        assert!(sheet.active);
        sheet.back(0.4);
        assert!(!sheet.active);
        assert!(drawer_should_close(false, sheet.active, sheet.surface, false, false));

        // Teardown reset restores clean Drawer surface and drops queued input.
        reset_drawer_sheet_on_close(&mut sheet);
        assert_eq!(sheet.surface, PictureSurface::Drawer);
        assert!(sheet.menu.is_none());
        assert!(sheet.quick_access.is_none());
        assert!(sheet.queued.is_empty());
        assert!(sheet.stack.is_empty());
        assert!(!sheet.active);
    }

    #[test]
    fn overlay_panel_status_formats_pinned_and_clamps_opacity() {
        let pinned = format_overlay_panel_status(true, 0.85);
        assert!(pinned.contains("85%"));
        assert!(pinned.contains(i18n::t!("Overlay panels")));
        assert!(pinned.contains(i18n::t!("Pinned over game")));

        let clamped_low = format_overlay_panel_status(false, 0.05);
        assert!(clamped_low.contains("20%"));
        assert!(!clamped_low.contains(i18n::t!("Pinned over game")));

        let nan_fallback = format_overlay_panel_status(false, f32::NAN);
        assert!(nan_fallback.contains("100%"));

        let rec = format_overlay_panel_status_with_recording(true, 0.80, Some(crate::overlay::RecordingHud::Manual { elapsed: Some(125) }));
        assert!(rec.contains("80%"));
        assert!(rec.contains(i18n::t!("Recording active")));
        assert!(rec.contains("02:05"));

        let idle = format_overlay_panel_status_with_recording(false, 0.85, None);
        assert!(!idle.contains(i18n::t!("Recording active")));
    }

    #[test]
    fn qa_qam_source_requires_foreground_drawer() {
        let mut bp = BigPicture::game_drawer();
        assert!(!qa_qam_frontmost(&bp, None));
        bp.quick_access = Some(quick_access::QuickAccess::new(0.0, quick_access::Section::System));
        assert!(qa_qam_frontmost(&bp, Some(true)));
        assert!(!qa_qam_frontmost(&bp, Some(false)));
        bp.surface = PictureSurface::Pages;
        assert!(!qa_qam_frontmost(&bp, Some(true)));
        bp.surface = PictureSurface::Drawer;
        bp.active = false;
        assert!(!qa_qam_frontmost(&bp, Some(true)));
    }

    fn test_drawer(editor: Option<game_keyboard::Editor>) -> Drawer {
        Drawer {
            runtime: None,
            root_focus_layer: if editor.is_some() { ForegroundLayer::OnScreenKeyboard } else { ForegroundLayer::LeftSteamMenu },
            warm: false,
            parked: false,
            bridge_owned: false,
            navigation: None,
            navigation_owner: None,
            shortcut_battery: None,
            bridge_capture: None,
            replacement_capture: None,
            switched_window_revision: None,
            size: None,
            input_epoch:0,
            slot: false,
            submitted: false,
            mapped: false,
            closing: false,
            idle_close_deadline: None,
            osk_after_close: None,
            dirty: false,
            color_output: None,
            hud_timer: Default::default(),
            hud_wake: None,
            last_notice_state: None,
            replay_notice_pending: None,
            replay_notice_visible: None,
            events: Vec::new(),
            keys: Vec::new(),
            fresh_queued_direction: None,
            fresh_unbridged_direction: None,
            unbridged_presses: Vec::new(),
            native_instance: next_native_drawer_id(),
            native_perf_birth: None,
            levels_primed_on_open: false,
            pending_since: None,
            sheet: Box::new(BigPicture::game_drawer()),
            qa_qam: Default::default(),
            keyboard_focus: None,
            keyboard_withdrawn: false,
            keyboard_owner: None,
            sound_owner: None,
            keyboard_open_sound: false,
            pending_commit_draft: None,
            commit_waiting: false,
            commit_refused: false,
            focus_returned_on_dismiss: false,
            pending_dismiss_focus: None,
            worker_closed: false,
            ime: Default::default(),
            editor,
            trace: false,
            tcg: false,
            started: Instant::now(),
            native_decky_input: input::NativeDeckyInputDrain::default(),
            native_web_exclusive: false,
            drawer_opened_at: None,
            last_label: None,
            damage: damage::Damage::default(),
        }
    }

    #[test]
    fn m13k_test_drawer_starts_without_replay_notice() {
        let drawer = test_drawer(None);
        assert!(drawer.replay_notice_pending.is_none());
        assert!(drawer.replay_notice_visible.is_none());
    }

    struct W42aGuard<'a>(&'a std::cell::Cell<u8>);
    impl Drop for W42aGuard<'_> {
        fn drop(&mut self) { self.0.set(self.0.get() + 1); }
    }

    #[test]
    fn w42a_idle_releases_even_if_closing_drawer_never_sends_closed() {
        let releases = std::cell::Cell::new(0);
        let mut controller = Some(W42aGuard(&releases));
        let mut drawer = test_drawer(None);
        drawer.closing = true;
        drawer.bridge_owned = true;
        drawer.bridge_capture = Some(CaptureEpoch::new());
        drawer.replacement_capture = Some(CaptureEpoch::new());
        release_idle_controller(Playback::Idle, &mut controller, Some(&mut drawer));
        let deadline = drawer.idle_close_deadline.expect("cold teardown must be bounded");
        for _ in 0..3 {
            release_idle_controller(Playback::Idle, &mut controller, Some(&mut drawer));
            assert_eq!(drawer.idle_close_deadline, Some(deadline));
            assert!(controller.is_none() && drawer.closing);
            assert!(!drawer.bridge_owned && drawer.bridge_capture.is_none() && drawer.replacement_capture.is_none());
            assert_eq!(releases.get(), 1);
        }
    }

    #[test]
    fn w42a_normal_closed_and_idle_tail_do_not_release_twice() {
        let releases = std::cell::Cell::new(0);
        let mut controller = Some(W42aGuard(&releases));
        let mut drawer = Some(test_drawer(None));
        release_idle_controller(Playback::Idle, &mut controller, drawer.as_mut());
        drop(drawer.take()); // normal Closed/EOF before frame-tail cleanup
        release_idle_controller(Playback::Idle, &mut controller, drawer.as_mut());
        assert_eq!(releases.get(), 1);
    }

    #[test]
    fn w42a_late_drawer_finish_cannot_claim_or_release_next_game_guard() {
        let old_releases = std::cell::Cell::new(0);
        let new_releases = std::cell::Cell::new(0);
        let mut controller = Some(W42aGuard(&old_releases));
        let mut old = test_drawer(None);
        old.bridge_owned = true;
        old.closing = true;
        release_idle_controller(Playback::Idle, &mut controller, Some(&mut old));
        controller = Some(W42aGuard(&new_releases)); // target fence completed for the next title
        old.claim_open_bridge(controller.as_mut(), |_, _| panic!("old closing drawer acquired new guard"));
        release_idle_controller(Playback::Steam(2), &mut controller, Some(&mut old));
        assert!(!old.bridge_owned); // no finish_drawer against the new guard on late Closed
        drop(old);
        release_idle_controller(Playback::Steam(2), &mut controller, None);
        assert!(controller.is_some());
        assert_eq!((old_releases.get(), new_releases.get()), (1, 0));
    }

    #[test]
    fn w40b_lifetime_is_not_the_inputplumber_target_transition() {
        for enabled in [false, true] {
            for (playing, allowed) in [(Playback::Idle, false), (Playback::Steam(42), false)] {
                let mut menu = GameMenu { enabled, ..Default::default() };
                let mut drawer = test_drawer(None);
                drawer.warm = true;
                menu.drawer = Some(drawer);
                assert_eq!(menu.game, Playback::Idle); // no change to the default bridge target
                assert!(!menu.sync_drawer_lifetime(playing, allowed)); // no bridge to retire
                let d = menu.drawer.as_ref().unwrap();
                assert!(d.closing && !d.warm && !d.parked);
                assert!(!menu.has_unbridged_drawer());
            }
        }

        let mut menu = GameMenu::default();
        let mut drawer = test_drawer(None);
        drawer.warm = true;
        menu.drawer = Some(drawer);
        assert!(!menu.sync_drawer_lifetime(Playback::Steam(42), true));
        assert!(menu.drawer.as_ref().unwrap().warm);
        assert!(!menu.sync_drawer_lifetime(Playback::Idle, true)); // a permitted demo probe stays live
        let d = menu.drawer.as_mut().unwrap();
        assert!(!d.closing && !d.warm);
        d.warm = true;
        d.closing = true; // Hide may already be in flight on exit
        assert!(!menu.sync_drawer_lifetime(Playback::Idle, false));
        assert!(!menu.drawer.as_ref().unwrap().warm);
    }

    #[test]
    fn w40b_owner_loss_cancels_text_and_requests_retire_exactly_once() {
        let mut drawer = test_steamworks_drawer(SteamworksTextInputRequest {
            app_id: 42, token: "w40b".into(), pid: 12, request_id: 8, floating: false,
            password: false, multiline: false, description: String::new(), char_max: 24,
            existing_text: String::new(), rect: None,
        });
        drawer.bridge_owned = true;
        let mut menu = GameMenu { drawer: Some(drawer), ..Default::default() };
        assert!(menu.sync_drawer_lifetime(Playback::Idle, false));
        assert!(!menu.sync_drawer_lifetime(Playback::Idle, false));
        assert_eq!(menu.pending_text_replies.len(), 1);
        let reply = &menu.pending_text_replies[0];
        assert_eq!(reply.key.request_id, 8);
        assert!(!reply.submitted);
    }

    #[test]
    fn w40b_external_open_claims_guard_only_once_even_if_guard_arrives_after_map() {
        for mapped in [false, true] {
            let mut drawer = test_drawer(None);
            drawer.mapped = mapped;
            drawer.claim_open_bridge(None::<&mut Vec<bool>>, |_, _| panic!("no guard"));
            assert!(!drawer.bridge_owned);
            let mut captures = Vec::new();
            drawer.claim_open_bridge(Some(&mut captures), |out, mapped| out.push(mapped));
            assert!(drawer.bridge_owned);
            drawer.claim_open_bridge(Some(&mut captures), |_, _| panic!("already claimed"));
            assert_eq!(captures, vec![mapped]);
            let mut from_guard = test_drawer(None);
            from_guard.bridge_owned = true;
            from_guard.claim_open_bridge(Some(&mut captures), |_, _| panic!("guard-originated open"));
            let mut retired = test_drawer(None);
            retired.closing = true;
            retired.claim_open_bridge(Some(&mut captures), |_, _| panic!("closed before guard arrived"));
        }
    }

    #[test]
    fn m29zt_qam_unbridged_direction_requires_an_isolated_new_edge() {
        let mut menu = GameMenu::default();
        let left = Press::Move(super::super::Dir::Left);
        menu.drawer = Some(test_drawer(None));
        menu.push_unbridged_pad_press_with_direction(left, true);
        assert_eq!(menu.take_unbridged_pad_presses_with_direction(), (vec![left], Some(left)));
        menu.push_unbridged_pad_press_with_direction(left, false);
        assert_eq!(menu.take_unbridged_pad_presses_with_direction(), (vec![left], None));
        menu.push_unbridged_pad_press_with_direction(left, true);
        menu.push_unbridged_pad_press(Press::B);
        assert_eq!(menu.take_unbridged_pad_presses_with_direction(), (vec![Press::B], None));
        menu.push_unbridged_pad_press_with_direction(left, true);
        menu.drawer.as_mut().unwrap().bridge_owned = true;
        assert_eq!(menu.take_unbridged_pad_presses_with_direction(), (vec![], None));
    }

    #[test]
    fn w40b_unbridged_events_belong_to_exactly_one_live_drawer() {
        let mut menu = GameMenu::default();
        menu.push_unbridged_pad_press(Press::A); // cannot open a layer
        let d = test_drawer(None);
        assert!(!d.accepts_unbridged_pad(true)); // connected controller excludes SDL
        let original = d.native_instance;
        menu.drawer = Some(d);
        assert_eq!(menu.unbridged_pad_owner(), Some(original));
        let presses = [Press::Guide, Press::QuickAccess, Press::Move(super::super::Dir::Down), Press::A, Press::B];
        for p in presses { menu.push_unbridged_pad_press(p); }
        assert_eq!(menu.take_unbridged_pad_presses(), vec![Press::B]);
        assert!(menu.take_unbridged_pad_presses().is_empty());
        menu.push_unbridged_pad_press(Press::A);
        menu.drawer.as_mut().unwrap().bridge_owned = true;
        assert!(!menu.has_unbridged_drawer());
        assert_eq!(menu.unbridged_pad_owner(), None);
        assert!(menu.take_unbridged_pad_presses().is_empty());
        menu.drawer.as_mut().unwrap().bridge_owned = false;
        menu.push_unbridged_pad_press(Press::B);
        assert!(!menu.sync_drawer_lifetime(Playback::Idle, false));
        assert_eq!(menu.unbridged_pad_owner(), None);
        menu.push_unbridged_pad_press(Press::B);
        assert!(menu.take_unbridged_pad_presses().is_empty());
        menu.drawer = Some(test_drawer(None));
        assert_ne!(menu.unbridged_pad_owner().unwrap(), original);
        assert!(menu.take_unbridged_pad_presses().is_empty());
    }

    #[test]
    fn w36b_cache_identity_bound_expiring_redacted_once() {
        let now = Instant::now();
        let owner = (7, true, 22);
        let make = || RecoverableGameDraft::capture(Some(owner), "local review", false, now);
        assert!(!format!("{:?}", make()).contains("local review"));
        for mismatch in [(9, true, 22), (7, false, 22), (7, true, 23)] {
            let mut slot = make();
            assert!(RecoverableGameDraft::consume(&mut slot, mismatch, now).is_none());
            assert!(slot.is_none());
        }
        let mut slot = make();
        assert_eq!(RecoverableGameDraft::consume(&mut slot, owner, now + DRAFT_TTL - Duration::from_nanos(1)).as_deref(), Some("local review"));
        assert!(RecoverableGameDraft::consume(&mut slot, owner, now).is_none());
        assert!(RecoverableGameDraft::consume(&mut make(), owner, now + DRAFT_TTL).is_none());
        for (text, secret) in [("", false), ("password", true), (&"x".repeat(MAX_RECOVERY_BYTES + 1), false)] {
            assert!(RecoverableGameDraft::capture(Some(owner), text, secret, now).is_none());
        }
        assert!(RecoverableGameDraft::capture(None, "orphan", false, now).is_none());
    }

    #[test]
    fn w36b_drawer_refusal_and_stale_receipts_are_one_shot() {
        let owner = (11, true, 42);
        let now = Instant::now();
        let mut drawer = test_drawer(None);
        drawer.keyboard_owner = Some(owner);
        let start = |drawer: &mut Drawer| {
            drawer.commit_waiting = true;
            drawer.pending_commit_draft = RecoverableGameDraft::capture(Some(owner), "manual", false, now);
        };
        start(&mut drawer);
        drawer.resolve_commit(true);
        drawer.resolve_commit(false); // worker teardown after a positive receipt
        assert!(drawer.take_refusal(owner, now).is_none() && drawer.pending_commit_draft.is_none());
        start(&mut drawer);
        drawer.resolve_commit(false);
        assert_eq!(drawer.take_refusal(owner, now).unwrap().unwrap().text.as_str(), "manual");
        assert!(drawer.take_refusal(owner, now).is_none());
        start(&mut drawer);
        drawer.clear_commit(); // switched account/input/new popup before receipt
        drawer.resolve_commit(false);
        assert!(drawer.take_refusal(owner, now).is_none());
        start(&mut drawer);
        drawer.resolve_commit(false);
        assert!(drawer.take_refusal((12, true, 42), now).is_none());
        assert!(drawer.pending_commit_draft.is_none());
    }

    #[test]
    fn w36b_enqueue_failure_uses_same_receipt_and_excludes_passwords() {
        let owner = (11, true, 42);
        for fallback in [false, true] {
            for is_password in [false, true] {
                let mut drawer = test_drawer(None); // no host: enqueue refuses synchronously
                drawer.keyboard_owner = Some(owner);
                let submission = game_keyboard::Submission {
                    is_password, wayland_commit: (!fallback).then(|| "typed".into()),
                    virtual_keyboard_commit: fallback.then(|| "typed".into()), steamworks_reply: None,
                };
                assert!(drawer.close(Some(submission)).is_none());
                let draft = drawer.take_refusal(owner, Instant::now()).expect("show refusal once");
                assert_eq!(draft.is_some(), !is_password);
                assert!(drawer.take_refusal(owner, Instant::now()).is_none());
            }
        }
    }

    fn test_steamworks_drawer(req: SteamworksTextInputRequest) -> Drawer {
        test_drawer(Some(game_keyboard::Editor::for_steamworks(req)))
    }

    #[test]
    fn w53_m29d_same_game_replaced_drawer_cancels_only_old_request_and_retires_edges() {
        for floating in [false, true] {
            let old_request = SteamworksTextInputRequest {
                app_id: 77, token: "fixture".into(), pid: 67,
                request_id: 41, floating, password: false, multiline: false,
                description: String::new(), char_max: 16, existing_text: String::new(), rect: None,
            };
            let current_request = SteamworksTextInputRequest { request_id: 42, ..old_request.clone() };
            let old_key = old_request.key();
            let current_key = current_request.key();
            let mut old = test_steamworks_drawer(old_request);
            old.mapped = true;
            old.keys.extend([Press::Rt, Press::B]);
            old.events.push(egui::Event::Text("synthetic predecessor".into()));
            let cancelled = old.close(None).expect("one old cancellation");
            assert_eq!(cancelled.key, old_key);
            assert!(!cancelled.submitted);
            assert!(old.keys.is_empty() && old.events.is_empty());
            assert!(matches!(old.route_edge(Press::Rt), DrawerEdge::Consumed));
            assert!(matches!(old.route_edge(Press::B), DrawerEdge::Consumed));
            assert!(old.close(None).is_none());

            let mut current = test_drawer(None);
            current.keys.push(Press::ToggleOsk); // constructor-only edge
            current.bind_steamworks_editor(current_request, (77, true, 2));
            assert!(current.keys.is_empty());
            assert!(current.has_open_text_request(&current_key));
            assert!(!current.has_open_text_request(&old_key));
            assert!(!current.editor.as_ref().unwrap().matches_steamworks_request(&old_key));
            // A fresh explicit cancellation belongs only to the new key.
            let DrawerEdge::Retired(Some(reply)) = current.route_edge(Press::B) else { panic!("new Back must cancel current field") };
            assert_eq!(reply.key, current_key);
            assert!(!reply.submitted);
        }
    }

    #[test]
    fn m29yz_bridge_loss_hides_toast_layer_and_retires_managed_hud_binding() {
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.42);
        let steam = ManagedGameHudKey { app_id: 17, launch_revision: 3, output_generation: 4 };
        let shortcut = ManagedShortcutHudKey {
            owner: 77, launch_epoch: 2, shortcut: egui::Id::new("private-fixture"),
            serial: 3, pid: 42, start_ticks: 5, window: 6, workspace: 7,
            compositor_pid: 8, compositor_birth: 9, output_activation: 10, output_generation: 4,
        };
        for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
            for shortcut_active in [false, true] {
                let mut layer = GameMenu::default();
                let (host, hidden_before_close) = Host::passive_lifecycle_fixture();
                layer.toast_layer = Some(ToastOverlay::from_host(
                    host, Context::default(), (77, 2, (!shortcut_active).then_some(steam.app_id), 3), 5, None,
                ));
                let mut overlay = crate::overlay::Overlay::native_hud_fixture();
                if shortcut_active {
                    overlay.sync_managed_shortcut_hud(&ctx, Some(shortcut), Some(level), true);
                    overlay.note_managed_shortcut_hud_layer_presented(shortcut, level, 22);
                    assert_eq!(overlay.managed_shortcut_hud_layer(shortcut), Some(level));
                    assert_eq!(overlay.managed_shortcut_hud_receipt(shortcut).unwrap().presented_sequence, Some(22));
                } else {
                    overlay.game = Some((steam.app_id, Instant::now()));
                    overlay.set_managed_game_hud_path(&ctx, Some(crate::overlay::ManagedGameHudPath::NativeLayer));
                    overlay.sync_managed_game_hud(&ctx, Some(steam), Some(level), true);
                    overlay.note_managed_game_hud_layer_presented(steam, level, 21);
                    assert_eq!(overlay.managed_game_hud_layer(steam), Some(level));
                    assert_eq!(overlay.managed_game_hud_receipt(steam).unwrap().presented_sequence, Some(21));
                }

                // This is the synchronous failed-bridge operation, before the
                // caller can return early or process more input.
                layer.retire_bridge_passive_hud(&ctx, &mut overlay);
                assert!(hidden_before_close());
                assert!(layer.toast_layer.is_none());
                assert!(layer.managed_hud_context.is_none() && layer.managed_shortcut_context.is_none());
                // A queued late presentation cannot re-grant a retired binding.
                overlay.note_managed_game_hud_layer_presented(steam, level, 23);
                overlay.note_managed_shortcut_hud_layer_presented(shortcut, level, 23);
                assert!(overlay.managed_game_hud_layer(steam).is_none() && overlay.managed_game_hud_receipt(steam).is_none());
                assert!(overlay.managed_shortcut_hud_layer(shortcut).is_none() && overlay.managed_shortcut_hud_receipt(shortcut).is_none());
                layer.retire_bridge_passive_hud(&ctx, &mut overlay); // a repeated loss is idempotent
            }
        }
    }

    #[test]
    fn m29h_bridge_failure_unwinds_drawer_focus_and_overlay_state() {
        use super::super::focus_arbitrator::{FocusEvent, InputRoutingTarget};
        let game = Playback::Steam(17);
        for (open, owned) in [(FocusEvent::OpenLeftMenu, ForegroundLayer::LeftSteamMenu),
            (FocusEvent::OpenRightQam, ForegroundLayer::RightQam)] {
            let mut root = BigPicture::default();
            root.apply_focus_event(FocusEvent::GameStarted { app_id: 17 });
            root.apply_focus_event(open);
            let mut drawer = test_drawer(None);
            drawer.bridge_owned = true;
            drawer.root_focus_layer = owned;
            let (reply, game_return) = drawer.finish_bridge_loss(&mut root, game, game, 1, false);
            assert!(reply.is_none());
            assert_eq!(game_return, Some((17, true)));
            assert_eq!(root.focus_arbitrator.overlay_active_for_game(), None);
            assert_eq!(root.focus_arbitrator.routing_target(), InputRoutingTarget::RunningGame);
            // Late retirement after a game-initiated dismiss must not undo
            // a newer overlay, send a duplicate callback or refocus the game.
            root.apply_focus_event(open);
            let mut stale = test_drawer(None);
            stale.focus_returned_on_dismiss = true;
            assert_eq!(stale.finish_bridge_loss(&mut root, game, game, 1, false).1, None);
            assert_eq!(root.focus_arbitrator.overlay_active_for_game(), Some(17));
            // A modal may cover the actual drawer before the guard dies.
            root.apply_focus_event(FocusEvent::OpenModal);
            let mut covered = test_drawer(None);
            covered.root_focus_layer = owned;
            assert_eq!(covered.finish_bridge_loss(&mut root, game, game, 1, false).1, None);
            assert_eq!(root.focus_arbitrator.active_layer(), ForegroundLayer::ModalDialog);
            root.apply_focus_event(FocusEvent::CloseTopOverlay);
            assert_eq!(root.focus_arbitrator.active_game_for_focus_restore(), Some(17));
        }
    }

    #[test]
    fn m29h_steamworks_keyboard_replacing_qam_restores_game_focus_on_back() {
        use super::super::focus_arbitrator::{FocusEvent, ForegroundLayer};
        let mut root = BigPicture::default();
        let game = Playback::Steam(17);
        root.apply_focus_event(FocusEvent::GameStarted { app_id: 17 });
        root.apply_focus_event(FocusEvent::OpenRightQam);
        let mut previous = test_drawer(None);
        previous.root_focus_layer = ForegroundLayer::RightQam;
        root.odin.drawer = Some(previous);
        assert!(root.odin.drawer.as_mut().unwrap().close(None).is_none());
        let keyboard = test_steamworks_drawer(SteamworksTextInputRequest {
            app_id: 17, token: "fixture".into(), pid: 1, request_id: 2, floating: false,
            password: false, multiline: false, description: String::new(),
            char_max: 12, existing_text: String::new(), rect: None,
        });
        install_game_keyboard(&mut root, keyboard);
        assert_eq!(root.focus_arbitrator.active_layer(), ForegroundLayer::OnScreenKeyboard);
        assert!(!root.focus_arbitrator.layer_stack().contains(&ForegroundLayer::RightQam));
        let mut retired = root.odin.drawer.take().unwrap();
        let DrawerEdge::Retired(Some(reply)) = retired.route_edge(Press::B) else { panic!("Back ignored") };
        assert!(!reply.submitted);
        assert!(retired.finish(&mut root, true, |_, _| panic!("stale OSK")).unwrap().is_none());
        assert_eq!(retired.game_return(&root, game, true, 1, false), Some((17, true)));
        assert_eq!(root.focus_arbitrator.active_game_for_focus_restore(), Some(17));
    }

    #[test]
    fn m43a_drawer_coalesced_focus_and_seat_withdrawal_fence_old_editor_edges() {
        use crate::odin_layer::text::Status;

        let main = Context::default();
        let state = client::State::default();
        for (loss, regain_before_paint) in [(Some(false), true), (None, false)] {
            let mut drawer = test_drawer(Some(game_keyboard::Editor::with_recovered_draft("seed".into())));
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let now = Instant::now();
            drawer.mapped = true;
            drawer.change_text_status(Status::Active);
            assert!(drawer.keyboard_focus_changed(Some(true), &main, Some(&ctx), &state, now).is_none());

            // Event ordering is real: the parent receives two notices before
            // the next frame (or only a keyboard capability withdrawal).
            assert!(drawer.keyboard_focus_changed(loss, &main, Some(&ctx), &state, now).is_none());
            if regain_before_paint {
                assert!(drawer.keyboard_focus_changed(Some(true), &main, Some(&ctx), &state, now).is_none());
            } else {
                assert!(drawer.keyboard_withdrawn);
            }
            assert!(drawer.editor.as_ref().unwrap().native_edge_fenced());
            for key in [Press::B, Press::Guide, Press::QuickAccess, Press::ToggleOsk, Press::Rt] {
                assert!(matches!(drawer.route_edge(key), DrawerEdge::Consumed));
            }
            assert!(!drawer.closing);

            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
            let mut raw = egui::RawInput {
                screen_rect: Some(screen), time: Some(1.0),
                events: vec![egui::Event::Ime(egui::ImeEvent::Commit("late".into()))],
                ..Default::default()
            };
            set_drawer_seat_focus(&mut raw, drawer.keyboard_focus);
            assert!(raw.focused, "a focused projection alone cannot prove a new owner");
            let mut out = ctx.run_ui(raw, |ui| {
                drawer.editor.as_mut().unwrap().frame(ui, screen, 1.0, &ui::Theme::default(), 1.0, &mut drawer.keys);
            });
            textures.finish(&mut out);
            assert_eq!(drawer.editor.as_ref().unwrap().label(), Some("text-ready"));
            assert!(!drawer.editor.as_ref().unwrap().native_edge_fenced());
            assert!(drawer.editor.as_mut().unwrap().take_submission().is_none());

            // Optional keyboard withdrawal still permits the live pad path.
            assert!(matches!(drawer.route_edge(Press::A), DrawerEdge::Deliver));
            if regain_before_paint {
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), time: Some(1.2), ..Default::default()
                };
                set_drawer_seat_focus(&mut raw, drawer.keyboard_focus);
                assert!(matches!(drawer.route_edge(Press::Rt), DrawerEdge::Deliver));
                drawer.keys.push(Press::Rt);
                let mut out = ctx.run_ui(raw, |ui| {
                    drawer.editor.as_mut().unwrap().frame(ui, screen, 1.0, &ui::Theme::default(), 1.2, &mut drawer.keys);
                });
                textures.finish(&mut out);
                let editor = drawer.editor.as_mut().unwrap();
                let sub = editor.take_submission().expect("only the fresh confirmation can submit");
                assert_eq!(sub.wayland_commit.as_deref(), Some("seed"));
                assert!(sub.virtual_keyboard_commit.is_none() && sub.steamworks_reply.is_none());
                assert!(editor.take_submission().is_none());
            } else {
                assert!(matches!(drawer.route_edge(Press::B), DrawerEdge::Retired(None)));
                assert!(drawer.closing && drawer.editor.is_none() && !drawer.commit_waiting);
            }
        }
    }

    #[test]
    fn m29h_warm_ctx_reset_clears_held_keys_and_tracks_focus() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut raw = egui::RawInput::default();
        set_drawer_seat_focus(&mut raw, Some(true));
        raw.events.push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
        for key in [egui::Key::Escape, egui::Key::Enter, egui::Key::ArrowDown] {
            raw.events.push(egui::Event::Key { key, physical_key: None, pressed: true,
                repeat: false, modifiers: egui::Modifiers::SHIFT });
        }
        raw.events.push(egui::Event::PointerButton { pos: egui::pos2(12.0, 12.0),
            button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::SHIFT });
        raw.events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, 4.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::NONE });
        let mut out = ctx.run_ui(raw, |_| {});
        textures.finish(&mut out);
        ctx.input(|i| {
            assert!(i.key_down(egui::Key::Escape) && i.modifiers.shift && i.pointer.primary_down());
        });
        retire_native_seat_input(&ctx, 0.0);
        for focus in [Some(false), Some(true), None] {
            let mut raw = egui::RawInput::default();
            set_drawer_seat_focus(&mut raw, focus);
            let mut out = ctx.run_ui(raw, |ui| ui.ctx().input(|i| {
                assert!(i.keys_down.is_empty() && i.modifiers == egui::Modifiers::NONE);
                assert!(!i.pointer.any_down() && i.smooth_scroll_delta == Vec2::ZERO);
                assert_eq!(i.focused, focus != Some(false));
                assert_eq!(i.viewport().focused, Some(i.focused));
            }));
            textures.finish(&mut out);
        }
    }

    // Keep the root constructor in its own frame. Building the drawer below
    // constructs a second BigPicture for its sheet; the scenario loop must
    // not also reserve a by-value root in its fixture return slot.
    #[inline(never)]
    fn dismiss_focus_root(app_id: u32) -> Box<BigPicture> {
        use super::super::focus_arbitrator::FocusEvent;
        let mut root = Box::<BigPicture>::default();
        root.active = true;
        root.apply_focus_event(FocusEvent::GameStarted { app_id });
        root.apply_focus_event(FocusEvent::OpenOsk);
        root
    }

    fn dismiss_focus_fixture() -> (Box<BigPicture>, Drawer, TextRequestKey, PendingDismissFocus) {
        let req = SteamworksTextInputRequest {
            app_id: 17, token: "dismiss-fixture".into(), pid: 71, request_id: 18, floating: false,
            password: false, multiline: false, description: String::new(),
            char_max: 12, existing_text: String::new(), rect: None,
        };
        let key = req.key();
        let pending = PendingDismissFocus { scope: DismissFocusScope {
            app_id: req.app_id, owner: (77, true, 3), launch_epoch: 12, session: (5, 6), wake: 7,
        }, ticket: 24 };
        let root = dismiss_focus_root(req.app_id);
        let drawer = test_steamworks_drawer(req);
        (root, drawer, key, pending)
    }

    #[test]
    fn w53_native_game_dismiss_waits_for_exact_retired_osk_focus() {
        use super::super::focus_arbitrator::{FocusEvent, InputRoutingTarget};
        for (exit, next, changed_session, focus_expected) in [
            (Ok(Message::Closed), None, false, true),
            (Err(mpsc::TryRecvError::Disconnected), None, false, false),
            (Ok(Message::Closed), Some(FocusEvent::OpenLeftMenu), false, false),
            (Ok(Message::Closed), Some(FocusEvent::OpenRightQam), false, false),
            (Ok(Message::Closed), Some(FocusEvent::OpenModal), false, false),
            (Ok(Message::Closed), Some(FocusEvent::OpenOsk), false, false),
            (Ok(Message::Closed), None, true, false),
        ] {
            let (mut root, mut drawer, key, pending) = dismiss_focus_fixture();
            let mut overlay_events = Vec::new();
            let foreign = TextRequestKey { request_id: key.request_id + 1, ..key.clone() };
            for key in [&foreign, &key, &key] {
                if drawer.begin_game_dismiss(key, Some(pending)) {
                    overlay_events.extend(end_game_dismiss_logically(&mut root));
                }
            }
            assert_eq!(overlay_events.len(), 1);
            assert!(matches!(&overlay_events[0], client::Command::OverlayActivated {
                app_id: 17, active: false, user_initiated: false,
            }));
            assert_eq!(root.focus_arbitrator.routing_target(), InputRoutingTarget::RunningGame);
            assert!(drawer.editor.is_none() && drawer.closing && !drawer.warm);
            assert!(drawer.close(None).is_none()); // no delayed TextInputReply
            assert!(drawer.take_dismiss_focus(&root, Some(pending.scope)).is_none());
            assert_eq!(drawer.pending_dismiss_focus, Some(pending));

            if let Some(next) = next { root.apply_focus_event(next); }
            drawer.finish_worker_exit(exit);
            assert!(drawer.finish(&mut root, true, |_, _| panic!("unexpected OSK handoff")).unwrap().is_none());
            let current = if changed_session {
                DismissFocusScope { session: (5, 7), ..pending.scope }
            } else {
                pending.scope
            };
            assert_eq!(drawer.take_dismiss_focus(&root, Some(current)), focus_expected.then_some(pending));
            assert!(drawer.take_dismiss_focus(&root, Some(pending.scope)).is_none());
            assert!(drawer.game_return(&root, Playback::Steam(17), true, 3, false).is_none());
        }
    }

    #[test]
    fn w9a_dismiss_does_not_pop_the_next_overlay_on_delayed_worker_exit() {
        use super::super::focus_arbitrator::{FocusEvent, ForegroundLayer};

        // The two independent roots and drawers must not share one debug
        // stack frame on ARM64. Drop each pair before starting the next case.
        #[inline(never)]
        fn dismiss_after_logical_focus_return() {
            let mut root = BigPicture::default();
            root.apply_focus_event(FocusEvent::GameStarted { app_id: 17 });
            root.apply_focus_event(FocusEvent::OpenOsk);
            let mut drawer = test_drawer(Some(game_keyboard::Editor::new()));
            let _ = drawer.close(None);
            drawer.focus_returned_on_dismiss = true;
            root.apply_focus_event(FocusEvent::CloseTopOverlay);
            assert_eq!(root.focus_arbitrator.active_game_for_focus_restore(), Some(17));
            root.apply_focus_event(FocusEvent::OpenRightQam);
            assert!(drawer.finish(&mut root, true, |_, _| panic!("retired OSK reopened")).unwrap().is_none());
            assert_eq!(root.focus_arbitrator.active_layer(), ForegroundLayer::RightQam);
        }

        #[inline(never)]
        fn dismiss_after_worker_close() {
            let (mut root, mut drawer, key, pending) = dismiss_focus_fixture();
            assert!(drawer.begin_game_dismiss(&key, Some(pending)));
            assert!(end_game_dismiss_logically(&mut root).is_some());
            root.apply_focus_event(FocusEvent::OpenRightQam);
            drawer.finish_worker_exit(Ok(Message::Closed));
            assert!(drawer.finish(&mut root, true, |_, _| panic!("retired OSK reopened")).unwrap().is_none());
            assert_eq!(root.focus_arbitrator.active_layer(), ForegroundLayer::RightQam);
            assert!(drawer.take_dismiss_focus(&root, Some(pending.scope)).is_none());
            assert!(drawer.pending_dismiss_focus.is_none());
        }

        dismiss_after_logical_focus_return();
        dismiss_after_worker_close();
    }

    #[test]
    fn left_menu_guide_x_switches_once_without_bare_x_and_returns_game_focus() {
        use super::super::focus_arbitrator::{FocusEvent, ForegroundLayer};
        use gate::{Gate, Key, Step};

        let main = Context::default();
        let app_id = 70300;
        for x in ["ui_action", "ui_context", "ui_osk"] {
            for releases in [[x, "ui_guide"], ["ui_guide", x]] {
                let mut gate = Gate::default();
                let start = Instant::now();
                assert_eq!(gate.event("ui_guide", 1.0, start), Step::Acquire);
                assert_eq!(
                    gate.event("ui_guide", 0.0, start + Duration::from_millis(500)),
                    Step::Key(Key::Guide)
                );
                gate.mapped();

                let mut root = BigPicture::default();
                root.apply_focus_event(FocusEvent::GameStarted { app_id });
                root.apply_focus_event(FocusEvent::OpenLeftMenu);
                let mut left = test_drawer(None);
                left.sheet.open_menu(0.0);
                left.mapped = true;
                left.bridge_owned = true;
                left.bridge_capture = Some(CaptureEpoch::new());

                let at = start + Duration::from_secs(1);
                let mut presses = Vec::new();
                for (name, value) in [("ui_guide", 1.0), (x, 1.0), (x, 1.0)] {
                    match gate.event(name, value, at) {
                        Step::Key(key) => presses.push(bridge::decode(key as u8, false).unwrap()),
                        Step::Ignore => {}
                        step => panic!("unexpected capture change during Guide+X: {step:?}"),
                    }
                }
                assert_eq!(presses, [Press::ToggleOsk], "{x} {releases:?}");
                left.enqueue_press(&main, presses[0], || Some(Owner::Game(app_id)));
                assert!(left.closing && left.keys.is_empty() && left.sheet.menu.is_none());
                // A duplicate arriving while the old layer retires is not
                // re-resolved, carried to the next drawer, or sent to the game.
                left.enqueue_press(&main, Press::ToggleOsk, || panic!("closing drawer accepted a second chord"));

                let mut opened = 0;
                let mut osk = left.finish(&mut root, true, |owner, owned| {
                    opened += 1;
                    assert_eq!(owner, Owner::Game(app_id));
                    assert!(owned);
                    let mut keyboard = test_drawer(Some(game_keyboard::Editor::new()));
                    keyboard.bridge_owned = owned;
                    Ok(keyboard)
                }).unwrap().expect("Guide+X creates the keyboard after menu retirement");
                assert_eq!(opened, 1);
                assert!(left.osk_after_close.is_none());
                assert!(osk.editor.is_some() && osk.keys.is_empty());
                assert_eq!(root.focus_arbitrator.active_layer(), ForegroundLayer::OnScreenKeyboard);
                assert!(gate.is_captured());

                gate.mapped();
                assert!(osk.close(None).is_none());
                assert!(osk.finish(&mut root, true, |_, _| panic!("closing OSK reopened it")).unwrap().is_none());
                assert_eq!(root.focus_arbitrator.active_game_for_focus_restore(), Some(app_id));
                assert_eq!(gate.closed(at), Step::Ignore);
                assert!(gate.draining());
                let mut release_count = 0;
                for name in releases {
                    match gate.event(name, 0.0, at) {
                        Step::Ignore => {}
                        Step::Release => release_count += 1,
                        step => panic!("chord release escaped the drain: {step:?}"),
                    }
                }
                assert_eq!(release_count, 1);
                assert!(!gate.is_captured());
            }
        }
    }

    #[test]
    fn modal_owner_consumes_guide_partners_once_without_confirm_edit_or_menu_replay() {
        use gate::{Gate, Step};
        let t = Instant::now();
        for (partner, expected) in [("ui_accept", Press::QuickAccess), ("ui_action", Press::ToggleOsk)] {
            let mut gate = Gate::default();
            assert_eq!(gate.acquire(t), Step::Acquire);
            gate.mapped();
            assert_eq!(gate.event("ui_guide", 1.0, t), Step::Ignore);
            let Step::Key(key) = gate.event(partner, 1.0, t) else { panic!("no chord for {partner}") };
            let press = bridge::decode(key as u8, false).unwrap();
            assert_eq!(press, expected);
            assert_eq!(gate.event(partner, 1.0, t), Step::Ignore);
            let mut drawer = test_steamworks_drawer(SteamworksTextInputRequest {
                app_id: 77, token: "modal".into(), pid: 3, request_id: 42, floating: false,
                password: false, multiline: false, description: String::new(), char_max: 16,
                existing_text: "原名".into(), rect: None,
            });
            drawer.mapped = true;
            drawer.keys.push(Press::Rt);
            let DrawerEdge::Retired(Some(reply)) = drawer.route_edge(press) else { panic!("not cancelled") };
            assert_eq!(reply.key.request_id, 42);
            assert!(!reply.submitted && reply.text == "原名");
            assert!(drawer.keys.is_empty() && drawer.osk_after_close.is_none());
            assert!(matches!(drawer.route_edge(press), DrawerEdge::Consumed));
            assert_eq!(gate.closed(t), Step::Ignore);
            assert_eq!(gate.event(partner, 0.0, t), Step::Ignore);
            assert_eq!(gate.event("ui_guide", 0.0, t), Step::Release);
        }
    }

    #[test]
    fn g11_game_back_cancels_exact_name_or_chat_request_before_frame() {
        use super::super::focus_arbitrator::{FocusEvent, InputRoutingTarget};
        use super::super::osk_prefs::{OskInputLanguage, OskPreferences, OskThemePreset};
        use super::super::steam_skin_switch::ActiveSkin;

        for (skin, floating, has_swaysock) in ActiveSkin::ALL.into_iter().flat_map(|skin| {
            [false, true].into_iter().flat_map(move |floating| [false, true].map(|sway| (skin, floating, sway)))
        }) {
            // Blank values only come from the supplied text request. They
            // are not a proxy for an empty game slot or any save-file event.
            for (mapped, original) in [false, true].into_iter()
                .flat_map(|mapped| ["", "Name-原文"].map(|original| (mapped, original)))
            {
                let req = SteamworksTextInputRequest {
                    app_id: 77, token: "g11-synthetic-launch".into(), pid: 67,
                    request_id: 615, floating, password: false, multiline: false,
                    description: String::new(), char_max: 32,
                    existing_text: original.into(), rect: None,
                };
                let exact = req.key();
                let mut drawer = test_drawer(None); // no host or OS input
                drawer.mapped = mapped;
                // Model the constructor's callback-only modal with no
                // SWAYSOCK. The production bind must consume its startup
                // key, not a later Back edge delivered by the controller.
                if steamworks_keyboard_owner(&req, has_swaysock).is_none() {
                    drawer.warm = true;
                    drawer.keys.push(Press::ToggleOsk);
                }
                let owner = (77, true, 2);
                drawer.bind_steamworks_editor(req, owner);
                assert_eq!(drawer.keyboard_owner, Some(owner));
                assert!(drawer.keys.is_empty());
                if !floating {
                    let ctx = Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ctx.data_mut(|data| {
                        data.insert_temp(egui::Id::unique("aurora_active_skin"), skin);
                        data.insert_temp(egui::Id::unique("aurora_osk_prefs"), OskPreferences {
                            enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                            theme: OskThemePreset::SteamDeckDefault,
                            key_hover_haptics: false,
                            ..Default::default()
                        });
                    });
                    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen), time: Some(1.0), focused: true, ..Default::default()
                    };
                    raw.viewports.entry(ViewportId::ROOT).or_default().focused = Some(true);
                    let mut out = ctx.run_ui(raw, |ui| {
                        drawer.editor.as_mut().unwrap().frame(
                            ui, screen, 1.0, &ui::Theme::default(), 1.0, &mut drawer.keys,
                        );
                    });
                    textures.finish(&mut out);
                    assert_eq!(drawer.editor.as_ref().unwrap().label(), Some("text-ready"));
                }
                let foreign = [
                    TextRequestKey { app_id: exact.app_id + 1, ..exact.clone() },
                    TextRequestKey { token: "another-launch".into(), ..exact.clone() },
                    TextRequestKey { pid: exact.pid + 1, ..exact.clone() },
                    TextRequestKey { request_id: exact.request_id - 1, ..exact.clone() },
                ];
                assert!(drawer.has_open_text_request(&exact));
                assert!(foreign.iter().all(|key| !drawer.has_open_text_request(key)));
                let mut root = BigPicture::default();
                root.apply_focus_event(FocusEvent::GameStarted { app_id: exact.app_id });
                root.apply_focus_event(FocusEvent::OpenOsk);
                if mapped {
                    drawer.keys.push(Press::Rt); // submit is queued, not delivered
                } else {
                    assert!(matches!(drawer.route_edge(Press::Rt), DrawerEdge::Consumed));
                }
                let DrawerEdge::Retired(Some(reply)) = drawer.route_edge(Press::B) else {
                    panic!("Back did not retire the game-owned keyboard");
                };
                assert_eq!(reply.key, exact);
                assert_eq!((reply.floating, reply.submitted), (floating, false));
                assert_eq!(reply.text, if floating { "" } else { original });
                // The production IPC encoder must emit only dismissal, never
                // the private draft or a replacement value on cancellation.
                let event = client::ingame::TextInputResult {
                    app_id: reply.key.app_id, floating: reply.floating, submitted: reply.submitted, text: reply.text,
                }.into_ipc_event(reply.key.request_id);
                use client::ipc::protocol::GameEvent;
                match (floating, event) {
                    (true, GameEvent::FloatingGamepadTextInputDismissed { request_id }) => {
                        assert_eq!(request_id, exact.request_id);
                    }
                    (false, GameEvent::GamepadTextInputDismissed { request_id, app_id, submitted, text }) => {
                        assert_eq!((request_id, app_id), (exact.request_id, exact.app_id));
                        assert!(!submitted && text.is_empty());
                    }
                    _ => panic!("wrong dismissal event"),
                }
                assert!(drawer.keys.is_empty() && drawer.editor.is_none());
                assert!(!drawer.commit_waiting && drawer.pending_commit_draft.is_none());
                assert!(matches!(drawer.route_edge(Press::B), DrawerEdge::Consumed));
                assert!(matches!(drawer.route_edge(Press::Rt), DrawerEdge::Consumed));
                assert!(drawer.close(None).is_none());
                assert!(drawer.finish(&mut root, true, |_, _| panic!("Back reopened the OSK")).unwrap().is_none());
                assert_eq!(root.focus_arbitrator.active_game_for_focus_restore(), Some(exact.app_id));
                assert_eq!(root.focus_arbitrator.routing_target(), InputRoutingTarget::RunningGame);
            }
        }
    }

    #[test]
    fn g11_field_activation_does_not_replay_queued_input_from_old_field() {
        use crate::odin_layer::text::Status;
        use super::super::osk_prefs::{OskInputLanguage, OskPreferences, OskThemePreset};
        use super::super::steam_skin_switch::ActiveSkin;

        let enter = || egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true,
            repeat: false, modifiers: egui::Modifiers::NONE,
        };
        let pointer = |pressed| egui::Event::PointerButton {
            pos: Pos2::new(600.0, 500.0), button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE,
        };
        for skin in ActiveSkin::ALL {
            for floating in [false, true] {
                for transient in [None, Some(Status::Waiting), Some(Status::Busy), Some(Status::Protected)] {
                    let mut drawer = if floating {
                        test_steamworks_drawer(SteamworksTextInputRequest {
                            app_id: 77, token: "g11-queue-fixture".into(), pid: 67,
                            request_id: 816, floating: true, password: false, multiline: false,
                            description: String::new(), char_max: 32, existing_text: String::new(), rect: None,
                        })
                    } else {
                        test_drawer(Some(game_keyboard::Editor::with_recovered_draft("Review me".into())))
                    };
                    drawer.mapped = true;
                    if let Some(status) = transient {
                        drawer.change_text_status(Status::Active);
                        drawer.keys.extend([Press::A, Press::Rt]);
                        drawer.events.push(enter());
                        drawer.change_text_status(status);
                        assert!(drawer.keys.is_empty() && drawer.events.is_empty());
                    }
                    // Queue arrives while not editable; no intermediate frame
                    // is drawn before the worker announces the next activation.
                    drawer.keys.extend([Press::A, Press::Rt]);
                    drawer.unbridged_presses.push(Press::Rt);
                    drawer.pending_since = Some(Instant::now());
                    drawer.events.extend([enter(), egui::Event::Text("old".into()), pointer(true), pointer(false)]);
                    drawer.change_text_status(Status::Active);
                    assert!(drawer.keys.is_empty() && drawer.unbridged_presses.is_empty());
                    assert!(drawer.pending_since.is_none());
                    assert_eq!(drawer.events, vec![pointer(false)]);

                    let ctx = Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ctx.data_mut(|data| {
                        data.insert_temp(egui::Id::unique("aurora_active_skin"), skin);
                        data.insert_temp(egui::Id::unique("aurora_osk_prefs"), OskPreferences {
                            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
                            theme: OskThemePreset::SteamDeckDefault, key_hover_haptics: false,
                            ..Default::default()
                        });
                    });
                    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen), time: Some(1.0), focused: true,
                        events: std::mem::take(&mut drawer.events), ..Default::default()
                    };
                    raw.viewports.entry(ViewportId::ROOT).or_default().focused = Some(true);
                    let mut out = ctx.run_ui(raw, |ui| {
                        drawer.editor.as_mut().unwrap().frame(
                            ui, screen, 1.0, &ui::Theme::default(), 1.0, &mut drawer.keys,
                        );
                    });
                    textures.finish(&mut out);
                    assert_eq!(drawer.editor.as_ref().unwrap().label(), Some("text-ready"));
                    assert!(drawer.editor.as_mut().unwrap().take_submission().is_none());

                    // Duplicate notifications are not a new field. Keep fresh
                    // inputs and still let a real Back retire them without sending.
                    drawer.keys.push(Press::Rt);
                    drawer.events.push(enter());
                    drawer.change_text_status(Status::Active);
                    assert_eq!(drawer.keys, vec![Press::Rt]);
                    assert_eq!(drawer.events, vec![enter()]);
                    let DrawerEdge::Retired(reply) = drawer.route_edge(Press::B) else {
                        panic!("Back did not retire the reactivated field");
                    };
                    assert_eq!(reply.is_some(), floating);
                    if let Some(reply) = reply {
                        assert_eq!(reply.key.request_id, 816);
                        assert!(reply.floating && !reply.submitted && reply.text.is_empty());
                    }
                    assert!(drawer.keys.is_empty() && drawer.events.is_empty());
                    assert!(!drawer.commit_waiting && drawer.pending_commit_draft.is_none());
                }
            }
        }

        // In case a dismissal was queued rather than routed synchronously,
        // activation must not swallow it while discarding older edits.
        let escape = egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed: true,
            repeat: false, modifiers: egui::Modifiers::NONE,
        };
        let mut waiting = test_drawer(Some(game_keyboard::Editor::for_game_layer()));
        waiting.mapped = true;
        waiting.keys.extend([Press::A, Press::B, Press::Rt]);
        waiting.unbridged_presses.extend([Press::A, Press::B]);
        waiting.events.extend([enter(), escape.clone()]);
        waiting.change_text_status(Status::Active);
        assert_eq!(waiting.keys, vec![Press::B]);
        assert_eq!(waiting.unbridged_presses, vec![Press::B]);
        assert_eq!(waiting.events, vec![escape]);
        assert!(matches!(waiting.route_edge(Press::B), DrawerEdge::Retired(None)));

        // Callback-only modal remains its own editable owner despite the
        // underlying game's text-method negotiation.
        let mut modal = test_steamworks_drawer(SteamworksTextInputRequest {
            app_id: 77, token: "g11-queue-modal".into(), pid: 67, request_id: 817,
            floating: false, password: false, multiline: false, description: String::new(),
            char_max: 32, existing_text: String::new(), rect: None,
        });
        modal.mapped = true;
        modal.keys.push(Press::Rt);
        modal.events.push(enter());
        modal.change_text_status(Status::Unsupported);
        assert_eq!(modal.keys, vec![Press::Rt]);
        assert_eq!(modal.events, vec![enter()]);
        let DrawerEdge::Retired(Some(reply)) = modal.route_edge(Press::B) else {
            panic!("modal Back was lost");
        };
        assert_eq!(reply.key.request_id, 817);
        assert!(!reply.submitted && reply.text.is_empty());
    }

    #[test]
    fn premap_back_rolls_back_and_merged_sources_debounce_by_semantic_key() {
        let mut drawer = test_drawer(Some(game_keyboard::Editor::new()));
        for key in [Press::Guide, Press::QuickAccess, Press::ToggleOsk, Press::A, Press::X, Press::Rt] {
            assert!(matches!(drawer.route_edge(key), DrawerEdge::Consumed));
        }
        assert!(drawer.keys.is_empty() && !drawer.closing);
        assert!(matches!(drawer.route_edge(Press::B), DrawerEdge::Retired(None)));
        assert!(drawer.closing && matches!(drawer.route_edge(Press::B), DrawerEdge::Consumed));
        let mut menu = GameMenu::default();
        let t = Instant::now();
        for key in [Press::Guide, Press::QuickAccess, Press::ToggleOsk] {
            let trigger = overlay_trigger(key).unwrap();
            assert!(menu.overlay_debounce.try_accept(trigger, t));
            assert!(!menu.overlay_debounce.try_accept(trigger, t + Duration::from_millis(1)));
            assert!(menu.overlay_debounce.try_accept(trigger, t + quick_access::chord_bridge::CHORD_DEBOUNCE));
        }
        assert!(overlay_trigger(Press::A).is_none() && overlay_trigger(Press::X).is_none());
    }

    #[test]
    fn left_menu_osk_handoff_does_not_survive_input_or_account_invalidation() {
        let main = Context::default();
        for account_change in [false, true] {
            let mut left = test_drawer(None);
            left.sheet.open_menu(0.0);
            left.enqueue_press(&main, Press::ToggleOsk, || Some(Owner::Demo));
            assert_eq!(left.osk_after_close.as_ref().map(|handoff| handoff.owner), Some(Owner::Demo));
            let mut layer = GameMenu { drawer: Some(left), ..Default::default() };
            if account_change {
                layer.close_for_account_change();
            } else {
                layer.invalidate_input(true);
            }
            let mut retired = layer.drawer.take().unwrap();
            assert!(retired.finish(&mut BigPicture::default(), true, |_, _| {
                panic!("revoked Guide+X was replayed")
            }).unwrap().is_none());
        }
    }

    #[inline(never)]
    fn guarded_menu_for_replacement(main: &Context) -> (Box<BigPicture>, Drawer, CaptureEpoch) {
        use super::super::focus_arbitrator::FocusEvent;

        let capture = CaptureEpoch::new();
        let mut root = Box::new(BigPicture::default());
        root.apply_focus_event(FocusEvent::GameStarted { app_id: 70300 });
        root.apply_focus_event(FocusEvent::OpenLeftMenu);
        let mut left = test_drawer(None);
        left.sheet.open_menu(0.0);
        left.bridge_owned = true;
        left.bridge_capture = Some(capture.clone());
        left.enqueue_press(main, Press::ToggleOsk, || Some(Owner::Game(70300)));
        (root, left, capture)
    }

    #[test]
    fn delayed_hidden_or_closed_cannot_open_a_revoked_keyboard_even_after_recapture() {
        let main = Context::default();
        for parked in [true, false] {
            let (mut root, mut left, old) = guarded_menu_for_replacement(&main);
            assert!(left.osk_after_close.as_ref().is_some_and(OskHandoff::is_live));
            old.revoke();
            // A later input may have a different live capture on the same bridge.
            left.bridge_capture = Some(CaptureEpoch::new());
            left.parked = parked; // Hidden (parked) and Closed both run finish().
            assert!(left.finish(&mut root, true, |_, _| {
                panic!("a stale chord must not create a replacement OSK")
            }).unwrap().is_none());
            assert!(left.osk_after_close.is_none());
            assert_eq!(root.focus_arbitrator.active_game_for_focus_restore(), Some(70300));
        }
    }

    #[test]
    fn capture_released_during_osk_start_does_not_publish_keyboard_focus() {
        let main = Context::default();
        let (mut root, mut left, capture) = guarded_menu_for_replacement(&main);
        let next = left.finish(&mut root, true, |_, owned| {
            assert!(owned);
            capture.revoke();
            Ok(test_drawer(Some(game_keyboard::Editor::new())))
        }).unwrap();
        assert!(next.is_none());
        assert_eq!(root.focus_arbitrator.active_game_for_focus_restore(), Some(70300));
    }

    fn w53_tally_guard(count: &Arc<std::sync::atomic::AtomicUsize>, trial: bool)
        -> controller_target::TargetSwitchGuard {
        use controller_target::{ArmadaControllerTarget, TargetSwitchGuard};
        let restored = count.clone();
        let mut guard = TargetSwitchGuard::with_restore_hook("/synthetic", ["xb360"], ArmadaControllerTarget::Ds5,
            move |_, _| { restored.fetch_add(1, Ordering::SeqCst); });
        if trial { guard.mark_trial_for_test(); } else { guard.wake = Some(plumber::GameTargetWake::synthetic()); }
        guard
    }

    #[test]
    fn w53_m31a_idle_logic_preserves_diagnostic_trial_and_retires_on_sleep_or_launch() {
        for retire in ["sleep", "account", "launch", "inactive"] {
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut menu = GameMenu::default();
            menu.target_guard = Some(w53_tally_guard(&count, true));
            for _ in 0..3 { menu.sync_target_owner(Playback::Idle, true); }
            assert!(menu.target_guard.as_ref().unwrap().is_trial());
            assert_eq!(count.load(Ordering::SeqCst), 0);
            match retire {
                "sleep" => { menu.invalidate_input(true); menu.invalidate_input(false); }
                "account" => menu.close_for_account_change(),
                "launch" => menu.release_target_for_launch(),
                _ => menu.sync_target_owner(Playback::Idle, false),
            }
            menu.sync_target_owner(Playback::Idle, true);
            assert!(menu.target_guard.is_none());
            assert_eq!(count.load(Ordering::SeqCst), 1, "{retire}");
        }
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut menu = GameMenu::default();
        menu.target_guard = Some(w53_tally_guard(&count, false));
        menu.sync_target_owner(Playback::Idle, true);
        assert_eq!(count.load(Ordering::SeqCst), 1, "idle must drop a game guard");
    }

    #[test]
    fn w53_only_the_surviving_game_takes_one_wake_even_without_a_paused_frame() {
        let current = Playback::Steam(31);
        let mut menu = GameMenu { game: current, ..Default::default() };
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        menu.target_guard = Some(w53_tally_guard(&count, false));
        menu.invalidate_input(true);
        assert!(!menu.take_target_wake(current), "polling a paused frame cannot consume wake");
        menu.invalidate_input(false);
        assert!(menu.take_target_wake(current));
        assert!(!menu.take_target_wake(current));
        menu.invalidate_input(true);
        menu.invalidate_input(false); // wake arrived before a UI frame
        assert!(!menu.take_target_wake(Playback::Steam(32)));
        menu.invalidate_input(true);
        menu.close_for_account_change();
        menu.invalidate_input(false);
        assert!(!menu.take_target_wake(current));
        assert_eq!(count.load(Ordering::SeqCst), 0);
        menu.sync_target_owner(Playback::Idle, true);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn m31a_decky_keyboard_capability_loss_retires_old_hold() {
        use crate::test_textures::FrameTextures;
        fn key(pressed: bool, repeat: bool) -> egui::Event {
            egui::Event::Key { key: egui::Key::Escape, physical_key: Some(egui::Key::Escape),
                pressed, repeat, modifiers: egui::Modifiers::NONE }
        }
        fn keys(ctx: &Context, tex: &mut FrameTextures, drawer: &mut Drawer,
            now: Instant, mut events: Vec<egui::Event>) -> Vec<Press> {
            events.retain(|e| drawer.accepts_seat_event(e));
            drawer.native_decky_input.prepare_raw(&mut events, now);
            let mut raw = egui::RawInput { events, time: Some(now.saturating_duration_since(drawer.started).as_secs_f64()),
                ..Default::default() };
            set_drawer_seat_focus(&mut raw, drawer.keyboard_focus);
            let mut routed = Vec::new();
            let mut out = ctx.run_ui(raw, |ui| {
                routed = if drawer.native_decky_input.blocked() { input::keyboard_post_close_drain(ui.ctx()) }
                    else { input::keyboard(ui.ctx(), false) };
            });
            tex.finish(&mut out);
            routed
        }
        let mut drawer = test_drawer(None);
        drawer.mapped = true;
        drawer.input_epoch = 7;
        let main = Context::default();
        let ctx = Context::default();
        let mut tex = FrameTextures::default();
        let state = client::State::default();
        let t = Instant::now();
        let focus = |drawer: &mut Drawer, msg: Message, at: Instant| {
            let Message::KeyboardFocus(next) = msg else { unreachable!() };
            assert!(drawer.keyboard_focus_changed(next, &main, Some(&ctx), &state, at).is_none());
        };
        focus(&mut drawer, Message::KeyboardFocus(None), t);
        assert!(!drawer.native_decky_input.blocked());
        assert!(drawer.accepts_seat_event(&key(true, false)), "an initial unknown seat is not a withdrawal");
        focus(&mut drawer, Message::KeyboardFocus(Some(true)), t);
        let back = keys(&ctx, &mut tex, &mut drawer, t, vec![key(true, false)]);
        assert_eq!(back, [Press::B]);
        // The separate QuickAccess tests exercise the real child-to-parent B.
        // Inject only its one-shot return receipt here (no Decky host or account).
        Drawer::note_decky_return(&mut drawer.native_decky_input, true, t);
        let held = t + Duration::from_millis(700);
        assert!(keys(&ctx, &mut tex, &mut drawer, held, vec![key(true, true)]).is_empty());
        drawer.native_decky_input.finish_paint(held, false);
        assert!(!drawer.native_decky_input.permits(Press::A, false, held));
        assert!(ctx.input(|i| i.key_down(egui::Key::Escape)));
        drawer.keys.push(Press::B);
        drawer.events.push(key(true, true));
        focus(&mut drawer, Message::KeyboardFocus(None), held);
        assert!(drawer.mapped && !drawer.closing && drawer.input_epoch == 7);
        assert!(drawer.events.is_empty() && drawer.keys.is_empty());
        assert!(ctx.input(|i| !i.key_down(egui::Key::Escape)));
        assert!(!drawer.native_decky_input.permits(Press::A, false, held));
        assert!(keys(&ctx, &mut tex, &mut drawer, held, vec![key(true, true)]).is_empty());
        let nav_key = egui::Event::Key { key: egui::Key::ArrowDown, physical_key: None, pressed: true,
            repeat: false, modifiers: egui::Modifiers::NONE };
        assert!(drawer.accepts_seat_event(&nav_key), "pad navigation protocol is not a physical keyboard");
        // A repeated no-keyboard report cannot reset the silence deadline.
        focus(&mut drawer, Message::KeyboardFocus(None), held + Duration::from_millis(400));
        let quiet = held + Duration::from_millis(501);
        assert!(keys(&ctx, &mut tex, &mut drawer, quiet, vec![]).is_empty());
        drawer.native_decky_input.finish_paint(quiet, false);
        assert!(!drawer.native_decky_input.permits(Press::Guide, false, quiet));
        let actions: Vec<_> = [Press::A].into_iter()
            .filter(|key| drawer.native_decky_input.permits(*key, false, quiet)).collect();
        assert_eq!(actions, [Press::A]);
        // Follow a surviving navigation-protocol edge through the same egui
        // key mapper, alongside a repeat from the gone physical keyboard.
        let down = keys(&ctx, &mut tex, &mut drawer, quiet, vec![key(true, true), nav_key]);
        assert_eq!(down, [Press::Move(crate::bigpicture::focus::Dir::Down)]);
        let up = egui::Event::Key { key: egui::Key::ArrowDown, physical_key: None,
            pressed: false, repeat: false, modifiers: egui::Modifiers::NONE };
        assert!(keys(&ctx, &mut tex, &mut drawer, quiet, vec![up]).is_empty());
        // Enter's held-key snapshot is drained by seat.rs; the drawer receives
        // no new down. Even a later release alone cannot trigger a parent action.
        focus(&mut drawer, Message::KeyboardFocus(Some(true)), quiet);
        assert!(keys(&ctx, &mut tex, &mut drawer, quiet, vec![]).is_empty());
        assert!(keys(&ctx, &mut tex, &mut drawer, quiet, vec![key(false, false)]).is_empty());
        assert_eq!(keys(&ctx, &mut tex, &mut drawer, quiet, vec![key(true, false)]), [Press::B]);
        assert!(keys(&ctx, &mut tex, &mut drawer, quiet, vec![key(false, false)]).is_empty());
        focus(&mut drawer, Message::KeyboardFocus(Some(false)), quiet);
        assert!(drawer.closing, "real exclusive focus loss still closes the layer");
    }

    #[test]
    fn w41_decky_configure_retires_missing_old_releases_but_fences_the_new_seat() {
        let mut drawer = test_drawer(None);
        let base = Instant::now();
        let enter = |pressed| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let contact = |pressed| egui::Event::PointerButton {
            pos: Pos2::new(30.0, 40.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        drawer.native_decky_input.prepare_raw(&mut vec![enter(true), contact(true)], base);
        drawer.native_decky_input.arm(base);
        let configure = base + Duration::from_millis(600);
        let drain = &mut drawer.native_decky_input;
        drain.prepare_raw(&mut Vec::new(), configure);
        assert_eq!(drain.finish_paint(configure, false), None);
        assert!(drain.blocked(), "the retiring seat never forwards these old releases");

        drawer.retire_decky_seat_epoch(configure);
        let drain = &mut drawer.native_decky_input;
        assert!(!drain.permits(Press::A, false, configure));
        assert!(drain.permits(Press::QuickAccess, false, configure));
        let quiet = configure + Duration::from_millis(501);
        drain.prepare_raw(&mut Vec::new(), quiet);
        assert_eq!(drain.finish_paint(quiet, false), None);
        assert!(!drain.blocked(), "old holds must not trap the returned drawer");
        assert!(!drain.permits(Press::Guide, false, quiet));
        assert!(drain.permits(Press::A, false, quiet));

        // A subsequent Configure during only the Guide tail also cannot
        // prematurely expose an ambiguous pad Guide to the new route.
        drawer.retire_decky_seat_epoch(quiet);
        let drain = &mut drawer.native_decky_input;
        assert!(!drain.permits(Press::Guide, false, quiet));
        let mut down = vec![enter(true)];
        drain.prepare_raw(&mut down, quiet);
        assert!(down.is_empty());
        let released = quiet + Duration::from_millis(501);
        drain.prepare_raw(&mut Vec::new(), released);
        assert_eq!(drain.finish_paint(released, false), None);
        assert!(drain.blocked(), "a real new-epoch hold still needs its own release");
        drain.prepare_raw(&mut vec![enter(false)], released);
        assert_eq!(drain.finish_paint(released, false), Some(Duration::ZERO));
        assert!(drain.blocked(), "the release paint is still inert");
        drain.prepare_raw(&mut Vec::new(), released);
        assert_eq!(drain.finish_paint(released, false), None);
        assert!(!drain.blocked());
    }

    #[test]
    fn w41_decky_configure_without_an_active_gate_keeps_the_direct_route_open() {
        let mut drawer = test_drawer(None);
        let now = Instant::now();
        drawer.retire_decky_seat_epoch(now);
        assert!(!drawer.native_decky_input.blocked());
        assert!(drawer.native_decky_input.permits(Press::Guide, false, now));
    }

    #[test]
    fn unmapped_replacement_worker_exit_drains_chord_without_changing_normal_crash_policy() {
        // Keep the independent crash control out of the replacement's stack frame.
        #[inline(never)]
        fn ordinary_crash_drains_chord() -> bool {
            test_drawer(None).drain_chord_on_finish(false)
        }
        let main = Context::default();
        let (mut root, mut left, _) = guarded_menu_for_replacement(&main);
        let mut next = left.finish(&mut root, true, |_, owned| {
            assert!(owned);
            let mut keyboard = test_drawer(Some(game_keyboard::Editor::new()));
            keyboard.bridge_owned = owned;
            Ok(keyboard)
        }).unwrap().unwrap();
        assert!(next.drain_chord_on_finish(false));
        assert!(!next.drain_chord_on_finish(true), "an already-retiring worker does not send RETIRE twice");
        assert!(!ordinary_crash_drains_chord(), "ordinary crashes still reset immediately");
        next.replacement_capture = None; // first MAPPED consumes the marker
        assert!(!next.drain_chord_on_finish(false));
    }

    #[test]
    fn osk_replacement_start_error_consumes_request_and_returns_logical_game_focus() {
        use super::super::focus_arbitrator::{FocusEvent, ForegroundLayer, InputRoutingTarget};

        let main = Context::default();
        let app_id = 70300;
        let mut root = BigPicture::default();
        root.apply_focus_event(FocusEvent::GameStarted { app_id });
        root.apply_focus_event(FocusEvent::OpenLeftMenu);
        let mut left = test_drawer(None);
        left.sheet.open_menu(0.0);
        left.mapped = true;
        left.bridge_owned = true;
        left.bridge_capture = Some(CaptureEpoch::new());

        left.enqueue_press(&main, Press::ToggleOsk, || Some(Owner::Game(app_id)));
        // Before the outgoing worker completes, the request is pending, not an active OSK.
        assert!(left.closing);
        assert!(left.bridge_owned);
        assert_eq!(left.osk_after_close.as_ref().map(|handoff| handoff.owner), Some(Owner::Game(app_id)));
        assert_eq!(root.focus_arbitrator.active_layer(), ForegroundLayer::LeftSteamMenu);

        // Inject a synchronous Drawer::open failure once the old worker is gone.
        let err = left.finish(&mut root, true, |owner, owned| {
            assert_eq!(owner, Owner::Game(app_id));
            assert!(owned);
            Err(std::io::Error::other("fixture worker spawn failed"))
        });
        let Err(err) = err else { panic!("expected replacement startup error") };
        assert_eq!(err.to_string(), "fixture worker spawn failed");
        assert!(left.osk_after_close.is_none());
        assert!(left.keys.is_empty());
        assert_eq!(root.focus_arbitrator.active_game_for_focus_restore(), Some(app_id));
        assert_eq!(root.focus_arbitrator.routing_target(), InputRoutingTarget::RunningGame);
        assert_eq!(root.focus_arbitrator.overlay_active_for_game(), None);
    }

    #[test]
    fn forced_and_superseded_drawer_close_emits_cancel_reply_while_game_dismiss_does_not() {
        // 1. Forced close (account change / map_limit / failed submit) emits submitted=false reply once.
        let mut forced = test_steamworks_drawer(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-drawer-forced".into(),
            pid: 55,
            request_id: 901,
            floating: false,
            password: false,
            multiline: false,
            description: "Hero".into(),
            char_max: 24,
            existing_text: "Fox".into(),
            rect: None,
        });
        let reply = forced.close(None).expect("forced close must emit cancel reply");
        assert_eq!(reply.key.token, "tok-drawer-forced");
        assert_eq!(reply.key.request_id, 901);
        assert_eq!(reply.key.app_id, 553420);
        assert!(!reply.floating);
        assert!(!reply.submitted);
        assert_eq!(reply.text, "Fox");
        assert!(forced.closing);
        assert_eq!(forced.close(None), None);

        // 2. Superseded active drawer in open_game_keyboard_for_request emits cancel reply.
        let mut prev = test_steamworks_drawer(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-drawer-superseded".into(),
            pid: 55,
            request_id: 902,
            floating: true,
            password: false,
            multiline: false,
            description: String::new(),
            char_max: 0,
            existing_text: String::new(),
            rect: Some((0, 0, 100, 30)),
        });
        let sub = prev.editor.as_mut().and_then(game_keyboard::Editor::take_submission);
        assert!(sub.is_none());
        let superseded_reply = prev.close(sub).expect("superseded close must emit cancel reply");
        assert_eq!(superseded_reply.key.request_id, 902);
        assert!(superseded_reply.floating);
        assert!(!superseded_reply.submitted);

        // 3. Game-initiated dismiss (dismiss_game_keyboard_request) must NOT emit a duplicate reply.
        let mut dismissed = test_steamworks_drawer(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-drawer-dismiss".into(),
            pid: 55,
            request_id: 903,
            floating: true,
            password: false,
            multiline: false,
            description: String::new(),
            char_max: 0,
            existing_text: String::new(),
            rect: None,
        });
        dismissed.editor.as_mut().unwrap().dismiss_from_game();
        assert_eq!(dismissed.close(None), None);

        // 4. GameMenu::close_for_account_change and invalidate_input queue cancel replies for flush.
        let mut menu = GameMenu::default();
        menu.drawer = Some(test_steamworks_drawer(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-menu-account".into(),
            pid: 55,
            request_id: 904,
            floating: false,
            password: false,
            multiline: false,
            description: String::new(),
            char_max: 16,
            existing_text: "Seed".into(),
            rect: None,
        }));
        menu.close_for_account_change();
        assert_eq!(menu.pending_text_replies.len(), 1);
        assert_eq!(menu.pending_text_replies[0].key.request_id, 904);
        assert!(!menu.pending_text_replies[0].submitted);
        assert_eq!(menu.pending_text_replies[0].text, "Seed");

        menu.drawer = Some(test_steamworks_drawer(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-menu-invalidate".into(),
            pid: 55,
            request_id: 905,
            floating: true,
            password: false,
            multiline: false,
            description: String::new(),
            char_max: 0,
            existing_text: String::new(),
            rect: None,
        }));
        menu.invalidate_input(true);
        assert_eq!(menu.pending_text_replies.len(), 2);
        assert_eq!(menu.pending_text_replies[1].key.request_id, 905);
        assert!(menu.pending_text_replies[1].floating);
        assert!(!menu.pending_text_replies[1].submitted);
    }

    #[test]
    fn steamworks_modal_osk_does_not_require_swaysock_under_kwin() {
        let modal_req = SteamworksTextInputRequest {
            app_id: 70300,
            token: "tok-modal".into(),
            pid: 42,
            request_id: 1,
            floating: false,
            password: false,
            multiline: false,
            description: "Name".into(),
            char_max: 32,
            existing_text: String::new(),
            rect: None,
        };
        // Modal request without SWAYSOCK (KWin/Plasma): owner is None so Guard::connect is skipped.
        assert!(steamworks_keyboard_owner(&modal_req, false).is_none());
        // Modal request with SWAYSOCK (Sway): attaches Owner::Game.
        assert!(steamworks_keyboard_owner(&modal_req, true).is_some());

        // Floating request always requires Owner::Game regardless of SWAYSOCK.
        let mut floating_req = modal_req;
        floating_req.floating = true;
        assert!(steamworks_keyboard_owner(&floating_req, false).is_some());
        assert!(steamworks_keyboard_owner(&floating_req, true).is_some());
    }

    #[test]
    fn feedback_vs_passive_toast_visibility_under_direct_scanout() {
        let chat = crate::app::Toast::chat_for_test("Alice", "Hey", 20.0);
        let feedback = crate::app::Toast::feedback_for_test("Screenshot saved", "VVVVVV", 20.0);
        assert!(!has_visible_feedback_toasts(std::slice::from_ref(&chat), 10.0));
        assert!(has_visible_feedback_toasts(std::slice::from_ref(&feedback), 10.0));
        assert!(!has_visible_feedback_toasts(std::slice::from_ref(&feedback), 25.0));
    }

    #[test]
    fn drawer_syncs_skin_and_decky_prefs_into_drawer_ctx() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let mut bp = BigPicture::game_drawer();
        let ctx = egui::Context::default();
        let css_key = egui::Id::unique("aurora_decky_live_theme_css");

        ctx.data_mut(|d| d.insert_temp(css_key, String::from("stale-css")));
        sync_drawer_skin_and_decky_prefs(&mut bp, &ctx, true, true, 1.25);

        assert_eq!(bp.skin.active_skin(), ActiveSkin::SteamGameMode);
        assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&ctx));
        assert_eq!(
            ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_reduced_motion"))),
            Some(true)
        );
        assert_eq!(
            ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast"))),
            Some(true)
        );
        assert_eq!(
            ctx.data(|d| d.get_temp::<u8>(egui::Id::unique("aurora_decky_live_scale_pct"))),
            Some(125_u8)
        );
        assert_eq!(ctx.data(|d| d.get_temp::<String>(css_key)), None);

        // Unchanged sync preserves cached CSS; changing any value invalidates it.
        ctx.data_mut(|d| d.insert_temp(css_key, String::from("cached-css")));
        sync_drawer_skin_and_decky_prefs(&mut bp, &ctx, true, true, 1.25);
        assert_eq!(
            ctx.data(|d| d.get_temp::<String>(css_key)),
            Some(String::from("cached-css"))
        );

        // A legacy model and stale context must never flip the root back.
        bp.skin.set_skin(ActiveSkin::AuroraDefault);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault));
        sync_drawer_skin_and_decky_prefs(&mut bp, &ctx, true, true, 1.25);
        assert_eq!(bp.skin.active_skin(), ActiveSkin::SteamGameMode);
        assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&ctx));
        assert_eq!(ctx.data(|d| d.get_temp::<String>(css_key)), None);
    }

    #[test]
    fn fresh_drawer_cannot_adopt_a_legacy_skin_on_first_sync() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let mut drawer = BigPicture::game_drawer();
        drawer.skin.set_skin(ActiveSkin::AuroraDefault);
        let ctx = egui::Context::default();
        sync_drawer_skin_and_decky_prefs(&mut drawer, &ctx, false, false, 1.0);
        assert_eq!(drawer.skin.active_skin(), ActiveSkin::SteamGameMode);
        assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&ctx));
    }

    #[test]
    fn resolve_game_keyboard_owner_supports_steam_and_non_steam_shortcuts() {
        assert_eq!(
            resolve_game_keyboard_owner(true, Playback::Idle, false),
            Some(Owner::Demo)
        );
        assert_eq!(
            resolve_game_keyboard_owner(false, Playback::Steam(553420), false),
            None
        );
        assert_eq!(
            resolve_game_keyboard_owner(
                false,
                Playback::Shortcut { serial: 7, profile: None },
                false,
            ),
            None
        );
        assert_eq!(
            resolve_game_keyboard_owner(false, Playback::Steam(553420), true),
            Some(Owner::Game(553420))
        );
        assert_eq!(
            resolve_game_keyboard_owner(
                false,
                Playback::Shortcut { serial: 7, profile: Some(999) },
                true,
            ),
            Some(Owner::Game(999))
        );
        assert_eq!(
            resolve_game_keyboard_owner(
                false,
                Playback::Shortcut { serial: 7, profile: None },
                true,
            ),
            Some(Owner::Shortcut)
        );
        assert_eq!(
            resolve_game_keyboard_owner(false, Playback::Idle, true),
            None
        );
        assert_eq!(
            resolve_game_keyboard_owner(false, Playback::Multiple, true),
            None
        );
    }
}
