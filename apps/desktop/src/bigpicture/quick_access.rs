//! Quick Access's system controls, performance settings, and Steam activity.

use super::focus::{Dir, Focus, Hit, Place, Scroller};
use super::input::{self, Press, QamFpsPadHold, QamFpsPadTick};
use super::menu::{
    DrawerOpen, DrawerRows, active_downloads, avatar, clipped_child, drawer_panel, friend_unread,
    game_name, paint_vertical_scroll_fades, running_game, scroll_body, scroll_body_with_follow,
};
use super::nav_sound::{self, Cue};
use super::steam_skin::{SpMetrics, SpPalette};
use super::steam_skin_panels::{self, SteamSkinPalette};
pub(super) use super::steam_ui::qam::rail::LauncherQamFrame;
use super::steam_ui::{primitives, qam::{self, Gap12, rail}};
use super::steam_ui::qam::quick_settings::{self, BluetoothSettingsEntry, QuickSettingsNavigation};
use super::steam_ui::qam::performance::{DisabledSliderCaption, DisabledToggleRow, PerformanceReadout, ReadoutKind, draw_readout};
use super::color_pass::{
    ColorPreset, DISPLAY_TEMP_STEPS_K, DISPLAY_VIBRANCY_STEPS,
};
use super::system::display_ergonomics::{NightControl, NightModeConfig};
use super::system::recording::{RecordingMode, RecordingState};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use super::system::recording::RecordingScope;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use super::system::panel_refresh::{self, OdinRefreshRate};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use super::system::panel_refresh::PanelCalibrationStatus;
use super::{BigPicture, ChatTarget, Frame, Page, Tab, paint, settings};
use crate::builtin::settings::FpsCorner;
use crate::overlay::GameStopReview;
use client::Command;
use egui::{Align2, Color32, Id, Rangef, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::{AppId, DownloadStatus, PersonaState, SteamId};
use std::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::time::Instant;
use ui::{Theme, icons, widgets as w};

#[path = "steam_ui/qam/voice.rs"]
mod voice;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) mod app_volume_target;
pub(crate) mod chord_bridge;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod color;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod host_controls;
// Exercise the same pure CSS bridge in host tests; the Decky runtime stays Linux-only.
#[cfg(all(test, not(target_os = "linux")))]
#[path = "quick_access/decky/theme_bridge.rs"]
mod decky_theme_bridge_contract;
#[cfg(target_os = "linux")]
mod decky;
#[cfg(target_os = "linux")]
pub(super) use decky::{ManagementTelemetry, QA_DECKY_MANAGEMENT_TELEMETRY_CTX_KEY};
#[cfg(target_os = "linux")]
pub(crate) use decky::web_input_guard;
#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
#[path = "quick_access/decky/web_input_guard.rs"]
pub(crate) mod web_input_guard;
#[cfg(any(target_os = "linux", test))]
mod decky_picker_contract;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod loopback_webview;
pub(crate) mod framegen_status;
pub(crate) mod perf_profile;
mod perf_status;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod hud_state;
mod help_report;
mod help_discussions;
mod lobby_invites;

const OPEN_SECS: f32 = 0.24;
const STOP_CONFIRM_SECS: f64 = 4.0;

pub(crate) use steam_offline_switch::{observe_offline_choice, retire_offline_choice};

// The three surfaces share the draft and exact GoOnline actor receipt.
// Link remains the actual displayed state, not proof of a particular attempt.
// Nothing writes preference, radio or Steam from the initial row activation.
pub(super) mod steam_offline_switch {
    use super::*;
    use std::sync::{Arc, Weak, atomic::AtomicBool};
    use std::time::Instant;
    use client::{GoOnlineTicket, GoOnlineReceipt, GoOnlineResult};
    use tokio::sync::oneshot::{Receiver, error::TryRecvError};

    const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Surface { Account, Internet, QuickAccess }

    #[derive(Clone, Debug)]
    struct Login {
        owner: SteamId,
        // State replaces this allocation on logout/failure/cancellation. Use
        // only its identity, not the profile-write bit, and do not keep it alive.
        lifetime: Weak<AtomicBool>,
        // The UI reducer advances this on every admitted authentication
        // boundary, even A -> B -> A within one event drain. The allocation
        // alone is not replaced by a direct LoggedIn owner change.
        generation: u64,
        transport: u64,
    }

    impl Login {
        fn from_state(state: &client::State, generation: u64) -> Option<Self> {
            if state.launch_epoch == 0 || generation == 0 { return None; }
            Some(Self {
                owner: crate::offline_ui::session_owner(state)?,
                lifetime: Arc::downgrade(&state.profile_write),
                generation,
                transport: state.launch_epoch,
            })
        }

        fn same_lifetime(&self, current: &Self) -> bool {
            self.owner == current.owner && self.lifetime.ptr_eq(&current.lifetime)
        }

        fn same_login(&self, current: &Self) -> bool {
            self.same_lifetime(current) && self.generation == current.generation
        }

        fn current_for(&self, live: &Self) -> bool {
            self.same_login(live) && self.transport == live.transport
        }

        fn next_authentication(&self, live: &Self) -> bool {
            self.same_lifetime(live) && self.generation.checked_add(1) == Some(live.generation)
        }

        // GoOnline's actor emits one same-owner LoggedIn before its new
        // LaunchEpoch; these events and the exact reply may arrive separately.
        // A second authentication, changed lifetime, or reversed transport
        // cannot belong to this request even when the account ID returns.
        fn can_await_online(&self, live: &Self) -> bool {
            self.current_for(live)
                || (self.next_authentication(live) && live.transport >= self.transport)
        }
    }

    #[derive(Clone, Debug)]
    struct Scope {
        login: Login,
        page: u64,
        visit: u64,
        surface: Surface,
    }

    #[derive(Debug)]
    struct Review {
        scope: Scope,
        offline: bool,
        opened: f64,
        last_seen: f64,
    }

    #[derive(Debug)]
    struct Request {
        login: Login,
        id: u64,
        offline: bool,
    }

    impl Request {
        fn online_ticket(&self) -> GoOnlineTicket {
            GoOnlineTicket { operation: self.id, owner: self.login.owner, transport: self.login.transport }
        }

        fn still_owned(&self, live: &Login) -> bool {
            if self.offline { self.login.current_for(live) } else { self.login.can_await_online(live) }
        }
    }

    #[derive(Debug)]
    struct Pending {
        request: Request,
        deadline: Instant,
        reply: Option<Receiver<GoOnlineReceipt>>,
        terminal: Option<GoOnlineResult>,
        observed_online: bool,
    }

    #[derive(Default)]
    struct Transition {
        review: Option<Review>,
        pending: Option<Pending>,
        unconfirmed: Option<Request>,
        online_failure: Option<(Request, GoOnlineResult)>,
        // After an admitted operation loses its observation window, an
        // unkeyed Link from this same source could still belong to it.
        offline_uncertain: Option<Login>,
        last_request: u64,
    }

    // Shared by these UI-thread surfaces, never serialized. A missing window
    // removes no request; only a login boundary, genuine observation or deadline does.
    thread_local! {
        static SWITCH: std::cell::RefCell<Transition> = Default::default();
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct View {
        pub offline: Option<bool>,
        pub available: bool,
        pub review: Option<bool>,
        pub note: &'static str,
    }

    impl Review {
        fn current(&self, scope: &Scope, actual: Option<bool>, now: f64) -> bool {
            self.scope.login.same_login(&scope.login) && self.scope.login.transport == scope.login.transport
                && self.scope.page == scope.page && self.scope.visit == scope.visit
                && self.scope.surface == scope.surface && actual == Some(!self.offline)
                && now.is_finite() && now >= self.opened && now - self.opened <= 12.0
                && now >= self.last_seen && now - self.last_seen <= 0.75
        }
    }

    fn live_login(f: &Frame<'_>) -> Option<Login> {
        if f.app.demo || f.app.exiting {
            return None;
        }
        Login::from_state(&f.app.state, f.app.qam_identity_epochs().0)
    }

    fn live_scope(bp: &BigPicture, login: Option<&Login>, surface: Surface) -> Option<Scope> {
        (bp.active && !bp.is_lock_screen_active()).then_some(())?;
        Some(Scope {
            login: login?.clone(),
            page: bp.page_focus_epoch,
            visit: bp.entered_at.to_bits(),
            surface,
        })
    }

    fn known(link: client::Link) -> Option<bool> {
        match link {
            client::Link::Online => Some(false),
            client::Link::Offline => Some(true),
            _ => None,
        }
    }

    fn scope_input(bp: &BigPicture, surface: Surface) -> bool {
        !bp.osk_open() && !bp.pin_modal_open() && !bp.cloud_conflict.is_open()
            && !bp.launch_dialog && bp.menu.is_none()
            && (surface == Surface::QuickAccess || bp.quick_access.is_none())
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum ConnectionActivity {
        Pending,
        AuthenticationRequired,
        FailedStillOffline,
    }

    // A Go Online affordance must not lend its confirm/touch to Account
    // navigation, nor can a held Account press cross a login or page visit.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(super) struct SignInGuidance {
        request: u64,
        owner: SteamId,
        login: u64,
        transport: u64,
        page: u64,
        visit: u64,
    }

    impl Transition {
        fn current_online_failure(&self, live: &Login, actual: Option<bool>)
            -> Option<&(Request, GoOnlineResult)>
        {
            let failure = self.online_failure.as_ref()?;
            (actual == Some(true) && !failure.0.offline && failure.0.login.current_for(live))
                .then_some(failure)
        }

        fn sign_in_guidance(&self, scope: &Scope, actual: Option<bool>) -> Option<SignInGuidance> {
            let (request, result) = self.current_online_failure(&scope.login, actual)?;
            (*result == GoOnlineResult::AuthenticationRequired).then_some(SignInGuidance {
                request: request.id, owner: scope.login.owner, login: scope.login.generation,
                transport: scope.login.transport, page: scope.page, visit: scope.visit,
            })
        }

        /// Status only, with no receipt consumption, consent change or retry.
        /// The operation owner, login generation, transport and source Link
        /// must all still match for a request to describe this session.
        fn connection_activity(
            &self, live: Option<&Login>, link: client::Link, now: Instant,
        ) -> Option<ConnectionActivity> {
            let live = live?;
            if self.pending.as_ref().is_some_and(|p| {
                p.request.login.current_for(live)
                    && now < p.deadline
                    && matches!(p.terminal, None | Some(GoOnlineResult::Authenticated { .. }))
                    && matches!((p.request.offline, link),
                        (true, client::Link::Online) | (false, client::Link::Offline))
            }) {
                return Some(ConnectionActivity::Pending);
            }

            let (_, result) = self.current_online_failure(live, known(link))?;
            match result {
                GoOnlineResult::AuthenticationRequired => Some(ConnectionActivity::AuthenticationRequired),
                GoOnlineResult::FailedStillOffline => Some(ConnectionActivity::FailedStillOffline),
                // A replaced ticket, missing reply or wait bound isn't a connection failure.
                _ => None,
            }
        }

        fn retire_offline(&mut self) {
            if self.review.as_ref().is_some_and(|r| r.offline) {
                self.review = None;
            }
            if self.pending.as_ref().is_some_and(|p| p.request.offline) {
                self.pending = None;
            }
            if self.unconfirmed.as_ref().is_some_and(|r| r.offline) {
                self.unconfirmed = None;
            }
            self.offline_uncertain = None;
        }

        fn reject_offline_enqueue(&mut self, ticket: GoOnlineTicket) {
            if self.pending.as_ref().is_some_and(|p| {
                p.request.offline && p.request.online_ticket() == ticket
            }) {
                // A closed queue did not send anything, so it adds no ambiguity.
                self.unconfirmed = self.pending.take().map(|p| p.request);
            }
        }

        fn miss_offline_observation(&mut self) {
            if let Some(p) = self.pending.take() {
                self.offline_uncertain = Some(p.request.login.clone());
                self.unconfirmed = Some(p.request);
            }
        }

        // Called only on admitted engine events, before State applies the Link.
        // A paint-time snapshot or a command admission is not this observation.
        fn offline_link(
            &mut self,
            live: Option<&Login>,
            before: client::Link,
            next: client::Link,
            now: Instant,
        ) -> Option<u64> {
            use client::Link;
            let pending = self.pending.as_ref().filter(|p| p.request.offline)?;
            if !live.is_some_and(|l| pending.request.login.current_for(l)) {
                self.retire_offline();
                return None;
            }
            if now >= pending.deadline || before != Link::Online
                || matches!(next, Link::Reconnecting { .. })
            {
                self.miss_offline_observation();
                return None;
            }
            if next != Link::Offline {
                return None;
            }
            let pending = self.pending.take()?;
            // Legacy GoOffline has no actor operation receipt. A same-source
            // retry after timeout cannot tell its update from the earlier one.
            (!self.offline_uncertain.as_ref().is_some_and(|l| l.current_for(&pending.request.login)))
                .then_some(pending.request.id)
        }

        // actual is the paint snapshot used by the existing GoOnline receipt.
        // Review clocks are viewport-local; the wait bound is process-monotonic.
        fn observe(&mut self, live: Option<&Login>, actual: Option<bool>, now: Instant) -> Option<u64> {
            if self.review.as_ref().is_some_and(|r| !live.is_some_and(|l| r.scope.login.current_for(l))) {
                self.review = None;
            }
            if self.unconfirmed.as_ref().is_some_and(|r| !live.is_some_and(|l| r.still_owned(l))) {
                self.unconfirmed = None;
            }
            if self.online_failure.as_ref().is_some_and(|(r, result)| {
                !live.is_some_and(|l| r.login.current_for(l))
                    || (actual == Some(false) && *result == GoOnlineResult::AuthenticationRequired)
            }) {
                self.online_failure = None;
            }
            let p = self.pending.as_mut()?;
            let Some(live) = live.filter(|l| p.request.still_owned(l)) else {
                self.pending = None;
                return None;
            };
            if p.request.offline {
                // Only the admitted event path can consume an offline choice.
                if now >= p.deadline {
                    self.miss_offline_observation();
                }
                return None;
            }

            // Keep waiting for exact authenticated success as before, but
            // do not let a refusal arriving after recovery revive an old block.
            p.observed_online |= actual == Some(false);
            if p.terminal.is_none() {
                if let Some(rx) = p.reply.as_mut() {
                    match rx.try_recv() {
                        Ok(receipt) if receipt.ticket == p.request.online_ticket() => p.terminal = Some(receipt.result),
                        Ok(_) | Err(TryRecvError::Closed) => p.terminal = Some(GoOnlineResult::Replaced),
                        Err(TryRecvError::Empty) => {}
                    }
                }
            }
            match p.terminal {
                Some(GoOnlineResult::Authenticated { transport }) if transport > p.request.login.transport => {
                    // Receipt and State events have separate queues. Wait for
                    // the exact new transport rather than a bare online flag.
                    if p.request.login.next_authentication(live)
                        && live.transport == transport && actual == Some(false)
                    {
                        return self.pending.take().map(|p| p.request.id);
                    }
                    if live.transport != p.request.login.transport && live.transport != transport {
                        self.pending = None;
                        return None;
                    }
                }
                Some(result) => {
                    // An already restored link must not pick up an old auth refusal.
                    if p.request.login.current_for(live)
                        && !(p.observed_online && result == GoOnlineResult::AuthenticationRequired)
                    {
                        self.online_failure = self.pending.take().map(|p| (p.request, result));
                    } else {
                        self.pending = None;
                    }
                    return None;
                }
                None => {
                    // Success may be queued across the transport change; only
                    // the exact receipt can attribute the new Link to this request.
                }
            }
            // This is a UI wait bound, not an actor result. A real terminal
            // refusal bypasses it above. No late result can confirm another click.
            if now >= p.deadline {
                self.unconfirmed = self.pending.take().map(|p| p.request);
            }
            None
        }

        fn arm(&mut self, scope: Scope, actual: Option<bool>, now: f64) -> bool {
            if self.sign_in_guidance(&scope, actual).is_some() { return false; }
            let Some(actual) = actual.filter(|_| self.pending.is_none() && now.is_finite()) else {
                return false;
            };
            self.review = Some(Review { scope, offline: !actual, opened: now, last_seen: now });
            true
        }

        fn take(&mut self, scope: &Scope, actual: Option<bool>, now: f64, sent_at: Instant, confirm: bool) -> Option<u64> {
            let r = self.review.as_ref()?;
            if r.scope.surface != scope.surface { return None; }
            if !confirm || !r.current(scope, actual, now) || self.sign_in_guidance(scope, actual).is_some() {
                self.review = None;
                return None;
            }
            if now <= r.opened || self.pending.is_some() { return None; }
            let id = self.last_request.checked_add(1)?;
            let deadline = sent_at.checked_add(REQUEST_TIMEOUT)?;
            let request = Request { login: scope.login.clone(), id, offline: r.offline };
            self.last_request = id;
            self.review = None;
            self.unconfirmed = None;
            self.online_failure = None;
            self.pending = Some(Pending { request, deadline, reply: None, terminal: None, observed_online: false });
            Some(id)
        }
    }

    /// Readback for a confirmed offline choice. This is a Link observation,
    /// not an acknowledgement of the operation's cause or actor.
    pub(crate) fn observe_offline_choice(
        state: &client::State, generation: u64, next: client::Link, eligible: bool,
    ) -> bool {
        let live = eligible.then(|| Login::from_state(state, generation)).flatten();
        SWITCH.with(|slot| {
            slot.borrow_mut().offline_link(live.as_ref(), state.link, next, Instant::now()).is_some()
        })
    }

    pub(crate) fn retire_offline_choice() {
        SWITCH.with(|slot| slot.borrow_mut().retire_offline());
    }

    /// Settle an already-issued GoOnline reply even when only the root header
    /// is visible. Never use a paint to settle Offline or send a command.
    pub(crate) fn observe_connection_receipt(f: &Frame<'_>) {
        if f.app.demo || f.app.exiting { return; }
        let login = live_login(f);
        SWITCH.with(|slot| {
            let _ = slot.borrow_mut().observe(login.as_ref(), known(f.app.state.link), Instant::now());
        });
    }

    /// Shared by the root header and Internet rows; no account or raw error
    /// data crosses this boundary, and reading it cannot modify the reducer.
    pub(crate) fn connection_activity(f: &Frame<'_>) -> Option<ConnectionActivity> {
        let login = live_login(f);
        SWITCH.with(|slot| {
            slot.borrow().connection_activity(login.as_ref(), f.app.state.link, Instant::now())
        })
    }

    /// Non-consuming witness for the QAM row and its activation. No auth
    /// input is read here; the existing Account page owns any later sign-out.
    pub(super) fn sign_in_guidance(bp: &BigPicture, f: &Frame<'_>) -> Option<SignInGuidance> {
        let scope = live_scope(bp, live_login(f).as_ref(), Surface::QuickAccess)?;
        SWITCH.with(|slot| slot.borrow().sign_in_guidance(&scope, known(f.app.state.link)))
    }

    pub(super) fn sign_in_navigation_current(
        bp: &BigPicture, f: &Frame<'_>, ctx: &egui::Context, painted: SignInGuidance,
    ) -> bool {
        super::super::handoff::focused(ctx) && !ctx.will_discard()
            && !ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && scope_input(bp, Surface::QuickAccess)
            && sign_in_guidance(bp, f) == Some(painted)
    }

    pub(crate) fn view(bp: &BigPicture, f: &mut Frame<'_>, surface: Surface, active: bool) -> View {
        let login = live_login(f);
        let scope = live_scope(bp, login.as_ref(), surface);
        let actual = known(f.app.state.link);
        let owns_input = active && scope_input(bp, surface);
        let now = f.now;
        SWITCH.with(|slot| {
            let mut switch = slot.borrow_mut();
            // offline_ui::on_event is the single preference writer on a real
            // Link event, even when none of these surfaces is visible. A UI
            // request (or a late observation from one) must not write it again.
            let observed_at = Instant::now();
            let _ = switch.observe(login.as_ref(), actual, observed_at);
            let activity = switch.connection_activity(login.as_ref(), f.app.state.link, observed_at);
            let needs_sign_in = activity == Some(ConnectionActivity::AuthenticationRequired);
            let review = switch.review.as_mut().and_then(|r| {
                // Passive paint of a sibling surface cannot discard a visible review.
                if r.scope.surface != surface { return None; }
                if !needs_sign_in && owns_input && scope.as_ref().is_some_and(|s| r.current(s, actual, now)) {
                    r.last_seen = now;
                    Some(r.offline)
                } else {
                    None
                }
            });
            if review.is_none() && switch.review.as_ref().is_some_and(|r| r.scope.surface == surface) {
                switch.review = None;
            }
            let note = if scope.is_none() {
                t!("Unavailable")
            } else if let Some(activity) = activity {
                match activity {
                    ConnectionActivity::Pending => t!("Pending"),
                    ConnectionActivity::AuthenticationRequired => t!("Sign in again to go online."),
                    ConnectionActivity::FailedStillOffline => t!("Couldn't connect to Steam. Still offline."),
                }
            } else if matches!(f.app.state.link, client::Link::Reconnecting { .. }) {
                t!("Reconnecting…")
            } else if actual == Some(true) && let Some((_, result)) = switch.online_failure.as_ref() {
                // These outcomes describe the request, not the network.
                match result {
                    GoOnlineResult::Replaced => t!("Request no longer current."),
                    _ => t!("Unknown"),
                }
            } else if switch.unconfirmed.is_some() {
                t!("Unknown")
            } else {
                ""
            };
            View {
                offline: actual.filter(|_| scope.is_some()),
                available: owns_input && scope.is_some() && actual.is_some()
                    && switch.pending.is_none() && !needs_sign_in,
                review,
                note,
            }
        })
    }

    pub(crate) fn begin(
        bp: &BigPicture, f: &Frame<'_>, ctx: &egui::Context, surface: Surface, painted: Option<bool>,
    ) -> bool {
        if !super::super::handoff::focused(ctx) || !scope_input(bp, surface) { return false; }
        let login = live_login(f);
        let Some(scope) = live_scope(bp, login.as_ref(), surface) else { return false; };
        let actual = known(f.app.state.link);
        if painted != actual { return false; }
        let armed = SWITCH.with(|slot| slot.borrow_mut().arm(scope, actual, f.now));
        if armed { ctx.request_repaint(); }
        armed
    }

    pub(crate) fn finish(
        bp: &BigPicture, f: &Frame<'_>, ctx: &egui::Context, surface: Surface, confirm: bool,
    ) -> bool {
        let safe = super::super::handoff::focused(ctx) && scope_input(bp, surface)
            && !ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let login = live_login(f);
        let scope = live_scope(bp, login.as_ref(), surface);
        let decision = SWITCH.with(|slot| {
            let mut switch = slot.borrow_mut();
            let Some(scope) = scope.as_ref() else {
                switch.review = None;
                return None;
            };
            let id = switch.take(scope, known(f.app.state.link), f.now, Instant::now(), confirm && safe)?;
            let ticket = &switch.pending.as_ref()?.request;
            (ticket.id == id).then_some((ticket.offline, ticket.online_ticket()))
        });
        ctx.request_repaint();
        if let Some((offline, ticket)) = decision {
            if offline {
                // This existing engine-only API admits legacy GoOffline with
                // the same source stamp. A false return did not issue a command.
                if !f.app.client.try_login_recovery(Command::GoOffline) {
                    SWITCH.with(|slot| slot.borrow_mut().reject_offline_enqueue(ticket));
                }
            } else {
                let wake = ctx.clone();
                let reply = f.app.client.try_go_online(ticket, move || wake.request_repaint());
                SWITCH.with(|slot| {
                    let mut switch = slot.borrow_mut();
                    if let Some(p) = switch.pending.as_mut().filter(|p| p.request.online_ticket() == ticket) {
                        if reply.is_none() { p.terminal = Some(GoOnlineResult::Replaced); }
                        p.reply = reply;
                    }
                });
            }
            ctx.request_repaint_after(REQUEST_TIMEOUT);
            true
        } else {
            false
        }
    }

    pub(crate) fn cancel_surface(surface: Surface) -> bool {
        SWITCH.with(|slot| {
            let mut switch = slot.borrow_mut();
            if switch.review.as_ref().is_some_and(|r| r.scope.surface == surface) {
                switch.review = None;
                true
            } else {
                false
            }
        })
    }

    /// To be called by Settings' existing Back coordinator before the root
    /// body/rail fallback, never when a higher-priority modal owns the input.
    pub(crate) fn cancel_settings_review(bp: &mut BigPicture) -> bool {
        let source = SWITCH.with(|slot| {
            let r = slot.borrow().review.as_ref()?.scope.clone();
            (r.page == bp.page_focus_epoch && r.visit == bp.entered_at.to_bits())
                .then_some(r.surface)
        });
        let (surface, page, key) = match source {
            Some(Surface::Account) => (Surface::Account, settings::ACCOUNT, "acct-offline"),
            Some(Surface::Internet) => (Surface::Internet, settings::INTERNET, "net-offline-mode"),
            _ => return false,
        };
        if cancel_surface(surface) {
            bp.focus.current = Some(Id::unique(("bp-set-row", page, key)));
            true
        } else {
            false
        }
    }

    pub(crate) fn direction(offline: bool) -> &'static str {
        if offline { t!("Go offline") } else { t!("Go online") }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use client::{Event, Link};

        fn state(owner: SteamId, link: Link, epoch: u64) -> client::State {
            let mut state = client::State::default();
            state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
            state.apply(&Event::LaunchEpoch { owner, epoch });
            state.apply(&Event::Link(link));
            state
        }

        fn scope(state: &client::State, surface: Surface, page: u64, visit: u64) -> Scope {
            scope_at_generation(state, surface, page, visit, 1)
        }

        // Generation is the synthetic input corresponding to the actual
        // SteamApp event reducer's qam_identity_epochs().0; its value advances
        // once per LoggedIn/LoggedOut, not on ordinary game lifecycle events.
        fn scope_at_generation(state: &client::State, surface: Surface, page: u64, visit: u64, generation: u64) -> Scope {
            Scope { login: Login::from_state(state, generation).unwrap(), page, visit, surface }
        }

        fn issue(tx: &mut Transition, scope: &Scope, link: Link, now: Instant) -> u64 {
            assert!(tx.arm(scope.clone(), known(link), 1.0));
            tx.take(scope, known(link), 1.1, now, true).unwrap()
        }

        #[test]
        fn w11_settings_back_cancels_exact_offline_review_before_root_navigation() {
            for (surface, page, origin, confirm) in [
                (Surface::Account, settings::ACCOUNT, "acct-offline", "acct-offline-confirm"),
                (Surface::Internet, settings::INTERNET, "net-offline-mode", "net-offline-confirm"),
            ] {
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.open(Page::Settings, 1.0);
                let s = scope(&state(7, Link::Online, 1), surface, bp.page_focus_epoch, bp.entered_at.to_bits());
                SWITCH.with(|slot| {
                    *slot.borrow_mut() = Transition { review: Some(Review {
                        scope: s.clone(), offline: true, opened: 1.0, last_seen: 1.0
                    }), ..Default::default() };
                });
                bp.focus.current = Some(Id::unique(("bp-set-row", page, confirm)));
                assert!(settings::consume_active_settings_back(&mut bp));
                assert_eq!(bp.page(), Page::Settings);
                assert_eq!(bp.focus.current, Some(Id::unique(("bp-set-row", page, origin))));
                SWITCH.with(|slot| {
                    let mut tx = slot.borrow_mut();
                    assert!(tx.review.is_none());
                    assert_eq!(tx.take(&s, Some(false), 1.1, Instant::now(), true), None);
                    *tx = Transition::default();
                });
            }
        }

        #[test]
        fn w11_offline_switch_admits_only_later_explicit_confirm_and_observed_link() {
            let s = scope(&state(7, Link::Online, 1), Surface::Account, 2, 1);
            let mut tx = Transition::default();
            let now = Instant::now();
            assert!(tx.arm(s.clone(), Some(false), 10.0));
            assert_eq!(tx.take(&s, Some(false), 10.0, now, true), None);
            assert_eq!(tx.take(&s, Some(false), 10.1, now, false), None);
            assert_eq!(tx.take(&s, Some(false), 10.2, now, true), None);
            assert!(tx.arm(s.clone(), Some(false), 11.0));
            let other = Scope { surface: Surface::Internet, ..s.clone() };
            assert_eq!(tx.take(&other, Some(false), 11.1, now, true), None);
            let other = Scope { page: 3, ..s.clone() };
            assert_eq!(tx.take(&other, Some(false), 11.2, now, true), None);
            assert!(tx.arm(s.clone(), Some(false), 12.0));
            let other = Scope { visit: 2, ..s.clone() };
            assert_eq!(tx.take(&other, Some(false), 12.1, now, true), None);
            assert!(tx.arm(s.clone(), Some(false), 13.0));
            let id = tx.take(&s, Some(false), 13.1, now, true).unwrap();
            assert_eq!(tx.take(&s, Some(false), 13.2, now, true), None);
            assert!(!tx.arm(s.clone(), Some(false), 13.3));
            assert_eq!(tx.observe(Some(&s.login), Some(false), now), None);
            assert_eq!(tx.observe(Some(&s.login), known(Link::Reconnecting { attempt: 1, retry_in: 3 }), now), None);
            assert_eq!(tx.observe(Some(&s.login), Some(true), now), None, "a snapshot alone cannot confirm");
            assert_eq!(tx.offline_link(Some(&s.login), Link::Online, Link::Offline, now), Some(id));
            assert_eq!(tx.offline_link(Some(&s.login), Link::Offline, Link::Offline, now), None);
        }

        #[test]
        fn w20_offline_switch_survives_all_surfaces_and_both_directions() {
            let mut state = state(7, Link::Online, 10);
            let mut tx = Transition::default();
            let start = Instant::now();
            let account = scope(&state, Surface::Account, 1, 10);
            let offline = issue(&mut tx, &account, Link::Online, start);
            // No UI draws while hidden. The subsequent surfaces have unrelated
            // page/visit values (and may have reset their Local frame clocks).
            let internet = scope(&state, Surface::Internet, 2, 20);
            assert_eq!(tx.observe(Some(&internet.login), known(state.link), start + Duration::from_secs(5)), None);
            assert!(!tx.arm(internet.clone(), Some(false), 0.1));
            assert_eq!(tx.offline_link(Some(&internet.login), state.link, Link::Offline,
                start + Duration::from_secs(9)), Some(offline));
            state.apply(&Event::Link(Link::Offline));
            let qam = scope(&state, Surface::QuickAccess, 3, 30);
            assert_eq!(tx.observe(Some(&qam.login), known(state.link), start + Duration::from_secs(9)), None);
            let online_at = start + Duration::from_secs(10);
            let online = issue(&mut tx, &qam, Link::Offline, online_at);
            assert_ne!(offline, online);
            state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
            assert_eq!(tx.observe(Some(&qam.login), known(state.link), online_at), None);
            state.apply(&Event::Link(Link::Online));
            state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            state.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
            let reopened = scope_at_generation(&state, Surface::Account, 4, 40, 2);
            assert_eq!(tx.observe(Some(&reopened.login), known(state.link), online_at + Duration::from_secs(18)), None);
            let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
            let (reply, rx) = tokio::sync::oneshot::channel();
            tx.pending.as_mut().unwrap().reply = Some(rx);
            reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::Authenticated { transport: 11 } }).unwrap();
            assert_eq!(tx.observe(Some(&reopened.login), known(state.link), online_at + Duration::from_secs(19)), Some(online));
            assert_eq!(tx.observe(Some(&reopened.login), known(state.link), online_at + Duration::from_secs(19)), None);
        }

        #[test]
        fn w52_confirmed_offline_readback_does_not_require_the_source_surface() {
            let owner = state(7, Link::Online, 31);
            let now = Instant::now();
            for surface in [Surface::Account, Surface::Internet, Surface::QuickAccess] {
                let s = scope_at_generation(&owner, surface, 2, 3, 4);
                let mut tx = Transition::default();
                let id = issue(&mut tx, &s, Link::Online, now);
                assert_eq!(tx.offline_link(Some(&s.login), Link::Online, Link::Online, now), None);
                assert_eq!(tx.observe(Some(&s.login), Some(true), now), None);
                assert_eq!(tx.offline_link(Some(&s.login), Link::Online, Link::Offline, now), Some(id));
                assert_eq!(tx.offline_link(Some(&s.login), Link::Offline, Link::Offline, now), None);
                assert!(tx.pending.is_none());
            }
        }

        #[test]
        fn w52_offline_choice_rejects_unconfirmed_wrong_scope_and_passive_loss() {
            let owner = state(7, Link::Online, 31);
            let s = scope_at_generation(&owner, Surface::QuickAccess, 2, 3, 4);
            let other = state(8, Link::Online, 31);
            let other_owner = scope_at_generation(&other, Surface::Internet, 2, 3, 4);
            let relogin = scope_at_generation(&owner, Surface::Internet, 2, 3, 5);
            let mut new_transport = s.login.clone();
            new_transport.transport += 1;
            let anonymous = Login::from_state(&client::State::default(), 4);
            assert!(anonymous.is_none());
            let now = Instant::now();
            let mut tx = Transition::default();
            assert!(tx.arm(s.clone(), Some(false), 1.0));
            assert_eq!(tx.take(&s, Some(false), 1.1, now, false), None);
            assert_eq!(tx.offline_link(Some(&s.login), Link::Online, Link::Offline, now), None);

            for wrong in [anonymous.as_ref(), Some(&other_owner.login),
                Some(&relogin.login), Some(&new_transport)] {
                issue(&mut tx, &s, Link::Online, now);
                assert_eq!(tx.offline_link(wrong, Link::Online, Link::Offline, now), None);
                assert!(tx.pending.is_none());
            }
            issue(&mut tx, &s, Link::Online, now);
            let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
            tx.reject_offline_enqueue(ticket);
            assert_eq!(tx.offline_link(Some(&s.login), Link::Online, Link::Offline, now), None);
            assert!(tx.offline_uncertain.is_none());

            issue(&mut tx, &s, Link::Online, now);
            tx.retire_offline(); // admitted logout/cancel or old transport retired
            assert_eq!(tx.offline_link(Some(&s.login), Link::Online, Link::Offline, now), None);

            issue(&mut tx, &s, Link::Online, now);
            let retry = Link::Reconnecting { attempt: 1, retry_in: 1 };
            assert_eq!(tx.offline_link(Some(&s.login), Link::Online, retry, now), None);
            assert_eq!(tx.offline_link(Some(&s.login), retry, Link::Offline, now), None);
            assert!(tx.pending.is_none());
        }

        #[test]
        fn w52_offline_choice_late_unkeyed_link_cannot_confirm_a_retry() {
            let original = state(7, Link::Online, 31);
            let s = scope_at_generation(&original, Surface::Internet, 2, 3, 4);
            let now = Instant::now();
            let deadline = now + REQUEST_TIMEOUT;
            let mut tx = Transition::default();
            let old = issue(&mut tx, &s, Link::Online, now);
            assert_eq!(tx.offline_link(Some(&s.login), Link::Online, Link::Offline, deadline), None);
            let new = issue(&mut tx, &s, Link::Online, deadline);
            assert_ne!(old, new);
            assert_eq!(tx.offline_link(Some(&s.login), Link::Online, Link::Offline, deadline), None);
            assert!(tx.pending.is_none());

            let mut requested = s.clone();
            requested.login.transport += 1;
            tx.retire_offline(); // actual newer LaunchEpoch
            let fresh = issue(&mut tx, &requested, Link::Online, deadline);
            assert_eq!(tx.offline_link(Some(&requested.login), Link::Online, Link::Offline, deadline), Some(fresh));
        }

        #[test]
        fn w20_offline_switch_deadline_wins_even_when_target_first_appears_on_reopen() {
            for (source, target) in [(Link::Online, Link::Offline), (Link::Offline, Link::Online)] {
                let mut state = state(7, source, 20);
                let mut tx = Transition::default();
                let start = Instant::now();
                let s = scope(&state, Surface::Account, 1, 1);
                let id = issue(&mut tx, &s, source, start);
                state.apply(&Event::Link(target));
                if target == Link::Online {
                    state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
                    state.apply(&Event::LaunchEpoch { owner: 7, epoch: 21 });
                }
                let reopened = scope_at_generation(&state, Surface::QuickAccess, 5, 5,
                    if target == Link::Online { 2 } else { 1 });
                assert_eq!(tx.observe(Some(&reopened.login), known(state.link), start + REQUEST_TIMEOUT), None);
                assert!(tx.pending.is_none());
                assert_eq!(tx.unconfirmed.as_ref().map(|r| (r.id, r.offline)), Some((id, target == Link::Offline)));
                assert_eq!(tx.observe(Some(&reopened.login), known(state.link), start + REQUEST_TIMEOUT + Duration::from_secs(1)), None);
                assert_eq!(tx.unconfirmed.as_ref().map(|r| r.id), Some(id));
            }
        }

        #[test]
        fn w20_offline_switch_retires_old_request_on_owner_or_login_change() {
            for next_owner in [7, 8] {
                let mut state = state(7, Link::Offline, 30);
                let mut tx = Transition::default();
                let s = scope(&state, Surface::Account, 1, 1);
                let start = Instant::now();
                let old = issue(&mut tx, &s, Link::Offline, start);
                // Logout and new login are both drained before the UI paints.
                state.apply(&Event::LoggedOut { reason: "fixture".into() });
                state.apply(&Event::LoggedIn { steam_id: next_owner, account: "fixture".into() });
                state.apply(&Event::Link(Link::Online));
                state.apply(&Event::LaunchEpoch { owner: next_owner, epoch: 31 });
                let live = scope_at_generation(&state, Surface::Internet, 2, 2, 3);
                assert_eq!(tx.observe(Some(&live.login), known(state.link), start + Duration::from_secs(1)), None);
                assert!(tx.pending.is_none() && tx.unconfirmed.is_none());
                let fresh = issue(&mut tx, &live, Link::Online, start + Duration::from_secs(2));
                assert_ne!(old, fresh);
                assert_eq!(tx.observe(Some(&live.login), Some(false), start + Duration::from_secs(3)), None);
            }
        }

        #[test]
        fn w43_switch_projection_requires_current_generation_and_observed_source_link() {
            let now = Instant::now();
            for (source, target) in [(Link::Offline, Link::Online), (Link::Online, Link::Offline)] {
                let owner = state(7, source, 30);
                let current = scope_at_generation(&owner, Surface::Internet, 2, 2, 4);
                let next = scope_at_generation(&owner, Surface::Internet, 2, 2, 5);
                let other = state(8, source, 30);
                let other_owner = scope_at_generation(&other, Surface::Internet, 2, 2, 4);
                let replaced = state(7, source, 30);
                let unrelated_lifetime = scope_at_generation(&replaced, Surface::Internet, 2, 2, 4);
                let mut new_transport = current.login.clone();
                new_transport.transport += 1;
                let mut tx = Transition::default();
                issue(&mut tx, &current, source, now);

                assert_eq!(tx.connection_activity(Some(&current.login), source, now), Some(ConnectionActivity::Pending));
                for wrong in [None, Some(&other_owner.login), Some(&unrelated_lifetime.login), Some(&next.login), Some(&new_transport)] {
                    assert_eq!(tx.connection_activity(wrong, source, now), None);
                }
                assert_eq!(tx.connection_activity(Some(&current.login), target, now), None);
                assert_eq!(tx.connection_activity(Some(&current.login), Link::Reconnecting { attempt: 2, retry_in: 1 }, now), None);
                assert_eq!(tx.connection_activity(Some(&current.login), source, now + REQUEST_TIMEOUT), None);
                assert!(tx.pending.is_some(), "a passive read cannot settle, retry or discard an operation");
            }
        }

        #[test]
        fn w43_only_an_exact_current_go_online_reply_explains_the_failure() {
            use ConnectionActivity as A;
            let now = Instant::now();
            let owner = state(7, Link::Offline, 30);
            let current = scope_at_generation(&owner, Surface::Internet, 2, 2, 4);
            let next = scope_at_generation(&owner, Surface::Internet, 2, 2, 5);
            let mut tx = Transition::default();
            let mut previous = 0;
            for (result, wrong_ticket, expected) in [
                (GoOnlineResult::FailedStillOffline, false, Some(A::FailedStillOffline)),
                (GoOnlineResult::FailedStillOffline, true, None),
                (GoOnlineResult::AuthenticationRequired, false, Some(A::AuthenticationRequired)),
            ] {
                let id = issue(&mut tx, &current, Link::Offline, now);
                assert!(id > previous);
                previous = id;
                let live = Some(&current.login);
                let p = tx.pending.as_mut().unwrap();
                let mut ticket = p.request.online_ticket();
                if wrong_ticket { ticket.operation -= 1; }
                let (send, receive) = tokio::sync::oneshot::channel();
                p.reply = Some(receive);
                send.send(GoOnlineReceipt { ticket, result }).unwrap();

                assert_eq!(tx.connection_activity(live, Link::Offline, now), Some(A::Pending));
                assert_eq!(tx.observe(live, Some(true), now), None);
                assert_eq!(tx.connection_activity(live, Link::Offline, now), expected);
                assert_eq!(tx.connection_activity(live, Link::Online, now), None);
                assert_eq!(tx.connection_activity(Some(&next.login), Link::Offline, now), None);
                assert_eq!(tx.connection_activity(None, Link::Offline, now), None);
            }
        }

        #[test]
        fn w30_go_online_refusal_resolves_without_deadline_and_late_receipt_cannot_complete_retry() {
            let state = state(7, Link::Offline, 30);
            let s = scope(&state, Surface::Account, 1, 1);
            let now = Instant::now();
            let mut tx = Transition::default();
            let old = issue(&mut tx, &s, Link::Offline, now);
            let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
            let (reply, rx) = tokio::sync::oneshot::channel();
            tx.pending.as_mut().unwrap().reply = Some(rx);
            reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::FailedStillOffline }).unwrap();
            assert_eq!(tx.observe(Some(&s.login), Some(true), now), None);
            assert!(tx.pending.is_none() && tx.unconfirmed.is_none());
            assert_eq!(tx.online_failure.as_ref().map(|(r,x)| (r.id,*x)), Some((old, GoOnlineResult::FailedStillOffline)));
            let fresh = issue(&mut tx, &s, Link::Offline, now);
            assert_ne!(old, fresh);
            let (reply, rx) = tokio::sync::oneshot::channel();
            tx.pending.as_mut().unwrap().reply = Some(rx);
            reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::Authenticated { transport: 31 } }).unwrap();
            assert_eq!(tx.observe(Some(&s.login), Some(true), now), None);
            assert_eq!(tx.online_failure.as_ref().map(|(r,x)| (r.id,*x)), Some((fresh, GoOnlineResult::Replaced)));
        }

        #[test]
        fn w52_offline_auth_refusal_blocks_retry_and_old_confirm_on_all_three_surfaces() {
            let state = state(7, Link::Offline, 30);
            let now = Instant::now();
            for surface in [Surface::QuickAccess, Surface::Account, Surface::Internet] {
                let s = scope(&state, surface, 1, 2);
                let mut tx = Transition::default();
                let id = issue(&mut tx, &s, Link::Offline, now);
                let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
                let (reply, rx) = tokio::sync::oneshot::channel();
                tx.pending.as_mut().unwrap().reply = Some(rx);
                reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::AuthenticationRequired }).unwrap();
                assert_eq!(tx.observe(Some(&s.login), Some(true), now), None);
                let painted = tx.sign_in_guidance(&s, Some(true)).unwrap();
                assert_eq!(painted.request, id);
                assert!(!tx.arm(s.clone(), Some(true), 3.0));
                for confirm in [true, false] {
                    // A controller/touch confirm queued against the old review
                    // must not erase the denial; B still does not submit.
                    tx.review = Some(Review { scope: s.clone(), offline: false, opened: 3.0, last_seen: 3.0 });
                    assert_eq!(tx.take(&s, Some(true), 3.1, now, confirm), None);
                    assert!(tx.review.is_none() && tx.pending.is_none());
                    assert_eq!(tx.last_request, id);
                    assert_eq!(tx.sign_in_guidance(&s, Some(true)), Some(painted));
                }
            }
        }

        #[test]
        fn w52_offline_sign_in_guidance_retires_on_scope_change_and_observed_online() {
            let mut state = state(7, Link::Offline, 30);
            let now = Instant::now();
            let s = scope_at_generation(&state, Surface::QuickAccess, 3, 5, 4);
            let mut tx = Transition::default();
            let old = issue(&mut tx, &s, Link::Offline, now);
            let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
            let (reply, rx) = tokio::sync::oneshot::channel();
            tx.pending.as_mut().unwrap().reply = Some(rx);
            reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::AuthenticationRequired }).unwrap();
            assert_eq!(tx.observe(Some(&s.login), Some(true), now), None);
            let painted = tx.sign_in_guidance(&s, Some(true)).unwrap();
            let next_visit = Scope { visit: 6, ..s.clone() };
            assert_ne!(tx.sign_in_guidance(&next_visit, Some(true)), Some(painted));
            assert_eq!(tx.sign_in_guidance(&s, None), None);
            assert_eq!(tx.sign_in_guidance(&s, Some(false)), None);
            let next_login = scope_at_generation(&state, Surface::QuickAccess, 3, 5, 5);
            assert_eq!(tx.sign_in_guidance(&next_login, Some(true)), None);
            let new_owner = self::state(8, Link::Offline, 30);
            assert_eq!(tx.sign_in_guidance(&scope(&new_owner, Surface::QuickAccess, 3, 5), Some(true)), None);
            state.apply(&Event::LaunchEpoch { owner: 7, epoch: 31 });
            let new_transport = scope_at_generation(&state, Surface::QuickAccess, 3, 5, 4);
            assert_eq!(tx.sign_in_guidance(&new_transport, Some(true)), None);
            assert_eq!(tx.observe(Some(&s.login), Some(false), now), None);
            assert_eq!(tx.sign_in_guidance(&s, Some(true)), None);
            assert!(issue(&mut tx, &new_transport, Link::Offline, now) > old);
            let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
            let (reply, rx) = tokio::sync::oneshot::channel();
            tx.pending.as_mut().unwrap().reply = Some(rx);
            assert_eq!(tx.observe(Some(&new_transport.login), Some(false), now), None);
            reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::AuthenticationRequired }).unwrap();
            assert_eq!(tx.observe(Some(&new_transport.login), Some(true), now), None);
            assert!(tx.pending.is_none());
            assert_eq!(tx.sign_in_guidance(&new_transport, Some(true)), None);
        }

        #[test]
        fn w30_go_online_receipt_requires_same_login_and_exact_new_transport() {
            let mut state = state(7, Link::Offline, 30);
            let s = scope(&state, Surface::Account, 1, 1);
            let now = Instant::now();
            let mut tx = Transition::default();
            let id = issue(&mut tx, &s, Link::Offline, now);
            let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
            let (reply, rx) = tokio::sync::oneshot::channel();
            tx.pending.as_mut().unwrap().reply = Some(rx);
            reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::Authenticated { transport: 31 } }).unwrap();
            assert_eq!(tx.observe(Some(&s.login), Some(true), now), None);
            state.apply(&Event::Link(Link::Online));
            let link_first = scope(&state, Surface::QuickAccess, 2, 2);
            assert_eq!(tx.observe(Some(&link_first.login), Some(false), now), None);
            state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            let auth_first = scope_at_generation(&state, Surface::QuickAccess, 2, 2, 2);
            assert_eq!(tx.observe(Some(&auth_first.login), Some(false), now), None);
            state.apply(&Event::LaunchEpoch { owner: 7, epoch: 31 });
            let live = scope_at_generation(&state, Surface::QuickAccess, 2, 2, 2);
            assert_eq!(tx.observe(Some(&live.login), Some(false), now), Some(id));
            assert_eq!(tx.observe(Some(&live.login), Some(false), now), None);
        }

        #[test]
        fn w20_offline_switch_does_not_claim_after_a_b_a_owner_replacement() {
            let mut state = state(7, Link::Offline, 30);
            let mut tx = Transition::default();
            let s = scope(&state, Surface::Account, 1, 1);
            let start = Instant::now();
            issue(&mut tx, &s, Link::Offline, start);
            state.apply(&Event::LoggedIn { steam_id: 8, account: "fixture-b".into() });
            state.apply(&Event::LaunchEpoch { owner: 8, epoch: 31 });
            state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture-a".into() });
            state.apply(&Event::LaunchEpoch { owner: 7, epoch: 32 });
            state.apply(&Event::Link(Link::Online));
            let live = scope_at_generation(&state, Surface::Internet, 2, 2, 3);
            assert!(s.login.same_lifetime(&live.login), "direct ABA preserves the weak allocation");
            assert_eq!(tx.observe(Some(&live.login), known(state.link), start + Duration::from_secs(1)), None);
            assert!(tx.pending.is_none() && tx.unconfirmed.is_none());
        }

        #[test]
        fn w30_offline_switch_aba_discards_old_reply_and_timed_out_status_even_before_new_transport() {
            for timed_out in [false, true] {
                let mut state = state(7, Link::Offline, 30);
                let s = scope(&state, Surface::Account, 1, 1);
                let start = Instant::now();
                let mut tx = Transition::default();
                let old = issue(&mut tx, &s, Link::Offline, start);
                let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
                let (reply, rx) = tokio::sync::oneshot::channel();
                tx.pending.as_mut().unwrap().reply = Some(rx);
                let observed_at = if timed_out {
                    let deadline = start + REQUEST_TIMEOUT;
                    assert_eq!(tx.observe(Some(&s.login), Some(true), deadline), None);
                    assert!(tx.pending.is_none() && tx.unconfirmed.as_ref().is_some_and(|r| r.id == old));
                    assert!(reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::Authenticated { transport: 31 } }).is_err());
                    deadline
                } else {
                    // A valid reply from the old actor must not authorize B
                    // or the new A, even while the old numeric epoch persists.
                    reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::Authenticated { transport: 31 } }).unwrap();
                    start
                };
                state.apply(&Event::LoggedIn { steam_id: 8, account: "fixture-b".into() });
                state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture-a".into() });
                let live = scope_at_generation(&state, Surface::Internet, 2, 2, 3);
                assert!(s.login.same_lifetime(&live.login));
                assert_eq!(live.login.transport, 30);
                assert_eq!(tx.observe(Some(&live.login), Some(true), observed_at), None);
                assert!(tx.pending.is_none() && tx.unconfirmed.is_none() && tx.online_failure.is_none());
                state.apply(&Event::LaunchEpoch { owner: 7, epoch: 31 });
                state.apply(&Event::Link(Link::Online));
                let after = scope_at_generation(&state, Surface::QuickAccess, 3, 3, 3);
                assert_eq!(tx.observe(Some(&after.login), Some(false), observed_at), None);
                assert!(tx.pending.is_none() && tx.unconfirmed.is_none() && tx.online_failure.is_none());
                let fresh = issue(&mut tx, &after, Link::Online, observed_at);
                assert_ne!(fresh, old);
                assert_eq!(tx.observe(Some(&after.login), Some(false), observed_at), None);
            }
        }

        #[test]
        fn w30_offline_switch_same_login_game_lifecycle_does_not_retire_real_receipt() {
            let mut state = state(7, Link::Offline, 30);
            let s = scope(&state, Surface::Account, 1, 1);
            let start = Instant::now();
            let mut tx = Transition::default();
            let id = issue(&mut tx, &s, Link::Offline, start);
            let ticket = tx.pending.as_ref().unwrap().request.online_ticket();
            let (reply, rx) = tokio::sync::oneshot::channel();
            tx.pending.as_mut().unwrap().reply = Some(rx);
            state.apply(&Event::GameStarted { app_id: 42 });
            let playing = scope(&state, Surface::QuickAccess, 2, 2);
            assert_eq!(tx.observe(Some(&playing.login), Some(true), start), None);
            assert!(tx.pending.is_some());
            state.apply(&Event::Link(Link::Online));
            state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            state.apply(&Event::LaunchEpoch { owner: 7, epoch: 31 });
            let live = scope_at_generation(&state, Surface::QuickAccess, 2, 2, 2);
            assert_eq!(tx.observe(Some(&live.login), Some(false), start), None);
            reply.send(GoOnlineReceipt { ticket, result: GoOnlineResult::Authenticated { transport: 31 } }).unwrap();
            assert_eq!(tx.observe(Some(&live.login), Some(false), start), Some(id));
            assert!(tx.pending.is_none() && tx.unconfirmed.is_none());
        }
    }
}

const SECTIONS: &[Section] = &[
    Section::System,
    Section::Performance,
    Section::Notifications,
    Section::Friends,
    #[cfg(target_os = "linux")]
    Section::Decky,
];
const STATUSES: [PersonaState; 5] =
    [PersonaState::Online, PersonaState::Away, PersonaState::Busy, PersonaState::Invisible, PersonaState::Offline];

const QAM_TAB_EXIT: f64 = 0.080;
const QAM_TAB_WINDOW: f64 = 0.400;
const QAM_TAB_SNAPSHOT_LIMIT: usize = 512;
const QAM_RAIL_FOCUS_SECS: f64 = 0.320;
const QAM_RAIL_FOCUSED_SCALE: f32 = 1.1;

#[derive(Clone, Copy)]
struct QamRailIconFrame {
    now: f64,
    frame: u64,
    epoch: u64,
    animate: bool,
}

#[derive(Clone, Copy)]
struct QamRailIconTween {
    frame: QamRailIconFrame,
    target: f32,
    // (monotonic start, scale at retarget). No perpetual egui animation.
    from: Option<(f64, f32)>,
}

impl QamRailIconTween {
    fn scale(self, now: f64) -> f32 {
        self.from.map_or(self.target, |(start, scale)| {
            let time = ((now - start) / QAM_RAIL_FOCUS_SECS) as f32;
            super::ui_motion::lerp(scale, self.target, super::ui_motion::cubic_bezier_steam_focus(time))
        })
    }

    fn sample(
        state: &mut Option<Self>,
        focused: bool,
        frame: QamRailIconFrame,
    ) -> (f32, Option<Duration>) {
        let target = if focused { QAM_RAIL_FOCUSED_SCALE } else { 1.0 };
        if !frame.animate || !frame.now.is_finite() {
            *state = None;
            return (target, None);
        }
        let Some(tween) = state.as_mut().filter(|tween| {
            let prior = tween.frame;
            prior.epoch == frame.epoch && frame.now >= prior.now
                && (prior.frame..=prior.frame.saturating_add(1)).contains(&frame.frame)
        }) else {
            *state = Some(Self { frame, target, from: None });
            return (target, None);
        };
        if tween.target != target {
            let scale = tween.scale(frame.now);
            tween.from = (scale != target).then_some((frame.now, scale));
            tween.target = target;
        }
        tween.frame = frame;
        if let Some((start, _)) = tween.from {
            let remaining = start + QAM_RAIL_FOCUS_SECS - frame.now;
            if remaining > 0.0 {
                return (
                    tween.scale(frame.now),
                    Some(Duration::from_secs_f64(remaining.min(1.0 / 60.0))),
                );
            }
            tween.from = None;
        }
        (target, None)
    }
}

struct QamRailIconPaint<'a> {
    tweens: &'a mut [Option<QamRailIconTween>; STEAM_RAIL_TABS_WITH_VOICE.len()],
    frame: QamRailIconFrame,
    wake_after: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct QamTabPose {
    y_fraction: f32,
    alpha: f32,
}

impl QamTabPose {
    const SETTLED: Self = Self { y_fraction: 0.0, alpha: 1.0 };
}

fn qam_tab_ease(x: f32, x1: f32, x2: f32, y2: f32) -> f32 {
    fn axis(t: f32, p1: f32, p2: f32) -> f32 {
        let s = 1.0 - t;
        3.0 * s * s * t * p1 + 3.0 * s * t * t * p2 + t * t * t
    }
    if x <= 0.0 || x >= 1.0 {
        return x.clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..16 {
        let mid = (lo + hi) * 0.5;
        if axis(mid, x1, x2) < x { lo = mid; } else { hi = mid; }
    }
    axis((lo + hi) * 0.5, 0.0, y2)
}

// MT-26, sp.css mod 34544: old page exits first; new page starts after 80 ms.
fn qam_tab_poses(elapsed: f64, down: bool) -> (Option<QamTabPose>, QamTabPose) {
    let sign = if down { 1.0 } else { -1.0 };
    if !(0.0..QAM_TAB_WINDOW).contains(&elapsed) {
        return (None, QamTabPose::SETTLED);
    }
    if elapsed < QAM_TAB_EXIT {
        let ease = qam_tab_ease((elapsed / QAM_TAB_EXIT) as f32, 0.6, 1.0, 1.0);
        return (
            Some(QamTabPose { y_fraction: -sign * 0.08 * ease, alpha: 1.0 - ease }),
            QamTabPose { y_fraction: sign * 0.12, alpha: 0.0 },
        );
    }
    let ease = qam_tab_ease(((elapsed - QAM_TAB_EXIT) / 0.320) as f32, 0.0, 0.1, 1.0);
    (None, QamTabPose { y_fraction: sign * 0.12 * (1.0 - ease), alpha: ease })
}

#[derive(PartialEq)]
struct QamTabScope {
    owner: (SteamId, bool),
    page_epoch: u64,
    surface: super::PictureSurface,
    pane: Rect,
    layer: egui::LayerId,
    ppp: f32,
    scale: f32,
}

struct QamTabPaint {
    clip: Rect,
    shapes: Vec<egui::epaint::ClippedShape>,
}

struct QamTabSlide {
    started: f64,
    down: bool,
    outgoing: Option<QamTabPaint>,
}

// Independent of QamTabMotion::observe: that can reset on reduced motion,
// visibility changes or a new scope. Input must still wait for the selected
// tab to have painted an aligned, visible frame, with the pointer released.
#[derive(Default)]
struct QamBodyInputGate {
    awaiting: Option<SteamRailTab>,
}

impl QamBodyInputGate {
    fn selected(&mut self, tab: SteamRailTab) {
        self.awaiting = Some(tab);
    }

    fn blocked(&self) -> bool {
        self.awaiting.is_some()
    }

    fn presented(&mut self, tab: SteamRailTab, aligned: bool, visible: bool, pointer_busy: bool) {
        if self.awaiting == Some(tab) && aligned && visible && !pointer_busy {
            self.awaiting = None;
        }
    }
}

#[derive(Default)]
struct QamTabMotion {
    scope: Option<QamTabScope>,
    tab: Option<SteamRailTab>,
    frame: u64,
    painted: Option<QamTabPaint>,
    slide: Option<QamTabSlide>,
    step_direction: i32,
}

impl QamTabMotion {
    fn observe(&mut self, scope: Option<QamTabScope>, tab: SteamRailTab, frame: u64, now: f64) {
        let step = std::mem::take(&mut self.step_direction);
        if scope.is_none() || !now.is_finite() {
            *self = Self::default();
            return;
        }
        if self.scope != scope || frame < self.frame || frame > self.frame.saturating_add(1) {
            *self = Self { scope, tab: Some(tab), frame, ..Self::default() };
            return;
        }
        self.frame = frame;
        if let Some(previous) = self.tab.replace(tab).filter(|&old| old != tab) {
            let rank = |tab| STEAM_RAIL_TABS_WITH_VOICE.iter().position(|&item| item == tab);
            let down = if step == 0 { rank(tab) > rank(previous) } else { step > 0 };
            // Capture was the last *visible* paint, not the old tab's live
            // controls. Rapid retargets never restore a hidden, unfaded page.
            self.slide = self.painted.take().map(|outgoing| QamTabSlide {
                started: now, down, outgoing: Some(outgoing),
            });
        }
        if let Some(slide) = &mut self.slide {
            let elapsed = now - slide.started;
            if !(0.0..QAM_TAB_WINDOW).contains(&elapsed) {
                self.slide = None;
            } else if elapsed >= QAM_TAB_EXIT {
                slide.outgoing = None;
            }
        }
    }
}

fn qam_shape_can_replay(shape: &egui::Shape) -> bool {
    match shape {
        egui::Shape::Noop | egui::Shape::Callback(_) => false,
        // Do not hold externally managed GPU texture handles or any callbacks.
        egui::Shape::Mesh(mesh) => !matches!(mesh.texture_id, egui::TextureId::User(_)),
        egui::Shape::Vec(shapes) => shapes.len() <= 32 && shapes.iter().all(qam_shape_can_replay),
        _ => true,
    }
}

fn qam_pose_shape(shape: &mut egui::Shape, dy: f32, alpha: f32) {
    if let egui::Shape::Vec(shapes) = shape {
        for child in shapes {
            qam_pose_shape(child, dy, alpha);
        }
        return;
    }
    shape.translate(vec2(0.0, dy));
    if let egui::Shape::Text(text) = shape {
        // Keep the shared Galley; no glyph-mesh clones just to fade text.
        text.opacity_factor *= alpha;
    } else if alpha < 1.0 {
        egui::epaint::shape_transform::adjust_colors(shape, move |color| {
            if *color != Color32::PLACEHOLDER { *color = color.gamma_multiply(alpha); }
        });
    }
}

fn qam_apply_tab_pose(entry: &mut egui::epaint::ClippedShape, clip: Rect, pose: QamTabPose) {
    if !qam_shape_can_replay(&entry.shape) {
        return;
    }
    if pose.alpha <= 0.0 {
        entry.shape = egui::Shape::Noop;
        return;
    }
    let dy = pose.y_fraction * clip.height();
    entry.clip_rect = entry.clip_rect.translate(vec2(0.0, dy)).intersect(clip);
    qam_pose_shape(&mut entry.shape, dy, pose.alpha);
}

fn qam_replay_outgoing(
    list: &mut egui::layers::PaintList,
    outgoing: &QamTabPaint,
    current_body_clip: Rect,
    pose: QamTabPose,
) {
    for saved in &outgoing.shapes {
        let mut entry = saved.clone();
        qam_apply_tab_pose(&mut entry, outgoing.clip, pose);
        // A new Decky/header/banner layout can shrink the live viewport.
        // The outgoing picture must never cover those now-live surfaces.
        entry.clip_rect = entry.clip_rect.intersect(current_body_clip);
        if entry.clip_rect.is_positive() && !matches!(entry.shape, egui::Shape::Noop) {
            let index = list.add(entry.clip_rect, entry.shape);
            list.mutate_shape(index, |item| item.transform_after_tessellation = entry.transform_after_tessellation);
        }
    }
}

fn qam_tab_motion_low_power() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use super::system::armada_power::{ArmadaPowerProfile, last_requested_profile};
        if last_requested_profile() == Some(ArmadaPowerProfile::Eco) { return true; }
    }
    static SOFTWARE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SOFTWARE.get_or_init(|| {
        std::env::var("LIBGL_ALWAYS_SOFTWARE").is_ok_and(|s|
            matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            || std::env::var("GALLIUM_DRIVER").is_ok_and(|s| matches!(s.as_str(), "llvmpipe" | "softpipe"))
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SteamRailTab {
    Notifications,
    Friends,
    Settings,
    Performance,
    Media,
    Help,
    Voice,
    #[cfg(target_os = "linux")]
    Decky,
}

const STEAM_RAIL_TABS: &[SteamRailTab] = &[
    SteamRailTab::Notifications,
    SteamRailTab::Friends,
    SteamRailTab::Settings,
    SteamRailTab::Performance,
    SteamRailTab::Media,
    SteamRailTab::Help,
    #[cfg(target_os = "linux")]
    SteamRailTab::Decky,
];

// Keep all existing stock positions in the sequence and Decky last. The
// seventh tab on Windows or on a Decky-free host is Voice, only if offered.
const STEAM_RAIL_TABS_WITH_VOICE: &[SteamRailTab] = &[
    SteamRailTab::Notifications, SteamRailTab::Friends, SteamRailTab::Settings,
    SteamRailTab::Performance, SteamRailTab::Media, SteamRailTab::Help,
    SteamRailTab::Voice,
    #[cfg(target_os = "linux")]
    SteamRailTab::Decky,
];

impl SteamRailTab {
    fn from_section(section: Section) -> Self {
        match section {
            Section::Notifications => Self::Notifications,
            Section::Friends => Self::Friends,
            Section::System => Self::Settings,
            Section::Performance => Self::Performance,
            Section::Media => Self::Media,
            #[cfg(target_os = "linux")]
            Section::Decky => Self::Decky,
        }
    }

    fn section(self) -> Option<Section> {
        match self {
            Self::Notifications => Some(Section::Notifications),
            Self::Friends => Some(Section::Friends),
            Self::Settings => Some(Section::System),
            Self::Performance => Some(Section::Performance),
            Self::Media => Some(Section::Media),
            Self::Help | Self::Voice => None,
            #[cfg(target_os = "linux")]
            Self::Decky => Some(Section::Decky),
        }
    }

    fn tab_id(self) -> Id {
        if self == Self::Voice { return qa_id("voice-rail"); }
        match self.section() {
            Some(sec) => qa_tab_id(sec),
            None => qa_help_tab_id(),
        }
    }

    #[cfg(test)]
    fn glyph(self) -> steam_skin_panels::QamRailGlyph {
        use steam_skin_panels::QamRailGlyph as Glyph;
        match self {
            Self::Notifications => Glyph::Notifications,
            Self::Friends => Glyph::Friends,
            Self::Settings => Glyph::Settings,
            Self::Performance => Glyph::Performance,
            Self::Media => Glyph::Media,
            Self::Help => Glyph::Help,
            Self::Voice => Glyph::Friends, // The live renderer uses the dedicated panel icon.
            #[cfg(target_os = "linux")]
            Self::Decky => Glyph::Decky,
        }
    }

    fn panel_icon(self) -> qam::panel_paint::QamTabIcon {
        use qam::panel_paint::QamTabIcon as Icon;
        match self {
            Self::Notifications => Icon::Notifications,
            Self::Friends => Icon::Friends,
            Self::Settings => Icon::QuickSettings,
            Self::Performance => Icon::Performance,
            Self::Media => Icon::Soundtrack,
            Self::Help => Icon::Help,
            Self::Voice => Icon::Voice,
            #[cfg(target_os = "linux")]
            Self::Decky => Icon::Plugins,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Notifications => t!("Notifications"),
            Self::Friends => t!("Friends"),
            Self::Settings => t!("Quick Settings"),
            Self::Performance => t!("Performance"),
            Self::Media => t!("Soundtracks"),
            Self::Help => t!("Help"),
            Self::Voice => t!("Voice chat"),
            #[cfg(target_os = "linux")]
            Self::Decky => t!("Decky"),
        }
    }

    /// Decky owns its own 48px compact root header (`decky.rs`) and compact plugin
    /// back bar (`decky/host.rs`), so the outer QAM shell must not paint a redundant
    /// giant bold `DECKY` heading above it.
    fn paints_outer_qam_header(self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self != Self::Decky
        }
        #[cfg(not(target_os = "linux"))]
        {
            true
        }
    }
}

fn qam_color_preset_label(preset: ColorPreset) -> &'static str {
    match preset {
        ColorPreset::Native => t!("Native|color preset"),
        ColorPreset::Srgb => t!("sRGB|color preset"),
        ColorPreset::Boosted => t!("Boosted|color preset"),
        ColorPreset::Custom => t!("Custom"),
    }
}

#[cfg(test)]
fn qam_hdr_notice(guard: super::color_pass::HdrColorGuard) -> Option<&'static str> {
    if guard.hdr_active {
        Some(t!("HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix)."))
    } else if guard.auto_hdr_active {
        Some(t!("Auto-HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix)."))
    } else {
        None
    }
}

fn perf_profile_app(playing: Option<AppId>, page: &Page) -> Option<AppId> {
    playing.or_else(|| match *page {
        Page::Game(id) | Page::GameManage(id) => Some(id),
        _ => None,
    })
}

/// The sole running shortcut owns its real profile, including the global
/// profile when it has no AppId. Do not borrow the displayed Steam detail.
fn perf_profile_app_for_playback(playing: Option<AppId>, page: &Page, playback: super::Playback) -> Option<AppId> {
    if playing.is_none() {
        if let super::Playback::Shortcut { profile, .. } = playback { return profile; }
    }
    perf_profile_app(playing, page)
}

fn qam_night_mode_supported() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { super::system::dock_profile::live_dock_session() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { false }
}

fn apply_qam_night_mode(
    rows: &DrawerRows<'_>, bp: &mut BigPicture, f: &mut Frame<'_>, current: &mut NightModeConfig,
    revision: u64, supported: bool, wake: u64, control: NightControl,
) {
    let ctx = rows.ui.ctx();
    if !rows.active || !rows.ui.is_enabled() || f.app.demo || f.app.exiting
        || !super::handoff::focused(ctx) || ctx.will_discard()
    {
        return;
    }
    if bp.settings.edit_night_control(ctx, f.actions, *current, revision, supported, wake, control) {
        *current = bp.settings.night_mode_config();
        play_sound(ctx, bp, f, Cue::Confirm);
    }
    ctx.request_repaint();
}

pub(super) use crate::bigpicture::steam_skin_switch::is_steam_skin_ctx as is_steam_skin;

fn play_qam_input_cue(ctx: &egui::Context, cue: Cue, latest: nav_sound::PlaybackPolicy) -> bool {
    // Only the current context's frame/viewport/pass stamp grants playback.
    // The latest preferences and sink state can veto, never grant.
    !ctx.will_discard() && nav_sound::play_input_cue(ctx, cue, latest.allows_playback())
}

pub(super) fn play_sound(ctx: &egui::Context, bp: &BigPicture, f: &Frame<'_>, cue: Cue) {
    if bp.chat_input_blocked || !super::handoff::focused(ctx) {
        return;
    }
    let mut latest = bp.nav_sound_policy(f.app);
    // A controller may update the shared authority before prefs catch up.
    // Release the guard before routing; poison is not an audible grant.
    let flags = f.app.shared_flags();
    latest.do_not_disturb |= flags.lock().map_or(true, |flags| flags.do_not_disturb);
    play_qam_input_cue(ctx, cue, latest);
}

fn finish_qam_popup_change(ctx: &egui::Context, bp: &BigPicture, f: &mut Frame<'_>) {
    // All notification preference writers release the shared guard first.
    f.app.refresh_popups();
    play_sound(ctx, bp, f, Cue::Confirm);
    ctx.request_repaint();
}

// Keep the same exact identity, unread and visible presence at cache rebuild,
// projection and dispatch. Hidden game-only deltas cannot promote a row.
struct QamFriendRow<'a> {
    persona: &'a model::Persona,
    presence: crate::shell::RemoteFriendPresence,
    unread: usize,
}

fn qam_friend_row(state: &client::State, id: SteamId) -> Option<QamFriendRow<'_>> {
    if state.steam_id == 0 || state.phase != client::state::Phase::LoggedIn
        || id == 0 || id == state.steam_id
        || state.friends.get(&id) != Some(&model::Relationship::Friend)
    { return None; }
    let persona = state.personas.get(&id).filter(|p| p.steam_id == id)?;
    let presence = crate::shell::remote_friend_presence(state, persona);
    let unread = friend_unread(state, id);
    (presence.online() || unread > 0).then_some(QamFriendRow { persona, presence, unread })
}

#[derive(Default)]
struct FriendRowsCache {
    lobby: lobby_invites::Picker,
    legacy_owner_epoch: Option<(SteamId, u64)>,
    owner_epoch: Option<(SteamId, u64)>,
    fingerprint: u64,
    initialized: bool,
    ids: Vec<SteamId>,
}

impl FriendRowsCache {
    fn sync(&mut self, state: &client::State) -> &[SteamId] {
        let owner_epoch = (state.steam_id, state.launch_epoch);
        let mut hasher = DefaultHasher::new();
        let mut count = 0usize;
        for &id in state.friends.keys() {
            let Some(row) = qam_friend_row(state, id) else { continue };
            count += 1;
            id.hash(&mut hasher);
            row.presence.fingerprint().hash(&mut hasher);
            row.unread.hash(&mut hasher);
        }
        count.hash(&mut hasher);
        let fp = hasher.finish();
        if !self.initialized || self.owner_epoch != Some(owner_epoch) || self.fingerprint != fp {
            self.owner_epoch = Some(owner_epoch);
            self.fingerprint = fp;
            self.initialized = true;
            self.ids.clear();
            self.ids.extend(state.friends.keys().copied().filter(|&id| qam_friend_row(state, id).is_some()));
            self.ids.sort_by_key(|&id| {
                let row = qam_friend_row(state, id).expect("same immutable eligible snapshot");
                (Reverse(row.presence.playing()), Reverse(row.unread), id)
            });
            self.ids.truncate(20);
        }
        &self.ids
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Section {
    #[default]
    System,
    Performance,
    Notifications,
    Friends,
    Media,
    #[cfg(target_os = "linux")]
    Decky,
}

impl Section {
    fn index(self) -> usize {
        match self {
            Self::System => 0,
            Self::Performance => 1,
            Self::Notifications => 2,
            Self::Friends => 3,
            Self::Media => SECTIONS.len(), // only on the Steam rail; keep legacy indices stable
            #[cfg(target_os = "linux")]
            Self::Decky => 4,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Media => t!("Soundtracks"),
            Self::System => t!("System"),
            Self::Performance => t!("Performance"),
            Self::Notifications => t!("Notifications"),
            Self::Friends => t!("Friends"),
            #[cfg(target_os = "linux")]
            Self::Decky => t!("Decky"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::System => icons::GEAR,
            Self::Performance => icons::CHART_BAR,
            Self::Notifications => icons::BELL,
            Self::Friends => icons::USERS,
            Self::Media => icons::NOTE,
            #[cfg(target_os = "linux")]
            Self::Decky => icons::PUZZLE,
        }
    }
}

#[derive(Default)]
struct SectionState {
    focus: Focus,
    scroll: Scroller,
    // Once the user scrolls away, don't pull this row back until focus moves.
    steam_manual_row: Option<Id>,
    soundtrack_presented: QamPresentedGate<QamSoundtrackPaintKey>,
}

// The renderer and the focus reveal use exactly the same complete card.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const OUTPUT_CHOICE_HEIGHT: f32 = 88.0;
const STEAM_QAM_FADE: f32 = 16.0;
const STEAM_QAM_REVEAL_MARGIN: f32 = 28.0;
const STEAM_QAM_BOTTOM_SPACE: f32 = STEAM_QAM_REVEAL_MARGIN + STEAM_QAM_FADE;

// Banner and row clipping already belong to the body painter. Keep the fade
// anchored to the full viewport, masking the visible focused row band.
fn paint_steam_qam_scroll_fades(
    painter: &egui::Painter,
    viewport: Rect,
    scroll_pos: f32,
    content_height: f32,
    scale: f32,
    bg: Color32,
    focused: Option<(Rect, Place)>,
) {
    let paint = |painter: &egui::Painter| {
        paint_vertical_scroll_fades(
            painter,
            viewport,
            scroll_pos,
            content_height,
            STEAM_QAM_FADE * scale,
            bg,
        );
    };
    let visible = viewport.intersect(painter.clip_rect());
    let Some(row) = focused
        .filter(|(_, place)| *place == Place::Page)
        .map(|(row, _)| visible.intersect(row))
        .filter(|row| row.is_positive())
    else {
        paint(painter);
        return;
    };

    // Do not move a gradient to a row edge: retain its original opacity at
    // every unmasked point, and leave the normal scrolling clip untouched.
    for clip in [
        Rect::from_min_max(visible.min, pos2(visible.right(), row.top())),
        Rect::from_min_max(pos2(visible.left(), row.bottom()), visible.max),
    ] {
        if clip.is_positive() {
            paint(&painter.with_clip_rect(clip));
        }
    }
}

// Native Decky notes are not buttons. Associate their measured end with the
// preceding action for this paint pass only, without registering a focus item.
fn steam_footer_extent(rows: &mut DrawerRows<'_>, anchor: Id) {
    if !is_steam_skin(rows.ui.ctx()) {
        return;
    }
    rows.ui.ctx().data_mut(|d| d.insert_temp(
        Id::unique("decky-visible-footer"), Some((anchor, rows.y)),
    ));
    rows.y += STEAM_QAM_FADE * rows.s;
}

fn take_steam_footer(ctx: &egui::Context) -> Option<(Id, f32)> {
    ctx.data_mut(|d| d.remove_temp::<Option<(Id, f32)>>(Id::unique("decky-visible-footer")).flatten())
}

#[derive(Clone, Debug)]
struct StickyDeckyHeader {
    header_bottom: f32,
    unpinned_top: f32,
    header_ids: Vec<Id>,
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn record_steam_sticky_header(
    ctx: &egui::Context,
    header_bottom: f32,
    unpinned_top: f32,
    header_ids: Vec<Id>,
) {
    ctx.data_mut(|d| {
        d.insert_temp(
            Id::unique("decky-sticky-header"),
            Some(StickyDeckyHeader {
                header_bottom,
                unpinned_top,
                header_ids,
            }),
        );
    });
}

fn take_steam_sticky_header(ctx: &egui::Context) -> Option<StickyDeckyHeader> {
    ctx.data_mut(|d| d.remove_temp::<Option<StickyDeckyHeader>>(Id::unique("decky-sticky-header")).flatten())
}

impl SectionState {
    fn finish_performance_view(&mut self, was_basic: bool, basic: bool) {
        // The per-game switch above this button is added/removed on the next
        // paint. A manual offset for the old face must not suppress its reveal.
        if was_basic != basic && self.focus.current == Some(qa_id("perf-advanced-view")) {
            self.steam_manual_row = None;
        }
    }

    fn reveal_pending_steam_row(&mut self, viewport: Rect, height: f32, scale: f32, row: Rect) -> bool {
        let view = viewport.height();
        if !viewport.is_finite() || !viewport.is_positive() || !height.is_finite()
            || !row.is_finite() || !row.is_positive() || row.top() < 0.0
            || row.bottom() > height || row.height() > view
        {
            return false;
        }
        self.scroll.reveal(row.top(), row.bottom(), view, STEAM_QAM_REVEAL_MARGIN * scale);
        self.scroll.clamp(height, view);
        true
    }

    fn reveal_steam_row(&mut self, viewport: Rect, content_height: f32, scale: f32, manual: bool, footer: Option<(Id, f32)>) {
        self.reveal_steam_row_with_sticky_header(viewport, content_height, scale, manual, footer, None);
    }

    fn reveal_steam_row_with_sticky_header(
        &mut self,
        viewport: Rect,
        content_height: f32,
        scale: f32,
        manual: bool,
        footer: Option<(Id, f32)>,
        sticky_header: Option<&StickyDeckyHeader>,
    ) {
        let (Some(id), Some((row, Place::Page))) = (self.focus.current, self.focus.focused()) else {
            self.steam_manual_row = None;
            return;
        };
        if manual || self.focus.by_pointer {
            self.steam_manual_row = Some(id);
            return;
        }
        if self.steam_manual_row == Some(id) && !self.focus.moved {
            return;
        }
        self.steam_manual_row = None;
        let margin = STEAM_QAM_REVEAL_MARGIN * scale;
        if let Some(sticky) = sticky_header {
            if sticky.header_ids.contains(&id) {
                let true_top = (sticky.unpinned_top - viewport.top() + self.scroll.pos).max(0.0);
                self.scroll.reveal(true_top, true_top + row.height(), viewport.height(), margin);
                self.scroll.clamp(content_height, viewport.height());
                return;
            }
            if row.top() >= sticky.unpinned_top - 0.5 {
                let inset = (sticky.header_bottom - viewport.top()).clamp(0.0, (viewport.height() - 1.0).max(0.0));
                let content_top = row.top() - viewport.top() + self.scroll.pos;
                let content_bottom = footer
                    .filter(|(anchor, _)| *anchor == id)
                    .map_or(row.bottom(), |(_, y)| y.max(row.bottom()))
                    - viewport.top()
                    + self.scroll.pos;
                let effective_view = (viewport.height() - inset).max(1.0);
                let shifted_start = (content_top - inset).max(0.0);
                let shifted_end = (content_bottom - inset).max(shifted_start);
                self.scroll.reveal(shifted_start, shifted_end, effective_view, margin);
                self.scroll.clamp(content_height, viewport.height());
                return;
            }
        }
        let top = row.top() - viewport.top() + self.scroll.pos;
        let bottom = footer.filter(|(anchor, _)| *anchor == id)
            .map_or(row.bottom(), |(_, y)| y.max(row.bottom()));
        self.scroll.reveal(top, top + bottom - row.top(), viewport.height(), margin);
        self.scroll.clamp(content_height, viewport.height());
    }
}

#[derive(Default)]
struct PendingInput {
    dir: Option<Dir>,
    dir_from_pad: bool,
    fps_navigation_boundary: bool,
    press: bool,
    block_activate: bool,
    // Back retired the preset, but its input drain and paint still belong to it.
    preset_back: bool,
    // Consume the whole input drain while a Help detail goes back.
    help_back: bool,
    perf_help_back: bool,
    perf_gpu_back: bool,
    perf_battery_back: bool,
    lobby_back: bool,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    recording_back: bool,
    // Focus-only handoff after changing tabs; never carry the A press.
    enter_decky_body: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    cancelled_output: bool,
    stick: f32,
}

impl PendingInput {
    fn suppress_body_actions(&mut self) {
        self.press = false;
        self.dir = None;
        self.dir_from_pad = false;
        self.fps_navigation_boundary = true;
        self.stick = 0.0;
        // enter_decky_body is a focus-only handoff, not a queued confirm.
    }
}

#[derive(Clone, Copy)]
struct SteamRailActivation {
    tab: SteamRailTab,
    enter_decky_body: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StopKey {
    account: u64, login: u64, app: AppId, revision: u64,
    game_instance: u64, drawer: u64, visit: u64, page: u64,
}

#[derive(Clone, Copy, Debug)]
struct StopReview {
    key: StopKey, route: GameStopReview, expires: f64, opened_frame: u64, presented: Option<u64>,
}

#[derive(Default)]
struct StopConfirmation(Option<StopReview>, Option<u64>);

impl StopConfirmation {
    fn armed(&self, key: StopKey, now: f64) -> bool {
        self.0.is_some_and(|r| r.key == key && now < r.expires)
    }
    fn observe(&mut self, key: Option<StopKey>, now: f64, frame: u64, live: impl FnOnce(StopReview) -> bool) {
        if self.0.is_some_and(|r| Some(r.key) != key || now >= r.expires || !live(r)) {
            self.0 = None;
            self.1 = Some(frame);
        }
    }
    /// No invisible row, same-frame opener, stale/new instance or a held
    /// pointer may supply a confirmation. The review label must first have
    /// had a separate, fully visible and neutral rendered frame.
    fn frame_with_route(&mut self, key: StopKey, now: f64, frame: u64, full: bool, pressed: bool,
        neutral: bool, capture: impl FnOnce() -> Option<GameStopReview>) -> Option<GameStopReview>
    {
        self.observe(Some(key), now, frame, |_| true);
        if !full {
            if self.0.take().is_some() { self.1 = Some(frame); }
            return None;
        }
        if self.1 == Some(frame) { return None; }
        if let Some(review) = &mut self.0 {
            if pressed {
                if review.presented.is_some_and(|shown| frame > shown) {
                    self.1 = Some(frame);
                    return self.0.take().map(|r| r.route);
                }
            } else if neutral && frame > review.opened_frame {
                review.presented = Some(frame);
            }
        } else if pressed && let Some(route) = capture() {
            self.0 = Some(StopReview { key, route, expires: now + STOP_CONFIRM_SECS,
                opened_frame: frame, presented: None });
        }
        None
    }

    #[cfg(test)]
    fn frame(&mut self, key: StopKey, now: f64, frame: u64, full: bool, pressed: bool, neutral: bool) -> bool {
        self.frame_with_route(key, now, frame, full, pressed, neutral, || Some(GameStopReview::Legacy)).is_some()
    }
}

#[cfg(test)]
fn test_stop_key(app: AppId) -> StopKey {
    StopKey { account: 1, login: 1, app, revision: 1, game_instance: 1, drawer: 1, visit: 1, page: 1 }
}

static NEXT_DRAWER_INSTANCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) enum QaTabReport {
    Stock(Section),
    Help,
    Voice,
}
impl std::fmt::Debug for QaTabReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stock(section) => std::fmt::Debug::fmt(section, f),
            Self::Help => f.write_str("Help"),
            Self::Voice => f.write_str("Voice"),
        }
    }
}

// A live profile choice is bound to the title's actual running lifetime.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ManagedHudSession {
    owner: SteamId,
    launch_epoch: u64,
    login: u64,
    app: AppId,
    playing_revision: u64,
    game_instance: u64,
    wake: u64,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl ManagedHudSession {
    pub(super) fn current(app: &super::SteamApp, playback: super::Playback) -> Option<Self> {
        let state = &app.state;
        let (login, game_instance) = app.qam_identity_epochs();
        let id = state.playing.filter(|&id| id != 0 && playback == super::Playback::Steam(id))?;
        if app.demo || app.exiting || app.login.cancelling || app.login.signing_in.is_some()
            || client::store::preview_root().is_some()
            || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1")
            || !state.online() || state.phase != client::state::Phase::LoggedIn
            || state.steam_id == 0 || state.launch_epoch == 0 || state.playing_revision == 0
            || login == 0 || game_instance == 0
        {
            return None;
        }
        Some(Self { owner: state.steam_id, launch_epoch: state.launch_epoch, login, app: id,
            playing_revision: state.playing_revision, game_instance, wake: current_wake_epoch() })
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(super) struct ManagedHudProfile {
    disk: perf_profile::Panel,
    scope: Option<ManagedHudSession>,
    last_edit: u64,
    selected: Option<perf_profile::HudEdit>,
    resolved: Option<(AppId, Option<crate::overlay::PerfOverlayLevel>)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ManagedHudProfile {
    pub(super) fn begin_pass(&mut self, scope: Option<ManagedHudSession>) {
        self.resolved = None;
        if self.scope != scope {
            self.scope = scope;
            // Never admit an earlier synchronous selection after retiring a view.
            self.selected = None;
        }
    }

    fn accept(&mut self, scope: ManagedHudSession, edit: perf_profile::HudEdit) {
        if self.scope == Some(scope) && edit.sequence() > self.last_edit {
            self.last_edit = edit.sequence();
            self.selected = Some(edit);
        }
    }

    fn edit_for(&self, scope: Option<ManagedHudSession>) -> Option<perf_profile::HudEdit> {
        self.scope.filter(|&bound| Some(bound) == scope).and(self.selected.clone())
    }

    // Native QAM renders in its own BigPicture/egui instance. Transfer just
    // the ephemeral preference witness, not the editor, saver state or focus.
    pub(super) fn begin_sheet(&mut self, root: &Self, editor_current: bool) {
        self.scope = if editor_current { root.scope } else { None };
        self.last_edit = root.last_edit;
        self.selected = if editor_current { root.selected.clone() } else { None };
    }

    pub(super) fn finish_sheet(&mut self, sheet: &mut Self) {
        if let Some((scope, edit)) = sheet.scope.zip(sheet.selected.take()) {
            self.accept(scope, edit);
        }
    }

    pub(super) fn level(
        &mut self, rt: &tokio::runtime::Runtime, ctx: &egui::Context, app_id: AppId,
    ) -> Option<crate::overlay::PerfOverlayLevel> {
        if let Some((_, level)) = self.resolved.filter(|(resolved_app, _)| *resolved_app == app_id) {
            return level;
        }
        let disk = self.disk.managed_game_hud_level(rt, ctx, app_id);
        let level = if let Some(edit) = self.selected.as_ref().filter(|_| self.scope.is_some_and(|s| s.app == app_id)) {
            let level = edit.level();
            if let Some(store) = edit.verified_store(app_id) {
                self.disk.install_verified_hud_store(store);
                self.selected = None;
            }
            Some(level)
        } else {
            disk
        };
        // Admission and paint use the same selection in this ROOT logic pass,
        // even if an unrelated async read completes between the two calls.
        self.resolved = Some((app_id, level));
        level
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct NativeQamWindowScope {
    owner: SteamId,
    login: u64,
    launch_epoch: u64,
    wake: u64,
    viewport: egui::ViewportId,
    game: Option<ManagedHudSession>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum NativeQamBinding {
    Stock,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Backlight(u64, super::system::Backlight),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Output(u64, super::system::Output),
    #[cfg(test)]
    Device(u64),
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq)]
struct NativeQamBookmark {
    id: Id,
    binding: NativeQamBinding,
    // Relative position within the space where this whole row is visible.
    // Never persist pixels, old render geometry, a gesture, or an edit.
    position: f32,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq)]
pub(super) struct NativeQamNavigation {
    tab: SteamRailTab,
    row: Option<(ManagedHudSession, NativeQamBookmark)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct NativeQamRecall {
    tab: SteamRailTab,
    game: ManagedHudSession,
    bookmark: NativeQamBookmark,
    staged: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum NativeQamPlacement {
    Focus(Id),
    Scroll(f32),
    Default,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NativeQamRecall {
    fn placement(&self, section: &mut SectionState, ctx: &egui::Context,
        binding: Option<&NativeQamBinding>, clip: Rect, viewport: Rect, height: f32,
    ) -> NativeQamPlacement {
        let id = self.bookmark.id;
        // Look up the logical target in this pass without changing what the
        // renderer has focused or attempting to activate it.
        let previous = section.focus.current.replace(id);
        let visible = section.focus.reader_visible_focus(ctx) == Some(id);
        let recorded = section.focus.focused();
        section.focus.current = previous;
        let Some((row, Place::Page)) = recorded else { return NativeQamPlacement::Default };
        let Some(target) = binding.and_then(|binding|
            self.bookmark.target(binding, row, clip, viewport, height, section.scroll.pos))
        else { return NativeQamPlacement::Default };
        let same_position = (target - section.scroll.pos).abs() <= 0.25;
        if visible && same_position {
            NativeQamPlacement::Focus(id)
        } else if !self.staged && !same_position {
            NativeQamPlacement::Scroll(target)
        } else {
            NativeQamPlacement::Default
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_qam_stock_row(tab: SteamRailTab, id: Id) -> bool {
    let stock: &[&str] = match tab {
        SteamRailTab::Settings => &["night-mode", "auto-scale-ui"],
        SteamRailTab::Performance => &[
            "perf-profile-overlay", "perf-profile-fps-limit", "perf-profile-fps-disabled",
            "perf-profile-tearing", "perf-profile-half-rate-shading", "perf-profile-refresh",
            "perf-profile-integer-filter", "perf-profile-scaling", "perf-profile-sharpness",
            "perf-launcher-hud",
        ],
        _ => &[],
    };
    stock.iter().any(|key| qa_id(key) == id)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn native_qam_row_binding(tab: SteamRailTab, id: Id, bp: &BigPicture) -> Option<NativeQamBinding> {
    if tab == SteamRailTab::Settings {
        let system = &bp.sys_status;
        let controls = &system.controls;
        if id == qa_id("brightness") {
            if controls.pending_light { return None; }
            let (generation, endpoint) = super::system::display_ergonomics::handheld_backlight_endpoint(system)?;
            return (generation != 0).then_some(NativeQamBinding::Backlight(generation, endpoint));
        }
        if id == qa_id("volume") {
            controls.qam_output_levels()?;
            let generation = controls.qam_output_generation();
            let endpoint = controls.qam_audio_endpoint()?;
            let output = controls.current.as_ref().filter(|output| &output.target == endpoint)?;
            return (generation != 0).then(|| NativeQamBinding::Output(generation, output.clone()));
        }
    }
    native_qam_stock_row(tab, id).then_some(NativeQamBinding::Stock)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NativeQamBookmark {
    fn capture(id: Id, binding: NativeQamBinding, row: Rect, clip: Rect) -> Option<Self> {
        if !row.is_finite() || !row.is_positive() || !clip.is_finite() || !clip.contains_rect(row) {
            return None;
        }
        let free = clip.height() - row.height();
        let position = if free > 0.0 {
            ((row.top() - clip.top()) / free).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some(Self { id, binding, position })
    }

    fn target(&self, binding: &NativeQamBinding, row: Rect, clip: Rect, view: Rect,
        height: f32, scroll: f32) -> Option<f32>
    {
        if binding != &self.binding || !row.is_finite() || !row.is_positive()
            || !clip.is_finite() || !clip.is_positive() || !view.is_finite() || !view.contains_rect(clip)
            || !height.is_finite() || height <= 0.0 || !scroll.is_finite() || scroll < 0.0
            || !self.position.is_finite() || !(0.0..=1.0).contains(&self.position)
            || row.left() < clip.left() || row.right() > clip.right()
        {
            return None;
        }
        let free = clip.height() - row.height();
        if free < 0.0 { return None; }
        let row_top = row.top() - clip.top() + scroll;
        let min = (row.bottom() - clip.bottom() + scroll).max(0.0);
        let max = row_top.min((height - view.height()).max(0.0));
        (min <= max).then(|| (row_top - self.position * free).clamp(min, max))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NativeQamWindowScope {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn current(ctx: &egui::Context, app: &super::SteamApp, active: bool) -> Option<Self> {
        let (login, _) = app.qam_identity_epochs();
        let state = &app.state;
        (active && !app.demo && !app.exiting && !app.login.cancelling && app.login.signing_in.is_none()
            && state.phase == client::state::Phase::LoggedIn && state.steam_id != 0
            && state.launch_epoch != 0 && login != 0)
            .then_some(Self { owner: state.steam_id, login, launch_epoch: state.launch_epoch,
                wake: current_wake_epoch(), viewport: ctx.viewport_id(),
                game: ManagedHudSession::current(app, app.bigpicture.playback) })
    }

    fn key(ctx: &egui::Context) -> Id {
        Id::new("aurora.native-qam.navigation").with(ctx.viewport_id())
    }

    pub(super) fn retire(ctx: &egui::Context, current: Option<Self>) {
        // The closed-drawer path compares only the copyable scope. It does
        // not clone the last row or ask a provider about the device.
        let key = Self::key(ctx);
        ctx.data_mut(|data| {
            let scope = key.with("scope");
            if data.get_temp::<Self>(scope).is_some_and(|last| Some(last) != current) {
                data.remove::<Self>(scope);
                data.remove::<NativeQamNavigation>(key);
            }
        });
    }

    pub(super) fn recall(ctx: &egui::Context, current: Option<Self>) -> Option<NativeQamNavigation> {
        // ROOT owns this in-memory hint. It cannot transfer to the warm
        // native drawer context or to another root window.
        Self::retire(ctx, current);
        ctx.data(|data| data.get_temp::<NativeQamNavigation>(Self::key(ctx)))
    }

    pub(super) fn remember(self, ctx: &egui::Context, mut nav: NativeQamNavigation) {
        nav.row = nav.row.filter(|(game, _)| self.game == Some(*game));
        let key = Self::key(ctx);
        ctx.data_mut(|data| {
            data.insert_temp(key.with("scope"), self);
            data.insert_temp(key, nav);
        });
    }
}

#[test]
fn w38_managed_hud_close_keeps_off_or_on_only_for_the_current_launch() {
    use client::perf_profile::OverlayLevel;

    let old = ManagedHudSession {
        owner: 7, launch_epoch: 9, login: 2, app: 42, playing_revision: 5,
        game_instance: 11, wake: 0,
    };
    let mut root = ManagedHudProfile::default();
    root.begin_pass(Some(old));
    let mut sheet = ManagedHudProfile::default();
    sheet.begin_sheet(&root, true);
    let on = perf_profile::fixture_hud_choice(OverlayLevel::Detailed);
    sheet.accept(old, on.clone());
    root.finish_sheet(&mut sheet);
    root.begin_pass(Some(old)); // Drawer has gone; matching game still owns the choice.
    assert!(root.edit_for(Some(old)).unwrap().level().is_visible());
    let off = perf_profile::fixture_hud_choice(OverlayLevel::Off);
    root.accept(old, off);
    root.accept(old, on.clone()); // An earlier edit/receipt may not resurrect the HUD.
    assert!(!root.edit_for(Some(old)).unwrap().level().is_visible());
    root.begin_pass(None);
    root.begin_pass(Some(old));
    root.accept(old, on.clone());
    assert!(root.edit_for(Some(old)).is_none()); // Retire/rebind never restores an old request.
    sheet.begin_sheet(&root, false);
    assert!(sheet.edit_for(Some(old)).is_none()); // Retired source.
    for invalid in [
        None,
        Some(ManagedHudSession { owner: 8, ..old }),
        Some(ManagedHudSession { login: 3, ..old }),
        Some(ManagedHudSession { app: 43, ..old }),
        Some(ManagedHudSession { playing_revision: 6, game_instance: 12, ..old }),
        Some(ManagedHudSession { wake: 1, ..old }),
    ] {
        root.begin_pass(Some(old));
        root.accept(old, perf_profile::fixture_hud_choice(OverlayLevel::Detailed));
        root.begin_pass(invalid);
        root.accept(old, on.clone());
        assert!(root.edit_for(Some(old)).is_none());
    }
}

#[test]
fn w38_native_qam_remembers_only_the_rail_tab_in_the_current_root_window() {
    let root = egui::Context::default();
    let other_window = egui::Context::default();
    let scope = NativeQamWindowScope {
        owner: 7, login: 3, launch_epoch: 8, wake: 1, viewport: egui::ViewportId::ROOT, game: None,
    };
    scope.remember(&root, NativeQamNavigation { tab: SteamRailTab::Help, row: None });
    assert_eq!(NativeQamWindowScope::recall(&root, Some(scope)).map(|nav| nav.tab), Some(SteamRailTab::Help));
    assert_eq!(NativeQamWindowScope::recall(&other_window, Some(scope)), None);
    let mut fresh = QuickAccess::new(1.0, Section::System);
    fresh.steam_mode = true;
    fresh.restore_native_tab(SteamRailTab::Help);
    assert_eq!(fresh.active_steam_tab(), SteamRailTab::Help);
    assert!(fresh.pending_sound.is_none());
    assert_eq!(fresh.help_state.scroll.pos, 0.0);
    assert_eq!(NativeQamWindowScope::recall(&root, Some(NativeQamWindowScope { login: 4, ..scope })), None);
    assert_eq!(NativeQamWindowScope::recall(&root, Some(scope)), None);
}

#[cfg(test)]
fn w52_qam_recall_game() -> ManagedHudSession {
    ManagedHudSession { owner: 7, launch_epoch: 8, login: 3, app: 42,
        playing_revision: 4, game_instance: 5, wake: 1 }
}

#[test]
fn w52_native_qam_recall_is_ephemeral_and_retires_on_scope_change() {
    let root = egui::Context::default();
    let other = egui::Context::default();
    let game = w52_qam_recall_game();
    let scope = NativeQamWindowScope {
        owner: game.owner, login: game.login, launch_epoch: game.launch_epoch, wake: game.wake,
        viewport: egui::ViewportId::ROOT, game: Some(game),
    };
    let nav = NativeQamNavigation { tab: SteamRailTab::Settings,
        row: Some((game, NativeQamBookmark { id: qa_id("volume"),
            binding: NativeQamBinding::Device(71), position: 0.4 })) };
    for stale in [
        NativeQamWindowScope { owner: 9, ..scope },
        NativeQamWindowScope { login: 9, ..scope },
        NativeQamWindowScope { launch_epoch: 9, ..scope },
        NativeQamWindowScope { wake: 9, ..scope },
        NativeQamWindowScope { viewport: egui::ViewportId::from_hash_of("other"), ..scope },
        NativeQamWindowScope { game: None, ..scope },
        NativeQamWindowScope { game: Some(ManagedHudSession { app: 43, ..game }), ..scope },
        NativeQamWindowScope { game: Some(ManagedHudSession { playing_revision: 9, ..game }), ..scope },
        NativeQamWindowScope { game: Some(ManagedHudSession { game_instance: 9, ..game }), ..scope },
    ] {
        scope.remember(&root, nav.clone());
        assert_eq!(NativeQamWindowScope::recall(&root, Some(scope)), Some(nav.clone()));
        assert_eq!(NativeQamWindowScope::recall(&other, Some(scope)), None);
        NativeQamWindowScope::retire(&root, Some(stale));
        assert_eq!(NativeQamWindowScope::recall(&root, Some(scope)), None);
    }
    NativeQamWindowScope { game: None, ..scope }.remember(&root, nav);
    assert!(NativeQamWindowScope::recall(&root, Some(NativeQamWindowScope { game: None, ..scope }))
        .unwrap().row.is_none());
}

#[test]
fn w52_native_qam_recall_places_only_live_registered_rows_at_100_to_150_percent() {
    let id = qa_id("perf-profile-overlay");
    let other = qa_id("perf-profile-reset");
    let tab = SteamRailTab::Performance;
    assert!(native_qam_stock_row(tab, id));
    for excluded in [other, qa_id("perf-profile-per-game"), qa_id("perf-manual-gpu-takeover"),
        qa_id("perf-battery"), qa_id("perf-diagnostics"), qa_id("system-output")]
    {
        assert!(!native_qam_stock_row(tab, excluded));
    }
    assert!(!native_qam_stock_row(SteamRailTab::Settings, id));
    for scale in [1.0, 1.1, 1.25, 1.4, 1.5] {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(pos2(0.0, 20.0), vec2(200.0 * scale, 180.0 * scale));
        let height = 700.0 * scale;
        let rect = Rect::from_min_size(pos2(10.0, view.top() + 360.0 * scale),
            vec2(100.0 * scale, 30.0 * scale));
        let device = NativeQamBinding::Device(7);
        let wrong_device = NativeQamBinding::Device(8);
        let old = rect.translate(vec2(0.0, -300.0 * scale));
        let bookmark = NativeQamBookmark::capture(id, device.clone(), old, view).unwrap();
        let mut recall = NativeQamRecall { tab, game: w52_qam_recall_game(), bookmark, staged: false };
        let mut section = SectionState::default();
        for (registered, duplicate, binding, want_focus) in [
            (true, false, Some(&device), false),
            (true, false, Some(&device), true),
            (true, false, Some(&wrong_device), false),
            (true, true, Some(&device), false),
            (false, false, Some(&device), false),
        ] {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 800.0))),
                ..Default::default()
            }, |ui| {
                section.focus.begin_drawer(ui, None, false, |_| false, false);
                section.focus.retire_drawer_pointer_for_repaint();
                let row = rect.translate(vec2(0.0, -section.scroll.pos));
                if registered {
                    let hit = section.focus.item(ui, id, row, view, Place::Page);
                    assert!(!hit.activated && hit.response.is_none());
                }
                if duplicate {
                    section.focus.item(ui, id, row, view, Place::Page);
                }
                let original = section.focus.current;
                let placement = recall.placement(&mut section, ui.ctx(), binding, view, view, height);
                assert_eq!(section.focus.current, original, "probe does not publish focus");
                if !recall.staged {
                    let NativeQamPlacement::Scroll(target) = placement else { panic!("requires current geometry") };
                    assert!((target - 300.0 * scale).abs() <= 0.25);
                    section.scroll.pos = target;
                    section.scroll.target = target;
                    recall.staged = true;
                } else if want_focus {
                    assert_eq!(placement, NativeQamPlacement::Focus(id));
                } else {
                    assert_eq!(placement, NativeQamPlacement::Default);
                }
            });
            output.textures_delta.clear(); // Layout/input fixture has no texture renderer.
        }
        let too_short = Rect::from_min_size(view.min, vec2(view.width(), 8.0));
        assert_eq!(recall.bookmark.target(&device, old, too_short, view, height, 0.0), None);
    }
}

#[test]
fn w52_native_qam_recall_toggle_reversal_retires_pending_confirm_and_old_release() {
    let mut drawer = QuickAccess::new(1.0, Section::System);
    drawer.steam_mode = true;
    assert!(drawer.native_recall.is_none() && drawer.pending_sound.is_none());
    let game = w52_qam_recall_game();
    let nav = NativeQamNavigation { tab: SteamRailTab::Performance,
        row: Some((game, NativeQamBookmark { id: qa_id("perf-profile-overlay"),
            binding: NativeQamBinding::Stock, position: 0.4 })) };
    for step in 0..3 {
        let t = 2.0 + f64::from(step);
        let previous = drawer.instance;
        drawer.sections[Section::System.index()].scroll.pos = 99.0;
        drawer.close(t);
        drawer.reopening_input = false; // a neutral paint has already settled
        assert!(drawer.reverse_native_close(t + 0.05, Some(nav.clone())));
        assert_ne!(drawer.instance, previous);
        assert_eq!(drawer.active_steam_tab(), SteamRailTab::Performance);
        assert_eq!(drawer.sections[Section::System.index()].scroll.pos, 0.0);
        assert!(matches!(drawer.pending_sound, Some(Cue::Confirm)));
        drawer.input(&[(Press::A, false), (Press::Move(Dir::Down), false)], t + 0.06);
        assert!(!drawer.pending.press && drawer.pending.dir.is_none());
        let ctx = egui::Context::default();
        let p = pos2(30.0, 30.0);
        for pressed in [true, false] {
            let mut out = ctx.run_ui(egui::RawInput {
                events: vec![egui::Event::PointerButton { pos: p,
                    button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::default() }],
                ..Default::default()
            }, |ui| {
                assert!(drawer.fence_reopen_paint(ui.ctx()));
                let mut focus = Focus::default();
                focus.begin_drawer(ui, None, false, |_| false, false);
                focus.suppress_drawer_pointer();
                let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(80.0, 80.0));
                let hit = focus.item(ui, qa_id("perf-profile-overlay"), rect, rect, Place::Page);
                assert!(!hit.activated && hit.response.is_none());
            });
            out.textures_delta.clear();
        }
        assert!(drawer.reopening_input);
        assert!(!drawer.pending.press);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct QamPresetFrameScope {
    owner: SteamId,
    launch_epoch: u64,
    playing: Option<AppId>,
    revision: u64,
    page_epoch: u64,
    wake_epoch: u64,
    viewport: egui::ViewportId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct QamPresetParent {
    scope: QamPresetFrameScope,
    visit: u64,
    generation: u64,
    row: Id,
    scroll: [u32;2],
}

type QamBatteryVisit = (QamPresetFrameScope, u64, (u64, u64));

struct QamBatteryDetails {
    scope: QamBatteryVisit,
    source: perf_status::FullBatterySource,
    focus: Focus,
    presented: bool,
    confirm: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QamInputScope {
    preset: QamPresetFrameScope,
    login: u64,
    game_instance: u64,
    logged_in: bool,
    drawer: u64,
    visit: u64,
    native_drawer: bool,
    steam_skin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct QamSoundtrackScope {
    owner: SteamId,
    login: u64,
    drawer: u64,
    visit: u64,
    page: u64,
    wake: u64,
    viewport: egui::ViewportId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QamSoundtrackWitness {
    app_id: AppId,
    generation: u64,
    paused: bool,
    can_previous: bool,
    can_next: bool,
}

impl QamSoundtrackWitness {
    fn from_snapshot(state: &super::soundtrack::Snapshot) -> Self {
        Self {
            app_id: state.app_id,
            generation: state.generation,
            paused: state.paused,
            can_previous: state.can_previous,
            can_next: state.can_next,
        }
    }

    fn controls(self) -> [(qam::activity::SoundtrackAction, bool); 3] {
        qam::activity::soundtrack_controls(self.paused, self.can_previous, self.can_next)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct QamSoundtrackCatalogKey {
    turn: u64,
    label: Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct QamSoundtrackBookmark {
    app: AppId,
    generation: u64,
    catalog: QamSoundtrackCatalogKey,
}

impl QamSoundtrackBookmark {
    fn detail_id(self, scope: QamSoundtrackScope) -> Id {
        Id::unique(("bp-qa", "soundtrack-detail", scope, self))
    }
}

#[derive(PartialEq, Eq)]
struct QamSoundtrackMetadata<'a> {
    album: &'a str,
    bookmark: QamSoundtrackBookmark,
}

fn qam_soundtrack_metadata<'a>(
    state: &'a client::State,
    snapshot: &super::soundtrack::Snapshot,
) -> Option<QamSoundtrackMetadata<'a>> {
    // The caller must already hold an exact current transport snapshot.
    // Metadata comes only from that AppID's licensed, accepted in-memory catalog.
    let id = snapshot.app_id;
    if snapshot.generation == 0 || snapshot.title.trim().is_empty()
        || !state.has_current_catalog_license(id)
    {
        return None;
    }
    let turn = state.current_catalog_license.as_ref()?.turn;
    let row = state.apps.as_ref()?.get(&id)?;
    let album = row.name.trim();
    if turn == 0 || row.app_id != id || !local::is_music_kind(&row.kind)
        || album.is_empty() || album.len() > 4096 || album.chars().any(char::is_control)
    {
        return None;
    }
    Some(QamSoundtrackMetadata { album, bookmark: QamSoundtrackBookmark {
        app: id, generation: snapshot.generation,
        catalog: QamSoundtrackCatalogKey { turn, label: Id::new((album, &snapshot.title)) },
    } })
}

#[derive(Clone, Copy, PartialEq)]
struct QamSoundtrackPaintKey {
    scope: QamSoundtrackScope,
    shown: QamSoundtrackWitness,
    card: Rect,
    clip: Rect,
    paint_metrics: (u32, u32),
    detail: Option<QamSoundtrackBookmark>,
}

impl QamSoundtrackPaintKey {
    fn identity(self) -> Id {
        Id::unique((
            "bp-qa", "soundtrack-live", self.scope, self.shown.app_id, self.shown.generation,
        ))
    }

    fn detail_id(self) -> Option<Id> {
        self.detail.map(|detail| detail.detail_id(self.scope))
    }

    fn has_action_focus(self, id: Id) -> bool {
        let identity = self.identity();
        self.detail_id() == Some(id) || self.shown.controls().into_iter().any(|(action, available)| {
            available && identity.with(action) == id
        })
    }
}

fn qam_soundtrack_lost_focus(
    focused: Option<Id>,
    old: Option<QamSoundtrackPaintKey>,
    new: Option<QamSoundtrackPaintKey>,
) -> bool {
    focused.is_some_and(|id| {
        old.is_some_and(|key| key.has_action_focus(id))
            && !new.is_some_and(|key| key.has_action_focus(id))
    })
}

fn retire_qam_soundtrack_focus(
    rows: &mut DrawerRows<'_>,
    old: Option<QamSoundtrackPaintKey>,
    new: Option<QamSoundtrackPaintKey>,
) {
    let browse = qa_id("browse-soundtracks");
    if !qam_soundtrack_lost_focus(rows.focus.current, old, new)
        || !rows.active || !rows.ui.is_enabled() || !rows.ui.is_visible()
        || rows.ui.ctx().will_discard()
    {
        return;
    }
    // An activation on the retired card is not an activation of Browse or
    // any similar-looking replacement action.
    rows.focus.take_press();
    rows.focus.retire_drawer_pointer_for_repaint();
    rows.focus.redirect_direction(browse);
}

fn qam_soundtrack_command(
    shown: QamSoundtrackWitness,
    current: QamSoundtrackWitness,
    action: qam::activity::SoundtrackAction,
) -> Option<super::soundtrack::Transport> {
    use qam::activity::SoundtrackAction as A;
    use super::soundtrack::Transport as Command;
    if shown != current || !shown.controls().contains(&(action, true)) {
        return None;
    }
    Some(match action {
        A::Previous => Command::Previous,
        A::Pause => Command::Pause,
        A::Resume => Command::Resume,
        A::Next => Command::Next,
    })
}

fn draw_qam_soundtrack(
    rows: &mut DrawerRows<'_>,
    app: &crate::app::SteamApp,
    gate: &mut QamPresentedGate<QamSoundtrackPaintKey>,
    scope: Option<QamSoundtrackScope>,
    admit_input: bool,
    detail_admit: bool,
    input_neutral: bool,
) -> Option<QamSoundtrackBookmark> {
    use qam::activity::SoundtrackCardIntent as Intent;
    let ctx = rows.ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let Some(scope) = scope else {
        if admit_input { retire_qam_soundtrack_focus(rows, gate.scope, None); }
        gate.observe(None, frame);
        return None;
    };
    // Observe only the native worker's published readback; no I/O or media request.
    if cfg!(target_os = "linux") {
        ctx.request_repaint_after(Duration::from_millis(250));
    }
    let Some(snapshot) = super::soundtrack::snapshot(app) else {
        if admit_input { retire_qam_soundtrack_focus(rows, gate.scope, None); }
        gate.observe(None, frame);
        return None;
    };
    let shown = QamSoundtrackWitness::from_snapshot(&snapshot);
    let metadata = qam_soundtrack_metadata(&app.state, &snapshot);
    let detail = metadata.as_ref().map(|m| m.bookmark);
    let card = rows.next_rect(if detail.is_some() { 138.0 } else { 90.0 });
    let Some(layout) = qam::panel_paint::SoundtrackCardLayout::new(card, rows.s, detail.is_some()) else {
        if admit_input { retire_qam_soundtrack_focus(rows, gate.scope, None); }
        gate.observe(None, frame);
        return None;
    };
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    let transport_full = layout.controls.into_iter().all(|rect|
        qam::rail::complete_activity_row(rect, clip).is_some());
    let detail_full = detail.is_some() && qam::rail::complete_activity_row(layout.title, clip).is_some();
    let visible = admit_input && (transport_full || detail_full) && rows.active && rows.ui.is_enabled()
        && rows.ui.is_visible() && !ctx.will_discard();
    let key = QamSoundtrackPaintKey {
        scope, shown, card, clip, detail,
        paint_metrics: (rows.s.to_bits(), ctx.pixels_per_point().to_bits()),
    };
    if admit_input { retire_qam_soundtrack_focus(rows, gate.scope, Some(key)); }
    let armed = gate.observe(visible.then_some(key), frame);
    let (intent, pressed) = qam::activity::soundtrack_card(
        rows, card, layout, &snapshot.title, metadata.as_ref().map(|m| m.album),
        key.identity(), key.detail_id(), shown.controls(),
        armed && detail_full && detail_admit, armed && transport_full,
    );
    if let Some(intent) = intent {
        gate.spend(frame);
        ctx.request_repaint();
        let current = super::soundtrack::snapshot(app)?;
        match intent {
            Intent::Details => {
                // Re-read the whole originally presented track and exact catalog row.
                // The visible caption and hover text are not identity or authority.
                (current == snapshot && metadata == qam_soundtrack_metadata(&app.state, &current))
                    .then_some(detail).flatten()
            }
            Intent::Transport(action) => {
                if let Some(command) = qam_soundtrack_command(shown, QamSoundtrackWitness::from_snapshot(&current), action) {
                    let _accepted = super::soundtrack::transport(app, shown.generation, command);
                }
                None
            }
        }
    } else {
        let pointer_neutral = rows.ui.input(|i| {
            !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released()
        });
        if gate.presented(frame, visible, pointer_neutral && input_neutral && !pressed) {
            ctx.request_repaint();
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QamSoundtrackForeground {
    owner: SteamId,
    login: u64,
    launch: u64,
    game_instance: u64,
    game: Option<AppId>,
    game_revision: u64,
    playback: super::Playback,
    wake: u64,
    viewport: egui::ViewportId,
    configure: Option<u64>,
}

impl QamSoundtrackForeground {
    fn current(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context) -> Option<Self> {
        let state = &app.state;
        let (login, game_instance) = app.qam_identity_epochs();
        let configure = super::qam_visible_configure_generation(ctx, bp.in_game());
        if !bp.active || !bp.is_steam_skin() || bp.chat_input_blocked || bp.recording_drawer_blocked()
            || !native_qam_uncovered(bp, ctx) || !super::handoff::focused(ctx) || ctx.will_discard()
            || ctx.current_pass_index() != 0 || bp.quick_access.is_some()
            || bp.library_filter_drawer.is_some() || bp.chat_emoticon_picker
            || app.demo || app.exiting || app.login.cancelling || app.login.signing_in.is_some()
            || state.phase != client::state::Phase::LoggedIn || state.steam_id == 0 || login == 0
            || state.launch_epoch == 0 || state.launching.is_some()
            || (state.playing.is_some() && (state.playing_revision == 0 || game_instance == 0))
            || (bp.in_game() && configure.is_none())
        {
            return None;
        }
        Some(Self {
            owner: state.steam_id, login, launch: state.launch_epoch, game_instance,
            game: state.playing, game_revision: state.playing_revision, playback: bp.playback,
            wake: current_wake_epoch(), viewport: ctx.viewport_id(), configure,
        })
    }
}

pub(super) struct QamSoundtrackReturn {
    origin: Page,
    depth: usize,
    opened: u64,
    surface: super::PictureSurface,
    foreground: QamSoundtrackForeground,
    bookmark: QamSoundtrackBookmark,
    scroll: f32,
}

impl QamSoundtrackReturn {
    fn exact_visit(&self, page: &Page, depth: usize, opened: u64) -> bool {
        page == &Page::Game(self.bookmark.app) && depth == self.depth + 1 && opened == self.opened
    }
}

fn open_qam_soundtrack_detail(
    bp: &mut BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context,
    bookmark: QamSoundtrackBookmark, scroll: f32, now: f64,
) -> bool {
    use super::focus_arbitrator::{FocusEvent, ForegroundLayer};
    let Some(foreground) = QamSoundtrackForeground::current(bp, app, ctx) else { return false; };
    if bp.focus_arbitrator.active_layer() != ForegroundLayer::RightQam {
        return false;
    }
    let same = super::soundtrack::snapshot(app).as_ref()
        .and_then(|snapshot| qam_soundtrack_metadata(&app.state, snapshot))
        .map(|m| m.bookmark);
    if same != Some(bookmark) {
        return false;
    }
    let origin = bp.page();
    let page = Page::Game(bookmark.app);
    if page == origin {
        return false;
    }
    let depth = bp.stack.len();
    let surface = bp.surface;
    bp.open(page.clone(), now);
    if bp.stack.len() != depth + 1 || bp.page() != page {
        // Existing page admission (including draft handling) declined navigation.
        return false;
    }
    bp.qam_soundtrack_return = Some(QamSoundtrackReturn {
        origin, depth, opened: bp.page_focus_epoch, surface, foreground, bookmark, scroll,
    });
    if bp.focus_arbitrator.active_layer() == ForegroundLayer::RightQam {
        bp.apply_focus_event(FocusEvent::CloseTopOverlay);
    }
    bp.queued.clear();
    bp.handoff_tap = None;
    bp.osk.cancel_confirm();
    ctx.request_repaint();
    true
}

fn qam_soundtrack_return_focus(
    scope: QamSoundtrackScope, origin: QamSoundtrackBookmark, current: Option<QamSoundtrackBookmark>,
) -> Id {
    if current == Some(origin) { origin.detail_id(scope) } else { qa_id("browse-soundtracks") }
}

/// Called only from the existing physical Back handler after higher-priority
/// owners had their turn. Ordinary Back remains authoritative on stale identity.
pub(super) fn return_from_qam_soundtrack_detail(
    bp: &mut BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context, now: f64,
) -> bool {
    use super::focus_arbitrator::{FocusEvent, ForegroundLayer};
    let Some(saved) = bp.qam_soundtrack_return.take() else { return false; };
    if !saved.exact_visit(&bp.page(), bp.stack.len(), bp.page_focus_epoch)
        || QamSoundtrackForeground::current(bp, app, ctx) != Some(saved.foreground)
        || !matches!(bp.focus_arbitrator.active_layer(),
            ForegroundLayer::LauncherBase | ForegroundLayer::InGameOverlay { .. }
                | ForegroundLayer::InGameActive { .. })
        || bp.focus_arbitrator.active_layer().game_app_id().is_some_and(|id|
            saved.foreground.game != Some(id) && saved.foreground.playback.profile() != Some(id))
        || ctx.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released())
    {
        return false;
    }
    let current = super::soundtrack::snapshot(app).as_ref()
        .and_then(|snapshot| qam_soundtrack_metadata(&app.state, snapshot))
        .map(|m| m.bookmark);
    bp.back(now);
    if bp.stack.len() != saved.depth || bp.page() != saved.origin {
        // The ordinary Back already received this edge. Do not retry it.
        return true;
    }
    bp.surface = saved.surface;
    bp.queued.clear();
    bp.handoff_tap = None;
    let mut drawer = QuickAccess::new(now, Section::Media);
    drawer.reopening_input = true;
    drawer.pending = PendingInput { block_activate: true, ..Default::default() };
    drawer.body_input_gate.selected(drawer.active_steam_tab());
    let scope = QamSoundtrackScope {
        owner: saved.foreground.owner, login: saved.foreground.login, drawer: drawer.instance,
        visit: drawer.visit, page: bp.page_focus_epoch, wake: saved.foreground.wake,
        viewport: saved.foreground.viewport,
    };
    let section = &mut drawer.sections[Section::Media.index()];
    section.focus.redirect_direction(qam_soundtrack_return_focus(scope, saved.bookmark, current));
    if current == Some(saved.bookmark) && saved.scroll.is_finite() && saved.scroll >= 0.0 {
        section.scroll.pos = saved.scroll;
        section.scroll.target = saved.scroll;
    }
    bp.quick_access = Some(drawer);
    bp.apply_focus_event(FocusEvent::OpenRightQam);
    ctx.request_repaint();
    true
}

#[cfg(test)]
fn w52_qam_soundtrack_catalog_fixture() -> client::State {
    use client::Event;
    let mut s = client::State::default();
    s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    s.apply(&Event::Link(client::Link::Online));
    s.apply(&Event::LaunchEpoch { owner: 7, epoch: 1 });
    s.apply(&Event::Apps(vec![
        model::OwnedApp { app_id: 10, name: "Álbum de prueba".into(), kind: "music".into(), ..Default::default() },
        model::OwnedApp { app_id: 11, name: "Álbum de prueba".into(), kind: "music".into(), ..Default::default() },
        model::OwnedApp { app_id: 12, name: "Do not borrow this title".into(), kind: "game".into(), ..Default::default() },
    ]));
    s.apply(&Event::CurrentCatalogLicense(client::CurrentCatalogLicense { owner: 7, epoch: 1, turn: 1, apps: None }));
    s.apply(&Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
        owner: 7, epoch: 1, turn: 1,
        apps: Some(std::sync::Arc::new([10_u32, 11, 12].into_iter().collect())),
    }));
    s
}

#[test]
fn w52_qam_soundtrack_detail_authorizes_only_exact_catalog_app_and_track() {
    let mut state = w52_qam_soundtrack_catalog_fixture();
    let shown = super::soundtrack::Snapshot {
        app_id: 10, title: "曲目 №1".into(), paused: false, generation: 9,
        can_previous: true, can_next: true,
    };
    let a = qam_soundtrack_metadata(&state, &shown).unwrap();
    assert_eq!(a.album, "Álbum de prueba");
    assert_eq!(a.bookmark.app, 10);
    let other = super::soundtrack::Snapshot { app_id: 11, ..shown.clone() };
    let b = qam_soundtrack_metadata(&state, &other).unwrap();
    assert_eq!(a.album, b.album);
    assert_ne!(a.bookmark, b.bookmark);
    assert!(qam_soundtrack_metadata(&state, &super::soundtrack::Snapshot { app_id: 12, ..shown.clone() }).is_none());
    assert!(qam_soundtrack_metadata(&state, &super::soundtrack::Snapshot { app_id: 99, ..shown.clone() }).is_none());
    assert!(qam_soundtrack_metadata(&state, &super::soundtrack::Snapshot { generation: 0, ..shown.clone() }).is_none());
    let pause = super::soundtrack::Snapshot { paused: true, ..shown.clone() };
    assert_eq!(qam_soundtrack_metadata(&state, &pause).unwrap().bookmark, a.bookmark);
    let skip = super::soundtrack::Snapshot { generation: 10, ..shown.clone() };
    assert_ne!(qam_soundtrack_metadata(&state, &skip).unwrap().bookmark, a.bookmark);
    state.apply(&client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
        owner: 7, epoch: 1, turn: 2, apps: None,
    }));
    assert!(qam_soundtrack_metadata(&state, &shown).is_none());
    state.apply(&client::Event::Link(client::Link::Offline));
    assert!(qam_soundtrack_metadata(&state, &shown).is_none());
}

#[test]
fn w52_qam_soundtrack_detail_back_is_exact_and_falls_to_browse_on_stale_readback() {
    let mut bp = BigPicture::default();
    let scope = QamSoundtrackScope {
        owner: 7, login: 6, drawer: 5, visit: 1, page: 42, wake: 3, viewport: egui::ViewportId::ROOT,
    };
    let mark = QamSoundtrackBookmark {
        app: 10, generation: 11, catalog: QamSoundtrackCatalogKey { turn: 12, label: Id::new("synthetic") },
    };
    let current = QamSoundtrackForeground {
        owner: 7, login: 6, launch: 5, game_instance: 4, game: None, game_revision: 0,
        playback: super::Playback::Idle, wake: 3, viewport: scope.viewport, configure: None,
    };
    let saved = QamSoundtrackReturn {
        origin: Page::Tab(Tab::Home), depth: 0, opened: 41, surface: super::PictureSurface::Launcher,
        foreground: current, bookmark: mark, scroll: 20.0,
    };
    assert!(saved.exact_visit(&Page::Game(10), 1, 41));
    assert!(!saved.exact_visit(&Page::Game(11), 1, 41));
    assert!(!saved.exact_visit(&Page::Game(10), 2, 41));
    assert!(!saved.exact_visit(&Page::Game(10), 1, 42));
    assert_ne!(saved.foreground, QamSoundtrackForeground { login: 8, ..current });
    assert_ne!(saved.foreground, QamSoundtrackForeground { wake: 4, ..current });
    assert_ne!(saved.foreground, QamSoundtrackForeground { configure: Some(4), ..current });
    assert_eq!(qam_soundtrack_return_focus(scope, mark, Some(mark)), mark.detail_id(scope));
    for retired in [None, Some(QamSoundtrackBookmark { generation: 13, ..mark }),
        Some(QamSoundtrackBookmark { app: 11, ..mark }),
        Some(QamSoundtrackBookmark { catalog: QamSoundtrackCatalogKey { turn: 13, ..mark.catalog }, ..mark })]
    {
        assert_eq!(qam_soundtrack_return_focus(scope, mark, retired), qa_id("browse-soundtracks"));
    }
    // Even an ordinary unrelated stack arrival retires this exact ticket.
    bp.qam_soundtrack_return = Some(saved);
    bp.open(Page::Game(11), 2.0);
    assert!(bp.qam_soundtrack_return.is_none());
}

#[test]
fn w52_qam_soundtrack_only_retires_focus_from_the_obsolete_card_action() {
    use qam::activity::SoundtrackAction as A;
    let scope = QamSoundtrackScope {
        owner: 9, login: 1, drawer: 6, visit: 2, page: 3, wake: 4, viewport: egui::ViewportId::ROOT,
    };
    let shown = QamSoundtrackWitness {
        app_id: 1, generation: 7, paused: false, can_previous: false, can_next: true,
    };
    let key = QamSoundtrackPaintKey {
        scope, shown, card: Rect::from_min_size(pos2(10.0, 20.0), vec2(260.0, 90.0)),
        clip: Rect::EVERYTHING, paint_metrics: (0, 0), detail: None,
    };
    let focused = Some(key.identity().with(A::Pause));
    let reflow = QamSoundtrackPaintKey { card: key.card.translate(vec2(10.0, 0.0)), ..key };
    assert!(!qam_soundtrack_lost_focus(focused, Some(key), Some(reflow)));
    assert!(qam_soundtrack_lost_focus(focused, Some(key), None));
    let replacement = QamSoundtrackPaintKey {
        shown: QamSoundtrackWitness { generation: 8, ..shown }, ..key
    };
    assert!(qam_soundtrack_lost_focus(focused, Some(key), Some(replacement)));
    let paused = QamSoundtrackPaintKey {
        shown: QamSoundtrackWitness { paused: true, ..shown }, ..key
    };
    assert!(qam_soundtrack_lost_focus(focused, Some(key), Some(paused)));
    let unavailable = QamSoundtrackPaintKey {
        shown: QamSoundtrackWitness { can_next: false, ..shown }, ..key
    };
    let next = Some(key.identity().with(A::Next));
    assert!(qam_soundtrack_lost_focus(next, Some(key), Some(unavailable)));
    let browse = Some(qa_id("browse-soundtracks"));
    assert!(!qam_soundtrack_lost_focus(browse, Some(key), None));
}

#[test]
fn w44_qam_soundtrack_never_retargets_stale_or_unavailable_actions() {
    use qam::activity::SoundtrackAction as A;
    use super::soundtrack::Transport as T;
    let current = QamSoundtrackWitness {
        app_id: 1, generation: 17, paused: false, can_previous: false, can_next: true,
    };
    assert!(matches!(qam_soundtrack_command(current, current, A::Pause), Some(T::Pause)));
    assert!(matches!(qam_soundtrack_command(current, current, A::Next), Some(T::Next)));
    assert!(qam_soundtrack_command(current, current, A::Previous).is_none());
    assert!(qam_soundtrack_command(current, current, A::Resume).is_none());
    let replacement = QamSoundtrackWitness { generation: 18, ..current };
    assert!(qam_soundtrack_command(current, replacement, A::Pause).is_none());
    let paused = QamSoundtrackWitness { paused: true, ..current };
    assert!(qam_soundtrack_command(current, paused, A::Next).is_none());
    assert!(matches!(qam_soundtrack_command(paused, paused, A::Resume), Some(T::Resume)));
}

#[test]
fn w44_qam_soundtrack_requires_current_neutral_paint_and_retires_covered_input() {
    let scope = QamSoundtrackScope {
        owner: 9, login: 1, drawer: 6, visit: 2, page: 3, wake: 4, viewport: egui::ViewportId::ROOT,
    };
    let shown = QamSoundtrackWitness {
        app_id: 1, generation: 7, paused: false, can_previous: true, can_next: true,
    };
    let card = Rect::from_min_size(pos2(10.0, 20.0), vec2(260.0, 90.0));
    let key = QamSoundtrackPaintKey { scope, shown, card, clip: Rect::EVERYTHING, paint_metrics: (0, 0), detail: None };
    let mut gate = QamPresentedGate::default();
    assert!(!gate.observe(Some(key), 30));
    assert!(!gate.presented(30, true, false));
    assert!(!gate.observe(Some(key), 31));
    assert!(gate.presented(31, true, true));
    assert!(!gate.observe(Some(key), 31));
    assert!(gate.observe(Some(key), 32));
    gate.spend(32);
    assert!(!gate.observe(Some(key), 32));
    assert!(!gate.observe(None, 33)); // clipped, covered or no longer authorised
    assert!(!gate.observe(Some(key), 34));
    assert!(gate.presented(34, true, true));
    let replaced = QamSoundtrackPaintKey {
        scope: QamSoundtrackScope { login: 2, ..scope }, ..key
    };
    assert!(!gate.observe(Some(replaced), 35));
}


// A queued input must not authorize a replacement game, account, or cover.
// The new owner must paint a separate neutral frame before accepting input.
struct QamPresentedGate<K> {
    scope: Option<K>,
    last_frame: u64,
    ready_frame: Option<u64>,
    spent_frame: Option<u64>,
}

impl<K> Default for QamPresentedGate<K> {
    fn default() -> Self {
        Self { scope: None, last_frame: 0, ready_frame: None, spent_frame: None }
    }
}

impl<K: PartialEq> QamPresentedGate<K> {
    fn observe(&mut self, scope: Option<K>, frame: u64) -> bool {
        if scope.is_none() || self.scope != scope || frame < self.last_frame
            || frame > self.last_frame.saturating_add(1)
        {
            *self = Self { scope, last_frame: frame, ..Self::default() };
            return false;
        }
        self.last_frame = frame;
        self.ready_frame.is_some_and(|ready| frame > ready)
            && self.spent_frame != Some(frame)
    }

    fn presented(&mut self, frame: u64, visible: bool, neutral: bool) -> bool {
        if visible && neutral && self.scope.is_some()
            && self.last_frame == frame && self.ready_frame.is_none()
            && self.spent_frame != Some(frame)
        {
            self.ready_frame = Some(frame);
            return true;
        }
        false
    }

    fn spend(&mut self, frame: u64) {
        self.spent_frame = Some(frame);
        self.ready_frame = None;
    }
}

#[test]
fn w36_qam_presented_gate_rejects_old_owner_cover_and_same_frame_repeat() {
    let mut gate = QamPresentedGate::default();
    assert!(!gate.observe(Some(1_u64), 10));
    assert!(!gate.presented(10, true, false)); // held/released pointer
    assert!(!gate.observe(Some(1), 11));
    assert!(gate.presented(11, true, true));
    assert!(!gate.observe(Some(1), 11)); // extra pass is not a later frame
    assert!(gate.observe(Some(1), 12));
    gate.spend(12);
    assert!(!gate.observe(Some(1), 12));
    assert!(!gate.observe(Some(2), 13)); // replacement game/login/action
    assert!(gate.presented(13, true, true));
    assert!(gate.observe(Some(2), 14));
    assert!(!gate.observe(None, 15)); // cover or otherwise inert
    assert!(!gate.observe(Some(2), 16));
    assert!(!gate.presented(16, false, true));
    assert!(!gate.observe(Some(2), 17));
    assert!(gate.presented(17, true, true));
    assert!(!gate.observe(Some(2), 20)); // missed frames cannot arm it
}

/// Identity of the actual accepting QAM layer, not the launcher root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct QamFooterScope {
    instance: u64,
    opened: u64,
    visit: u64,
    tab: Id,
    help_visit: u64,
    report_stage: Option<u8>,
    closing: bool,
    pub(super) row: Option<Id>,
    target: Option<[u32; 4]>,
    preset_generation: Option<u64>,
}

impl QamFooterScope {
    pub(super) fn target_rect(&self) -> Option<Rect> {
        let [l, t, r, b] = self.target?.map(f32::from_bits);
        Some(Rect::from_min_max(pos2(l, t), pos2(r, b)))
    }
}

#[derive(Clone, Copy)]
struct QamFooterWitness {
    frame: u64,
    viewport: egui::ViewportId,
    scope: QamFooterScope,
}

/// A Settings return carries only a typed row and its original scroll.
/// No radio command or stale click is ever retained.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct BluetoothQamRecall {
    pub(super) entry: BluetoothSettingsEntry,
    pub(super) scope: quick_settings::QuickSettingsDragScope,
    pub(super) scroll: f32,
}

impl BluetoothQamRecall {
    fn same_identity(self, state: &client::State, login: u64, viewport: egui::ViewportId, ppp: u32) -> bool {
        login != 0 && self.scope.login == login && state.steam_id != 0
            && self.scope.account == state.steam_id && self.scope.launch_epoch != 0
            && self.scope.launch_epoch == state.launch_epoch && self.scope.game.is_none()
            && state.playing.is_none() && state.launching.is_none()
            && self.scope.launch_revision == state.playing_revision
            && self.scope.viewport == viewport && self.scope.pixels_per_point == ppp
            && state.phase == client::state::Phase::LoggedIn
            && self.scroll.is_finite() && self.scroll >= 0.0
    }
}

#[test]
fn w52_bluetooth_return_scope_never_crosses_login_or_launch() {
    let viewport = egui::ViewportId::ROOT;
    let scope = quick_settings::QuickSettingsDragScope {
        account: 11, login: 21, launch_epoch: 31, game: None, launch_revision: 0,
        drawer: 41, visit: 51, page_visit: 61, configure: None, viewport,
        pixels_per_point: 1.0f32.to_bits(),
        bounds: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440.0, 800.0)),
    };
    let recall = BluetoothQamRecall { entry: BluetoothSettingsEntry::Options, scope, scroll: 24.0 };
    let mut state = client::State::default();
    state.steam_id = 11;
    state.launch_epoch = 31;
    state.playing_revision = 0;
    state.phase = client::state::Phase::LoggedIn;
    assert!(recall.same_identity(&state, 21, viewport, 1.0f32.to_bits()));
    assert!(!recall.same_identity(&state, 22, viewport, 1.0f32.to_bits()));
    assert!(!recall.same_identity(&state, 21, viewport, 1.5f32.to_bits()));
    state.steam_id = 12;
    assert!(!recall.same_identity(&state, 21, viewport, 1.0f32.to_bits()));
    state.steam_id = 11;
    state.launch_epoch = 32;
    assert!(!recall.same_identity(&state, 21, viewport, 1.0f32.to_bits()));
    state.launch_epoch = 31;
    state.playing = Some(570);
    assert!(!recall.same_identity(&state, 21, viewport, 1.0f32.to_bits()));
}

pub struct QuickAccess {
    pub section: Section,
    tabs: &'static [Section],
    sections: [SectionState; SECTIONS.len() + 1],
    help_state: SectionState,
    help_active: bool,
    help_visit: HelpVisit,
    footer_help_visit: u64,
    footer_witness: Option<QamFooterWitness>,
    help_owner: Option<model::SteamId>,
    steam_mode: bool,
    tab_motion: QamTabMotion,
    rail_icon_tweens: [Option<QamRailIconTween>; STEAM_RAIL_TABS_WITH_VOICE.len()],
    body_input_gate: QamBodyInputGate,
    scoped_input: QamPresentedGate<QamInputScope>,
    pending_sound: Option<Cue>,
    friend_cache: FriendRowsCache,
    voice_gesture: QamVoiceGesture,
    voice_view: Option<voice::View>,
    voice_active: bool,
    voice_state: SectionState,
    voice_controls: voice::Gestures,
    voice_dispatch_frame: Option<(egui::ViewportId, u64)>,
    notification_preferences_open: bool,
    night_mode: NightModeConfig,
    #[cfg(target_os = "linux")]
    decky: decky::Panel,
    // One input/paint frame stays owned even if a permission or view
    // transition has already retired its native receipt text draft.
    #[cfg(target_os = "linux")]
    receipt_text_shield: bool,
    #[cfg(target_os = "linux")]
    receipt_text_retired: bool,
    #[cfg(target_os = "linux")]
    web_shield: web_input_guard::WebInputKeyShield,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    color: color::Panel,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    panel_rate: PanelRate,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    panel_calibration: PanelCalibration,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    selected_refresh: OdinRefreshRate,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    controls: host_controls::Panel,
    perf_profile: perf_profile::Panel,
    preset_frame_scope: Option<QamPresetFrameScope>,
    preset_parent: Option<QamPresetParent>,
    preset_generation: u64,
    // A terminal legacy dropdown can finish before painting the release pass.
    // Retain ownership of that entire viewport/frame, including extra egui passes.
    preset_retired_frame: Option<(egui::ViewportId, u64)>,
    battery_details: Option<QamBatteryDetails>,
    battery_retired_frame: Option<(egui::ViewportId, u64)>,
    perf_status: perf_status::Panel,
    recording_notice: Option<QamRecordingNotice>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    steam_recording: SteamQamRecording,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mic_gain_scope: Option<(u64, u64, u64)>,
    #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    mic_level_pct: Option<u8>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mic_gain_request: Option<u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    qam_output: QamOutputUi,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    qam_radio: QamRadioUi,
    opened: f64,
    slide: DrawerOpen,
    closing: Option<f64>,
    reopening_input: bool,
    bluetooth_recall: Option<BluetoothQamRecall>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    native_recall: Option<NativeQamRecall>,
    pending: PendingInput,
    // Block the return frame, including pointer clicks on the underlying list.
    protect_decky: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    native_decky_returned: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    native_web_body_shield: bool,
    stop: StopConfirmation,
    instance: u64,
    visit: u64,
    report: help_report::Flow,
    last_wake_epoch: u64,
}

fn current_wake_epoch() -> u64 {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        crate::odin_resume::recovery::global_wake_epoch()
    }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    {
        0
    }
}

impl QuickAccess {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn managed_game_hud_level(
        &mut self, rt: &tokio::runtime::Runtime, ctx: &egui::Context, app_id: AppId,
    ) -> Option<crate::overlay::PerfOverlayLevel> {
        self.perf_profile.managed_game_hud_level(rt, ctx, app_id)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn check_decky_detail(&mut self, detail: Option<u32>) {
        if self.decky.detail_changed(detail) {
            self.revoke_decky();
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn revoke_decky(&mut self) -> bool {
        // Session changes reach both drawers here, even outside the plugin page.
        self.color.invalidate();
        self.perf_profile.invalidate();
        self.perf_status.invalidate();
        let editing = self.decky.has_receipt_text();
        if self.section != Section::Decky || !self.decky.revoke_view(&mut self.sections[Section::Decky.index()]) {
            return false;
        }
        self.receipt_text_retired |= editing;
        self.receipt_text_shield |= editing;
        self.web_shield.reset();
        self.protect_decky = true;
        true
    }

    pub fn new(now: f64, section: Section) -> Self {
        #[cfg(target_os = "linux")]
        let tabs = if decky::dedicated_session() { SECTIONS } else { &SECTIONS[..Section::Decky.index()] };
        #[cfg(not(target_os = "linux"))]
        let tabs = SECTIONS;
        Self {
            section: if tabs.contains(&section) { section } else { Section::System },
            tabs,
            sections: Default::default(),
            help_state: SectionState::default(),
            help_active: false,
            help_visit: HelpVisit::default(),
            footer_help_visit: 0,
            footer_witness: None,
            help_owner: None,
            // Input can arrive before the first paint publishes a context skin.
            steam_mode: super::steam_skin_switch::ActiveSkin::default().is_steam_game_mode(),
            tab_motion: QamTabMotion::default(),
            rail_icon_tweens: [None; STEAM_RAIL_TABS_WITH_VOICE.len()],
            body_input_gate: QamBodyInputGate::default(),
            scoped_input: QamPresentedGate::default(),
            pending_sound: None,
            friend_cache: FriendRowsCache::default(),
            voice_gesture: QamVoiceGesture::default(),
            voice_view: None,
            voice_active: false,
            voice_state: SectionState::default(),
            voice_controls: voice::Gestures::default(),
            voice_dispatch_frame: None,
            notification_preferences_open: false,
            night_mode: NightModeConfig::default(),
            #[cfg(target_os = "linux")]
            decky: decky::Panel::default(),
            #[cfg(target_os = "linux")]
            receipt_text_shield: false,
            #[cfg(target_os = "linux")]
            receipt_text_retired: false,
            #[cfg(target_os = "linux")]
            web_shield: web_input_guard::WebInputKeyShield::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            color: color::Panel::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            panel_rate: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            panel_calibration: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            selected_refresh: panel_refresh::PanelRefreshStore::global()
                .lock()
                .map(|s| s.current_target_rate())
                .unwrap_or(panel_refresh::ODIN3_LAUNCHER_BASELINE_RATE),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            controls: host_controls::Panel::default(),
            perf_profile: perf_profile::Panel::default(),
            preset_frame_scope: None,
            preset_parent: None,
            preset_generation: 0,
            preset_retired_frame: None,
            battery_details: None,
            battery_retired_frame: None,
            perf_status: perf_status::Panel::default(),
            recording_notice: None,
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            steam_recording: SteamQamRecording::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            mic_gain_scope: None,
            #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
            mic_level_pct: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            mic_gain_request: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            qam_output: QamOutputUi::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            qam_radio: QamRadioUi::default(),
            opened: now,
            slide: DrawerOpen::new(now),
            closing: None,
            reopening_input: false,
            bluetooth_recall: None,
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            native_recall: None,
            pending: PendingInput::default(),
            protect_decky: false,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            native_decky_returned: false,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            native_web_body_shield: false,
            stop: StopConfirmation::default(),
            instance: NEXT_DRAWER_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            visit: 1,
            report: help_report::Flow::default(),
            last_wake_epoch: current_wake_epoch(),
        }
    }

    pub(super) fn arm_bluetooth_recall(&mut self, recall: BluetoothQamRecall) {
        if self.section != Section::System || !recall.scroll.is_finite() || recall.scroll < 0.0 { return; }
        // Reopen in the original scroll position but do not assign a focus
        // until a current, complete registration verifies the exact row.
        self.bluetooth_recall = Some(recall);
        let section = &mut self.sections[Section::System.index()];
        section.scroll.pos = recall.scroll;
        section.scroll.target = recall.scroll;
        self.reopening_input = true;
    }

    #[cfg(test)]
    pub(super) fn pending_bluetooth_recall(&self) -> Option<BluetoothQamRecall> { self.bluetooth_recall }

    fn position(&self, now: f64, instant: bool) -> Option<(f32, bool)> {
        self.slide.position(now, self.closing, OPEN_SECS, instant)
    }

    pub(super) fn is_closing(&self) -> bool {
        self.closing.is_some()
    }

    pub(super) fn open_to(&mut self, section: Section, now: f64) {
        self.select(section);
        self.reverse_close(now);
    }

    fn reverse_close(&mut self, now: f64) {
        let Some(closed_at) = self.closing.take() else { return };
        self.slide = self.slide.reverse_close(now, closed_at, OPEN_SECS);
        self.visit = self.visit.wrapping_add(1).max(1);
        self.pending = PendingInput { block_activate: true, ..Default::default() };
        self.pending_sound = Some(Cue::Confirm);
        self.reopening_input = true;
        if self.steam_mode {
            self.body_input_gate.selected(self.active_steam_tab());
        }
    }

    fn fence_reopen_paint(&mut self, ctx: &egui::Context) -> bool {
        let fenced = self.reopening_input;
        if fenced && !ctx.will_discard() && ctx.input(|i| !i.pointer.any_down() && !i.pointer.any_released()) {
            // A held press or its release belongs to the retiring presentation.
            // Even with instant menus the first new draw is not interactive.
            self.reopening_input = false;
            ctx.request_repaint();
        }
        fenced
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn system_focus(&mut self, focused: bool) {
        self.controls.focus(focused);
        if !focused {
            self.mic_gain_request = None;
            self.qam_output = QamOutputUi::default();
            self.steam_recording.manual.clear_input();
            self.steam_recording.replay.retire_presentation();
            self.steam_recording.replay_notice = None;
            self.steam_recording.save_cancel = QamSaveCancelGesture::default();
            self.steam_recording.save_cancel_rejected = None;
            self.perf_status.leave();
            self.pending = PendingInput { block_activate: true, ..Default::default() };
            self.stop.0 = None;
            self.receipt_text_retired |= self.decky.has_receipt_text();
            self.receipt_text_shield |= self.receipt_text_retired;
            self.decky.cancel_receipt_text();
        }
    }

    pub fn close(&mut self, now: f64) {
        if self.friend_cache.lobby.retire() {
            let friends=&mut self.sections[Section::Friends.index()];
            friends.focus.current=Some(qa_id("friends-page"));
            friends.focus.by_pointer=false;
            friends.scroll=Scroller::default();
            friends.steam_manual_row=None;
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        {
            self.native_recall = None;
            self.steam_recording.manual.clear_input();
            self.steam_recording.replay.retire_presentation();
            self.steam_recording.replay_notice = None;
            self.steam_recording.save_cancel = QamSaveCancelGesture::default();
            self.steam_recording.save_cancel_rejected = None;
        }
        steam_offline_switch::cancel_surface(steam_offline_switch::Surface::QuickAccess);
        #[cfg(target_os = "linux")]
        {
            self.decky.pause_or_cancel();
            self.web_shield.reset();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.controls.cancel();
            self.controls.reset_app_volume();
            self.qam_radio = QamRadioUi::default();
        }
        self.perf_status.leave();
        self.battery_details = None;
        self.battery_retired_frame = None;
        self.perf_profile.preset_preview.dismiss();
        self.perf_profile.dismiss_launch_help();
        self.reset_help_visit();
        self.voice_controls.retire();
        if self.closing.is_none() {
            self.pending_sound = Some(Cue::Back);
        }
        self.tab_motion = QamTabMotion::default();
        self.rail_icon_tweens.fill(None);
        self.body_input_gate = QamBodyInputGate::default();
        self.scoped_input = QamPresentedGate::default();
        self.closing.get_or_insert(now);
        self.pending = PendingInput::default();
        self.stop.0 = None;
        self.report.leave();
    }

    fn dismiss_outside(&mut self, now: f64, focused: bool, editing: bool) -> bool {
        if !focused || self.protect_decky || editing || self.closing.is_some() {
            return false;
        }
        self.close(now);
        true
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn preview_panel(&mut self) -> bool {
        if self.section != Section::Performance || self.closing.is_some() || self.pending.press || self.pending.dir.is_some() {
            return false;
        }
        let focus = &mut self.sections[self.section.index()].focus;
        focus.current = Some(qa_id("plane-check"));
        focus.by_pointer = false;
        self.pending.press = true;
        true
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn color_label(&self) -> &'static str {
        self.color.label()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn open_demo_plugin(&mut self) -> bool {
        self.section == Section::Decky && self.closing.is_none() && self.decky.open_demo_plugin(&mut self.sections[self.section.index()])
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn preview_plugin(&mut self) -> bool {
        self.section==Section::Decky && self.closing.is_none() && self.decky.preview()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn decky_label(&self) -> &'static str {
        self.decky.sample_label().unwrap_or("decky")
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn guard_decky(
        &mut self,
        focused: bool,
        target: super::Playback,
        detail: Option<u32>,
        state: &client::State,
    ) -> bool {
        let editing = self.decky.has_receipt_text();
        let detached = self.decky.detach_if_stale(focused, target, detail, state);
        self.receipt_text_retired |= editing && detached;
        self.receipt_text_shield |= editing && detached;
        if !focused || detached {
            self.protect_decky = true;
            self.stop.0 = None;
        }
        if detached {
            self.web_shield.reset();
            self.pending = PendingInput::default();
            let page = &mut self.sections[self.section.index()];
            *page = SectionState::default();
            page.focus.current = Some(qa_id("decky-refresh"));
        }
        detached
    }

    fn steam_rail_tabs(&self) -> &'static [SteamRailTab] {
        let tabs = if self.voice_view.is_some() {
            STEAM_RAIL_TABS_WITH_VOICE
        } else {
            STEAM_RAIL_TABS
        };
        #[cfg(target_os = "linux")]
        if !self.tabs.contains(&Section::Decky) {
            return &tabs[..tabs.len() - 1];
        }
        tabs
    }

    fn active_steam_tab(&self) -> SteamRailTab {
        if self.voice_active {
            SteamRailTab::Voice
        } else if self.help_active {
            SteamRailTab::Help
        } else {
            SteamRailTab::from_section(self.section)
        }
    }

    fn sync_voice_view(&mut self, next: Option<voice::View>) {
        if self.voice_view == next { return; }
        let availability_changed = self.voice_view.is_some() != next.is_some();
        self.voice_view = next;
        self.voice_controls.retire();
        // An outgoing animation must not replay a retired caller's contents.
        self.tab_motion = QamTabMotion::default();
        if availability_changed { self.rail_icon_tweens.fill(None); }
        if self.voice_active {
            // A replacement, logout or completed call never inherits the old
            // body's controller focus, touch release, or outgoing animation.
            self.select(Section::Friends);
            self.active_focus_mut().current = Some(qa_tab_id(Section::Friends));
            self.active_focus_mut().by_pointer = false;
            self.block_navigation_activation();
        }
    }

    /// Match the drawer actually rendered in this viewport/pass, not stale Focus geometry.
    pub(super) fn painted_hud_level(
        &self, ctx: &egui::Context, sys: &super::system::SystemStatus, row: &'static str,
        percent: u8, muted: bool, page_visit: Option<u64>,
    ) -> bool {
        if !self.steam_mode || self.help_active || self.section != Section::System
            || self.closing.is_some() || self.report.owns_input() || self.body_input_gate.blocked()
            || !super::handoff::focused(ctx) || self.active_focus().current != Some(qa_id(row))
        {
            return false;
        }
        let Some(proof) = quick_settings::painted_level(ctx, row) else { return false; };
        let scope = proof.scope;
        if scope.drawer != self.instance || scope.visit != self.visit
            || page_visit.is_some_and(|visit| scope.page_visit != visit)
            || scope.configure != super::qam_visible_configure_generation(ctx, scope.configure.is_some())
            || proof.percent != percent || proof.muted != muted
        {
            return false;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let exact = match row {
            "brightness" => quick_settings::qam_endpoint_generation(ctx, "backlight",
                super::system::display_ergonomics::handheld_backlight_endpoint(sys).as_ref()),
            "volume" => quick_settings::qam_endpoint_generation(ctx, "output",
                sys.controls.qam_audio_endpoint()),
            _ => None,
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let exact: Option<u64> = { let _ = sys; None };
        exact == Some(proof.endpoint)
    }

    /// Read without changing focus, requesting input or waking any plugin.
    pub(super) fn qa_snapshot(&self) -> (QaTabReport,Option<Id>,Option<Rect>,Option<String>) {
        let tab = match self.active_steam_tab() {
            SteamRailTab::Voice => QaTabReport::Voice,
            tab => tab.section().map_or(QaTabReport::Help, QaTabReport::Stock),
        };
        if self.closing.is_some() {return (tab,None,None,None);}
        #[cfg(target_os="linux")]
        if !self.help_active && self.section==Section::Decky && self.decky.editing(){return (tab,None,None,None);}
        if self.report.owns_input() { return (tab,None,None,None); }
        if self.preset_owns_input() {
            // QA observes the same actual child witness as the footer and
            // Reader, never the obscured parent or a speculative row id.
            return if let Some(proof) = self.preset_presented() {
                (tab,Some(proof.id),Some(proof.rect),None)
            } else {
                (tab,None,None,None)
            };
        }
        let f=self.active_focus();
        if self.steam_mode && self.body_input_gate.blocked() {
            // Do not report a focus witness from the invisible/shifted body.
            return if f.current.is_some_and(is_qa_tab)
                && f.focused().is_some_and(|(_, place)| place == Place::Bar) {
                (tab, f.current, f.focused().map(|f| f.0), None)
            } else {
                (tab, None, None, None)
            };
        }
        #[cfg(target_os="linux")]
        if self.section == Section::Decky && !self.help_active && f.current == Some(qa_id("p08-open")) {
            return if self.decky.collection_entry_focused() {
                (tab, f.current, f.focused().map(|f| f.0), None)
            } else {
                (tab, None, None, None)
            };
        }
        #[cfg(target_os="linux")]
        let plugin=if self.section==Section::Decky && !self.help_active && !self.decky.editing()
            && !self.decky.collection_review_open()
            && self.decky.subpage_default_focus()==Some(qa_id("decky-back")) {
            super::qa_state::qa_decky_plugin()
        }else{None};
        #[cfg(not(target_os="linux"))]
        let plugin=None;
        (tab,f.current,f.focused().map(|f|f.0),plugin)
    }

    fn footer_identity(&self) -> QamFooterScope {
        QamFooterScope {
            instance: self.instance,
            opened: self.opened.to_bits(),
            visit: self.visit,
            tab: self.active_steam_tab().tab_id(),
            help_visit: self.footer_help_visit,
            report_stage: (self.help_active && matches!(self.help_visit, HelpVisit::Report { .. }))
                .then_some(self.report.stage as u8),
            closing: self.closing.is_some(),
            row: self.active_focus().current,
            target: None,
            preset_generation: None,
        }
    }

    fn footer_can_select(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.receipt_text_shield || self.decky.has_receipt_text() || self.decky.editing()
            || (!self.help_active && self.section == Section::Decky
                && self.active_focus().current == Some(qa_id("p08-open"))
                && !self.decky.collection_entry_focused())
        {
            return false;
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if self.pending.recording_back || (!self.help_active && self.section == Section::System
            && self.steam_recording.manual.review.is_some())
        {
            return false;
        }
        self.steam_mode && self.closing.is_none() && !self.body_input_gate.blocked()
            && !self.report.owns_input() && !self.preset_owns_input() && self.stop.0.is_none()
            && !self.protect_decky && !self.pending.help_back && !self.pending.block_activate
    }

    /// Publish only the current paint's finite, enabled interaction geometry.
    /// Focus stores unclipped rows for controller scrolling; these are not
    /// permission to synthesize Select on an invisible row.
    fn record_footer_focus(&mut self, ui: &Ui, body_clip: Rect, panel_clip: Rect, active: bool) {
        self.footer_witness = None;
        let ctx = ui.ctx();
        if !active || !self.footer_can_select() || ctx.will_discard()
            || ui.is_sizing_pass() || !ui.is_visible()
        {
            return;
        }
        let mut scope = self.footer_identity();
        let Some((id, (row_rect, place))) = scope.row.zip(self.active_focus().focused()) else {
            return;
        };
        let clip = match place { Place::Page => body_clip, Place::Bar => panel_clip };
        let Some(response) = ctx.read_response(id).filter(|r| r.enabled()) else { return; };
        let rect = response.interact_rect.intersect(row_rect).intersect(clip).intersect(ui.clip_rect());
        if !rect.is_finite() || !rect.is_positive() {
            return;
        }
        scope.target = Some([rect.left(), rect.top(), rect.right(), rect.bottom()].map(f32::to_bits));
        self.footer_witness = Some(QamFooterWitness {
            frame: ctx.cumulative_frame_nr(), viewport: ctx.viewport_id(), scope,
        });
    }

    pub(super) fn footer_scope(&self, ctx: &egui::Context) -> QamFooterScope {
        let mut current = self.footer_identity();
        if self.preset_owns_input() {
            current.row=None;
            current.preset_generation=self.preset_parent.map(|parent|parent.generation);
            if let Some(proof)=self.preset_presented().filter(|proof|proof.for_context(ctx)) {
                current.row=Some(proof.id);
                current.target=Some([proof.rect.left(),proof.rect.top(),proof.rect.right(),proof.rect.bottom()].map(f32::to_bits));
            }
            return current;
        }
        if self.footer_can_select() && super::handoff::focused(ctx)
            && let Some(witness) = self.footer_witness
            && witness.viewport == ctx.viewport_id()
            && ctx.cumulative_frame_nr().saturating_sub(witness.frame) <= 1
            && current == (QamFooterScope { target: None, ..witness.scope })
        {
            current.target = witness.scope.target;
        }
        current
    }

    #[cfg(test)]
    pub(super) fn footer_test_paint(&mut self, ui: &Ui, row: Id, rect: Rect, clip: Rect) -> bool {
        let pressed = std::mem::take(&mut self.pending).press;
        let focus = self.active_focus_mut();
        focus.current = Some(row);
        focus.begin(ui, None, pressed);
        let hit = focus.item(ui, row, rect, clip, Place::Page);
        focus.end(&[row], row);
        self.record_footer_focus(ui, clip, clip, true);
        hit.activated
    }

    #[cfg(test)]
    pub(super) fn footer_test_help_report(&mut self) {
        self.select_steam_tab(SteamRailTab::Help);
        self.footer_help_visit += 1;
        apply_help_nav(&mut self.help_visit, &mut self.help_state,
            HelpNav::Enter(HelpEntry::Report), HelpSupport::Offline);
        // This test changes only the synthetic destination, not live report state.
        self.body_input_gate = QamBodyInputGate::default();
    }

    pub(super) fn active_focus(&self) -> &Focus {
        if self.perf_profile.preset_preview.is_open() {
            // ROOT's final reader consumes this immutable effective focus.
            // Keep the separate mutable parent focus for the return route.
            return self.perf_profile.preset_preview.presented_focus(self.preset_presented().is_some());
        }
        if self.voice_active {
            &self.voice_state.focus
        } else if self.help_active {
            &self.help_state.focus
        } else {
            &self.sections[self.section.index()].focus
        }
    }

    fn active_focus_mut(&mut self) -> &mut Focus {
        if self.voice_active {
            &mut self.voice_state.focus
        } else if self.help_active {
            &mut self.help_state.focus
        } else {
            &mut self.sections[self.section.index()].focus
        }
    }

    fn reset_help_visit(&mut self) {
        if let Some(origin) = self.help_visit.origin() {
            enter_help_view(&mut self.help_state, origin.id());
            self.help_visit = HelpVisit::Root;
            self.footer_help_visit = self.footer_help_visit.wrapping_add(1);
        }
    }

    fn queue_help_back(&mut self) {
        self.pending = PendingInput { help_back: true, block_activate: true, ..Default::default() };
        self.stop.0 = None;
    }

    fn leave_current_section(&mut self) {
        if self.friend_cache.lobby.retire() {
            let friends=&mut self.sections[Section::Friends.index()];
            friends.focus.current=Some(qa_id("friends-page"));
            friends.focus.by_pointer=false;
            friends.scroll=Scroller::default();
            friends.steam_manual_row=None;
        }
        self.visit = self.visit.wrapping_add(1).max(1);
        self.report.leave();
        self.stop.0 = None;
        if self.voice_active { self.voice_controls.retire(); }
        if self.help_active {
            self.reset_help_visit();
        }
        #[cfg(target_os = "linux")]
        if !self.help_active && self.section == Section::Decky {
            if self.decky.has_always_render_host() {
                self.decky.pause_or_cancel();
            } else {
                // Leave every nested page on a section switch. B still goes back one level.
                while self.decky.back(&mut self.sections[self.section.index()]) {}
                self.decky.cancel();
            }
        }
        if !self.help_active && self.section == Section::Performance {
            self.battery_details = None;
            self.battery_retired_frame = None;
            self.perf_profile.preset_preview.dismiss();
            self.perf_profile.dismiss_launch_help();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.color.clear_check();
            self.perf_status.leave();
        }
    }

    pub(super) fn select(&mut self, section: Section) {
        if self.section != section || self.help_active || self.voice_active {
            self.tab_motion.step_direction = 0;
            self.leave_current_section();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if section == Section::System {
                self.controls.enter();
            } else {
                self.controls.cancel();
                self.controls.reset_app_volume();
            }
            self.help_active = false;
            self.voice_active = false;
            self.section = section;
            if self.steam_mode {
                let tab = self.active_steam_tab();
                self.body_input_gate.selected(tab);
            }
            // Re-entering a stock settings/performance tab starts at its first
            // complete control; never reuse an offset from a previous visit.
            if self.steam_mode && matches!(section, Section::System | Section::Performance) {
                let state = &mut self.sections[section.index()];
                state.scroll = Scroller::default();
                state.steam_manual_row = None;
                state.focus.current = Some(qa_tab_id(section));
            }
            self.protect_decky = false;
            self.pending = PendingInput::default();
            self.stop.0 = None;
            self.pending_sound = Some(Cue::TabSwitch);
        }
    }

    fn select_steam_tab(&mut self, tab: SteamRailTab) {
        if self.active_steam_tab() == tab || tab == SteamRailTab::Voice && self.voice_view.is_none() {
            return;
        }
        if let Some(section) = tab.section() {
            self.select(section);
        } else {
            self.tab_motion.step_direction = 0;
            self.leave_current_section();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                self.controls.cancel();
                self.controls.reset_app_volume();
            }
            self.voice_active = tab == SteamRailTab::Voice;
            self.help_active = tab == SteamRailTab::Help;
            if self.voice_active {
                // Stock subsystem and B routing stay on an inert Friends base;
                // the live call tab has its own focus and scroll registry.
                self.section = Section::Friends;
                self.voice_state = SectionState::default();
                self.voice_state.focus.current = Some(tab.tab_id());
                self.voice_controls.retire();
            }
            self.body_input_gate.selected(tab);
            self.protect_decky = false;
            self.pending = PendingInput::default();
            self.stop.0 = None;
            self.pending_sound = Some(Cue::TabSwitch);
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn restore_native_tab(&mut self, tab: SteamRailTab) {
        // Call only on a newly opened drawer. Do not replay the previous
        // visit's focus, submenu, scroll, queued input or tab-switch sound.
        if self.steam_mode && self.steam_rail_tabs().contains(&tab) {
            self.select_steam_tab(tab);
            self.active_focus_mut().current = None;
            self.pending_sound = None;
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn restore_native_navigation(&mut self, nav: NativeQamNavigation) {
        if !self.steam_mode || !self.steam_rail_tabs().contains(&nav.tab) { return; }
        self.restore_native_tab(nav.tab);
        if let Some((game, bookmark)) = nav.row {
            self.native_recall = Some(NativeQamRecall { tab: nav.tab, game, bookmark, staged: false });
            self.reopening_input = true;
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn reverse_native_close(&mut self, now: f64, navigation: Option<NativeQamNavigation>) -> bool {
        let Some(closed_at) = self.closing else { return false };
        if self.reopening_input { return false; }
        // A reversal preserves only the slide and its normal open cue. Never
        // reuse the retiring drawer's submenu, pointer capture, or authority.
        let mut fresh = Self::new(now, Section::System);
        fresh.steam_mode = true;
        fresh.slide = self.slide.reverse_close(now, closed_at, OPEN_SECS);
        if let Some(nav) = navigation { fresh.restore_native_navigation(nav); }
        fresh.reopening_input = true;
        fresh.pending_sound = Some(Cue::Confirm);
        *self = fresh;
        true
    }

    fn apply_steam_rail_selection(&mut self, action: SteamRailActivation) -> bool {
        let tab = action.tab;
        let changed = self.active_steam_tab() != tab || self.active_focus().current != Some(tab.tab_id());
        self.select_steam_tab(tab);
        self.pending.enter_decky_body = action.enter_decky_body;
        let focus = self.active_focus_mut();
        let pointer_changed = focus.by_pointer;
        focus.current = Some(tab.tab_id());
        focus.by_pointer = false;
        changed || pointer_changed
    }

    fn step_section(&mut self, delta: i32, wrap: bool) {
        if self.steam_mode {
            let previous = self.active_steam_tab();
            let current = self.active_focus().current;
            let rail = self.steam_rail_tabs();
            let pos = rail.iter().position(|&t| t == previous).unwrap_or(0) as i32;
            let count = rail.len() as i32;
            let next = if wrap { (pos + delta).rem_euclid(count) } else { (pos + delta).clamp(0, count - 1) };
            let target = rail[next as usize];
            self.select_steam_tab(target);
            if target != previous { self.tab_motion.step_direction = delta.signum(); }
            self.block_navigation_activation();
            if target != previous && current.is_some_and(is_qa_tab) {
                let focus = self.active_focus_mut();
                focus.current = Some(target.tab_id());
                focus.by_pointer = false;
            }
            return;
        }
        let previous = self.section;
        let current = self.sections[previous.index()].focus.current;
        let pos = self.tabs.iter().position(|&t| t == previous).unwrap_or(0) as i32;
        let index = pos + delta;
        let count = self.tabs.len() as i32;
        let next = if wrap { index.rem_euclid(count) } else { index.clamp(0, count - 1) };
        self.select(self.tabs[next as usize]);
        self.block_navigation_activation();
        if self.section != previous && current.is_some_and(is_qa_tab) {
            let focus = &mut self.sections[self.section.index()].focus;
            focus.current = Some(qa_tab_id(self.section));
            focus.by_pointer = false;
        }
    }

    // The layer may call input once per key before the next paint. An A
    // accompanying navigation must not reach a row that was not yet shown.
    pub(super) fn resume_after_voice(&mut self) {
        self.visit = self.visit.saturating_add(1);
        self.stop.0 = None;
        self.closing = None;
        self.voice_controls.retire();
        self.tab_motion = QamTabMotion::default();
        self.pending = PendingInput { block_activate: true, ..Default::default() };
        self.body_input_gate.selected(self.active_steam_tab());
    }

    fn block_navigation_activation(&mut self) {
        self.pending.press = false;
        self.pending.block_activate = true;
        self.pending.enter_decky_body = false;
        self.stop.0 = None;
    }

    #[cfg(target_os = "linux")]
    pub(super) fn capture_receipt_text(&mut self, ctx: &egui::Context, owner: Option<u64>) {
        if self.report.owns_input() {
            let valid = self.help_active && self.closing.is_none() && super::handoff::focused(ctx)
                && self.report.scope().is_some_and(|s| owner == Some(s.account));
            self.report.capture_text(ctx, valid);
            self.receipt_text_shield = true;
            self.pending = PendingInput::default();
            return;
        }
        let owner = owner.filter(|_| {
            self.section == Section::Decky && !self.help_active && self.closing.is_none()
                && !self.protect_decky && !self.body_input_gate.blocked() && super::handoff::focused(ctx)
        });
        let retired = std::mem::take(&mut self.receipt_text_retired);
        self.receipt_text_shield = self.decky.capture_receipt_text(ctx, owner, retired);
        if self.receipt_text_shield {
            self.pending = PendingInput::default();
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn owns_web_text(&self, ctx: &egui::Context, owner: Option<u64>) -> bool {
        owner.is_some() && super::handoff::focused(ctx) && self.section == Section::Decky
            && !self.help_active && self.closing.is_none() && !self.protect_decky
            && !self.receipt_text_shield && !self.body_input_gate.blocked() && self.decky.editing()
    }

    #[cfg(target_os = "linux")]
    fn classify_shield_press(press: Press) -> web_input_guard::ShieldPressKind {
        use web_input_guard::ShieldPressKind;
        match press {
            Press::A => ShieldPressKind::Confirm,
            Press::B => ShieldPressKind::Back,
            Press::Start | Press::Guide => ShieldPressKind::MenuHijack,
            Press::QuickAccess => ShieldPressKind::QuickAccess,
            Press::Rt => ShieldPressKind::RightTriggerFallback,
            Press::Move(_) | Press::Scroll(_) | Press::Lb | Press::Rb | Press::X | Press::Y | Press::Lt => {
                ShieldPressKind::LetterNavOrShortcut
            }
            _ => ShieldPressKind::Other,
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn sync_web_input_shield(
        &mut self,
        ctx: &egui::Context,
        now: std::time::Instant,
    ) -> web_input_guard::KeyboardRouteMode {
        let active_decky = self.section == Section::Decky
            && !self.help_active
            && self.closing.is_none()
            && !self.protect_decky
            && !self.receipt_text_shield && !self.body_input_gate.blocked();
        let editing = active_decky && self.decky.editing();
        let pending_kb = active_decky && self.decky.has_pending_keyboard_notice();
        let frame_nr = ctx.cumulative_frame_nr();
        self.web_shield.begin_frame(frame_nr, now, editing, pending_kb);
        self.web_shield.route_mode(frame_nr, now)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn blocks_menu_hijack(&self, ctx: &egui::Context, now: std::time::Instant) -> bool {
        self.web_shield.blocks_menu_hijack(ctx.cumulative_frame_nr(), now)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn filter_web_shield_presses(
        &self,
        ctx: &egui::Context,
        now: std::time::Instant,
        presses: &mut Vec<(Press, bool)>,
    ) {
        let frame_nr = ctx.cumulative_frame_nr();
        presses.retain(|&(press, from_keyboard)| {
            !self.web_shield.absorb_post_close_press(
                frame_nr,
                now,
                Self::classify_shield_press(press),
                from_keyboard,
            )
        });
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn native_decky_back_scope(&self) -> bool {
        self.section == Section::Decky && !self.help_active && self.closing.is_none()
            && self.decky.in_subpage()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn take_native_decky_returned(&mut self) -> bool {
        std::mem::take(&mut self.native_decky_returned)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn native_web_input_present(&mut self) -> bool {
        self.section == Section::Decky && !self.help_active && self.closing.is_none()
            && !self.protect_decky && !self.receipt_text_shield && !self.body_input_gate.blocked()
            && (self.decky.editing() || self.decky.has_pending_keyboard_notice())
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn set_native_web_body_shield(&mut self, blocked: bool) {
        self.native_web_body_shield = blocked;
    }

    /// The native drawer must not fall through to native Decky navigation
    /// when a still-opening Web notice cannot consume an edge yet.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn input_native_web_draft(&mut self, press: Press) {
        if matches!(press, Press::A | Press::B | Press::Move(_) | Press::X | Press::Y
            | Press::Lb | Press::Rb | Press::Lt | Press::Rt)
        {
            self.decky.input(press, self.sections[Section::Decky.index()].focus.current);
        }
        self.pending = PendingInput::default();
    }

    #[cfg(target_os = "linux")]
    fn protect_decky_after_back(&mut self) {
        self.pending = PendingInput { block_activate: true, ..Default::default() };
        self.stop.0 = None;
        self.protect_decky = true;
        #[cfg(target_arch = "aarch64")]
        { self.native_decky_returned = true; }
    }

    /// Visual-only chrome eligibility. A closing drawer, preview/receipt,
    /// plugin scope or pending protection keeps the existing covered route.
    pub(super) fn ordinary_launcher_chrome(&self) -> bool {
        #[cfg(target_os = "linux")]
        if (self.section == Section::Decky && self.decky.in_subpage()) || self.receipt_text_shield
            || self.decky.has_receipt_text() || self.decky.editing()
        {
            return false;
        }
        self.closing.is_none() && !self.protect_decky
            && !self.preset_owns_input() && self.battery_details.is_none()
            && self.battery_retired_frame.is_none() && !self.pending.perf_battery_back
            && !self.report.owns_input() && self.stop.0.is_none()
    }

    fn close_battery_details(
        &mut self, restore: bool, retired: Option<(egui::ViewportId, u64)>,
    ) {
        if self.battery_details.take().is_none() { return; }
        self.battery_retired_frame = retired;
        if restore && self.section == Section::Performance && !self.help_active {
            let state = &mut self.sections[Section::Performance.index()];
            state.focus.current = Some(qa_id("perf-battery"));
            state.focus.by_pointer = false;
            state.steam_manual_row = None;
            self.pending_sound = Some(Cue::Back);
        }
        self.scoped_input = QamPresentedGate::default();
        self.pending = PendingInput { perf_battery_back: true, block_activate: true, ..Default::default() };
    }

    fn preset_owns_input(&self) -> bool {
        self.perf_profile.preset_preview.is_open() || self.pending.preset_back || self.preset_retired_frame.is_some()
    }

    fn preset_parent_current(&self)->bool {
        let Some(parent)=self.preset_parent else {return false;};
        let section=&self.sections[Section::Performance.index()];
        self.perf_profile.preset_preview.is_open() && self.steam_mode
            && self.closing.is_none() && !self.voice_active && !self.help_active
            && !self.protect_decky && !self.body_input_gate.blocked()
            && !self.pending.preset_back && !self.pending.block_activate
            && self.section==Section::Performance && self.visit==parent.visit
            && self.preset_frame_scope==Some(parent.scope)
            && parent.scope.wake_epoch==current_wake_epoch()
            && parent.row==qa_id("perf-armada-profile")
            && section.focus.current==Some(parent.row)
            && [section.scroll.pos.to_bits(),section.scroll.target.to_bits()]==parent.scroll
    }

    fn preset_presented(&self)->Option<&perf_profile::PresetPresented> {
        let parent=self.preset_parent?;
        self.preset_parent_current().then(||self.perf_profile.preset_preview.presented()).flatten()
            .filter(|proof|proof.matches_parent(parent.scope.owner,parent.scope.playing,parent.scope.revision))
    }

    fn remember_preset_parent(&mut self,scope:QamPresetFrameScope) {
        if !self.perf_profile.preset_preview.is_open() {
            self.preset_parent=None;
            return;
        }
        if self.preset_parent.is_some() {return;}
        let section=&self.sections[Section::Performance.index()];
        if section.focus.current!=Some(qa_id("perf-armada-profile"))
            || !section.scroll.pos.is_finite() || !section.scroll.target.is_finite() {return;}
        self.preset_generation=self.preset_generation.wrapping_add(1).max(1);
        self.preset_parent=Some(QamPresetParent{scope,visit:self.visit,generation:self.preset_generation,
            row:qa_id("perf-armada-profile"),scroll:[section.scroll.pos.to_bits(),section.scroll.target.to_bits()]});
    }

    #[cfg(test)]
    fn paint_preset_frame(&mut self,ui:&Ui,screen:Rect,s:f32,labels:[&str;3])->bool {
        self.paint_preset_frame_scoped(ui,screen,s,labels,true)
    }

    fn paint_preset_frame_scoped(&mut self, ui: &Ui, screen: Rect, s: f32, labels: [&str; 3],
        presentation_allowed:bool) -> bool {
        let frame = (ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr());
        if self.preset_retired_frame == Some(frame) {
            self.footer_witness=None;
            self.perf_profile.preset_preview.clear_presentation();
            self.block_navigation_activation();
            ui.ctx().request_repaint();
            return true;
        }
        self.preset_retired_frame = None;
        if !self.perf_profile.preset_preview.is_open() {
            self.preset_parent=None;
            return false;
        }
        self.footer_witness=None;
        self.pending = PendingInput::default();
        self.tab_motion = QamTabMotion::default();
        self.stop.0 = None;
        if self.perf_profile.preset_preview.draw(ui, screen, s, labels) {
            self.preset_retired_frame = Some(frame);
            self.preset_parent=None;
            self.block_navigation_activation();
            ui.ctx().request_repaint();
        } else if !presentation_allowed || !self.preset_parent_current() {
            // An old child cannot reacquire presentation by returning its
            // covered parent to the same ID after authority or scope loss.
            self.preset_parent=None;
            self.perf_profile.preset_preview.clear_presentation();
        } else if let Some(proof)=self.preset_presented().filter(|proof|proof.for_context(ui.ctx())) {
            super::menu::offer_presented_reader(ui,self.active_focus(),true,screen,proof.id,&proof.reader_label());
        }
        true
    }

    /// Consume a press while a newly selected body lacks an aligned visible
    /// frame. Only independent, visible rail navigation and close survive.
    fn shield_unaligned_tab_press(&mut self, press: Press, now: f64) -> bool {
        if !self.steam_mode || !self.body_input_gate.blocked() {
            return false;
        }
        match press {
            Press::B if self.help_active && self.help_visit.origin().is_some() => self.queue_help_back(),
            Press::B | Press::QuickAccess => self.close(now),
            Press::Lb => self.step_section(-1, true),
            Press::Rb => self.step_section(1, true),
            Press::Move(d @ (Dir::Up | Dir::Down))
                if self.active_focus().current.is_some_and(is_qa_tab) =>
            {
                self.step_section(if d == Dir::Up { -1 } else { 1 }, true);
            }
            _ => {}
        }
        true
    }

    pub fn input(&mut self, presses: &[(Press, bool)], now: f64) {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if self.native_recall.is_some() {
            // Odin delivers edges one at a time, including old confirm and
            // directional repeats. Only a fresh dismiss can cross this fence.
            if presses.iter().any(|&(press, _)| matches!(press, Press::QuickAccess | Press::B)) {
                self.close(now);
            }
            return;
        }
        if self.reopening_input {
            return;
        }
        if self.closing.is_some() {
            if presses.iter().any(|&(press, _)| press == Press::QuickAccess) {
                // Native input delivers edges separately. Do not forward an
                // accompanying B or confirm to this re-opened tab or the game.
                self.reverse_close(now);
            }
            return;
        }
        // Do not deliver an independent-looking suffix to the parent after
        // a pointer/confirm retired the modal but before the next fresh paint.
        // Unlike preset_back this preserves a valid selected preset receipt
        // for the next active frame; the parent never sees the release twice.
        if self.preset_retired_frame.is_some() {
            if presses.iter().any(|&(press, _)| press == Press::QuickAccess) {
                self.close(now);
            } else {
                self.block_navigation_activation();
            }
            return;
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        {
            if self.pending.recording_back {
                if presses.iter().any(|&(p, _)| p == Press::QuickAccess) { self.close(now); }
                return;
            }
            if self.steam_mode && !self.help_active && self.section == Section::System
                && self.steam_recording.manual.review.is_some()
            {
                if presses.iter().any(|&(p, _)| p == Press::QuickAccess) {
                    self.close(now);
                    return;
                }
                if presses.iter().any(|&(p, _)| p == Press::B) {
                    if let Some(id) = self.steam_recording.manual.cancel_review() {
                        self.sections[Section::System.index()].focus.current = Some(id);
                    }
                    // Odin delivers one edge per call. Shield the complete
                    // Back-to-paint drain (including a buffered A or B).
                    self.pending = PendingInput { recording_back: true, block_activate: true, ..Default::default() };
                    return;
                }
            }
        }
        // The native Friends child retires its exact actor ticket on Back;
        // shield the whole input drain, including separately queued suffixes.
        if self.pending.lobby_back {
            if presses.iter().any(|&(p,_)| p==Press::QuickAccess) { self.close(now); }
            return;
        }
        if self.steam_mode && !self.help_active && !self.voice_active
            && self.section==Section::Friends && self.friend_cache.lobby.is_open() {
            if presses.iter().any(|&(p,_)| p==Press::QuickAccess) { self.close(now); return; }
            if presses.iter().any(|&(p,_)| p==Press::B) {
                if let Some(nav)=self.friend_cache.lobby.back() {
                    let friends=&mut self.sections[Section::Friends.index()];
                    friends.focus.current=Some(nav.focus);
                    friends.focus.by_pointer=false;
                    friends.focus.take_press();
                    friends.focus.retire_drawer_pointer_for_repaint();
                    friends.scroll.pos=nav.scroll;
                    friends.scroll.target=nav.scroll;
                    friends.steam_manual_row=None;
                }
                self.pending=PendingInput{lobby_back:true,block_activate:true,..Default::default()};
                self.pending_sound=Some(Cue::Back);
                return;
            }
        }
        if self.pending.help_back || self.pending.perf_help_back || self.pending.perf_gpu_back || self.pending.perf_battery_back {
            if presses.iter().any(|&(p, _)| p == Press::QuickAccess) {
                self.close(now);
            }
            return;
        }
        // Before receipt/preset/direct plugin routes, which may otherwise
        // receive an edge even without the drawer painting a body control.
        if self.steam_mode && self.body_input_gate.blocked() {
            for &(p, _) in presses {
                self.shield_unaligned_tab_press(p, now);
                if self.closing.is_some() { break; }
            }
            return;
        }
        let report_visit = self.help_active
            && matches!(&self.help_visit, HelpVisit::Report { .. });
        let toggle = presses.iter().any(|&(press, _)| press == Press::QuickAccess);
        if self.report.owns_input() {
            self.pending = PendingInput { block_activate: true, ..Default::default() };
            if toggle {
                self.close(now);
            } else {
                for &(press, from_keys) in presses {
                    self.report.editor_press(press, from_keys);
                }
            }
            return;
        }
        if (report_visit || self.stop.0.is_some()) && toggle {
            self.close(now);
            return;
        }
        if presses.iter().any(|&(press, _)| press == Press::B) {
            if self.stop.0.is_some() {
                self.stop.0 = None;
                self.pending = PendingInput { block_activate: true, ..Default::default() };
                return;
            }
            if report_visit {
                self.queue_help_back();
                return;
            }
        }
        #[cfg(target_os = "linux")]
        if self.receipt_text_shield || self.decky.has_receipt_text() {
            self.receipt_text_shield = true;
            self.pending = PendingInput::default();
            for &(p, from_keys) in presses {
                if p == Press::QuickAccess {
                    self.close(now);
                    break;
                }
                if !from_keys {
                    self.decky.receipt_text_press(p);
                }
            }
            // Keep this gate latched through paint. Odin calls input for
            // each edge separately; an A after B must not reach the shelf.
            return;
        }

        // Odin delivers one edge per call before paint. Retain the preview's
        // ownership after Back so an already buffered edge cannot reach QAM.
        if self.preset_owns_input() {
            if !self.pending.preset_back {
                self.pending = PendingInput::default();
            }
            for &(press, _) in presses {
                match press {
                    Press::QuickAccess => {
                        self.close(now);
                        break;
                    }
                    _ if self.pending.preset_back => {}
                    Press::B => {
                        self.perf_profile.preset_preview.dismiss();
                        self.block_navigation_activation();
                        self.pending.preset_back = true;
                    }
                    press => self.perf_profile.preset_preview.input(press),
                }
            }
            return;
        }
        if self.battery_details.is_some() || self.battery_retired_frame.is_some() {
            // Read-only child owns A/B and the rest of the drain, as the
            // adjacent preset child does. The hardware QAM key keeps its
            // ordinary priority and closes the entire drawer.
            if toggle {
                self.close(now);
            } else if presses.iter().any(|&(p, _)| p == Press::B) {
                // Defer restoration until paint validates the originating visit.
                self.pending = PendingInput { perf_battery_back: true, block_activate: true, ..Default::default() };
            } else if let Some(details) = self.battery_details.as_mut() {
                details.confirm |= details.presented && presses.iter().any(|&(p, _)| p == Press::A);
            }
            return;
        }
        if self.protect_decky {
            for (p, _) in presses {
                match p {
                    Press::QuickAccess => {
                        self.close(now);
                        return;
                    }
                    #[cfg(target_os = "linux")]
                    Press::B if self.section == Section::Decky && self.decky.back(&mut self.sections[self.section.index()]) => {
                        self.protect_decky_after_back();
                        return;
                    }
                    Press::B => {
                        self.close(now);
                        return;
                    }
                    _ => {}
                }
            }
            return;
        }
        for (p, keyboard) in presses {
            if matches!(p, Press::Move(Dir::Up | Dir::Down) | Press::Scroll(_)) {
                self.pending.fps_navigation_boundary = true;
            }
            // A previous edge in this same drain may have switched tabs.
            if self.shield_unaligned_tab_press(*p, now) {
                if self.closing.is_some() { return; }
                continue;
            }
            #[cfg(target_os="linux")]
            if self.section == Section::Decky && !self.help_active
                && self.decky.input(*p, self.sections[Section::Decky.index()].focus.current)
            {
                self.pending = PendingInput::default();
                continue;
            }
            match p {
                Press::Move(d @ (Dir::Left | Dir::Right))
                    if !self.steam_mode && self.active_focus().current.is_some_and(is_qa_tab) =>
                {
                    self.step_section(if *d == Dir::Left { -1 } else { 1 }, false);
                }
                Press::Move(d @ (Dir::Up | Dir::Down))
                    if self.steam_mode && self.active_focus().current.is_some_and(is_qa_tab) =>
                {
                    // Traverse the actual visible Steam rail (six stock tabs plus optional Decky).
                    self.step_section(if *d == Dir::Up { -1 } else { 1 }, true);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Press::Move(d) if !self.help_active && self.section == Section::System => {
                    // Vertical navigation must settle before a following
                    // horizontal step or confirm can modify a device.
                    self.block_navigation_activation();
                    if !matches!(self.pending.dir, Some(Dir::Up | Dir::Down)) {
                        self.pending.dir = Some(*d);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Press::B if !self.help_active && self.section == Section::System && self.controls.dismiss_mixer() => {
                    self.sections[Section::System.index()].focus.current = Some(host_controls::Panel::mixer_button_id());
                    self.pending = PendingInput { block_activate: true, ..Default::default() };
                    return;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Press::B if !self.help_active && self.section == Section::System
                    && (self.qam_output.cancel_preview() || self.controls.cancel()) => {
                    // The layer dispatches each key separately before one draw.
                    // A repeat after Back must not recreate the cancelled preview.
                    self.pending = PendingInput { cancelled_output: true, block_activate: true, ..Default::default() };
                    return;
                }
                Press::Move(d) => {
                    self.block_navigation_activation();
                    self.pending.dir = Some(*d);
                    self.pending.dir_from_pad = !*keyboard;
                }
                Press::B if !self.help_active && self.section == Section::System
                    && steam_offline_switch::cancel_surface(steam_offline_switch::Surface::QuickAccess) =>
                {
                    self.sections[Section::System.index()].focus.current = Some(qa_id("offline"));
                    self.pending = PendingInput { block_activate: true, ..Default::default() };
                    return;
                }
                Press::B if self.help_active && self.help_visit.origin().is_some() => {
                    self.queue_help_back();
                    return;
                }
                Press::B if self.steam_mode && !self.help_active && self.section == Section::Performance
                    && self.perf_profile.dismiss_launch_help() =>
                {
                    if toggle {
                        self.close(now);
                        return;
                    }
                    let state = &mut self.sections[Section::Performance.index()];
                    state.focus.current = Some(perf_profile::launch_help_id());
                    state.focus.by_pointer = false;
                    state.steam_manual_row = None;
                    // Native dispatch can deliver the remaining edges in separate calls.
                    // Neither confirm nor another Back belongs to the collapsed surface.
                    self.pending = PendingInput { perf_help_back: true, block_activate: true, ..Default::default() };
                    self.pending_sound = Some(Cue::Back);
                    return;
                }
                Press::B if self.steam_mode && !self.help_active && self.section == Section::Performance
                    && self.perf_profile.cancel_gpu_preview() =>
                {
                    if toggle { self.close(now); return; }
                    let state = &mut self.sections[Section::Performance.index()];
                    state.focus.current = Some(qa_id("perf-manual-gpu"));
                    state.focus.by_pointer = false;
                    state.steam_manual_row = None;
                    self.pending = PendingInput { perf_gpu_back: true, block_activate: true, ..Default::default() };
                    self.pending_sound = Some(Cue::Back);
                    return;
                }
                Press::A => self.pending.press = !self.pending.block_activate,
                Press::Scroll(delta) => self.pending.stick += f32::from(*delta),
                Press::Lb => self.step_section(-1, true),
                Press::Rb => self.step_section(1, true),
                #[cfg(target_os = "linux")]
                Press::B if !self.help_active && self.section == Section::Decky && self.decky.back(&mut self.sections[self.section.index()]) => {
                    self.protect_decky_after_back();
                    return;
                }
                Press::B | Press::QuickAccess => {
                    self.close(now);
                    return;
                }
                _ => {}
            }
        }
    }
}

fn qa_id(key: &str) -> Id {
    Id::unique(("bp-qa", key))
}

// No arbitrary label, endpoint name, status text, game name, or plugin
// caption enters these helpers. Values are typed render-model readbacks.
fn reader_switch(label: &str, value: bool) -> String {
    format!("{label}, {}", if value { t!("On") } else { t!("Off") })
}

fn reader_percent(label: &str, value: Option<u8>) -> Option<String> {
    value.filter(|&v| v <= 100).map(|v| format!("{label}, {v}%"))
}

fn reader_quick_settings_label(
    id: Id, model: &super::steam_ui::qam::quick_settings::QuickSettingsSectionsModel,
) -> Option<String> {
    if id == qa_id("brightness") {
        return reader_percent(t!("Brightness"), model.brightness_pct);
    }
    if id == qa_id("volume") {
        return model.volume_pct.filter(|&v| v <= 100).and_then(|v| {
            if model.volume_muted {
                Some(format!("{}, {}", t!("Volume"), t!("Muted")))
            } else {
                reader_percent(t!("Volume"), Some(v))
            }
        });
    }
    if id == qa_id("microphone") {
        return reader_percent(t!("Microphone"), model.microphone_pct);
    }
    [
        ("system-airplane", t!("Airplane mode"), model.airplane_mode),
        ("system-wifi", t!("Wi-Fi"), model.wifi_enabled),
        ("system-bluetooth", t!("Bluetooth"), model.bluetooth_enabled),
        ("night-mode", t!("Night mode"), model.night_mode),
        ("auto-scale-ui", t!("Automatically scale UI"), model.auto_scale_ui),
    ].into_iter().find(|(key, _, _)| qa_id(key) == id)
        .and_then(|(_, label, value)| value.map(|on| reader_switch(label, on)))
}

fn reader_perf_switch_label(id: Id, state: bool) -> Option<String> {
    [
        ("perf-profile-per-game", t!("Use per-game profile")),
        ("perf-profile-fps-disabled", t!("Disable Frame Limit")),
        ("perf-profile-half-rate-shading", t!("Half-rate shading")),
        ("perf-manual-gpu", t!("Manual GPU clock")),
        ("perf-profile-integer-filter", t!("Integer scaling filter")),
        ("perf-cpu-scheduler-override", t!("Game CPU scheduler override")),
        ("perf-cpu-lavd", t!("LAVD CPU scheduler")),
    ].into_iter().find(|(key, _)| qa_id(key) == id).map(|(_, label)| reader_switch(label, state))
}

fn reader_perf_static_label(id: Id) -> Option<&'static str> {
    // These production renderers have no typed value exported to this
    // module. Speak their control name alone, never caption/value_text.
    [
        ("perf-profile-overlay", t!("Performance overlay level")),
        ("perf-profile-scaling-mode", t!("Scaling mode")),
        ("perf-profile-scaling", t!("Scaling filter")),
        ("perf-gpu-mhz", t!("Manual GPU clock")),
    ].into_iter().find(|(key, _)| qa_id(key) == id).map(|(_, label)| label)
}

fn reader_fps_label(id: Id, fps: u32) -> Option<String> {
    (id == qa_id("perf-profile-fps-limit") && (24..=120).contains(&fps))
        .then(|| format!("{}, {fps} FPS", t!("FPS limit")))
}

#[test]
fn w50_reader_performance_whitelist_rejects_dynamic_or_unbounded_values() {
    assert_eq!(reader_fps_label(qa_id("perf-profile-fps-limit"), 120), Some(format!("{}, 120 FPS", t!("FPS limit"))));
    assert_eq!(reader_fps_label(qa_id("perf-profile-fps-limit"), 0), None);
    assert_eq!(reader_fps_label(qa_id("perf-profile-fps-limit"), 121), None);
    assert_eq!(reader_fps_label(qa_id("plugin-private"), 60), None);
    assert_eq!(reader_perf_switch_label(qa_id("perf-profile-per-game"), true), Some(reader_switch(t!("Use per-game profile"), true)));
    assert_eq!(reader_perf_switch_label(qa_id("friend-status"), true), None);
    assert_eq!(reader_perf_static_label(qa_id("perf-profile-overlay")), Some(t!("Performance overlay level")));
    assert_eq!(reader_perf_static_label(qa_id("perf-profile-scope")), None);
    assert_eq!(reader_perf_static_label(qa_id("perf-profile-tearing")), None);
    assert_eq!(reader_perf_static_label(qa_id("system-output")), None);
}

fn offer_qam_reader(rows: &DrawerRows<'_>, id: Id, label: &str) {
    // Keep the callback scoped to Steam's own real control. The focus
    // coordinator additionally checks the current top layer and opt-in.
    if is_steam_skin(rows.ui.ctx()) {
        super::menu::offer_presented_reader(rows.ui, rows.focus, rows.active, rows.clip, id, label);
    }
}

#[test]
fn w50_reader_quick_settings_only_typed_public_values() {
    let mut model = super::steam_ui::qam::quick_settings::QuickSettingsSectionsModel {
        brightness_pct: Some(54), can_set_brightness: true,
        volume_pct: Some(17), volume_muted: false, can_set_volume: true,
        microphone_pct: Some(75), airplane_mode: Some(false), wifi_enabled: Some(true),
        bluetooth_enabled: None, night_mode: Some(false), auto_scale_ui: Some(true),
    };
    assert_eq!(reader_quick_settings_label(qa_id("brightness"), &model), Some(format!("{}, 54%", t!("Brightness"))));
    assert_eq!(reader_quick_settings_label(qa_id("system-wifi"), &model), Some(reader_switch(t!("Wi-Fi"), true)));
    assert_eq!(reader_quick_settings_label(qa_id("system-bluetooth"), &model), None);
    assert_eq!(reader_quick_settings_label(qa_id("system-output"), &model), None);
    assert_eq!(reader_quick_settings_label(qa_id("chat-private"), &model), None);
    assert_eq!(reader_quick_settings_label(qa_id("plugin-arbitrary-label"), &model), None);
    model.microphone_pct = None;
    model.volume_muted = true;
    model.brightness_pct = Some(255);
    assert_eq!(reader_quick_settings_label(qa_id("microphone"), &model), None);
    assert_eq!(reader_quick_settings_label(qa_id("brightness"), &model), None);
    assert_eq!(reader_quick_settings_label(qa_id("volume"), &model), Some(format!("{}, {}", t!("Volume"), t!("Muted"))));
    model.volume_pct = None;
    assert_eq!(reader_quick_settings_label(qa_id("volume"), &model), None);
}

fn qa_tab_id(tab: Section) -> Id {
    Id::unique(("bp-qa-tab", tab.index()))
}

fn qa_help_tab_id() -> Id {
    Id::unique(("bp-qa-tab", "help"))
}

fn is_qa_tab(id: Id) -> bool {
    id == qa_help_tab_id() || id == qa_tab_id(Section::Media) || id == SteamRailTab::Voice.tab_id()
        || SECTIONS.iter().any(|&tab| qa_tab_id(tab) == id)
}

fn steam_drawer_theme(base: &Theme, palette: &SteamSkinPalette) -> Theme {
    let mut t = super::steam_skin_switch::steam_frame_theme(base);
    t.bg = palette.qam_panel_bg;
    t.chrome = palette.qam_panel_bg;
    t.raised = palette.value_pill_bg;
    t.surface = palette.value_pill_bg;
    t.surface_hover = palette.focus_fill;
    t.border = palette.divider_hairline;
    t.accent = palette.accent_blue;
    t.accent_2 = palette.accent_blue;
    t.text = palette.text_primary;
    t.text_dim = palette.text_secondary;
    t.text_faint = palette.text_section;
    t.on_accent = Color32::WHITE;
    t
}

/// Begin the production QAM focus frame. The legacy horizontal drawer keeps
/// its previous step semantics; only Steam uses the inner-left rail.
fn begin_quick_access_focus(
    ui: &Ui,
    focus: &mut Focus,
    steam_skin: bool,
    input: rail::RailInput<'_>,
) -> (Option<Id>, Step, bool) {
    if steam_skin {
        let frame = rail::begin_focus(ui, focus, input);
        return (frame.previous_focus, Step { item: frame.step.0, delta: frame.step.1 }, frame.entered_empty);
    }
    let previous = focus.current;
    let available = previous.filter(|id| is_qa_tab(*id)).unwrap_or(input.active_tab);
    let (nav, delta) = match input.dir.filter(|_| input.active) {
        Some(Dir::Left) => (None, -1),
        Some(Dir::Right) => (None, 1),
        other => (other, 0),
    };
    let step = Step {
        item: previous.filter(|_| focus.current_place() == Some(Place::Page)),
        delta,
    };
    focus.begin_drawer(ui, nav, input.active && input.pressed, |id| {
        if input.decky_subpage {
            is_qa_tab(id) || id == qa_id("close")
        } else {
            is_qa_tab(id) && id != available
        }
    }, false);
    (previous, step, false)
}

/// Arm Decky entry only from an already focused, currently offered rail slot.
fn decky_rail_entry_focus(
    active: bool, subpage: bool, input: &PendingInput, tabs: &[SteamRailTab], current: Option<Id>,
) -> Option<Id> {
    #[cfg(target_os = "linux")]
    {
        let decky = SteamRailTab::Decky;
        current.filter(|&id| active && !subpage && !input.block_activate && input.dir.is_none()
            && id == decky.tab_id() && tabs.contains(&decky))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (active, subpage, input, tabs, current);
        None
    }
}

fn finish_decky_rail_entry(
    focus: &mut Focus, tab: SteamRailTab, eligible: Option<Id>, queued: bool,
    activation: Option<SteamRailActivation>,
) -> Option<bool> {
    let rail = tab.tab_id();
    let confirmed = activation.is_some_and(|a| a.tab == tab && a.enter_decky_body);
    (eligible == Some(rail) && focus.current == Some(rail) && (queued || confirmed))
        .then(|| focus.end_drawer_entry(&[qa_id("decky-refresh")], rail))
}

fn initial_host_focus_candidates(
    section: Section, help_active: bool, playing: Option<AppId>, steam_tab: Option<SteamRailTab>,
) -> Vec<Id> {
    // Decide only the fallback. Focus::end preserves an existing live control,
    // a protected Decky subpage default and its same-scene fallback take precedence.
    if let Some(tab) = steam_tab && playing.is_none() {
        return vec![tab.tab_id()];
    }
    initial_focus_candidates(section, help_active, playing)
}

fn steam_rail_entry_candidates(section: Section, help_active: bool, playing: Option<AppId>) -> Vec<Id> {
    if matches!(section, Section::Performance) && !help_active && playing.is_none() {
        // Steam omits the scope heading. Its next legacy candidate, overlay-enabled,
        // is far below the view switch. Fall back to the first Page row if no hero.
        return vec![qa_id("perf-battery")];
    }
    initial_focus_candidates(section, help_active, playing)
}

fn initial_focus_candidates(section: Section, help_active: bool, playing: Option<AppId>) -> Vec<Id> {
    let mut ids = Vec::with_capacity(7);
    if playing.is_some() && !help_active && matches!(section, Section::Performance) {
        ids.push(qa_id("perf-profile-per-game"));
    }
    if let Some(id) = playing {
        ids.push(Id::unique(("bp-qa-view", id)));
    }
    if help_active {
        ids.extend(HelpEntry::ALL.map(HelpEntry::id));
        return ids;
    }
    match section {
        Section::System => {
            ids.push(qa_id("brightness"));
            ids.push(qa_id("volume"));
            ids.push(qa_id("microphone"));
            ids.push(qa_id("system-airplane"));
            ids.push(qa_id("system-wifi"));
            ids.push(qa_id("system-bluetooth"));
            ids.push(qa_id("night-mode"));
            ids.push(qa_id("auto-scale-ui"));
            ids.push(qa_id("system-battery"));
            ids.push(qa_id("fullscreen"));
            ids.push(qa_id("leave"));
        }
        Section::Performance => {
            ids.push(qa_id("perf-profile-scope"));
            ids.push(qa_id("overlay-enabled"));
            // This is a preferred *candidate*, not a focus registration.
            // Unavailable color rows are paint-only; Focus::end skips IDs
            // that were not registered and reconciles to a surviving row.
            ids.push(qa_id("display-color-preset"));
        }
        Section::Notifications => {
            ids.push(qa_id("mark-all"));
            ids.push(qa_id("notification-toasts"));
        }
        Section::Media => ids.push(qa_id("browse-soundtracks")),
        Section::Friends => {
            ids.push(qa_id("friends-page"));
        }
        #[cfg(target_os = "linux")]
        Section::Decky => {
            ids.push(qa_id("decky-refresh"));
        }
    }
    ids
}

/// Refit the shared title/rows inset to the local horizontal geometry. Keep
/// the same short-pane cap (and normal UI scale) when the rail is compressed.
#[cfg(test)]
fn steam_qam_content_pad(content_width: f32, ui_scale: f32) -> f32 {
    let nominal_body = SpMetrics::QAM_TOTAL_WIDTH - SpMetrics::QAM_RAIL_WIDTH;
    let horizontal_scale = (content_width / nominal_body).max(ui_scale);
    (steam_skin_panels::QAM_CONTENT_PAD_X * horizontal_scale).min(content_width * 0.12)
}

/// Keep the existing in-game Pages alignment. Idle ROOT provides the actual
/// chrome-bounded body directly and the native game drawer never enters here.
fn legacy_pages_qam_screen(
    full_screen: Rect,
    screen: Rect,
    raw_scale: f32,
    pixels_per_point: f32,
    ui_text_scale_pct: u8,
    high_contrast: bool,
) -> Rect {
    if high_contrast || ui_text_scale_pct != 100 {
        return screen;
    }
    if full_screen.is_positive()
        && screen.min == full_screen.min
        && (screen.width() - full_screen.width()).abs() < 1.0
        && full_screen.bottom() > screen.bottom()
    {
        let ref_s = qam::panel_paint::qam_calibrated_scale(
            full_screen, raw_scale, pixels_per_point, ui_text_scale_pct, high_contrast,
        );
        let footer_h = super::steam_ui::chrome::standard_launcher_footer_height(full_screen, ref_s);
        let bottom = (full_screen.bottom() - footer_h).max(screen.top());
        Rect::from_min_max(screen.min, pos2(screen.right(), bottom))
    } else {
        screen
    }
}

/// Single outer `<BackgroundGlass>` backdrop for Steam QAM across ALL 7 tabs
/// (`Notifications`, `Friends`, `Settings`, `Performance`, `Media`, `Help`, `Decky`)
/// and all Decky subpages (`sp.js` Mod 13434 / Mod 70240):
/// - Launcher (`!is_ingame`): invariant Gaussian glass (gated only by
///   `accessibility.high_contrast`, never by `aurora_decky_live_high_contrast`) and
///   a single `rgba(0, 0, 0, 0.70)` pure-black dim per disjoint body/footer
///   aperture. The ordinary root footer shares the body's pre-glass sample.
/// - In-game (`is_ingame`): `transparent` (no blur, no dim veil).
fn paint_steam_qam_outer_backdrop(
    painter: &egui::Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
    is_ingame: bool,
    acc_high_contrast: bool,
) {
    if is_ingame {
        return;
    }
    let glass = (!acc_high_contrast).then(|| super::menu::root_glass_sample(
        painter.ctx(), super::menu::DrawerEdge::Right, extent)).flatten();
    let glass_extent = glass.map_or(extent, |glass| glass.extent);
    super::steam_ui::modal_backdrop_gl::paint_launcher_qam_backdrop(
        painter,
        bounds,
        panel_left,
        scale,
        glass_extent,
        !acc_high_contrast,
    );
    let exposed = Rect::from_min_max(bounds.min, pos2(panel_left.min(bounds.right()), bounds.bottom()));
    if let Some(glass) = glass
        && bounds.is_finite() && panel_left.is_finite() && exposed.intersect(painter.clip_rect()).is_positive()
        && painter.opacity() >= 0.999
        && (255.0 * super::steam_ui::modal_backdrop_paint::BACKGROUND_GLASS_DIM * glass.extent).round() > 0.0 {
        super::menu::record_root_glass(painter.ctx(), glass);
    }
}

/// Paint only the visible drawer, and use its same moving edge for pointer
/// ownership. The launcher may have a shadow; the in-game exterior is clear.
fn draw_steam_qam_panel(
    ui: &Ui,
    layout: rail::QamLayout,
    palette: &SteamSkinPalette,
    s: f32,
    extent: f32,
    is_ingame: bool,
) -> bool {
    let visible = layout.visible_panel().intersect(ui.clip_rect());
    let outside = qam::panel_paint::qam_exposed_backdrop(layout.bounds, layout.panel_rect)
        .intersect(ui.clip_rect());
    let outside_clicked = if outside.is_positive() {
        let response = ui.interact(outside, qa_id("outside"), Sense::click());
        response.clicked()
            && response.interact_pointer_pos().is_some_and(|pos| pos.x < layout.panel_rect.left())
    } else {
        false
    };
    if !visible.is_positive() {
        return outside_clicked;
    }
    let edge = layout.panel_rect;
    if !is_ingame {
        // Existing narrow launcher edge fade; never add alpha outside in-game QAM.
        let mut shadow = egui::Mesh::default();
        let dark = Color32::from_black_alpha((150.0 * extent.clamp(0.0, 1.0)) as u8);
        let x0 = edge.left() - 16.0 * s;
        shadow.colored_vertex(pos2(x0, edge.top()), Color32::TRANSPARENT);
        shadow.colored_vertex(edge.left_top(), dark);
        shadow.colored_vertex(edge.left_bottom(), dark);
        shadow.colored_vertex(pos2(x0, edge.bottom()), Color32::TRANSPARENT);
        shadow.add_triangle(0, 1, 2);
        shadow.add_triangle(0, 2, 3);
        ui.painter().with_clip_rect(layout.bounds).add(shadow);
    }
    let p = ui.painter().with_clip_rect(visible);
    p.rect_filled(layout.content_pane, 0.0, palette.qam_panel_bg);
    p.rect_filled(layout.rail_rect, 0.0, palette.qam_rail_bg);
    p.line_segment(
        [pos2(layout.divider_x, edge.top()), pos2(layout.divider_x, edge.bottom())],
        Stroke::new(1.0 * s, palette.qam_rail_divider),
    );
    // Publish the pixels actually painted, not a requested tab or a
    // settled width. Opening, reversal and B-close all use this moving edge.
    if ui.is_rect_visible(visible) && !ui.is_sizing_pass() && ui.opacity() > 0.0 {
        crate::shell::reserve_qam_panel_rect(ui.ctx(), visible);
    }
    ui.interact(visible, qa_id("panel"), Sense::click());
    outside_clicked
}

#[test]
fn w50_qam_panel_toast_receipt_tracks_actual_moving_clip_and_retires_after_close() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let palette = SteamSkinPalette::steam_deck_dark();
    let matrix = [(100, 1.0, 0.25), (100, 1.0, 1.0), (150, 1.0, 1.0),
        (130, 2.0, 0.4), (130, 2.0, 0.1)];
    for (index, (text, ppp, extent)) in matrix.into_iter().enumerate() {
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(index as f64 + 1.0), ..Default::default()
        }, |ui| {
            assert!(crate::shell::painted_qam_panel_rect(ui.ctx()).is_none());
            let (layout, s) = rail::compute_calibrated_qam_layout(
                screen, 1.90, ppp, text, false, extent, false);
            let visible = layout.visible_panel().intersect(ui.clip_rect());
            assert!(visible.is_positive());
            draw_steam_qam_panel(ui, layout, &palette, s, extent, false);
            assert_eq!(crate::shell::painted_qam_panel_rect(ui.ctx()), Some(visible.intersect(ui.ctx().content_rect())));
        });
        out.textures_delta.clear();
    }
    // B finished retracting: no panel is drawn in this next pass, and no
    // previous open/reversing/closing stamp can keep displacing a notice.
    let mut out = ctx.run_ui(egui::RawInput {
        screen_rect: Some(screen), time: Some(6.0), ..Default::default()
    }, |ui| assert!(crate::shell::painted_qam_panel_rect(ui.ctx()).is_none()));
    out.textures_delta.clear();
}

/// A closing in-game shell has no exterior paint. Retire the surface only
/// once its actual visible strip no longer covers a physical pixel centre.
fn steam_qam_retracted(closing: bool, layout: rail::QamLayout, ppp: f32) -> bool {
    let visible = layout.visible_panel();
    closing && ppp.is_finite() && ppp > 0.0
        && (!visible.is_positive() || visible.width() * ppp < 0.5)
}

// Pending backend reads also send completion events. This slow, bounded fallback
// covers the race between poll and rendering without occupying every vsync.
fn qam_wake_delay(animating: bool, poll_pending: bool) -> Option<Duration> {
    if animating { Some(Duration::from_millis(16)) }
    else if poll_pending { Some(Duration::from_millis(100)) } else { None }
}

fn qam_close_settle_delay(retired_this_frame: bool, layer: bool) -> Option<Duration> {
    (retired_this_frame && !layer).then_some(Duration::from_millis(16))
}

#[test]
fn w52_qam_reversal_preserves_native_tab_and_fences_old_input() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let mut drawer = QuickAccess::new(1.0, Section::Notifications);
    drawer.steam_mode = true;
    let row = qa_id("w52-qam-notification");
    drawer.active_focus_mut().current = Some(row);
    let visit = drawer.visit;
    drawer.close(2.0);
    let now = 2.0 + f64::from(OPEN_SECS) * 0.23;
    let (before, animating) = drawer.position(now, false).unwrap();
    assert!(animating && (0.0..1.0).contains(&before));

    drawer.input(&[(Press::B, false)], now);
    assert!(drawer.is_closing(), "native Back alone cannot reopen");
    drawer.input(&[(Press::QuickAccess, false)], now);
    assert!(!drawer.is_closing());
    assert_eq!(drawer.position(now, false), Some((before, true)));
    assert_eq!(drawer.position(now, true), Some((1.0, false)));
    assert_eq!(drawer.section, Section::Notifications);
    assert_eq!(drawer.active_focus().current, Some(row));
    assert_ne!(drawer.visit, visit, "closing input receipts cannot be replayed");
    for ppp in [1.0, 1.25, 1.5] {
        for native in [false, true] {
            let after = drawer.position(now, false).unwrap().0;
            let layout = |extent| rail::compute_calibrated_qam_layout(screen, 1.0, ppp, 100, false, extent, native).0;
            assert_eq!(layout(before).panel_rect, layout(after).panel_rect);
        }
    }

    let point = pos2(20.0, 20.0);
    let pointer = |pressed| egui::Event::PointerButton {
        pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
    };
    for (i, events) in [
        vec![egui::Event::PointerMoved(point), pointer(true)],
        vec![pointer(false)],
        vec![],
    ].into_iter().enumerate() {
        drawer.input(&[(Press::B, false), (Press::A, false), (Press::Move(Dir::Down), false)], now);
        assert!(!drawer.is_closing() && !drawer.pending.press && drawer.pending.dir.is_none());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            assert!(drawer.fence_reopen_paint(ui.ctx()), "held, released, and first neutral frames are fenced");
        });
        out.textures_delta.clear(); // Input fixture only; no texture renderer.
        assert_eq!(drawer.reopening_input, i < 2);
    }
    let again = now + f64::from(OPEN_SECS) * 0.2;
    assert!(drawer.position(again, false).unwrap().0 > before);
    drawer.input(&[(Press::B, false)], again);
    assert!(drawer.is_closing(), "a fresh Back owns the drawer after the neutral paint");
    assert_eq!(drawer.position(again, true), None, "instant close has no tail");
    let next = again + f64::from(OPEN_SECS) * 0.1;
    let interrupted = drawer.position(next, false).unwrap().0;
    drawer.open_to(Section::System, next);
    assert_eq!(drawer.section, Section::System, "explicit launcher opens still select their requested tab");
    assert_eq!(drawer.position(next, false), Some((interrupted, true)));
    assert_eq!(drawer.position(next + 1.0, false), Some((1.0, false)));
}

#[test]
fn launcher_chrome_rejects_preview_protected_and_closing_drawer() {
    let mut drawer = QuickAccess::new(1.0, Section::System);
    assert!(drawer.ordinary_launcher_chrome());
    drawer.protect_decky = true;
    assert!(!drawer.ordinary_launcher_chrome());
    drawer.protect_decky = false;
    drawer.stop.0 = Some(StopReview { key: test_stop_key(42), route: GameStopReview::Legacy,
        expires: 2.0, opened_frame: 1, presented: None });
    assert!(!drawer.ordinary_launcher_chrome());
    drawer.stop.0 = None;
    drawer.select(Section::Performance);
    drawer.perf_profile.preset_preview.open(1);
    assert!(!drawer.ordinary_launcher_chrome());
    drawer.perf_profile.preset_preview.dismiss();
    drawer.pending.preset_back = true;
    assert!(!drawer.ordinary_launcher_chrome());
    drawer.pending.preset_back = false;
    drawer.close(2.0);
    assert!(!drawer.ordinary_launcher_chrome());
    #[cfg(target_os = "linux")]
    {
        // The constructor omits Decky unless the dedicated session is active.
        // Exercise the chrome gate with the section the real Odin runner uses.
        let mut decky = QuickAccess::new(1.0, Section::System);
        decky.section = Section::Decky;
        assert!(decky.ordinary_launcher_chrome());
        decky.decky.enter_manage_for_test(&mut decky.sections[Section::Decky.index()]);
        assert!(!decky.ordinary_launcher_chrome());
    }
}

#[test]
fn w52_full_battery_child_owns_back_drain_and_restores_same_hero_only() {
    let mut drawer = QuickAccess::new(0.0, Section::Performance);
    let now = std::time::Instant::now();
    let viewport = egui::ViewportId::ROOT;
    let scope = (QamPresetFrameScope {
        owner: 1, launch_epoch: 2, playing: None, revision: 1, page_epoch: 1,
        wake_epoch: 1, viewport,
    }, drawer.visit, (2, 1));
    let state = Section::Performance.index();
    let hero = qa_id("perf-battery");
    let elsewhere = qa_id("perf-profile-overlay");
    drawer.sections[state].focus.current = Some(elsewhere);
    drawer.battery_details = Some(QamBatteryDetails {
        scope, source: perf_status::FullBatterySource::Snapshot(now),
        focus: Focus::default(), presented: false, confirm: false,
    });
    drawer.input(&[(Press::A, false)], 0.5);
    assert!(!drawer.battery_details.as_ref().unwrap().confirm && !drawer.pending.press);
    drawer.battery_details.as_mut().unwrap().presented = true;
    drawer.input(&[(Press::B, false)], 0.6);
    drawer.input(&[(Press::A, false), (Press::B, false)], 0.6);
    assert!(drawer.pending.perf_battery_back);
    assert!(!drawer.pending.press && !drawer.battery_details.as_ref().unwrap().confirm);
    assert_eq!(drawer.sections[state].focus.current, Some(elsewhere), "restore waits for scoped paint");
    drawer.close_battery_details(true, Some((viewport, 7)));
    assert_eq!(drawer.sections[state].focus.current, Some(hero));
    assert!(drawer.battery_details.is_none() && drawer.closing.is_none());
    drawer.input(&[(Press::B, false), (Press::A, false)], 0.6);
    assert!(!drawer.pending.press && drawer.closing.is_none());
    drawer.pending = PendingInput::default();
    drawer.battery_retired_frame = None;
    drawer.sections[state].focus.current = Some(elsewhere);
    drawer.battery_details = Some(QamBatteryDetails {
        scope, source: perf_status::FullBatterySource::Snapshot(now),
        focus: Focus::default(), presented: true, confirm: false,
    });
    drawer.close_battery_details(false, Some((viewport, 8)));
    assert_eq!(drawer.sections[state].focus.current, Some(elsewhere), "different visit cannot steal focus");
}

#[test]
fn preset_preview_back_leaves_drawer_and_blocks_same_drain_confirm() {
    for split in [false, true] {
        let mut drawer = QuickAccess::new(1.0, Section::Performance);
        drawer.steam_mode = true;
        let row = qa_id("perf-armada-profile");
        drawer.sections[Section::Performance.index()].focus.current = Some(row);
        drawer.sections[Section::Performance.index()].scroll.pos = 116.0;
        drawer.perf_profile.preset_preview.open(1);
        drawer.input(&[(Press::Move(Dir::Down), false), (Press::A, false), (Press::Rb, false)], 2.0);
        assert!(drawer.perf_profile.preset_preview.is_open());
        assert_eq!(drawer.section, Section::Performance);
        assert!(drawer.pending.dir.is_none() && !drawer.pending.press);
        let edges = [(Press::B, true), (Press::B, false), (Press::A, false),
            (Press::Move(Dir::Right), false), (Press::Rb, false)];
        if split {
            for edge in edges { drawer.input(&[edge], 2.1); }
        } else {
            drawer.input(&edges, 2.1);
        }
        assert!(!drawer.perf_profile.preset_preview.is_open());
        assert!(drawer.preset_owns_input(), "the dismissal paint must remain inert");
        assert!(drawer.closing.is_none() && !drawer.pending.press && drawer.pending.dir.is_none());
        assert_eq!(drawer.section, Section::Performance);
        assert_eq!(drawer.active_focus().current, Some(row));
        assert_eq!(drawer.sections[Section::Performance.index()].scroll.pos, 116.0);
        assert!(std::mem::take(&mut drawer.pending).preset_back);
        assert!(!drawer.preset_owns_input());
        drawer.input(&[(Press::B, false)], 2.2);
        assert!(drawer.closing.is_some(), "a fresh Back still closes QAM");
    }
}

#[test]
fn w18_qam_preset_frame_uses_modal_painter_preserves_parent_and_retires_click() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 720.0));
    let mut drawer = QuickAccess::new(0.0, Section::Performance);
    drawer.steam_mode = true;
    let row = qa_id("perf-armada-profile");
    let parent = &mut drawer.sections[Section::Performance.index()];
    parent.focus.current = Some(row);
    parent.scroll.pos = 115.0;
    let labels = ["Synthetic Eco", "Synthetic Balanced", "Synthetic Performance"];
    let click = |pressed| egui::Event::PointerButton {
        pos: pos2(24.0, 24.0),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut normal_frames = 0;
    drawer.perf_profile.preset_preview.open(1);
    fn paints_label(shape: &egui::Shape, label: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.text() == label,
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| paints_label(shape, label)),
            _ => false,
        }
    }
    for (index, events) in [vec![], vec![egui::Event::PointerMoved(pos2(24.0, 24.0)), click(true)], vec![click(false)]].into_iter().enumerate() {
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + index as f64 * 0.2), events, ..Default::default() }, |ui| {
            if !drawer.paint_preset_frame(ui, screen, 1.0, labels) { normal_frames += 1; }
            if index == 2 {
                assert!(!drawer.perf_profile.preset_preview.is_open(), "outside release is terminal");
                // A legacy cancellation returns before painting; extra passes
                // still belong to this dismissed modal, never the QAM below.
                assert!(drawer.paint_preset_frame(ui, screen, 1.0, labels));
                drawer.input(&[(Press::A, false), (Press::Rb, false)], 1.4);
                assert!(!drawer.pending.press && drawer.section == Section::Performance);
            }
        });
        if index < 2 {
            assert!(drawer.perf_profile.preset_preview.is_open());
            for label in labels {
                assert!(output.shapes.iter().any(|shape| paints_label(&shape.shape, label)),
                    "actual dropdown painter must paint {label} while open");
            }
        }
        output.textures_delta.clear();
    }
    assert_eq!(normal_frames, 0, "outside release is still modal-owned");
    assert!(!drawer.perf_profile.preset_preview.is_open());
    assert!(drawer.pending.block_activate);
    assert_eq!(drawer.active_focus().current, Some(row));
    assert_eq!(drawer.sections[Section::Performance.index()].scroll.pos, 115.0);
    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.6), ..Default::default() }, |ui| {
        assert!(!drawer.paint_preset_frame(ui, screen, 1.0, labels), "fresh frame returns to the parent");
    });
    output.textures_delta.clear();
    assert!(!drawer.preset_owns_input());
    assert_eq!(drawer.active_focus().current, Some(row));
    assert_eq!(drawer.sections[Section::Performance.index()].scroll.pos, 115.0);
}

#[cfg(test)]
fn w52_preset_presentation_fixture(deadline:std::time::Instant)->QuickAccess {
    let mut drawer=QuickAccess::new(0.0,Section::Performance);
    drawer.steam_mode=true;
    let parent=&mut drawer.sections[Section::Performance.index()];
    parent.focus.current=Some(qa_id("perf-armada-profile"));
    parent.scroll.pos=115.0;
    parent.scroll.target=115.0;
    drawer.body_input_gate=QamBodyInputGate::default();
    let scope=QamPresetFrameScope{owner:7,launch_epoch:1,playing:None,
        revision:1,page_epoch:1,wake_epoch:current_wake_epoch(),viewport:egui::ViewportId::ROOT};
    drawer.perf_profile.preset_preview.open_presentation_fixture(1,deadline,scope.wake_epoch);
    drawer.preset_frame_scope=Some(scope);
    drawer.remember_preset_parent(scope);
    drawer
}

#[cfg(test)]
fn w52_preset_paint(
    drawer:&mut QuickAccess,ctx:&egui::Context,time:f64,screen:Rect,
    focused:bool,allowed:bool,
)->(Option<(Id,Rect,String)>,Vec<super::focus::reader::Effect>) {
    use super::focus::reader::{self,Layer,Scope};
    let labels=super::system::armada_power::ArmadaPowerProfile::ALL
        .map(|preset|preset.label(i18n::language()));
    let scope=Scope{owner:7,login:1,visit:1,layer:Layer::Qam};
    let mut final_focus=None;
    let mut effects=Vec::new();
    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),focused,
        ..Default::default()},|ui|{
        reader::begin(ui.ctx(),true);
        reader::begin_layer(ui.ctx(),Some(scope));
        // A parent offer from below must never be selected through this modal.
        reader::offer_reader_label(ui.ctx(),qa_id("perf-armada-profile"),true,"Covered parent");
        assert!(drawer.paint_preset_frame_scoped(ui,screen,1.0,labels,allowed));
        final_focus=drawer.preset_presented().map(|p|(p.id,p.rect,p.reader_label()));
        let effective=drawer.active_focus();
        if let Some((id,rect,_))=&final_focus {
            assert_eq!(effective.current,Some(*id));
            assert_eq!(effective.reader_visible_focus(ui.ctx()),Some(*id));
            let (_,qa_id,qa_rect,_)=drawer.qa_snapshot();
            assert_eq!((qa_id,qa_rect),(Some(*id),Some(*rect)));
            let footer=drawer.footer_scope(ui.ctx());
            assert_eq!((footer.row,footer.target_rect()),(Some(*id),Some(*rect)));
        } else {
            let (_,qa_id,qa_rect,_)=drawer.qa_snapshot();
            assert_eq!((qa_id,qa_rect),(None,None));
            assert_eq!(drawer.footer_scope(ui.ctx()).target_rect(),None);
            if drawer.perf_profile.preset_preview.is_open() {assert_eq!(effective.current,None);}
        }
        let logical=effective.current;
        let visible=effective.reader_visible_focus(ui.ctx());
        effects.push(reader::select_public(ui.ctx(),allowed.then_some(scope),logical,visible));
        effects.push(reader::end(ui.ctx(),focused));
    });
    out.textures_delta.clear();
    (final_focus,effects)
}

#[test]
fn w52_preset_presented_focus_reader_footer_qa_and_back_share_actual_rows() {
    use super::focus::reader::Effect;
    let ctx=egui::Context::default();
    ui::install_fonts(&ctx);
    let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1024.0,720.0));
    let mut drawer=w52_preset_presentation_fixture(std::time::Instant::now()+std::time::Duration::from_secs(60));
    let labels=super::system::armada_power::ArmadaPowerProfile::ALL
        .map(|preset|preset.label(i18n::language()));
    assert!(drawer.preset_presented().is_none());
    let mut spoke=Vec::new();
    let mut result=None;
    for frame in 0..6 {
        let (proof,effects)=w52_preset_paint(&mut drawer,&ctx,1.0+frame as f64*0.25,screen,true,true);
        if frame==0 {assert!(proof.is_none(),"first unsettled paint is not a witness");}
        result=proof;
        spoke.extend(effects.into_iter().filter_map(|e|match e {Effect::Speak(s)=>Some(s),_=>None}));
    }
    let selected=format!("{}, {}",labels[1],t!("Selected"));
    let (id,rect,label)=result.expect("actual fully painted selected option");
    assert_eq!(id,Id::unique(("sp-dropdown-opt","",1usize)));
    assert!(screen.contains_rect(rect));
    assert_eq!(label,selected);
    assert_eq!(spoke,vec![selected],"actual Reader deduplicates stable paints and never reads parent");
    let old_footer=drawer.footer_scope(&ctx);
    for (index,label) in [(2usize,labels[2]),(3usize,t!("Cancel"))] {
        drawer.input(&[(Press::Move(Dir::Down),false)],3.0+index as f64);
        assert!(drawer.qa_snapshot().1.is_none(),"input retires the previous witness before paint");
        let mut result=None;
        let mut spoke=Vec::new();
        for frame in 0..4 {
            let (proof,effects)=w52_preset_paint(&mut drawer,&ctx,4.0+index as f64+frame as f64*0.2,screen,true,true);
            result=proof;
            spoke.extend(effects.into_iter().filter_map(|e|match e {Effect::Speak(s)=>Some(s),_=>None}));
        }
        let (id,_,actual)=result.expect("real child option remains visible");
        assert_eq!((id,actual),(Id::unique(("sp-dropdown-opt","",index)),label.to_owned()));
        assert_eq!(spoke,vec![label.to_owned()]);
        assert_ne!(drawer.footer_scope(&ctx),old_footer,"old held footer cannot target a different option");
    }
    let parent=qa_id("perf-armada-profile");
    drawer.input(&[(Press::B,false),(Press::A,false)],9.0);
    assert!(!drawer.perf_profile.preset_preview.is_open());
    assert!(drawer.preset_owns_input());
    assert!(drawer.qa_snapshot().1.is_none());
    assert!(drawer.footer_scope(&ctx).target_rect().is_none());
    assert_eq!(drawer.active_focus().current,Some(parent));
    assert_eq!(drawer.sections[Section::Performance.index()].scroll.pos,115.0);
    assert!(drawer.closing.is_none() && !drawer.pending.press);
}

#[test]
fn w52_preset_presented_retires_cover_parent_scope_focus_and_expiry() {
    use super::focus::reader::Effect;
    let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1024.0,720.0));
    for loss in 0..5 {
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        let mut drawer=w52_preset_presentation_fixture(std::time::Instant::now()+std::time::Duration::from_secs(60));
        for i in 0..5 {let _=w52_preset_paint(&mut drawer,&ctx,1.0+i as f64*0.25,screen,true,true);}
        assert!(drawer.preset_presented().is_some());
        match loss {
            0=>drawer.sections[Section::Performance.index()].focus.current=Some(qa_id("perf-battery")),
            1=>drawer.preset_frame_scope.as_mut().unwrap().launch_epoch+=1,
            2=>drawer.sections[Section::Performance.index()].scroll.target+=1.0,
            4=>{
                let future=current_wake_epoch().wrapping_add(1);
                drawer.preset_parent.as_mut().unwrap().scope.wake_epoch=future;
                drawer.preset_frame_scope.as_mut().unwrap().wake_epoch=future;
            }
            _=>{}
        }
        let (proof,effects)=w52_preset_paint(&mut drawer,&ctx,3.0,screen,true,loss!=3);
        assert!(proof.is_none());
        assert!(!effects.iter().any(|effect|matches!(effect,Effect::Speak(_))));
        assert!(drawer.preset_parent.is_none(),"old presentation cannot be regained by an ABA parent");
    }
    let ctx=egui::Context::default();
    ui::install_fonts(&ctx);
    let mut drawer=w52_preset_presentation_fixture(std::time::Instant::now()+std::time::Duration::from_secs(60));
    for i in 0..5 {let _=w52_preset_paint(&mut drawer,&ctx,1.0+i as f64*0.25,screen,true,true);}
    assert!(drawer.preset_presented().is_some());
    let (lost,effects)=w52_preset_paint(&mut drawer,&ctx,3.0,screen,false,true);
    assert!(lost.is_none() && !effects.iter().any(|effect|matches!(effect,Effect::Speak(_))));
    let mut expired=w52_preset_presentation_fixture(std::time::Instant::now()-std::time::Duration::from_secs(1));
    let expired_ctx=egui::Context::default();
    ui::install_fonts(&expired_ctx);
    assert!(w52_preset_paint(&mut expired,&expired_ctx,1.0,screen,true,true).0.is_none());
    assert!(!expired.perf_profile.preset_preview.is_open());
}

#[test]
fn w52_preset_presented_rejects_wheel_and_partial_actual_hit_clip() {
    let ctx=egui::Context::default();
    ui::install_fonts(&ctx);
    let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1024.0,720.0));
    let mut drawer=w52_preset_presentation_fixture(std::time::Instant::now()+std::time::Duration::from_secs(60));
    for i in 0..5 {let _=w52_preset_paint(&mut drawer,&ctx,1.0+i as f64*0.25,screen,true,true);}
    let rect=drawer.preset_presented().expect("prior actual full row").rect;
    let labels=super::system::armada_power::ArmadaPowerProfile::ALL
        .map(|preset|preset.label(i18n::language()));
    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(3.0),events:vec![
        egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Point,delta:vec2(0.0,-20.0),
            phase:egui::TouchPhase::Move,source:egui::MouseWheelSource::Unknown,modifiers:egui::Modifiers::NONE}
    ],..Default::default()},|ui|{
        assert!(drawer.paint_preset_frame_scoped(ui,screen,1.0,labels,true));
        assert!(drawer.preset_presented().is_none());
        assert!(drawer.footer_scope(ui.ctx()).target_rect().is_none());
    });
    out.textures_delta.clear();
    for i in 0..4 {
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(4.0+i as f64*0.25),
            ..Default::default()},|ui|{
            ui.set_clip_rect(Rect::from_min_max(screen.min,pos2(rect.center().x,screen.bottom())));
            assert!(drawer.paint_preset_frame_scoped(ui,screen,1.0,labels,true));
            assert!(drawer.preset_presented().is_none(),"partial option paint is not a full effective focus");
            assert!(drawer.qa_snapshot().1.is_none());
        });
        out.textures_delta.clear();
    }
}

#[test]
fn preset_preview_return_keeps_the_dedicated_quick_access_close() {
    let edges = [(Press::B, false), (Press::QuickAccess, false)];
    for split in [false, true] {
        let mut drawer = QuickAccess::new(1.0, Section::Performance);
        drawer.steam_mode = true;
        drawer.perf_profile.preset_preview.open(1);
        if split {
            for edge in edges { drawer.input(&[edge], 2.1); }
        } else {
            drawer.input(&edges, 2.1);
        }
        assert!(drawer.closing.is_some());
        assert!(!drawer.preset_owns_input());
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn p08_receipt_frame_shield_protects_individually_dispatched_suffix_edges() {
    let mut drawer = QuickAccess::new(1.0, Section::System);
    let section = drawer.section;
    drawer.receipt_text_shield = true; // authority retired before any of these edges
    for press in [Press::B, Press::A, Press::Rb, Press::Move(Dir::Down)] {
        drawer.input(&[(press, false)], 2.0);
        assert_eq!(drawer.section, section);
        assert!(!drawer.pending.press && drawer.pending.dir.is_none());
        assert!(drawer.closing.is_none());
    }
    drawer.receipt_text_shield = false; // next independent input frame
    drawer.input(&[(Press::Rb, false)], 3.0);
    assert_ne!(drawer.section, section);
    drawer.receipt_text_shield = true;
    drawer.input(&[(Press::QuickAccess, true)], 4.0);
    assert!(drawer.closing.is_some()); // preserve the actual global QAM close
}

#[test]
fn only_the_frame_that_retires_a_root_drawer_wakes_background_focus() {
    assert_eq!(qam_close_settle_delay(true, false), Some(Duration::from_millis(16)));
    assert_eq!(qam_close_settle_delay(false, false), None);
    assert_eq!(qam_close_settle_delay(true, true), None);
    assert_eq!(qam_close_settle_delay(false, true), None);
}


#[test]
fn w52_qam_voice_tab_stays_conditional_and_keeps_stock_back_at_100_and_150() {
    use model::voice::{CallTarget, VoiceCallScope, VoiceSessionScope};
    let mut drawer = QuickAccess::new(0.0, Section::Friends);
    drawer.steam_mode = true;
    let stock = drawer.steam_rail_tabs().to_vec();
    let tab = SteamRailTab::Voice;
    assert!(!stock.contains(&tab));
    drawer.select_steam_tab(tab);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Friends);
    let session = VoiceSessionScope { account: model::account_to_steam_id(1), epoch: 7 };
    let current = VoiceCallScope { session, generation: 9, target: CallTarget::Room {group: 20, room: 31} };
    drawer.sync_voice_view(Some(voice::View::Call(current)));
    let tabs = drawer.steam_rail_tabs();
    assert_eq!(tabs.iter().copied().filter(|&t| t != tab).collect::<Vec<_>>(), stock);
    #[cfg(target_os = "linux")]
    if stock.contains(&SteamRailTab::Decky) {
        assert_eq!(tabs.last(), Some(&SteamRailTab::Decky));
    }
    for pct in [100, 150] {
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(1920., 1080.));
        let (layout, scale) = rail::compute_calibrated_qam_layout(screen, 1.0, 1.0, pct, false, 1., true);
        let slots = rail::compute_calibrated_rail_slots(layout.rail_rect, tabs, scale);
        assert_eq!(slots.len(), tabs.len());
        assert!(slots.iter().all(|slot| slot.rect.is_positive() && layout.rail_rect.contains_rect(slot.rect)));
        assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() <= pair[1].rect.top() + 0.01));
    }
    drawer.select_steam_tab(tab);
    assert_eq!(drawer.active_focus().current, Some(tab.tab_id()));
    assert!(drawer.body_input_gate.blocked());
    drawer.sync_voice_view(Some(voice::View::Call(VoiceCallScope { generation: 10, ..current })));
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Friends);
    assert_eq!(drawer.active_focus().current, Some(SteamRailTab::Friends.tab_id()));
    assert!(!drawer.pending.press);
    drawer.select_steam_tab(tab);
    drawer.input(&[(Press::B, false)], 1.0);
    assert!(drawer.closing.is_some());
    assert!(drawer.voice_dispatch_frame.is_none());
    drawer.sync_voice_view(None);
    assert_eq!(drawer.steam_rail_tabs(), stock.as_slice());
}

#[cfg(test)]
fn visible_rail_ids(count: usize) -> &'static [Id] {
    static IDS: std::sync::LazyLock<[Id; STEAM_RAIL_TABS.len()]> =
        std::sync::LazyLock::new(|| std::array::from_fn(|i| STEAM_RAIL_TABS[i].tab_id()));
    &IDS[..count]
}

#[test]
fn settled_qam_has_no_timer_and_visible_focus_order_is_stable() {
    assert_eq!(qam_wake_delay(false, false), None);
    assert_eq!(qam_wake_delay(false, true), Some(Duration::from_millis(100)));
    assert_eq!(qam_wake_delay(true, true), Some(Duration::from_millis(16)));
    for count in 1..=STEAM_RAIL_TABS.len() {
        assert!(visible_rail_ids(count).iter().copied().eq(STEAM_RAIL_TABS[..count].iter().map(|t| t.tab_id())));
    }
}

#[test]
fn w113_qam_mt26_direction_deadline_and_exact_endpoints() {
    for down in [true, false] {
        let sign = if down { 1.0 } else { -1.0 };
        let (old_at_start, new_at_start) = qam_tab_poses(0.0, down);
        assert_eq!(old_at_start, Some(QamTabPose::SETTLED));
        assert_eq!(new_at_start, QamTabPose { y_fraction: sign * 0.12, alpha: 0.0 });
        let (old_inside, new_inside) = qam_tab_poses(0.040, down);
        let old_inside = old_inside.unwrap();
        assert!(old_inside.y_fraction * sign < 0.0);
        assert!(old_inside.y_fraction.abs() < 0.08 && (0.0..1.0).contains(&old_inside.alpha));
        assert_eq!(new_inside.alpha, 0.0);
        assert_eq!(qam_tab_poses(0.080, down), (None, new_at_start));
        let (_, new_inside) = qam_tab_poses(0.240, down);
        assert!(new_inside.y_fraction * sign > 0.0);
        assert!(new_inside.y_fraction.abs() < 0.12 && (0.0..1.0).contains(&new_inside.alpha));
        assert_eq!(qam_tab_poses(0.400, down), (None, QamTabPose::SETTLED));
    }
    for bad in [f64::NAN, f64::NEG_INFINITY, f64::INFINITY, -0.1, 1.0] {
        assert_eq!(qam_tab_poses(bad, true), (None, QamTabPose::SETTLED));
    }
}

#[test]
fn w113_qam_mt26_replays_shapes_only_with_fixed_viewport() {
    let clip = Rect::from_min_max(pos2(10.0, 20.0), pos2(110.0, 120.0));
    let rect = Rect::from_min_max(pos2(15.0, 42.0), pos2(105.0, 64.0));
    let shape = egui::Shape::rect_filled(rect, 0.0, Color32::WHITE);
    let callback = egui::Shape::Callback(egui::PaintCallback {
        rect,
        callback: std::sync::Arc::new(()),
    });
    assert!(!qam_shape_can_replay(&callback));
    assert!(!qam_shape_can_replay(&egui::Shape::Vec(vec![callback.clone()])));
    let outgoing = QamTabPaint {
        clip,
        shapes: vec![egui::epaint::ClippedShape::new(clip, shape.clone())],
    };
    let mut list = egui::layers::PaintList::default();
    list.add(clip, shape.clone()); // shell geometry outside the replay range
    qam_replay_outgoing(&mut list, &outgoing, clip, QamTabPose { y_fraction: 0.08, alpha: 0.5 });
    let entries: Vec<_> = list.all_entries().collect();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].shape, shape);
    assert_eq!(entries[1].clip_rect, clip.translate(vec2(0.0, 8.0)).intersect(clip));
    let egui::Shape::Rect(pose) = &entries[1].shape else { panic!("expected native rect"); };
    assert_eq!(pose.rect, rect.translate(vec2(0.0, 8.0)));
    assert_eq!(pose.fill, Color32::WHITE.gamma_multiply(0.5));
    assert_eq!(outgoing.shapes[0].shape, shape); // frozen source is not modified
    let mut protected = egui::epaint::ClippedShape::new(clip, callback);
    let original = protected.clone();
    qam_apply_tab_pose(&mut protected, clip, QamTabPose { y_fraction: -0.12, alpha: 0.0 });
    assert_eq!(protected, original);
}

#[test]
fn w112_qam_replay_never_overlaps_current_decky_header_or_download_banner() {
    let old = Rect::from_min_max(pos2(10.0, 20.0), pos2(200.0, 250.0));
    let header = Rect::from_min_max(pos2(10.0, 20.0), pos2(200.0, 50.0));
    let body_shape = egui::Shape::rect_filled(old, 0.0, Color32::WHITE);
    let outgoing = QamTabPaint {
        clip: old,
        shapes: vec![
            egui::epaint::ClippedShape::new(header, egui::Shape::rect_filled(header, 0.0, Color32::RED)),
            egui::epaint::ClippedShape::new(old, body_shape.clone()),
        ],
    };
    // A normal tab has a visible outer header; Decky uses a different body
    // top. A newly pinned download changes it again. Both directions retain
    // the outgoing offset, but cannot paint into either current excluded band.
    for current in [
        Rect::from_min_max(pos2(10.0, 85.0), pos2(200.0, 250.0)),
        Rect::from_min_max(pos2(14.0, 150.0), pos2(190.0, 240.0)),
    ] {
        for y_fraction in [-0.08, 0.08] {
            let pose = QamTabPose { y_fraction, alpha: 0.5 };
            let mut list = egui::layers::PaintList::default();
            qam_replay_outgoing(&mut list, &outgoing, current, pose);
            let entries: Vec<_> = list.all_entries().collect();
            assert_eq!(entries.len(), 1, "retired title band must not replay");
            let moved = old.translate(vec2(0.0, old.height() * y_fraction));
            assert_eq!(entries[0].clip_rect, moved.intersect(old).intersect(current));
            assert!(entries[0].clip_rect.top() >= current.top());
            let egui::Shape::Rect(shape) = &entries[0].shape else { panic!("expected body rect"); };
            assert_eq!(shape.rect, moved);
        }
    }
    let mut list = egui::layers::PaintList::default();
    qam_replay_outgoing(&mut list, &outgoing, Rect::NOTHING, QamTabPose::SETTLED);
    assert!(list.all_entries().next().is_none());
    assert_eq!(outgoing.shapes[1].shape, body_shape);
}

#[test]
fn w112_qam_body_gate_blocks_repeated_confirm_until_aligned_paint_and_retargets() {
    let mut drawer = QuickAccess::new(0.0, Section::System);
    drawer.steam_mode = true;
    drawer.input(&[(Press::Rb, false), (Press::A, false)], 1.0);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Performance);
    assert!(drawer.body_input_gate.blocked());
    for elapsed in [0.0, 0.04, 0.08, 0.24, 0.399] {
        let _ = std::mem::take(&mut drawer.pending);
        for press in [Press::A, Press::Move(Dir::Right), Press::Scroll(1)] {
            drawer.input(&[(press, false)], 1.0 + elapsed);
        }
        assert!(!drawer.pending.press && drawer.pending.dir.is_none() && drawer.pending.stick == 0.0);
        // The motion deadline, not rounding of the curve's final alpha,
        // determines whether a slide still owns the visual transform.
        drawer.body_input_gate.presented(SteamRailTab::Performance, elapsed >= QAM_TAB_WINDOW, true, false);
        assert!(drawer.body_input_gate.blocked());
    }

    // Rapid shoulder/rail navigation works and an older presentation cannot
    // release the new visit's latch. Even past the nominal deadline, a
    // missing/occluded frame does not admit confirm.
    drawer.input(&[(Press::Rb, false)], 1.4);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Media);
    drawer.body_input_gate.presented(SteamRailTab::Performance, true, true, false);
    assert!(drawer.body_input_gate.blocked());
    drawer.body_input_gate.presented(SteamRailTab::Media, true, false, false);
    drawer.input(&[(Press::A, true)], 2.0);
    assert!(!drawer.pending.press);
    drawer.active_focus_mut().current = Some(SteamRailTab::Media.tab_id());
    drawer.input(&[(Press::Move(Dir::Down), false)], 2.1);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Help);

    // Reduced motion discards the visual replay, not the input gate.
    drawer.tab_motion.observe(None, SteamRailTab::Help, 1, 2.2);
    assert!(drawer.body_input_gate.blocked() && drawer.tab_motion.slide.is_none());
    drawer.body_input_gate.presented(SteamRailTab::Help, true, true, true);
    assert!(drawer.body_input_gate.blocked()); // held touch / release frame
    drawer.body_input_gate.presented(SteamRailTab::Help, true, true, false);
    assert!(!drawer.body_input_gate.blocked() && !drawer.pending.press);
    let _ = std::mem::take(&mut drawer.pending); // consumed inert aligned frame
    drawer.input(&[(Press::A, true)], 2.3);
    assert!(drawer.pending.press, "fresh post-paint A must work");

    for close in [Press::B, Press::QuickAccess] {
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.input(&[(Press::Rb, false)], 1.0);
        assert!(drawer.body_input_gate.blocked());
        drawer.input(&[(close, false), (Press::A, false)], 1.05);
        assert!(drawer.closing.is_some() && !drawer.pending.press);
    }
}

#[test]
fn w112_qam_body_pointer_press_during_slide_cannot_activate_on_release() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
    let body = Rect::from_min_max(pos2(40.0, 60.0), pos2(600.0, 340.0));
    let row = Rect::from_min_size(pos2(60.0, 100.0), vec2(220.0, 50.0));
    let id = qa_id("w112-test-row");
    let pos = row.center();
    let pointer = |pressed| egui::Event::PointerButton {
        pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
    };
    let mut focus = Focus::default();
    focus.current = Some(id);
    let mut gate = QamBodyInputGate::default();
    gate.selected(SteamRailTab::Friends);

    for (i, (events, aligned, expected_click)) in [
        (vec![egui::Event::PointerMoved(pos)], false, false),
        (vec![pointer(true)], false, false),
        (vec![], true, false), // held across the aligned deadline
        (vec![pointer(false)], true, false), // release of the old touch is inert
        (vec![], true, false), // only this neutral aligned frame opens the gate
        // show() requests this repaint when the gate opens. egui hit-tests
        // against the previous pass, which had no enabled body hitboxes.
        (vec![], true, false),
        (vec![pointer(true)], true, false),
        (vec![pointer(false)], true, true),
    ].into_iter().enumerate() {
        let blocked = gate.blocked();
        let mut activated = false;
        let mut busy = false;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(i as f64 * 0.1), events, ..Default::default()
        }, |ui| {
            let mut child = clipped_child(ui, body, body);
            let opacity = child.opacity();
            let active = qam_body_input_active(&mut child, true, blocked);
            assert_eq!(child.opacity(), opacity, "input gate must not fade the body painter");
            assert_eq!(active, !blocked);
            assert_eq!(child.is_enabled(), !blocked);
            let mut pending = PendingInput { press: i < 4, ..Default::default() };
            if blocked { pending.suppress_body_actions(); }
            focus.begin(&child, pending.dir, pending.press);
            let clip = if active { body } else { Rect::NOTHING };
            let hit = focus.item(&child, id, row, clip, Place::Page);
            activated = hit.activated;
            assert_eq!(hit.response.is_some(), !blocked, "frame {i}: body hitbox");
            busy = child.input(|input| input.pointer.any_down() || input.pointer.any_pressed() || input.pointer.any_released());
        });
        out.textures_delta.clear();
        assert_eq!(activated, expected_click, "frame {i}");
        gate.presented(SteamRailTab::Friends, aligned, true, busy);
        assert_eq!(gate.blocked(), i < 4, "frame {i}: no premature release");
    }
}

#[test]
fn w120_qam_mt27_icon_focus_obeys_320ms_bezier_and_stops_waking() {
    let mut icon = None;
    let frame = |frame, now| QamRailIconFrame { now, frame, epoch: 1, animate: true };
    assert_eq!(QamRailIconTween::sample(&mut icon, false, frame(1, 0.0)), (1.0, None));
    let (start, wait) = QamRailIconTween::sample(&mut icon, true, frame(2, 0.0));
    assert_eq!(start, 1.0);
    assert!(wait.is_some());
    let (middle, wait) = QamRailIconTween::sample(&mut icon, true, frame(3, 0.160));
    // Independent CSS Bézier reference for x = 0.5: y is ~0.833.
    assert!((middle - 1.08326).abs() < 0.001, "{middle}");
    assert!(wait.is_some());
    assert_eq!(QamRailIconTween::sample(&mut icon, true, frame(4, 0.320)), (1.1, None));
    assert_eq!(QamRailIconTween::sample(&mut icon, true, frame(5, 7.0)), (1.1, None));
}

#[test]
fn w120_qam_mt27_retargets_without_jump_and_disables_stale_motion() {
    let mut icon = None;
    let frame = |frame, now| QamRailIconFrame { now, frame, epoch: 1, animate: true };
    QamRailIconTween::sample(&mut icon, false, frame(1, 0.0));
    QamRailIconTween::sample(&mut icon, true, frame(2, 0.0));
    let (mid, _) = QamRailIconTween::sample(&mut icon, true, frame(3, 0.100));
    let (reversed, wait) = QamRailIconTween::sample(&mut icon, false, frame(3, 0.100));
    assert_eq!(reversed, mid);
    assert!(wait.is_some());
    let (shrinking, _) = QamRailIconTween::sample(&mut icon, false, frame(4, 0.180));
    assert!(shrinking > 1.0 && shrinking < mid);
    let off = QamRailIconFrame { animate: false, ..frame(5, 0.211) };
    assert_eq!(QamRailIconTween::sample(&mut icon, false, off), (1.0, None));
    assert!(icon.is_none());
    assert_eq!(QamRailIconTween::sample(&mut icon, true, frame(6, 0.220)), (1.1, None));
    assert_eq!(QamRailIconTween::sample(&mut icon, false, frame(8, 0.230)), (1.0, None));
    let new_page = QamRailIconFrame { epoch: 2, ..frame(9, 0.240) };
    assert_eq!(QamRailIconTween::sample(&mut icon, true, new_page), (1.1, None));
}

#[test]
fn w113_qam_mt26_scope_retarget_and_no_wake_after_completion() {
    let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
    let scope = |owner, epoch, ppp| QamTabScope {
        owner: (owner, true),
        page_epoch: epoch,
        surface: super::PictureSurface::Launcher,
        pane: clip,
        layer: egui::LayerId::new(egui::Order::Middle, Id::new("qam-motion-test")),
        ppp,
        scale: 1.0,
    };
    let capture = || QamTabPaint {
        clip,
        shapes: vec![egui::epaint::ClippedShape::new(
            clip, egui::Shape::rect_filled(clip, 0.0, Color32::WHITE),
        )],
    };
    let gate = || Some(scope(1, 4, 1.0));
    let mut motion = QamTabMotion::default();
    motion.observe(gate(), SteamRailTab::Help, 1, 0.0);
    assert!(motion.slide.is_none()); // first layout never fades
    motion.painted = Some(capture());
    motion.step_direction = 1;
    motion.observe(gate(), SteamRailTab::Notifications, 2, 0.01);
    assert!(motion.slide.as_ref().unwrap().down); // key wrap still moves down
    assert!(motion.slide.as_ref().unwrap().outgoing.is_some());
    assert!(motion.painted.is_none()); // former tab was only consumed once
    motion.painted = Some(capture());
    motion.observe(gate(), SteamRailTab::Friends, 3, 0.04);
    assert_eq!(motion.slide.as_ref().unwrap().started, 0.04);
    motion.observe(gate(), SteamRailTab::Friends, 4, 0.13);
    assert!(motion.slide.as_ref().unwrap().outgoing.is_none());
    motion.observe(gate(), SteamRailTab::Friends, 5, 0.45);
    assert!(motion.slide.is_none()); // the only MT-26 repaint authority has expired
    motion.painted = Some(capture());
    motion.observe(Some(scope(2, 4, 1.0)), SteamRailTab::Settings, 6, 0.46);
    assert!(motion.painted.is_none() && motion.slide.is_none()); // account change
    motion.painted = Some(capture());
    motion.observe(Some(scope(2, 5, 1.0)), SteamRailTab::Settings, 7, 0.47);
    assert!(motion.painted.is_none() && motion.slide.is_none()); // leave / return
    motion.painted = Some(capture());
    motion.observe(Some(scope(2, 5, 2.0)), SteamRailTab::Settings, 8, 0.48);
    assert!(motion.painted.is_none() && motion.slide.is_none()); // DPI / stale galleys
    motion.painted = Some(capture());
    motion.observe(None, SteamRailTab::Settings, 9, 0.49); // obscured, reduced motion or Eco
    assert!(motion.scope.is_none() && motion.painted.is_none() && motion.slide.is_none());
    motion.observe(gate(), SteamRailTab::Media, 10, 0.5);
    motion.painted = Some(capture());
    motion.observe(gate(), SteamRailTab::Friends, 12, 0.6);
    assert!(motion.painted.is_none() && motion.slide.is_none()); // not drawn for a frame
}

#[test]
fn w09_qam_ingame_tab_body_uses_80_then_320_ms_inside_its_clip() {
    let before_switch = qam_tab_poses(0.079, true);
    assert!(before_switch.0.is_some() && before_switch.1.alpha == 0.0);
    let at_switch = qam_tab_poses(0.080, true);
    assert!(at_switch.0.is_none() && at_switch.1.alpha == 0.0);
    assert!((0.0..1.0).contains(&qam_tab_poses(0.240, true).1.alpha));
    assert_eq!(qam_tab_poses(0.400, true), (None, QamTabPose::SETTLED));

    // Synthetic 660 px drawer, not an actual Sway or physical screenshot.
    let body = Rect::from_min_max(pos2(1260.0, 80.0), pos2(1850.0, 980.0));
    let mut old_body = egui::epaint::ClippedShape::new(
        body, egui::Shape::rect_filled(body, 0.0, Color32::WHITE),
    );
    qam_apply_tab_pose(&mut old_body, body, before_switch.0.unwrap());
    assert!(old_body.clip_rect.is_positive()
        && body.contains(old_body.clip_rect.min)
        && body.contains(old_body.clip_rect.max));
}

fn qam_body_input_active(ui: &mut Ui, active: bool, blocked: bool) -> bool {
    if blocked {
        // Rows already clip inactive responses; also disable raw egui
        // widgets. Keep painter opacity unchanged for the visual transition.
        let opacity = ui.opacity();
        ui.disable();
        ui.set_opacity(opacity);
    }
    active && !blocked
}

fn qam_instant_motion(instant_menus: bool, reduced_motion: bool) -> bool {
    instant_menus || reduced_motion
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeQamPaintScope {
    viewport: egui::ViewportId,
    pass: u64,
    instance: u64,
    visit: u64,
    page: u64,
    tab: SteamRailTab,
}

impl NativeQamPaintScope {
    fn of(ctx: &egui::Context, bp: &BigPicture, drawer: &QuickAccess) -> Self {
        Self {
            viewport: ctx.viewport_id(),
            pass: ctx.cumulative_pass_nr(),
            instance: drawer.instance,
            visit: drawer.visit,
            page: bp.page_focus_epoch,
            tab: drawer.active_steam_tab(),
        }
    }
}

#[derive(Clone)]
pub(super) struct NativeQamPaint {
    scope: NativeQamPaintScope,
    pub(super) picture_scale: f32,
    pub(super) text_scale_pct: u8,
    pub(super) control_scale: f32,
    body: Rect,
    footer: Rect,
    readback: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    navigation: Option<NativeQamNavigation>,
}

impl NativeQamPaint {
    pub(super) fn footer_for(&self, ctx: &egui::Context) -> Option<(Rect, f32)> {
        // Animation may still need the shared footer even after the drawer
        // has begun closing. Never carry this geometry into another pass.
        (self.scope.viewport == ctx.viewport_id() && self.scope.pass == ctx.cumulative_pass_nr())
            .then_some((self.footer, self.control_scale))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn visible_navigation(&self, ctx: &egui::Context, bp: &BigPicture) -> Option<NativeQamNavigation> {
        self.can_publish(ctx, bp).then(|| self.navigation.clone()).flatten()
    }

    pub(super) fn can_publish(&self, ctx: &egui::Context, bp: &BigPicture) -> bool {
        self.readback && self.body.is_positive() && !ctx.will_discard()
            && bp.active && bp.surface == super::PictureSurface::Drawer
            && native_qam_uncovered(bp, ctx)
            && bp.quick_access.as_ref().is_some_and(|drawer| {
                drawer.closing.is_none() && self.scope == NativeQamPaintScope::of(ctx, bp, drawer)
            })
    }
}

fn native_qam_uncovered(bp: &BigPicture, ctx: &egui::Context) -> bool {
    !bp.osk_open() && super::osk::painted_keyboard_rect(ctx).is_none()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.launch_dialog && !bp.guide_chord_sheet && bp.menu.is_none()
        && bp.game_gear_menu.is_none() && bp.shortcut_picker.is_none()
}

fn native_qam_footer_bounds(screen: Rect, panel: Rect) -> Option<Rect> {
    if !screen.is_finite() || !screen.is_positive() || !panel.is_finite()
        || !panel.is_positive() || panel.bottom() < screen.top() || panel.bottom() >= screen.bottom()
    {
        return None;
    }
    // The rail already reserved the retail footer height (including its
    // compact-output clamp). Use that same edge, not a second height formula.
    Some(Rect::from_min_max(pos2(screen.left(), panel.bottom()), screen.max))
}

#[test]
fn w21_native_qam_footer_uses_calibrated_panel_edge() {
    for (width, height, ppp, raw, text, expected) in [
        (1920.0, 1080.0, 1.0, 1.90, 100, 1.42),
        (1920.0, 1080.0, 1.0, 1.42, 100, 1.42),
        (1920.0, 1080.0, 1.0, 1.90, 130, 1.846),
        (1920.0, 1080.0, 1.0, 1.90, 150, 2.13),
        (960.0, 540.0, 2.0, 1.90, 130, 0.923),
    ] {
        let screen = Rect::from_min_size(pos2(10.0, 20.0), vec2(width, height));
        let (layout, scale) = rail::compute_calibrated_qam_layout(screen, raw, ppp, text, false, 1.0, true);
        let footer = native_qam_footer_bounds(screen, layout.panel_rect).unwrap();
        assert!((scale - expected).abs() < 0.001);
        assert_eq!(footer.top(), layout.panel_rect.bottom());
        assert_eq!(footer.bottom(), screen.bottom());
        assert!(layout.viewport.bottom() <= footer.top());
        assert!((footer.height() - 40.0 * scale).abs() < 0.001);
        if text == 130 {
            assert!((footer.height() * ppp - 73.84).abs() < 0.002);
        }
    }

    let short = Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 100.0));
    let (layout, _) = rail::compute_calibrated_qam_layout(short, 1.9, 1.0, 150, true, 0.25, true);
    let footer = native_qam_footer_bounds(short, layout.panel_rect).unwrap();
    assert_eq!(footer.top(), layout.panel_rect.bottom());
    assert_eq!(footer.height(), 25.0);
    assert!(native_qam_footer_bounds(short, short).is_none());
}

#[test]
fn w21_native_qam_footer_witness_rejects_another_pass_or_viewport() {
    let ctx = egui::Context::default();
    let footer = Rect::from_min_max(pos2(0.0, 1006.16), pos2(1920.0, 1080.0));
    let mut paint = NativeQamPaint {
        scope: NativeQamPaintScope {
            viewport: ctx.viewport_id(), pass: ctx.cumulative_pass_nr(),
            instance: 41, visit: 3, page: 2, tab: SteamRailTab::Settings,
        },
        picture_scale: 1.90, control_scale: 1.846, text_scale_pct: 130,
        body: Rect::from_min_max(pos2(1260.0, 80.0), pos2(1920.0, 980.0)),
        footer, readback: true,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        navigation: None,
    };
    assert_eq!(paint.footer_for(&ctx), Some((footer, 1.846)));
    paint.scope.pass = paint.scope.pass.wrapping_add(1);
    assert!(paint.footer_for(&ctx).is_none());
    paint.scope.pass = ctx.cumulative_pass_nr();
    paint.scope.viewport = egui::ViewportId::from_hash_of("other native QAM output");
    assert!(paint.footer_for(&ctx).is_none());
}

#[test]
fn w21_qam_reveal_uses_content_coords_and_stays_clamped() {
    let mut section = SectionState::default();
    let view = Rect::from_min_max(pos2(1260.0, 500.0), pos2(1910.0, 600.0));
    let row = Rect::from_min_max(pos2(1270.0, 180.0), pos2(1900.0, 212.0));
    assert!(section.reveal_pending_steam_row(view, 300.0, 1.0, row));
    assert_eq!(section.scroll.target, 140.0);
    let last = row.translate(vec2(0.0, 88.0));
    assert!(section.reveal_pending_steam_row(view, 300.0, 1.0, last));
    assert_eq!(section.scroll.target, 200.0);
    assert!(!section.reveal_pending_steam_row(view, 300.0, 1.0, row.translate(vec2(0.0, 500.0))));
    assert!(!section.reveal_pending_steam_row(view, 300.0, 1.0, Rect::NOTHING));
    assert_eq!(section.scroll.target, 200.0);
}

#[cfg(test)]
#[test]
fn w52_performance_view_reflows_after_manual_scroll_without_losing_the_button() {
    use super::steam_ui::qam::performance::{VIEW_MODE_ROW_HEIGHT, view_mode_button_face};
    let id = qa_id("perf-advanced-view");
    for s in [1.0, 1.42, 1.5] {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let view = Rect::from_min_size(pos2(40.0, 80.0), vec2(280.0 * s, 160.0 * s));
        let mut state = SectionState::default();
        state.focus.current = Some(id);
        state.scroll.pos = 140.0 * s;
        state.scroll.target = state.scroll.pos;
        for frame in 0..5 {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let manual = frame == 0;
                let basic = frame < 3;
                let switched = frame == 2;
                let page = clipped_child(ui, view, view);
                state.focus.begin_drawer(&page, None, switched, |_| false, false);
                let top = view.top() - state.scroll.pos;
                // The per-game switch occupies 48 CSS px above the same face
                // only after the accepted Basic -> Advanced action repaints.
                let y = top + if basic { 246.0 } else { 294.0 } * s;
                let row = Rect::from_min_size(pos2(view.left(), y), vec2(view.width(), VIEW_MODE_ROW_HEIGHT * s));
                let face = view_mode_button_face(row, s).unwrap();
                let hit = state.focus.item(&page, id, face, view, Place::Page);
                assert!(hit.focused);
                assert_eq!(hit.activated, switched);
                state.focus.end(&[id], id);
                let height = if basic { 360.0 } else { 720.0 } * s;
                state.reveal_steam_row(view, height, s, manual, None);
                state.scroll.follow_drawer(&state.focus, view, manual);
                state.scroll.clamp(height, view.height());
                state.scroll.step(&page);
                state.finish_performance_view(basic, basic && !switched);
                if basic {
                    assert!(view.contains_rect(face));
                    assert_eq!(state.scroll.pos, 140.0 * s, "keep the user's offset on the old layout");
                } else if frame == 3 {
                    assert!(face.bottom() > view.bottom());
                } else {
                    assert!(view.contains_rect(face));
                    assert!(face.bottom() <= view.bottom() - STEAM_QAM_FADE * s);
                }
            });
            out.textures_delta.clear();
        }
    }
}

pub(super) fn show(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect, launcher: LauncherQamFrame,
) {
    let _ = show_with_geometry(bp, ui, f, screen, Some(launcher));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn show_with_native_paint(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect,
) -> Option<NativeQamPaint> {
    show_with_geometry(bp, ui, f, screen, None)
}

fn show_with_geometry(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect,
    launcher: Option<LauncherQamFrame>,
) -> Option<NativeQamPaint> {
    quick_settings::clear_painted_levels(ui.ctx());
    let Some(mut drawer) = bp.quick_access.take() else {
        input::paint_qam_fps_pad(ui.ctx(), None);
        return None;
    };
    // Focus::item otherwise emits a pointer-click cue before QAM applies DND.
    // Drawer actions own their cues and must use the current input stamp.
    let _owned_cue = nav_sound::mute_generic_focus_cues(ui.ctx());
    let now = f.now;
    let steam_skin = is_steam_skin(ui.ctx());
    drawer.steam_mode = steam_skin;
    let voice_view = (steam_skin && !f.app.demo && !f.app.exiting
        && !f.app.login.cancelling && f.app.login.signing_in.is_none())
        .then(|| voice::View::current(&f.app.state)).flatten();
    drawer.sync_voice_view(voice_view);
    if !steam_skin || drawer.section != Section::Performance || drawer.help_active || drawer.closing.is_some() {
        input::paint_qam_fps_pad(ui.ctx(), None);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let hud_scope = (steam_skin && bp.active).then(|| ManagedHudSession::current(f.app, bp.playback)).flatten();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    drawer.perf_profile.offer_hud_edit(bp.managed_game_hud_profile.edit_for(hud_scope));
    if !steam_skin {
        drawer.body_input_gate = QamBodyInputGate::default();
    }
    if !steam_skin && drawer.section == Section::Media { drawer.select(Section::System); }
    if !steam_skin && drawer.help_active {
        drawer.help_active = false;
    }
    if let Some(cue) = drawer.pending_sound.take() {
        play_sound(ui.ctx(), bp, f, cue);
    }
    if !drawer.help_active && drawer.section == Section::System {
        drawer.night_mode = bp.settings.qam_night_mode_preference(ui.ctx());
    }
    // ROOT painted its page with overlay_blocks_bg before take(). Restore its
    // focus ring once at the next frame; never poll a retired layer or absent drawer.
    let (acc_high_contrast, ui_text_scale_pct, qam_reduced_motion, _decky_accessibility) = {
        let acc = bp.settings.ensure_accessibility_loaded();
        let (motion, contrast, scale) = super::merged_decky_live_accessibility(&f.app.prefs, acc);
        let motion = motion || paint::is_reduced_motion_ctx(ui.ctx());
        (contrast, acc.ui_text_scale_pct, motion, (motion, contrast, scale))
    };
    // Main Menu and the QAM body use this same merged reduced-motion state.
    let Some((e, animating)) = drawer.position(
        now, qam_instant_motion(f.app.prefs.bigpicture_instant_menus, qam_reduced_motion),
    ) else {
        if let Some(wait) = qam_close_settle_delay(drawer.closing.is_some(), bp.surface == super::PictureSurface::Drawer) {
            ui.ctx().request_repaint_after(wait);
        }
        return None;
    };
    // Pages may also be "in game" for backdrop policy, but only this host
    // has the measured native game drawer geometry.
    let drawer_surface = bp.surface == super::PictureSurface::Drawer;
    let painted_scope = (steam_skin && drawer_surface)
        .then(|| NativeQamPaintScope::of(ui.ctx(), bp, &drawer));
    let ppp = ui.ctx().pixels_per_point();
    let launcher = launcher.filter(|_| steam_skin && !drawer_surface && !bp.in_game());
    let qam_screen = if let Some(geometry) = launcher {
        geometry.body
    } else if steam_skin && !drawer_surface {
        // In-game Pages are a different host. Keep their existing strip
        // alignment rather than applying the idle launcher's output policy.
        legacy_pages_qam_screen(ui.max_rect(), screen, f.s, ppp, ui_text_scale_pct, acc_high_contrast)
    } else {
        screen
    };
    let (steam_layout, s) = if let Some(geometry) = launcher {
        let (layout, scale) = geometry.layout(ppp, ui_text_scale_pct, acc_high_contrast, e);
        (Some(layout), scale)
    } else if steam_skin {
        let (layout, cal_s) = rail::compute_calibrated_qam_layout(
            qam_screen,
            f.s,
            ppp,
            ui_text_scale_pct,
            acc_high_contrast,
            e,
            drawer_surface,
        );
        (Some(layout), cal_s)
    } else {
        (None, f.s)
    };
    // Uniform outer shell styling across all 7 Steam QAM tabs (including Decky) —
    // zero rail color, gap12, span, or backdrop jump when switching tabs.
    let gap12 = Gap12::for_surface(ui.ctx().content_rect(), qam_screen, ppp, s, steam_skin);
    let mut palette = SteamSkinPalette::steam_deck_dark();
    if gap12.is_some() { palette.active_rail_bg = Color32::from_rgb(39, 44, 50); }
    let theme = if steam_skin { steam_drawer_theme(&f.t, &palette) } else { f.t.clone() };
    let width = steam_layout.map_or_else(|| (660.0 * s).min(screen.width() * 0.90), |l| l.panel_rect.width());
    if drawer_surface {
        let closing = drawer.closing.is_some();
        let retracted = steam_layout.map_or_else(
            || super::menu::retracted(closing, e, width, ppp),
            |layout| steam_qam_retracted(closing, layout, ppp),
        );
        if retracted {
            return None;
        }
    }
    if let Some(wait) = qam_wake_delay(animating, false) { ui.ctx().request_repaint_after(wait); }
    #[cfg(target_os="linux")]
    let editing = drawer.report.owns_input() || drawer.receipt_text_shield || drawer.decky.has_receipt_text()
        || (!drawer.help_active && drawer.decky.editing());
    #[cfg(not(target_os="linux"))]
    let editing = drawer.report.owns_input();
    // A game layer's RawInput is synthetic. Use its actual seat focus
    // as well. A seat without a keyboard still accepts controller input.
    let focused = !bp.chat_input_blocked && super::handoff::focused(ui.ctx());
    if !focused {
        drawer.perf_status.leave();
        drawer.pending = PendingInput::default();
        drawer.stop.0 = None;
    }
    let help_owner = if f.app.demo { None } else { super::identity::viewer(&f.app.state) };
    let help_support = HelpSupport::from_session(help_owner, f.app.state.online());
    if drawer.help_owner != help_owner || !focused || !bp.active
        || bp.pin_modal_open() || bp.is_lock_screen_active() || current_wake_epoch() != drawer.last_wake_epoch
    {
        if drawer.help_visit.origin().is_some() {
            // A text draft belongs to one visit and one current foreground owner.
            drawer.queue_help_back();
        }
    }
    drawer.help_owner = help_owner;
    if !matches!(drawer.help_visit, HelpVisit::Report { preview: false, .. }) {
        ui.ctx().memory_mut(|m| m.surrender_focus(qa_id("help-draft-edit")));
    }
    let preset_scope = QamPresetFrameScope {
        owner: f.app.state.steam_id,
        launch_epoch: f.app.state.launch_epoch,
        playing: f.app.state.playing,
        revision: f.app.state.playing_revision,
        page_epoch: bp.page_focus_epoch,
        wake_epoch: current_wake_epoch(),
        viewport: ui.ctx().viewport_id(),
    };
    let allow_preset_preview = steam_skin && focused && bp.active && !editing
        && !drawer.pending.help_back
        && drawer.preset_frame_scope.is_none_or(|previous| previous == preset_scope)
        && !drawer.body_input_gate.blocked() && !drawer.protect_decky && !drawer.help_active && drawer.section == Section::Performance
        && drawer.closing.is_none() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.launch_dialog && !bp.guide_chord_sheet && bp.menu.is_none()
        && !bp.osk_open() && !f.app.exiting
        && bp.game_gear_menu.is_none() && bp.shortcut_picker.is_none();
    if !allow_preset_preview {
        if drawer.perf_profile.preset_preview.is_open() || drawer.preset_frame_scope.is_some() {
            drawer.block_navigation_activation();
            drawer.pending.preset_back = true;
        }
        drawer.perf_profile.preset_preview.dismiss();
        drawer.preset_frame_scope = None;
        drawer.preset_parent = None;
    }
    // The modal owns this frame, not merely its input. Do not paint or
    // register any of the drawer behind the dropdown's own glass. The
    // opening frame only queues the modal; normal focus and scroll are
    // still in the drawer when the next fresh input returns to it.
    if (allow_preset_preview && drawer.perf_profile.preset_preview.is_open())
        || drawer.preset_retired_frame.is_some()
    {
        let labels = super::system::armada_power::ArmadaPowerProfile::ALL
            .map(|preset| preset.label(i18n::language()));
        let presentation_allowed=allow_preset_preview && !bp.reader_private_owner(ui.ctx(),f.app);
        if drawer.paint_preset_frame_scoped(ui, screen, s, labels,presentation_allowed) {
            drawer.scoped_input = QamPresentedGate::default();
            bp.quick_access = Some(drawer);
            return None;
        }
    }
    // A fresh paint must still belong to precisely the source visit. The
    // child bypasses no parent/seat input gate and paints no live body beneath.
    let battery_scope = (preset_scope, drawer.visit, f.app.qam_identity_epochs());
    let battery_frame = (ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr());
    if drawer.battery_retired_frame == Some(battery_frame) {
        ui.ctx().request_repaint();
        bp.quick_access = Some(drawer);
        return None;
    }
    drawer.battery_retired_frame = None;
    if let Some(details) = drawer.battery_details.as_mut() {
        let same_visit = allow_preset_preview && details.scope == battery_scope
            && !f.app.demo && native_qam_uncovered(bp, ui.ctx()) && !ui.ctx().will_discard();
        let readback = same_visit.then(|| drawer.perf_status.full_battery_details(
            details.source, std::time::Instant::now(),
        )).flatten();
        let dismiss = drawer.pending.perf_battery_back;
        let outcome = if dismiss { Some(true) } else { readback.as_deref().and_then(|text| {
            qam::performance::draw_full_battery_details(ui, &mut details.focus, screen, s, text,
                std::mem::take(&mut details.confirm))
        }) };
        if outcome == Some(false) {
            details.presented = true;
            // Validate the current cached state while open, without adding
            // any underlying telemetry poll or refreshing a stale sample.
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        } else {
            drawer.close_battery_details(same_visit, Some(battery_frame));
            if let Some(cue) = drawer.pending_sound.take() { play_sound(ui.ctx(), bp, f, cue); }
            ui.ctx().request_repaint();
        }
        drawer.scoped_input = QamPresentedGate::default();
        bp.quick_access = Some(drawer);
        return None;
    }
    let mut battery_open = None;
    let (panel, outside, content_pane) = if let Some(layout) = steam_layout {
        let is_ingame = bp.in_game() || drawer_surface;
        super::menu::root_glass_motion(ui.ctx(), super::menu::DrawerEdge::Right, drawer.opened, now, drawer.closing,
            OPEN_SECS, qam_instant_motion(f.app.prefs.bigpicture_instant_menus, qam_reduced_motion));
        paint_steam_qam_outer_backdrop(
            ui.painter(),
            layout.bounds,
            layout.panel_rect.left(),
            s,
            e,
            is_ingame,
            acc_high_contrast,
        );
        let clicked = draw_steam_qam_panel(ui, layout, &palette, s, e, is_ingame);
        (layout.panel_rect, clicked, layout.content_pane)
    } else {
        let (panel, clicked) = drawer_panel(ui, &theme, screen, width, s, e, "bp-qa");
        (panel, clicked, panel)
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_recalling = drawer.native_recall.is_some();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let native_recalling = false;
    let bluetooth_recalling = drawer.bluetooth_recall.is_some();
    let preset_owns_frame = drawer.preset_owns_input();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_web_body_shield = drawer_surface && drawer.native_web_body_shield;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let native_web_body_shield = false;
    let reopening = drawer.fence_reopen_paint(ui.ctx());
    if outside && !reopening && !native_recalling && !bluetooth_recalling && !preset_owns_frame && !native_web_body_shield
        && !drawer.pending.perf_battery_back && drawer.dismiss_outside(now, focused, editing)
    {
        if let Some(cue) = drawer.pending_sound.take() {
            play_sound(ui.ctx(), bp, f, cue);
        }
        ui.ctx().request_repaint();
    }
    let active = focused && !std::mem::take(&mut drawer.protect_decky) && !editing
        && drawer.closing.is_none() && !reopening && !preset_owns_frame && !drawer.pending.help_back
        && !drawer.pending.perf_battery_back && !native_web_body_shield;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let active = if !drawer.help_active && drawer.section == Section::System {
        if !bp.in_game() { drawer.system_focus(focused); }
        active && !drawer.pending.cancelled_output && drawer.controls.ready(ui.ctx())
    } else { active };
    let (scope_login, scope_game_instance) = f.app.qam_identity_epochs();
    let source_active = active && bp.active && native_qam_uncovered(bp, ui.ctx())
        && !f.app.exiting && !ui.ctx().will_discard();
    let input_scope = source_active.then_some(QamInputScope {
        preset: preset_scope,
        login: scope_login,
        game_instance: scope_game_instance,
        logged_in: f.app.state.phase == client::state::Phase::LoggedIn
            && !f.app.login.cancelling && f.app.login.signing_in.is_none(),
        drawer: drawer.instance,
        visit: drawer.visit,
        native_drawer: drawer_surface,
        steam_skin,
    });
    let input_frame = ui.ctx().cumulative_frame_nr();
    // Keep the existing non-Odin renderer and compatibility input paths.
    let native_odin = cfg!(all(target_os = "linux", target_arch = "aarch64"));
    let scoped_input_active = !native_odin || drawer.scoped_input.observe(input_scope, input_frame);
    let active = active && scoped_input_active;
    let span = if steam_skin {
        qam::panel_paint::qam_content_span(content_pane, s)
    } else {
        let pad = (32.0 * s).min(width * 0.1);
        Rangef::new(content_pane.left() + pad, content_pane.right() - pad)
    };
    let tabs = steam_layout.map_or_else(
        || Rect::from_min_size(pos2(span.min, panel.top() + 68.0 * s), vec2(span.span(), 66.0 * s)),
        |layout| layout.header_rect,
    );
    let active_rail_tabs = drawer.steam_rail_tabs();
    let rail_ids: [Id; STEAM_RAIL_TABS_WITH_VOICE.len()] =
        std::array::from_fn(|i| active_rail_tabs.get(i).map_or(SteamRailTab::Help.tab_id(), |tab| tab.tab_id()));
    let active_rail_ids = &rail_ids[..active_rail_tabs.len()];
    let active_steam_tab = drawer.active_steam_tab();
    let was_basic = drawer.perf_profile.steam_basic_view();
    let help_active = drawer.help_active;
    let active_section = drawer.section;
    let body_input_blocked = steam_skin && drawer.body_input_gate.blocked();
    let voice_active = drawer.voice_active;
    let section = if voice_active {
        &mut drawer.voice_state
    } else if help_active {
        &mut drawer.help_state
    } else {
        &mut drawer.sections[active_section.index()]
    };
    let mut input = std::mem::take(&mut drawer.pending);
    if drawer.bluetooth_recall.is_some_and(|recall| !steam_skin || help_active || voice_active
        || active_section != Section::System || !bp.active || bp.in_game()
        || !native_qam_uncovered(bp, ui.ctx()) || !super::handoff::focused(ui.ctx())
        || f.app.demo || f.app.exiting
        || f.app.login.cancelling || f.app.login.signing_in.is_some()
        || !recall.same_identity(&f.app.state, scope_login, ui.ctx().viewport_id(), ui.ctx().pixels_per_point().to_bits()))
    {
        drawer.bluetooth_recall = None;
        section.scroll = Scroller::default();
        section.focus.current = None;
        drawer.reopening_input = true;
        ui.ctx().request_repaint();
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if drawer.native_recall.as_ref().is_some_and(|recall|
        !steam_skin || !drawer_surface || !bp.active || !native_qam_uncovered(bp, ui.ctx())
            || hud_scope != Some(recall.game) || active_steam_tab != recall.tab)
    {
        drawer.native_recall = None;
        drawer.reopening_input = true;
        section.scroll = Scroller::default();
        section.focus.current = None;
        ui.ctx().request_repaint();
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    let active = active && !input.recording_back;
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if input.recording_back { ui.ctx().request_repaint(); }
    if body_input_blocked || !scoped_input_active || native_recalling || bluetooth_recalling {
        input.suppress_body_actions();
    }
    input.block_activate |= native_recalling || bluetooth_recalling;
    // The Press tuple's bool identifies the keyboard source, not repeat.
    // Suppress repeated raw confirm keys without suppressing navigation.
    let (repeat_confirm, fresh_confirm) = ui.input(|i| {
        let mut repeated = false;
        let mut fresh = false;
        for event in &i.raw.events {
            if let egui::Event::Key { key: egui::Key::Enter | egui::Key::Space,
                pressed: true, repeat, .. } = event
            {
                repeated |= *repeat;
                fresh |= !*repeat;
            }
        }
        (repeated, fresh)
    });
    if native_odin && repeat_confirm && !fresh_confirm { input.press = false; }
    if input.lobby_back {
        section.focus.retire_drawer_pointer_for_repaint();
        input.suppress_body_actions();
        ui.ctx().request_repaint();
    }
    if input.preset_back || input.perf_help_back || input.perf_gpu_back || input.perf_battery_back {
        ui.ctx().request_repaint();
    }
    #[cfg(target_os = "linux")]
    let decky_subpage = !help_active && active_section == Section::Decky && drawer.decky.in_subpage();
    #[cfg(not(target_os = "linux"))]
    let decky_subpage = false;
    #[cfg(target_os = "linux")]
    if decky_subpage
        && section.focus.current.is_none_or(|id| is_qa_tab(id) || id == qa_id("close"))
        && let Some(target) = drawer.decky.subpage_default_focus()
    {
        section.focus.current = Some(target);
        section.focus.by_pointer = false;
    }
    let playing = f.app.state.playing;
    let decky_rail_focus = decky_rail_entry_focus(
        steam_skin && active && bp.active && !bp.pin_modal_open() && !bp.is_lock_screen_active()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !bp.launch_dialog && !bp.guide_chord_sheet && bp.menu.is_none(),
        decky_subpage, &input, active_rail_tabs, section.focus.current,
    );
    let help_focus = if help_active && matches!(&drawer.help_visit, HelpVisit::Report { .. }) {
        Some(scoped_help_report_focus(&drawer.report))
    } else {
        help_active.then(|| drawer.help_visit.default_focus()).flatten()
    };
    let preferred_entry = if steam_skin && active && !decky_subpage && input.dir == Some(Dir::Right)
        && section.focus.current.is_some_and(|id| active_rail_ids.contains(&id))
    {
        if voice_active {
            drawer.voice_view.as_ref().and_then(voice::View::entry).into_iter().collect()
        } else {
            help_focus.map_or_else(
                || steam_rail_entry_candidates(active_section, help_active, playing),
                |id| vec![id],
            )
        }
    } else {
        Vec::new()
    };
    let (prev_focus, step, entered_empty) = begin_quick_access_focus(
        ui,
        &mut section.focus,
        steam_skin,
        rail::RailInput {
            preferred_entry: &preferred_entry,
            visible_tabs: active_rail_ids,
            active_tab: if steam_skin { active_steam_tab.tab_id() } else { qa_tab_id(active_section) },
            decky_subpage,
            dir: input.dir,
            pressed: input.press,
            active,
        },
    );
    if native_recalling || bluetooth_recalling {
        section.focus.retire_drawer_pointer_for_repaint();
    }
    let outer_clip = steam_layout.map_or(screen, |l| l.bounds);
    let header_clip = steam_layout.map_or_else(|| panel.intersect(outer_clip), |l| l.visible_panel());
    let mut header_ui = clipped_child(ui, panel, header_clip);
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    // Native Sway's in-game drawer owns the same body-layer transition. Do
    // not replay the outer glass, scrim, rail, or live game underlay.
    let qam_motion_foreground = steam_skin && active && bp.active && !animating
        && !decky_subpage && !f.app.exiting && !qam_reduced_motion && !acc_high_contrast
        && !qam_tab_motion_low_power() && ui.is_visible() && ui.opacity() >= 0.99
        && !bp.osk_open() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.launch_dialog && !bp.guide_chord_sheet && bp.menu.is_none()
        && bp.game_gear_menu.is_none() && bp.shortcut_picker.is_none();
    let mut rail_icon_paint = QamRailIconPaint {
        tweens: &mut drawer.rail_icon_tweens,
        frame: QamRailIconFrame {
            now,
            frame: ui.ctx().cumulative_frame_nr(),
            epoch: bp.page_focus_epoch,
            animate: qam_motion_foreground,
        },
        wake_after: None,
    };
    #[cfg(target_os = "linux")]
    let decky_update_dot=drawer.decky.update_dot(f,ui.ctx());
    #[cfg(not(target_os = "linux"))]
    let decky_update_dot=false;
    let (header_close, tab_clicked, steam_rail_activation) = if let Some(layout) = steam_layout {
        let rail_click = draw_steam_header_and_rail_calibrated(
            active_rail_tabs,
            active_steam_tab,
            &mut section.focus,
            &mut header_ui,
            s,
            layout,
            active,
            &palette,
            steam_rail_badges(&f.app.state),
            decky_update_dot,
            decky_rail_focus,
            acc_high_contrast,
            Some(&mut rail_icon_paint),
        );
        (false, None, rail_click)
    } else {
        rail_icon_paint.tweens.fill(None);
        let (closed, top_click) = draw_header(
            drawer.tabs,
            active_section,
            &mut section.focus,
            &mut header_ui,
            f,
            panel,
            tabs,
            active,
            pad_mode,
        );
        (closed, top_click, None)
    };
    let rail_icon_wake = rail_icon_paint.wake_after;
    let steam_tab_clicked = steam_rail_activation.filter(|a| a.tab != active_steam_tab);
    let active = active && !header_close && tab_clicked.is_none() && steam_tab_clicked.is_none();

    if !active || drawer.closing.is_some() || drawer.help_active || drawer.section != Section::System {
        steam_offline_switch::cancel_surface(steam_offline_switch::Surface::QuickAccess);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !active || drawer.closing.is_some() || drawer.help_active || drawer.section != Section::System {
        drawer.controls.reset_app_volume();
        drawer.steam_recording.cancel_review(f.app);
        drawer.mic_gain_request = None;
        drawer.mic_gain_scope = None;
        drawer.qam_output = QamOutputUi::default();
    }
    #[cfg(target_os = "linux")]
    super::system::panel_refresh::reconcile_active_game_refresh_background(playing);
    let wake_epoch = current_wake_epoch();
    if wake_epoch != drawer.last_wake_epoch {
        drawer.last_wake_epoch = wake_epoch;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            drawer.controls.reset_app_volume();
            drawer.mic_gain_request = None;
            drawer.mic_gain_scope = None;
            drawer.qam_output = QamOutputUi::default();
            drawer.steam_recording.cancel_review(f.app);
            drawer.color.reset_for_wake(wake_epoch);
            if let Ok(store) = panel_refresh::PanelRefreshStore::global().lock() {
                drawer.selected_refresh = store.effective_rate(playing);
            }
        }
        drawer.perf_profile.invalidate();
    }
    let download = if playing.is_none() {
        active_downloads(&f.app.state).min_by_key(|d| (d.paused, d.app_id)).cloned()
    } else {
        None
    };
    let (login, game_instance) = f.app.qam_identity_epochs();
    let logged_in = f.app.state.phase == client::state::Phase::LoggedIn
        && f.app.state.steam_id != 0 && !f.app.login.cancelling && f.app.login.signing_in.is_none();
    let modal_clear = !bp.osk_open() && super::osk::painted_keyboard_rect(ui.ctx()).is_none()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.launch_dialog && !bp.guide_chord_sheet && bp.menu.is_none() && bp.game_gear_menu.is_none();
    let stop_key = playing.filter(|id| *id != 0 && logged_in && !f.app.demo
        && f.app.state.playing_revision != 0 && f.app.state.launching.is_none())
        .map(|app| StopKey { account: f.app.state.steam_id, login, app, revision: f.app.state.playing_revision,
            game_instance, drawer: drawer.instance, visit: drawer.visit, page: bp.page_focus_epoch });
    drawer.stop.observe(stop_key, now, ui.ctx().cumulative_frame_nr(),
        |r| r.route.is_current(&f.app.state, r.key.app));
    let report_scope = logged_in.then_some(help_report::Scope { account: f.app.state.steam_id,
        login, drawer: drawer.instance, visit: drawer.visit });
    let restore_report = report_scope.filter(|scope| drawer.report.owner() != Some((scope.account, scope.login)))
        .and_then(|scope| f.app.qam_report_draft(scope.account, scope.login).map(str::to_owned));
    drawer.report.observe(report_scope, help_active && focused && modal_clear && !f.app.exiting);
    // Public link copying is local and does not require an account or a network.
    // It still belongs to this exact visible Help visit and retires on any
    // session/transport/modal change. Private draft authority stays separate.
    let discussions_visit = (help_active && matches!(&drawer.help_visit, HelpVisit::Report { .. })
        && focused && modal_clear && bp.active && !f.app.exiting && !f.app.demo
        && !f.app.login.cancelling && f.app.login.signing_in.is_none())
        .then_some(help_discussions::Visit {
            owner: report_scope.map(|scope| (scope.account, scope.login)),
            transport: f.app.state.launch_epoch,
            drawer: drawer.instance, visit: drawer.visit, page: bp.page_focus_epoch,
            viewport: ui.ctx().viewport_id(), online: f.app.state.online(),
        });
    drawer.report.observe_discussions(discussions_visit);
    if let Some(draft) = restore_report { drawer.report.restore_draft(draft); }


    let hide_outer_header = steam_skin && steam_tab_hides_outer_header(active_steam_tab);
    let pane_bottom = steam_layout.map_or(content_pane.bottom(), |layout| layout.viewport.bottom());
    let viewport_top = steam_layout.map_or(tabs.bottom(), |layout| {
        steam_calibrated_viewport_top(layout, active_steam_tab)
    });
    let banner_top = if steam_layout.is_some() {
        viewport_top
    } else {
        qam_banner_top(viewport_top, pane_bottom, s, steam_skin)
    };
    let banner_height = if playing.is_some() {
        208.0 * s
    } else {
        download.as_ref().map_or(0.0, |d| if d.verifying() { 82.0 * s } else { 146.0 * s })
    };
    let (mut viewport, pinned) = qam_body_viewport(
        content_pane,
        if steam_layout.is_some() { content_pane.bottom() } else { pane_bottom },
        banner_top,
        banner_height,
        s,
        steam_skin,
    );
    let launcher_performance = launcher.is_some() && playing.is_none()
        && active_steam_tab == SteamRailTab::Performance;
    if let Some(layout) = steam_layout {
        viewport = steam_body_viewport(viewport, layout, launcher_performance);
    }
    let body_top = viewport.top();
    let body_clip = viewport.intersect(outer_clip);
    let mut body_ui = clipped_child(ui, viewport, body_clip);
    let wheel_in_body = body_ui.rect_contains_pointer(viewport.intersect(body_ui.clip_rect()))
        && body_ui.input(|i| i.smooth_scroll_delta.y != 0.0);
    let manual_scroll = !native_recalling && !bluetooth_recalling && (input.stick != 0.0 || wheel_in_body);
    let mut pending_row_reveal = None;
    let mut revealed_row_focused = false;
    let body_active = qam_body_input_active(&mut body_ui, active, body_input_blocked || !scoped_input_active);
    let mut close = header_close;
    let mut voice_origin = None;
    let mut soundtrack_opened = false;
    if pinned {
        let bounds = Rect::from_min_max(pos2(content_pane.left(), banner_top), pos2(content_pane.right(), body_top));
        let clip = bounds.intersect(outer_clip);
        let banner_ui = clipped_child(ui, bounds, clip);
        let mut rows = DrawerRows {
            ui: &banner_ui,
            theme: &theme,
            focus: &mut section.focus,
            clip,
            span,
            y: banner_top + 4.0 * s,
            s,
            active: body_active,
            place: Place::Bar,
            open_style: true,
        };
        let destructive_ready = active && !animating && !body_input_blocked && bp.active && modal_clear
            && !f.app.exiting && drawer.closing.is_none() && !drawer.report.owns_input()
            && rows.ui.opacity() >= 0.99;
        close |= live_banner(&mut rows, bp, f, &mut drawer.stop, playing, download.as_ref(),
            stop_key, destructive_ready);
    }
    let top = viewport.top() - section.scroll.pos;
    let body_start_y = if hide_outer_header {
        top
    } else if steam_skin && !help_active && active_section == Section::System {
        if pinned {
            top + 12.0 * s
        } else {
            top + (qam::panel_paint::BODY_TOP_CSS
                - qam::panel_paint::HEADER_TOP_CSS
                - qam::panel_paint::HEADER_HEIGHT_CSS)
                * s
        }
    } else if let Some(style) = gap12 {
        let inset = match active_steam_tab {
            SteamRailTab::Media => 35.0, SteamRailTab::Help => 39.0,
            SteamRailTab::Friends => 22.0, SteamRailTab::Notifications => 20.0,
            _ => 16.0,
        };
        top + style.px(inset)
    } else {
        top + 6.0 * s
    };
    let mut rows = DrawerRows {
        ui: &body_ui,
        theme: &theme,
        focus: &mut section.focus,
        clip: body_clip,
        span,
        // First row derives from the header boundary, not absolute screen y.
        // Keep the host's scroll origin and all banner/fallback hit rectangles.
        y: body_start_y,
        s,
        active: body_active && !close,
        place: Place::Page,
        open_style: true,
    };
    if !pinned {
        let destructive_ready = active && !animating && !body_input_blocked && bp.active && modal_clear
            && !f.app.exiting && drawer.closing.is_none() && !drawer.report.owns_input()
            && rows.ui.opacity() >= 0.99;
        close |= live_banner(&mut rows, bp, f, &mut drawer.stop, playing, download.as_ref(),
            stop_key, destructive_ready);
        rows.active &= !close;
    }
    #[cfg(target_os = "linux")]
    let mut decky_nav = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let color_visible = {
        let active = !close && drawer.closing.is_none() && !f.app.exiting && decky::dedicated_session();
        if !active {
            drawer.color.invalidate();
        }
        active && !help_active && active_section == Section::Performance
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !color_visible {
        drawer.panel_rate = None;
    }
    let motion_allowed =
        qam_motion_foreground && !close && body_ui.is_rect_visible(body_clip);
    let motion_layer = body_ui.layer_id();
    let motion_scope = motion_allowed.then_some(QamTabScope {
        owner: (f.app.state.steam_id, f.app.state.phase == client::state::Phase::LoggedIn),
        page_epoch: bp.page_focus_epoch,
        surface: bp.surface,
        pane: content_pane,
        layer: motion_layer,
        ppp,
        scale: s,
    });
    let motion_epoch = bp.page_focus_epoch;
    drawer.tab_motion.observe(motion_scope, active_steam_tab, ui.ctx().cumulative_frame_nr(), now);
    // Start after any live banner: the rail, outer glass, banners and the
    // scroll masks keep their calibrated coordinates and aren't replayed.
    let tab_paint = drawer.tab_motion.scope.is_some().then(|| {
        let slide = drawer.tab_motion.slide.as_ref();
        let (outgoing, incoming) = slide.map_or((None, QamTabPose::SETTLED), |s| {
            qam_tab_poses(now - s.started, s.down)
        });
        body_ui.ctx().graphics_mut(|graphics| {
            let list = graphics.entry(motion_layer);
            let start = list.next_idx();
            if let Some(pose) = outgoing
                && let Some(paint) = slide.and_then(|s| s.outgoing.as_ref())
            {
                qam_replay_outgoing(list, paint, body_clip, pose);
            }
            (start, list.next_idx(), incoming)
        })
    });
    let mut help_nav = None;
    if voice_active || help_active || active_section != Section::Friends {
        drawer.voice_gesture.revoke();
    }
    close |= if voice_active {
        let ctx = rows.ui.ctx();
        let configure = super::qam_visible_configure_generation(ctx, bp.in_game());
        let frame = (ctx.viewport_id(), ctx.cumulative_frame_nr());
        let presented = rows.active && source_active && modal_clear && !animating && !close
            && !native_recalling && !editing && logged_in && login != 0
            && !f.app.exiting && !bp.recording_drawer_blocked() && !ctx.will_discard()
            && f.app.state.launch_epoch != 0 && f.app.state.launching.is_none()
            && (playing.is_none() || f.app.state.playing_revision != 0 && game_instance != 0)
            && (!bp.in_game() || configure.is_some());
        // D-pad entry still registers and paints the destination's focus rows.
        // Only carrying activation through the navigation/scroll edge is barred.
        let can_act = presented && !input.block_activate && input.stick == 0.0
            && drawer.voice_dispatch_frame != Some(frame);
        let owner = rows.ui.id().with((drawer.instance, drawer.visit, bp.page_focus_epoch,
            login, game_instance, wake_epoch, configure))
            .with((frame.0, f.app.state.launch_epoch, playing, f.app.state.playing_revision,
                ppp.to_bits(), s.to_bits()));
        let action = drawer.voice_view.as_ref().and_then(|view|
            voice::paint(&mut rows, &mut drawer.voice_controls, owner, view, &f.app.state, now,
                presented, can_act));
        if let Some(action) = action
            && let Some(effect) = action.dispatch(&f.app.client, &f.app.state, rows.ui, now)
        {
            drawer.voice_dispatch_frame = Some(frame);
            match effect {
                voice::Effect::Requested => play_sound(rows.ui.ctx(), bp, f, Cue::Confirm),
                voice::Effect::Review(route) => {
                    voice_origin = bp.begin_qam_voice(&f.app.state, rows.ui.ctx(), route, now);
                }
            }
            rows.ui.ctx().request_repaint();
        }
        voice_origin.is_some()
    } else if help_active {
        help_nav = if matches!(&drawer.help_visit, HelpVisit::Report { .. }) {
            draw_scoped_help_report(
                &mut rows,
                gap12,
                &mut drawer.report,
                logged_in,
                modal_clear && !animating && !body_input_blocked && focused && !close && !f.app.exiting,
                input.help_back,
            )
        } else {
            let nav = draw_help_visit(&mut rows, gap12, &mut drawer.help_visit, bp, f, pad_mode);
            if input.help_back { Some(HelpNav::Back) } else { nav }
        };
        if help_nav == Some(HelpNav::Enter(HelpEntry::Support))
            && let HelpSupport::Local(owner) = help_support
        {
            // This page is local. Its existing external Steam Support action
            // has a separate consent surface; Help never opens a browser.
            help_nav = None;
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            bp.open(Page::Support(owner, None), f.now);
            true
        } else {
            false
        }
    } else {
        match active_section {
            Section::System => {
                if steam_skin {
                    let input_clear = modal_clear && focused && !animating && !close;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let audio_ready = {
                        let ctx = rows.ui.ctx();
                        let eligible = input_clear && rows.active && !ctx.will_discard()
                            && logged_in && login != 0
                            && (playing.is_none() || game_instance != 0)
                            && !f.app.demo && !f.app.exiting
                            && (!bp.in_game() || super::qam_visible_configure_generation(ctx, true).is_some());
                        let ready = drawer.controls.sync_audio_scope(bp, f, eligible).is_some();
                        let scope = ready.then_some((f.app.state.steam_id, login, game_instance));
                        if drawer.mic_gain_scope != scope {
                            drawer.mic_gain_request = None;
                            drawer.mic_gain_scope = scope;
                            drawer.qam_output = QamOutputUi::default();
                        }
                        if !ready {
                            drawer.mic_gain_request = None;
                            drawer.controls.reset_app_volume();
                            drawer.qam_output = QamOutputUi::default();
                        }
                        ready
                    };
                    quick_settings::begin_row_reveal_pass(rows.ui.ctx(), section.scroll.pos, manual_scroll);
                    let mut system_action_admitted = bluetooth_recalling;
                    let navigate = steam_quick_settings_rows(
                        &mut rows,
                        bp,
                        f,
                        step,
                        content_pane,
                        viewport,
                        section.scroll.pos > 0.5,
                        &mut drawer.night_mode,
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        &mut drawer.mic_level_pct,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        &mut drawer.mic_gain_request,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        audio_ready,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        &mut drawer.qam_output,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        &mut drawer.qam_radio,
                        drawer.instance, drawer.visit, login,
                        input_clear, native_recalling,
                        &mut system_action_admitted,
                        &mut pending_row_reveal,
                        &mut revealed_row_focused,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        &mut drawer.controls,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        &mut drawer.steam_recording,
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        &palette,
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        &mut drawer.recording_notice,
                    );
                    navigate
                } else {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    drawer.controls.show(&mut rows, bp, f, step);
                    system_rows(
                        &mut rows,
                        bp,
                        f,
                        step,
                        false,
                        &palette,
                        &mut drawer.night_mode,
                        &mut drawer.recording_notice,
                    )
                }
            }
            Section::Performance => {
                let perf_app = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
                    perf_profile_app_for_playback(playing, &bp.page(), bp.playback)
                } else { perf_profile_app(playing, &bp.page()) };
                let launch = perf_profile::launch_preference(&rows, bp, f, perf_app);
                // A visible QAM covers the actual game: an old presented
                // receipt cannot remain a current success under that cover.
                let shortcut_hud = bp.managed_shortcut_hud_observation(f.app,
                    drawer_surface || bp.in_game() || rows.ui.is_visible());
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let game_hud_visit = if drawer_surface && steam_skin && bp.active
                    && drawer.closing.is_none() && !animating && modal_clear
                    && native_qam_uncovered(bp, rows.ui.ctx()) && !f.app.exiting
                    && f.app.state.launching.is_none()
                    && !f.app.resume.as_ref().is_some_and(|manager| manager.has_pending())
                    && !rows.ui.ctx().will_discard()
                {
                    // Native sheet receives the live ROOT editor scope, not
                    // the output/HUD receipt. Opening QAM retires that receipt.
                    hud_scope.filter(|scope| bp.managed_game_hud_profile.scope == Some(*scope)
                        && Some(scope.app) == perf_app)
                        .and_then(|scope| painted_scope.and_then(|paint|
                            hud_state::CoveredHudVisit::from_context(scope, paint, rows.ui.ctx())))
                } else { None };
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let game_hud_playback = bp.playback;
                let early_profile = steam_skin && !f.app.demo;
                if steam_skin {
                    let owner = Id::new((
                        f.app.state.steam_id, login, wake_epoch, drawer.instance, drawer.visit,
                        bp.page_focus_epoch, active_steam_tab.tab_id(),
                    ))
                    .with((playing, perf_app, f.app.state.playing_revision, game_instance))
                    .with((s.to_bits(), ppp.to_bits()));
                    let settled = rows.active && !animating && modal_clear && !native_recalling
                        && bp.shortcut_picker.is_none() && !f.app.exiting && !preset_owns_frame
                        && drawer.tab_motion.slide.is_none() && !manual_scroll
                        && section.scroll.pos == section.scroll.target
                        && rows.ui.opacity() >= 0.99;
                    let repeated_a = rows.ui.input(|i| i.raw.events.iter().any(|e| matches!(e,
                        egui::Event::Key { key: egui::Key::Enter | egui::Key::Space,
                            pressed: true, repeat: true, .. })));
                    let mut edit_input = QamPerfEditInput::from_pending(&input, settled, prev_focus, repeated_a);
                    // The independent Odin drawer has a different context
                    // and bridge queue; it cannot borrow the ROOT SDL proof.
                    edit_input.track_pad = !drawer_surface;
                    begin_qam_perf_edits(rows.ui.ctx(), owner, viewport, edit_input);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let defer_color_note = early_profile;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if color_visible {
                    drawer.color.enter(f.app.demo);
                    if !defer_color_note {
                        drawer.color.before(&mut rows, f);
                    } else if !drawer.color.before_menu_ready() {
                        // before() owns the once-per-menu historical receipt and its read-only note.
                        // Drain the same receiver before taking LiveContext, without advancing
                        // interactive rows. Its requested guard prevents a second device query.
                        let sample_ui = clipped_child(ui, viewport, Rect::NOTHING);
                        let mut sample_focus = Focus::default();
                        let mut sample_rows = DrawerRows {
                            ui: &sample_ui, theme: &theme, focus: &mut sample_focus,
                            clip: Rect::NOTHING, span, y: top, s, active: false,
                            place: Place::Page, open_style: true,
                        };
                        drawer.color.before(&mut sample_rows, f);
                    }
                }
                if !f.app.demo {
                    let live = perf_status::LiveContext {
                        #[cfg(target_os = "linux")]
                        decky: drawer.decky.plugin_counts(),
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        sway_summary: if color_visible { drawer.color.summary() } else { None },
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        color_report: if color_visible { drawer.color.report() } else { None },
                        _marker: std::marker::PhantomData,
                    };
                    let profile = &mut drawer.perf_profile;
                    let battery_request = drawer.perf_status.show(&mut rows, bp, f, live, |rows| {
                        if early_profile {
                            profile.show(rows, f, perf_app, step, shortcut_hud, &launch);
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            if let Some(witness) = game_hud_visit {
                                let current = ManagedHudSession::current(f.app, game_hud_playback)
                                    .filter(|_| f.app.state.launching.is_none()
                                        && !f.app.resume.as_ref().is_some_and(|manager| manager.has_pending()))
                                    .and_then(|scope| painted_scope.and_then(|paint|
                                        hud_state::CoveredHudVisit::from_context(scope, paint, rows.ui.ctx())));
                                let level = profile.current_qam_hud_level(witness.session());
                                if hud_state::should_observe_after_collapsing(current, Some(witness), level)
                                    && !rows.ui.ctx().will_discard()
                                {
                                    rows.note(t!("Close Quick Access to observe the HUD."));
                                }
                            }
                        }
                        !early_profile || profile.diagnostics_open()
                    });
                    battery_open = battery_request.filter(|_| active && !input.block_activate
                        && !body_input_blocked && !animating && native_qam_uncovered(bp, rows.ui.ctx()));
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if color_visible && defer_color_note && !drawer.perf_profile.steam_basic_view() && drawer.color.before_menu_ready() {
                    drawer.color.before(&mut rows, f);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if color_visible && !f.app.demo && (!steam_skin || !drawer.perf_profile.steam_basic_view()) {
                    panel_rate_row(
                        &mut rows,
                        step,
                        &mut drawer.panel_rate,
                        &mut drawer.panel_calibration,
                        &mut drawer.selected_refresh,
                        f,
                    );
                }
                if !early_profile {
                    drawer.perf_profile.show(&mut rows, f, perf_app, step, shortcut_hud, &launch);
                }
                let close_performance = if steam_skin && drawer.perf_profile.steam_basic_view() {
                    false
                } else {
                    performance_rows(&mut rows, bp, f, step, steam_skin, &palette)
                };
                if steam_skin && let Some(id) = rows.focus.current {
                    let label = if id == qa_id("perf-advanced-view")
                        && rows.focus.reader_visible_focus(rows.ui.ctx()) == Some(id)
                        && let Some((face, Place::Page)) = rows.focus.focused()
                    {
                        super::steam_ui::qam::performance::take_view_mode_label(rows.ui, face, rows.active)
                    } else {
                        reader_perf_static_label(id)
                    };
                    if let Some(label) = label { offer_qam_reader(&rows, id, label); }
                }
                if steam_skin
                    && let Some((id, rect)) = end_qam_perf_edits(rows.ui.ctx())
                {
                    pending_row_reveal = Some((id, rect.translate(vec2(0.0, -top))));
                }
                close_performance
            }
            Section::Notifications => notification_rows(
                &mut rows, bp, f, steam_skin, &palette, &mut drawer.notification_preferences_open,
            ),
            Section::Media => {
                let scope = (steam_skin && modal_clear && bp.active && !close
                    && logged_in && login != 0 && !f.app.demo && !f.app.exiting)
                    .then(|| QamSoundtrackScope {
                        owner: f.app.state.steam_id, login, drawer: drawer.instance, visit: drawer.visit,
                        page: bp.page_focus_epoch, wake: wake_epoch, viewport: rows.ui.ctx().viewport_id(),
                    });
                let admit = !close && !animating && !body_input_blocked
                    && !input.block_activate && native_qam_uncovered(bp, rows.ui.ctx());
                let detail_admit = source_active && !native_recalling && !editing
                    && input.dir.is_none() && input.stick == 0.0;
                let neutral = !input.press && input.dir.is_none() && input.stick == 0.0;
                let detail = draw_qam_soundtrack(
                    &mut rows, f.app, &mut section.soundtrack_presented, scope,
                    admit, detail_admit, neutral,
                );
                if let Some(detail) = detail
                    && open_qam_soundtrack_detail(bp, f.app, rows.ui.ctx(), detail, section.scroll.pos, f.now)
                {
                    soundtrack_opened = true;
                    play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                    true
                } else {
                    let browse = help_action(
                        &mut rows, qa_id("browse-soundtracks"), t!("Browse soundtracks"), true, gap12,
                    ).0;
                    if browse && bp.browse_soundtracks_from_qam(f.now) {
                        section.soundtrack_presented = QamPresentedGate::default();
                        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                        true
                    } else {
                        if browse { rows.ui.ctx().request_repaint(); }
                        false
                    }
                }
            }
            Section::Friends => {
                // Only the true native in-game Steam drawer can own a lobby
                // review; the launcher/generic Friends path is unchanged.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let lobby_resume_clear=!f.app.resume.as_ref().is_some_and(|manager| manager.has_pending());
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let lobby_resume_clear=false;
                let lobby_scope=if native_odin && steam_skin && drawer_surface && source_active
                    && active && rows.active && rows.ui.is_visible() && rows.ui.is_enabled()
                    && rows.ui.opacity()>=0.99 && !rows.ui.is_sizing_pass()
                    && !close && !animating && modal_clear && !body_input_blocked
                    && !editing && !native_recalling && !bluetooth_recalling && drawer.stop.0.is_none()
                    && !f.app.demo && !f.app.exiting && logged_in && lobby_resume_clear
                    && client::store::preview_root().is_none()
                    && std::env::var("AURORA_ISOLATED_PROBE").as_deref()!=Ok("1")
                    && let super::Playback::Steam(app)=bp.playback
                {
                    lobby_invites::Scope::from_state(&f.app.state,app,lobby_invites::Visit {
                        drawer:drawer.instance,visit:drawer.visit,page:bp.page_focus_epoch,
                        login,game_instance,wake:wake_epoch,viewport:rows.ui.ctx().viewport_id(),
                    })
                }else{None};
                let candidates=if lobby_scope.is_some() {
                    lobby_invite_candidates(&f.app.state,&f.app.prefs)
                }else{Vec::new()};
                let game=if lobby_scope.is_some() {
                    playing.map(|id|game_name(&f.app.state,id)).unwrap_or_default()
                }else{String::new()};
                let neutral=!input.press && input.dir.is_none() && input.stick==0.0
                    && !manual_scroll && rows.ui.input(|i| !i.pointer.any_down()
                        && !i.pointer.any_pressed() && !i.pointer.any_released()
                        && !i.key_down(egui::Key::Enter) && !i.key_down(egui::Key::Space));
                let (lobby_owns,nav)=drawer.friend_cache.lobby.show(&mut rows,&f.app.state,
                    &f.app.client,lobby_scope,&candidates,&game,section.scroll.pos,
                    !input.block_activate && !manual_scroll && !repeat_confirm && !input.lobby_back,neutral);
                if let Some(nav)=nav {
                    rows.focus.take_press();
                    rows.focus.retire_drawer_pointer_for_repaint();
                    rows.focus.redirect_direction(nav.focus);
                    section.scroll.pos=nav.scroll;
                    section.scroll.target=nav.scroll;
                    section.steam_manual_row=None;
                }
                if lobby_owns {
                    false
                } else if nav.is_some() || input.lobby_back {
                    // The return frame registers the real ordinary focus
                    // rows without allowing any old press to activate them.
                    let was_active=rows.active;
                    rows.active=false;
                    let _=friend_rows(&mut rows,bp,f,&mut drawer.friend_cache,gap12);
                    rows.active=was_active;
                    false
                } else {
                if steam_skin && !f.app.demo && !f.app.exiting && !close && !animating && modal_clear {
                    if let Some(route) = qam_voice_row(&mut rows, bp, f, drawer.instance, drawer.visit,
                        &mut drawer.voice_gesture) {
                        voice_origin = bp.begin_qam_voice(&f.app.state, rows.ui.ctx(), route, now);
                    }
                } else {
                    drawer.voice_gesture.revoke();
                }
                if voice_origin.is_some() { true }
                else { friend_rows(&mut rows, bp, f, &mut drawer.friend_cache, gap12) }
                }
            },
            #[cfg(target_os = "linux")]
            Section::Decky => {
                let detail = match bp.page() {
                    Page::Game(id) | Page::GameManage(id) => Some(id),
                    _ => None,
                };
                // A second event drain can run between poll() and rendering.
                #[cfg(target_arch = "aarch64")]
                let ready = {
                    if let Some(wait) = qam_wake_delay(false, bp.decky_pending.poll) {
                        rows.ui.ctx().request_repaint_after(wait);
                    }
                    !bp.decky_pending.poll && !bp.decky_pending.apps && !bp.decky_pending.game
                };
                #[cfg(not(target_arch = "aarch64"))]
                let ready = true;
                let lock_screen_active = bp.pin_modal_open() || bp.is_lock_screen_active();
                drawer.decky.set_lock_screen_active(lock_screen_active);
                let live_scope = (ready && rows.active && !rows.ui.ctx().will_discard()
                    && focused && !close && !lock_screen_active
                    && logged_in && f.app.state.online() && !f.app.demo && !f.app.exiting
                    && client::store::preview_root().is_none()
                    && login != 0 && f.app.state.launch_epoch != 0
                    && (playing.is_none() || game_instance != 0))
                    .then_some(decky::LiveScope {
                        owner: f.app.state.steam_id, transport: f.app.state.launch_epoch,
                        login, playback: bp.playback, revision: f.app.state.playing_revision,
                        game_instance, wake: wake_epoch, visit: drawer.visit, drawer: drawer.instance,
                        viewport: rows.ui.ctx().viewport_id(),
                    });
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let hud_level = live_scope.and_then(|_| ManagedHudSession::current(f.app, bp.playback))
                    .filter(|_| f.app.state.launching.is_none()
                        && !f.app.resume.as_ref().is_some_and(|manager| manager.has_pending()))
                    .and_then(|scope| drawer.perf_profile.current_qam_hud_level(scope))
                    .map(|level| level as u8);
                #[cfg(not(target_arch = "aarch64"))]
                let hud_level = None;
                let live_now = Instant::now();
                #[cfg(target_arch = "aarch64")]
                let observed_mute = |since| bp.sys_status.controls.decky_output_mute(live_now, since);
                #[cfg(not(target_arch = "aarch64"))]
                let observed_mute = |_| None;
                let live = drawer.decky.project_live(live_scope, live_now, hud_level, observed_mute);
                decky_nav = drawer.decky.show(
                    &mut rows, f, bp.playback, detail, ready, _decky_accessibility, live,
                );
                false
            }
        }
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !close && color_visible && (!steam_skin || !drawer.perf_profile.steam_basic_view()) {
        drawer.color.show(&mut rows, f);
    }
    if !close && !help_active && active_section == Section::Performance && f.app.demo {
        let live = perf_status::LiveContext {
            #[cfg(target_os = "linux")]
            decky: drawer.decky.plugin_counts(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            sway_summary: if color_visible { drawer.color.summary() } else { None },
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            color_report: if color_visible { drawer.color.report() } else { None },
            _marker: std::marker::PhantomData,
        };
        let _ = drawer.perf_status.show(&mut rows, bp, f, live, |_| true);
    }
    if close || drawer.closing.is_some() || help_active || active_section != Section::Performance {
        drawer.perf_status.leave();
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if close || drawer.closing.is_some() || help_active || active_section != Section::System {
        drawer.controls.reset_app_volume();
        drawer.mic_gain_request = None;
        drawer.mic_gain_scope = None;
        drawer.qam_output = QamOutputUi::default();
        drawer.steam_recording.cancel_review(f.app);
    }
    let height = rows.y - top + if steam_skin { STEAM_QAM_BOTTOM_SPACE * s } else { 16.0 * s };
    if !close && bp.active && bp.page_focus_epoch == motion_epoch && let Some(wait) = rail_icon_wake {
        ui.ctx().request_repaint_after(wait);
    }
    if let Some((start, live_start, incoming)) = tab_paint {
        if close || !bp.active || bp.page_focus_epoch != motion_epoch {
            // The active row may close or leave QAM while it is being drawn.
            // Do not submit our replay into that now-stale frame.
            body_ui.ctx().graphics_mut(|graphics| {
                let list = graphics.entry(motion_layer);
                for i in start.0..live_start.0 {
                    list.mutate_shape(egui::layers::ShapeIdx(i), |entry| entry.shape = egui::Shape::Noop);
                }
            });
            drawer.tab_motion = QamTabMotion::default();
        } else {
            drawer.tab_motion.painted = body_ui.ctx().graphics_mut(|graphics| {
                let list = graphics.entry(motion_layer);
                let end = list.next_idx().0;
                if incoming != QamTabPose::SETTLED {
                    for i in live_start.0..end {
                        list.mutate_shape(egui::layers::ShapeIdx(i), |entry| {
                            qam_apply_tab_pose(entry, body_clip, incoming);
                        });
                    }
                }
                // Bound one prior frame; no input, GPU callbacks, or plugin
                // view state can be held by the transition.
                if end.saturating_sub(start.0) > QAM_TAB_SNAPSHOT_LIMIT {
                    return None;
                }
                let shapes: Vec<_> = list.all_entries().skip(start.0)
                    .filter(|item| item.clip_rect.is_positive() && qam_shape_can_replay(&item.shape))
                    .cloned().collect();
                (!shapes.is_empty()).then_some(QamTabPaint { clip: body_clip, shapes })
            });
            if let Some(slide) = &drawer.tab_motion.slide {
                let remaining = QAM_TAB_WINDOW - (now - slide.started);
                if remaining > 0.0 {
                    ui.ctx().request_repaint_after(Duration::from_secs_f64(remaining.min(1.0 / 60.0)));
                }
            }
        }
    }
    // The stock Performance top view previews the next switch up to the
    // footer edge. Keep the normal fade once the user scrolls.
    if steam_skin && !(launcher_performance && section.scroll.pos <= 0.0) {
        paint_steam_qam_scroll_fades(
            body_ui.painter(),
            viewport,
            section.scroll.pos,
            height,
            s,
            palette.qam_panel_bg,
            section.focus.focused(),
        );
    }
    // End-of-body proof comes from the actual focus registry, not a list of
    // expected rows or the previous screen. Only one bounded reveal is tried.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_navigation_ready = drawer_surface && steam_skin && body_active && source_active
        && !close && !animating && !editing && !ui.is_sizing_pass() && ui.opacity() >= 0.99
        && drawer.tab_motion.slide.is_none() && body_clip.is_finite() && body_clip.is_positive()
        && body_ui.is_rect_visible(body_clip) && motion_epoch == bp.page_focus_epoch;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if native_navigation_ready && let Some(mut recall) = drawer.native_recall.take() {
        let stable = hud_scope == Some(recall.game)
            && ManagedHudSession::current(f.app, bp.playback) == Some(recall.game)
            && active_steam_tab == recall.tab;
        let neutral = ui.input(|i| !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released());
        let binding = (stable && neutral)
            .then(|| native_qam_row_binding(recall.tab, recall.bookmark.id, bp)).flatten();
        match recall.placement(section, ui.ctx(), binding.as_ref(), body_clip, viewport, height) {
            NativeQamPlacement::Focus(id) => {
                section.focus.current = Some(id);
                section.focus.by_pointer = false;
                section.steam_manual_row = Some(id);
            }
            NativeQamPlacement::Scroll(target) => {
                section.scroll.pos = target;
                section.scroll.target = target;
                recall.staged = true;
                drawer.native_recall = Some(recall);
            }
            NativeQamPlacement::Default => {
                // Row disappeared, changed device, no longer fits or could
                // not be uniquely registered after relayout. Use stock entry.
                section.focus.current = None;
                section.scroll = Scroller::default();
                section.steam_manual_row = None;
                drawer.reopening_input |= !neutral;
            }
        }
        ui.ctx().request_repaint();
    }
    // Settings returned through its exact original page. Commit only focus
    // (never an activation) once the real same-owner row is registered.
    if bluetooth_recalling && steam_skin && body_active && source_active && modal_clear
        && !close && !animating && !editing && !ui.ctx().will_discard()
        && drawer.tab_motion.slide.is_none() && let Some(recall) = drawer.bluetooth_recall.take()
    {
        let neutral = ui.input(|i| !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released());
        let id = recall.entry.id();
        if neutral && viewport == recall.scope.bounds && section.focus.exists(id) {
            section.focus.current = Some(id);
            section.focus.by_pointer = false;
            section.steam_manual_row = Some(id);
        } else {
            section.focus.current = None;
            section.scroll = Scroller::default();
            section.steam_manual_row = None;
            drawer.reopening_input = true;
        }
        ui.ctx().request_repaint();
    }
    let did_reveal = steam_skin && body_active && !close && !manual_scroll && !native_recalling && !bluetooth_recalling && !ui.ctx().will_discard()
        && pending_row_reveal.is_some_and(|(_id, row)| {
            let target = section.scroll.target;
            let accepted = section.reveal_pending_steam_row(viewport, height, s, row);
            if accepted && section.scroll.target != target {
                ui.ctx().request_repaint();
            }
            accepted
        });
    #[cfg(target_os = "linux")]
    let fallback_focus = if decky_subpage {
        drawer.decky.subpage_default_focus()
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let fallback_focus: Option<Id> = None;
    let initial_assigned = if !scoped_input_active && prev_focus.is_some() {
        // The inert owner-transition paint cannot discard the former logical
        // focus. Revalidate it on the next accepting paint against real rows.
        false
    } else if did_reveal {
        // The old row can scroll out before the next usable row is fully
        // visible. Preserve its logical identity, not a fallback rail/mixer.
        false
    } else if let Some(target) = fallback_focus.or(help_focus) {
        section.focus.end(&[target], target)
    } else if let Some(assigned) = finish_decky_rail_entry(
        &mut section.focus, active_steam_tab, decky_rail_focus.filter(|_| active && !close),
        input.enter_decky_body, steam_rail_activation,
    ) {
        assigned
    } else {
        let fallback_tab = if steam_skin { active_steam_tab.tab_id() } else { qa_tab_id(active_section) };
        if entered_empty && !preferred_entry.is_empty() {
            section.focus.end_drawer_entry(&preferred_entry, fallback_tab)
        } else {
            let candidates = if voice_active {
                vec![fallback_tab]
            } else {
                initial_host_focus_candidates(
                    active_section, help_active, playing, steam_skin.then_some(active_steam_tab),
                )
            };
            section.focus.end(&candidates, fallback_tab)
        }
    };
    if initial_assigned {
        ui.ctx().request_repaint();
    } else if !native_recalling && prev_focus.is_some() && section.focus.current != prev_focus
        && (input.dir.is_some() || revealed_row_focused)
    {
        play_sound(body_ui.ctx(), bp, f, Cue::FocusMove);
    }
    if !steam_skin
        && let Some((rect, Place::Page)) = section.focus.focused()
    {
        section.focus.ring_around_clipped(rect, 12.0 * s, body_clip);
    }
    let footer = take_steam_footer(body_ui.ctx());
    let sticky_header = take_steam_sticky_header(body_ui.ctx());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_bookmark = (native_navigation_ready && !native_recalling
        && !drawer.perf_profile.diagnostics_open() && drawer.battery_details.is_none()
        && !drawer.perf_profile.preset_preview.is_open() && drawer.qam_output.preview.is_none()
        && drawer.steam_recording.manual.review.is_none()).then(|| {
        let game = hud_scope.filter(|game| ManagedHudSession::current(f.app, bp.playback) == Some(*game))?;
        let id = section.focus.reader_visible_focus(ui.ctx())?;
        let (row, Place::Page) = section.focus.focused()? else { return None };
        let binding = native_qam_row_binding(active_steam_tab, id, bp)?;
        NativeQamBookmark::capture(id, binding, row, body_clip).map(|bookmark| (game, bookmark))
    }).flatten();
    if steam_skin && body_active && !close && !did_reveal && !native_recalling {
        section.reveal_steam_row_with_sticky_header(
            viewport,
            height,
            s,
            manual_scroll,
            footer,
            sticky_header.as_ref(),
        );
    }
    scroll_body_with_follow(
        &body_ui,
        &section.focus,
        &mut section.scroll,
        viewport,
        height,
        input.stick * 44.0 * s,
        body_active && !close && !native_recalling,
        !did_reveal && !(steam_skin && sticky_header.is_some()),
    );
    if steam_skin && active_steam_tab == SteamRailTab::Performance {
        section.finish_performance_view(was_basic, drawer.perf_profile.steam_basic_view());
    }
    // In Steam Game Mode, rows render white-fill/dark-ink focus directly; suppress Aurora's accent ring.
    if !steam_skin {
        section.focus.paint_ring(ui, &theme, s, 12.0 * s, body_clip);
    }
    #[cfg(target_os = "linux")]
    if let Some(nav) = decky_nav {
        #[cfg(target_arch = "aarch64")]
        let native_back = drawer_surface && matches!(&nav, decky::Navigation::Back | decky::Navigation::Reconnect);
        #[cfg(not(target_arch = "aarch64"))]
        let native_back = false;
        if native_back {
            #[cfg(target_arch = "aarch64")]
            { drawer.native_decky_returned |= drawer.decky.back(section); }
        } else {
            drawer.decky.navigate(nav, section);
        }
        ui.ctx().request_repaint();
    }
    if !close && steam_tab_clicked.is_none() && let Some(nav) = help_nav {
        ui.ctx().memory_mut(|m| m.surrender_focus(qa_id("help-draft-edit")));
        let leaving_report = nav == HelpNav::Back
            && matches!(&drawer.help_visit, HelpVisit::Report { .. });
        drawer.footer_help_visit = drawer.footer_help_visit.wrapping_add(1);
        apply_help_nav(&mut drawer.help_visit, section, nav, help_support);
        if leaving_report {
            drawer.report.leave();
        } else if nav == HelpNav::Enter(HelpEntry::Report)
            && matches!(&drawer.help_visit, HelpVisit::Report { .. })
        {
            // The public destination is primary; entering Report must not
            // automatically enter the optional private draft editor.
            enter_help_view(section, scoped_help_report_focus(&drawer.report));
        }
        if steam_skin { drawer.body_input_gate.selected(SteamRailTab::Help); }
        let back = matches!(nav, HelpNav::Back | HelpNav::ReportFocus { back: true, .. });
        play_sound(ui.ctx(), bp, f, if back { Cue::Back } else { Cue::Confirm });
        ui.ctx().request_repaint();
    }
    if !bp.active {
        return None;
    }
    if !scoped_input_active {
        let (neutral, released) = ui.input(|i| (
            !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released(),
            i.pointer.any_released(),
        ));
        let visible = source_active && !close && !animating && ui.is_visible() && ui.opacity() >= 0.99
            && body_clip.is_positive() && body_clip.is_finite() && body_ui.is_rect_visible(body_clip)
            && bp.page_focus_epoch == preset_scope.page_epoch && native_qam_uncovered(bp, ui.ctx())
            && f.app.qam_identity_epochs() == (scope_login, scope_game_instance)
            && f.app.state.steam_id == preset_scope.owner && f.app.state.launch_epoch == preset_scope.launch_epoch
            && f.app.state.playing == preset_scope.playing && f.app.state.playing_revision == preset_scope.revision
            && current_wake_epoch() == preset_scope.wake_epoch
            && !drawer.preset_owns_input() && !ui.ctx().will_discard();
        if drawer.scoped_input.presented(input_frame, visible, neutral) || visible && released {
            ui.ctx().request_repaint();
        }
    }
    if body_input_blocked {
        // This paint itself was inert. Release only for a subsequent input
        // frame and only after the real destination has reached its hitboxes.
        // A touch that began on an invisible page may not be replayed on release.
        let (pointer_busy, pointer_released) = ui.input(|i| (
            i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released(),
            i.pointer.any_released(),
        ));
        let visible = active && !close && !animating && ui.is_visible() && ui.opacity() >= 0.99
            && body_clip.is_positive() && body_clip.is_finite() && body_ui.is_rect_visible(body_clip)
            && bp.page_focus_epoch == motion_epoch && !drawer.preset_owns_input() && !bp.osk_open()
            && !bp.pin_modal_open() && !bp.is_lock_screen_active()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !bp.launch_dialog && !bp.guide_chord_sheet && bp.menu.is_none()
            && bp.game_gear_menu.is_none() && bp.shortcut_picker.is_none() && !f.app.exiting;
        let aligned = drawer.tab_motion.slide.is_none();
        drawer.body_input_gate.presented(active_steam_tab, aligned, visible, pointer_busy);
        if !drawer.body_input_gate.blocked() || (aligned && visible && pointer_released) {
            // Release itself is inert, so request one neutral frame even if
            // reduced motion removed the animation's usual repaint authority.
            ui.ctx().request_repaint();
        }
    }
    if close {
        drawer.close(now);
        if let Some(cue) = drawer.pending_sound.take() {
            play_sound(ui.ctx(), bp, f, cue);
        }
        ui.ctx().request_repaint();
    } else if let Some(action) = steam_tab_clicked {
        let changed = drawer.apply_steam_rail_selection(action);
        if let Some(cue) = drawer.pending_sound.take() {
            play_sound(ui.ctx(), bp, f, cue);
        }
        if changed { ui.ctx().request_repaint(); }
    } else if let Some(tab) = tab_clicked {
        let changed = drawer.help_active || drawer.section != tab || drawer.sections[tab.index()].focus.current != Some(qa_tab_id(tab));
        drawer.select(tab);
        if let Some(cue) = drawer.pending_sound.take() {
            play_sound(ui.ctx(), bp, f, cue);
        }
        let focus = &mut drawer.sections[tab.index()].focus;
        let pointer_changed = focus.by_pointer;
        focus.current = Some(qa_tab_id(tab));
        focus.by_pointer = false;
        if changed || pointer_changed { ui.ctx().request_repaint(); }
    }
    #[cfg(target_os="linux")]
    {
        if drawer.closing.is_none() {
            let owner = (focused && !body_input_blocked && !drawer.body_input_gate.blocked()
                && !drawer.help_active && drawer.section == Section::Decky
                && !bp.pin_modal_open() && !bp.is_lock_screen_active()
                && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
                && !bp.launch_dialog && !bp.guide_chord_sheet && bp.menu.is_none()
                && f.app.state.phase == client::state::Phase::LoggedIn).then_some(f.app.state.steam_id);
            let web_physical = drawer.owns_web_text(ui.ctx(), owner);
            if let Some(id) = drawer.decky.keyboard(ui, screen, s, &theme, now, owner, drawer.receipt_text_shield, web_physical) {
                drawer.pending = PendingInput::default();
                let focus = drawer.active_focus_mut();
                focus.current = Some(id);
                focus.by_pointer = false;
                focus.take_press();
            }
            if let Some(reason) = drawer.decky.take_web_close_reason() {
                #[cfg(target_arch = "aarch64")]
                if drawer_surface { drawer.native_decky_returned = true; }
                drawer.web_shield.on_closed(
                    ui.ctx().cumulative_frame_nr(),
                    std::time::Instant::now(),
                    reason,
                );
            }
        }
        drawer.receipt_text_shield = false;
    }
    if !allow_preset_preview || drawer.closing.is_some() {
        drawer.perf_profile.preset_preview.dismiss();
    }
    drawer.preset_frame_scope = drawer.perf_profile.preset_preview.is_open().then_some(preset_scope);
    drawer.remember_preset_parent(preset_scope);
    if let Some(source) = battery_open
        && allow_preset_preview && !drawer.preset_owns_input()
        && drawer.closing.is_none() && !drawer.help_active && drawer.section == Section::Performance
        && drawer.visit == battery_scope.1 && native_qam_uncovered(bp, ui.ctx())
        && !ui.ctx().will_discard()
    {
        drawer.battery_details = Some(QamBatteryDetails {
            scope: battery_scope, source, focus: Focus::default(), presented: false, confirm: false,
        });
        drawer.scoped_input = QamPresentedGate::default();
        ui.ctx().request_repaint();
    }
    if drawer.report.owns_input() {
        let valid = focused && bp.active && !close && !animating && drawer.help_active
            && drawer.closing.is_none() && !body_input_blocked && modal_clear && !f.app.exiting
            && drawer.report.scope() == report_scope && report_scope.is_some();
        // On Linux pre-map capture already consumed the raw text; on other
        // hosts this handles the editor's real physical input directly.
        drawer.report.capture_text(ui.ctx(), valid);
        drawer.report.draw_editor(ui, screen, s, &theme, now, valid);
        drawer.pending = PendingInput { block_activate: true, ..Default::default() };
    }
    if let Some(scope) = report_scope.filter(|scope| drawer.report.owner() == Some((scope.account, scope.login))) {
        f.app.set_qam_report_draft(scope.account, scope.login, drawer.report.draft());
    }
    let native_paint = painted_scope.zip(steam_layout).and_then(|(scope, layout)| {
        let visible = layout.visible_panel().intersect(ui.clip_rect());
        if voice_origin.is_some() || soundtrack_opened || bp.surface != super::PictureSurface::Drawer
            || !visible.is_positive() || !ui.is_rect_visible(visible)
        {
            return None;
        }
        let footer = native_qam_footer_bounds(qam_screen, layout.panel_rect)?;
        let body = body_clip.intersect(ui.clip_rect());
        Some(NativeQamPaint {
            scope, picture_scale: f.s, text_scale_pct: ui_text_scale_pct, control_scale: s,
            body, footer,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            navigation: (!native_recalling).then_some(NativeQamNavigation { tab: scope.tab, row: native_bookmark }),
            readback: focused && modal_clear && !animating && !editing && !close && !f.app.exiting
                && !drawer.preset_owns_input() && !drawer.report.owns_input()
                && !drawer.body_input_gate.blocked() && !ui.is_sizing_pass() && ui.opacity() >= 0.99
                && body.is_finite() && body.is_positive() && body_ui.is_rect_visible(body)
                && ui.is_rect_visible(footer),
        })
    });
    drawer.record_footer_focus(
        ui, body_clip, header_clip,
        active && modal_clear && !editing && !close && !animating && !body_input_blocked
            && !f.app.exiting && bp.active && bp.library_filter_drawer.is_none()
            && bp.shortcut_picker.is_none(),
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some((scope, edit)) = hud_scope.zip(drawer.perf_profile.take_hud_edit())
        && ManagedHudSession::current(f.app, bp.playback) == Some(scope)
    {
        // The sealed choice has no authority to grant foreground or publish
        // Applied. The native logic independently rechecks both before use.
        bp.managed_game_hud_profile.accept(scope, edit);
    }
    if let Some(origin) = voice_origin {
        bp.qam_voice_return = Some(super::QamVoiceReturn { drawer, origin });
    } else if !soundtrack_opened {
        bp.quick_access = Some(drawer);
    }
    native_paint
}

// The route is a navigation destination, not a call/answer/join grant.
// Group navigation alone does not identify a particular live room or call,
// and Friends(None) can survive an incoming invitation replacement.
#[derive(Clone, PartialEq, Eq)]
struct QamVoiceTarget {
    session: model::voice::VoiceSessionScope,
    route: super::steam_ui::VoiceRoute,
    call: Option<model::voice::VoiceCallScope>,
    incoming: Vec<SteamId>,
    invites: Vec<model::voice::VoiceInviteTicket>,
}

impl QamVoiceTarget {
    fn current(state: &client::State) -> Option<Self> {
        use super::steam_ui::{self, VoiceNoticeKey, VoiceRoute};
        let session = steam_ui::voice_session(state)?;
        let projection = steam_ui::voice_projection(state);
        let route = projection.header_link().map_or(VoiceRoute::Friends(None), |link| link.route);
        if !steam_ui::voice_route_available(state, route) { return None; }
        let call = match projection.call {
            Some(VoiceNoticeKey::Call(scope, ..)) => Some(scope),
            _ => None,
        };
        let mut incoming: Vec<_> = state.voice.incoming.iter().copied()
            .filter(|&peer| peer != 0 && peer != session.account).collect();
        incoming.sort_unstable();
        incoming.dedup();
        let mut invites: Vec<_> = state.voice.incoming_tickets.iter().copied()
            .filter(|ticket| ticket.identifies(session)).collect();
        invites.sort_unstable_by_key(|ticket| (ticket.peer, ticket.voice_chat, ticket.generation));
        invites.dedup();
        Some(Self { session, route, call, incoming, invites })
    }
}

#[derive(Default)]
struct QamVoiceGesture {
    presented: Option<(Id, QamVoiceTarget)>,
    serial: u64,
    first_frame: u64,
    last_frame: u64,
}

impl QamVoiceGesture {
    fn revoke(&mut self) {
        self.presented = None;
    }

    fn observe(&mut self, frame: u64, owner: Id, target: QamVoiceTarget) -> Option<(Id, bool)> {
        let stable_owner = self.presented.as_ref().is_some_and(|(previous, value)|
            *previous == owner && *value == target
                && frame >= self.last_frame && frame.saturating_sub(self.last_frame) <= 1);
        if !stable_owner {
            // Never recycle a press key, even if A→B→A happens within one
            // egui frame or the row disappears and returns while held.
            self.serial = self.serial.checked_add(1)?;
            self.presented = Some((owner, target));
            self.first_frame = frame;
        }
        self.last_frame = frame;
        Some((owner.with(("qam-voice-target", self.serial)), frame > self.first_frame))
    }
}

fn qam_voice_navigation(
    ui: &Ui, gesture: &mut QamVoiceGesture, owner: Id, target: QamVoiceTarget,
    rect: Rect, clip: Rect, visible: bool, hit: &Hit, direction: bool,
) -> Option<super::steam_ui::VoiceRoute> {
    if !visible {
        gesture.revoke();
        return None;
    }
    let route = target.route;
    let (press_owner, previously_presented) =
        gesture.observe(ui.ctx().cumulative_frame_nr(), owner, target)?;
    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
    let primary = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let down = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on());
    let (pointer_ok, _) = primitives::visible_selection_pointer(
        ui, press_owner, rect, clip, previously_presented, primary, down,
    );
    let repeated = ui.input(|i| i.events.iter().any(|event| matches!(event,
        egui::Event::Key { pressed: true, repeat: true, .. })));
    (previously_presented && hit.activated && !repeated && !direction
        && (!clicked || pointer_ok)).then_some(route)
}

fn qam_voice_row(
    rows: &mut DrawerRows<'_>, bp: &BigPicture, f: &Frame<'_>, instance: u64, visit: u64,
    gesture: &mut QamVoiceGesture,
) -> Option<super::steam_ui::VoiceRoute> {
    let state = &f.app.state;
    let Some(target) = QamVoiceTarget::current(state) else {
        gesture.revoke();
        return None;
    };
    if !rows.active || !rows.ui.is_enabled() || rows.ui.ctx().will_discard()
        || !super::handoff::focused(rows.ui.ctx())
    {
        gesture.revoke();
        return None;
    }
    let rect = steam_qam_field_rect(rows, 48.0);
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    let visible = super::recording_full_rect(rect, clip);
    let id = qa_id("friend-voice");
    let hit = rows.focus.item(rows.ui, id, rect, if visible { clip } else { Rect::NOTHING }, rows.place);
    let owner = rows.ui.id().with((id, instance, visit, target.session.account, target.session.epoch))
        .with((state.launch_epoch, state.playing, state.playing_revision,
            super::qam_visible_configure_generation(rows.ui.ctx(), bp.in_game())));
    let route = qam_voice_navigation(rows.ui, gesture, owner, target, rect, clip, visible,
        &hit, rows.focus.last_dir.is_some());
    steam_skin_panels::paint_qam_action_row(rows.ui.painter(), rect, icons::CHAT,
        t!("Voice chat"), "", hit.focused && visible, false, rows.s, &SteamSkinPalette::steam_deck_dark());
    route
}

#[cfg(test)]
#[test]
fn w34_qam_voice_cross_frame_press_only_navigates_the_fresh_presented_target() {
    use super::steam_ui::VoiceRoute;
    use egui::{Event, Modifiers, PointerButton, RawInput};
    use model::voice::{Call, CallPhase, CallTarget, VoiceCallScope, VoiceInviteTicket, VoiceSessionScope};

    fn state(target: Option<CallTarget>, generation: u64, invite: Option<u64>) -> client::State {
        let mut state = client::State::default();
        state.steam_id = model::account_to_steam_id(1);
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_epoch = 3;
        let session = VoiceSessionScope { account: state.steam_id, epoch: 7 };
        state.voice_session_scope = Some(session);
        if let Some(target) = target {
            state.voice.call = Some(Call { target, phase: CallPhase::InCall, people: vec![],
                muted: false, deaf: false, mic_problem: None, speaker_problem: None });
            state.voice_call_scope = Some(VoiceCallScope { session, generation, target });
        }
        if let Some(generation) = invite {
            let peer = model::account_to_steam_id(4);
            state.voice.incoming = vec![peer];
            state.voice.incoming_tickets = vec![VoiceInviteTicket { session, peer,
                voice_chat: 99, generation }];
        }
        state
    }

    let ctx = egui::Context::default();
    let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 240.0));
    let rect = Rect::from_min_max(pos2(40.0, 60.0), pos2(280.0, 110.0));
    let id = qa_id("friend-voice");
    let pos = rect.center();
    let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
        pressed, modifiers: Modifiers::NONE };
    let down = || vec![Event::PointerMoved(pos), button(true)];
    let up = || vec![button(false)];
    let idle = state(None, 0, None);
    let peer = model::account_to_steam_id(2);
    let friend = state(Some(CallTarget::Friend(peer)), 10, None);
    let other = state(Some(CallTarget::Friend(model::account_to_steam_id(3))), 11, None);
    let group = state(Some(CallTarget::Room { group: 20, room: 21 }), 12, None);
    let new_room = state(Some(CallTarget::Room { group: 20, room: 22 }), 13, None);
    let incoming = state(None, 0, Some(14));
    let new_invite = state(None, 0, Some(15));

    let mut gesture = QamVoiceGesture::default();
    // The actual drawer keeps SectionState.focus between frames. Recreating
    // it here discards the observed primary down, so Focus rightly fences
    // every subsequent isolated release as an orphan rather than a click.
    let mut focus = Focus::default();
    focus.current = Some(id);
    let mut frame = |state: &client::State, events, visible, a| {
        let mut result = None;
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true,
            events, ..Default::default() }, |ui| {
            focus.begin(ui, None, a);
            let hit = focus.item(ui, id, rect, if visible { bounds } else { Rect::NOTHING }, Place::Page);
            if let Some(target) = QamVoiceTarget::current(state) {
                result = qam_voice_navigation(ui, &mut gesture, ui.id().with(id),
                    target, rect, bounds, visible, &hit, focus.last_dir.is_some());
            } else {
                gesture.revoke();
            }
        });
        output.textures_delta.clear();
        result
    };

    assert_eq!(frame(&idle, vec![], true, false), None);
    assert_eq!(frame(&idle, up(), true, false), None, "orphan release cannot navigate");
    assert_eq!(frame(&idle, down(), true, false), None);
    assert_eq!(frame(&friend, up(), true, false), None, "the new friend cannot inherit the old gesture");
    assert_eq!(frame(&friend, down(), true, false), None);
    assert_eq!(frame(&friend, up(), true, false), Some(VoiceRoute::Friends(Some(peer))));
    assert_eq!(frame(&friend, up(), true, false), None, "release cannot repeat navigation");
    // ABA and actual same-group room replacement both require a new press.
    assert_eq!(frame(&friend, down(), true, false), None);
    assert_eq!(frame(&other, vec![], true, false), None);
    assert_eq!(frame(&friend, up(), true, false), None, "A→B→A must not resurrect a held key");
    assert_eq!(frame(&group, vec![], true, false), None);
    assert_eq!(frame(&group, down(), true, false), None);
    assert_eq!(frame(&new_room, up(), true, false), None, "same Group route, different actual call");
    assert_eq!(frame(&new_room, down(), true, false), None);
    let route = frame(&new_room, up(), true, false);
    assert_eq!(route, Some(VoiceRoute::Group(20)));

    // Friends(None) is also the incoming route: same peer but different
    // invitation, or an ended invitation, must retire the contact.
    assert_eq!(frame(&incoming, vec![], true, false), None);
    assert_eq!(frame(&incoming, down(), true, false), None);
    assert_eq!(frame(&new_invite, up(), true, false), None);
    assert_eq!(frame(&new_invite, down(), true, false), None);
    assert_eq!(frame(&idle, up(), true, false), None);
    assert_eq!(frame(&idle, down(), true, false), None);
    assert_eq!(frame(&idle, vec![], false, false), None);
    assert_eq!(frame(&idle, up(), true, false), None, "hidden row cannot retain a press");
    assert_eq!(frame(&idle, down(), true, false), None);
    assert_eq!(frame(&idle, up(), true, false), Some(VoiceRoute::Friends(None)));
    // A freshly changed route is not an already presented controller target.
    assert_eq!(frame(&friend, vec![], true, true), None);
    assert_eq!(frame(&friend, vec![], true, false), None);
    assert_eq!(frame(&friend, vec![], true, true), Some(VoiceRoute::Friends(Some(peer))));
    drop(frame);

    // The actual production continuation accepts only State and changes the
    // navigation page; the active call and invitation state stay untouched.
    let before = new_room.voice.clone();
    let mut bp = BigPicture::default();
    bp.active = true;
    let mut output = ctx.run_ui(RawInput { focused: true, screen_rect: Some(bounds),
        ..Default::default() }, |ui| {
        let opened = bp.begin_qam_voice(&new_room, ui.ctx(), route.unwrap(), 1.0);
        assert!(opened.is_some());
        assert_eq!(bp.page(), Page::Voice(new_room.voice_session_scope.unwrap(), VoiceRoute::Group(20)));
    });
    output.textures_delta.clear();
    assert_eq!(new_room.voice, before);
}

fn draw_header(
    sections: &[Section], section: Section, focus: &mut Focus, ui: &mut Ui, f: &Frame<'_>, panel: Rect, tabs: Rect, active: bool, pad_mode: bool,
) -> (bool, Option<Section>) {
    let s = f.s;
    let p = ui.painter().with_clip_rect(panel);
    paint::line(
        &p,
        pos2(tabs.left(), panel.top() + 20.0 * s),
        Align2::LEFT_TOP,
        t!("Quick Access"),
        w::font_bold(30.0 * s),
        f.t.text,
        (tabs.width() - 64.0 * s).max(0.0),
    );
    let close = Rect::from_center_size(pos2(tabs.right() - 23.0 * s, panel.top() + 36.0 * s), vec2(46.0 * s, 46.0 * s));
    p.circle_filled(close.center(), 22.0 * s, egui::Color32::from_white_alpha(12));
    p.text(close.center(), Align2::CENTER_CENTER, icons::X, w::font(21.0 * s), f.t.text_dim);
    let clip = if active { ui.clip_rect() } else { Rect::NOTHING };
    let close_hit = focus.item(ui, qa_id("close"), close, clip, Place::Bar);
    if let Some(response) = close_hit.response {
        response.on_hover_text(t!("Close"));
    }
    if close_hit.focused {
        focus.ring_around_clipped(close, 23.0 * s, ui.clip_rect());
    }

    let notifications = f.app.state.notifications.as_ref().map_or(0, |n| n.unread);
    let friend_messages = f
        .app
        .state
        .unread
        .iter()
        .filter(|(id, _)| f.app.state.friends.get(id) == Some(&model::Relationship::Friend))
        .map(|(_, n)| n)
        .sum::<usize>();
    let badge_scale = (s * 0.8).min(tabs.width() / 220.0);
    let (left, right) = if pad_mode { ("LB", "RB") } else { ("Q", "E") };
    let left_badge = paint::glyph(&p, &f.t, tabs.left_center(), left, false, badge_scale, 0.0);
    let right_width = paint::glyph_width(&p, right, false, badge_scale);
    let right_badge = paint::glyph(&p, &f.t, tabs.right_center() - vec2(right_width, 0.0), right, false, badge_scale, 0.0);
    let gap = (8.0 * s).min(tabs.width() * 0.025);
    let start = left_badge.right() + gap;
    let stride = (right_badge.left() - gap - start).max(0.0) / sections.len() as f32;
    let mut clicked = None;
    for &tab in sections {
        let rect = Rect::from_min_size(
            pos2(start + tab.index() as f32 * stride, tabs.top()),
            vec2((stride - gap * 0.5).max(0.0), tabs.height()),
        );
        let hit = focus.item(ui, qa_tab_id(tab), rect, clip, Place::Bar);
        if hit.focused {
            focus.ring_around_clipped(rect, 12.0 * s, ui.clip_rect());
        }
        if let Some(response) = hit.response {
            response.on_hover_text(tab.label());
        }
        if hit.activated && tab != section {
            clicked = Some(tab);
        }
        let selected = tab == section;
        let fill = if selected {
            w::mix(f.t.raised, f.t.accent.gamma_multiply(0.24), 0.35)
        } else {
            egui::Color32::from_white_alpha(7)
        };
        let color = if selected { f.t.accent } else { f.t.text_dim };
        let text_color = if selected { f.t.text } else { f.t.text_dim };
        p.rect_filled(rect, paint::radius(12.0 * s), fill);
        p.text(
            pos2(rect.center().x, rect.top() + 20.0 * s),
            Align2::CENTER_CENTER,
            tab.icon(),
            w::font(24.0 * s),
            color,
        );
        paint::line(
            &p,
            pos2(rect.center().x, rect.bottom() - 15.0 * s),
            Align2::CENTER_CENTER,
            tab.label(),
            w::font_semibold(15.5 * s),
            text_color,
            rect.width() - 10.0 * s,
        );
        if selected {
            let underline = Rect::from_center_size(
                pos2(rect.center().x, rect.bottom() - 2.5 * s),
                vec2(rect.width() * 0.48, 3.5 * s),
            );
            p.rect_filled(underline, paint::radius(2.0 * s), color);
        }
        let unread = match tab {
            Section::Notifications => notifications as usize,
            Section::Friends => friend_messages,
            _ => 0,
        };
        if unread > 0 {
            count_badge(&p, &f.t, rect.right_top() + vec2(-5.0 * s, 4.0 * s), Align2::RIGHT_TOP, unread, s * 0.92);
        }
    }
    p.hline(
        tabs.x_range(),
        tabs.bottom() + 12.0 * s,
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(18)),
    );
    (close_hit.activated, clicked)
}

fn steam_rail_badges(state: &client::State) -> (usize, usize) {
    let notifications = state.notifications.as_ref().map_or(0, |n| n.unread) as usize;
    let friend_messages = state.unread.iter()
        .filter(|(id, _)| state.friends.get(id) == Some(&model::Relationship::Friend))
        .map(|(_, n)| n).sum::<usize>();
    (notifications, friend_messages)
}

/// Decky renders its own compact 48px root/subpage header (`Decky` or `< Plugin`),
/// so the outer QAM shell suppresses its duplicate bold tab title and reclaims
/// the header band top space when `SteamRailTab::Decky` is active.
fn steam_tab_hides_outer_header(tab: SteamRailTab) -> bool {
    !tab.paints_outer_qam_header()
}

fn steam_calibrated_viewport_top(layout: rail::QamLayout, active_tab: SteamRailTab) -> f32 {
    if steam_tab_hides_outer_header(active_tab) {
        layout.content_pane.top()
    } else {
        layout.viewport.top()
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_steam_header_and_rail_calibrated(
    rail_tabs: &[SteamRailTab],
    active_tab: SteamRailTab,
    focus: &mut Focus,
    ui: &mut Ui,
    s: f32,
    layout: rail::QamLayout,
    active: bool,
    palette: &SteamSkinPalette,
    badges: (usize, usize),
    decky_update_dot: bool,
    decky_rail_focus: Option<Id>,
    acc_high_contrast: bool,
    mut icon_paint: Option<&mut QamRailIconPaint<'_>>,
) -> Option<SteamRailActivation> {
    let p = ui
        .painter()
        .with_clip_rect(layout.content_pane.union(layout.rail_rect).intersect(ui.clip_rect()));
    let clip = if active { ui.clip_rect() } else { Rect::NOTHING };
    let content_span_x = qam::panel_paint::qam_content_span(layout.content_pane, s);
    let shell_geom = qam::panel_paint::QamShellGeometry {
        bounds: layout.bounds,
        exposed_backdrop: Rect::from_min_max(
            layout.bounds.min,
            pos2(
                layout.panel_rect.left().clamp(layout.bounds.left(), layout.bounds.right()),
                layout.bounds.bottom(),
            ),
        ),
        panel_rect: layout.panel_rect,
        rail_rect: layout.rail_rect,
        divider_x: layout.divider_x,
        content_pane: layout.content_pane,
        header_rect: layout.header_rect,
        viewport: layout.viewport,
        content_span_x,
    };
    if active_tab.paints_outer_qam_header() {
        qam::panel_paint::paint_qam_header(&p, &shell_geom, active_tab.title(), s);
        if acc_high_contrast {
            p.line_segment(
                [
                    pos2(content_span_x.min, layout.header_rect.bottom()),
                    pos2(content_span_x.max, layout.header_rect.bottom()),
                ],
                Stroke::new(s, palette.divider_hairline),
            );
        }
    }

    let (notifications, friend_messages) = badges;
    let slots = rail::compute_calibrated_rail_slots(layout.rail_rect, rail_tabs, s);
    let mut clicked = None;
    for (index, rail::QamRailSlot { tab, rect }) in slots.into_iter().enumerate() {
        let id = tab.tab_id();
        let enter_decky_body = decky_rail_focus == Some(id)
            && rect.intersect(clip).is_positive()
            && focus.controller_press_on(id);
        let hit = focus.item(ui, id, rect, clip, Place::Bar);
        if active && hit.focused && ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard()
            && clip.contains_rect(rect) && p.clip_rect().contains_rect(rect)
            && matches!(tab, SteamRailTab::Notifications | SteamRailTab::Friends | SteamRailTab::Settings
                | SteamRailTab::Performance | SteamRailTab::Media | SteamRailTab::Help | SteamRailTab::Voice)
        {
            crate::bigpicture::focus::offer_reader_label(ui.ctx(), id, true, tab.title());
        }
        if let Some(response) = hit.response {
            response.on_hover_text(tab.title());
        }
        if hit.activated && (tab != active_tab || enter_decky_body) {
            clicked = Some(SteamRailActivation { tab, enter_decky_body });
        }
        let selected = tab == active_tab;
        if !selected && hit.focused {
            p.with_clip_rect(rect.intersect(p.clip_rect()))
                .rect_filled(rect, 0.0, qam::panel_paint::QamPalette::SURFACE_15);
        }
        let unread = match tab {
            SteamRailTab::Notifications => notifications,
            SteamRailTab::Friends => friend_messages,
            _ => 0,
        };
        #[cfg(target_os = "linux")]
        let orange_dot=tab==SteamRailTab::Decky&&decky_update_dot;
        #[cfg(not(target_os = "linux"))]
        let orange_dot={let _=decky_update_dot;false};
        if let Some(paint) = icon_paint.as_deref_mut() {
            let frame = QamRailIconFrame {
                animate: paint.frame.animate && rect.intersect(p.clip_rect()).is_positive(),
                ..paint.frame
            };
            let controller_focused = hit.focused && !focus.by_pointer;
            let (scale, wait) = QamRailIconTween::sample(&mut paint.tweens[index], controller_focused, frame);
            if let Some(wait) = wait {
                paint.wake_after = Some(paint.wake_after.map_or(wait, |prior| prior.min(wait)));
            }
            qam::panel_paint::paint_qam_rail_tab_scaled(
                &p, rect, tab.panel_icon(), selected, hit.focused, orange_dot, unread, s, scale,
            );
        } else {
            qam::panel_paint::paint_qam_rail_tab(
                &p, rect, tab.panel_icon(), selected, hit.focused, orange_dot, unread, s,
            );
        }
    }
    clicked
}

#[cfg(test)]
fn draw_steam_qam_title(
    p: &egui::Painter,
    header: Rect,
    pad_x: f32,
    text: &str,
    s: f32,
    palette: &SteamSkinPalette,
) {
    let mut job = egui::text::LayoutJob::default();
    job.append(&text.to_uppercase(), 0.0, egui::text::TextFormat {
        font_id: w::font_bold(22.0 * s),
        extra_letter_spacing: s,
        color: palette.text_primary,
        ..Default::default()
    });
    job.wrap.max_width = (header.width() - 2.0 * pad_x).max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    let title = p.with_clip_rect(header.intersect(p.clip_rect()));
    let galley = title.layout_job(job);
    let top = (header.center().y - galley.size().y * 0.5).max(header.top());
    title.galley(pos2(header.left() + pad_x, top), galley, palette.text_primary);
}

#[cfg(test)]
fn steam_rail_docks_last(rail_tabs: &[SteamRailTab]) -> bool {
    #[cfg(target_os = "linux")]
    {
        rail_tabs.last() == Some(&SteamRailTab::Decky)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = rail_tabs;
        false
    }
}

#[cfg(test)]
fn steam_qam_rail_slots(
    rail_rect: Rect,
    tabs: &[SteamRailTab],
    scale: f32,
) -> Vec<rail::QamRailSlot<SteamRailTab>> {
    let dock_last = steam_rail_docks_last(tabs);
    if tabs.len() == 6 + usize::from(dock_last) && tabs.get(5) == Some(&SteamRailTab::Help) {
        // The caller supplies the canonical notification/friends/settings/
        // performance/media/help order, optionally followed by the separate dock.
        rail::compute_native_qam_stock_slots(rail_rect, tabs, scale, dock_last)
    } else {
        rail::compute_qam_rail_slots(rail_rect, tabs, scale, dock_last)
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw_steam_header_and_rail(
    rail_tabs: &[SteamRailTab],
    active_tab: SteamRailTab,
    focus: &mut Focus,
    ui: &mut Ui,
    s: f32,
    content_pane: Rect,
    header_rect: Rect,
    rail_rect: Rect,
    active: bool,
    palette: &SteamSkinPalette,
    badges: (usize, usize),
) -> Option<SteamRailTab> {
    draw_steam_header_and_rail_profile(rail_tabs, active_tab, focus, ui, s, content_pane,
        header_rect, rail_rect, active, palette, badges, None, None).map(|action| action.tab)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw_steam_header_and_rail_profile(
    rail_tabs: &[SteamRailTab],
    active_tab: SteamRailTab,
    focus: &mut Focus,
    ui: &mut Ui,
    s: f32,
    content_pane: Rect,
    header_rect: Rect,
    rail_rect: Rect,
    active: bool,
    palette: &SteamSkinPalette,
    badges: (usize, usize),
    gap12: Option<Gap12>,
    decky_rail_focus: Option<Id>,
) -> Option<SteamRailActivation> {
    let p = ui.painter().with_clip_rect(content_pane.union(rail_rect).intersect(ui.clip_rect()));
    let clip = if active { ui.clip_rect() } else { Rect::NOTHING };
    let pad_x = gap12.map_or_else(|| steam_qam_content_pad(content_pane.width(), s), |g| g.px(32.0));
    let title_scale = gap12.map_or_else(|| (header_rect.height() / SpMetrics::QAM_HEADER_HEIGHT).max(s),
        |g| g.px(42.0) / 22.0);
    let high_contrast = ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    if active_tab.paints_outer_qam_header() {
        let title = active_tab.title();
        draw_steam_qam_title(&p, header_rect, pad_x, title, title_scale, palette);
        if high_contrast {
            p.line_segment(
                [
                    pos2(header_rect.left() + pad_x, header_rect.bottom()),
                    pos2(header_rect.right() - pad_x, header_rect.bottom()),
                ],
                Stroke::new(s, palette.divider_hairline),
            );
        } else if header_rect.is_positive() {
            // Native rows meet across a diffuse one-pixel seam, not an inset
            // light rule. Anchor its centre to the display pixel grid.
            let ppp = ui.ctx().pixels_per_point();
            let y = ((header_rect.bottom() * ppp).floor() + 0.5) / ppp;
            p.line_segment(
                [pos2(header_rect.left(), y), pos2(header_rect.right(), y)],
                Stroke::new(1.0 / ppp, Color32::from_rgb(14, 19, 27)),
            );
        }
    }

    // Only the live rail painter gets this override. The body theme and the
    // focus controller continue to receive their original palette and events.
    let native_focus = gap12.is_some() && !high_contrast;
    let (notifications, friend_messages) = badges;
    let slots = steam_qam_rail_slots(rail_rect, rail_tabs, s);
    let mut clicked = None;
    for rail::QamRailSlot { tab, rect } in slots {
        let slot = steam_skin_panels::QamLiveRailSlot { rect };
        // Short viewports shrink slots. Keep the hit rects disjoint rather
        // than acquiring the adjacent tab's pixels to force a larger target.
        let id = tab.tab_id();
        // Inspect before item() consumes the one-shot press. A pointer hit
        // may select the tab as before, but never moves into the picker.
        let enter_decky_body = decky_rail_focus == Some(id)
            && slot.rect.intersect(clip).is_positive() && focus.controller_press_on(id);
        let hit = focus.item(ui, id, slot.rect, clip, Place::Bar);
        if let Some(response) = hit.response {
            response.on_hover_text(tab.title());
        }
        if hit.activated && (tab != active_tab || enter_decky_body) {
            clicked = Some(SteamRailActivation { tab, enter_decky_body });
        }
        let rail_palette = qam_selected_rail_palette(*palette, native_focus, tab == active_tab, hit.focused);
        steam_skin_panels::paint_qam_rail_slot(
            &p,
            &slot,
            tab.glyph(),
            tab == active_tab,
            hit.focused,
            s,
            &rail_palette,
        );
        let unread = match tab {
            SteamRailTab::Notifications => notifications,
            SteamRailTab::Friends => friend_messages,
            _ => 0,
        };
        if unread > 0 {
            let label = if unread > 99 { "99+".to_owned() } else { unread.to_string() };
            paint::badge(
                &p,
                slot.rect.right_top() + vec2(-5.0 * s, 6.0 * s),
                Align2::RIGHT_TOP,
                &label,
                s * 0.78,
                palette.accent_blue,
                Color32::WHITE,
            );
        }
    }
    clicked
}

/// On the native launcher rail the current tab keeps a charcoal selection
/// with a white glyph even while it owns keyboard/controller focus. A focused
/// *other* tab, e.g. during pointer navigation, keeps its distinct focus ink.
#[cfg(test)]
fn qam_selected_rail_palette(
    mut palette: SteamSkinPalette, native_focus: bool, selected: bool, focused: bool,
) -> SteamSkinPalette {
    if native_focus && selected && focused {
        palette.focus_fill = palette.active_rail_bg;
        palette.focus_text = Color32::WHITE;
    }
    palette
}

#[cfg(test)]
#[test]
fn w200_gap12_selected_rail_changes_only_native_focused_ink() {
    let mut palette = SteamSkinPalette::steam_deck_dark();
    palette.active_rail_bg = Color32::from_rgb(39, 44, 50);
    for native in [false, true] {
        for selected in [false, true] {
            for focused in [false, true] {
                let got = qam_selected_rail_palette(palette, native, selected, focused);
                let expected = if native && selected && focused {
                    SteamSkinPalette { focus_fill: Color32::from_rgb(39, 44, 50),
                        focus_text: Color32::WHITE, ..palette }
                } else { palette };
                assert_eq!(got, expected);
            }
        }
    }
}

fn full_row_visible(rows: &DrawerRows<'_>, rect: Rect) -> bool {
    rows.active && rows.ui.is_enabled() && rect.is_positive() && rect.is_finite()
        && rows.clip.intersect(rows.ui.clip_rect()).contains_rect(rect)
}

fn running_banner_rows(rows: &mut DrawerRows<'_>, state: &client::State, id: AppId, armed: bool) -> (bool, bool, bool) {
    running_game(rows, state, id);
    let view = qa_button(rows, Id::unique(("bp-qa-view", id)), icons::PLAY, t!("View game"), "", false);
    let steam = is_steam_skin(rows.ui.ctx());
    let height = if steam { 48.0 } else if rows.open_style { 56.0 } else { 50.0 };
    let bleed = if steam { steam_skin_panels::QAM_CONTENT_PAD_X * rows.s } else { 0.0 };
    let rect = Rect::from_min_max(pos2(rows.span.min - bleed, rows.y),
        pos2(rows.span.max + bleed, rows.y + height * rows.s));
    let full = full_row_visible(rows, rect);
    let label = if armed { t!("Select again to stop") } else { t!("Stop game") };
    let stop = qa_button(rows, Id::unique(("bp-qa-stop", id)), icons::STOP, label, "", true);
    (view, stop, full)
}

fn live_banner(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    stop: &mut StopConfirmation,
    playing: Option<AppId>,
    download: Option<&DownloadStatus>,
    key: Option<StopKey>,
    destructive_ready: bool,
) -> bool {
    if let Some(id) = playing {
        let (view, pressed, full) = running_banner_rows(rows, &f.app.state, id, key.is_some_and(|key| stop.armed(key, f.now)));
        if view {
            stop.0 = None;
            bp.open(Page::Game(id), f.now);
            return true;
        }
        let frame = rows.ui.ctx().cumulative_frame_nr();
        let neutral = rows.ui.input(|i| !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released());
        if let Some(key) = key {
            if rows.ui.ctx().current_pass_index() == 0
                && let Some(route) = stop.frame_with_route(key, f.now, frame,
                    full && destructive_ready && !rows.ui.ctx().will_discard(),
                    pressed, neutral, || GameStopReview::capture(&f.app.state, key.app))
            {
                // Exact root state is still the one that was reviewed. No
                // generic Stop from another tab, cropped row or new launch.
                let (login, instance) = f.app.qam_identity_epochs();
                if f.app.state.steam_id == key.account && f.app.state.playing == Some(key.app)
                    && f.app.state.playing_revision == key.revision && login == key.login && instance == key.game_instance
                {
                    if let Some(command) = route.command(&f.app.state, key.app) {
                        f.app.client.send(command);
                        return true;
                    }
                }
            }
        } else { stop.0 = None; }
        if pressed || stop.0.is_some_and(|r| r.presented.is_none()) {
            rows.ui.ctx().request_repaint();
        }
        if let Some(review) = stop.0 {
            rows.ui.ctx().request_repaint_after(Duration::from_secs_f64((review.expires - f.now).max(0.0)));
        }
    } else if let Some(d) = download {
        let s = rows.s;
        let steam_skin = is_steam_skin(rows.ui.ctx());
        let palette = SteamSkinPalette::steam_deck_dark();
        let rect = rows.next_rect(62.0);
        let p = rows.ui.painter();
        let (card_bg, card_r, title_fg, pct_fg) = if steam_skin {
            (palette.value_pill_bg, paint::radius(4.0 * s), palette.text_primary, palette.text_secondary)
        } else {
            (f.t.raised, paint::radius(10.0 * s), f.t.text, f.t.text_dim)
        };
        p.rect_filled(rect, card_r, card_bg);
        let name = game_name(&f.app.state, d.app_id);
        let percent = format!("{:.0}%", d.fraction() * 100.0);
        paint::line(
            p,
            rect.min + vec2(16.0 * s, 11.0 * s),
            Align2::LEFT_TOP,
            &name,
            w::font_semibold(21.0 * s),
            title_fg,
            rect.width() - 98.0 * s,
        );
        p.text(
            rect.right_top() + vec2(-16.0 * s, 12.0 * s),
            Align2::RIGHT_TOP,
            percent,
            w::font_medium(18.0 * s),
            pct_fg,
        );
        let track = Rect::from_min_size(
            rect.left_bottom() + vec2(16.0 * s, -20.0 * s),
            vec2((rect.width() - 32.0 * s).max(0.0), 7.0 * s),
        );
        if steam_skin {
            let r = paint::radius(track.height() * 0.5);
            p.rect_filled(track, r, palette.track_off);
            let fill_w = track.width() * d.fraction().clamp(0.0, 1.0);
            if fill_w > 0.5 {
                let fill = Rect::from_min_size(track.min, vec2(fill_w, track.height()));
                p.rect_filled(fill, r, palette.accent_blue);
            }
        } else {
            paint::bar(rows.ui, &f.t, track, d.fraction(), false);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let controls = crate::builtin::downloads::held_ui::active_controls(d, f.app.state.held.worker());
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let controls = true;
        if controls && !d.verifying() {
            let app_id = d.app_id;
            let (icon, label, command) = if d.paused {
                (icons::PLAY, t!("Resume"), Command::ResumeDownload { app_id })
            } else {
                (icons::STOP, t!("Pause"), Command::PauseDownload { app_id })
            };
            if qa_button(rows, Id::unique(("bp-qa-download", app_id)), icon, label, "", false) {
                f.app.client.send(command);
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
struct Step {
    item: Option<Id>,
    delta: i32,
}

impl Step {
    fn for_item(self, id: Id, activated: bool) -> i32 {
        if self.item == Some(id) && self.delta != 0 {
            self.delta
        } else if activated {
            2 // A and clicks advance with wrap on enum choices.
        } else {
            0
        }
    }
}

// Kept local to Steam QAM Performance: Focus still handles ordinary
// navigation, including selection/reveal of rows outside the body clip.
#[derive(Clone, Copy, Default)]
struct QamPerfEditInput {
    eligible: bool,
    focus: Option<Id>,
    a: bool,
    touch: bool,
    track_pad: bool,
    pad_dir: Option<Dir>,
    pad_boundary: bool,
}

impl QamPerfEditInput {
    fn from_pending(input: &PendingInput, settled: bool, focus: Option<Id>, repeated_a: bool) -> Self {
        // Directional input suppresses A in the drawer, not the real left or
        // right delta for a steppable row. A fenced frame with no direction
        // (e.g. Back or owner handoff) may not certify the viewport.
        Self {
            eligible: settled && (!input.block_activate || input.dir.is_some()),
            focus,
            a: input.press && !input.block_activate && input.dir.is_none() && !repeated_a,
            touch: !input.block_activate,
            track_pad: false,
            pad_dir: input.dir.filter(|d| input.dir_from_pad && matches!(d, Dir::Left | Dir::Right)),
            pad_boundary: input.fps_navigation_boundary,
        }
    }
}

#[derive(Clone, Copy)]
struct QamPerfFpsPaint {
    item: Id,
    bar: Rect,
    visible: Rect,
    selected: u32,
}

impl QamPerfFpsPaint {
    fn same_geometry(self, other: Self) -> bool {
        self.item == other.item && self.bar == other.bar && self.visible == other.visible
    }
}

enum QamPerfFpsInput {
    Pointer(egui::Pos2),
    Step(i32),
}

#[derive(Clone)]
struct QamPerfEditFrame {
    number: u64,
    owner: Id,
    profile: Option<(Option<AppId>, bool, bool)>,
    viewport: Rect,
    input: QamPerfEditInput,
    rows: Vec<(Id, Rect)>,
    fps: Option<QamPerfFpsPaint>,
    fps_keys_owned: bool,
    fps_pad_scope: Option<Id>,
    fps_pad_hold: Option<QamFpsPadHold>,
    color_revision: Option<u64>,
    // Two independent color rails, not just their clipped grab rectangles.
    color_rails: [Option<(Id, Rect, Rect)>; 2],
    gpu_proof: Option<perf_profile::GpuEditProof>,
    gpu_rail: Option<(Id, Rect, Rect)>,
    // Painted mode and filter track, including the exact selected and admissible stops.
    profile_rails: [Option<(Id, Rect, Rect, usize, u8)>; 2],
    half_rate_proof: Option<Id>,
}

#[derive(Clone, Default)]
struct QamPerfEditGate {
    previous: Option<QamPerfEditFrame>,
    current: Option<QamPerfEditFrame>,
    used_frame: Option<u64>,
    reveal: Option<(Id, Rect)>,
}

fn qam_perf_edit_key() -> Id {
    Id::unique("w26-qam-perf-edit-gate")
}

fn begin_qam_perf_edits(ctx: &egui::Context, owner: Id, viewport: Rect, input: QamPerfEditInput) {
    let number = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        gate.reveal = None;
        gate.current = Some(QamPerfEditFrame {
            number, owner, profile: None, viewport, input, rows: Vec::new(),
            fps: None, fps_keys_owned: false, fps_pad_scope: None, fps_pad_hold: None,
            color_revision: None, color_rails: [None; 2], gpu_proof: None, gpu_rail: None, profile_rails: [None; 2],
            half_rate_proof: None,
        });
    });
}

fn qam_perf_edit_profile(
    ctx: &egui::Context, scope: client::perf_profile::ProfileScope, basic: bool, diagnostics: bool,
) {
    use client::perf_profile::ProfileScope;
    let profile = Some((match scope {
        ProfileScope::Global => None,
        ProfileScope::PerGame(app) => Some(app),
    }, basic, diagnostics));
    ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        if let Some(frame) = &mut gate.current {
            // Do not certify rows painted under an earlier profile/view this frame.
            if frame.profile != profile {
                frame.rows.clear();
                frame.fps = None;
                frame.fps_keys_owned = false;
                frame.fps_pad_scope = None;
                frame.fps_pad_hold = None;
                frame.gpu_proof = None;
                frame.gpu_rail = None;
                frame.profile_rails = [None; 2];
                frame.half_rate_proof = None;
                frame.profile = profile;
            }
        }
    });
}

fn is_half_rate_perf_edit(item: Id) -> bool {
    item == qa_id("perf-profile-half-rate-shading")
}

/// Only the current half-rate selection supplies this native receipt key or
/// independent future-only profile preference key. Do not let a held press
/// or same-frame generation replacement reuse a visually identical switch.
fn qam_perf_half_rate_proof(ctx: &egui::Context, proof: Option<Id>) {
    ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        if let Some(frame) = &mut gate.current {
            if frame.half_rate_proof != proof {
                frame.rows.retain(|(item, _)| !is_half_rate_perf_edit(*item));
            }
            frame.half_rate_proof = proof;
        }
    });
}

fn qam_perf_gpu_proof(ctx: &egui::Context, proof: perf_profile::GpuEditProof) {
    ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        if let Some(frame) = &mut gate.current {
            if frame.gpu_proof.as_ref() != Some(&proof) {
                frame.gpu_rail = None;
                frame.rows.retain(|(item, _)| !is_gpu_perf_edit(*item));
            }
            frame.gpu_proof = Some(proof);
        }
    });
}

fn is_gpu_perf_edit(item: Id) -> bool {
    ["perf-manual-gpu", "perf-gpu-select-supported", "perf-gpu-confirm-supported", "perf-gpu-mhz",
        "perf-manual-gpu-takeover", "perf-manual-gpu-retry"]
        .into_iter().any(|key| item == qa_id(key))
}

fn qam_display_color_items() -> [Id; 3] {
    ["display-color-preset", "display-color-vibrancy", "display-color-temperature"].map(qa_id)
}

// Preserve all non-color QAM evidence, including the native-recall gate. When
// the confirmed color authority is unavailable, explicitly retire old capture
// keys as well as the row proofs, even on a same-revision A -> unavailable -> A.
fn qam_color_edit_revision(ui: &Ui, revision: Option<u64>) {
    let items = qam_display_color_items();
    let captures = ui.ctx().data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        // A Back/quick-switch fence can retire input before the broker's
        // unchanged color revision updates. It must also retire its captures.
        let revision = revision.filter(|_| gate.current.as_ref().is_some_and(|frame| frame.input.eligible));
        let mut captures = Vec::new();
        if revision.is_none() {
            for frame in [&mut gate.previous, &mut gate.current].into_iter().flatten() {
                if let Some(old) = frame.color_revision.take() {
                    captures.push(frame.owner.with((frame.profile, items[0])).with(Some(old)));
                    for &item in &items[1..] {
                        captures.push(frame.owner.with((frame.profile, item, old)));
                    }
                }
                frame.rows.retain(|(item, _)| !items.contains(item));
                frame.color_rails = [None; 2];
            }
            if gate.reveal.is_some_and(|(item, _)| items.contains(&item)) {
                gate.reveal = None;
            }
        }
        if let Some(frame) = &mut gate.current {
            frame.color_revision = revision;
        }
        captures
    });
    // Use the existing selection-capture retirement, outside the context lock.
    for owner in captures {
        let _ = primitives::visible_selection_pointer(
            ui, owner, Rect::NOTHING, Rect::NOTHING, false, false, false,
        );
    }
}

fn end_qam_perf_edits(ctx: &egui::Context) -> Option<(Id, Rect)> {
    let discard = ctx.will_discard();
    let (reveal, target, track_pad) = ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        let track_pad = gate.current.as_ref().is_some_and(|frame| frame.input.track_pad);
        gate.previous = gate.current.take().filter(|_| !discard);
        let target = gate.previous.as_ref().and_then(|frame| Some((frame.fps_pad_scope?, frame.number)));
        (gate.reveal.take().filter(|_| !discard), target, track_pad)
    });
    if track_pad { input::paint_qam_fps_pad(ctx, target); }
    reveal
}

fn qam_perf_row_edit(rows: &DrawerRows<'_>, step: Step, item: Id, rect: Rect, hit: &Hit) -> Option<i32> {
    let ctx = rows.ui.ctx();
    let discard = ctx.will_discard();
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    let enabled = rows.active && rows.ui.is_enabled();
    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
    let primary = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let down = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on());
    let (number, capture_owner, field, stable, touch_enabled, wake, a, delta) = ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        let frame = gate.current.as_mut()?;
        // The field paint intentionally bleeds past the pane by one scaled
        // pixel. Measure the whole *interactive* width, not that decoration,
        // but never forgive even a partial vertical clip.
        let field = Rect::from_min_max(
            pos2(rect.left().max(frame.viewport.left()), rect.top()),
            pos2(rect.right().min(frame.viewport.right()), rect.bottom()),
        );
        let full = enabled && field.is_finite() && field.is_positive() && clip.contains_rect(field);
        let is_color = item == qa_id("display-color-preset");
        let is_gpu = is_gpu_perf_edit(item);
        let is_half_rate = is_half_rate_perf_edit(item);
        let eligible = full && frame.input.eligible && !discard
            && (!is_half_rate || frame.half_rate_proof.is_some())
            && (!is_color || frame.color_revision.is_some())
            && (!is_gpu || frame.gpu_proof.as_ref().is_some_and(|proof|
                item == qa_id("perf-manual-gpu") || proof.writable()));
        let stable = eligible && gate.previous.as_ref().is_some_and(|before| {
            before.number.checked_add(1) == Some(frame.number)
                && before.owner == frame.owner && before.profile == frame.profile
                && before.viewport == frame.viewport && before.rows.contains(&(item, field))
                && (!is_color || before.color_revision == frame.color_revision)
                && (!is_gpu || before.gpu_proof == frame.gpu_proof)
                && (!is_half_rate || before.half_rate_proof == frame.half_rate_proof)
        });
        if eligible {
            frame.rows.push((item, field));
        }
        let focused = hit.focused && frame.input.focus == Some(item);
        let a = frame.input.a && focused && hit.activated && !clicked;
        let delta = if focused && !frame.input.a { step.for_item(item, false) } else { 0 };
        if a && !full && rows.active && !discard {
            gate.reveal = Some((item, field));
        }
        let wake = eligible && !stable && (hit.focused || clicked || down);
        let owner = frame.owner.with((frame.profile, item));
        let owner = if is_color { owner.with(frame.color_revision) } else { owner };
        let owner = if is_half_rate { owner.with(frame.half_rate_proof) } else { owner };
        Some((frame.number, owner, field, stable,
            frame.input.touch, wake, a, delta))
    })?;
    if wake {
        ctx.request_repaint();
    }
    // Egui's clicked flag (or controller Focus) alone is not a touch proof:
    // the press, path and release must stay on the same settled scoped field.
    let (touch, _) = primitives::visible_selection_pointer(
        rows.ui, capture_owner, field, clip, stable && touch_enabled, primary, down,
    );
    if !stable || !(a || touch || delta != 0) {
        return Some(0);
    }
    Some(ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        if gate.used_frame == Some(number) {
            return 0;
        }
        gate.used_frame = Some(number);
        if delta != 0 { delta } else { 2 }
    }))
}

fn qam_fps_pad_scope(frame: &QamPerfEditFrame, paint: QamPerfFpsPaint, viewport: egui::ViewportId) -> Id {
    let rect = |r: Rect| [r.left().to_bits(), r.top().to_bits(), r.right().to_bits(), r.bottom().to_bits()];
    frame.owner.with(("physical-fps", viewport, frame.profile, paint.item))
        .with((rect(frame.viewport), rect(paint.bar), rect(paint.visible)))
}

fn qam_fps_pad_accept(tick: Option<QamFpsPadTick>, held: Option<QamFpsPadHold>) -> Option<QamFpsPadHold> {
    tick.filter(|tick| tick.fresh || Some(tick.hold) == held).map(|tick| tick.hold)
}

// Bind the paired FPS rail to the same settled QAM frame as the regular
// settings. Unlike a toggle, the editing surface is the visible rail band:
// a candidate is accepted only when its *quantized* painted center is visible.
fn qam_perf_fps_edit<T>(
    rows: &DrawerRows<'_>, step: Step, mut paint: QamPerfFpsPaint, focused: bool,
    resolve: impl FnOnce(QamPerfFpsInput) -> Option<(T, f32)>,
) -> Option<(T, bool)> {
    use egui::{Event, Key, PointerButton};
    let ctx = rows.ui.ctx();
    let discard = ctx.will_discard();
    // Paired FPS has just painted the typed selected limit, before an input
    // can mutate it. Ignore the separate observed-Hz caption and all errors.
    if focused && !discard && let Some(label) = reader_fps_label(paint.item, paint.selected) {
        offer_qam_reader(rows, paint.item, &label);
    }
    let (pointer_down, pointer_up, raw_release, horizontal_held, fresh_key, repeated_key) = rows.ui.input(|i| {
        let horizontal = |key| matches!(key, Key::ArrowLeft | Key::ArrowRight | Key::A | Key::D);
        let held = [Key::ArrowLeft, Key::ArrowRight, Key::A, Key::D].into_iter().any(|key| i.key_down(key));
        let mut fresh = false;
        let mut repeated = false;
        let mut release = None;
        for event in &i.raw.events {
            match *event {
                Event::Key { key, pressed: true, repeat, .. } if horizontal(key) => {
                    fresh |= !repeat;
                    repeated |= repeat;
                }
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. } => {
                    release = Some(pos);
                }
                _ => {}
            }
        }
        (i.pointer.primary_down(), i.pointer.primary_released(), release, held, fresh, repeated)
    });
    let viewport = ctx.viewport_id();
    let (number, eligible, stable, touch, delta, physical) = ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        let frame = gate.current.as_mut()?;
        paint.visible = paint.visible.intersect(frame.viewport);
        let eligible = rows.active && rows.ui.is_enabled() && frame.input.eligible
            && frame.profile.is_some() && paint.visible.is_finite() && paint.visible.is_positive()
            && paint.bar.is_finite() && paint.bar.is_positive() && !discard;
        let before = gate.previous.as_ref().filter(|before| eligible
            && before.number.checked_add(1) == Some(frame.number)
            && before.owner == frame.owner && before.profile == frame.profile
            && before.viewport == frame.viewport
            && before.fps.is_some_and(|old| old.same_geometry(paint)));
        let stable = before.is_some();
        let focus_matches = focused && frame.input.focus == Some(paint.item);
        let delta = if focus_matches && !frame.input.a { step.for_item(paint.item, false) } else { 0 };
        // Keyboard editing keeps its own existing raw-key lease. A pad
        // step uses only a real SDL receipt, not a keyboard's held level.
        let owns_keys = before.is_some_and(|before| before.fps_keys_owned);
        let step_allowed = stable && !pointer_down && !pointer_up
            && (!repeated_key || fresh_key || owns_keys);
        frame.fps = eligible.then_some(paint);
        frame.fps_keys_owned = stable && focus_matches && horizontal_held
            && (owns_keys || (fresh_key && delta != 0 && step_allowed));
        let ready_pad = frame.input.track_pad && eligible && focus_matches && !frame.input.pad_boundary
            && !frame.input.a && !pointer_down && !pointer_up;
        frame.fps_pad_scope = ready_pad.then(|| qam_fps_pad_scope(frame, paint, viewport));
        let previous_pad = before.filter(|before| before.fps_pad_scope == frame.fps_pad_scope);
        frame.fps_pad_hold = previous_pad.and_then(|before| before.fps_pad_hold).filter(|_| ready_pad);
        let physical = frame.input.track_pad && frame.input.pad_dir.is_some() && delta != 0;
        let physical = physical.then(|| {
            frame.fps_pad_scope.zip(previous_pad).and_then(|(owner, before)| {
                let dir = frame.input.pad_dir?;
                (delta.signum() == if dir == Dir::Left { -1 } else { 1 })
                    .then_some((owner, before.number, dir, frame.fps_pad_hold))
            })
        });
        let touch = frame.input.touch && !frame.input.a && delta == 0
            && before.and_then(|before| before.fps).is_some_and(|old| old.selected == paint.selected);
        Some((frame.number, eligible, stable, touch, if step_allowed { delta } else { 0 }, physical))
    })?;

    let pad_hold = physical.flatten().and_then(|(owner, before, dir, held)| {
        qam_fps_pad_accept(input::take_qam_fps_pad(ctx, owner, before, dir), held)
    });
    let delta = if physical.is_some() && pad_hold.is_none() { 0 } else { delta };
    let grab = paint.bar.expand2(vec2(12.0 * rows.s, 15.0 * rows.s)).intersect(paint.visible);
    let over_rail = grab.is_positive() && rows.ui.rect_contains_pointer(grab);
    if eligible && !stable && (focused || over_rail) {
        ctx.request_repaint();
    }
    // One bounded capture per rail. Any owner/profile/geometry interruption
    // makes touch false and removes it instead of storing inactive owners.
    // A drag can end without an egui click: use the raw primary release.
    let (released, _) = primitives::visible_selection_pointer(
        rows.ui, paint.item.with("paired-fps-rail"), grab, paint.visible, stable && touch,
        over_rail && pointer_up && raw_release.is_some(), over_rail && pointer_down,
    );
    let from_pointer = released;
    let edit = if released {
        QamPerfFpsInput::Pointer(raw_release?)
    } else if delta != 0 {
        QamPerfFpsInput::Step(delta.signum())
    } else {
        return None;
    };
    let (next, fraction) = resolve(edit)?;
    if !visible_qam_tick(paint.bar, paint.visible, fraction) { return None; }
    ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        if gate.used_frame == Some(number) { return None; }
        gate.used_frame = Some(number);
        if let Some(hold) = pad_hold && let Some(frame) = &mut gate.current {
            frame.fps_pad_hold = Some(hold);
        }
        Some((next, from_pointer))
    })
}

fn qa_value_step(rows: &DrawerRows<'_>, step: Step, item: Id, rect: Rect, hit: &Hit) -> i32 {
    qam_perf_row_edit(rows, step, item, rect, hit).unwrap_or_else(|| {
        if is_steam_skin(rows.ui.ctx()) && (is_gpu_perf_edit(item) || is_half_rate_perf_edit(item)
            || item == qa_id("display-color-preset")) {
            return 0; // no current scoped edit witness, no input authority
        }
        if rows.active && (hit.activated || rect.intersect(rows.clip).is_positive()) {
            step.for_item(item, hit.activated)
        } else {
            0
        }
    })
}

#[cfg(test)]
#[test]
fn w26_qam_perf_edit_waits_for_stability_and_tracks_pointer_ownership() {
    use client::perf_profile::ProfileScope;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|data| data.insert_temp(Id::unique("aurora_active_skin"),
        super::steam_skin_switch::ActiveSkin::SteamGameMode));
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 180.0));
    let id = qa_id("w26-qa-choice-fixture");
    // Preserve actual focus/input ownership across the synthetic paint
    // sequence, as in SectionState; a new Focus may not claim an old up.
    let mut focus = Focus::default();
    focus.current = Some(id);
    let mut frame = |visit, profile, basic, settled, a, delta, events: Vec<Event>| {
        let theme = Theme::daylight();
        let mut applied = 0;
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
            focus.begin(ui, None, a);
            let pending = PendingInput {
                press: a,
                dir: match delta { -1 => Some(Dir::Left), 1 => Some(Dir::Right), _ => None },
                block_activate: delta != 0,
                ..Default::default()
            };
            begin_qam_perf_edits(ui.ctx(), Id::new(("test-game/visit", visit)), bounds,
                QamPerfEditInput::from_pending(&pending, settled, Some(id), false));
            qam_perf_edit_profile(ui.ctx(), profile, basic, false);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: bounds,
                span: Rangef::new(40.0, 280.0), y: 50.0, s: 1.5,
                active: true, place: Place::Page, open_style: true,
            };
            applied = qa_choice(&mut rows, Step { item: Some(id), delta }, id, icons::CHART_BAR, "Fixture", "1");
            assert!(end_qam_perf_edits(ui.ctx()).is_none(), "row is already fully on-screen");
        });
        output.textures_delta.clear();
        assert!(focus.was_steppable(id));
        applied
    };
    let global = ProfileScope::Global;
    let game = ProfileScope::PerGame(553420);
    let no_pointer = Vec::new;
    let held = PendingInput { press: true, ..Default::default() };
    assert!(!QamPerfEditInput::from_pending(&held, true, Some(id), true).a);
    assert_eq!(frame(1, global, false, true, false, 0, no_pointer()), 0);
    assert_eq!(frame(1, global, false, true, true, 0, no_pointer()), 2);
    // A alongside a right-stick/wheel displacement, or before two
    // consecutive settled paints, cannot be replayed when scrolling stops.
    assert_eq!(frame(1, global, false, false, true, 0, no_pointer()), 0);
    assert_eq!(frame(1, global, false, true, true, 0, no_pointer()), 0);
    assert_eq!(frame(1, global, false, true, false, 0, no_pointer()), 0);
    assert_eq!(frame(1, global, false, true, false, -1, no_pointer()), -1);
    assert_eq!(frame(1, global, false, true, false, 1, no_pointer()), 1);
    assert_eq!(frame(1, game, false, true, true, 0, no_pointer()), 0, "scope switch");
    assert_eq!(frame(1, game, true, true, true, 0, no_pointer()), 0, "collapsed view");
    assert_eq!(frame(2, game, false, true, true, 0, no_pointer()), 0, "new game/visit");
    assert_eq!(frame(2, game, false, true, false, 0, no_pointer()), 0);
    assert_eq!(frame(2, game, false, true, true, 0, no_pointer()), 2, "fresh A on stable row");

    // A contact leaving the field by just 2pt and returning no longer owns
    // the edit, even if the native click recognizer still reports a click.
    let inside = pos2(100.0, 121.0);
    let outside = pos2(100.0, 123.0);
    let button = |pressed| Event::PointerButton { pos: inside, button: PointerButton::Primary,
        pressed, modifiers: Modifiers::NONE };
    let down = || vec![Event::PointerMoved(inside), button(true)];
    let up = || vec![button(false)];
    assert_eq!(frame(2, game, false, true, false, 0, up()), 0, "orphan release cannot edit");
    assert_eq!(frame(2, game, false, true, false, 0, down()), 0);
    assert_eq!(frame(2, game, false, true, false, 0,
        vec![Event::PointerMoved(outside), Event::PointerMoved(inside), button(false)]), 0);
    assert_eq!(frame(2, game, false, true, false, 0, down()), 0);
    assert_eq!(frame(3, game, false, true, false, 0, no_pointer()), 0);
    assert_eq!(frame(3, game, false, true, false, 0, up()), 0, "old release in new visit");
    assert_eq!(frame(3, game, false, true, false, 0, down()), 0);
    assert_eq!(frame(3, game, false, true, false, 0, up()), 2, "fresh same-row touch");
    assert_eq!(frame(3, game, false, true, false, 0, up()), 0, "release cannot repeat edit");
    assert_eq!(frame(3, game, false, true, false, 0, no_pointer()), 0);
}

#[test]
fn w52_half_rate_qam_edit_requires_current_proof_on_advanced_return_and_touch_release() {
    use client::perf_profile::ProfileScope;
    use egui::{Event, Modifiers, PointerButton, RawInput};
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|data| data.insert_temp(Id::unique("aurora_active_skin"),
        super::steam_skin_switch::ActiveSkin::SteamGameMode));
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 220.0));
    let item = qa_id("perf-profile-half-rate-shading");
    let first = Some(Id::new("fixture-half-rate-current"));
    let second = Some(Id::new("fixture-half-rate-reacquired"));
    // Keep the real observed down/up history; capability changes are still
    // independently fenced by the actual QAM proof and presented row.
    let mut focus = Focus::default();
    focus.current = Some(item);
    let mut frame = |scoped, proof, basic, a, events: Vec<Event>| {
        let theme = Theme::daylight();
        let mut result = None;
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
            focus.begin(ui, None, a);
            if scoped {
                begin_qam_perf_edits(ui.ctx(), Id::new("fixture-current-profile-visit"), bounds,
                    QamPerfEditInput { eligible: true, focus: Some(item), a, touch: true, ..Default::default() });
                qam_perf_edit_profile(ui.ctx(), ProfileScope::Global, basic, false);
                qam_perf_half_rate_proof(ui.ctx(), proof);
            }
            let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: bounds,
                span: Rangef::new(40.0, 300.0), y: 50.0, s: 1.5,
                active: true, place: Place::Page, open_style: true };
            if !basic {
                result = qa_toggle(&mut rows, Step { item: Some(item), delta: 0 },
                    item, icons::GRID, "Half-rate shading", false);
            }
            if scoped { let _ = end_qam_perf_edits(ui.ctx()); }
        });
        out.textures_delta.clear();
        result
    };
    assert_eq!(frame(false, None, false, true, vec![]), None, "no generic edit fallback");
    assert_eq!(frame(true, None, false, true, vec![]), None, "no proof");
    assert_eq!(frame(true, first, false, true, vec![]), None, "new capability not settled");
    assert_eq!(frame(true, first, false, false, vec![]), None);
    assert_eq!(frame(true, first, false, true, vec![]), Some(true));
    assert_eq!(frame(true, first, true, false, vec![]), None);
    assert_eq!(frame(true, first, false, true, vec![]), None, "no old A on Advanced return");
    assert_eq!(frame(true, first, false, false, vec![]), None);
    assert_eq!(frame(true, first, false, true, vec![]), Some(true));

    let pos = pos2(110.0, 80.0);
    let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
        pressed, modifiers: Modifiers::NONE };
    let down = || vec![Event::PointerMoved(pos), button(true)];
    let up = || vec![button(false)];
    assert_eq!(frame(true, first, false, false, up()), None, "orphan release cannot change proof-bound setting");
    assert_eq!(frame(true, first, false, false, down()), None);
    assert_eq!(frame(true, second, false, false, up()), None, "release from revoked proof");
    assert_eq!(frame(true, second, false, false, vec![]), None);
    assert_eq!(frame(true, second, false, false, down()), None);
    assert_eq!(frame(true, second, false, false, up()), Some(true), "real new scoped contact");
    assert_eq!(frame(true, second, false, false, up()), None, "release cannot repeat scoped edit");
    assert_eq!(frame(true, None, false, true, vec![]), None, "withdrawal");
}

fn stepped<T: Copy + PartialEq>(choices: &[T], value: T, delta: i32) -> T {
    let index = choices.iter().position(|x| *x == value).unwrap_or(0);
    choices[settings::step_index(choices.len(), index, delta, delta > 1)]
}

fn steam_qam_field_rect(rows: &mut DrawerRows<'_>, height: f32) -> Rect {
    let rect = rows.next_rect(height);
    rows.y = rect.bottom();
    let bleed = steam_skin_panels::QAM_CONTENT_PAD_X * rows.s;
    Rect::from_min_max(pos2(rect.left() - bleed, rect.top()), pos2(rect.right() + bleed, rect.bottom()))
}

pub(super) fn qa_caption(rows: &mut DrawerRows<'_>, title: &str) {
    if is_steam_skin(rows.ui.ctx()) {
        let palette = SteamSkinPalette::steam_deck_dark();
        let rect = rows.next_rect(26.0);
        steam_skin_panels::paint_qam_section_header(rows.ui.painter(), rect, title, rows.s, &palette);
    } else {
        rows.caption(title);
    }
}

pub(super) fn qa_tile(rows: &mut DrawerRows<'_>, id: Id, rect: Rect) -> (Hit, bool) {
    if id == qa_id("system-output") {
        rows.focus.mark_steppable(id);
    }
    if is_steam_skin(rows.ui.ctx()) {
        let palette = SteamSkinPalette::steam_deck_dark();
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
        let bg = if hit.focused { palette.focus_fill } else { palette.value_pill_bg };
        rows.ui.painter().rect_filled(rect, paint::radius(4.0 * rows.s), bg);
        (hit, true)
    } else {
        (rows.tile(id, rect), false)
    }
}

fn quick_settings_navigation(rows: &mut DrawerRows<'_>, target: QuickSettingsNavigation) -> Option<usize> {
    let (key, icon, label, destination) = match target {
        QuickSettingsNavigation::OpenControllerSettings => ("reorder-controllers", icons::CONTROLLER, t!("Reorder controllers"), settings::CONTROLLER),
        QuickSettingsNavigation::OpenGeneralSettings => ("settings", icons::GEAR, t!("Settings"), settings::GENERAL),
    };
    let confirmed = if is_steam_skin(rows.ui.ctx()) {
        let rect = steam_qam_field_rect(rows, 48.0);
        quick_settings::draw_navigation(
            rows.ui, rows.focus, rect, rows.clip, rows.s, rows.active, rows.place, target,
        ) == Some(target)
    } else {
        qa_button(rows, qa_id(key), icon, label, icons::CARET_RIGHT, false)
    };
    if is_steam_skin(rows.ui.ctx()) {
        let spoken = match target {
            QuickSettingsNavigation::OpenControllerSettings => t!("Controller settings"),
            QuickSettingsNavigation::OpenGeneralSettings => t!("Settings"),
        };
        offer_qam_reader(rows, qa_id(key), spoken);
    }
    confirmed.then_some(destination)
}

#[test]
fn m4_safe_console_navigation_keeps_both_original_destinations_and_ids() {
    use super::steam_skin_switch::ActiveSkin;
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
    for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
        for (key, target, expected) in [
            ("reorder-controllers", QuickSettingsNavigation::OpenControllerSettings, settings::CONTROLLER),
            ("settings", QuickSettingsNavigation::OpenGeneralSettings, settings::GENERAL),
        ] {
            for (active, confirm, selected) in [(true, true, true), (true, false, true), (false, true, true), (true, true, false)] {
                let ctx = egui::Context::default();
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
                let theme = Theme::daylight();
                let mut focus = Focus::default();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.current = Some(if selected { qa_id(key) } else { qa_id("other-control") });
                    // DrawerRows::tile follows the host's active clip contract.
                    focus.begin(ui, None, confirm && active);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: screen,
                        span: Rangef::new(390.0, 642.0), y: 90.0, s: 1.0, active,
                        place: Place::Page, open_style: true,
                    };
                    let route = quick_settings_navigation(&mut rows, target);
                    assert_eq!(route, (active && confirm && selected).then_some(expected));
                });
                out.textures_delta.clear();
                assert_eq!(focus.exists(qa_id(key)), active || skin != ActiveSkin::SteamGameMode);
            }
        }
    }
}

/// Keep the host's stable focus and scroll item; only render the supplied
/// truth. Confirm and pointer activation have no write consumer here.
fn draw_steam_performance_readout(
    rows: &mut DrawerRows<'_>, key: &str, height: f32, kind: ReadoutKind, value: &str, alert: bool,
) {
    let rect = rows.next_rect(height);
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, qa_id(key), rect, clip, rows.place);
    if let Some(response) = hit.response {
        let _ = response.on_hover_text(value);
    }
    draw_readout(rows.ui, rect, rows.clip, rows.s, hit.focused, &PerformanceReadout { kind, value, alert });
}

pub(super) fn qa_button(
    rows: &mut DrawerRows<'_>,
    id: Id,
    icon: &str,
    label: &str,
    value: &str,
    danger: bool,
) -> bool {
    if !is_steam_skin(rows.ui.ctx()) {
        return rows.button(id, icon, label, value, danger);
    }
    let palette = SteamSkinPalette::steam_deck_dark();
    let rect = steam_qam_field_rect(rows, 48.0);
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
    steam_skin_panels::paint_qam_action_row(
        rows.ui.painter(),
        rect,
        icon,
        label,
        value,
        hit.focused,
        danger,
        rows.s,
        &palette,
    );
    if is_gpu_perf_edit(id) {
        return qam_perf_row_edit(rows, Step { item: None, delta: 0 }, id, rect, &hit)
            .is_some_and(|direction| direction > 1);
    }
    hit.activated
}

fn qa_choice(
    rows: &mut DrawerRows<'_>,
    step: Step,
    item: Id,
    icon: &str,
    label: &str,
    value: &str,
) -> i32 {
    qa_choice_available(rows, step, item, icon, label, value, true)
}

// Same idle surface as DrawerRows::tile, without creating a focus/input item.
fn qa_disabled_tile(rows: &DrawerRows<'_>, rect: Rect) {
    let radius = if rows.open_style { 12.0 * rows.s } else { 10.0 * rows.s };
    let idle = if rows.open_style { Color32::from_white_alpha(9) } else { rows.theme.surface };
    rows.ui.painter().rect_filled(rect, paint::radius(radius), idle);
}

fn qa_choice_available(
    rows: &mut DrawerRows<'_>,
    step: Step,
    item: Id,
    icon: &str,
    label: &str,
    value: &str,
    available: bool,
) -> i32 {
    let formatted = format!("{}  {value}  {}", icons::CARET_LEFT, icons::CARET_RIGHT);
    if !available {
        if is_steam_skin(rows.ui.ctx()) {
            let palette = SteamSkinPalette::steam_deck_dark();
            let rect = steam_qam_field_rect(rows, 48.0);
            let mut painter = rows.ui.painter().with_clip_rect(rows.ui.painter().clip_rect().intersect(rows.clip));
            painter.set_opacity(rows.ui.opacity() * 0.55);
            steam_skin_panels::paint_qam_action_row(
                &painter, rect, icon, label, &formatted, false, false, rows.s, &palette,
            );
        } else {
            let rect = rows.next_rect(56.0);
            qa_disabled_tile(rows, rect);
            rows.button_text(rect, icon, label, &formatted, rows.theme.text_dim);
        }
        return 0;
    }
    rows.focus.mark_steppable(item);
    let (rect, hit) = if is_steam_skin(rows.ui.ctx()) {
        let palette = SteamSkinPalette::steam_deck_dark();
        let rect = steam_qam_field_rect(rows, 48.0);
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
        steam_skin_panels::paint_qam_action_row(
            rows.ui.painter(),
            rect,
            icon,
            label,
            &formatted,
            hit.focused,
            false,
            rows.s,
            &palette,
        );
        (rect, hit)
    } else {
        let rect = rows.next_rect(56.0);
        let hit = rows.tile(item, rect);
        rows.button_text(rect, icon, label, &formatted, rows.theme.text);
        (rect, hit)
    };
    qa_value_step(rows, step, item, rect, &hit)
}

// Only the old discrete controller/click steps are returned. A decorative
// notch rail does not add a new drag-to-write path for performance profiles.
fn qa_steam_perf_notches(
    rows: &mut DrawerRows<'_>, step: Step, item: Id, label: &str,
    value: &str, fraction: f32, ticks: Option<&[&str]>,
) -> i32 {
    let ticks = steam_perf_tick_labels(rows, ticks);
    let rect = steam_qam_field_rect(rows, if ticks.is_some() { 76.0 } else { 64.0 });
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    rows.focus.mark_steppable(item);
    let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
    let _ = paint_steam_sp_slider_row_with_focus(
        rows.ui.painter(), rect, None, ticks, label, value, fraction, hit.focused,
        rows.s, &SteamSkinPalette::steam_deck_dark(), QamSliderRail::Standard,
        (rows.active && rows.ui.is_enabled()).then_some(primitives::SpSliderFocus { id: item, animate: rect.intersects(rows.clip) }),
    );
    qa_value_step(rows, step, item, rect, &hit)
}

fn steam_perf_tick_labels<'a>(rows: &DrawerRows<'_>, ticks: Option<&'a [&'a str]>) -> Option<&'a [&'a str]> {
    ticks.filter(|labels| {
        let s = rows.s;
        let bleed = steam_skin_panels::QAM_CONTENT_PAD_X * s;
        let width = rows.span.span() + bleed * 2.0;
        let stride = (width - 32.0 * s).max(0.0) / labels.len().saturating_sub(1).max(1) as f32;
        let font = w::font_medium(10.0 * s);
        width >= 180.0 * s && labels.iter().enumerate().all(|(i, text)| {
            // The end labels are centered only 16pt from the clip edge.
            let within_row = if i == 0 || i + 1 == labels.len() { 32.0 * s } else { 48.0 * s };
            paint::text_width(rows.ui.painter(), text, font.clone()) <= (stride * 0.85).min(within_row)
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PerfUnavailableReason {
    Unknown,
    ReadOnly,
    Busy,
    MissingBackend,
    Restricted,
    ProfileLoading,
    ManualGpuOff,
    Native(client::perf_profile::NativePerfPhase),
}

impl PerfUnavailableReason {
    fn label(self) -> &'static str {
        match self {
            Self::Unknown => t!("Readback unavailable"),
            Self::ReadOnly => t!("Read-only"),
            Self::Busy => t!("Busy"),
            Self::MissingBackend => t!("Not implemented"),
            Self::Restricted => t!("Permission denied"),
            Self::ProfileLoading => t!("Loading…"),
            Self::ManualGpuOff => t!("Off"),
            Self::Native(phase) => perf_profile::native_phase_caption(phase),
        }
    }
}

fn qa_disabled_perf_slider_with_reason(rows: &mut DrawerRows<'_>, label: &str, ticks: &[&str],
    unavailable: PerfUnavailableReason) {
    let ticks = (!ticks.is_empty()).then_some(ticks);
    let s = rows.s;
    let width = rows.span.span() + 2.0 * steam_skin_panels::QAM_CONTENT_PAD_X * s;
    let caption = DisabledSliderCaption::measure(rows.ui.painter(), width, s, label, unavailable.label());
    let base_height = if ticks.is_some() { 76.0 } else { 64.0 };
    let rect = steam_qam_field_rect(rows, base_height + caption.extra_height());
    let visible = rect.intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect()).intersect(rows.clip);
    if !visible.is_positive() {
        return;
    }

    let p = rows.ui.painter().with_clip_rect(visible);
    let mut disabled = p.with_clip_rect(caption.rail_clip(rect).intersect(visible));
    disabled.set_opacity(rows.ui.opacity() * 0.55);
    // Retain the passive rail and notches. No focus, step or hit registration.
    let _ = paint_steam_sp_slider_row_with_focus(
        &disabled, rect, None, ticks, "", "", 0.0, false, s,
        &SteamSkinPalette::steam_deck_dark(), QamSliderRail::Standard, None,
    );
    caption.paint(&p, rect, rows.ui.opacity());
}

fn qa_disabled_perf_choice(rows: &mut DrawerRows<'_>, icon: &str, label: &str, reason: PerfUnavailableReason) {
    let rect = steam_qam_field_rect(rows, 48.0);
    let mut painter = rows.ui.painter().with_clip_rect(rows.ui.painter().clip_rect().intersect(rows.clip));
    painter.set_opacity(rows.ui.opacity() * 0.55);
    let value = format!("{}  {}  {}", icons::CARET_LEFT, reason.label(), icons::CARET_RIGHT);
    steam_skin_panels::paint_qam_action_row(&painter, rect, icon, label, &value,
        false, false, rows.s, &SteamSkinPalette::steam_deck_dark());
}

fn qa_unread_perf_toggle(rows: &mut DrawerRows<'_>, _item: Id, icon: &str, label: &str,
    reason: PerfUnavailableReason) {
    qa_unavailable_perf_toggle(rows, icon, label, reason);
}

fn steam_perf_unavailable_reason() -> &'static str {
    PerfUnavailableReason::Unknown.label()
}

fn qa_disabled_perf_toggle(rows: &mut DrawerRows<'_>, item: Id, icon: &str, label: &str) {
    let reason = if item == qa_id("perf-profile-half-rate-shading") || item == qa_id("perf-tdp-limit") {
        PerfUnavailableReason::MissingBackend
    } else { PerfUnavailableReason::Unknown };
    qa_unavailable_perf_toggle(rows, icon, label, reason);
}

fn qa_unavailable_perf_toggle(rows: &mut DrawerRows<'_>, icon: &str, label: &str,
    reason: PerfUnavailableReason) {
    // Use the same measured lanes as native unavailable Half Rate. These
    // callers have no confirmed value; paint a neutral track, not an Off thumb.
    let width = rows.span.span() + 2.0 * steam_skin_panels::QAM_CONTENT_PAD_X * rows.s;
    let body = DisabledToggleRow::measure(rows.ui.painter(), width, rows.s, icon, label, reason.label());
    let rect = steam_qam_field_rect(rows, body.height());
    let painter = rows.ui.painter().with_clip_rect(
        rows.ui.painter().clip_rect().intersect(rows.ui.clip_rect()).intersect(rows.clip),
    );
    body.paint(&painter, rect, icon, None, rows.ui.opacity());
}

fn qa_steam_fps_slider(
    rows: &mut DrawerRows<'_>, step: Step, limits: &[client::perf_profile::FpsLimit],
    selected: client::perf_profile::FpsLimit, enabled: bool,
) -> Option<client::perf_profile::FpsLimit> {
    let min = limits.first()?.as_u32()?;
    let max = limits.last()?.as_u32()?;
    let current = selected.as_u32()?;
    if min >= max { return None; }
    let item = qa_id("perf-profile-fps-limit");
    let rect = steam_qam_field_rect(rows, 76.0);
    let visible = rect.intersect(rows.clip).intersect(rows.ui.painter().clip_rect());
    let interactive = enabled && rows.active && rows.ui.is_enabled();
    let focused = if enabled {
        rows.focus.mark_steppable(item);
        rows.focus.item(rows.ui, item, rect, if interactive { rows.clip } else { Rect::NOTHING }, rows.place).focused
    } else {
        false
    };
    let mut p = rows.ui.painter().clone();
    if !enabled { p.set_opacity(rows.ui.opacity() * 0.55); }
    let fraction = (current.saturating_sub(min) as f32 / (max - min) as f32).clamp(0.0, 1.0);
    let min_text = min.to_string();
    let max_text = max.to_string();
    let ticks = [min_text.as_str(), max_text.as_str()];
    let bar = paint_steam_sp_slider_row_with_focus(
        &p, rect, None, Some(&ticks), t!("FPS limit"), &format!("{current} FPS"),
        fraction, focused, rows.s, &SteamSkinPalette::steam_deck_dark(), QamSliderRail::Standard,
        interactive.then_some(primitives::SpSliderFocus { id: item, animate: visible.is_positive() }),
    );
    if !interactive || !visible.is_positive() { return None; }
    let select_visible = |next: client::perf_profile::FpsLimit| {
        let value = next.as_u32()?;
        let fraction = value.saturating_sub(min) as f32 / (max - min) as f32;
        visible_qam_tick(bar, visible, fraction).then_some(next)
    };
    if let Some(pointer) = steam_perf_track_pointer(rows, visible, bar, false) {
        let x = ((pointer.x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0);
        let next = perf_profile::nearest_fps_limit(limits, min as f32 + x * (max - min) as f32)?;
        let next = select_visible(next)?;
        rows.focus.current = Some(item);
        rows.focus.by_pointer = true;
        return (next != selected).then_some(next);
    }
    let delta = step.for_item(item, false);
    (delta != 0).then(|| stepped(limits, selected, delta.signum()))
        .and_then(select_visible).filter(|next| *next != selected)
}

/// Validate the painted thumb center *after* quantization. A visible pointer
/// in the last half interval never makes a clipped center selectable.
fn visible_qam_tick(track: Rect, clip: Rect, fraction: f32) -> bool {
    track.is_positive() && clip.is_positive() && (0.0..=1.0).contains(&fraction)
        && clip.contains(pos2(track.left() + track.width() * fraction, track.center().y))
}

#[test]
fn w16_qam_quantized_centers_cannot_be_chosen_from_under_a_160_px_cover() {
    for width in [492.0, 659.0, 660.0, 661.0] {
        let track = Rect::from_min_max(pos2(20.0, 80.0), pos2(width - 20.0, 90.0));
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(width, 160.0));
        let left_cover = Rect::from_min_max(pos2(160.0, 0.0), full.max);
        let right_cover = Rect::from_min_max(full.min, pos2(width - 160.0, 160.0));
        assert!(visible_qam_tick(track, full, 0.0));
        assert!(visible_qam_tick(track, full, 1.0));
        assert!(!visible_qam_tick(track, left_cover, 0.0));
        assert!(!visible_qam_tick(track, right_cover, 1.0));
        assert!(visible_qam_tick(track, left_cover.intersect(right_cover), 0.5));
        assert!(!visible_qam_tick(track, full, f32::NAN));
    }
    let track = Rect::from_min_max(pos2(30.0, 80.0), pos2(630.0, 90.0));
    let clip = Rect::from_min_max(pos2(160.0, 0.0), pos2(500.0, 160.0));
    let pointer = pos2(489.0, 85.0);
    assert!(clip.contains(pointer));
    let f = ((pointer.x - track.left()) / track.width() * 4.0).round() / 4.0;
    assert_eq!(f, 0.75);
    let narrow = Rect::from_min_max(clip.min, pos2(479.0, 160.0));
    let pointer = pos2(476.0, 85.0);
    assert!(narrow.contains(pointer));
    let f = ((pointer.x - track.left()) / track.width() * 4.0).round() / 4.0;
    assert!(!visible_qam_tick(track, narrow, f), "visible input cannot choose a clipped center");
    assert!(!visible_qam_tick(track, Rect::NOTHING, 0.5));
}

/// A held pointer arriving from a sibling row is not a new drag gesture.
fn steam_perf_track_pointer(
    rows: &DrawerRows<'_>,
    visible: Rect,
    bar: Rect,
    row_press: bool,
) -> Option<egui::Pos2> {
    // The wide overlay control's full row is its input target. Thumb travel
    // still comes from the painted bar; compact rails only grab near the rail.
    let grab = if row_press {
        visible
    } else {
        bar.expand2(vec2(12.0 * rows.s, 15.0 * rows.s)).intersect(visible)
    };
    if !rows.ui.is_enabled() || !grab.is_positive() || !rows.ui.rect_contains_pointer(grab) {
        return None;
    }
    rows.ui.input(|i| {
        let origin = i.pointer.press_origin()?;
        if !grab.contains(origin) || !(i.pointer.primary_down() || i.pointer.primary_released()) {
            return None;
        }
        i.pointer.interact_pos().filter(|pointer| grab.contains(*pointer))
    })
}

fn qa_perf_reset(rows: &mut DrawerRows<'_>, has_override: bool) -> bool {
    let label = t!("Reset profile");
    if has_override {
        return qa_button(rows, qa_id("perf-profile-reset"), icons::RESTORE, label, "", false);
    }
    if is_steam_skin(rows.ui.ctx()) {
        // At defaults the footer remains visible but is not a focus target
        // or a second write path. AuroraDefault keeps its old omitted row.
        let rect = steam_qam_field_rect(rows, 48.0);
        let painter = rows.ui.painter();
        steam_skin_panels::paint_qam_field_surface(painter, rect, false, rows.s);
        steam_skin_panels::paint_action_contents(
            painter, rect, icons::RESTORE, label, "", rows.s,
            SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_11,
        );
    }
    false
}

// Both states share the two-line profile field. A read-only profile must not
// register a focus, pointer or step target while the backend is unavailable.
fn qa_steam_perf_preset(rows: &mut DrawerRows<'_>, step: Step, label: &str, value: &str, enabled: bool) -> (i32, bool) {
    let item = qa_id("perf-armada-profile");
    let bleed = steam_skin_panels::QAM_CONTENT_PAD_X * rows.s;
    let row_span = Rangef::new(rows.span.min - bleed, rows.span.max + bleed);
    let height = qam::panel_paint::qam_dropdown_row_height(
        rows.ui.painter(), row_span, rows.span, label, value, rows.s,
    );
    let rect = steam_qam_field_rect(rows, height);
    if !enabled {
        let mut painter = rows.ui.painter().with_clip_rect(rows.ui.painter().clip_rect().intersect(rows.clip));
        painter.set_opacity(rows.ui.opacity() * 0.55);
        qam::panel_paint::paint_qam_dropdown_row(&painter, rect, rows.span, label, value, false, rows.s);
        return (0, false);
    }
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    rows.focus.mark_steppable(item);
    let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
    qam::panel_paint::paint_qam_dropdown_row(rows.ui.painter(), rect, rows.span, label, value, hit.focused, rows.s);
    if let Some(delta) = qam_perf_row_edit(rows, step, item, rect, &hit) {
        // Confirm only opens the existing explicit preview; it does not pick a preset.
        return if delta > 1 { (0, true) } else { (delta, false) };
    }
    if rows.active && rect.intersect(rows.clip).is_positive() {
        let delta = step.for_item(item, false);
        (delta, delta == 0 && hit.activated)
    } else {
        (0, false)
    }
}

fn qa_toggle(
    rows: &mut DrawerRows<'_>,
    step: Step,
    item: Id,
    icon: &str,
    label: &str,
    on: bool,
) -> Option<bool> {
    rows.focus.mark_steppable(item);
    let (rect, hit) = if is_steam_skin(rows.ui.ctx()) {
        let palette = SteamSkinPalette::steam_deck_dark();
        let rect = steam_qam_switch_rect(rows, item, icon, label);
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
        paint_steam_sp_toggle_row(rows.ui.painter(), rect, item, icon, label, on, hit.focused, rows.s, &palette);
        (rect, hit)
    } else {
        let rect = rows.next_rect(56.0);
        let hit = rows.tile(item, rect);
        rows.button_text(rect, icon, label, toggle_value(on), rows.theme.text);
        (rect, hit)
    };
    if hit.focused && let Some(label) = reader_perf_switch_label(item, on) {
        offer_qam_reader(rows, item, &label);
    }
    let delta = qa_value_step(rows, step, item, rect, &hit);
    let next = match delta {
        0 => return None,
        d if d > 1 => !on,
        d if d < 0 => false,
        _ => true,
    };
    (next != on).then_some(next)
}

#[allow(clippy::too_many_arguments)]
fn qa_notch_slider(
    rows: &mut DrawerRows<'_>,
    step: Step,
    key: &str,
    icon: &str,
    label: &str,
    value_text: &str,
    notch_count: usize,
    selected_notch: usize,
    tick_labels: Option<&[&str]>,
    color_revision: Option<u64>,
) -> Option<usize> {
    qa_notch_slider_available(rows, step, key, icon, label, value_text, notch_count,
        selected_notch, tick_labels, color_revision, true)
}

#[allow(clippy::too_many_arguments)]
fn qa_notch_slider_available(
    rows: &mut DrawerRows<'_>,
    step: Step,
    key: &str,
    icon: &str,
    label: &str,
    value_text: &str,
    notch_count: usize,
    selected_notch: usize,
    tick_labels: Option<&[&str]>,
    color_revision: Option<u64>,
    available: bool,
) -> Option<usize> {
    qa_notch_slider_impl(rows, step, key, icon, label, value_text, notch_count,
        selected_notch, tick_labels, color_revision, available, None)
}

#[allow(clippy::too_many_arguments)]
fn qa_notch_slider_impl(
    rows: &mut DrawerRows<'_>, step: Step, key: &str, icon: &str, label: &str, value_text: &str,
    notch_count: usize, selected_notch: usize, tick_labels: Option<&[&str]>, color_revision: Option<u64>,
    available: bool, profile_allowed: Option<u8>,
) -> Option<usize> {
    let count = notch_count.max(2);
    let selected = selected_notch.min(count - 1);
    let s = rows.s;
    let steam_skin = is_steam_skin(rows.ui.ctx());
    let tick_labels = tick_labels.filter(|labels| labels.len() == count && (2..=8).contains(&count));
    let height = if tick_labels.is_some() { 76.0 } else { 64.0 };
    let rect = if steam_skin { steam_qam_field_rect(rows, height) } else { rows.next_rect(80.0) };
    let item = qa_id(key);
    if available { rows.focus.mark_steppable(item); }
    let (hit, bar) = if steam_skin {
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = available.then(|| rows.focus.item(rows.ui, item, rect, clip, rows.place));
        let palette = SteamSkinPalette::steam_deck_dark();
        let frac = selected as f32 / (count - 1) as f32;
        let mut painter = rows.ui.painter().clone();
        if !available {
            painter = painter.with_clip_rect(painter.clip_rect().intersect(rows.clip));
            painter.set_opacity(rows.ui.opacity() * 0.55);
        }
        let bar = paint_steam_sp_slider_row_with_focus(
            &painter,
            rect,
            None,
            tick_labels,
            label,
            value_text,
            frac,
            hit.as_ref().is_some_and(|hit| hit.focused),
            s,
            &palette,
            if key == "perf-profile-overlay" {
                QamSliderRail::Overlay
            } else {
                QamSliderRail::Standard
            },
            (available && rows.active && rows.ui.is_enabled()).then_some(primitives::SpSliderFocus { id: item, animate: rect.intersects(rows.clip) }),
        );
        (hit, bar)
    } else {
        let hit = if available { Some(rows.tile(item, rect)) } else {
            qa_disabled_tile(rows, rect);
            None
        };
        let mut painter = rows.ui.painter().clone();
        if !available { painter.set_opacity(rows.ui.opacity() * 0.55); }
        let p = &painter;
        let pad = 18.0 * s;
        p.text(rect.min + vec2(pad, 24.0 * s), Align2::LEFT_CENTER, icon, w::font(22.0 * s), rows.theme.accent);
        paint::line(
            p,
            rect.min + vec2(pad + 34.0 * s, 24.0 * s),
            Align2::LEFT_CENTER,
            label,
            w::font_semibold(20.5 * s),
            rows.theme.text,
            rect.width() - 120.0 * s,
        );
        p.text(
            rect.right_top() + vec2(-pad, 24.0 * s),
            Align2::RIGHT_CENTER,
            value_text,
            w::font_semibold(19.0 * s),
            rows.theme.text_dim,
        );
        let bar = Rect::from_min_size(
            rect.left_bottom() + vec2(pad, -24.0 * s),
            vec2((rect.width() - pad * 2.0).max(1.0), 9.0 * s),
        );
        let frac = selected as f32 / (count - 1) as f32;
        paint::level_bar(p, rows.theme, bar, frac, true);
        (hit, bar)
    };
    // The unavailable row has exactly the ordinary painted geometry and
    // confirmed selection, but no Hit, step, capture, or focus registration.
    let hit = hit?;
    let visible = if steam_skin {
        rect.intersect(rows.clip).intersect(rows.ui.painter().clip_rect())
    } else {
        rect.intersect(rows.clip)
    };
    if !(rows.active && visible.is_positive()) {
        return None;
    }
    if steam_skin && let Some(allowed) = profile_allowed {
        return qam_scoped_notch_rail(rows, step, item, visible, bar, hit.focused, None, Some(allowed), count, selected);
    }
    if steam_skin && let Some(revision) = color_revision {
        return qam_color_rail_edit(rows, step, item, visible, bar, hit.focused, revision, count, selected);
    }
    if steam_skin && key == "perf-gpu-mhz" {
        return qam_scoped_notch_rail_edit(rows, step, item, visible, bar, hit.focused, None, count, selected);
    }
    let guarded_perf_track = steam_skin && matches!(key, "perf-profile-scaling" | "perf-profile-overlay");
    let pointer = if guarded_perf_track {
        steam_perf_track_pointer(rows, visible, bar, key == "perf-profile-overlay")
    } else {
        let pointer_dragging = rows.ui.rect_contains_pointer(visible) && rows.ui.input(|i| i.pointer.primary_down());
        hit.response.as_ref()
            .filter(|r| r.clicked() || pointer_dragging)
            .and_then(|r| r.interact_pointer_pos())
            .or_else(|| pointer_dragging.then(|| rows.ui.input(|i| i.pointer.interact_pos())).flatten())
    };
    if let Some(pointer) = pointer
        && rect.contains(pointer)
    {
        let frac = ((pointer.x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0);
        let next = (frac * (count - 1) as f32).round() as usize;
        if guarded_perf_track && !visible_qam_tick(bar, visible, next as f32 / (count - 1) as f32) {
            return None;
        }
        rows.focus.current = Some(item);
        rows.focus.by_pointer = true;
        return (next != selected).then_some(next.min(count - 1));
    }
    let pointer_activation = hit.response.as_ref().is_some_and(|response| response.clicked());
    let delta = step.for_item(item, hit.activated && !(guarded_perf_track && pointer_activation));
    if delta == 0 {
        return None;
    }
    let next = if delta > 1 {
        (selected + 1) % count
    } else {
        (selected as i32 + delta.signum()).clamp(0, (count - 1) as i32) as usize
    };
    (next != selected
        && (!guarded_perf_track || visible_qam_tick(bar, visible, next as f32 / (count - 1) as f32)))
        .then_some(next)
}

// The visible rail owns press→release, not merely a held primary pointer
// entering the row. A changed global color receipt retires the capture even
// when the row/selected notch looks identical (including A → B → A).
#[allow(clippy::too_many_arguments)]
fn qam_color_rail_edit(
    rows: &DrawerRows<'_>, step: Step, item: Id, visible: Rect, bar: Rect,
    focused: bool, revision: u64, count: usize, selected: usize,
) -> Option<usize> {
    qam_scoped_notch_rail_edit(rows, step, item, visible, bar, focused, Some(revision), count, selected)
}

// Color and manual GPU keep distinct evidence. GPU uses the exact managed
// capability and ordered target list, never a color revision or a hash of it.
#[allow(clippy::too_many_arguments)]
fn qam_scoped_notch_rail_edit(
    rows: &DrawerRows<'_>, step: Step, item: Id, visible: Rect, bar: Rect,
    focused: bool, color_revision: Option<u64>, count: usize, selected: usize,
) -> Option<usize> {
    qam_scoped_notch_rail(rows, step, item, visible, bar, focused, color_revision, None, count, selected)
}

// A pointer names the painted stop, not the next enabled one. Left/right skip
// disallowed stops in their direction; only explicit A may wrap.
fn qam_profile_notch_target(count: usize, selected: usize, allowed: u8, pointer: Option<usize>, delta: i32) -> Option<usize> {
    if !(2..=8).contains(&count) || selected >= count { return None; }
    let enabled = |i: usize| i < count && allowed & (1u8 << i) != 0;
    let next = if let Some(i) = pointer { enabled(i).then_some(i) }
        else if delta > 1 { (1..=count).map(|n| (selected + n) % count).find(|&i| enabled(i)) }
        else if delta > 0 { (selected + 1..count).find(|&i| enabled(i)) }
        else if delta < 0 { (0..selected).rev().find(|&i| enabled(i)) }
        else { None };
    next.filter(|&i| i != selected)
}

#[allow(clippy::too_many_arguments)]
fn qam_scoped_notch_rail(
    rows: &DrawerRows<'_>, step: Step, item: Id, visible: Rect, bar: Rect,
    focused: bool, color_revision: Option<u64>, profile_allowed: Option<u8>, count: usize, selected: usize,
) -> Option<usize> {
    let ctx = rows.ui.ctx();
    let clip = rows.clip.intersect(rows.ui.clip_rect()).intersect(visible);
    let grab = bar.expand2(vec2(12.0 * rows.s, 15.0 * rows.s)).intersect(clip);
    let discard = ctx.will_discard();
    let (down, release) = rows.ui.input(|i| (
        i.pointer.primary_down(),
        i.pointer.primary_released().then(|| i.pointer.interact_pos()).flatten(),
    ));
    let over = grab.is_positive() && rows.ui.rect_contains_pointer(grab);
    let (number, owner, eligible, stable, touch, delta) = ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        let frame = gate.current.as_mut()?;
        let profile_paint = profile_allowed.map(|mask| (item, bar, visible, selected, mask));
        let current_proof = if profile_paint.is_some() { frame.profile.is_some() } else { color_revision.map_or_else(
            || frame.gpu_proof.as_ref().is_some_and(perf_profile::GpuEditProof::writable),
            |revision| frame.color_revision == Some(revision),
        ) };
        let eligible = rows.active && rows.ui.is_enabled() && frame.input.eligible && !discard
            && current_proof && grab.is_finite() && grab.is_positive()
            && bar.is_finite() && bar.is_positive();
        let stable = eligible && gate.previous.as_ref().is_some_and(|before| {
            let same_proof = if profile_paint.is_some() {
                before.profile_rails.contains(&profile_paint)
            } else { color_revision.map_or_else(
                || before.gpu_proof == frame.gpu_proof
                    && before.gpu_rail == Some((item, bar, visible)),
                |revision| before.color_revision == Some(revision)
                    && before.color_rails.contains(&Some((item, bar, visible))),
            ) };
            before.number.checked_add(1) == Some(frame.number)
                && before.owner == frame.owner && before.profile == frame.profile
                && before.viewport == frame.viewport && same_proof
                && before.rows.contains(&(item, grab))
        });
        if eligible {
            frame.rows.push((item, grab));
            if let Some(paint) = profile_paint {
                let lane = if item == qa_id("perf-profile-scaling-mode") { 0 } else { 1 };
                frame.profile_rails[lane] = Some(paint);
            } else if color_revision.is_none() { frame.gpu_rail = Some((item, bar, visible)); }
            else if let Some(slot) = frame.color_rails.iter_mut()
                .find(|slot| slot.is_none() || slot.is_some_and(|(id, _, _)| id == item))
            {
                *slot = Some((item, bar, visible));
            }
        }
        let delta = if focused && frame.input.focus == Some(item) {
            step.for_item(item, frame.input.a)
        } else { 0 };
        let owner = if let Some(mask) = profile_allowed {
            frame.owner.with((frame.profile, item, "profile-rail", selected, mask))
        } else { color_revision.map_or_else(
            || frame.owner.with((frame.profile, item, "gpu-rail")),
            |revision| frame.owner.with((frame.profile, item, revision)),
        ) };
        Some((frame.number, owner, eligible,
            stable, frame.input.touch && !frame.input.a && delta == 0, delta))
    })?;
    if eligible && !stable && (focused || over) { ctx.request_repaint(); }
    let (released, _) = primitives::visible_selection_pointer(
        rows.ui, owner, grab, clip, stable && touch,
        over && release.is_some(), over && down,
    );
    let next = if released {
        let fraction = ((release?.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
        let point = (fraction * (count - 1) as f32).round() as usize;
        if let Some(allowed) = profile_allowed { qam_profile_notch_target(count, selected, allowed, Some(point), 0)? }
        else { point }
    } else if stable && !down && release.is_none() && delta != 0 {
        if let Some(allowed) = profile_allowed { qam_profile_notch_target(count, selected, allowed, None, delta)? }
        else if delta > 1 { (selected + 1) % count }
        else { (selected as i32 + delta.signum()).clamp(0, count as i32 - 1) as usize }
    } else {
        return None;
    };
    if next == selected || !visible_qam_tick(bar, clip, next as f32 / (count - 1) as f32) {
        return None;
    }
    ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        if gate.used_frame == Some(number) { return None; }
        gate.used_frame = Some(number);
        Some(next)
    })
}

#[test]
fn w52_profile_rail_pointer_and_direction_agree_and_reject_unavailable_stops() {
    // Five official stops; pressing Right from the preceding stop must equal tapping it.
    for target in 1..5 {
        assert_eq!(qam_profile_notch_target(5, target - 1, 31, None, 1), Some(target));
        assert_eq!(qam_profile_notch_target(5, 0, 31, Some(target), 0), Some(target));
    }
    assert_eq!(qam_profile_notch_target(5, 4, 31, None, 1), None);
    assert_eq!(qam_profile_notch_target(5, 4, 31, None, 2), Some(0));
    assert_eq!(qam_profile_notch_target(3, 0, 5, None, 1), Some(2));
    assert_eq!(qam_profile_notch_target(3, 2, 5, None, -1), Some(0));
    assert_eq!(qam_profile_notch_target(3, 0, 5, Some(1), 0), None);
    assert_eq!(qam_profile_notch_target(3, 1, 5, None, 0), None);
    assert_eq!(qam_profile_notch_target(3, 1, 5, None, 1), Some(2));
    assert_eq!(qam_profile_notch_target(3, 1, 5, None, -1), Some(0));
    assert_eq!(qam_profile_notch_target(3, 0, 7, Some(1), 0), Some(1));
}

#[test]
fn w40_qam_color_rail_requires_current_press_and_unchanged_readback_revision() {
    use egui::{Event, Modifiers, PointerButton, RawInput};
    let ctx = egui::Context::default();
    let theme = Theme::daylight();
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 180.0));
    let bar = Rect::from_min_max(pos2(70.0, 75.0), pos2(310.0, 85.0));
    let visible = Rect::from_min_max(pos2(45.0, 48.0), pos2(335.0, 112.0));
    let p = pos2(250.0, 80.0);
    let item = qa_id("w40-color-rail-fixture");
    let run = |revision, events: Vec<Event>| {
        let mut focus = Focus::default();
        let mut result = None;
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
            begin_qam_perf_edits(ui.ctx(), Id::new("w40-color-rail-owner"), bounds,
                QamPerfEditInput { eligible: true, focus: Some(item), a: false, touch: true, ..Default::default() });
            ui.ctx().data_mut(|data| {
                data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key())
                    .current.as_mut().unwrap().color_revision = Some(revision);
            });
            let rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: bounds,
                span: Rangef::new(45.0, 335.0), y: 48.0, s: 1.0,
                active: true, place: Place::Page, open_style: true,
            };
            result = qam_color_rail_edit(&rows, Step { item: None, delta: 0 }, item, visible, bar,
                true, revision, 5, 1);
            let _ = end_qam_perf_edits(ui.ctx());
        });
        out.textures_delta.clear(); // No renderer consumes this input fixture.
        result
    };
    let button = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    assert_eq!(run(7, vec![Event::PointerMoved(p)]), None);
    assert_eq!(run(7, vec![button(true)]), None);
    assert_eq!(run(8, vec![button(false)]), None, "one surface changed the global receipt during this gesture");
    assert_eq!(run(8, vec![button(true)]), None);
    assert_eq!(run(8, vec![button(false)]), Some(3), "a fresh owned gesture still controls the rail");
}

#[test]
fn w52_qam_color_rail_retires_changed_geometry_even_if_clipped_grab_matches() {
    use egui::{Event, Modifiers, PointerButton, RawInput};
    let ctx = egui::Context::default();
    let theme = Theme::daylight();
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 180.0));
    let old_bar = Rect::from_min_max(pos2(70.0, 75.0), pos2(280.0, 85.0));
    let new_bar = Rect::from_min_max(pos2(90.0, 75.0), pos2(300.0, 85.0));
    let visible = Rect::from_min_max(pos2(100.0, 60.0), pos2(260.0, 100.0));
    let p = pos2(214.0, 80.0);
    let item = qa_id("display-color-vibrancy");
    let second = qa_id("display-color-temperature");
    assert_eq!(old_bar.expand2(vec2(12.0, 15.0)).intersect(visible),
        new_bar.expand2(vec2(12.0, 15.0)).intersect(visible));
    let run = |bar, eligible, events: Vec<Event>| {
        let mut focus = Focus::default();
        let mut result = None;
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
            begin_qam_perf_edits(ui.ctx(), Id::new("w52-color-layout"), bounds,
                QamPerfEditInput { eligible, focus: Some(item), touch: eligible, ..Default::default() });
            ui.ctx().data_mut(|data| {
                data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key())
                    .current.as_mut().unwrap().color_revision = eligible.then_some(17);
            });
            let rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: bounds,
                span: Rangef::new(100.0, 260.0), y: 60.0, s: 1.0,
                active: true, place: Place::Page, open_style: true,
            };
            result = qam_color_rail_edit(&rows, Step { item: None, delta: 0 }, item, visible, bar,
                true, 17, 5, 1);
            // The other painted color rail has its own witness, not a shared
            // last-row slot that would overwrite the first one.
            let second_bar = bar.translate(vec2(0.0, 60.0));
            let second_visible = visible.translate(vec2(0.0, 60.0));
            assert_eq!(qam_color_rail_edit(&rows, Step { item: None, delta: 0 }, second,
                second_visible, second_bar, false, 17, 5, 1), None);
            let _ = end_qam_perf_edits(ui.ctx());
        });
        out.textures_delta.clear();
        result
    };
    let button = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary,
        pressed, modifiers: Modifiers::NONE };
    assert_eq!(run(old_bar, true, vec![Event::PointerMoved(p)]), None);
    assert_eq!(run(old_bar, true, vec![button(true)]), None);
    assert_eq!(run(new_bar, true, vec![button(false)]), None,
        "same clipped grab and revision cannot grant the old press a new notch mapping");
    assert_eq!(run(new_bar, true, vec![button(true)]), None);
    assert_eq!(run(new_bar, true, vec![button(false)]), Some(2), "fresh settled contact is still editable");
    assert_eq!(run(new_bar, true, vec![button(true)]), None);
    assert_eq!(run(new_bar, false, vec![]), None, "Back/quick switch revokes the uncommitted gesture");
    assert_eq!(run(new_bar, true, vec![button(false)]), None);
}

#[test]
fn w52_qam_color_preset_requires_current_readback_and_stable_focus() {
    use egui::RawInput;
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|data| data.insert_temp(Id::unique("aurora_active_skin"),
        super::steam_skin_switch::ActiveSkin::SteamGameMode));
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 180.0));
    let item = qa_id("display-color-preset");
    let run = |scoped: bool, revision: Option<u64>, owner: u64, delta: i32| {
        let theme = Theme::daylight();
        let mut focus = Focus::default();
        let mut result = 0;
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), ..Default::default() }, |ui| {
            focus.current = Some(item);
            focus.begin(ui, None, false);
            if scoped {
                begin_qam_perf_edits(ui.ctx(), Id::new(("w52-color-preset", owner)), bounds,
                    QamPerfEditInput { eligible: true, focus: Some(item), ..Default::default() });
                ui.ctx().data_mut(|d| {
                    d.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key())
                        .current.as_mut().unwrap().color_revision = revision;
                });
            }
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: bounds,
                span: Rangef::new(40.0, 280.0), y: 50.0, s: 1.5,
                active: true, place: Place::Page, open_style: true,
            };
            result = qa_choice(&mut rows, Step { item: Some(item), delta }, item,
                icons::PALETTE, "Profile", "Custom");
            if scoped { let _ = end_qam_perf_edits(ui.ctx()); }
        });
        out.textures_delta.clear();
        result
    };
    assert_eq!(run(false, Some(7), 1, 1), 0, "generic value-step cannot bypass a missing color gate");
    assert_eq!(run(true, None, 1, 1), 0, "unknown/blocked readback is not a write witness");
    assert_eq!(run(true, Some(7), 1, 0), 0);
    assert_eq!(run(true, Some(7), 1, 1), 1, "settled current color profile remains editable");
    assert_eq!(run(true, Some(7), 2, 1), 0, "quick switch requires new owner paint");
    assert_eq!(run(true, Some(8), 2, 1), 0, "stale readback revision cannot step");
    assert_eq!(run(true, Some(8), 2, 1), 1);
}

#[test]
fn w52_qam_color_unavailable_preserves_geometry_retires_focus_and_recovers() {
    use egui::RawInput;
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|data| data.insert_temp(Id::unique("aurora_active_skin"),
        super::steam_skin_switch::ActiveSkin::SteamGameMode));
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(450.0, 350.0));
    let ids = qam_display_color_items();
    let fallback = qa_id("overlay-enabled");
    let theme = Theme::daylight();
    let run = |available: bool, target: Id, delta: i32| {
        let mut focus = Focus::default();
        let mut result = (0, None, None, [false; 3], None, 0.0);
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(bounds), ..Default::default() }, |ui| {
            focus.current = Some(target);
            focus.begin(ui, None, false);
            begin_qam_perf_edits(ui.ctx(), Id::new("w52-color-availability"), bounds,
                QamPerfEditInput { eligible: true, focus: Some(target), ..Default::default() });
            qam_color_edit_revision(ui, available.then_some(7));
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: bounds,
                span: Rangef::new(45.0, 335.0), y: 20.0, s: 1.0,
                active: true, place: Place::Page, open_style: true,
            };
            let step = Step { item: Some(target), delta };
            let a = qa_choice_available(&mut rows, step, ids[0], icons::PALETTE,
                "Profile", "Custom", available);
            let b = qa_notch_slider_available(&mut rows, step, "display-color-vibrancy", icons::PALETTE,
                "Color vibrancy", "1.00x", 5, 1, None, Some(7), available);
            let c = qa_notch_slider_available(&mut rows, step, "display-color-temperature", icons::SPARKLE,
                "Color temperature", "6500K", 5, 2, None, Some(7), available);
            let bottom = rows.y;
            let rect = rows.next_rect(48.0);
            rows.focus.item(ui, fallback, rect, bounds, Place::Page);
            let registered = ids.map(|id| rows.focus.exists(id));
            // The existing fallback candidate may still name the preset, but
            // only a row registered by this exact paint can receive focus.
            rows.focus.end(&[ids[0], fallback], fallback);
            result = (a, b, c, registered, rows.focus.current, bottom);
            let _ = end_qam_perf_edits(ui.ctx());
        });
        output.textures_delta.clear();
        result
    };
    let shown = run(true, ids[0], 0);
    assert_eq!(shown.3, [true; 3]);
    assert_eq!(shown.4, Some(ids[0]));
    for item in ids {
        let unavailable = run(false, item, 1);
        assert_eq!((unavailable.0, unavailable.1, unavailable.2), (0, None, None));
        assert_eq!(unavailable.3, [false; 3]);
        assert_eq!(unavailable.4, Some(fallback), "no unavailable focus or selector fallback");
        assert_eq!(unavailable.5, shown.5, "read-only controls keep shape and spacing");
    }
    let first = run(true, ids[0], 1);
    assert_eq!(first.3, [true; 3]);
    assert_eq!(first.0, 0, "return to the same revision still needs a fresh eligible paint");
    assert_eq!(run(true, ids[0], 1).0, 1, "a real restored selection remains interactive");
}

#[test]
fn w52_qam_color_return_retires_same_revision_late_pointer_and_back() {
    use egui::{Event, Modifiers, PointerButton, RawInput};
    let ctx = egui::Context::default();
    let theme = Theme::daylight();
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 180.0));
    let bar = Rect::from_min_max(pos2(70.0, 75.0), pos2(310.0, 85.0));
    let visible = Rect::from_min_max(pos2(45.0, 48.0), pos2(335.0, 112.0));
    let point = pos2(250.0, 80.0);
    let item = qa_id("display-color-vibrancy");
    let other = qa_id("perf-profile-half-rate-shading");
    let other_proof = Id::new("unrelated-native-proof");
    let run = |available: bool, accepting: bool, events: Vec<Event>| {
        let mut focus = Focus::default();
        let mut selected = None;
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
            begin_qam_perf_edits(ui.ctx(), Id::new("w52-color-return-owner"), bounds,
                QamPerfEditInput { eligible: accepting, focus: Some(item), touch: accepting, ..Default::default() });
            ui.ctx().data_mut(|data| {
                let frame = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key()).current.as_mut().unwrap();
                frame.rows.push((other, visible));
                frame.half_rate_proof = Some(other_proof);
            });
            qam_color_edit_revision(ui, available.then_some(17));
            let rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: bounds,
                span: Rangef::new(45.0, 335.0), y: 48.0, s: 1.0,
                active: true, place: Place::Page, open_style: true,
            };
            // Match the production split: missing actual authority leaves no
            // input row; Back can fence an otherwise available row.
            if available {
                selected = qam_color_rail_edit(&rows, Step { item: None, delta: 0 },
                    item, visible, bar, true, 17, 5, 1);
            }
            ui.ctx().data(|data| {
                let gate = data.get_temp::<QamPerfEditGate>(qam_perf_edit_key()).unwrap();
                let frame = gate.current.as_ref().unwrap();
                assert_eq!(frame.half_rate_proof, Some(other_proof));
                assert!(frame.rows.contains(&(other, visible)));
                if !available || !accepting {
                    assert!(frame.color_revision.is_none());
                    assert_eq!(frame.color_rails, [None; 2]);
                    assert!(!frame.rows.iter().any(|(id, _)| *id == item));
                    assert!(gate.previous.as_ref().is_none_or(|p| p.color_revision.is_none()));
                }
            });
            let _ = end_qam_perf_edits(ui.ctx());
        });
        output.textures_delta.clear();
        selected
    };
    let button = |pressed| Event::PointerButton {
        pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
    };
    assert_eq!(run(true, true, vec![Event::PointerMoved(point)]), None);
    assert_eq!(run(true, true, vec![button(true)]), None);
    assert_eq!(run(false, true, vec![]), None, "readback unavailable while editing");
    assert_eq!(run(true, true, vec![]), None);
    assert_eq!(run(true, true, vec![]), None);
    assert_eq!(run(true, true, vec![button(false)]), None, "late release cannot revive same revision");
    assert_eq!(run(true, true, vec![button(true)]), None);
    assert_eq!(run(true, false, vec![]), None, "Back retires the uncommitted capture without greying the available row");
    assert_eq!(run(true, true, vec![]), None);
    assert_eq!(run(true, true, vec![button(false)]), None, "Back cannot apply a buffered release");
    assert_eq!(run(true, true, vec![button(true)]), None);
    assert_eq!(run(true, true, vec![button(false)]), Some(3), "fresh restored drag still works");
}

fn toggle_value(on: bool) -> &'static str {
    if on { t!("On") } else { t!("Off") }
}

fn is_stock_performance_switch(item: Id) -> bool {
    ["perf-profile-fps-disabled", "perf-profile-tearing", "perf-profile-half-rate-shading", "perf-manual-gpu"]
        .into_iter().any(|key| item == qa_id(key))
}

fn steam_qam_switch_rect(rows: &mut DrawerRows<'_>, item: Id, icon: &str, label: &str) -> Rect {
    let height = if is_stock_performance_switch(item) {
        let width = rows.span.span() + 2.0 * steam_skin_panels::QAM_CONTENT_PAD_X * rows.s;
        super::steam_ui::qam::performance::stock_performance_toggle_height(rows.ui.painter(), width, icon, label, rows.s)
    } else {
        48.0
    };
    steam_qam_field_rect(rows, height)
}

fn toggle_row(
    rows: &mut DrawerRows<'_>,
    steam_skin: bool,
    palette: &SteamSkinPalette,
    id: Id,
    icon: &str,
    label: &str,
    on: bool,
) -> bool {
    if !steam_skin {
        return rows.button(id, icon, label, toggle_value(on), false);
    }
    let rect = steam_qam_switch_rect(rows, id, icon, label);
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
    paint_steam_sp_toggle_row(rows.ui.painter(), rect, id, icon, label, on, hit.focused, rows.s, palette);
    // Performance also uses this presentation-only button helper for
    // overlay switches. Keep every other section's input contract unchanged.
    let no_step = Step { item: None, delta: 0 };
    qam_perf_row_edit(rows, no_step, id, rect, &hit).map_or(hit.activated, |delta| delta != 0)
}

/// Native Odin QAM device switches are ~72×42 px at the wide 557px field
/// instead of the 57×33 compact control. Keep small panes and non-device
/// toggles on the shared size, and never use this scale for layout or input.
fn steam_quick_toggle_pill_scale(item: Id, width: f32, s: f32) -> f32 {
    if item != qa_id("system-airplane") && item != qa_id("night-mode") {
        return s;
    }
    let wide = ((width / s - 300.0) / 72.0).clamp(0.0, 1.0);
    s.max((s * (1.0 + wide * (4.0 / 15.0))).min(4.0))
}

#[allow(clippy::too_many_arguments)]
fn paint_steam_sp_toggle_row(
    p: &egui::Painter,
    rect: Rect,
    item: Id,
    icon: &str,
    label: &str,
    on: bool,
    focused: bool,
    s: f32,
    palette: &SteamSkinPalette,
) {
    paint_steam_sp_toggle_row_with_reason(p, rect, item, icon, label, on, focused, s, palette, None, 1.0);
}

#[allow(clippy::too_many_arguments)]
fn paint_steam_sp_toggle_row_with_reason(
    painter: &egui::Painter,
    rect: Rect,
    item: Id,
    icon: &str,
    label: &str,
    on: bool,
    focused: bool,
    s: f32,
    palette: &SteamSkinPalette,
    reason: Option<&str>,
    opacity: f32,
) {
    paint_steam_sp_toggle_row_state(painter, rect, item, icon, label, Some(on),
        focused, s, palette, reason, opacity);
}

#[allow(clippy::too_many_arguments)]
fn paint_steam_sp_toggle_row_state(
    painter: &egui::Painter,
    rect: Rect,
    item: Id,
    icon: &str,
    label: &str,
    on: Option<bool>,
    focused: bool,
    s: f32,
    palette: &SteamSkinPalette,
    reason: Option<&str>,
    opacity: f32,
) {
    if reason.is_none() && is_stock_performance_switch(item) && let Some(on) = on {
        super::steam_ui::qam::performance::paint_stock_performance_toggle(
            painter, rect, icon, label, on, focused, s, palette);
        return;
    }
    let mut disabled = painter.clone();
    if reason.is_some() {
        disabled.set_opacity(opacity * 0.55);
    }
    let p = if reason.is_some() { &disabled } else { painter };
    steam_skin_panels::paint_qam_field_surface(p, rect, focused, s);
    let pad = (16.0 * s).min(rect.width() * 0.16);
    let pill_s = steam_quick_toggle_pill_scale(item, rect.width(), s);
    let right_pad = (16.0 * pill_s).min(rect.width() * 0.16);
    let inner = Rect::from_min_max(pos2(rect.left() + pad, rect.top()), pos2(rect.right() - right_pad, rect.bottom()));
    let pill = primitives::toggle_track_rect(inner, pill_s);
    let before_pill = (pill.left() - inner.left()).max(0.0);
    let gap = (10.0 * s).min(before_pill * 0.20);
    let label_end = pill.left() - gap;
    let mut label_left = inner.left();
    // Keep the supplied control icon on normal panels; on a narrow pane drop
    // the ornament before sacrificing the label or expanding any hitbox.
    if !icon.is_empty() && before_pill >= 86.0 * s {
        p.text(
            pos2(inner.left() + 10.0 * s, rect.center().y), Align2::CENTER_CENTER,
            icon, w::font(20.0 * s), palette.text_secondary,
        );
        label_left += 28.0 * s;
    }
    if label_end > label_left {
        let ink_clip = Rect::from_min_max(pos2(label_left, rect.top()), pos2(label_end, rect.bottom()));
        // dsh45 Quick Settings and Performance captured these unfocused stock
        // labels at regular 16px, #dcdedf. Keep the focus/accessibility and
        // extension labels unchanged; this does not alter the switch or hit.
        let measured_stock = [
            "system-airplane",
            "night-mode",
            "perf-profile-tearing",
            "perf-profile-half-rate-shading",
            "perf-manual-gpu",
        ].into_iter().any(|key| item == qa_id(key));
        let high_contrast = p.ctx().data(|d| {
            d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
        });
        let (font, ink) = if measured_stock && !focused && !high_contrast {
            (w::font(16.0 * s), super::steam_skin::SpPalette::FIELD_LABEL)
        } else {
            (w::font_semibold(16.0 * s), palette.text_primary)
        };
        paint::line(
            &p.with_clip_rect(ink_clip.intersect(p.clip_rect())),
            pos2(label_left, rect.center().y - if reason.is_some() { 8.0 * s } else { 0.0 }),
            Align2::LEFT_CENTER, label, font, ink, ink_clip.width(),
        );
        if let Some(reason) = reason {
            // The explanation is a passive single line within the same row,
            // separate from its disabled label and the right-hand switch.
            let clip = Rect::from_min_max(
                pos2(label_left, rect.center().y), pos2(label_end, rect.bottom())
            );
            paint::line(
                &painter.with_clip_rect(clip.intersect(painter.clip_rect())),
                pos2(label_left, rect.center().y + 10.0 * s), Align2::LEFT_CENTER,
                reason, w::font_medium(12.0 * s), palette.text_secondary, clip.width(),
            );
        }
    }
    if let Some(on) = on {
        primitives::sp_toggle(p, pill, on, focused, if on { 1.0 } else { 0.0 }, pill_s);
    } else {
        // Unknown is not Off: keep the switch track without either selected end.
        p.rect_filled(pill, pill.height() * 0.5, palette.text_secondary.gamma_multiply(0.35));
    }
}

#[test]
fn w06_cap_unsupported_perf_widgets_are_painted_without_hover_or_focus_targets() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let theme = Theme::daylight();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 340.0));
    let panel = Rect::from_min_size(pos2(50.0, 30.0), vec2(330.0, 280.0));
    let toggle_id = qa_id("perf-tdp-limit");
    let slider_id = qa_id("perf-profile-scaling-mode");
    let mut out = ctx.run_ui(
        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
        |ui| {
            let body = clipped_child(ui, panel, panel);
            let mut state = SectionState::default();
            state.focus.begin(&body, None, false);
            let top = panel.top();
            let mut rows = DrawerRows {
                ui: &body, theme: &theme, focus: &mut state.focus, clip: panel,
                span: Rangef::new(panel.left() + 18.0, panel.right() - 18.0),
                y: top, s: 1.0, active: true, place: Place::Page, open_style: true,
            };
            qa_disabled_perf_toggle(&mut rows, toggle_id, "", "TDP");
            let after_toggle = rows.y;
            assert!(after_toggle >= top + 48.0);
            qa_disabled_perf_slider_with_reason(&mut rows, "Scaling mode", &["Auto", "Fit"],
                PerfUnavailableReason::MissingBackend);
            let after_slider = rows.y;
            assert!((after_slider - after_toggle - 76.0).abs() < 0.01);
            assert!(!rows.focus.exists(toggle_id));
            assert!(!rows.focus.exists(slider_id));
            let preset_id = qa_id("perf-armada-profile");
            assert_eq!(qa_steam_perf_preset(&mut rows, Step { item: Some(preset_id), delta: 1 }, "Profile",
                steam_perf_unavailable_reason(), false), (0, false));
            assert!(!rows.focus.exists(preset_id));
            assert!((rows.y - after_slider - 86.0).abs() < 0.01);
        },
    );
    out.textures_delta.clear();
    let captions: Vec<_> = out.shapes.iter().filter_map(|shape| {
        let egui::Shape::Text(text) = &shape.shape else { return None; };
        Some(text.galley.text())
    }).collect();
    assert!(captions.contains(&"TDP"));
    assert!(captions.contains(&"Scaling mode"));
    assert!(captions.contains(&"Profile"));
    assert_eq!(captions.iter().filter(|&&s| s == PerfUnavailableReason::MissingBackend.label()).count(), 2);
    assert_eq!(captions.iter().filter(|&&s| s == steam_perf_unavailable_reason()).count(), 1);
    assert_ne!(PerfUnavailableReason::Busy.label(), PerfUnavailableReason::ReadOnly.label());
    assert_ne!(PerfUnavailableReason::Restricted.label(), PerfUnavailableReason::Unknown.label());
}

#[test]
fn w42_unread_performance_toggle_keeps_reason_with_title_and_no_selected_thumb() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
    let theme = Theme::daylight();
    let id = qa_id("perf-profile-integer-filter");
    let title = "Integer scaling filter";
    let reason = PerfUnavailableReason::ProfileLoading;
    for s in [1.0_f32, 1.25, 1.42, 1.5] {
        for units in [120.0, 300.0, 380.0] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let left = 40.0;
            let right = left + units * s;
            let top = 45.0;
            let pad = steam_skin_panels::QAM_CONTENT_PAD_X * s;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut focus = Focus::default();
                focus.begin(ui, None, true);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(left + pad, right - pad), y: top, s,
                    active: true, place: Place::Page, open_style: true,
                };
                qa_unread_perf_toggle(&mut rows, id, "i", title, reason);
                assert!(rows.y >= top + 48.0 * s);
                assert!(!rows.focus.exists(id));
            });
            out.textures_delta.clear(); // Keep paint shapes; this fixture has no renderer.
            let find = |value| out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == value => Some((t, shape.clip_rect)),
                _ => None,
            });
            let (heading, title_clip) = find(title).expect("complete title galley");
            let (detail, reason_clip) = find(reason.label()).expect("complete passive reason galley");
            assert!((heading.pos.x - detail.pos.x).abs() < 0.01);
            assert_eq!(title_clip, reason_clip);
            assert!(heading.pos.y + heading.galley.size().y < detail.pos.y);
            assert!(reason_clip.expand(0.5).contains_rect(Rect::from_min_size(detail.pos, detail.galley.size())));
            if units >= 300.0 {
                let (_, icon_clip) = find("i").expect("wide row retains the icon");
                assert!(icon_clip.right() < title_clip.left());
            }
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Circle(_))),
                "unread is not an Off thumb");
        }
    }
}

#[test]
fn w42_pending_launcher_hud_reason_starts_in_the_title_column() {
    let palette = SteamSkinPalette::steam_deck_dark();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
    for s in [1.0_f32, 1.42, 1.5] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let row = Rect::from_min_size(pos2(50.0, 70.0), vec2(300.0 * s, 48.0 * s));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_steam_sp_toggle_row_with_reason(
                ui.painter(), row, qa_id("perf-launcher-hud"), "i", "Performance overlay",
                true, true, s, &palette, Some("Enregistrement…"), 1.0,
            );
        });
        out.textures_delta.clear(); // Keep paint shapes; this fixture has no renderer.
        let find = |value| out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == value => Some((t, shape.clip_rect)),
            _ => None,
        });
        let (_, title_clip) = find("Performance overlay").expect("fixed row title");
        let (detail, reason_clip) = find("Enregistrement…").expect("short pending caption");
        let (icon, _) = find("i").expect("actual icon retained");
        assert_eq!(title_clip.left(), reason_clip.left());
        assert_eq!(title_clip.right(), reason_clip.right());
        assert!(icon.pos.x + icon.galley.size().x < detail.pos.x);
        let pill = primitives::toggle_track_rect(row.shrink2(vec2(16.0 * s, 0.0)), s);
        assert!(reason_clip.right() < pill.left());
    }
}

#[test]
fn w25_unavailable_scaling_captions_are_typed_not_inferred_from_the_label() {
    use client::perf_profile::NativePerfPhase;
    for phase in [NativePerfPhase::Pending, NativePerfPhase::Delegated, NativePerfPhase::Unavailable] {
        let label = PerfUnavailableReason::Native(phase).label();
        assert_eq!(label, perf_profile::native_phase_caption(phase));
        assert_ne!(label, PerfUnavailableReason::MissingBackend.label());
    }
    assert_ne!(PerfUnavailableReason::Native(NativePerfPhase::Pending).label(),
        PerfUnavailableReason::Native(NativePerfPhase::Delegated).label());
}

#[test]
fn w49_native_performance_switches_share_measured_row_pitch_and_real_hit_id() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(920.0, 520.0));
    let theme = Theme::daylight();
    let parts = [
        ("perf-profile-fps-disabled", icons::CHART_BAR, "Disable frame limit"),
        ("perf-profile-tearing", icons::SWAP, "Allow tearing"),
        ("perf-profile-half-rate-shading", icons::GRID, "Half-rate shading"),
        ("perf-manual-gpu", icons::CLOCK, "Manual GPU clock"),
    ];
    for s in [1.0_f32, 1.25, 1.42, 1.5] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), super::steam_skin_switch::ActiveSkin::SteamGameMode));
        let x = 95.0;
        let y = 40.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut focus = crate::bigpicture::focus::Focus::default();
            focus.begin(ui, None, false);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen,
                span: Rangef::new(x + 16.0 * s, x + 284.0 * s), y, s,
                active: true, place: Place::Page, open_style: true,
            };
            for (i, (key, glyph, label)) in parts.into_iter().enumerate() {
                let id = qa_id(key);
                assert_eq!(qa_toggle(&mut rows, Step { item: None, delta: 0 }, id, glyph, label, i % 2 == 0), None);
                assert!(rows.focus.exists(id));
                assert!((rows.y - y - 42.0 * s * (i + 1) as f32).abs() < 0.001);
            }
        });
        out.textures_delta.clear();
        for (i, (_, _, label)) in parts.into_iter().enumerate() {
            let (caption, clip) = out.shapes.iter().find_map(|draw| match &draw.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some((t, draw.clip_rect)),
                _ => None,
            }).expect("live painted stock caption");
            let expected_top = y + i as f32 * 42.0 * s;
            assert!((caption.pos.x - (x + 62.0 * s)).abs() < 0.001);
            assert!((clip.top() - expected_top).abs() < 0.001);
            assert!((clip.bottom() - (expected_top + 42.0 * s)).abs() < 0.001);
            assert!(clip.expand(0.01).contains_rect(Rect::from_min_size(caption.pos, caption.galley.size())));
        }
    }
}

#[test]
fn w13_qam_toggle_icons_reserve_space_without_pushing_text_into_the_switch() {
    let palette = SteamSkinPalette::steam_deck_dark();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 420.0));
    for (width, scale, show_icon) in [(300.0, 1.0, true), (300.0, 1.5, true), (120.0, 1.0, false)] {
        for focused in [false, true] {
            let ctx = egui::Context::default();
            let rect = Rect::from_min_size(pos2(60.0, 45.0), vec2(width * scale, 48.0 * scale));
            let mut result = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_steam_sp_toggle_row(ui.painter(), rect, qa_id("system-airplane"), icons::GLOBE, "Airplane mode active", true, focused, scale, &palette);
            });
            result.textures_delta.clear();
            let shapes: Vec<_> = result.shapes.iter().filter_map(|sh| match &sh.shape {
                egui::Shape::Text(text) => Some((text, sh.clip_rect)),
                _ => None,
            }).collect();
            assert_eq!(shapes.len(), if show_icon { 2 } else { 1 });
            assert_eq!(shapes.iter().any(|(sh, _)| sh.galley.text() == icons::GLOBE), show_icon);
            let (txt, clip) = shapes.iter().find(|(sh, _)| sh.galley.text() != icons::GLOBE).unwrap();
            assert!(clip.expand(0.001).contains_rect(Rect::from_min_size(txt.pos, txt.galley.size())));
            let pad = (16.0 * scale).min(rect.width() * 0.16);
            assert!(clip.right() < rect.right() - pad - 38.0 * scale);
        }
    }
}

#[test]
fn tb2_qam_stock_switch_caption_preserves_focus_and_high_contrast() {
    use super::steam_skin::SpPalette;

    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 420.0));
    let palette = SteamSkinPalette::steam_deck_dark();
    let s = 1.5;
    let rect = Rect::from_min_size(pos2(60.0, 45.0), vec2(450.0, 48.0 * s));
    for (key, focused, high_contrast, stock_ink) in [
        ("system-airplane", false, false, true),
        ("night-mode", false, false, true),
        ("perf-profile-tearing", false, false, true),
        ("perf-profile-half-rate-shading", false, false, true),
        ("perf-manual-gpu", false, false, true),
        ("system-airplane", true, false, false),
        ("system-airplane", false, true, false),
        ("night-mode-schedule", false, false, false),
    ] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_steam_sp_toggle_row(
                ui.painter(), rect, qa_id(key), "", "Fixture", true, focused, s, &palette,
            ),
        );
        out.textures_delta.clear();
        let (label, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == "Fixture" => Some((t, shape.clip_rect)),
            _ => None,
        }).expect("painted toggle caption");
        let format = &label.galley.job.sections[0].format;
        let (font, color) = if stock_ink {
            (w::font(16.0 * s), SpPalette::FIELD_LABEL)
        } else {
            (w::font_semibold(16.0 * s), palette.text_primary)
        };
        assert_eq!(format.font_id, font);
        assert_eq!(format.color, color);
        assert!(clip.expand(0.01).contains_rect(Rect::from_min_size(label.pos, label.galley.size())));
    }
}

#[test]
fn w26_qam_device_switches_match_wide_ink_but_keep_compact_and_nondevice_geometry() {
    use super::steam_skin::SpPalette;

    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let palette = SteamSkinPalette::steam_deck_dark();
    let s = 1.495;
    for (key, device) in [
        ("system-airplane", true),
        ("night-mode", true),
        ("mic-mute", false),
        ("night-mode-schedule", false),
    ] {
        for (width, wide) in [(557.04, true), (300.0 * s, false), (122.0 * s, false)] {
            let rect = Rect::from_min_size(pos2(1356.48, 720.0), vec2(width, 48.0 * s));
            for on in [false, true] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| paint_steam_sp_toggle_row(
                        ui.painter(), rect, qa_id(key), icons::GLOBE, "Actual device state",
                        on, false, s, &palette,
                    ),
                );
                out.textures_delta.clear();
                let fill = if on { SpPalette::BLUE_8 } else { SpPalette::SURFACE_TRANSLUCENT_15 };
                let track = out.shapes.iter().find_map(|d| match &d.shape {
                    egui::Shape::Rect(r) if r.fill == fill => Some(r.rect),
                    _ => None,
                }).expect("the real switch track");
                let thumb = out.shapes.iter().find_map(|d| match &d.shape {
                    egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(c),
                    _ => None,
                }).expect("the real switch thumb");
                let expanded = device && wide;
                if expanded {
                    assert!((71.0..=73.0).contains(&track.width()));
                    assert!((41.0..=43.0).contains(&track.height()));
                    assert!((1881.5..=1884.5).contains(&track.right()));
                } else {
                    assert!((track.width() - 38.0 * s).abs() < 0.04);
                    assert!((track.height() - 22.0 * s).abs() < 0.04);
                }
                let expected_x = if on { track.right() - thumb.radius } else { track.left() + thumb.radius };
                assert!((thumb.center.x - expected_x).abs() < 0.03);
                assert!(rect.contains_rect(track));
                let (ink, clip) = out.shapes.iter().find_map(|d| match &d.shape {
                    egui::Shape::Text(t) if t.galley.text() == "Actual device state" => Some((t,d.clip_rect)),
                    _ => None,
                }).expect("localized label is still present");
                assert!(clip.right() < track.left());
                assert!(clip.expand(0.1).contains_rect(Rect::from_min_size(ink.pos, ink.galley.size())));
            }
        }
    }
}

#[derive(Clone, Copy)]
enum QamLevelGlyph<'a> {
    Brightness,
    Audio(&'a str),
}

impl<'a> QamLevelGlyph<'a> {
    fn for_host_level(key: &str, audio_icon: &'a str) -> Option<Self> {
        match key {
            "brightness" => Some(Self::Brightness),
            "volume" => Some(Self::Audio(audio_icon)),
            _ => None,
        }
    }

    fn paint(self, p: &egui::Painter, at: egui::Pos2, s: f32, color: Color32) {
        match self {
            Self::Brightness => {
                p.circle_filled(at, 4.5 * s, color);
                // Shared unit geometry: no repeated trig while a stationary slider is visible.
                static RAYS: std::sync::LazyLock<[egui::Vec2; 8]> = std::sync::LazyLock::new(||
                    std::array::from_fn(|i| {
                        let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                        vec2(cos, sin)
                    }));
                for &dir in RAYS.iter() {
                    p.line_segment(
                        [at + dir * (7.0 * s), at + dir * (10.5 * s)],
                        Stroke::new(2.0 * s, color),
                    );
                }
            }
            Self::Audio(icon) => {
                p.text(at, Align2::CENTER_CENTER, icon, w::font(22.0 * s), color);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum QamSliderRail {
    Standard,
    KnownHostLevel,
    Overlay,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_steam_sp_slider_row(
    p: &egui::Painter, rect: Rect, glyph: Option<QamLevelGlyph<'_>>, tick_labels: Option<&[&str]>,
    label: &str, value_text: &str, fraction: f32, focused: bool, s: f32, palette: &SteamSkinPalette, rail: QamSliderRail,
) -> Rect {
    paint_steam_sp_slider_row_with_focus(p, rect, glyph, tick_labels, label, value_text, fraction, focused, s, palette, rail, None)
}

#[allow(clippy::too_many_arguments)]
fn paint_steam_sp_slider_row_with_focus(
    p: &egui::Painter,
    rect: Rect,
    glyph: Option<QamLevelGlyph<'_>>,
    tick_labels: Option<&[&str]>,
    label: &str,
    value_text: &str,
    fraction: f32,
    focused: bool,
    s: f32,
    palette: &SteamSkinPalette,
    rail: QamSliderRail,
    motion: Option<primitives::SpSliderFocus>,
) -> Rect {
    let val_fg = if focused { palette.text_primary } else { palette.text_secondary };
    steam_skin_panels::paint_qam_field_surface(p, rect, focused, s);
    let pad = 16.0 * s;
    let header_y = rect.top() + 20.0 * s;
    // dsh45 performance.{default,basic-view}: the idle overlay title
    // uses 16px regular #dcdedf and its five notches use 10px bold #969696.
    let overlay = matches!(rail, QamSliderRail::Overlay);
    let idle_stock_overlay = overlay && !focused && !p.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    let fg = if idle_stock_overlay { SpPalette::FIELD_LABEL } else { palette.text_primary };
    let value_font = w::font_medium(15.0 * s);
    let (label_font, aside, min_label) = if overlay {
        let aside = if value_text.is_empty() { 0.0 }
            else { paint::text_width(p, value_text, value_font.clone()) + 8.0 * s };
        (w::font(16.0 * s), aside, 1.0)
    } else {
        (w::font_semibold(16.0 * s), 72.0 * s, 24.0)
    };
    paint::line(
        p,
        pos2(rect.left() + pad, header_y),
        Align2::LEFT_CENTER,
        label,
        label_font,
        fg,
        (rect.width() - pad * 2.0 - aside).max(min_label),
    );
    p.text(
        pos2(rect.right() - pad, header_y),
        Align2::RIGHT_CENTER,
        value_text,
        value_font,
        val_fg,
    );
    // At the R10 1920x1080 QAM width the native track/handle are 11px/45px
    // while launcher scale alone paints 9px/36px. Grow only this painter
    // as the field widens, leaving the glyph, labels and host row intact.
    let slider_s = s.max((rect.width() / 300.0).min(s * 1.3).min(4.0));
    let track_h = (SpMetrics::SLIDER_TRACK_HEIGHT * slider_s).max(4.0);
    // At the native 300-point pane Valve's leading glyph is centered ~28pt
    // and the ink track starts ~52pt from the pane edge. Keep the localized
    // label and reading; on a compact pane, preserve useful scrubbing width.
    let glyph = glyph.filter(|_| rect.width() >= 144.0 * s);
    let tick_labels = tick_labels.filter(|labels| rect.width() >= 180.0 * s && (2..=8).contains(&labels.len()));
    let halo_extent = (0.5 * SpMetrics::SLIDER_HANDLE_DIAMETER
        + SpMetrics::SLIDER_FOCUS_HALO_PX) * slider_s;
    let y = rect.bottom() - if tick_labels.is_some() {
        30.0 * s
    } else {
        (18.0 * s).max(halo_extent)
    };
    if let Some(g) = glyph {
        g.paint(p, pos2(rect.left() + pad + 12.0 * s, y), s, palette.text_secondary);
    }
    let full_rail = rect.width() >= (320.0 * s).max(356.0)
        && match rail {
            QamSliderRail::KnownHostLevel => glyph.is_some(),
            QamSliderRail::Overlay => tick_labels.is_some_and(|labels| labels.len() == 5),
            QamSliderRail::Standard => false,
        };
    let (left_pad, right_pad) = if full_rail {
        // Odin o-67: x1439..1895 with the real leading glyph; o-70:
        // x1382..1895 without it. These are the ends of the ink, not
        // the two touch/knob centers. Keep the full-row hit unchanged.
        let left = if glyph.is_some() { 44.5 } else { 14.0 };
        (left * slider_s, 10.0 * slider_s)
    } else if glyph.is_some() {
        (pad + 24.0 * s, pad - 12.0 * s)
    } else {
        (pad, pad)
    };
    let bar = Rect::from_min_size(
        pos2(rect.left() + left_pad, y - track_h * 0.5),
        vec2((rect.width() - left_pad - right_pad).max(1.0), track_h),
    );
    // A focused FIELD is dark grey. The white rail focus is not this surface.
    // The native overlay has labels, not separate upright tick strokes.
    let notch_count = if full_rail { None } else { tick_labels.map(|labels| labels.len() as u8) };
    let track = primitives::paint_sp_slider_control(p, bar, fraction, notch_count, focused, false, slider_s,
        full_rail, motion);
    // Tick labels, the painted knob and touch mapping share these exact centers.
    if let Some(labels) = tick_labels {
        let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
        let step = track.width() / (labels.len() - 1) as f32;
        let width = (step * 0.85).min(48.0 * s).max(1.0);
        let label_s = if full_rail { slider_s } else { s };
        let font = if overlay { w::font_bold(10.0 * label_s) } else { w::font_medium(10.0 * label_s) };
        let notch_ink = if idle_stock_overlay {
            Color32::from_rgb(150, 150, 150)
        } else {
            palette.text_secondary
        };
        let label_y = if full_rail {
            let line_h = p.fonts_mut(|fonts| fonts.row_height(&font));
            (track.bottom() + 9.0 * slider_s).min(rect.bottom() - s - line_h)
        } else {
            track.bottom() + 7.0 * slider_s
        };
        for (i, text) in labels.iter().enumerate() {
            paint::line(
                &p,
                pos2(track.left() + i as f32 * step, label_y),
                Align2::CENTER_TOP,
                text, font.clone(), notch_ink, width,
            );
        }
    }
    // Full-row hits and the existing host guards remain with the caller.
    track
}

#[test]
fn w14_qam_performance_labels_share_the_five_live_knob_positions() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(780.0, 520.0));
    let palette = SteamSkinPalette::steam_deck_dark();
    for s in [1.0_f32, 1.5] {
        let row = Rect::from_min_size(pos2(50.0, 48.0), vec2(300.0 * s, 76.0 * s));
        let names = ["Off", "1", "2", "3", "4"];
        for selected in 0..names.len() {
            let ctx = egui::Context::default();
            let mut track = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    track = paint_steam_sp_slider_row(
                        ui.painter(), row, None, Some(&names), "Performance overlay level", "",
                        selected as f32 / 4.0, true, s, &palette, QamSliderRail::Standard,
                    );
                },
            );
            out.textures_delta.clear();
            let texts: Vec<_> = out.shapes.iter().filter_map(|draw| match &draw.shape {
                egui::Shape::Text(t) if names.contains(&t.galley.text()) => Some(t),
                _ => None,
            }).collect();
            assert_eq!(texts.len(), 5);
            let thumb = out.shapes.iter().find_map(|sh| match &sh.shape {
                egui::Shape::Circle(c) if c.fill == Color32::WHITE && c.radius > 8.0 => Some(c.center),
                _ => None,
            }).expect("painted slider thumb");
            let step = track.width() / 4.0;
            for (i, name) in names.iter().enumerate() {
                let text = texts.iter().find(|g| g.galley.text() == *name).unwrap();
                let ink = Rect::from_min_size(text.pos, text.galley.size());
                assert!(row.expand(0.001).contains_rect(ink));
                let endpoint = track.left() + step * i as f32;
                assert!((ink.center().x - endpoint).abs() < 0.01);
                if i == selected {
                    assert!((thumb.x - endpoint).abs() < 0.01);
                }
            }
        }
    }
}

#[test]
fn tb2_qam_overlay_matches_golden_hierarchy_with_unchanged_notch_centers() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 480.0));
    let s = 1.0;
    let row = Rect::from_min_size(pos2(28.0, 44.0), vec2(300.0, 76.0));
    let palette = SteamSkinPalette::steam_deck_dark();
    let names = ["Off", "1", "2", "3", "4"];
    let title = "Performance overlay level";
    for (rail, focused, contrast) in [
        (QamSliderRail::Overlay, false, false),
        (QamSliderRail::Overlay, true, false),
        (QamSliderRail::Overlay, false, true),
        (QamSliderRail::Standard, false, false),
    ] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), contrast));
        let mut track = Rect::NOTHING;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                track = paint_steam_sp_slider_row(
                    ui.painter(), row, None, Some(&names), title, "Medium",
                    0.5, focused, s, &palette, rail,
                );
            },
        );
        out.textures_delta.clear();
        let text = |label: &str| out.shapes.iter().find_map(|item| match &item.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t),
            _ => None,
        }).unwrap();
        let stock = matches!(rail, QamSliderRail::Overlay);
        let caption = text(title);
        let value = text("Medium");
        let wanted_title = if stock { w::font(16.0) } else { w::font_semibold(16.0) };
        let wanted_notch = if stock { w::font_bold(10.0) } else { w::font_medium(10.0) };
        let caption_format = &caption.galley.job.sections[0].format;
        assert_eq!(caption_format.font_id, wanted_title);
        assert_eq!(caption_format.color, if stock && !focused && !contrast {
            SpPalette::FIELD_LABEL
        } else { palette.text_primary });
        assert!(caption.pos.x + caption.galley.size().x + 7.0 <= value.pos.x);
        for (i, label) in names.into_iter().enumerate() {
            let notch = text(label);
            let format = &notch.galley.job.sections[0].format;
            assert_eq!(format.font_id, wanted_notch);
            assert_eq!(format.color, if stock && !focused && !contrast {
                Color32::from_rgb(150, 150, 150)
            } else { palette.text_secondary });
            let center = notch.pos.x + notch.galley.size().x * 0.5;
            assert!((center - (track.left() + track.width() * i as f32 / 4.0)).abs() < 0.02);
        }
    }
}

#[test]
fn w14_qam_stock_routes_keep_the_qam_vertical_order_and_real_unique_ids() {
    use SteamRailTab as Tab;
    assert_eq!(&STEAM_RAIL_TABS[..6], &[Tab::Notifications, Tab::Friends, Tab::Settings, Tab::Performance, Tab::Media, Tab::Help]);
    for (i, tab) in STEAM_RAIL_TABS.iter().enumerate() {
        assert!(STEAM_RAIL_TABS[..i].iter().all(|other| tab.tab_id() != other.tab_id()));
    }
    #[cfg(target_os = "linux")]
    assert!(steam_rail_docks_last(STEAM_RAIL_TABS));
    #[cfg(not(target_os = "linux"))]
    assert!(!steam_rail_docks_last(STEAM_RAIL_TABS));
}

#[cfg(test)]
#[test]
fn w09_qam_live_levels_paint_the_meter_icon_and_hit_the_visible_track() {
    use super::steam_skin::SpPalette;

    let palette = SteamSkinPalette::steam_deck_dark();
    assert!(QamLevelGlyph::for_host_level("other", icons::SPEAKER_X).is_none());
    for (width, s) in [(300.0_f32, 1.0_f32), (300.0, 1.5), (120.0, 1.0)] {
        for key in ["brightness", "volume"] {
            for (fraction, focused) in [(0.0_f32, false), (0.5, true), (1.0, true)] {
                let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(width * s, 64.0 * s));
                let ctx = egui::Context::default();
                let mut travel = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(680.0, 320.0))),
                    ..Default::default()
                }, |ui| {
                    travel = paint_steam_sp_slider_row(ui.painter(), rect,
                        QamLevelGlyph::for_host_level(key, icons::SPEAKER_X), None, key, &format!("{:.0}%", fraction * 100.0),
                        fraction, focused, s, &palette, QamSliderRail::Standard);
                });
                out.textures_delta.clear();
                let track = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.fill == SpPalette::SLIDER_TRACK_UNFILLED => Some(r.rect),
                    _ => None,
                }).expect("light track on a dark field, even when focused");
                let handle = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Circle(c) if c.fill == Color32::WHITE && c.radius > 6.0 => Some(c.center),
                    _ => None,
                }).expect("white handle");
                let sun = out.shapes.iter().any(|sh| matches!(&sh.shape,
                    egui::Shape::Circle(c) if c.fill == palette.text_secondary && (c.radius - 4.5*s).abs() < 0.01));
                let audio = out.shapes.iter().any(|sh| matches!(&sh.shape,
                    egui::Shape::Text(t) if t.galley.text() == icons::SPEAKER_X));
                let wide = width >= 144.0;
                assert_eq!((sun, audio), (wide && key == "brightness", wide && key == "volume"));
                assert_eq!(travel, track, "the caller must map touches to the painted travel");
                assert!(((handle.x - travel.left()) / travel.width() - fraction).abs() < 0.001);
                assert!((track.left() - rect.left() - (if wide { 52.0 } else { 28.0 }) * s).abs() < 0.01);
                assert!((rect.right() - track.right() - (if wide { 16.0 } else { 28.0 }) * s).abs() < 0.01);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w22_qam_native_slider_geometry_keeps_click_and_label_centers() {
    use super::steam_skin::SpPalette;

    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let palette = SteamSkinPalette::steam_deck_dark();
    let s = 1.495;
    let labels = ["Off", "1", "2", "3", "4"];
    for (width, is_wide) in [(557.04, true), (300.0 * s, false), (120.0 * s, false)] {
        for test in 0..3 {
            let ticks = (test == 2).then_some(labels.as_slice());
            let glyph = match test {
                0 => QamLevelGlyph::for_host_level("brightness", icons::SPARKLE),
                1 => QamLevelGlyph::for_host_level("volume", icons::SPEAKER_X),
                _ => None,
            };
            let row = Rect::from_min_size(pos2(1356.48, 224.51),
                vec2(width, if ticks.is_some() { 76.0 * s } else { 64.0 * s }));
            for (fraction, focused) in [(0.0_f32, false), (0.5, true), (1.0, true)] {
                let ctx = egui::Context::default();
                let mut travel = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    travel = paint_steam_sp_slider_row(
                        ui.painter(), row, glyph, ticks, "Level", "47%", fraction, focused, s, &palette,
                        QamSliderRail::Standard,
                    );
                });
                out.textures_delta.clear();
                let painted = out.shapes.iter().find_map(|draw| match &draw.shape {
                    egui::Shape::Rect(r) if r.fill == SpPalette::SLIDER_TRACK_UNFILLED => Some(r.rect),
                    _ => None,
                }).expect("native track always drawn");
                let thumb = out.shapes.iter().find_map(|draw| match &draw.shape {
                    egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG && c.radius > 8.0 => Some(c),
                    _ => None,
                }).expect("existing white thumb");
                assert_eq!(painted, travel, "click math uses the exact painted travel");
                let mapped = (thumb.center.x - travel.left()) / travel.width();
                assert!((mapped - fraction).abs() < 0.001);
                assert!((thumb.center.y - travel.center().y).abs() < 0.001);
                if is_wide {
                    assert!((43.8..=46.0).contains(&(thumb.radius * 2.0)));
                    assert!((10.8..=11.5).contains(&travel.height()));
                } else {
                    assert!((thumb.radius * 2.0 - 24.0 * s).abs() < 0.001);
                    assert!((travel.height() - 6.0 * s).abs() < 0.001);
                }
                assert!(row.expand(0.01).contains_rect(Rect::from_center_size(thumb.center, vec2(thumb.radius * 2.0, thumb.radius * 2.0))));
                if test == 2 && width >= 180.0 * s {
                    for (i, label) in labels.iter().enumerate() {
                        let text = out.shapes.iter().find_map(|draw| match &draw.shape {
                            egui::Shape::Text(t) if t.galley.text() == *label => Some(t),
                            _ => None,
                        }).expect("all five existing labels are drawn");
                        let ink = Rect::from_min_size(text.pos, text.galley.size());
                        assert!(row.expand(0.01).contains_rect(ink));
                        assert!((ink.center().x - (travel.left() + travel.width() * i as f32 * 0.25)).abs() < 0.01);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
fn w30_qam_slider_shapes(
    rect: Rect,
    glyph: Option<QamLevelGlyph<'_>>,
    labels: Option<&[&str]>,
    fraction: f32,
    rail: QamSliderRail,
    high_contrast: bool,
) -> (Rect, egui::FullOutput) {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
    let mut travel = Rect::NOTHING;
    let mut out = ctx.run_ui(egui::RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))),
        ..Default::default()
    }, |ui| {
        travel = paint_steam_sp_slider_row(
            ui.painter(), rect, glyph, labels, "Actual level", &format!("{:.0}%", fraction * 100.0),
            fraction, high_contrast, 1.495, &SteamSkinPalette::steam_deck_dark(), rail,
        );
    });
    out.textures_delta.clear();
    (travel, out)
}

#[test]
fn w30_qam_device_rail_paints_outer_endcaps_without_lying_about_the_thumb() {
    use super::steam_skin::SpPalette;
    use egui::Shape;

    let row = Rect::from_min_size(pos2(1356.48, 232.0), vec2(557.04, 64.0 * 1.495));
    for (key, fraction, expected_x) in [
        ("volume", 0.0_f32, 1461.4),
        ("brightness", 0.47, 1654.7),
        ("volume", 1.0, 1872.7),
    ] {
        for contrast in [false, true] {
            let (travel, out) = w30_qam_slider_shapes(
                row, QamLevelGlyph::for_host_level(key, icons::SPEAKER_X), None, fraction,
                QamSliderRail::KnownHostLevel, contrast,
            );
            let mut tracks = out.shapes.iter().filter_map(|d| match &d.shape {
                Shape::Rect(r) if r.fill == SpPalette::SLIDER_TRACK_UNFILLED => Some(r.rect),
                _ => None,
            });
            let ink = tracks.next().expect("unfilled outer rail");
            assert!(tracks.next().is_none(), "never double-paint the translucent rail");
            assert!((ink.left() - 1439.0).abs() < 0.6 && (ink.right() - 1895.0).abs() < 0.6, "{ink:?}");
            assert_eq!(ink.y_range(), travel.y_range());
            let thumb = out.shapes.iter().find_map(|d| match &d.shape {
                Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(c),
                _ => None,
            }).expect("white thumb");
            assert!((travel.left() - ink.left() - thumb.radius).abs() < 0.01);
            assert!((ink.right() - travel.right() - thumb.radius).abs() < 0.01);
            assert!((thumb.center.x - expected_x).abs() < 0.8, "{thumb:?}");
            assert!(((thumb.center.x - travel.left()) / travel.width() - fraction).abs() < 0.001);
            let blue = out.shapes.iter().find_map(|d| match &d.shape {
                Shape::Rect(r) if r.fill == SpPalette::BLUE_8 => Some(r.rect),
                _ => None,
            });
            match (fraction, blue) {
                (0.0, None) => {}
                (1.0, Some(r)) => assert_eq!(r, ink),
                (v, Some(r)) if v > 0.0 && v < 1.0 => {
                    assert_eq!(r.left(), ink.left());
                    assert!((r.right() - thumb.center.x).abs() < 0.01);
                }
                _ => panic!("incorrect active fill at {fraction}"),
            }
            assert!(out.shapes.iter().any(|d| matches!(&d.shape, Shape::Text(t)
                if t.galley.text() == format!("{:.0}%", fraction * 100.0))));
            if contrast {
                assert!(out.shapes.iter().any(|d| matches!(&d.shape, Shape::Circle(c)
                    if c.stroke.color == SpPalette::FOCUS_INK && c.center == thumb.center)));
            }
        }
    }

    let compact = Rect::from_min_size(row.min, vec2(300.0 * 1.495, row.height()));
    for (view, rail) in [(row, QamSliderRail::Standard), (compact, QamSliderRail::KnownHostLevel)] {
        let (travel, out) = w30_qam_slider_shapes(
            view, QamLevelGlyph::for_host_level("volume", icons::SPEAKER_X), None, 0.47,
            rail, false,
        );
        assert!(out.shapes.iter().any(|d| matches!(&d.shape, Shape::Rect(r)
            if r.fill == SpPalette::SLIDER_TRACK_UNFILLED && r.rect == travel)));
    }
}

#[test]
fn w30_qam_wide_overlay_keeps_the_five_real_labels_at_thumb_centers() {
    use super::steam_skin::SpPalette;
    use egui::Shape;

    let names = ["Off", "1", "2", "3", "4"];
    for (width, wide) in [(557.04, true), (300.0 * 1.495, false)] {
        let row = Rect::from_min_size(pos2(1356.48, 344.0), vec2(width, 76.0 * 1.495));
        for (i, selected) in names.iter().enumerate() {
            let fraction = i as f32 * 0.25;
            let (travel, out) = w30_qam_slider_shapes(
                row, None, Some(&names), fraction, QamSliderRail::Overlay, false,
            );
            let ink = out.shapes.iter().find_map(|d| match &d.shape {
                Shape::Rect(r) if r.fill == SpPalette::SLIDER_TRACK_UNFILLED => Some(r.rect),
                _ => None,
            }).unwrap();
            let thumb = out.shapes.iter().find_map(|d| match &d.shape {
                Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(c.center),
                _ => None,
            }).unwrap();
            if wide {
                assert!((ink.left() - 1382.5).abs() < 0.6 && (ink.right() - 1895.0).abs() < 0.6);
                assert!(travel.left() > ink.left() && travel.right() < ink.right());
            } else {
                assert_eq!(ink, travel);
            }
            let marks = out.shapes.iter().filter(|d| matches!(&d.shape, Shape::LineSegment { points, .. }
                if (points[0].x - points[1].x).abs() < 0.001
                    && points[0].y > travel.bottom() && points[1].y > points[0].y)).count();
            assert_eq!(marks, if wide { 0 } else { 5 });
            for (j, name) in names.iter().enumerate() {
                let g = out.shapes.iter().find_map(|d| match &d.shape {
                    Shape::Text(t) if t.galley.text() == *name => Some(t),
                    _ => None,
                }).unwrap();
                let bounds = Rect::from_min_size(g.pos, g.galley.size());
                let x = travel.left() + j as f32 * 0.25 * travel.width();
                assert!((bounds.center().x - x).abs() < 0.02);
                assert!(row.expand(0.01).contains_rect(bounds), "unclipped profile label {name}: {bounds:?}");
                if name == selected {
                    assert!((thumb.x - x).abs() < 0.02);
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn w30_qam_slider_input_frame(
    ctx: &egui::Context,
    focus: &mut Focus,
    key: &str,
    events: Vec<egui::Event>,
    clip_active: bool,
    writable: bool,
    minimum: u8,
    step: Step,
) -> (Option<usize>, f32) {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let theme = Theme::daylight();
    let s = 1.495;
    let bleed = s * steam_skin_panels::QAM_CONTENT_PAD_X;
    let mut result = (None, 0.0);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
        focus.begin(ui, None, false);
        let mut rows = DrawerRows {
            ui, theme: &theme, focus, clip: screen, span: Rangef::new(1356.48 + bleed, 1913.52 - bleed),
            y: 232.0, s, active: clip_active, place: Place::Page, open_style: is_steam_skin(ctx),
        };
        let change = if key == "perf-profile-overlay" {
            qa_notch_slider(&mut rows, step, key, icons::EYE, "Overlay level", "3",
                5, 3, Some(&["Off", "1", "2", "3", "4"]), None)
        } else {
            level(&mut rows, step, key, icons::SPEAKER_X, "Actual level", Some(52), minimum, writable)
                .map(usize::from)
        };
        result = (change, rows.y);
    });
    out.textures_delta.clear();
    result
}

#[test]
fn w120_mt39_qam_host_levels_do_not_share_focus_when_reusing_the_same_row() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), super::steam_skin_switch::ActiveSkin::SteamGameMode));
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 520.0));
    let mut focus = Focus::default();
    let theme = Theme::daylight();
    let mut frame = |time, key: &str, target: &str, active, writable, step| {
        let mut change = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() }, |ui| {
            focus.current = Some(qa_id(target));
            focus.begin(ui, None, false);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen, span: Rangef::new(120.0, 450.0),
                y: 150.0, s: 1.0, active, place: Place::Page, open_style: true,
            };
            change = level(&mut rows, step, key, icons::SPEAKER_X, "level", Some(50), 0, writable);
        });
        out.textures_delta.clear();
        let thumb = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG && c.center.x > 200.0 => Some((c.center, c.radius)),
            _ => None,
        }).expect("actual host-level slider painted");
        (thumb, change)
    };
    let none = Step { item: None, delta: 0 };
    let (base, _) = frame(1.00, "brightness", "no-focus", true, true, none);
    let (bright, _) = frame(1.01, "brightness", "brightness", true, true, none);
    assert_eq!(base.0, bright.0);
    assert!((bright.1 / base.1 - 1.4).abs() < 0.001);
    let (half, _) = frame(1.11, "brightness", "brightness", true, true, none);
    assert!(base.1 < half.1 && half.1 < bright.1);
    let (volume, stepped) = frame(1.12, "volume", "volume", true, true,
        Step { item: Some(qa_id("volume")), delta: 1 });
    assert_eq!(volume, bright, "the new stable row ID starts even at identical coordinates");
    assert_eq!(stepped, Some(55), "paint must not consume the original pad step");
    assert_eq!(frame(1.33, "volume", "volume", true, true, none).0, base);
    assert_eq!(frame(1.34, "brightness", "brightness", false, true, none).0, base);
    assert_eq!(frame(1.35, "volume", "volume", true, false, none).0, base);
}

#[test]
fn w30_qam_tap_drag_and_controller_follow_center_travel_not_ink_bounds() {
    use super::steam_skin_switch::ActiveSkin;
    use egui::{Event, Modifiers, PointerButton};

    let set = |skin| {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        ctx
    };
    let btn = |x, pressed| Event::PointerButton {
        pos: pos2(x, 269.0), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
    };
    let no_step = Step { item: None, delta: 0 };
    for (key, minimum) in [("volume", 0_u8), ("brightness", 5)] {
        let ctx = set(ActiveSkin::SteamGameMode);
        let mut focus = Focus::default();
        let mut run = |events, active, writable, step| {
            w30_qam_slider_input_frame(&ctx, &mut focus, key, events, active, writable, minimum, step)
        };
        assert_eq!(run(vec![], true, true, no_step).0, None);
        let left = run(vec![Event::PointerMoved(pos2(1440.0, 269.0)), btn(1440.0, true)], true, true, no_step);
        assert_eq!(left.0, Some(usize::from(minimum)));
        assert!((left.1 - (232.0 + 64.0 * 1.495)).abs() < 0.01, "following controls must not move");
        assert_eq!(run(vec![Event::PointerMoved(pos2(1564.2, 269.0))], true, true, no_step).0, Some(25));
        assert_eq!(run(vec![Event::PointerMoved(pos2(1894.0, 269.0))], true, true, no_step).0, Some(100));
        assert_eq!(run(vec![], false, true, no_step).0, None, "inactive row is not actionable");
        assert_eq!(run(vec![], true, false, no_step).0, None, "read-only level is not actionable");
        let _ = run(vec![btn(1894.0, false), Event::PointerGone], true, true, no_step);
        assert_eq!(run(vec![], true, true, Step { item: Some(qa_id(key)), delta: 1 }).0, Some(57));
    }

    let overlay = set(ActiveSkin::SteamGameMode);
    let mut focus = Focus::default();
    let key = "perf-profile-overlay";
    let _ = w30_qam_slider_input_frame(&overlay, &mut focus, key, vec![], true, true, 0, no_step);
    let tap = vec![Event::PointerMoved(pos2(1462.5, 269.0)), btn(1462.5, true)];
    let (changed, y) = w30_qam_slider_input_frame(&overlay, &mut focus, key, tap, true, true, 0, no_step);
    assert_eq!(changed, Some(0), "left half interval still selects the real Off notch");
    assert!((y - (232.0 + 76.0 * 1.495)).abs() < 0.01, "following controls must not move");

    let (dragged, _) = w30_qam_slider_input_frame(
        &overlay, &mut focus, key, vec![Event::PointerMoved(pos2(1870.0, 269.0))],
        true, true, 0, no_step,
    );
    assert_eq!(dragged, Some(4), "a press owned by the overlay can drag right");
    let _ = w30_qam_slider_input_frame(
        &overlay, &mut focus, key, vec![btn(1870.0, false)], true, true, 0, no_step,
    );

    let outside = Event::PointerButton {
        pos: pos2(1462.5, 220.0), button: PointerButton::Primary,
        pressed: true, modifiers: Modifiers::NONE,
    };
    let (pressed_outside, _) = w30_qam_slider_input_frame(
        &overlay, &mut focus, key, vec![Event::PointerMoved(pos2(1462.5, 220.0)), outside],
        true, true, 0, no_step,
    );
    assert_eq!(pressed_outside, None);
    let (entered_held, _) = w30_qam_slider_input_frame(
        &overlay, &mut focus, key, vec![Event::PointerMoved(pos2(1462.5, 269.0))],
        true, true, 0, no_step,
    );
    assert_eq!(entered_held, None, "the overlay cannot acquire an outside press");
    let (released_inside, _) = w30_qam_slider_input_frame(
        &overlay, &mut focus, key, vec![btn(1462.5, false)], true, true, 0, no_step,
    );
    assert_eq!(released_inside, None, "releasing inside does not retarget the gesture");

    let (controller, _) = w30_qam_slider_input_frame(
        &overlay, &mut focus, key, vec![], true, true, 0,
        Step { item: Some(qa_id(key)), delta: -1 },
    );
    assert_eq!(controller, Some(2), "controller stepping is independent of the pointer");

    let old_skin = set(ActiveSkin::AuroraDefault);
    let mut focus = Focus::default();
    let _ = w30_qam_slider_input_frame(&old_skin, &mut focus, "volume", vec![], true, true, 0, no_step);
    let tap = vec![Event::PointerMoved(pos2(1521.0, 269.0)), btn(1521.0, true)];
    let (changed, y) = w30_qam_slider_input_frame(&old_skin, &mut focus, "volume", tap, true, true, 0, no_step);
    assert_eq!(changed, Some(25), "AuroraDefault keeps its previous width and percent mapping");
    assert!((y - (232.0 + 88.0 * 1.495)).abs() < 0.01);
}

fn qam_body_viewport(
    content_pane: Rect,
    pane_bottom: f32,
    banner_top: f32,
    banner_height: f32,
    scale: f32,
    steam_skin: bool,
) -> (Rect, bool) {
    let pinned = banner_height > 0.0 && pane_bottom - banner_top - banner_height >= 140.0 * scale;
    // The panel already excludes global chrome; the Steam inset is for the
    // last control and its focus ink, not a second global footer.
    let body_top = banner_top + if pinned { banner_height } else { 0.0 };
    let body_bottom = qam_viewport_bottom(steam_skin, pane_bottom, banner_top, body_top, scale);
    let viewport = Rect::from_min_max(
        pos2(content_pane.left(), body_top),
        pos2(content_pane.right(), body_bottom),
    );
    (viewport, pinned)
}

fn steam_body_viewport(mut body: Rect, layout: rail::QamLayout, launcher_performance: bool) -> Rect {
    // ROOT already removed the footer from the launcher pane. Performance
    // keeps its safe clearance in the scroll tail and focus reveal margin.
    body.max.y = if launcher_performance {
        layout.content_pane.bottom()
    } else {
        body.bottom().min(layout.viewport.bottom())
    }.max(body.top());
    body
}

fn qam_viewport_bottom(steam: bool, bottom: f32, banner: f32, body: f32, s: f32) -> f32 {
    if steam { (bottom - 12.0 * s).max(body) } else { bottom - default_qam_footer(bottom - banner, s) }
}

fn default_qam_footer(avail_h: f32, s: f32) -> f32 {
    (16.0 * s).min((avail_h * 0.1).max(0.0))
}

fn section_caption(rows: &mut DrawerRows<'_>, steam_skin: bool, palette: &SteamSkinPalette, title: &str) {
    if !steam_skin {
        rows.caption(title);
    } else {
        let rect = rows.next_rect(26.0);
        steam_skin_panels::paint_qam_section_header(rows.ui.painter(), rect, title, rows.s, palette);
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn legacy_device_rows(rows: &mut DrawerRows<'_>, bp: &mut BigPicture, f: &Frame<'_>, step: Step) {
    let sys = &bp.sys_status;
    let has_device = sys.can_set_volume || sys.volume_percent.is_some() || sys.brightness_percent.is_some() || sys.battery_percent.is_some();
    if has_device {
        rows.caption(t!("System"));
    }
    if sys.can_set_volume || sys.volume_percent.is_some() {
        let icon = if sys.volume_muted { icons::SPEAKER_X } else { icons::SPEAKER_HIGH };
        if let Some(pct) = level(rows, step, "volume", icon, t!("Volume"), sys.volume_percent, 0, sys.can_set_volume) {
            play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
            bp.system.set_volume(pct, Some(rows.ui.ctx().clone()));
            rows.ui.ctx().request_repaint();
        }
        let (icon, label) =
            if sys.volume_muted { (icons::SPEAKER_X, t!("Unmute")) } else { (icons::SPEAKER_HIGH, t!("Mute")) };
        if sys.can_set_volume && rows.button(qa_id("mute"), icon, label, "", false) {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            bp.system.toggle_mute(Some(rows.ui.ctx().clone()));
            rows.ui.ctx().request_repaint();
        }
    }
    if let Some(brightness) = sys.brightness_percent
        && let Some(pct) =
            level(rows, step, "brightness", icons::SPARKLE, t!("Brightness"), Some(brightness), 5, sys.can_set_brightness)
    {
        play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
        bp.system.set_brightness(pct, Some(rows.ui.ctx().clone()));
        rows.ui.ctx().request_repaint();
    }
    if let Some(battery) = sys.battery_percent {
        let text = if sys.battery_charging {
            t!("Battery {n}% · Charging", n = battery)
        } else {
            t!("Battery {n}%", n = battery)
        };
        rows.note(&text);
    }
    if has_device {
        rows.separator();
    }
}

fn render_do_not_disturb(
    rows: &mut DrawerRows<'_>,
    palette: &SteamSkinPalette,
    shared: &crate::builtin::settings::SharedFlags,
) -> bool {
    if is_steam_skin(rows.ui.ctx()) {
        let before = shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb;
        let changed = super::steam_ui::qam::render_do_not_disturb(rows, shared);
        let after = shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb;
        if !changed && before == after {
            offer_qam_reader(rows, qa_id("quick-dnd"), &reader_switch(t!("Do Not Disturb"), before));
        }
        return changed;
    }

    // Preserve the AuroraDefault renderer, control ID and shared preference.
    let flags = *shared.lock().unwrap_or_else(|e| e.into_inner());
    if toggle_row(
        rows,
        false,
        palette,
        qa_id("quick-dnd"),
        icons::BELL,
        t!("Do Not Disturb"),
        flags.do_not_disturb,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb = !flags.do_not_disturb;
        return true;
    }
    false
}

/// Strict SSH-safety gate for Steam Quick Settings radio switches:
/// never disables Wi-Fi (via Airplane mode ON or Wi-Fi OFF) while SSH is active.
fn steam_radio_toggle_allowed(disables_wifi: bool, ssh_active: bool) -> bool {
    !(disables_wifi && ssh_active)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn observed_mic_mute(source: Option<&str>, muted: Option<bool>) -> Option<(&str, bool)> {
    source.filter(|name| !name.is_empty()).zip(muted)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QamRadioKind { Wifi, Bluetooth }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const QAM_RADIO_WAIT: Duration = Duration::from_secs(10);
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const QAM_RADIO_NOTICE: Duration = Duration::from_secs(5);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QamRadioFeedback {
    Pending { kind: QamRadioKind, id: u64, target: bool, until: Instant },
    Rejected { kind: QamRadioKind, reason: super::system::RadioError, until: Instant },
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct QamRadioUi {
    // Same drawer across tab visits, but never over a different account,
    // login, or suspend generation. Dismissing the drawer clears the witness.
    scope: Option<(u64, u64, u64)>,
    feedback: Option<QamRadioFeedback>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl QamRadioUi {
    fn set_scope(&mut self, scope: (u64, u64, u64)) {
        if self.scope != Some(scope) {
            self.scope = Some(scope);
            self.feedback = None;
        }
    }

    fn submitted(&mut self, kind: QamRadioKind, target: bool, result: Result<u64, super::system::RadioError>, now: Instant) {
        self.feedback = Some(match result {
            Ok(id) => QamRadioFeedback::Pending { kind, id, target, until: now + QAM_RADIO_WAIT },
            Err(reason) => QamRadioFeedback::Rejected { kind, reason, until: now + QAM_RADIO_NOTICE },
        });
    }

    fn pending(&self) -> Option<QamRadioKind> {
        match self.feedback {
            Some(QamRadioFeedback::Pending { kind, .. }) => Some(kind),
            _ => None,
        }
    }

    fn observe(
        &mut self,
        now: Instant,
        receipt: impl FnOnce(u64) -> Option<Result<Option<bool>, super::system::RadioError>>,
    ) {
        use super::system::RadioError;
        match self.feedback {
            Some(QamRadioFeedback::Pending { kind, id, target, until }) => {
                if now >= until {
                    // Do not renew or resurrect an obsolete notice on tab return.
                    let retire = until + QAM_RADIO_NOTICE;
                    self.feedback = (now < retire)
                        .then_some(QamRadioFeedback::Rejected { kind, reason: RadioError::Unconfirmed, until: retire });
                    return;
                }
                let reason = match receipt(id) {
                    None | Some(Ok(None)) => return,
                    Some(Ok(Some(observed))) if observed == target => {
                        self.feedback = None;
                        return;
                    }
                    Some(Ok(Some(_))) => RadioError::Unconfirmed,
                    Some(Err(reason)) => reason,
                };
                self.feedback = Some(QamRadioFeedback::Rejected { kind, reason, until: now + QAM_RADIO_NOTICE });
            }
            Some(QamRadioFeedback::Rejected { until, .. }) if now >= until => self.feedback = None,
            _ => {}
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn paint_notice(&self, rows: &mut DrawerRows<'_>, now: Instant) {
        use super::system::RadioError;
        match self.feedback {
            Some(QamRadioFeedback::Rejected { kind, reason, until }) if now < until => {
                let name = match kind { QamRadioKind::Wifi => t!("Wi-Fi"), QamRadioKind::Bluetooth => t!("Bluetooth") };
                let reason = match reason {
                    RadioError::SshSessionActive => t!("Wi-Fi changes blocked while SSH is active"),
                    RadioError::Unavailable => t!("Unavailable"),
                    _ => t!("Wireless change not confirmed."),
                };
                rows.note(&format!("{name} / {reason}"));
                rows.ui.ctx().request_repaint_after(until.saturating_duration_since(now));
            }
            Some(QamRadioFeedback::Pending { until, .. }) if now < until =>
                rows.ui.ctx().request_repaint_after(until.saturating_duration_since(now)),
            _ => {}
        }
    }
}

#[cfg(test)]
#[test]
fn w52_qam_radio_feedback_waits_for_exact_receipt_and_keeps_rejection_separate() {
    use super::system::RadioError;
    let mut ui = QamRadioUi::default();
    let now = Instant::now();
    ui.set_scope((12, 34, 56));
    ui.submitted(QamRadioKind::Bluetooth, true, Ok(4), now);
    ui.observe(now, |id| {
        assert_eq!(id, 4);
        None // stale snapshot, no other radio's readback may complete it
    });
    assert_eq!(ui.pending(), Some(QamRadioKind::Bluetooth));
    ui.set_scope((12, 34, 56)); // tab return, same owning generation
    ui.observe(now, |id| {
        assert_eq!(id, 4);
        Some(Err(RadioError::Unavailable))
    });
    assert_eq!(ui.pending(), None);
    assert!(matches!(ui.feedback, Some(QamRadioFeedback::Rejected { kind: QamRadioKind::Bluetooth, reason: RadioError::Unavailable, .. })));
    ui.submitted(QamRadioKind::Wifi, false, Ok(5), now);
    ui.observe(now, |id| {
        assert_eq!(id, 5);
        Some(Ok(Some(false)))
    });
    assert!(ui.feedback.is_none());
}

#[cfg(test)]
#[test]
fn w52_qam_radio_feedback_expires_without_replaying_and_drops_old_scope() {
    use super::system::RadioError;
    let mut ui = QamRadioUi::default();
    let now = Instant::now();
    ui.set_scope((1, 2, 3));
    ui.submitted(QamRadioKind::Wifi, true, Ok(6), now);
    ui.observe(now + QAM_RADIO_WAIT, |_| panic!("expired request cannot accept a late receipt"));
    assert!(matches!(ui.feedback, Some(QamRadioFeedback::Rejected { reason: RadioError::Unconfirmed, .. })));
    ui.set_scope((1, 2, 4)); // resume changed
    ui.observe(now, |_| panic!("retired scope cannot accept a receipt"));
    assert!(ui.feedback.is_none());
    ui.submitted(QamRadioKind::Wifi, true, Ok(7), now);
    ui.observe(now + QAM_RADIO_WAIT + QAM_RADIO_NOTICE, |_| panic!("must not replay an old notice"));
    assert!(ui.feedback.is_none());
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn qam_wifi_radio_readback(
    snapshot: &super::system::SystemStatus,
    demo: bool,
) -> quick_settings::WifiRadioView {
    use super::system::RadioState;
    let c = &snapshot.controls;
    let known = |state| match state {
        RadioState::On => Some(true),
        RadioState::Off => Some(false),
        RadioState::Unknown | RadioState::Unavailable => None,
    };
    quick_settings::WifiRadioView::from_readback(
        known(c.radios.wifi), known(c.radios.airplane_mode),
        demo || c.unavailable || c.loading, c.pending_radio || c.wifi_busy,
        c.radios.ssh_active,
    )
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn m6_qam_wifi_readback_uses_snapshot_without_owning_a_stale_intent() {
    use super::system::RadioState::{Off, On, Unavailable, Unknown};
    let mut snapshot = super::system::SystemStatus::default();
    assert_eq!(qam_wifi_radio_readback(&snapshot, false).target(), None);
    snapshot.controls.radios.wifi = On;
    snapshot.controls.radios.airplane_mode = Off;
    let drawn = qam_wifi_radio_readback(&snapshot, false);
    assert!(drawn.enabled());
    assert_eq!(drawn.target(), Some(false));
    assert_eq!(drawn.target(), snapshot.controls.wifi_toggle_target());
    assert_eq!(qam_wifi_radio_readback(&snapshot, true).target(), None);

    // Render-time authorization cannot be used if the live snapshot changes.
    snapshot.controls.pending_radio = true;
    let pending = qam_wifi_radio_readback(&snapshot, false);
    assert!(pending.enabled());
    assert_eq!(pending.target(), None);
    assert_eq!(snapshot.controls.wifi_toggle_target(), None);
    snapshot.controls.pending_radio = false;
    snapshot.controls.wifi_busy = true;
    assert_eq!(qam_wifi_radio_readback(&snapshot, false).target(), None);
    snapshot.controls.wifi_busy = false;
    snapshot.controls.loading = true;
    assert_eq!(qam_wifi_radio_readback(&snapshot, false).target(), None);
    snapshot.controls.loading = false;
    snapshot.controls.unavailable = true;
    assert_eq!(qam_wifi_radio_readback(&snapshot, false).target(), None);
    snapshot.controls.unavailable = false;
    snapshot.controls.radios.ssh_active = true;
    assert_eq!(qam_wifi_radio_readback(&snapshot, false).target(), None);
    assert_eq!(snapshot.controls.wifi_toggle_target(), None);
    snapshot.controls.radios.wifi = Off;
    let off = qam_wifi_radio_readback(&snapshot, false);
    assert!(!off.enabled());
    assert_eq!(off.target(), Some(true));
    assert_ne!(off.target(), drawn.target());
    assert_eq!(off.target(), snapshot.controls.wifi_toggle_target());

    snapshot.controls.radios.airplane_mode = On;
    assert_eq!(qam_wifi_radio_readback(&snapshot, false).target(), None);
    snapshot.controls.radios.airplane_mode = Unknown;
    assert_eq!(qam_wifi_radio_readback(&snapshot, false).target(), None);
    snapshot.controls.radios.airplane_mode = Off;
    for radio in [Unknown, Unavailable] {
        snapshot.controls.radios.wifi = radio;
        let view = qam_wifi_radio_readback(&snapshot, false);
        assert!(!view.enabled());
        assert_eq!(view.target(), None);
        assert_eq!(snapshot.controls.wifi_toggle_target(), None);
    }
}

/// Microphone gain is the provider value, not the mute state or a previous
/// device's cached percentage. Muted gain remains visible and editable;
/// missing gain must not look like zero or a late successful write.
#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn resolve_microphone_pct(
    cached: &mut Option<u8>,
    live_pct: Option<u8>,
    _can_set_mic: bool,
) -> Option<u8> {
    *cached = live_pct.map(|v| v.min(100));
    *cached
}

// Cabined to the native route; ordinary app and microphone mixer requests
// keep their own receipts. Physical endpoint identity is part of the key.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QamOutputKey {
    pub(super) id: u64,
    pub(super) invocation: u64,
    pub(super) route: u64,
    pub(super) from: super::system::Output,
    pub(super) to: super::system::Output,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QamOutputOutcome {
    Pending,
    Confirmed,
    Stale,
    Unconfirmed,
}

// The badge is an ephemeral UI number. A transport name, serial, port string
// or list index must never become the label or the command's routing key.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn qam_friendly_output_label(raw: &str, fallback: &str) -> String {
    let label: String = raw.chars().filter(|c| {
        !c.is_control() && !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }).take(96).collect();
    let label = label.trim();
    let lower = label.to_ascii_lowercase();
    let raw_identifier = lower.starts_with("alsa_") || lower.starts_with("bluez_")
        || lower.starts_with("wire:") || lower.starts_with("analog-output-")
        || lower.starts_with("iec958-") || lower.contains("serial:")
        || lower.contains("serial number") || lower.contains("s/n:")
        || lower.contains('\\') || lower.contains("://")
        || lower.split_whitespace().any(|part| part.len() > 1 && part.contains('/'))
        || lower.as_bytes().windows(17).any(|w| {
            matches!(w[2], b':' | b'-' | b'_' | b' ')
                && w.iter().enumerate().all(|(i, c)| {
                    if i % 3 == 2 { *c == w[2] } else { c.is_ascii_hexdigit() }
                })
        })
        || lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| {
            part.len() >= 12 && part.bytes().all(|c| c.is_ascii_hexdigit())
        });
    if label.is_empty() || raw_identifier { fallback.to_owned() } else { label.to_owned() }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct QamOutputFace<T> {
    output: T,
    name: String,
    ordinal: usize,
    shares_name: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct QamOutputFaces<T> {
    entries: Vec<QamOutputFace<T>>,
    next: usize,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl<T> Default for QamOutputFaces<T> {
    fn default() -> Self { Self { entries: Vec::new(), next: 0 } }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl<T: Clone + Eq> QamOutputFaces<T> {
    fn update(
        &mut self, outputs: &[T], same_key: impl Fn(&T, &T) -> bool, label: impl Fn(&T) -> String,
    ) -> bool {
        if self.entries.len() == outputs.len()
            && self.entries.iter().zip(outputs).all(|(old, new)| &old.output == new)
        {
            return true;
        }
        let mut next = self.next;
        let mut entries: Vec<QamOutputFace<T>> = Vec::with_capacity(outputs.len());
        let mut counts = std::collections::BTreeMap::new();
        let name_key = |name: &str| name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        for output in outputs {
            if entries.iter().any(|item| same_key(&item.output, output)) {
                // The provider has not established which uniquely keyed row this is.
                self.entries.clear();
                return false;
            }
            let ordinal = if let Some(old) = self.entries.iter().find(|item| same_key(&item.output, output)) {
                old.ordinal
            } else if let Some(n) = next.checked_add(1) {
                next = n;
                n
            } else {
                self.entries.clear();
                return false;
            };
            let name = label(output);
            *counts.entry(name_key(&name)).or_insert(0_usize) += 1;
            entries.push(QamOutputFace { output: output.clone(), name, ordinal, shares_name: false });
        }
        for entry in &mut entries {
            entry.shares_name = counts[&name_key(&entry.name)] > 1;
        }
        self.entries = entries;
        self.next = next;
        true
    }

    fn find(&self, output: &T) -> Option<&QamOutputFace<T>> {
        self.entries.iter().find(|entry| &entry.output == output)
    }

    fn max_ordinal(&self) -> Option<usize> {
        (self.entries.len() > 1).then(|| self.entries.iter().map(|item| item.ordinal).max()).flatten()
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Default)]
struct QamOutputUi {
    preview: Option<super::system::Output>,
    painted: Option<(quick_settings::QuickSettingsDragScope, u64, Rect, u64)>,
    receipt: Option<QamOutputKey>,
    label_scope: Option<quick_settings::QuickSettingsDragScope>,
    label_witness: Option<(u64, u64, bool)>,
    faces: QamOutputFaces<super::system::Output>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl QamOutputUi {

    fn sync_output_labels(
        &mut self,
        scope: Option<quick_settings::QuickSettingsDragScope>,
        witness: (u64, u64, bool),
        outputs: &[super::system::Output],
    ) -> bool {
        // Scale/row geometry still invalidate confirmation in observe(), but
        // do not renumber devices while this drawer visit remains the same.
        let scope = scope.map(|s| quick_settings::QuickSettingsDragScope {
            pixels_per_point: 0, bounds: Rect::NOTHING, ..s
        });
        let previous = self.label_witness.replace(witness);
        if self.label_scope != scope || previous != Some(witness) {
            self.cancel_preview();
            if self.label_scope != scope
                || previous.is_some_and(|old| old.0 == witness.0)
            {
                // A hidden provider-identity change can retain the legacy key.
                self.faces = QamOutputFaces::default();
            }
            self.label_scope = scope;
        }
        if scope.is_none() {
            self.faces = QamOutputFaces::default();
            return false;
        }
        self.faces.update(outputs, |a, b| a.target == b.target, |output| {
            qam_friendly_output_label(&output.label, t!("Audio Output"))
        })
    }

    fn cancel_preview(&mut self) -> bool {
        self.painted = None;
        self.preview.take().is_some()
    }

    fn observe(
        &mut self, view: Option<(quick_settings::QuickSettingsDragScope, u64, Rect, u64)>,
    ) -> bool {
        let previous = std::mem::replace(&mut self.painted, view);
        let stable = previous.zip(view).is_some_and(|((old_scope, old_route, old_rect, old_frame),
            (scope, route, rect, frame))| {
                old_scope == scope && old_route == route && old_rect == rect
                    && old_frame.checked_add(1) == Some(frame)
            });
        if !stable { self.preview = None; }
        stable
    }

    fn choose(
        &mut self, current: &super::system::Output,
        outputs: &[super::system::Output], delta: i32, confirm: bool,
    ) -> Option<super::system::Output> {
        // The cycle is merely a review. Never commit an index or a stale copy.
        let selected = self.preview.as_ref().unwrap_or(current);
        let Some(index) = outputs.iter().position(|output| output == selected) else {
            self.cancel_preview();
            return None;
        };
        if confirm && delta == 0 && let Some(candidate) = self.preview.take() {
            return (current.target != candidate.target).then_some(candidate);
        }
        if outputs.len() > 1 && (delta != 0 || confirm) {
            let index = if delta < 0 { (index + outputs.len() - 1) % outputs.len() }
                else { (index + 1) % outputs.len() };
            let choice = &outputs[index];
            self.preview = (choice.target != current.target).then(|| choice.clone());
        }
        None
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w28_qam_output_requires_pair_of_visible_frames_separate_confirm_and_b_cancels() {
    use super::system::{Output, Target};
    let make = |index, name: &str| Output {
        target: Target::Pulse { name: name.into(), index },
        label: name.into(),
    };
    let old = make(1, "old");
    let new = make(2, "new");
    let inventory = [old.clone(), new.clone()];
    let scope = quick_settings::QuickSettingsDragScope {
        account: 1, login: 2, launch_epoch: 3, game: Some(4), launch_revision: 5,
        drawer: 6, visit: 7, page_visit: 8, configure: Some(9),
        viewport: egui::Context::default().viewport_id(), pixels_per_point: 1.42_f32.to_bits(),
        bounds: Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)),
    };
    let rect = Rect::from_min_size(pos2(30.0, 40.0), egui::vec2(330.0, 62.0));
    let mut qam = QamOutputUi::default();
    let view = |generation, frame| Some((scope, generation, rect, frame));
    assert!(!qam.observe(view(1, 1)));
    assert!(qam.observe(view(1, 2)));
    assert_eq!(qam.choose(&old, &inventory, 1, true), None, "direction only previews");
    assert!(qam.cancel_preview(), "first B dismisses the review");
    assert!(!qam.cancel_preview());
    assert!(!qam.observe(view(1, 3)), "same-batch confirmation cannot resurrect cancelled review");
    assert!(qam.observe(view(1, 4)));
    assert_eq!(qam.choose(&old, &inventory, 1, false), None);
    assert!(!qam.observe(view(2, 5)), "new endpoint generation retires the review");
    assert!(qam.preview.is_none());
    assert!(qam.observe(view(2, 6)));
    assert_eq!(qam.choose(&old, &inventory, 0, true), None);
    assert!(qam.observe(view(2, 7)));
    assert_eq!(qam.choose(&old, &inventory, 0, true), Some(new));
    assert!(!qam.observe(None), "offscreen/covered row cannot retain proof");
}

#[test]
fn w52_qam_labels_use_exact_target_and_survive_reordering_without_reusing_old_numbers() {
    #[derive(Clone, PartialEq, Eq)]
    struct FakeOutput(&'static str, &'static str);
    let a = FakeOutput("sinkA/speaker", " Studio Monitor ");
    let b = FakeOutput("sinkA/jack", "studio   MONITOR");
    let c = FakeOutput("sinkB/hdmi", "STUDIO MONITOR");
    let d = FakeOutput("sinkA/reconnected-different-port", "Studio Monitor");
    let mut faces = QamOutputFaces::default();
    let key_eq = |x: &FakeOutput, y: &FakeOutput| x.0 == y.0;
    let label = |item: &FakeOutput| qam_friendly_output_label(item.1, "Audio Output");
    assert!(faces.update(&[a.clone(), b.clone(), c.clone()], key_eq, label));
    for (ordinal, item) in [(1, &a), (2, &b), (3, &c)] {
        let face = faces.find(item).unwrap();
        assert_eq!(face.ordinal, ordinal);
        assert!(face.shares_name);
        assert!(!face.name.contains(item.0));
    }
    assert!(faces.update(&[c.clone(), a.clone(), b.clone()], key_eq, label));
    assert_eq!(faces.find(&a).unwrap().ordinal, 1);
    assert_eq!(faces.find(&b).unwrap().ordinal, 2);
    assert_eq!(faces.find(&c).unwrap().ordinal, 3);
    assert!(faces.update(&[d.clone(), c.clone(), a.clone()], key_eq, label));
    assert!(faces.find(&b).is_none());
    assert_eq!(faces.find(&d).unwrap().ordinal, 4);
    assert_eq!(faces.max_ordinal(), Some(4));
    assert!(!faces.update(&[a.clone(), FakeOutput(a.0, "Alias for same key")], key_eq, label));
    assert!(faces.find(&a).is_none(), "ambiguous true key must not retain a presentation");
}

#[test]
fn w52_qam_route_badge_never_adds_a_raw_route_and_raw_label_uses_generic_fallback() {
    for raw in [
        "alsa_output.fake_audio.analog-stereo", "bluez_sink.12_34_56_78_9A_BC",
        "Audio 12:34:56:78:9A:BC", "mac 12-34-56-78-9a-bc", "Device 123456789ABC",
        "USB serial: ABC1234", r"Audio D:\audio\secret", "Audio /run/user/path",
        "wire:9:10:Fake", "https://example.invalid/my-endpoint", "",
    ] {
        assert_eq!(qam_friendly_output_label(raw, "Audio Output"), "Audio Output");
    }
    assert_eq!(qam_friendly_output_label("HDMI / DisplayPort", "Audio Output"), "HDMI / DisplayPort");
    assert_eq!(qam_friendly_output_label(" Studio Monitor ", "Audio Output"), "Studio Monitor");
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w52_qam_label_witness_retires_preview_even_when_legacy_output_labels_and_keys_match() {
    use super::system::{Output, Target};
    let port = |port: &str| Output {
        target: Target::PulsePort { name: "fake".into(), index: 3, port: port.into() },
        label: "Studio Monitor".into(),
    };
    let a = port("speaker");
    let b = port("jack");
    let inventory = [a.clone(), b.clone()];
    let rect = Rect::from_min_size(pos2(30.0, 40.0), vec2(330.0, 80.0));
    let scope = quick_settings::QuickSettingsDragScope {
        account: 1, login: 2, launch_epoch: 3, game: Some(4), launch_revision: 5,
        drawer: 6, visit: 7, page_visit: 8, configure: None,
        viewport: egui::ViewportId::ROOT, pixels_per_point: 1.42_f32.to_bits(), bounds: rect,
    };
    let mut qam = QamOutputUi::default();
    assert!(qam.sync_output_labels(Some(scope), (1, 2, true), &inventory));
    assert!(!qam.observe(Some((scope, 1, rect, 1))));
    assert!(qam.observe(Some((scope, 1, rect, 2))));
    assert_eq!(qam.choose(&a, &inventory, 1, false), None);
    assert_eq!(qam.faces.find(qam.preview.as_ref().unwrap()).unwrap().ordinal, 2);
    assert_eq!(qam.faces.find(&a).unwrap().ordinal, 1);

    assert!(qam.sync_output_labels(Some(scope), (1, 3, true), &inventory));
    assert!(qam.preview.is_none(), "serial/peer witness changed despite equal legacy labels");
    assert!(!qam.observe(Some((scope, 1, rect, 3))));
    assert!(qam.observe(Some((scope, 1, rect, 4))));
    assert_eq!(qam.choose(&a, &inventory, 1, false), None);
    assert_eq!(qam.choose(&a, &inventory, 0, true), Some(b), "confirm uses the original port key");
    assert!(qam.sync_output_labels(Some(scope), (1, 3, true), &inventory));
    assert_eq!(qam.choose(&a, &inventory, 1, false), None);
    assert!(qam.sync_output_labels(Some(scope), (1, 3, false), &inventory));
    assert!(qam.preview.is_none(), "loss of the existing read-only witness retires review");
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn qam_output_geometry(rows: &mut DrawerRows<'_>) -> (Rect, Option<Rect>) {
    let viewport = rows.clip.intersect(rows.ui.clip_rect());
    let nominal = paint::row_height(OUTPUT_CHOICE_HEIGHT, rows.s);
    let height = super::steam_ui::qam::rail::adaptive_activity_height(nominal, viewport.height());
    let row = rows.next_rect(height / rows.s);
    (row, super::steam_ui::qam::rail::complete_activity_row(row, viewport))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn qam_output_contact(
    rows: &mut DrawerRows<'_>, item: Id, rect: Rect, whole: Option<Rect>,
    focusable: bool, busy: bool,
) -> Option<Hit> {
    if whole.is_some() && focusable && !busy {
        return Some(qa_tile(rows, item, rect).0);
    }
    let hit = focusable.then(|| rows.focus.item(rows.ui, item, rect, Rect::NOTHING, rows.place));
    let focused = hit.as_ref().is_some_and(|hit| hit.focused);
    if let Some(visible) = whole {
        let palette = SteamSkinPalette::steam_deck_dark();
        let bg = if focused { palette.focus_fill } else { palette.value_pill_bg };
        rows.ui.painter().with_clip_rect(visible).rect_filled(rect, paint::radius(4.0 * rows.s), bg);
    } else if focused {
        // Offscreen registration supplies scroll/focus, never a partial visual
        // or a pointer hit. Focus consumes a hidden A as reveal, not a command.
        rows.focus.hide_ring();
    }
    hit
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn qam_output_side_width(row: Rect, scale: f32) -> f32 {
    (52.0 * scale).min(row.width() * 0.25)
}

#[test]
fn w49_output_card_requires_a_whole_row_but_refocuses_exactly() {
    use super::steam_skin_switch::ActiveSkin;
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 420.0));
    let pane = Rect::from_min_max(pos2(150.0, 100.0), pos2(236.0, 155.0));
    let theme = Theme::daylight();
    let item = qa_id("system-output");
    let s = 1.5;
    let mut focus = Focus::default();
    focus.current = Some(item);
    // Normal 88 CSS cannot fit. Fit the whole row, not a partial hit over it.
    for (y, visible) in [(99.0, false), (100.0, true), (101.0, false), (100.0, true)] {
        let mut row = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            super::steam_skin_switch::publish_active_skin(ui.ctx(), ActiveSkin::SteamGameMode);
            let body = clipped_child(ui, pane, pane);
            focus.begin(&body, None, false);
            let mut rows = DrawerRows {
                ui: &body, theme: &theme, focus: &mut focus, clip: pane,
                span: Rangef::new(pane.left(), pane.right()), y, s, active: true,
                place: Place::Page, open_style: true,
            };
            let (rect, whole) = qam_output_geometry(&mut rows);
            row = rect;
            assert!(rect.height() >= paint::MIN_HIT_TARGET_PX && rect.height() < pane.height());
            assert!(2.0 * qam_output_side_width(rect, s) < rect.width());
            assert_eq!(whole.is_some(), visible);
            let hit = qam_output_contact(&mut rows, item, rect, whole, true, false).unwrap();
            assert_eq!(hit.response.is_some(), visible);
            assert!(!hit.activated);
            assert_eq!(rows.focus.current, Some(item));
            assert_eq!(rows.focus.focused().map(|(r, _)| r), Some(rect));
        });
        out.textures_delta.clear();
        let painted = out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Rect(r) if r.rect == row)
        });
        assert_eq!(painted, visible);
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn steam_qam_output_row(
    rows: &mut DrawerRows<'_>, bp: &mut BigPicture, f: &mut Frame<'_>, step: Step,
    scope: Option<quick_settings::QuickSettingsDragScope>, qam: &mut QamOutputUi, available: bool,
) -> bool {
    let ctx = rows.ui.ctx().clone();
    let c = &bp.sys_status.controls;
    let current = c.current.as_ref().filter(|_| !f.app.demo && !c.loading && !c.unavailable).cloned();
    let route = c.qam_output_generation();
    let (rect, whole) = qam_output_geometry(rows);
    let strip = whole.and_then(|_| quick_settings::OutputRouteLabelLine::new(rect, rows.s));
    let scoped_inventory = if current.is_some() { c.outputs.as_slice() } else { &[] };
    let label_witness = (route, c.settings_output_generation(), c.settings_output_lease().is_some());
    let labelled = qam.sync_output_labels(scope, label_witness, scoped_inventory);
    let presentation_ready = labelled && strip.as_ref().is_some_and(|strip| {
        qam.faces.max_ordinal().is_some_and(|max| strip.badge_fits(rows.ui.painter(), max))
    });
    let item = qa_id("system-output");
    let focused_before = rows.focus.current == Some(item);
    let candidates = c.outputs.len() > 1
        && current.as_ref().is_some_and(|out| c.outputs.contains(out));
    let focusable = available && rows.active && rows.ui.is_enabled() && candidates && scope.is_some();
    let busy = c.pending_audio || c.switching;
    // Keep scroll/focus registration through readback, but only complete,
    // visible, idle frames can grant direction, preview, or confirmation.
    let ready = focusable && !busy && presentation_ready && !ctx.will_discard();
    let palette = SteamSkinPalette::steam_deck_dark();
    let hit = qam_output_contact(rows, item, rect, whole, focusable, !ready);
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    let stable = qam.observe(scope.filter(|_| ready && focused).map(|s| {
        (s, route, rect, ctx.cumulative_frame_nr())
    }));
    // Keep the focus ID; only the pointer press proof carries the pictured
    // endpoint and witness. An old finger release cannot confirm a new face.
    let pictured = qam.preview.as_ref().or(current.as_ref())
        .and_then(|output| qam.faces.find(output)).map(|face| face.ordinal);
    let contact_scope = scope.map(|s| (
        (s.account, s.login, s.launch_epoch, s.game, s.launch_revision),
        (s.drawer, s.visit, s.page_visit, s.configure, s.viewport, s.pixels_per_point),
    ));
    let contact_id = item.with((label_witness, contact_scope, pictured));
    let pointer_ok = super::steam_ui::qam::activity::audio_output_pointer_allows(
        rows.ui, contact_id, whole.unwrap_or(Rect::NOTHING), ready,
        hit.as_ref().and_then(|hit| hit.response.as_ref()),
    );
    let mut consumed = false;
    let mut command = None;
    if stable && pointer_ok && let (Some(hit), Some(current)) = (&hit, &current) {
        let pointer_owns_frame = ctx.input(|i| i.pointer.primary_clicked() || i.pointer.primary_down());
        let click = hit.response.as_ref().filter(|r| r.clicked_by(egui::PointerButton::Primary))
            .and_then(|r| r.interact_pointer_pos()).filter(|pos| rect.contains(*pos));
        let (delta, confirm) = if let Some(pos) = click {
            let side = qam_output_side_width(rect, rows.s);
            if pos.x < rect.left() + side { (-1, false) }
            else if pos.x > rect.right() - side { (1, false) }
            else { (0, true) }
        } else if !pointer_owns_frame && focused_before && rows.focus.current == Some(item) {
            (if step.item == Some(item) { step.delta } else { 0 }, hit.activated)
        } else { (0, false) };
        if delta != 0 || confirm {
            consumed = true;
            command = qam.choose(current, &c.outputs, delta, confirm);
            ctx.request_repaint();
        }
    }
    // Render the real last-observed default separately from the selected
    // review candidate. A pending or failed command cannot publish that candidate.
    if let Some(visible) = whole {
        let selected = qam.preview.as_ref().or(current.as_ref());
        let face = selected.and_then(|output| qam.faces.find(output));
        let title = if qam.preview.is_some() { t!("Apply output") } else { t!("Default output") };
        let inset = (26.0 * rows.s).min(rect.height() * 0.33);
        let y = rect.top() + inset;
        let p = rows.ui.painter().with_clip_rect(visible);
        let side = qam_output_side_width(rect, rows.s);
        let width = (rect.width() - 2.0 * side - 8.0 * rows.s).max(1.0);
        let fg = if focused { palette.focus_text } else { rows.theme.text };
        let sub = if focused { palette.focus_subtext } else { rows.theme.text_dim };
        if ready {
            let icon_font = (21.0 * rows.s).min(side * 0.85).min(rect.height() * 0.35);
            for (icon, x) in [(icons::CARET_LEFT, rect.left() + side * 0.5),
                (icons::CARET_RIGHT, rect.right() - side * 0.5)]
            {
                p.text(pos2(x, y), Align2::CENTER_CENTER, icon, w::font(icon_font), fg);
            }
        }
        paint::line(&p, pos2(rect.center().x, y), Align2::CENTER_CENTER, title,
            w::font_semibold((20.0 * rows.s).min(rect.height() * 0.29)), fg, width);
        if let Some(strip) = strip.as_ref() {
            if let Some(face) = face {
                let ordinal = presentation_ready.then_some(face.ordinal);
                let _ = strip.draw(&p, &face.name, ordinal, face.shares_name, sub);
            } else {
                let label = selected.map_or_else(|| t!("Unknown").to_owned(), |output| {
                    qam_friendly_output_label(&output.label, t!("Audio Output"))
                });
                let _ = strip.draw(&p, &label, None, false, sub);
            }
        }
        if qam.preview.is_some() { rows.note(t!("Confirm to switch. Back cancels.")); }
        else if candidates && !presentation_ready {
            rows.note(&format!("{}  {} > {}", t!("Output selection unavailable."), t!("Settings"), t!("Audio")));
        }
    }

    if let Some(outcome) = qam.receipt.as_ref().and_then(|key| c.qam_output_outcome(key)) {
        match outcome {
            QamOutputOutcome::Pending => rows.note(t!("Audio change pending.")),
            terminal => {
                qam.receipt = None;
                if terminal != QamOutputOutcome::Confirmed {
                    let msg = if terminal == QamOutputOutcome::Stale { t!("Audio source changed.") }
                        else { t!("Audio change not confirmed.") };
                    f.actions.push(Action::Toast(msg.into()));
                }
            }
        }
    } else if c.switching || c.pending_audio {
        rows.note(t!("Checking changes…"));
    } else {
        qam.receipt = None;
        if current.is_none() || c.outputs.is_empty() {
            rows.note(t!("Output selection unavailable."));
        }
    }

    if let (Some(current), Some(next)) = (&current, command) {
        match bp.system.switch_qam_output(route, current, &next, &ctx) {
            Ok(key) => {
                qam.receipt = Some(key);
                play_sound(&ctx, bp, f, Cue::Confirm);
            }
            Err(outcome) => rows.note(if outcome == QamOutputOutcome::Pending { t!("Audio change pending.") }
                else { t!("Audio source changed.") }),
        }
        ctx.request_repaint();
    }
    consumed
}

#[allow(clippy::too_many_arguments)]
fn steam_quick_settings_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    step: Step,
    content_pane: Rect,
    viewport: Rect,
    allow_partial_bottom: bool,
    night_mode: &mut NightModeConfig,
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    mic_level_pct: &mut Option<u8>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mic_gain_request: &mut Option<u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    audio_ready: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    qam_output: &mut QamOutputUi,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    qam_radio: &mut QamRadioUi,
    drawer_instance: u64,
    drawer_visit: u64,
    login: u64,
    input_clear: bool,
    navigation_only: bool,
    action_admitted: &mut bool,
    pending_row_reveal: &mut Option<(Id, Rect)>,
    revealed_row_focused: &mut bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] controls: &mut host_controls::Panel,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))] recording: &mut SteamQamRecording,
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))] palette: &SteamSkinPalette,
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))] recording_notice: &mut Option<QamRecordingNotice>,
) -> bool {
    use quick_settings::{QuickSettingsAvailability, QuickSettingsDragScope, QuickSettingsDragTargets,
        QuickSettingsSectionIntent, QuickSettingsSectionsModel, observe_qam_endpoint};

    let ctx = rows.ui.ctx().clone();
    let _ = bp.settings.ensure_accessibility_loaded();
    let accepts_quick_writes = rows.active && input_clear && !f.app.demo && !f.app.exiting
        && super::handoff::focused(&ctx) && !ctx.will_discard();
    #[cfg(target_os = "linux")]
    let view_scale_visit = (drawer_instance, drawer_visit);
    #[cfg(target_os = "linux")]
    let unavailable_scale = Id::unique("aurora_qam_view_scale_unconfirmed");
    #[cfg(target_os = "linux")]
    let scale_known = match ctx.data(|d| d.get_temp::<(u64, u64)>(unavailable_scale)) {
        None => true,
        Some(previous) if previous != view_scale_visit && accepts_quick_writes
            && !bp.in_game() && super::system::dock_profile::live_dock_session() =>
        {
            // One read-only recovery on a fresh visit; never retry a failed write.
            match super::system::display_ergonomics::read_qam_view_scale_after_conflict(
                f.app.prefs.bigpicture_scale,
            ) {
                Ok((pref, cfg)) => {
                    bp.settings.publish_view_scale_config(cfg);
                    f.app.prefs.bigpicture_scale = pref.effective_multiplier();
                    let _ = super::publish_decky_live_accessibility_keys(
                        &ctx, &f.app.prefs, bp.settings.ensure_accessibility_loaded(),
                    );
                    ctx.data_mut(|d| d.remove::<(u64, u64)>(unavailable_scale));
                    ctx.request_repaint();
                    true
                }
                Err(_) => {
                    ctx.data_mut(|d| d.insert_temp(unavailable_scale, view_scale_visit));
                    false
                }
            }
        }
        Some(_) => false,
    };
    #[cfg(target_os = "linux")]
    let view_scale = scale_known
        .then(|| bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale)).flatten();
    #[cfg(target_os = "linux")]
    let auto_scale_disabled = if view_scale.is_none() { Some(t!("Readback unavailable")) }
        else if !accepts_quick_writes || bp.in_game() || !super::system::dock_profile::live_dock_session() {
            Some(t!("Read-only"))
        } else { None };
    #[cfg(not(target_os = "linux"))]
    let (view_scale, auto_scale_disabled) = (
        None::<super::system::display_ergonomics::ViewScalePreference>, Some(t!("Unavailable")),
    );
    let night_supported = qam_night_mode_supported();
    let night_paint = bp.settings.color_edit_witness();
    *night_mode = night_paint.night_mode;
    let night_revision = night_paint.revision();
    let night_wake = current_wake_epoch();
    let night_time = night_supported.then(|| bp.settings.qam_night_wall_time(&ctx, *night_mode, night_wake)).flatten();
    let (night_output_disabled, night_runtime_note) = bp.settings.qam_night_mode_feedback(
        *night_mode, night_time, night_supported, bp.surface == super::PictureSurface::Launcher, night_wake,
    );
    let night_manual = night_mode.manual_active_at(night_time.filter(|_| current_wake_epoch() == night_wake));
    // Readback/guard has a typed reason, not a claim that every bypass is HDR.
    // No plan preparation for a caption. The actual edit path rechecks it.
    let night_mode_disabled = night_output_disabled.or_else(|| {
        if night_manual.is_none() { Some(t!("Unknown")) }
        else if !accepts_quick_writes { Some(t!("Read-only")) } else { None }
    });
    let sys = &bp.sys_status;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let radio_now = Instant::now();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let radio_pending = {
        qam_radio.set_scope((f.app.state.steam_id, login, current_wake_epoch()));
        if rows.active && !ctx.will_discard() {
            qam_radio.observe(radio_now, |id| sys.controls.qam_radio_result(id));
        }
        qam_radio.pending()
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let wifi_radio = qam_wifi_radio_readback(sys, f.app.demo);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let backlight = super::system::display_ergonomics::handheld_backlight(sys, f.app.demo)
        .map(|seen| seen.owned());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (
        airplane_mode,
        wifi_enabled,
        can_set_brightness,
        can_set_volume,
        can_set_mic,
    ) = (
        if !f.app.demo && !sys.controls.unavailable && !sys.controls.loading {
            sys.airplane_mode_is_on()
        } else { None },
        match sys.controls.radios.wifi {
            super::system::RadioState::On | super::system::RadioState::Off
                if !f.app.demo && !sys.controls.unavailable && !sys.controls.loading =>
                Some(wifi_radio.enabled()),
            _ => None,
        },
        accepts_quick_writes && sys.can_set_brightness && backlight.is_some(),
        accepts_quick_writes && audio_ready && !sys.controls.unavailable
            && !sys.controls.loading && !sys.controls.switching && !sys.controls.pending_audio
            && sys.can_set_volume && sys.controls.qam_output_levels().is_some()
            && sys.controls.current.as_ref().is_some_and(|out| {
                sys.controls.qam_audio_endpoint() == Some(&out.target)
            }),
        accepts_quick_writes && audio_ready && !sys.controls.unavailable
            && !sys.controls.loading && !sys.controls.switching
            && !sys.controls.pending_mixer && sys.controls.mic_source_id.is_some() && sys.can_set_mic
            && sys.controls.qam_microphone_readback().is_some_and(|(_, _, gain, _)| gain.is_some()),
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mic_readback = (!f.app.demo).then(|| sys.controls.qam_microphone_readback()).flatten();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let microphone_pct = (!f.app.demo).then(|| sys.controls.qam_observed_microphone_gain()).flatten();
    // Mute is independent of gain and must not synthesize zero on the
    // stock slider; changing gain never requests a mute/unmute operation.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (airplane_mode, wifi_enabled, mic_live_pct, can_set_brightness, can_set_volume, can_set_mic) = (
        None,
        None,
        sys.mic_volume_percent,
        accepts_quick_writes && sys.can_set_brightness && sys.brightness_percent.is_some(),
        accepts_quick_writes && sys.can_set_volume && sys.volume_percent.is_some(),
        accepts_quick_writes && sys.can_set_mic && sys.mic_volume_percent.is_some(),
    );
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let microphone_pct = resolve_microphone_pct(mic_level_pct, mic_live_pct, can_set_mic);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let microphone_placeholder = !f.app.demo && microphone_pct.is_none()
        && !sys.controls.qam_microphone_confirmed_absent();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let microphone_placeholder = false;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let microphone_disabled = if sys.controls.pending_mixer || sys.controls.switching { Some(t!("Busy")) }
        else if microphone_placeholder {
            if sys.controls.unavailable || f.app.exiting { Some(t!("Unavailable")) }
            else if sys.controls.qam_microphone_read_pending() { Some(t!("Loading…")) }
            else { Some(t!("Unknown")) }
        } else if !can_set_mic { Some(t!("Read-only")) } else { None };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let microphone_disabled = (!can_set_mic).then(|| t!("Read-only"));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (brightness_pct, volume_pct, volume_muted, bluetooth_enabled) = {
        let c = &sys.controls;
        let readable = !f.app.demo && !c.unavailable;
        let output_levels = (readable && !c.loading).then(|| c.qam_output_levels()).flatten();
        (
            backlight.as_ref().map(|seen| seen.percent),
            output_levels.map(|(v, _)| v.min(100) as u8),
            output_levels.is_some_and(|(_, muted)| muted),
            // Readback paints the pill; write authority is checked separately.
            // Pending or denied does not synthesize a new checked value.
            if readable && !c.loading {
                match c.radios.bluetooth {
                    super::system::RadioState::On => Some(true),
                    super::system::RadioState::Off => Some(false),
                    _ => None,
                }
            } else { None },
        )
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (brightness_pct, volume_pct, volume_muted, bluetooth_enabled) = (
        sys.brightness_percent.map(|v| v.min(100)),
        sys.volume_percent.map(|v| v.min(100)),
        sys.volume_muted,
        None,
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let brightness_disabled = if sys.controls.pending_light { Some(t!("Brightness change pending.")) }
        else if brightness_pct.is_none() { Some(t!("Backlight unavailable")) }
        else if !can_set_brightness { Some(t!("Read-only")) } else { None };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let brightness_disabled = if brightness_pct.is_none() { Some(t!("Backlight unavailable")) }
        else if !can_set_brightness { Some(t!("Read-only")) } else { None };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (airplane_disabled, wifi_disabled, bluetooth_disabled) = {
        use super::system::RadioState;
        let c = &sys.controls;
        let denied = |unknown, busy_reason: Option<&'static str>, ssh_block| {
            if f.app.demo || f.app.exiting || c.unavailable { Some(t!("Unavailable")) }
            else if ssh_block { Some(t!("Wi-Fi changes blocked while SSH is active")) }
            else if busy_reason.is_some() { busy_reason }
            else if unknown { Some(t!("Unknown")) }
            else if !accepts_quick_writes { Some(t!("Read-only")) } else { None }
        };
        let busy = (c.pending_radio || c.wifi_busy || c.loading || radio_pending.is_some())
            .then(|| t!("Busy"));
        let wifi_wait = if radio_pending == Some(QamRadioKind::Wifi) || c.wifi_read_pending() {
            Some(t!("Wi-Fi operation pending"))
        } else { busy };
        let restricted = f.app.demo || f.app.exiting || c.unavailable;
        (
            denied(airplane_mode.is_none() || !matches!(c.radios.airplane_mode, RadioState::On | RadioState::Off),
                busy, airplane_mode == Some(false) && c.radios.ssh_active),
            denied(false, wifi_wait, wifi_enabled == Some(true) && c.radios.ssh_active)
                .or_else(|| wifi_radio.disabled_reason())
                .or_else(|| denied(c.wifi_toggle_target().is_none() || wifi_radio.target().is_none(), None, false)),
            if restricted || c.radios.bluetooth == RadioState::Unavailable { Some(t!("Unavailable")) }
            else if radio_pending == Some(QamRadioKind::Bluetooth) { Some(t!("Operation pending")) }
            else if c.pending_radio || c.loading || radio_pending.is_some() { Some(t!("Busy")) }
            else if bluetooth_enabled.is_none() || !matches!(c.radios.bluetooth, RadioState::On | RadioState::Off) { Some(t!("Unknown")) }
            else if !accepts_quick_writes { Some(t!("Read-only")) } else { None },
        )
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (airplane_disabled, wifi_disabled, bluetooth_disabled) =
        (Some(t!("Unavailable")), Some(t!("Unavailable")), Some(t!("Unavailable")));
    let bluetooth_navigation_available = accepts_quick_writes && !navigation_only
        && bp.active && !bp.in_game() && bp.playback == super::Playback::Idle
        && f.app.state.phase == client::state::Phase::LoggedIn && f.app.state.steam_id != 0
        && login != 0 && f.app.state.launch_epoch != 0 && f.app.state.playing.is_none()
        && f.app.state.launching.is_none() && !f.app.login.cancelling && f.app.login.signing_in.is_none()
        && native_qam_uncovered(bp, &ctx);
    let availability = QuickSettingsAvailability {
        airplane_disabled, wifi_disabled, bluetooth_disabled, bluetooth_navigation_available,
        brightness_disabled, microphone_disabled, microphone_placeholder,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        microphone_muted: mic_readback.and_then(|(_, _, gain, muted)| {
            let observed = gain?.min(100);
            (microphone_pct == Some(observed)).then_some(muted).flatten()
        }),
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        microphone_muted: None,
        night_mode_disabled, auto_scale_disabled,
    };
    let model = QuickSettingsSectionsModel {
        brightness_pct,
        can_set_brightness,
        volume_pct,
        volume_muted,
        can_set_volume,
        microphone_pct,
        airplane_mode,
        wifi_enabled,
        bluetooth_enabled,
        // Carry the authority's actual readback across the renderer boundary.
        // Unsupported/unknown is not Off; known preference remains visible
        // while HDR or read-only permissions prevent changing it.
        night_mode: night_supported.then_some(night_manual).flatten(),
        auto_scale_ui: view_scale.as_ref().map(|value| value.is_auto()),
    };
    let native = bp.in_game();
    let configure = super::qam_visible_configure_generation(&ctx, native);
    let drag_scope = (input_clear && !navigation_only && !f.app.demo && !f.app.exiting && login != 0
        && f.app.state.steam_id != 0 && f.app.state.launch_epoch != 0
        && f.app.state.launching.is_none()
        && (!native || configure.is_some())
        && (f.app.state.playing.is_none() || f.app.state.playing_revision != 0))
        .then_some(QuickSettingsDragScope {
            account: f.app.state.steam_id, login, launch_epoch: f.app.state.launch_epoch,
            game: f.app.state.playing, launch_revision: f.app.state.playing_revision,
            drawer: drawer_instance, visit: drawer_visit, page_visit: bp.page_focus_epoch,
            configure, viewport: ctx.viewport_id(),
            pixels_per_point: ctx.pixels_per_point().to_bits(), bounds: viewport,
        });
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mic_drag_endpoint = mic_readback.filter(|_| can_set_mic)
        .map(|(target, source, _, _)| (target.clone(), source.to_owned()));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let drag = QuickSettingsDragTargets {
        scope: drag_scope,
        brightness: observe_qam_endpoint(&ctx, "backlight",
            super::system::display_ergonomics::handheld_backlight_endpoint(sys).as_ref()),
        volume: observe_qam_endpoint(&ctx, "output", sys.controls.qam_audio_endpoint()),
        microphone: observe_qam_endpoint(&ctx, "microphone", mic_drag_endpoint.as_ref()),
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let drag = QuickSettingsDragTargets { scope: drag_scope, ..Default::default() };
    let (end_y, action) = quick_settings::draw_scoped_quick_settings_sections(
        rows.ui,
        rows.focus,
        step.item,
        step.delta,
        content_pane,
        viewport,
        rows.y,
        rows.s,
        rows.active,
        allow_partial_bottom,
        rows.place,
        &model,
        availability,
        drag,
    );
    rows.y = end_y;
    // The authoritative model above is the one actually painted. Require
    // that registration, not a reconstructed row or provider/plug-in text.
    if let Some(id) = rows.focus.current
        && let Some(label) = reader_quick_settings_label(id, &model).or_else(||
            quick_settings::bluetooth_navigation_visible(&model, availability)
                .then(|| BluetoothSettingsEntry::from_id(id).map(|entry| entry.label().to_owned())).flatten())
    {
        super::menu::offer_presented_reader(rows.ui, rows.focus, rows.active, viewport, id, &label);
    }
    if !f.app.demo && night_supported && night_output_disabled.is_none()
        && let Some(note) = night_runtime_note {
        rows.note(&note);
    }
    // Consume exactly this native Quick Settings pass's row reveal once,
    // before any following host/audio/recording rows can consume the same A.
    // The outer scroller receives the already-content-relative rectangle.
    *revealed_row_focused=quick_settings::row_reveal_focus_committed(&ctx);
    *pending_row_reveal=quick_settings::take_row_reveal(&ctx);
    let revealing=pending_row_reveal.is_some() || *revealed_row_focused;
    if revealing { rows.focus.take_press(); }
    if navigation_only { *action_admitted = true; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if !f.app.demo && !f.app.exiting {
            qam_radio.paint_notice(rows, radio_now);
        }
        if !f.app.demo && !sys.controls.pending_light && sys.controls.light_error {
            rows.note(t!("Brightness change not confirmed."));
        }
        if audio_ready && let Some(receipt) = sys.controls.qam_mixer_receipt()
            .filter(|receipt| Some(receipt.request_id()) == *mic_gain_request)
        {
            let notice = if receipt.is_pending() { Some(t!("Audio change pending.")) }
                else if receipt.is_timed_out() { Some(t!("Audio change timed out.")) }
                else if receipt.is_rejected_stale() { Some(t!("Audio source changed.")) }
                else if receipt.is_unconfirmed() { Some(t!("Audio change not confirmed.")) }
                else { None };
            if receipt.is_pending() {
                if let Some(notice) = notice { rows.note(notice); }
            } else {
                if let Some(notice) = notice { f.actions.push(Action::Toast(notice.into())); }
                if notice.is_some() || receipt.confirmed_levels().is_some() { *mic_gain_request = None; }
            }
        }
        let mut free = action.is_none() && accepts_quick_writes && !*action_admitted && !revealing;
        // All native audio child panels must share the same eligibility;
        // a child must not republish an invocation on a blocked QAM frame.
        // Still paint each current child exactly once on a reveal, inert.
        let rows_were_active = rows.active;
        rows.active = rows_were_active && audio_ready && input_clear && !revealing;
        free &= !steam_qam_output_row(rows, bp, f, step, drag_scope, qam_output,
            free && audio_ready);
        free &= !controls.show_game_volume(rows, bp, f, step, free && audio_ready);
        free &= !controls.show_mic_mute(rows, bp, f, step, free && audio_ready);
        free &= !controls.show_mixer(rows, bp, f, step, free && audio_ready);
        rows.active = rows_were_active && !revealing;
        let recording_page_before = bp.page_focus_epoch;
        free &= !recording.show(rows, bp, f, free, drawer_instance, drawer_visit);
        if bp.page_focus_epoch != recording_page_before && matches!(bp.page(), Page::Media(_)) {
            *action_admitted = true;
            rows.active = rows_were_active;
            return true; // successful explicit recording navigation closes the drawer
        }
        if action.is_none() && accepts_quick_writes && !free && !revealing { *action_admitted = true; }
        let sign_in_navigation = draw_offline_switch(rows, bp, f, free, Some((drawer_instance, drawer_visit)));
        rows.active = rows_were_active;
        if let Some(opened) = sign_in_navigation {
            *action_admitted = true;
            return opened;
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let free = action.is_none() && accepts_quick_writes && !revealing;
        let rows_were_active=rows.active;
        rows.active=rows_were_active && !revealing;
        if let Some(opened) = draw_offline_switch(rows, bp, f, free, Some((drawer_instance, drawer_visit))) {
            rows.active = rows_were_active;
            *action_admitted = true;
            return opened;
        }
        // Preserve the row geometry during the reveal but no activation.
        let recording_navigate=(free || revealing)
            && recording_rows(rows, bp, f, palette, true, recording_notice);
        rows.active=rows_were_active;
        if free && recording_navigate {
            *action_admitted = true;
            return true;
        }
    }
    let Some(action) = action.filter(|_| accepts_quick_writes && !*action_admitted) else {
        return false;
    };
    *action_admitted = !matches!(&action, QuickSettingsSectionIntent::SetMicrophone(_));
    match action {
        QuickSettingsSectionIntent::SetBrightness(pct) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if can_set_brightness && accepts_quick_writes
                && let Some(seen) = backlight.as_ref().map(|sample| sample.borrowed())
                && super::system::display_ergonomics::handheld_backlight(&bp.sys_status, f.app.demo) == Some(seen)
            {
                let current = Some(seen.percent);
                let pointer_active = ctx.input(|i| i.pointer.primary_clicked() || i.pointer.primary_down());
                if let Some(target) = seen.key.level_target(current, pct, pointer_active).filter(|target| Some(*target) != current)
                    && bp.system.set_light_from_readback(seen, target, &ctx)
                {
                    play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                    ctx.request_repaint();
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if can_set_brightness && accepts_quick_writes
                && bp.sys_status.brightness_percent.is_some_and(|current| current != pct)
            {
                play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                bp.system.set_brightness(pct.clamp(5, 100), Some(ctx.clone()));
                ctx.request_repaint();
            }
        }
        QuickSettingsSectionIntent::SetVolume(pct) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if can_set_volume && accepts_quick_writes && audio_ready
                && let Some(output) = bp.sys_status.controls.current.as_ref().filter(|out| {
                    bp.sys_status.controls.qam_audio_endpoint() == Some(&out.target)
                }).cloned()
                && let Some((seen, muted)) = bp.sys_status.controls.qam_output_levels()
            {
                match bp.system.set_qam_output_volume(bp.sys_status.controls.qam_output_generation(),
                    &output, seen, muted, pct.min(100), &ctx)
                {
                    Ok(key) => {
                        qam_output.receipt = Some(key);
                        play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                    }
                    Err(outcome) => rows.note(if outcome == QamOutputOutcome::Pending { t!("Audio change pending.") }
                        else { t!("Audio source changed.") }),
                }
                ctx.request_repaint();
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if can_set_volume && accepts_quick_writes {
                play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                bp.system.set_volume(pct.min(100), Some(ctx.clone()));
                ctx.request_repaint();
            }
        }
        QuickSettingsSectionIntent::SetMicrophone(pct) => {
            let clamped = pct.min(100);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if can_set_mic && accepts_quick_writes && audio_ready && input_clear && rows.active
                && !bp.sys_status.controls.pending_mixer
                && let Some((expected, source_id, Some(current), _)) = bp.sys_status.controls
                    .qam_microphone_readback()
                && current != clamped
            {
                let result = bp.system.set_qam_mic_gain_receipted(expected, source_id, clamped, &ctx);
                if let Some(request_id) = result.accepted_request_id() {
                    *mic_gain_request = Some(request_id);
                    *action_admitted = true;
                    play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                } else {
                    rows.note(if result.is_busy() { t!("Audio change pending.") }
                        else { t!("Audio source changed.") });
                }
                ctx.request_repaint();
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if can_set_mic && accepts_quick_writes {
                *action_admitted = true;
                play_sound(rows.ui.ctx(), bp, f, Cue::FocusMove);
                bp.system.set_mic_volume(clamped, Some(ctx.clone()));
                ctx.request_repaint();
            }
        }
        QuickSettingsSectionIntent::ToggleAirplaneMode(desired) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let controls = &bp.sys_status.controls;
                if !steam_radio_toggle_allowed(desired, controls.radios.ssh_active) {
                    // Preserve strict SSH radio safety silently without cluttering the Steam QAM body.
                    play_sound(rows.ui.ctx(), bp, f, Cue::Back);
                    ctx.request_repaint();
                } else if !f.app.demo
                    && !controls.unavailable
                    && !controls.pending_radio
                    && !controls.wifi_busy
                    && !controls.loading
                    && accepts_quick_writes
                    && availability.airplane_disabled.is_none()
                    && bp.sys_status.airplane_mode_is_on() == Some(!desired)
                {
                    play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                    bp.system.set_airplane_mode(desired, &ctx);
                    ctx.request_repaint();
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                let _ = desired;
            }
        }
        QuickSettingsSectionIntent::ToggleWifi(desired) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let snapshot = &bp.sys_status;
                let controls = &snapshot.controls;
                // Intent never selects an access point. Both readback view and
                // native actuator must authorize this exact real target anew.
                if accepts_quick_writes && input_clear && rows.active && !ctx.will_discard()
                    && availability.wifi_disabled.is_none()
                    && steam_radio_toggle_allowed(!desired, controls.radios.ssh_active)
                    && qam_wifi_radio_readback(snapshot, f.app.demo).target() == Some(desired)
                    && controls.wifi_toggle_target() == Some(desired)
                {
                    // Submission alone is not a hardware result.
                    let result = bp.system.set_qam_wifi(desired, &ctx);
                    qam_radio.submitted(QamRadioKind::Wifi, desired, result, radio_now);
                    ctx.request_repaint();
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            { let _ = desired; }
        }
        QuickSettingsSectionIntent::ToggleBluetooth(desired) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let controls = &bp.sys_status.controls;
                if accepts_quick_writes && input_clear && rows.active && !ctx.will_discard()
                    && !controls.unavailable && !controls.pending_radio && !controls.loading
                    && availability.bluetooth_disabled.is_none()
                    && bp.sys_status.bluetooth_toggle_target() == Some(desired)
                {
                    let result = bp.system.set_qam_bluetooth(desired, &ctx);
                    qam_radio.submitted(QamRadioKind::Bluetooth, desired, result, radio_now);
                    ctx.request_repaint();
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                let _ = desired;
            }
        }
        QuickSettingsSectionIntent::OpenBluetoothSettings(entry) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if bluetooth_navigation_available && quick_settings::bluetooth_navigation_visible(&model, availability)
                && accepts_quick_writes && rows.active && input_clear && !ctx.will_discard()
                && !bp.in_game() && bp.playback == super::Playback::Idle && native_qam_uncovered(bp, &ctx)
                && f.app.state.phase == client::state::Phase::LoggedIn
                && let Some(scope) = drag_scope
                && scope.account == f.app.state.steam_id && scope.login == f.app.qam_identity_epochs().0
                && scope.launch_epoch == f.app.state.launch_epoch && scope.page_visit == bp.page_focus_epoch
                && scope.drawer == drawer_instance && scope.visit == drawer_visit
                && !bp.sys_status.controls.unavailable && !bp.sys_status.controls.loading
                && !bp.sys_status.controls.pending_radio && qam_radio.pending().is_none()
                && bp.sys_status.controls.radios.bluetooth == super::system::RadioState::On
                && rows.focus.current == Some(entry.id()) && rows.focus.exists(entry.id())
                && let Some(scroll) = quick_settings::current_navigation_scroll(&ctx)
            {
                // Existing Settings owner alone handles the route and PIN;
                // this branch cannot change power, scan, pair or connect.
                let recall = BluetoothQamRecall { entry, scope, scroll };
                if bp.open_bluetooth_settings_from_qam(recall, f.now) {
                    play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                    return true;
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let _ = entry;
        }
        QuickSettingsSectionIntent::ToggleNightMode => {
            if night_mode_disabled.is_none() && let Some(shown_active) = night_manual {
                apply_qam_night_mode(rows, bp, f, night_mode, night_revision, night_supported, night_wake,
                    NightControl::ManualUntilMorning { shown_active });
            }
        }
        QuickSettingsSectionIntent::ToggleAutoScaleUi => {
            #[cfg(target_os = "linux")]
            if accepts_quick_writes && auto_scale_disabled.is_none()
                && !bp.in_game() && super::system::dock_profile::live_dock_session()
                && let Some(expected) = view_scale
                && let Some(next) = expected.request_auto(!expected.is_auto())
            {
                // Both Interface and QAM use one compare-and-commit helper.
                // A rejected write is never retried or published optimistically.
                if apply_view_scale_preference(bp, f, &ctx, expected, next) {
                    ctx.data_mut(|d| d.remove::<(u64, u64)>(unavailable_scale));
                    play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                } else {
                    play_sound(rows.ui.ctx(), bp, f, Cue::Back);
                    match super::system::display_ergonomics::read_qam_view_scale_after_conflict(
                        f.app.prefs.bigpicture_scale,
                    ) {
                        Ok((pref, cfg)) => {
                            ctx.data_mut(|d| d.remove::<(u64, u64)>(unavailable_scale));
                            bp.settings.publish_view_scale_config(cfg);
                            f.app.prefs.bigpicture_scale = pref.effective_multiplier();
                            let _ = super::publish_decky_live_accessibility_keys(
                                &ctx, &f.app.prefs, bp.settings.ensure_accessibility_loaded(),
                            );
                        }
                        Err(_) => {
                            ctx.data_mut(|d| d.insert_temp(unavailable_scale, view_scale_visit));
                        }
                    }
                }
                ctx.request_repaint();
            }
        }
    }
    false
}

/// Shared Interface/QAM write to the existing accessibility authority. The
/// callback's observed expected mode must still match the real stored mode.
pub(super) fn apply_view_scale_preference(
    bp: &mut BigPicture, f: &mut Frame<'_>, ctx: &egui::Context,
    expected: super::system::display_ergonomics::ViewScalePreference,
    next: super::system::display_ergonomics::ViewScalePreference,
) -> bool {
    if f.app.demo || f.app.exiting || !super::handoff::focused(ctx) { return false; }
    let legacy = f.app.prefs.bigpicture_scale;
    if bp.settings.cached_view_scale_preference(legacy) != Some(expected) { return false; }
    match super::system::display_ergonomics::commit_view_scale_preference(legacy, expected, next) {
        Ok(observed) => {
            f.app.prefs.bigpicture_scale = next.effective_multiplier();
            let _ = super::publish_decky_live_accessibility_keys(ctx, &f.app.prefs, &observed);
            bp.settings.publish_view_scale_config(observed);
            ctx.request_repaint();
            true
        }
        Err(_) => {
            f.actions.push(Action::Toast(t!("Could not save accessibility settings.").into()));
            false
        }
    }
}

fn offline_switch_button(
    rows: &mut DrawerRows<'_>, id: Id, icon: &str, label: &str, note: &str, enabled: bool,
) -> bool {
    if !is_steam_skin(rows.ui.ctx()) {
        return if enabled && rows.active { rows.button(id, icon, label, note, false) }
            else { rows.note(if note.is_empty() { label } else { note }); false };
    }
    let rect = steam_qam_field_rect(rows, 48.0);
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    let visible = rect.intersect(clip);
    if !visible.is_positive() { return false; }
    let can_input = enabled && rows.active && rows.ui.is_enabled()
        && rail::visible_whole_row(rect, rows.clip, rows.ui.clip_rect(), false).is_some();
    let hit = can_input.then(|| rows.focus.item(rows.ui, id, rect, visible, rows.place));
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    if focused { rows.focus.hide_ring(); }
    let mut painter = rows.ui.painter().with_clip_rect(visible);
    if !enabled { painter.set_opacity(rows.ui.opacity() * 0.55); }
    steam_skin_panels::paint_qam_action_row(&painter, rect, icon, label, note, focused,
        false, rows.s, &SteamSkinPalette::steam_deck_dark());
    hit.is_some_and(|h| h.activated)
}

// Some means an explicit Account navigation consumed this input. A PIN or
// other existing route guard can retain the drawer rather than opening Settings.
fn draw_offline_switch(
    rows: &mut DrawerRows<'_>, bp: &mut BigPicture, f: &mut Frame<'_>,
    action_free: bool, drawer_scope: Option<(u64, u64)>,
) -> Option<bool> {
    use steam_offline_switch::{self as transition, Surface};
    if f.app.demo { return None; }
    let ctx = rows.ui.ctx().clone();
    let active = rows.active && rows.ui.is_enabled() && super::handoff::focused(&ctx);
    let view = transition::view(bp, f, Surface::QuickAccess, active);
    let id = qa_id("offline");
    let cancel_id = qa_id("offline-cancel");
    let confirm_id = qa_id("offline-confirm");
    if let Some(painted) = transition::sign_in_guidance(bp, f) {
        let recovery_id = qa_id("offline-sign-in-account").with((drawer_scope, painted));
        if offline_switch_button(rows, recovery_id, icons::USER_CIRCLE, t!("Account"),
            view.note, active && action_free)
            && transition::sign_in_navigation_current(bp, f, &ctx, painted)
        {
            play_sound(&ctx, bp, f, Cue::Confirm);
            let before = bp.page_focus_epoch;
            bp.open_settings_from_qam(settings::ACCOUNT, Section::System, f.now);
            return Some(bp.page_focus_epoch != before && bp.page() == Page::Settings);
        }
    } else if let Some(offline) = view.review {
        rows.note(transition::direction(offline));
        let cancelled = offline_switch_button(rows, cancel_id, icons::X, t!("Cancel"), "", active && action_free);
        let confirmed = offline_switch_button(rows, confirm_id, icons::CHECK, t!("Confirm"), "", active && action_free);
        if cancelled || confirmed {
            if transition::finish(bp, f, &ctx, Surface::QuickAccess, confirmed && !cancelled) {
                play_sound(&ctx, bp, f, Cue::Confirm);
            }
            rows.focus.current = Some(id);
        }
    } else {
        let label = view.offline.map(|v| transition::direction(!v)).unwrap_or(t!("Offline mode"));
        if offline_switch_button(rows, id, icons::GLOBE, label, view.note, view.available && action_free)
            && transition::begin(bp, f, &ctx, Surface::QuickAccess, view.offline)
        {
            rows.focus.current = Some(cancel_id);
        }
    }
    None
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct SteamQamRecordingReview {
    scope: RecordingScope,
    page_epoch: u64,
    frame: u64,
    deadline: f64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl SteamQamRecordingReview {
    fn current(&self, scope: &RecordingScope, page_epoch: u64, frame: u64, now: f64) -> bool {
        &self.scope == scope && self.page_epoch == page_epoch && frame > self.frame && now.is_finite()
            && now < self.deadline
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Eq, PartialEq)]
struct QamManualKey {
    scope: RecordingScope,
    ticket: u64,
    login: u64,
    drawer: u64,
    visit: u64,
    page: u64,
    viewport: egui::ViewportId,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QamManualRow { Save, AskDiscard, Cancel, ConfirmDiscard }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl QamManualKey {
    fn id(&self, row: QamManualRow, review: Option<u64>) -> Id {
        qa_id(match row {
            QamManualRow::Save => "recording-save-manual",
            QamManualRow::AskDiscard => "recording-discard-manual",
            QamManualRow::Cancel => "recording-manual-cancel",
            QamManualRow::ConfirmDiscard => "recording-manual-confirm",
        }).with((self.scope.account, self.scope.app_id, self.scope.session, self.scope.output.as_str(),
            self.ticket, self.login, self.drawer, self.visit, self.page, self.viewport, review))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug)]
struct ManualRowWitness { id: Id, rect: Rect, frame: u64, focused: bool }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug)]
struct ManualDiscardReview { opened: u64, deadline: f64, presented: Option<u64> }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct QamManualUi {
    key: Option<QamManualKey>,
    review: Option<ManualDiscardReview>,
    previous: [Option<ManualRowWitness>;4],
    pointer: Option<ManualRowWitness>,
    spent: bool,
    error: Option<&'static str>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl QamManualUi {
    fn clear_input(&mut self) {
        self.review = None;
        self.previous = [None;4];
        self.pointer = None;
    }

    fn observe(&mut self, key: Option<QamManualKey>, eligible: bool, now: f64) {
        if self.key != key {
            *self = Self { key, ..Default::default() };
        }
        if !eligible || !now.is_finite() || self.review.is_some_and(|r| now >= r.deadline) {
            self.clear_input();
        }
    }

    fn cancel_review(&mut self) -> Option<Id> {
        self.review.take()?;
        self.previous = [None;4];
        self.pointer = None;
        self.key.as_ref().map(|k| k.id(QamManualRow::AskDiscard, None))
    }

    fn open_review(&mut self, frame: u64, now: f64) {
        self.clear_input();
        if self.key.is_some() && !self.spent && now.is_finite() {
            self.review = Some(ManualDiscardReview { opened: frame, deadline: now + 10.0, presented: None });
        }
    }

    fn review_ready(&self, frame: u64, now: f64) -> bool {
        self.review.is_some_and(|r| now.is_finite() && now < r.deadline
            && r.presented.is_some_and(|seen| frame > seen))
    }

    fn observe_confirmation(&mut self, frame: u64, full: bool, neutral: bool) {
        if let Some(r) = &mut self.review {
            if !full { r.presented = None; }
            else if neutral && frame > r.opened && r.presented.is_none() { r.presented = Some(frame); }
        }
    }

    fn exact_previous(&self, row: QamManualRow, id: Id, rect: Rect, frame: u64) -> Option<ManualRowWitness> {
        self.previous[row as usize].filter(|w| w.id == id && w.rect == rect
            && w.frame.checked_add(1) == Some(frame))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy)]
enum ManualText { Stopped, Save, Discard, Confirm, Discarded }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn manual_text(text: ManualText) -> &'static str {
    // All five states use the current locale catalog, including Chinese.
    match text {
        ManualText::Stopped => t!("Manual recording stopped. Save or discard this recording."),
        ManualText::Save => t!("Save recording"),
        ManualText::Discard => t!("Discard recording"),
        ManualText::Confirm => t!("Discard this recording? This cannot be undone."),
        ManualText::Discarded => t!("Recording discarded"),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn manual_whole_row(rect: Rect, clip: Rect, ui_clip: Rect) -> Option<Rect> {
    let visible = rail::visible_whole_row(rect, clip, ui_clip, false)?;
    (rect.is_finite() && visible.is_positive() && visible.width() + 0.5 >= rect.width()
        && visible.height() + 0.5 >= rect.height()).then_some(visible)
}

// Identical capsule and glyph budgets to the host QAM action row, but measure
// long English/CJK captions as a real wrapped galley instead of ellipsizing.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn manual_caption_size(p: &egui::Painter, width: f32, s: f32, label: &str) -> (f32, f32, std::sync::Arc<egui::Galley>) {
    let pad = (16.0*s).min(width*0.1);
    let inner = (width - 2.0*pad).max(1.0);
    let icon = (28.0*s).min(inner*0.23);
    let room = (inner - icon).max(1.0);
    let mut job = egui::text::LayoutJob::simple(label.to_owned(),w::font_medium(15.0*s),
        Color32::PLACEHOLDER,room);
    job.wrap.break_anywhere = true;
    (pad, icon, p.layout_job(job))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn draw_manual_recording_row(rows: &mut DrawerRows<'_>, manual: &mut QamManualUi,
    row: QamManualRow, icon: &str, label: &str, eligible: bool, danger: bool, now: f64) -> bool
{
    let Some(key) = manual.key.as_ref() else { return false; };
    let review = manual.review.map(|r| r.opened);
    let id = key.id(row, review);
    let ctx = rows.ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let s = rows.s;
    let width = rows.span.span() + 2.0*steam_skin_panels::QAM_CONTENT_PAD_X*s;
    let (pad, icon_w, galley) = manual_caption_size(rows.ui.painter(), width, s, label);
    let h = (galley.size().y + 18.0*s).max(48.0*s);
    let rect = steam_qam_field_rect(rows, h/s);
    let full = manual_whole_row(rect, rows.clip, rows.ui.clip_rect());
    let enabled = eligible && !manual.spent && rows.active && rows.ui.is_enabled() && !ctx.will_discard();
    let prior = manual.exact_previous(row, id, rect, frame);
    let interactive = enabled && full.is_some();
    // Register clipped rows for D-pad scrolling only. A that reveals the
    // row is consumed by Focus but can never become a save/discard.
    let hit = enabled.then(|| rows.focus.item(rows.ui, id, rect, full.unwrap_or(Rect::NOTHING), rows.place));
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    if focused { rows.focus.hide_ring(); }
    let pointer = rows.ui.input(|i| {
        let p = &i.pointer;
        (p.primary_pressed(), p.primary_down(), p.primary_released(), p.press_origin(), p.interact_pos())
    });
    let (pressed, down, released, origin, release) = pointer;
    let pointer_busy = pressed || down || released;
    let activated = hit.as_ref().is_some_and(|h| h.activated);
    let clicked = hit.as_ref().and_then(|h| h.response.as_ref()).is_some_and(|r| r.clicked());
    if manual.pointer.is_some_and(|p| p.id == id && (!interactive || p.rect != rect)) {
        manual.pointer = None;
    }
    if pressed && interactive && prior.is_some() && origin.is_some_and(|p| rect.contains(p)) {
        manual.pointer = Some(ManualRowWitness { id, rect, frame, focused });
    }
    let pointer_ok = released && clicked && interactive && prior.is_some()
        && release.is_some_and(|p| rect.contains(p))
        && manual.pointer.is_some_and(|w| w.id == id && w.rect == rect && w.frame <= frame);
    if released && manual.pointer.is_some_and(|w| w.id == id) { manual.pointer = None; }
    let pad_ok = !pointer_busy && activated && interactive && focused
        && prior.is_some_and(|w| w.focused);
    let allowed = row != QamManualRow::ConfirmDiscard || manual.review_ready(frame, now);
    if row == QamManualRow::ConfirmDiscard {
        manual.observe_confirmation(frame, interactive, !pointer_busy && !activated);
    }
    manual.previous[row as usize] = interactive.then_some(ManualRowWitness { id, rect, frame, focused });
    if let Some(visible) = full {
        let mut painter = rows.ui.painter().with_clip_rect(visible);
        if !enabled { painter.set_opacity(rows.ui.opacity()*0.55); }
        let palette = SteamSkinPalette::steam_deck_dark();
        if focused {
            steam_skin_panels::paint_qam_focused_surface(&painter, rect,
                paint::radius(rect.width().min(rect.height())*0.5), s);
        } else {
            steam_skin_panels::paint_qam_field_surface(&painter, rect, false, s);
        }
        let color = if danger { Color32::from_rgb(255, 115, 97) } else { palette.text_primary };
        paint::qa_record_control(&painter, rect, label);
        paint::line(&painter, pos2(rect.left()+pad, rect.center().y), Align2::LEFT_CENTER,
            icon, w::font(19.0*s), color, icon_w);
        // Paint exactly the measured galley with the host's normal/danger ink.
        paint::line_galley(&painter,pos2(rect.left()+pad+icon_w,rect.center().y),
            Align2::LEFT_CENTER,label,galley,color);
    }
    allowed && (pointer_ok || pad_ok)
}

// QAM is an ordinary game cover. Only ROOT can expose a genuine, bounded
// pre-cover background replay ticket. A duration, live recorder state or a
// button alone cannot confer authority to capture or save.
type QamRecordingSession = (crate::app::client_lifecycle::RecordingIdentity, u64);
type QamRecordingNotice = (QamRecordingSession, Option<crate::app::client_lifecycle::RecentRecordingState>, String);

fn qam_recording_session(app: &crate::app::SteamApp) -> Option<QamRecordingSession> {
    if app.demo || app.exiting { return None; }
    let launch = super::recording_identity(app)?;
    let login = app.state.launch_epoch;
    app.recording_ui.matches_session(launch.0, login, Some(launch)).then_some((launch, login))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QamRecordingInfo {
    recent: Option<crate::app::client_lifecycle::RecentRecordingState>,
    replay_help: bool,
}

fn qam_recording_info(control: &super::RecordingControlSnapshot, current: bool) -> QamRecordingInfo {
    use crate::app::client_lifecycle::RecentRecordingState;
    if !current { return QamRecordingInfo { recent: None, replay_help: false }; }
    // Preserve the actual scoped job result before considering generic recorder
    // state. A verified receipt, not elapsed capture time, supplies saved length.
    let recent = match control.recent {
        Some(RecentRecordingState::Saved { duration_ms: 0 }) => Some(RecentRecordingState::Failed {
            reason: crate::app::client_lifecycle::RecordingSaveFailure::PublicationUnconfirmed,
        }),
        Some(state) => Some(state),
        None if matches!(&control.state, Some(RecordingState::Saving)) => Some(RecentRecordingState::Saving),
        None => None,
    };
    let replay_help = control.mode == RecordingMode::Background && control.manual_ticket.is_none()
        && !(control.reviewing || control.awaiting_return || control.review_elsewhere)
        && recent != Some(RecentRecordingState::Saving);
    QamRecordingInfo { recent, replay_help }
}

/// Only a ROOT-projected, currently admissible sealed background ticket may
/// be offered here. The Instant is an opaque ticket, not a local expiry clock.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn qam_covered_replay_ticket(
    control: &super::RecordingControlSnapshot,
    current_game_drawer: bool,
) -> Option<std::time::Instant> {
    use crate::app::client_lifecycle::RecentRecordingState;
    if !current_game_drawer || control.mode != RecordingMode::Background
        || !control.can_save || !control.savable_ms.is_some_and(|ms| ms > 0)
        || control.manual_ticket.is_some()
        || control.reviewing || control.awaiting_return || control.review_elsewhere
        || control.recent == Some(RecentRecordingState::Saving)
        || matches!(&control.state, Some(RecordingState::Saving))
    {
        return None;
    }
    control.sealed_ticket
}

// This recording-specific passive status owns its measured full height.
// DrawerRows::note caps at four rows; a genuine long refusal can otherwise
// lose its decisive suffix above the next action.
fn draw_qam_recording_note(rows: &mut DrawerRows<'_>, text: &str) {
    let pad = (4.0*rows.s).min(rows.span.span()*0.1);
    let painter = rows.ui.painter().with_clip_rect(rows.clip.intersect(rows.ui.clip_rect()));
    let galley = qam_full_text_layout(&painter, text, w::font(17.5*rows.s),
        Color32::PLACEHOLDER, rows.span.span()-2.0*pad);
    rows.y = paint::line_galley(&painter,pos2(rows.span.min+pad,rows.y),
        Align2::LEFT_TOP,text,galley,rows.theme.text_dim).bottom()+16.0*rows.s;
}

fn qam_clip_seconds(ms: u64) -> String {
    let seconds = format!("{}.{:03}",ms/1000,ms%1000);
    seconds.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn draw_qam_recording_receipt(rows: &mut DrawerRows<'_>, info: QamRecordingInfo) {
    use crate::app::client_lifecycle::RecentRecordingState;
    match info.recent {
        Some(RecentRecordingState::Saving) => draw_qam_recording_note(rows,t!("Saving recording clip…")),
        Some(RecentRecordingState::Saved { duration_ms }) => {
            let seconds = qam_clip_seconds(duration_ms);
            draw_qam_recording_note(rows,&t!("Clip saved locally ({seconds}s)", seconds = seconds));
        }
        Some(RecentRecordingState::Failed { reason }) => draw_qam_recording_note(rows,reason.message()),
        None => {}
    }
}

// Keep the shipped Chinese fallback until the newly extracted keys land;
// once present the current locale is authoritative, in all languages.
fn qam_help_fallback(localized: &'static str, english: &str, chinese: &'static str) -> &'static str {
    if localized == english && i18n::language() == i18n::Lang::SimplifiedChinese {
        chinese
    } else {
        localized
    }
}

fn qam_replay_help_text() -> (&'static str, &'static str) {
    (
        qam_help_fallback(t!("Return to the game to save a replay"),
            "Return to the game to save a replay", "返回游戏保存回放"),
        qam_help_fallback(t!("With background recording authorized and the game fully unobscured, press Guide + Select to save a clip."),
            "With background recording authorized and the game fully unobscured, press Guide + Select to save a clip.",
            "后台录制已授权且游戏画面完全无遮挡时，按 Guide + Select 保存片段。"),
    )
}

fn qam_full_text_layout(p: &egui::Painter, text: &str, font: egui::FontId,
    color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width.max(1.0));
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    p.layout_job(job)
}

fn qam_replay_help_layout(p: &egui::Painter, width: f32, s: f32, heading: &str, detail: &str)
    -> (f32, std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>) {
    let palette = SteamSkinPalette::steam_deck_dark();
    let pad = (16.0*s).min(width*0.1);
    let room = (width-2.0*pad).max(1.0);
    let title = qam_full_text_layout(p, heading, w::font_medium(16.0*s), palette.text_primary, room);
    let body = qam_full_text_layout(p, detail, w::font(15.0*s), palette.text_secondary, room);
    (pad, title, body)
}

fn draw_qam_replay_help(rows: &mut DrawerRows<'_>, steam_skin: bool) {
    let (title, detail) = qam_replay_help_text();
    if !steam_skin {
        draw_qam_recording_note(rows, title);
        draw_qam_recording_note(rows, detail);
        return;
    }
    let s = rows.s;
    let width = rows.span.span() + 2.0*steam_skin_panels::QAM_CONTENT_PAD_X*s;
    let (pad, title, detail) = qam_replay_help_layout(rows.ui.painter(), width, s, title, detail);
    let gap = 4.0*s;
    let height = (title.size().y + detail.size().y + gap + 20.0*s).max(48.0*s);
    let rect = steam_qam_field_rect(rows, height/s);
    let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
    if !visible.is_positive() { return; }
    let painter = rows.ui.painter().with_clip_rect(visible);
    let palette = SteamSkinPalette::steam_deck_dark();
    // Native quiet field/description card, never a button, focus item,
    // hover handler or pointer target. Preserve the scroll layout and B path.
    steam_skin_panels::paint_qam_field_surface(&painter, rect, false, s);
    let top = rect.top() + 10.0*s;
    let left = rect.left() + pad;
    let detail_top = top + title.size().y + gap;
    painter.galley(pos2(left,top) - title.rect.min.to_vec2(), title, palette.text_primary);
    painter.galley(pos2(left,detail_top) - detail.rect.min.to_vec2(), detail, palette.text_secondary);
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QamRecordingToggle {
    Start,
    Stop,
    StopAndSave,
    RevokeWhileSaving,
    RevokeWithoutReadback,
    RevokePermission,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl QamRecordingToggle {
    fn observed_recording(control: &super::RecordingControlSnapshot) -> bool {
        matches!(&control.state, Some(RecordingState::Recording { app_id: Some(id), .. })
            if Some(*id) == control.app_id)
    }

    fn from_readback(control: &super::RecordingControlSnapshot) -> Self {
        use crate::app::client_lifecycle::RecentRecordingState;
        if !control.can_revoke {
            return Self::Start;
        }
        if Self::observed_recording(control) {
            return if control.mode == RecordingMode::Manual { Self::StopAndSave } else { Self::Stop };
        }
        if control.recent == Some(RecentRecordingState::Saving)
            || matches!(&control.state, Some(RecordingState::Saving))
        {
            return Self::RevokeWhileSaving;
        }
        if control.state.is_none() {
            return Self::RevokeWithoutReadback;
        }
        Self::RevokePermission
    }

    fn label(self) -> &'static str {
        match self {
            Self::Start => t!("Start recording"),
            Self::Stop => t!("Stop recording"),
            Self::StopAndSave => t!("Stop and save recording"),
            Self::RevokeWhileSaving | Self::RevokeWithoutReadback | Self::RevokePermission =>
                t!("Revoke recording permission"),
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct QamRecordingButtonKey {
    session: QamRecordingSession,
    target: Option<RecordingScope>,
    action: super::RecordingUiAction,
    // The backend revoke action alone cannot distinguish these visible states.
    toggle: Option<QamRecordingToggle>,
    replay_ms: Option<u64>,
    review_flags: (bool, bool, bool),
    drawer: u64,
    visit: u64,
    page: u64,
    viewport: egui::ViewportId,
    rect: [u32; 4],
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl QamRecordingButtonKey {
    // Only the admitted, positively observed Manual row may carry a close
    // witness. A generic revoke retains its original behavior.
    fn manual_stop_witness(&self) -> Option<(&RecordingScope, u64)> {
        let (identity, login) = self.session;
        let scope = self.target.as_ref()?;
        (self.action == super::RecordingUiAction::Revoke
            && self.toggle == Some(QamRecordingToggle::StopAndSave)
            && login != 0
            && (scope.account, scope.app_id, scope.session) == identity)
            .then_some((scope, login))
    }
}

#[test]
fn w52_manual_clip_key_qam_confirmation_action_cannot_rebind_old_visit(){
    use super::RecordingUiAction::{Confirm,ConfirmManualKey};
    let mut key=QamRecordingButtonKey{
        session:((1,2,3),4),target:Some(RecordingScope{account:1,app_id:2,session:3,output:"synthetic".into()}),
        action:Confirm,toggle:None,replay_ms:None,review_flags:(true,false,false),drawer:5,visit:6,page:7,
        viewport:egui::ViewportId::ROOT,rect:[1,2,3,4],
    };
    let mut gate=QamPresentedGate::default();
    assert!(!gate.observe(Some(key.clone()),1));assert!(gate.presented(1,true,true));
    assert!(gate.observe(Some(key.clone()),2));
    key.action=ConfirmManualKey;
    assert!(!gate.observe(Some(key.clone()),2));assert!(!gate.presented(2,true,false));
    assert!(!gate.observe(Some(key.clone()),3));assert!(gate.presented(3,true,true));
    assert!(gate.observe(Some(key.clone()),4));
    key.visit+=1;
    assert!(!gate.observe(Some(key),4)); // no prior visit's A/touch confirmation
}

#[test]
fn w36_qam_recording_action_cannot_rebind_same_toggle_row() {
    use super::RecordingUiAction::{Review, Revoke};
    let mut key = QamRecordingButtonKey {
        session: ((1, 2, 3), 4),
        target: Some(RecordingScope { account: 1, app_id: 2, session: 3, output: "test".into() }),
        action: Review, toggle: None, replay_ms: None, review_flags: (false, false, false), drawer: 1, visit: 1,
        page: 1, viewport: egui::ViewportId::ROOT, rect: [1, 2, 3, 4],
    };
    let mut gate = QamPresentedGate::default();
    assert!(!gate.observe(Some(key.clone()), 1));
    assert!(gate.presented(1, true, true));
    assert!(gate.observe(Some(key.clone()), 2));
    key.action = Revoke;
    assert!(!gate.observe(Some(key.clone()), 2)); // same row and frame, new meaning
    assert!(!gate.presented(2, true, false)); // old touch/confirm still active
    assert!(!gate.observe(Some(key.clone()), 3));
    assert!(gate.presented(3, true, true));
    assert!(gate.observe(Some(key.clone()), 4));
    gate.spend(4);
    assert!(!gate.presented(4, true, true));
    assert!(!gate.observe(Some(key.clone()), 4));
    key.target.as_mut().unwrap().session = 99;
    assert!(!gate.observe(Some(key), 5)); // new capture scope is not the old one
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
type QamReplaySpendKey = (QamRecordingSession, std::time::Instant);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct QamCoveredReplayGesture {
    gate: QamPresentedGate<QamRecordingButtonKey>,
    pointer: Option<QamRecordingButtonKey>,
    focused: Option<(QamRecordingButtonKey, u64)>,
    accepted: Option<QamReplaySpendKey>,
    spent: Option<QamReplaySpendKey>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl QamCoveredReplayGesture {
    fn can_accept(&self, key: Option<QamReplaySpendKey>) -> bool {
        key.is_some() && self.accepted.is_none() && self.spent != key
    }

    fn begin_dispatch(&mut self, key: QamReplaySpendKey) -> bool {
        if self.accepted != Some(key) || self.spent == Some(key) { return false; }
        self.spent = Some(key);
        self.retire_presentation();
        true
    }

    // Caller must prove the exact original source is still in its source
    // slot, not merely see Err or a fresh, unrelated offer.
    fn release_proven_no_dispatch(&mut self, key: QamReplaySpendKey) {
        if self.spent == Some(key) {
            self.spent = None;
            self.retire_presentation();
        }
    }

    fn retire_presentation(&mut self) {
        self.gate = QamPresentedGate::default();
        self.pointer = None;
        self.focused = None;
        self.accepted = None;
        // Closing/reopening or an absent offer is not a new sealed ticket.
        // Keep the exact consumed session/ticket fenced independently of paint.
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn qam_covered_replay_source_witness(scope: &RecordingScope)
    -> Option<super::system::recording::CoveredReplaySourceWitness>
{
    let manager = super::system::recording::RecordingManager::try_global()?.try_lock().ok()?;
    manager.covered_replay_source_witness(scope)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn qam_covered_replay_label(ms: u64) -> String {
    if ms >= 30_000 { return t!("Save last 30 seconds").to_owned(); }
    let seconds = qam_clip_seconds(ms);
    t!("Save last {seconds}s", seconds=seconds).to_string()
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn draw_qam_covered_replay_row(
    rows: &mut DrawerRows<'_>,
    gesture: &mut QamCoveredReplayGesture,
    key: Option<QamRecordingButtonKey>,
    ticket: std::time::Instant,
    savable_ms: u64,
    eligible: bool,
) -> bool {
    let label = qam_covered_replay_label(savable_ms);
    let label = label.as_str();
    let ctx = rows.ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let s = rows.s;
    let width = rows.span.span() + 2.0*steam_skin_panels::QAM_CONTENT_PAD_X*s;
    let (pad, icon_w, galley) = manual_caption_size(rows.ui.painter(), width, s, label);
    let h = (galley.size().y + 18.0*s).max(48.0*s);
    let rect = steam_qam_field_rect(rows, h/s);
    let full = manual_whole_row(rect, rows.clip, rows.ui.clip_rect());
    let key = key.map(|mut key| {
        key.rect = [rect.left(), rect.top(), rect.right(), rect.bottom()].map(f32::to_bits);
        key.replay_ms = Some(savable_ms);
        key
    });
    let spend_key = key.as_ref().map(|key| (key.session, ticket));
    let enabled = eligible && savable_ms > 0 && rows.active && rows.ui.is_enabled() && !ctx.will_discard()
        && gesture.can_accept(spend_key);
    let interactive = enabled && full.is_some() && rows.ui.is_visible();
    let armed = gesture.gate.observe(
        if interactive { key.clone() } else { None }, frame);
    // Like the manual row, expose offscreen geometry to Focus for scrolling,
    // but never an input hit until fully visible and independently presented.
    let hit = enabled.then(|| rows.focus.item(rows.ui, qa_id("recording-save-recent"), rect,
        full.unwrap_or(Rect::NOTHING), rows.place));
    let focused = hit.as_ref().is_some_and(|hit| hit.focused);
    let prior_focus = gesture.focused.as_ref().is_some_and(|(old, at)|
        Some(old) == key.as_ref() && at.checked_add(1) == Some(frame));
    if focused { rows.focus.hide_ring(); }
    let (pressed, down, released, origin, release) = rows.ui.input(|i| {
        let p = &i.pointer;
        (p.primary_pressed(), p.primary_down(), p.primary_released(), p.press_origin(), p.interact_pos())
    });
    let pointer_busy = pressed || down || released;
    let activated = hit.as_ref().is_some_and(|hit| hit.activated);
    let clicked = hit.as_ref().and_then(|hit| hit.response.as_ref()).is_some_and(|r| r.clicked());
    if !interactive || gesture.pointer.as_ref().is_some_and(|old| Some(old) != key.as_ref()) {
        gesture.pointer = None;
    }
    if pressed && interactive && armed && origin.is_some_and(|p| rect.contains(p)) {
        gesture.pointer = key.clone();
    }
    let pointer_ok = released && clicked && interactive && armed
        && release.is_some_and(|p| rect.contains(p)) && gesture.pointer.is_some()
        && gesture.pointer == key;
    if released { gesture.pointer = None; }
    // A that merely scrolls a clipped row into view is never the action.
    let pad_ok = !pointer_busy && activated && focused && prior_focus && interactive && armed;
    if interactive && focused {
        gesture.focused = key.clone().map(|key| (key, frame));
    } else {
        gesture.focused = None;
    }
    let accept = pointer_ok || pad_ok;
    if accept {
        gesture.gate.spend(frame);
        gesture.accepted = spend_key;
    } else if gesture.gate.presented(frame, interactive, !pointer_busy && !activated)
        || interactive && !armed && (released || activated)
    {
        ctx.request_repaint();
    }
    let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
    if visible.is_positive() {
        let palette = SteamSkinPalette::steam_deck_dark();
        let mut painter = rows.ui.painter().with_clip_rect(visible);
        if !enabled { painter.set_opacity(rows.ui.opacity() * 0.55); }
        if focused {
            steam_skin_panels::paint_qam_focused_surface(&painter, rect,
                paint::radius(rect.width().min(rect.height())*0.5), s);
        } else {
            steam_skin_panels::paint_qam_field_surface(&painter, rect, false, s);
        }
        paint::qa_record_control(&painter, rect, label);
        paint::line(&painter, pos2(rect.left()+pad, rect.center().y), Align2::LEFT_CENTER,
            icons::DOWNLOAD, w::font(19.0*s), palette.text_primary, icon_w);
        paint::line_galley(&painter,pos2(rect.left()+pad+icon_w,rect.center().y),
            Align2::LEFT_CENTER,label,galley,palette.text_primary);
    }
    accept
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReplayNavRowKey {
    receipt: crate::app::ReplayFeedbackKey,
    native: Option<crate::app::NativeReplayView>,
    drawer: u64,
    visit: u64,
    page: u64,
    viewport: egui::ViewportId,
    rect: [u32; 4],
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct ReplayNavGesture {
    gate: QamPresentedGate<ReplayNavRowKey>,
    pointer: Option<ReplayNavRowKey>,
    focused: Option<(ReplayNavRowKey, u64)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ReplayNavGesture {
    fn observe(&mut self, key: Option<ReplayNavRowKey>, frame: u64) -> bool {
        if key.is_none() || frame < self.gate.last_frame
            || frame > self.gate.last_frame.saturating_add(1)
            || self.pointer.is_some_and(|old| Some(old) != key)
            || self.focused.is_some_and(|(old, _)| Some(old) != key) {
            self.pointer = None;
            self.focused = None;
        }
        self.gate.observe(key, frame)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn draw_replay_navigation_row(rows: &mut DrawerRows<'_>, gesture: &mut ReplayNavGesture,
    mut key: ReplayNavRowKey, eligible: bool) -> bool {
    let label = t!("Media");
    let ctx = rows.ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let s = rows.s;
    let width = rows.span.span() + 2.0*steam_skin_panels::QAM_CONTENT_PAD_X*s;
    let (pad, icon_w, galley) = manual_caption_size(rows.ui.painter(), width, s, label);
    let rect = steam_qam_field_rect(rows, (galley.size().y + 18.0*s).max(48.0*s)/s);
    key.rect = [rect.left(), rect.top(), rect.right(), rect.bottom()].map(f32::to_bits);
    let full = manual_whole_row(rect, rows.clip, rows.ui.clip_rect());
    let enabled = eligible && rows.active && rows.ui.is_enabled() && !ctx.will_discard();
    let interactive = enabled && full.is_some() && rows.ui.is_visible();
    let armed = gesture.observe(interactive.then_some(key), frame);
    // Clipped rows may reveal/scroll but never activate.
    let hit = enabled.then(|| rows.focus.item(rows.ui, qa_id("recording-media-receipt"),
        rect, full.unwrap_or(Rect::NOTHING), rows.place));
    let focused = hit.as_ref().is_some_and(|hit| hit.focused);
    let prior_focus = gesture.focused.is_some_and(|(old, at)|
        old == key && at.checked_add(1) == Some(frame));
    if focused { rows.focus.hide_ring(); }
    let (pressed, down, released, origin, position) = rows.ui.input(|i| {
        let p = &i.pointer;
        (p.primary_pressed(), p.primary_down(), p.primary_released(), p.press_origin(), p.interact_pos())
    });
    let pointer_busy = pressed || down || released;
    let activated = hit.as_ref().is_some_and(|hit| hit.activated);
    let clicked = hit.as_ref().and_then(|hit| hit.response.as_ref()).is_some_and(|r| r.clicked());
    if pressed && interactive && armed && origin.is_some_and(|p| rect.contains(p)) {
        gesture.pointer = Some(key);
    }
    // A drag off, clipping, replacement or old release cannot carry intent.
    if !pointer_busy || down && position.is_none_or(|p| !rect.contains(p)) { gesture.pointer = None; }
    let pointer_ok = released && clicked && interactive && armed
        && position.is_some_and(|p| rect.contains(p)) && gesture.pointer == Some(key);
    if released { gesture.pointer = None; }
    let pad_ok = !pointer_busy && activated && focused && prior_focus && interactive && armed;
    gesture.focused = (interactive && focused).then_some((key, frame));
    let accept = pointer_ok || pad_ok;
    if accept { gesture.gate.spend(frame); }
    else if gesture.gate.presented(frame, interactive, !pointer_busy && !activated)
        || interactive && !armed && (released || activated) {
        ctx.request_repaint();
    }
    let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
    if visible.is_positive() {
        let palette = SteamSkinPalette::steam_deck_dark();
        let mut painter = rows.ui.painter().with_clip_rect(visible);
        if !enabled { painter.set_opacity(rows.ui.opacity() * 0.55); }
        if focused {
            steam_skin_panels::paint_qam_focused_surface(&painter, rect,
                paint::radius(rect.width().min(rect.height())*0.5), s);
        } else { steam_skin_panels::paint_qam_field_surface(&painter, rect, false, s); }
        paint::line(&painter, pos2(rect.left()+pad, rect.center().y), Align2::LEFT_CENTER,
            icons::IMAGE, w::font(19.0*s), palette.text_primary, icon_w);
        paint::line_galley(&painter,pos2(rect.left()+pad+icon_w,rect.center().y),
            Align2::LEFT_CENTER,label,galley,palette.text_primary);
    }
    accept
}

#[test]
fn w52_replay_media_gesture_never_rebinds_new_job_or_visit() {
    let mut key = ReplayNavRowKey {
        receipt: crate::app::ReplayFeedbackKey::new(11, 22, 33, 44, 55),
        native: None, drawer: 4, visit: 5, page: 6, viewport: egui::ViewportId::ROOT, rect: [1,2,3,4],
    };
    let mut gesture = ReplayNavGesture::default();
    assert!(!gesture.observe(Some(key), 10));
    assert!(gesture.gate.presented(10, true, true));
    assert!(gesture.observe(Some(key), 11));
    gesture.pointer = Some(key);
    gesture.focused = Some((key, 11));
    key.receipt = crate::app::ReplayFeedbackKey::new(11, 22, 33, 44, 56);
    assert!(!gesture.observe(Some(key), 12));
    assert!(gesture.pointer.is_none() && gesture.focused.is_none());
    assert!(gesture.gate.presented(12, true, true));
    assert!(gesture.observe(Some(key), 13));
    gesture.pointer = Some(key);
    key.rect[0] = 2;
    assert!(!gesture.observe(Some(key), 13));
    assert!(gesture.pointer.is_none());
    key.visit += 1;
    assert!(!gesture.observe(Some(key), 14));
    assert!(gesture.gate.presented(14, true, true));
    assert!(gesture.observe(Some(key), 15));
    gesture.pointer = Some(key);
    assert!(!gesture.observe(Some(key), 18)); // hidden frames break the press lease
    assert!(gesture.pointer.is_none());
    assert!(!gesture.observe(None, 19));
    let native = crate::app::NativeReplayView { instance: 8, input_epoch: 9,
        owner: 11, login: 12, launch_epoch: 44, app: 22, session: 33 };
    key.native = Some(native);
    assert!(!gesture.observe(Some(key), 20));
    assert!(gesture.gate.presented(20, true, true));
    assert!(gesture.observe(Some(key), 21));
    gesture.pointer = Some(key);
    gesture.focused = Some((key, 21));
    key.native = Some(crate::app::NativeReplayView { input_epoch: 10, ..native });
    assert!(!gesture.observe(Some(key), 22));
    assert!(gesture.pointer.is_none() && gesture.focused.is_none());
    assert!(gesture.gate.presented(22, true, true));
    assert!(gesture.observe(Some(key), 23));
    gesture.pointer = Some(key);
    key.native = None; // an ordinary launcher after exit is a new action scope
    assert!(!gesture.observe(Some(key), 24));
    assert!(gesture.pointer.is_none() && gesture.focused.is_none());
}

// An admitted save is independent from the capture/revoke toggle and the
// manual-tail discard review. No generic Saving state can create this target.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct QamSaveTarget {
    scope: RecordingScope,
    login: u64,
    job: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn qam_save_target(
    lifecycle: &crate::app::client_lifecycle::RecordingUiLifecycle,
    session: Option<QamRecordingSession>,
) -> Option<(QamSaveTarget, bool)> {
    let (launch, login) = session?;
    let (scope, job, requested) = lifecycle.pending_qam_save(launch, login)?;
    Some((QamSaveTarget { scope: scope.clone(), login, job }, requested))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct QamSaveCancelKey {
    target: QamSaveTarget,
    drawer: u64,
    visit: u64,
    page: u64,
    viewport: egui::ViewportId,
    configure: u64,
    rect: [u32; 4],
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Default)]
struct QamSaveCancelInput {
    pressed: bool,
    down: bool,
    released: bool,
    origin_inside: bool,
    position_inside: bool,
    clicked: bool,
    focused: bool,
    activated: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct QamSaveCancelGesture {
    gate: QamPresentedGate<QamSaveCancelKey>,
    pointer: Option<QamSaveCancelKey>,
    focused: Option<(QamSaveCancelKey, u64)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl QamSaveCancelGesture {
    fn step(&mut self, key: Option<QamSaveCancelKey>, frame: u64, input: QamSaveCancelInput)
        -> (bool, bool)
    {
        if key.is_none() || self.gate.scope != key || frame < self.gate.last_frame
            || frame > self.gate.last_frame.saturating_add(1) {
            self.pointer = None;
            self.focused = None;
        }
        let armed = self.gate.observe(key.clone(), frame);
        let Some(key) = key else { return (false, false); };
        let pointer_busy = input.pressed || input.down || input.released;
        let prior_focus = self.focused.as_ref().is_some_and(|(old, at)|
            old == &key && at.checked_add(1) == Some(frame));
        if input.pressed {
            self.pointer = (armed && input.origin_inside).then(|| key.clone());
        }
        if !pointer_busy || input.down && !input.position_inside {
            self.pointer = None;
        }
        let touch = input.released && input.clicked && armed && input.position_inside
            && self.pointer.as_ref() == Some(&key);
        if input.released { self.pointer = None; }
        let pad = !pointer_busy && input.activated && input.focused && prior_focus && armed;
        self.focused = input.focused.then(|| (key.clone(), frame));
        if touch || pad {
            self.gate.spend(frame);
            self.pointer = None;
            self.focused = None;
            return (true, true);
        }
        let repaint = self.gate.presented(frame, true, !pointer_busy && !input.activated)
            || !armed && (input.released || input.activated);
        (false, repaint)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn draw_qam_save_cancel_row(rows: &mut DrawerRows<'_>, gesture: &mut QamSaveCancelGesture,
    key: Option<QamSaveCancelKey>) -> Option<QamSaveCancelKey> {
    let label = t!("Cancel saving clip");
    let ctx = rows.ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let s = rows.s;
    let width = rows.span.span() + 2.0*steam_skin_panels::QAM_CONTENT_PAD_X*s;
    let (pad, icon_w, galley) = manual_caption_size(rows.ui.painter(), width, s, label);
    let rect = steam_qam_field_rect(rows, (galley.size().y + 18.0*s).max(48.0*s)/s);
    let full = manual_whole_row(rect, rows.clip, rows.ui.clip_rect());
    let enabled = key.is_some() && rows.active && rows.ui.is_enabled() && !ctx.will_discard();
    let key = key.map(|mut key| {
        key.rect = [rect.left(), rect.top(), rect.right(), rect.bottom()].map(f32::to_bits);
        key
    });
    let interactive = enabled && full.is_some() && rows.ui.is_visible();
    // Like the other native recording rows, clipped geometry is focus-reveal
    // only, never a click or A action.
    let hit = enabled.then(|| rows.focus.item(rows.ui, qa_id("recording-cancel-save-job"),
        rect, full.unwrap_or(Rect::NOTHING), rows.place));
    let focused = hit.as_ref().is_some_and(|hit| hit.focused);
    if focused { rows.focus.hide_ring(); }
    let mut input = rows.ui.input(|i| {
        let p = &i.pointer;
        QamSaveCancelInput {
            pressed: p.primary_pressed(), down: p.primary_down(), released: p.primary_released(),
            origin_inside: p.press_origin().is_some_and(|pos| rect.contains(pos)),
            position_inside: p.interact_pos().is_some_and(|pos| rect.contains(pos)),
            ..Default::default()
        }
    });
    input.focused = focused;
    input.activated = hit.as_ref().is_some_and(|hit| hit.activated);
    input.clicked = hit.as_ref().and_then(|hit| hit.response.as_ref()).is_some_and(|r| r.clicked());
    let (accepted, repaint) = gesture.step(if interactive { key.clone() } else { None }, frame, input);
    if repaint { ctx.request_repaint(); }
    let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
    if visible.is_positive() {
        let palette = SteamSkinPalette::steam_deck_dark();
        let mut painter = rows.ui.painter().with_clip_rect(visible);
        if !enabled { painter.set_opacity(rows.ui.opacity()*0.55); }
        if focused {
            steam_skin_panels::paint_qam_focused_surface(&painter, rect,
                paint::radius(rect.width().min(rect.height())*0.5), s);
        } else {
            steam_skin_panels::paint_qam_field_surface(&painter, rect, false, s);
        }
        paint::qa_record_control(&painter, rect, label);
        paint::line(&painter, pos2(rect.left()+pad, rect.center().y),
            Align2::LEFT_CENTER, icons::X, w::font(19.0*s), palette.text_primary, icon_w);
        paint::line_galley(&painter, pos2(rect.left()+pad+icon_w, rect.center().y),
            Align2::LEFT_CENTER, label, galley, palette.text_primary);
    }
    if accepted { key } else { None }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn qam_save_cancel_scene(app: &crate::app::SteamApp, bp: &BigPicture, ctx: &egui::Context,
    target: &QamSaveTarget, eligible: bool) -> Option<u64> {
    // This is an input fence for the live native drawer, not a new recording
    // grant. The backend separately checks the permit and output at commit.
    if !eligible || !bp.active || !bp.in_game_normal_play() || !bp.is_steam_skin()
        || bp.playback != super::Playback::Steam(target.scope.app_id) || bp.menu.is_some()
        || bp.chat_input_blocked || bp.recording_drawer_blocked()
        || bp.focus_arbitrator.active_layer() != super::focus_arbitrator::ForegroundLayer::RightQam
        || super::recording_private_cover(app, bp)
        || super::settings::quick_chat_host::private_surface(bp, ctx)
        || app.overlay.recording_covers_game() || !crate::odin_session::is_drm_session()
        || !super::handoff::focused(ctx) || ctx.will_discard() || ctx.current_pass_index() != 0
    { return None; }
    super::qam_visible_configure_generation(ctx, true).filter(|generation| *generation != 0)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn qam_save_job_phase(target: &QamSaveTarget) -> Option<super::system::recording::SaveJobPhase> {
    let manager = super::system::recording::RecordingManager::try_global()?.try_lock().ok()?;
    manager.try_qam_save_job_phase(&target.scope, target.job)
}

#[test]
fn w52_qam_save_cancel_pending_projection_and_foreground_gesture_are_exact() {
    use crate::app::client_lifecycle::{RecordingUiLifecycle, identity};
    let scope = RecordingScope { account: 4, app_id: 5, session: 6, output: "fixture-output".into() };
    let session = Some((identity(&scope), 7));
    let mut lifecycle = RecordingUiLifecycle::default();
    lifecycle.bind_session(Some(4),7,Some(identity(&scope)));
    lifecycle.observe(&scope);
    assert!(qam_save_target(&lifecycle,session).is_none()); // generic Saving never means a job
    lifecycle.record_recent_admission(scope.clone(), 8, false);
    assert!(qam_save_target(&lifecycle,None).is_none());
    assert!(qam_save_target(&lifecycle,Some((identity(&scope),9))).is_none());
    let (target, requested) = qam_save_target(&lifecycle,session).unwrap();
    assert!(!requested);
    assert_eq!(target.scope, scope);
    assert_eq!(target.job,8);
    let key = QamSaveCancelKey { target, drawer: 10, visit: 11, page: 12,
        viewport: egui::ViewportId::ROOT, configure: 13, rect: [1,2,3,4] };
    let neutral = QamSaveCancelInput { focused: true, ..Default::default() };
    let press = QamSaveCancelInput { pressed: true, down: true, origin_inside: true, position_inside: true, ..neutral };
    let release = QamSaveCancelInput { released: true, clicked: true, position_inside: true, ..neutral };
    let activate = QamSaveCancelInput { activated: true, ..neutral };
    for change in 0..11 {
        let mut successor = key.clone();
        match change {
            0 => successor.target.job += 1,
            1 => successor.target.login += 1,
            2 => successor.target.scope.account += 1,
            3 => successor.target.scope.app_id += 1,
            4 => successor.target.scope.session += 1,
            5 => successor.target.scope.output.push_str("-new"),
            6 => successor.drawer += 1,
            7 => successor.visit += 1,
            8 => successor.page += 1,
            9 => successor.configure += 1,
            _ => successor.rect[0] += 1,
        }
        let mut g = QamSaveCancelGesture::default();
        assert_eq!(g.step(Some(key.clone()),10,neutral),(false,true));
        assert!(!g.step(Some(key.clone()),11,press).0);
        assert!(!g.step(Some(successor.clone()),12,release).0, "stale touch change {change}");
        assert!(!g.step(Some(successor.clone()),13,activate).0, "stale A change {change}");
        assert!(g.step(Some(successor.clone()),14,neutral).1);
        assert!(g.step(Some(successor.clone()),15,activate).0);
        assert!(!g.step(Some(successor),15,activate).0); // repeated pass
    }
}

#[test]
fn w52_qam_save_cancel_fences_clip_drag_hidden_pass_and_first_focus() {
    let key = QamSaveCancelKey {
        target: QamSaveTarget {
            scope: RecordingScope { account: 1, app_id: 2, session: 3, output: "fixture".into() },
            login: 4, job: 5,
        },
        drawer: 6, visit: 7, page: 8, viewport: egui::ViewportId::ROOT, configure: 9, rect: [1,2,3,4],
    };
    let neutral = QamSaveCancelInput { focused: true,..Default::default() };
    let activate = QamSaveCancelInput { activated:true,..neutral };
    let press = QamSaveCancelInput { pressed:true,down:true,origin_inside:true,position_inside:true,..neutral };
    let release = QamSaveCancelInput { released:true,clicked:true,position_inside:true,..neutral };
    let mut g = QamSaveCancelGesture::default();
    assert!(!g.step(None,1,activate).0); // clipped reveal only
    assert!(!g.step(Some(key.clone()),2,activate).0); // newly visible focus cannot cancel
    assert!(g.step(Some(key.clone()),3,neutral).1);
    assert!(!g.step(Some(key.clone()),4,press).0);
    let drag_out = QamSaveCancelInput { down:true,position_inside:false,..neutral };
    assert!(!g.step(Some(key.clone()),5,drag_out).0);
    assert!(!g.step(Some(key.clone()),6,release).0);
    assert!(!g.step(Some(key.clone()),7,press).0);
    assert!(!g.step(None,8,neutral).0); // cover/clip
    assert!(!g.step(Some(key.clone()),9,release).0);
    assert!(g.step(Some(key.clone()),10,neutral).1);
    assert!(!g.step(Some(key.clone()),11,press).0);
    assert!(g.step(Some(key.clone()),12,release).0);
    assert!(!g.step(Some(key.clone()),12,release).0);
    assert!(!g.step(Some(key.clone()),14,activate).0); // missed frame retires
    assert!(g.step(Some(key.clone()),15,neutral).1);
    assert!(g.step(Some(key),16,activate).0);
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct SteamQamRecording {
    toggle: QamPresentedGate<QamRecordingButtonKey>,
    cancel: QamPresentedGate<QamRecordingButtonKey>,
    confirm: QamPresentedGate<QamRecordingButtonKey>,
    confirm_manual_key: QamPresentedGate<QamRecordingButtonKey>,
    manual_key_origin: Option<(u64,u64,u64,egui::ViewportId)>,
    replay: QamCoveredReplayGesture,
    replay_nav: ReplayNavGesture,
    save_cancel: QamSaveCancelGesture,
    save_cancel_rejected: Option<QamSaveTarget>,
    replay_notice: Option<(QamRecordingSession, std::time::Instant,
        Option<crate::app::client_lifecycle::RecentRecordingState>, &'static str)>,
    review: Option<SteamQamRecordingReview>,
    notice: Option<(RecordingScope, u64, Option<crate::app::client_lifecycle::RecentRecordingState>, &'static str)>,
    manual: QamManualUi,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn register_qam_recording_reveal(rows: &mut DrawerRows<'_>, key: &'static str,
    rect: Rect, eligible: bool, full: bool) {
    if eligible && !full && rows.ui.is_enabled() && !rows.ui.ctx().will_discard() {
        // Geometry for focus/scroll only. No visible hit, response or intent.
        let hit = rows.focus.item(rows.ui,qa_id(key),rect,Rect::NOTHING,rows.place);
        if hit.focused { rows.focus.hide_ring(); }
        if hit.activated { rows.ui.ctx().request_repaint(); }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl SteamQamRecording {
    fn cancel_review(&mut self, app: &mut crate::app::SteamApp) {
        self.review = None;
        self.manual_key_origin=None;
        self.manual.clear_input();
        self.toggle = QamPresentedGate::default();
        self.cancel = QamPresentedGate::default();
        self.confirm = QamPresentedGate::default(); self.confirm_manual_key=QamPresentedGate::default();
        self.replay.retire_presentation();
        self.replay_nav = ReplayNavGesture::default();
        self.save_cancel = QamSaveCancelGesture::default();
        self.save_cancel_rejected = None;
        self.replay_notice = None;
        if app.recording_ui.is_reviewing(crate::app::client_lifecycle::RecordingSurface::QuickAccess) {
            app.recording_ui.cancel_unconfirmed();
        }
    }

    fn show(&mut self, rows: &mut DrawerRows<'_>, bp: &mut BigPicture, f: &mut Frame<'_>,
        action_free: bool, drawer: u64, visit: u64) -> bool {
        use crate::app::client_lifecycle::{RecordingSurface, RecentRecordingState};
        use super::{RecordingUiAction, qam_recording_controls_or_unknown, request_recording_control};

        let surface = RecordingSurface::QuickAccess;
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let page_epoch = bp.page_focus_epoch;
        let now = f.now;
        let session = qam_recording_session(f.app);
        let launch = session.map(|(launch, _)| launch);
        let target = f.app.recording_ui.target(launch).cloned();
        let owns_input = rows.active && rows.ui.is_enabled() && super::handoff::focused(&ctx);
        if !owns_input || self.review.as_ref().is_some_and(|review| {
            target.as_ref() != Some(&review.scope) || page_epoch != review.page_epoch
                || !now.is_finite() || now >= review.deadline
        }) {
            self.cancel_review(f.app);
        }
        let (control, readback) = qam_recording_controls_or_unknown(f.app);
        let info = qam_recording_info(&control, session.is_some());
        let replay_ticket = qam_covered_replay_ticket(&control,
            session.is_some() && bp.in_game_normal_play());
        if self.replay_notice.as_ref().is_some_and(|(shown, ticket, prior, _)|
            Some(*shown) != session || *prior != info.recent
                || control.mode != RecordingMode::Background || control.manual_ticket.is_some()
                || control.reviewing || control.awaiting_return || control.review_elsewhere
                || replay_ticket.is_some_and(|current| current != *ticket))
        {
            self.replay_notice = None;
        }
        if self.notice.as_ref().is_some_and(|(scope, login, prior, _)| target.as_ref() != Some(scope)
            || *login != f.app.state.launch_epoch || *prior != info.recent) {
            self.notice = None;
        }
        let recording = QamRecordingToggle::observed_recording(&control);
        let saving = info.recent == Some(RecentRecordingState::Saving);
        let mut unavailable = if f.app.demo || f.app.exiting {
            Some(t!("Unavailable"))
        } else if f.app.state.playing.is_none() {
            Some(t!("Start a game first"))
        } else if launch.is_none() {
            Some(t!("Recording scope changed or expired"))
        } else if saving {
            Some(t!("Saving recording clip…"))
        } else if control.manual_ticket.is_some() || replay_ticket.is_some() {
            None // a sealed tail is independent of a new capture observation
        } else if readback.is_none() || target.is_none() {
            Some(t!("Checking recording support"))
        } else if control.mode == RecordingMode::Off {
            Some(t!("Enable recording in Settings first"))
        } else if let Some(RecordingState::Unavailable { reason }) = &control.state {
            Some(*reason)
        } else if !recording {
            readback.and_then(Result::err)
        } else {
            None
        };
        let eligible = owns_input && action_free && !bp.recording_drawer_blocked() && !ctx.will_discard()
            && session.is_some();
        let manual_key = control.manual_ticket.filter(|_| control.mode == RecordingMode::Manual
            && !control.reviewing && !control.awaiting_return && !control.review_elsewhere)
            .and_then(|ticket| f.app.recording_ui.sealed_manual(launch, std::time::Instant::now())
                .filter(|(_, observed)| *observed == ticket)
                .map(|(scope, _)| QamManualKey { scope: scope.clone(), ticket, login: f.app.state.launch_epoch,
                    drawer, visit, page: page_epoch, viewport: ctx.viewport_id() }));
        if control.manual_ticket.is_some() && manual_key.is_none()
            && !(control.reviewing || control.awaiting_return || control.review_elsewhere)
            && unavailable.is_none() {
            unavailable = Some(t!("Recording scope changed or expired"));
        }
        self.manual.observe(manual_key, eligible, now);
        let ready_to_confirm = self.review.as_ref().is_some_and(|review| {
            target.as_ref().is_some_and(|scope| review.current(scope, page_epoch, frame, now))
        });
        let manual_key_origin=(drawer,visit,page_epoch,ctx.viewport_id());
        let current_key_review=self.manual_key_origin==Some(manual_key_origin);
        let button_key = |action| session.map(|session| QamRecordingButtonKey {
            session, target: target.clone(), action, toggle: None, replay_ms: None,
            review_flags: (control.reviewing, control.awaiting_return, control.review_elsewhere),
            drawer, visit, page: page_epoch, viewport: ctx.viewport_id(), rect: [0; 4],
        });
        fn draw(rows: &mut DrawerRows<'_>, key: &'static str, icon: &str, title: &str, detail: &str,
            eligible: bool, gate: &mut QamPresentedGate<QamRecordingButtonKey>,
            mut intent: Option<QamRecordingButtonKey>) -> bool
        {
            let s = rows.s;
            let width = rows.span.span()+2.0*steam_skin_panels::QAM_CONTENT_PAD_X*s;
            let height = quick_settings::recording_button_height(rows.ui.painter(),width,s,icon,title,detail);
            let rect = steam_qam_field_rect(rows, height/s);
            let full = manual_whole_row(rect, rows.clip, rows.ui.clip_rect()).is_some();
            let ctx = rows.ui.ctx().clone();
            let frame = ctx.cumulative_frame_nr();
            let visible = eligible && full && rows.ui.is_enabled() && rows.ui.is_visible()
                && !ctx.will_discard();
            if let Some(intent) = &mut intent {
                intent.rect = [rect.left(), rect.top(), rect.right(), rect.bottom()].map(f32::to_bits);
            }
            let armed = gate.observe(if visible { intent } else { None }, frame);
            // Offscreen eligible actions must still be discoverable with the
            // D-pad. Register geometry only; an A to reveal it is discarded.
            register_qam_recording_reveal(rows,key,rect,eligible,full);
            // Only the completely visible action painter can emit a press.
            let pressed = quick_settings::draw_recording_button(rows.ui, rows.focus, rect, rows.clip,
                rows.s, rows.place, key, icon, title, detail, visible);
            if pressed && armed {
                gate.spend(frame);
                return true;
            }
            let (neutral, released) = rows.ui.input(|i| (
                !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released(),
                i.pointer.any_released(),
            ));
            if gate.presented(frame, visible, neutral && !pressed)
                || visible && !armed && (released || pressed)
            {
                ctx.request_repaint();
            }
            false
        }

        rows.separator();
        section_caption(rows, true, &SteamSkinPalette::steam_deck_dark(), t!("Game Recording"));
        let mut intent = None;
        let mut explicit_manual_stop = None;
        let mut manual_ui_consumed = false;
        let manual_current = self.manual.key.clone();
        // A real result is separate from the request admission. Never label
        // the accepted SaveManual or cancellation CAS as a terminal receipt.
        use super::system::recording::SaveJobPhase;
        let pending = qam_save_target(&f.app.recording_ui, session).filter(|_| saving);
        let phase = pending.as_ref().and_then(|(target, _)| qam_save_job_phase(target));
        let cancelling = pending.as_ref().is_some_and(|(_, requested)| *requested)
            || phase == Some(SaveJobPhase::Cancelling);
        if self.save_cancel_rejected.as_ref().is_some_and(|old|
            pending.as_ref().is_none_or(|(target, _)| target != old)) || cancelling {
            self.save_cancel_rejected = None;
        }
        if cancelling {
            draw_qam_recording_note(rows, t!("Cancelling recording save…"));
        } else {
            draw_qam_recording_receipt(rows, info);
        }
        let save_cancel_intent = if phase.is_some_and(SaveJobPhase::can_cancel) && !cancelling {
            let key = pending.as_ref().and_then(|(target, _)| {
                let configure = qam_save_cancel_scene(f.app, bp, &ctx, target, eligible
                    && !(control.reviewing || control.awaiting_return || control.review_elsewhere))?;
                Some(QamSaveCancelKey {
                    target: target.clone(), drawer, visit, page: page_epoch,
                    viewport: ctx.viewport_id(), configure, rect: [0; 4],
                })
            });
            draw_qam_save_cancel_row(rows, &mut self.save_cancel, key)
        } else {
            self.save_cancel = QamSaveCancelGesture::default();
            None
        };
        if pending.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if self.save_cancel_rejected.is_some() {
            draw_qam_recording_note(rows, t!("Save cancellation was not accepted"));
        }
        let eligible = eligible && save_cancel_intent.is_none();
        // The HUD remains passive. A live native QAM may offer its own row only
        // after its actual original completion card was fully painted and the
        // owning native layer received Ready. The existing ordinary launcher
        // same-exit route remains independent of a native view.
        let native = super::odin::native_replay_offer(&ctx, bp, f.app)
            .and_then(|(view, key, at)| f.app.native_replay_navigation(at)
                .filter(|proof| proof.key == key)
                .map(|proof| (proof.key, proof.asset.duration_ms, Some(view))));
        let nav = native.or_else(|| bp.replay_navigation_launcher(f.app, &ctx).then(||
            f.app.replay_navigation().map(|proof| (proof.key, proof.asset.duration_ms, None))).flatten());
        if let Some((receipt, duration_ms, native)) = nav {
            let seconds = qam_clip_seconds(duration_ms);
            draw_qam_recording_note(rows, &t!("Clip saved locally ({seconds}s)", seconds = seconds));
            let key = ReplayNavRowKey { receipt, native, drawer, visit, page: page_epoch,
                viewport: ctx.viewport_id(), rect: [0;4] };
            let nav_eligible = owns_input && action_free && save_cancel_intent.is_none() && !control.reviewing
                && !control.awaiting_return && !control.review_elsewhere
                && bp.focus_arbitrator.active_layer() == super::focus_arbitrator::ForegroundLayer::RightQam;
            if draw_replay_navigation_row(rows, &mut self.replay_nav, key, nav_eligible) {
                // Revalidate current receipt and exact owning destination at
                // the commit edge, never use a stale label or passive popup.
                let opened = nav_eligible && page_epoch == bp.page_focus_epoch
                    && match native {
                        Some(view) => super::screens::media::open_native_replay_media(bp, f, &ctx, receipt, view),
                        None => super::screens::media::open_replay_media(bp, f, &ctx, receipt),
                    };
                if opened {
                    rows.focus.take_press();
                    play_sound(&ctx, bp, f, Cue::Confirm);
                    return true;
                }
                rows.focus.take_press();
                ctx.request_repaint();
                return true;
            }
        } else { self.replay_nav = ReplayNavGesture::default(); }
        if control.reviewing || control.awaiting_return || control.review_elsewhere {
            if control.awaiting_return {
                rows.note(if f.app.recording_ui.awaiting_manual_key(){
                    t!("Return to the game and press Guide + View within 20 seconds to start. Once recording is active, press again to stop and save.")
                }else{t!("Return to the game to start recording")});
            }
            if control.reviewing {
                rows.note(t!("Record only this game, without audio"));
                if let Some(name) = control.app_id.and_then(|id| f.app.state.app_name(id)) { rows.note(name); }
            }
            self.toggle = QamPresentedGate::default();
            let cancelled = draw(rows, "recording-cancel", icons::X, t!("Cancel"), "", eligible,
                &mut self.cancel, button_key(RecordingUiAction::Cancel));
            let confirmed = control.reviewing && draw(rows, "recording-confirm", icons::CHECK,
                t!("Allow video recording for this game"), "", eligible && ready_to_confirm
                    && readback.is_some_and(|ready| ready.is_ok())
                    && matches!(&control.state, Some(RecordingState::Idle)) && !cancelled,
                &mut self.confirm, button_key(RecordingUiAction::Confirm));
            let confirmed_manual_key=if control.reviewing && control.mode==RecordingMode::Manual{
                draw(rows,"recording-confirm-manual-key",icons::CHECK,
                    t!("Allow this video segment with Guide + View"),
                    t!("Return within 20 seconds. Press to start; once recording is active, press again to stop and save."),
                    eligible && ready_to_confirm && current_key_review && readback.is_some_and(|ready|ready.is_ok())
                        && matches!(&control.state,Some(RecordingState::Idle)) && !cancelled && !confirmed,
                    &mut self.confirm_manual_key,button_key(RecordingUiAction::ConfirmManualKey))
            }else{self.confirm_manual_key=QamPresentedGate::default();false};
            if !control.reviewing { self.confirm = QamPresentedGate::default(); self.confirm_manual_key=QamPresentedGate::default(); }
            if cancelled { intent = Some(RecordingUiAction::Cancel); }
            else if confirmed { intent = Some(RecordingUiAction::Confirm); }
            else if confirmed_manual_key { intent=Some(RecordingUiAction::ConfirmManualKey); }
        } else if let Some(manual) = manual_current.as_ref() {
            self.toggle = QamPresentedGate::default();
            self.cancel = QamPresentedGate::default();
            self.confirm = QamPresentedGate::default(); self.confirm_manual_key=QamPresentedGate::default();
            draw_qam_recording_note(rows,manual_text(ManualText::Stopped));
            if let Some(name) = f.app.state.app_name(manual.scope.app_id) { rows.note(name); }
            if let Some(reason) = self.manual.error { draw_qam_recording_note(rows,i18n::tr(reason)); }
            if self.manual.review.is_some() {
                draw_qam_recording_note(rows,manual_text(ManualText::Confirm));
                let cancel = draw_manual_recording_row(rows, &mut self.manual, QamManualRow::Cancel,
                    icons::X, t!("Cancel"), eligible, false, now);
                let confirm = draw_manual_recording_row(rows, &mut self.manual, QamManualRow::ConfirmDiscard,
                    icons::X, manual_text(ManualText::Discard), eligible && !cancel, true, now);
                if cancel {
                    if let Some(id) = self.manual.cancel_review() { rows.focus.redirect_direction(id); }
                    manual_ui_consumed = true;
                } else if confirm {
                    self.manual.clear_input();
                    intent = Some(RecordingUiAction::DiscardManual(manual.ticket));
                }
            } else {
                let save = draw_manual_recording_row(rows, &mut self.manual, QamManualRow::Save,
                    icons::DOWNLOAD, manual_text(ManualText::Save), eligible, false, now);
                let discard = draw_manual_recording_row(rows, &mut self.manual, QamManualRow::AskDiscard,
                    icons::X, manual_text(ManualText::Discard), eligible && !save, true, now);
                if save {
                    intent = Some(RecordingUiAction::SaveManual(manual.ticket));
                } else if discard {
                    self.manual.open_review(frame, now);
                    rows.focus.redirect_direction(manual.id(QamManualRow::Cancel, Some(frame)));
                    manual_ui_consumed = true;
                }
            }
        } else {
            let toggle = QamRecordingToggle::from_readback(&control);
            let icon = if control.can_revoke { icons::STOP } else { icons::PLAY };
            let label = toggle.label();
            let badge = if recording {
                format!("{} · {}:{:02}", t!("Recording active"), control.elapsed / 60, control.elapsed % 60)
            } else { String::new() };
            self.cancel = QamPresentedGate::default();
            self.confirm = QamPresentedGate::default(); self.confirm_manual_key=QamPresentedGate::default();
            let action = if control.can_revoke { RecordingUiAction::Revoke } else { RecordingUiAction::Review };
            let intent_key = button_key(action).map(|mut key| {
                key.toggle = Some(toggle);
                key
            });
            let stop_witness = intent_key.as_ref().and_then(QamRecordingButtonKey::manual_stop_witness)
                .map(|(scope, login)| (scope.clone(), login));
            let pressed = draw(rows, "recording-toggle", icon, label, &badge, eligible &&
                (control.can_revoke || control.can_review && unavailable.is_none()),
                &mut self.toggle, intent_key);
            if pressed {
                explicit_manual_stop = stop_witness;
                intent = Some(action);
            }
        }
        if manual_current.is_none() {
            if !saving {
                if let Some(reason) = unavailable { draw_qam_recording_note(rows,i18n::tr(reason)); }
            }
            if let (Some(ticket),Some(savable_ms)) = (replay_ticket,control.savable_ms) {
                // Stable row/focus, but the presentation lease includes the
                // exact ticket, session, scope, drawer visit and actual rect.
                // The existing toggle/consent action wins any shared edge.
                let action = RecordingUiAction::SaveCoveredReplay(ticket);
                if draw_qam_covered_replay_row(rows, &mut self.replay, button_key(action),
                    ticket, savable_ms, eligible && intent.is_none())
                {
                    intent = Some(action);
                }
            } else {
                self.replay.retire_presentation();
                if info.replay_help {
                    if session.is_some() && bp.in_game_normal_play() && unavailable.is_none() {
                        draw_qam_recording_note(rows,t!("No authorized review content"));
                    }
                    draw_qam_replay_help(rows, true);
                }
            }
        } else {
            self.replay.retire_presentation();
        }
        if let Some((_, _, _, why)) = self.replay_notice.as_ref() { draw_qam_recording_note(rows,i18n::tr(*why)); }
        if let Some((_, _, _, why)) = self.notice.as_ref() { draw_qam_recording_note(rows,i18n::tr(*why)); }
        if let Some(key) = save_cancel_intent {
            // The exact current scope and visible native configure are checked
            // again; no replacement/next row can inherit the accepted gesture.
            let current = qam_recording_session(f.app);
            let shown = &key.target;
            let same = key.drawer == drawer && key.visit == visit
                && key.page == bp.page_focus_epoch && key.viewport == ctx.viewport_id()
                && qam_save_cancel_scene(f.app, bp, &ctx, shown, owns_input && action_free)
                    == Some(key.configure)
                && qam_save_target(&f.app.recording_ui, current).as_ref()
                    .is_some_and(|(target, requested)| target == shown && !requested)
                && !f.app.recording_ui.has_review();
            let accepted = same && current.is_some_and(|(launch, login)|
                f.app.recording_ui.request_qam_save_cancel(launch, login, &shown.scope, shown.job, || {
                    super::system::recording::RecordingManager::try_global()
                        .and_then(|global| global.try_lock().ok())
                        .is_some_and(|manager| manager.try_cancel_qam_save_job(&shown.scope, shown.job))
                }));
            // A denied CAS may mean publication already won. Never convert it
            // to cancellation or a save failure. Scope the short refusal only
            // to the still-current job; the matching terminal always wins.
            self.save_cancel_rejected = (!accepted && same).then(|| shown.clone());
            self.save_cancel = QamSaveCancelGesture::default();
            rows.focus.take_press();
            if accepted { play_sound(&ctx, bp, f, Cue::Confirm); }
            ctx.request_repaint();
            return true;
        }
        if manual_ui_consumed {
            self.replay.retire_presentation();
            rows.focus.take_press();
            ctx.request_repaint();
            return true;
        }
        if let Some(intent) = intent {
            let mut replay_dispatch = None;
            if let RecordingUiAction::SaveCoveredReplay(ticket) = intent {
                // Re-observe rather than promoting the displayed snapshot or
                // a stale pointer/controller edge to a current save authority.
                let current_session = qam_recording_session(f.app);
                let current_target = f.app.recording_ui.target(current_session.map(|(launch, _)| launch));
                let (current, _) = qam_recording_controls_or_unknown(f.app);
                let current_game = eligible && bp.in_game_normal_play()
                    && !bp.recording_drawer_blocked() && !ctx.will_discard()
                    && super::handoff::focused(&ctx) && page_epoch == bp.page_focus_epoch
                    && current_session == session && current_target == target.as_ref();
                if qam_covered_replay_ticket(&current, current_game) != Some(ticket)
                    || current.savable_ms != control.savable_ms {
                    // This input did not reach ROOT; discard its input edge,
                    // not the still-unconsumed source ticket.
                    self.replay.retire_presentation();
                    self.replay_notice = session.map(|shown| (shown, ticket, info.recent, "Recording scope changed or expired"));
                    ctx.request_repaint();
                    return true;
                }
                let Some((shown, scope, witness)) = current_session.zip(current_target)
                    .and_then(|(shown, scope)| qam_covered_replay_source_witness(scope)
                        .map(|witness| (shown, scope.clone(), witness)))
                else {
                    // No ROOT call has happened; do not consume the ticket.
                    self.replay.retire_presentation();
                    self.replay_notice = session.map(|shown| (shown, ticket, info.recent, "Recording scope changed or expired"));
                    ctx.request_repaint();
                    return true;
                };
                if !self.replay.begin_dispatch((shown, ticket)) {
                    self.replay.retire_presentation();
                    ctx.request_repaint();
                    return true;
                }
                replay_dispatch = Some((shown, scope, witness));
            }
            if matches!(intent, RecordingUiAction::SaveManual(_) | RecordingUiAction::DiscardManual(_)) {
                // Revalidate the sealed original output/game/ticket immediately
                // at dispatch; the root also checks mode, manager and session.
                let current = super::recording_identity(f.app);
                let same = manual_current.as_ref().is_some_and(|k|
                    k.login == f.app.state.launch_epoch && k.page == bp.page_focus_epoch
                    && f.app.recording_ui.sealed_manual(current, std::time::Instant::now())
                        .is_some_and(|(scope, ticket)| *scope == k.scope && ticket == k.ticket));
                if !same {
                    self.manual.clear_input();
                    self.manual.error = Some("Manual recording ticket expired or changed");
                    ctx.request_repaint();
                    return true;
                }
            }
            // Revalidate only the extra manual-close feedback. If the witness
            // is no longer current this remains the original generic control.
            let explicit_manual_stop = explicit_manual_stop.filter(|(scope, login)| {
                let current = qam_recording_session(f.app);
                eligible && page_epoch == bp.page_focus_epoch
                    && !bp.recording_drawer_blocked() && !ctx.will_discard()
                    && super::handoff::focused(&ctx)
                    && !super::recording_private_cover(f.app, bp)
                    && !super::settings::quick_chat_host::private_surface(bp, &ctx)
                    && current == session && *login == f.app.state.launch_epoch
                    && f.app.recording_ui.target(current.map(|(launch, _)| launch)) == Some(scope)
            });
            let result = match (intent, explicit_manual_stop.as_ref()) {
                (RecordingUiAction::ConfirmManualKey,_) => {
                    // Revalidate the currently settled QAM review/visit; no
                    // generic confirmation or audio permission on failure.
                    if eligible && current_key_review && page_epoch==bp.page_focus_epoch && qam_recording_session(f.app)==session
                        && target.as_ref().is_some_and(|scope|f.app.recording_ui.target(launch)==Some(scope))
                        && self.review.as_ref().is_some_and(|review|target.as_ref().is_some_and(|scope|
                            review.current(scope,page_epoch,frame,now))){
                        super::request_qam_manual_key(f.app,bp,&ctx)
                    }else{Err("Recording scope changed or expired")}
                }
                (RecordingUiAction::Revoke, Some((scope, login))) =>
                    super::request_qam_stop_and_save(f.app, scope, *login),
                // The real native draw temporarily owns BigPicture outside
                // SteamApp. Only this fresh gesture has the live bp/ctx.
                (RecordingUiAction::SaveCoveredReplay(ticket), _) =>
                    super::request_qam_covered_replay(f.app, bp, &ctx, ticket),
                _ => request_recording_control(f.app, surface, intent),
            };
            match result {
                Ok(()) => {
                    self.review = if intent == RecordingUiAction::Review {
                        target.map(|scope| SteamQamRecordingReview { scope, page_epoch, frame, deadline: now + 10.0 })
                    } else { None };
                    self.manual_key_origin=if self.review.is_some(){Some(manual_key_origin)}else{None};
                    self.notice = None;
                    if matches!(intent, RecordingUiAction::SaveCoveredReplay(_)) {
                        // Admission is not a successful publication. Only the
                        // matching ROOT recent-job receipt can say saved.
                        self.replay_notice = None;
                    }
                    if matches!(intent, RecordingUiAction::SaveManual(_) | RecordingUiAction::DiscardManual(_)) {
                        self.manual.spent = true;
                        self.manual.error = None;
                        self.manual.clear_input();
                        if matches!(intent, RecordingUiAction::DiscardManual(_)) {
                            // Root performs and verifies discard synchronously.
                            f.actions.push(Action::Toast(manual_text(ManualText::Discarded).into()));
                        }
                    }
                    play_sound(&ctx, bp, f, Cue::Confirm);
                }
                Err(reason) => {
                    if matches!(intent, RecordingUiAction::SaveManual(_) | RecordingUiAction::DiscardManual(_)) {
                        self.manual.error = Some(reason);
                    } else if let RecordingUiAction::SaveCoveredReplay(ticket) = intent {
                        // An error alone is ambiguous. Only the exact current
                        // session/ticket AND the same retained manager source
                        // prove that the request never crossed the handoff.
                        if let Some((shown, scope, before)) = replay_dispatch.as_ref() {
                            let current = qam_recording_session(f.app);
                            let same = current == Some(*shown)
                                && f.app.recording_ui.replay_scope_for_ticket(
                                    current.map(|(launch, _)| launch), ticket, std::time::Instant::now()) == Some(scope)
                                && qam_covered_replay_source_witness(scope)
                                    .is_some_and(|after| before.same_source(&after));
                            if same {
                                self.replay.release_proven_no_dispatch((*shown, ticket));
                            }
                        }
                        self.replay_notice = session.map(|shown| (shown, ticket, info.recent, reason));
                    } else {
                        self.notice = target.map(|scope| (scope, f.app.state.launch_epoch, info.recent, reason));
                    }
                }
            }
            ctx.request_repaint();
            return true;
        }
        false
    }
}

#[cfg(test)]
fn w31_recording_control_fixture() -> super::RecordingControlSnapshot {
    super::RecordingControlSnapshot {
        mode: RecordingMode::Background, state: None, reviewing: false,
        awaiting_return: false, review_elsewhere: false, can_review: false,
        can_save: false, sealed_ticket: None, manual_ticket: None,
        savable_ms: None, recent: None, can_revoke: false, elapsed: 0, app_id: Some(42),
    }
}

#[test]
fn w52_qam_recording_toggle_does_not_confuse_revoke_with_observed_stop() {
    use crate::app::client_lifecycle::{RecentRecordingState, RecordingSaveFailure};
    use self::QamRecordingToggle as Toggle;

    let mut c = w31_recording_control_fixture();
    assert_eq!(Toggle::from_readback(&c), Toggle::Start);
    c.can_revoke = true;
    assert_eq!(Toggle::from_readback(&c), Toggle::RevokeWithoutReadback);
    assert!(!Toggle::observed_recording(&c));
    c.recent = Some(RecentRecordingState::Saving);
    assert_eq!(Toggle::from_readback(&c), Toggle::RevokeWhileSaving);
    c.recent = None;
    c.state = Some(RecordingState::Saving);
    assert_eq!(Toggle::from_readback(&c), Toggle::RevokeWhileSaving);
    c.recent = Some(RecentRecordingState::Failed { reason: RecordingSaveFailure::Writeback });
    c.state = Some(RecordingState::Idle);
    assert_eq!(Toggle::from_readback(&c), Toggle::RevokePermission);
    c.state = Some(RecordingState::Recording { started_unix_secs: 1, app_id: Some(43) });
    assert!(!Toggle::observed_recording(&c), "other game's timer is not this row's readback");
    c.state = Some(RecordingState::Recording { started_unix_secs: 1, app_id: Some(42) });
    assert!(Toggle::observed_recording(&c));
    assert_eq!(Toggle::from_readback(&c), Toggle::Stop);
    c.mode = RecordingMode::Manual;
    assert_eq!(Toggle::from_readback(&c), Toggle::StopAndSave);
    crate::builtin::with_language(i18n::Lang::English, || {
        assert_eq!(Toggle::StopAndSave.label(), "Stop and save recording");
        assert_eq!(Toggle::RevokeWithoutReadback.label(), "Revoke recording permission");
        assert_eq!(Toggle::RevokeWhileSaving.label(), "Revoke recording permission");
    });
}

#[test]
fn w52_only_stop_and_save_admits_an_exact_manual_close_witness() {
    use self::QamRecordingToggle as Toggle;
    use super::RecordingUiAction::{Review, Revoke};

    let scope = RecordingScope { account: 17, app_id: 42, session: 5, output: "fixture".into() };
    let mut key = QamRecordingButtonKey {
        session: ((17, 42, 5), 11), target: Some(scope.clone()), action: Revoke,
        toggle: None, replay_ms: None, review_flags: (false, false, false), drawer: 1, visit: 1,
        page: 1, viewport: egui::ViewportId::ROOT, rect: [1, 2, 3, 4],
    };
    for toggle in [None, Some(Toggle::Start), Some(Toggle::Stop), Some(Toggle::RevokeWhileSaving),
        Some(Toggle::RevokeWithoutReadback), Some(Toggle::RevokePermission)]
    {
        key.toggle = toggle;
        assert_eq!(key.manual_stop_witness(), None);
    }
    key.toggle = Some(Toggle::StopAndSave);
    assert_eq!(key.manual_stop_witness(), Some((&scope, 11)));
    key.action = Review;
    assert_eq!(key.manual_stop_witness(), None);
    key.action = Revoke;
    for wrong in [((18, 42, 5), 11), ((17, 43, 5), 11), ((17, 42, 6), 11), ((17, 42, 5), 0)] {
        key.session = wrong;
        assert_eq!(key.manual_stop_witness(), None);
    }
    key.session = ((17, 42, 5), 11);
    key.target = None;
    assert_eq!(key.manual_stop_witness(), None);
}

#[test]
fn w52_qam_revoke_does_not_reuse_old_stop_and_save_press() {
    use self::QamRecordingToggle as Toggle;
    let mut key = QamRecordingButtonKey {
        session: ((17, 42, 5), 11),
        target: Some(RecordingScope { account: 17, app_id: 42, session: 5, output: "fixture".into() }),
        action: super::RecordingUiAction::Revoke,
        toggle: Some(Toggle::StopAndSave), replay_ms: None,
        review_flags: (false, false, false), drawer: 1, visit: 1, page: 1,
        viewport: egui::ViewportId::ROOT, rect: [1, 2, 3, 4],
    };
    let mut gate = QamPresentedGate::default();
    assert!(!gate.observe(Some(key.clone()), 1));
    assert!(gate.presented(1, true, true));
    assert!(gate.observe(Some(key.clone()), 2));
    key.toggle = Some(Toggle::RevokeWithoutReadback);
    assert!(!gate.observe(Some(key.clone()), 2));
    assert!(!gate.presented(2, true, false));
    assert!(!gate.observe(Some(key.clone()), 3));
    assert!(gate.presented(3, true, true));
    assert!(gate.observe(Some(key.clone()), 4));
    key.toggle = Some(Toggle::RevokeWhileSaving);
    assert!(!gate.observe(Some(key), 4), "unchanged label is not unchanged readback");
}

#[test]
fn w50_qam_covered_replay_requires_current_positive_exact_ticket_and_fresh_gesture() {
    use crate::app::client_lifecycle::RecentRecordingState;
    use super::RecordingUiAction::SaveCoveredReplay;
    let mut control = w31_recording_control_fixture();
    let ticket = std::time::Instant::now();
    let newer = ticket + Duration::from_secs(1);
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
    control.can_save = true;
    control.sealed_ticket = Some(ticket);
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
    control.savable_ms = Some(0);
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
    control.savable_ms = Some(28_000);
    assert_eq!(qam_covered_replay_ticket(&control, false), None); // not current game drawer
    assert_eq!(qam_covered_replay_ticket(&control, true), Some(ticket));
    control.can_save = false;
    assert_eq!(qam_covered_replay_ticket(&control, true), None); // stale projection
    control.can_save = true;
    control.recent = Some(RecentRecordingState::Saving);
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
    control.recent = None;
    control.state = Some(RecordingState::Saving);
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
    control.state = None;
    control.mode = RecordingMode::Manual;
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
    control.mode = RecordingMode::Background;
    control.manual_ticket = Some(7);
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
    control.manual_ticket = None;
    control.awaiting_return = true;
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
    control.awaiting_return = false;
    let mut key = QamRecordingButtonKey {
        session: ((17, 42, 5), 11),
        target: Some(RecordingScope { account: 17, app_id: 42, session: 5, output: "fixture".into() }),
        action: SaveCoveredReplay(ticket), toggle: None, replay_ms: Some(20_000), review_flags: (false, false, false),
        drawer: 2, visit: 3, page: 4, viewport: egui::ViewportId::ROOT, rect: [1, 2, 3, 4],
    };
    let mut gate = QamPresentedGate::default();
    assert!(!gate.observe(Some(key.clone()), 10));
    assert!(gate.presented(10, true, true));
    assert!(gate.observe(Some(key.clone()), 11));
    gate.spend(11);
    assert!(!gate.observe(Some(key.clone()), 11)); // duplicate pass
    control.sealed_ticket = Some(newer);
    assert_eq!(qam_covered_replay_ticket(&control, true), Some(newer));
    key.action = SaveCoveredReplay(newer);
    assert!(!gate.observe(Some(key.clone()), 12)); // old press may not spend new ticket
    assert!(!gate.presented(12, true, false));
    assert!(!gate.observe(Some(key.clone()), 13));
    assert!(gate.presented(13, true, true));
    assert!(gate.observe(Some(key.clone()), 14));
    key.session.1 += 1;
    assert!(!gate.observe(Some(key.clone()), 14)); // owner/launch change
    assert!(!gate.observe(None, 15)); // leave, loss of focus or expired ticket
    assert!(!gate.observe(Some(key), 16)); // re-enter requires new neutral paint
    control.sealed_ticket = None;
    assert_eq!(qam_covered_replay_ticket(&control, true), None);
}

#[test]
fn w51_qam_recording_passive_reason_and_clipped_reveal_do_not_emit_action() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let bounds = Rect::from_min_size(pos2(0.0,0.0),vec2(800.0,620.0));
    let theme = Theme::daylight();
    for scale in [1.0_f32,1.42,1.5] {
        let mut focus = Focus::default();
        let key = "recording-confirm";
        let id = qa_id(key);
        focus.current = Some(id);
        let mut out = ctx.run_ui(egui::RawInput {focused:true,screen_rect:Some(bounds),..Default::default()},|root| {
            let child = clipped_child(root,bounds,bounds);
            focus.begin(&child,None,true);
            let mut rows = DrawerRows { ui:&child,theme:&theme,focus:&mut focus,clip:bounds,
                span:Rangef::new(40.0,280.0),y:20.0,s:scale,active:true,place:Place::Page,open_style:true };
            let reason = format!("{} exact failure suffix", "synthetic-refusal".repeat(25));
            draw_qam_recording_note(&mut rows,&reason);
            assert!(rows.y > 20.0+5.0*17.5*scale,"passive reason exceeds old four-row cap");
            let rect = Rect::from_min_size(pos2(40.0,bounds.bottom()-10.0),vec2(240.0,48.0*scale));
            assert!(manual_whole_row(rect,bounds,child.clip_rect()).is_none());
            register_qam_recording_reveal(&mut rows,key,rect,true,false);
            assert!(rows.focus.exists(id),"navigation geometry registered even when clipped");
            assert!(rows.focus.moved,"first A is reveal only");
            assert!(!quick_settings::draw_recording_button(rows.ui,rows.focus,rect,rows.clip,
                scale,rows.place,key,icons::CHECK,"Confirm","",false));
            let _ = rows.focus.end(&[id],id);
        });
        out.textures_delta.clear();
    }
}

#[test]
fn w51_qam_replay_label_and_lease_follow_actual_positive_sealed_length() {
    crate::builtin::with_language(i18n::Lang::English, || {
        assert_eq!(qam_covered_replay_label(20_000),"Save last 20s");
        assert_eq!(qam_covered_replay_label(125),"Save last 0.125s");
        assert_eq!(qam_clip_seconds(17),"0.017");
        assert_eq!(qam_clip_seconds(21_000),"21");
        assert_eq!(qam_covered_replay_label(30_000),"Save last 30 seconds");
    });
    let ticket = std::time::Instant::now();
    let mut key = QamRecordingButtonKey {
        session: ((17,42,5),11), target: None,
        action: super::RecordingUiAction::SaveCoveredReplay(ticket),
        toggle: None,
        replay_ms: Some(20_000), review_flags: (false,false,false), drawer:1,visit:2,page:3,
        viewport: egui::ViewportId::ROOT,rect:[1,2,3,4],
    };
    let mut gate = QamPresentedGate::default();
    assert!(!gate.observe(Some(key.clone()),1));
    assert!(gate.presented(1,true,true));
    assert!(gate.observe(Some(key.clone()),2));
    key.replay_ms = Some(19_999);
    assert!(!gate.observe(Some(key.clone()),2),"same ticket updated visible length must rearm");
    assert!(!gate.presented(2,true,false));
    assert!(!gate.observe(Some(key.clone()),3));
    assert!(gate.presented(3,true,true));
    assert!(gate.observe(Some(key),4));
}

#[test]
fn w50_qam_covered_replay_row_scroll_reveal_and_replaced_touch_are_not_save() {
    use super::RecordingUiAction::SaveCoveredReplay;
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let bounds = Rect::from_min_size(pos2(0.0,0.0), vec2(800.0,600.0));
    let theme = Theme::daylight();
    let mut gesture = QamCoveredReplayGesture::default();
    let mut focus = Focus::default();
    focus.current = Some(qa_id("recording-save-recent"));
    let first = std::time::Instant::now();
    let second = first + Duration::from_secs(1);
    let third = second + Duration::from_secs(1);
    let frame = |gesture: &mut QamCoveredReplayGesture, focus: &mut Focus,
        ticket: std::time::Instant, clip: Rect, press: bool, events: Vec<egui::Event>| {
        let mut result = false;
        let mut out = ctx.run_ui(egui::RawInput { events, focused: true,
            screen_rect: Some(bounds), ..Default::default() }, |root| {
            let child = clipped_child(root, bounds, bounds);
            focus.begin(&child, None, press);
            let mut rows = DrawerRows {
                ui: &child, theme: &theme, focus, clip, span: Rangef::new(40.0,460.0),
                y: 30.0, s: 1.0, active: true, place: Place::Page, open_style: true,
            };
            let key = QamRecordingButtonKey {
                session: ((17,42,5),11),
                target: Some(RecordingScope { account:17,app_id:42,session:5,output:"fixture".into() }),
                action: SaveCoveredReplay(ticket), toggle: None, replay_ms: Some(20_000), review_flags: (false,false,false),
                drawer: 1, visit: 2, page: 3, viewport: rows.ui.ctx().viewport_id(), rect: [0;4],
            };
            result = draw_qam_covered_replay_row(&mut rows, gesture, Some(key), ticket, 20_000, true);
            let _ = rows.focus.end(&[], qa_id("test-fallback"));
        });
        out.textures_delta.clear();
        result
    };
    let clipped = Rect::from_min_max(pos2(0.0,0.0), pos2(800.0,53.0));
    assert!(!frame(&mut gesture,&mut focus,first,clipped,true,vec![]));
    assert!(!frame(&mut gesture,&mut focus,first,bounds,true,vec![]), "reveal A is not save");
    assert!(!frame(&mut gesture,&mut focus,first,bounds,false,vec![]));
    assert!(frame(&mut gesture,&mut focus,first,bounds,true,vec![]), "fresh focused A");
    let first_key = (((17,42,5),11),first);
    // A pre-dispatch re-observation refusal retires the input, not the offer.
    assert!(gesture.spent.is_none());
    gesture.retire_presentation();
    assert!(!frame(&mut gesture,&mut focus,first,bounds,true,vec![]), "held A cannot retry");
    assert!(!frame(&mut gesture,&mut focus,first,bounds,false,vec![]));
    assert!(frame(&mut gesture,&mut focus,first,bounds,true,vec![]), "fresh A can retry");
    assert!(gesture.begin_dispatch(first_key));
    // Simulate the positive retained-original-source proof after ROOT's Err.
    gesture.release_proven_no_dispatch(first_key);
    assert!(!frame(&mut gesture,&mut focus,first,bounds,true,vec![]), "positive proof still needs release");
    assert!(!frame(&mut gesture,&mut focus,first,bounds,false,vec![]));
    assert!(frame(&mut gesture,&mut focus,first,bounds,true,vec![]));
    assert!(gesture.begin_dispatch(first_key));
    // Missing/ambiguous proof or actual source handoff is permanently spent.
    gesture.release_proven_no_dispatch((((17,42,6),11),first));
    assert!(!frame(&mut gesture,&mut focus,first,bounds,true,vec![]), "same ticket spent locally");
    gesture.retire_presentation();
    assert!(!frame(&mut gesture,&mut focus,first,bounds,false,vec![]));
    assert!(!frame(&mut gesture,&mut focus,first,bounds,true,vec![]), "absent offer/return never renews a consumed ticket");
    assert!(!frame(&mut gesture,&mut focus,second,bounds,false,vec![]));
    let pos = pos2(100.0,54.0);
    let pointer = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
        pressed, modifiers: egui::Modifiers::NONE };
    assert!(!frame(&mut gesture,&mut focus,second,bounds,false,vec![egui::Event::PointerMoved(pos),pointer(true)]));
    assert!(!frame(&mut gesture,&mut focus,third,bounds,false,vec![pointer(false)]), "old release may not spend replacement");
    assert!(!frame(&mut gesture,&mut focus,third,bounds,false,vec![]));
    assert!(!frame(&mut gesture,&mut focus,third,bounds,false,vec![egui::Event::PointerMoved(pos),pointer(true)]));
    assert!(frame(&mut gesture,&mut focus,third,bounds,false,vec![pointer(false)]), "new exact touch");
    assert!(gesture.begin_dispatch((((17,42,5),11),third)));
    assert!(!frame(&mut gesture,&mut focus,third,bounds,true,vec![]));
}

#[test]
fn w31_qam_replay_receipts_are_current_and_help_never_claims_savable_seconds() {
    use crate::app::client_lifecycle::{RecordingUiLifecycle, RecentRecordingState};
    use std::time::Instant;

    let mut control = w31_recording_control_fixture();
    let silent = QamRecordingInfo { recent: None, replay_help: false };
    let help = QamRecordingInfo { replay_help: true, ..silent };
    assert_eq!(qam_recording_info(&control,false), silent, "no game, transition or revoked current session");
    assert_eq!(qam_recording_info(&control,true), help, "no proof is passive guidance, not 00:00");
    // The passive help projection alone is never a save admission. The new
    // covered-ticket helper and actual row independently require ROOT proof.
    control.can_save = true;
    control.sealed_ticket = Some(Instant::now() + Duration::from_secs(1));
    control.savable_ms = Some(29_500);
    assert_eq!(qam_recording_info(&control,true), help);
    control.savable_ms = Some(0);
    assert_eq!(qam_recording_info(&control,true), help);

    let scope = RecordingScope { account:17,app_id:42,session:5,output:"DSI-1".into() };
    let launch = Some((17,42,5));
    let mut lifecycle = RecordingUiLifecycle::default();
    lifecycle.bind_session(Some(17), 11, launch);
    lifecycle.observe(&scope);
    lifecycle.record_recent_admission(scope.clone(),77,false);
    control.recent = lifecycle.recent_state(launch);
    assert_eq!(qam_recording_info(&control,true),
        QamRecordingInfo { recent:Some(RecentRecordingState::Saving),replay_help:false });
    lifecycle.record_recent_result(&scope,76,Some(29_000)); // unrelated job
    assert_eq!(lifecycle.recent_state(launch),Some(RecentRecordingState::Saving));
    lifecycle.record_recent_result(&scope,77,Some(21_000));
    control.recent = lifecycle.recent_state(launch);
    control.state = Some(RecordingState::Saving);
    assert_eq!(qam_recording_info(&control,true),
        QamRecordingInfo { recent:Some(RecentRecordingState::Saved {duration_ms:21_000}),replay_help:true },
        "terminal job receipt supersedes generic Saving; no inferred elapsed amount");

    // Re-login and app/session change remove the prior receipt, even for same
    // account and app. A late terminal cannot become the new session's result.
    lifecycle.bind_session(Some(17),12,launch);
    assert!(!lifecycle.matches_session(17,11,launch));
    lifecycle.observe(&scope);
    lifecycle.record_recent_result(&scope,77,Some(21_000));
    assert_eq!(lifecycle.recent_state(launch),None);
    assert_eq!(qam_recording_info(&control,false),silent, "do not expose stale projection across session boundary");
    let new_launch = Some((17,42,6));
    lifecycle.bind_session(Some(17),12,new_launch);
    assert!(lifecycle.recent_state(new_launch).is_none());
    lifecycle.bind_session(Some(18),13,Some((18,42,7)));
    assert!(lifecycle.recent_state(Some((18,42,7))).is_none());

    let failed = RecentRecordingState::Failed { reason: crate::app::client_lifecycle::RecordingSaveFailure::Writeback };
    control.recent = Some(failed);
    assert_eq!(qam_recording_info(&control,true).recent,Some(failed));
    assert_eq!(qam_recording_info(&control,false).recent,None);
    control.mode = RecordingMode::Manual;
    control.manual_ticket = Some(44);
    assert!(!qam_recording_info(&control,true).replay_help, "original manual ticket remains distinct");
    control.mode = RecordingMode::Background;
    control.manual_ticket = None;
    for (reviewing, awaiting_return, review_elsewhere) in [(true,false,false),(false,true,false),(false,false,true)] {
        control.reviewing = reviewing;
        control.awaiting_return = awaiting_return;
        control.review_elsewhere = review_elsewhere;
        assert!(!qam_recording_info(&control,true).replay_help);
    }
    control.review_elsewhere = false;
    control.mode = RecordingMode::Off;
    assert!(!qam_recording_info(&control,true).replay_help);
}

#[test]
fn w31_qam_replay_help_wraps_native_en_zh_at_all_scales_and_never_takes_focus_or_press() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let theme = Theme::daylight();
    let bounds = Rect::from_min_size(pos2(0.0,0.0),vec2(900.0,700.0));
    for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] {
        crate::builtin::with_language(lang, || {
            let (heading, body) = qam_replay_help_text();
            assert!(body.contains("Guide + Select"));
            assert!(!body.contains("00:00") && !heading.contains("30s"));
            if lang == i18n::Lang::SimplifiedChinese {
                assert!(heading.contains("返回游戏") && body.contains("完全无遮挡") && body.contains("已授权"));
            } else {
                assert!(heading.contains("Return to the game") && body.contains("fully unobscured") && body.contains("authorized"));
            }
            for scale in [1.0,1.25,1.42,1.5] {
                let mut focus = Focus::default();
                let other = qa_id("w31-neighbor");
                focus.current = Some(other);
                let mut output = ctx.run_ui(egui::RawInput {focused:true,screen_rect:Some(bounds),..Default::default()}, |root| {
                    let child = clipped_child(root,bounds,bounds);
                    focus.begin(&child,None,true);
                    let mut rows = DrawerRows {ui:&child,theme:&theme,focus:&mut focus,clip:bounds,
                        span:Rangef::new(40.0,320.0),y:20.0,s:scale,active:true,place:Place::Page,open_style:true};
                    let width = rows.span.span()+2.0*steam_skin_panels::QAM_CONTENT_PAD_X*scale;
                    let (pad,title,detail) = qam_replay_help_layout(rows.ui.painter(),width,scale,heading,body);
                    let expected = (title.size().y+detail.size().y+24.0*scale).max(48.0*scale);
                    assert!(title.size().x <= width-2.0*pad+0.5 && detail.size().x <= width-2.0*pad+0.5);
                    assert!(detail.size().y > 15.0*scale);
                    draw_qam_replay_help(&mut rows,true);
                    assert!((rows.y-(20.0+expected)).abs()<0.5, "native field reserves full wrapped height");
                    let next = rows.next_rect(48.0);
                    let hit = rows.focus.item(rows.ui,other,next,bounds,Place::Page);
                    assert!(hit.focused && hit.activated,"passive help added no focus target and consumed no A");
                    let _ = rows.focus.end(&[other],other);
                    assert_eq!(rows.focus.current,Some(other));
                });
                output.textures_delta.clear();
            }
        });
    }
}

#[test]
fn w52_replay_help_scales_keeps_complete_localized_status_and_passive_geometry() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let theme = Theme::daylight();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 1000.0));
    for lang in [i18n::Lang::Russian, i18n::Lang::Spanish, i18n::Lang::French] {
        crate::builtin::with_language(lang, || {
            let stopped = manual_text(ManualText::Stopped);
            let warning = manual_text(ManualText::Confirm);
            let unavailable = t!("No verified report submission service is configured. The report cannot be sent.");
            assert_ne!(stopped, "Manual recording stopped. Save or discard this recording.");
            assert_ne!(warning, "Discard this recording? This cannot be undone.");
            assert_ne!(unavailable, "No verified report submission service is configured. The report cannot be sent.");
            let mut visit = HelpVisit::Root;
            let mut state = SectionState::default();
            for entry in HelpEntry::ALL {
                apply_help_nav(&mut visit, &mut state, HelpNav::Enter(entry), HelpSupport::Offline);
                assert_eq!(visit.origin(), Some(entry));
                apply_help_nav(&mut visit, &mut state, HelpNav::Back, HelpSupport::Offline);
                assert!(matches!(visit, HelpVisit::Root));
                assert_eq!(state.focus.current, Some(entry.id()));
            }
            for s in [1.0, 1.25, 1.42, 1.5] {
                for width in [132.0, 260.0, 660.0] {
                    let clip = Rect::from_min_size(pos2(80.0, 70.0), vec2(width, 600.0));
                    let mut focus = Focus::default();
                    let back = qa_id("w52-replay-help-back");
                    focus.current = Some(back);
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |root| {
                        let body = clipped_child(root, clip, clip);
                        focus.begin(&body, None, true);
                        let mut rows = DrawerRows { ui: &body, theme: &theme, focus: &mut focus,
                            clip, span: clip.x_range(), y: clip.top(), s, active: true,
                            place: Place::Page, open_style: true };
                        let (pad, title, detail) = qam_replay_help_layout(body.painter(), width, s, stopped, warning);
                        assert_eq!(title.text(), stopped);
                        assert_eq!(detail.text(), warning);
                        assert!(!title.elided && !detail.elided);
                        assert!(title.size().x <= width-2.0*pad+0.5);
                        assert!(detail.size().x <= width-2.0*pad+0.5);
                        let start = rows.y;
                        let pad = (4.0*s).min(width*0.1);
                        let note = qam_full_text_layout(body.painter(), unavailable, w::font(17.5*s),
                            Color32::PLACEHOLDER, width-2.0*pad);
                        assert_eq!(note.text(), unavailable);
                        assert!(!note.elided && note.size().x <= width-2.0*pad+0.5);
                        draw_qam_recording_note(&mut rows, unavailable);
                        assert!((rows.y-start-note.size().y-16.0*s).abs() < 0.5);
                        let start = rows.y;
                        let caption = qam_full_text_layout(body.painter(), stopped, w::font_semibold(15.5*s),
                            theme.text_faint, width-2.0*pad);
                        help_caption(&mut rows, stopped);
                        assert!(rows.y >= start+caption.size().y+12.0*s-0.1);
                        // The footer is outside the clip. Passive status owns no
                        // activation; the adjacent real Back is the sole target.
                        let y = rows.y;
                        let style = Gap12::for_surface(screen, clip, 1.0, s, true).unwrap();
                        let (_, fully_visible) = help_action(&mut rows, back, t!("Back"), true, Some(style));
                        let row = rows.focus.focused().unwrap().0;
                        assert!(row.top() >= y-0.01);
                        assert_eq!(fully_visible, clip.contains_rect(row));
                        assert_eq!(rows.focus.current, Some(back));
                        assert!(rows.y >= row.bottom());
                    });
                    out.textures_delta.clear();
                }
            }
        });
    }
}

#[cfg(test)]
fn w24_manual_fixture(ticket: u64) -> QamManualKey {
    QamManualKey {
        scope: RecordingScope { account:17, app_id:42, session:5, output:"DSI-1".into() },
        ticket, login:8, drawer:9, visit:10, page:11, viewport:egui::ViewportId::ROOT,
    }
}

#[test]
fn w24_qam_manual_discard_uses_later_visible_neutral_review_and_back_shields_edges() {
    let key = w24_manual_fixture(123);
    let confirm = key.id(QamManualRow::ConfirmDiscard, Some(100));
    assert_ne!(confirm, key.id(QamManualRow::ConfirmDiscard, Some(102)));
    assert_ne!(key.id(QamManualRow::Save,None), w24_manual_fixture(124).id(QamManualRow::Save,None));
    let mut ui = QamManualUi::default();
    ui.observe(Some(key.clone()), true, 1.0);
    ui.open_review(100, 1.0);
    assert!(!ui.review_ready(100, 1.0) && !ui.review_ready(101,1.1));
    ui.observe_confirmation(101, true, false);
    assert!(!ui.review_ready(102,1.2));
    ui.observe_confirmation(102, false, true);
    assert!(!ui.review_ready(103,1.3));
    ui.observe_confirmation(103, true, true);
    assert!(!ui.review_ready(103,1.3));
    assert!(ui.review_ready(104,1.4));
    assert!(!ui.review_ready(104,11.0));
    let mut changed = key.clone();
    changed.scope.session += 1;
    ui.observe(Some(changed), true, 1.4);
    assert!(ui.review.is_none() && ui.pointer.is_none());
    ui.observe(Some(key.clone()), true, 1.5);
    ui.open_review(105, 1.5);
    ui.observe(Some(key.clone()), false, 1.6);
    assert!(!ui.review_ready(106,1.6));
    for split in [false,true] {
        let mut qam = QuickAccess::new(1.0, Section::System);
        qam.steam_mode = true;
        qam.steam_recording.manual.observe(Some(key.clone()), true, 1.0);
        qam.steam_recording.manual.open_review(1, 1.0);
        let edges = [(Press::B,false),(Press::A,false),(Press::B,false),(Press::Rb,false)];
        if split { for edge in edges { qam.input(&[edge],1.1); } }
        else { qam.input(&edges,1.1); }
        assert!(qam.steam_recording.manual.review.is_none());
        assert!(qam.pending.recording_back && !qam.pending.press && qam.closing.is_none());
        assert_eq!(qam.section, Section::System);
        assert_eq!(qam.active_focus().current, Some(key.id(QamManualRow::AskDiscard,None)));
        let _ = std::mem::take(&mut qam.pending);
        qam.input(&[(Press::B,false)],1.2);
        assert!(qam.closing.is_some());
    }
}

#[test]
fn m9_qam_preset_retirement_precedes_recording_review_and_fresh_back_is_owned() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 720.0));
    let key = w24_manual_fixture(123);
    let mut qam = QuickAccess::new(0.0, Section::System);
    qam.steam_mode = true;
    qam.steam_recording.manual.observe(Some(key.clone()), true, 1.0);
    qam.steam_recording.manual.open_review(1, 1.0);

    // A previously retired preset frame still owns its buffered edges, even
    // if the recording review is the next visible owner. Neither underlying
    // review nor parent is allowed to consume that suffix.
    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.1), ..Default::default() }, |ui| {
        qam.preset_retired_frame = Some((ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr()));
        assert!(qam.paint_preset_frame(ui, screen, 1.0, ["Eco", "Balanced", "Performance"]));
        for edge in [(Press::B, false), (Press::A, false), (Press::Rb, false)] {
            qam.input(&[edge], 1.1);
        }
        assert!(qam.steam_recording.manual.review.is_some());
        assert!(qam.preset_owns_input() && !qam.pending.press && !qam.pending.recording_back);
        assert_eq!(qam.section, Section::System);
        assert!(qam.closing.is_none());
    });
    output.textures_delta.clear();

    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.2), ..Default::default() }, |ui| {
        assert!(!qam.paint_preset_frame(ui, screen, 1.0, ["Eco", "Balanced", "Performance"]));
    });
    output.textures_delta.clear();
    assert!(!qam.preset_owns_input());

    // A new Back now legitimately cancels the recording review. Both its
    // buffered confirm and duplicate Back remain inert until the next paint.
    for edge in [(Press::B, false), (Press::A, false), (Press::B, false), (Press::Rb, false)] {
        qam.input(&[edge], 1.3);
    }
    assert!(qam.steam_recording.manual.review.is_none());
    assert!(qam.pending.recording_back && !qam.pending.press && qam.closing.is_none());
    assert_eq!(qam.active_focus().current, Some(key.id(QamManualRow::AskDiscard, None)));
    assert_eq!(qam.section, Section::System);
    assert!(std::mem::take(&mut qam.pending).recording_back);
    qam.input(&[(Press::B, false)], 1.4);
    assert!(qam.closing.is_some(), "fresh Back after legitimate recording dismissal closes QAM");
}
#[test]
fn w24_qam_manual_row_synthetic_pad_touch_and_long_caption() {
    crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
        assert_eq!(manual_text(ManualText::Save), "保存录制内容");
        assert_eq!(manual_text(ManualText::Discard), "丢弃录制内容");
        assert!(manual_text(ManualText::Confirm).contains("无法撤销"));
    });
    crate::builtin::with_language(i18n::Lang::English, || {
        assert_eq!(manual_text(ManualText::Save), "Save recording");
        assert_eq!(manual_text(ManualText::Discard), "Discard recording");
    });
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let bounds = Rect::from_min_size(pos2(0.0,0.0), vec2(800.0,600.0));
    let theme = Theme::daylight();
    let key = w24_manual_fixture(123);
    let mut state = QamManualUi::default();
    state.observe(Some(key.clone()),true,1.0);
    let mut focus = Focus::default();
    focus.current = Some(key.id(QamManualRow::Save,None));
    let frame = |state: &mut QamManualUi, focus: &mut Focus, clip: Rect, press: bool, events: Vec<egui::Event>| {
        let mut result = false;
        let mut out = ctx.run_ui(egui::RawInput { events, focused:true, screen_rect:Some(bounds), ..Default::default() }, |root| {
            let child = clipped_child(root, bounds, bounds);
            focus.begin(&child,None,press);
            let mut rows = DrawerRows {
                ui:&child, theme:&theme, focus, clip, span:Rangef::new(40.0,460.0),
                y:30.0, s:1.0, active:true, place:Place::Page, open_style:true,
            };
            result = draw_manual_recording_row(&mut rows,state,QamManualRow::Save,icons::DOWNLOAD,
                "Save recording",true,false,1.0);
            let _ = rows.focus.end(&[],qa_id("test-fallback"));
            for label in ["Save this stopped recording after returning to the original game",
                "保存已停止的手动录制，只保存当前游戏原有录制，不删除其他录像"] {
                let (_,_,galley) = manual_caption_size(rows.ui.painter(),200.0,1.0,label);
                assert!(galley.size().y > 17.0, "long caption must wrap rather than clip");
            }
        });
        out.textures_delta.clear();
        result
    };
    let clipped = Rect::from_min_max(pos2(0.0,0.0), pos2(800.0,53.0));
    assert!(!frame(&mut state,&mut focus,clipped,true,vec![]));
    assert!(!frame(&mut state,&mut focus,bounds,true,vec![]), "revealed row needs fresh focus/edge");
    assert!(!frame(&mut state,&mut focus,bounds,false,vec![]));
    assert!(frame(&mut state,&mut focus,bounds,true,vec![]));
    let pos = pos2(100.0,54.0);
    let pointer = |pressed| egui::Event::PointerButton { pos, button:egui::PointerButton::Primary,
        pressed, modifiers:egui::Modifiers::NONE };
    assert!(!frame(&mut state,&mut focus,bounds,false,vec![egui::Event::PointerMoved(pos),pointer(true)]));
    state.observe(Some(w24_manual_fixture(124)),true,1.1);
    assert!(!frame(&mut state,&mut focus,bounds,false,vec![pointer(false)]), "old ticket release cannot spend new ticket");
    assert!(!frame(&mut state,&mut focus,bounds,false,vec![]));
    assert!(!frame(&mut state,&mut focus,bounds,false,vec![egui::Event::PointerMoved(pos),pointer(true)]));
    assert!(frame(&mut state,&mut focus,bounds,false,vec![pointer(false)]), "fresh same-ticket touch");
    state.spent = true;
    assert!(!frame(&mut state,&mut focus,bounds,true,vec![]));
}

#[cfg(test)]
#[test]
fn w09_qam_recording_review_requires_a_later_frame_and_same_running_output() {
    let scope = RecordingScope { account: 17, app_id: 42, session: 5, output: "DSI-1".into() };
    let review = SteamQamRecordingReview { scope: scope.clone(), page_epoch: 6, frame: 101, deadline: 20.0 };
    assert!(!review.current(&scope, 6, 101, 10.0));
    assert!(!review.current(&scope, 6, 102, 20.0));
    assert!(!review.current(&scope, 7, 102, 10.0));
    assert!(review.current(&scope, 6, 102, 10.0));
    for changed in [
        RecordingScope { account: 18, ..scope.clone() },
        RecordingScope { app_id: 43, ..scope.clone() },
        RecordingScope { session: 6, ..scope.clone() },
        RecordingScope { output: "HDMI-A-1".into(), ..scope.clone() },
    ] {
        assert!(!review.current(&changed, 6, 102, 10.0));
    }
}

fn recording_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    palette: &SteamSkinPalette,
    steam_skin: bool,
    recording_notice: &mut Option<QamRecordingNotice>,
) -> bool {
    use crate::app::client_lifecycle::RecordingSurface;
    use super::{RecordingUiAction, qam_recording_controls_or_unknown, request_recording_control};
    let surface = RecordingSurface::QuickAccess;
    let (control, readback) = qam_recording_controls_or_unknown(f.app);
    let session = qam_recording_session(f.app);
    let info = qam_recording_info(&control, session.is_some());
    if recording_notice.as_ref().is_some_and(|(scope, prior, _)| Some(*scope) != session
        || *prior != info.recent) {
        *recording_notice = None;
    }
    // No extra control or focus slot in the idle retail Quick Settings skin.
    if steam_skin && f.app.state.playing.is_none() && !control.awaiting_return && !control.reviewing {
        *recording_notice = None;
        return false;
    }
    rows.separator();
    section_caption(rows, steam_skin, palette, t!("Game Recording"));
    draw_qam_recording_receipt(rows, info);
    if readback.is_none() && control.manual_ticket.is_none() {
        rows.note(t!("Checking recording support"));
    } else if let Some(Err(reason)) = readback {
        if control.manual_ticket.is_none() { rows.note(i18n::tr(reason)); }
    }
    let intent = if control.awaiting_return || control.review_elsewhere || control.reviewing {
        if control.awaiting_return {
            rows.note(t!("Return to the game to start recording"));
        } else if control.reviewing {
            rows.note(t!("Record only this game, without audio"));
            if let Some(name) = control.app_id.and_then(|id| f.app.state.app_name(id)) { rows.note(name); }
        }
        let cancelled = qa_button(rows, qa_id("recording-consent-cancel"), icons::X, t!("Cancel"), "", false);
        let confirmed = control.reviewing && readback.is_some_and(|ready| ready.is_ok())
            && matches!(&control.state, Some(RecordingState::Idle))
            && qa_button(rows, qa_id("recording-consent-confirm"), icons::CHECK,
                t!("Allow video recording for this game"), "", false);
        if cancelled { Some(RecordingUiAction::Cancel) }
        else if confirmed { Some(RecordingUiAction::Confirm) } else { None }
    } else if let Some(ticket) = control.manual_ticket {
        // The sealed manual tail is not Save30 and no longer has an
        // active recorder to revoke. A stale or duplicate operation is
        // refused by the root owner using the exact displayed ticket.
        let save = !bp.recording_drawer_blocked()
            && qa_button(rows, qa_id("recording-save-manual").with(ticket), icons::DOWNLOAD,
                t!("Save"), "", false);
        let discard = !bp.recording_drawer_blocked()
            && qa_button(rows, qa_id("recording-discard-manual").with(ticket), icons::X,
                t!("Delete"), "", true);
        match (save, discard) {
            (true, false) => Some(RecordingUiAction::SaveManual(ticket)),
            (false, true) => Some(RecordingUiAction::DiscardManual(ticket)),
            _ => None,
        }
    } else {
        let review = session.is_some() && control.can_review
            && qa_button(rows, qa_id("recording-consent-review"), icons::PLAY, t!("Start recording"), "", false);
        let revoke = session.is_some() && control.can_revoke
            && qa_button(rows, qa_id("recording-stop"), icons::STOP, t!("Stop recording"), "", true);
        if info.replay_help { draw_qam_replay_help(rows, steam_skin); }
        if revoke { Some(RecordingUiAction::Revoke) }
        else if review { Some(RecordingUiAction::Review) }
        else { None }
    };
    if let Some(intent) = intent {
        let result = request_recording_control(f.app, surface, intent);
        play_sound(rows.ui.ctx(), bp, f, if result.is_ok() { Cue::Confirm } else { Cue::Back });
        *recording_notice = result.err().and_then(|reason| session.map(|scope| (scope, info.recent, i18n::tr(reason).to_owned())));
        rows.ui.ctx().request_repaint();
    }
    if let Some((_, _, notice)) = recording_notice.as_ref().filter(|(scope, prior, _)|
        Some(*scope) == session && *prior == info.recent) {
        rows.note(notice);
    }
    if qa_button(rows, qa_id("recording-settings"), icons::GEAR, t!("Game Recording settings"), "", false) {
        f.app.recording_ui.cancel_unconfirmed();
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        bp.open_settings_from_qam(super::settings::GAME_RECORDING, Section::System, f.now);
        return true;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn system_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    step: Step,
    steam_skin: bool,
    palette: &SteamSkinPalette,
    night_mode: &mut NightModeConfig,
    recording_notice: &mut Option<QamRecordingNotice>,
) -> bool {
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    legacy_device_rows(rows, bp, f, step);
    let shared = f.app.shared_flags();
    if render_do_not_disturb(rows, palette, &shared) {
        finish_qam_popup_change(rows.ui.ctx(), bp, f);
    }
    if let Some(destination) = quick_settings_navigation(rows, QuickSettingsNavigation::OpenControllerSettings) {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        rows.ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("bp_qam_reorder_focus"), true));
        bp.open_settings_from_qam(destination, Section::System, f.now);
        return true;
    }
    if bp.pads < 2 {
        rows.note(t!("Connect two or more controllers to reorder player slots."));
    }
    if recording_rows(rows, bp, f, palette, steam_skin, recording_notice) {
        return true;
    }
    rows.separator();
    section_caption(rows, steam_skin, palette, t!("Display"));
    let supported = qam_night_mode_supported();
    let night_paint = bp.settings.color_edit_witness();
    *night_mode = night_paint.night_mode;
    let night_revision = night_paint.revision();
    let night_wake = current_wake_epoch();
    let night_time = supported.then(|| bp.settings.qam_night_wall_time(rows.ui.ctx(), *night_mode, night_wake)).flatten();
    let manual_label = t!("Enable Night Mode Until Morning");
    if let Some(shown_active) = night_mode.manual_active_at(night_time) {
        if toggle_row(rows, steam_skin, palette, qa_id("night-mode"), icons::EYE, manual_label, shown_active) {
            apply_qam_night_mode(rows, bp, f, night_mode, night_revision, supported, night_wake,
                NightControl::ManualUntilMorning { shown_active });
        }
    } else {
        rows.note(&format!("{manual_label} · {}", t!("Unknown")));
    }
    let night_paint = bp.settings.color_edit_witness();
    *night_mode = night_paint.night_mode;
    let night_revision = night_paint.revision();
    if toggle_row(rows, steam_skin, palette, qa_id("night-mode-schedule"), icons::CLOCK, t!("Use schedule"),
        night_mode.schedule_enabled())
    {
        apply_qam_night_mode(rows, bp, f, night_mode, night_revision, supported, night_wake, NightControl::Schedule);
    }
    let night_time = supported.then(|| bp.settings.qam_night_wall_time(rows.ui.ctx(), *night_mode, night_wake)).flatten();
    if let Some(note) = bp.settings.qam_night_mode_notice(
        *night_mode, night_time, supported, bp.surface == super::PictureSurface::Launcher, night_wake,
    ) {
        rows.note(&note);
    } else if night_mode.schedule_enabled() {
        rows.note(&format!("{} · {} · {}K", t!("Night Mode Schedule"), night_mode.schedule.format_window(),
            night_mode.clamped_kelvin()));
    } else if night_mode.manual_active_at(night_time) == Some(true) {
        rows.note(&format!("{manual_label} · {}K", night_mode.clamped_kelvin()));
    }
    rows.separator();
    section_caption(rows, steam_skin, palette, t!("Account"));
    if !bp.in_game()
        && toggle_row(rows, steam_skin, palette, qa_id("fullscreen"), icons::MONITOR, t!("Fullscreen"), !bp.is_windowed())
    {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        bp.toggle_fullscreen(rows.ui.ctx());
    }
    let (icon, label) = if bp.in_game() { (icons::PLAY, t!("Return to game")) } else { (icons::DESKTOP, t!("Exit Big Picture")) };
    if qa_button(rows, qa_id("leave"), icon, label, "", false) {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        bp.leave(rows.ui.ctx());
        return true;
    }
    if let Some(opened) = draw_offline_switch(rows, bp, f, true, None) { return opened; }
    let status = f.app.state.me().map_or(PersonaState::Online, |p| p.state);
    let item = qa_id("status");
    let delta = qa_choice(rows, step, item, icons::USER_CIRCLE, t!("Status"), &i18n::tr_dyn(status.label()));
    if delta != 0 {
        let next = stepped(&STATUSES, status, delta);
        if next != status {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            f.app.client.send(Command::SetPersonaState(next));
        }
    }
    rows.gap(6.0);
    if f.app.state.steam_id != 0
        && qa_button(rows, qa_id("profile"), icons::USER_CIRCLE, t!("Profile"), icons::CARET_RIGHT, false)
    {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        bp.open(Page::Profile(f.app.state.steam_id), f.now);
        return true;
    }
    if let Some(destination) = quick_settings_navigation(rows, QuickSettingsNavigation::OpenGeneralSettings) {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        bp.open_settings_at(destination, f.now);
        return true;
    }
    false
}

fn level_readout(current: Option<u8>) -> &'static str {
    // Host snapshots use u8; preserve existing formatting even for out-of-range inputs.
    static LABELS: [std::sync::OnceLock<String>; 256] = [const { std::sync::OnceLock::new() }; 256];
    current.map_or("—", |pct| LABELS[usize::from(pct)].get_or_init(|| format!("{pct}%")).as_str())
}

#[test]
fn missing_host_level_is_not_a_zero_sample() {
    assert_eq!(level_readout(None), "—");
    assert_eq!(level_readout(Some(0)), "0%");
    assert_eq!(level_readout(Some(57)), "57%");
}

fn level(
    rows: &mut DrawerRows<'_>,
    step: Step,
    key: &str,
    icon: &str,
    label: &str,
    current: Option<u8>,
    minimum: u8,
    writable: bool,
) -> Option<u8> {
    let s = rows.s;
    let writable = writable && current.is_some();
    let steam_skin = is_steam_skin(rows.ui.ctx());
    let rect = if steam_skin { steam_qam_field_rect(rows, 64.0) } else { rows.next_rect(80.0) };
    let item = qa_id(key);
    if writable {
        rows.focus.mark_steppable(item);
    }
    let value = level_readout(current);
    let (hit, bar) = if steam_skin {
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = writable.then(|| rows.focus.item(rows.ui, item, rect, clip, rows.place));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        let palette = SteamSkinPalette::steam_deck_dark();
        let frac = f32::from(current.unwrap_or(0).min(100)) / 100.0;
        let glyph = QamLevelGlyph::for_host_level(key, icon);
        let rail = if current.is_some() && glyph.is_some() {
            QamSliderRail::KnownHostLevel
        } else {
            QamSliderRail::Standard
        };
        let bar = paint_steam_sp_slider_row_with_focus(
            rows.ui.painter(),
            rect,
            glyph,
            None,
            label,
            value,
            frac,
            focused,
            s,
            &palette,
            rail,
            (rows.active && rows.ui.is_enabled()).then_some(primitives::SpSliderFocus { id: item, animate: writable && rect.intersects(rows.clip) }),
        );
        (hit, bar)
    } else {
        let hit = writable.then(|| rows.tile(item, rect));
        let p = rows.ui.painter();
        if !writable {
            p.rect_filled(rect, paint::radius(12.0 * s), egui::Color32::from_white_alpha(9));
        }
        let pad = 18.0 * s;
        p.text(rect.min + vec2(pad, 24.0 * s), Align2::LEFT_CENTER, icon, w::font(22.0 * s), rows.theme.accent);
        paint::line(
            p,
            rect.min + vec2(pad + 34.0 * s, 24.0 * s),
            Align2::LEFT_CENTER,
            label,
            w::font_semibold(20.5 * s),
            rows.theme.text,
            rect.width() - 120.0 * s,
        );
        p.text(
            rect.right_top() + vec2(-pad, 24.0 * s),
            Align2::RIGHT_CENTER,
            value,
            w::font_semibold(19.0 * s),
            rows.theme.text_dim,
        );
        let bar = Rect::from_min_size(
            rect.left_bottom() + vec2(pad, -24.0 * s),
            vec2((rect.width() - pad * 2.0).max(1.0), 9.0 * s),
        );
        paint::level_bar(p, rows.theme, bar, f32::from(current.unwrap_or(0)) / 100.0, writable);
        (hit, bar)
    };
    let visible = rect.intersect(rows.clip);
    let hit = hit.filter(|_| rows.active && visible.is_positive())?;
    // Full-row touch slider drag & click across the entire row width in both skins.
    let pointer_dragging = rows.ui.rect_contains_pointer(visible) && rows.ui.input(|i| i.pointer.primary_down());
    let pointer = hit
        .response
        .as_ref()
        .filter(|r| r.clicked() || pointer_dragging)
        .and_then(|r| r.interact_pointer_pos())
        .or_else(|| pointer_dragging.then(|| rows.ui.input(|i| i.pointer.interact_pos())).flatten());
    if let Some(pointer) = pointer
        && rect.contains(pointer)
    {
        let frac = ((pointer.x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0);
        let percent = (frac * 100.0).round() as u8;
        rows.focus.current = Some(item);
        rows.focus.by_pointer = true;
        return Some(percent.clamp(minimum, 100)).filter(|pct| Some(*pct) != current);
    }
    let delta = step.for_item(item, hit.activated);
    if delta == 0 {
        return None;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if hit.response.as_ref().is_some_and(|r| r.clicked())
        || (delta < 0 && current.is_some_and(|v| v <= minimum))
    {
        return None;
    }
    let pct = (i32::from(current.unwrap_or(0)) + 5 * delta.signum()).clamp(i32::from(minimum), 100) as u8;
    Some(pct).filter(|pct| Some(*pct) != current)
}

// Only an explicit activation reads GET_OUTPUTS. A late reply owns the
// previous slot, so it cannot overwrite another visit to the drawer.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type PanelRate = Option<std::sync::Arc<std::sync::OnceLock<Option<String>>>>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type PanelCalibration = Option<std::sync::Arc<std::sync::OnceLock<Option<PanelCalibrationStatus>>>>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn panel_rate_row(
    rows: &mut DrawerRows<'_>,
    step: Step,
    slot: &mut PanelRate,
    calibration: &mut PanelCalibration,
    selected_refresh: &mut OdinRefreshRate,
    frame: &Frame<'_>,
) {
    use crate::odin_sway::feedback::Request;
    use std::sync::{Arc, OnceLock};

    let playing = frame.app.state.playing;
    if let Ok(store) = panel_refresh::PanelRefreshStore::global().lock() {
        *selected_refresh = store.effective_rate(playing);
    }

    const ODIN_RATES: [OdinRefreshRate; 2] = [OdinRefreshRate::Hz60, OdinRefreshRate::Hz120];
    let delta = qa_choice(
        rows,
        step,
        qa_id("panel-refresh-switch"),
        icons::MONITOR,
        t!("Refresh rate"),
        selected_refresh.label(),
    );
    if delta != 0 {
        let next = stepped(&ODIN_RATES, *selected_refresh, delta);
        if next != *selected_refresh {
            *selected_refresh = next;
            let scope = playing.map_or(
                panel_refresh::PanelRefreshScope::Global,
                panel_refresh::PanelRefreshScope::PerGame,
            );
            let ctx = rows.ui.ctx().clone();
            frame.app._rt.spawn(async move {
                let outcome = tokio::task::spawn_blocking(move || {
                    panel_refresh::apply_and_persist_refresh_global(
                        scope,
                        panel_refresh::PanelRefreshRequest::Explicit(next),
                        true,
                    )
                })
                .await;
                match outcome {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => tracing::warn!(?scope, ?next, %err, "failed to apply and persist Odin 3 panel refresh rate"),
                    Err(err) => tracing::warn!(?scope, ?next, %err, "panel refresh worker panicked"),
                }
                ctx.request_repaint();
            });
            rows.ui.ctx().request_repaint();
        }
    }

    if calibration.is_none() {
        let cell = Arc::new(OnceLock::new());
        *calibration = Some(cell.clone());
        let ctx = rows.ui.ctx().clone();
        frame.app._rt.spawn(async move {
            let status = tokio::task::spawn_blocking(|| panel_refresh::query_panel_calibration_status().ok())
                .await
                .ok()
                .flatten();
            let _ = cell.set(status);
            ctx.request_repaint();
        });
    }
    if let Some(Some(cal)) = calibration.as_ref().and_then(|c| c.get())
        && cal.supported
    {
        let badge = if cal.has_saved_overrides() {
            format!(
                "DSI-1 · 60/120 Hz ({} / {})",
                cal.saved_60.or(cal.live_60).unwrap_or(0),
                cal.saved_120.or(cal.live_120).unwrap_or(0)
            )
        } else {
            format!("DSI-1 · 60/120 Hz ({})", t!("Default"))
        };
        rows.note(&badge);
    }

    let value = match slot.as_ref() {
        None => "—",
        Some(cell) => match cell.get() {
            None => "…",
            Some(None) => t!("Unavailable"),
            Some(Some(hz)) => hz.as_str(),
        },
    };
    if qa_button(rows, qa_id("panel-mode"), icons::MONITOR, t!("Check panel refresh rate"), value, false)
        && rows.active && slot.as_ref().is_none_or(|cell| cell.get().is_some())
    {
        let reply = Arc::new(OnceLock::new());
        *slot = Some(reply.clone());
        let ctx = rows.ui.ctx().clone();
        frame.app._rt.spawn(async move {
            let rate = match Request::detect(false) {
                Some(request) => request.read_panel_hz().await,
                None => None,
            };
            let _ = reply.set(rate);
            ctx.request_repaint();
        });
        rows.ui.ctx().request_repaint();
    }
    rows.note(t!("Last mode reading in Hz. Game FPS may differ."));
}

fn performance_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    step: Step,
    steam_skin: bool,
    palette: &SteamSkinPalette,
) -> bool {
    let shared = f.app.shared_flags();
    let flags = *shared.lock().unwrap_or_else(|e| e.into_inner());
    section_caption(rows, steam_skin, palette, t!("In-game overlay"));
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("overlay-enabled"),
        icons::MONITOR,
        t!("Show the overlay in games"),
        flags.overlay_enabled,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).overlay_enabled = !flags.overlay_enabled;
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        rows.ui.ctx().request_repaint();
    }
    rows.note(t!("Open in supported games with Shift+Tab or Guide. Applies on the next game launch."));
    let item = qa_id("fps");
    let delta = qa_choice(rows, step, item, icons::CHART_BAR, t!("FPS counter"), flags.fps_counter.label());
    if delta != 0 {
        let next = stepped(&FpsCorner::ALL, flags.fps_counter, delta);
        if next != flags.fps_counter {
            shared.lock().unwrap_or_else(|e| e.into_inner()).fps_counter = next;
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            rows.ui.ctx().request_repaint();
        }
    }
    if flags.fps_counter != FpsCorner::Off
        && toggle_row(
            rows,
            steam_skin,
            palette,
            qa_id("fps-contrast"),
            icons::EYE,
            t!("High contrast color"),
            flags.fps_high_contrast,
        )
    {
        shared.lock().unwrap_or_else(|e| e.into_inner()).fps_high_contrast = !flags.fps_high_contrast;
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        rows.ui.ctx().request_repaint();
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use crate::overlay::OverlayMenu;
        let route = f.app.overlay.menu_route(flags.overlay_enabled);
        let label = match route {
            OverlayMenu::Preview => Some(t!("Preview overlay")),
            OverlayMenu::Disabled => {
                rows.note(t!("The overlay is off for this game."));
                None
            }
            OverlayMenu::OtherSession => {
                rows.note(t!("No matching overlay session is available."));
                None
            }
            OverlayMenu::Window => {
                rows.note(t!("No in-game overlay connection. A separate window may appear behind a fullscreen game."));
                Some(if f.app.overlay.is_visible() { t!("Close overlay window") } else { t!("Try overlay window") })
            }
            OverlayMenu::Connected => Some(t!("Toggle connected overlay")),
        };
        if let Some(label) = label
            && qa_button(rows, qa_id("preview"), icons::EYE, label, "", false)
        {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            if route == OverlayMenu::Window {
                f.app.overlay.toggle_window(rows.ui.ctx(), flags.overlay_enabled);
                return true;
            }
            f.actions.push(Action::ToggleOverlay);
            return true;
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if qa_button(rows, qa_id("preview"), icons::EYE, t!("Preview overlay"), "", false) {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        f.actions.push(Action::ToggleOverlay);
        return true;
    }
    rows.separator();
    section_caption(rows, steam_skin, palette, t!("Display"));
    let ctx = rows.ui.ctx();
    let (painted_color, hdr_notice) = bp.settings.qam_color_preference(ctx);
    let color_revision = painted_color.revision();
    // Only a confirmed unavailable/HDR-protected receipt changes the row's
    // presentation. Transient paint/input fences still gate writes but do not
    // turn supported controls into permanently grey placeholders.
    let color_available = hdr_notice.is_none();
    let accepts_color = !f.app.demo && !f.app.exiting && !ctx.will_discard()
        && super::handoff::focused(ctx) && color_available;
    if steam_skin {
        qam_color_edit_revision(rows.ui, accepts_color.then_some(color_revision));
    }
    let s_cfg = painted_color.settings;
    let color_delta = qa_choice_available(
        rows, step, qa_id("display-color-preset"), icons::PALETTE, t!("Profile"),
        qam_color_preset_label(s_cfg.preset), color_available,
    );
    let next_preset = if color_delta == 0 { s_cfg.preset }
        else { stepped(&ColorPreset::ALL, s_cfg.preset, color_delta) };
    // Both sliders are painted from the same confirmed snapshot as the preset.
    let vib_notches = DISPLAY_VIBRANCY_STEPS.len();
    let vib_idx = s_cfg.vibrancy_index();
    let vib_text = format!("{:.2}×", s_cfg.for_controls().vibrancy);
    let next_vib = qa_notch_slider_available(
        rows, step, "display-color-vibrancy", icons::PALETTE, t!("Color vibrancy"), &vib_text,
        vib_notches, vib_idx, None, Some(color_revision), color_available,
    );
    let temp_notches = DISPLAY_TEMP_STEPS_K.len();
    let temp_idx = DISPLAY_TEMP_STEPS_K.iter().enumerate()
        .min_by_key(|&(_, &t)| t.abs_diff(s_cfg.temperature_k))
        .map(|(i, _)| i).unwrap_or(7);
    let temp_text = format!("{}K", s_cfg.temperature_k);
    let next_temp = qa_notch_slider_available(
        rows, step, "display-color-temperature", icons::SPARKLE, t!("Color temperature"), &temp_text,
        temp_notches, temp_idx, None, Some(color_revision), color_available,
    );
    // Ambiguous input cannot create a second writer; there is no optimistic
    // engine copy or deferred result that can be replayed after a handoff.
    if accepts_color {
        match ((next_preset != s_cfg.preset).then_some(next_preset), next_vib, next_temp) {
            (Some(preset), None, None) if bp.settings.edit_confirmed_color(ctx, f.actions, painted_color,
                |color| color.apply_preset(preset)) => play_sound(ctx, bp, f, Cue::Confirm),
            (None, Some(idx), None) if bp.settings.edit_confirmed_color(ctx, f.actions, painted_color,
                |color| color.set_vibrancy(DISPLAY_VIBRANCY_STEPS[idx])) => play_sound(ctx, bp, f, Cue::FocusMove),
            (None, None, Some(idx)) if bp.settings.edit_confirmed_color(ctx, f.actions, painted_color,
                |color| color.set_temperature_k(DISPLAY_TEMP_STEPS_K[idx])) => play_sound(ctx, bp, f, Cue::FocusMove),
            _ => {}
        }
        if next_preset != s_cfg.preset || next_vib.is_some() || next_temp.is_some() {
            ctx.request_repaint();
        }
    }
    if let Some(notice) = hdr_notice {
        rows.note(notice);
    }
    #[cfg(target_os = "linux")]
    {
        rows.separator();
        let precompile = client::shaders::precompile();
        if toggle_row(
            rows,
            steam_skin,
            palette,
            qa_id("shader-precompile"),
            icons::LIGHTNING,
            t!("Compile shaders before a game starts"),
            precompile,
        ) {
            client::shaders::set_precompile(!precompile);
            let _ = f.app._rt.spawn_blocking(client::apply_steam_prefs);
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            rows.ui.ctx().request_repaint();
        }
    }
    rows.separator();
    for (key, label, icon, section) in [
        ("controller-settings", t!("Controller settings"), icons::CONTROLLER, settings::CONTROLLER),
        ("overlay-settings", t!("In-game overlay"), icons::MONITOR, settings::OVERLAY),
    ] {
        if qa_button(rows, qa_id(key), icon, label, icons::CARET_RIGHT, false) {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            bp.open_settings_at(section, f.now);
            return true;
        }
    }
    false
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QamNoticeEffect {
    TogglePreferences,
    MarkAll,
    ToggleDnd,
    ToggleChatToast,
    TogglePrivacy,
    NotificationsPage,
    Summary(i32),
    OpenRow { id: u64, index: usize, mark_one: bool },
}

#[derive(Clone, Copy)]
struct QamChatPrivacy {
    requested: bool,
    // Keep the writable preference distinct from the saved/protected policy.
    policy_locked: bool,
}

impl QamChatPrivacy {
    fn current(requested: bool) -> Self {
        Self {
            requested,
            policy_locked: super::system::notif_rules::live_policy().hide_chat_previews,
        }
    }

    fn hidden(self) -> bool { self.requested || self.policy_locked }

    fn hides_preview(self, kind: i32) -> bool { kind == 13 && self.hidden() }

    fn may_change(self) -> bool { !self.policy_locked }

    fn preview(self, kind: i32, reveal: impl FnOnce() -> (&'static str, String)) -> (&'static str, String) {
        if self.hides_preview(kind) {
            (icons::CHATS, t!("New chat messages").to_owned())
        } else {
            reveal()
        }
    }
}

#[derive(Clone, Copy)]
struct QamNotificationReadScope {
    owner: SteamId,
    launch_epoch: u64,
}

impl QamNotificationReadScope {
    fn capture(state: &client::State) -> Self {
        Self { owner: state.steam_id, launch_epoch: state.launch_epoch }
    }

    fn current(self, state: &client::State) -> bool {
        self.owner != 0 && self.launch_epoch != 0
            && self.owner == state.steam_id && self.launch_epoch == state.launch_epoch
            && state.notification_live()
    }
}

fn qam_notification_read_ready(state: &client::State, id: Option<u64>) -> bool {
    use client::NotificationReadStatus::{Failed, Unread};
    matches!(state.notification_read_status(id), Unread | Failed)
}

fn qam_request_notification_read(
    f: &mut Frame<'_>, ctx: &egui::Context, scope: QamNotificationReadScope, id: Option<u64>,
) -> bool {
    // Client::request_notification_read revalidates the live ticket and
    // reports actual enqueue. The UI does not send or mutate the inbox directly.
    !f.app.demo && !f.app.exiting && !ctx.will_discard()
        && scope.current(&f.app.state) && qam_notification_read_ready(&f.app.state, id)
        && f.app.client.request_notification_read(&mut f.app.state, id)
}

fn qam_notification_read_note(state: &client::State, id: Option<u64>) -> Option<&'static str> {
    match state.notification_read_status(id) {
        client::NotificationReadStatus::Pending => Some(t!("Busy")),
        client::NotificationReadStatus::Failed => Some(t!("Readback unavailable")),
        _ => None,
    }
}

/// Revalidate against the account-scoped current snapshot immediately
/// before reaching the old receiver. The view only supplies typed intent.
fn qam_notice_effect(
    actor: SteamId,
    state: &client::State,
    demo: bool,
    action: super::steam_ui::qam::activity::ActivityAction,
) -> Option<QamNoticeEffect> {
    use super::steam_ui::qam::activity::{self, ActivityAction as A, NotificationSummaryKind as K};
    if actor != state.steam_id {
        return None;
    }
    Some(match action {
        A::MarkAllRead if activity::mark_all_allowed(
            actor == state.steam_id, state.notification_live(), demo,
            state.notifications.as_ref().map_or(0, |inbox| inbox.unread),
        ) && qam_notification_read_ready(state, None) =>
        {
            QamNoticeEffect::MarkAll
        }
        A::ToggleNotificationPreferences => QamNoticeEffect::TogglePreferences,
        A::ToggleDoNotDisturb => QamNoticeEffect::ToggleDnd,
        A::ToggleChatToasts => QamNoticeEffect::ToggleChatToast,
        A::ToggleHideChatPreviews => QamNoticeEffect::TogglePrivacy,
        A::OpenNotificationsPage => QamNoticeEffect::NotificationsPage,
        A::OpenSummary(kind) => {
            let inbox = state.notifications.as_ref()?;
            let available = match kind {
                K::Gifts => inbox.pending_gifts,
                K::FriendRequests => inbox.pending_friends,
                K::MobileConfirmations => inbox.confirmations,
            };
            if available == 0 {
                return None;
            }
            QamNoticeEffect::Summary(kind.steam_kind() as i32)
        }
        A::OpenNotification { id, index } => {
            let inbox = state.notifications.as_ref()?;
            let notice = activity::matching_notice(actor == state.steam_id, &inbox.items, id, index, |n| n.id)?;
            QamNoticeEffect::OpenRow {
                id,
                index,
                mark_one: id != 0 && !notice.read && !demo && state.notification_live()
                    && qam_notification_read_ready(state, Some(id)),
            }
        }
        _ => return None,
    })
}

fn steam_notification_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    preferences_open: &mut bool,
) -> bool {
    use super::steam_ui::qam::activity::{self, NotificationRowItem, NotificationsModel};
    let shared = f.app.shared_flags();
    let state = &f.app.state;
    let actor = state.steam_id;
    let data = state.notifications.as_ref();
    let flags = *shared.lock().unwrap_or_else(|e| e.into_inner());
    let privacy = QamChatPrivacy::current(flags.hide_chat_previews);
    let read_scope = QamNotificationReadScope::capture(state);
    let unread = data.map_or(0, |inbox| inbox.unread);
    if *preferences_open {
        if privacy.policy_locked {
            rows.note(t!("Chat previews are hidden by notification settings."));
        }
        if let Some(note) = qam_notification_read_note(state, None) {
            rows.note(note);
        }
    }
    let model = NotificationsModel {
        owner_epoch: (actor != 0 && state.launch_epoch != 0).then_some((actor, state.launch_epoch)),
        refresh: state.notification_refresh,
        unread,
        can_mark_all: activity::mark_all_allowed(read_scope.current(state), state.notification_live(), f.app.demo, unread)
            && qam_notification_read_ready(state, None),
        do_not_disturb: flags.do_not_disturb,
        toast_messages: flags.toast_messages,
        hide_chat_previews: privacy.hidden(),
        pending_gifts: data.map_or(0, |inbox| inbox.pending_gifts),
        pending_friends: data.map_or(0, |inbox| inbox.pending_friends),
        confirmations: data.map_or(0, |inbox| inbox.confirmations),
        items: data.into_iter().flat_map(|inbox| &inbox.items).take(activity::MAX_NOTIFICATIONS).enumerate()
            .map(|(index, notice)| {
                let (_, preview_text) = privacy.preview(notice.kind, || {
                    crate::shell::notification_preview_text(state, notice, false)
                });
                let age = ui::ago(notice.time);
                NotificationRowItem {
                    id: notice.id,
                    index,
                    time: notice.time,
                    is_chat: notice.kind == 13,
                    preview_text,
                    age_label: match qam_notification_read_note(state, Some(notice.id)) {
                        Some(note) if !notice.read => format!("{age} · {note}"),
                        _ => age,
                    },
                    read: notice.read,
                }
            })
            .collect(),
        service_available: data.is_some(),
    };
    let theme = rows.theme;
    let scale = rows.s;
    let (next_y, action) = activity::draw_notifications(
        rows.ui, rows.focus, rows.clip, rows.span, rows.y, scale, rows.active, rows.place,
        &model, *preferences_open,
        |ui, id, index, rect| {
            if let Some(notice) = data.and_then(|inbox| activity::matching_notice(
                actor == state.steam_id, &inbox.items, id, index, |n| n.id,
            )).filter(|notice| !privacy.hides_preview(notice.kind))
            {
                let (icon, _) = crate::shell::notification_preview_text(state, notice, false);
                crate::shell::notification_picture_scaled(
                    ui, theme, state, notice, icon, rect, scale, false,
                );
            }
        },
    );
    rows.y = next_y;
    // A newly received snapshot or a changed login scope may paint immediately,
    // but may not inherit an earlier card/mark-all action.
    if model.owner_epoch != ((f.app.state.steam_id != 0 && f.app.state.launch_epoch != 0)
        .then_some((f.app.state.steam_id, f.app.state.launch_epoch)))
        || model.refresh != f.app.state.notification_refresh
    { return false; }
    let Some(effect) = action.and_then(|action| qam_notice_effect(actor, &f.app.state, f.app.demo, action)) else {
        return false;
    };
    match effect {
        QamNoticeEffect::TogglePreferences => {
            // Disclosure only: this is drawer-local and never stores a
            // preference, marks a notification or dispatches a client command.
            *preferences_open = !*preferences_open;
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            rows.ui.ctx().request_repaint();
            false
        }
        QamNoticeEffect::MarkAll => {
            if qam_request_notification_read(f, rows.ui.ctx(), read_scope, None) {
                play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
                rows.ui.ctx().request_repaint();
            }
            false
        }
        QamNoticeEffect::ToggleDnd | QamNoticeEffect::ToggleChatToast | QamNoticeEffect::TogglePrivacy => {
            if effect == QamNoticeEffect::TogglePrivacy
                && (!privacy.may_change() || !QamChatPrivacy::current(privacy.requested).may_change())
            {
                return false;
            }
            {
                let mut current = shared.lock().unwrap_or_else(|e| e.into_inner());
                match effect {
                    QamNoticeEffect::ToggleDnd => current.do_not_disturb = !flags.do_not_disturb,
                    QamNoticeEffect::ToggleChatToast => current.toast_messages = !flags.toast_messages,
                    QamNoticeEffect::TogglePrivacy => current.hide_chat_previews = !current.hide_chat_previews,
                    _ => unreachable!(),
                }
            }
            finish_qam_popup_change(rows.ui.ctx(), bp, f);
            false
        }
        QamNoticeEffect::NotificationsPage => {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            bp.open(Page::Notifications, f.now);
            true
        }
        QamNoticeEffect::Summary(kind) => {
            let summary = model::Notification { kind, ..Default::default() };
            crate::shell::open_notification(rows.ui.ctx(), &f.app.state, &summary, f.actions)
        }
        QamNoticeEffect::OpenRow { id, index, mark_one } => {
            let data = f.app.state.notifications.as_ref();
            let Some(notice) = data.and_then(|inbox| activity::matching_notice(
                actor == f.app.state.steam_id, &inbox.items, id, index, |n| n.id,
            )) else {
                return false;
            };
            let queued = f.actions.len();
            let navigated = crate::shell::open_notification(rows.ui.ctx(), &f.app.state, notice, f.actions);
            if let Some(&Action::OpenChat(id)) = f.actions.get(queued) {
                f.actions.remove(queued);
                bp.open(Page::Chat(ChatTarget::Friend(id)), f.now);
            }
            if activity::read_after_open(navigated, mark_one, model.refresh == f.app.state.notification_refresh)
                && qam_request_notification_read(f, rows.ui.ctx(), read_scope, Some(id)) {
                rows.ui.ctx().request_repaint();
            }
            navigated
        }
    }
}

#[cfg(test)]
#[test]
fn m4_notifications_host_resolves_current_actor_index_permissions_and_summary() {
    use super::steam_ui::qam::activity::{ActivityAction as A, NotificationSummaryKind as K};
    let actor = 76561197965010010;
    let mut state = client::State::default();
    let login = client::Event::LoggedIn { steam_id: actor, account: "synthetic-notification-fixture".to_owned() };
    state.apply(&client::Event::Link(client::Link::Online));
    state.apply(&login);
    let ticket = std::sync::Arc::new(());
    let data = model::Notifications {
        unread: 1, pending_gifts: 1, pending_friends: 2, confirmations: 3,
        items: vec![model::Notification { id: 7, kind: 13, time: 2, ..Default::default() },
                    model::Notification { id: 8, read: true, time: 1, ..Default::default() }],
    };
    // Reproduce the legacy/cache access sequence before the actual
    // authenticated epoch. Neither event can authorize a whole-inbox read.
    state.apply(&client::Event::Notifications(data.clone()));
    state.apply(&client::Event::NotificationAccess { owner: actor, ticket: std::sync::Arc::downgrade(&ticket) });
    assert!(state.notification_live());
    let row = A::OpenNotification { id: 7, index: 0 };
    let real = |id, index, mark_one| Some(QamNoticeEffect::OpenRow { id, index, mark_one });
    // A live access ticket alone is not a current inbox readback. This
    // is the original fixture's missing generation: navigation only.
    assert_eq!(state.notification_read_status(Some(7)), client::NotificationReadStatus::Unknown);
    assert_eq!(qam_notice_effect(actor, &state, false, row), real(7, 0, false));
    assert_eq!(qam_notice_effect(actor, &state, false, A::MarkAllRead), None);
    // Drive the same genuine current-owner epoch/snapshot events as the actor.
    state.apply(&client::Event::LaunchEpoch { owner: actor, epoch: 3 });
    state.apply(&client::Event::NotificationSnapshot {
        owner: actor, login_epoch: 3, refresh: 1,
        ticket: std::sync::Arc::downgrade(&ticket), data,
    });
    assert_eq!(state.notification_read_status(Some(7)), client::NotificationReadStatus::Unread);
    // Even a live single-row snapshot is not a complete global unread proof.
    assert_eq!(state.notification_read_status(None), client::NotificationReadStatus::Unknown);
    assert_eq!(qam_notice_effect(actor, &state, false, A::MarkAllRead), None);
    state.apply(&client::Event::NotificationReadCohort {
        owner: actor, login_epoch: 3, refresh: 1,
        ticket: std::sync::Arc::downgrade(&ticket), ids: vec![7],
    });
    let scope = QamNotificationReadScope::capture(&state);
    assert!(scope.current(&state));
    let mut changed = state.clone();
    changed.apply(&login);
    changed.apply(&client::Event::LaunchEpoch { owner: actor, epoch: 4 });
    assert!(!scope.current(&changed));
    changed.apply(&client::Event::NotificationReadCohort {
        owner: actor, login_epoch: 3, refresh: 1,
        ticket: std::sync::Arc::downgrade(&ticket), ids: vec![7],
    });
    assert_eq!(qam_notice_effect(actor, &changed, false, A::MarkAllRead), None);
    assert_eq!(qam_notice_effect(actor, &state, false, row), real(7, 0, true));
    // Simulate only the accepted receipt event; no real client, network or mutation.
    let Some(client::Command::MarkNotificationsRead { read, .. }) = state.notification_read(Some(7)) else {
        panic!("current synthetic unread notification must produce a read ticket");
    };
    state.apply(&client::Event::NotificationReadPending(read.clone()));
    assert_eq!(state.notification_read_status(Some(7)), client::NotificationReadStatus::Pending);
    assert_eq!(qam_notice_effect(actor, &state, false, row), real(7, 0, false));
    assert_eq!(qam_notice_effect(actor, &state, false, A::MarkAllRead), None);
    assert!(state.notification_read(Some(7)).is_none());
    state.apply(&client::Event::NotificationReadReceipt { request: read, confirmed: false });
    assert_eq!(state.notification_read_status(Some(7)), client::NotificationReadStatus::Failed);
    assert_eq!(qam_notice_effect(actor, &state, false, row), real(7, 0, true));
    assert_eq!(qam_notice_effect(actor, &state, true, row), real(7, 0, false));
    assert_eq!(qam_notice_effect(actor, &state, false, A::OpenNotification { id: 8, index: 1 }), real(8, 1, false));
    assert_eq!(qam_notice_effect(actor, &state, false, A::OpenNotification { id: 7, index: 15 }), None);
    assert_eq!(qam_notice_effect(actor+1, &state, false, row), None);
    assert_eq!(qam_notice_effect(actor, &state, false, A::MarkAllRead), Some(QamNoticeEffect::MarkAll));
    assert_eq!(qam_notice_effect(actor, &state, true, A::MarkAllRead), None);
    for (kind, expected) in [(K::Gifts, 2), (K::FriendRequests, 5), (K::MobileConfirmations, 26)] {
        assert_eq!(qam_notice_effect(actor, &state, false, A::OpenSummary(kind)), Some(QamNoticeEffect::Summary(expected)));
    }
    for (action, effect) in [
        (A::ToggleNotificationPreferences, QamNoticeEffect::TogglePreferences),
        (A::ToggleDoNotDisturb, QamNoticeEffect::ToggleDnd),
        (A::ToggleChatToasts, QamNoticeEffect::ToggleChatToast),
        (A::ToggleHideChatPreviews, QamNoticeEffect::TogglePrivacy),
        (A::OpenNotificationsPage, QamNoticeEffect::NotificationsPage),
    ] {
        assert_eq!(qam_notice_effect(actor, &state, false, action), Some(effect));
        assert_eq!(qam_notice_effect(actor+1, &state, false, action), None);
    }
    {
        // Mark-all addresses only the old unread ID. A later real inbox
        // publication containing a different unread row is not a failed all.
        let mut arrived = state.clone();
        let Some(client::Command::MarkNotificationsRead { read, ids, .. }) = arrived.notification_read(None) else {
            panic!("complete initial cohort must admit Mark all");
        };
        assert!(read.frozen_all);
        assert_eq!(ids, vec![7]);
        arrived.apply(&client::Event::NotificationReadPending(read.clone()));
        let next_ticket = std::sync::Arc::new(());
        arrived.apply(&client::Event::NotificationSnapshot {
            owner: actor, login_epoch: 3, refresh: 2, ticket: std::sync::Arc::downgrade(&next_ticket),
            data: model::Notifications { unread: 1,
                items: vec![model::Notification { id: 9, time: 3, ..Default::default() },
                    model::Notification { id: 7, read: true, time: 2, ..Default::default() },
                    model::Notification { id: 8, read: true, time: 1, ..Default::default() }],
                ..Default::default() },
        });
        arrived.apply(&client::Event::NotificationReadCohort {
            owner: actor, login_epoch: 3, refresh: 2, ticket: std::sync::Arc::downgrade(&next_ticket), ids: vec![9],
        });
        arrived.apply(&client::Event::NotificationReadReceipt { request: read, confirmed: true });
        assert_eq!(arrived.notification_read_status(Some(7)), client::NotificationReadStatus::Read);
        assert_eq!(arrived.notification_read_status(Some(9)), client::NotificationReadStatus::Unread);
        assert_eq!(arrived.notification_read_status(None), client::NotificationReadStatus::Unread);
        assert_eq!(qam_notice_effect(actor, &arrived, false, A::MarkAllRead), Some(QamNoticeEffect::MarkAll));
        assert_eq!(arrived.notifications.as_ref().unwrap().unread, 1);
        let Some(client::Command::MarkNotificationsRead { ids, .. }) = arrived.notification_read(None) else {
            panic!("new unread cohort must be separately reviewable");
        };
        assert_eq!(ids, vec![9]);
    }
    let new_ticket = std::sync::Arc::new(());
    let mut reordered = state.notifications.as_ref().unwrap().clone();
    reordered.items.iter_mut().find(|row| row.id == 8).unwrap().time = 3;
    reordered.pending_friends = 0;
    state.apply(&client::Event::NotificationSnapshot {
        owner: actor, login_epoch: 3, refresh: 2, ticket: std::sync::Arc::downgrade(&new_ticket),
        data: reordered,
    });
    state.apply(&client::Event::NotificationReadCohort {
        owner: actor, login_epoch: 3, refresh: 2, ticket: std::sync::Arc::downgrade(&new_ticket), ids: vec![7],
    });
    assert_eq!(qam_notice_effect(actor, &state, false, row), None);
    assert_eq!(qam_notice_effect(actor, &state, false, A::OpenSummary(K::FriendRequests)), None);
    let swapped = A::OpenNotification { id: 7, index: 1 };
    drop(ticket);
    drop(new_ticket);
    assert_eq!(qam_notice_effect(actor, &state, false, swapped), real(7, 1, false));
    assert_eq!(qam_notice_effect(actor, &state, false, A::MarkAllRead), None);
    assert_eq!(state.notifications.as_ref().unwrap().unread, 1);
    assert!(!state.notifications.as_ref().unwrap().items[1].read, "the fixture never sends or marks anything");
}

#[cfg(test)]
#[test]
fn w18_qam_chat_privacy_masks_at_the_source_without_building_chat_preview() {
    use std::cell::Cell;
    for (requested, policy_locked) in [(true, false), (false, true), (true, true), (false, false)] {
        let policy = QamChatPrivacy { requested, policy_locked };
        let built = Cell::new(0);
        let reveal = || {
            built.set(built.get() + 1);
            (icons::CHATS, "synthetic sender only".to_owned())
        };
        let (_, label) = policy.preview(13, reveal);
        assert_eq!(policy.may_change(), !policy_locked);
        assert_eq!(policy.hides_preview(13), requested || policy_locked);
        if requested || policy_locked {
            assert_eq!(built.get(), 0);
            assert_eq!(label, t!("New chat messages"));
        } else {
            assert_eq!(built.get(), 1);
            assert_eq!(label, "synthetic sender only");
        }
        let (_, label) = policy.preview(5, reveal);
        assert_eq!(label, "synthetic sender only");
        assert!(!policy.hides_preview(5));
    }
}

fn notification_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    steam_skin: bool,
    palette: &SteamSkinPalette,
    preferences_open: &mut bool,
) -> bool {
    if steam_skin {
        return steam_notification_rows(rows, bp, f, preferences_open);
    }
    let unread = f.app.state.notifications.as_ref().map_or(0, |n| n.unread);
    let read_scope = QamNotificationReadScope::capture(&f.app.state);
    rows.heading(&t!("{n} unread", n = unread));
    rows.gap(4.0);
    if unread > 0 && !f.app.demo && read_scope.current(&f.app.state)
        && qam_notification_read_ready(&f.app.state, None)
        && qa_button(rows, qa_id("mark-all"), icons::CHECK, t!("Mark all as read"), "", false)
        && qam_request_notification_read(f, rows.ui.ctx(), read_scope, None)
    {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        rows.ui.ctx().request_repaint();
    }
    let shared = f.app.shared_flags();
    let flags = *shared.lock().unwrap_or_else(|e| e.into_inner());
    let mut privacy = QamChatPrivacy::current(flags.hide_chat_previews);
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("notification-toasts"),
        icons::BELL,
        t!("Do Not Disturb"),
        flags.do_not_disturb,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb = !flags.do_not_disturb;
        finish_qam_popup_change(rows.ui.ctx(), bp, f);
    }
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("chat-toasts"),
        icons::CHAT,
        t!("New chat messages"),
        flags.toast_messages,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).toast_messages = !flags.toast_messages;
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        f.app.refresh_popups();
        rows.ui.ctx().request_repaint();
    }
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("hide-chat-previews"),
        icons::EYE_SLASH,
        t!("Hide chat previews"),
        privacy.hidden(),
    ) && privacy.may_change() && QamChatPrivacy::current(privacy.requested).may_change() {
        let requested = {
            let mut current = shared.lock().unwrap_or_else(|e| e.into_inner());
            current.hide_chat_previews = !current.hide_chat_previews;
            current.hide_chat_previews
        };
        privacy = QamChatPrivacy::current(requested);
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        f.app.refresh_popups();
        rows.ui.ctx().request_repaint();
    }
    if privacy.policy_locked {
        rows.note(t!("Chat previews are hidden by notification settings."));
    }
    if qa_button(rows, qa_id("notifications-page"), icons::BELL, t!("Notifications"), icons::CARET_RIGHT, false) {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        bp.open(Page::Notifications, f.now);
        return true;
    }
    let data = f.app.state.notifications.as_ref();
    if let Some(d) = data {
        let mut summary = Vec::new();
        if d.pending_gifts > 0 {
            summary.push(("gifts", icons::GIFT, t!("{n} gifts waiting for you", n = d.pending_gifts), 2));
        }
        if d.pending_friends > 0 {
            summary.push(("friends", icons::USER_PLUS, t!("{n} friend requests", n = d.pending_friends), 5));
        }
        if d.confirmations > 0 {
            summary.push(("confirmations", icons::SHIELD, t!("{n} confirmations waiting in the Steam Mobile app", n = d.confirmations), 26));
        }
        if !summary.is_empty() {
            rows.gap(6.0);
            for (key, icon, text, kind) in summary {
                if qa_button(rows, qa_id(key), icon, &text, icons::CARET_RIGHT, false) {
                    let row = model::Notification { kind, ..Default::default() };
                    return crate::shell::open_notification(rows.ui.ctx(), &f.app.state, &row, f.actions);
                }
            }
        }
    }
    rows.separator();
    if let Some(data) = data.filter(|n| !n.items.is_empty()) {
        let mut navigated = false;
        let mut mark_read_id: Option<u64> = None;
        let s = rows.s;
        for (idx, n) in data.items.iter().take(15).enumerate() {
            let (icon, text) = privacy.preview(n.kind, || {
                crate::shell::notification_preview_text(&f.app.state, n, false)
            });
            let rect = rows.next_rect(82.0);
            let (hit, is_steam) = qa_tile(rows, Id::unique(("bp-qa-notification", n.id, idx)), rect);
            if rect.intersects(rows.clip) {
                let color = if is_steam && hit.focused {
                    palette.focus_text
                } else if n.read {
                    rows.theme.text_dim
                } else {
                    rows.theme.text
                };
                let time_fg = if is_steam && hit.focused { palette.focus_subtext } else { rows.theme.text_faint };
                let pic = Rect::from_center_size(rect.left_center() + vec2(38.0 * s, 0.0), vec2(50.0 * s, 50.0 * s));
                let p = rows.ui.painter();
                if privacy.hides_preview(n.kind) {
                    p.text(pic.center(), Align2::CENTER_CENTER, icons::CHATS, w::font(20.0 * s), rows.theme.text_dim);
                } else {
                    crate::shell::notification_picture_scaled(rows.ui, rows.theme, &f.app.state, n, icon, pic, s, false);
                }
                let x = pic.right() + 16.0 * s;
                let text_w = (rect.right() - x - 26.0 * s).max(40.0);
                paint::wrapped(
                    p,
                    pos2(x, rect.top() + 12.0 * s),
                    &text,
                    w::font_medium(18.5 * s),
                    color,
                    text_w,
                    2,
                );
                paint::line(
                    p,
                    pos2(x, rect.bottom() - 10.0 * s),
                    Align2::LEFT_BOTTOM,
                    &ui::ago(n.time),
                    w::font(15.0 * s),
                    time_fg,
                    text_w,
                );
                if !n.read {
                    let dot = if is_steam { palette.accent_blue } else { rows.theme.accent };
                    p.circle_filled(rect.right_center() - vec2(14.0 * s, 0.0), 4.5 * s, dot);
                }
            }
            if hit.activated && !navigated {
                if !n.read && !f.app.demo {
                    mark_read_id = Some(n.id);
                }
                let queued = f.actions.len();
                navigated = crate::shell::open_notification(rows.ui.ctx(), &f.app.state, n, f.actions);
                if let Some(&Action::OpenChat(id)) = f.actions.get(queued) {
                    f.actions.remove(queued);
                    bp.open(Page::Chat(ChatTarget::Friend(id)), f.now);
                }
            }
        }
        if let Some(id) = mark_read_id
            && qam_request_notification_read(f, rows.ui.ctx(), read_scope, Some(id))
        {
            rows.ui.ctx().request_repaint();
        }
        navigated
    } else {
        rows.note(if data.is_some() { t!("You're all caught up.") } else { t!("Notifications unavailable") });
        false
    }
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QamFriendDestination {
    FriendsPage,
    FriendChat(SteamId),
}

/// The skin exposes navigation intent only. Recheck identity and an existing
/// friend before asking the live host to open the exact original destination.
fn qam_friend_destination(
    owner_epoch: (SteamId, u64),
    state: &client::State,
    intent: super::steam_ui::qam::activity::ActivityAction,
) -> Option<QamFriendDestination> {
    use super::steam_ui::qam::activity::ActivityAction;
    if (state.steam_id, state.launch_epoch) != owner_epoch {
        return None;
    }
    match intent {
        ActivityAction::OpenFriendsPage => Some(QamFriendDestination::FriendsPage),
        ActivityAction::OpenChat(id) if qam_friend_row(state, id).is_some() => {
            Some(QamFriendDestination::FriendChat(id))
        }
        _ => None,
    }
}

// Account-specific favorites and the existing privacy-aware current
// presence projector, never the old unscoped favorite preference.
fn lobby_invite_candidates(state: &client::State, prefs: &crate::app::Prefs) -> Vec<lobby_invites::Candidate> {
    let favorites=prefs.favorite_friends_by_account.get(&state.steam_id);
    let mut candidates:Vec<_>=state.friends.keys().filter_map(|&id|{
        if !lobby_invites::allowed_friend(state,id) {return None;}
        let persona=state.personas.get(&id)?;
        let presence=crate::shell::remote_friend_presence(state,persona);
        Some(lobby_invites::Candidate{id,
            name:super::steam_skin_views::friend_display_name(persona,true,prefs.friends_nickname_parens),
            presence:presence.text(state,persona),online:presence.online(),
            favorite:favorites.is_some_and(|ids|ids.contains(&id))})
    }).collect();
    candidates.sort_by_cached_key(|a|(a.name.to_lowercase(),a.id));
    candidates
}

fn steam_friend_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &Frame<'_>,
    cache: &mut FriendRowsCache,
    gap12: Option<Gap12>,
) -> bool {
    use super::steam_ui::qam::activity::{self, FriendRowItem, FriendsModel};
    let state = &f.app.state;
    let prefs = &f.app.prefs;
    let model = FriendsModel {
        owner_epoch: (state.steam_id, state.launch_epoch),
        compact: prefs.qam_friends_compact,
        friends: cache.sync(state).iter().filter_map(|&steam_id| {
            let row = qam_friend_row(state, steam_id)?;
            Some(FriendRowItem {
                steam_id,
                display_name: super::steam_skin_views::friend_display_name(
                    row.persona, true, prefs.friends_nickname_parens,
                ),
                status_text: row.presence.text(state, row.persona),
                status_color: row.presence.color(rows.theme),
                unread: row.unread,
            })
        }).collect(),
    };
    let theme = rows.theme;
    let (y, intent) = activity::draw_friends(
        rows.ui, rows.focus, rows.clip, rows.span, rows.y, rows.s, rows.active, rows.place,
        &model, gap12,
        |ui, id, rect| {
            if let Some(row) = qam_friend_row(state, id) {
                let radius = egui::CornerRadius::same(1);
                let uri = model::art::avatar(row.persona.avatar_hash.as_deref());
                if !w::paint_cover(ui, rect, &uri, radius) {
                    w::skeleton(ui, theme, rect, radius);
                }
            }
        },
    );
    rows.y = y;
    match intent.and_then(|intent| qam_friend_destination(model.owner_epoch, &f.app.state, intent)) {
        Some(QamFriendDestination::FriendsPage) => {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            bp.switch_tab(Tab::Friends, f.now, true);
            true
        }
        Some(QamFriendDestination::FriendChat(id)) => {
            play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
            bp.open(Page::Chat(ChatTarget::Friend(id)), f.now);
            true
        }
        None => false,
    }
}

#[cfg(test)]
#[test]
fn m4_friends_host_routes_current_fixture_and_rejects_stale_friend_or_account() {
    use super::steam_ui::qam::activity::ActivityAction;
    let mut state = client::State::default();
    let account = 76561197965000010;
    let friend_id = 76561197965000020;
    let removed_id = 76561197965000030;
    state.steam_id = account;
    state.phase = client::state::Phase::LoggedIn;
    state.launch_epoch = 9;
    let owner_epoch = (account, state.launch_epoch);
    state.friends.insert(friend_id, model::Relationship::Friend);
    state.personas.insert(friend_id, model::Persona { steam_id: friend_id, state: PersonaState::Online, ..Default::default() });
    state.personas.insert(removed_id, model::Persona { steam_id: removed_id, state: PersonaState::Online, ..Default::default() });
    state.unread.insert(friend_id, 3);
    assert_eq!(qam_friend_destination(owner_epoch, &state, ActivityAction::OpenFriendsPage), Some(QamFriendDestination::FriendsPage));
    assert_eq!(qam_friend_destination(owner_epoch, &state, ActivityAction::OpenChat(friend_id)), Some(QamFriendDestination::FriendChat(friend_id)));
    assert_eq!(qam_friend_destination(owner_epoch, &state, ActivityAction::OpenChat(removed_id)), None);
    assert_eq!(qam_friend_destination((account+1, 9), &state, ActivityAction::OpenChat(friend_id)), None);
    state.launch_epoch += 1;
    assert_eq!(qam_friend_destination(owner_epoch, &state, ActivityAction::OpenChat(friend_id)), None);
    state.launch_epoch -= 1;
    state.personas.get_mut(&friend_id).unwrap().state = PersonaState::Offline;
    assert_eq!(qam_friend_destination(owner_epoch, &state, ActivityAction::OpenChat(friend_id)),
        Some(QamFriendDestination::FriendChat(friend_id)));
    state.friends.remove(&friend_id);
    assert_eq!(qam_friend_destination(owner_epoch, &state, ActivityAction::OpenChat(friend_id)), None);
    assert_eq!(state.unread.get(&friend_id), Some(&3), "mapping an intent never alters unread state");
}

fn friend_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &Frame<'_>,
    cache: &mut FriendRowsCache,
    gap12: Option<Gap12>,
) -> bool {
    if is_steam_skin(rows.ui.ctx()) {
        return steam_friend_rows(rows, bp, f, cache, gap12);
    }
    let scope = (f.app.state.steam_id, f.app.state.launch_epoch);
    if rows.active && rows.ui.is_visible() && rows.ui.is_enabled()
        && cache.legacy_owner_epoch.replace(scope).is_some_and(|old| old != scope)
    {
        rows.focus.take_press();
        rows.focus.retire_drawer_pointer_for_repaint();
        if rows.focus.current.is_some_and(|current| cache.ids.iter().any(|&id| current == Id::unique(("bp-qa-friend", id)))) {
            rows.focus.redirect_direction(qa_id("friends-page"));
        }
    }
    if qa_button(rows, qa_id("friends-page"), icons::USERS, t!("Friends"), icons::CARET_RIGHT, false) {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        bp.switch_tab(Tab::Friends, f.now, true);
        return true;
    }
    rows.separator();
    let state = &f.app.state;
    let ids = cache.sync(state);
    if ids.is_empty() {
        rows.note(if state.online() && state.phase == client::state::Phase::LoggedIn {
            t!("No friends online")
        } else {
            t!("Unavailable")
        });
    }
    let mut selected = None;
    let s = rows.s;
    let palette = SteamSkinPalette::steam_deck_dark();
    for &id in ids {
        let Some(row) = qam_friend_row(state, id) else { continue };
        let friend = row.persona;
        let rect = rows.next_rect(74.0);
        let (hit, steam_skin) = qa_tile(rows, Id::unique(("bp-qa-friend", id)), rect);
        let color = row.presence.color(rows.theme);
        if rect.intersects(rows.clip) {
            let av = Rect::from_center_size(rect.left_center() + vec2(38.0 * s, 0.0), vec2(46.0 * s, 46.0 * s));
            avatar(rows.ui, rows.theme, av, friend.avatar_hash.as_deref(), color, s);
            let unread = row.unread;
            let p = rows.ui.painter();
            let right = rect.right() - 16.0 * s;
            let right = if unread > 0 {
                count_badge(p, rows.theme, pos2(right, rect.center().y), Align2::RIGHT_CENTER, unread, s).left() - 10.0 * s
            } else {
                right
            };
            let x = av.right() + 16.0 * s;
            let name_fg = if steam_skin && hit.focused { palette.focus_text } else { rows.theme.text };
            let status_fg = if steam_skin && hit.focused { palette.focus_subtext } else { color };
            paint::line(
                p,
                pos2(x, rect.top() + 13.0 * s),
                Align2::LEFT_TOP,
                &friend.display_name(),
                w::font_semibold(20.0 * s),
                name_fg,
                right - x,
            );
            paint::line(
                p,
                pos2(x, rect.bottom() - 12.0 * s),
                Align2::LEFT_BOTTOM,
                &row.presence.text(state, friend),
                w::font_medium(16.5 * s),
                status_fg,
                right - x,
            );
        }
        if hit.activated {
            selected = Some(id);
        }
    }
    if let Some(id) = selected.filter(|&id| qam_friend_row(state, id).is_some()) {
        play_sound(rows.ui.ctx(), bp, f, Cue::Confirm);
        bp.open(Page::Chat(ChatTarget::Friend(id)), f.now);
        return true;
    }
    false
}

/// The calibrated Help root owns exactly the three stock entry points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelpEntry {
    Support,
    Report,
    Guide,
}

impl HelpEntry {
    const ALL: [Self; 3] = [Self::Support, Self::Report, Self::Guide];

    fn id(self) -> Id {
        qa_id(match self {
            Self::Support => "gap12-support",
            Self::Report => "gap12-report",
            Self::Guide => "gap12-replay",
        })
    }

    fn label(self) -> String {
        // Installed/local Steam token first, then the application's literal
        // locale key. Preserve the pre-catalog Chinese fallback.
        let (token, fallback) = match self {
            Self::Support => ("#QuickAccess_Tab_Help_HelpSite",
                qam_help_fallback(t!("Visit Help Site"), "Visit Help Site", "访问客服站点")),
            Self::Report => ("#QuickAccess_Tab_Help_ReportABug",
                qam_help_fallback(t!("Report a Bug"), "Report a Bug", "报告错误")),
            Self::Guide => ("#QuickAccess_Tab_Help_ReplayTour",
                qam_help_fallback(t!("Replay Guided Tour"), "Replay Guided Tour", "重放导览")),
        };
        i18n::steam_loc_or(token, fallback)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelpSupport {
    SignIn,
    Offline,
    Local(model::SteamId),
}

impl HelpSupport {
    fn from_session(owner: Option<model::SteamId>, online: bool) -> Self {
        match (owner, online) {
            (None, _) => Self::SignIn,
            (Some(_), false) => Self::Offline,
            (Some(owner), true) => Self::Local(owner),
        }
    }
}

#[derive(Default)]
enum HelpVisit {
    #[default]
    Root,
    Support { needs_sign_in: bool },
    Report { draft: String, preview: bool },
    Guide { shortcuts: bool },
}

impl HelpVisit {
    fn origin(&self) -> Option<HelpEntry> {
        match self {
            Self::Root => None,
            Self::Support { .. } => Some(HelpEntry::Support),
            Self::Report { .. } => Some(HelpEntry::Report),
            Self::Guide { .. } => Some(HelpEntry::Guide),
        }
    }

    fn default_focus(&self) -> Option<Id> {
        match self {
            Self::Root => None,
            Self::Support { .. } | Self::Guide { shortcuts: true } => Some(qa_id("help-detail-back")),
            Self::Report { preview: true, .. } => Some(qa_id("help-draft-button")),
            Self::Report { preview: false, .. } => Some(qa_id("help-draft-field")),
            Self::Guide { shortcuts: false } => Some(qa_id("help-guide-next")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelpNav {
    Enter(HelpEntry),
    TogglePreview,
    ShowShortcuts,
    Back,
    ReportFocus { id: Id, back: bool },
}

fn enter_help_view(state: &mut SectionState, id: Id) {
    state.focus = Focus::default();
    state.focus.current = Some(id);
    state.scroll = Scroller::default();
    state.steam_manual_row = None;
}

fn apply_help_nav(visit: &mut HelpVisit, state: &mut SectionState, nav: HelpNav, support: HelpSupport) {
    match nav {
        HelpNav::Enter(entry) if matches!(visit, HelpVisit::Root) => {
            *visit = match entry {
                HelpEntry::Support => match support {
                    HelpSupport::SignIn => HelpVisit::Support { needs_sign_in: true },
                    HelpSupport::Offline => HelpVisit::Support { needs_sign_in: false },
                    HelpSupport::Local(_) => return, // The existing Page::Support owns this route.
                },
                HelpEntry::Report => HelpVisit::Report { draft: String::new(), preview: false },
                HelpEntry::Guide => HelpVisit::Guide { shortcuts: false },
            };
        }
        HelpNav::TogglePreview => {
            if let HelpVisit::Report { preview, .. } = visit { *preview = !*preview; }
        }
        HelpNav::ShowShortcuts => {
            if let HelpVisit::Guide { shortcuts } = visit { *shortcuts = true; }
        }
        HelpNav::Back => {
            if let Some(entry) = visit.origin() {
                *visit = HelpVisit::Root;
                enter_help_view(state, entry.id());
            }
            return;
        }
        HelpNav::ReportFocus { id, .. } => {
            if matches!(visit, HelpVisit::Report { .. }) {
                // Apply after focus.end, once the old stage no longer owns
                // the focus choice. Keep the measured scroll continuation.
                state.focus.current = Some(id);
                state.focus.by_pointer = false;
                state.steam_manual_row = None;
            }
            return;
        }
        HelpNav::Enter(_) => return,
    }
    if let Some(id) = visit.default_focus() { enter_help_view(state, id); }
}

fn help_button(rows: &mut DrawerRows<'_>, style: Option<Gap12>, id: Id, label: &str) -> bool {
    let activated = if let Some(style) = style {
        style.action(rows, id, label)
    } else {
        qa_button(rows, id, icons::INFO, label, "", false)
    };
    rows.active && activated
}

fn help_root_rows(rows: &mut DrawerRows<'_>, style: Option<Gap12>) -> Option<HelpNav> {
    let mut next = None;
    for entry in HelpEntry::ALL {
        let label = entry.label();
        let activated = if let Some(style) = style {
            help_action(rows, entry.id(), &label, true, Some(style)).0
        } else {
            help_button(rows, None, entry.id(), &label)
        };
        if activated && next.is_none() {
            next = Some(HelpNav::Enter(entry));
        }
    }
    next
}

fn help_draft_field(rows: &mut DrawerRows<'_>, draft: &mut String, preview: bool) {
    let text_id = qa_id("help-draft-edit");
    if preview {
        // No editable hit target and no external destination. The full draft
        // can be read by scrolling the normal panel, even at large UI scales.
        let p = rows.ui.painter().clone();
        let pad = 10.0 * rows.s;
        let text = if draft.trim().is_empty() { t!("Description") } else { draft.as_str() };
        let galley = qam_full_text_layout(&p, text, w::font(18.0 * rows.s), rows.theme.text,
            rows.span.span() - 2.0 * pad);
        let height = (galley.size().y + 2.0 * pad).max(52.0 * rows.s) / rows.s;
        let rect = rows.next_rect(height);
        let p = p.with_clip_rect(rows.clip.intersect(rect));
        p.rect_filled(rect, paint::radius(4.0 * rows.s), rows.theme.surface);
        p.galley(rect.min + vec2(pad, pad) - galley.rect.min.to_vec2(), galley, rows.theme.text);
        rows.ui.ctx().memory_mut(|m| m.surrender_focus(text_id));
        return;
    }
    let rect = rows.next_rect(116.0);
    let field_id = qa_id("help-draft-field");
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, field_id, rect, clip, rows.place);
    let mut child = egui::Ui::new(
        rows.ui.ctx().clone(), text_id.with("editor"),
        egui::UiBuilder::new().max_rect(rect).layer_id(rows.ui.layer_id()),
    );
    child.set_clip_rect(rows.clip.intersect(rect));
    if !rows.active { child.disable(); }
    if !rows.active || !hit.focused {
        child.ctx().memory_mut(|m| m.surrender_focus(text_id));
    }
    let response = child.add_sized(
        rect.size(),
        egui::TextEdit::multiline(draft)
            .id(text_id)
            .font(w::font(18.0 * rows.s))
            .hint_text(t!("Description"))
            .char_limit(1024),
    );
    if rows.active && response.clicked() {
        rows.focus.current = Some(field_id);
        rows.focus.by_pointer = false;
    }
    if rows.active && hit.activated { response.request_focus(); }
    if rows.focus.current == Some(field_id) {
        rows.focus.ring_around_clipped(rect, 4.0 * rows.s, rows.clip);
    }
}

fn help_guide_intro(rows: &mut DrawerRows<'_>) {
    let caption = match i18n::language() {
        i18n::Lang::SimplifiedChinese => "快速访问菜单可让你在不退出游戏的情况下查看通知及调整设置。",
        i18n::Lang::French => "Consultez les notifications et modifiez les réglages sans quitter le jeu.",
        i18n::Lang::Spanish => "Consulta las notificaciones y ajusta la configuración sin salir del juego.",
        i18n::Lang::Russian => "Проверяйте уведомления и меняйте настройки, не выходя из игры.",
        i18n::Lang::English => "Check notifications and change settings without leaving your game.",
    };
    help_paragraph(rows, caption);
}

fn help_caption(rows: &mut DrawerRows<'_>, caption: &str) {
    let s = rows.s;
    let pad = (4.0*s).min(rows.span.span()*0.1);
    let galley = qam_full_text_layout(rows.ui.painter(), caption, w::font_semibold(15.5*s),
        rows.theme.text_faint, rows.span.span()-2.0*pad);
    // Preserve ordinary one-line spacing; let a long locale label obtain its
    // actual height rather than DrawerRows' single-line ellipsis.
    let h = (26.0*s).max(galley.size().y);
    rows.y += 6.0*s;
    let rect = Rect::from_min_size(pos2(rows.span.min+pad, rows.y),
        vec2(rows.span.span()-2.0*pad, h));
    let painter = rows.ui.painter().with_clip_rect(rows.clip.intersect(rows.ui.clip_rect()).intersect(rect));
    paint::line_galley(&painter, rect.left_center(), Align2::LEFT_CENTER,
        caption, galley, rows.theme.text_faint);
    rows.y = rect.bottom()+6.0*s;
}

fn help_paragraph(rows: &mut DrawerRows<'_>, caption: &str) {
    let p = rows.ui.painter().clone();
    let pad = (4.0*rows.s).min(rows.span.span()*0.1);
    let galley = qam_full_text_layout(&p, caption, w::font(18.0*rows.s), rows.theme.text,
        rows.span.span()-2.0*pad);
    let rect = rows.next_rect(galley.size().y / rows.s);
    p.with_clip_rect(rows.clip.intersect(rows.ui.clip_rect()).intersect(rect))
        .galley(rect.min + vec2(pad, 0.0) - galley.rect.min.to_vec2(), galley, rows.theme.text);
}

fn draw_help_visit(
    rows: &mut DrawerRows<'_>, style: Option<Gap12>, visit: &mut HelpVisit,
    bp: &BigPicture, f: &Frame<'_>, pad_mode: bool,
) -> Option<HelpNav> {
    let Some(origin) = visit.origin() else { return help_root_rows(rows, style); };
    help_caption(rows, &origin.label());
    let mut next = None;
    match visit {
        HelpVisit::Root => unreachable!(),
        HelpVisit::Support { needs_sign_in } => {
            help_caption(rows, if *needs_sign_in { t!("Sign in") } else { t!("You're offline") });
        }
        HelpVisit::Report { draft, preview } => {
            help_caption(rows, &format!("{} · {}", t!("Draft"), t!("Not sent")));
            help_paragraph(rows, match i18n::language() {
                i18n::Lang::SimplifiedChinese => "仅在此窗口保留，离开时丢弃，不会发送。",
                i18n::Lang::French => "Ce brouillon ne sera pas envoyé et disparaîtra en quittant cet écran.",
                i18n::Lang::Spanish => "Este borrador no se enviará y se descartará al salir de esta pantalla.",
                i18n::Lang::Russian => "Черновик не отправляется и удаляется при выходе с этого экрана.",
                i18n::Lang::English => "This draft is not sent and is discarded when you leave this screen.",
            });
            help_draft_field(rows, draft, *preview);
            let label = if *preview { t!("Draft") } else { t!("Preview") };
            if help_button(rows, style, qa_id("help-draft-button"), label) {
                next = Some(HelpNav::TogglePreview);
            }
        }
        HelpVisit::Guide { shortcuts: false } => {
            help_caption(rows, &format!("1. {}", t!("Quick Access")));
            help_guide_intro(rows);
            if help_button(rows, style, qa_id("help-guide-next"), t!("STEAM Shortcuts")) {
                next = Some(HelpNav::ShowShortcuts);
            }
        }
        HelpVisit::Guide { shortcuts: true } => {
            // Keep Back before the scrollable list so it remains the landing
            // target; the guide reuses the production route-aware chords.
            let back = help_button(rows, style, qa_id("help-detail-back"), t!("Back"));
            steam_help_rows(rows, bp, f, pad_mode);
            return back.then_some(HelpNav::Back);
        }
    }
    let back = help_button(rows, style, qa_id("help-detail-back"), t!("Back"));
    if back { Some(HelpNav::Back) } else { next }
}


#[test]
fn w07_qam_help_three_real_rows_accept_pad_and_tap_at_accessible_scales() {
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    for (percentage, dpr, raw_scale) in [(100, 1.42, 1.42), (125, 1.0, 1.495), (150, 1.0, 1.495)] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let (layout, s) = rail::compute_calibrated_qam_layout(full, raw_scale, dpr, percentage, false, 1.0, false);
        let style = Gap12::for_surface(full, full, dpr, s, true).unwrap();
        let clip = layout.viewport.intersect(layout.visible_panel());
        let span = qam::panel_paint::qam_content_span(layout.content_pane, s);
        let y = clip.top() + style.px(19.0);
        let row_height = style.px(60.0).max(paint::MIN_HIT_TARGET_PX);
        let row_step = row_height + style.px(30.0);
        let theme = Theme::daylight();
        let mut focus = Focus::default();
        let mut paint_frame = |preferred: Option<Id>, pressed: bool, active: bool, events: Vec<egui::Event>| {
            if preferred.is_some() { focus.current = preferred; }
            let mut nav = None;
            let mut out = ctx.run_ui(egui::RawInput { events, focused: true, screen_rect: Some(full), ..Default::default() }, |ui| {
                let body = clipped_child(ui, clip, clip);
                focus.begin(&body, None, pressed);
                let mut rows = DrawerRows {
                    ui: &body, theme: &theme, focus: &mut focus, clip, span, y, s, active,
                    place: Place::Page, open_style: true,
                };
                nav = help_root_rows(&mut rows, Some(style));
                for entry in HelpEntry::ALL { assert!(rows.focus.exists(entry.id())); }
                assert!(!rows.focus.exists(qa_id("help-chord-0")));
                assert!((rows.y - y - row_step * HelpEntry::ALL.len() as f32).abs() < 0.01);
            });
            out.textures_delta.clear();
            nav
        };
        assert_eq!(paint_frame(None, false, true, vec![]), None);
        for (i, entry) in HelpEntry::ALL.into_iter().enumerate() {
            let entered = Some(HelpNav::Enter(entry));
            assert_eq!(paint_frame(Some(entry.id()), true, true, vec![]), entered);
            assert_eq!(paint_frame(Some(entry.id()), true, false, vec![]), None);
            let pos = pos2((span.min + span.max) * 0.5, y + row_step * i as f32 + row_height * 0.5);
            assert!(clip.contains(pos));
            let pointer = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(paint_frame(None, false, true, vec![]), None);
            assert_eq!(paint_frame(None, false, true, vec![egui::Event::PointerMoved(pos), pointer(true)]), None);
            assert_eq!(paint_frame(None, false, true, vec![pointer(false)]), entered);
        }
    }
}

#[test]
fn w07_qam_help_offline_back_restores_exact_origin_and_blocks_same_frame_confirm() {
    let mut drawer = QuickAccess::new(0.0, Section::System);
    drawer.steam_mode = true;
    drawer.help_active = true;
    let signed_out = HelpSupport::from_session(None, false);
    let offline = HelpSupport::from_session(Some(7), false);
    assert_eq!(signed_out, HelpSupport::SignIn);
    assert_eq!(offline, HelpSupport::Offline);
    assert_eq!(HelpSupport::from_session(Some(7), true), HelpSupport::Local(7));
    assert_eq!(HelpSupport::from_session(None, true), HelpSupport::SignIn);

    for (entry, support) in [
        (HelpEntry::Support, signed_out), (HelpEntry::Support, offline),
        (HelpEntry::Report, signed_out), (HelpEntry::Guide, signed_out),
    ] {
        apply_help_nav(&mut drawer.help_visit, &mut drawer.help_state, HelpNav::Enter(entry), support);
        assert_eq!(drawer.help_visit.origin(), Some(entry));
        match &mut drawer.help_visit {
            HelpVisit::Support { needs_sign_in } => assert_eq!(*needs_sign_in, support == signed_out),
            HelpVisit::Report { draft, .. } => draft.push_str("local fixture only"),
            HelpVisit::Guide { shortcuts } => {
                assert!(!*shortcuts);
                apply_help_nav(&mut drawer.help_visit, &mut drawer.help_state, HelpNav::ShowShortcuts, support);
                assert!(matches!(drawer.help_visit, HelpVisit::Guide { shortcuts: true }));
            }
            HelpVisit::Root => panic!("entry must render a real subview"),
        }
        drawer.input(&[(Press::B, false)], 0.1);
        drawer.input(&[(Press::A, false)], 0.1);
        assert!(drawer.pending.help_back && !drawer.pending.press);
        assert!(drawer.closing.is_none());
        drawer.pending = PendingInput::default();
        apply_help_nav(&mut drawer.help_visit, &mut drawer.help_state, HelpNav::Back, support);
        assert!(matches!(drawer.help_visit, HelpVisit::Root));
        assert_eq!(drawer.help_state.focus.current, Some(entry.id()));
    }

    apply_help_nav(&mut drawer.help_visit, &mut drawer.help_state, HelpNav::Enter(HelpEntry::Report), offline);
    assert!(matches!(&drawer.help_visit, HelpVisit::Report { draft, preview: false } if draft.is_empty()));
    drawer.input(&[(Press::QuickAccess, false)], 0.2);
    assert!(matches!(drawer.help_visit, HelpVisit::Root));
    assert!(drawer.closing.is_some());
}

#[test]
fn w07_qam_help_report_is_editable_and_preview_cannot_change_draft() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
    let theme = Theme::daylight();
    let mut visit = HelpVisit::Root;
    let mut state = SectionState::default();
    let close = HelpSupport::SignIn;
    let frame = |state: &mut SectionState, visit: &mut HelpVisit, pressed, events| {
        let mut out = ctx.run_ui(egui::RawInput { events, focused: true, screen_rect: Some(bounds), ..Default::default() }, |ui| {
            let child = clipped_child(ui, bounds, bounds);
            state.focus.begin(&child, None, pressed);
            let mut rows = DrawerRows {
                ui: &child, theme: &theme, focus: &mut state.focus, clip: bounds,
                span: Rangef::new(40.0, 480.0), y: 30.0, s: 1.0, active: true, place: Place::Page, open_style: true,
            };
            let HelpVisit::Report { draft, preview } = visit else { panic!("missing report"); };
            help_draft_field(&mut rows, draft, *preview);
        });
        out.textures_delta.clear();
    };
    apply_help_nav(&mut visit, &mut state, HelpNav::Enter(HelpEntry::Report), close);
    frame(&mut state, &mut visit, false, vec![]);
    frame(&mut state, &mut visit, true, vec![]);
    frame(&mut state, &mut visit, false, vec![egui::Event::Text("ui fixture".to_owned())]);
    assert!(matches!(&visit, HelpVisit::Report { draft, preview: false } if draft == "ui fixture"));
    apply_help_nav(&mut visit, &mut state, HelpNav::TogglePreview, close);
    frame(&mut state, &mut visit, false, vec![egui::Event::Text("not inserted".to_owned())]);
    assert!(matches!(&visit, HelpVisit::Report { draft, preview: true } if draft == "ui fixture"));
    assert!(!ctx.memory(|m| m.has_focus(qa_id("help-draft-edit"))));
    apply_help_nav(&mut visit, &mut state, HelpNav::TogglePreview, close);
    assert!(matches!(&visit, HelpVisit::Report { draft, preview: false } if draft == "ui fixture"));
}

/// Read-only data for the same launcher and dedicated game shortcut routes.
/// A chord being recognized doesn't imply that the current surface handles it.
#[derive(Clone, Copy, Default)]
struct HelpRoute {
    launcher: bool,
    running_game: bool,
    page_keyboard: bool,
    game_keyboard: bool,
    screenshot_route: bool,
    clip_exporter: bool,
    brightness_control: bool,
}

impl HelpRoute {
    fn model(self, family: paint::GlyphFamily, swap_ab: bool, physical_south: bool)
        -> super::steam_ui::qam::help::HelpModel
    {
        super::steam_ui::qam::help::HelpModel {
            family,
            swap_ab,
            physical_south_quick_access: physical_south,
            keyboard: if self.launcher { self.page_keyboard } else { self.game_keyboard },
            screenshot: self.screenshot_route,
            save_clip: self.clip_exporter,
            brightness: self.launcher && self.brightness_control,
            magnifier: self.launcher,
            open_game_menu: self.launcher && self.running_game,
        }
    }
}

fn help_action(rows: &mut DrawerRows<'_>, id: Id, label: &str, enabled: bool, gap12: Option<Gap12>) -> (bool, bool) {
    let (min_height, gap, font, pad_x, pad_y) = if let Some(style) = gap12 {
        (
            style.px(60.0).max(paint::MIN_HIT_TARGET_PX),
            style.px(30.0),
            style.px(24.0),
            style.px(10.0),
            style.px(7.0),
        )
    } else {
        (
            paint::row_height(40.0, rows.s),
            20.0 * rows.s,
            16.0 * rows.s,
            10.0 * rows.s,
            5.0 * rows.s,
        )
    };
    let style = qam::help::ActionStyle {
        min_height,
        gap,
        font,
        pad_x,
        pad_y,
        radius: 2.0 * rows.s,
        emphasize_focus: false,
    };
    qam::help::draw_action(rows, id, label, enabled, style)
}

fn report_text(rows: &mut DrawerRows<'_>, text: &str) {
    let text = if text.is_empty() { t!("No report text yet") } else { text };
    // The review contains the entire bounded draft, not an ellipsized preview.
    let painter = rows.ui.painter().with_clip_rect(rows.clip.intersect(rows.ui.clip_rect()));
    let galley = qam_full_text_layout(&painter, text, w::font(17.5*rows.s), rows.theme.text, rows.span.span());
    let rect = paint::line_galley(&painter, pos2(rows.span.min, rows.y), Align2::LEFT_TOP,
        text, galley, rows.theme.text);
    rows.y = rect.bottom() + 20.0*rows.s;
}

fn scoped_help_report_focus(report: &help_report::Flow) -> Id {
    use help_report::Stage;
    qa_id(match report.stage {
        Stage::Home => "help-report-copy",
        Stage::Editing => "help-report-edit",
        Stage::Review => "help-report-confirm",
        Stage::Confirm => "help-report-copy-confirm",
    })
}

fn draw_scoped_help_report(
    rows: &mut DrawerRows<'_>,
    style: Option<Gap12>,
    report: &mut help_report::Flow,
    logged_in: bool,
    foreground: bool,
    pending_back: bool,
) -> Option<HelpNav> {
    use help_report::Stage;
    let before = rows.active;
    rows.active &= foreground
        && !pending_back
        && !report.owns_input()
        && !rows.ui.ctx().will_discard();
    let frame = rows.ui.ctx().cumulative_frame_nr();
    let neutral = rows.ui.input(|i| {
        !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released()
    });
    let action = |rows: &mut DrawerRows<'_>, key: &str, label: &str, enabled: bool| {
        let (activated, full) = help_action(rows, qa_id(key), label, enabled, style);
        (rows.active && enabled && activated, full)
    };
    help_caption(rows, &HelpEntry::Report.label());
    let stage = report.stage;
    let mut copy = None;
    let draw_link = |rows: &mut DrawerRows<'_>, report: &mut help_report::Flow, key: &str| {
        draw_qam_recording_note(rows, t!("Report a Bug opens Steam's public Big Picture discussions."));
        draw_qam_recording_note(rows, t!("Native discussion browsing is unavailable in Aurora."));
        // The complete immutable destination is part of the same measured
        // action; a narrow/zoomed viewport must reveal this row before copy.
        let label = format!("{}\n{}", t!("Copy link"), help_discussions::URL);
        let (activated, full) = action(rows, key, &label, report.copy_available());
        let current_pass = rows.ui.ctx().current_pass_index() == 0;
        let copy = if current_pass {
            report.present_copy(frame, rows.active && full, rows.active && activated, neutral)
        } else { None };
        if report.copy_requested() {
            // egui queues CopyText for the platform; it has no clipboard
            // readback here. Do not claim that a URL was opened or sent.
            draw_qam_recording_note(rows, t!("Link copy requested. Paste it into your browser."));
        }
        copy
    };

    match stage {
        Stage::Home => {
            copy = draw_link(rows, report, "help-report-copy");
            if report.scope().is_some() {
                draw_qam_recording_note(rows, t!("Your optional draft stays local and is not submitted."));
                if action(rows, "help-report-open", t!("Edit local draft"), true).0 {
                    report.open();
                }
            } else if !logged_in {
                draw_qam_recording_note(rows, t!("Sign in to edit a local draft."));
            }
        }
        _ if report.scope().is_none() => {
            draw_qam_recording_note(rows, if logged_in { t!("Report unavailable") } else { t!("Sign in") });
        }
        Stage::Editing => {
            draw_qam_recording_note(rows, t!("Describe the issue. Do not include passwords or personal information."));
            draw_qam_recording_note(rows, t!("Your optional draft stays local and is not submitted."));
            report_text(rows, report.draft());
            if action(rows, "help-report-edit", t!("Edit report"), true).0 {
                report.edit(frame);
            }
            let can_review = !report.owns_input() && !report.draft().trim().is_empty();
            if action(rows, "help-report-review", t!("Review report"), can_review).0 {
                report.review();
            }
        }
        Stage::Review => {
            draw_qam_recording_note(rows, t!("Review your local draft. Aurora will not send it."));
            report_text(rows, report.draft());
            let (activated, full) = action(rows, "help-report-confirm", t!("Continue to discussion link"), true);
            let active = rows.active;
            report.presented(frame, active && full, active && activated, neutral);
            if active && activated { report.confirm(frame); }
            if action(rows, "help-report-revise", t!("Edit report"), true).0 {
                report.edit_from_review();
            }
        }
        Stage::Confirm => {
            draw_qam_recording_note(rows, t!("Your optional draft stays local and is not submitted."));
            copy = draw_link(rows, report, "help-report-copy-confirm");
            if action(rows, "help-report-revise", t!("Edit report"), true).0 {
                report.edit_from_review();
            }
        }
    }
    let clicked_back = action(rows, "help-detail-back", t!("Back"), !report.owns_input()).0;
    rows.active = before;
    if pending_back || clicked_back {
        // B wins over a simultaneous copy/edit action; no CopyText output.
        if !report.back() { return Some(HelpNav::Back); }
        let id = if stage == Stage::Editing && report.stage == Stage::Home {
            qa_id("help-report-open")
        } else if stage == Stage::Review
            && report.stage == Stage::Editing
            && report.scope().is_some()
            && !report.owns_input()
            && !report.draft().trim().is_empty()
        {
            qa_id("help-report-review")
        } else {
            scoped_help_report_focus(report)
        };
        return Some(HelpNav::ReportFocus { id, back: true });
    }
    // Copy is intentionally deferred until all competing Back/route actions
    // have been checked. Only the fixed public URL may ever be emitted.
    if report.stage == stage && let Some(url) = copy {
        rows.ui.ctx().copy_text(url.to_owned());
        report.record_queued_copy(frame);
        rows.ui.ctx().request_repaint();
    }
    (report.stage != stage).then(|| HelpNav::ReportFocus {
        id: scoped_help_report_focus(report),
        back: false,
    })
}

#[test]
fn w37_qam_feedback_back_restores_the_control_that_opened_each_stage() {
    use help_report::Stage;

    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 620.0));
    let theme = Theme::daylight();
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let mut state = SectionState::default();
    let mut visit = HelpVisit::Report { draft: String::new(), preview: false };
    let mut report = help_report::Flow::default();
    let draft = "Private synthetic fixture, never submitted";
    report.observe(
        Some(help_report::Scope { account: 7, login: 2, drawer: 3, visit: 4 }),
        true,
    );
    assert!(report.open());
    report.restore_draft(draft.to_owned());
    assert!(report.review());
    let paint_report = |state: &mut SectionState, report: &mut help_report::Flow,
                        clip: Rect, id: Id, press: bool, pending_back: bool| {
        state.focus.current = Some(id);
        let mut returned = None;
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(clip), focused: true, ..Default::default() },
            |ui| {
                let child = clipped_child(ui, clip, clip);
                state.focus.begin(&child, None, press);
                let mut rows = DrawerRows {
                    ui: &child, theme: &theme, focus: &mut state.focus, clip,
                    span: Rangef::new(40.0, 315.0), y: 30.0, s: 1.495 * 1.5,
                    active: true, place: Place::Page, open_style: true,
                };
                returned = draw_scoped_help_report(&mut rows, None, report, true, true, pending_back);
                if !pending_back {
                    let (action, place) = rows.focus.focused().expect("the live Review action");
                    assert_eq!(place, Place::Page);
                    assert!(action.is_positive() && clip.contains_rect(action));
                }
                state.focus.end(&[id], id);
            },
        );
        output.textures_delta.clear();
        returned
    };

    // Give the measured Review row room to be fully visible at this scale.
    // Its first A is not authority; paint a neutral frame, then a fresh A on
    // that same action. The real painter records the confirmation witness.
    let visible = Rect::from_min_size(screen.min, vec2(screen.width(), 1080.0));
    let confirm = qa_id("help-report-confirm");
    assert_eq!(paint_report(&mut state, &mut report, visible, confirm, true, false), None);
    assert_eq!(report.stage, Stage::Review);
    assert_eq!(paint_report(&mut state, &mut report, visible, confirm, false, false), None);
    assert_eq!(
        paint_report(&mut state, &mut report, visible, confirm, true, false),
        Some(HelpNav::ReportFocus { id: qa_id("help-report-copy-confirm"), back: false }),
    );
    assert_eq!(report.stage, Stage::Confirm);
    assert!(!report.copy_requested());

    for (old, next, expected, target) in [
        (Stage::Confirm, Stage::Review, "help-report-copy-confirm", "help-report-confirm"),
        (Stage::Review, Stage::Editing, "help-report-confirm", "help-report-review"),
        (Stage::Editing, Stage::Home, "help-report-edit", "help-report-open"),
    ] {
        assert_eq!(report.stage, old);
        // Keep the original narrow viewport and simultaneous A + Cancel.
        let returned = paint_report(&mut state, &mut report, screen, qa_id(expected), true, true);
        assert_eq!(report.stage, next);
        assert_eq!(report.draft(), draft);
        assert!(!report.copy_requested());
        let nav = returned.expect("real report view returned a Back intent");
        assert_eq!(
            nav,
            HelpNav::ReportFocus { id: qa_id(target), back: true }
        );
        apply_help_nav(&mut visit, &mut state, nav, HelpSupport::Offline);
        assert_eq!(state.focus.current, Some(qa_id(target)));
    }
    assert!(matches!(visit, HelpVisit::Report { .. }));
    // A second Back from the actual public-link entry returns to the original
    // Help row, preserving the local draft.
    let returned = paint_report(&mut state, &mut report, screen, qa_id("help-report-open"), true, true);
    assert_eq!(returned, Some(HelpNav::Back));
    apply_help_nav(&mut visit, &mut state, HelpNav::Back, HelpSupport::Offline);
    assert_eq!(state.focus.current, Some(HelpEntry::Report.id()));
    assert!(matches!(visit, HelpVisit::Root));
    assert_eq!(report.draft(), draft);
}

#[test]
fn w52_qam_report_public_link_actual_copy_command_and_cancel_scope() {
    let screen = Rect::from_min_size(pos2(0.0,0.0), vec2(900.0,1080.0));
    let theme = Theme::daylight();
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let mut state = SectionState::default();
    let mut report = help_report::Flow::default();
    let scope = help_discussions::Visit {
        owner: None, transport:0, drawer:1, visit:2, page:3, viewport:egui::ViewportId::ROOT, online:false,
    };
    report.observe(None,true);
    report.observe_discussions(Some(scope));
    let id=qa_id("help-report-copy");
    let paint = |state:&mut SectionState, report:&mut help_report::Flow, press:bool, back:bool| {
        state.focus.current=Some(id);
        let mut nav=None;
        let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen), focused:true, ..Default::default() },|ui|{
            let child=clipped_child(ui,screen,screen);
            state.focus.begin(&child,None,press);
            let mut rows=DrawerRows {
                ui:&child, theme:&theme, focus:&mut state.focus, clip:screen,
                span:Rangef::new(40.0,420.0), y:30.0, s:1.495*1.5,
                active:true, place:Place::Page, open_style:true,
            };
            nav=draw_scoped_help_report(&mut rows,None,report,false,true,back);
            if !back {
                let (rect,place)=rows.focus.focused().expect("visible fixed link action");
                assert_eq!(place,Place::Page);
                assert!(screen.contains_rect(rect));
            }
            state.focus.end(&[id],id);
        });
        out.textures_delta.clear();
        let commands=out.platform_output.commands.into_iter().filter_map(|cmd|match cmd {
            egui::OutputCommand::CopyText(text)=>Some(text),
            _=>None,
        }).collect::<Vec<_>>();
        (nav,commands)
    };
    assert!(paint(&mut state,&mut report,true,false).1.is_empty());
    assert!(paint(&mut state,&mut report,false,false).1.is_empty());
    assert_eq!(paint(&mut state,&mut report,true,false).1,vec![help_discussions::URL.to_owned()]);
    assert!(report.copy_requested());
    assert!(paint(&mut state,&mut report,true,false).1.is_empty());
    report.observe_discussions(Some(help_discussions::Visit { online:true,..scope }));
    assert!(!report.copy_requested());
    assert!(paint(&mut state,&mut report,true,false).1.is_empty());
    assert!(paint(&mut state,&mut report,false,false).1.is_empty());
    let (nav,copy)=paint(&mut state,&mut report,true,true);
    assert_eq!(nav,Some(HelpNav::Back));
    assert!(copy.is_empty());
}

fn steam_help_rows(rows: &mut DrawerRows<'_>, bp: &BigPicture, f: &Frame<'_>, pad_mode: bool) {
    use super::{PictureSurface, input};
    let launcher = bp.surface == PictureSurface::Launcher;
    let state = &f.app.state;
    let running_game = state.playing.is_some();
    let family = bp.active_glyph_family(pad_mode);
    // Existing in-process receiver, or the existing Wayland fallback path.
    // This is route availability, not a promise that a given capture succeeds.
    let hook = state.playing.is_some_and(|game| {
        f.app.overlay.ingame.as_ref().is_some_and(|session| session.is_active_for(Some(game)))
    });
    #[cfg(target_os = "linux")]
    let wayland = !f.app.demo && state.phase == client::state::Phase::LoggedIn
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    #[cfg(not(target_os = "linux"))]
    let wayland = false;
    let page = bp.page();
    let page_keyboard = bp.osk_open() || bp.activate_product.is_open()
        || matches!(page, super::Page::Search | super::Page::Chat(_)) || page.library_field();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let page_keyboard = page_keyboard
        && !(matches!(page, super::Page::LocalCollections(..)) && bp.local_groups.deleting());
    // Use the real Odin keyboard owner resolver, without opening a layer or
    // enabling its QA/demo bypass. Multiple and idle gameplay are not owners.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let game_keyboard = !launcher && super::odin::resolve_game_keyboard_owner(
        false,
        bp.playback,
        std::env::var("AURORA_GAME_KEYBOARD").as_deref() != Ok("0"),
    ).is_some();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let game_keyboard = false;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let brightness_control = bp.sys_status.controls.light.is_some();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let brightness_control = bp.sys_status.can_set_brightness;
    let route = HelpRoute {
        launcher,
        running_game,
        page_keyboard,
        game_keyboard,
        screenshot_route: hook || wayland,
        clip_exporter: super::show_save30_shortcut(f.app, bp, f.now),
        brightness_control,
    };
    let model = route.model(family, input::swapped_ab(), cfg!(all(target_os = "linux", target_arch = "aarch64")));
    rows.y = super::steam_ui::qam::help::draw_help(
        rows.ui, rows.focus, rows.clip, rows.span, rows.y, rows.s, rows.active, rows.place, &model,
    );
}

#[test]
fn w13_qam_snapshot_uses_actual_help_and_media_rail() {
    let mut q = QuickAccess::new(0.0, Section::Media);
    // Media is a Steam rail entry, not a legacy platform section.
    assert!(!q.tabs.contains(&Section::Media));
    assert_eq!(q.section, Section::System);
    q.steam_mode = true;
    assert_eq!(format!("{:?}", q.qa_snapshot().0), "System");
    q.select_steam_tab(SteamRailTab::Media);
    assert_eq!(format!("{:?}", q.qa_snapshot().0), "Media");
    q.select_steam_tab(SteamRailTab::Help);
    assert_eq!(format!("{:?}", q.qa_snapshot().0), "Help");
    q.select_steam_tab(SteamRailTab::Media);
    assert_eq!(format!("{:?}", q.qa_snapshot().0), "Media");
}
#[test]
fn m4_help_host_routes_filter_the_receiver_not_just_the_recognized_chord() {
    let family = paint::GlyphFamily::Xbox;
    let idle = HelpRoute { launcher: true, ..Default::default() }.model(family, false, false);
    assert!(idle.magnifier);
    assert!(!idle.keyboard && !idle.screenshot && !idle.save_clip && !idle.brightness && !idle.open_game_menu);
    let ready = HelpRoute {
        launcher: true, running_game: true, page_keyboard: true, game_keyboard: true,
        screenshot_route: true, clip_exporter: true, brightness_control: true,
    };
    let launcher = ready.model(family, false, false);
    assert!(launcher.keyboard && launcher.screenshot && launcher.save_clip && launcher.brightness
        && launcher.magnifier && launcher.open_game_menu);
    let drawer = HelpRoute { launcher: false, ..ready }.model(family, true, true);
    assert!(drawer.keyboard && drawer.screenshot && drawer.save_clip && drawer.physical_south_quick_access);
    assert!(!drawer.brightness && !drawer.magnifier && !drawer.open_game_menu);
    let absent_daemon = HelpRoute { game_keyboard: false, clip_exporter: false, launcher: false, ..ready }
        .model(paint::GlyphFamily::Keyboard, false, true);
    assert!(!absent_daemon.keyboard && !absent_daemon.save_clip);
    assert_eq!(absent_daemon.family, paint::GlyphFamily::Keyboard);
}

fn count_badge(p: &egui::Painter, theme: &Theme, pos: egui::Pos2, align: Align2, count: usize, s: f32) -> Rect {
    let label = if count > 99 { "99+".to_owned() } else { count.to_string() };
    paint::badge(p, pos, align, &label, s, theme.accent, theme.on_accent)
}

fn qam_banner_top(tabs_bottom: f32, pane_bottom: f32, s: f32, steam_skin: bool) -> f32 {
    let gap = if steam_skin { 12.0 * s } else { 24.0 * s };
    (tabs_bottom + gap).min(pane_bottom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qam_localized_presets_and_hdr_keep_the_display_contract() {
        use super::super::color_pass::HdrColorGuard;
        assert_eq!(ColorPreset::ALL.map(qam_color_preset_label),
            [t!("Native|color preset"), t!("sRGB|color preset"), t!("Boosted|color preset"), t!("Custom")]);
        assert_eq!(qam_hdr_notice(HdrColorGuard::SDR), None);
        assert_ne!(qam_hdr_notice(HdrColorGuard::HDR_ACTIVE), qam_hdr_notice(HdrColorGuard::AUTO_HDR_ACTIVE));
        assert_eq!(qam_hdr_notice(HdrColorGuard { hdr_active: true, auto_hdr_active: true }),
            qam_hdr_notice(HdrColorGuard::HDR_ACTIVE));
    }

    #[test]
    fn navigation_disarms_stop_without_suppressing_keyboard_or_pad() {
        for keyboard in [false, true] {
            let mut drawer = QuickAccess::new(0.0, Section::Performance);
            drawer.input(&[(Press::A, keyboard)], 1.0);
            assert!(drawer.pending.press);
            assert!(!drawer.stop.frame(test_stop_key(42), 1.0, 1, true, true, true));
            drawer.input(&[(Press::Move(Dir::Down), keyboard)], 1.1);
            drawer.input(&[(Press::A, keyboard)], 1.1);
            assert!(!drawer.pending.press && !drawer.stop.armed(test_stop_key(42), 1.1));
            let _ = std::mem::take(&mut drawer.pending);
            drawer.input(&[(Press::Rb, keyboard), (Press::A, keyboard)], 1.2);
            assert!(!drawer.pending.press);
            let _ = std::mem::take(&mut drawer.pending);
            drawer.input(&[(Press::A, keyboard)], 1.3);
            assert!(!drawer.pending.press, "draining pending is not a visible aligned frame");
            let tab = drawer.active_steam_tab();
            drawer.body_input_gate.presented(tab, true, true, false);
            drawer.input(&[(Press::A, keyboard)], 1.35);
            assert!(drawer.pending.press);
            drawer.input(&[(Press::B, keyboard)], 1.4);
            assert!(drawer.closing.is_some());
        }
    }

    #[test]
    fn bumpers_cycle_in_both_directions_and_wrap() {
        let mut drawer = QuickAccess::new(0.0, Section::default());
        drawer.tabs = &SECTIONS[..4];
        drawer.input(&[(Press::Lb, false)], 1.0);
        assert_eq!(drawer.section, Section::Friends);
        drawer.input(&[(Press::Rb, false)], 2.0);
        assert_eq!(drawer.section, Section::System);
        drawer.input(&[(Press::Rb, false)], 3.0);
        assert_eq!(drawer.section, Section::Performance);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decky_back_restores_the_selected_plugin_and_scroll_before_closing() {
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.steam_mode = false; // Explicit legacy tab ordering for this regression fixture.
        drawer.tabs = SECTIONS;
        drawer.input(&[(Press::Lb, false)], 1.0);
        assert_eq!(drawer.section, Section::Decky);
        let state = &mut drawer.sections[Section::Decky.index()];
        let plugin = Id::unique(("bp-qa-decky", "Vela"));
        state.focus.current = Some(plugin);
        state.scroll.pos = 145.0;
        drawer.decky.navigate(decky::Navigation::Open(8), state);
        assert_eq!(state.focus.current, Some(qa_id("decky-back")));
        assert_eq!(state.scroll.pos, 0.0);
        drawer.input(&[(Press::B, false), (Press::A, false)], 2.0);
        assert!(drawer.closing.is_none());
        assert!(!drawer.pending.press);
        // The game layer can dispatch A separately before the same paint.
        drawer.input(&[(Press::A, false)], 2.0);
        assert!(!drawer.pending.press);
        let state = &drawer.sections[Section::Decky.index()];
        assert_eq!(state.focus.current, Some(plugin));
        assert_eq!(state.scroll.pos, 145.0);
        drawer.input(&[(Press::B, false)], 3.0);
        assert!(drawer.closing.is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decky_manage_and_grants_back_steps_one_level_at_a_time_and_keeps_subpage_focus() {
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.tabs = SECTIONS;
        drawer.steam_mode = true;
        drawer.select_steam_tab(SteamRailTab::Decky);
        assert_eq!(drawer.section, Section::Decky);
        // This fixture enters already visible native subpages; model the
        // aligned Decky body frame before exercising nested Back.
        drawer.body_input_gate.presented(SteamRailTab::Decky, true, true, false);

        // Enter Manage Plugins from Decky plugin list.
        let state = &mut drawer.sections[Section::Decky.index()];
        state.focus.current = Some(qa_id("decky-manage"));
        drawer.decky.enter_manage_for_test(state);
        assert!(drawer.decky.in_subpage());
        assert_eq!(drawer.decky.subpage_default_focus(), Some(qa_id("decky-manage-back")));
        assert_eq!(state.focus.current, Some(qa_id("decky-manage-back")));

        // Enter Saved Permissions from Manage Plugins.
        state.focus.current = Some(qa_id("decky-manage-grants"));
        drawer.decky.enter_grants_for_test(7, state);
        assert!(drawer.decky.in_subpage());
        assert_eq!(state.focus.current, Some(qa_id("decky-manage-back")));

        // First B: Saved Permissions -> Manage Plugins (must NOT close QAM).
        drawer.input(&[(Press::B, false)], 2.0);
        assert!(drawer.closing.is_none());
        assert!(drawer.decky.in_subpage());
        assert_eq!(
            drawer.sections[Section::Decky.index()].focus.current,
            Some(qa_id("decky-manage-grants"))
        );

        // Second B (even while protect_decky is still armed): Manage Plugins -> Decky plugin list.
        drawer.input(&[(Press::B, false)], 2.1);
        assert!(drawer.closing.is_none());
        assert!(!drawer.decky.in_subpage());
        assert_eq!(
            drawer.sections[Section::Decky.index()].focus.current,
            Some(qa_id("decky-manage"))
        );

        // Third B: Decky plugin list -> close QAM.
        drawer.input(&[(Press::B, false)], 2.2);
        assert!(drawer.closing.is_some());
    }

    #[test]
    fn each_section_keeps_its_focus_and_scroll() {
        let mut drawer = QuickAccess::new(0.0, Section::Notifications);
        let notification = Id::unique("notification");
        let state = &mut drawer.sections[drawer.section.index()];
        state.focus.current = Some(notification);
        state.scroll.pos = 50.0;
        drawer.input(&[(Press::Rb, false)], 1.0);
        let state = &drawer.sections[drawer.section.index()];
        assert_eq!(state.focus.current, None);
        assert_eq!(state.scroll.pos, 0.0);
        drawer.input(&[(Press::Lb, false)], 2.0);
        let state = &drawer.sections[drawer.section.index()];
        assert_eq!(state.focus.current, Some(notification));
        assert_eq!(state.scroll.pos, 50.0);
    }

    #[test]
    fn stopping_requires_visible_review_and_fresh_same_instance_selection() {
        let mut stop = StopConfirmation::default();
        let a = test_stop_key(42);
        assert!(!stop.frame(a, 0.0, 1, true, true, true));
        assert!(!stop.frame(a, 0.0, 1, true, true, true)); // same frame
        assert!(!stop.frame(a, 0.1, 2, true, true, true)); // no neutral review
        assert!(!stop.frame(a, 0.2, 3, true, false, true));
        assert!(!stop.frame(StopKey { revision: 2, ..a }, 0.3, 4, true, true, true));
        assert!(!stop.frame(a, 0.4, 5, true, true, true));
        assert!(!stop.frame(a, 0.5, 6, false, false, true)); // clipped clears
        assert!(stop.0.is_none());
        assert!(!stop.frame(a, 1.0, 7, true, true, true));
        assert!(!stop.frame(a, 1.1, 8, true, false, true));
        assert!(stop.frame(a, 1.2, 9, true, true, true));
        assert!(stop.0.is_none());
        assert!(!stop.frame(a, 2.0, 10, true, true, true));
        assert!(!stop.frame(a, 2.0 + STOP_CONFIRM_SECS, 11, true, true, true));
    }

    #[test]
    fn w32_qam_stop_revokes_same_frame_input_and_only_captures_on_open() {
        use std::cell::Cell;
        let captures = Cell::new(0);
        let capture = || { captures.set(captures.get() + 1); Some(GameStopReview::Legacy) };
        let key = test_stop_key(42);
        let mut stop = StopConfirmation::default();
        assert!(stop.frame_with_route(key, 0.0, 1, true, true, false, capture).is_none());
        assert!(stop.frame_with_route(key, 0.1, 2, true, false, true, capture).is_none());
        stop.observe(Some(key), 0.2, 3, |_| false); // producer replaced while AppId is unchanged
        assert!(stop.frame_with_route(key, 0.2, 3, true, true, false, capture).is_none());
        assert_eq!(captures.get(), 1);
        assert!(stop.frame_with_route(key, 0.3, 4, true, true, false, capture).is_none());
        assert!(stop.frame_with_route(key, 0.4, 5, true, false, true, capture).is_none());
        assert!(matches!(stop.frame_with_route(key, 0.5, 6, true, true, false, capture),
            Some(GameStopReview::Legacy)));
        assert!(stop.frame_with_route(key, 0.5, 6, true, true, false, capture).is_none());
        assert_eq!(captures.get(), 2);
    }

    #[test]
    fn perf_status_leaves_dormant_on_tab_switch_and_close_with_zero_focus_trap() {
        let mut drawer = QuickAccess::new(0.0, Section::Performance);
        drawer.steam_mode = false; // Explicit legacy tab ordering for this regression fixture.
        assert_eq!(drawer.perf_status.lifecycle(), perf_status::Lifecycle::Dormant);

        // Focus a read-only telemetry card; D-pad, LB/RB and B must never trap focus.
        drawer.sections[Section::Performance.index()].focus.current = Some(qa_id("perf-battery"));
        drawer.input(&[(Press::Move(Dir::Down), false)], 1.0);
        assert_eq!(drawer.pending.dir, Some(Dir::Down));
        assert!(!drawer.pending.press);

        // Switching away via RB returns perf_status to Dormant immediately.
        drawer.input(&[(Press::Rb, false)], 2.0);
        assert_eq!(drawer.section, Section::Notifications);
        assert_eq!(drawer.perf_status.lifecycle(), perf_status::Lifecycle::Dormant);

        // Switching back via LB restores Performance and B closes cleanly.
        drawer.input(&[(Press::Lb, false)], 3.0);
        assert_eq!(drawer.section, Section::Performance);
        assert_eq!(drawer.sections[Section::Performance.index()].focus.current, Some(qa_id("perf-battery")));
        drawer.input(&[(Press::B, false)], 4.0);
        assert!(drawer.closing.is_some());
        assert_eq!(drawer.perf_status.lifecycle(), perf_status::Lifecycle::Dormant);
    }

    #[test]
    fn perf_profile_rows_step_horizontally_without_switching_tabs_or_trapping_focus() {
        let mut drawer = QuickAccess::new(0.0, Section::Performance);
        let fps_row = qa_id("perf-profile-fps-limit");
        drawer.sections[Section::Performance.index()].focus.current = Some(fps_row);

        // Left/Right on a Performance profile choice queues horizontal step and stays on Performance tab.
        drawer.input(&[(Press::Move(Dir::Right), false)], 1.0);
        assert_eq!(drawer.section, Section::Performance);
        assert_eq!(drawer.pending.dir, Some(Dir::Right));
        assert!(!drawer.pending.press);

        // Game-switch observer resets cleanly when switching games or returning to Global.
        assert!(drawer.perf_profile.observe_app(Some(570)));
        assert!(!drawer.perf_profile.observe_app(Some(570)));
        assert!(drawer.perf_profile.observe_app(Some(730)));
        assert!(drawer.perf_profile.observe_app(None));

        // B closes cleanly with zero focus traps.
        drawer.input(&[(Press::B, false)], 2.0);
        assert!(drawer.closing.is_some());
    }

    #[test]
    fn close_shortcuts_stop_section_input() {
        for steam_mode in [false, true] {
            for close in [Press::B, Press::QuickAccess] {
                let mut drawer = QuickAccess::new(0.0, Section::Performance);
                drawer.steam_mode = steam_mode;
                drawer.input(&[(close, false), (Press::Rb, false)], 1.0);
                assert_eq!(drawer.section, Section::Performance);
                assert!(drawer.position(1.1, false).unwrap().1);
                assert!(drawer.position(2.0, false).is_none());
                assert!(drawer.position(1.0, true).is_none());
            }
        }
    }

    #[test]
    fn notifications_privacy_redacts_chat_history_without_trapping_gamepad_focus() {
        let sender = 76561197960265730;
        let mut state = client::State::default();
        state.personas.insert(
            sender,
            model::Persona {
                steam_id: sender,
                name: "HiddenFriend".into(),
                ..Default::default()
            },
        );
        let chat = model::Notification {
            id: 55,
            kind: 13,
            from: Some(sender),
            text: Some("private body".into()),
            ..Default::default()
        };
        let (_, visible) = crate::shell::notification_preview_text(&state, &chat, false);
        assert!(visible.contains("HiddenFriend"));
        let (_, redacted) = crate::shell::notification_preview_text(&state, &chat, true);
        assert!(!redacted.contains("HiddenFriend"));
        assert!(!redacted.contains("private body"));
        assert_eq!(redacted, i18n::tr_dyn("New chat messages"));

        // Focusing a notification item never traps D-pad, bumper, or Back navigation.
        let mut drawer = QuickAccess::new(0.0, Section::Notifications);
        let row_id = Id::unique(("bp-qa-notification", chat.id, 0usize));
        drawer.sections[Section::Notifications.index()].focus.current = Some(row_id);
        drawer.input(&[(Press::Move(Dir::Down), false)], 1.0);
        assert_eq!(drawer.pending.dir, Some(Dir::Down));
        drawer.input(&[(Press::Rb, false)], 2.0);
        assert_eq!(drawer.section, Section::Friends);
        drawer.input(&[(Press::Lb, false)], 3.0);
        assert_eq!(drawer.section, Section::Notifications);
        assert_eq!(drawer.sections[Section::Notifications.index()].focus.current, Some(row_id));
        drawer.input(&[(Press::B, false)], 4.0);
        assert!(drawer.closing.is_some());
    }
}

#[cfg(test)]
#[test]
fn arrows_switch_sections_only_when_a_tab_has_focus() {
    let mut drawer = QuickAccess::new(0.0, Section::System);
    drawer.steam_mode = false; // Explicit legacy horizontal rail / retained focus fixture.
    drawer.sections[0].focus.current = Some(qa_id("volume"));
    drawer.input(&[(Press::Move(Dir::Right), false)], 1.0);
    assert_eq!(drawer.section, Section::System);
    assert_eq!(drawer.pending.dir, Some(Dir::Right));
    drawer.sections[0].focus.current = Some(qa_tab_id(Section::System));
    drawer.input(&[(Press::Move(Dir::Right), false)], 2.0);
    assert_eq!(drawer.section, Section::Performance);
    assert_eq!(drawer.sections[1].focus.current, Some(qa_tab_id(Section::Performance)));
    drawer.input(&[(Press::Rb, false)], 3.0);
    assert_eq!(drawer.section, Section::Notifications);
    assert_eq!(drawer.sections[2].focus.current, Some(qa_tab_id(Section::Notifications)));
    drawer.input(&[(Press::Move(Dir::Left), false)], 4.0);
    assert_eq!(drawer.section, Section::Performance);
}

#[cfg(test)]
#[test]
fn reduced_motion_qam_collapses_animation_without_skipping_focus_restoration() {
    let mut drawer = QuickAccess::new(5.0, Section::System);
    drawer.steam_mode = false; // Explicit legacy horizontal rail / retained focus fixture.
    // Opens immediately to full extent with animating=false under reduced motion.
    assert!(!qam_instant_motion(false, false));
    assert!(qam_instant_motion(true, false));
    assert_eq!(drawer.position(5.0, qam_instant_motion(false, true)), Some((1.0, false)));

    let vol_id = qa_id("volume");
    let perf_id = qa_id("perf-profile");
    drawer.sections[Section::System.index()].focus.current = Some(vol_id);
    drawer.select(Section::Performance);
    drawer.sections[Section::Performance.index()].focus.current = Some(perf_id);
    drawer.select(Section::System);
    assert_eq!(drawer.sections[Section::System.index()].focus.current, Some(vol_id));

    // Closing collapses immediately to None under reduced motion while preserving section focus.
    drawer.close(5.0);
    assert_eq!(drawer.position(5.0, qam_instant_motion(false, true)), None);
    assert_eq!(drawer.sections[Section::System.index()].focus.current, Some(vol_id));
    assert_eq!(drawer.sections[Section::Performance.index()].focus.current, Some(perf_id));
}


#[cfg(test)]
#[cfg(test)]
fn w20_qam_audio_stamp_policy() -> nav_sound::PlaybackPolicy {
    nav_sound::PlaybackPolicy {
        ui_nav_sounds: true,
        do_not_disturb: false,
        system_muted: false,
        volume_percent: Some(37),
    }
}

#[test]
fn w20_qam_audio_dnd_update_can_only_deny_in_the_current_input() {
    let on = w20_qam_audio_stamp_policy();
    let dnd = nav_sound::PlaybackPolicy { do_not_disturb: true, ..on };
    let ctx = egui::Context::default();
    let (_, cues) = nav_sound::record_test_cues(|| {
        // The three real DND handlers refresh their shared snapshot before
        // this gate. Changing DND cannot widen an existing stamp either.
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let _frame = nav_sound::input_frame(ctx);
            nav_sound::set_input_policy(ctx, on);
            let _owned_cue = nav_sound::mute_generic_focus_cues(ctx);
            assert!(!play_qam_input_cue(ctx, Cue::Confirm, dnd));
            assert!(!play_qam_input_cue(ctx, Cue::FocusMove, dnd));
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let _frame = nav_sound::input_frame(ctx);
            nav_sound::set_input_policy(ctx, dnd);
            assert!(!play_qam_input_cue(ctx, Cue::Confirm, on));
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let _frame = nav_sound::input_frame(ctx);
            nav_sound::set_input_policy(ctx, on);
            assert!(play_qam_input_cue(ctx, Cue::Confirm, on));
            assert!(!play_qam_input_cue(ctx, Cue::Confirm, on));
        });
        output.textures_delta.clear();
    });
    assert_eq!(cues, vec![Cue::Confirm]);
}

#[test]
fn w20_qam_audio_rejects_unknown_old_private_muted_and_repeated_passes() {
    let on = w20_qam_audio_stamp_policy();
    let root = egui::Context::default();
    let drawer = egui::Context::default();
    let (_, cues) = nav_sound::record_test_cues(|| {
        let mut output = root.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            nav_sound::set_input_policy(ctx, on);
            let mut drawer_output = drawer.run_ui(Default::default(), |ui| {
                let drawer_ctx = ui.ctx();
                assert!(!play_qam_input_cue(drawer_ctx, Cue::Confirm, on));
                let _private = nav_sound::mute_input_scope(drawer_ctx);
                nav_sound::set_input_policy(drawer_ctx, on);
                assert!(!play_qam_input_cue(drawer_ctx, Cue::Back, on));
            });
            drawer_output.textures_delta.clear();
            for veto in [
                nav_sound::PlaybackPolicy { ui_nav_sounds: false, ..on },
                nav_sound::PlaybackPolicy { system_muted: true, ..on },
                nav_sound::PlaybackPolicy { volume_percent: Some(0), ..on },
            ] {
                assert!(!play_qam_input_cue(ctx, Cue::Confirm, veto));
                nav_sound::set_input_policy(ctx, veto);
                assert!(!play_qam_input_cue(ctx, Cue::Confirm, on));
                nav_sound::set_input_policy(ctx, on);
            }
        });
        output.textures_delta.clear();
        let mut output = root.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            assert!(!play_qam_input_cue(ctx, Cue::Confirm, on));
        });
        output.textures_delta.clear();

        root.options_mut(|options| options.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let mut passes = 0;
        let mut output = root.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            passes += 1;
            if ctx.current_pass_index() == 0 {
                nav_sound::set_input_policy(ctx, on);
                ctx.request_discard("synthetic W20 QAM repeat");
            }
            assert!(!play_qam_input_cue(ctx, Cue::Confirm, on));
        });
        output.textures_delta.clear();
        assert_eq!(passes, 2);
    });
    assert!(cues.is_empty());
}

#[test]
fn m4_qam_dnd_live_path_toggles_only_shared_flag_in_both_skins() {
    use super::steam_skin_switch::ActiveSkin;
    use crate::builtin::settings::{AppFlags, SharedFlags};
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
    for (skin, active, confirm, focused, old, toggled) in [
        (ActiveSkin::SteamGameMode, true, true, true, false, true),
        (ActiveSkin::SteamGameMode, true, true, true, true, true),
        (ActiveSkin::SteamGameMode, false, true, true, false, false),
        (ActiveSkin::SteamGameMode, true, false, true, false, false),
        (ActiveSkin::SteamGameMode, true, true, false, false, false),
        (ActiveSkin::AuroraDefault, true, true, true, false, true),
        (ActiveSkin::AuroraDefault, true, true, true, true, true),
    ] {
        let shared: SharedFlags = std::sync::Arc::new(std::sync::Mutex::new(AppFlags {
            close_to_tray: true,
            toast_notifications: true,
            do_not_disturb: old,
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        let palette = SteamSkinPalette::steam_deck_dark();
        let theme = Theme::daylight();
        let mut focus = Focus::default();
        let mut changed = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = focused.then(|| qa_id("quick-dnd"));
            focus.begin(ui, None, confirm);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen,
                span: Rangef::new(390.0, 745.0), y: 90.0, s: 1.0, active,
                place: Place::Page, open_style: true,
            };
            changed = render_do_not_disturb(&mut rows, &palette, &shared);
        });
        out.textures_delta.clear();
        let actual = shared.lock().unwrap();
        assert_eq!(changed, toggled);
        assert_eq!(actual.do_not_disturb, old ^ toggled);
        assert!(actual.toast_notifications && actual.close_to_tray);
    }
}

#[cfg(test)]
#[test]
fn w112_qam_frame_zero_defaults_to_steam_and_explicit_skins_toggle_cleanly() {
    use super::steam_skin_switch::ActiveSkin;
    let ctx = egui::Context::default();
    assert!(is_steam_skin(&ctx));
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault));
    assert!(!is_steam_skin(&ctx));
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    assert!(is_steam_skin(&ctx));
}

#[cfg(test)]
#[test]
fn w112_qam_rail_before_first_paint_navigates_all_tabs_and_queues_nav_sounds() {
    let mut drawer = QuickAccess::new(0.0, Section::System);
    drawer.tabs = SECTIONS;
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Settings);

    // RB moves Settings -> Performance -> Media -> Help, queuing TabSwitch sound.
    drawer.input(&[(Press::Rb, false)], 1.0);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Performance);
    assert_eq!(drawer.pending_sound, Some(Cue::TabSwitch));
    drawer.pending_sound = None;

    drawer.input(&[(Press::Rb, false)], 2.0);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Media);
    drawer.input(&[(Press::Rb, false)], 2.5);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Help);
    assert!(drawer.help_active);
    assert_eq!(drawer.pending_sound, Some(Cue::TabSwitch));

    // Vertical Up/Down on the right icon rail steps between rail tabs when a rail tab is focused.
    drawer.help_state.focus.current = Some(qa_help_tab_id());
    drawer.input(&[(Press::Move(Dir::Up), false)], 3.0);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Media);
    assert!(!drawer.help_active);
    assert_eq!(
        drawer.sections[Section::Media.index()].focus.current,
        Some(qa_tab_id(Section::Media))
    );

    // Closing queues Back sound.
    drawer.input(&[(Press::B, false)], 4.0);
    assert!(drawer.closing.is_some());
    assert_eq!(drawer.pending_sound, Some(Cue::Back));
}

#[cfg(test)]
#[test]
fn wave3_steam_dpad_cycles_visible_tabs_without_clicking_content() {
    for direction in [Dir::Up, Dir::Down] {
        let mut drawer = QuickAccess::new(0.0, Section::Notifications);
        drawer.steam_mode = true;
        drawer.tabs = SECTIONS;
        let rail = drawer.steam_rail_tabs();
        let mut i = 0;
        for tick in 0..=rail.len() {
            let tab = rail[i];
            assert_eq!(drawer.active_steam_tab(), tab);
            drawer.active_focus_mut().current = Some(tab.tab_id());
            drawer.input(&[(Press::Move(direction), false), (Press::A, false)], tick as f64);
            assert!(!drawer.pending.press);
            i = if direction == Dir::Up { (i + rail.len() - 1) % rail.len() } else { (i + 1) % rail.len() };
            assert_eq!(drawer.active_focus().current, Some(rail[i].tab_id()));
        }
    }
}

#[cfg(test)]
#[test]
fn initial_focus_candidates_prioritize_running_game_and_cover_all_sections() {
    let running = initial_focus_candidates(Section::System, false, Some(570));
    assert_eq!(running.first().copied(), Some(Id::unique(("bp-qa-view", 570u32))));

    let help = initial_focus_candidates(Section::System, true, None);
    assert_eq!(help, HelpEntry::ALL.map(HelpEntry::id));

    let perf = initial_focus_candidates(Section::Performance, false, None);
    assert_eq!(perf.first(), Some(&qa_id("perf-profile-scope")));
    assert!(!perf.contains(&qa_id("perf-profile-per-game")));
    let playing_perf = initial_focus_candidates(Section::Performance, false, Some(553420));
    assert_eq!(playing_perf.first(), Some(&qa_id("perf-profile-per-game")));
    assert!(perf.contains(&qa_id("overlay-enabled")));
    assert!(perf.contains(&qa_id("display-color-preset")));
}

#[cfg(test)]
#[test]
fn friend_rows_cache_sorts_in_game_and_unread_without_rebuilding_on_unchanged_state() {
    let mut state = client::State::default();
    state.steam_id = 76561197960265730;
    state.phase = client::state::Phase::LoggedIn;
    let online_id = 76561197960265731u64;
    let ingame_id = 76561197960265732u64;
    let offline_id = 76561197960265733u64;
    for id in [online_id, ingame_id, offline_id] {
        state.friends.insert(id, model::Relationship::Friend);
    }
    state.personas.insert(
        online_id,
        model::Persona { steam_id: online_id, state: PersonaState::Online, ..Default::default() },
    );
    state.personas.insert(
        ingame_id,
        model::Persona { steam_id: ingame_id, state: PersonaState::Online, game_app_id: Some(570), ..Default::default() },
    );
    state.personas.insert(
        offline_id,
        model::Persona { steam_id: offline_id, state: PersonaState::Offline, ..Default::default() },
    );

    let mut cache = FriendRowsCache::default();
    assert_eq!(cache.sync(&state), &[ingame_id, online_id]);
    let fp1 = cache.fingerprint;
    // Second call on unchanged state keeps identical fingerprint and order.
    assert_eq!(cache.sync(&state), &[ingame_id, online_id]);
    assert_eq!(cache.fingerprint, fp1);

    // Unread message invalidates fingerprint cleanly.
    state.unread.insert(online_id, 3);
    let _ = cache.sync(&state);
    assert_ne!(cache.fingerprint, fp1);
}

#[cfg(test)]
#[test]
fn w52_qam_offline_unread_uses_real_personas_and_preserves_rail_overflow() {
    use super::steam_ui::qam::activity::ActivityAction;
    let mut state = client::State::default();
    let mut cache = FriendRowsCache::default();
    state.steam_id = 100;
    state.phase = client::state::Phase::LoggedIn;
    state.launch_epoch = 5;
    for id in 1..=23 {
        state.friends.insert(id, model::Relationship::Friend);
        if id != 23 {
            state.personas.insert(id, model::Persona {
                steam_id: id, state: if id <= 20 { PersonaState::Online } else { PersonaState::Offline },
                ..Default::default()
            });
        }
    }
    state.unread.insert(23, 7); // Unknown persona still contributes to the real badge.
    state.unread.insert(24, 8); // Not a friend.
    assert_eq!(cache.sync(&state), &(1..=20).collect::<Vec<SteamId>>());
    state.unread.insert(21, 3);
    state.unread.insert(22, 4);
    let rows = cache.sync(&state);
    assert_eq!(rows.len(), 20);
    assert_eq!(&rows[..2], &[22, 21]);
    assert_eq!(&rows[2..], &(1..=18).collect::<Vec<SteamId>>());
    assert_eq!(steam_rail_badges(&state).1, 14);
    assert_eq!(qam_friend_destination((100,5), &state, ActivityAction::OpenChat(23)), None);
    assert_eq!(qam_friend_destination((100,5), &state, ActivityAction::OpenFriendsPage),
        Some(QamFriendDestination::FriendsPage));
    state.unread.insert(21, 0);
    state.unread.remove(&22);
    assert_eq!(cache.sync(&state), &(1..=20).collect::<Vec<SteamId>>());
    assert_eq!(qam_friend_destination((100,5), &state, ActivityAction::OpenChat(21)), None);
    assert_eq!(steam_rail_badges(&state).1, 7);
}

#[cfg(test)]
#[test]
fn w52_qam_hidden_game_delta_cannot_promote_sorted_or_displayed_friend() {
    use super::steam_ui::qam::activity::ActivityAction;
    let mut state = client::State::default();
    state.steam_id = 100;
    state.phase = client::state::Phase::LoggedIn;
    state.launch_epoch = 9;
    let hidden = 21;
    let playing = 22;
    let online = 23;
    for id in [hidden, playing, online] {
        state.friends.insert(id, model::Relationship::Friend);
        state.personas.insert(id, model::Persona { steam_id: id, name: "fixture-same-name".into(),
            state: PersonaState::Online, ..Default::default() });
    }
    state.personas.get_mut(&playing).unwrap().game_app_id = Some(570);
    let p = state.personas.get_mut(&hidden).unwrap();
    p.state = PersonaState::Invisible;
    p.game_app_id = Some(730);
    p.game_name = Some("hidden-game".into());
    p.rich_status = Some("hidden-rich".into());

    let mut cache = FriendRowsCache::default();
    assert_eq!(cache.sync(&state), &[playing, online]);
    assert_eq!(qam_friend_destination((100, 9), &state, ActivityAction::OpenChat(hidden)), None);
    state.unread.insert(hidden, 8);
    state.unread.insert(online, 9);
    assert_eq!(cache.sync(&state), &[playing, online, hidden]);
    let row = qam_friend_row(&state, hidden).unwrap();
    assert!(!row.presence.online() && !row.presence.playing());
    assert_eq!(row.presence.text(&state, row.persona), t!("Offline"));
    assert_eq!(row.unread, 8);
    assert!(!super::menu::friend_is_online(&state, row.persona));
    assert_eq!(qam_friend_destination((100, 9), &state, ActivityAction::OpenChat(hidden)),
        Some(QamFriendDestination::FriendChat(hidden)));
    let fp = cache.fingerprint;
    state.personas.get_mut(&hidden).unwrap().game_app_id = Some(440);
    state.personas.get_mut(&hidden).unwrap().rich_status = Some("another-hidden-rich".into());
    assert_eq!(cache.sync(&state), &[playing, online, hidden]);
    assert_eq!(cache.fingerprint, fp, "unobservable game delta must not affect order");

    state.personas.get_mut(&hidden).unwrap().state = PersonaState::Online;
    assert_eq!(cache.sync(&state), &[hidden, playing, online]);
    assert_ne!(cache.fingerprint, fp);
    assert!(super::menu::friend_is_online(&state, qam_friend_row(&state, hidden).unwrap().persona));
    state.link = client::Link::Offline;
    assert_eq!(cache.sync(&state), &[online, hidden]);
    assert_eq!(qam_friend_row(&state, hidden).unwrap().presence, crate::shell::RemoteFriendPresence::Unknown);
    assert_eq!(qam_friend_destination((100, 9), &state, ActivityAction::OpenChat(hidden)),
        Some(QamFriendDestination::FriendChat(hidden)));

    state.personas.get_mut(&hidden).unwrap().steam_id = online;
    assert_eq!(cache.sync(&state), &[online]);
    assert_eq!(qam_friend_destination((100, 9), &state, ActivityAction::OpenChat(hidden)), None);
    state.friends.insert(online, model::Relationship::Blocked);
    assert!(cache.sync(&state).is_empty());
    state.steam_id = 101;
    state.launch_epoch += 1;
    assert!(cache.sync(&state).is_empty());
    assert_eq!(cache.owner_epoch, Some((101, 10)));
    assert_eq!(qam_friend_destination((100, 9), &state, ActivityAction::OpenChat(online)), None);
    assert_eq!(state.unread.get(&hidden), Some(&8));
    assert_eq!(state.unread.get(&online), Some(&9));
}

#[cfg(test)]
#[test]
fn w33_shortcut_hud_profile_uses_actual_optional_profile_not_displayed_steam_game() {
    let p = Page::Game(884);
    assert_eq!(perf_profile_app_for_playback(None, &p,
        super::Playback::Shortcut { serial: 1, profile: None }), None);
    assert_eq!(perf_profile_app_for_playback(None, &p,
        super::Playback::Shortcut { serial: 1, profile: Some(19) }), Some(19));
    assert_eq!(perf_profile_app_for_playback(Some(8), &p, super::Playback::Steam(8)), Some(8));
    assert_eq!(perf_profile_app_for_playback(None, &p, super::Playback::Idle), Some(884));
}

#[test]
fn s04_10_perf_profile_app_falls_back_to_game_detail_and_manage_pages() {
    // Running game takes priority over any viewed page.
    assert_eq!(perf_profile_app(Some(570), &Page::Game(730)), Some(570));
    // When no game is running, Game Detail and Game Manage pages expose per-game profile.
    assert_eq!(perf_profile_app(None, &Page::Game(730)), Some(730));
    assert_eq!(perf_profile_app(None, &Page::GameManage(1091500)), Some(1091500));
    // Non-game pages stay on the global profile.
    assert_eq!(perf_profile_app(None, &Page::Notifications), None);
    assert_eq!(perf_profile_app(None, &Page::Tab(Tab::Home)), None);
}

#[cfg(test)]
#[test]
fn qam_manual_state_does_not_echo_the_schedule_switch() {
    use super::system::display_ergonomics::NightWallTime;
    let mut cfg = NightModeConfig {
        enabled: true,
        use_schedule: true,
        ..NightModeConfig::default()
    };
    let at_23 = NightWallTime::from_parts(23 * 3600, 23 * 60).unwrap();
    let midnight = NightWallTime::from_parts(24 * 3600, 0).unwrap();
    let deadline = 30 * 3600;

    assert_eq!(cfg.manual_active_at(Some(at_23)), Some(false));
    assert!(cfg.set_manual_until_morning_at(true, Some((at_23, deadline))).unwrap());
    assert_eq!(cfg.manual_active_at(Some(midnight)), Some(true));
    assert_eq!(cfg.manual_active_at(None), None);
    assert!(cfg.set_manual_until_morning_at(false, None).unwrap());
    assert_eq!(cfg.manual_active_at(Some(midnight)), Some(false));
    assert!(cfg.schedule_enabled(), "clearing a lease must preserve the daily schedule");
    assert_eq!(cfg.configured_state_at(Some(midnight)), Some(true));
}

#[cfg(test)]
#[test]
fn odin_refresh_and_armada_commands_never_emit_forbidden_npu_writes() {
    for rate in [OdinRefreshRate::Hz60, OdinRefreshRate::Hz120] {
        let cmd = panel_refresh::build_odin3_sway_mode_cmd(rate);
        assert!(cmd.contains("DSI-1"));
        assert!(!cmd.contains("/run/vela-npu/power"));
    }
    for profile in super::system::armada_power::ArmadaPowerProfile::ALL {
        let cmd = perf_profile::build_armada_profile_command(profile).unwrap();
        assert!(!cmd.program.contains("/run/vela-npu/power"));
        assert!(cmd.args.iter().all(|a| !a.contains("/run/vela-npu/power")));
    }
}

#[cfg(test)]
#[test]
fn stock_tab_reentry_starts_at_top_without_affecting_legacy_scroll() {
    for steam_mode in [true, false] {
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.steam_mode = steam_mode;
        drawer.sections[Section::Performance.index()].scroll.pos = 83.0;
        drawer.sections[Section::Performance.index()].scroll.target = 115.0;
        drawer.select(Section::Performance);
        let s = &drawer.sections[Section::Performance.index()];
        if steam_mode {
            assert_eq!((s.scroll.pos, s.scroll.target), (0.0, 0.0));
            assert_eq!(s.focus.current, Some(qa_tab_id(Section::Performance)));
        } else {
            assert_eq!((s.scroll.pos, s.scroll.target), (83.0, 115.0));
        }
    }
}

#[cfg(test)]
#[test]
fn steam_qam_banner_top_gives_12s_clearance_below_header() {
    let s = 2.07_f32;
    let tabs_bottom = 120.0;
    let pane_bottom = 1080.0;
    let steam_top = qam_banner_top(tabs_bottom, pane_bottom, s, true);
    let aurora_top = qam_banner_top(tabs_bottom, pane_bottom, s, false);
    assert!((steam_top - (tabs_bottom + 12.0 * s)).abs() < 1e-3);
    assert!((aurora_top - (tabs_bottom + 24.0 * s)).abs() < 1e-3);
    assert_eq!(qam_banner_top(1070.0, 1080.0, s, true), 1080.0);
}


#[cfg(test)]
#[test]
fn w52_steam_performance_right_enters_at_battery_then_down_reaches_view_without_activation() {
    let tab = SteamRailTab::Performance.tab_id();
    let preferred = steam_rail_entry_candidates(Section::Performance, false, None);
    for warm in [false, true] {
        for preset in [false, true] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let mut rows = vec![qa_id("perf-battery"), qa_id("perf-profile-overlay")];
            if preset {
                rows.push(qa_id("perf-armada-profile"));
            }
            rows.push(qa_id("perf-advanced-view"));
            focus.current = Some(tab);
            for frame in 0..=rows.len() {
                let dir = match frame {
                    0 => None,
                    1 => Some(Dir::Right),
                    _ => Some(Dir::Down),
                };
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    let (_, step, empty) = begin_quick_access_focus(ui, &mut focus, true, rail::RailInput {
                        visible_tabs: &[tab], preferred_entry: &preferred, active_tab: tab,
                        decky_subpage: false, dir, pressed: dir.is_some(), active: true,
                    });
                    assert_eq!(step.delta, 0);
                    assert_eq!(empty, frame == 1 && !warm);
                    let clip = Rect::from_min_size(pos2(80.0, 20.0), vec2(320.0, 240.0));
                    let rail = Rect::from_min_size(pos2(10.0, 20.0), vec2(48.0, 48.0));
                    assert!(!focus.item(ui, tab, rail, rail, Place::Bar).activated);
                    if warm || frame > 0 {
                        for (i, &id) in rows.iter().enumerate() {
                            let rect = Rect::from_min_size(pos2(80.0, 20.0 + i as f32 * 56.0), vec2(320.0, 48.0));
                            assert!(!focus.item(ui, id, rect, clip, Place::Page).activated);
                        }
                        // Advanced mode still registers this control below the viewport.
                        let late = Rect::from_min_size(pos2(80.0, 960.0), vec2(320.0, 48.0));
                        assert!(!focus.item(ui, qa_id("overlay-enabled"), late, clip, Place::Page).activated);
                    }
                    if empty && !preferred.is_empty() {
                        focus.end_drawer_entry(&preferred, tab);
                    } else {
                        focus.end(&[tab], tab);
                    }
                });
                out.textures_delta.clear();
                assert_eq!(focus.current, Some(if frame == 0 { tab } else { rows[frame - 1] }));
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w41a_performance_right_on_empty_prior_frame_uses_new_page_registration() {
    let ctx = egui::Context::default();
    let tab = SteamRailTab::Performance.tab_id();
    let game = Some(553420);
    let preferred = steam_rail_entry_candidates(Section::Performance, false, game);
    let view = Id::unique(("bp-qa-view", 553420_u32));
    let toggle = qa_id("perf-profile-per-game");
    for got_rows in [false, true] {
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let r = ui.max_rect();
            focus.begin(ui, None, false);
            focus.item(ui, tab, r, r, Place::Bar);
            focus.current = Some(tab);
            let (_, _, empty) = begin_quick_access_focus(ui, &mut focus, true, rail::RailInput {
                visible_tabs: &[tab], preferred_entry: &preferred, active_tab: tab,
                decky_subpage: false, dir: Some(Dir::Right), pressed: false, active: true,
            });
            assert!(empty);
            focus.item(ui, tab, r, r, Place::Bar);
            focus.item(ui, view, r, r, Place::Bar);
            if got_rows {
                focus.item(ui, qa_id("perf-battery"), r, r, Place::Page);
                focus.item(ui, toggle, r, r, Place::Page);
            }
            assert_eq!(focus.end_drawer_entry(&preferred, tab), got_rows);
            assert_eq!(focus.current, Some(if got_rows { toggle } else { tab }));
            assert_eq!(focus.moved, got_rows);
        });
        out.textures_delta.clear();
    }
}

#[cfg(test)]
#[test]
fn w06_qam_cold_open_keeps_top_row_visible_then_right_enters_without_activation() {
    use super::steam_skin_switch::ActiveSkin;
    let ctx = egui::Context::default();
    ctx.data_mut(|data| data.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
    let s = 1.3;
    let layout = rail::compute_qam_layout(full, s, 1.0, true);
    let p = SteamSkinPalette::steam_deck_dark();
    let theme = Theme::daylight();
    let tab = SteamRailTab::Settings;
    let ids: Vec<_> = STEAM_RAIL_TABS.iter().map(|tab| tab.tab_id()).collect();
    let (mut focus, mut scroll) = (Focus::default(), Scroller::default());
    let refresh = qa_id("system-refresh");
    let label = t!("Refresh devices");
    for (i, dir) in [None, None, Some(Dir::Right)].into_iter().enumerate() {
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(full), time: Some(i as f64 + 1.0), ..Default::default()
        }, |ui| {
            let mut head = clipped_child(ui, layout.panel_rect, layout.bounds);
            begin_quick_access_focus(&head, &mut focus, true, rail::RailInput {
                preferred_entry: &[],
                visible_tabs: &ids, active_tab: tab.tab_id(), decky_subpage: false, dir,
                pressed: false, active: true,
            });
            assert!(draw_steam_header_and_rail(
                STEAM_RAIL_TABS, tab, &mut focus, &mut head, s, layout.content_pane,
                layout.header_rect, layout.rail_rect, true, &p, (0, 0),
            ).is_none());
            let body = clipped_child(ui, layout.viewport, layout.viewport);
            let start = qam_banner_top(layout.viewport.top(), layout.viewport.bottom(), s, true) + 6.0 * s;
            let mut rows = DrawerRows { ui: &body, theme: &theme, focus: &mut focus, clip: layout.viewport,
                span: Rangef::new(layout.viewport.left() + 16.0*s, layout.viewport.right() - 16.0*s),
                y: start - scroll.pos, s, active: true, place: Place::Page, open_style: true };
            assert!(!qa_button(&mut rows, refresh, icons::GEAR, label, "", false));
            rows.gap(650.0);
            assert!(!qa_button(&mut rows, qa_id("brightness"), icons::SPARKLE, t!("Brightness"), "", false));
            let height = rows.y - start + scroll.pos;
            let candidates = initial_host_focus_candidates(Section::System, false, None, Some(tab));
            focus.end(&candidates, tab.tab_id());
            scroll_body(&body, &focus, &mut scroll, layout.viewport, height, 0.0, true);
        });
        assert_eq!(focus.current, Some(if dir.is_some() { refresh } else { tab.tab_id() }));
        assert_eq!(scroll.target, 0.0);
        let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => Some((text, shape.clip_rect)),
            _ => None,
        }).expect("real Refresh devices label");
        let ink = Rect::from_min_size(text.pos, text.galley.size());
        assert!(clip.intersect(layout.viewport).expand(0.5).contains_rect(ink));
        assert!(ink.top() > layout.header_rect.bottom());
        out.textures_delta.clear();
    }
    assert!(initial_host_focus_candidates(Section::System, false, None, None).contains(&qa_id("brightness")));
}

#[cfg(test)]
#[test]
fn w06_qam_draws_each_localized_title_once_without_close() {
    // The nominal-width branch keeps the original 16pt inset. Calibrated
    // wide and compact widths are covered independently below.
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 720.0));
    let layout = rail::compute_qam_layout(screen, 1.0, 1.0, true);
    let ctx = egui::Context::default();
    for tab in STEAM_RAIL_TABS.iter().copied() {
        let mut focus = Focus::default();
        focus.current = Some(tab.tab_id());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut head = clipped_child(ui, layout.panel_rect, layout.bounds);
            focus.begin(&head, None, false);
            assert!(draw_steam_header_and_rail(STEAM_RAIL_TABS, tab, &mut focus, &mut head,
                1.0, layout.content_pane, layout.header_rect, layout.rail_rect,
                true, &SteamSkinPalette::steam_deck_dark(), (0, 0)).is_none());
        });
        let title = tab.title().to_uppercase();
        let mut seen = 0;
        for shape in &out.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                assert_ne!(text.galley.text(), icons::X);
                if text.galley.text() == title.as_str() {
                    seen += 1;
                    assert!((text.pos.x - layout.header_rect.left() - 16.0).abs() < 0.1);
                    let ink = Rect::from_min_size(text.pos, text.galley.size());
                    assert!((ink.center().y - layout.header_rect.center().y).abs() < 0.1);
                    assert_eq!(text.galley.job.sections[0].format.font_id.size, 22.0);
                    assert!(shape.clip_rect.contains_rect(ink));
                }
            }
        }
        assert_eq!(seen, usize::from(tab.paints_outer_qam_header()), "outer heading only for non-Decky tabs");
        assert!(!focus.exists(qa_id("close")));
        out.textures_delta.clear();
    }
}

#[cfg(test)]
#[test]
fn m4_second_slice_host_right_enters_first_real_row_and_scrolls_then_left_returns() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let layout = rail::compute_qam_layout(screen, 1.0, 1.0, true);
    let ctx = egui::Context::default();
    let mut drawer = QuickAccess::new(1.0, Section::System);
    drawer.steam_mode = true;
    let active = drawer.active_steam_tab();
    let tabs = drawer.steam_rail_tabs();
    let ids: Vec<_> = tabs.iter().map(|tab| tab.tab_id()).collect();
    let active_id = active.tab_id();
    let palette = SteamSkinPalette::steam_deck_dark();
    let first = qa_id("quick-dnd");
    let second = qa_id("reorder-controllers");
    let banner_button = qa_id("test-pinned-banner");
    let mut time = 0.0;
    drawer.sections[Section::System.index()].focus.current = Some(active_id);
    drawer.sections[Section::System.index()].scroll.pos = 160.0;
    drawer.sections[Section::System.index()].scroll.target = 160.0;
    let mut frame = |drawer: &mut QuickAccess, move_dir: Option<Dir>, with_page: bool| {
        time += 1.0;
        if let Some(dir) = move_dir {
            drawer.input(&[(Press::Move(dir), false), (Press::A, false)], time);
        }
        let pending = std::mem::take(&mut drawer.pending);
        let section = &mut drawer.sections[Section::System.index()];
        let mut unexpected = false;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() },
            |ui| {
                let mut clip = clipped_child(ui, layout.panel_rect, layout.bounds);
                begin_quick_access_focus(
                    &clip, &mut section.focus, true,
                    rail::RailInput { preferred_entry: &[], visible_tabs: &ids, active_tab: active_id, decky_subpage: false, dir: pending.dir, pressed: pending.press, active: true },
                );
                let tab = draw_steam_header_and_rail(
                    tabs, active, &mut section.focus, &mut clip, 1.0,
                    layout.content_pane, layout.header_rect, layout.rail_rect, true, &palette, (0, 0),
                );
                unexpected |= tab.is_some();
                section.focus.item(&clip, banner_button, layout.header_rect.translate(vec2(2.0, 30.0)), layout.bounds, Place::Bar);
                let viewport = layout.viewport;
                if with_page {
                    let left = viewport.left() + 16.0;
                    let y = viewport.top() + 6.0 - section.scroll.pos;
                    let first_row = Rect::from_min_size(pos2(left, y), vec2(255.0, 48.0));
                    let second_row = first_row.translate(vec2(0.0, 52.0));
                    unexpected |= section.focus.item(&clip, first, first_row, viewport, Place::Page).activated;
                    unexpected |= section.focus.item(&clip, second, second_row, viewport, Place::Page).activated;
                }
                section.focus.end(&[first], active_id);
                scroll_body(&clip, &section.focus, &mut section.scroll, viewport, 1200.0, pending.stick, true);
            },
        );
        out.textures_delta.clear();
        assert!(!unexpected, "a simultaneous A may not activate the new focus");
    };
    frame(&mut drawer, None, true);
    frame(&mut drawer, Some(Dir::Right), true);
    assert_eq!(drawer.active_focus().current, Some(first));
    assert!(drawer.sections[Section::System.index()].scroll.target < 160.0, "scrolled-off first row is revealed");
    frame(&mut drawer, Some(Dir::Left), true);
    assert_eq!(drawer.active_focus().current, Some(active_id));
    frame(&mut drawer, None, false);
    frame(&mut drawer, Some(Dir::Right), false);
    assert_eq!(drawer.active_focus().current, Some(active_id), "empty page cannot jump into Close or a banner");
}

#[cfg(test)]
#[test]
fn m4_second_slice_real_rail_hover_does_not_switch_but_click_still_selects_friends() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let layout = rail::compute_qam_layout(screen, 1.0, 1.0, true);
    let ctx = egui::Context::default();
    let mut drawer = QuickAccess::new(1.0, Section::System);
    drawer.steam_mode = true;
    let current = drawer.active_steam_tab();
    let tabs = drawer.steam_rail_tabs();
    let selection = SteamRailTab::Friends;
    let ids: Vec<_> = tabs.iter().map(|tab| tab.tab_id()).collect();
    let palette = SteamSkinPalette::steam_deck_dark();
    let slot = steam_qam_rail_slots(layout.rail_rect, tabs, 1.0)
        .into_iter().find(|slot| slot.tab == selection).unwrap();
    let pos = slot.rect.center();
    let draw = |focus: &mut Focus, time: f64, events: Vec<egui::Event>| {
        let mut chosen = None;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() },
            |ui| {
                let mut clip = clipped_child(ui, layout.panel_rect, layout.bounds);
                begin_quick_access_focus(&clip, focus, true, rail::RailInput {
                    preferred_entry: &[],
                    visible_tabs: &ids, active_tab: current.tab_id(), decky_subpage: false, dir: None, pressed: false, active: true,
                });
                chosen = draw_steam_header_and_rail(
                    tabs, current, focus, &mut clip, 1.0, layout.content_pane, layout.header_rect, layout.rail_rect, true, &palette, (2, 3),
                );
                focus.end(&[current.tab_id()], current.tab_id());
            },
        );
        out.textures_delta.clear();
        (chosen, ctx.read_response(selection.tab_id()))
    };
    assert!(draw(drawer.active_focus_mut(), 1.0, vec![egui::Event::PointerMoved(pos2(100.0, 100.0))]).0.is_none());
    let (hover, _) = draw(drawer.active_focus_mut(), 1.8, vec![egui::Event::PointerMoved(pos)]);
    assert!(hover.is_none());
    assert_eq!(drawer.active_steam_tab(), current);
    let pointer = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let (pressed, pred) = draw(drawer.active_focus_mut(), 1.84, vec![egui::Event::PointerMoved(pos), pointer(true)]);
    assert!(pressed.is_none());
    assert!(pred.is_some_and(|response| response.is_pointer_button_down_on()), "press is inside the real Friends slot");
    let (clicked, released) = draw(drawer.active_focus_mut(), 1.90, vec![egui::Event::PointerMoved(pos), pointer(false)]);
    assert!(released.is_some_and(|response| response.clicked()), "short release is a real egui click");
    let clicked = clicked.expect("Friends activates on release");
    assert!(clicked == selection);
    drawer.select_steam_tab(clicked);
    assert_eq!(drawer.section, Section::Friends);
}

#[cfg(all(test, target_os = "linux"))]
fn decky_rail_picker_frame(
    drawer: &mut QuickAccess, ctx: &egui::Context, time: f64, active: bool, subpage: bool, row_id: Option<Id>,
) -> bool {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let layout = rail::compute_qam_layout(screen, 1.0, 1.0, true);
    let tabs = drawer.steam_rail_tabs();
    let tab = drawer.active_steam_tab();
    let tab_id = tab.tab_id();
    let body_blocked = drawer.body_input_gate.blocked();
    let mut pending = std::mem::take(&mut drawer.pending);
    if body_blocked { pending.suppress_body_actions(); }
    let active = active && drawer.closing.is_none() && !drawer.protect_decky && !drawer.receipt_text_shield;
    let focus = drawer.active_focus_mut();
    let eligible = decky_rail_entry_focus(active, subpage, &pending, tabs, focus.current);
    let mut action = None;
    let mut plugin_activated = false;
    let mut out = ctx.run_ui(
        egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() },
        |ui| {
            let mut clip = clipped_child(ui, layout.panel_rect, layout.bounds);
            begin_quick_access_focus(&clip, focus, true, rail::RailInput {
                preferred_entry: &[], visible_tabs: visible_rail_ids(tabs.len()), active_tab: tab_id,
                decky_subpage: subpage, dir: pending.dir, pressed: pending.press, active,
            });
            action = draw_steam_header_and_rail_profile(
                tabs, tab, focus, &mut clip, 1.0, layout.content_pane, layout.header_rect,
                layout.rail_rect, active, &SteamSkinPalette::steam_deck_dark(), (0, 0), None, eligible,
            );
            if tab == SteamRailTab::Decky && let Some(row_id) = row_id {
                // Use a real focusable row without starting Loader.
                let row = Rect::from_min_size(layout.viewport.min + vec2(16.0, 16.0), vec2(256.0, 48.0));
                let body_clip = if active && !body_blocked { layout.viewport } else { Rect::NOTHING };
                plugin_activated = focus.item(&clip, row_id, row, body_clip, Place::Page).activated;
            }
            if finish_decky_rail_entry(focus, tab, eligible, pending.enter_decky_body, action).is_none() {
                focus.end(&[tab_id], tab_id);
            }
        },
    );
    out.textures_delta.clear();
    drawer.body_input_gate.presented(tab, true, active, false);
    if let Some(action) = action.filter(|a| a.tab != tab) {
        drawer.apply_steam_rail_selection(action);
    }
    plugin_activated
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn steam_decky_rail_a_enters_selected_or_unselected_picker_without_opening_a_plugin() {
    let rail = SteamRailTab::Decky.tab_id();
    let plugin = qa_id("test-decky-plugin");
    for (start, row) in [(Section::System, plugin), (Section::Decky, plugin), (Section::Decky, qa_id("decky-refresh"))] {
        let ctx = egui::Context::default();
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.steam_mode = true;
        drawer.tabs = SECTIONS;
        drawer.select(start);
        drawer.active_focus_mut().current = Some(rail);
        assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 1.0, true, false, Some(row)));
        drawer.input(&[(Press::A, false)], 2.0);
        assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 2.0, true, false, Some(row)));
        assert_eq!(drawer.section, Section::Decky);
        if start == Section::System {
            assert_eq!(drawer.active_focus().current, Some(rail));
            assert!(drawer.pending.enter_decky_body);
            assert!(!drawer.pending.press);
        }
        assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 3.0, true, false, Some(row)));
        assert_eq!(drawer.active_focus().current, Some(row));
        assert!(!drawer.pending.enter_decky_body);
        drawer.input(&[(Press::A, false)], 4.0);
        assert!(decky_rail_picker_frame(&mut drawer, &ctx, 4.0, true, false, Some(row)));
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn steam_decky_rail_a_respects_empty_hidden_and_protected_frames() {
    let rail = SteamRailTab::Decky.tab_id();
    let plugin = qa_id("test-decky-plugin");
    for cause in ["empty", "hidden rail", "settle", "lost focus", "closing", "editor", "subpage", "move+a"] {
        let ctx = egui::Context::default();
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.steam_mode = true;
        drawer.tabs = if cause == "hidden rail" { &SECTIONS[..Section::Decky.index()] } else { SECTIONS };
        if cause != "hidden rail" {
            drawer.select(Section::Decky);
        }
        drawer.active_focus_mut().current = Some(rail);
        assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 1.0, true, false, None));
        if cause == "closing" {
            drawer.close(1.5);
        }
        if cause == "editor" {
            drawer.receipt_text_shield = true;
        }
        if cause == "move+a" {
            drawer.input(&[(Press::Move(Dir::Down), false)], 2.0);
        }
        drawer.input(&[(Press::A, false)], 2.0);
        let active = !matches!(cause, "settle" | "lost focus");
        let row = (cause != "empty").then_some(plugin);
        assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 2.0, active, cause == "subpage", row), "{cause}");
        assert_ne!(drawer.active_focus().current, Some(plugin), "{cause}");
        if cause == "empty" {
            assert_eq!(drawer.active_focus().current, Some(rail));
            assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 3.0, true, false, Some(plugin)));
            assert_eq!(drawer.active_focus().current, Some(rail));
        } else if cause == "hidden rail" {
            assert_eq!(drawer.section, Section::System);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn steam_decky_rail_focus_handoff_does_not_survive_a_blocked_frame() {
    let rail = SteamRailTab::Decky.tab_id();
    let ctx = egui::Context::default();
    let mut drawer = QuickAccess::new(0.0, Section::System);
    drawer.steam_mode = true;
    drawer.tabs = SECTIONS;
    drawer.active_focus_mut().current = Some(rail);
    assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 1.0, true, false, None));
    drawer.input(&[(Press::A, false)], 2.0);
    assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 2.0, true, false, None));
    assert_eq!(drawer.section, Section::Decky);
    assert!(drawer.pending.enter_decky_body);
    let plugin = Some(qa_id("test-decky-plugin"));
    drawer.protect_decky = true;
    assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 3.0, true, false, plugin));
    assert!(!drawer.pending.enter_decky_body);
    drawer.protect_decky = false;
    assert!(!decky_rail_picker_frame(&mut drawer, &ctx, 4.0, true, false, plugin));
    assert_eq!(drawer.active_focus().current, Some(rail));
}

#[cfg(test)]
#[test]
fn steam_qam_old_close_area_is_inert_and_scrim_still_dismisses() {
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let launcher = Rect::from_min_max(full.min, pos2(full.right(), 680.0));
    for (screen, in_game) in [(launcher, false), (full, true)] {
        let ctx = egui::Context::default();
        let layout = rail::compute_qam_layout(screen, 1.0, 1.0, in_game);
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.steam_mode = true;
        let current = drawer.active_steam_tab();
        let tabs = drawer.steam_rail_tabs();
        let ids: Vec<_> = tabs.iter().map(|tab| tab.tab_id()).collect();
        let palette = SteamSkinPalette::steam_deck_dark();
        let old_pad = steam_skin_panels::QAM_CONTENT_PAD_X.min(layout.content_pane.width() * 0.12);
        let old_close = pos2(layout.header_rect.right() - old_pad * 0.5 - 23.0, layout.header_rect.center().y);
        let scrim = pos2(layout.bounds.left() + 32.0, layout.bounds.center().y);
        assert!(layout.header_rect.contains(old_close));
        assert!(layout.bounds.contains(scrim) && !layout.panel_rect.contains(scrim));

        let draw = |drawer: &mut QuickAccess, time: f64, events: Vec<egui::Event>| {
            let mut outside_clicked = false;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), focused: true, time: Some(time), events, ..Default::default() },
                |ui| {
                    let clicked = draw_steam_qam_panel(ui, layout, &palette, 1.0, 1.0, in_game);
                    outside_clicked |= clicked;
                    if clicked {
                        drawer.dismiss_outside(time, super::handoff::focused(ui.ctx()), false);
                    }
                    let active = drawer.closing.is_none();
                    let focus = drawer.active_focus_mut();
                    let mut clip = clipped_child(ui, layout.panel_rect, layout.panel_rect.intersect(layout.bounds));
                    begin_quick_access_focus(&clip, focus, true, rail::RailInput {
                        preferred_entry: &[],
                        visible_tabs: &ids, active_tab: current.tab_id(), decky_subpage: false,
                        dir: None, pressed: false, active,
                    });
                    assert!(draw_steam_header_and_rail(
                        tabs, current, focus, &mut clip, 1.0, layout.content_pane, layout.header_rect,
                        layout.rail_rect, active, &palette, (0, 0),
                    ).is_none(), "neither click should select a rail tab");
                    focus.end(&[current.tab_id()], current.tab_id());
                    assert!(!focus.exists(qa_id("close")));
                },
            );
            out.textures_delta.clear();
            let painted = |label: &str| out.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label)
            });
            assert!(painted(&current.title().to_uppercase()), "the real Steam header must render");
            assert!(!painted(icons::X), "Steam QAM must not paint a Close glyph");
            assert!(ctx.read_response(qa_id("close")).is_none(), "no Close hitbox");
            let panel_clicked = ctx.read_response(qa_id("panel")).is_some_and(|r| r.clicked());
            (outside_clicked, panel_clicked)
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };

        draw(&mut drawer, 1.0, vec![egui::Event::PointerMoved(old_close)]);
        draw(&mut drawer, 1.02, vec![button(old_close, true)]);
        let (outside, panel) = draw(&mut drawer, 1.04, vec![button(old_close, false)]);
        assert!(panel && !outside, "the former Close location is inert panel space");
        assert!(drawer.closing.is_none());

        draw(&mut drawer, 1.06, vec![egui::Event::PointerMoved(scrim)]);
        draw(&mut drawer, 1.08, vec![button(scrim, true)]);
        let (outside, panel) = draw(&mut drawer, 1.10, vec![button(scrim, false)]);
        assert!(outside && !panel, "a real click outside must hit the scrim only");
        assert_eq!(drawer.closing, Some(1.10));
    }
}

#[cfg(test)]
#[test]
fn w15_qam_real_rail_click_uses_widened_panel_not_the_scrim() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let s = 1.495;
    let qam = rail::compute_qam_layout(screen, s, 1.0, true);
    let ctx = egui::Context::default();
    let mut focus = Focus::default();
    let current = SteamRailTab::Settings;
    let wanted = SteamRailTab::Friends;
    focus.current = Some(current.tab_id());
    let ids: Vec<_> = STEAM_RAIL_TABS.iter().map(|tab| tab.tab_id()).collect();
    let pal = SteamSkinPalette::steam_deck_dark();
    let row_y = steam_qam_rail_slots(qam.rail_rect, STEAM_RAIL_TABS, s)
        .into_iter().find(|slot| slot.tab == wanted).unwrap().rect.center().y;
    // x=1305 is a real rail slot after the correction, but was scrim before.
    let rail_point = pos2(1305.0, row_y);
    let out_point = pos2(1230.0, row_y);
    let mut frame = |time, events| {
        let mut result = (false, None);
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: true, time: Some(time), events,
            ..Default::default()
        }, |ui| {
            let outside = draw_steam_qam_panel(ui, qam, &pal, s, 1.0, true);
            let mut clip = clipped_child(ui, qam.panel_rect, qam.panel_rect.intersect(qam.bounds));
            rail::begin_focus(&clip, &mut focus, rail::RailInput {
                preferred_entry: &[],
                visible_tabs: &ids, active_tab: current.tab_id(), decky_subpage: false,
                dir: None, pressed: false, active: true,
            });
            let clicked = draw_steam_header_and_rail(
                STEAM_RAIL_TABS, current, &mut focus, &mut clip, s, qam.content_pane,
                qam.header_rect, qam.rail_rect, true, &pal, (0, 0),
            );
            focus.end(&[current.tab_id()], current.tab_id());
            result = (outside, clicked);
        });
        output.textures_delta.clear();
        result
    };
    let button = |pos, pressed| egui::Event::PointerButton {
        pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
    };
    frame(1.0, vec![egui::Event::PointerMoved(rail_point)]);
    assert_eq!(frame(1.02, vec![button(rail_point, true)]), (false, None));
    assert_eq!(frame(1.04, vec![button(rail_point, false)]), (false, Some(wanted)));
    frame(1.06, vec![egui::Event::PointerMoved(out_point)]);
    assert_eq!(frame(1.08, vec![button(out_point, true)]), (false, None));
    assert_eq!(frame(1.10, vec![button(out_point, false)]), (true, None));
}

#[cfg(test)]
#[test]
fn w16_qam_title_and_body_insets_follow_local_width_without_breaking_compact_clips() {
    use super::steam_ui::chrome;

    let title_tab = SteamRailTab::Help;
    let title_text = title_tab.title().to_uppercase();
    let palette = SteamSkinPalette::steam_deck_dark();
    for (width, s, expected) in [(1920.0, 1.495, 30.4), (960.0, 1.0, 16.0), (220.0, 2.0, 20.48276)] {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 1080.0));
        let launcher = Rect::from_min_max(
            screen.min, pos2(screen.right(), screen.bottom() - chrome::footer_height(screen, s)),
        );
        let qam = rail::compute_qam_layout(launcher, s, 1.0, false);
        let pad = steam_qam_content_pad(qam.content_pane.width(), s);
        assert!((pad - expected).abs() < 0.01, "{pad} != {expected}");
        assert!(2.0 * pad < qam.content_pane.width());
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut clip = clipped_child(ui, qam.panel_rect, qam.bounds.intersect(qam.panel_rect));
            focus.begin(&clip, None, false);
            draw_steam_header_and_rail(
                STEAM_RAIL_TABS, title_tab, &mut focus, &mut clip, s, qam.content_pane,
                qam.header_rect, qam.rail_rect, true, &palette, (0, 0),
            );
        });
        out.textures_delta.clear();
        let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == title_text => Some((text, shape.clip_rect)),
            _ => None,
        }).expect("a real heading");
        let ink = Rect::from_min_size(text.pos, text.galley.size());
        assert!((ink.left() - qam.content_pane.left() - expected).abs() < 0.01);
        assert!(ink.right() <= qam.content_pane.right() - pad + 0.5);
        assert!(clip.intersect(qam.header_rect).expand(0.5).contains_rect(ink));
    }
}

#[cfg(test)]
#[test]
fn w16_qam_outer_backdrop_is_unified_darkblur_in_launcher_and_transparent_in_game() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let palette = SteamSkinPalette::steam_deck_dark();
    let s = 1.495;
    for ingame in [false, true] {
        for (extent, alpha) in [(0.5, 89), (1.0, 179)] {
            let qam = rail::compute_qam_layout(screen, s, extent, ingame);
            let exposed = Rect::from_min_max(qam.bounds.min, pos2(qam.panel_rect.left().min(qam.bounds.right()), qam.bounds.bottom()));
            let ctx = egui::Context::default();
            let _gl = super::steam_ui::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_steam_qam_outer_backdrop(ui.painter(), qam.bounds, qam.panel_rect.left(), s, extent, ingame, false);
                assert!(!draw_steam_qam_panel(ui, qam, &palette, s, extent, ingame));
            });
            out.textures_delta.clear();
            let rects: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) => Some((rect.rect, rect.fill, shape.clip_rect)),
                _ => None,
            }).collect();
            let callbacks: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Callback(cb) => Some(cb.rect),
                _ => None,
            }).collect();
            // Contrast directly against legacy `paint_qam_veil` (full-bounds rgba(3,3,3,184) /
            // rgba(6,10,14,184)) to prove the unified outer `<BackgroundGlass>` never emits it.
            let mut legacy_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                primitives::paint_qam_veil(&ui.painter().with_clip_rect(qam.bounds), qam.bounds, extent, ingame);
            });
            legacy_out.textures_delta.clear();
            let legacy_fill = legacy_out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.rect == qam.bounds => Some(rect.fill),
                _ => None,
            }).expect("legacy veil emits full-bounds tinted rect");
            assert!(!rects.iter().any(|(_, fill, _)| *fill == legacy_fill),
                "unified QAM outer backdrop must never emit legacy paint_qam_veil fill {legacy_fill:?}");
            if ingame {
                assert!(callbacks.is_empty(), "in-game QAM must be transparent without blur");
                assert!(!rects.iter().any(|(r, _, _)| *r == exposed || *r == qam.bounds),
                    "in-game QAM must not paint an opaque/dimmed backdrop veil");
            } else {
                assert_eq!(callbacks, vec![exposed], "launcher QAM must emit one exposed blur callback");
                assert!(rects.contains(&(exposed, Color32::from_black_alpha(alpha), exposed)),
                    "launcher QAM must paint single pure-black 0.70 dim on exposed rect");
            }
            let visible_panel = qam.visible_panel();
            assert!(rects.contains(&(qam.rail_rect, palette.qam_rail_bg, visible_panel)));
            assert!(rects.contains(&(qam.content_pane, palette.qam_panel_bg, visible_panel)));
        }
    }
}

#[cfg(test)]
#[test]
fn w181_qam_media_fills_native_band_and_dpad_down_reaches_media() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let s = 1.495;
    let qam = rail::compute_qam_layout(screen, s, 1.0, true);
    let ctx = egui::Context::default();
    let palette = SteamSkinPalette::steam_deck_dark();
    let initial = SteamRailTab::Performance;
    let active = initial.tab_id();
    let ids: Vec<_> = STEAM_RAIL_TABS.iter().map(|tab| tab.tab_id()).collect();
    let mut focus = Focus::default();
    focus.current = Some(active);
    let gap = pos2(qam.rail_rect.center().x, 724.0);

    let mut frame = |time, dir, events| {
        let mut clicked = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: true, time: Some(time), events,
            ..Default::default()
        }, |ui| {
            let _ = draw_steam_qam_panel(ui, qam, &palette, s, 1.0, true);
            let mut clip = clipped_child(ui, qam.panel_rect, qam.panel_rect.intersect(qam.bounds));
            rail::begin_focus(&clip, &mut focus, rail::RailInput {
                preferred_entry: &[],
                visible_tabs: &ids, active_tab: active, decky_subpage: false, dir,
                pressed: false, active: true,
            });
            clicked = draw_steam_header_and_rail(
                STEAM_RAIL_TABS, initial, &mut focus, &mut clip, s, qam.content_pane,
                qam.header_rect, qam.rail_rect, true, &palette, (0, 0),
            );
            focus.end(&[active], active);
        });
        out.textures_delta.clear();
        (clicked, focus.current)
    };
    let button = |pressed| egui::Event::PointerButton {
        pos: gap, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
    };
    frame(0.98, None, Vec::new());
    assert_eq!(frame(0.99, Some(Dir::Down), Vec::new()).1, Some(SteamRailTab::Media.tab_id()));
    frame(1.0, None, vec![egui::Event::PointerMoved(gap)]);
    frame(1.02, None, vec![button(true)]);
    assert_eq!(frame(1.04, None, vec![button(false)]).0, Some(SteamRailTab::Media));
    assert_eq!(initial_focus_candidates(Section::Media, false, None), vec![qa_id("browse-soundtracks")]);
}

#[cfg(test)]
#[test]
fn w18_qam_title_galley_scales_locally_and_right_reaches_the_visible_first_row() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let s = 1.495;
    let qam = rail::compute_qam_layout(screen, s, 1.0, true);
    let ctx = egui::Context::default();
    let mut focus = Focus::default();
    let gear = SteamRailTab::Settings;
    let label = gear.title().to_uppercase();
    let ids: Vec<_> = STEAM_RAIL_TABS.iter().map(|tab| tab.tab_id()).collect();
    let readout = qa_id("test-real-header-first-row");
    let pad = steam_qam_content_pad(qam.content_pane.width(), s);
    let row_top = qam_banner_top(qam.viewport.top(), qam.viewport.bottom(), s, true) + 6.0 * s;
    let row = Rect::from_min_max(
        pos2(qam.viewport.left() + pad, row_top),
        pos2(qam.viewport.right() - pad, row_top + SpMetrics::FIELD_ROW_HEIGHT * s),
    );
    assert!(qam.viewport.contains_rect(row));
    assert!(row.top() > qam.header_rect.bottom());
    for (i, dir) in [None, None, Some(Dir::Right)].into_iter().enumerate() {
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(i as f64 + 1.0),
            ..Default::default()
        }, |ui| {
            let mut header = clipped_child(ui, qam.panel_rect, qam.panel_rect.intersect(qam.bounds));
            rail::begin_focus(&header, &mut focus, rail::RailInput {
                preferred_entry: &[],
                visible_tabs: &ids, active_tab: gear.tab_id(), decky_subpage: false, dir,
                pressed: false, active: true,
            });
            assert!(draw_steam_header_and_rail(
                STEAM_RAIL_TABS, gear, &mut focus, &mut header, s, qam.content_pane,
                qam.header_rect, qam.rail_rect, true, &SteamSkinPalette::steam_deck_dark(), (0, 0),
            ).is_none());
            assert!(!focus.item(ui, readout, row, qam.viewport, Place::Page).activated);
            focus.end(&[gear.tab_id()], gear.tab_id());
        });
        out.textures_delta.clear();
        let titles: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => Some((text, shape.clip_rect)),
            _ => None,
        }).collect();
        assert_eq!(titles.len(), 1);
        let (title, clip) = titles[0];
        let ink = Rect::from_min_size(title.pos, title.galley.size());
        assert!((title.galley.job.sections[0].format.font_id.size - 41.8).abs() < 0.01);
        assert!((ink.center().y - (136.8 - super::steam_ui::chrome::header_height(screen, s))).abs() < 0.01);
        assert!(clip.intersect(qam.header_rect).contains_rect(ink));
        assert_eq!(focus.current, Some(if dir.is_some() { readout } else { gear.tab_id() }));
    }
}


#[cfg(test)]
#[test]
fn w18_qam_default_heading_seam_is_quiet_and_high_contrast_keeps_visible_divider() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let s = 1.495;
    let qam = rail::compute_qam_layout(screen, s, 1.0, true);
    let palette = SteamSkinPalette::steam_deck_dark();
    for high_contrast in [false, true] {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut clip = clipped_child(ui, qam.panel_rect, qam.panel_rect.intersect(qam.bounds));
            focus.begin(&clip, None, false);
            draw_steam_header_and_rail(
                STEAM_RAIL_TABS, SteamRailTab::Settings, &mut focus, &mut clip, s, qam.content_pane,
                qam.header_rect, qam.rail_rect, true, &palette, (0, 0),
            );
        });
        out.textures_delta.clear();
        let (points, stroke) = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::LineSegment { points, stroke }
                if (points[0].y - qam.header_rect.bottom()).abs() < 1.0
                    && points[0].y == points[1].y
                    && (points[1].x - points[0].x) > qam.content_pane.width() * 0.8 =>
                Some((*points, *stroke)),
            _ => None,
        }).expect("title-to-content visual boundary");
        if high_contrast {
            let pad = steam_qam_content_pad(qam.content_pane.width(), s);
            assert_eq!(stroke, Stroke::new(s, palette.divider_hairline));
            assert!((points[0].x - qam.content_pane.left() - pad).abs() < 0.01);
            assert!((points[1].x - qam.content_pane.right() + pad).abs() < 0.01);
        } else {
            let ppp = ctx.pixels_per_point();
            assert_eq!(stroke, Stroke::new(1.0 / ppp, Color32::from_rgb(14, 19, 27)));
            assert_eq!(points[0].x, qam.content_pane.left());
            assert_eq!(points[1].x, qam.content_pane.right());
            let physical_y = points[0].y * ppp;
            assert!((physical_y - physical_y.floor() - 0.5).abs() < 0.001);
        }
    }
}

#[cfg(test)]
#[test]
fn decky_review_and_eight_row_preview_show_trailing_notes_at_1080p_150_percent() {
    use super::steam_skin_switch::ActiveSkin;
    let scale = 1.5;
    let screen = Rect::from_min_size(pos2(0., 0.), vec2(1920., 1080.));
    let mut view = rail::compute_qam_layout(screen, scale, 1., true).viewport;
    view.max.y = qam_viewport_bottom(true, view.bottom(), view.top(), view.top(), scale);
    let theme = Theme::daylight();
    for count in [1usize, 8] {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        paint::set_reduced_motion_ctx(&ctx, true);
        let anchor = qa_id("footer-test").with(count - 1);
        let mut section = SectionState::default();
        for frame in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let body = clipped_child(ui, view, view);
                section.focus.begin(&body, None, false);
                section.focus.current = Some(anchor);
                let origin = view.top() - section.scroll.pos;
                let mut rows = DrawerRows {
                    ui: &body, theme: &theme, focus: &mut section.focus, clip: view,
                    span: Rangef::new(view.left() + 18. * scale, view.right() - 18. * scale),
                    y: origin + view.height() - 50. * scale, s: scale,
                    active: true, place: Place::Page, open_style: true,
                };
                for i in 0..count {
                    let _ = rows.button(qa_id("footer-test").with(i), icons::CHECK, "Action", "", false);
                }
                rows.note("This explanation belongs to the last action, not to an invisible focus target.");
                if count == 8 { rows.note("Selected games and eligible local candidates."); }
                let end = rows.y;
                steam_footer_extent(&mut rows, anchor);
                let height = rows.y - origin + STEAM_QAM_BOTTOM_SPACE * scale;
                let footer = take_steam_footer(&ctx);
                assert_eq!(footer, Some((anchor, end)));
                assert!(take_steam_footer(&ctx).is_none());
                section.focus.end(&[anchor], anchor);
                section.reveal_steam_row(view, height, scale, false, footer);
                scroll_body(&body, &section.focus, &mut section.scroll, view, height, 0., true);
                if frame > 0 {
                    assert!(end <= view.bottom() - STEAM_QAM_FADE * scale);
                    assert!(section.focus.focused().unwrap().0.top() >= view.top());
                }
            });
            out.textures_delta.clear();
        }
    }
}

#[cfg(test)]
#[test]
fn last_output_and_scheduler_controls_clear_the_steam_drawer_fade() {
    use super::steam_skin_switch::ActiveSkin;
    for (s, screen_size) in [(0.8, vec2(900.0, 540.0)), (1.5, vec2(1280.0, 800.0))] {
        for key in ["system-output", "perf-cpu-lavd"] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), screen_size);
            let mut view = rail::compute_qam_layout(screen, s, 1.0, true).viewport;
            let pane_bottom = view.bottom();
            view.max.y = qam_viewport_bottom(true, pane_bottom, view.top(), view.top(), s);
            let theme = Theme::daylight();
            let id = qa_id(key);
            let mut section = SectionState::default();
            for frame in 0..3 {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let body = clipped_child(ui, view, view);
                    section.focus.begin(&body, None, false);
                    section.focus.current = Some(id);
                    let origin = view.top() - section.scroll.pos;
                    let mut rows = DrawerRows {
                        ui: &body, theme: &theme, focus: &mut section.focus, clip: view,
                        span: Rangef::new(view.left() + 20.0 * s, view.right() - 20.0 * s),
                        y: origin + view.height() + 120.0 * s, s, active: true, place: Place::Page, open_style: true,
                    };
                    if key == "system-output" {
                        let (tile, whole) = qam_output_geometry(&mut rows);
                        let _ = qam_output_contact(&mut rows, id, tile, whole, true, false);
                    } else {
                        assert_eq!(qa_toggle(&mut rows, Step { item: None, delta: 0 }, id, icons::SLIDERS,
                            t!("LAVD CPU scheduler"), false), None);
                    }
                    let height = rows.y - origin + STEAM_QAM_BOTTOM_SPACE * s;
                    section.focus.end(&[id], id);
                    let (card, place) = section.focus.focused().unwrap();
                    assert!(matches!(place, Place::Page));
                    if frame == 0 {
                        assert!(card.top() >= view.bottom());
                    } else {
                        assert!(card.top() >= view.top());
                        assert!(card.bottom() <= view.bottom() - STEAM_QAM_FADE * s);
                    }
                    section.reveal_steam_row(view, height, s, false, None);
                    scroll_body(&body, &section.focus, &mut section.scroll, view, height, 0.0, true);
                });
                out.textures_delta.clear();
            }
            assert!((view.bottom() - (pane_bottom - 12.0 * s)).abs() < 0.001);
            assert_eq!(qam_viewport_bottom(false, pane_bottom, view.top(), view.top(), s),
                pane_bottom - default_qam_footer(pane_bottom - view.top(), s));
        }
    }
}

#[cfg(test)]
#[test]
fn w52_launcher_performance_previews_gpu_above_footer_and_reveals_whole_switch_on_down() {
    use super::steam_skin_switch::ActiveSkin;
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let body = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
    for (auto_view, pct) in [(true, 100), (false, 100), (true, 150)] {
        let (layout, s) = rail::LauncherQamFrame { full, body, picture_scale: 1.5, auto_view }
            .layout(1.0, pct, false, 1.0);
        let (base, _) = qam_body_viewport(layout.content_pane, body.bottom(), layout.viewport.top(), 0.0, s, true);
        assert_eq!(steam_body_viewport(base, layout, false), layout.viewport);
        let view = steam_body_viewport(base, layout, true);
        assert_eq!(view.bottom(), body.bottom());
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        paint::set_reduced_motion_ctx(&ctx, true);
        let theme = Theme::daylight();
        let gpu = qa_id("perf-manual-gpu");
        let previous = qa_id("perf-profile-tearing");
        let mut drawer = QuickAccess::new(0.0, Section::Performance);
        let state = &mut drawer.sections[Section::Performance.index()];
        state.focus.current = Some(previous);
        for frame in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                let page = clipped_child(ui, view, view);
                state.focus.begin_drawer(&page, (frame == 1).then_some(Dir::Down), false, |_| false, false);
                let origin = view.top() - state.scroll.pos;
                // M3 starts the GPU field 853 physical pixels below the body origin
                // at 1.42x. The disabled half-rate field precedes it without a stop.
                let y = origin + 601.0 * s;
                let prior = Rect::from_min_size(pos2(view.left(), y - 84.0 * s), vec2(view.width(), 42.0 * s));
                state.focus.item(&page, previous, prior, view, Place::Page);
                let pad = steam_skin_panels::QAM_CONTENT_PAD_X * s;
                let mut rows = DrawerRows {
                    ui: &page, theme: &theme, focus: &mut state.focus, clip: view,
                    span: Rangef::new(view.left() + pad, view.right() - pad), y, s,
                    active: true, place: Place::Page, open_style: true,
                };
                assert_eq!(qa_toggle(&mut rows, Step { item: None, delta: 0 }, gpu,
                    icons::CLOCK, "手动 GPU 频率", false), None);
                let height = rows.y - origin + STEAM_QAM_BOTTOM_SPACE * s;
                if frame == 0 && auto_view && pct == 100 {
                    let center = (y + rows.y) * 0.5;
                    assert!(layout.viewport.bottom() < center && center < view.bottom());
                    assert!(rows.y > view.bottom());
                }
                state.focus.end(&[previous], previous);
                if frame > 0 {
                    assert_eq!(state.focus.current, Some(gpu));
                    state.reveal_steam_row(view, height, s, false, None);
                    scroll_body(&page, &state.focus, &mut state.scroll, view, height, 0.0, true);
                }
                if frame == 2 {
                    let row = state.focus.focused().unwrap().0;
                    assert!(row.top() >= view.top());
                    assert!(row.bottom() <= view.bottom() - STEAM_QAM_FADE * s);
                }
            });
            out.textures_delta.clear();
            if frame == 2 || (frame == 0 && auto_view && pct == 100) {
                let (ink, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "手动 GPU 频率" =>
                        Some((shape.shape.visual_bounding_rect(), shape.clip_rect)),
                    _ => None,
                }).expect("GPU label painted");
                assert!(clip.bottom() <= body.bottom() && clip.contains(ink.center()));
                if frame == 2 {
                    assert!(view.contains_rect(ink));
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn plan_a_pinned_qam_fades_keep_focused_edge_rows_readable() {
    use super::steam_skin_switch::ActiveSkin;

    const COUNT: usize = 12;
    for (s, screen_size) in [(1.0, vec2(1280.0, 800.0)), (1.5, vec2(1920.0, 1080.0))] {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), screen_size);
        let layout = rail::compute_qam_layout(screen, s, 1.0, true);
        let pane_bottom = layout.viewport.bottom();
        let banner_top = qam_banner_top(layout.viewport.top(), pane_bottom, s, true);
        let (view, pinned) =
            qam_body_viewport(layout.content_pane, pane_bottom, banner_top, 208.0 * s, s, true);
        assert!(pinned);
        assert!((view.top() - banner_top - 208.0 * s).abs() < 0.01);
        let clip = view.intersect(layout.bounds);
        let theme = Theme::daylight();
        let key = qa_id("plan-a-scroll-fade-row");
        let first = key.with(0usize);
        let last = key.with(COUNT - 1);
        let frame = |state: &mut SectionState, selected: Id| {
            let mut focused = Rect::NOTHING;
            let mut height = 0.0;
            let mut last_end = 0.0;
            let mut pos = 0.0;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let body = clipped_child(ui, view, clip);
                    let pos_before_scroll = state.scroll.pos;
                    pos = pos_before_scroll;
                    state.focus.begin(&body, None, false);
                    state.focus.redirect_direction(selected);
                    let top = view.top() - pos_before_scroll;
                    let mut rows = DrawerRows {
                        ui: &body,
                        theme: &theme,
                        focus: &mut state.focus,
                        clip,
                        span: Rangef::new(view.left() + 24.0 * s, view.right() - 24.0 * s),
                        y: top + 6.0 * s,
                        s,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    for i in 0..COUNT {
                        let rect = rows.next_rect(48.0);
                        let _ = qa_tile(&mut rows, key.with(i), rect);
                        last_end = rect.bottom() - top;
                    }
                    height = rows.y - top + STEAM_QAM_BOTTOM_SPACE * s;
                    focused = state.focus.focused().expect("registered focus").0;
                    paint_steam_qam_scroll_fades(
                        body.painter(),
                        view,
                        pos_before_scroll,
                        height,
                        s,
                        Color32::from_rgb(17, 33, 51),
                        state.focus.focused(),
                    );
                    state.focus.end(&[selected], selected);
                    state.reveal_steam_row(view, height, s, false, None);
                    scroll_body(&body, &state.focus, &mut state.scroll, view, height, 0.0, true);
                },
            );
            out.textures_delta.clear();
            let fades: Vec<_> = out.shapes.iter().filter_map(|shape| {
                if !matches!(&shape.shape, egui::Shape::Mesh(_)) {
                    return None;
                }
                let painted = shape.shape.visual_bounding_rect().intersect(shape.clip_rect);
                painted.is_positive().then_some(painted)
            }).collect();
            assert!(!fades.is_empty(), "the other edge still fades at {pos}");
            for fade in fades {
                assert!(clip.expand(0.01).contains_rect(fade));
                assert!(!fade.intersect(focused).is_positive(), "fade covered focus at {pos}");
            }
            (focused, last_end)
        };

        let mut opened = QuickAccess::new(0.0, Section::Performance);
        let state = &mut opened.sections[Section::Performance.index()];
        let (initial, last_end) = frame(state, first);
        assert!(clip.contains_rect(initial));
        assert_eq!(state.scroll.pos, 0.0);

        let enter_last = last_end - view.height() + 4.0 * s;
        state.scroll.pos = enter_last;
        state.scroll.target = enter_last;
        let (last_in_fade, _) = frame(state, last);
        assert!(clip.contains_rect(last_in_fade));
        assert!(last_in_fade.bottom() > clip.bottom() - STEAM_QAM_FADE * s);
        let (revealed_last, _) = frame(state, last);
        assert!(revealed_last.bottom() <= clip.bottom() - STEAM_QAM_FADE * s);

        // A manually scrolled-off row still clips; selecting the first row
        // again reveals it. At the last few pixels only its fade is masked.
        state.scroll.pos = 32.0 * s;
        state.scroll.target = 32.0 * s;
        let (cropped, _) = frame(state, first);
        assert!(cropped.top() < clip.top() && cropped.intersect(clip).is_positive());
        state.scroll.pos = 4.0 * s;
        state.scroll.target = 4.0 * s;
        let (returning_first, _) = frame(state, first);
        assert!(clip.contains_rect(returning_first));
        assert!(returning_first.top() < clip.top() + STEAM_QAM_FADE * s);
        assert_eq!(state.scroll.pos, 0.0);
        assert_eq!(frame(state, first).0, initial);

        state.scroll.pos = enter_last;
        state.scroll.target = enter_last;
        let _ = frame(state, last);
        assert!(state.scroll.pos > 0.0);

        let mut reopened = QuickAccess::new(1.0, Section::Performance);
        let state = &mut reopened.sections[Section::Performance.index()];
        assert_eq!(frame(state, first).0, initial);
        assert_eq!(state.scroll.pos, 0.0);
    }
}

#[test]
fn steam_performance_reset_at_scroll_bottom_is_visible_and_only_active_for_an_override() {
    use super::steam_skin_switch::ActiveSkin;
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    paint::set_reduced_motion_ctx(&ctx, true);
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let view = Rect::from_min_size(pos2(905.0, 250.0), vec2(350.0, 420.0));
    let id = qa_id("perf-profile-reset");
    let theme = Theme::daylight();
    let mut section = SectionState::default();
    for frame in 0..3 {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let body = clipped_child(ui, view, view);
            section.focus.current = Some(id);
            section.focus.begin(&body, None, false);
            let origin = view.top() - section.scroll.pos;
            let mut rows = DrawerRows {
                ui: &body, theme: &theme, focus: &mut section.focus, clip: view,
                span: Rangef::new(view.left() + 20.0, view.right() - 20.0),
                y: origin + 570.0, s: 1.0, active: true, place: Place::Page, open_style: true,
            };
            let has_override = frame != 2;
            assert!(!qa_perf_reset(&mut rows, has_override), "rendering is not a reset");
            assert_eq!(rows.focus.exists(id), has_override);
            let height = rows.y - origin + STEAM_QAM_BOTTOM_SPACE;
            if has_override {
                let (rect, place) = section.focus.focused().expect("registered reset");
                assert!(matches!(place, Place::Page));
                if frame == 0 {
                    assert!(rect.top() >= view.bottom());
                } else {
                    assert!(view.contains_rect(rect) && rect.bottom() <= view.bottom() - STEAM_QAM_FADE);
                }
                section.reveal_steam_row(view, height, 1.0, false, None);
                scroll_body(&body, &section.focus, &mut section.scroll, view, height, 0.0, true);
            }
        });
        if frame == 2 {
            assert!(out.shapes.iter().any(|entry| matches!(&entry.shape, egui::Shape::Text(t)
                if t.galley.text() == t!("Reset profile"))), "read-only footer remains visible");
        }
        out.textures_delta.clear();
    }
}

#[cfg(test)]
#[test]
fn m4_second_slice_aurora_default_retains_legacy_footer_spacing() {
    assert_eq!(default_qam_footer(600.0, 1.0), 16.0);
    assert_eq!(default_qam_footer(900.0, 1.5), 24.0);
    assert_eq!(default_qam_footer(50.0, 1.0), 5.0);
}

#[cfg(test)]
#[test]
fn steam_drawer_theme_overrides_light_theme_tokens_without_mutating_base() {
    let light = Theme::daylight();
    let snapshot = light.clone();
    let palette = SteamSkinPalette::steam_deck_dark();
    let themed = steam_drawer_theme(&light, &palette);
    assert_eq!(light, snapshot);
    assert!(themed.dark);
    assert_eq!(themed.bg, palette.qam_panel_bg);
    assert_eq!(themed.text, palette.text_primary);
    assert_eq!(themed.text_dim, palette.text_secondary);
    assert_eq!(themed.text_faint, palette.text_section);
}

#[cfg(test)]
#[test]
fn w05_steam_qam_ingame_edge_owns_input_and_leaves_the_exterior_clear() {
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let (layout, s) = rail::compute_calibrated_qam_layout(full, 1.90, 1.0, 100, false, 1.0, true);
    let palette = SteamSkinPalette::steam_deck_dark();
    let ctx = egui::Context::default();
    let draw = |events| {
        let mut outside = false;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(full), focused: true, events, ..Default::default() },
            |ui| {
                paint_steam_qam_outer_backdrop(ui.painter(), layout.bounds, layout.panel_rect.left(), s, 1.0, true, false);
                outside |= draw_steam_qam_panel(ui, layout, &palette, s, 1.0, true);
            },
        );
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|sh| matches!(sh.shape, egui::Shape::Rect(_))));
        assert!(out.shapes.iter().all(|sh| matches!(sh.shape, egui::Shape::Noop)
            || layout.visible_panel().contains_rect(sh.clip_rect)));
        outside
    };
    assert!(!draw(Vec::new()));
    for (x, expect_outside) in [(1300.0, false), (1260.0, false), (1250.0, true)] {
        let pos = pos2(x, 220.0);
        let event = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(!draw(vec![egui::Event::PointerMoved(pos), event(true)]));
        assert_eq!(draw(vec![event(false)]), expect_outside, "x={x}");
    }
}

#[cfg(test)]
#[test]
fn w05_steam_qam_retracts_at_half_physical_pixel_of_the_wide_shell() {
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let at = |extent| rail::compute_calibrated_qam_layout(full, 1.90, 1.0, 100, false, extent, true).0;
    assert!(!steam_qam_retracted(true, at(0.0009), 1.0)); // 0.594px; old width returned true.
    assert!(steam_qam_retracted(true, at(0.0007), 1.0)); // 0.462px.
    assert!(!steam_qam_retracted(true, at(0.0007), 2.0));
    assert!(!steam_qam_retracted(false, at(0.0), 1.0)); // Do not retire opening.
}

#[cfg(test)]
#[test]
fn w05_steam_qam_live_host_selects_native_drawer_but_keeps_standard_launcher() {
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let launcher_body = Rect::from_min_max(pos2(0.0, 40.0 * 1.42), pos2(1920.0, 1080.0 - 41.5 * 1.42));
    for ingame in [false, true] {
        for raw_scale in [1.495_f32, 1.7665, 1.90] {
            let (layout, cal_s) = if ingame {
                rail::compute_calibrated_qam_layout(full, raw_scale, 1.0, 100, false, 1.0, true)
            } else {
                LauncherQamFrame { full, body: launcher_body, picture_scale: raw_scale, auto_view: true }
                    .layout(1.0, 100, false, 1.0)
            };
            if !ingame { assert_eq!(layout.bounds, launcher_body); }
            assert!((cal_s - 1.42).abs() < 0.001, "expected 1.42x, got {cal_s}");
            let (left, width) = if ingame { (1260.0, 660.0) } else { (1428.0, 492.0) };
            assert!((layout.panel_rect.left() - left).abs() < 0.6);
            assert!((layout.panel_rect.width() - width).abs() < 0.6);
            assert_eq!(layout.rail_rect.right(), layout.content_pane.left());
            assert_eq!(layout.content_pane.right(), layout.panel_rect.right());
            if !ingame {
                assert!((layout.divider_x - 1495.4).abs() < 0.6);
                assert!((layout.rail_rect.width() - 67.45).abs() < 0.8);
            }
            assert!(layout.viewport.bottom() < layout.panel_rect.bottom());

            let slots = rail::compute_calibrated_rail_slots(layout.rail_rect, STEAM_RAIL_TABS, cal_s);
            assert_eq!(slots.len(), STEAM_RAIL_TABS.len());
            assert!((slots[0].rect.height() - 64.0 * 1.42).abs() < 0.5);
            assert!(slots.windows(2).all(|w| (w[0].rect.bottom() - w[1].rect.top()).abs() < 0.01));
            assert!(slots.iter().all(|slot| layout.rail_rect.expand(0.01).contains_rect(slot.rect)));

            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            focus.current = Some(SteamRailTab::Settings.tab_id());
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                let mut clip = clipped_child(ui, layout.panel_rect, layout.panel_rect.intersect(layout.bounds));
                focus.begin(&clip, None, false);
                assert!(draw_steam_header_and_rail_calibrated(
                    STEAM_RAIL_TABS,
                    SteamRailTab::Settings,
                    &mut focus,
                    &mut clip,
                    cal_s,
                    layout,
                    true,
                    &SteamSkinPalette::steam_deck_dark(),
                    (0, 0), false,
                    None,
                    false,
                    None,
                )
                .is_none());
            });
            out.textures_delta.clear();
            let title = SteamRailTab::Settings.title();
            let title_shape = out
                .shapes
                .iter()
                .find_map(|sh| match &sh.shape {
                    egui::Shape::Text(text) if text.galley.text() == title => Some(text),
                    _ => None,
                })
                .expect("calibrated QAM title must render");
            assert!(
                (title_shape.galley.job.sections[0].format.font_id.size - 22.0 * 1.42).abs() < 0.1,
                "expected 22 CSS px (~31.24px) title, got {}",
                title_shape.galley.job.sections[0].format.font_id.size
            );
            assert!(
                !out.shapes.iter().any(|sh| matches!(&sh.shape, egui::Shape::Text(t) if t.galley.text() == icons::X)),
                "calibrated Steam QAM must never paint a legacy Close X icon"
            );
        }
    }
}

#[cfg(test)]
#[test]
fn w92_steam_quick_settings_matches_official_4_sections_without_unofficial_clutter_or_plug_icon() {
    use super::steam_skin_switch::ActiveSkin;
    use quick_settings::{QuickSettingsSectionIntent, QuickSettingsSectionsModel};

    assert_eq!(quick_settings::display_scaling_heading_for(i18n::Lang::SimplifiedChinese), "内置屏幕 显示缩放");
    assert_eq!(quick_settings::display_scaling_heading_for(i18n::Lang::English), "Built-in Display Scaling");

    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let launcher = Rect::from_min_max(full.min, pos2(full.right(), 1080.0 - 41.5 * 1.42));
    let (layout, s) = rail::compute_calibrated_qam_layout(launcher, 1.495, 1.0, 100, false, 1.0, false);
    let model = QuickSettingsSectionsModel {
        brightness_pct: Some(47),
        can_set_brightness: true,
        volume_pct: Some(10),
        volume_muted: false,
        can_set_volume: true,
        microphone_pct: Some(77),
        airplane_mode: Some(false),
        wifi_enabled: Some(true),
        bluetooth_enabled: Some(true),
        night_mode: Some(false),
        auto_scale_ui: Some(true),
    };

    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    let mut focus = Focus::default();
    let mut end_y = 0.0;
    let start_y = layout.panel_rect.top() + qam::panel_paint::BODY_TOP_CSS * s;
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
        let body = clipped_child(ui, layout.viewport, layout.viewport);
        focus.begin(&body, None, false);
        let (y_after, intent) = quick_settings::draw_quick_settings_sections(
            &body,
            &mut focus,
            None,
            0,
            layout.content_pane,
            layout.viewport,
            start_y,
            s,
            true,
            false,
            Place::Page,
            &model,
        );
        assert_eq!(intent, None);
        end_y = y_after;
    });
    out.textures_delta.clear();

    assert!(end_y <= layout.viewport.bottom(), "end_y={end_y} exceeded viewport bottom {}", layout.viewport.bottom());
    assert!(layout.panel_rect.bottom() - end_y >= 80.0, "expected ample clearance above footer");

    // Collect every painted text string with its top Y coordinate.
    let mut texts: Vec<(f32, String)> = out
        .shapes
        .iter()
        .filter_map(|sh| match &sh.shape {
            egui::Shape::Text(t) => Some((t.pos.y, t.galley.text().to_owned())),
            _ => None,
        })
        .collect();
    texts.sort_by(|a, b| a.0.total_cmp(&b.0));

    let expected_order = [
        t!("Brightness"),
        t!("Audio"),
        t!("Other"),
        t!("Airplane mode"),
        t!("Wi-Fi"),
        t!("Bluetooth"),
        t!("Night mode"),
        quick_settings::display_scaling_heading(),
        t!("Automatically scale UI"),
    ];
    let rendered_labels: Vec<&str> = texts.iter().map(|(_, s)| s.as_str()).collect();
    assert_eq!(
        rendered_labels,
        expected_order,
        "Steam Quick Settings must strictly match official 4-section labels in exact order"
    );

    // Strictly forbid unofficial clutter, wattage/thermal leaks, hci0, SSH prose, and plug icon!
    for (_, text) in &texts {
        for forbidden in [
            "hci0",
            "3.1 W",
            "°C",
            "SSH",
            "DD426",
            "刷新设备",
            "Refresh devices",
            "蓝牙快速连接",
            "Bluetooth quick connect",
            "电池",
            "Battery",
            "系统",
            "System",
            "47%",
            "10%",
            icons::PLUGS,
        ] {
            assert!(
                !text.contains(forbidden),
                "forbidden unofficial text/icon `{forbidden}` leaked into Steam Quick Settings: `{text}`"
            );
        }
    }

    // Verify Bluetooth vector rune polyline (6 points from `panel_paint::paint_row_icon`) is painted.
    let bt_rune_painted = out.shapes.iter().any(|sh| match &sh.shape {
        egui::Shape::Path(path) => path.points.len() == 6 && !path.closed,
        _ => false,
    });
    assert!(bt_rune_painted, "Bluetooth row must paint standard 6-point vector Bluetooth rune");

    // All 8 controls are registered; only the 3 sliders are steppable (so Left on toggles returns to rail).
    for key in ["brightness", "volume", "microphone", "system-airplane", "system-wifi", "system-bluetooth", "night-mode", "auto-scale-ui"] {
        assert!(focus.exists(qa_id(key)), "control `{key}` must be focusable");
    }
    for key in ["brightness", "volume", "microphone"] {
        assert!(focus.was_steppable(qa_id(key)), "slider `{key}` must be steppable");
    }
    for key in ["system-airplane", "system-wifi", "system-bluetooth", "night-mode", "auto-scale-ui"] {
        assert!(!focus.was_steppable(qa_id(key)), "toggle `{key}` must not trap Left navigation");
    }

    // Verify slider stepping and toggle intents on the exact 8 official controls.
    for (focused_key, step, press, expected) in [
        ("brightness", Step { item: Some(qa_id("brightness")), delta: 1 }, false, Some(QuickSettingsSectionIntent::SetBrightness(52))),
        ("volume", Step { item: Some(qa_id("volume")), delta: -1 }, false, Some(QuickSettingsSectionIntent::SetVolume(5))),
        ("microphone", Step { item: Some(qa_id("microphone")), delta: 1 }, false, Some(QuickSettingsSectionIntent::SetMicrophone(82))),
        ("system-airplane", Step { item: None, delta: 0 }, true, Some(QuickSettingsSectionIntent::ToggleAirplaneMode(true))),
        ("system-wifi", Step { item: None, delta: 0 }, true, Some(QuickSettingsSectionIntent::ToggleWifi(false))),
        ("system-bluetooth", Step { item: None, delta: 0 }, true, Some(QuickSettingsSectionIntent::ToggleBluetooth(false))),
        ("night-mode", Step { item: None, delta: 0 }, true, Some(QuickSettingsSectionIntent::ToggleNightMode)),
        ("auto-scale-ui", Step { item: None, delta: 0 }, true, Some(QuickSettingsSectionIntent::ToggleAutoScaleUi)),
    ] {
        let mut f_state = Focus::default();
        let mut got = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            let body = clipped_child(ui, layout.viewport, layout.viewport);
            f_state.current = Some(qa_id(focused_key));
            f_state.begin(&body, None, press);
            let (_, intent) = quick_settings::draw_quick_settings_sections(
                &body,
                &mut f_state,
                step.item,
                step.delta,
                layout.content_pane,
                layout.viewport,
                start_y,
                s,
                true,
                false,
                Place::Page,
                &model,
            );
            got = intent;
        });
        out.textures_delta.clear();
        assert_eq!(got, expected, "unexpected action for `{focused_key}`");
    }
}

#[cfg(test)]
#[test]
fn w92_steam_airplane_and_wifi_ssh_guard_protects_radios_silently() {
    assert!(!steam_radio_toggle_allowed(true, true), "disabling Wi-Fi while SSH active must be blocked");
    assert!(steam_radio_toggle_allowed(false, true), "restoring/enabling Wi-Fi while SSH active is allowed");
    assert!(steam_radio_toggle_allowed(true, false), "disabling Wi-Fi without SSH is allowed");
    assert!(steam_radio_toggle_allowed(false, false));
}

#[cfg(all(test,target_os="linux"))]
#[test]
fn w52_decky_update_dot_reaches_both_calibrated_rail_painters_only_on_decky(){
    let ctx=egui::Context::default();
    ui::install_fonts(&ctx);
    let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1080.0));
    for pct in [100,125,142,150]{
        let (layout,s)=rail::compute_calibrated_qam_layout(screen,1.0,1.0,pct,false,1.0,true);
        let slot=rail::compute_calibrated_rail_slots(layout.rail_rect,STEAM_RAIL_TABS,s)
            .into_iter().find(|slot|slot.tab==SteamRailTab::Decky).unwrap().rect;
        for scaled in [false,true]{
            for marker in [false,true]{
                let mut focus=Focus::default();
                focus.current=Some(SteamRailTab::Help.tab_id());
                let mut tweens=[None;STEAM_RAIL_TABS_WITH_VOICE.len()];
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    let mut clip=clipped_child(ui,layout.panel_rect,layout.panel_rect.intersect(layout.bounds));
                    focus.begin(&clip,None,false);
                    let mut paint=QamRailIconPaint{tweens:&mut tweens,
                        frame:QamRailIconFrame{now:1.0,frame:ctx.cumulative_frame_nr(),epoch:1,animate:true},wake_after:None};
                    let _=draw_steam_header_and_rail_calibrated(STEAM_RAIL_TABS,SteamRailTab::Help,
                        &mut focus,&mut clip,s,layout,true,&SteamSkinPalette::steam_deck_dark(),(0,0),
                        marker,None,false,scaled.then_some(&mut paint));
                });
                out.textures_delta.clear();
                let dots:Vec<_>=out.shapes.iter().filter_map(|shape|match &shape.shape{
                    egui::Shape::Circle(c) if c.fill==qam::panel_paint::QamPalette::PLUGIN_DOT_ORANGE=>Some(c),
                    _=>None,
                }).collect();
                assert_eq!(dots.len(),if marker{1}else{0},"scaled={scaled} pct={pct}");
                if let Some(dot)=dots.first(){
                    assert!(slot.contains_rect(Rect::from_center_size(dot.center,vec2(2.0*dot.radius,2.0*dot.radius))));
                    assert!(dot.center.x>slot.center().x&&dot.center.y<slot.center().y);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w92_steam_decky_tab_hides_duplicate_outer_header_and_reclaims_top_space() {
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let launcher = Rect::from_min_max(full.min, pos2(full.right(), 1080.0 - 41.5 * 1.42));
    let (layout, cal_s) = rail::compute_calibrated_qam_layout(launcher, 1.495, 1.0, 100, false, 1.0, false);

    for stock_tab in [
        SteamRailTab::Notifications,
        SteamRailTab::Friends,
        SteamRailTab::Settings,
        SteamRailTab::Performance,
        SteamRailTab::Media,
        SteamRailTab::Help,
    ] {
        assert!(!steam_tab_hides_outer_header(stock_tab));
        assert_eq!(steam_calibrated_viewport_top(layout, stock_tab), layout.viewport.top());
    }

    #[cfg(target_os = "linux")]
    {
        assert!(steam_tab_hides_outer_header(SteamRailTab::Decky));
        assert_eq!(
            steam_calibrated_viewport_top(layout, SteamRailTab::Decky),
            layout.content_pane.top(),
            "Decky tab must reclaim outer header band for its own compact 48px bar"
        );
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        focus.current = Some(SteamRailTab::Decky.tab_id());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            let mut clip = clipped_child(ui, layout.panel_rect, layout.panel_rect.intersect(layout.bounds));
            focus.begin(&clip, None, false);
            assert!(draw_steam_header_and_rail_calibrated(
                STEAM_RAIL_TABS,
                SteamRailTab::Decky,
                &mut focus,
                &mut clip,
                cal_s,
                layout,
                true,
                &SteamSkinPalette::steam_deck_dark(),
                (0, 0), false,
                None,
                false,
                None,
            )
            .is_none());
        });
        out.textures_delta.clear();
        let has_outer_decky_title = out.shapes.iter().any(|sh| {
            matches!(&sh.shape, egui::Shape::Text(t) if t.galley.text().eq_ignore_ascii_case("decky"))
        });
        assert!(
            !has_outer_decky_title,
            "calibrated QAM shell must not paint a duplicate outer DECKY title above Decky's 48px bar"
        );
    }
    let _ = cal_s;
}

#[cfg(test)]
#[test]
fn w52_root_drawer_glass_direct_swap_keeps_real_paint_without_moving_panel_or_reusing_stale_scope() {
    use super::menu::{self, DrawerEdge::{Left, Right}, RootGlassScope};
    use super::steam_ui::main_menu::{self, MainMenuModel, MainMenuRoute, MainMenuScope};
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    for s in [1.0_f32, 1.5] {
        let ctx = egui::Context::default();
        let _gl = super::steam_ui::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
        let body = Rect::from_min_max(pos2(0.0, 40.0*s), pos2(1920.0, 1080.0-40.0*s));
        let scope = RootGlassScope { owner: 17, login: 2, page: 3, playing: None, playing_revision: 5,
            screen: full, body, picture_scale: s, ppp: 1.0, text_scale: 100, high_contrast: false };
        let model = MainMenuModel { active_route: MainMenuRoute::Home, running_game: None, settings_update_pending: false };
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut selection = main_menu::MainMenuSelection::default();
        let palette = SteamSkinPalette::steam_deck_dark();
        let mut draw = |side: menu::DrawerEdge, switch: Option<(menu::DrawerEdge, menu::DrawerEdge)>,
                        scope: RootGlassScope, panel: f32, now: f64, closing: Option<f64>, instant: bool, visible: bool| {
            let mut sigmas = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), focused: true, ..Default::default() }, |ui| {
                menu::begin_root_glass(ui.ctx(), Some((scope, side)), switch);
                menu::root_glass_motion(ui.ctx(), side, 1.0, now, closing, 0.30, instant);
                if !visible { return; }
                if side == Left {
                    focus.begin_drawer(ui, None, false, |_| false, true);
                    let _ = main_menu::draw_with_shortcut(&mut focus, &mut scroll, &mut selection,
                        MainMenuScope::default(), ui, full, s, panel, 0.0, false, false, false, false,
                        &model, None, None, Some(body), scope.high_contrast);
                } else {
                    let (layout, scale) = LauncherQamFrame { full, body, picture_scale: s, auto_view: false }
                        .layout(1.0, 100, scope.high_contrast, panel);
                    assert_eq!(scale, s);
                    // The production QAM uses the actual moving panel edge; a
                    // zero extent must expose the whole body, not a wider pane.
                    let p = ui.painter().with_clip_rect(full);
                    paint_steam_qam_outer_backdrop(&p, layout.bounds, layout.panel_rect.left(), s, panel, false, scope.high_contrast);
                    let _ = draw_steam_qam_panel(ui, layout, &palette, s, panel, false);
                }
                sigmas = super::steam_ui::modal_backdrop_gl::take_test_glass_sigmas(ui.ctx());
                assert!(super::steam_ui::modal_backdrop_gl::take_test_glass_sigmas(ui.ctx()).is_empty());
            });
            out.textures_delta.clear();
            let callbacks: Vec<Rect> = out.shapes.iter().filter_map(|sh| match &sh.shape {
                egui::Shape::Callback(cb) => Some(cb.rect), _ => None,
            }).collect();
            let body_mask = out.shapes.iter().filter_map(|sh| match &sh.shape {
                egui::Shape::Rect(r) if r.rect.top() == body.top() && r.rect.bottom() == body.bottom()
                    && r.fill.r() == 0 && r.fill.g() == 0 && r.fill.b() == 0 && r.fill.a() > 0 => Some(r.fill.a()),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(callbacks.len(), sigmas.len(), "actual admitted callbacks must match the painted output");
            (callbacks, body_mask, sigmas)
        };
        let (left, mask, sigmas) = draw(Left, None, scope, 0.4, 1.0, None, false, true);
        assert!(!sigmas.is_empty() && sigmas.iter().all(|x| (*x - 8.0*s*0.4).abs() < 0.001));
        let alpha = (255.0 * 0.70 * 0.4_f32).round() as u8;
        assert_eq!(mask, vec![alpha]);
        assert!(left[0].left() > body.left());
        let (right, mask, sigmas) = draw(Right, Some((Left, Right)), scope, 0.0, 1.1, None, false, true);
        // Preserve the independently calibrated right 6 CSS point token.
        // P2 sigma unification is separate; the normalized prior strength is continuous.
        assert!(!sigmas.is_empty() && sigmas.iter().all(|x| (*x - 6.0*s*0.4).abs() < 0.001));
        assert_eq!(mask, vec![alpha], "first right frame must match the actual prior paint");
        assert_eq!(right[0], body, "new panel still starts fully retracted");
        assert!(right.iter().skip(1).all(|r| !r.intersect(body).is_positive()));
        let (_, mask, sigmas) = draw(Right, None, scope, 1.0, 1.5, None, false, true);
        assert_eq!(mask, vec![179]);
        assert!(!sigmas.is_empty() && sigmas.iter().all(|x| (*x - 6.0*s).abs() < 0.001));
        let (left, mask, sigmas) = draw(Left, Some((Right, Left)), scope, 0.0, 1.6, None, false, true);
        assert!(!sigmas.is_empty() && sigmas.iter().all(|x| (*x - 8.0*s).abs() < 0.001));
        assert_eq!(mask, vec![179], "steady right-to-left must not flash clear");
        assert_eq!(left[0], body);
        let (_, closing, _) = draw(Left, None, scope, 0.35, 1.8, Some(1.7), false, true);
        assert_eq!(closing.len(), 1);
        assert!(closing[0] > 0 && closing[0] < 179);
        let (_, reopened, _) = draw(Left, None, scope, 0.35, 1.9, None, false, true);
        assert_eq!(reopened, closing, "same-side reversal starts at actual previous glass");
        // A changed login, skipped actual paint, or no explicit swap cannot
        // transfer that old amount to a new zero-edge drawer.
        let changed = RootGlassScope { login: 9, ..scope };
        let (callbacks, mask, _) = draw(Right, Some((Left, Right)), changed, 0.0, 2.0, None, false, true);
        assert!(callbacks.is_empty() && mask.is_empty());
        let (_, mask, _) = draw(Right, None, changed, 1.0, 2.1, None, false, true);
        assert_eq!(mask, vec![179]);
        let _ = draw(Right, None, changed, 1.0, 2.2, None, false, false);
        let (callbacks, mask, _) = draw(Left, Some((Right, Left)), changed, 0.0, 2.3, None, false, true);
        assert!(callbacks.is_empty() && mask.is_empty());
        let _ = draw(Left, None, changed, 1.0, 2.4, None, false, true);
        let (callbacks, mask, _) = draw(Right, None, changed, 0.0, 2.5, None, false, true);
        assert!(callbacks.is_empty() && mask.is_empty());
        let (_, mask, _) = draw(Right, None, changed, 1.0, 2.6, None, true, true);
        assert_eq!(mask, vec![179], "reduced motion stays instant");
        let (_, mask, _) = draw(Left, Some((Right, Left)), changed, 1.0, 2.7, None, true, true);
        assert_eq!(mask, vec![179]);
        let contrast = RootGlassScope { high_contrast: true, ..changed };
        let (callbacks, mask, _) = draw(Right, Some((Left, Right)), contrast, 0.0, 2.8, None, false, true);
        assert!(callbacks.is_empty() && mask.is_empty(), "contrast/geometry state may not inherit");
    }
}

#[cfg(test)]
#[test]
fn sh2_qam_outer_backdrop_is_identical_across_all_tabs_and_decoupled_from_decky_live_hc() {
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let launcher = Rect::from_min_max(full.min, pos2(full.right(), 1080.0 - 41.5 * 1.42));
    let (layout, s) = rail::compute_calibrated_qam_layout(launcher, 1.495, 1.0, 100, false, 1.0, false);
    let exposed = Rect::from_min_max(layout.bounds.min, pos2(layout.panel_rect.left(), layout.bounds.bottom()));
    // The W49 shared launcher glass now reserves the actual full-width
    // root footer separately, with the same pre-glass sample. It must be
    // adjacent to (never overlap or double-dim) the exposed body.
    let footer = Rect::from_min_max(pos2(full.left(), layout.bounds.bottom()), full.max);
    assert!(footer.is_positive() && !footer.intersect(exposed).is_positive());
    let palette = SteamSkinPalette::steam_deck_dark();

    // 1. All visible QAM tabs (6 stock on Windows; all 7 including Decky on Linux) share the
    //    exact same outer `<BackgroundGlass>` blur callback + single 0.70 pure-black dim veil,
    //    and `aurora_decky_live_high_contrast` must NEVER disable the blur gate.
    for live_hc_noise in [false, true] {
        let mut per_tab_signatures = Vec::new();
        for &tab in STEAM_RAIL_TABS {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let _gl = super::steam_ui::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), live_hc_noise));
            let mut focus = Focus::default();
            focus.current = Some(tab.tab_id());
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                paint_steam_qam_outer_backdrop(
                    ui.painter(),
                    layout.bounds,
                    layout.panel_rect.left(),
                    s,
                    1.0,
                    false,
                    false,
                );
                let _ = draw_steam_qam_panel(ui, layout, &palette, s, 1.0, false);
                let mut clip = clipped_child(ui, layout.panel_rect, layout.panel_rect.intersect(layout.bounds));
                focus.begin(&clip, None, false);
                let _ = draw_steam_header_and_rail_calibrated(
                    STEAM_RAIL_TABS,
                    tab,
                    &mut focus,
                    &mut clip,
                    s,
                    layout,
                    true,
                    &palette,
                    (0, 0), false,
                    None,
                    false,
                    None,
                );
            });
            out.textures_delta.clear();
            let cb_rects: Vec<Rect> = out
                .shapes
                .iter()
                .filter_map(|sh| match &sh.shape {
                    egui::Shape::Callback(cb) => Some(cb.rect),
                    _ => None,
                })
                .collect();
            let dim_rects: Vec<(Rect, Color32)> = out
                .shapes
                .iter()
                .filter_map(|sh| match &sh.shape {
                    egui::Shape::Rect(r) if r.rect == exposed || r.rect == footer => Some((r.rect, r.fill)),
                    _ => None,
                })
                .collect();
            assert_eq!(cb_rects, vec![exposed, footer],
                "tab={tab:?} live_hc={live_hc_noise} must emit one body and one disjoint footer callback");
            assert_eq!(
                dim_rects,
                vec![(exposed, Color32::from_black_alpha(179)), (footer, Color32::from_black_alpha(179))],
                "tab={tab:?} must emit exactly ONE pure-black 0.70 dim per disjoint aperture (no redundant veil)"
            );
            for region in [exposed, footer] {
                let cb = out.shapes.iter().position(|sh| matches!(&sh.shape, egui::Shape::Callback(c) if c.rect == region)).unwrap();
                let veil = out.shapes.iter().position(|sh| matches!(&sh.shape,
                    egui::Shape::Rect(r) if r.rect == region && r.fill == Color32::from_black_alpha(179))).unwrap();
                assert!(cb < veil, "sample must precede its own dim, tab={tab:?}");
            }
            assert!(
                !out.shapes.iter().any(|sh| matches!(&sh.shape,
                    egui::Shape::Rect(r) if r.fill == Color32::from_rgba_unmultiplied(3, 3, 3, 184))),
                "legacy gray veil rgba(3,3,3,184) must never be painted on tab={tab:?}"
            );
            per_tab_signatures.push((cb_rects, dim_rects));
        }
        assert!(
            per_tab_signatures.windows(2).all(|w| w[0] == w[1]),
            "every QAM tab must emit identical outer BackgroundGlass blur + dim"
        );
    }

    // 2. Real `accessibility.high_contrast == true` suppresses only the blur callback while
    //    preserving the exact single 0.70 pure-black dim fallback.
    let ctx_hc = egui::Context::default();
    let _gl_hc = super::steam_ui::modal_backdrop_gl::PowerBackdrop::new(&ctx_hc, true);
    let mut out_hc = ctx_hc.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
        paint_steam_qam_outer_backdrop(ui.painter(), layout.bounds, layout.panel_rect.left(), s, 1.0, false, true);
    });
    out_hc.textures_delta.clear();
    assert!(!out_hc.shapes.iter().any(|sh| matches!(sh.shape, egui::Shape::Callback(_))),
        "accessibility.high_contrast must suppress blur callback");
    assert_eq!(
        out_hc.shapes.iter().filter(|sh| matches!(&sh.shape,
            egui::Shape::Rect(r) if r.rect == exposed && r.fill == Color32::from_black_alpha(179))).count(),
        1,
        "accessibility.high_contrast must keep single 0.70 pure-black dim fallback"
    );
    assert!(!out_hc.shapes.iter().any(|sh| matches!(&sh.shape,
        egui::Shape::Rect(r) if r.rect == footer && r.fill == Color32::from_black_alpha(179))),
        "opaque high-contrast footer must not gain a second backdrop");

    // 3. In-game QAM is strictly `transparent` (zero blur, zero dim veil).
    let ctx_game = egui::Context::default();
    let _gl_game = super::steam_ui::modal_backdrop_gl::PowerBackdrop::new(&ctx_game, true);
    let mut out_game = ctx_game.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
        paint_steam_qam_outer_backdrop(ui.painter(), layout.bounds, layout.panel_rect.left(), s, 1.0, true, false);
    });
    out_game.textures_delta.clear();
    assert!(out_game.shapes.is_empty(), "in-game QAM backdrop must be transparent");
}

#[cfg(test)]
#[test]
fn sh2_qam_has_zero_legacy_tab_split_stock_exclusion_or_redundant_decky_header() {
    // Source-hygiene invariants: zero per-tab notification split and zero stock exclusion of Decky.
    let src = include_str!("quick_access.rs");
    let split_ident = ["d02", "_notification"].concat();
    let stock_exclusion = ["let stock = matches!(drawer.", "active_steam_tab()"].concat();
    assert!(!src.contains(&split_ident), "quick_access.rs must not contain per-tab notification blur split");
    assert!(!src.contains(&stock_exclusion), "quick_access.rs must not exclude Decky from stock Gap12/rail styling");

    // Uniform Gap12 activation & rail color across all Steam tabs (zero jump on Decky).
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let launcher = Rect::from_min_max(full.min, pos2(full.right(), 1080.0 - 41.5 * 1.42));
    let (layout, s) = rail::compute_calibrated_qam_layout(launcher, 1.495, 1.0, 100, false, 1.0, false);
    assert!(Gap12::for_surface(full, launcher, 1.0, s, true).is_some());

    // All 6 Valve tabs paint outer header; Decky suppresses the giant outer DECKY heading
    // so it never stacks above Decky's 48px compact root header / plugin back bar.
    for &tab in STEAM_RAIL_TABS {
        #[cfg(target_os = "linux")]
        let expected_outer_header = tab != SteamRailTab::Decky;
        #[cfg(not(target_os = "linux"))]
        let expected_outer_header = true;
        assert_eq!(tab.paints_outer_qam_header(), expected_outer_header, "tab={tab:?}");

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        focus.current = Some(tab.tab_id());
        let mut out_cal = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            let mut clip = clipped_child(ui, layout.panel_rect, layout.panel_rect.intersect(layout.bounds));
            focus.begin(&clip, None, false);
            let _ = draw_steam_header_and_rail_calibrated(
                STEAM_RAIL_TABS,
                tab,
                &mut focus,
                &mut clip,
                s,
                layout,
                true,
                &SteamSkinPalette::steam_deck_dark(),
                (0, 0), false,
                None,
                false,
                None,
            );
        });
        out_cal.textures_delta.clear();
        let cal_has_title = out_cal.shapes.iter().any(|sh| matches!(&sh.shape,
            egui::Shape::Text(t) if t.galley.text().eq_ignore_ascii_case(tab.title())));
        assert_eq!(cal_has_title, expected_outer_header, "calibrated header mismatch for {tab:?}");

        let mut focus_prof = Focus::default();
        focus_prof.current = Some(tab.tab_id());
        let mut out_prof = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            let mut clip = clipped_child(ui, layout.panel_rect, layout.panel_rect.intersect(layout.bounds));
            focus_prof.begin(&clip, None, false);
            let _ = draw_steam_header_and_rail_profile(
                STEAM_RAIL_TABS,
                tab,
                &mut focus_prof,
                &mut clip,
                s,
                layout.content_pane,
                layout.header_rect,
                layout.rail_rect,
                true,
                &SteamSkinPalette::steam_deck_dark(),
                (0, 0),
                Gap12::for_surface(full, launcher, 1.0, s, true),
                None,
            );
        });
        out_prof.textures_delta.clear();
        let prof_has_title = out_prof.shapes.iter().any(|sh| matches!(&sh.shape,
            egui::Shape::Text(t) if t.galley.text().eq_ignore_ascii_case(tab.title())));
        assert_eq!(prof_has_title, expected_outer_header, "profile header mismatch for {tab:?}");
    }
}

#[cfg(test)]
#[test]
fn w105_decky_sticky_header_dpad_down_up_and_scroll_reveal() {
    let ctx = egui::Context::default();
    let s = 1.42_f32;
    let viewport = Rect::from_min_size(pos2(1495.0, 56.0), vec2(425.0, 964.0));
    let header_h = 44.0 * s;
    let header_total = 48.0 * s;
    let rail_ids = visible_rail_ids(STEAM_RAIL_TABS.len());
    let back_id = qa_id("decky-manage-back");
    let refresh_id = qa_id("decky-manage-refresh");
    let grants_id = qa_id("decky-manage-grants");
    let sort_id = qa_id("decky-manage-sort");
    let plugin_ids: Vec<Id> = (0..9).map(|i| qa_id("decky-manage-item").with(i)).collect();
    let mut expected_order = vec![back_id, refresh_id, grants_id, sort_id];
    expected_order.extend(plugin_ids.iter().copied());

    let mut state = SectionState::default();
    state.focus.current = Some(back_id);
    let mut time = 1.0_f64;

    let step_frame = |state: &mut SectionState, time: &mut f64, dir: Option<Dir>| {
        *time += 0.05;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))),
                time: Some(*time),
                ..Default::default()
            },
            |ui| {
                let _ = begin_quick_access_focus(
                    ui,
                    &mut state.focus,
                    true,
                    rail::RailInput {
                        preferred_entry: &[],
                        visible_tabs: rail_ids,
                        active_tab: rail_ids[rail_ids.len() - 1],
                        decky_subpage: true,
                        dir,
                        pressed: false,
                        active: true,
                    },
                );
                for (idx, &tab_id) in rail_ids.iter().enumerate() {
                    let r = Rect::from_min_size(pos2(1428.0, 100.0 + idx as f32 * 91.0), vec2(67.0, 91.0));
                    let _ = state.focus.item(ui, tab_id, r, viewport, Place::Bar);
                }
                let unpinned_top = viewport.top() - state.scroll.pos;
                let header_y = unpinned_top.max(viewport.top());
                let header_bottom = header_y + header_total;
                let back_rect = Rect::from_min_size(pos2(viewport.left() + 16.0, header_y), vec2(40.0 * s, header_h));
                let _ = state.focus.item(ui, back_id, back_rect, viewport, Place::Page);
                record_steam_sticky_header(ui.ctx(), header_bottom, unpinned_top, vec![back_id]);

                let body_clip = Rect::from_min_max(pos2(viewport.left(), header_bottom), viewport.max);
                let mut y = unpinned_top + header_total;
                for &id in &[refresh_id, grants_id, sort_id] {
                    let rect = Rect::from_min_size(pos2(viewport.left() + 16.0, y), vec2(viewport.width() - 32.0, 56.0 * s));
                    let _ = state.focus.item(ui, id, rect, body_clip, Place::Page);
                    y = rect.bottom() + 10.0 * s;
                }
                for &id in &plugin_ids {
                    let rect = Rect::from_min_size(pos2(viewport.left() + 16.0, y), vec2(viewport.width() - 32.0, 82.0 * s));
                    let _ = state.focus.item(ui, id, rect, body_clip, Place::Page);
                    y = rect.bottom() + 10.0 * s;
                }
                let height = y - unpinned_top + STEAM_QAM_BOTTOM_SPACE * s;
                state.focus.end(&[back_id], back_id);
                let sticky = take_steam_sticky_header(ui.ctx());
                state.reveal_steam_row_with_sticky_header(viewport, height, s, false, None, sticky.as_ref());
                scroll_body_with_follow(ui, &state.focus, &mut state.scroll, viewport, height, 0.0, true, sticky.is_none());
            },
        );
        out.textures_delta.clear();
    };

    // Frame 0: seed focus item registration while focused on sticky header BACK.
    step_frame(&mut state, &mut time, None);
    assert_eq!(state.focus.current, Some(back_id));

    // Walk DPAD_DOWN from sticky header BACK through every management button and plugin row.
    for &expected in &expected_order[1..] {
        step_frame(&mut state, &mut time, Some(Dir::Down));
        assert_eq!(state.focus.current, Some(expected), "DPAD_DOWN must reach {expected:?}");
    }
    assert!(state.scroll.target > 100.0, "deep plugin rows must scroll down: target={}", state.scroll.target);

    // Jump scroll deeply (even beyond viewport height) and verify DPAD_UP returns cleanly:
    // 1. Refresh row right below sticky header reveals target == 0.0 (zero header clipping).
    // 2. Sticky header BACK reveals target == 0.0 (follow_drawer never fights pinned header).
    state.scroll.pos = state.scroll.target;
    for &expected in expected_order[..expected_order.len() - 1].iter().rev() {
        step_frame(&mut state, &mut time, Some(Dir::Up));
        assert_eq!(state.focus.current, Some(expected), "DPAD_UP must return to {expected:?}");
        if expected == refresh_id {
            assert!(
                state.scroll.target <= 0.5,
                "first body row below sticky header must scroll to top (target={})",
                state.scroll.target
            );
        }
    }
    assert_eq!(state.focus.current, Some(back_id));
    assert!(
        state.scroll.target <= 0.5,
        "sticky header BACK must scroll cleanly to top (target={})",
        state.scroll.target
    );

    // Even if scroll.pos > viewport.height() when BACK is focused, scroll.target stays pinned at 0.0.
    state.scroll.pos = viewport.height() + 250.0;
    state.scroll.target = state.scroll.pos;
    step_frame(&mut state, &mut time, None);
    assert!(
        state.scroll.target <= 0.5,
        "pinned sticky header BACK at deep scroll must target 0.0, got {}",
        state.scroll.target
    );
}

#[cfg(test)]
#[test]
fn w10_k7_microphone_unknown_mute_never_becomes_an_action() {
    assert_eq!(observed_mic_mute(Some("current-source"), None), None);
    assert_eq!(observed_mic_mute(None, Some(true)), None);
    assert_eq!(observed_mic_mute(Some(""), Some(false)), None);
    assert_eq!(observed_mic_mute(Some("current-source"), Some(true)), Some(("current-source", true)));
    assert_eq!(observed_mic_mute(Some("current-source"), Some(false)), Some(("current-source", false)));
    let mut shown = None;
    // A known mute is independent from the known gain, including real 0.
    assert_eq!(resolve_microphone_pct(&mut shown, Some(0), true), Some(0));
    assert_eq!(resolve_microphone_pct(&mut shown, Some(42), true), Some(42));
    assert_eq!(resolve_microphone_pct(&mut shown, None, true), None);
}

#[cfg(test)]
#[test]
fn w105_qam_mic_level_never_fabricates_77_and_tracks_live_provider_state() {
    use super::steam_skin_switch::ActiveSkin;
    use quick_settings::QuickSettingsSectionsModel;

    // 1. Fresh QuickAccess drawer must NOT fabricate hardcoded 77%.
    let mut drawer = QuickAccess::new(0.0, Section::System);
    assert_eq!(drawer.mic_level_pct, None);
    assert_ne!(drawer.mic_level_pct, Some(77));

    // The independent mute state never fabricates a gain, and a stale gain
    // from another source or a prior write must not survive missing readback.
    assert_eq!(resolve_microphone_pct(&mut drawer.mic_level_pct, None, false), None);
    assert_eq!(resolve_microphone_pct(&mut drawer.mic_level_pct, Some(64), true), Some(64));
    assert_eq!(resolve_microphone_pct(&mut drawer.mic_level_pct, Some(135), true), Some(100));
    assert_eq!(resolve_microphone_pct(&mut drawer.mic_level_pct, None, true), None);
    assert_eq!(drawer.mic_level_pct, None);
    assert_eq!(resolve_microphone_pct(&mut drawer.mic_level_pct, Some(64), false), Some(64));

    // 7. Quick Settings 4-section layout renders cleanly with microphone_pct == None.
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
    let launcher = Rect::from_min_max(full.min, pos2(full.right(), 1080.0 - 41.5 * 1.42));
    let (layout, s) = rail::compute_calibrated_qam_layout(launcher, 1.495, 1.0, 100, false, 1.0, false);
    let model = QuickSettingsSectionsModel {
        brightness_pct: Some(50),
        can_set_brightness: true,
        volume_pct: Some(35),
        volume_muted: false,
        can_set_volume: true,
        microphone_pct: None,
        airplane_mode: Some(false),
        wifi_enabled: Some(true),
        bluetooth_enabled: Some(false),
        night_mode: Some(false),
        auto_scale_ui: Some(true),
    };
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    let mut focus = Focus::default();
    let mut end_y = 0.0;
    let start_y = layout.panel_rect.top() + qam::panel_paint::BODY_TOP_CSS * s;
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
        let body = clipped_child(ui, layout.viewport, layout.viewport);
        focus.begin(&body, None, false);
        let (y_after, intent) = quick_settings::draw_quick_settings_sections(
            &body,
            &mut focus,
            None,
            0,
            layout.content_pane,
            layout.viewport,
            start_y,
            s,
            true,
            false,
            Place::Page,
            &model,
        );
        assert_eq!(intent, None);
        end_y = y_after;
    });
    out.textures_delta.clear();
    assert!(end_y <= layout.viewport.bottom(), "end_y={end_y} must stay inside viewport");
    assert!(!focus.exists(qa_id("microphone")), "unavailable mic must not render fake slider");
    for key in ["brightness", "volume", "system-airplane", "system-wifi", "system-bluetooth", "night-mode", "auto-scale-ui"] {
        assert!(focus.exists(qa_id(key)), "remaining control `{key}` must stay focusable");
    }
}
