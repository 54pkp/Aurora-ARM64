//! ROOT-only, cached-art screen saver. An idle UI is not authorization to
//! suspend, change brightness, capture a game or fetch additional artwork.
use egui::{Context, Event, Id, Ui, ViewportId};
use std::time::{Duration, Instant};
use super::input::Press;
mod slideshow;

const PREVIEW_LIMIT: Duration = Duration::from_secs(30);
const SAFETY_RECHECK: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind { Automatic, Preview }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    owner: model::SteamId,
    login: u64,
    playing_revision: u64,
    wake_epoch: u64,
    visit: u64,
    apps: u64,
    local: u64,
    library: u64,
    on_ac: bool,
    // Automatic only: exact contiguous AC/Battery observation generation.
    // A loss/reacquisition or A -> B -> A change cannot keep the old idle.
    power_generation: u64,
    minutes: u16,
    kind: Kind,
}

#[derive(Clone, Default)]
struct Saver {
    scope: Option<Scope>,
    eligible_since: Option<Instant>,
    last_auto_sample: Option<(Instant, u64)>,
    started: Option<Instant>,
    slides: Option<slideshow::Slideshow>,
    exhausted: bool,
    preview_armed: Option<Instant>,
    preview_ticket: Option<PreviewRequest>,
    wake: bool,
    fence: WakeFence,
}

#[derive(Clone, Copy, Debug, Default)]
struct WakeFence {
    active: bool,
    neutral_frame: Option<u64>,
    busy_frame: Option<u64>,
}

impl WakeFence {
    fn begin(&mut self) { self.active = true; self.neutral_frame = None; self.busy_frame = None; }
    // A release can be a click. A discarded egui pass is not another
    // neutral frame: keep the returned UI disabled for the entire frame.
    fn swallow(&mut self, frame: u64, busy: bool) -> bool {
        if !self.active { return false; }
        if busy {
            self.neutral_frame = None;
            self.busy_frame = Some(frame);
            return true;
        }
        // The wake pass already consumed edges; a re-layout pass of that
        // same frame may see no events, but that is not neutral evidence.
        if self.busy_frame == Some(frame) { return true; }
        match self.neutral_frame {
            None => { self.neutral_frame = Some(frame); true }
            Some(previous) if previous == frame => true,
            Some(_) => { self.active = false; self.neutral_frame = None; self.busy_frame = None; false }
        }
    }
}

impl Saver {
    fn scope_lost(&self, current: Option<Scope>) -> bool {
        current.is_none() || self.scope != current
            || current.is_some_and(|s| s.kind == Kind::Automatic && s.minutes == 0)
    }

    fn start_scope(&mut self, current: Option<Scope>, now: Instant) {
        *self = Self { scope: current, eligible_since: Some(now), ..Self::default() };
    }

    fn stable_for(&self, now: Instant) -> Duration {
        self.eligible_since.and_then(|since| now.checked_duration_since(since))
            .unwrap_or(Duration::ZERO)
    }

    fn automatic_interval_lost(&self, now: Instant, idle: u64, minutes: u16) -> bool {
        // The platform activity clock may reset before ROOT sees (or after
        // another layer consumes) a corresponding local input edge.
        self.last_auto_sample.is_some_and(|(at, previous_idle)| now < at || idle < previous_idle)
            || ((self.started.is_some() || self.slides.is_some())
                && !automatic_due(minutes, idle, self.stable_for(now)))
    }

    fn retire_cover(&mut self, now: Instant) {
        self.started = None;
        self.slides = None;
        self.eligible_since = Some(now);
        self.last_auto_sample = None;
        self.exhausted = false;
        self.preview_armed = None;
        self.preview_ticket = None;
        self.wake = false;
    }

    fn drain_wake(&mut self, frame: u64, now: Instant, busy: bool) -> bool {
        debug_assert!(self.fence.active);
        // Held/repeated wake and the neutral release interval are activity,
        // even if the platform input clock only saw the first down edge.
        self.eligible_since = Some(now);
        self.exhausted = false;
        self.wake = false;
        self.fence.swallow(frame, busy)
    }
}

fn state_id() -> Id { Id::new("w49-root-cached-screen-saver") }
fn preview_id() -> Id { Id::new("w49-root-cached-screen-saver-preview") }

/// Exact Settings opener; no game or screenshot data in the witness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreviewVisit {
    owner: model::SteamId,
    login: u64,
    visit: u64,
    since: u64,
    wake_epoch: u64,
}
impl PreviewVisit {
    pub(crate) fn new(owner: model::SteamId, login: u64, visit: u64, since: u64) -> Self {
        Self { owner, login, visit, since, wake_epoch: saver_wake_epoch() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewRequest { frame: u64, origin: PreviewVisit }
impl PreviewRequest {
    fn valid_at(self, frame: u64, current: Option<PreviewVisit>) -> bool {
        current == Some(self.origin)
            && frame.checked_sub(self.frame).is_some_and(|age| (1..=2).contains(&age))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewStatus { Queued, Loading, Started, NotAllowed, NoArt, SourceUnavailable, Revoked, Finished, Cancelled }
impl PreviewStatus {
    fn pending(self) -> bool { matches!(self, Self::Queued | Self::Loading | Self::Started) }
}

#[derive(Clone, Copy)]
struct PreviewReceipt { request: PreviewRequest, status: PreviewStatus }
impl PreviewReceipt {
    fn accepts(self, ticket: PreviewRequest, status: PreviewStatus) -> bool {
        self.request == ticket && self.status.pending()
            && !matches!((self.status, status), (PreviewStatus::Started, PreviewStatus::Queued | PreviewStatus::Loading))
    }
}
thread_local! {
    // Settings row projection has no Context; this UI-thread receipt contains
    // only the exact originating visit and the bounded request outcome.
    static PREVIEW_RECEIPT: std::cell::Cell<Option<PreviewReceipt>> = const { std::cell::Cell::new(None) };
}
pub(crate) fn preview_status(origin: PreviewVisit) -> Option<PreviewStatus> {
    PREVIEW_RECEIPT.with(|slot| {
        let r = slot.get()?;
        if r.request.origin != origin { slot.set(None); return None; }
        Some(r.status)
    })
}
fn report_preview(ticket: PreviewRequest, status: PreviewStatus) {
    PREVIEW_RECEIPT.with(|slot| {
        if slot.get().is_some_and(|r| r.accepts(ticket, status)) {
            slot.set(Some(PreviewReceipt { request: ticket, status }));
        }
    });
}
fn terminal_preview(saver: &mut Saver, status: PreviewStatus) {
    if let Some(ticket) = saver.preview_ticket.take() { report_preview(ticket, status); }
}

pub(super) fn saver_wake_epoch() -> u64 {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { crate::odin_resume::recovery::global_wake_epoch() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { 0 }
}

pub(crate) fn native_source_available() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { crate::odin_session::is_drm_session() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { false }
}

pub(crate) fn request_preview(ctx: &Context, origin: PreviewVisit) {
    if ctx.viewport_id() != ViewportId::ROOT || ctx.will_discard() { return; }
    if preview_status(origin).is_some_and(PreviewStatus::pending) { return; }
    let ticket = PreviewRequest { frame: ctx.cumulative_frame_nr(), origin };
    let allowed = native_source_available() && origin.wake_epoch == saver_wake_epoch()
        && origin.owner != 0 && origin.login != 0;
    PREVIEW_RECEIPT.with(|slot| slot.set(Some(PreviewReceipt {
        request: ticket, status: if allowed { PreviewStatus::Queued } else { PreviewStatus::NotAllowed },
    })));
    if allowed { ctx.data_mut(|d| d.insert_temp(preview_id(), ticket)); }
    ctx.request_repaint();
}

fn preview_visit(app: &crate::app::SteamApp, ctx: &Context) -> Option<PreviewVisit> {
    let bp = &app.bigpicture;
    let owner = crate::offline_ui::session_owner(&app.state)?;
    (ctx.viewport_id() == ViewportId::ROOT && super::settings::saver_customization_root(bp))
        .then(|| PreviewVisit::new(owner, app.state.launch_epoch, bp.page_focus_epoch, bp.page_since.to_bits()))
}

fn ordinary(press: Press) -> bool {
    matches!(press, Press::Move(_) | Press::A | Press::B | Press::X | Press::Y |
        Press::Lb | Press::Rb | Press::Lt | Press::Rt | Press::L3 | Press::R3 |
        Press::Scroll(_) | Press::Start | Press::Select)
}

/// Called at the existing ROOT delivery boundary, not by the device producer.
/// Hardware/safety presses are never consumed.
pub(super) fn consume_pad_wake(ctx: &Context, press: Press) -> bool {
    if ctx.viewport_id() != ViewportId::ROOT { return false; }
    let owned = ctx.data_mut(|d| {
        let Some(mut saver) = d.get_temp::<Saver>(state_id()) else { return false; };
        if saver.started.is_none() && !saver.fence.active { return false; }
        saver.wake = true;
        if ordinary(press) { saver.fence.begin(); }
        d.insert_temp(state_id(), saver);
        ordinary(press)
    });
    if owned { ctx.request_repaint(); }
    owned
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn automatic_power_policy(
    observed: Option<(super::system::power::IdlePowerSource, u64)>,
    minutes_for: impl FnOnce(bool) -> u16,
) -> Option<(bool, u64, u16)> {
    let (source, generation) = observed?;
    if generation == 0 { return None; }
    let on_ac = source == super::system::power::IdlePowerSource::Ac;
    Some((on_ac, generation, minutes_for(on_ac)))
}

fn automatic_due(minutes: u16, idle: u64, stable: Duration) -> bool {
    let needed = u64::from(minutes) * 60;
    minutes != 0 && idle >= needed && stable.as_secs() >= needed
}

// The cached AC/battery preference expires after 15s, while a configured
// idle interval can last minutes. Keep a quiet launcher sampling the real
// readback; the normal async worker still owns all preference IO.
fn automatic_recheck(minutes: u16, idle: u64, stable: Duration) -> Duration {
    let needed = u64::from(minutes) * 60;
    let left = needed.saturating_sub(idle.min(stable.as_secs()));
    if left == 0 { SAFETY_RECHECK } else { Duration::from_secs(left).min(SAFETY_RECHECK) }
}

fn inputs(ctx: &Context) -> (bool, bool) {
    ctx.input(|i| {
        let event = i.events.iter().any(|e| matches!(e,
            Event::Key { .. } | Event::PointerMoved(_) | Event::PointerButton { .. } |
            Event::MouseWheel { .. } | Event::Touch { .. } | Event::Text(_) | Event::Paste(_)));
        let held = !i.keys_down.is_empty() || i.pointer.any_down();
        (event, held)
    })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn clear_wake_edges(bp: &mut super::BigPicture, ui: &mut Ui, reset_pad: bool) {
    let ctx = ui.ctx().clone();
    if reset_pad {
        // Same producer generation barrier as the existing PIN input fence.
        super::input::pad_focus_changed(&ctx, false);
        super::input::pad_focus_changed(&ctx, super::handoff::focused(&ctx));
    }
    bp.queued.retain(|p| !ordinary(*p));
    let _ = bp.focus.take_press();
    bp.modal_keys.clear();
    bp.pointer_hint = None;
    bp.handoff_tap = None;
    bp.osk.cancel_confirm();
    ctx.stop_dragging();
    // Preserve lifecycle/focus events; suppress only the saver-owned UI edges.
    ctx.input_mut(|i| i.events.retain(|e| !matches!(e,
        Event::Key { .. } | Event::PointerMoved(_) | Event::PointerButton { .. } |
        Event::MouseWheel { .. } | Event::Touch { .. } | Event::Text(_) | Event::Paste(_))));
    ui.disable();
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn scope(app: &crate::app::SteamApp, ctx: &Context, kind: Kind) -> Option<Scope> {
    use super::{Page, Playback, Tab, focus_arbitrator::ForegroundLayer};
    let bp = &app.bigpicture;
    let Some(owner) = crate::offline_ui::session_owner(&app.state) else {
        super::system::SystemStatus::retire_saver_power_origin(ctx);
        return None;
    };
    if !crate::odin_session::is_drm_session() || ctx.viewport_id() != ViewportId::ROOT
        || !super::handoff::focused(ctx) || super::qa_state::ui_enabled(ctx)
        || app.demo || app.exiting || !app.state.online() || app.state.launch_epoch == 0
        || app.state.playing.is_some() || app.state.launching.is_some()
        || app.resume.as_ref().is_none_or(|m| m.preparing() || m.has_pending())
        || app.ask_language.is_some() || app.friend_dialog.is_some() || app.activate.is_some()
        || app.launch_popup.is_some() || app.web_fallback.is_some() || app.overlay.ingame.is_some()
        || !bp.active || bp.in_game() || bp.deck_preview || bp.windowed
        || !bp.skin.active_skin().is_steam_game_mode() || !matches!(bp.playback, Playback::Idle)
        || bp.shortcut_snapshot_owner != Some(owner) || client::pads::active_game_app_id() != 0
        || bp.focus_arbitrator.active_layer() != ForegroundLayer::LauncherBase
        || bp.pin_session_scope != super::system::family_pin::PinSessionScope::new(Some(owner), app.state.launch_epoch)
        || bp.pin_controller.is_none() || bp.pin_modal_open() || bp.is_lock_screen_active() || bp.pin_input_boundary
        || bp.cloud_conflict.is_open() || bp.activate_product.is_open() || bp.launch_dialog
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.osk_open()
        || bp.game_gear_menu.is_some() || bp.library_filter_drawer.is_some() || bp.shortcut_picker.is_some()
        || bp.magnifier_active || bp.guide_chord_sheet || bp.video_on || bp.embedded.is_some()
        || bp.store_shot_view.is_some() || bp.sys_status.battery_alert()
    {
        super::system::SystemStatus::retire_saver_power_origin(ctx);
        return None;
    }
    let wake_epoch = saver_wake_epoch();
    let (on_ac, power_generation, minutes) = match kind {
        Kind::Automatic => {
            if !matches!(bp.page(), Page::Tab(Tab::Home | Tab::Library)) {
                super::system::SystemStatus::retire_saver_power_origin(ctx);
                return None;
            }
            automatic_power_policy(super::system::SystemStatus::saver_power_origin(ctx, owner,
                app.state.launch_epoch, app.state.playing_revision, bp.page_focus_epoch, wake_epoch),
                |on_ac| super::system::display_ergonomics::saver_minutes(ctx, on_ac))?
        }
        Kind::Preview => {
            // Explicit preview retains its original gate and never spends
            // an automatic source ticket/idle window.
            super::system::SystemStatus::retire_saver_power_origin(ctx);
            if !super::settings::saver_customization_root(bp)
                || bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings) {
                return None;
            }
            let on_ac = bp.sys_status.on_ac_power()?;
            (on_ac, 0, super::system::display_ergonomics::saver_minutes(ctx, on_ac))
        }
    };
    // A game can start and end between launcher draws. The actor's actual
    // play revision prevents an old eligible_since from spanning that gap.
    // A full wake/reconnect cycle may finish before another ROOT draw.
    Some(Scope { owner, login: app.state.launch_epoch, playing_revision: app.state.playing_revision,
        wake_epoch, visit: bp.page_focus_epoch,
        apps: app.apps_rev, local: app.local_rev, library: bp.library_cache_rev, on_ac, power_generation,
        minutes, kind })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn sources(app: &mut crate::app::SteamApp, ctx: &Context, scope: Scope, rect: egui::Rect)
    -> Result<Vec<slideshow::Candidate>, PreviewStatus>
{
    // Same extension's in-memory hidden set, current owner and real running
    // shortcut inventory. No fallback to a previous visitor or disk scan.
    let mut actions = Vec::new();
    let hidden = super::screens::with_library(app, &mut actions, |lib, cx| {
        (crate::offline_ui::session_owner(cx.state) == Some(scope.owner)
            && lib.bp_shortcut_count_for(scope.owner).is_some()
            && lib.running_shortcuts().is_empty()).then(|| lib.hidden_set())
    }).flatten().ok_or(PreviewStatus::SourceUnavailable)?;
    if !actions.is_empty() { return Err(PreviewStatus::SourceUnavailable); }
    let owned = app.state.apps.as_ref().ok_or(PreviewStatus::SourceUnavailable)?;
    let pixels = rect.size() * ctx.pixels_per_point();
    let mut out = Vec::new();
    for (&id, app) in owned.iter().filter(|(id, app)| app.app_id == **id
        && app.kind.eq_ignore_ascii_case("game") && app.store_assets && !hidden.contains(*id))
        .filter(|(id, _)| app.state.has_current_catalog_license(**id)
            && { let status = client::family::inspect(&app.state, **id);
                status.is_owned_by_viewer() || matches!(status.ownership, client::family::Ownership::NoFamily) })
        .take(8)
    {
        let _ = app;
        for uri in [model::art::hero(id), model::art::header(id)] {
            if let Some(c) = slideshow::candidate(id, &uri, pixels) { out.push(c); }
        }
    }
    if out.is_empty() { Err(PreviewStatus::NoArt) } else { Ok(out) }
}

/// Only the ordinary ROOT launcher can be covered. Every early return gives
/// the existing UI its normal draw path; a missing cached image never makes
/// a black screen.
pub(super) fn intercept(app: &mut crate::app::SteamApp, ui: &mut Ui) -> bool {
    if ui.ctx().viewport_id() == ViewportId::ROOT {
        let origin = preview_visit(app, ui.ctx());
        PREVIEW_RECEIPT.with(|slot| {
            if slot.get().is_some_and(|r| Some(r.request.origin) != origin) { slot.set(None); }
        });
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { return intercept_native(app, ui); }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (app, ui); false }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn intercept_native(app: &mut crate::app::SteamApp, ui: &mut Ui) -> bool {
    let ctx = ui.ctx().clone();
    if ctx.viewport_id() != ViewportId::ROOT { return false; }
    let now = Instant::now();
    let frame = ctx.cumulative_frame_nr();
    let mut saver = ctx.data(|d| d.get_temp::<Saver>(state_id())).unwrap_or_default();
    let wake_epoch = saver_wake_epoch();
    let origin = preview_visit(app, &ctx);
    let preview = ctx.data_mut(|d| {
        let ticket = d.get_temp::<PreviewRequest>(preview_id())?;
        if ticket.frame == frame && origin == Some(ticket.origin) { return None; }
        d.remove::<PreviewRequest>(preview_id());
        if ticket.valid_at(frame, origin) { Some(ticket) }
        else { report_preview(ticket, PreviewStatus::Revoked); None }
    });
    let (edge, held) = inputs(&ctx);
    let idle = app.screensaver_idle_secs(now);
    let was_active = saver.started.is_some();
    let kind = if preview.is_some() || saver.preview_ticket.is_some() || saver.preview_armed.is_some() || (saver.scope.is_some_and(|s| s.kind == Kind::Preview) && (saver.started.is_some() || saver.slides.is_some())) {
        Kind::Preview
    } else { Kind::Automatic };

    // Preserve original launcher PIN wake bookkeeping before we can skip
    // normal drawing. The existing monitor cache owns power observations.
    if was_active || saver.slides.is_some() || preview.is_some() {
        app.bigpicture.poll_resume_pin_lock();
        app.bigpicture.sys_status = app.bigpicture.system.snapshot(false, Some(&ctx));
    }
    let current = if ui.is_enabled() {
        scope(app, &ctx, kind).filter(|s| s.wake_epoch == wake_epoch
            && (s.kind != Kind::Preview || preview.or(saver.preview_ticket)
                .is_some_and(|t| Some(t.origin) == origin)))
    } else {
        super::system::SystemStatus::retire_saver_power_origin(&ctx);
        None
    };
    let queued = app.bigpicture.queued.iter().any(|p| ordinary(*p));
    let interaction = edge || held || queued || saver.wake;
    let timeout = saver.started.is_some_and(|t| kind == Kind::Preview
        && now.checked_duration_since(t).is_none_or(|elapsed| elapsed >= PREVIEW_LIMIT));
    let scope_lost = saver.scope_lost(current);
    let automatic_reset = !scope_lost && current.is_some_and(|s| s.kind == Kind::Automatic
        && saver.automatic_interval_lost(now, idle, s.minutes));

    if automatic_reset || (was_active && (scope_lost || interaction || timeout)) {
        // Pending art has the same idle authority as a painted cover, but
        // only a cover that actually drew may consume a wake gesture.
        // Focus remains on the original page; there is nothing to restore.
        terminal_preview(&mut saver, if scope_lost { PreviewStatus::Revoked } else { PreviewStatus::Finished });
        saver.retire_cover(now);
        if was_active && interaction {
            saver.fence.begin();
            clear_wake_edges(&mut app.bigpicture, ui, true);
        }
    }
    if saver.fence.active {
        if let Some(ticket) = preview { report_preview(ticket, PreviewStatus::NotAllowed); }
        let busy = edge || held || queued || saver.wake;
        let swallow = saver.drain_wake(frame, now, busy);
        if swallow {
            clear_wake_edges(&mut app.bigpicture, ui, false);
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if scope_lost {
        terminal_preview(&mut saver, PreviewStatus::Revoked);
        saver.start_scope(current, now);
    }
    let Some(current) = current else {
        if let Some(ticket) = preview { report_preview(ticket, PreviewStatus::NotAllowed); }
        ctx.data_mut(|d| d.insert_temp(state_id(), Saver::default()));
        return false;
    };
    if current.kind == Kind::Automatic {
        saver.last_auto_sample = Some((now, idle));
    }
    // Pending, unpainted art owns no input. A new gesture can cancel
    // loading and proceed through the normal Settings path.
    if current.kind == Kind::Preview && saver.started.is_none()
        && saver.slides.is_some() && interaction {
        terminal_preview(&mut saver, PreviewStatus::Cancelled);
        saver.retire_cover(now);
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if interaction && saver.started.is_none() {
        saver.eligible_since = Some(now);
        saver.exhausted = false;
        if preview.is_none() && saver.preview_armed.is_none() { saver.slides = None; }
    }
    if let Some(ticket) = preview {
        saver.preview_ticket = Some(ticket);
        saver.exhausted = false;
        saver.slides = None;
        saver.preview_armed = Some(now);
    }
    if saver.preview_armed.is_some_and(|t| {
        now.checked_duration_since(t).is_none_or(|elapsed| elapsed > Duration::from_secs(2))
    }) {
        saver.preview_armed = None;
        terminal_preview(&mut saver, PreviewStatus::NotAllowed);
    }
    let stable = saver.stable_for(now);
    let ready = match current.kind {
        Kind::Automatic => automatic_due(current.minutes, idle, stable) && !interaction,
        Kind::Preview => (saver.preview_armed.is_some() || saver.slides.is_some()) && !interaction,
    };
    // A visible but quiet ROOT must not let its confirmed preference expire
    // before the long idle deadline. Zero/unknown still stays off.
    if current.kind == Kind::Automatic {
        ctx.request_repaint_after(automatic_recheck(current.minutes, idle, stable));
    }
    if !ready && (current.kind == Kind::Automatic
        || (saver.started.is_none() && saver.slides.is_none())) {
        if saver.preview_armed.is_some() { ctx.request_repaint_after(Duration::from_millis(50)); }
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if saver.exhausted {
        saver.preview_armed = None;
        terminal_preview(&mut saver, PreviewStatus::NoArt);
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    // Re-evaluate hidden/ownership and availability immediately before any
    // paint; pending art and scope changes never grant input ownership.
    let rect = ui.max_rect();
    if current.kind == Kind::Preview && slideshow::paint_clip(rect, ui.clip_rect()).is_none() {
        terminal_preview(&mut saver, PreviewStatus::NotAllowed);
        saver.retire_cover(now);
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    let next = sources(app, &ctx, current, rect);
    let invalid = if let Err(reason) = &next { Some(*reason) }
        else if scope(app, &ctx, kind) != Some(current)
            || (current.kind == Kind::Preview && preview_visit(app, &ctx) != origin)
            || next.as_ref().is_ok_and(|s| saver.slides.as_ref().is_some_and(|old| !old.sources_match(s))) {
            Some(PreviewStatus::Revoked)
        } else { None };
    if let Some(reason) = invalid {
        terminal_preview(&mut saver, reason);
        saver.started = None;
        saver.slides = None;
        saver.exhausted = true;
        saver.preview_armed = None;
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if saver.slides.is_none() && ready {
        saver.preview_armed = None;
        saver.slides = next.ok().map(|s| slideshow::Slideshow::new(s, now));
        if let Some(ticket) = saver.preview_ticket { report_preview(ticket, PreviewStatus::Loading); }
    }
    let reduced = super::is_reduced_motion_ctx(&ctx);
    let drawn = saver.slides.as_mut().is_some_and(|slides| {
        slides.tick(&ctx, now, reduced);
        slides.paint(ui, rect, now, reduced)
    });
    if drawn {
        // An already-discarded preview pass cannot own a wake edge or
        // its playback receipt. Preserve the automatic saver timing.
        if current.kind != Kind::Preview || !ctx.will_discard() {
            saver.started.get_or_insert(now);
        }
        if !ctx.will_discard() {
            if let Some(ticket) = saver.preview_ticket { report_preview(ticket, PreviewStatus::Started); }
        }
        // A caller skipping normal drawing must not postpone security/power
        // observation until the next slideshow transition.
        ctx.request_repaint_after(SAFETY_RECHECK);
    } else {
        saver.started = None;
        if saver.slides.as_ref().is_some_and(|s| s.exhausted_without_art()) {
            saver.exhausted = true;
            saver.slides = None;
            terminal_preview(&mut saver, PreviewStatus::NoArt);
        } else if current.kind == Kind::Preview && (was_active
            || saver.slides.as_ref().is_some_and(|slides| slides.has_art())) {
            saver.slides = None;
            terminal_preview(&mut saver, PreviewStatus::Revoked);
        }
    }
    ctx.data_mut(|d| d.insert_temp(state_id(), saver));
    drawn
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w49_saver_requires_current_stable_idle_and_enabled_policy() {
        assert!(!automatic_due(0, 999, Duration::from_secs(999)));
        assert!(!automatic_due(1, 60, Duration::from_secs(59)));
        assert!(!automatic_due(1, 59, Duration::from_secs(60)));
        assert!(automatic_due(1, 60, Duration::from_secs(60)));
    }
    #[test]
    fn w49_saver_scope_changes_revoke_previous_session_and_policy() {
        let a = Scope { owner: 42, login: 1, playing_revision: 10, wake_epoch: 1, visit: 1,
            apps: 1, local: 1, library: 1,
            on_ac: true, power_generation: 1, minutes: 5, kind: Kind::Automatic };
        assert_ne!(a, Scope { owner: 43, ..a });
        assert_ne!(a, Scope { login: 2, ..a });
        // GameStarted followed by GameStopped even if no in-game UI drew.
        assert_ne!(a, Scope { playing_revision: 12, ..a });
        assert_ne!(a, Scope { visit: 2, ..a });
        assert_ne!(a, Scope { apps: 2, ..a });
        assert_ne!(a, Scope { library: 2, ..a });
        assert_ne!(a, Scope { on_ac: false, ..a });
        assert_ne!(a, Scope { power_generation: 2, ..a });
        assert_ne!(a, Scope { minutes: 0, ..a });
        assert_ne!(a, Scope { kind: Kind::Preview, ..a });
    }

    #[test]
    fn w52_saver_automatic_profile_requires_exact_power_and_full_new_idle_after_source_edge() {
        use super::super::system::power::IdlePowerSource::{Ac, Battery};
        let off_on_battery = |on_ac| if on_ac { 5 } else { 0 };
        let off_on_ac = |on_ac| if on_ac { 0 } else { 30 };
        assert_eq!(automatic_power_policy(None, |_| panic!("unknown must not select a profile")), None);
        assert_eq!(automatic_power_policy(Some((Ac, 0)), |_| panic!("unproved generation")), None);
        assert_eq!(automatic_power_policy(Some((Battery, 1)), off_on_battery), Some((false, 1, 0)));
        assert_eq!(automatic_power_policy(Some((Ac, 1)), off_on_ac), Some((true, 1, 0)));
        let a = automatic_power_policy(Some((Ac, 1)), off_on_battery).unwrap();
        let now = Instant::now();
        let scope = Scope { owner: 42, login: 1, playing_revision: 10, wake_epoch: 4, visit: 1,
            apps: 1, local: 1, library: 1, on_ac: a.0, power_generation: a.1, minutes: a.2, kind: Kind::Automatic };
        let mut saver = Saver::default();
        saver.start_scope(Some(scope), now);
        let due = now + Duration::from_secs(300);
        assert!(automatic_due(scope.minutes, 300, saver.stable_for(due)));
        let battery = automatic_power_policy(Some((Battery, 2)), off_on_ac).unwrap();
        let switched = Scope { on_ac: battery.0, power_generation: battery.1, minutes: battery.2, ..scope };
        assert!(saver.scope_lost(Some(switched)));
        saver.start_scope(Some(switched), due);
        assert!(!automatic_due(switched.minutes, 3600, saver.stable_for(due + Duration::from_secs(1799))));
        assert!(automatic_due(switched.minutes, 3600, saver.stable_for(due + Duration::from_secs(1800))));
        assert!(saver.scope_lost(None), "missing source revokes both pending and active interval");
        let returned = Scope { power_generation: 3, ..scope };
        saver.start_scope(None, due);
        assert!(saver.scope_lost(Some(returned)));
        saver.start_scope(Some(returned), due);
        assert!(!automatic_due(returned.minutes, 9999, saver.stable_for(due)));
        assert!(saver.scope_lost(Some(Scope { power_generation: 4, ..returned })),
            "same shown source after A-B-A readback still resets the window");
    }

    #[test]
    fn w52_saver_game_roundtrip_before_next_draw_restarts_real_eligible_window() {
        let now = Instant::now();
        let a = Scope { owner: 42, login: 1, playing_revision: 10, wake_epoch: 1, visit: 1,
            apps: 1, local: 1, library: 1, on_ac: true, power_generation: 1, minutes: 5, kind: Kind::Automatic };
        let mut saver = Saver::default();
        saver.start_scope(Some(a), now);
        let returned = now + Duration::from_secs(600);
        assert!(automatic_due(a.minutes, 600, returned.duration_since(saver.eligible_since.unwrap())));
        assert!(saver.scope_lost(None), "game currently running");
        let after_game = Scope { playing_revision: 12, ..a };
        assert!(saver.scope_lost(Some(after_game)), "game ended between draws");
        saver.start_scope(Some(after_game), returned);
        assert!(!saver.scope_lost(Some(after_game)));
        assert_eq!(saver.eligible_since, Some(returned));
        assert!(!automatic_due(after_game.minutes, 600, returned.duration_since(saver.eligible_since.unwrap())));
    }

    #[test]
    fn w52_saver_pending_art_retires_on_activity_without_a_root_edge() {
        let start = Instant::now();
        let due = start + Duration::from_secs(60);
        let mut saver = Saver {
            eligible_since: Some(start),
            last_auto_sample: Some((due, 60)),
            slides: Some(slideshow::Slideshow::new(Vec::new(), due)),
            ..Saver::default()
        };
        let next = due + Duration::from_millis(1);
        assert!(saver.started.is_none() && saver.slides.is_some());
        assert!(!saver.automatic_interval_lost(next, 60, 1));
        assert!(saver.automatic_interval_lost(next, 0, 1), "app received unseen activity");
        saver.retire_cover(next);
        assert!(saver.slides.is_none() && saver.started.is_none());
        assert!(!saver.fence.active, "unpainted art never owned the gesture");
        assert!(!automatic_due(1, 60, saver.stable_for(next + Duration::from_secs(59))));
        assert!(automatic_due(1, 60, saver.stable_for(next + Duration::from_secs(60))));
    }

    #[test]
    fn w52_saver_rollbacks_and_consumed_wakes_restart_the_full_window() {
        let start = Instant::now();
        let later = start + Duration::from_secs(80);
        let earlier = start + Duration::from_secs(70);
        let scope = Scope { owner: 42, login: 1, playing_revision: 10, wake_epoch: 4,
            visit: 1, apps: 1, local: 1, library: 1, on_ac: true, power_generation: 1, minutes: 1, kind: Kind::Automatic };
        let mut saver = Saver::default();
        saver.start_scope(Some(scope), start);
        saver.last_auto_sample = Some((later, 70));
        assert!(automatic_due(1, 70, saver.stable_for(earlier)), "old timer would already be due");
        assert!(saver.automatic_interval_lost(earlier, 70, 1), "clock regressed");
        saver.retire_cover(earlier);
        assert_eq!(saver.stable_for(earlier), Duration::ZERO);
        let after_wake = Scope { wake_epoch: 5, ..scope };
        assert!(saver.scope_lost(Some(after_wake)), "pending sleep state can already be drained");
        saver.start_scope(Some(after_wake), later);
        assert!(!automatic_due(1, 300, saver.stable_for(later)));
        assert!(automatic_due(1, 360, saver.stable_for(later + Duration::from_secs(60))));
    }

    #[test]
    fn w52_saver_preview_is_only_next_two_frames_of_its_wake_epoch() {
        let origin = PreviewVisit { owner: 42, login: 1, visit: 5, since: 9, wake_epoch: 6 };
        let request = PreviewRequest { frame: 40, origin };
        assert!(!request.valid_at(40, Some(origin)));
        assert!(request.valid_at(41, Some(origin)));
        assert!(request.valid_at(42, Some(origin)));
        assert!(!request.valid_at(43, Some(origin)));
        assert!(!request.valid_at(39, Some(origin)));
        for other in [PreviewVisit { owner: 43, ..origin }, PreviewVisit { login: 2, ..origin },
            PreviewVisit { visit: 6, ..origin }, PreviewVisit { since: 10, ..origin },
            PreviewVisit { wake_epoch: 7, ..origin }] {
            assert!(!request.valid_at(41, Some(other)));
        }
        assert!(!request.valid_at(41, None));
    }

    #[test]
    fn w52_saver_receipt_only_exact_ticket_and_terminal() {
        let origin = PreviewVisit { owner: 42, login: 1, visit: 5, since: 9, wake_epoch: 6 };
        let ticket = PreviewRequest { frame: 40, origin };
        let other = PreviewRequest { frame: 41, ..ticket };
        PREVIEW_RECEIPT.with(|slot| slot.set(Some(PreviewReceipt { request: ticket, status: PreviewStatus::Queued })));
        report_preview(other, PreviewStatus::Started);
        assert_eq!(preview_status(origin), Some(PreviewStatus::Queued));
        report_preview(ticket, PreviewStatus::Loading);
        assert_eq!(preview_status(origin), Some(PreviewStatus::Loading));
        report_preview(ticket, PreviewStatus::NoArt);
        report_preview(ticket, PreviewStatus::Started);
        assert_eq!(preview_status(origin), Some(PreviewStatus::NoArt));
        assert_eq!(preview_status(PreviewVisit { visit: 6, ..origin }), None);
        assert_eq!(preview_status(origin), None);
        PREVIEW_RECEIPT.with(|slot| slot.set(Some(PreviewReceipt { request: ticket, status: PreviewStatus::Loading })));
        report_preview(ticket, PreviewStatus::Started);
        report_preview(ticket, PreviewStatus::Loading);
        assert_eq!(preview_status(origin), Some(PreviewStatus::Started));
        let mut saver = Saver { preview_ticket: Some(ticket), ..Saver::default() };
        terminal_preview(&mut saver, PreviewStatus::Finished);
        assert_eq!(preview_status(origin), Some(PreviewStatus::Finished));
        assert!(saver.preview_ticket.is_none() && !saver.fence.active);
        PREVIEW_RECEIPT.with(|slot| slot.set(None));
    }

    #[test]
    fn w52_saver_touch_release_never_activates_returned_row() {
        use egui::{Modifiers, PointerButton, TouchPhase};
        let ctx = Context::default();
        let now = Instant::now();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let row = egui::Rect::from_min_size(egui::pos2(24.0, 32.0), egui::vec2(180.0, 56.0));
        let point = row.center();
        let pointer = |pressed| Event::PointerButton {
            pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let touch = |phase| Event::Touch {
            device_id: egui::TouchDeviceId(7), id: egui::TouchId(1), phase, pos: point, force: None,
        };
        let mut saver = Saver::default();
        saver.fence.begin();
        let mut time = 0u64;
        let mut frame = |events: Vec<Event>, blocked: bool, clicked: bool| {
            time += 50;
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(time as f64 / 1000.0),
                events, ..Default::default()
            }, |ui| {
                let (edge, held) = inputs(ui.ctx());
                let disabled = saver.fence.active && saver.drain_wake(
                    ui.ctx().cumulative_frame_nr(), now + Duration::from_millis(time), edge || held);
                assert_eq!(disabled, blocked);
                if disabled { ui.disable(); }
                let response = ui.interact(row, Id::new("w52-saver-return-row"), egui::Sense::click());
                assert_eq!(response.clicked(), clicked);
            }).textures_delta.clear();
        };
        frame(vec![Event::PointerMoved(point), touch(TouchPhase::Start), pointer(true)], true, false);
        frame(vec![], true, false);
        frame(vec![touch(TouchPhase::End), pointer(false)], true, false);
        frame(vec![], true, false);
        frame(vec![], false, false);
        // A genuinely new touch after the neutral fence still activates.
        frame(vec![touch(TouchPhase::Start), pointer(true)], false, false);
        frame(vec![touch(TouchPhase::End), pointer(false)], false, true);
    }

    #[test]
    fn w52_saver_wake_drain_keeps_last_visible_activity_and_real_frame_boundary() {
        let now = Instant::now();
        let mut saver = Saver { eligible_since: Some(now), exhausted: true, ..Saver::default() };
        saver.fence.begin();
        assert!(saver.drain_wake(7, now, true));
        let held = now + Duration::from_secs(300);
        assert!(saver.drain_wake(8, held, true));
        assert!(saver.drain_wake(8, held, false));
        assert!(saver.fence.neutral_frame.is_none(), "consumed-edge pass cannot prove release");
        assert!(saver.drain_wake(9, held, false));
        assert!(saver.drain_wake(9, held, false));
        let restored = held + Duration::from_millis(50);
        assert!(!saver.drain_wake(10, restored, false));
        assert!(!saver.fence.active && !saver.exhausted);
        assert_eq!(saver.eligible_since, Some(restored));
        // Even if only the first raw press reset the app clock, the next
        // automatic saver still needs a full new stable idle interval.
        let before = restored + Duration::from_secs(299);
        assert!(!automatic_due(5, 600, before.duration_since(saver.eligible_since.unwrap())));
        assert!(automatic_due(5, 600, Duration::from_secs(300)));
    }

    #[test]
    fn w52_saver_long_deadline_preserves_async_preference_refresh_without_arming_off() {
        assert_eq!(automatic_recheck(0, 999, Duration::from_secs(999)), SAFETY_RECHECK);
        assert!(!automatic_due(0, 999, Duration::from_secs(999)));
        assert_eq!(automatic_recheck(60, 0, Duration::ZERO), SAFETY_RECHECK);
        assert_eq!(automatic_recheck(5, 299, Duration::from_secs(300)), Duration::from_secs(1));
        assert_eq!(automatic_recheck(5, 300, Duration::from_secs(298)), Duration::from_secs(2));
        assert_eq!(automatic_recheck(5, 300, Duration::from_secs(300)), SAFETY_RECHECK);
        assert!(automatic_due(5, 300, Duration::from_secs(300)));
    }

    #[test]
    fn w49_wake_swallows_hold_and_release_but_never_system_buttons() {
        let mut f = WakeFence::default();
        f.begin();
        assert!(f.swallow(1, true));
        assert!(f.swallow(2, false));
        assert!(f.swallow(2, false), "discarded pass is not a second frame");
        assert!(f.swallow(3, true));
        assert!(f.swallow(4, false));
        assert!(!f.swallow(5, false));
        assert!(ordinary(Press::A));
        assert!(ordinary(Press::B));
        assert!(!ordinary(Press::Guide));
        assert!(!ordinary(Press::VolumeMute));
        assert!(!ordinary(Press::ForceQuitPrompt));
    }
}
