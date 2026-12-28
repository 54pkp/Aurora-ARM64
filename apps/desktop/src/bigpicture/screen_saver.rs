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
    visit: u64,
    apps: u64,
    local: u64,
    library: u64,
    on_ac: bool,
    minutes: u16,
    kind: Kind,
}

#[derive(Clone, Default)]
struct Saver {
    scope: Option<Scope>,
    eligible_since: Option<Instant>,
    started: Option<Instant>,
    slides: Option<slideshow::Slideshow>,
    exhausted: bool,
    preview_armed: Option<Instant>,
    wake: bool,
    fence: WakeFence,
}

#[derive(Clone, Copy, Debug, Default)]
struct WakeFence {
    active: bool,
    neutral_seen: bool,
}
impl WakeFence {
    fn begin(&mut self) { self.active = true; self.neutral_seen = false; }
    // Hold the first neutral frame as well: a release can still be a click.
    fn swallow(&mut self, busy: bool) -> bool {
        if !self.active { return false; }
        if busy { self.neutral_seen = false; return true; }
        if !self.neutral_seen { self.neutral_seen = true; return true; }
        self.active = false;
        false
    }
}

fn state_id() -> Id { Id::new("w49-root-cached-screen-saver") }
fn preview_id() -> Id { Id::new("w49-root-cached-screen-saver-preview") }

pub(crate) fn request_preview(ctx: &Context) {
    if ctx.viewport_id() != ViewportId::ROOT { return; }
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(preview_id(), frame));
    ctx.request_repaint();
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

fn automatic_due(minutes: u16, idle: u64, stable: Duration) -> bool {
    let needed = u64::from(minutes) * 60;
    minutes != 0 && idle >= needed && stable.as_secs() >= needed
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
    let owner = crate::offline_ui::session_owner(&app.state)?;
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
    { return None; }
    match kind {
        Kind::Automatic if !matches!(bp.page(), Page::Tab(Tab::Home | Tab::Library)) => return None,
        Kind::Preview if !matches!(bp.page(), Page::Settings)
            || bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings) => return None,
        _ => {}
    }
    let on_ac = bp.sys_status.on_ac_power()?;
    Some(Scope { owner, login: app.state.launch_epoch, visit: bp.page_focus_epoch,
        apps: app.apps_rev, local: app.local_rev, library: bp.library_cache_rev, on_ac,
        minutes: super::system::display_ergonomics::saver_minutes(ctx, on_ac), kind })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn sources(app: &mut crate::app::SteamApp, ctx: &Context, scope: Scope, rect: egui::Rect)
    -> Option<Vec<slideshow::Candidate>>
{
    // Same extension's in-memory hidden set, current owner and real running
    // shortcut inventory. No fallback to a previous visitor or disk scan.
    let mut actions = Vec::new();
    let hidden = super::screens::with_library(app, &mut actions, |lib, cx| {
        (crate::offline_ui::session_owner(cx.state) == Some(scope.owner)
            && lib.bp_shortcut_count_for(scope.owner).is_some()
            && lib.running_shortcuts().is_empty()).then(|| lib.hidden_set())
    })??;
    if !actions.is_empty() { return None; }
    let owned = app.state.apps.as_ref()?;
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
    (!out.is_empty()).then_some(out)
}

/// Only the ordinary ROOT launcher can be covered. Every early return gives
/// the existing UI its normal draw path; a missing cached image never makes
/// a black screen.
pub(super) fn intercept(app: &mut crate::app::SteamApp, ui: &mut Ui) -> bool {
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
    let preview = ctx.data_mut(|d| {
        let token = d.get_temp::<u64>(preview_id());
        if token.is_some_and(|f| frame > f) { d.remove::<u64>(preview_id()); }
        token.is_some_and(|f| frame > f && frame - f <= 2)
    });
    let (edge, held) = inputs(&ctx);
    let idle = app.screensaver_idle_secs(now);
    let was_active = saver.started.is_some();
    let kind = if preview || saver.preview_armed.is_some() || (saver.scope.is_some_and(|s| s.kind == Kind::Preview) && (saver.started.is_some() || saver.slides.is_some())) {
        Kind::Preview
    } else { Kind::Automatic };

    // Preserve original launcher PIN wake bookkeeping before we can skip
    // normal drawing. The existing monitor cache owns power observations.
    if was_active || saver.slides.is_some() || preview {
        app.bigpicture.poll_resume_pin_lock();
        app.bigpicture.sys_status = app.bigpicture.system.snapshot(false, Some(&ctx));
    }
    let current = if ui.is_enabled() { scope(app, &ctx, kind) } else { None };
    let queued = app.bigpicture.queued.iter().any(|p| ordinary(*p));
    let interaction = edge || held || queued || saver.wake;
    let timeout = saver.started.is_some_and(|t| kind == Kind::Preview
        && now.saturating_duration_since(t) >= PREVIEW_LIMIT);
    let scope_lost = current.is_none() || saver.scope != current
        || current.is_some_and(|s| s.kind == Kind::Automatic && s.minutes == 0);

    if was_active && (scope_lost || interaction || timeout ||
        (kind == Kind::Automatic && current.is_some_and(|s| idle < u64::from(s.minutes)*60))) {
        // No restore into a different account, page, PIN or game. Original
        // focus was not moved by the saver and remains on its owning page.
        saver.started = None;
        saver.slides = None;
        saver.eligible_since = Some(now);
        saver.exhausted = false;
        saver.preview_armed = None;
        if interaction { saver.fence.begin(); clear_wake_edges(&mut app.bigpicture, ui, true); }
        saver.wake = false;
    }
    if saver.fence.active {
        let swallow = saver.fence.swallow(edge || held || queued || saver.wake);
        saver.wake = false;
        if swallow {
            clear_wake_edges(&mut app.bigpicture, ui, false);
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if scope_lost {
        saver = Saver { scope: current, eligible_since: Some(now), ..Saver::default() };
    }
    let Some(current) = current else {
        ctx.data_mut(|d| d.insert_temp(state_id(), Saver::default()));
        return false;
    };
    if interaction && saver.started.is_none() {
        saver.eligible_since = Some(now);
        saver.exhausted = false;
        if !preview && saver.preview_armed.is_none() { saver.slides = None; }
    }
    if preview {
        saver.exhausted = false;
        saver.slides = None;
        saver.preview_armed = Some(now);
    }
    if saver.preview_armed.is_some_and(|t| now.saturating_duration_since(t) > Duration::from_secs(2)) {
        saver.preview_armed = None;
    }
    let stable = saver.eligible_since.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
    let ready = match current.kind {
        Kind::Automatic => automatic_due(current.minutes, idle, stable) && !interaction,
        Kind::Preview => (saver.preview_armed.is_some() || saver.slides.is_some()) && !interaction,
    };
    if saver.started.is_none() && saver.slides.is_none() && !ready {
        if current.kind == Kind::Automatic && current.minutes > 0 {
            let wait = u64::from(current.minutes)*60 - idle.min(stable.as_secs()).min(u64::from(current.minutes)*60);
            ctx.request_repaint_after(Duration::from_secs(wait.max(1)));
        }
        if saver.preview_armed.is_some() { ctx.request_repaint_after(Duration::from_millis(50)); }
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if saver.exhausted {
        saver.preview_armed = None;
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    // Re-evaluate hidden/ownership and availability immediately before any
    // paint; pending art and scope changes never grant input ownership.
    let rect = ui.max_rect();
    let next = sources(app, &ctx, current, rect);
    if next.as_ref().is_none_or(|s| saver.slides.as_ref().is_some_and(|old| !old.sources_match(s)))
        || scope(app, &ctx, kind) != Some(current)
    {
        saver.started = None;
        saver.slides = None;
        saver.exhausted = true;
        saver.preview_armed = None;
        ctx.data_mut(|d| d.insert_temp(state_id(), saver));
        return false;
    }
    if saver.slides.is_none() && ready {
        saver.preview_armed = None;
        saver.slides = next.map(|s| slideshow::Slideshow::new(s, now));
    }
    let reduced = super::is_reduced_motion_ctx(&ctx);
    let drawn = saver.slides.as_mut().is_some_and(|slides| {
        slides.tick(&ctx, now, reduced);
        slides.paint(ui, rect, now, reduced)
    });
    if drawn {
        saver.started.get_or_insert(now);
        // A caller skipping normal drawing must not postpone security/power
        // observation until the next slideshow transition.
        ctx.request_repaint_after(SAFETY_RECHECK);
    } else {
        saver.started = None;
        if saver.slides.as_ref().is_some_and(|s| s.exhausted_without_art()) {
            saver.exhausted = true;
            saver.slides = None;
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
        let a = Scope { owner: 42, login: 1, visit: 1, apps: 1, local: 1, library: 1,
            on_ac: true, minutes: 5, kind: Kind::Automatic };
        assert_ne!(a, Scope { owner: 43, ..a });
        assert_ne!(a, Scope { login: 2, ..a });
        assert_ne!(a, Scope { visit: 2, ..a });
        assert_ne!(a, Scope { apps: 2, ..a });
        assert_ne!(a, Scope { library: 2, ..a });
        assert_ne!(a, Scope { on_ac: false, ..a });
        assert_ne!(a, Scope { minutes: 0, ..a });
        assert_ne!(a, Scope { kind: Kind::Preview, ..a });
    }
    #[test]
    fn w49_wake_swallows_hold_and_release_but_never_system_buttons() {
        let mut f = WakeFence::default();
        f.begin();
        assert!(f.swallow(true));
        assert!(f.swallow(false));
        assert!(f.swallow(true));
        assert!(f.swallow(false));
        assert!(!f.swallow(false));
        assert!(ordinary(Press::A));
        assert!(ordinary(Press::B));
        assert!(!ordinary(Press::Guide));
        assert!(!ordinary(Press::VolumeMute));
        assert!(!ordinary(Press::ForceQuitPrompt));
    }
}
