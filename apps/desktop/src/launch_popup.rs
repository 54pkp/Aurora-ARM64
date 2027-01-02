//! The small "Launching <game>…" window Steam shows when a game is started
//! from outside the main window (desktop shortcut, steam:// link, tray).

use crate::app::SteamApp;
use crate::bigpicture::input::Press;
use crate::bigpicture::nav_sound::{self, Cue, PlaybackPolicy};
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_skin_modals::SteamModalPalette;
use crate::bigpicture::steam_ui::{
    chrome::{self, FooterPrompt},
    game_menus::{SteamGlyphFamily as GlyphFamily, active_pad_swap_face_ink},
    glyphs::SteamGlyph,
    modals::zoo,
};
#[cfg(test)]
use crate::bigpicture::steam_ui::modal_backdrop_gl;
use client::Command;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Sense, Stroke, StrokeKind, pos2, vec2};
use i18n::t;
use model::{AppId, art};
use ui::{icons, widgets as w};

// LaunchMode immediately precedes one GameLaunching. The historical
// State::launch_modes cache must not disable cancellation on the next run.
#[derive(Default)]
pub(crate) struct LaunchProgress {
    next_steam: Option<AppId>,
    current: Option<(AppId, Preparation)>,
    // For the private Odin/Sway path, bind the producer's explicit
    // LaunchMode -> GameLaunching pair to one visible popup instance.
    window_mode: Option<PendingWindowStart>,
    window_start: Option<PendingWindowStart>,
    reconnect: Option<LocalPlay>,
    verified_play: Option<(model::SteamId, AppId, u64)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    abort_ticket: Option<(PendingWindowStart, client::LaunchScope, client::LaunchAbortTicket)>,
    progress_modal_owner: Option<u64>,
    scoped_popup: Option<ScopedPopup>,
    // Shared by detail CTA and progress-card B. One attempt per real
    // owner/login/app/turn, even if the card is covered or recreated.
    cancel_submission: CancelSubmission,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    copy_retries: Vec<CopyRetry>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    retry_notices: Vec<RetryNotice>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    detached_window_mode: Option<(PendingWindowStart, client::LaunchScope)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    detached_window_start: Option<(PendingWindowStart, client::LaunchScope)>,
}

// The native Retry attempt is independent of the rendered failure slot.
// A replacement same-AppID popup cannot acquire the earlier attempt.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RetryIdentity {
    owner: model::SteamId,
    epoch: u64,
    app: AppId,
    attempt: u64,
    instance: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl RetryIdentity {
    fn visible(self, instance: u64, app: AppId, attempt: u64) -> bool {
        self.instance == instance && self.app == app && self.attempt == attempt
    }
    fn current(self, owner: model::SteamId, epoch: u64) -> bool {
        self.owner != 0 && self.epoch != 0 && self.owner == owner && self.epoch == epoch
    }
    fn superseded_by(self, popup: Option<&LaunchPopup>) -> bool {
        // An old detached retry may finish while a new launch/failure stage
        // owns the screen. Its receipt is still processed, not projected as
        // a result of the new attempt or painted over that newer stage.
        popup.is_some_and(|p| p.instance != self.instance)
    }

    fn owns_turn(self, accepted: client::LaunchScope, actual: &client::LaunchScope) -> bool {
        self.current(actual.owner, actual.login_epoch) && self.app == actual.app_id
            && accepted.same_turn(actual)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetryAdmission {
    Waiting,
    Accepted(client::LaunchScope),
    Rejected(CopyAdmissionFailure),
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl RetryAdmission {
    /// Expiry is only lack of confirmation. An actual accepted worker can
    /// prepare longer than the admission ticket's 15-second window.
    fn failure(self, expired: bool) -> Option<CopyAdmissionFailure> {
        match self {
            Self::Rejected(reason) => Some(reason),
            Self::Waiting if expired => Some(CopyAdmissionFailure::Unconfirmed),
            _ => None,
        }
    }
    fn accepted(self) -> Option<client::LaunchScope> {
        match self { Self::Accepted(scope) => Some(scope), _ => None }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct CopyRetry {
    key: RetryIdentity,
    ticket: client::LaunchCopyTicket,
    admission: RetryAdmission,
    expiry_reported: bool,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl CopyRetry {
    fn visible(&self, popup: Option<&LaunchPopup>) -> bool {
        popup.is_some_and(|p|
            p.copy_pending.as_ref().map(|(t,_)| t)
                .or_else(|| p.copy_origin.as_ref().and_then(|(t,s)| s.is_some().then_some(t)))
                .is_some_and(|t| self.key.visible(p.instance,p.app_id,t.attempt())
                    && t.same_attempt(&self.ticket)))
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct RetryNotice {
    key: RetryIdentity,
    title: &'static str,
    text: String,
}

/// Native drawer handoff is bound to the actor's live preparation turn and
/// the particular visible popup, never merely to a game's AppID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LaunchMenuTicket {
    owner: model::SteamId,
    epoch: u64,
    app: AppId,
    turn: u64,
    instance: u64,
    playing_revision: u64,
}

impl LaunchMenuTicket {
    pub(crate) fn popup_instance(self) -> u64 { self.instance }
}

#[cfg(test)]
impl LaunchMenuTicket {
    pub(crate) fn fixture() -> Self {
        Self { owner: 7, epoch: 2, app: 42, turn: 3, instance: 5, playing_revision: 9 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchMenuTarget { Guide, QuickAccess }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScopedPopup {
    owner: model::SteamId,
    epoch: u64,
    app: AppId,
    turn: u64,
    instance: u64,
}

impl ScopedPopup {
    fn matches(self, owner: model::SteamId, epoch: u64, app: AppId, turn: u64, instance: u64) -> bool {
        self.owner == owner && self.epoch == epoch && self.app == app
            && self.turn == turn && self.instance == instance
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingWindowStart {
    app_id: AppId,
    account: model::SteamId,
    playing_revision: u64,
    popup_instance: u64,
    local_observer: bool,
}

impl PendingWindowStart {
    fn matches(self, state: &client::State, popup: Option<&LaunchPopup>) -> bool {
        state.steam_id == self.account
            && state.playing_revision == self.playing_revision
            && popup.is_some_and(|p| p.app_id == self.app_id
                && p.instance == self.popup_instance && matches!(p.stage, Stage::Launching))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartReceipt {
    VerifiedGameWindow,
    TransportResumed,
    MatchedExternalStart,
    Unmatched,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalPlay {
    Pending(PendingWindowStart),
    Playing(model::SteamId, AppId, u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preparation {
    Pending,
    Local,
    Steam,
}

impl LaunchProgress {
    // A transport renewal may keep an existing launch, never create one.
    // A playing tuple by itself cannot grant navigation: nested::start still
    // requires the original verified GameStarted and the live Sway scene.
    fn local_play(&self, state: &client::State, popup: Option<&LaunchPopup>) -> Option<LocalPlay> {
        if state.phase != client::state::Phase::LoggedIn || state.steam_id == 0
            || state.account.is_empty() || state.account == "demo"
        {
            return None;
        }
        match (state.launching, state.playing) {
            (Some(id), None) => self.window_start
                .filter(|b| id != 0 && b.app_id == id && b.local_observer && b.matches(state, popup))
                .map(LocalPlay::Pending),
            (None, Some(id)) if id != 0 && self.verified_play == Some((state.steam_id, id, state.playing_revision)) =>
                Some(LocalPlay::Playing(state.steam_id, id, state.playing_revision)),
            _ => None,
        }
    }

    /// Observe the exact client FIFO event *before* applying it to State.
    /// Only the local Aurora/NoSteam launch route in the real private Odin
    /// session uses Probe::wait -> LaunchUpdate::Started -> confirm_play;
    /// desktop, official Steam and headless starts are not that witness.
    pub(crate) fn observe_window_start(
        &mut self, event: &client::Event, state: &client::State, popup: Option<&LaunchPopup>,
    ) -> StartReceipt {
        use client::{Event, LaunchMode};
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // Transfer an already observed exact mode/start witness if its
            // own Retry card was dismissed. Do not transfer another popup's.
            if let Some(scope) = state.launch_scope
                && let Some(index) = self.tracked_turn(&scope)
                && !self.copy_retries[index].visible(popup) {
                let key = self.copy_retries[index].key;
                if let Some(b) = self.window_mode.filter(|b| b.popup_instance == key.instance
                    && b.account == key.owner && b.app_id == key.app) {
                    self.detached_window_mode = Some((b,scope));
                }
                if let Some(b) = self.window_start.filter(|b| b.popup_instance == key.instance
                    && b.account == key.owner && b.app_id == key.app) {
                    self.detached_window_start = Some((b,scope));
                }
            }
            let actual = |(b,scope): &(PendingWindowStart,client::LaunchScope)| {
                b.account==state.steam_id && b.playing_revision==state.playing_revision
                    && state.phase==client::state::Phase::LoggedIn
                    && scope.owner==state.steam_id && scope.login_epoch==state.launch_epoch
                    && state.launch_scope.as_ref().is_some_and(|live|live.same_turn(scope))
            };
            self.detached_window_mode=self.detached_window_mode.filter(actual);
            self.detached_window_start=self.detached_window_start.filter(actual);
        }
        self.window_mode = self.window_mode.filter(|b| b.matches(state, popup));
        self.window_start = self.window_start.filter(|b| b.matches(state, popup));
        // session::reconnected emits Link(Online), then LoggedIn on the same
        // FIFO. Consume this edge once, even if another event intervenes.
        let reconnect = self.reconnect.take();
        if matches!(event, Event::Link(client::Link::Online))
            && matches!(state.link, client::Link::Reconnecting { .. })
        {
            self.reconnect = self.local_play(state, popup);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.abort_ticket.as_ref().is_some_and(|(b, scope, _)| Some(*b) != self.window_start
            || !state.accepts_pending_launch_cancel(scope))
            || matches!(event, Event::LaunchMode { .. } | Event::GameLaunching { .. } | Event::GameStarted { .. }) {
            self.abort_ticket = None;
        }
        match event {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::LaunchAbortReady(ticket) => {
                self.abort_ticket = self.window_start
                    .filter(|b| b.local_observer && ticket.matches(b.app_id, b.account))
                    .and_then(|b| {
                        let original = popup?.native_cancel_scope(self, state)?;
                        Some((b, original, ticket.clone()))
                    });
            }
            Event::LaunchMode { app_id, mode } => {
                self.window_start = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    self.detached_window_mode=None;
                    self.detached_window_start=None;
                    if let Some(scope)=state.launch_scope.filter(|s|s.app_id==*app_id)
                        && let Some(index)=self.tracked_turn(&scope)
                        && !self.copy_retries[index].visible(popup) {
                        let key=self.copy_retries[index].key;
                        self.window_mode=None;
                        self.detached_window_mode=Some((PendingWindowStart {
                            app_id:*app_id,account:key.owner,playing_revision:state.playing_revision,
                            popup_instance:key.instance,
                            local_observer:matches!(mode,LaunchMode::Aurora|LaunchMode::NoSteam { .. }),
                        },scope));
                        return StartReceipt::Unmatched;
                    }
                }
                self.window_mode = popup.filter(|p| p.app_id == *app_id
                    && matches!(p.stage, Stage::Launching)
                    && state.steam_id != 0 && state.playing != Some(*app_id))
                    .filter(|p| {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        { p.copy_pending.is_none() && p.copy_origin.as_ref().is_none_or(|(_,scope)|
                            scope.as_ref().is_some_and(|scope|state.launch_scope.as_ref()
                                .is_some_and(|actual|actual.same_turn(scope)))) }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        { let _=p; true }
                    })
                    .map(|p| PendingWindowStart {
                        app_id: *app_id,
                        account: state.steam_id,
                        playing_revision: state.playing_revision,
                        popup_instance: p.instance,
                        local_observer: matches!(mode, LaunchMode::Aurora | LaunchMode::NoSteam { .. }),
                    });
            }
            Event::GameLaunching { app_id } => {
                // Preparation alone emits GameLaunching too. It is not a
                // window-confirming local route until an explicit mode arrives.
                if self.window_mode.is_some_and(|b|b.app_id==*app_id) {
                    self.window_start=self.window_mode.take();
                }else{
                    self.window_start=self.window_start.filter(|b|b.app_id!=*app_id);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.detached_window_mode.is_some_and(|(b,_)|b.app_id==*app_id) {
                    self.detached_window_start=self.detached_window_mode.take();
                }else{
                    self.detached_window_start=self.detached_window_start.filter(|(b,_)|b.app_id!=*app_id);
                }
            }
            Event::GameStarted { app_id } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    self.detached_window_mode=None;
                    if let Some((b,scope))=self.detached_window_start.take()
                        && b.app_id==*app_id && state.playing!=Some(*app_id)
                        && state.launch_scope.as_ref().is_some_and(|actual|
                            actual.same_turn(&scope) && (state.launching==Some(*app_id)
                                || state.matches_applied_launch_outcome(actual,&client::LaunchOutcome::Started))) {
                        // The real game may start after Back. Only grant its
                        // actual local window witness if doing so cannot
                        // retire a newer popup for this same AppID.
                        let newer_same_app=popup.is_some_and(|p|p.app_id==*app_id && p.instance!=b.popup_instance);
                        return if newer_same_app { StartReceipt::Unmatched }
                            else if b.local_observer { StartReceipt::VerifiedGameWindow }
                            else { StartReceipt::MatchedExternalStart };
                    }
                }
                // eb1e02a6 emits exact Scoped Started before its GameStarted
                // witness and retires State.launching. Preserve the original
                // window binding only for that same applied turn and instance.
                let scoped_started = self.scoped_popup.zip(popup).is_some_and(|(b, p)| {
                    state.launch_scope.as_ref().is_some_and(|scope| scope.app_id == *app_id
                        && b.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, p.instance)
                        && state.matches_applied_launch_outcome(scope, &client::LaunchOutcome::Started))
                });
                self.window_mode = None;
                let matched = self.window_start.filter(|b| b.app_id == *app_id
                    && (state.launching == Some(*app_id) || scoped_started) && state.playing != Some(*app_id));
                if matched.is_some() {
                    self.window_start = None;
                    self.scoped_popup = None;
                }
                return match matched {
                    Some(b) if b.local_observer => StartReceipt::VerifiedGameWindow,
                    Some(_) => StartReceipt::MatchedExternalStart,
                    None => StartReceipt::Unmatched,
                };
            }
            Event::GameStopped { app_id } => {
                // A stop for a previous game must not consume an unrelated
                // launch's explicit mode or verified-window witness.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if state.pending_launch_cancel_scope(*app_id).is_some() {
                    return StartReceipt::Unmatched;
                }
                self.window_start = self.window_start.filter(|b| b.app_id != *app_id);
                self.window_mode = self.window_mode.filter(|b| b.app_id != *app_id);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    self.detached_window_mode = self.detached_window_mode.filter(|(b,_)| b.app_id != *app_id);
                    self.detached_window_start = self.detached_window_start.filter(|(b,_)| b.app_id != *app_id);
                }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Event::LaunchCancelled { app_id } => {
                // The legacy AppID-only acknowledgement cannot retire a newer
                // live scoped preparation. The exact terminal already owns
                // retirement in observe_scoped; unrelated targets stay intact.
                if state.pending_launch_cancel_scope(*app_id).is_some() {
                    return StartReceipt::Unmatched;
                }
                self.window_start = self.window_start.filter(|b| b.app_id != *app_id);
                self.window_mode = self.window_mode.filter(|b| b.app_id != *app_id);
                self.detached_window_mode = self.detached_window_mode.filter(|(b,_)| b.app_id != *app_id);
                self.detached_window_start = self.detached_window_start.filter(|(b,_)| b.app_id != *app_id);
            }
            Event::LoggedIn { steam_id, account }
                if state.online() && *steam_id == state.steam_id && account == &state.account
                    && reconnect.is_some() && reconnect == self.local_play(state, popup) =>
            {
                return StartReceipt::TransportResumed;
            }
            Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::LoginFailed(_)
            | Event::LoginCancelled | Event::ConnectionError { .. } => {
                self.window_mode = None;
                self.window_start = None;
                self.progress_modal_owner = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { self.detached_window_mode=None; self.detached_window_start=None; }
            }
            // An unrelated service error is not evidence that this launch ended.
            Event::Error(_) => {}
            Event::LaunchScoped { .. } => {}
            Event::AntiCheatWarning { .. } | Event::SteamHandoffRequested { .. } => {
                self.window_mode = None;
                self.window_start = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { self.detached_window_mode=None; self.detached_window_start=None; }
            }
            _ => {
                self.window_mode = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { self.detached_window_mode=None; }
            }
        }
        StartReceipt::Unmatched
    }

    /// The last rendered composite modal flag can be cleared early only if
    /// this exact progress popup actually owned it (not consent/failure/exit).
    pub(crate) fn record_progress_modal(&mut self, popup: Option<&LaunchPopup>, owns: bool) {
        self.progress_modal_owner = if owns { popup.map(|p| p.instance) } else { None };
    }

    pub(crate) fn take_owned_progress_modal(&mut self, popup: &LaunchPopup) -> bool {
        if self.progress_modal_owner != Some(popup.instance) {
            return false;
        }
        self.progress_modal_owner = None;
        true
    }

    pub(crate) fn observe(&mut self, event: &client::Event, state: &client::State, receipt: StartReceipt) {
        use client::{Event, LaunchMode};
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.remember_retry_receipt(state);
        if receipt == StartReceipt::TransportResumed {
            return;
        }
        let launching = state.launching;
        if matches!(event, Event::GameStarted { .. }) {
            self.verified_play = state.playing.filter(|_| receipt == StartReceipt::VerifiedGameWindow)
                .map(|id| (state.steam_id, id, state.playing_revision));
        } else if matches!(event, Event::LaunchMode { .. } | Event::GameLaunching { .. }) || state.playing.is_none() {
            self.verified_play = None;
        }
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

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn track_retry(&mut self, state: &client::State, instance: u64, ticket: client::LaunchCopyTicket) {
        if !copy_owner_valid(state, &ticket) { return; }
        let key = RetryIdentity { owner: state.steam_id, epoch: state.launch_epoch,
            app: ticket.app_id(), attempt: ticket.attempt(), instance };
        if !self.copy_retries.iter().any(|r| r.ticket.same_attempt(&ticket)) {
            self.copy_retries.push(CopyRetry { key, ticket, admission: RetryAdmission::Waiting,
                expiry_reported: false });
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn remember_retry_receipt(&mut self, state: &client::State) {
        self.copy_retries.retain(|r| copy_owner_valid(state, &r.ticket));
        self.retry_notices.retain(|n| n.key.current(state.steam_id,state.launch_epoch)
            && state.phase==client::state::Phase::LoggedIn && state.account!="demo");
        let Some(receipt) = state.launch_copy_receipt.as_ref() else { return; };
        if let Some(track) = self.copy_retries.iter_mut().find(|r| r.ticket.same_attempt(&receipt.ticket)
            && r.admission == RetryAdmission::Waiting) {
            track.admission = match receipt.status {
                client::LaunchCopyStatus::Accepted(scope)
                    if track.key.current(scope.owner,scope.login_epoch)
                        && scope.app_id == track.key.app && scope.turn != 0 => RetryAdmission::Accepted(scope),
                client::LaunchCopyStatus::Accepted(_) => return,
                client::LaunchCopyStatus::Rejected => RetryAdmission::Rejected(CopyAdmissionFailure::Unavailable),
                client::LaunchCopyStatus::RejectedOtherDeviceBusy =>
                    RetryAdmission::Rejected(CopyAdmissionFailure::OtherDeviceBusy),
            };
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn tracked_turn(&self, scope: &client::LaunchScope) -> Option<usize> {
        self.copy_retries.iter().position(|r| r.admission.accepted().is_some_and(|accepted|
            r.key.owns_turn(accepted,scope)))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn retry_terminal(&mut self, index: usize, outcome: &client::LaunchOutcome, visible: bool) {
        let r = self.copy_retries.remove(index);
        if visible { return; }
        if matches!(outcome, client::LaunchOutcome::Cancelled) {
            self.retry_notices.push(RetryNotice { key:r.key, title:t!("Launch cancelled"), text:String::new() });
        } else if let Some(text) = scoped_failure_copy(outcome) {
            self.retry_notices.push(RetryNotice { key:r.key, title:t!("Launch failed"), text:text.to_owned() });
        }
        // A worker Started receipt alone never grants success or foreground.
        // HeldCloudReview keeps the actual independent cloud sheet authoritative.
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn settle_detached_retries(&mut self, popup: Option<&LaunchPopup>, state: &client::State) {
        self.remember_retry_receipt(state);
        let mut i = 0;
        while i < self.copy_retries.len() {
            let r = &self.copy_retries[i];
            if r.visible(popup) { i += 1; continue; }
            if let Some(scope) = r.admission.accepted() {
                if let Some(actual) = state.launch_scope.as_ref().filter(|actual| scope.same_turn(actual))
                    && let Some(outcome) = state.launch_outcome.as_ref().filter(|o| o.terminal())
                    && state.matches_applied_launch_outcome(actual,outcome) {
                    self.retry_terminal(i,outcome,false);
                    continue;
                }
                if r.ticket.expired() && !r.expiry_reported
                    && state.launch_scope.as_ref().is_none_or(|actual|!scope.same_turn(actual)) {
                    // Receipt alone did not prove a current preparation, or
                    // an intervening turn replaced it. Do not guess success.
                    self.retry_notices.push(RetryNotice { key:r.key, title:t!("Launch request"),
                        text:CopyAdmissionFailure::Unconfirmed.message().to_owned() });
                    self.copy_retries[i].expiry_reported=true;
                }
            } else if let Some(failure) = r.admission.failure(r.ticket.expired()) {
                if failure != CopyAdmissionFailure::Unconfirmed || !r.expiry_reported {
                    self.retry_notices.push(RetryNotice { key:r.key,
                        title: if failure == CopyAdmissionFailure::Unconfirmed { t!("Launch request") } else { t!("Launch failed") },
                        text:failure.message().to_owned() });
                }
                if failure == CopyAdmissionFailure::Unconfirmed {
                    // Keep exact ticket for an actual late admission/rejection;
                    // an elapsed UI deadline is not worker termination.
                    self.copy_retries[i].expiry_reported=true;
                } else {
                    self.copy_retries.remove(i);
                    continue;
                }
            }
            i += 1;
        }
    }

    // Compute feedback and modal ownership while this exact terminal still
    // has its original card. Clean unverified exit and DRM handoff share
    // Cancelled as retirement, but are not user cancellation requests.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn scoped_cancel_ui(
        &self, popup: Option<&LaunchPopup>, state: &client::State, scope: &client::LaunchScope,
    ) -> Option<(Option<LaunchDismissNotice>, bool)> {
        if !state.matches_applied_launch_outcome(scope, &client::LaunchOutcome::Cancelled) {
            return None;
        }
        let p = popup.filter(|p| p.app_id == scope.app_id && matches!(p.stage, Stage::Launching))?;
        let binding = self.scoped_popup.filter(|b|
            b.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, p.instance))?;
        let notice = matches!(p.cancel_request, CancelRequest::Sent(_) | CancelRequest::TimedOut)
            .then(|| {
                if self.window_start.is_some_and(|w| w.account == scope.owner
                    && w.app_id == scope.app_id && w.popup_instance == binding.instance
                    && w.local_observer) {
                    LaunchDismissNotice::CancelledPending
                } else {
                    LaunchDismissNotice::Cancelled
                }
            });
        Some((notice, self.progress_modal_owner == Some(p.instance)))
    }

    pub(crate) fn observe_scoped(
        &mut self, popup: &mut Option<LaunchPopup>, state: &client::State,
        scope: &client::LaunchScope, outcome: &client::LaunchOutcome, now: f64,
    ) -> Option<bool> {
        if !state.matches_applied_launch_outcome(scope, outcome) { return None; }
        if matches!(outcome, client::LaunchOutcome::Failed(_) | client::LaunchOutcome::CloudFailed(_)
            | client::LaunchOutcome::Cancelled) {
            // The new actor terminal is already scoped and applied. Retire
            // only that exact window/abort witness, never an AppID-only old
            // receipt or the unverified window of a replacement popup.
            if let Some(binding) = self.scoped_popup.filter(|b|
                b.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, b.instance)) {
                let belongs = |w: &PendingWindowStart| w.account == scope.owner
                    && w.app_id == scope.app_id && w.popup_instance == binding.instance;
                self.window_start = self.window_start.filter(|w| !belongs(w));
                self.window_mode = self.window_mode.filter(|w| !belongs(w));
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                self.detached_window_start = self.detached_window_start.filter(|(_, old)| !old.same_turn(scope));
                self.detached_window_mode = self.detached_window_mode.filter(|(_, old)| !old.same_turn(scope));
                if self.abort_ticket.as_ref().is_some_and(|(_, old, _)| old.same_turn(scope)) {
                    self.abort_ticket = None;
                }
            }
        }
        // Only an applied actor event can establish a selected-copy turn.
        // A receipt is not a success, a window witness, or a cloud choice.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.remember_retry_receipt(state);
            if let Some(index) = self.tracked_turn(scope)
                && !self.copy_retries[index].visible(popup.as_ref()) {
                if outcome.terminal() { self.retry_terminal(index,outcome,false); }
                return None; // never let an old, hidden attempt adopt a newer popup
            }
            let _ = settle_selected_copy(self, popup, state, now, Some(*scope));
            if let Some(index) = self.tracked_turn(scope)
                && outcome.terminal() {
                let visible = self.copy_retries[index].visible(popup.as_ref());
                self.retry_terminal(index,outcome,visible);
                if !visible { return None; }
            }
        }
        if matches!(outcome, client::LaunchOutcome::Begun)
            && let Some(previous) = popup.as_ref().filter(|p|
                p.app_id == scope.app_id && matches!(p.stage, Stage::Failed { .. })
                    && p.failed_cloud_pending.as_ref().is_some_and(|ticket| ticket.admitted_for(scope)))
        {
            // Only this actor-confirmed continuation can replace the old
            // terminal card. It receives a fresh instance and no old gestures.
            #[allow(unused_mut)]
            let mut next = LaunchPopup::new(previous.app_id, previous.name.clone(), now);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { next.copy_origin = previous.copy_origin.as_ref().map(|(copy, _)| (copy.clone(), Some(*scope))); }
            *popup = Some(next);
        }
        let p = popup.as_mut().filter(|p| p.app_id == scope.app_id)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if p.copy_pending.is_some() || p.copy_origin.as_ref().is_some_and(|(_, accepted)|
            accepted.is_none_or(|accepted| !accepted.same_turn(scope)))
        {
            return None; // a different/older Play cannot claim a selected-copy card
        }
        if matches!(outcome, client::LaunchOutcome::Begun) {
            if !state.matches_launch_receipt(scope) || !matches!(p.stage, Stage::Launching) {
                return None;
            }
            if self.scoped_popup.is_some_and(|old| {
                let same_turn = old.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, old.instance);
                let same_popup = old.instance == p.instance;
                same_turn != same_popup
            }) {
                // State can still match a duplicate Begun after it ignored
                // the repeated event. Neither an old turn nor an old popup
                // can borrow its successor. Exact selected-copy admission
                // already updates this binding above.
                return None;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                p.prefix_cleanup_scope = None;
                if let Some((copy, begun)) = p.offline_shader_copy.as_mut()
                    && begun.is_none() && copy.admits_begun(state, scope)
                {
                    // This field belongs to this specific popup instance.
                    // Later Begun events cannot rebind it to a different turn.
                    *begun = Some(*scope);
                }
            }
            self.scoped_popup = Some(ScopedPopup {
                owner: scope.owner, epoch: scope.login_epoch, app: scope.app_id, turn: scope.turn, instance: p.instance,
            });
            return None;
        }
        if !self.scoped_popup.is_some_and(|b|
            b.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, p.instance))
        {
            return None;
        }
        if outcome.terminal() {
            p.clear_preparation_feedback();
        }
        match outcome {
            client::LaunchOutcome::Failed(_) | client::LaunchOutcome::CloudFailed(_) => {
                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                if matches!(outcome, client::LaunchOutcome::Failed(reason)
                    if reason.as_str() == SCOPED_OTHER_DEVICE_PLAYING_REASON)
                {
                    // The already-applied exact turn and popup binding above
                    // authenticate this worker denial, including after Accepted.
                    // Keep the negative witness beyond the live report's TTL;
                    // only a later same-epoch explicit clear can rearm Retry.
                    p.device_busy_denial = Some(DeviceBusyDenial {
                        owner: scope.owner, epoch: scope.login_epoch,
                        at: std::time::Instant::now(),
                    });
                }
                let text = scoped_popup_failure_copy(
                    scope, outcome, cfg!(all(target_os = "linux", target_arch = "aarch64")),
                    i18n::language() == i18n::Lang::SimplifiedChinese,
                )?;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if client::session::prefix_cleanup_unverified(scope) {
                    // Cleanup uncertainty is an independent retry block, not
                    // a replacement for the actually received terminal cause.
                    p.prefix_cleanup_scope = Some(*scope);
                }
                p.cancel_request = CancelRequest::Idle;
                let message = if matches!(outcome, client::LaunchOutcome::CloudFailed(_)) {
                    p.retry_allowed = false;
                    format!("{text}\n{}", t!("Review Steam Cloud before choosing whether to play locally."))
                } else {
                    text
                };
                let missing_executable = native_missing_executable(outcome, true);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let missing_executable = missing_executable && p.prefix_cleanup_scope.is_none();
                // The cloud/offline card owns the exact actor terminal,
                // not whatever turn of this AppID happens to be current later.
                // This is display ownership only, never a retry entitlement.
                p.review_failure = ReviewFailureOrigin::from_outcome(*scope, p.instance, outcome, state);
                p.native_failure = (cfg!(all(target_os = "linux", target_arch = "aarch64"))
                    && matches!(outcome, client::LaunchOutcome::Failed(_))).then_some(NativeFailureOrigin {
                    scope: *scope, instance: p.instance, playing_revision: state.playing_revision,
                    missing_executable,
                });
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { p.verify_offer = None; p.recheck_offer = None; p.family_recheck = None; }
                // The exact scoped terminal is the only source of this safe
                // copy. A subsequent legacy notification cannot replace it.
                p.scoped_failure_message = Some((*scope, message.clone()));
                p.stage = Stage::Failed { message, preformatted: true };
                p.failure_focus = FailureFocus::default();
                self.scoped_popup = None;
                Some(false)
            }
            client::LaunchOutcome::HeldCloudReview => {
                *popup = None;
                self.scoped_popup = None;
                Some(false)
            }
            client::LaunchOutcome::Cancelled => {
                let _ = self.take_owned_progress_modal(p);
                *popup = None;
                self.scoped_popup = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { self.abort_ticket = None; }
                Some(true)
            }
            client::LaunchOutcome::Started => {
                // Only an actual GameStarted/window witness owns foreground.
                // A launch result cannot itself fabricate a playing game.
                if state.playing == Some(scope.app_id) {
                    p.stage = Stage::Running(now);
                }
                p.cancel_request = CancelRequest::Idle;
                // Retain this identity until the actual GameStarted witness.
                Some(false)
            }
            client::LaunchOutcome::Advanced | client::LaunchOutcome::Begun => None,
        }
    }

    pub(crate) fn launch_menu_ticket(&self, state: &client::State, popup: Option<&LaunchPopup>) -> Option<LaunchMenuTicket> {
        let p = popup?;
        let scope = state.pending_launch_cancel_scope(p.app_id)?;
        let bound = self.scoped_popup?;
        if !matches!(p.stage, Stage::Launching) || state.playing.is_some()
            || !bound.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, p.instance)
        { return None; }
        Some(LaunchMenuTicket { owner: scope.owner, epoch: scope.login_epoch,
            app: scope.app_id, turn: scope.turn, instance: p.instance,
            playing_revision: state.playing_revision })
    }

    pub(crate) fn owns_scoped_popup(&self, popup: Option<&LaunchPopup>) -> bool {
        self.scoped_popup.zip(popup).is_some_and(|(scope, popup)| {
            scope.app == popup.app_id && scope.instance == popup.instance
        })
    }



    pub(crate) fn cancel_turn_available(&self, scope: &client::LaunchScope) -> bool {
        self.cancel_submission.available(scope)
    }

    pub(crate) fn cancel_turn_feedback(&self, scope: &client::LaunchScope, now: f64) -> Option<&'static str> {
        self.cancel_submission.request(scope, now).and_then(|r| r.feedback(false))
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

// Actor events arrive before State::apply. Match its admission rules rather
// than converting a later same-AppID, another login, or a repeated terminal
// event into a failure for an unrelated popup.
fn admits_scoped_outcome(
    state: &client::State, scope: &client::LaunchScope, outcome: &client::LaunchOutcome,
) -> bool {
    use client::LaunchOutcome::*;
    if state.phase != client::state::Phase::LoggedIn || state.steam_id == 0
        || state.steam_id != scope.owner || state.launch_epoch == 0
        || state.launch_epoch != scope.login_epoch || scope.app_id == 0 || scope.turn == 0
    {
        return false;
    }
    if matches!(outcome, Begun) {
        return state.launch_scope.is_none_or(|old| scope.turn > old.turn);
    }
    state.matches_launch_receipt(scope) && (
        !state.launch_outcome.as_ref().is_some_and(client::LaunchOutcome::terminal)
        || (state.launch_scope == Some(*scope) && state.launch_outcome == Some(HeldCloudReview)
            && matches!(outcome, Cancelled))
    )
}

// Exact fixed native producer code (launch/odin_launch.rs::GAME_FILE).
// This is never substring matching and never parsed from localized UI copy.
const NATIVE_GAME_FILE: &str = "The game executable is missing. Verify the game files.";

fn native_missing_executable(outcome: &client::LaunchOutcome, native: bool) -> bool {
    native && matches!(outcome, client::LaunchOutcome::Failed(reason) if reason == NATIVE_GAME_FILE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeFailureOrigin {
    scope: client::LaunchScope,
    instance: u64,
    playing_revision: u64,
    missing_executable: bool,
}

impl NativeFailureOrigin {
    fn same_card(self, owner: model::SteamId, epoch: u64, app_id: AppId, instance: u64) -> bool {
        self.scope.owner != 0 && self.scope.login_epoch != 0 && self.scope.turn != 0
            && self.scope.owner == owner && self.scope.login_epoch == epoch
            && self.scope.app_id != 0 && self.scope.app_id == app_id
            && self.instance == instance
    }
    fn current(self, popup: &LaunchPopup, state: &client::State) -> bool {
        state.phase == client::state::Phase::LoggedIn
            && self.same_card(state.steam_id, state.launch_epoch, popup.app_id, popup.instance)
            && state.launch_scope == Some(self.scope)
            && matches!(state.launch_outcome, Some(client::LaunchOutcome::Failed(_)))
            && state.playing_revision == self.playing_revision
    }

    fn other_game_started(self, state: &client::State, app_id: AppId, instance: u64, started: AppId) -> bool {
        state.phase == client::state::Phase::LoggedIn
            && self.same_card(state.steam_id, state.launch_epoch, app_id, instance)
            && started != 0 && started != app_id && state.playing == Some(started)
            && state.playing_revision != 0 && state.playing_revision != self.playing_revision
            && state.launching != Some(app_id) && state.pending_launch_cancel_scope(app_id).is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewFailureKind { Cloud, Offline }

impl ReviewFailureKind {
    fn from_outcome(outcome: &client::LaunchOutcome) -> Option<Self> {
        match outcome {
            client::LaunchOutcome::CloudFailed(_) => Some(Self::Cloud),
            client::LaunchOutcome::Failed(reason) if reason == "Offline" => Some(Self::Offline),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReviewFailureOrigin {
    scope: client::LaunchScope,
    instance: u64,
    kind: ReviewFailureKind,
    playing: (Option<AppId>, u64),
}

impl ReviewFailureOrigin {
    fn from_outcome(
        scope: client::LaunchScope, instance: u64, outcome: &client::LaunchOutcome, state: &client::State,
    ) -> Option<Self> {
        Some(Self {
            scope, instance, kind: ReviewFailureKind::from_outcome(outcome)?,
            playing: (state.playing, state.playing_revision),
        })
    }

    fn belongs_to(self, popup: &LaunchPopup) -> bool {
        self.instance != 0 && self.instance == popup.instance && self.scope.app_id != 0
            && self.scope.app_id == popup.app_id
    }

    fn current(self, popup: &LaunchPopup, state: &client::State) -> bool {
        // Logged-in *offline* is a real current session too. This gate
        // checks only UI ownership; online/launch admission remains with
        // the existing policy and actor, notably CloudFailed is not Retry.
        self.belongs_to(popup) && state.phase == client::state::Phase::LoggedIn
            && self.scope.owner != 0 && self.scope.owner == state.steam_id
            && self.scope.login_epoch != 0 && self.scope.login_epoch == state.launch_epoch
            && self.scope.turn != 0 && state.launch_scope == Some(self.scope)
            && state.launch_outcome.as_ref().and_then(ReviewFailureKind::from_outcome) == Some(self.kind)
            // GameStarted/Stopped can change the playing owner while the
            // last launch receipt remains CloudFailed. A later return to
            // idle must not resurrect that old review or its gestures.
            && (self.kind != ReviewFailureKind::Cloud
                || self.playing == (state.playing, state.playing_revision))
    }
}

fn cloud_failure_offer(app: &SteamApp) -> Option<client::CloudFailureTicket> {
    let popup = app.launch_popup.as_ref()?;
    let origin = popup.review_failure?;
    if app.demo || !app.state.online() || origin.kind != ReviewFailureKind::Cloud
        || !matches!(popup.stage, Stage::Failed { .. }) || popup.failed_cloud_pending.is_some()
        || !origin.current(popup, &app.state)
    { return None; }
    app.client.failed_cloud_launch_offer(origin.scope)
}

fn submit_cloud_failure_offer(app: &mut SteamApp, instance: u64, ticket: &client::CloudFailureTicket) {
    if !app.launch_popup.as_ref().is_some_and(|p| p.instance == instance)
        || cloud_failure_offer(app).is_none() { return; }
    if app.client.try_continue_failed_cloud_launch(ticket)
        && let Some(popup) = app.launch_popup.as_mut().filter(|p| p.instance == instance)
    {
        popup.failed_cloud_pending = Some(ticket.clone());
        popup.failure_focus = FailureFocus::default();
    }
}

fn cloud_failure_action_label() -> &'static str {
    t!("Play without Steam Cloud this time")
}

fn cloud_failure_risk() -> &'static str {
    t!("Local saves may be older. This launch will not sync them.")
}

fn native_failure_owner_current(popup: &LaunchPopup, state: &client::State) -> bool {
    // A pending retry has its own ticket and terminal owner. Do not close
    // its waiting card merely because the previous failed turn was retired.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if popup.copy_pending.is_some() {
        return true;
    }
    // Windows/desktop ordinary actor failures can have a scoped safe copy
    // without a NativeFailureOrigin or ReviewFailureOrigin. A later login or
    // same-App turn must retire the entire old card, not merely sanitize it.
    if popup.scoped_failure_message.is_some() && current_scoped_failure_copy(popup, state).is_none() {
        return false;
    }
    popup.review_failure.is_some()
        || popup.native_failure.is_none_or(|origin| origin.current(popup, state))
}

fn retire_stale_ordinary_failure(slot: &mut Option<LaunchPopup>, state: &client::State) -> bool {
    let stale = slot.as_ref().is_some_and(|p| matches!(p.stage, Stage::Failed { .. })
        && !native_failure_owner_current(p, state));
    if stale { *slot = None; }
    stale
}

fn failure_action_owner(
    popup: &LaunchPopup, state: &client::State, app_id: AppId, instance: u64,
    origin: Option<ReviewFailureOrigin>,
) -> bool {
    popup.instance == instance && popup.app_id == app_id && matches!(popup.stage, Stage::Failed { .. })
        && popup.review_failure == origin && origin.is_none_or(|review| review.current(popup, state))
        && native_failure_owner_current(popup, state)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FailureDestination { GameDetails, Compatibility }

// Only fixed, current reasons can choose a recovery destination. For an
// ambiguous target/library failure, prefer Details over changing a tool.
// Unknown exit evidence never becomes a specific crash or dependency fault.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn ordinary_failure_destination(outcome: Option<&client::LaunchOutcome>) -> Option<FailureDestination> {
    let Some(client::LaunchOutcome::Failed(reason)) = outcome else { return None };
    use crate::builtin::library::launch_hint::{CompatibilityRecovery, compatibility_recovery};
    if let Some((target, _)) = compatibility_recovery(reason, true) {
        return Some(match target {
            CompatibilityRecovery::Tools => FailureDestination::Compatibility,
            CompatibilityRecovery::GameDetails => FailureDestination::GameDetails,
        });
    }
    match reason.as_str() {
        NATIVE_GAME_FILE
        | "The prefix filesystem is full or its quota is exhausted. Free space on the game library and retry."
        | "Offline" | "Game launch could not be verified."
        => Some(FailureDestination::GameDetails),
        _ if exact_launch_dependency_copy(reason, false, true).is_some() =>
            Some(FailureDestination::GameDetails),
        _ => None,
    }
}

fn failure_close_destination(
    destination: Option<FailureDestination>, passive_dismiss: bool, ordinary_steam: bool, on_game_detail: bool,
) -> Option<FailureDestination> {
    // Back always reveals the unchanged surface. An explicit Game Details
    // action also reveals it in place if this exact game's visit is underneath:
    // pushing that route again would reset its focus/scroll and add a second Back.
    if ordinary_steam && (passive_dismiss || on_game_detail && destination == Some(FailureDestination::GameDetails)) {
        None
    } else {
        destination
    }
}

fn retire_stale_review_failure(slot: &mut Option<LaunchPopup>, state: &client::State) -> bool {
    // Do not dismiss a fresh Retry merely because it has not acquired its
    // actor receipt yet. A queued retry retires this old presentation origin.
    let stale = slot.as_ref().is_some_and(|p| matches!(p.stage, Stage::Failed { .. })
        && p.review_failure.is_some_and(|origin| origin.belongs_to(p) && !origin.current(p,state)));
    if stale { *slot=None; }
    stale
}

fn scoped_failure_copy(outcome: &client::LaunchOutcome) -> Option<&'static str> {
    scoped_failure_copy_for_target(
        outcome,
        cfg!(all(target_os = "linux", target_arch = "aarch64")),
        i18n::language() == i18n::Lang::SimplifiedChinese,
    )
}

fn scoped_failure_copy_for_target(
    outcome: &client::LaunchOutcome, native: bool, zh_cn: bool,
) -> Option<&'static str> {
    use client::LaunchOutcome::*;
    match outcome {
        CloudFailed(reason) => Some(crate::bigpicture::cloud_conflict::issue_reason(
            client::cloud::CloudIssue::from_choice_failure(reason),
        )),
        Failed(reason) => {
            if native {
                // Preserve the exact native/backend translations first. Share
                // the remaining fixed preflight reasons with the actual
                // Compatibility and library surfaces. No unbound tool name.
                if let Some(copy) = exact_launch_dependency_copy(reason, zh_cn, true) {
                    return Some(copy);
                }
                if let Some((_, copy)) = crate::builtin::library::launch_hint::compatibility_recovery(reason, false) {
                    return Some(copy);
                }
            }
            Some(match reason.as_str() {
                "The prefix filesystem is full or its quota is exhausted. Free space on the game library and retry." =>
                    t!("Not enough space to prepare the game. Free space on the selected library and retry."),
                "The system reported insufficient memory while preparing the game. Close other apps and retry." =>
                    t!("Not enough memory to prepare the game. Close other apps and retry."),
                "The system denied access to Proton preparation. Check the selected library or runtime permissions." =>
                    t!("Proton preparation was denied. Check the selected library or compatibility tool permissions."),
                "Proton preparation timed out. The game was not started." =>
                    t!("Proton preparation timed out. The game was not started."),
                "The selected game copy or compatibility tool is unavailable. Reconnect its library or check Compatibility." =>
                    t!("The selected game copy or compatibility tool is unavailable."),
                "The game copy, compatibility tool or prefix changed during preparation. Press Play again." =>
                    t!("The launch target changed during preparation. Press Play again."),
                "Proton finished without a verified registration in this prefix. The game was not started." =>
                    t!("Proton registration could not be verified. The game was not started."),
                "Proton preparation exited unsuccessfully. Check the compatibility tool and try again." |
                "A system signal interrupted Proton preparation. The game was not started." =>
                    t!("Proton preparation stopped before the game started."),
                "Proton preparation stopped, but cleanup could not be verified. Check for remaining setup processes before retrying." =>
                    t!("Proton preparation stopped. Cleanup is unconfirmed; check before retrying."),
                SCOPED_OTHER_DEVICE_PLAYING_REASON =>
                    t!("This Steam account is playing on another device."),
                "Offline" => t!("The game could not start offline."),
                NATIVE_GAME_FILE if native => t!("The game executable is missing. Verify the game files."),
                "Game launch could not be verified." if native =>
                    t!("Game launch could not be verified."),
                "Launcher exit code 126 before the game window was ready. Check execute permission on the launcher and whether its runtime can be executed." if native =>
                    t!("Launcher exit code 126 before the game window was ready. Check execute permission on the launcher and whether its runtime can be executed."),
                "Launcher exit code 127 before the game window was ready. Check that the launcher and its required runtime files are installed." if native =>
                    t!("Launcher exit code 127 before the game window was ready. Check that the launcher and its required runtime files are installed."),
                "Launcher exit code 255 before the game window was ready. Check the selected compatibility tool and the drive containing the game." if native =>
                    t!("Launcher exit code 255 before the game window was ready. Check the selected compatibility tool and the drive containing the game."),
                // Do not include game save, library, tool, account, or raw error text.
                _ => t!("Launch failed. The game was not started."),
            })
        }
        _ => None,
    }
}

/// Only the visible popup reducer calls this after exact applied outcome and
/// same-instance scope checks. The absent-card/toast path retains its original
/// whitelist; neither diagnostic text nor a signal/exit number authorizes retry.
fn scoped_popup_failure_copy(
    scope: &client::LaunchScope, outcome: &client::LaunchOutcome, native: bool, zh_cn: bool,
) -> Option<String> {
    use client::NativeLauncherReason::{Code, Signal};
    // Fixed display copy for the current, already applied Steam preflight.
    // It does not enter the Offline Retry/Cloud review paths.
    if let client::LaunchOutcome::Failed(reason) = outcome
        && let Some(kind @ crate::offline_ui::OfflinePlayRecovery::RememberedSteamSignInRequired) =
            crate::offline_ui::OfflinePlayRecovery::from_reason(reason)
        && kind.matches_phase(scope.phase)
    {
        return Some(kind.advice().to_owned());
    }
    // The ordinary Linux spawn route also forwards the exact read-only
    // Proton preflight result. Keep the actionable copy on the bound card,
    // without broadening the absent-card toast or enabling any recovery action.
    if !native
        && scope.phase == client::LaunchPhase::Spawn
        && let client::LaunchOutcome::Failed(reason) = outcome
    {
        match reason.as_str() {
            "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools." =>
                return Some(t!("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.").to_owned()),
            "Cannot read the compatibility tool or its runtime. Check library permissions and refresh." =>
                return Some(t!("Cannot read the compatibility tool or its runtime. Check library permissions and refresh.").to_owned()),
            "The compatibility tool cannot be executed. Check the library mount and file permissions, or reinstall the selected tool." =>
                return exact_launch_dependency_copy(reason, zh_cn, false).map(str::to_owned),
            _ => {}
        }
        if client::missing_compat_tool_name(reason).is_some()
            || reason == "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."
        {
            return Some(t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.").to_owned());
        }
    }
    // Exact current terminal only. A tool key can be sensitive even when
    // syntactically valid; offer the nameless recovery, never echo that key.
    if native && let client::LaunchOutcome::Failed(reason) = outcome {
        use crate::builtin::library::launch_hint::{compatibility_missing_tool_name, compatibility_recovery};
        if compatibility_missing_tool_name(reason).is_some() {
            return compatibility_recovery(reason, true).map(|(_, copy)| copy.to_owned());
        }
        match reason.as_str() {
            "The game folder or library manifest is unavailable." =>
                return Some(t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying.").to_owned()),
            "Storage changed. Select the library again." => return Some(t!("Storage changed. Select the library again.").to_owned()),
            "The selected game copy or compatibility tool is unavailable. Reconnect its library or check Compatibility." =>
                return Some(format!("{} {}", t!("The selected game copy or compatibility tool is unavailable."),
                    t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying."))),
            _ => {}
        }
    }
    if native && scope.phase == client::LaunchPhase::Spawn {
        if matches!(outcome, client::LaunchOutcome::Failed(reason) if reason == "The shader worker has not exited.") {
            return Some(t!("Could not stop the shader worker.").to_owned());
        }
        match outcome.native_preparation_exit_detail() {
            // The existing three specific recovery hints remain unchanged.
            Some(Code(126 | 127 | 255)) | None => {}
            Some(Code(code)) => return Some(
                t!("Launcher exit code {code} before the game window was ready.", code = code).to_string()),
            Some(Signal(signal)) => return Some(
                t!("A system signal ({signal}) terminated the launcher before the game window was ready.", signal = signal).to_string()),
        }
    }
    scoped_failure_copy_for_target(outcome, native, zh_cn).map(str::to_owned)
}

pub(crate) fn observe_scoped_outcome(
    app: &mut SteamApp, scope: client::LaunchScope, outcome: &client::LaunchOutcome, now: f64,
) {
    use client::LaunchOutcome::*;
    // This pre-State hook only retains the notice for an absent launch card.
    // The post-State observer is the sole writer for a visible card and its
    // binding; Started must retain it until the actual GameStarted witness.
    // A hidden Retry has its own post-State receipt/notice owner. The
    // pre-State generic notice would otherwise double-report its failure.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if app.launch_progress.tracked_turn(&scope).is_some() { return; }
    if app.demo || app.launch_popup.as_ref().is_some_and(|p| p.app_id == scope.app_id)
        || !admits_scoped_outcome(&app.state, &scope, outcome)
    {
        return;
    }
    if matches!(outcome, client::LaunchOutcome::Cancelled) {
        app.toast(now, t!("Launch cancelled"), "");
    } else if let Some(text) = scoped_failure_copy(outcome) {
        app.toast(now, t!("Launch failed"), text);
    }
}

#[test]
fn scoped_launch_failure_does_not_relabel_another_turn_or_leak_raw_detail() {
    use client::{Event, LaunchOutcome as O, LaunchPhase, LaunchScope, State};
    let mut s = State::default();
    s.steam_id = 7;
    s.launch_epoch = 4;
    s.phase = client::state::Phase::LoggedIn;
    let scope = LaunchScope { owner: 7, login_epoch: 4, app_id: 9, turn: 5, phase: LaunchPhase::Prepare };
    s.apply(&Event::LaunchScoped { scope, outcome: O::Begun });
    let outcome = O::Failed("synthetic secret save path".into());
    assert!(admits_scoped_outcome(&s, &scope, &outcome));
    assert!(!admits_scoped_outcome(&s, &LaunchScope { login_epoch: 3, ..scope }, &outcome));
    assert!(!admits_scoped_outcome(&s, &LaunchScope { turn: 4, ..scope }, &outcome));
    assert!(!scoped_failure_copy(&outcome).unwrap().contains("secret"));
    s.apply(&Event::LaunchScoped { scope, outcome: outcome.clone() });
    assert!(!admits_scoped_outcome(&s, &scope, &outcome));
    assert!(scoped_failure_copy(&O::Started).is_none());
}

#[test]
fn w52_shader_spawn_failure_uses_only_bounded_native_current_copy() {
    use client::{LaunchOutcome as O, LaunchPhase, LaunchScope};
    let scope = LaunchScope { owner: 7, login_epoch: 4, app_id: 9, turn: 5, phase: LaunchPhase::Spawn };
    let draw = |outcome| scoped_popup_failure_copy(&scope, &outcome, true, false).unwrap();
    let reap = O::Failed("The shader worker has not exited.".into());
    assert_eq!(draw(reap.clone()), t!("Could not stop the shader worker."));
    let ordinary = t!("Launch failed. The game was not started.");
    let code = |n| O::Failed(format!("Launcher exit code {n} before the game window was ready."));
    let sig = |n| O::Failed(format!("A system signal ({n}) terminated the launcher before the game window was ready."));
    assert_eq!(draw(code(42)), t!("Launcher exit code {code} before the game window was ready.", code = 42));
    let exit137 = draw(code(137));
    let signal9 = draw(sig(9));
    assert_ne!(exit137, signal9);
    assert!(exit137.contains("137"));
    assert!(signal9.contains("9"));
    for outcome in [
        O::Failed("The shader worker has not exited. /private/fixture".into()),
        O::Failed("Launcher exit code 0137 before the game window was ready.".into()),
        O::Failed("A system signal (9) terminated the launcher before the game window was ready. private".into()),
        code(0), code(256), sig(0), sig(65), O::Failed("private error".into()),
    ] { assert_eq!(draw(outcome), ordinary); }
    let prepare = LaunchScope { phase: LaunchPhase::Prepare, ..scope };
    assert_eq!(scoped_popup_failure_copy(&prepare, &reap, true, false).as_deref(), Some(ordinary));
    assert_eq!(scoped_popup_failure_copy(&scope, &code(137), false, false).as_deref(), Some(ordinary));
    assert_eq!(scoped_popup_failure_copy(&prepare, &sig(9), true, false).as_deref(), Some(ordinary));
    assert_eq!(scoped_popup_failure_copy(&scope, &O::Cancelled, true, false), None);
    // The old detailed 126/127/255 and cloud/non-native fallback remain on
    // their existing paths; generic notices do not gain numeric diagnostics.
    let old_hint = O::Failed("Launcher exit code 126 before the game window was ready. Check execute permission on the launcher and whether its runtime can be executed.".into());
    assert_eq!(draw(old_hint.clone()), scoped_failure_copy_for_target(&old_hint, true, false).unwrap());
    assert_eq!(scoped_failure_copy_for_target(&code(137), true, false), Some(ordinary));
    assert_eq!(shader_stage_detail(client::LaunchPreparationStage::ShaderCompiling { done: 0, total: 0 }),
        Some(t!("Processing Vulkan shaders…").to_owned()));
    assert_eq!(shader_stage_detail(client::LaunchPreparationStage::ShaderCompiling { done: 2, total: 6 }),
        Some(t!("Processing Vulkan shaders: {done} / {total}", done = 2, total = 6).to_string()));
}

#[test]
fn w52_shader_terminal_cannot_claim_replaced_popup_or_unapplied_outcome() {
    use client::{Event, LaunchOutcome as O, LaunchPhase, LaunchScope};
    let mut state = client::State::default();
    state.steam_id = 7;
    state.launch_epoch = 4;
    state.phase = client::state::Phase::LoggedIn;
    state.account = "fixture".into();
    let begun = LaunchScope { owner: 7, login_epoch: 4, app_id: 9, turn: 5, phase: LaunchPhase::Prepare };
    let scope = LaunchScope { phase: LaunchPhase::Spawn, ..begun };
    let failure = O::Failed("The shader worker has not exited.".into());
    let mut progress = LaunchProgress::default();
    let mut popup = Some(LaunchPopup::new(9, "Same name".into(), 0.0));
    assert_eq!(progress.observe_scoped(&mut popup, &state, &begun, &O::Begun, 0.0), None);
    assert!(progress.scoped_popup.is_none());
    state.apply(&Event::LaunchScoped { scope: begun, outcome: O::Begun });
    progress.observe_scoped(&mut popup, &state, &begun, &O::Begun, 0.0);
    assert!(progress.scoped_popup.is_some());
    assert_eq!(progress.observe_scoped(&mut popup, &state, &scope, &failure, 1.0), None);
    state.apply(&Event::LaunchScoped { scope, outcome: failure.clone() });
    let mut replacement = Some(LaunchPopup::new(9, "Same name".into(), 1.0));
    assert_eq!(progress.observe_scoped(&mut replacement, &state, &scope, &failure, 1.0), None);
    assert!(matches!(replacement.as_ref().unwrap().stage, Stage::Launching));
    for wrong in [
        LaunchScope { owner: 8, ..scope }, LaunchScope { login_epoch: 3, ..scope },
        LaunchScope { turn: 4, ..scope },
    ] { assert_eq!(progress.observe_scoped(&mut popup, &state, &wrong, &failure, 1.0), None); }
    assert_eq!(progress.observe_scoped(&mut popup, &state, &scope, &failure, 1.0), Some(false));
    assert!(matches!(popup.as_ref().unwrap().stage, Stage::Failed { preformatted: true, .. }));
    assert_eq!(progress.observe_scoped(&mut popup, &state, &scope, &failure, 2.0), None);
}
#[test]
fn m49r_desktop_spawn_preserves_local_tool_diagnosis() {
    use client::{LaunchOutcome as O, LaunchPhase, LaunchScope};
    let spawn = LaunchScope {
        owner: 7,
        login_epoch: 2,
        app_id: 42,
        turn: 9,
        phase: LaunchPhase::Spawn,
    };
    let generic = t!("Launch failed. The game was not started.");
    for (raw, copy) in [
        (
            "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.".to_owned(),
            t!("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools."),
        ),
        (
            "Cannot read the compatibility tool or its runtime. Check library permissions and refresh.".to_owned(),
            t!("Cannot read the compatibility tool or its runtime. Check library permissions and refresh."),
        ),
        (
            "The compatibility tool cannot be executed. Check the library mount and file permissions, or reinstall the selected tool.".to_owned(),
            t!("The compatibility tool cannot be executed. Check the library mount and file permissions, or reinstall the selected tool."),
        ),
        (
            client::format_missing_compat_tool("m49r-fixture-selected-tool"),
            t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."),
        ),
        (
            client::format_missing_compat_tool("D:fixture-private"),
            t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."),
        ),
    ] {
        let failed = O::Failed(raw.clone());
        assert_eq!(
            scoped_popup_failure_copy(&spawn, &failed, false, false).as_deref(),
            Some(copy)
        );
        // A different phase, missing-card notice, or arbitrary legacy detail
        // must not inherit the current Spawn failure's diagnosis.
        let prepare = LaunchScope { phase: LaunchPhase::Prepare, ..spawn };
        assert_eq!(
            scoped_popup_failure_copy(&prepare, &failed, false, false).as_deref(),
            Some(generic)
        );
        assert_eq!(scoped_failure_copy_for_target(&failed, false, false), Some(generic));
        assert_eq!(
            scoped_popup_failure_copy(
                &spawn, &O::Failed(format!("{raw} /fixture/private")), false, false
            ).as_deref(),
            Some(generic)
        );
        assert_ne!(
            scoped_popup_failure_copy(&spawn, &O::CloudFailed(raw), false, false).as_deref(),
            Some(copy)
        );
    }
    let malformed = O::Failed("Selected compatibility tool 'D:fixture-private' is unavailable. Reset to Automatic or choose an installed tool.".into());
    assert_eq!(
        scoped_popup_failure_copy(&spawn, &malformed, false, false).as_deref(),
        Some(generic)
    );
}

#[test]
fn w33_scoped_launch_dependency_copy_uses_only_exact_backend_faults() {
    use client::LaunchOutcome as O;
    // Exact keys emitted by proton_preflight.rs and odin_launch.rs.
    for reason in [
        "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.",
        "The Steam Linux Runtime entry point is not executable. Check its permissions or choose another Proton version.",
        "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.",
        "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game.",
        "No compatible Proton installation was found. Check the library drive and installed tools.",
        "The saved compatibility preference is invalid or stale. Open Compatibility and choose a valid tool.",
        "Cannot read the compatibility tool or its runtime. Check library permissions and refresh.",
        "The selected Proton launcher is not executable. Check its permissions or select another version in Compatibility.",
        "Cannot access the selected Proton launcher. Check library drive permissions or select another version in Compatibility.",
        "The compatibility tool cannot be executed. Check the library mount and file permissions, or reinstall the selected tool.",
        "This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool.",
        "The Proton prefix contains an invalid registry file or drive_c directory. Back up this game's prefix and repair it before retrying.",
        "Cannot inspect the Proton prefix. Check access to this game's compatdata directory.",
        "The Proton prefix is unavailable. Check free space and write access to the game library.",
    ] {
        let failed = O::Failed(reason.to_owned());
        assert_eq!(scoped_failure_copy_for_target(&failed, true, false), Some(i18n::tr(reason)));
        assert_eq!(scoped_failure_copy_for_target(&failed, false, false),
            Some(t!("Launch failed. The game was not started.")));
        let cloud = O::CloudFailed(reason.to_owned());
        assert_eq!(scoped_failure_copy_for_target(&cloud, true, false),
            scoped_failure_copy_for_target(&cloud, false, false));
        assert_ne!(scoped_failure_copy_for_target(&cloud, true, false), Some(i18n::tr(reason)));
    }

    let safe = "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.";
    for raw in [
        format!("{safe} C:\\FixturePrivate\\params --secret=fake"),
        format!("account=fixture-user; {safe}"),
        "Selected compatibility tool 'fixture-user' is unavailable. Reset to Automatic or choose an installed tool.".to_owned(),
        "This compatibility tool needs x86 translation on ARM64. /fixture/private".to_owned(),
        "Cannot inspect the Proton prefix. user=fixture".to_owned(),
    ] {
        assert_eq!(scoped_failure_copy_for_target(&O::Failed(raw), true, false),
            Some(t!("Launch failed. The game was not started.")));
    }

    let other_host = "This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings.";
    assert_eq!(scoped_failure_copy_for_target(&O::Failed(other_host.into()), true, false),
        Some(t!("Launch failed. The game was not started.")));
    assert_eq!(exact_launch_fault_copy(other_host, false),
        Some((i18n::tr(other_host).to_owned(), None)));

    let cleanup = O::Failed("Proton preparation stopped, but cleanup could not be verified. Check for remaining setup processes before retrying.".into());
    assert_eq!(scoped_failure_copy_for_target(&cleanup, true, false),
        Some(t!("Proton preparation stopped. Cleanup is unconfirmed; check before retrying.")));
    let arch = O::Failed("This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool.".into());
    let copy = scoped_failure_copy_for_target(&arch, true, true).unwrap();
    assert!(copy.contains("FEX/binfmt") && copy.contains("原生 ARM64"));
}

#[test]
fn w52_app_failure_detail_preserves_scoped_terminal_and_filters_unbound_payload() {
    use client::{Event, LaunchOutcome as O, LaunchPhase, LaunchScope, State};
    let mut state = State::default();
    state.steam_id = 7;
    state.launch_epoch = 4;
    state.phase = client::state::Phase::LoggedIn;
    let scope = LaunchScope { owner: 7, login_epoch: 4, app_id: 9, turn: 5, phase: LaunchPhase::Prepare };
    let mut progress = LaunchProgress::default();
    let mut popup = Some(LaunchPopup::new(9, "Synthetic".into(), 0.0));
    state.apply(&Event::LaunchScoped { scope, outcome: O::Begun });
    progress.observe_scoped(&mut popup, &state, &scope, &O::Begun, 0.0);
    let outcome = O::Failed("The prefix filesystem is full or its quota is exhausted. Free space on the game library and retry.".into());
    state.apply(&Event::LaunchScoped { scope, outcome: outcome.clone() });
    assert_eq!(progress.observe_scoped(&mut popup, &state, &scope, &outcome, 1.0), Some(false));
    let p = popup.as_mut().unwrap();
    let primary = t!("Not enough space to prepare the game. Free space on the selected library and retry.");
    assert_eq!(current_scoped_failure_copy(p, &state), Some(primary));
    // Legacy notification arriving after the exact scoped terminal does not
    // own its displayed copy, even when it overwrites the legacy stage field.
    p.stage = Stage::Failed { message: "generic /private/user token=fixture".into(), preformatted: false };
    assert_eq!(current_scoped_failure_copy(p, &state), Some(primary));
    let wrong = LaunchScope { turn: 6, ..scope };
    state.launch_scope = Some(wrong);
    assert!(current_scoped_failure_copy(p, &state).is_none());
    assert!(current_scoped_failure_copy(&LaunchPopup::new(9,"Synthetic".into(),2.0), &state).is_none());
    for raw in ["Executable missing C:\\private\\fixture.exe\npassword=fixture-secret",
                "Offline: network /private/user Authorization: Bearer fixture-secret",
                "https://example.com/?token=fixture-secret\n/private/user",
                "The selected Proton version 'fixture-secret' is not installed"] {
        for preformatted in [true, false] {
            let (head, guide) = format_visible_launch_failure(raw, preformatted, false, false);
            let text = format!("{head}\n{}", guide.unwrap_or_default());
            for private in ["fixture-secret", "/private/user", "C:\\private", "Bearer"] {
                assert!(!text.contains(private), "{private} unexpectedly displayed");
            }
        }
    }
    let named = O::Failed(client::format_missing_compat_tool("fixture-secret"));
    let copy = scoped_popup_failure_copy(&scope, &named, true, false).unwrap();
    assert_eq!(copy, t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."));
    assert_eq!(ordinary_failure_destination(Some(&named)), Some(FailureDestination::Compatibility));
    assert_eq!(failure_close_destination(Some(FailureDestination::Compatibility), true, true, false), None);
    let cloud = O::CloudFailed("fixture-secret".into());
    assert!(scoped_technical_detail(&scope, &cloud).is_none());
    assert!(ordinary_failure_destination(Some(&cloud)).is_none());
}

#[test]
fn w52_app_failure_technical_toggle_is_read_only_and_retires_on_new_visit() {
    use client::{LaunchOutcome as O, LaunchPhase, LaunchScope};
    let scope = LaunchScope { owner: 7, login_epoch: 4, app_id: 9, turn: 5, phase: LaunchPhase::Spawn };
    let code = O::Failed("Launcher exit code 137 before the game window was ready.".into());
    assert!(scoped_technical_detail(&scope, &code).unwrap().contains("137"));
    let forged = O::Failed("Launcher exit code 137 before the game window was ready. token=secret".into());
    let detail = scoped_technical_detail(&scope, &forged).unwrap();
    assert!(!detail.contains("137") && !detail.contains("secret"));
    let mut focus = FailureFocus::default();
    let detail = egui::Id::new("fixture-failure");
    let first = focus.steam_read_visit(detail, 1);
    assert_eq!(focus.technical_action(), FailureAction::ShowTechnical);
    assert_eq!(focus.step_secondary(1, true, Some(FailureAction::ShowTechnical), -1, true, false), None);
    assert_eq!(focus.step_secondary(2, true, Some(FailureAction::ShowTechnical), 0, true, false), Some(FailureAction::ShowTechnical));
    assert!(focus.toggle_technical(FailureAction::ShowTechnical));
    assert_eq!(focus.selected, FailureAction::HideTechnical);
    assert!(!focus.toggle_technical(FailureAction::ShowTechnical));
    assert_eq!(focus.steam_read_visit(detail, 3), first);
    assert!(focus.details_open);
    assert_eq!(focus.step_secondary(3, true, Some(FailureAction::HideTechnical), 0, true, true), Some(FailureAction::Close));
    assert_ne!(focus.steam_read_visit(detail.with("new receipt"), 4), first);
    assert!(!focus.details_open);
    assert_eq!(focus.selected, FailureAction::Close);
}

#[test]
fn w33_scoped_launch_dependency_copy_does_not_relax_turn_or_retry_input() {
    use client::{Event, LaunchOutcome as O, LaunchPhase, LaunchScope, State};
    let mut state = State::default();
    state.steam_id = 7;
    state.launch_epoch = 4;
    state.phase = client::state::Phase::LoggedIn;
    let scope = LaunchScope { owner: 7, login_epoch: 4, app_id: 9, turn: 5, phase: LaunchPhase::Prepare };
    state.apply(&Event::LaunchScoped { scope, outcome: O::Begun });
    let outcome = O::Failed("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.".into());
    assert!(admits_scoped_outcome(&state, &scope, &outcome));
    for stale in [
        LaunchScope { owner: 8, ..scope },
        LaunchScope { login_epoch: 3, ..scope },
        LaunchScope { app_id: 10, ..scope },
        LaunchScope { turn: 4, ..scope },
    ] {
        assert!(!admits_scoped_outcome(&state, &stale, &outcome));
    }
    state.apply(&Event::LaunchScoped { scope, outcome: outcome.clone() });
    assert!(!admits_scoped_outcome(&state, &scope, &outcome));

    let mut focus = FailureFocus::default();
    assert_eq!(focus.step(1, true, 0, true, false), None);
    assert_eq!(focus.step(2, true, -1, false, false), None);
    assert_eq!(focus.step(3, true, 0, true, false), Some(FailureAction::Retry));
    let mut dispatches = 0;
    use crate::builtin::library::MainAction::Play;
    assert!(run_retry_if_playable(true, Play, || dispatches += 1));
    assert_eq!(focus.step(4, true, 0, false, false), None);
    assert_eq!(dispatches, 1);
}

#[test]
fn w33_scoped_launch_dependency_long_copy_reserves_visible_footer() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let pal = SteamModalPalette::steam_deck();
    let cause = client::LaunchOutcome::Failed("The Proton prefix contains an invalid registry file or drive_c directory. Back up this game's prefix and repair it before retrying.".into());
    let known = scoped_failure_copy_for_target(&cause, true, false).unwrap();
    // Stress the measured localized body with no real title, account or path.
    let long = [known; 10].join(" ");
    for (size, scale) in [(vec2(360.0, 300.0), 1.5_f32), (vec2(520.0, 360.0), 1.42), (vec2(1280.0, 720.0), 1.0)] {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {
            let layout = steam_failure_layout(
                &ctx, screen, (540.0 * scale).min(size.x - 64.0 * scale),
                scale, scale, true, false, t!("Close"), "Synthetic game", &long, None, &pal, true,
            );
            let inner = layout.card.shrink(layout.pad);
            let footer_top = inner.bottom() - layout.footer_h;
            assert!(screen.contains_rect(layout.card));
            assert!(layout.footer_h >= 48.0 * scale);
            assert!(footer_top - layout.gap > inner.top());
        });
        textures.finish(&mut out);
    }
}

pub enum Stage {
    Launching,
    Running(f64),
    Failed { message: String, preformatted: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum CancelRequest {
    #[default]
    Idle,
    Sent(f64),
    Rejected,
    TimedOut,
}
impl CancelRequest {
    fn can_request(self) -> bool { self == Self::Idle }
    fn submitted(accepted: bool, now: f64) -> Self {
        if accepted { Self::Sent(now) } else { Self::Rejected }
    }
    fn expire(&mut self, now: f64) {
        if let Self::Sent(at) = *self && now.is_finite() && at.is_finite() && now - at >= 30.0 {
            *self = Self::TimedOut;
        }
    }
    fn feedback(self, unavailable: bool) -> Option<&'static str> {
        match self {
            Self::Sent(_) => Some(t!("Cancellation request sent. Waiting for confirmation.")),
            Self::Rejected => Some(t!("Cancellation could not be submitted. The game may still start.")),
            Self::TimedOut => Some(t!("No cancellation confirmation. The game may still start.")),
            Self::Idle if unavailable => Some(t!("Cancellation is unavailable until a pending launch can be verified.")),
            Self::Idle => None,
        }
    }
}

#[derive(Default)]
struct CancelSubmission(Option<(client::LaunchScope, CancelRequest)>);

impl CancelSubmission {
    fn available(&self, scope: &client::LaunchScope) -> bool {
        !self.0.is_some_and(|(previous, _)| previous.same_turn(scope))
    }

    fn request(&self, scope: &client::LaunchScope, now: f64) -> Option<CancelRequest> {
        let (previous, mut request) = self.0?;
        if !previous.same_turn(scope) { return None; }
        request.expire(now);
        Some(request)
    }

    fn mark(&mut self, scope: client::LaunchScope, delivered: bool, now: f64) -> CancelRequest {
        if let Some(request) = self.request(&scope, now) { return request; }
        let request = CancelRequest::submitted(delivered, now);
        self.0 = Some((scope, request));
        request
    }
}

pub struct LaunchPopup {
    // Distinguish same-AppID retry/replacement even at the same frame time.
    instance: u64,
    pub app_id: AppId,
    pub name: String,
    pub since: f64,
    pub stage: Stage,
    focus: PopupFocus,
    failure_focus: FailureFocus,
    native_failure: Option<NativeFailureOrigin>,
    scoped_failure_message: Option<(client::LaunchScope, String)>,
    review_failure: Option<ReviewFailureOrigin>,
    failed_cloud_pending: Option<client::CloudFailureTicket>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    verify_offer: Option<VerifyOffer>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    verify_generation: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    recheck_offer: Option<client::family::FamilyRecheckOffer>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    recheck_generation: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    family_recheck: Option<FamilyRecheckUi>,
    cancel_request: CancelRequest,
    cancel_unavailable: bool,
    retry_allowed: bool,
    retry_not_queued: bool,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    device_busy_denial: Option<DeviceBusyDenial>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    prefix_cleanup_scope: Option<client::LaunchScope>,
    preparation_detail: Option<String>,
    shader_detail: Option<String>,
    shader_progress: Option<f32>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    cancel_arm: CancelArm,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    steam_abort_clock: SteamAbortClock,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    progress_input: ProgressInput,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    copy_origin: Option<(client::LaunchCopyTicket, Option<client::LaunchScope>)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    copy_pending: Option<(client::LaunchCopyTicket, Option<PlaybackPolicy>)>,
    // No admission/retry/skip authority. The exact applied Begun is retained
    // only for this original offline popup, never a same-AppID replacement.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    offline_shader_copy: Option<(client::shaders::OfflineShaderDisplayCopy, Option<client::LaunchScope>)>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
thread_local! {
    static LIBRARY_COPY: std::cell::RefCell<Option<client::LaunchCopyTicket>> = const { std::cell::RefCell::new(None) };
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn note_library_copy(ticket: client::LaunchCopyTicket) {
    LIBRARY_COPY.with(|pending| *pending.borrow_mut() = Some(ticket));
}

// Pad/keyboard edges are consumed on the first frame of a replacement.
// Pointer release independently carries the turn-keyed widget identity.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct CancelArm(Option<(client::LaunchScope, u64, u64)>);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl CancelArm {
    fn sync(&mut self, scope: Option<client::LaunchScope>, frame: u64) -> Option<client::LaunchScope> {
        if let (Some((original, opened, last)), Some(current)) = (self.0.as_mut(), scope)
            && *original == current && frame >= *last && frame - *last <= 1
        {
            *last = frame;
            return (frame > *opened).then_some(*original);
        }
        self.0 = scope.map(|current| (current, frame, frame));
        None
    }
}

// Bind all progress actions (including Close) to a continuously owned
// root presentation, not merely the current launch/cancel scope. The owner
// epoch invalidates egui's retained widget press when a higher surface opens.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProgressOwner {
    account: model::SteamId,
    login_epoch: u64,
    app: AppId,
    instance: u64,
    turn: Option<u64>,
    // The actor's cancellation identity deliberately spans phases. UI
    // gestures are narrower: a completed old phase cannot spend one.
    steam_phase: Option<client::LaunchPhase>,
    shader_kind: Option<std::mem::Discriminant<client::LaunchPreparationStage>>,
    preparation: Preparation,
    abort: Option<SteamLaunchAbort>,
    cancel_available: bool,
    viewport: [u32; 5],
    // View-scale reflow can move the painted hit targets without a window
    // resize or DPR change. Do not carry a press into that new geometry.
    layout_scale: u32,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
type ProgressInput = ProgressInputFor<client::ShaderPreparationTicket>;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct ProgressInputFor<T> {
    last: Option<(ProgressOwner, u64)>,
    generation: u64,
    pointer_down: bool,
    offered_skip: Option<T>,
    submitted_skip: Option<T>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl<T> Default for ProgressInputFor<T> {
    fn default() -> Self {
        Self { last: None, generation: 0, pointer_down: false, offered_skip: None, submitted_skip: None }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ProgressEdges {
    fresh: bool,
    pointer_release: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl<T: Eq> ProgressInputFor<T> {
    fn observe_shader_skip(&mut self, ticket: Option<T>) -> bool {
        let ticket = ticket.filter(|ticket| self.submitted_skip.as_ref() != Some(ticket));
        if self.offered_skip != ticket {
            // Counts can change in place; a different worker or withdrawn
            // offer cannot inherit the old pointer press or confirm edge.
            self.revoke();
            self.offered_skip = ticket;
        }
        self.offered_skip.is_some()
    }

    fn submit_skip(&mut self, current: Option<T>, admit: impl FnOnce(&T) -> bool) -> Option<T>
    where T: Clone {
        let ticket = current?;
        if self.offered_skip.as_ref() != Some(&ticket)
            || self.submitted_skip.as_ref() == Some(&ticket) || !admit(&ticket) {
            return None;
        }
        self.submitted_skip = Some(ticket.clone());
        Some(ticket)
    }

    fn revoke(&mut self) {
        self.last = None;
        self.pointer_down = false;
    }

    fn sync(&mut self, owner: Option<ProgressOwner>, frame: u64,
        pressed: bool, released: bool, down: bool,
    ) -> ProgressEdges {
        let Some(owner) = owner else {
            self.revoke();
            return ProgressEdges::default();
        };
        if self.last == Some((owner, frame)) {
            return ProgressEdges::default(); // repeated pass cannot replay an edge
        }
        let continuous = self.last.is_some_and(|(prev, last)|
            prev == owner && last.checked_add(1) == Some(frame));
        self.last = Some((owner, frame));
        if !continuous {
            self.generation = self.generation.wrapping_add(1);
            self.pointer_down = false;
            return ProgressEdges::default(); // opening/reopening pass eats old input
        }
        if pressed && released {
            // An old release and new down can share one egui frame. This is
            // not proof of one uninterrupted press on the current footer.
            self.pointer_down = false;
            return ProgressEdges { fresh: true, pointer_release: false };
        }
        if pressed && down {
            self.pointer_down = true;
        }
        let pointer_release = released && self.pointer_down;
        if released || !down {
            self.pointer_down = false;
        }
        ProgressEdges { fresh: true, pointer_release }
    }

    fn owns_frame(&self, owner: ProgressOwner, frame: u64) -> bool {
        self.last == Some((owner, frame))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn owned_progress_action(edges: ProgressEdges, owner_still_current: bool,
    keyed: Option<ProgressAction>, clicked: Option<ProgressAction>,
) -> Option<ProgressAction> {
    if !owner_still_current || !edges.fresh { return None; }
    merge_progress_actions(keyed, clicked.filter(|_| edges.pointer_release))
}

fn merge_progress_actions(keyed: Option<ProgressAction>, clicked: Option<ProgressAction>) -> Option<ProgressAction> {
    if keyed == Some(ProgressAction::Close) || clicked == Some(ProgressAction::Close) {
        Some(ProgressAction::Close)
    } else if keyed == Some(ProgressAction::Cancel) || clicked == Some(ProgressAction::Cancel) {
        Some(ProgressAction::Cancel)
    } else {
        keyed.or(clicked)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn progress_context_eligible(pad_present: bool, final_owner: bool, higher_surface: bool,
    context_valid: bool, focused: bool,
) -> bool {
    pad_present && final_owner && !higher_surface && context_valid && focused
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn native_launch_surface_owned(app: &SteamApp, ctx: &egui::Context) -> bool {
    app.bigpicture.active && app.bigpicture.launch_modal_owns_input()
        && !app.bigpicture.pin_modal_open() && !app.bigpicture.is_lock_screen_active()
        && !app.bigpicture.cloud_conflict.is_open() && !app.overlay.is_visible()
        && !app.exiting && app.state.phase == client::state::Phase::LoggedIn
        && app.state.steam_id != 0 && app.state.launch_epoch != 0
        && crate::bigpicture::handoff::focused(ctx) && !ctx.will_discard()
}

// A current actor turn may establish the visible popup, but another
// same-game turn (including an old one during a new copy's admission)
// cannot supply its stage, cancellation or foreground identity.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn progress_turn_for_popup(progress:&LaunchProgress,state:&client::State,p:&LaunchPopup)
    -> (Option<client::LaunchScope>,bool) {
    let bound=progress.scoped_popup.filter(|b|b.instance==p.instance);
    let current=state.launch_scope.filter(|s|s.owner==state.steam_id
        && s.login_epoch==state.launch_epoch);
    let exact=current.filter(|s|bound.is_some_and(|b|
        b.matches(s.owner,s.login_epoch,s.app_id,s.turn,p.instance)));
    let superseded=bound.is_some()&&current.is_some()&&exact.is_none();
    (exact,superseded)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn native_progress_owner(app: &SteamApp, ctx: &egui::Context, pad_present: bool) -> Option<ProgressOwner> {
    let p = app.launch_popup.as_ref()?;
    let (launch,superseded)=progress_turn_for_popup(&app.launch_progress,&app.state,p);
    let valid = matches!(p.stage, Stage::Launching) && p.app_id != 0 && !superseded
        && app.launch_progress.progress_modal_owner == Some(p.instance)
        && app.state.playing.is_none() && app.state.launching.is_none_or(|id| id == p.app_id);
    let higher = app.bigpicture.pin_modal_open() || app.bigpicture.is_lock_screen_active()
        || app.bigpicture.cloud_conflict.is_open() || app.overlay.is_visible();
    if !progress_context_eligible(pad_present, native_launch_surface_owned(app, ctx),
        higher, valid, crate::bigpicture::handoff::focused(ctx)) {
        return None;
    }
    let screen = ctx.content_rect();
    if !screen.is_finite() || !screen.is_positive() { return None; }
    let steam = crate::bigpicture::is_steam_skin_ctx(ctx);
    let pixels_per_point = ctx.pixels_per_point();
    let picture_scale = app.bigpicture.compute_scale(ctx, screen, app.prefs.bigpicture_scale);
    let layout_scale = if steam {
        chrome::steam_launcher_css_scale(screen, picture_scale, pixels_per_point)
    } else {
        picture_scale
    };
    let preparation = if launch.is_some(){app.launch_progress.for_app(p.app_id)}else{Preparation::Pending};
    let preparation = if steam { steam_launch_preparation(preparation, p.app_id, app.state.playing) }
        else { preparation };
    let cancel_scope = p.native_cancel_scope(&app.launch_progress, &app.state);
    let abort = steam.then(|| p.steam_abort_clock.presented(
        true, preparation, p.cancel_request, cancel_scope, ctx.input(|i| i.time),
    ));
    let steam_phase = if steam { launch.map(|s| s.phase) } else { None };
    // Numeric ticks may repaint the status, but must not continually rearm B.
    let shader_kind = if steam { popup_shader_stage(&app.state, &app.launch_progress, p, &app.local)
        .map(|stage| std::mem::discriminant(&stage)) } else { None };
    Some(ProgressOwner { account: app.state.steam_id, login_epoch: app.state.launch_epoch,
        app: p.app_id, instance: p.instance, turn: launch.map(|s| s.turn),
        steam_phase, shader_kind, preparation, abort, cancel_available: cancel_scope.is_some(),
        viewport: [screen.min.x.to_bits(), screen.min.y.to_bits(), screen.max.x.to_bits(),
            screen.max.y.to_bits(), pixels_per_point.to_bits()],
        layout_scale: layout_scale.to_bits() })
}

impl LaunchPopup {
    pub(crate) fn menu_instance(&self) -> u64 { self.instance }

    fn progress_widget_generation(&self) -> u64 {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.progress_input.generation }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { 0 }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn revoke_progress_input(&mut self) {
        self.progress_input.revoke();
        self.focus = PopupFocus::default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.cancel_arm = CancelArm::default(); }
    }

    // A false enqueue has no accepted ticket nor a cause from the worker.
    // Keep the original Failed card; do not rewrite its cause as family
    // occupancy or convert it into progress. A separate deliberate detail
    // action can show current copy availability through the normal UI.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn note_retry_enqueue(&mut self, queued: bool, offline_recovery: bool) {
        if matches!(self.stage, Stage::Failed { .. }) {
            self.retry_not_queued = !queued;
            if queued {
                // An acknowledged channel enqueue is not a launch success,
                // but the waiting card is a new attempt, not the old failure.
                self.review_failure = None;
                // This original offline recovery card spends its one retry
                // only when the request actually queues. A rejected channel
                // send still requires a fresh presentation and confirmation.
                if offline_recovery { self.retry_allowed = false; }
            }
            if !queued {
                self.failure_focus = FailureFocus::default();
            }
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn present_copy_admission_failure(&mut self, failure: CopyAdmissionFailure, now: f64) -> bool {
        // A rejected *queued* attempt owns its own failure copy. A false
        // enqueue never reaches this path and keeps the original failure.
        if !matches!(self.stage, Stage::Launching | Stage::Failed { .. }) { return false; }
        self.stage = Stage::Failed { message: failure.message().into(), preformatted: true };
        // A new exact admission receipt replaces the old cause, never text.
        self.device_busy_denial = None;
        self.native_failure = None;
        self.scoped_failure_message = None;
        self.review_failure = None;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.verify_offer = None; self.recheck_offer = None; self.family_recheck = None; }
        self.since = now;
        self.revoke_progress_input();
        self.failure_focus = FailureFocus::default();
        self.cancel_request = CancelRequest::Idle;
        self.cancel_unavailable = false;
        self.retry_not_queued = false;
        self.clear_preparation_feedback();
        true
    }

    fn clear_preparation_feedback(&mut self) {
        self.preparation_detail = None;
        self.shader_detail = None;
        self.shader_progress = None;
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn set_shader_feedback(&mut self, stage: Option<client::LaunchPreparationStage>) {
        self.shader_detail = stage.and_then(shader_stage_detail);
        self.shader_progress = stage.and_then(shader_stage_progress);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn native_cancel_scope(&self, progress: &LaunchProgress, state: &client::State) -> Option<client::LaunchScope> {
        let bound = progress.scoped_popup?;
        let current = state.pending_launch_cancel_scope(self.app_id)?;
        (bound.matches(current.owner,current.login_epoch,current.app_id,current.turn,self.instance)
            && matches!(self.stage, Stage::Launching) && self.cancel_request.can_request()
            && progress.cancel_turn_available(&current)
            && state.playing.is_none() && self.copy_pending.is_none()
            && self.copy_origin.as_ref().is_none_or(|(ticket, scope)|
                scope.is_some_and(|copy| copy.same_turn(&current))
                    && state.launch_copy_receipt.as_ref().is_some_and(|receipt|
                        receipt.ticket.same_attempt(ticket)
                            && matches!(receipt.status, client::LaunchCopyStatus::Accepted(accepted) if accepted.same_turn(&current)))))
            .then_some(current)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn expect_initial_copy(&mut self, ticket: client::LaunchCopyTicket) {
        self.copy_origin = Some((ticket.clone(), None));
        self.copy_pending = Some((ticket, None));
        self.offline_shader_copy = None;
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn expect_offline_shader_copy(
        &mut self, state: &client::State, game: &model::InstalledGame,
        volume: local::odin_storage::LibraryId,
    ) {
        if self.app_id != game.app_id || self.copy_origin.is_some() || self.copy_pending.is_some()
            || self.offline_shader_copy.is_some() || !matches!(self.stage, Stage::Launching)
        {
            return;
        }
        self.offline_shader_copy = client::shaders::OfflineShaderDisplayCopy::capture(state, game, volume)
            .map(|copy| (copy, None));
    }

    pub fn new(app_id: AppId, name: String, now: f64) -> Self {
        static NEXT_INSTANCE: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        Self {
            instance: NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            app_id,
            name,
            since: now,
            stage: Stage::Launching,
            focus: PopupFocus::default(),
            failure_focus: FailureFocus::default(),
            native_failure: None,
            scoped_failure_message: None,
            review_failure: None,
            failed_cloud_pending: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            verify_offer: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            verify_generation: 0,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            recheck_offer: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            recheck_generation: 0,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            family_recheck: None,
            cancel_request: CancelRequest::Idle,
            cancel_unavailable: false,
            retry_allowed: true,
            retry_not_queued: false,
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            device_busy_denial: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            prefix_cleanup_scope: None,
            preparation_detail: None,
            shader_detail: None,
            shader_progress: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            cancel_arm: CancelArm::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            steam_abort_clock: SteamAbortClock::default(),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            progress_input: ProgressInput::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            copy_origin: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            copy_pending: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            offline_shader_copy: None,
        }
    }
}

/// Return ownership of the composited progress modal, if any, while
/// retiring the already verified matching popup synchronously.
pub(crate) fn retire_verified_start(
    popup: &mut Option<LaunchPopup>, progress: &mut LaunchProgress, app_id: AppId,
    receipt: StartReceipt,
) -> Option<bool> {
    if receipt != StartReceipt::VerifiedGameWindow
        || !popup.as_ref().is_some_and(|p| p.app_id == app_id && matches!(p.stage, Stage::Launching))
    {
        return None;
    }
    popup.take().map(|p| progress.take_owned_progress_modal(&p))
}

/// Only a different genuinely applied game may retire a still-visible native
/// Failed card. This does not change any launch-dialog or higher-modal flags.
pub(crate) fn retire_superseded_native_failure(popup: &mut Option<LaunchPopup>, state: &client::State, started: AppId) -> bool {
    let stale = popup.as_ref().is_some_and(|p| {
        let pending = {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] { p.copy_pending.is_some() }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))] { false }
        };
        !pending && matches!(p.stage, Stage::Failed { preformatted: true, .. })
            && p.native_failure.is_some_and(|origin| origin.other_game_started(state, p.app_id, p.instance, started))
    });
    if stale { *popup = None; }
    stale
}

fn launch_card_is_new(popup: Option<&LaunchPopup>, app_id: AppId, new_copy: bool) -> bool {
    new_copy || !popup.is_some_and(|p| p.app_id == app_id && matches!(p.stage, Stage::Launching))
}

/// BP Play already issued the command. Do not launch twice or reset the focus/age
/// of a pending card; desktop Library retains its old UI.
pub(crate) fn on_library_launch_sent(
    popup: &mut Option<LaunchPopup>, big_picture: bool, app_id: AppId, name: &str, now: f64,
) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let ticket = LIBRARY_COPY.with(|pending| pending.borrow_mut().take())
        .filter(|ticket| ticket.app_id() == app_id && !ticket.expired());
    // A different accepted-to-channel selected-copy ticket is a new
    // attempt even for the same AppId. It starts an unbound waiting card;
    // only the actor can subsequently grant admission.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let new_copy = ticket.as_ref().is_some_and(|ticket| popup.as_ref().is_none_or(|p|
        p.copy_pending.as_ref().map(|(old,_)|old)
            .or_else(||p.copy_origin.as_ref().map(|(old,_)|old))
            .is_none_or(|old| !old.same_attempt(ticket))));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let new_copy = false;
    if big_picture && launch_card_is_new(popup.as_ref(), app_id, new_copy) {
        #[allow(unused_mut)]
        let mut new_popup = LaunchPopup::new(app_id, name.to_owned(), now);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(ticket) = ticket { new_popup.expect_initial_copy(ticket); }
        *popup = Some(new_popup);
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
                ProgressAction::Cancel | ProgressAction::SkipShaders => ProgressAction::Close,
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

fn nav_policy(app: &SteamApp, ctx: &egui::Context) -> PlaybackPolicy {
    let host = ctx.data(|d| d.get_temp::<PlaybackPolicy>(egui::Id::unique("aurora_nav_sound_policy")));
    PlaybackPolicy {
        ui_nav_sounds: app.prefs.ui_nav_sounds,
        do_not_disturb: app.prefs.do_not_disturb,
        system_muted: host.is_some_and(|status| status.system_muted),
        volume_percent: host.and_then(|status| status.volume_percent),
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

// Only whole backend messages from proton_preflight.rs and odin_launch.rs
// carry a dependency diagnosis here. A formatted tool name or a diagnostic
// containing a path/argument is not a typed receipt; do not parse or echo it.
fn exact_launch_dependency_copy(error: &str, zh_cn: bool, native_scoped: bool) -> Option<&'static str> {
    if native_scoped {
        const NATIVE_EXACT: &[&str] = &[
            "The game folder is unavailable. Check the library drive or SD card.",
            "The selected removable library is unavailable. Reconnect the same SD card or drive, then return to the game and retry.",
            "The game library manifest is missing or the library drive is unmounted. Reconnect the SD card or verify the game files.",
            "The game working folder is unavailable. Verify the game files.",
            "No installed game executable matches the available launch options. Check the library drive and verify the game files.",
            "The Steam library used for Proton is unavailable. Check the library folder.",
            "The installed game files do not match the saved platform. Open Compatibility and choose an installed version.",
            "Network services are unavailable while offline. Ordinary local launches do not switch to official Steam.",
            "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.",
            "Cannot read the compatibility tool or its runtime. Check library permissions and refresh.",
            "The selected Proton launcher is not executable. Check its permissions or select another version in Compatibility.",
            "Cannot access the selected Proton launcher. Check library drive permissions or select another version in Compatibility.",
            "The Steam Linux Runtime entry point is not executable. Check its permissions or choose another Proton version.",
            "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.",
            "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game.",
            "No compatible Proton installation was found. Check the library drive and installed tools.",
            "The saved compatibility preference is invalid or stale. Open Compatibility and choose a valid tool.",
        ];
        if let Some(key) = NATIVE_EXACT.iter().copied().find(|key| *key == error) {
            return Some(i18n::tr(key));
        }
    }
    let copy = match error {
        "The compatibility tool cannot be executed. Check the library mount and file permissions, or reinstall the selected tool." =>
            if zh_cn { "兼容工具无法执行。请检查库挂载和文件执行权限，或重新安装所选工具。" }
            else { t!("The compatibility tool cannot be executed. Check the library mount and file permissions, or reinstall the selected tool.") },
        "This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool." =>
            if zh_cn { "此兼容工具在 ARM64 上需要 x86 转译。请核对 FEX/binfmt，或选择已安装的原生 ARM64 工具。" }
            else { t!("This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool.") },
        // The x86-64 host diagnosis is only possible on the ordinary route.
        "This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings." if !native_scoped =>
            if zh_cn { "此 ARM64 兼容工具无法在 x86-64 主机运行。请在属性的兼容性中选择已安装的 x86-64 工具。" }
            else { t!("This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings.") },
        "The Proton prefix contains an invalid registry file or drive_c directory. Back up this game's prefix and repair it before retrying." =>
            if zh_cn { "Proton 前缀中的注册表文件或 drive_c 目录无效。请先备份本游戏前缀，再修复并重试。" }
            else { t!("The Proton prefix contains an invalid registry file or drive_c directory. Back up this game's prefix and repair it before retrying.") },
        "Cannot inspect the Proton prefix. Check access to this game's compatdata directory." =>
            if zh_cn { "无法检查 Proton 前缀。请核对本游戏 compatdata 目录的访问权限。" }
            else { t!("Cannot inspect the Proton prefix. Check access to this game's compatdata directory.") },
        "The Proton prefix is unavailable. Check free space and write access to the game library." =>
            if zh_cn { "Proton 前缀不可用。请检查库的剩余空间和写入权限；尚不能确定具体原因。" }
            else { t!("The Proton prefix is unavailable. Check free space and write access to the game library.") },
        _ => return None,
    };
    Some(copy)
}

/// Format a launch failure error into `(translated_raw_error, optional_localized_guidance)`.
/// Ordinary local/environment faults never request an official Steam handoff.
fn exact_launch_fault_copy(error: &str, zh_cn: bool) -> Option<(String, Option<String>)> {
    if let Some(zh) = exact_launch_dependency_copy(error.trim(), true, false) {
        return Some((if zh_cn { zh.to_owned() } else { i18n::tr_dyn(error).trim().to_owned() }, None));
    }
    // These ordinary-path diagnoses are not used for scoped dependency copy.
    let zh = match error.trim() {
        "Invalid launch options. Remove control characters and check paired quotes, or clear the game's custom launch options and retry." =>
            "启动选项无效。请检查控制字符和成对引号，或自行清除游戏自定义启动项后重试。",
        "Selected Wine version is unavailable or conflicts with the per-game ARM64 Proton. Refresh the Wine selection or clear it." =>
            "所选 Wine 版本不可用或与本游戏的 ARM64 Proton 冲突。请刷新或清除 Wine 选择；原设置未自动修改。",
        "Conflicting frame-generation or launch wrappers were requested. Review Launch Options and plugin settings. Your settings were kept." =>
            "请求的帧生成或启动包装器存在冲突。请检查启动选项和插件设置；原设置已保留。",
        _ => return None,
    };
    Some((if zh_cn { zh.to_owned() } else { i18n::tr_dyn(error).trim().to_owned() }, None))
}

fn format_launch_failure_copy(error: &str, zh_cn: bool) -> (String, Option<String>) {
    if let Some(copy) = exact_launch_fault_copy(error, zh_cn) { return copy; }
    if is_preformatted_offline_prompt(error) {
        return (client::offline_launch_prompt("").full_message(), None);
    }
    let diag = client::diagnose_ordinary_launch_error(error);
    let raw = if let Some(code) = error.strip_prefix("Unexpected exit code ")
        .and_then(|value| value.parse::<i32>().ok()).filter(|code| format!("Unexpected exit code {code}") == error)
    {
        format!("Unexpected exit code {code}")
    } else if let Some(copy) = exact_launch_dependency_copy(error, zh_cn, true) {
        copy.to_owned()
    } else if client::missing_compat_tool_name(error).is_some() {
        t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.").to_owned()
    } else {
        // Use the public exact contract only, never unknown raw error text,
        // path components, process arguments, HTTP bodies or identifiers.
        let exact = client::LaunchOutcome::Failed(error.to_owned());
        let copy = scoped_failure_copy_for_target(&exact, true, zh_cn)
            .unwrap_or(t!("Launch failed. The game was not started."));
        if copy == t!("Launch failed. The game was not started.") {
            // An unbound notice has no receipt proving whether a game started.
            t!("Launch failed").to_owned()
        } else { copy.to_owned() }
    };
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
        // The raw diagnostic is never the rendered text, so its containing
        // a recovery sentence cannot suppress the actual visible guidance.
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

/// Legacy offline "preformatted" strings can be raw diagnostic.full_message
/// or contain the game name. Only exact current scoped producers may bypass
/// the safe-copy classifier; no arbitrary legacy detail is ever displayed.
fn format_visible_launch_failure(error: &str, preformatted: bool, trusted_scope: bool, zh_cn: bool) -> (String, Option<String>) {
    if preformatted && !trusted_scope {
        if is_preformatted_offline_prompt(error) {
            return (client::offline_launch_prompt("").full_message(), None);
        }
        // Fixed admission messages (no payload) are constructed locally.
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        for failure in [CopyAdmissionFailure::Unavailable, CopyAdmissionFailure::Unconfirmed, CopyAdmissionFailure::OtherDeviceBusy] {
            if error == failure.message() { return (error.to_owned(), None); }
        }
        if error.starts_with("Offline:") || client::diagnose_ordinary_launch_error(error).fault == client::OrdinaryLaunchFault::OfflineUnavailable {
            return (t!("The game could not start offline.").to_owned(), None);
        }
        return format_launch_failure_for_stage(error, false, zh_cn);
    }
    format_launch_failure_for_stage(error, preformatted, zh_cn)
}

fn current_scoped_failure_copy<'a>(popup: &'a LaunchPopup, state: &client::State) -> Option<&'a str> {
    let (scope, copy) = popup.scoped_failure_message.as_ref()?;
    (scope.owner != 0 && scope.owner == state.steam_id && scope.login_epoch != 0
        && scope.login_epoch == state.launch_epoch && scope.app_id != 0 && scope.app_id == popup.app_id
        && scope.turn != 0 && state.phase == client::state::Phase::LoggedIn
        && state.launch_scope.as_ref() == Some(scope)
        && matches!(state.launch_outcome, Some(client::LaunchOutcome::Failed(_) | client::LaunchOutcome::CloudFailed(_)))
        && popup.native_failure.is_none_or(|origin| origin.current(popup, state))
        && popup.review_failure.is_none_or(|origin| origin.current(popup, state)))
        .then_some(copy.as_str())
}

// Only the exact current actor outcome can mark this as offline recovery.
// A generic Offline result is evidence of an unavailable path, not a
// missing per-game licence. Never infer it from translated/unscoped text.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn current_offline_recovery(popup: &LaunchPopup, state: &client::State) -> bool {
    matches!(&popup.stage, Stage::Failed { .. })
        && matches!(state.launch_outcome.as_ref(), Some(client::LaunchOutcome::Failed(reason))
            if reason == "Offline")
        && current_scoped_failure_copy(popup, state).is_some()
}

// Only the current authenticated actor turn may expose safe phase metadata.
// No raw worker text, path, account/turn IDs or diagnostic arguments appear.
fn scoped_technical_detail(scope: &client::LaunchScope, outcome: &client::LaunchOutcome) -> Option<String> {
    use client::{LaunchPhase, LaunchOutcome, NativeLauncherReason};
    if !matches!(outcome, LaunchOutcome::Failed(_)) { return None; }
    let phase = match scope.phase {
        LaunchPhase::Prepare => t!("Preparing to launch…"),
        LaunchPhase::Cloud => return None, // keep the independent Cloud review UI
        LaunchPhase::Spawn => t!("Launching…"),
    };
    let detail = match (scope.phase, outcome.native_preparation_exit_detail()) {
        (LaunchPhase::Spawn, Some(NativeLauncherReason::Code(code))) =>
            t!("Launcher exit code {code} before the game window was ready.", code = code).to_string(),
        (LaunchPhase::Spawn, Some(NativeLauncherReason::Signal(signal))) =>
            t!("A system signal ({signal}) terminated the launcher before the game window was ready.", signal = signal).to_string(),
        _ => t!("Launch failed").to_owned(),
    };
    Some(format!("{phase}\n{detail}"))
}

#[cfg(test)]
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
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let btn_h = (48.0 * s).max(48.0);
    let btn_w = (galley.size().x + 36.0 * s).max(112.0 * s).min(ui.available_width().max(80.0));
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(btn_w, btn_h), sense);
    paint_steam_failure_pill(ui.painter(), rect, galley, pal, danger, focused, enabled, resp.hovered(), s);
    resp
}

fn paint_steam_failure_pill(
    p: &egui::Painter, rect: egui::Rect, label: std::sync::Arc<egui::Galley>,
    pal: &SteamModalPalette, danger: bool, focused: bool, enabled: bool, hovered: bool, s: f32,
) {
    // SteamOS RE-3/SH-5 focus grammar: sharp 2px corners, pure #FFFFFF fill + #0E141B dark ink
    // on focused buttons with zero accent-blue outer/inner ring.
    let radius = CornerRadius::same(2);
    let (fill, text_col, border_col) = if !enabled {
        (pal.disabled_fill, pal.disabled_text, Some(pal.card_border))
    } else if focused {
        (Color32::WHITE, Color32::from_rgb(0x0e, 0x14, 0x1b), None)
    } else if danger {
        let base = pal.destructive_accent.gamma_multiply(0.88);
        let f = if hovered {
            w::mix(base, pal.destructive_accent, 0.24)
        } else {
            base
        };
        (f, pal.button_text, Some(pal.destructive_accent))
    } else {
        let f = if hovered {
            w::mix(pal.button_fill, pal.accent_blue, 0.16)
        } else {
            pal.button_fill
        };
        (f, pal.button_text, Some(pal.card_border))
    };
    p.rect_filled(rect, radius, fill);
    if let Some(stroke_col) = border_col {
        p.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0 * s, stroke_col),
            StrokeKind::Inside,
        );
    }
    p.with_clip_rect(rect).galley(rect.center() - label.size() * 0.5, label, text_col);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum FailureAction {
    Retry,
    PlayAfterCloudFailure,
    Verify,
    RecheckFamily,
    ShowTechnical,
    HideTechnical,
    #[default]
    Close,
}

impl FailureAction {
    fn label(self) -> &'static str {
        match self { Self::Retry => t!("Retry"), Self::PlayAfterCloudFailure => cloud_failure_action_label(), Self::Verify => t!("Verify integrity of game files"), Self::RecheckFamily => t!("Check family copy availability"),
            Self::ShowTechnical => t!("Show details"), Self::HideTechnical => t!("Hide details"), Self::Close => t!("Close") }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct FailureButtonRects {
    retry: Option<egui::Rect>,
    verify: Option<egui::Rect>,
    close: Option<egui::Rect>,
}
impl FailureButtonRects {
    fn complete(self, retryable: bool, verifyable: bool) -> bool {
        self.close.is_some() && (!retryable || self.retry.is_some()) && (!verifyable || self.verify.is_some())
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FailureButtons {
    rects: FailureButtonRects,
    selected_visible: bool,
    clicked: Option<FailureAction>,
}

#[derive(Clone, Copy, Debug)]
struct FailureGeometry {
    identity: egui::Id,
    frame: u64,
    buttons: FailureButtonRects,
}

#[derive(Clone, Copy, Debug, Default)]
struct FailureFocus {
    selected: FailureAction,
    opened_frame: Option<u64>,
    // Separate from the shared D01 pointer/readiness gate: a keyboard
    // Enter/Space that began before review must not repeat across it.
    confirm_key_held: bool,
    confirm_key_release_frame: Option<u64>,
    pointer_held: bool,
    pointer_release_frame: Option<u64>,
    geometry: Option<FailureGeometry>,
    reading: Option<(egui::Id, egui::Id)>,
    reading_owner_frame: Option<u64>,
    details_open: bool,
    device_gate_seen: Option<(DeviceRetryGate, Option<std::time::Instant>)>,
    offline_retry_seen: Option<bool>,
}

impl FailureFocus {
    fn observe_offline_retry(&mut self, current: Option<bool>) -> bool {
        if self.offline_retry_seen == current { return false; }
        self.offline_retry_seen = current;
        // Reconnecting or losing a retry candidate is not a new consent
        // gesture. Require a new painted target on both skins.
        self.selected = FailureAction::Close;
        self.geometry = None;
        self.opened_frame = None;
        true
    }

    fn observe_device_gate(&mut self, witness: (DeviceRetryGate, Option<std::time::Instant>)) -> bool {
        let changed = self.device_gate_seen.replace(witness).is_some_and(|prior| prior != witness);
        if changed {
            // A gate flip is a new actionable presentation, not a new
            // popup. Retire old button geometry and re-arm from Close.
            self.selected = FailureAction::Close;
            self.geometry = None;
            self.opened_frame = None;
        }
        changed
    }

    fn steam_read_visit(&mut self, detail: egui::Id, frame: u64) -> egui::Id {
        if self.reading.is_none_or(|(prior, _)| prior != detail) {
            // Reflow alone is not a new story. A new failure or retry phase is,
            // even if the popup instance stays open and later shows the same copy.
            self.reading = Some((detail, detail.with(frame)));
            self.selected = FailureAction::Close;
            self.geometry = None;
            self.reading_owner_frame = None;
            self.details_open = false;
        }
        self.reading.expect("failure reading visit assigned").1
    }

    fn technical_action(&self) -> FailureAction {
        if self.details_open { FailureAction::HideTechnical } else { FailureAction::ShowTechnical }
    }

    fn toggle_technical(&mut self, action: FailureAction) -> bool {
        if action != self.technical_action() { return false; }
        self.details_open = !self.details_open;
        self.selected = self.technical_action();
        self.geometry = None;
        true
    }

    fn steam_read_input_continuous(&mut self, frame: u64, owned: bool) -> bool {
        if !owned {
            self.reading_owner_frame = None;
            return false;
        }
        // The first real owner frame of a replacement reason/waiting card
        // consumes the preceding stage's B/direction. Subsequent B remains
        // immediate during animation; no need for positive-action readiness.
        let continuous = self.reading_owner_frame.is_some_and(|last| last.checked_add(1) == Some(frame));
        self.reading_owner_frame = Some(frame);
        continuous
    }

    // Close is the safe initial action. The opener's Enter/A must be eaten
    // on the first painted frame, not delivered to either the card or tile.
    #[cfg(test)]
    fn step(&mut self, frame: u64, retryable: bool, dir: i8, accept: bool, back: bool) -> Option<FailureAction> {
        self.step_options(frame, retryable, false, dir, accept, back)
    }

    fn step_options(&mut self, frame: u64, retryable: bool, verifyable: bool, dir: i8, accept: bool, back: bool) -> Option<FailureAction> {
        self.step_secondary(frame, retryable, verifyable.then_some(FailureAction::Verify), dir, accept, back)
    }

    fn step_secondary(&mut self, frame: u64, retryable: bool, secondary: Option<FailureAction>, dir: i8, accept: bool, back: bool) -> Option<FailureAction> {
        let armed = frame > *self.opened_frame.get_or_insert(frame);
        let rows = [FailureAction::Retry, secondary.unwrap_or(FailureAction::Verify), FailureAction::Close];
        let enabled = |a| match a { FailureAction::Retry=>retryable,
            FailureAction::Verify | FailureAction::RecheckFamily | FailureAction::ShowTechnical | FailureAction::HideTechnical
                 | FailureAction::PlayAfterCloudFailure => secondary == Some(a), FailureAction::Close=>true };
        let mut current = rows.iter().position(|&a| a==self.selected && enabled(a)).unwrap_or(2);
        let old_valid = enabled(self.selected);
        if dir < 0 {
            if let Some(next)=(0..current).rev().find(|&i|enabled(rows[i])) {current=next;}
        } else if dir > 0 {
            if let Some(next)=(current+1..rows.len()).find(|&i|enabled(rows[i])) {current=next;}
        }
        self.selected=rows[current];
        if back { Some(FailureAction::Close) }
        else if armed && accept && (old_valid || self.selected == FailureAction::Close) { Some(self.selected) }
        else { None }
    }

    fn steam_geometry_stable(
        &mut self, frame: u64, identity: egui::Id, buttons: FailureButtonRects,
        retryable: bool, verifyable: bool, painted: bool,
    ) -> bool {
        let complete = painted && buttons.complete(retryable, verifyable);
        // D01 credits the prior complete pass separately; also require its
        // actual button hit boxes, not just the shell, to match this frame.
        let stable = complete && self.geometry.is_some_and(|prior|
            prior.identity == identity && prior.frame.checked_add(1) == Some(frame)
                && prior.buttons == buttons);
        self.geometry = complete.then_some(FailureGeometry { identity, frame, buttons });
        stable
    }

    fn steam_confirm_allowed(
        &mut self, frame: u64, presented: bool, key_down: bool, key_released: bool,
        pointer_down: bool, pointer_released: bool,
    ) -> bool {
        let retiring = !presented || self.confirm_key_held || self.pointer_held
            || self.confirm_key_release_frame == Some(frame) || self.pointer_release_frame == Some(frame);
        if retiring && key_down {
            self.confirm_key_held = true;
        }
        if retiring && pointer_down {
            self.pointer_held = true;
        }
        if !key_down && (self.confirm_key_held || (retiring && key_released)) {
            self.confirm_key_held = false;
            self.confirm_key_release_frame = Some(frame);
        }
        if !pointer_down && (self.pointer_held || (retiring && pointer_released)) {
            self.pointer_held = false;
            self.pointer_release_frame = Some(frame);
        }
        presented && !self.confirm_key_held && !self.pointer_held
            && self.confirm_key_release_frame != Some(frame) && self.pointer_release_frame != Some(frame)
    }
}

#[derive(Default)]
struct FailureKeys {
    direction: i8,
    accept: bool,
    back: bool,
    fresh: bool,
    down: bool,
    released: bool,
    reading_gesture: bool,
    scroll: Option<(i8, bool)>,
}

impl FailureKeys {
    fn suppress_confirmation_while_reading(&mut self) {
        self.reading_gesture = true;
        self.accept = false;
        self.direction = 0;
    }
}

fn failure_keys(ctx: &egui::Context, owned: bool, steam: bool, pad: (i8, bool, i8), dismiss: bool) -> FailureKeys {
    ctx.input_mut(|i| {
        let mut out = FailureKeys {
            down: i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space),
            released: i.key_released(egui::Key::Enter) || i.key_released(egui::Key::Space),
            ..FailureKeys::default()
        };
        if !owned { return out; }
        out.fresh = i.events.iter().any(|event| matches!(event, egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: false, modifiers, ..
        } if modifiers.matches_logically(egui::Modifiers::NONE)));
        let left = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft);
        let right = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight);
        let enter = i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
        let space = i.consume_key(egui::Modifiers::NONE, egui::Key::Space);
        let esc_fresh = i.events.iter().any(|event| matches!(event, egui::Event::Key {
            key: egui::Key::Escape, pressed: true, repeat: false, modifiers, ..
        } if modifiers.matches_logically(egui::Modifiers::NONE)));
        let esc = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        out.direction = if left { -1 } else if right { 1 } else { pad.0 };
        out.accept = if steam { pad.1 || out.fresh } else { pad.1 || enter || space };
        out.back = dismiss || if steam { esc_fresh } else { esc };
        if steam {
            let page_up = i.consume_key(egui::Modifiers::NONE, egui::Key::PageUp);
            let page_down = i.consume_key(egui::Modifiers::NONE, egui::Key::PageDown);
            let up = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
            let down = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
            let delta = match (page_up || up, page_down || down) {
                (true, false) => -1,
                (false, true) => 1,
                _ => 0,
            };
            let keyboard_read = page_up || page_down || up || down;
            out.scroll = if keyboard_read { (delta != 0).then_some((delta, page_up || page_down)) }
                else { (pad.2 != 0).then_some((pad.2, false)) };
            out.reading_gesture = keyboard_read || pad.2 != 0;
            if out.reading_gesture {
                // Reading and a queued confirmation/direction may arrive in
                // one batch. Keep the selected footer action unchanged.
                out.suppress_confirmation_while_reading();
            }
        }
        out
    })
}

// Observe the real visible reading pane before its ScrollArea consumes input.
// A body contact (including a touch moving over the fixed footer) is reading,
// not fresh consent for a simultaneously queued keyboard/pad action.
fn failure_read_pointer_gesture(ctx: &egui::Context, body: egui::Rect) -> bool {
    body.is_finite() && body.is_positive() && ctx.input(|i| {
        let hovered = i.pointer.hover_pos().is_some_and(|pos| body.contains(pos));
        let wheel = hovered && (i.smooth_scroll_delta.y != 0.0
            || i.raw.events.iter().any(|event| matches!(event,
                egui::Event::MouseWheel { delta, .. } if delta.y != 0.0)));
        let held = i.pointer.primary_down()
            && i.pointer.press_origin().is_some_and(|pos| body.contains(pos));
        let contact = i.raw.events.iter().any(|event| match event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, .. }
            | egui::Event::Touch { pos, .. } => pos.is_finite() && body.contains(*pos),
            _ => false,
        });
        wheel || held || contact
    })
}

fn legacy_failure_key_action(
    failure: &mut FailureFocus, frame: u64, retryable: bool, legacy_secondary: Option<FailureAction>,
    keys: FailureKeys, pad_accept: bool, cloud_arm: bool,
) -> Option<FailureAction> {
    // Retry is a fresh confirmation of the already selected action, not
    // a navigation edge or the repeat of a key held over the failure.
    failure.step_secondary(frame, retryable, legacy_secondary, keys.direction, keys.accept, keys.back)
            .filter(|a| *a != FailureAction::Retry || (keys.direction == 0 && (keys.fresh || pad_accept)))
            .filter(|a| *a != FailureAction::PlayAfterCloudFailure || (cloud_arm && keys.direction == 0 && (keys.fresh || pad_accept)))
}

fn merge_failure_actions(first:Option<FailureAction>,second:Option<FailureAction>)->Option<FailureAction>{
    if first==Some(FailureAction::Close) || second==Some(FailureAction::Close) {
        Some(FailureAction::Close)
    } else if first.is_some() && second.is_some() && first != second {
        None // conflicting positive actions cannot claim the same edge
    } else { first.or(second) }
}

#[cfg(test)]
#[test]
fn w43_native_game_file_only_exact_and_verified_affordance_never_confuses_retry() {
    use client::LaunchOutcome as O;
    let exact=O::Failed(NATIVE_GAME_FILE.into());
    assert!(native_missing_executable(&exact,true));
    assert!(!native_missing_executable(&exact,false));
    assert!(!native_missing_executable(&O::CloudFailed(NATIVE_GAME_FILE.into()),true));
    assert!(!native_missing_executable(&O::Failed(format!("{NATIVE_GAME_FILE} synthetic secret")),true));
    assert_eq!(scoped_failure_copy_for_target(&exact,true,false),
        Some(t!("The game executable is missing. Verify the game files.")));
    assert_eq!(scoped_failure_copy_for_target(&O::Failed(format!("prefix {NATIVE_GAME_FILE}")),true,false),
        Some(t!("Launch failed. The game was not started.")));
    let mut focus=FailureFocus::default();
    assert_eq!(focus.step_options(1,true,true,-1,true,false),None);
    assert_eq!(focus.selected,FailureAction::Verify);
    assert_eq!(focus.step_options(2,true,true,0,true,false),Some(FailureAction::Verify));
    assert_eq!(focus.step_options(3,true,true,-1,false,false),None);
    assert_eq!(focus.selected,FailureAction::Retry);
    assert_eq!(focus.step_options(4,true,true,0,true,true),Some(FailureAction::Close));
    assert_eq!(merge_failure_actions(Some(FailureAction::Verify),Some(FailureAction::Retry)),None);
    assert_eq!(merge_failure_actions(Some(FailureAction::Verify),Some(FailureAction::Close)),Some(FailureAction::Close));
    assert_eq!(focus.step_options(5,true,false,1,false,false),None);
    assert_eq!(focus.selected,FailureAction::Close);
}

#[cfg(test)]
#[test]
fn w43_stale_failed_card_retires_only_applied_other_game_same_login() {
    let mut state=client::State::default();
    state.phase=client::state::Phase::LoggedIn;
    state.steam_id=7;state.launch_epoch=11;state.playing_revision=3;
    let scope=client::LaunchScope{owner:7,login_epoch:11,app_id:42,turn:5,phase:client::LaunchPhase::Spawn};
    let make=||{
        let mut p=LaunchPopup::new(42,"fixture".into(),1.0);
        p.stage=Stage::Failed{message:t!("The game executable is missing. Verify the game files.").into(),preformatted:true};
        p.native_failure=Some(NativeFailureOrigin{scope,instance:p.instance,playing_revision:3,missing_executable:true});
        Some(p)
    };
    let mut p=make();
    assert!(!retire_superseded_native_failure(&mut p,&state,99));
    state.playing=Some(99);
    assert!(!retire_superseded_native_failure(&mut p,&state,99)); // unchanged revision
    state.playing_revision=4;state.launching=Some(42);
    assert!(!retire_superseded_native_failure(&mut p,&state,99));
    state.launching=None;state.launch_epoch=12;
    assert!(!retire_superseded_native_failure(&mut p,&state,99));
    state.launch_epoch=11;state.phase=client::State::default().phase;
    assert!(!retire_superseded_native_failure(&mut p,&state,99));
    state.phase=client::state::Phase::LoggedIn;state.playing=Some(42);
    assert!(!retire_superseded_native_failure(&mut p,&state,42));
    state.playing=Some(99);
    let mut replacement=make();
    replacement.as_mut().unwrap().native_failure.as_mut().unwrap().instance=0;
    assert!(!retire_superseded_native_failure(&mut replacement,&state,99));
    assert!(retire_superseded_native_failure(&mut p,&state,99));
    assert!(p.is_none());
    assert!(replacement.is_some());
}

#[cfg(test)]
#[test]
fn w14_failure_close_outranks_simultaneous_retry() {
    use FailureAction::{Close,Retry};
    assert_eq!(merge_failure_actions(Some(Retry),Some(Close)),Some(Close));
    assert_eq!(merge_failure_actions(Some(Close),Some(Retry)),Some(Close));
    assert_eq!(merge_failure_actions(None,Some(Retry)),Some(Retry));
    assert_eq!(merge_failure_actions(None,None),None);
}

fn retry_context_clear(app_id: AppId, playing: Option<AppId>, launching: Option<AppId>) -> bool {
    app_id != 0 && playing.is_none() && launching.is_none()
}

fn run_retry_if_playable(activate: bool, main: crate::builtin::library::MainAction, play: impl FnOnce()) -> bool {
    if main != crate::builtin::library::MainAction::Play { return false; }
    if activate { play(); }
    true
}

fn popup_allows_retry(popup: Option<&LaunchPopup>, app_id: AppId) -> bool {
    popup.is_some_and(|p| p.app_id == app_id && p.retry_allowed && matches!(p.stage, Stage::Failed { .. }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DeviceRetryGate {
    Open,
    Busy,
    AwaitingClear,
}

// Exact fixed raw LaunchOutcome::Failed reason from client::session's
// private OTHER_DEVICE_PLAYING_REASON; never compare translated card text.
const SCOPED_OTHER_DEVICE_PLAYING_REASON: &str = "This Steam account is playing on another device.";

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug)]
struct DeviceBusyDenial {
    owner: model::SteamId,
    epoch: u64,
    at: std::time::Instant,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn device_retry_confirmation(
    denied_at: Option<std::time::Instant>, fresh: Option<(bool, std::time::Instant)>,
) -> (DeviceRetryGate, Option<std::time::Instant>) {
    use DeviceRetryGate::*;
    match (denied_at, fresh) {
        // Account-wide occupancy; no other AppID can override this block.
        (_, Some((true, _))) => (Busy, None),
        // Bind even an ordinary failure's input to the actual clear report.
        // Otherwise busy -> clear between paints can reuse the old gesture.
        (None, Some((false, at))) => (Open, Some(at)),
        (Some(denied), Some((false, at))) if at > denied => (Open, Some(at)),
        (Some(_), _) => (AwaitingClear, None),
        // Unknown never clears a confirmed denial. An ordinary card keeps
        // its existing retry eligibility; this witness grants no permission.
        (None, None) => (Open, None),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn device_retry_witness(denial: Option<DeviceBusyDenial>, state: &client::State)
    -> (DeviceRetryGate, Option<std::time::Instant>)
{
    let current = state.phase == client::state::Phase::LoggedIn
        && state.online() && state.steam_id != 0 && state.launch_epoch != 0
        && !state.account.is_empty() && state.account != "demo";
    if denial.is_some_and(|d| !current || d.owner != state.steam_id || d.epoch != state.launch_epoch) {
        return (DeviceRetryGate::AwaitingClear, None);
    }
    // The reducer validates owner/epoch, clears on disconnect/login change,
    // and supplies the existing 60-second TTL. A future timestamp is invalid.
    let fresh = current.then(|| state.fresh_other_device_playing()).flatten()
        .zip(state.other_device_playing.map(|(_, _, at)| at))
        .filter(|(_, at)| *at <= std::time::Instant::now())
        .map(|((blocked, _), at)| (blocked, at));
    device_retry_confirmation(denial.map(|d| d.at), fresh)
}

#[cfg(test)]
fn device_retry_gate(denial: Option<DeviceBusyDenial>, state: &client::State) -> DeviceRetryGate {
    device_retry_witness(denial, state).0
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn current_device_retry_witness(popup: Option<&LaunchPopup>, state: &client::State)
    -> (DeviceRetryGate, Option<std::time::Instant>)
{
    device_retry_witness(popup.and_then(|p| p.device_busy_denial), state)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn prefix_cleanup_popup_blocked(popup: Option<&LaunchPopup>, state: &client::State) -> bool {
    popup.is_some_and(|p| {
        p.prefix_cleanup_scope.as_ref().is_some_and(|scope|
            scope.owner == state.steam_id && scope.login_epoch == state.launch_epoch
                && scope.app_id == p.app_id && client::session::prefix_cleanup_unverified(scope))
        || p.copy_origin.as_ref().is_some_and(|(ticket, _)| ticket.app_id() == p.app_id
            && client::session::prefix_cleanup_blocks_ticket(ticket, state.steam_id, state.launch_epoch))
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyAdmissionFailure { Unavailable, OtherDeviceBusy, Unconfirmed }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl CopyAdmissionFailure {
    fn message(self) -> &'static str {
        match self {
            Self::Unavailable => t!("Game is unavailable"),
            Self::OtherDeviceBusy => t!("This Steam account is playing on another device."),
            Self::Unconfirmed => t!("No launch confirmation. The game may still start."),
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn selected_copy_failure(online: bool, expired: bool, same_app: bool,
    current_attempt_receipt: Option<CopyAdmissionFailure>) -> Option<CopyAdmissionFailure> {
    // A stale/expired/unavailable attempt cannot borrow the old busy cause.
    // The caller supplies only the already checked same-attempt receipt,
    // never a family query, cached observation, or different attempt.
    if !online || expired || !same_app { Some(CopyAdmissionFailure::Unavailable) }
    else { current_attempt_receipt }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn copy_owner_valid(state: &client::State, ticket: &client::LaunchCopyTicket) -> bool {
    state.phase == client::state::Phase::LoggedIn && !state.account.is_empty()
        && state.account != "demo" && ticket.matches_context(state.steam_id, state.launch_epoch)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn settle_selected_copy(progress: &mut LaunchProgress, slot: &mut Option<LaunchPopup>,
    state: &client::State, now: f64, applied: Option<client::LaunchScope>) -> Option<bool> {
    progress.remember_retry_receipt(state);
    let popup = slot.as_mut()?;
    // Login / epoch revocation closes only this old selected-copy card and
    // its own proof. Offline alone does not invalidate the visible failure.
    let revoked = popup.copy_origin.as_ref().is_some_and(|(ticket, _)| !copy_owner_valid(state, ticket))
        || popup.copy_pending.as_ref().is_some_and(|(ticket, _)| !copy_owner_valid(state, ticket));
    if revoked {
        let instance=popup.instance;
        if progress.scoped_popup.is_some_and(|b| b.instance==instance) { progress.scoped_popup=None; }
        if progress.window_start.is_some_and(|b| b.popup_instance==instance) { progress.window_start=None; }
        if progress.window_mode.is_some_and(|b| b.popup_instance==instance) { progress.window_mode=None; }
        if progress.abort_ticket.as_ref().is_some_and(|(b,_,_)| b.popup_instance==instance) { progress.abort_ticket=None; }
        if progress.progress_modal_owner==Some(instance) { progress.progress_modal_owner=None; }
        *slot=None;
        return None;
    }
    let (ticket, policy) = popup.copy_pending.as_ref()?;
    let tracked = progress.copy_retries.iter().position(|r|
        r.key.visible(popup.instance,popup.app_id,ticket.attempt()) && r.ticket.same_attempt(ticket));
    let tracked_admission = tracked.map(|index| progress.copy_retries[index].admission);
    let receipt = state.launch_copy_receipt.as_ref().filter(|r| r.ticket.same_attempt(ticket));
    let expired = ticket.expired();
    let online = state.online();
    let same_app = ticket.app_id()==popup.app_id;
    let accepted_scope = match tracked_admission {
        Some(admission) => admission.accepted(), // exact actor acceptance survives display expiry
        None => receipt.and_then(|r| match r.status {
            client::LaunchCopyStatus::Accepted(scope) if online && !expired => Some(scope),
            _ => None,
        }),
    };
    let accepted = accepted_scope.filter(|scope| same_app && scope.app_id == popup.app_id
        && ticket.matches_context(scope.owner,scope.login_epoch)
        && state.launch_scope.is_some_and(|actual| actual.same_turn(scope))
        && applied.is_none_or(|actual| actual.same_turn(scope)));
    if let Some(scope) = accepted {
        let policy = *policy;
        popup.copy_origin = Some((ticket.clone(), Some(scope)));
        popup.offline_shader_copy = None;
        popup.prefix_cleanup_scope = None;
        popup.copy_pending = None;
        popup.stage = Stage::Launching;
        popup.device_busy_denial = None;
        popup.native_failure = None;
        popup.scoped_failure_message = None;
        popup.review_failure = None;
        popup.verify_offer = None;
        popup.recheck_offer = None;
        popup.family_recheck = None;
        popup.since = now;
        popup.focus = PopupFocus::default();
        popup.failure_focus = FailureFocus::default();
        popup.cancel_request = CancelRequest::Idle;
        popup.cancel_unavailable = false;
        popup.revoke_progress_input();
        popup.retry_not_queued = false;
        popup.clear_preparation_feedback();
        // The exact new worker receipt is the only way a same-instance retry
        // can replace its old scoped turn. Nothing in the pre-State hook writes it.
        progress.scoped_popup=Some(ScopedPopup {
            owner:scope.owner,epoch:scope.login_epoch,app:scope.app_id,turn:scope.turn,instance:popup.instance,
        });
        if let Some(policy) = policy { nav_sound::play_with_policy(Cue::Confirm, policy); }
        // A late accepted receipt may arrive after a scoped terminal event.
        // Route it once through the same post-State reducer (including held
        // cloud review, nonretryable cloud failure, and real Started witness).
        if applied.is_none()
            && let Some(actual)=state.launch_scope.filter(|actual| actual.same_turn(&scope))
            && let Some(outcome)=state.launch_outcome.as_ref().filter(|outcome| outcome.terminal())
        {
            return progress.observe_scoped(slot,state,&actual,outcome,now);
        }
    } else if let Some(failure) = match tracked_admission {
        Some(RetryAdmission::Accepted(scope)) if expired
            && state.launch_scope.as_ref().is_none_or(|actual|!scope.same_turn(actual)) =>
                Some(CopyAdmissionFailure::Unconfirmed),
        Some(admission) => admission.failure(expired),
        None => selected_copy_failure(online, expired, same_app,
            receipt.and_then(|r| match r.status {
                client::LaunchCopyStatus::Rejected => Some(CopyAdmissionFailure::Unavailable),
                client::LaunchCopyStatus::RejectedOtherDeviceBusy => Some(CopyAdmissionFailure::OtherDeviceBusy),
                client::LaunchCopyStatus::Accepted(_) => None,
            })),
    } {
        let ticket = ticket.clone();
        popup.copy_pending = None;
        if popup.present_copy_admission_failure(failure, now) {
            if failure == CopyAdmissionFailure::OtherDeviceBusy {
                // This is the selected copy's exact, current, terminal
                // actor receipt. A previously cached clear is not proof that
                // the other device has released play after this denial.
                popup.device_busy_denial = Some(DeviceBusyDenial {
                    owner: state.steam_id, epoch: state.launch_epoch,
                    at: std::time::Instant::now(),
                });
            }
            // This attempt never established a turn. Retire only this
            // popup's prior accepted proof; an old launch outcome cannot
            // rewrite the new failure. A subsequent Retry must obtain a
            // fresh ticket and an actual accepted receipt.
            popup.copy_origin = same_app.then_some((ticket, None));
            if failure == CopyAdmissionFailure::Unconfirmed {
                // A timed-out admission may still start. Retire only the
                // visible wait, retain the attempt for a late real receipt.
                popup.retry_allowed = false;
                if let Some(index) = tracked { progress.copy_retries[index].expiry_reported=true; }
            } else if let Some(index) = tracked {
                progress.copy_retries.remove(index);
            }
            if !same_app { popup.retry_allowed = false; }
            let instance=popup.instance;
            if progress.scoped_popup.is_some_and(|b| b.instance==instance) { progress.scoped_popup=None; }
            if progress.window_start.is_some_and(|b| b.popup_instance==instance) { progress.window_start=None; }
            if progress.window_mode.is_some_and(|b| b.popup_instance==instance) { progress.window_mode=None; }
            if progress.abort_ticket.as_ref().is_some_and(|(b,_,_)| b.popup_instance==instance) { progress.abort_ticket=None; }
            if progress.progress_modal_owner==Some(instance) { progress.progress_modal_owner=None; }
        }
    }
    None
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn settle_copy_admission(app: &mut SteamApp, now: f64, applied: Option<client::LaunchScope>) {
    if app.demo { return; }
    if settle_selected_copy(&mut app.launch_progress,&mut app.launch_popup,&app.state,now,applied)==Some(true) {
        app.toast(now,t!("Game launch cancelled."),String::new());
    }
    app.launch_progress.settle_detached_retries(app.launch_popup.as_ref(),&app.state);
    for n in std::mem::take(&mut app.launch_progress.retry_notices) {
        if !n.key.current(app.state.steam_id,app.state.launch_epoch)
            || app.state.phase!=client::state::Phase::LoggedIn || app.state.account=="demo"
            || n.key.superseded_by(app.launch_popup.as_ref()) { continue; }
        let text = match app.state.app_name(n.key.app) {
            Some(name) if n.text.is_empty() => name.to_owned(),
            Some(name) => format!("{name}\n{}",n.text),
            None => n.text,
        };
        // Toast only: no reopening/closing a popup or moving Detail focus
        // when a prior retry has a late receipt.
        app.toast(now,n.title,text);
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn exact_retry(app: &mut SteamApp, app_id: AppId, actions: &mut Vec<extensions::Action>) -> Option<(model::InstalledGame, local::odin_storage::LibraryId, client::LaunchArgs)> {
    if !retry_context_clear(app_id, app.state.playing, app.state.launching)
        || !app.state.online() || !popup_allows_retry(app.launch_popup.as_ref(), app_id)
        || current_device_retry_witness(app.launch_popup.as_ref(), &app.state).0 != DeviceRetryGate::Open
        || prefix_cleanup_popup_blocked(app.launch_popup.as_ref(), &app.state) { return None; }
    let popup = app.launch_popup.as_ref()?;
    if popup.copy_pending.is_some() { return None; }
    let (origin, _) = popup.copy_origin.as_ref()?;
    if !copy_owner_valid(&app.state, origin) { return None; }
    let env = extensions::Env { state: &app.state, local: &app.local, theme: &app.prefs.theme,
        zoom: app.prefs.zoom, client: &app.client, actions };
    app.registry.with_ext::<crate::builtin::library::Library, _>("library", env,
        |lib, cx| lib.retry_copy_args(cx, origin)).flatten()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, PartialEq, Eq)]
struct VerifyOffer {
    copy: crate::builtin::downloads::IntegrityCopy,
    ticket: Option<client::IntegrityVerifyTicket>,
    attempt: u64,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn exact_verify_offer(app: &mut SteamApp, ctx: &egui::Context, app_id: AppId) -> Option<VerifyOffer> {
    use crate::builtin::downloads::Downloads;
    if app.demo || !app.state.online() || ctx.viewport_id() != egui::ViewportId::ROOT
        || !native_launch_surface_owned(app, ctx)
        || !retry_context_clear(app_id, app.state.playing, app.state.launching)
        || prefix_cleanup_popup_blocked(app.launch_popup.as_ref(), &app.state)
        || crate::builtin::library::family_launch_block(&app.state, app_id).is_some() { return None; }
    let p = app.launch_popup.as_ref()?;
    let failed = p.native_failure?;
    if p.app_id != app_id || !matches!(p.stage, Stage::Failed { preformatted: true, .. }) || p.copy_pending.is_some()
        || !failed.missing_executable || !failed.same_card(app.state.steam_id, app.state.launch_epoch, app_id, p.instance)
        || app.state.playing_revision != failed.playing_revision
        || !app.state.matches_applied_launch_outcome(&failed.scope, &client::LaunchOutcome::Failed(NATIVE_GAME_FILE.into()))
    { return None; }
    let (origin, accepted) = p.copy_origin.as_ref()?;
    if !accepted.is_some_and(|scope| scope.same_turn(&failed.scope))
        || !copy_owner_valid(&app.state, origin) || origin.app_id() != app_id { return None; }
    let origin = origin.clone();
    let mut actions = Vec::new();
    let env = extensions::Env { state: &app.state, local: &app.local, theme: &app.prefs.theme,
        zoom: app.prefs.zoom, client: &app.client, actions: &mut actions };
    let rows = app.registry.with_ext::<Downloads, _>("downloads", env,
        |dl, cx| dl.integrity_views(cx, Some(app_id)))?;
    let mut matching = rows.into_iter().filter(|row| {
        let c = &row.copy;
        row.can_start && c.owner == app.state.steam_id && c.epoch == app.state.launch_epoch && c.app == app_id
            && app.local.installations.iter().any(|game| game.app_id == c.app
                && game.library == c.library && game.install_dir == c.install_dir
                && game.last_updated == c.updated && game.state == c.state
                && origin.copy_matches(game, &c.volume))
    });
    let row = matching.next()?;
    if matching.next().is_some() { return None; }
    Some(VerifyOffer { copy: row.copy, ticket: row.ticket, attempt: origin.attempt() })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn submit_exact_verify(app: &mut SteamApp, ctx: &egui::Context, app_id: AppId, expected: &VerifyOffer) -> bool {
    use crate::builtin::downloads::Downloads;
    if exact_verify_offer(app, ctx, app_id).as_ref() != Some(expected) { return false; }
    let mut actions = Vec::new();
    let env = extensions::Env { state: &app.state, local: &app.local, theme: &app.prefs.theme,
        zoom: app.prefs.zoom, client: &app.client, actions: &mut actions };
    let admitted = app.registry.with_ext::<Downloads, _>("downloads", env,
        |dl, cx| dl.begin_integrity(cx, &expected.copy, expected.ticket.as_ref())).unwrap_or(false);
    if admitted { app.apply_actions(ctx, actions); }
    admitted
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn retry_library_launch(app: &mut SteamApp, app_id: AppId, activate: bool, actions: &mut Vec<extensions::Action>) -> bool {
    use crate::builtin::library::Library;
    // main_action may also mean Stop, Install, Update, or pause a download.
    // Never execute those from a failure popup, including on a stale click.
    if !retry_context_clear(app_id, app.state.playing, app.state.launching)
        || !popup_allows_retry(app.launch_popup.as_ref(), app_id) { return false; }
    let env = extensions::Env {
        state: &app.state, local: &app.local, theme: &app.prefs.theme,
        zoom: app.prefs.zoom, client: &app.client, actions,
    };
    app.registry.with_ext::<Library, _>("library", env, |lib, cx| {
        let main = lib.main_action(cx, app_id);
        run_retry_if_playable(activate, main, || lib.run_main_action(cx, app_id))
    }).unwrap_or(false)
}

// C13 owns the negative-only current family query. Keep this distinct
// from the stored failure headline; neither an absent report nor a false
// enqueue is evidence that any family member occupies a copy.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn family_retry_copy(reason: Option<&str>) -> Option<String> {
    let reason = reason?;
    // The real View copies action belongs to the focused Detail route,
    // which verifies its current read-only scope. A stale report cannot
    // promise a particular copy or a currently available review action.
    let guidance = if reason == t!("Copy availability unknown") {
        t!("Game details").to_owned()
    } else {
        format!("{} → {}", t!("Game details"), t!("View copies"))
    };
    Some(format!("{reason}\n{guidance}"))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const FAMILY_RECHECK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FamilyRequestedProgress { AwaitingReport, Observed, TimedOut }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn family_requested_progress(elapsed: std::time::Duration, observed_again: bool) -> FamilyRequestedProgress {
    if observed_again { FamilyRequestedProgress::Observed }
    else if elapsed >= FAMILY_RECHECK_DEADLINE { FamilyRequestedProgress::TimedOut }
    else { FamilyRequestedProgress::AwaitingReport }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
enum FamilyRecheckPhase {
    Waiting { _lease: client::family::FamilyRecheckLease,
        receipt: tokio::sync::oneshot::Receiver<client::family::FamilyRecheckResult> },
    Requested,
    Observed,
    Failed,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct FamilyRecheckUi {
    offer: client::family::FamilyRecheckOffer,
    since: std::time::Instant,
    phase: FamilyRecheckPhase,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl FamilyRecheckUi {
    fn pending(&self) -> bool {
        matches!(self.phase, FamilyRecheckPhase::Waiting { .. } | FamilyRecheckPhase::Requested)
    }
    fn poll(&mut self, ctx: &egui::Context, state: &client::State) {
        use client::family::FamilyRecheckResult;
        let elapsed = self.since.elapsed();
        if let FamilyRecheckPhase::Waiting { receipt, .. } = &mut self.phase {
            let result = match receipt.try_recv() {
                Ok(FamilyRecheckResult::Requested) => Some(FamilyRecheckPhase::Requested),
                Ok(FamilyRecheckResult::Failed) | Err(tokio::sync::oneshot::error::TryRecvError::Closed) =>
                    Some(FamilyRecheckPhase::Failed),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) if elapsed
                    >= FAMILY_RECHECK_DEADLINE => Some(FamilyRecheckPhase::Failed),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => None,
            };
            if let Some(result) = result { self.phase = result; }
        }
        if matches!(self.phase, FamilyRecheckPhase::Requested) {
            // The acknowledgement is not a running-apps report. Even after
            // it arrived, stop waiting at the original bounded deadline.
            self.phase = match family_requested_progress(elapsed, self.offer.observed_again(state)) {
                FamilyRequestedProgress::AwaitingReport => FamilyRecheckPhase::Requested,
                FamilyRequestedProgress::Observed => FamilyRecheckPhase::Observed,
                FamilyRequestedProgress::TimedOut => FamilyRecheckPhase::Failed,
            };
        }
        if self.pending() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200)
                .min(FAMILY_RECHECK_DEADLINE.saturating_sub(elapsed)));
        }
    }
    fn feedback(&self) -> &'static str {
        match self.phase {
            FamilyRecheckPhase::Waiting { .. } => t!("Checking family copy availability…"),
            FamilyRecheckPhase::Requested => t!("Family copy check requested; awaiting live report"),
            FamilyRecheckPhase::Observed =>
                t!("Live family copy report received (not tied to this request)"),
            FamilyRecheckPhase::Failed => t!("Family copy check could not be confirmed"),
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn exact_family_recheck_offer(app: &SteamApp, app_id: AppId) -> Option<client::family::FamilyRecheckOffer> {
    let popup = app.launch_popup.as_ref()?;
    if app.demo || popup.app_id != app_id || popup.copy_pending.is_some()
        || !matches!(popup.stage, Stage::Failed { .. })
        || !retry_context_clear(app_id, app.state.playing, app.state.launching)
        || prefix_cleanup_popup_blocked(app.launch_popup.as_ref(), &app.state)
        || crate::builtin::library::family_launch_block(&app.state, app_id).is_none() {
        return None;
    }
    let owned_failure = popup.native_failure.is_some_and(|f|
        f.same_card(app.state.steam_id, app.state.launch_epoch, app_id, popup.instance));
    let owned_copy = popup.copy_origin.as_ref().is_some_and(|(copy, _)|
        copy.app_id() == app_id && copy_owner_valid(&app.state, copy));
    if !owned_failure && !owned_copy { return None; }
    client::family::FamilyRecheckOffer::current(&app.state, app_id)
}

/// In Big Picture the separate, always-on-top viewport cannot consume
/// launcher pad events. Keep the error visible until explicitly dismissed.
pub(crate) fn show_failure(app: &mut SteamApp, ctx: &egui::Context, dismiss: bool) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    settle_copy_admission(app, ctx.input(|i| i.time), None);
    if retire_stale_review_failure(&mut app.launch_popup, &app.state)
        || retire_stale_ordinary_failure(&mut app.launch_popup, &app.state)
    {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if crate::bigpicture::is_steam_skin_ctx(ctx) && native_launch_surface_owned(app, ctx) {
            // The root routed this frame to the retiring modal, not to a
            // fresh game. Consume its cached pad and keyboard edges without
            // dispatching Close/Details or sending any launch action.
            let pad = app.bigpicture.take_launch_failure_pad();
            let _ = failure_keys(ctx, true, true, pad, dismiss);
        }
        ctx.request_repaint();
        return;
    }
    let Some(LaunchPopup {
        app_id,
        name,
        stage: Stage::Failed { message: error, preformatted },
        ..
    }) = &app.launch_popup else { return };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !native_launch_surface_owned(app, ctx) {
        if let Some(popup) = app.launch_popup.as_mut() {
            popup.failure_focus = FailureFocus::default();
            popup.recheck_offer = None;
            popup.family_recheck = None;
        }
        return;
    }
    let preformatted = *preformatted;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let device_denied = app.launch_popup.as_ref().is_some_and(|p| p.device_busy_denial.is_some());
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let device_denied = false;
    // Keep the existing root failure-modal ownership/input fence, but render
    // a distinct native waiting state until this Retry's actor confirms it.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let waiting = app.launch_popup.as_ref().is_some_and(|p| p.copy_pending.is_some());
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let waiting = false;
    if waiting { ctx.request_repaint_after(std::time::Duration::from_millis(200)); }
    if !client::STANDALONE_ARM && !preformatted && is_stale_or_cancelled_launch_error(error) {
        app.launch_popup = None;
        ctx.request_repaint();
        return;
    }
    let steam_skin = crate::bigpicture::is_steam_skin_ctx(ctx);
    let t = app.prefs.theme.clone();
    let policy = nav_policy(app, ctx);
    let screen = ctx.content_rect();
    let s = app.bigpicture.compute_scale(ctx, screen, app.prefs.bigpicture_scale);
    let card_w = (screen.width() - 64.0 * s).max(1.0).min((540.0 * s).max(300.0));
    let app_id = *app_id;
    let name = name.clone();
    let instance = app.launch_popup.as_ref().expect("checked failure popup").instance;
    let review_origin = app.launch_popup.as_ref().and_then(|p|p.review_failure);
    let zh_cn = i18n::language() == i18n::Lang::SimplifiedChinese;
    let (mut headline, mut guidance) = if waiting {
        (t!("Waiting for confirmation").to_owned(),
            Some(t!("Return to game details without cancelling the launch.").to_owned()))
    } else {
        let trusted = app.launch_popup.as_ref().and_then(|p| current_scoped_failure_copy(p, &app.state));
        format_visible_launch_failure(trusted.unwrap_or(error), trusted.is_some() || preformatted, trusted.is_some(), zh_cn)
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let prefix_blocked = !waiting && prefix_cleanup_popup_blocked(app.launch_popup.as_ref(), &app.state);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let prefix_blocked = false;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if prefix_blocked {
        let reason = i18n::tr(client::session::prefix_cleanup_block_reason()).to_owned();
        // Never erase a fixed dependency/space/process denial. The
        // mandatory cleanup warning stays visible even with details folded.
        if headline != reason && !guidance.as_ref().is_some_and(|prior| prior.contains(&reason)) {
            guidance = Some(guidance.map_or_else(|| reason.clone(), |prior| format!("{prior}\n{reason}")));
        }
    }
    let not_queued = app.launch_popup.as_ref().is_some_and(|p| p.retry_not_queued);
    if not_queued {
        headline = format!("{headline}\n{}", t!("Request not queued"));
    }
    let focused = crate::bigpicture::handoff::focused(ctx);
    let pad = app.bigpicture.take_launch_failure_pad();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let family_block = if waiting { None } else { crate::builtin::library::family_launch_block(&app.state, app_id) };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let device_witness = if waiting { (DeviceRetryGate::Open, None) } else {
        current_device_retry_witness(app.launch_popup.as_ref(), &app.state)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let device_witness: (DeviceRetryGate, Option<std::time::Instant>) = (DeviceRetryGate::Open, None);
    let device_gate = device_witness.0;
    let device_blocked = device_gate != DeviceRetryGate::Open
        && popup_allows_retry(app.launch_popup.as_ref(), app_id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !waiting && (device_denied || app.state.fresh_other_device_playing().is_some()) {
        // A static card also needs to reflect expiry of the live report.
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }
    if device_blocked {
        let reason = match device_gate {
            DeviceRetryGate::Busy => t!("This Steam account is playing on another device."),
            DeviceRetryGate::AwaitingClear => t!("Waiting for confirmation"),
            DeviceRetryGate::Open => unreachable!(),
        };
        if headline != reason {
            guidance = Some(guidance.map_or_else(|| reason.to_owned(), |prior| format!("{prior}\n{reason}")));
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let retryable = !waiting && !prefix_blocked && !device_blocked && family_block.is_none()
        && exact_retry(app, app_id, &mut Vec::new()).is_some();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let guidance = match (guidance, family_retry_copy(family_block.map(|b| b.final_launch_reason(&app.state, app_id)))) {
        (Some(previous), Some(current)) => Some(format!("{previous}\n{current}")),
        (previous, current) => previous.or(current),
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let retryable = retry_library_launch(app, app_id, false, &mut Vec::new());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let offline_recovery = app.launch_popup.as_ref().is_some_and(|p| current_offline_recovery(p, &app.state));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let offline_recovery = false;
    // The live provider may no longer offer the selected copy; return to
    // its real Detail surface for the current family/copy choices. Only an
    // attempted but unsent retry displays Request not queued.
    let ordinary_steam = client::STANDALONE_ARM && steam_skin
        && review_origin.is_none_or(|origin| origin.kind != ReviewFailureKind::Cloud);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let destination = if waiting {
        Some(FailureDestination::GameDetails)
    } else if prefix_blocked || device_denied || device_blocked {
        None
    } else {
        let ordinary_recovery = (ordinary_steam && family_block.is_none()
            && app.launch_popup.as_ref().is_some_and(|p| p.native_failure.is_some_and(|origin|
                origin.current(p, &app.state))))
            .then(|| ordinary_failure_destination(app.state.launch_outcome.as_ref())).flatten();
        ordinary_recovery.or_else(|| (not_queued || family_block.is_some() || !retryable
            && app.launch_popup.as_ref().is_some_and(|p| p.copy_origin.is_some()))
            .then_some(FailureDestination::GameDetails))
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let destination = not_queued.then_some(FailureDestination::GameDetails);
    let close_label = match destination {
        Some(FailureDestination::GameDetails) => t!("Game details"),
        Some(FailureDestination::Compatibility) => t!("Compatibility"),
        None if device_denied || device_blocked => t!("Cancel"),
        None => t!("Close"),
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let verify_offer = if steam_skin && !waiting && !prefix_blocked {
        exact_verify_offer(app, ctx, app_id)
    } else { None };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (verifyable, verify_generation) = {
        let p = app.launch_popup.as_mut().expect("checked failure popup");
        if p.verify_offer != verify_offer {
            p.verify_offer = verify_offer.clone();
            p.verify_generation = p.verify_generation.saturating_add(1);
            p.failure_focus = FailureFocus::default();
        }
        (p.verify_offer.is_some() && p.verify_generation != u64::MAX, p.verify_generation)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (verifyable, verify_generation) = (false, 0u64);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let recheck_offer = if steam_skin && !waiting && !prefix_blocked && !verifyable {
        exact_family_recheck_offer(app, app_id)
    } else { None };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (recheckable, recheck_generation, recheck_feedback) = {
        let popup = app.launch_popup.as_mut().expect("checked failure popup");
        if popup.recheck_offer != recheck_offer {
            popup.recheck_offer = recheck_offer.clone();
            popup.recheck_generation = popup.recheck_generation.saturating_add(1);
            popup.family_recheck = None;
            popup.failure_focus = FailureFocus::default();
        }
        let was_pending = popup.family_recheck.as_ref().is_some_and(FamilyRecheckUi::pending);
        if let Some(check) = popup.family_recheck.as_mut() { check.poll(ctx, &app.state); }
        let pending = popup.family_recheck.as_ref().is_some_and(FamilyRecheckUi::pending);
        if was_pending && !pending {
            // A re-enabled manual Recheck requires a new input/geometry witness.
            popup.recheck_generation = popup.recheck_generation.saturating_add(1);
            popup.failure_focus = FailureFocus::default();
        }
        let feedback = popup.family_recheck.as_ref().map(FamilyRecheckUi::feedback);
        (popup.recheck_offer.is_some() && !pending && popup.recheck_generation != u64::MAX,
            popup.recheck_generation, feedback)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (recheckable, recheck_generation, recheck_feedback) = (false, 0u64, None::<&str>);
    let guidance = match (guidance, recheck_feedback) {
        (Some(previous), Some(current)) => Some(format!("{previous}\n{current}")),
        (previous, current) => previous.or_else(|| current.map(str::to_owned)),
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let cloud_family_clear = family_block.is_none();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let cloud_family_clear = true;
    let cloud_offer = (!waiting && !prefix_blocked && !device_denied && !device_blocked && cloud_family_clear)
        .then(|| cloud_failure_offer(app)).flatten();
    let guidance = if cloud_offer.is_some() {
        Some(cloud_failure_risk().to_owned())
    } else {
        guidance
    };
    let secondary = if cloud_offer.is_some() { Some(FailureAction::PlayAfterCloudFailure) }
        else if recheckable { Some(FailureAction::RecheckFamily) }
        else if verifyable { Some(FailureAction::Verify) } else { None };
    let (pointer_down, pointer_released) = ctx.input(|i| (i.pointer.any_down(), i.pointer.any_released()));
    let mut failure = app.launch_popup.as_ref().expect("checked failure popup").failure_focus;
    let device_gate_changed = failure.observe_device_gate(device_witness);
    let offline_retry_changed = failure.observe_offline_retry(offline_recovery.then_some(retryable));
    let frame = ctx.cumulative_frame_nr();
    let modal_id = egui::Id::unique(("bp-launch-failure", app_id, instance));
    let technical = (!waiting && ordinary_steam && secondary.is_none()).then(|| {
        let p = app.launch_popup.as_ref()?;
        current_scoped_failure_copy(p, &app.state)?;
        let (scope, _) = p.scoped_failure_message.as_ref()?;
        scoped_technical_detail(scope, app.state.launch_outcome.as_ref()?)
    }).flatten();
    let (action, passive_dismiss) = if steam_skin {
        if screen.is_finite() && screen.is_positive() && s.is_finite() && s > 0.0 {
            let pal = SteamModalPalette::steam_deck();
            let css_s = chrome::steam_launcher_css_scale(screen, s, ctx.pixels_per_point());
            let p = app.launch_popup.as_ref().expect("checked failure popup");
            let turn = app.state.launch_scope.filter(|scope|
                scope.app_id == app_id && scope.owner == app.state.steam_id
                    && scope.login_epoch == app.state.launch_epoch).map(|scope| scope.turn);
            let detail = modal_id.with((app.state.steam_id, app.state.launch_epoch, turn, p.since.to_bits(),
                waiting, not_queued, &name, &headline, guidance.as_deref(), i18n::language().code()))
                .with(review_origin.map(|origin| (origin.scope, origin.instance, origin.kind == ReviewFailureKind::Cloud)));
            let visit = failure.steam_read_visit(detail, frame);
            let secondary = secondary.or_else(|| technical.as_ref().map(|_| failure.technical_action()));
            // Core cause and mandatory recovery always remain visible. Only
            // authenticated, safe phase/exit detail is optionally expanded.
            let visible_guidance = if failure.details_open && let Some(technical) = technical.as_ref() {
                Some(guidance.as_ref().map_or_else(|| technical.clone(), |prior| format!("{prior}\n\n{technical}")))
            } else { guidance.clone() };
            let layout = steam_failure_layout_secondary(
                ctx, screen, card_w, css_s, s, retryable || prefix_blocked || device_blocked, secondary, close_label,
                &name, &headline, visible_guidance.as_deref(), &pal, retryable,
            );
            // A translated/reflowing or remapped footer must earn its own
            // presentation, independent of the position of the reading pane.
            let rect_key = |r: egui::Rect| [
                r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits(),
            ];
            let identity = visit.with((
                retryable, (close_label, destination), prefix_blocked, device_witness, secondary, verify_generation, recheck_generation,
                rect_key(screen), rect_key(layout.card), s.to_bits(), css_s.to_bits(),
                (layout.pad.to_bits(), layout.footer_h.to_bits(), layout.gap.to_bits(), layout.text.pct),
            ));
            let offered_retry = layout.offers(FailureAction::Retry);
            let offered_secondary = secondary.filter(|&action| layout.offers(action));
            let offered_verify = offered_secondary.is_some();
            let reduced = crate::bigpicture::is_reduced_motion_ctx(ctx)
                || app.prefs.bigpicture_instant_menus;
            let ((buttons, keys, back, moved, owner), outside, ready, topmost) = show_steam_d01_failure_modal(
                ctx, modal_id, identity, screen, layout.card, css_s, focused, !reduced,
                |ui, shown, ready, owner| {
                    // No keyboard/focus navigation is taken from another modal,
                    // the hidden sizing pass, or a later pass of this frame.
                    let mut keys = failure_keys(ctx, owner, true, pad, dismiss);
                    let inner = shown.shrink(layout.pad);
                    let footer = egui::Rect::from_min_max(
                        pos2(inner.left(), (inner.bottom() - layout.footer_h).max(inner.top())),
                        inner.max,
                    );
                    let body = egui::Rect::from_min_max(
                        inner.min, pos2(inner.right(), (footer.top() - layout.gap).max(inner.top())),
                    );
                    // All native failure variants own reading input, including
                    // offline, cloud and permission recovery. A body contact
                    // may leave for the footer; steam_confirm_allowed retires
                    // its held/release edge instead of reinterpreting it.
                    if ready && owner && failure_read_pointer_gesture(ctx,
                        body.intersect(ui.clip_rect()).intersect(screen))
                    {
                        keys.suppress_confirmation_while_reading();
                    }
                    let previous = failure.selected;
                    let continuous = if client::STANDALONE_ARM { failure.steam_read_input_continuous(frame, owner) } else { owner };
                    let back = if continuous {
                        failure.step_secondary(frame, offered_retry, offered_secondary, keys.direction, false, keys.back)
                    } else if device_gate_changed && owner && keys.back {
                        // The same card's local gate changed, not its
                        // owner. B still dismisses; no positive edge carries.
                        Some(FailureAction::Close)
                    } else { None };
                    let selected = failure.selected;
                    if body.is_positive() {
                        let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body)
                            .layout(Layout::top_down(Align::Min)));
                        body_ui.set_clip_rect(body.intersect(ui.clip_rect()));
                        body_ui.set_width(body.width());
                        egui::ScrollArea::vertical().id_salt(visit).max_height(body.height())
                            .auto_shrink([false, false]).show(&mut body_ui, |ui| {
                                if ready && owner && continuous && !keys.back && let Some((direction, page)) = keys.scroll {
                                    let step = if page { body.height() * 0.85 } else { 42.0 * s };
                                    ui.scroll_with_delta(vec2(0.0, -f32::from(direction) * step));
                                }
                                ui.add(egui::Label::new(w::text_bold(&name, layout.text.name, pal.header_text)).wrap());
                                ui.add_space(6.0 * s);
                                if waiting {
                                    ui.horizontal(|ui| {
                                        ui.add(egui::Spinner::new().color(pal.body_text));
                                        ui.add(egui::Label::new(w::text(&headline, layout.text.headline, pal.body_text)).wrap());
                                    });
                                } else {
                                    ui.add(egui::Label::new(w::text(&headline, layout.text.headline, pal.destructive_accent)).wrap());
                                }
                                if let Some(guide) = &visible_guidance {
                                    ui.add_space(10.0 * s);
                                    egui::Frame::new().fill(pal.warning_surface)
                                        .stroke(Stroke::new(1.0, pal.card_border))
                                        .corner_radius(CornerRadius::same(2))
                                        .inner_margin(Margin::symmetric(
                                            (12.0 * s).round().clamp(8.0,20.0) as i8,
                                            (10.0 * s).round().clamp(6.0,16.0) as i8,
                                        ))
                                        .show(ui, |ui| {
                                            ui.add(egui::Label::new(w::text(guide, layout.text.guidance, pal.body_text)).wrap());
                                        });
                                }
                            });
                    }
                    let mut buttons = FailureButtons::default();
                    for button in &layout.buttons {
                        let rect = button.local.translate(footer.min.to_vec2());
                        // Only absorb numerical rounding at the edges; real
                        // clipping never registers a surviving partial target.
                        let viewport = footer.intersect(ui.clip_rect()).intersect(screen);
                        if !rect.is_positive() || !viewport.expand(0.01).contains_rect(rect) || !ui.is_visible() {
                            continue;
                        }
                        let rect = rect.intersect(viewport);
                        let live = owner && ready && button.enabled && ui.is_enabled();
                        let response = ui.interact(rect, identity.with(button.action),
                            if live { Sense::click() } else { Sense::hover() });
                        let focused_button = button.enabled && selected == button.action;
                        paint_steam_failure_pill(ui.painter(), rect, button.label.clone(), &pal, false,
                            focused_button, button.enabled, response.hovered(), s);
                        if button.enabled && ui.is_enabled() {
                            match button.action {
                                FailureAction::Retry => buttons.rects.retry = Some(rect),
                                FailureAction::Verify | FailureAction::RecheckFamily | FailureAction::ShowTechnical | FailureAction::HideTechnical
                                    | FailureAction::PlayAfterCloudFailure => buttons.rects.verify = Some(rect),
                                FailureAction::Close => buttons.rects.close = Some(rect),
                            }
                            if focused_button {
                                buttons.selected_visible = true;
                                // The QA hook has Retry/Close labels only.
                                if matches!(button.action, FailureAction::Retry | FailureAction::Close) && owner {
                                    crate::bigpicture::record_launch_failure_focus(
                                        app, ui, &response, button.action == FailureAction::Retry,
                                    );
                                }
                            }
                            if live && response.clicked_by(egui::PointerButton::Primary) {
                                buttons.clicked = Some(button.action);
                            }
                        }
                    }
                    (buttons, keys, back, selected != previous, owner)
                },
            );
            if !owner || !topmost {
                failure.reading_owner_frame = None;
            }
            let stable = failure.steam_geometry_stable(
                frame, identity, buttons.rects, offered_retry, offered_verify,
                focused && topmost && !ctx.will_discard(),
            );
            if ready && !stable && buttons.rects.complete(offered_retry, offered_verify) && !pointer_down && !keys.down {
                ctx.request_repaint_after(std::time::Duration::from_millis(16));
            }
            let armed = failure.steam_confirm_allowed(
                // Reading also retires a competing held/touch confirmation,
                // not just the pad/keyboard A edge. Back still wins below.
                frame, ready && stable && owner && topmost && !keys.reading_gesture && !offline_retry_changed,
                keys.down, keys.released, pointer_down, pointer_released,
            );
            if moved && owner && topmost { nav_sound::play_with_policy(Cue::FocusMove, policy); }
            if !owner || !topmost {
                (None, false)
            } else if armed {
                let keyboard = (keys.direction == 0 && keys.scroll.is_none()
                    && buttons.selected_visible && keys.accept).then_some(failure.selected);
                (merge_failure_actions(back, merge_failure_actions(
                    outside.then_some(FailureAction::Close), merge_failure_actions(keyboard, buttons.clicked))),
                    back.is_some() || outside)
            } else {
                (back, back.is_some())
            }
        } else {
            failure.geometry = None;
            failure.reading_owner_frame = None;
            let keys = failure_keys(ctx, false, true, pad, dismiss);
            let _ = failure.steam_confirm_allowed(
                frame, false, keys.down, keys.released, pointer_down, pointer_released,
            );
            (None, false)
        }
    } else {
        let keys = failure_keys(ctx, focused, false, pad, dismiss);
        let retry_gesture_guard = offline_recovery || offline_retry_changed
            || device_denied || device_blocked || device_gate_changed
            || failure.confirm_key_held || failure.pointer_held
            || failure.confirm_key_release_frame == Some(frame)
            || failure.pointer_release_frame == Some(frame);
        let retry_armed = !retry_gesture_guard || failure.steam_confirm_allowed(
            frame, focused && retryable && !device_gate_changed && !offline_retry_changed,
            keys.down, keys.released, pointer_down, pointer_released,
        );
        let cloud_arm = cloud_offer.is_some() && failure.steam_confirm_allowed(
            frame, focused && !keys.reading_gesture, keys.down, keys.released, pointer_down, pointer_released,
        );
        let previous = failure.selected;
        let legacy_secondary = if cloud_offer.is_some() { Some(FailureAction::PlayAfterCloudFailure) }
            else { verifyable.then_some(FailureAction::Verify) };
        let action = legacy_failure_key_action(
            &mut failure, frame, retryable, legacy_secondary, keys, pad.1, cloud_arm,
        );
        let selected = failure.selected;
        if selected != previous { nav_sound::play_with_policy(Cue::FocusMove, policy); }
        let modal = w::modal(ctx, modal_id).show(ctx, |ui| {
            ui.set_width(card_w);
            egui::ScrollArea::vertical().id_salt(modal_id.with("legacy-failure-body"))
                .max_height((screen.height() - 120.0 * s).max(24.0 * s))
                .auto_shrink([false, true]).show(ui, |ui| {
            ui.label(w::text_bold(&name, (20.0 * s).max(18.0), t.text));
            ui.add_space(6.0 * s);
            if waiting {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().color(t.accent));
                    ui.add(egui::Label::new(w::text(&headline, (15.5 * s).max(14.5), t.text_dim)).wrap());
                });
            } else {
                ui.add(egui::Label::new(w::text(&headline, (15.5 * s).max(14.5), t.danger)).wrap());
            }
            if let Some(guide) = &guidance {
                ui.add_space(8.0 * s);
                ui.add(egui::Label::new(w::text(guide, (14.0 * s).max(13.0), t.text_dim)).wrap());
            }
            });
            ui.add_space(14.0 * s);
            let mut clicked = None;
            ui.horizontal_wrapped(|ui| {
                for item in [FailureAction::Retry, legacy_secondary.unwrap_or(FailureAction::Verify), FailureAction::Close] {
                    if item == FailureAction::Retry && !retryable && !prefix_blocked && !device_blocked { continue; }
                    if item == FailureAction::Verify && !verifyable { continue; }
                    let enabled = item != FailureAction::Retry || retryable;
                    let label = if item == FailureAction::Close { close_label } else { item.label() };
                    let on = enabled && selected == item;
                    let response = popup_pill_button(ui, &t, label, false, on, enabled, s);
                    if on && matches!(item, FailureAction::Retry | FailureAction::Close) {
                        crate::bigpicture::record_launch_failure_focus(app, ui, &response, item == FailureAction::Retry);
                    }
                    if enabled && focused && response.clicked() { clicked = Some(item); }
                }
            });
            clicked
        });
        (if focused && modal.should_close() { Some(FailureAction::Close) }
        else { merge_failure_actions(action, modal.inner)
            .filter(|a| *a != FailureAction::Retry || retry_armed)
            .filter(|a| *a != FailureAction::PlayAfterCloudFailure || cloud_arm) }, false)
    };
    let Some(popup) = app.launch_popup.as_mut().filter(|p|
        failure_action_owner(p, &app.state, app_id, instance, review_origin)) else { return };
    popup.failure_focus = failure;
    let Some(action) = action else { return };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !native_launch_surface_owned(app, ctx) {
        return;
    }
    // The awaiting card owns only Back/Close, never another Retry.
    if waiting && action != FailureAction::Close { return; }
    match action {
        FailureAction::PlayAfterCloudFailure => {
            if let Some(ticket) = &cloud_offer {
                submit_cloud_failure_offer(app, instance, ticket);
            }
        }
        FailureAction::ShowTechnical | FailureAction::HideTechnical => {
            // Same exact popup/current actor still owns this non-launch action.
            // Verify/recheck keep priority; no action reaches the client.
            if technical.is_some() && !verifyable && !recheckable {
                if let Some(p) = app.launch_popup.as_mut().filter(|p| p.instance == instance
                    && current_scoped_failure_copy(p, &app.state).is_some()) {
                    p.failure_focus.toggle_technical(action);
                }
            }
        }
        FailureAction::RecheckFamily => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if recheckable && let Some(offer) = exact_family_recheck_offer(app, app_id)
                && app.launch_popup.as_ref().is_some_and(|p| p.instance == instance
                    && p.recheck_generation == recheck_generation && p.recheck_offer.as_ref() == Some(&offer)
                    && !p.family_recheck.as_ref().is_some_and(FamilyRecheckUi::pending))
            {
                let phase = match app.client.try_recheck_family_copies(offer.clone()) {
                    Some((lease, receipt)) => FamilyRecheckPhase::Waiting { _lease: lease, receipt },
                    None => FamilyRecheckPhase::Failed,
                };
                let popup = app.launch_popup.as_mut().expect("checked failure popup");
                popup.family_recheck = Some(FamilyRecheckUi { offer, since: std::time::Instant::now(), phase });
                popup.failure_focus = FailureFocus::default();
                ctx.request_repaint();
                // This is strictly a read request. No launch, Retry, preference
                // mutation or synthetic running-app report may follow it.
            }
        }
        FailureAction::Verify => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if verifyable && let Some(expected) = verify_offer.as_ref()
                && app.launch_popup.as_ref().is_some_and(|p| p.instance == instance
                    && p.verify_generation == verify_generation && p.verify_offer.as_ref() == Some(expected))
                && submit_exact_verify(app, ctx, app_id, expected)
            {
                app.launch_popup = None;
                // Show actual Verify worker status, not a fabricated success
                // and never an automatic game launch or repair.
                app.bigpicture.switch_tab(crate::bigpicture::Tab::Downloads, ctx.input(|i| i.time), true);
                nav_sound::play_with_policy(Cue::Confirm, policy);
            }
        }
        FailureAction::Retry => {
            let mut actions = Vec::new();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                // Requery immediately before Retry: a newly trusted busy
                // result is a hard block, not permission to select a lender.
                if !retryable
                    || app.launch_popup.as_ref().is_some_and(|p| current_offline_recovery(p, &app.state)) != offline_recovery
                    || current_device_retry_witness(app.launch_popup.as_ref(), &app.state) != device_witness
                    || device_witness.0 != DeviceRetryGate::Open
                    || prefix_cleanup_popup_blocked(app.launch_popup.as_ref(), &app.state)
                    || crate::builtin::library::family_launch_block(&app.state, app_id).is_some() {
                    if let Some(popup) = app.launch_popup.as_mut().filter(|p| p.instance == instance) {
                        popup.failure_focus = FailureFocus::default();
                    }
                    ctx.request_repaint();
                    return;
                }
                let submission = exact_retry(app, app_id, &mut actions).and_then(|(game, volume, args)| {
                    let (origin, _) = app.launch_popup.as_ref()?.copy_origin.as_ref()?;
                    let ticket = origin.retry(app.state.steam_id, app.state.launch_epoch, &game, volume)?;
                    if current_device_retry_witness(app.launch_popup.as_ref(), &app.state) != device_witness
                        || device_witness.0 != DeviceRetryGate::Open
                        || client::session::prefix_cleanup_blocks_ticket(&ticket, app.state.steam_id, app.state.launch_epoch)
                    {
                        return None;
                    }
                    // The real bool is enqueue admission, not launch success.
                    let queued = app.client.try_launch_selected(ticket.clone(), args);
                    Some((ticket, queued))
                });
                if let Some(popup) = app.launch_popup.as_mut().filter(|p|
                    p.instance == instance && p.copy_pending.is_none()) {
                    if let Some((ticket, queued)) = submission {
                        popup.note_retry_enqueue(queued, offline_recovery);
                        if queued {
                            popup.failure_focus = FailureFocus::default();
                            popup.copy_pending = Some((ticket.clone(), Some(policy)));
                            app.launch_progress.track_retry(&app.state,instance,ticket);
                        }
                    } else {
                        // A vanished/invalid candidate never produced an
                        // enqueue result. Re-review the current detail rather
                        // than attributing a fabricated transport/family error.
                        popup.failure_focus = FailureFocus::default();
                    }
                }
                // A false enqueue keeps the prior failure. A queued retry's
                // exact rejection (or expiry) supplies its own failure;
                // only an exact accepted actor receipt establishes a turn.
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if retry_library_launch(app, app_id, true, &mut actions) {
                app.launch_popup = None;
                nav_sound::play_with_policy(Cue::Confirm, policy);
                app.apply_actions(ctx, actions);
            }
        }
        FailureAction::Close => {
            app.launch_popup = None;
            let now = ctx.input(|i| i.time);
            match failure_close_destination(destination, passive_dismiss, ordinary_steam, app.bigpicture.launch_failure_on_game_detail(app_id)) {
                Some(FailureDestination::GameDetails) => app.bigpicture.open(crate::bigpicture::Page::Game(app_id), now),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(FailureDestination::Compatibility) => app.bigpicture.open(crate::bigpicture::Page::Compatibility(app_id), now),
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                Some(FailureDestination::Compatibility) => {},
                None => {},
            }
            nav_sound::play_with_policy(Cue::Back, policy);
        }
    }
    ctx.request_repaint();
}



fn shader_count_detail(done: u32, total: u32) -> String {
    if total > 0 && done < total {
        t!("Processing Vulkan shaders: {done} / {total}", done = done, total = total).to_string()
    } else {
        t!("Processing Vulkan shaders…").to_owned()
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn shader_stage_progress(stage: client::LaunchPreparationStage) -> Option<f32> {
    match stage {
        client::LaunchPreparationStage::ShaderCompiling { done, total }
            if total > 0 && done <= total => Some(done as f32 / total as f32),
        _ => None,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn shader_stage_detail(stage: client::LaunchPreparationStage) -> Option<String> {
    use client::LaunchPreparationStage::*;
    Some(match stage {
        ShaderCompiling { done, total } => return Some(shader_count_detail(done, total)),
        ShaderSkipRequested => t!("Stopping Vulkan shader processing…"),
        ShaderReaping => t!("Finishing…"),
        ShaderReapFailed => t!("Could not stop the shader worker."),
        ShaderReaped => t!("Vulkan shader processing stopped."),
        ShaderCompiled => t!("Vulkan shaders processed."),
        ShaderSkipped => t!("Vulkan shader processing skipped."),
        ShaderDegraded => t!("Vulkan shader processing could not be completed."),
        ShaderStorageFull => t!("Not enough storage for the Vulkan shader cache."),
        ShaderInputsChanged => t!("Vulkan shader inputs or their verification record changed."),
        ShaderNotStarted => t!("Vulkan shader processing did not start."),
        _ => return None,
    }.to_owned())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn popup_shader_stage(
    state: &client::State, progress: &LaunchProgress, popup: &LaunchPopup, local: &local::LocalState,
) -> Option<client::LaunchPreparationStage> {
    // No guessing from the AppID or unscoped legacy table. An unadmitted
    // or replaced card has only its ordinary preparing state.
    if !matches!(popup.stage, Stage::Launching) || popup.copy_pending.is_some() {
        return None;
    }
    let scope = state.pending_launch_cancel_scope(popup.app_id)?;
    if !progress.scoped_popup.is_some_and(|bound|
        bound.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, popup.instance))
    {
        return None;
    }
    if let Some((copy, admitted)) = popup.copy_origin.as_ref() {
        if !copy_owner_valid(state, copy) || !admitted.is_some_and(|s| s.same_turn(&scope)) {
            return None;
        }
        return copy.read_shader_preparation(state, &scope);
    }
    let (copy, begun) = popup.offline_shader_copy.as_ref()?;
    if !begun.is_some_and(|s| s.same_turn(&scope)) { return None; }
    copy.read_current(state, &scope, local)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn popup_shader_skip_ticket(
    state: &client::State, progress: &LaunchProgress, popup: &LaunchPopup,
) -> Option<client::ShaderPreparationTicket> {
    if !matches!(popup.stage, Stage::Launching) || popup.copy_pending.is_some()
        || !popup.cancel_request.can_request() {
        return None;
    }
    let scope = state.pending_launch_cancel_scope(popup.app_id)?;
    if progress_turn_for_popup(progress, state, popup).0 != Some(scope) {
        return None;
    }
    let (copy, admitted) = popup.copy_origin.as_ref()?;
    if !copy_owner_valid(state, copy) || !admitted.is_some_and(|s| s.same_turn(&scope)) {
        return None;
    }
    copy.read_shader_skip_ticket(state, &scope)
}

fn popup_shader_detail(state: &client::State, progress: &LaunchProgress, popup: &LaunchPopup,
    local: &local::LocalState) -> Option<String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { popup_shader_stage(state, progress, popup, local).and_then(shader_stage_detail) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (state, progress, popup, local); None }
}

fn preparation_detail(state: &client::State, app: AppId) -> Option<String> {
    if let Some(step) = state.install_script.get(&app) {
        return Some(if step.is_empty() { t!("Running install script…").to_owned() }
            else { t!("Running install script: {step}", step = step).to_string() });
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(&(done, total)) = state.shader_compiling.get(&app) {
        return Some(shader_count_detail(done, total));
    }
    state.cloud_syncing.contains(&app).then(|| t!("Syncing Steam Cloud…").to_owned())
}

// Steam Game Mode's otherwise spinner-only surface may show preparation
// feedback only from the actor's current, applied turn. Legacy AppID tables
// cannot distinguish a retired same-game Play from the next turn.
fn scoped_launch_preparation_detail(
    state: &client::State, progress: &LaunchProgress, popup: &LaunchPopup,
    installations: &[model::InstalledGame],
) -> Option<String> {
    use client::{LaunchPhase, LaunchOutcome};
    if !matches!(popup.stage, Stage::Launching) || state.playing.is_some() {
        return None;
    }
    let scope = state.pending_launch_cancel_scope(popup.app_id)?;
    if !progress.scoped_popup.is_some_and(|bound|
        bound.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, popup.instance)) {
        return None;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if popup.copy_pending.is_some() || popup.copy_origin.as_ref().is_some_and(|(ticket, admitted)|
        !copy_owner_valid(state, ticket) || !admitted.is_some_and(|s| s.same_turn(&scope))
            || !state.launch_copy_receipt.as_ref().is_some_and(|receipt|
                receipt.ticket.same_attempt(ticket) && matches!(receipt.status,
                    client::LaunchCopyStatus::Accepted(s) if s.same_turn(&scope)))) {
        return None;
    }
    // start_cloud_read emits Cloud/Advanced for the held launch before
    // CloudSyncing. Unlike the AppID-only flag alone, that pair is a real
    // current-turn observation. Do not label a manual cloud read or a held
    // terminal review as continuing launch.
    if scope.phase == LaunchPhase::Cloud
        && state.online()
        && state.matches_applied_launch_outcome(&scope, &LaunchOutcome::Advanced)
        && state.cloud_syncing.contains(&scope.app_id) {
        return Some(t!("Syncing Steam Cloud…").to_owned());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let (copy, _) = popup.copy_origin.as_ref()?;
        // Existing in-memory selected rows only. The exact accepted copy
        // and actor receipt carry path/turn identity; never probe the disk
        // or pick a default installation to claim runtime preparation.
        let mut rows = installations.iter().filter(|row| copy.matches_row(row));
        let row = rows.next()?;
        if rows.next().is_some() { return None; }
        scoped_preparation_worker_detail(state, scope, &row.install_dir)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = installations; None }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn scoped_preparation_worker_detail(
    state: &client::State, scope: client::LaunchScope, dir: &std::path::Path,
) -> Option<String> {
    let current = state.pending_launch_cancel_scope(scope.app_id)?;
    if !current.same_turn(&scope) { return None; }
    let receipt = state.launch_preparation_for(scope.app_id, dir)?;
    preparation_worker_caption(current.phase, receipt.stage).map(str::to_owned)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn preparation_worker_caption(
    phase: client::LaunchPhase, stage: client::LaunchPreparationStage,
) -> Option<&'static str> {
    // A terminal receipt is not a successful launch or proof of cleanup.
    // The launch outcome/failure card remains authoritative.
    Some(match (phase, stage) {
        (client::LaunchPhase::Prepare, client::LaunchPreparationStage::InstallPreparing) =>
            t!("Running install script…"),
        (_, client::LaunchPreparationStage::RuntimePreparing) => t!("Preparing Proton runtime…"),
        _ => return None,
    })
}

// Project the shared submission only into the exact bound popup, never a
// same-AppID replacement. It is a request status, not actor confirmation.
fn sync_cancel_presentation(app: &mut SteamApp, now: f64) {
    let Some(p) = app.launch_popup.as_mut() else { return; };
    let Some(scope) = app.state.pending_launch_cancel_scope(p.app_id) else { return; };
    if matches!(p.stage, Stage::Launching) && app.launch_progress.scoped_popup.is_some_and(|b|
        b.matches(scope.owner, scope.login_epoch, scope.app_id, scope.turn, p.instance))
        && let Some(request) = app.launch_progress.cancel_submission.request(&scope, now)
    {
        p.cancel_request = request;
    }
}

pub(crate) fn show_progress(app: &mut SteamApp, ctx: &egui::Context, pad: Option<(i8, bool, bool)>,
    menu_request: Option<LaunchMenuTarget>,
) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    settle_copy_admission(app, ctx.input(|i| i.time), None);
    let now = ctx.input(|i| i.time);
    sync_cancel_presentation(app, now);
    if let Some(p) = app.launch_popup.as_mut() {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !matches!(p.stage, Stage::Failed { .. }) { p.recheck_offer = None; p.family_recheck = None; }
        p.cancel_request.expire(now);
        p.clear_preparation_feedback();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let shader_stage = popup_shader_stage(&app.state, &app.launch_progress, p, &app.local);
            p.set_shader_feedback(shader_stage);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let steam = crate::bigpicture::is_steam_skin_ctx(ctx);
            let (scope,_)=progress_turn_for_popup(&app.launch_progress,&app.state,p);
            let preparation=if scope.is_some(){app.launch_progress.for_app(p.app_id)}else{Preparation::Pending};
            let local = steam_launch_preparation(preparation, p.app_id, app.state.playing) == Preparation::Local;
            let cancel_scope = if steam && local {
                p.native_cancel_scope(&app.launch_progress, &app.state)
            } else { None };
            p.steam_abort_clock.sync(cancel_scope, now);
            p.preparation_detail = if !matches!(p.stage, Stage::Launching) {
                None
            } else if steam {
                scoped_launch_preparation_detail(&app.state, &app.launch_progress, p, &app.local.installations)
            } else {
                preparation_detail(&app.state, p.app_id)
            };
        }
        // Other targets have no all-copy installation authority. Preserve
        // their original local preparation readout; do not invent a copy.
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            if matches!(p.stage, Stage::Launching) {
                p.preparation_detail = preparation_detail(&app.state, p.app_id);
            }
        }
    }
    let Some(p) = &app.launch_popup else { return };
    if matches!(p.stage, Stage::Failed { .. }) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let p = app.launch_popup.as_mut().expect("failed popup checked");
            p.revoke_progress_input();
            if app.launch_progress.progress_modal_owner == Some(p.instance) {
                app.launch_progress.progress_modal_owner = None;
            }
        }
        return; // show_failure owns dismissal.
    }
    if let CancelRequest::Sent(at)=p.cancel_request {
        let remaining=30.0-(now-at);
        if remaining.is_finite() && remaining>0.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining.min(30.0)));
        }
    }
    if let Some(until) = progress_deadline(p, app.state.launching, app.state.playing) {
        if now >= until {
            app.launch_popup = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(until - now));
    }
    // Run settlement and deadlines before checking presentation ownership:
    // a higher modal may hide this progress but never delay its real receipt
    // or Running's existing auto-retirement.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let owner = native_progress_owner(app, ctx, pad.is_some());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (input_edges, shader_skip_available) = {
        let ticket = owner.and_then(|_| app.launch_popup.as_ref())
            .filter(|_| crate::bigpicture::is_steam_skin_ctx(ctx))
            .and_then(|p| popup_shader_skip_ticket(&app.state, &app.launch_progress, p));
        let p = app.launch_popup.as_mut().expect("progress checked");
        if owner.is_none() {
            p.revoke_progress_input();
            if app.launch_progress.progress_modal_owner == Some(p.instance) {
                app.launch_progress.progress_modal_owner = None;
            }
            return; // neither the opaque stage nor its footer owns the screen
        }
        let (pressed, released, down) = ctx.input(|i| (
            i.pointer.button_pressed(egui::PointerButton::Primary),
            i.pointer.button_released(egui::PointerButton::Primary),
            i.pointer.button_down(egui::PointerButton::Primary),
        ));
        let frame = ctx.cumulative_frame_nr();
        let before = p.progress_input.generation;
        let shader_skip_available = p.progress_input.observe_shader_skip(ticket);
        let edges = p.progress_input.sync(owner, frame, pressed, released, down);
        if p.progress_input.generation != before {
            p.cancel_arm = CancelArm::default();
            p.focus = PopupFocus::default();
        }
        // Press::A/B are native down edges. Keyboard repeats must not turn a
        // previously held Escape/Enter into a fresh action after reopening.
        ctx.input_mut(|i| i.events.retain(|event| !matches!(event,
            egui::Event::Key { key: egui::Key::Escape | egui::Key::Enter | egui::Key::Space,
                pressed: true, repeat: true, .. })));
        (edges, shader_skip_available)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let shader_skip_available = false;
    // The exact owned, continuously visible preparation frame can hand off
    // one native menu opener. It never replays the old batch nor makes a
    // cancellation/terminal event. All deadlines above still run covered.
    let Some(p) = app.launch_popup.as_ref() else { return };
    let app_id = p.app_id;
    let instance = p.instance;
    let preparation = app.launch_progress.for_app(app_id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let preparation = if progress_turn_for_popup(&app.launch_progress,&app.state,p).0.is_some()
        {preparation}else{Preparation::Pending};
    let screen = ctx.content_rect();
    let s = app.bigpicture.compute_scale(ctx, screen, app.prefs.bigpicture_scale);
    let reduced_motion = crate::bigpicture::is_reduced_motion_ctx(ctx) || app.prefs.bigpicture_instant_menus;
    let policy = nav_policy(app, ctx);
    let frame = ctx.cumulative_frame_nr();
    let focused = crate::bigpicture::handoff::focused(ctx);
    let steam_skin = crate::bigpicture::is_steam_skin_ctx(ctx);
    let preparation = if steam_skin {
        steam_launch_preparation(preparation, app_id, app.state.playing)
    } else { preparation };
    let pad_mode = app.bigpicture.effective_pad_mode(app.prefs.bigpicture_hints);
    let glyph_family = app.bigpicture.active_glyph_family(pad_mode);
    let swap_face_ink = active_pad_swap_face_ink(pad_mode);
    // Evaluate once against this popup instance's clock. The footer, pointer
    // action and B/Escape must all see exactly the same eligibility.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let cancel_scope = p.native_cancel_scope(&app.launch_progress, &app.state);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let cancel_scope: Option<client::LaunchScope> = None;
    // Only a platform with the scoped preparation-cancel actor may offer Cancel.
    // The other platforms can close the message; StopGame is never a substitute.
    let cancel_allowed = cancel_scope.is_some();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let steam_abort = steam_skin.then(|| p.steam_abort_clock.presented(
        matches!(p.stage, Stage::Launching), preparation, p.cancel_request, cancel_scope, now,
    ));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let steam_abort = steam_skin.then(|| steam_launch_abort_presented(p, preparation, now, cancel_allowed));
    if steam_abort == Some(SteamLaunchAbort::Delayed) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let remaining = cancel_scope.and_then(|scope| p.steam_abort_clock.remaining(scope, now));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let remaining = Some(p.since + STEAM_ABORT_DELAY - now);
        if let Some(remaining) = remaining.filter(|r| r.is_finite() && *r > 0.0) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining.min(STEAM_ABORT_DELAY)));
        }
    }

    let (moved, action, _cancel_original) = {
        let Some(p) = app.launch_popup.as_mut() else { return };
        let preparing = matches!(p.stage, Stage::Launching);
        p.cancel_unavailable = steam_abort == Some(SteamLaunchAbort::Unavailable)
            || (steam_abort.is_none() && !cancel_allowed && preparing && preparation == Preparation::Local
                && p.cancel_request.can_request());
        let can_cancel = cancel_allowed && steam_abort.map_or(
            preparing && preparation == Preparation::Local, SteamLaunchAbort::can_cancel,
        );
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let cancel_original = p.cancel_arm.sync(cancel_scope.filter(|_| can_cancel && focused), frame);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let cancel_original: Option<client::LaunchScope> = None;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let edge_ready = input_edges.fresh;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let edge_ready = true;
        let (moved, key_action) = if !edge_ready {
            let _ = p.focus.sync(can_cancel, frame);
            if client::STANDALONE_ARM && let Some(abort) = steam_abort {
                // The new presentation owns and consumes the old keyboard
                // batch even though no action is admitted from this frame.
                let _ = handle_steam_launch_input(ctx, abort, focused, pad);
            }
            (false, None)
        } else if let Some(abort) = steam_abort {
            let _ = p.focus.sync(can_cancel, frame);
            (false, handle_steam_launch_input_with_skip(ctx, abort, focused, pad, shader_skip_available))
        } else {
            let armed = p.focus.sync(can_cancel, frame);
            let (mut moved, mut key_action) = if focused && pad.is_some() {
                p.focus.handle_keys(ctx, can_cancel, armed)
            } else {
                (false, None)
            };
            if let Some((dir, accept, close)) = pad {
                if dir != 0 {
                    moved |= p.focus.move_dir(isize::from(dir), can_cancel);
                }
                if close {
                    key_action = Some(ProgressAction::Close);
                } else if armed && accept && dir == 0 {
                    key_action = Some(p.focus.current);
                }
            }
            (moved, key_action)
        };
        let click_action = progress_card_scaled_with_abort(
            ctx,
            &app.prefs.theme,
            p,
            preparation,
            steam_abort,
            (cancel_allowed, cancel_scope),
            shader_skip_available,
            ProgressPresentation {
                scale: s,
                reduced_motion,
                focused_action: Some(p.focus.current),
                glyph_family,
                swap_face_ink,
            },
        );
        (moved, (key_action, click_action), cancel_original)
    };
    let (key_action, click_action) = action;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let action = {
        let owner_still_current = owner.is_some_and(|original|
            native_progress_owner(app, ctx, pad.is_some()) == Some(original)
                && app.launch_popup.as_ref().is_some_and(|p| p.progress_input.owns_frame(original, frame)));
        if !owner_still_current {
            if let Some(p) = app.launch_popup.as_mut().filter(|p| p.instance == instance) {
                p.revoke_progress_input();
                if app.launch_progress.progress_modal_owner == Some(p.instance) {
                    app.launch_progress.progress_modal_owner = None;
                }
            }
            return; // final owner must still authorize Close, Cancel or Skip
        }
        owned_progress_action(input_edges, owner_still_current, key_action, click_action)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let action = merge_progress_actions(key_action, click_action);
    let action = action.filter(|action| *action != ProgressAction::Cancel || _cancel_original.is_some());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(target) = menu_request {
        if input_edges.fresh && steam_skin && screen.is_finite() && screen.is_positive()
            && owner.is_some_and(|original| native_progress_owner(app, ctx, pad.is_some()) == Some(original)
                && app.launch_popup.as_ref().is_some_and(|p| p.progress_input.owns_frame(original, frame)))
            && let Some(ticket) = app.launch_progress.launch_menu_ticket(&app.state, app.launch_popup.as_ref())
            && app.bigpicture.begin_launch_menu(ctx, ticket, target)
        {
            if let Some(p) = app.launch_popup.as_mut() { p.revoke_progress_input(); }
            app.launch_progress.record_progress_modal(None, false);
        }
        // Preserve the just-painted stage during the opening frame; its
        // stale pointer release or same-batch B must not cancel/close it.
        return;
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = menu_request;
    if moved {
        nav_sound::play_with_policy(Cue::FocusMove, policy);
        ctx.request_repaint();
    }
    match action {
        Some(ProgressAction::SkipShaders) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if steam_skin {
                let current = app.launch_popup.as_ref().filter(|p| p.instance == instance)
                    .and_then(|p| popup_shader_skip_ticket(&app.state, &app.launch_progress, p));
                let client = &app.client;
                if app.launch_popup.as_mut().and_then(|p| p.progress_input.submit_skip(current,
                    |ticket| client.try_skip_shader_compile(ticket.clone()))).is_some()
                {
                    nav_sound::play_with_policy(Cue::Confirm, policy);
                }
            }
            // Do not close or report success until the actor publishes its
            // actual skip/reap receipt; this is only a submitted request.
        }
        Some(ProgressAction::Cancel) => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some(original) = _cancel_original
                && send_native_popup_cancel(app, instance, original,
                    steam_abort == Some(SteamLaunchAbort::Enabled), now) == Some(true)
            {
                nav_sound::play_with_policy(Cue::Back, policy);
            }
            // Enqueue/rejection is not a terminal outcome. The owning card
            // stays until its applied scoped receipt or an explicit Close.
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            { let _ = instance; }
        }
        Some(ProgressAction::Close) => {
            nav_sound::play_with_policy(Cue::Back, policy);
            app.launch_popup = None;
        }
        None => return,
    }
    ctx.request_repaint();
}

/// Session receipts for a revoked launch tail and a genuinely stale request
/// have different meanings. In particular the dispatched tail can still
/// produce a verified late game window: never report it as already expired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDismissNotice {
    Cancelled,
    CancelledPending,
    Expired,
}

impl LaunchDismissNotice {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Cancelled => t!("Game launch cancelled."),
            Self::CancelledPending => t!("The game may still start. If it does, use Stop Game."),
            Self::Expired => t!("Launch request expired or already handled."),
        }
    }
}

fn launch_dismiss_notice(msg: &str) -> Option<LaunchDismissNotice> {
    use LaunchDismissNotice::*;
    let lower = msg.trim().to_ascii_lowercase();
    if lower.contains("launch cancelled. close any open game window before trying again.")
        || lower.contains("launch canceled. close any open game window before trying again.")
    {
        Some(CancelledPending)
    } else if lower.contains("launch request expired") || lower.contains("already handled")
        || lower.contains("duplicate launch") || lower.contains("handoff expired")
    {
        Some(Expired)
    } else if lower.contains("launch cancelled") || lower.contains("launch canceled")
        || lower.contains("handoff cancelled") || lower.contains("handoff canceled")
    {
        Some(Cancelled)
    } else {
        None
    }
}

fn is_stale_or_cancelled_launch_error(msg: &str) -> bool {
    launch_dismiss_notice(msg).is_some()
}

/// Auto-dismiss a stale/cancelled popup and return the actual receipt's
/// localized notice, rather than equating an accepted cancellation to expiry.
fn should_dismiss_for_notice(steam_stage: bool, _msg: &str) -> bool {
    !steam_stage // an unscoped message cannot retire any native launch instance
}

pub(crate) fn dismiss_if_stale_or_cancelled(app: &mut SteamApp, msg: &str) -> Option<LaunchDismissNotice> {
    let notice = launch_dismiss_notice(msg)?;
    // The Steam main-stage B action already closed its exact popup. A bare
    // accepted-cancellation Error has no AppID/instance, so do not tear down
    // a subsequently opened stage. Keep legacy/stale handling elsewhere.
    let steam_stage = client::STANDALONE_ARM && app.bigpicture.active && app.bigpicture.is_steam_skin();
    if should_dismiss_for_notice(steam_stage, msg)
        && !app.launch_progress.owns_scoped_popup(app.launch_popup.as_ref())
        && app.launch_popup.as_ref().is_some_and(|p| matches!(p.stage, Stage::Launching))
    {
        app.launch_popup = None;
    }
    Some(notice)
}

pub(crate) fn expire_progress(app: &mut SteamApp, now: f64) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    settle_copy_admission(app, now, None);
    sync_cancel_presentation(app, now);
    if let Some(p) = app.launch_popup.as_mut() {
        p.cancel_request.expire(now);
    }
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
        // A different observed running game, with no remaining preparation,
        // retires the previous presentation even after Cancel was submitted.
        // This does not report that the old request succeeded.
        Stage::Launching if launching.is_none() && playing.is_some_and(|id| id != p.app_id) => Some(0.0),
        Stage::Launching if p.cancel_request != CancelRequest::Idle => None,
        Stage::Launching if launching == Some(p.app_id) => None,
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
    SkipShaders,
}

#[derive(Clone, Copy)]
struct ProgressPresentation {
    scale: f32,
    reduced_motion: bool,
    focused_action: Option<ProgressAction>,
    glyph_family: GlyphFamily,
    swap_face_ink: bool,
}

/// Explicit, measured D01 wrapper for launch failures. The shared gate paints
/// one veil and translates the actual card, so ink and hit boxes agree.
fn show_steam_d01_failure_modal<R>(
    ctx: &egui::Context,
    modal_id: egui::Id,
    identity: egui::Id,
    screen: egui::Rect,
    card: egui::Rect,
    css_s: f32,
    focused: bool,
    allow_motion: bool,
    content: impl FnOnce(&mut egui::Ui, egui::Rect, bool, bool) -> R,
) -> (R, bool, bool, bool) {
    let layer = egui::LayerId::new(egui::Order::Foreground, modal_id);
    let response = egui::Modal::new(modal_id)
        .area(
            egui::Area::new(modal_id)
                .fixed_pos(screen.min)
                .default_size(screen.size())
                .order(egui::Order::Foreground)
                .constrain(false)
                .movable(false)
                .fade_in(false),
        )
        .backdrop_color(Color32::TRANSPARENT)
        .frame(egui::Frame::NONE)
        .show(ctx, |ui| {
            ui.set_min_size(screen.size());
            ui.set_clip_rect(screen);
            let topmost = ctx.memory(|m| m.top_modal_layer() == Some(layer));
            if !ui.is_visible() {
                // A brand-new Area may do an invisible sizing pass. Do not
                // give the shared entrance clock a static/settled visit for
                // this non-presentation. The visible pass starts at t=0.
                return (content(ui, card, false, false), false, false);
            }
            let (shown, chrome, entrance) = zoo::paint_d01_entrance_gated(
                ui, screen, card, css_s, focused && topmost, identity, allow_motion, 1.0,
            );
            let ready = entrance.confirmation_allowed()
                && screen.contains_rect(shown) && ui.clip_rect().contains_rect(shown)
                && !ctx.will_discard();
            let owner = focused && topmost && !ctx.will_discard() && ctx.current_pass_index() == 0;
            let outcome = content(ui, shown, ready, owner);
            // The guard records the actual completed card/rows (not just
            // the outer shell); never give credit to a sizing/discarded pass.
            drop(entrance);
            (outcome, chrome.dismissed_outside, ready)
        });
    let (outcome, outside, ready) = response.inner;
    (outcome, outside && response.is_top_modal, ready && response.is_top_modal, response.is_top_modal)
}

/// Exact visual size is derived from the real localized failure copy.
/// A long message gets a scrollable body, not an offscreen affirmative row.
struct SteamFailureButton {
    action: FailureAction,
    enabled: bool,
    local: egui::Rect,
    label: std::sync::Arc<egui::Galley>,
}

#[derive(Clone, Copy, Debug)]
struct FailureTextMetrics {
    pct: u8,
    name: f32,
    headline: f32,
    guidance: f32,
    button: f32,
    reading_min: f32,
}

fn failure_text_metrics(ctx: &egui::Context, scale: f32) -> FailureTextMetrics {
    use crate::bigpicture::steam_ui::settings_paint;
    let pct = settings_paint::native_text_scale_pct(ctx);
    let factor = settings_paint::text_scale_factor(pct);
    FailureTextMetrics {
        pct,
        name: (20.0 * scale).max(18.0) * factor,
        headline: (15.5 * scale).max(14.5) * factor,
        guidance: (14.0 * scale).max(13.0) * factor,
        button: (15.0 * scale).max(14.0) * factor,
        reading_min: (22.0 * scale).max(20.0) * factor,
    }
}

struct SteamFailureLayout {
    card: egui::Rect,
    text: FailureTextMetrics,
    pad: f32,
    footer_h: f32,
    gap: f32,
    buttons: Vec<SteamFailureButton>,
}

impl SteamFailureLayout {
    fn offers(&self, action: FailureAction) -> bool {
        self.buttons.iter().any(|button| button.action == action && button.enabled)
    }
}

fn steam_failure_footer_layout(
    p: &egui::Painter, inner: f32, scale: f32, text_size: f32, spacing: egui::Vec2,
    labels: &[(FailureAction, &str, bool)],
) -> (Vec<SteamFailureButton>, f32) {
    let font = w::font_bold(text_size);
    let pad_x = (18.0 * scale).min(inner * 0.25);
    let mut buttons = Vec::with_capacity(labels.len());
    let (mut x, mut y, mut row_h) = (0.0_f32, 0.0_f32, 0.0_f32);
    for &(action, text, enabled) in labels {
        let full = p.layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER);
        let width = (full.size().x + 2.0 * pad_x).max(112.0 * scale).min(inner);
        let label_width = (width - 2.0 * pad_x).max(1.0);
        let label = if full.size().x <= label_width { full } else {
            p.layout(text.to_owned(), font.clone(), Color32::PLACEHOLDER, label_width)
        };
        let height = (48.0 * scale).max(48.0).max(label.size().y + 12.0 * scale);
        let mut left = if x > 0.0 { x + spacing.x } else { 0.0 };
        if left > 0.0 && left + width > inner {
            y += row_h + spacing.y;
            left = 0.0;
            row_h = 0.0;
        }
        let local = egui::Rect::from_min_size(pos2(left, y), vec2(width, height));
        buttons.push(SteamFailureButton { action, enabled, local, label });
        x = left + width;
        row_h = row_h.max(height);
    }
    (buttons, y + row_h)
}

fn steam_failure_layout(
    ctx: &egui::Context, screen: egui::Rect, inner_width: f32,
    css_s: f32, s: f32, retryable: bool, verifyable: bool, close_label: &str, name: &str, headline: &str, guidance: Option<&str>,
    pal: &SteamModalPalette, retry_enabled: bool,
) -> SteamFailureLayout {
    steam_failure_layout_secondary(ctx, screen, inner_width, css_s, s, retryable,
        verifyable.then_some(FailureAction::Verify), close_label, name, headline, guidance, pal, retry_enabled)
}

fn steam_failure_layout_secondary(
    ctx: &egui::Context, screen: egui::Rect, inner_width: f32,
    css_s: f32, s: f32, retryable: bool, secondary: Option<FailureAction>, close_label: &str,
    name: &str, headline: &str, guidance: Option<&str>, pal: &SteamModalPalette, retry_enabled: bool,
) -> SteamFailureLayout {
    let pad = (24.0 * css_s).clamp(16.0, 36.0);
    let width = (inner_width + 2.0 * pad).min((screen.width() - 16.0 * css_s).max(1.0));
    let max_h = (screen.height() - 16.0 * css_s).max(1.0);
    // Give up decorative padding before starving the reading viewport of a
    // complete text line next to the minimum usable Close button.
    let text = failure_text_metrics(ctx, s);
    let reading_min = text.reading_min;
    let close_min = (48.0 * s).max(48.0);
    let pad = pad.min(width * 0.2).min((screen.height() * 0.15).max(0.0))
        .min(((max_h - close_min - reading_min) * 0.5).max(0.0));
    let inner = (width - 2.0 * pad).max(1.0);
    // Layout only; this painter is not used to submit any shapes.
    let p = ctx.layer_painter(egui::LayerId::background());
    let wrapped_height = |text: &str, size: f32, bold: bool, color: Color32, width: f32| {
        p.layout(text.to_owned(), if bold { w::font_bold(size) } else { w::font(size) }, color, width.max(1.0)).size().y
    };
    let mut body = wrapped_height(name, text.name, true, pal.header_text, inner)
        + 6.0 * s + wrapped_height(headline, text.headline, false, pal.destructive_accent, inner)
        + 8.0 * s;
    let guide_pad = (12.0 * s).round().clamp(8.0, 20.0);
    if let Some(guide) = guidance {
        body += 10.0 * s + 2.0 * (10.0 * s).round().clamp(6.0, 16.0) + wrapped_height(
            guide, text.guidance, false, pal.body_text, inner - 2.0 * guide_pad,
        ) + 4.0 * s;
    }
    let spacing = ctx.global_style().spacing.item_spacing;
    let mut labels = Vec::with_capacity(3);
    if retryable { labels.push((FailureAction::Retry, t!("Retry"), retry_enabled)); }
    if let Some(action) = secondary { labels.push((action, action.label(), true)); }
    labels.push((FailureAction::Close, close_label, true));
    let inner_max_h = (max_h - 2.0 * pad).max(0.0);
    let mut gap = 14.0 * s;
    let (mut buttons, mut footer_h) = steam_failure_footer_layout(&p, inner, s, text.button, spacing, &labels);
    if footer_h + gap + (22.0 * s * crate::bigpicture::steam_ui::settings_paint::text_scale_factor(text.pct)).min(inner_max_h * 0.25) > inner_max_h {
        // No phantom focus/hit boxes when physically unable to fit the full
        // footer. Keep the safe dismissal before sacrificing the whole card.
        (buttons, footer_h) = steam_failure_footer_layout(&p, inner, s, text.button, spacing, &labels[labels.len()-1..]);
    }
    if footer_h > inner_max_h {
        buttons.clear();
        footer_h = 0.0; // Back still dismisses this actual topmost card.
    }
    let remaining = (inner_max_h - footer_h).max(0.0);
    gap = gap.min((remaining - reading_min.min(remaining)).max(0.0));
    let height = (2.0 * pad + body + gap + footer_h).min(max_h);
    SteamFailureLayout { card: egui::Rect::from_center_size(screen.center(), vec2(width, height)), text, pad, footer_h, gap, buttons }
}

/// Official `MainPanelAppRunning` (`sp.js` `mod 23644`) input handler:
// A current running-game receipt outranks a stale local launch-preparation
// marker for the Steam fullscreen abort affordance.
fn steam_launch_preparation(preparation: Preparation, app_id: AppId, playing: Option<AppId>) -> Preparation {
    if playing == Some(app_id) { Preparation::Pending } else { preparation }
}

const STEAM_ABORT_DELAY: f64 = 5.0;

/// Official MainPanelAppRunning delays only its local abort affordance.
/// This must not become Close during the initial delay. External, already
/// running and non-cancellable preparations retain their prior close path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SteamLaunchAbort {
    Delayed,
    Enabled,
    Waiting,
    Unavailable,
    CloseOnly,
}

impl SteamLaunchAbort {
    fn can_cancel(self) -> bool { self == Self::Enabled }
    fn back_action(self) -> Option<ProgressAction> {
        match self {
            Self::Delayed | Self::Waiting => None,
            Self::Enabled => Some(ProgressAction::Cancel),
            Self::CloseOnly | Self::Unavailable => Some(ProgressAction::Close),
        }
    }
}

fn steam_launch_abort(popup: &LaunchPopup, preparation: Preparation, now: f64) -> SteamLaunchAbort {
    if matches!(popup.stage, Stage::Launching) && preparation == Preparation::Local {
        let elapsed = now - popup.since;
        if elapsed.is_finite() && elapsed >= STEAM_ABORT_DELAY {
            SteamLaunchAbort::Enabled
        } else {
            SteamLaunchAbort::Delayed
        }
    } else {
        SteamLaunchAbort::CloseOnly
    }
}

// Native Steam mode starts the presentation delay only while the exact
// actor phase is cancellable. A popup's creation time is not launch evidence.
// This does not extend or reset a cancellation request's actor timeout.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct SteamAbortClock(Option<(client::LaunchScope, f64)>);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl SteamAbortClock {
    fn sync(&mut self, scope: Option<client::LaunchScope>, now: f64) {
        let Some(scope) = scope.filter(|_| now.is_finite()) else {
            self.0 = None;
            return;
        };
        if !self.0.is_some_and(|(previous, start)| previous == scope && now >= start) {
            self.0 = Some((scope, now));
        }
    }

    fn remaining(&self, scope: client::LaunchScope, now: f64) -> Option<f64> {
        let (current, start) = self.0?;
        let age = now - start;
        (current == scope && age.is_finite() && age >= 0.0).then_some(STEAM_ABORT_DELAY - age)
    }

    fn presented(
        &self, launching: bool, preparation: Preparation, request: CancelRequest,
        scope: Option<client::LaunchScope>, now: f64,
    ) -> SteamLaunchAbort {
        if !launching || preparation != Preparation::Local {
            SteamLaunchAbort::CloseOnly
        } else if matches!(request, CancelRequest::Sent(_)) {
            SteamLaunchAbort::Waiting
        } else if let Some(scope) = scope {
            if self.remaining(scope, now).is_some_and(|remaining| remaining <= 0.0) {
                SteamLaunchAbort::Enabled
            } else {
                SteamLaunchAbort::Delayed
            }
        } else {
            SteamLaunchAbort::Unavailable
        }
    }
}

#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn steam_launch_abort_presented(popup: &LaunchPopup, preparation: Preparation, now: f64, cancel_available: bool)
    -> SteamLaunchAbort {
    let probe = steam_launch_abort(popup, preparation, now);
    if probe == SteamLaunchAbort::CloseOnly {
        probe
    } else if matches!(popup.cancel_request, CancelRequest::Sent(_)) {
        SteamLaunchAbort::Waiting
    } else if probe == SteamLaunchAbort::Enabled && !cancel_available {
        SteamLaunchAbort::Unavailable
    } else { probe }
}

/// An unarmed frame still consumes the old batch, but offers no action.
fn handle_steam_launch_input(
    ctx: &egui::Context,
    abort: SteamLaunchAbort,
    focused: bool,
    pad: Option<(i8, bool, bool)>,
) -> Option<ProgressAction> {
    handle_steam_launch_input_with_skip(ctx, abort, focused, pad, false)
}

fn handle_steam_launch_input_with_skip(
    ctx: &egui::Context,
    abort: SteamLaunchAbort,
    focused: bool,
    pad: Option<(i8, bool, bool)>,
    skip_available: bool,
) -> Option<ProgressAction> {
    let (escape, confirm) = if focused && pad.is_some() {
        ctx.input_mut(|i| {
            // A held Back can span Waiting and the next actionable presentation.
            // Drain repeats without treating them as another decision.
            let esc = i.events.iter().any(|event| matches!(event, egui::Event::Key {
                key: egui::Key::Escape, pressed: true, repeat: false, modifiers, ..
            } if modifiers.matches_logically(egui::Modifiers::NONE)));
            let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            let enter = i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
            let space = i.consume_key(egui::Modifiers::NONE, egui::Key::Space);
            let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft);
            let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight);
            let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
            let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
            let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
            (esc, enter || space)
        })
    } else {
        (false, false)
    };
    let pad_cancel = focused && pad.is_some_and(|(_, _, close)| close);
    if escape || pad_cancel {
        abort.back_action()
    } else if focused && skip_available && pad.is_some_and(|(dir, accept, _)| {
        dir == 0 && (accept || confirm)
    }) {
        Some(ProgressAction::SkipShaders)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchSpinner {
    Hidden,
    Static,
    Animated,
}

fn launch_spinner_policy(
    preparing: bool, reduced_motion: bool, visible: bool, focused: bool, eco: bool,
) -> LaunchSpinner {
    if !preparing || reduced_motion || !visible {
        LaunchSpinner::Hidden
    } else if !focused || eco {
        LaunchSpinner::Static
    } else {
        LaunchSpinner::Animated
    }
}

// sp.css mod 33788: the ordinary Medium image is exactly 140x140 CSS
// pixels in a centered flex container. Keep the viewport bound for very
// small windows; do not apply the unrelated BigPictureBoot clamp.
const STEAM_LAUNCH_SPINNER_CSS: f32 = 140.0;
fn steam_launch_spinner_box(stage_rect: egui::Rect, css_s: f32) -> Option<egui::Rect> {
    if !stage_rect.is_finite() || !stage_rect.is_positive() || !css_s.is_finite() || css_s <= 0.0 {
        return None;
    }
    let min_side = stage_rect.width().min(stage_rect.height());
    if min_side < 24.0 { return None; }
    let side = (STEAM_LAUNCH_SPINNER_CSS * css_s).min(min_side);
    Some(egui::Rect::from_center_size(stage_rect.center(), vec2(side, side)))
}

/// Paint a clean smooth SteamOS circular loading spinner ring (`sp.css` `img.Medium`
/// `140 CSS px`, zero Aurora triangle-`A` shapes) centered in `stage_rect`.
fn paint_steamos_launch_spinner(
    p: &egui::Painter,
    stage_rect: egui::Rect,
    css_s: f32,
    now: f64,
    motion: LaunchSpinner,
) -> bool {
    if motion == LaunchSpinner::Hidden || !stage_rect.is_finite() || !stage_rect.is_positive()
        || !p.clip_rect().intersect(stage_rect).is_positive() {
        return false;
    }
    let Some(spinner_box) = steam_launch_spinner_box(stage_rect, css_s) else { return false; };
    let diameter = spinner_box.width();
    // The self-drawn ring has its own ink inset within the CSS image box:
    // this is not a claim to reproduce the official PNG pixel-for-pixel.
    let radius = diameter * 0.36;
    let stroke_w = (diameter * 0.052).clamp(2.5, 9.0).min(diameter * 0.20);
    let center = spinner_box.center();

    // Subtle circular track over the opaque black launch stage.
    p.circle_stroke(
        center,
        radius,
        Stroke::new(stroke_w, Color32::from_rgba_unmultiplied(0xff, 0xff, 0xff, 0x1c)),
    );

    // Smooth rotating luminous Steam-blue-to-white sweep arc.
    const SEGMENTS: usize = 44;
    const SWEEP_RAD: f32 = std::f32::consts::TAU * (260.0 / 360.0);
    let head_angle = if motion != LaunchSpinner::Animated || !now.is_finite() {
        -std::f32::consts::FRAC_PI_2
    } else {
        let turns = (now.rem_euclid(1.2) / 1.2) as f32;
        turns * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2
    };
    let tail_angle = head_angle - SWEEP_RAD;
    let mut prev = {
        let (sy, sx) = tail_angle.sin_cos();
        center + radius * vec2(sx, sy)
    };
    for i in 1..=SEGMENTS {
        let t = i as f32 / SEGMENTS as f32;
        let ang = tail_angle + SWEEP_RAD * t;
        let (sy, sx) = ang.sin_cos();
        let next = center + radius * vec2(sx, sy);
        let alpha = (t * t * 255.0).round().clamp(0.0, 255.0) as u8;
        let rgb = w::mix(SpPalette::BLUE_8, Color32::WHITE, (t - 0.35).clamp(0.0, 1.0) / 0.65);
        let col = Color32::from_rgba_unmultiplied(rgb.r(), rgb.g(), rgb.b(), alpha);
        p.line_segment([prev, next], Stroke::new(stroke_w, col));
        prev = next;
    }
    p.circle_filled(prev, stroke_w * 0.5, Color32::WHITE);
    motion == LaunchSpinner::Animated && now.is_finite()
}

// A localized status may wrap. Preserve the usual centered spinner if the
// copy fits below it; otherwise reserve the status above the fixed footer
// and center the spinner in the remaining stage, never behind the text.
fn steam_progress_feedback_layout(stage: egui::Rect, size: egui::Vec2, css_s: f32)
    -> (egui::Rect, egui::Pos2) {
    let gap = (8.0 * css_s).min(stage.height().max(0.0) * 0.08);
    let last_top = (stage.bottom() - gap - size.y).max(stage.top());
    let preferred = (stage.center().y + 85.0 * css_s - size.y * 0.5)
        .max(steam_launch_spinner_box(stage, css_s).map_or(stage.top(), |spinner| spinner.bottom() + gap))
        .min(last_top).max(stage.top());
    let spinner_stage = if steam_launch_spinner_box(stage, css_s)
        .is_some_and(|spinner| spinner.bottom() + gap > preferred) {
        egui::Rect::from_min_max(stage.min,
            pos2(stage.right(), (preferred - gap).max(stage.top())))
    } else { stage };
    (spinner_stage, pos2(stage.center().x - size.x * 0.5, preferred))
}

/// Official `SteamGameMode` `MainPanelAppRunning` (`sp.js` `mod 23644` + `mod 76387`):
/// Opaque full-screen `#000` launch stage covering the exact viewport (hiding top bar),
/// centered smooth SteamOS spinner ring while `Stage::Launching` (zero Aurora triangle-`A`),
/// and bottom `.BasicFooter` (`41.5 * css_s`) with dynamic controller `[Guide] Menu` and
/// conditional `[B] Abort Game` (`#Button_AbortGame`) when `can_cancel == true`.
fn paint_steam_launch_stage(
    ctx: &egui::Context,
    popup: &LaunchPopup,
    abort: SteamLaunchAbort,
    cancel_scope: Option<client::LaunchScope>,
    shader_skip_available: bool,
    focused: bool,
    presentation: ProgressPresentation,
) -> Option<ProgressAction> {
    use egui::PointerButton::Primary;

    let screen = ctx.content_rect();
    if !screen.is_finite() || !screen.is_positive() {
        return None;
    }
    let preparing = matches!(popup.stage, Stage::Launching);
    let css_s = chrome::steam_launcher_css_scale(screen, presentation.scale, ctx.pixels_per_point());
    let footer_h = chrome::standard_launcher_footer_height(screen, css_s);
    let footer_rect = egui::Rect::from_min_max(
        pos2(screen.left(), (screen.bottom() - footer_h).max(screen.top())),
        screen.max,
    );
    let stage_rect = egui::Rect::from_min_max(screen.min, pos2(screen.right(), footer_rect.top()));
    let family = presentation.glyph_family;
    let guide_glyph = if family == GlyphFamily::Xbox {
        SteamGlyph::XboxGuide
    } else {
        SteamGlyph::from_press(Press::Guide, family)
    };
    let abort_press = if presentation.swap_face_ink { Press::A } else { Press::B };
    let abort_glyph = SteamGlyph::from_press(abort_press, family);
    let menu_label = i18n::steam_loc_or("#ActionButtonLabelMenu", t!("Menu"));
    let abort_label = i18n::steam_loc_or("#Button_AbortGame", "Abort Game");
    // One authoritative presentation feeds B, its actual label and pointer
    // target. A noninterruptible stage offers Close, never Abort Game.
    let footer_action = abort.back_action();
    let action_label = if footer_action==Some(ProgressAction::Close) { t!("Close") }
        else { abort_label.as_str() };

    let mut prompts = Vec::with_capacity(3);
    prompts.push(FooterPrompt {
        glyph: guide_glyph,
        label: menu_label.as_str(),
        align_left: true,
        flashed: false,
        hint_index: 0,
    });
    if footer_action.is_some() {
        prompts.push(FooterPrompt {
            glyph: abort_glyph,
            label: action_label,
            align_left: false,
            flashed: false,
            hint_index: 1,
        });
    }

    if shader_skip_available {
        let skip_press = if presentation.swap_face_ink { Press::B } else { Press::A };
        prompts.push(FooterPrompt {
            glyph: SteamGlyph::from_press(skip_press, family),
            label: t!("Skip"),
            align_left: false,
            flashed: false,
            hint_index: 2,
        });
    }

    let now = ctx.input(|i| i.time);
    let mut action = None;
    let mut animate_visible_spinner = false;
    let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
    let eco = zoo::motion_low_power();
    egui::Area::new(egui::Id::unique(("bp-launch-progress", popup.app_id, popup.instance, popup.progress_widget_generation())))
        .fixed_pos(screen.min)
        .default_size(screen.size())
        .order(egui::Order::Foreground)
        .constrain(false)
        .fade_in(false)
        .movable(false)
        .show(ctx, |ui| {
            egui::Frame::NONE.show(ui, |ui| {
                let _ = ui.allocate_exact_size(screen.size(), Sense::hover());
                let p = ui.painter().with_clip_rect(screen);
                // ContainerBackground is #000 in sp.css mod 33788. Paint the
                // exact viewport, not a themed panel/underlay; BasicFooter
                // remains its normal translucent black over this opaque base.
                p.rect_filled(screen, CornerRadius::ZERO, Color32::BLACK);
                let visible = !minimized && ui.is_visible() && ui.is_rect_visible(stage_rect);
                let spinner = launch_spinner_policy(
                    preparing, presentation.reduced_motion, visible, focused, eco,
                );
                let stage_painter = p.with_clip_rect(stage_rect);
                let evidence = if preparing {
                    popup.shader_detail.as_deref().or(popup.preparation_detail.as_deref())
                } else { None };
                let noninterruptible = (preparing && abort==SteamLaunchAbort::CloseOnly)
                    .then(|| t!("Return to game details without cancelling the launch."));
                let cancel_feedback = popup.cancel_request.feedback(abort==SteamLaunchAbort::Unavailable);
                if let Some(text) = cancel_feedback.or(evidence).or(noninterruptible) {
                    // Show only evidence owned by this card. Cancel feedback
                    // still wins; ordinary unproven stages remain spinner-only.
                    let width = (stage_rect.width() - 32.0 * css_s).max(1.0);
                    let galley = p.layout(text.to_owned(), w::font(18.0 * css_s), SpPalette::GREYNEUTRAL_12, width);
                    let mut size = galley.size();
                    let bar_h = zoo::PROGRESS_BAR_HEIGHT_CSS * css_s;
                    let gap = 8.0 * css_s;
                    let progress = popup.shader_progress.filter(|_| preparing && visible
                        && cancel_feedback.is_none() && popup.shader_detail.is_some()
                        && stage_rect.height() >= size.y + bar_h + 2.0 * gap
                        && stage_rect.width() >= 64.0 * css_s);
                    if progress.is_some() { size.y += gap + bar_h; }
                    let (spinner_stage, text_pos) = steam_progress_feedback_layout(stage_rect, size, css_s);
                    if let Some(frac) = progress {
                        let bar_rect = egui::Rect::from_center_size(
                            pos2(stage_rect.center().x, text_pos.y + size.y - bar_h * 0.5),
                            vec2(width.min(320.0 * css_s), bar_h),
                        );
                        zoo::paint_zoo_progress_bar(&stage_painter, bar_rect, Some(frac), 0.0, css_s);
                    }
                    animate_visible_spinner = paint_steamos_launch_spinner(&stage_painter, spinner_stage, css_s, now, spinner);
                    stage_painter.galley(text_pos, galley, SpPalette::GREYNEUTRAL_12);
                } else {
                    animate_visible_spinner = paint_steamos_launch_spinner(&stage_painter, stage_rect, css_s, now, spinner);
                }
                // Official Um (mod 23644) invokes Hu.j (mod 76387) with
                // showFooter/doneLoading ONLY: LoadingStatus renders the
                // supplied children, which are absent here. Do not invent
                // a label, phase or percentage without a specific live receipt.
                let hit_rects = chrome::paint_footer_chrome(&p, footer_rect, &prompts, family, css_s, false);
                if focused && footer_action.is_some() {
                    if let Some((_, item_rect)) = hit_rects.iter().find(|(idx, _)| *idx == 1) {
                        let min_target = (44.0 * css_s).max(44.0);
                        let hit = egui::Rect::from_center_size(
                            item_rect.center(),
                            vec2(item_rect.width().max(min_target), item_rect.height().max(min_target)),
                        )
                        .intersect(footer_rect);
                        // Grow vertically but never across the adjacent Skip prompt.
                        let hit = if shader_skip_available {
                            hit.intersect(egui::Rect::from_min_max(
                                pos2(item_rect.left(), footer_rect.top()),
                                pos2(item_rect.right(), footer_rect.bottom()),
                            ))
                        } else { hit };
                        if hit.is_positive()
                            && ui
                                .interact(
                                    hit,
                                    egui::Id::unique(("bp-launch-abort-footer", popup.app_id, popup.instance,
                                        popup.progress_widget_generation(), cancel_scope.map(client::LaunchScope::turn_key))),
                                    Sense::click(),
                                )
                                .clicked_by(Primary)
                        {
                            action = footer_action;
                        }
                    }
                }
                if focused && shader_skip_available && action.is_none()
                    && let Some((_, item_rect)) = hit_rects.iter().find(|(idx, _)| *idx == 2)
                {
                    let hit = egui::Rect::from_min_max(
                        pos2(item_rect.left(), footer_rect.top()),
                        pos2(item_rect.right(), footer_rect.bottom()),
                    ).intersect(footer_rect);
                    if hit.is_positive() && !hit_rects.iter().any(|(idx, other)| {
                        *idx != 2 && hit.intersect(*other).is_positive()
                    }) && ui.interact(
                        hit,
                        egui::Id::unique(("bp-launch-skip-footer", popup.app_id, popup.instance,
                            popup.progress_widget_generation())),
                        Sense::click(),
                    ).clicked_by(Primary) {
                        action = Some(ProgressAction::SkipShaders);
                    }
                }
            });
        });

    if animate_visible_spinner {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    action
}

/// Do not label auto/local/workshop mappings as a confirmed gamepad template.
#[cfg(test)]
fn gap17_layout_label(choice: &client::BindingChoice) -> Option<&'static str> {
    use client::{BindingChoice::Template, BuiltInTemplate as B, TemplateChoice::BuiltIn};
    match choice {
        Template(BuiltIn(B::Gamepad)) => Some(t!("Gamepad")),
        Template(BuiltIn(B::Camera)) => Some(t!("Gamepad with Camera Controls")),
        Template(BuiltIn(B::Precision)) => Some(t!("Gamepad with High Precision Aim")),
        client::BindingChoice::Auto => Some(t!("Automatic (default)")),
        _ => None,
    }
}

#[cfg(test)]
fn progress_card(
    ctx: &egui::Context, t: &ui::Theme, popup: &LaunchPopup, preparation: Preparation,
) -> Option<ProgressAction> {
    progress_card_scaled(
        ctx,
        t,
        popup,
        preparation,
        ProgressPresentation {
            scale: 1.0,
            reduced_motion: false,
            focused_action: Some(popup.focus.current),
            glyph_family: GlyphFamily::SteamDeck,
            swap_face_ink: false,
        },
    )
}

#[cfg(test)]
fn progress_card_scaled(
    ctx: &egui::Context,
    t: &ui::Theme,
    popup: &LaunchPopup,
    preparation: Preparation,
    presentation: ProgressPresentation,
) -> Option<ProgressAction> {
    let steam_abort = crate::bigpicture::is_steam_skin_ctx(ctx)
        .then(|| steam_launch_abort(popup, preparation, ctx.input(|i| i.time)));
    progress_card_scaled_with_abort(ctx, t, popup, preparation, steam_abort, (true, None), false, presentation)
}

fn progress_card_scaled_with_abort(
    ctx: &egui::Context,
    t: &ui::Theme,
    popup: &LaunchPopup,
    preparation: Preparation,
    steam_abort: Option<SteamLaunchAbort>,
    (cancel_allowed, cancel_scope): (bool, Option<client::LaunchScope>),
    shader_skip_available: bool,
    presentation: ProgressPresentation,
) -> Option<ProgressAction> {
    use egui::PointerButton::Primary;

    let preparing = matches!(popup.stage, Stage::Launching);
    let focused = crate::bigpicture::handoff::focused(ctx);

    if let Some(abort) = steam_abort {
        let abort=if abort.can_cancel()&&!cancel_allowed{SteamLaunchAbort::Unavailable}else{abort};
        return paint_steam_launch_stage(ctx, popup, abort, cancel_scope, shader_skip_available, focused, presentation);
    }
    let can_cancel = cancel_allowed && preparing && preparation == Preparation::Local;

    let ProgressPresentation { scale: s, reduced_motion, focused_action, .. } = presentation;
    let mut action = None;
    let width = (ctx.content_rect().width() - 64.0).clamp(1.0, 480.0 * s);
    egui::Area::new(egui::Id::unique(("bp-launch-progress", popup.app_id, popup.instance, popup.progress_widget_generation())))
        .anchor(Align2::CENTER_TOP, vec2(0.0, (56.0 * s).min(64.0)))
        .order(egui::Order::Foreground)
        .default_size(vec2(width + 38.0, 128.0 * s))
        .fade_in(false)
        .movable(false)
        .show(ctx, |ui| {
            w::card(t).stroke(Stroke::new(1.0, t.border)).show(ui, |ui| {
                ui.set_width(width);
                ui.add(egui::Label::new(w::text_bold(&popup.name, (18.0 * s).max(16.0), t.text)).truncate());
                ui.add_space(6.0 * s);
                ui.horizontal_wrapped(|ui| {
                    if preparing {
                        if reduced_motion {
                            ui.label(w::text(icons::CLOCK, (16.0 * s).max(15.0), t.accent));
                        } else {
                            ui.add(egui::Spinner::new().size((20.0 * s).max(18.0)).color(t.accent));
                        }
                    } else {
                        ui.label(w::text(icons::CHECK, (16.0 * s).max(15.0), t.play));
                    }
                    if preparing && preparation == Preparation::Steam {
                        ui.label(w::text(t!("Steam is starting the game. Closing this message won’t cancel the launch."), (14.5 * s).max(13.5), t.text_dim));
                    } else if preparing {
                        let label = popup.cancel_request.feedback(popup.cancel_unavailable).map(str::to_owned)
                            .or_else(|| popup.shader_detail.clone())
                            .or_else(|| popup.preparation_detail.clone())
                            .unwrap_or_else(|| t!("Preparing to launch…").to_owned());
                        ui.label(w::text(label, (14.5 * s).max(13.5), t.text_dim));
                    } else {
                        ui.label(w::text(t!("Running"), (14.5 * s).max(13.5), t.play));
                    }
                });
                ui.add_space(10.0 * s);
                ui.horizontal_wrapped(|ui| {
                    let close_focused = focused && focused_action == Some(ProgressAction::Close);
                    let close_resp = popup_pill_button(ui, t, t!("Close"), false, close_focused, focused, s);
                    if close_resp.clicked_by(Primary) {
                        action = Some(ProgressAction::Close);
                    }
                    if can_cancel {
                        let cancel_focused = focused && focused_action == Some(ProgressAction::Cancel);
                        let cancel_resp = ui.push_id(("launch-cancel", popup.instance,
                            cancel_scope.map(client::LaunchScope::turn_key)), |ui|
                            popup_pill_button(ui, t, t!("Cancel"), true, cancel_focused, focused, s)).inner;
                        if cancel_resp.clicked_by(Primary) {
                            action = Some(ProgressAction::Cancel);
                        }
                    }
                });
            });
        });
    action
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn send_native_popup_cancel(app: &mut SteamApp, instance: u64, original: client::LaunchScope,
    allow_observer_abort: bool, now: f64) -> Option<bool> {
    let popup=app.launch_popup.as_ref().filter(|p|p.instance==instance&&p.app_id==original.app_id)?;
    if popup.native_cancel_scope(&app.launch_progress, &app.state) != Some(original) {
        return None;
    }
    let app_id = original.app_id;
    if popup.copy_origin.as_ref().is_some_and(|(ticket, _)|
        !app.state.accepts_pending_launch_cancel_from_ticket(&original, ticket))
    {
        // Current mount/copy evidence was revoked after the row was painted.
        // This is a refusal, not a cancellation or a queue admission.
        let popup=app.launch_popup.as_mut().filter(|p|p.app_id==app_id&&p.instance==instance)?;
        popup.cancel_request=app.launch_progress.cancel_submission.mark(original, false, now);
        return Some(false);
    }
    let abort = app.launch_progress.abort_ticket.as_ref().filter(|(binding, scope, ticket)|
        allow_observer_abort && app.state.playing.is_none()
            && *scope == original
            && Some(*binding) == app.launch_progress.window_start
            && binding.matches(&app.state, Some(popup))
            && ticket.matches(app_id, app.state.steam_id))
        .map(|(_, _, ticket)| ticket.clone());
    // A process-observer Abort is only possible with its precise live ticket.
    // Otherwise use the actor's same-turn preparation cancellation, never StopGame.
    // Neither successful queue admission nor failure establishes cancellation.
    let delivered = if let Some(ticket) = abort {
        app.client.try_cancel_pending_launch(original, ticket)
    } else {
        app.client.try_cancel_launch_scope(original)
    };
    app.launch_progress.abort_ticket=None;
    let popup=app.launch_popup.as_mut().filter(|p|p.app_id==app_id && p.instance==instance)?;
    popup.cancel_request=app.launch_progress.cancel_submission.mark(original, delivered, now);
    Some(delivered)
}

/// Original copy safety is checked by the detail caller; the exact live
/// turn is checked again here before writing the same gate as card B.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn send_detail_cancel(app: &mut SteamApp, original: client::LaunchScope, now: f64) {
    if app.demo || !app.state.accepts_pending_launch_cancel(&original)
        || !app.launch_progress.cancel_turn_available(&original)
    {
        return;
    }
    let delivered = app.client.try_cancel_launch_scope(original);
    app.launch_progress.cancel_submission.mark(original, delivered, now);
    sync_cancel_presentation(app, now);
}

pub fn show(app: &mut SteamApp, ctx: &egui::Context) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    settle_copy_admission(app, ctx.input(|i| i.time), None);
    let now=ctx.input(|i| i.time);
    sync_cancel_presentation(app, now);
    if retire_stale_review_failure(&mut app.launch_popup, &app.state)
        || retire_stale_ordinary_failure(&mut app.launch_popup, &app.state)
    {
        ctx.request_repaint();
        return;
    }
    if let Some(p)=app.launch_popup.as_mut(){p.cancel_request.expire(now);}
    let Some(p) = &app.launch_popup else { return };
    // The same receipt-aware deadline applies even to this desktop card.
    if let Some(until)=progress_deadline(p,app.state.launching,app.state.playing) {
        if now>=until { app.launch_popup=None; return; }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(until-now));
    }
    let t = app.prefs.theme.clone();
    let (app_id, name, instance) = (p.app_id, p.name.clone(), p.instance);
    let cloud_offer = cloud_failure_offer(app);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let cancel_scope = p.native_cancel_scope(&app.launch_progress, &app.state);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let cancel_scope: Option<client::LaunchScope> = None;
    if let Some(p)=app.launch_popup.as_mut(){
        p.cancel_unavailable=matches!(p.stage,Stage::Launching)
            && p.cancel_request.can_request() && cancel_scope.is_none();
    }
    let builder = egui::ViewportBuilder::default()
        .with_title(t!("Launching {name}", name = name))
        .with_inner_size([440.0, if cloud_offer.is_some() { 218.0 } else { 170.0 }])
        .with_resizable(false)
        .with_decorations(false)
        .with_always_on_top();
    let mut close = false;
    let mut stop = false;
    let mut continue_local = false;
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
                                    let detail = app.launch_popup.as_ref().and_then(|p|
                                        p.cancel_request.feedback(p.cancel_unavailable)).map(str::to_owned)
                                        .or_else(|| app.launch_popup.as_ref().and_then(|p|
                                            popup_shader_detail(&app.state, &app.launch_progress, p, &app.local)))
                                        .or_else(|| preparation_detail(&app.state, app_id));
                                    ui.label(w::text(detail.as_deref().unwrap_or(t!("Preparing to launch…")), 13.5, t.text_dim));
                                });
                            }
                            Some(Stage::Running(_)) => {
                                ui.label(w::text(format!("{}  {}", icons::CHECK, t!("Running")), 13.5, t.play));
                            }
                            Some(Stage::Failed { message, preformatted }) => {
                                let trusted = app.launch_popup.as_ref().and_then(|p| current_scoped_failure_copy(p, &app.state));
                                let (headline, guide) = format_visible_launch_failure(trusted.unwrap_or(message), trusted.is_some() || *preformatted, trusted.is_some(),
                                    i18n::language() == i18n::Lang::SimplifiedChinese);
                                let label = format!("{}  {}", icons::WARNING, headline);
                                ui.add(egui::Label::new(w::text(label, 13.0, t.danger)).wrap());
                                if let Some(guide) = cloud_offer.as_ref().map(|_| cloud_failure_risk().to_owned()).or(guide) {
                                    ui.add(egui::Label::new(w::text(guide, 12.0, t.text_dim)).wrap());
                                }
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
                        if cloud_offer.is_some()
                            && ui.push_id(("failed-cloud-continue", instance), |ui|
                                w::button(ui, &t, Some(icons::PLAY), cloud_failure_action_label(), w::Kind::Danger, w::Size::Sm)).inner.clicked()
                        {
                            continue_local = true;
                        }
                        let launching = match app.launch_popup.as_ref().map(|p| &p.stage) {
                            Some(Stage::Launching) => true,
                            Some(Stage::Running(_)) => !client::STANDALONE_ARM,
                            _ => false,
                        };
                        if launching && cancel_scope.is_some()
                            && ui.push_id(("launch-window-cancel", instance,
                                cancel_scope.map(client::LaunchScope::turn_key)), |ui|
                                w::button(ui, &t, Some(icons::STOP), t!("Cancel"), w::Kind::Danger, w::Size::Sm))
                                .inner.clicked()
                        {
                            stop = true;
                        }
                    });
                });
            });
        let _ = Color32::TRANSPARENT;
    });
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
    if stop {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !close && let Some(original)=cancel_scope {
            let _=send_native_popup_cancel(app,instance,original,false,now);
        }
        // Non-native platforms cannot turn a pending-launch edge into StopGame.
        // Do not close automatically when the exact cancel was enqueued.
    }
    if close {
        app.launch_popup = None;
    } else if continue_local && let Some(ticket) = &cloud_offer {
        submit_cloud_failure_offer(app, instance, ticket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w11_scoped_popup_rejects_old_owner_epoch_turn_and_instance() {
        let scope = ScopedPopup { owner: 7, epoch: 2, app: 42, turn: 9, instance: 11 };
        assert!(scope.matches(7, 2, 42, 9, 11));
        for wrong in [(8,2,42,9,11), (7,3,42,9,11), (7,2,43,9,11), (7,2,42,10,11), (7,2,42,9,12)] {
            assert!(!scope.matches(wrong.0, wrong.1, wrong.2, wrong.3, wrong.4));
        }
    }

    #[test]
    fn w11_applied_scoped_started_does_not_discard_window_witness() {
        use client::{Event, LaunchMode, LaunchOutcome};
        let (mut progress, mut state, mut popup, spawn) = scoped_pending_window(LaunchMode::Aurora);
        assert_eq!(state.launching, Some(spawn.app_id));
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, spawn, LaunchOutcome::Started), Some(false));
        assert!(state.matches_applied_launch_outcome(&spawn, &LaunchOutcome::Started));
        assert_eq!(state.launching, None);
        assert_eq!(state.playing, None, "typed success alone is not a window witness");
        assert!(matches!(popup.as_ref().unwrap().stage, Stage::Launching));
        assert_eq!(progress.observe_window_start(&Event::GameStarted { app_id: spawn.app_id }, &state, popup.as_ref()),
            StartReceipt::VerifiedGameWindow);
    }

    #[test]
    fn w15_admitted_failure_sanitizes_the_exact_visible_card() {
        use client::{LaunchMode, LaunchOutcome};
        let (mut progress, mut state, mut popup, scope) = scoped_pending_window(LaunchMode::Aurora);
        let failure = LaunchOutcome::Failed("synthetic secret save path".into());
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, scope, failure), Some(false));
        assert!(matches!(&popup.as_ref().unwrap().stage,
            Stage::Failed { message, preformatted: true }
                if message.as_str() == t!("Launch failed. The game was not started.")));
    }

    #[test]
    fn w17_current_cloud_failure_retires_retry_authority() {
        use client::{Event, Link, LaunchOutcome, LaunchPhase, LaunchScope};
        let mut progress=LaunchProgress::default();
        let mut state=client::State::default();
        let mut popup=Some(LaunchPopup::new(42,"Fixture".into(),1.0));
        for event in [odin_login(), Event::Link(Link::Online), Event::LaunchEpoch { owner:7,epoch:2 }] {
            odin_step(&mut progress,&mut state,popup.as_ref(),event);
        }
        let begin=LaunchScope{owner:7,login_epoch:2,app_id:42,turn:3,phase:LaunchPhase::Prepare};
        assert_eq!(scoped_step(&mut progress,&mut state,&mut popup,begin,LaunchOutcome::Begun),None);
        let cloud=LaunchScope{phase:LaunchPhase::Cloud,..begin};
        assert_eq!(scoped_step(&mut progress,&mut state,&mut popup,cloud,LaunchOutcome::Advanced),None);
        assert!(!popup_allows_retry(popup.as_ref(),42));
        assert_eq!(scoped_step(&mut progress,&mut state,&mut popup,cloud,
            LaunchOutcome::CloudFailed("synthetic private detail".into())),Some(false));
        assert!(!popup.as_ref().unwrap().retry_allowed);
        assert!(!popup_allows_retry(popup.as_ref(),42));
        assert!(!popup_allows_retry(popup.as_ref(),43));
        assert!(matches!(&popup.as_ref().unwrap().stage,Stage::Failed {message,preformatted:true}
            if !message.contains("synthetic private detail")));
    }


    fn m52b_old_begun_case(terminal: client::LaunchOutcome) {
        use client::{Event, LaunchOutcome as O, LaunchPhase, LaunchScope};
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 2;
        let mut progress = LaunchProgress::default();
        let mut popup = Some(LaunchPopup::new(42, "Synthetic".into(), 1.0));
        let first = LaunchScope { owner: 7, login_epoch: 2, app_id: 42, turn: 3, phase: LaunchPhase::Prepare };
        let step = |progress: &mut LaunchProgress, state: &mut client::State, popup: &mut Option<LaunchPopup>, scope, outcome: O| {
            state.apply(&Event::LaunchScoped { scope, outcome: outcome.clone() });
            progress.observe_scoped(popup, state, &scope, &outcome, 2.0)
        };
        assert_eq!(step(&mut progress, &mut state, &mut popup, first, O::Begun), None);
        let original = popup.as_ref().unwrap().instance;
        assert!(progress.owns_scoped_popup(popup.as_ref()));
        assert_eq!(progress.cancel_submission.mark(first, true, 1.5), CancelRequest::Sent(1.5));
        // User closed the old presentation and then retried exactly the
        // same App. The new actor Begun has not arrived yet.
        popup = Some(LaunchPopup::new(42, "Synthetic".into(), 2.0));
        let new_instance = popup.as_ref().unwrap().instance;
        assert_ne!(original, new_instance);
        progress.record_progress_modal(popup.as_ref(), true);
        // State ignores duplicate Begun but its last applied value still
        // equals that event; do not equate equality with fresh admission.
        assert_eq!(step(&mut progress, &mut state, &mut popup, first, O::Begun), None);
        assert!(state.matches_applied_launch_outcome(&first, &O::Begun));
        assert_eq!(step(&mut progress, &mut state, &mut popup, first, terminal.clone()), None,
            "a late terminal of the previous worker must not close or rewrite the replacement");
        let p = popup.as_ref().expect("replacement still owned by user retry");
        assert_eq!(p.instance, new_instance);
        assert!(matches!(p.stage, Stage::Launching));
        assert_eq!(p.cancel_request, CancelRequest::Idle);
        assert!(p.scoped_failure_message.is_none());
        assert_eq!(progress.progress_modal_owner, Some(new_instance));
        assert!(!progress.owns_scoped_popup(popup.as_ref()));

        // Genuine successor receipt binds the new card exactly once.
        let next = LaunchScope { turn: 4, ..first };
        assert_eq!(step(&mut progress, &mut state, &mut popup, next, O::Begun), None);
        assert!(progress.owns_scoped_popup(popup.as_ref()));
        assert!(progress.cancel_turn_available(&next));
        assert_eq!(step(&mut progress, &mut state, &mut popup, first, terminal.clone()), None);
        // Sync or runtime fault stays the exact successor cause; no
        // automatic restart and no permission inferred from the old turn.
        let (scope, outcome, expected, retryable) = if terminal == O::Cancelled {
            (LaunchScope { phase: LaunchPhase::Cloud, ..next },
                O::CloudFailed("Steam Cloud did not finish. Review the choice before playing.".into()),
                t!("Steam Cloud did not finish. Check the connection and review both saves again."), false)
        } else {
            (LaunchScope { phase: LaunchPhase::Spawn, ..next },
                O::Failed("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.".into()),
                t!("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools."), true)
        };
        assert_eq!(step(&mut progress, &mut state, &mut popup, scope, O::Advanced), None);
        assert_eq!(step(&mut progress, &mut state, &mut popup, scope, outcome.clone()), Some(false));
        let card = popup.as_ref().unwrap();
        assert_eq!(card.instance, new_instance);
        assert!(matches!(&card.stage, Stage::Failed { message, preformatted: true } if message.contains(expected)));
        assert_eq!(card.retry_allowed, retryable);
        assert_eq!(state.launch_scope, Some(scope));
        assert_eq!(state.launch_outcome, Some(outcome.clone()));
        assert!(state.launching.is_none() && state.playing.is_none());
        assert_eq!(step(&mut progress, &mut state, &mut popup, scope, outcome), None);
        assert_eq!(popup.as_ref().unwrap().instance, new_instance);
    }

    #[test]
    fn m52b_duplicate_old_begun_and_cancelled_cannot_close_same_app_replacement() {
        m52b_old_begun_case(client::LaunchOutcome::Cancelled);
    }

    #[test]
    fn m52b_duplicate_old_begun_and_failed_cannot_rewrite_same_app_replacement() {
        m52b_old_begun_case(client::LaunchOutcome::Failed(
            "The prefix filesystem is full or its quota is exhausted. Free space on the game library and retry.".into(),
        ));
    }

    #[test]
    fn m52b_current_duplicate_begun_is_idempotent_but_new_turn_needs_its_own_popup() {
        use client::{Event, LaunchOutcome as O, LaunchPhase, LaunchScope};
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 2;
        let mut progress = LaunchProgress::default();
        let mut popup = Some(LaunchPopup::new(42, "Synthetic".into(), 1.0));
        let first = LaunchScope { owner: 7, login_epoch: 2, app_id: 42, turn: 3, phase: LaunchPhase::Prepare };
        let step = |progress: &mut LaunchProgress, state: &mut client::State, popup: &mut Option<LaunchPopup>, scope, outcome: O| {
            state.apply(&Event::LaunchScoped { scope, outcome: outcome.clone() });
            progress.observe_scoped(popup, state, &scope, &outcome, 2.0)
        };
        for _ in 0..2 {
            assert_eq!(step(&mut progress, &mut state, &mut popup, first, O::Begun), None);
            assert!(progress.owns_scoped_popup(popup.as_ref()));
        }
        progress.record_progress_modal(popup.as_ref(), true);
        popup.as_mut().unwrap().cancel_request = CancelRequest::Sent(1.5);
        assert_eq!(step(&mut progress, &mut state, &mut popup, first, O::Cancelled), Some(true));
        assert!(popup.is_none());
        assert!(progress.progress_modal_owner.is_none());
        assert_eq!(step(&mut progress, &mut state, &mut popup, first, O::Cancelled), None);
        popup = Some(LaunchPopup::new(42, "New".into(), 2.0));
        let second = LaunchScope { turn: 4, ..first };
        assert_eq!(step(&mut progress, &mut state, &mut popup, second, O::Begun), None);
        let previous = progress.scoped_popup.unwrap();
        let third = LaunchScope { turn: 5, ..first };
        assert_eq!(step(&mut progress, &mut state, &mut popup, third, O::Begun), None);
        assert!(progress.scoped_popup.is_some_and(|p| p.matches(previous.owner,previous.epoch,previous.app,previous.turn,previous.instance)));
        assert_eq!(step(&mut progress, &mut state, &mut popup, third, O::Cancelled), None);
        assert!(matches!(popup.as_ref().unwrap().stage, Stage::Launching));
    }

    #[test]
    fn w52_scoped_cloud_offline_failure_never_borrows_a_new_same_app_attempt() {
        use client::{Event, Link, LaunchOutcome, LaunchPhase, LaunchScope};
        for (phase,outcome) in [
            (LaunchPhase::Cloud,LaunchOutcome::CloudFailed("fixture cloud error".into())),
            (LaunchPhase::Prepare,LaunchOutcome::Failed("Offline".into())),
        ] {
            let mut progress=LaunchProgress::default();
            let mut state=client::State::default();
            let mut popup=Some(LaunchPopup::new(42,"Fixture".into(),1.0));
            for event in [odin_login(),Event::Link(Link::Online),Event::LaunchEpoch{owner:7,epoch:2}] {
                odin_step(&mut progress,&mut state,popup.as_ref(),event);
            }
            let begin=LaunchScope{owner:7,login_epoch:2,app_id:42,turn:3,phase:LaunchPhase::Prepare};
            scoped_step(&mut progress,&mut state,&mut popup,begin,LaunchOutcome::Begun);
            let failed=LaunchScope{phase,..begin};
            if failed!=begin {
                scoped_step(&mut progress,&mut state,&mut popup,failed,LaunchOutcome::Advanced);
            }
            assert_eq!(scoped_step(&mut progress,&mut state,&mut popup,failed,outcome.clone()),Some(false));
            let card=popup.as_ref().unwrap();
            let origin=card.review_failure.unwrap();
            assert!(origin.current(card,&state));
            assert!(!retire_stale_review_failure(&mut popup,&state));
            // New actor turn has the same AppId, same owner and login but
            // must not inherit the previous failure/Close/Details affordance.
            let next=LaunchScope{turn:4,..begin};
            state.apply(&Event::LaunchScoped{scope:next,outcome:LaunchOutcome::Begun});
            assert_eq!(state.launch_scope,Some(next));
            assert!(!origin.current(popup.as_ref().unwrap(),&state));
            assert!(retire_stale_review_failure(&mut popup,&state));
            assert!(popup.is_none());
            assert_eq!(state.launch_scope,Some(next));
            let mut replacement=Some(LaunchPopup::new(42,"Fixture".into(),2.0));
            assert!(!retire_stale_review_failure(&mut replacement,&state));
        }
    }

    #[test]
    fn w52_m24f_scoped_desktop_failure_retires_on_same_app_new_session() {
        use client::{LaunchOutcome,LaunchPhase,LaunchScope};
        let scope=LaunchScope {owner:7,login_epoch:2,app_id:42,turn:3,phase:LaunchPhase::Prepare};
        for change in 0..4 {
            let mut state=client::State::default();
            state.phase=client::state::Phase::LoggedIn;
            state.steam_id=scope.owner; state.launch_epoch=scope.login_epoch;
            state.launch_scope=Some(scope);
            state.launch_outcome=Some(LaunchOutcome::Failed("fixture failure".into()));
            let mut popup=LaunchPopup::new(42,"Fixture".into(),1.0);
            popup.stage=Stage::Failed {message:"Safe current failure".into(),preformatted:true};
            popup.scoped_failure_message=Some((scope,"Safe current failure".into()));
            let instance=popup.instance;
            let mut slot=Some(popup);
            assert!(failure_action_owner(slot.as_ref().unwrap(),&state,42,instance,None));
            assert!(!retire_stale_ordinary_failure(&mut slot,&state));
            match change {
                0=>state.launch_epoch+=1,
                1=>state.steam_id+=1,
                2=>state.launch_scope=Some(LaunchScope {turn:4,..scope}),
                _=>state.launch_outcome=Some(LaunchOutcome::Begun),
            }
            assert!(!failure_action_owner(slot.as_ref().unwrap(),&state,42,instance,None));
            assert!(retire_stale_ordinary_failure(&mut slot,&state));
            assert!(slot.is_none());
        }
    }

    #[test]
    fn w52_ordinary_native_failure_never_borrows_a_new_turn_or_playing_revision() {
        use client::{LaunchOutcome, LaunchPhase, LaunchScope};
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 2;
        let scope = LaunchScope {
            owner: 7, login_epoch: 2, app_id: 42, turn: 3, phase: LaunchPhase::Spawn,
        };
        state.launch_scope = Some(scope);
        state.playing_revision = 1;
        state.launch_outcome = Some(LaunchOutcome::Failed(NATIVE_GAME_FILE.into()));
        for variant in 0..3 {
            let mut popup = LaunchPopup::new(42, "Synthetic game".into(), 1.0);
            popup.stage = Stage::Failed { message: "Safe fixture".into(), preformatted: true };
            popup.native_failure = Some(NativeFailureOrigin {
                scope, instance: popup.instance, playing_revision: 1, missing_executable: true,
            });
            let instance = popup.instance;
            let mut slot = Some(popup);
            assert!(failure_action_owner(slot.as_ref().unwrap(), &state, 42, instance, None));
            assert!(!retire_stale_ordinary_failure(&mut slot, &state));
            match variant {
                0 => state.launch_scope = Some(LaunchScope { turn: 4, ..scope }),
                1 => state.playing_revision = 2,
                _ => state.launch_epoch = 3,
            }
            assert!(!failure_action_owner(slot.as_ref().unwrap(), &state, 42, instance, None));
            assert!(retire_stale_ordinary_failure(&mut slot, &state));
            assert!(slot.is_none());
            state.launch_scope = Some(scope);
            state.playing_revision = 1;
            state.launch_epoch = 2;
        }
    }

    #[test]
    fn scoped_steam_remembered_sign_in_feedback_does_not_create_a_recovery_action() {
        use client::{LaunchOutcome, LaunchPhase, LaunchScope};
        use crate::offline_ui::OfflinePlayRecovery;
        const REASON: &str = "This game runs through the official Steam client. Steam can only start offline for an account it remembers: sign in to Steam once with \"Remember me\" while online.";
        let expected = OfflinePlayRecovery::RememberedSteamSignInRequired.advice();
        let spawn = LaunchScope { owner: 1, login_epoch: 2, app_id: 42, turn: 3, phase: LaunchPhase::Spawn };
        let prepare = LaunchScope { phase: LaunchPhase::Prepare, ..spawn };
        let exact = LaunchOutcome::Failed(REASON.into());
        let extra = LaunchOutcome::Failed(format!("{REASON}\nprivate_fixture"));
        for native in [false, true] {
            assert_eq!(scoped_popup_failure_copy(&spawn, &exact, native, false).as_deref(), Some(expected));
            assert_ne!(scoped_popup_failure_copy(&prepare, &exact, native, false).as_deref(), Some(expected));
            let generic = scoped_popup_failure_copy(&spawn, &extra, native, false).unwrap();
            assert_ne!(generic, expected);
            assert!(!generic.contains("private_fixture"));
        }
        assert!(ReviewFailureKind::from_outcome(&exact).is_none());
        assert!(ordinary_failure_destination(Some(&exact)).is_none());
    }

    #[test]
    fn w52_ordinary_failure_back_is_not_the_details_button_and_only_exact_reasons_offer_it() {
        use client::LaunchOutcome;
        for reason in [
            NATIVE_GAME_FILE,
            "The prefix filesystem is full or its quota is exhausted. Free space on the game library and retry.",
            "The selected game copy or compatibility tool is unavailable. Reconnect its library or check Compatibility.",
            "Offline",
            "Game launch could not be verified.",
        ] {
            let exact = LaunchOutcome::Failed(reason.into());
            assert_eq!(ordinary_failure_destination(Some(&exact)), Some(FailureDestination::GameDetails));
            let private_synthetic = LaunchOutcome::Failed(format!("{reason} synthetic private diagnostic"));
            assert_eq!(ordinary_failure_destination(Some(&private_synthetic)), None);
            assert_eq!(ordinary_failure_destination(Some(&LaunchOutcome::CloudFailed(reason.into()))), None);
        }
        let stale_tool = LaunchOutcome::Failed("The saved compatibility preference is invalid or stale. Open Compatibility and choose a valid tool.".into());
        assert_eq!(ordinary_failure_destination(Some(&stale_tool)), Some(FailureDestination::Compatibility));
        assert_eq!(ordinary_failure_destination(None), None);
        for target in [FailureDestination::GameDetails, FailureDestination::Compatibility] {
            assert_eq!(failure_close_destination(Some(target), true, true, false), None);
            assert_eq!(failure_close_destination(Some(target), false, true, false), Some(target));
        }
        assert_eq!(failure_close_destination(None, false, true, false), None);
        let details = Some(FailureDestination::GameDetails);
        assert_eq!(failure_close_destination(details, true, false, false), details); // unchanged cloud/other surface
        let mut keys = FailureKeys { accept: true, direction: -1, back: true, ..Default::default() };
        keys.suppress_confirmation_while_reading();
        assert!(keys.reading_gesture && keys.back && !keys.accept && keys.direction == 0);
    }

    #[test]
    fn w52_m24c_exact_compatibility_recovery_keeps_copy_and_manual_same_game_destination() {
        use client::{LaunchOutcome as O, LaunchScope, LaunchPhase};
        use crate::builtin::library::launch_hint::{CompatibilityRecovery, compatibility_recovery};
        let scope = LaunchScope { owner: 7, login_epoch: 2, app_id: 42, turn: 9, phase: LaunchPhase::Prepare };
        for (reason, target, shared, copy) in [
            ("No compatible Proton installation was found. Check the library drive and installed tools.",
                FailureDestination::Compatibility, CompatibilityRecovery::Tools,
                t!("No compatible Proton installation was found. Check the library drive and installed tools.")),
            ("no launch option for this system",
                FailureDestination::GameDetails, CompatibilityRecovery::GameDetails, t!("No launch option for this OS")),
            ("The selected removable library is unavailable. Reconnect the same SD card or drive, then return to the game and retry.",
                FailureDestination::GameDetails, CompatibilityRecovery::GameDetails,
                t!("The selected removable library is unavailable. Reconnect the same SD card or drive, then return to the game and retry.")),
            ("The game folder or library manifest is unavailable.",
                FailureDestination::GameDetails, CompatibilityRecovery::GameDetails,
                t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying.")),
            ("The selected Proton or compatibility tool is unavailable.",
                FailureDestination::Compatibility, CompatibilityRecovery::Tools,
                t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.")),
        ] {
            let outcome = O::Failed(reason.into());
            assert_eq!(compatibility_recovery(reason, false), Some((shared, copy)));
            assert_eq!(scoped_failure_copy_for_target(&outcome, true, false), Some(copy));
            assert_eq!(scoped_popup_failure_copy(&scope, &outcome, true, false).as_deref(), Some(copy));
            assert_eq!(ordinary_failure_destination(Some(&outcome)), Some(target));
            let cloud = O::CloudFailed(reason.into());
            assert!(ordinary_failure_destination(Some(&cloud)).is_none());
            let appended = O::Failed(format!("{reason} /private/fixture token=fixture-secret"));
            assert!(ordinary_failure_destination(Some(&appended)).is_none());

            // This is exactly the existing owner guard used immediately
            // before Close dispatch; no navigation or client command runs.
            let mut state = client::State::default();
            state.steam_id = scope.owner;
            state.launch_epoch = scope.login_epoch;
            state.phase = client::state::Phase::LoggedIn;
            state.launch_scope = Some(scope);
            state.launch_outcome = Some(outcome);
            state.playing_revision = 5;
            let mut popup = LaunchPopup::new(scope.app_id, "Fixture".into(), 0.0);
            popup.stage = Stage::Failed { message: copy.into(), preformatted: true };
            popup.native_failure = Some(NativeFailureOrigin {
                scope, instance: popup.instance, playing_revision: state.playing_revision, missing_executable: false,
            });
            assert!(failure_action_owner(&popup, &state, 42, popup.instance, None));
            assert!(!failure_action_owner(&popup, &state, 99, popup.instance, None));
            assert!(!failure_action_owner(&popup, &state, 42, popup.instance + 1, None));
            let mut focus = FailureFocus::default();
            assert_eq!(focus.step(1, true, 0, true, false), None, "opener A cannot navigate");
            assert_eq!(focus.step(2, true, 0, true, false), Some(FailureAction::Close));
            assert_eq!(failure_close_destination(Some(target), false, true, false), Some(target));
            assert_eq!(focus.step(3, true, 0, true, true), Some(FailureAction::Close));
            assert_eq!(failure_close_destination(Some(target), true, true, false), None);
            state.launch_scope = Some(LaunchScope { turn: scope.turn + 1, ..scope });
            assert!(!failure_action_owner(&popup, &state, 42, popup.instance, None));
            state.launch_scope = Some(LaunchScope { app_id: 99, ..scope });
            assert!(!failure_action_owner(&popup, &state, 42, popup.instance, None));
            state.launch_scope = Some(scope);
            state.playing_revision += 1;
            assert!(!failure_action_owner(&popup, &state, 42, popup.instance, None));
        }

        let missing = t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.");
        for reason in [
            client::format_missing_compat_tool("fixture-secret"),
            "The selected Proton version 'fixture-secret' is unavailable. Reconnect its library drive or select another version in Compatibility.".into(),
        ] {
            let outcome = O::Failed(reason.clone());
            assert!(compatibility_recovery(&reason, false).is_none());
            assert_eq!(compatibility_recovery(&reason, true), Some((CompatibilityRecovery::Tools, missing)));
            assert_eq!(scoped_failure_copy_for_target(&outcome, true, false), Some(t!("Launch failed. The game was not started.")));
            let copy = scoped_popup_failure_copy(&scope, &outcome, true, false).unwrap();
            assert_eq!(copy, missing);
            assert!(!copy.contains("fixture-secret"));
            assert_eq!(ordinary_failure_destination(Some(&outcome)), Some(FailureDestination::Compatibility));
        }
        for malformed in [
            "The selected Proton version '/private/tool' is unavailable. Reconnect its library drive or select another version in Compatibility.",
            "The selected Proton version 'fixture' is unavailable. Reconnect its library drive or select another version in Compatibility. token=fixture-secret",
        ] {
            let outcome = O::Failed(malformed.into());
            assert!(compatibility_recovery(malformed, true).is_none());
            assert!(ordinary_failure_destination(Some(&outcome)).is_none());
            assert_eq!(scoped_popup_failure_copy(&scope, &outcome, true, false).as_deref(),
                Some(t!("Launch failed. The game was not started.")));
        }
    }

    #[test]
    fn w52_cloud_failure_review_expires_after_a_real_playing_change_with_same_receipt() {
        use client::{Event, LaunchOutcome, LaunchPhase, LaunchScope};
        for started in [42, 99] {
            let mut progress = LaunchProgress::default();
            let mut state = client::State::default();
            let mut popup = Some(LaunchPopup::new(42, "Fixture".into(), 1.0));
            for event in [odin_login(), Event::LaunchEpoch { owner: 7, epoch: 2 }] {
                odin_step(&mut progress, &mut state, popup.as_ref(), event);
            }
            let scope = LaunchScope {
                owner: 7, login_epoch: 2, app_id: 42, turn: 3, phase: LaunchPhase::Cloud,
            };
            let outcome = LaunchOutcome::CloudFailed("fixture cloud error".into());
            assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, scope, LaunchOutcome::Begun), None);
            assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, scope, outcome.clone()), Some(false));
            let shown = popup.as_ref().unwrap();
            let (instance, origin) = (shown.instance, shown.review_failure);
            assert!(failure_action_owner(shown, &state, 42, instance, origin));
            assert!(!popup_allows_retry(popup.as_ref(), 42));

            // A real state reducer receipt can advance playing without
            // replacing the CloudFailed terminal or its turn.
            state.apply(&Event::GameStarted { app_id: started });
            assert_eq!(state.launch_scope, Some(scope));
            assert_eq!(state.launch_outcome, Some(outcome));
            assert!(!failure_action_owner(popup.as_ref().unwrap(), &state, 42, instance, origin));
            state.apply(&Event::GameStopped { app_id: started });
            assert!(state.playing.is_none());
            assert!(!failure_action_owner(popup.as_ref().unwrap(), &state, 42, instance, origin));
            assert!(retire_stale_review_failure(&mut popup, &state));
            assert!(popup.is_none());

            // A replacement instance cannot inherit Close/Details or A
            // from the old card, even when it refers to the same AppID.
            let replacement = LaunchPopup::new(42, "Fixture".into(), 2.0);
            assert!(!failure_action_owner(&replacement, &state, 42, instance, origin));
        }
    }

    #[test]
    fn w52_offline_review_failure_current_does_not_require_network_or_grant_retry() {
        let mut state=client::State::default();
        state.steam_id=7;
        state.phase=client::state::Phase::LoggedIn;
        state.launch_epoch=2;
        let scope=client::LaunchScope{owner:7,login_epoch:2,app_id:42,turn:3,phase:client::LaunchPhase::Cloud};
        let outcome=client::LaunchOutcome::CloudFailed("fixture".into());
        state.launch_scope=Some(scope);
        state.launch_outcome=Some(outcome.clone());
        state.link=client::Link::Offline;
        let mut p=LaunchPopup::new(42,"Fixture".into(),1.0);
        p.stage=Stage::Failed{message:"fixture read-only reason".into(),preformatted:true};
        p.retry_allowed=false;
        p.review_failure=ReviewFailureOrigin::from_outcome(scope,p.instance,&outcome,&state);
        let mut popup=Some(p);
        assert!(popup.as_ref().unwrap().review_failure.unwrap().current(popup.as_ref().unwrap(),&state));
        assert!(!retire_stale_review_failure(&mut popup,&state));
        assert!(!popup_allows_retry(popup.as_ref(),42));
        state.launch_epoch=9;
        assert!(retire_stale_review_failure(&mut popup,&state));
    }

    #[test]
    fn w11_preparation_details_use_only_the_active_apps_actual_step() {
        let mut state = client::State::default();
        state.install_script.insert(42, "fixture".to_owned());
        state.shader_compiling.insert(43, (4, 12));
        state.cloud_syncing.insert(44);
        assert!(preparation_detail(&state, 42).unwrap().contains("fixture"));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        assert!(preparation_detail(&state, 43).unwrap().contains("12"));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert_eq!(preparation_detail(&state, 43), None); // legacy input cannot feed a native card
        assert!(preparation_detail(&state, 44).is_some());
        assert_eq!(preparation_detail(&state, 45), None);
    }

    #[test]
    fn w47_scoped_cloud_progress_never_borrows_an_old_same_app_flag_or_turn() {
        use client::{Event, LaunchOutcome as O, LaunchPhase as P, LaunchScope as S};
        let mut state = client::State::default();
        state.steam_id = 7;
        state.launch_epoch = 3;
        state.account = "fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        let popup = LaunchPopup::new(42, "Synthetic".into(), 1.0);
        let mut progress = LaunchProgress::default();
        let prepare = S { owner: 7, login_epoch: 3, app_id: 42, turn: 1, phase: P::Prepare };
        let cloud = S { phase: P::Cloud, ..prepare };
        let binding = ScopedPopup { owner: 7, epoch: 3, app: 42, turn: 1, instance: popup.instance };
        progress.scoped_popup = Some(binding);
        state.apply(&Event::LaunchScoped { scope: prepare, outcome: O::Begun });
        state.cloud_syncing.insert(42); // same-AppID alone isn't a launch witness
        assert!(scoped_launch_preparation_detail(&state, &progress, &popup, &[]).is_none());
        state.apply(&Event::LaunchScoped { scope: cloud, outcome: O::Advanced });
        assert_eq!(scoped_launch_preparation_detail(&state, &progress, &popup, &[]).as_deref(),
            Some(t!("Syncing Steam Cloud…")));
        let replacement = LaunchPopup::new(42, "Replacement".into(), 2.0);
        assert!(scoped_launch_preparation_detail(&state, &progress, &replacement, &[]).is_none());
        state.cloud_syncing.clear();
        assert!(scoped_launch_preparation_detail(&state, &progress, &popup, &[]).is_none());
        state.cloud_syncing.insert(42);
        let newer = S { turn: 2, ..prepare };
        state.apply(&Event::LaunchScoped { scope: newer, outcome: O::Begun });
        state.apply(&Event::LaunchScoped { scope: S { phase: P::Cloud, ..newer }, outcome: O::Advanced });
        assert!(scoped_launch_preparation_detail(&state, &progress, &popup, &[]).is_none());
        progress.scoped_popup = Some(ScopedPopup { turn: 2, instance: replacement.instance, ..binding });
        assert_eq!(scoped_launch_preparation_detail(&state, &progress, &replacement, &[]).as_deref(),
            Some(t!("Syncing Steam Cloud…")));
        state.apply(&Event::LaunchScoped { scope: S { phase: P::Cloud, ..newer }, outcome: O::HeldCloudReview });
        assert!(scoped_launch_preparation_detail(&state, &progress, &replacement, &[]).is_none());
        progress.scoped_popup = Some(ScopedPopup { owner: 8, ..binding });
        assert!(scoped_launch_preparation_detail(&state, &progress, &popup, &[]).is_none());
    }

    #[test]
    fn w47_install_preparation_is_only_live_worker_not_completion_or_failure() {
        use client::LaunchPhase::*;
        use client::LaunchPreparationStage::*;
        assert_eq!(preparation_worker_caption(Prepare, InstallPreparing),
            Some(t!("Running install script…")));
        assert!(preparation_worker_caption(Cloud, InstallPreparing).is_none());
        for phase in [Prepare, Cloud, Spawn] {
            assert_eq!(preparation_worker_caption(phase, RuntimePreparing),
                Some(t!("Preparing Proton runtime…")));
            for stage in [RuntimePreparationEnded, InstallFailed, InstallCompleted,
                InstallPartial { completed: 1 }, InstallExecutedUnconfirmed { completed: 1 },
                ShaderCompiled] {
                assert!(preparation_worker_caption(phase, stage).is_none());
            }
        }
    }

    #[test]
    fn w47_progress_feedback_reserves_short_stage_without_covering_footer() {
        for scale in [1.0, 1.42, 1.5] {
            let stage = egui::Rect::from_min_size(pos2(12.0, 18.0), vec2(320.0, 150.0));
            let size = vec2(260.0, 64.0);
            let (spinner_stage, text_pos) = steam_progress_feedback_layout(stage, size, scale);
            let text = egui::Rect::from_min_size(text_pos, size);
            assert!(stage.contains_rect(text));
            if let Some(spinner) = steam_launch_spinner_box(spinner_stage, scale) {
                assert!(stage.contains_rect(spinner) && spinner.bottom() <= text.top());
            }
            let wide = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let (spinner_stage, _) = steam_progress_feedback_layout(wide, vec2(220.0, 20.0), scale);
            assert_eq!(spinner_stage, wide, "normal centered spinner stays in its original box");
        }
    }

    #[test]
    fn w41_cancel_submission_is_shared_by_detail_and_card_b_for_one_exact_turn() {
        use client::{LaunchScope, LaunchPhase};
        let scope = LaunchScope { owner: 7, login_epoch: 3, app_id: 42, turn: 11, phase: LaunchPhase::Prepare };
        let same = LaunchScope { phase: LaunchPhase::Cloud, ..scope };
        let next = LaunchScope { turn: 12, ..scope };
        let mut gate = CancelSubmission::default();
        assert!(gate.available(&scope));
        assert_eq!(gate.mark(scope, true, 2.0), CancelRequest::Sent(2.0));
        assert!(!gate.available(&same));
        assert_eq!(gate.mark(same, false, 3.0), CancelRequest::Sent(2.0));
        assert_eq!(gate.request(&same, 32.0), Some(CancelRequest::TimedOut));
        assert!(!gate.available(&same)); // no confirmation is not a new request
        for other in [LaunchScope { owner: 8, ..scope }, LaunchScope { app_id: 43, ..scope },
            LaunchScope { login_epoch: 4, ..scope }, next] {
            assert!(gate.available(&other));
            assert_eq!(gate.request(&other, 32.0), None);
        }
        assert_eq!(gate.mark(next, false, 33.0), CancelRequest::Rejected);
        assert!(!gate.available(&next));
        assert_eq!(gate.request(&next, 90.0), Some(CancelRequest::Rejected));
    }

    #[test]
    fn w41_old_cancel_card_retires_for_other_observed_running_game_only() {
        let mut p = LaunchPopup::new(42, "Synthetic".into(), 2.0);
        for request in [CancelRequest::Idle, CancelRequest::Sent(3.0), CancelRequest::Rejected, CancelRequest::TimedOut] {
            p.cancel_request = request;
            assert_eq!(progress_deadline(&p, None, Some(99)), Some(0.0));
            assert_eq!(progress_deadline(&p, Some(42), Some(99)), None);
            assert_eq!(progress_deadline(&p, None, None),
                if request == CancelRequest::Idle { Some(47.0) } else { None });
        }
    }

    #[test]
    fn m29h_bp_shader_skip_does_not_cancel_launch() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            let step = |abort, dir, accept, back, offer| handle_steam_launch_input_with_skip(
                &ctx, abort, true, Some((dir, accept, back)), offer,
            );
            let abort = SteamLaunchAbort::Enabled;
            let skip = step(abort, 0, true, false, true);
            assert_eq!(skip, Some(ProgressAction::SkipShaders));
            assert_eq!(step(abort, 0, true, false, false), None);
            assert_eq!(step(abort, 1, true, false, true), None);
            assert_eq!(step(SteamLaunchAbort::Delayed, 0, true, false, true), skip);
            assert_eq!(step(SteamLaunchAbort::Delayed, 0, true, true, true), None);
            let cancel = step(abort, 0, true, true, true);
            assert_eq!(cancel, Some(ProgressAction::Cancel));
            assert_eq!(merge_progress_actions(skip, cancel), cancel);
            assert_eq!(merge_progress_actions(cancel, skip), cancel);
            assert_eq!(merge_progress_actions(None, skip), skip);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn m29h_old_shader_skip_cannot_cross_worker() {
        let popup = LaunchPopup::new(42, "Synthetic".into(), 0.0);
        let owner = Some(ProgressOwner { account: 7, login_epoch: 11, app: popup.app_id,
            instance: popup.instance, turn: Some(8), steam_phase: Some(client::LaunchPhase::Prepare),
            shader_kind: None, preparation: Preparation::Local,
            abort: Some(SteamLaunchAbort::Enabled), cancel_available: true, viewport: [0; 5],
            layout_scale: 1.0_f32.to_bits() });
        let mut input = ProgressInputFor::<u64>::default();
        assert!(input.observe_shader_skip(Some(100)));
        assert!(!input.sync(owner, 10, false, false, false).fresh);
        assert!(input.sync(owner, 11, true, false, true).fresh);
        // The stage, visible counts and popup are unchanged; only the exact
        // worker capability has changed. Neither the press nor the old
        // published ticket can spend the new worker's skip.
        assert_eq!(input.submit_skip(Some(101), |_| panic!("not offered twice")), None);
        assert!(input.observe_shader_skip(Some(101)));
        assert_eq!(input.sync(owner, 12, false, true, false), ProgressEdges::default());
        assert_eq!(input.submit_skip(Some(100), |_| panic!("stale ticket")), None);
        assert!(input.sync(owner, 13, false, false, false).fresh);
        assert_eq!(input.submit_skip(Some(101), |_| false), None);
        assert!(input.observe_shader_skip(Some(101))); // mailbox refusal did not spend the offer
        assert_eq!(input.submit_skip(Some(101), |ticket| *ticket == 101), Some(101));
        assert_eq!(input.submit_skip(Some(101), |_| panic!("not offered twice")), None);
        input.revoke();
        assert!(!input.observe_shader_skip(Some(101)));
        assert!(!input.observe_shader_skip(None));
        assert_eq!(input.submit_skip(Some(101), |_| panic!("not offered twice")), None);
    }

    #[test]
    fn w39_shader_detail_uses_only_real_counts_and_terminal_stages() {
        use client::LaunchPreparationStage::*;
        assert_eq!(shader_stage_progress(ShaderCompiling { done: 0, total: 0 }), None);
        assert_eq!(shader_stage_progress(ShaderCompiling { done: 2, total: 6 }), Some(2.0 / 6.0));
        assert_eq!(shader_stage_progress(ShaderCompiling { done: 4, total: 4 }), Some(1.0));
        assert_eq!(shader_stage_progress(ShaderCompiling { done: 4, total: 3 }), None);
        assert_eq!(shader_stage_progress(ShaderCompiled), None);
        let waiting = shader_stage_detail(ShaderCompiling { done: 0, total: 0 });
        assert_eq!(waiting.as_deref(), Some(t!("Processing Vulkan shaders…")));
        for (done, total) in [(1, 0), (4, 3), (4, 4)] {
            assert_eq!(shader_stage_detail(ShaderCompiling { done, total }), waiting);
        }
        let running = shader_stage_detail(ShaderCompiling { done: 2, total: 6 }).unwrap();
        assert!(running.contains('2') && running.contains('6'));
        assert_eq!(shader_stage_detail(ShaderCompiled).as_deref(), Some(t!("Vulkan shaders processed.")));
        assert_ne!(shader_stage_detail(ShaderSkipped), shader_stage_detail(ShaderSkipRequested));
        assert_ne!(shader_stage_detail(ShaderDegraded), shader_stage_detail(ShaderNotStarted));
        for stage in [ShaderStorageFull, ShaderInputsChanged] {
            assert!(shader_stage_detail(stage).is_some());
            assert_ne!(shader_stage_detail(stage), shader_stage_detail(ShaderDegraded));
            assert_eq!(shader_stage_progress(stage), None);
        }
        assert_ne!(shader_stage_detail(ShaderStorageFull), shader_stage_detail(ShaderInputsChanged));
        assert_ne!(shader_stage_detail(ShaderReapFailed), shader_stage_detail(ShaderReaped));
        assert_eq!(shader_stage_detail(InstallPreparing), None);
    }


    #[test]
    fn w53_steam_launch_progress_requires_scoped_counts_and_fits_at_150_percent() {
        use client::LaunchPreparationStage::ShaderCompiling;
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut fonts = egui::FontDefinitions::default();
            let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
            for font in [w::font_medium(14.0), w::font_bold(17.0)] {
                fonts.families.insert(font.family, fallback.clone());
            }
            ctx.set_fonts(fonts);
            let screen = egui::Rect::from_min_size(pos2(12.0, 16.0), vec2(480.0, 270.0));
            ctx.data_mut(|d| {
                use crate::bigpicture::steam_skin_switch::ActiveSkin;
                d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            });
            let theme = ui::Theme::default();
            let mut popup = LaunchPopup::new(42, "Synthetic".into(), 1.0);
            let presentation = ProgressPresentation {
                scale,
                reduced_motion: true,
                focused_action: None,
                glyph_family: GlyphFamily::Keyboard,
                swap_face_ink: false,
            };
            for (stage, replacement, cancelled, want_bar) in [
                (Some(ShaderCompiling { done: 0, total: 0 }), false, false, false),
                (Some(ShaderCompiling { done: 2, total: 6 }), false, false, true),
                (Some(ShaderCompiling { done: 2, total: 6 }), false, true, false),
                (None, true, false, false),
            ] {
                if replacement {
                    popup = LaunchPopup::new(43, "Other synthetic game".into(), 2.0);
                    assert!(popup.shader_detail.is_none() && popup.preparation_detail.is_none());
                    assert!(popup.shader_progress.is_none());
                } else {
                    popup.set_shader_feedback(stage);
                }
                popup.cancel_request = if cancelled { CancelRequest::Rejected } else { CancelRequest::Idle };
                for frame in 0..2 {
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |_| {
                        assert_eq!(progress_card_scaled(&ctx, &theme, &popup, Preparation::Local,
                            presentation), None);
                    });
                    textures.finish(&mut out);
                    let (rects, _, _, _) = collect_shapes_and_texts(&out.shapes);
                    let tracks: Vec<_> = rects.iter().filter(|r| r.fill == zoo::PROGRESS_BAR_TRACK_BG).collect();
                    let fills: Vec<_> = rects.iter().filter(|r| r.fill == zoo::PROGRESS_BAR_FILL_BG).collect();
                    if frame == 1 {
                        let expected = if want_bar { 1 } else { 0 };
                        assert_eq!(tracks.len(), expected);
                        assert_eq!(fills.len(), expected);
                    }
                    if let ([track], [fill]) = (tracks.as_slice(), fills.as_slice()) {
                        let css_s = chrome::steam_launcher_css_scale(screen, scale, ctx.pixels_per_point());
                        let footer_h = chrome::standard_launcher_footer_height(screen, css_s);
                        assert!(screen.contains_rect(track.rect) && track.rect.bottom() < screen.bottom() - footer_h);
                        assert!(track.rect.contains_rect(fill.rect));
                        assert!((fill.rect.width() / track.rect.width() - 1.0 / 3.0).abs() < 0.02);
                    }
                }
            }
            popup.preparation_detail = Some("Fixture".into());
            popup.set_shader_feedback(Some(ShaderCompiling { done: 2, total: 6 }));
            popup.clear_preparation_feedback();
            assert!(popup.shader_detail.is_none() && popup.preparation_detail.is_none()
                && popup.shader_progress.is_none());
        }
    }

    #[test]
    fn w11_cancel_admission_and_timeout_do_not_close_or_confirm() {
        let mut rejected = CancelRequest::submitted(false, 1.0);
        assert_eq!(rejected, CancelRequest::Rejected);
        assert!(!rejected.can_request());
        rejected.expire(90.0);
        assert_eq!(rejected, CancelRequest::Rejected);
        let mut sent = CancelRequest::submitted(true, 10.0);
        sent.expire(39.9);
        assert_eq!(sent, CancelRequest::Sent(10.0));
        sent.expire(40.0);
        assert_eq!(sent, CancelRequest::TimedOut);
        assert!(!sent.can_request());
        assert_eq!(SteamLaunchAbort::Waiting.back_action(), None);
        assert_eq!(SteamLaunchAbort::Unavailable.back_action(), Some(ProgressAction::Close));
        assert!(!should_dismiss_for_notice(true, "Game launch cancelled."));
        assert!(!should_dismiss_for_notice(true, "Launch request expired."));
    }

    #[test]
    fn w11_backend_exact_copy_does_not_recommend_wrong_tool_or_mutate_settings() {
        for (error, detail) in [
            ("The compatibility tool cannot be executed. Check the library mount and file permissions, or reinstall the selected tool.", "执行权限"),
            ("This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool.", "FEX/binfmt"),
            ("This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings.", "x86-64"),
            ("Invalid launch options. Remove control characters and check paired quotes, or clear the game's custom launch options and retry.", "引号"),
            ("Selected Wine version is unavailable or conflicts with the per-game ARM64 Proton. Refresh the Wine selection or clear it.", "Wine"),
            ("Conflicting frame-generation or launch wrappers were requested. Review Launch Options and plugin settings. Your settings were kept.", "插件"),
            ("Cannot inspect the Proton prefix. Check access to this game's compatdata directory.", "compatdata"),
        ] {
            let (copy, guidance) = format_launch_failure_copy(error, true);
            assert!(copy.contains(detail));
            assert_eq!(guidance, None);
        }
    }

    #[test]
    fn w20_cancel_arm_does_not_transfer_a_pad_edge_to_a_same_game_retry() {
        use client::{LaunchPhase as P, LaunchScope};
        let a = LaunchScope { owner: 7, login_epoch: 11, app_id: 42, turn: 8, phase: P::Prepare };
        let mut arm = CancelArm::default();
        assert_eq!(arm.sync(Some(a), 40), None);
        assert_eq!(arm.sync(Some(LaunchScope { phase: P::Cloud, ..a }), 41), None);
        let b = LaunchScope { turn: 9, ..a };
        assert_eq!(arm.sync(Some(b), 42), None);
        assert_eq!(arm.sync(Some(b), 42), None); // same-frame second pass isn't new input
        assert_eq!(arm.sync(Some(b), 43), Some(b));
        let login = LaunchScope { login_epoch: 12, ..b };
        assert_eq!(arm.sync(Some(login), 44), None);
        assert_eq!(arm.sync(None, 45), None);
        assert_eq!(arm.sync(Some(login), 46), None);
        assert_eq!(arm.sync(Some(login), 48), None);
    }

    #[test]
    fn w24_progress_owner_rejects_late_higher_surface_and_unfocused_or_absent_pad() {
        assert!(progress_context_eligible(true, true, false, true, true));
        for (pad, owner, higher, valid, focused) in [
            (false, true, false, true, true), (true, false, false, true, true),
            (true, true, true, true, true), (true, true, false, false, true),
            (true, true, false, true, false),
        ] {
            assert!(!progress_context_eligible(pad, owner, higher, valid, focused));
        }
        let mut p = LaunchPopup::new(42, "Synthetic".into(), 0.0);
        let owner = ProgressOwner { account: 7, login_epoch: 11, app: p.app_id,
            instance: p.instance, turn: Some(8), steam_phase: Some(client::LaunchPhase::Prepare),
            shader_kind: None, preparation: Preparation::Local,
            abort: Some(SteamLaunchAbort::Enabled), cancel_available: true, viewport: [0; 5], layout_scale: 1.0_f32.to_bits() };
        assert_eq!(p.progress_input.sync(Some(owner), 10, false, false, false), ProgressEdges::default());
        assert!(p.progress_input.sync(Some(owner), 11, true, false, true).fresh);
        let generation = p.progress_input.generation;
        // Late PIN/cloud/focus owner loss after an otherwise valid frame.
        p.revoke_progress_input();
        assert!(!p.progress_input.owns_frame(owner, 11));
        assert_eq!(p.progress_input.sync(Some(owner), 11, false, false, true), ProgressEdges::default());
        assert_ne!(p.progress_input.generation, generation);
        let stale = p.progress_input.sync(Some(owner), 12, false, true, false);
        assert!(!stale.pointer_release);
        for action in [ProgressAction::Close, ProgressAction::Cancel] {
            assert_eq!(owned_progress_action(stale, true, None, Some(action)), None);
            assert_eq!(owned_progress_action(stale, false, Some(action), Some(action)), None);
        }
        assert!(p.progress_input.sync(Some(owner), 13, true, false, true).fresh);
        let new = p.progress_input.sync(Some(owner), 14, false, true, false);
        assert!(new.fresh && new.pointer_release);
        assert_eq!(owned_progress_action(new, true, None, Some(ProgressAction::Cancel)),
            Some(ProgressAction::Cancel));
        let duplicate = p.progress_input.sync(Some(owner), 14, false, true, false);
        assert_eq!(duplicate, ProgressEdges::default());
        assert_eq!(owned_progress_action(duplicate, true, Some(ProgressAction::Close), Some(ProgressAction::Cancel)), None);
        assert_eq!(p.progress_input.sync(Some(owner), 16, false, true, false), ProgressEdges::default());
        assert_eq!(p.progress_input.sync(Some(ProgressOwner { turn: Some(9), ..owner }), 17, false, true, false),
            ProgressEdges::default());
    }

    #[test]
    fn w52_steam_abort_clock_does_not_inherit_unscoped_or_previous_phase_time() {
        use SteamLaunchAbort::*;
        let prepare = client::LaunchScope {
            owner: 7, login_epoch: 11, app_id: 42, turn: 8, phase: client::LaunchPhase::Prepare,
        };
        let cloud = client::LaunchScope { phase: client::LaunchPhase::Cloud, ..prepare };
        let spawn = client::LaunchScope { phase: client::LaunchPhase::Spawn, ..prepare };
        let mut clock = SteamAbortClock::default();
        let local = Preparation::Local;
        let idle = CancelRequest::Idle;

        clock.sync(None, 0.0);
        assert_eq!(clock.presented(true, local, idle, None, 100.0), Unavailable);
        clock.sync(Some(prepare), 100.0);
        clock.sync(Some(prepare), 104.999); // repeated paint/tick does not restart the delay
        assert_eq!(clock.presented(true, local, idle, Some(prepare), 104.999), Delayed);
        assert_eq!(clock.presented(true, local, idle, Some(prepare), 105.0), Enabled);
        assert_eq!(clock.presented(true, local, idle, Some(cloud), 105.0), Delayed);
        clock.sync(Some(cloud), 105.0);
        assert_eq!(clock.remaining(cloud, 105.0), Some(STEAM_ABORT_DELAY));
        assert_eq!(clock.presented(true, local, idle, Some(cloud), 110.0), Enabled);
        assert_eq!(clock.remaining(prepare, 110.0), None);

        let mut request = CancelRequest::submitted(true, 110.0);
        clock.sync(None, 111.0);
        assert_eq!(clock.presented(true, local, request, Some(spawn), 111.0), Waiting);
        request.expire(141.0);
        assert_eq!(request, CancelRequest::TimedOut);
        assert_eq!(clock.presented(true, local, request, None, 141.0), Unavailable);
        let retry = client::LaunchScope { turn: 9, ..prepare };
        clock.sync(Some(retry), 141.0);
        assert_eq!(clock.presented(true, local, idle, Some(retry), f64::NAN), Delayed);
        assert_eq!(clock.presented(true, local, idle, Some(retry), 141.0), Delayed);
        assert_eq!(clock.presented(false, local, idle, Some(retry), 146.0), CloseOnly);
    }

    #[test]
    fn w52_steam_progress_retires_phase_and_shader_edges_but_not_counter_ticks() {
        use client::{LaunchPhase, LaunchPreparationStage};
        let mut input = ProgressInput::default();
        let compiling = |done| Some(std::mem::discriminant(
            &LaunchPreparationStage::ShaderCompiling { done, total: 6 },
        ));
        let old = ProgressOwner {
            account: 7, login_epoch: 11, app: 42, instance: 17, turn: Some(8),
            steam_phase: Some(LaunchPhase::Prepare), shader_kind: compiling(1),
            preparation: Preparation::Local, abort: Some(SteamLaunchAbort::Enabled),
            cancel_available: true, viewport: [0; 5], layout_scale: 1.0_f32.to_bits(),
        };
        assert_eq!(input.sync(Some(old), 10, false, false, false), ProgressEdges::default());
        let ticked = ProgressOwner { shader_kind: compiling(2), ..old };
        assert_eq!(old, ticked);
        assert!(input.sync(Some(ticked), 11, true, false, true).fresh);

        let reaping = ProgressOwner { shader_kind: Some(std::mem::discriminant(
            &LaunchPreparationStage::ShaderReaping)), ..old };
        let same_button = Some(ProgressAction::Cancel);
        let old_input = input.sync(Some(reaping), 12, false, true, false);
        assert_eq!(old_input, ProgressEdges::default());
        assert_eq!(owned_progress_action(old_input, true, same_button, same_button), None);
        assert!(input.sync(Some(reaping), 13, true, false, true).fresh);

        let cloud = ProgressOwner { steam_phase: Some(LaunchPhase::Cloud), shader_kind: None, ..old };
        let old_input = input.sync(Some(cloud), 14, false, true, false);
        assert_eq!(owned_progress_action(old_input, true, same_button, same_button), None);
        let fresh = input.sync(Some(cloud), 15, false, false, false);
        assert!(fresh.fresh);
        assert_eq!(owned_progress_action(fresh, true, same_button, None), same_button);
        assert!(!fresh.pointer_release);
    }

    #[test]
    fn w52_launch_reentry_ignores_the_old_turn_and_notice() {
        let mut progress=LaunchProgress::default();
        let mut state=client::State::default();
        let old=LaunchPopup::new(42,"Synthetic".into(),1.0);
        let fresh=LaunchPopup::new(42,"Synthetic".into(),1.0);
        let first=client::LaunchScope{owner:7,login_epoch:11,app_id:42,turn:8,phase:client::LaunchPhase::Prepare};
        let second=client::LaunchScope{turn:9,..first};
        state.steam_id=7;
        state.launch_epoch=11;
        state.launch_scope=Some(first);
        progress.scoped_popup=Some(ScopedPopup{owner:7,epoch:11,app:42,turn:8,instance:old.instance});
        assert_eq!(progress_turn_for_popup(&progress,&state,&old),(Some(first),false));
        assert_eq!(progress_turn_for_popup(&progress,&state,&fresh),(None,false));
        assert!(!launch_card_is_new(Some(&old),42,false));
        assert!(launch_card_is_new(Some(&old),42,true));
        let old_notice=RetryIdentity{owner:7,epoch:11,app:42,attempt:1,instance:old.instance};
        assert!(old_notice.superseded_by(Some(&fresh)));
        assert!(!old_notice.superseded_by(None));
        state.launch_scope=Some(second);
        assert_eq!(progress_turn_for_popup(&progress,&state,&old),(None,true));
        progress.scoped_popup=Some(ScopedPopup{owner:7,epoch:11,app:42,turn:9,instance:fresh.instance});
        assert_eq!(progress_turn_for_popup(&progress,&state,&fresh),(Some(second),false));

        let clock=SteamAbortClock::default();
        let sent=CancelRequest::Sent(1.0);
        assert_eq!(clock.presented(true,Preparation::Steam,sent,None,2.0),SteamLaunchAbort::CloseOnly);
        assert_eq!(SteamLaunchAbort::CloseOnly.back_action(),Some(ProgressAction::Close));
        assert_eq!(SteamLaunchAbort::Waiting.back_action(),None);
    }

    #[test]
    fn w51_progress_same_turn_new_affordance_retires_old_edges() {
        let card = LaunchPopup::new(42, "Synthetic".into(), 0.0);
        let mut input = ProgressInput::default();
        let local = ProgressOwner { account: 7, login_epoch: 11, app: 42, instance: card.instance,
            turn: Some(8), steam_phase: Some(client::LaunchPhase::Prepare), shader_kind: None,
            preparation: Preparation::Local, abort: Some(SteamLaunchAbort::Enabled),
            cancel_available: true, viewport: [0; 5], layout_scale: 1.0_f32.to_bits() };
        let steam = ProgressOwner { preparation: Preparation::Steam,
            abort: Some(SteamLaunchAbort::CloseOnly), cancel_available: false, ..local };
        assert_eq!(input.sync(Some(local), 10, false, false, false), ProgressEdges::default());
        assert!(input.sync(Some(local), 11, true, false, true).fresh);
        let generation = input.generation;
        let first = input.sync(Some(steam), 12, false, true, false);
        assert_ne!(input.generation, generation);
        assert_eq!(owned_progress_action(first, true, Some(ProgressAction::Close), Some(ProgressAction::Close)), None);
        // Real new B is usable on the second continuous frame.
        let next = input.sync(Some(steam), 13, false, false, false);
        assert_eq!(owned_progress_action(next, true, Some(ProgressAction::Close), None), Some(ProgressAction::Close));
        assert!(input.sync(Some(steam), 14, true, false, true).fresh);
        let mixed = input.sync(Some(steam), 15, true, true, true);
        assert!(!mixed.pointer_release);
        assert!(!input.sync(Some(steam), 16, false, true, false).pointer_release);
        assert!(input.sync(Some(steam), 17, true, false, true).fresh);
        let reflow = ProgressOwner { viewport: [1; 5], ..steam };
        assert_eq!(input.sync(Some(reflow), 18, false, true, false), ProgressEdges::default());
        assert!(input.sync(Some(reflow), 19, true, false, true).fresh);
        assert!(input.sync(Some(reflow), 20, false, true, false).pointer_release);
        assert_eq!(steam_launch_abort_presented(&card, Preparation::Local, 6.0, false), SteamLaunchAbort::Unavailable);
        assert_eq!(steam_launch_abort_presented(&card, Preparation::Local, 6.0, true), SteamLaunchAbort::Enabled);
    }

    #[test]
    fn w52_progress_scale_only_reflow_retires_release_and_recovers_fresh_input() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let dpr = 1.42_f32;
        let viewport = [0, 0, 1920.0_f32.to_bits(), 1080.0_f32.to_bits(), dpr.to_bits()];
        let owner = |scale, abort| ProgressOwner {
            account: 7, login_epoch: 11, app: 42, instance: 17, turn: Some(8),
            steam_phase: Some(client::LaunchPhase::Prepare), shader_kind: None,
            preparation: Preparation::Local, abort: Some(abort),
            cancel_available: abort.can_cancel(), viewport,
            layout_scale: chrome::steam_launcher_css_scale(screen, scale, dpr).to_bits(),
        };
        for (abort, action) in [
            (SteamLaunchAbort::Enabled, ProgressAction::Cancel),
            (SteamLaunchAbort::CloseOnly, ProgressAction::Close),
        ] {
            for (before, after) in [(0.8, 1.0), (1.0, 1.2), (1.2, 0.8)] {
                let original = owner(before, abort);
                let reflowed = owner(after, abort);
                assert_eq!(original.viewport, reflowed.viewport);
                let heights = |o: ProgressOwner| chrome::standard_launcher_footer_height(
                    screen, f32::from_bits(o.layout_scale));
                assert_ne!(heights(original), heights(reflowed));
                let mut input = ProgressInput::default();
                input.sync(Some(original), 10, false, false, false);
                input.sync(Some(original), 11, true, false, true);
                let old_generation = input.generation;
                let stale = input.sync(Some(reflowed), 12, false, true, false);
                assert_ne!(input.generation, old_generation);
                assert_eq!(owned_progress_action(stale, true, None, Some(action)), None);
                let current = input.sync(Some(reflowed), 13, false, false, false);
                assert_eq!(owned_progress_action(current, true, Some(action), None), Some(action));
                input.sync(Some(reflowed), 14, true, false, true);
                let release = input.sync(Some(reflowed), 15, false, true, false);
                assert_eq!(owned_progress_action(release, true, None, Some(action)), Some(action));
                // Failure or exit means no live progress owner. A late release
                // after reacquisition cannot spend that earlier held press.
                input.sync(Some(reflowed), 16, true, false, true);
                input.sync(None, 17, false, false, true);
                let late = input.sync(Some(reflowed), 18, false, true, false);
                assert_eq!(owned_progress_action(late, true, None, Some(action)), None);
            }
        }
    }

    #[test]
    fn w24_current_family_block_is_separate_from_generic_retry_failure() {
        assert_eq!(family_retry_copy(None), None);
        let all = family_retry_copy(Some(t!("All family copies in use"))).unwrap();
        assert!(all.contains(t!("All family copies in use")));
        assert!(all.contains(t!("Game details")) && all.contains(t!("View copies")));
        let preferred = family_retry_copy(Some(t!("Preferred copy in use"))).unwrap();
        assert!(preferred.contains(t!("Preferred copy in use")));
        assert!(preferred.contains(t!("View copies")));
        assert_ne!(all, preferred);
        let own = family_retry_copy(Some(t!("Your copy is in use"))).unwrap();
        assert!(own.contains(t!("Your copy is in use")) && !own.contains(t!("Preferred copy in use")));
        let unknown = family_retry_copy(Some(t!("Copy availability unknown"))).unwrap();
        assert!(unknown.contains(t!("Copy availability unknown")) && unknown.contains(t!("Game details")));
        assert!(!unknown.contains(t!("Preferred copy in use")) && !unknown.contains(t!("View copies")));
    }

    #[test]
    fn w52_family_requested_acknowledgement_has_a_bounded_report_wait() {
        use FamilyRequestedProgress::*;
        use std::time::Duration;
        assert_eq!(family_requested_progress(Duration::ZERO, false), AwaitingReport);
        assert_eq!(family_requested_progress(FAMILY_RECHECK_DEADLINE - Duration::from_millis(1), false), AwaitingReport);
        assert_eq!(family_requested_progress(FAMILY_RECHECK_DEADLINE, false), TimedOut);
        assert_eq!(family_requested_progress(FAMILY_RECHECK_DEADLINE + Duration::from_secs(60), false), TimedOut);
        // A real independent newer row is not a synthetic RPC receipt; it
        // remains truthful even if the next paint happens at the deadline.
        assert_eq!(family_requested_progress(Duration::from_secs(3), true), Observed);
        assert_eq!(family_requested_progress(FAMILY_RECHECK_DEADLINE, true), Observed);
    }

    #[test]
    fn w31_retry_waiting_identity_is_not_popup_lifetime_and_old_receipts_cannot_claim_new() {
        use client::{LaunchPhase,LaunchScope};
        let key=RetryIdentity {owner:7,epoch:11,app:42,attempt:8,instance:77};
        let old=LaunchScope {owner:7,login_epoch:11,app_id:42,turn:21,phase:LaunchPhase::Prepare};
        let fresh=LaunchScope {turn:22,..old};
        assert!(key.current(7,11));
        assert!(!key.current(8,11) && !key.current(7,12));
        assert!(key.visible(77,42,8));
        // B removes the visible instance, not the independent key. Same
        // AppID new popup and a fresh attempt each fail the old visibility gate.
        assert!(!key.visible(78,42,8));
        assert!(!key.visible(77,42,9));
        assert!(!key.visible(78,42,9));
        assert!(key.owns_turn(old,&LaunchScope {phase:LaunchPhase::Spawn,..old}));
        assert!(!key.owns_turn(old,&fresh));
        assert!(!key.owns_turn(old,&LaunchScope {owner:8,..old}));
        assert!(!key.owns_turn(old,&LaunchScope {login_epoch:12,..old}));
    }

    #[test]
    fn w31_retry_admission_is_pending_until_exact_receipt_and_expiry_is_not_failure() {
        use client::{LaunchPhase,LaunchScope};
        use CopyAdmissionFailure::*;
        let original=RetryAdmission::Waiting;
        assert_eq!(original.failure(false),None);
        assert_eq!(original.failure(true),Some(Unconfirmed));
        assert!(Unconfirmed.message().contains(t!("No launch confirmation. The game may still start.")));
        // A real late exact rejection preserves its actual cause; unconfirmed
        // UI time passing cannot fabricate the old failure or occupancy.
        assert_eq!(RetryAdmission::Rejected(OtherDeviceBusy).failure(true),Some(OtherDeviceBusy));
        assert_eq!(RetryAdmission::Rejected(Unavailable).failure(false),Some(Unavailable));
        let scope=LaunchScope {owner:7,login_epoch:11,app_id:42,turn:21,phase:LaunchPhase::Prepare};
        let admitted=RetryAdmission::Accepted(scope);
        assert_eq!(admitted.failure(true),None); // a real turn outlives ticket expiry
        assert_eq!(admitted.accepted(),Some(scope));
        assert!(original.accepted().is_none());
        assert!(scoped_failure_copy(&client::LaunchOutcome::Failed("synthetic".into())).is_some());
        assert!(scoped_failure_copy(&client::LaunchOutcome::Started).is_none());
    }

    #[test]
    fn w31_retry_waiting_card_back_never_selects_retry() {
        let mut focus=FailureFocus::default();
        // Waiting presentation has only the ordinary Close/Details action.
        assert_eq!(focus.step(1,false,0,false,false),None);
        assert_eq!(focus.step(2,false,1,false,false),None);
        assert_eq!(focus.selected,FailureAction::Close);
        assert_eq!(focus.step(3,false,0,true,true),Some(FailureAction::Close));
    }

    #[test]
    fn w52_device_busy_retry_requires_current_explicit_post_denial_clear() {
        use client::{Event, Link};
        use DeviceRetryGate::*;
        use std::time::{Duration, Instant};
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        state.apply(&Event::Link(Link::Online));
        let now = Instant::now();
        let denial = DeviceBusyDenial { owner: 7, epoch: 3, at: now - Duration::from_secs(1) };
        // A clear before this rejection is no authority to re-enter play.
        state.other_device_playing = Some((false, None, now - Duration::from_secs(2)));
        assert_eq!(device_retry_gate(Some(denial), &state), AwaitingClear);
        state.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 3, blocked: Some(true), app_id: Some(99) });
        assert_eq!(device_retry_gate(Some(denial), &state), Busy);
        assert_eq!(device_retry_gate(None, &state), Busy);
        // Different-title occupancy is still account-wide. Foreign owner
        // and old-generation negative reports cannot clear it.
        for (owner, epoch) in [(8, 3), (7, 2)] {
            state.apply(&Event::OtherDevicePlaying { owner, epoch, blocked: Some(false), app_id: None });
            assert_eq!(device_retry_gate(Some(denial), &state), Busy);
        }
        state.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 3, blocked: None, app_id: None });
        assert_eq!(device_retry_gate(Some(denial), &state), AwaitingClear);
        state.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 3, blocked: Some(false), app_id: None });
        assert_eq!(device_retry_gate(Some(denial), &state), Open);
        // An expired report, not a fabricated clear, retires Retry again.
        state.other_device_playing = Some((false, None, now - Duration::from_secs(61)));
        assert_eq!(device_retry_gate(Some(denial), &state), AwaitingClear);
        state.other_device_playing = Some((false, None, now + Duration::from_secs(60)));
        assert_eq!(device_retry_gate(Some(denial), &state), AwaitingClear);
    }

    #[test]
    fn w52_device_busy_retry_reconnect_and_foreign_card_do_not_borrow_clear() {
        use client::{Event, Link};
        use DeviceRetryGate::*;
        use std::time::{Duration, Instant};
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        state.apply(&Event::Link(Link::Online));
        let denial = DeviceBusyDenial { owner: 7, epoch: 3, at: Instant::now() - Duration::from_secs(1) };
        state.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 3, blocked: Some(false), app_id: None });
        assert_eq!(device_retry_gate(Some(denial), &state), Open);
        state.apply(&Event::Link(Link::Offline));
        assert_eq!(device_retry_gate(Some(denial), &state), AwaitingClear);
        state.apply(&Event::Link(Link::Online));
        assert_eq!(device_retry_gate(Some(denial), &state), AwaitingClear);
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 4 });
        state.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 4, blocked: Some(false), app_id: None });
        assert_eq!(device_retry_gate(Some(denial), &state), AwaitingClear);
        assert_eq!(device_retry_gate(None, &state), Open);
        let mut p = LaunchPopup::new(42, "Fixture".into(), 1.0);
        assert!(p.present_copy_admission_failure(CopyAdmissionFailure::OtherDeviceBusy, 2.0));
        p.device_busy_denial = Some(denial);
        p.note_retry_enqueue(false, false);
        assert!(p.device_busy_denial.is_some());
        assert!(matches!(&p.stage, Stage::Failed { message, preformatted: true }
            if message == CopyAdmissionFailure::OtherDeviceBusy.message()));
        assert!(p.present_copy_admission_failure(CopyAdmissionFailure::Unavailable, 3.0));
        assert!(p.device_busy_denial.is_none());
    }

    #[test]
    fn w52_device_busy_retry_new_gesture_only_and_cancel_wins() {
        use DeviceRetryGate::*;
        let mut focus = FailureFocus::default();
        let rect = egui::Rect::from_min_size(pos2(12.0, 24.0), vec2(100.0, 50.0));
        let id = egui::Id::new("device-busy-fixture");
        let disabled = FailureButtonRects { retry: None, verify: None, close: Some(rect) };
        let enabled = FailureButtonRects { retry: Some(rect.translate(vec2(120.0, 0.0))), ..disabled };
        assert!(!focus.observe_device_gate((Busy, None)));
        assert!(!focus.steam_geometry_stable(1, id.with(Busy), disabled, false, false, true));
        assert_eq!(focus.step(1, false, -1, false, false), None);
        assert_eq!(focus.selected, FailureAction::Close);
        assert!(focus.steam_geometry_stable(2, id.with(Busy), disabled, false, false, true));
        // A held key and touch release on the gate change must not launch.
        let clear_at = std::time::Instant::now();
        assert!(focus.observe_device_gate((Open, Some(clear_at))));
        assert!(!focus.steam_geometry_stable(3, id.with(Open), enabled, true, false, true));
        assert!(!focus.steam_confirm_allowed(3, false, true, false, true, false));
        assert!(focus.steam_geometry_stable(4, id.with(Open), enabled, true, false, true));
        assert!(!focus.steam_confirm_allowed(4, true, false, true, false, true));
        assert!(focus.steam_confirm_allowed(5, true, false, false, false, false));
        assert_eq!(focus.step(3, true, 0, false, false), None);
        assert_eq!(focus.step(5, true, -1, true, true), Some(FailureAction::Close));
        assert_eq!(merge_failure_actions(Some(FailureAction::Retry), Some(FailureAction::Close)), Some(FailureAction::Close));
        assert_eq!(failure_close_destination(None, true, true, false), None);
        // Another fresh clear in the same gate direction still retires
        // the original affirmative gesture.
        assert!(focus.observe_device_gate((Open, Some(clear_at + std::time::Duration::from_millis(1)))));
        assert_eq!(focus.selected, FailureAction::Close);
        assert!(focus.observe_device_gate((Busy, None)));
        assert_eq!(focus.selected, FailureAction::Close);
        assert_eq!(focus.step(6, false, -1, false, true), Some(FailureAction::Close));
    }

    #[test]
    fn m25h_failed_game_detail_returns_without_second_visit() {
        use FailureDestination::*;
        for passive in [false, true] {
            assert_eq!(failure_close_destination(Some(GameDetails), passive, true, true), None);
            assert_eq!(failure_close_destination(Some(GameDetails), passive, true, false),
                (!passive).then_some(GameDetails));
            // Other destinations and the Cloud/non-Steam route keep their policy.
            assert_eq!(failure_close_destination(Some(Compatibility), passive, true, true),
                (!passive).then_some(Compatibility));
            assert_eq!(failure_close_destination(Some(GameDetails), passive, false, true), Some(GameDetails));
        }
    }

    #[test]
    fn m25h_ordinary_failure_cannot_reuse_input_across_coalesced_busy_and_clear() {
        use client::{Event, Link};
        use DeviceRetryGate::*;
        use std::time::{Duration, Instant};
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
        state.apply(&Event::Link(Link::Online));
        let now = Instant::now();
        let first = now - Duration::from_secs(2);
        let last = now - Duration::from_secs(1);
        let mut focus = FailureFocus::default();
        state.other_device_playing = Some((false, None, first));
        assert_eq!(device_retry_witness(None, &state), (Open, Some(first)));
        assert!(!focus.observe_device_gate(device_retry_witness(None, &state)));
        focus.selected = FailureAction::Retry;
        // No frame observes Busy: the two reports are applied in one batch.
        state.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 3, blocked: Some(true), app_id: Some(99) });
        assert_eq!(device_retry_witness(None, &state), (Busy, None));
        state.other_device_playing = Some((false, None, last));
        assert!(focus.observe_device_gate(device_retry_witness(None, &state)));
        assert_eq!(focus.selected, FailureAction::Close);
        assert!(!focus.steam_confirm_allowed(9, false, true, true, true, false));
        assert_eq!(focus.step(9, true, 0, false, true), Some(FailureAction::Close));
        // Ordinary Unknown stays Open, but never carries a stale/future proof.
        for stamp in [now - Duration::from_secs(61), now + Duration::from_secs(60)] {
            state.other_device_playing = Some((false, None, stamp));
            assert_eq!(device_retry_witness(None, &state), (Open, None));
        }
        state.apply(&Event::Link(Link::Offline));
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 4 });
        state.apply(&Event::OtherDevicePlaying { owner: 7, epoch: 3, blocked: Some(false), app_id: None });
        assert_eq!(device_retry_witness(None, &state), (Open, None));
        assert_eq!(device_retry_witness(Some(DeviceBusyDenial { owner: 7, epoch: 3, at: first }), &state),
            (AwaitingClear, None));
    }

    #[test]
    fn w52_device_busy_retry_disabled_row_keeps_independent_cancel_across_scales() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let pal = SteamModalPalette::steam_deck();
        for scale in [1.0, 1.25, 1.5] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {
                let layout = steam_failure_layout_secondary(&ctx, screen, 480.0, scale, scale,
                    true, None, "Cancel", "Fixture", "Other device busy", Some("Waiting for confirmation"), &pal, false);
                assert!(layout.buttons.iter().any(|b| b.action == FailureAction::Retry && !b.enabled));
                assert!(!layout.offers(FailureAction::Retry));
                assert!(layout.offers(FailureAction::Close));
                assert_eq!(layout.buttons.len(), 2);
                assert!(!layout.buttons[0].local.intersect(layout.buttons[1].local).is_positive());
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w27_copy_busy_first_failure_and_retry_show_only_the_current_queued_cause() {
        use CopyAdmissionFailure::*;
        let mut p=LaunchPopup::new(42,"Synthetic".into(),0.0);
        let first=selected_copy_failure(true,false,true,Some(OtherDeviceBusy)).unwrap();
        assert!(p.present_copy_admission_failure(first,1.0));
        assert!(matches!(&p.stage,Stage::Failed {message,preformatted:true}
            if message==OtherDeviceBusy.message()));
        assert_ne!(OtherDeviceBusy.message(),Unavailable.message());
        assert_eq!(progress_deadline(&p,None,None),None);
        // A retry that wasn't queued is not a new actor failure.
        p.note_retry_enqueue(false, false);
        assert!(matches!(&p.stage,Stage::Failed {message,..} if message==OtherDeviceBusy.message()));
        p.note_retry_enqueue(true, false);
        // Old/foreign or not-yet-delivered receipts are filtered to None:
        // the selected retry waits for its own actor receipt.
        assert_eq!(selected_copy_failure(true,false,true,None),None);
        // A real current generic rejection replaces the prior busy text.
        let second=selected_copy_failure(true,false,true,Some(Unavailable)).unwrap();
        assert!(p.present_copy_admission_failure(second,2.0));
        assert!(matches!(&p.stage,Stage::Failed {message,preformatted:true}
            if message==Unavailable.message()));
        assert!(!p.retry_not_queued);
        // A later current retry can report its own busy reason.
        p.note_retry_enqueue(true, false);
        assert!(p.present_copy_admission_failure(selected_copy_failure(true,false,true,
            Some(OtherDeviceBusy)).unwrap(),3.0));
        assert!(matches!(&p.stage,Stage::Failed {message,..} if message==OtherDeviceBusy.message()));
        for (online,expired,same_app) in [(false,false,true),(true,true,true),(true,false,false)] {
            assert_eq!(selected_copy_failure(online,expired,same_app,Some(OtherDeviceBusy)),Some(Unavailable));
        }
        p.stage=Stage::Running(4.0);
        assert!(!p.present_copy_admission_failure(OtherDeviceBusy,5.0));
        assert!(matches!(p.stage,Stage::Running(_)));
    }

    #[test]
    fn w52_only_current_offline_failure_retries_once_after_a_queued_confirmation() {
        use client::{LaunchOutcome, LaunchPhase, LaunchScope};
        let scope = LaunchScope { owner: 7, login_epoch: 3, app_id: 42, turn: 9, phase: LaunchPhase::Prepare };
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = scope.owner;
        state.launch_epoch = scope.login_epoch;
        state.launch_scope = Some(scope);
        state.launch_outcome = Some(LaunchOutcome::Failed("Offline".into()));
        let mut p = LaunchPopup::new(42, "Synthetic".into(), 0.0);
        p.stage = Stage::Failed { message: "Synthetic".into(), preformatted: true };
        assert!(!current_offline_recovery(&p, &state)); // an unbound claim never earns Retry
        p.scoped_failure_message = Some((scope, "Synthetic".into()));
        assert!(current_offline_recovery(&p, &state));
        for reason in [
            "Offline: unverified arbitrary detail",
            "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.",
            "The prefix filesystem is full or its quota is exhausted. Free space on the game library and retry.",
        ] {
            state.launch_outcome = Some(LaunchOutcome::Failed(reason.into()));
            assert!(!current_offline_recovery(&p, &state), "{reason}");
        }
        state.launch_outcome = Some(LaunchOutcome::Failed("Offline".into()));
        state.launch_epoch += 1;
        assert!(!current_offline_recovery(&p, &state));
        state.launch_epoch = scope.login_epoch;
        state.launch_scope = Some(LaunchScope { app_id: 43, ..scope });
        assert!(!current_offline_recovery(&p, &state));
        state.launch_scope = Some(scope);

        let mut focus = FailureFocus::default();
        assert!(focus.observe_offline_retry(Some(false))); // offline or exact copy blocked
        assert!(!focus.steam_confirm_allowed(1, false, true, false, true, false));
        assert!(focus.observe_offline_retry(Some(true))); // reconnect is not confirmation
        assert!(!focus.steam_confirm_allowed(2, false, true, false, true, false));
        assert!(!focus.steam_confirm_allowed(3, true, false, true, false, true));
        assert!(focus.steam_confirm_allowed(4, true, false, false, false, false));
        assert!(!focus.observe_offline_retry(Some(true)));

        p.note_retry_enqueue(false, current_offline_recovery(&p, &state));
        assert!(p.retry_not_queued);
        assert!(popup_allows_retry(Some(&p), 42));
        assert!(!popup_allows_retry(Some(&p), 43));
        assert_eq!(p.failure_focus.selected, FailureAction::Close);
        p.note_retry_enqueue(true, current_offline_recovery(&p, &state));
        assert!(!p.retry_not_queued);
        assert!(!popup_allows_retry(Some(&p), 42));
        // A definite actor rejection can clear pending but cannot recreate
        // the one-shot permission on this original offline failure popup.
        assert!(p.present_copy_admission_failure(CopyAdmissionFailure::Unavailable, 5.0));
        assert!(!popup_allows_retry(Some(&p), 42));
        assert_eq!(failure_close_destination(Some(FailureDestination::GameDetails), false, true, true), None);
    }

    #[test]
    fn w24_retry_false_keeps_exact_failure_and_running_deadline() {
        let mut p = LaunchPopup::new(42, "Synthetic".into(), 0.0);
        p.stage = Stage::Failed { message: "Synthetic ordinary failure".into(), preformatted: true };
        p.note_retry_enqueue(false, false);
        assert!(p.retry_not_queued);
        assert!(matches!(&p.stage, Stage::Failed { message, preformatted: true } if message == "Synthetic ordinary failure"));
        assert_eq!(progress_deadline(&p, None, None), None);
        assert_eq!(p.failure_focus.selected, FailureAction::Close);
        p.note_retry_enqueue(true, false);
        assert!(!p.retry_not_queued);
        assert!(matches!(p.stage, Stage::Failed { .. })); // queueing alone isn't Started
        p.stage = Stage::Running(9.0);
        assert_eq!(progress_deadline(&p, None, Some(42)), Some(11.5));
        assert_eq!(progress_deadline(&p, None, None), Some(0.0));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w20_native_popup_cancel_is_same_instance_turn_and_waits_for_terminal() {
        use client::{LaunchMode, LaunchOutcome, LaunchPhase, LaunchScope};
        let (mut progress, mut state, mut popup, scope)=scoped_pending_window(LaunchMode::Aurora);
        let original=popup.as_ref().unwrap().native_cancel_scope(&progress,&state).unwrap();
        assert!(original.same_turn(&scope));
        let replacement=LaunchPopup::new(scope.app_id,"Replacement".into(),1.0);
        assert!(replacement.native_cancel_scope(&progress,&state).is_none());
        popup.as_mut().unwrap().cancel_request=CancelRequest::submitted(true,1.0);
        assert!(popup.as_ref().unwrap().native_cancel_scope(&progress,&state).is_none());
        assert_eq!(progress_deadline(popup.as_ref().unwrap(),None,None),None);
        let stale=LaunchScope{turn:scope.turn+1,phase:LaunchPhase::Spawn,..scope};
        assert_eq!(scoped_step(&mut progress,&mut state,&mut popup,stale,LaunchOutcome::Cancelled),None);
        assert!(popup.is_some());
        assert_eq!(scoped_step(&mut progress,&mut state,&mut popup,scope,LaunchOutcome::Cancelled),Some(true));
        assert!(popup.is_none());
    }

    fn pending_window(mode: client::LaunchMode) -> (LaunchProgress, client::State, Option<LaunchPopup>) {
        use client::Event;
        let mut progress = LaunchProgress::default();
        let mut state = client::State::default();
        state.steam_id = 7;
        let popup = Some(LaunchPopup::new(42, "Fixture".into(), 1.0));
        for event in [Event::LaunchMode { app_id: 42, mode }, Event::GameLaunching { app_id: 42 }] {
            assert_eq!(progress.observe_window_start(&event, &state, popup.as_ref()), StartReceipt::Unmatched);
            state.apply(&event);
        }
        (progress, state, popup)
    }

    fn odin_step(
        progress: &mut LaunchProgress, state: &mut client::State, popup: Option<&LaunchPopup>, event: client::Event,
    ) -> StartReceipt {
        let receipt = progress.observe_window_start(&event, state, popup);
        state.apply(&event);
        progress.observe(&event, state, receipt);
        receipt
    }

    fn odin_login() -> client::Event {
        client::Event::LoggedIn { steam_id: 7, account: "fixture".into() }
    }

    fn odin_pending() -> (LaunchProgress, client::State, Option<LaunchPopup>) {
        use client::{Event, LaunchMode, Link};
        let mut progress = LaunchProgress::default();
        let mut state = client::State::default();
        let popup = Some(LaunchPopup::new(42, "Fixture".into(), 1.0));
        for event in [odin_login(), Event::Link(Link::Online), Event::LaunchMode { app_id: 42, mode: LaunchMode::Aurora },
            Event::GameLaunching { app_id: 42 }] {
            odin_step(&mut progress, &mut state, popup.as_ref(), event);
        }
        (progress, state, popup)
    }

    // Mirror App's FIFO: pre-State window observation, State authority, progress,
    // then scoped popup outcome. The worker issues the epoch after login.
    fn scoped_step(
        progress: &mut LaunchProgress, state: &mut client::State, popup: &mut Option<LaunchPopup>,
        scope: client::LaunchScope, outcome: client::LaunchOutcome,
    ) -> Option<bool> {
        let event = client::Event::LaunchScoped { scope, outcome: outcome.clone() };
        let receipt = progress.observe_window_start(&event, state, popup.as_ref());
        state.apply(&event);
        progress.observe(&event, state, receipt);
        progress.observe_scoped(popup, state, &scope, &outcome, 1.0)
    }

    fn begin_scoped_window(
        progress: &mut LaunchProgress, state: &mut client::State, popup: &mut Option<LaunchPopup>,
        mode: client::LaunchMode, epoch: u64, turn: u64,
    ) -> client::LaunchScope {
        use client::{Event, LaunchOutcome, LaunchPhase, LaunchScope};
        let app_id = popup.as_ref().unwrap().app_id;
        let begin = LaunchScope { owner: state.steam_id, login_epoch: epoch, app_id, turn, phase: LaunchPhase::Prepare };
        assert_eq!(scoped_step(progress, state, popup, begin, LaunchOutcome::Begun), None);
        assert!(state.matches_applied_launch_outcome(&begin, &LaunchOutcome::Begun));
        let spawn = LaunchScope { phase: LaunchPhase::Spawn, ..begin };
        assert_eq!(scoped_step(progress, state, popup, spawn, LaunchOutcome::Advanced), None);
        assert!(state.matches_applied_launch_outcome(&spawn, &LaunchOutcome::Advanced));
        assert_eq!(odin_step(progress, state, popup.as_ref(), Event::LaunchMode { app_id, mode }), StartReceipt::Unmatched);
        assert_eq!(odin_step(progress, state, popup.as_ref(), Event::GameLaunching { app_id }), StartReceipt::Unmatched);
        spawn
    }

    fn scoped_pending_window(mode: client::LaunchMode) -> (LaunchProgress, client::State, Option<LaunchPopup>, client::LaunchScope) {
        use client::{Event, Link};
        let mut progress = LaunchProgress::default();
        let mut state = client::State::default();
        let mut popup = Some(LaunchPopup::new(42, "Fixture".into(), 1.0));
        for event in [odin_login(), Event::Link(Link::Online), Event::LaunchEpoch { owner: 7, epoch: 2 }] {
            odin_step(&mut progress, &mut state, popup.as_ref(), event);
        }
        let spawn = begin_scoped_window(&mut progress, &mut state, &mut popup, mode, 2, 3);
        (progress, state, popup, spawn)
    }

    #[test]
    fn w52_scoped_worker_busy_denial_survives_expiry_and_requires_later_same_epoch_clear() {
        use client::{Event, LaunchMode, LaunchOutcome as O};
        use DeviceRetryGate::*;
        use std::time::{Duration, Instant};
        let (mut progress, mut state, mut popup, old) = scoped_pending_window(LaunchMode::Aurora);
        popup = Some(LaunchPopup::new(42, "Same game fixture".into(), 2.0));
        let current = begin_scoped_window(&mut progress, &mut state, &mut popup,
            LaunchMode::Aurora, old.login_epoch, old.turn + 1);
        let busy = O::Failed(SCOPED_OTHER_DEVICE_PLAYING_REASON.into());
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, old, busy.clone()), None);
        assert!(popup.as_ref().unwrap().device_busy_denial.is_none());
        state.other_device_playing = Some((false, None, Instant::now() - Duration::from_secs(1)));
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, current, busy), Some(false));
        let witness = popup.as_ref().unwrap().device_busy_denial.expect("exact scoped rejection");
        assert_eq!((witness.owner, witness.epoch), (current.owner, current.login_epoch));
        assert_eq!(device_retry_gate(Some(witness), &state), AwaitingClear);
        state.other_device_playing = Some((true, Some(99), Instant::now() - Duration::from_secs(61)));
        assert_eq!(device_retry_gate(Some(witness), &state), AwaitingClear);
        state.other_device_playing = Some((false, None, Instant::now() - Duration::from_secs(61)));
        assert_eq!(device_retry_gate(Some(witness), &state), AwaitingClear);
        for (owner, epoch) in [(current.owner + 1, current.login_epoch),
            (current.owner, current.login_epoch - 1)] {
            state.apply(&Event::OtherDevicePlaying { owner, epoch, blocked: Some(false), app_id: None });
            assert_eq!(device_retry_gate(Some(witness), &state), AwaitingClear);
        }
        // A later real same-epoch clear opens only the existing manual gate.
        state.apply(&Event::OtherDevicePlaying { owner: current.owner, epoch: current.login_epoch, blocked: Some(false), app_id: None });
        let at = state.other_device_playing.unwrap().2;
        assert!(at >= witness.at);
        // Equal monotonic ticks cannot manufacture a later receipt.
        if at == witness.at {
            assert_eq!(device_retry_gate(Some(witness), &state), AwaitingClear);
        } else {
            assert_eq!(device_retry_gate(Some(witness), &state), Open);
        }
        // Deterministic elapsed-time replay of the exact same witness,
        // independent of the host's monotonic clock resolution.
        let elapsed_witness = DeviceBusyDenial { at: at - Duration::from_secs(1), ..witness };
        assert_eq!(device_retry_gate(Some(elapsed_witness), &state), Open);
        assert!(matches!(popup.as_ref().unwrap().stage, Stage::Failed { .. }));
        assert!(state.playing.is_none() && state.launching.is_none());

        let (mut progress, mut state, mut popup, scope) = scoped_pending_window(LaunchMode::Aurora);
        let unrelated = O::Failed(format!("{} (untrusted detail)", SCOPED_OTHER_DEVICE_PLAYING_REASON));
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, scope, unrelated), Some(false));
        assert!(popup.as_ref().unwrap().device_busy_denial.is_none());
    }

    #[test]
    fn w38_async_native_terminal_is_current_card_only_and_retires_pending_window() {
        use client::{LaunchMode, LaunchOutcome as O};
        for cancelled in [false, true] {
            let (mut progress, mut state, mut popup, old) = scoped_pending_window(LaunchMode::Aurora);
            assert!(progress.window_start.is_some());
            // The worker of turn 3 exits after a new popup and turn 4.
            popup = Some(LaunchPopup::new(42, "New launch".into(), 2.0));
            let next = begin_scoped_window(&mut progress, &mut state, &mut popup, LaunchMode::Aurora, old.login_epoch, old.turn + 1);
            let current_witness = progress.window_start;
            assert!(current_witness.is_some());
            let failed = O::Failed("Game launch could not be verified.".into());
            let terminal = if cancelled { O::Cancelled } else { failed };
            assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, old, terminal.clone()), None);
            assert_eq!(progress.window_start, current_witness);
            assert_eq!(state.launch_scope, Some(next));
            assert_eq!(state.launching, Some(42));
            assert!(matches!(popup.as_ref().unwrap().stage, Stage::Launching));
            assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, next, terminal.clone()), Some(cancelled));
            assert!(progress.window_start.is_none());
            assert!(progress.launch_menu_ticket(&state, popup.as_ref()).is_none());
            assert!(state.launching.is_none() && state.playing.is_none());
            if cancelled {
                assert!(popup.is_none());
            } else {
                let p = popup.as_ref().unwrap();
                assert!(matches!(p.stage, Stage::Failed { preformatted: true, .. }));
                assert!(matches!(p.cancel_request, CancelRequest::Idle));
            }
            assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, next, terminal), None);
        }
    }

    #[test]
    fn w38_scoped_cancel_feedback_requires_current_request_and_modal_owner() {
        use client::{Event, LaunchMode, LaunchOutcome as O};
        for request in [CancelRequest::Idle, CancelRequest::Sent(1.0), CancelRequest::TimedOut] {
            let (mut progress, mut state, mut popup, old) = scoped_pending_window(LaunchMode::Aurora);
            popup = Some(LaunchPopup::new(42, "Replacement".into(), 2.0));
            let next = begin_scoped_window(&mut progress, &mut state, &mut popup,
                LaunchMode::Aurora, old.login_epoch, old.turn + 1);
            popup.as_mut().unwrap().cancel_request = request;
            progress.record_progress_modal(popup.as_ref(), true);
            state.apply(&Event::LaunchScoped { scope: old, outcome: O::Cancelled });
            assert_eq!(progress.scoped_cancel_ui(popup.as_ref(), &state, &old), None);
            assert!(progress.progress_modal_owner.is_some());
            // Use the actual reducer and pre-apply window observation as app.rs.
            let event = Event::LaunchScoped { scope: next, outcome: O::Cancelled };
            let receipt = progress.observe_window_start(&event, &state, popup.as_ref());
            state.apply(&event);
            progress.observe(&event, &state, receipt);
            let notice = if request == CancelRequest::Idle { None }
                else { Some(LaunchDismissNotice::CancelledPending) };
            assert_eq!(progress.scoped_cancel_ui(popup.as_ref(), &state, &next), Some((notice, true)));
            assert_eq!(progress.observe_scoped(&mut popup, &state, &next, &O::Cancelled, 3.0), Some(true));
            assert!(popup.is_none() && progress.progress_modal_owner.is_none());
            assert_eq!(progress.scoped_cancel_ui(popup.as_ref(), &state, &next), None);
        }
    }

    #[test]
    fn w38_native_observer_hints_are_fixed_safe_copy() {
        use client::LaunchOutcome as O;
        for reason in [
            "Game launch could not be verified.",
            "Launcher exit code 126 before the game window was ready. Check execute permission on the launcher and whether its runtime can be executed.",
            "Launcher exit code 127 before the game window was ready. Check that the launcher and its required runtime files are installed.",
            "Launcher exit code 255 before the game window was ready. Check the selected compatibility tool and the drive containing the game.",
        ] {
            let outcome=O::Failed(reason.to_owned());
            assert_eq!(scoped_failure_copy_for_target(&outcome, true, false), Some(i18n::tr(reason)));
        }
        let outcome=O::Failed("Game launch could not be verified. private account path".into());
        assert_eq!(scoped_failure_copy_for_target(&outcome, true, false),
            Some(i18n::tr("Launch failed. The game was not started.")));
    }

    #[test]
    fn w26_launch_menu_ticket_retires_on_replacement_and_terminal_receipt() {
        use client::{Event, LaunchMode, LaunchOutcome};
        for case in 0..7 {
            let (mut progress, mut state, mut popup, scope) = scoped_pending_window(LaunchMode::Aurora);
            let ticket = progress.launch_menu_ticket(&state, popup.as_ref()).expect("current actor turn");
            assert_eq!(progress.launch_menu_ticket(&state, popup.as_ref()), Some(ticket));
            match case {
                0 => popup = Some(LaunchPopup::new(42, "replacement".into(), 1.0)),
                1 => state.steam_id = 8,
                2 => state.launch_epoch += 1,
                3 => state.playing = Some(42),
                4 => state.launching = Some(99),
                5 => { assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, scope, LaunchOutcome::Cancelled), Some(true)); },
                _ => { assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, scope, LaunchOutcome::Failed("fixture".into())), Some(false)); },
            }
            assert_ne!(progress.launch_menu_ticket(&state, popup.as_ref()), Some(ticket), "case {case}");
        }
        let (mut progress, mut state, popup, _) = scoped_pending_window(LaunchMode::Aurora);
        let ticket = progress.launch_menu_ticket(&state, popup.as_ref()).unwrap();
        state.playing_revision = state.playing_revision.wrapping_add(1);
        assert_ne!(progress.launch_menu_ticket(&state, popup.as_ref()), Some(ticket));
        odin_step(&mut progress, &mut state, popup.as_ref(), Event::LoggedOut { reason: "fixture".into() });
        assert!(progress.launch_menu_ticket(&state, popup.as_ref()).is_none());
    }

    fn odin_reconnect(progress: &mut LaunchProgress, state: &mut client::State, popup: Option<&LaunchPopup>) {
        use client::{Event, Link};
        for link in [Link::Reconnecting { attempt: 1, retry_in: 1 }, Link::Reconnecting { attempt: 1, retry_in: 0 }, Link::Online] {
            odin_step(progress, state, popup, Event::Link(link));
        }
    }

    #[test]
    fn odin_transport_reconnect_retires_pending_window_and_modal_until_fresh_turn() {
        use client::{Event, LaunchMode, LaunchOutcome};
        let (mut progress, mut state, mut popup, old) = scoped_pending_window(LaunchMode::Aurora);
        progress.record_progress_modal(popup.as_ref(), true);
        odin_reconnect(&mut progress, &mut state, popup.as_ref());
        assert_eq!(state.launch_scope, None);
        assert_eq!(state.launching, None);
        assert_eq!(odin_step(&mut progress, &mut state, popup.as_ref(), odin_login()), StartReceipt::Unmatched);
        assert_eq!(odin_step(&mut progress, &mut state, popup.as_ref(), Event::LaunchEpoch { owner: 7, epoch: 3 }), StartReceipt::Unmatched);
        assert_eq!(progress.for_app(42), Preparation::Pending);
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, old, LaunchOutcome::Started), None);
        assert!(!state.matches_applied_launch_outcome(&old, &LaunchOutcome::Started));
        let late = progress.observe_window_start(&Event::GameStarted { app_id: 42 }, &state, popup.as_ref());
        assert_eq!(late, StartReceipt::Unmatched);
        assert_eq!(retire_verified_start(&mut popup, &mut progress, 42, late), None);
        assert!(popup.is_some());

        // A genuinely new authenticated turn and popup can acquire its own witness.
        popup = Some(LaunchPopup::new(42, "Fresh".into(), 2.0));
        let fresh = begin_scoped_window(&mut progress, &mut state, &mut popup, LaunchMode::Aurora, 3, 4);
        progress.record_progress_modal(popup.as_ref(), true);
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, fresh, LaunchOutcome::Started), Some(false));
        let receipt = odin_step(&mut progress, &mut state, popup.as_ref(), Event::GameStarted { app_id: 42 });
        assert_eq!(receipt, StartReceipt::VerifiedGameWindow);
        assert_eq!(retire_verified_start(&mut popup, &mut progress, 42, receipt), Some(true));
        assert!(popup.is_none());
    }

    #[test]
    fn odin_transport_reconnect_rejects_stale_and_unverified_windows() {
        use client::Event;
        for case in 0..12 {
            let (mut progress, mut state, mut popup) = odin_pending();
            if case != 0 { odin_reconnect(&mut progress, &mut state, popup.as_ref()); }
            let mut login = odin_login();
            match case {
                0 => {} // Plain login, no transport renewal.
                1 => login = Event::LoggedIn { steam_id: 8, account: "fixture".into() },
                2 => login = Event::LoggedIn { steam_id: 7, account: "other".into() },
                3 => login = Event::LoggedIn { steam_id: 7, account: "demo".into() },
                4 => state.playing_revision += 1,
                5 => popup = Some(LaunchPopup::new(42, "Replacement".into(), 1.0)),
                6 => popup = None,
                7 => state.launching = Some(9),
                _ => {
                    let event = match case {
                        8 => Event::GameStopped { app_id: 42 },
                        9 => Event::LoggedOut { reason: "fixture".into() },
                        10 => Event::LoginCancelled,
                        _ => Event::GameLaunching { app_id: 42 },
                    };
                    odin_step(&mut progress, &mut state, popup.as_ref(), event);
                }
            }
            assert_eq!(odin_step(&mut progress, &mut state, popup.as_ref(), login), StartReceipt::Unmatched, "case {case}");
            assert_eq!(odin_step(&mut progress, &mut state, popup.as_ref(), Event::GameStarted { app_id: 42 }),
                StartReceipt::Unmatched, "case {case}");
        }
    }

    #[test]
    fn odin_transport_reconnect_keeps_only_current_playing_generation() {
        use client::Event;
        for case in 0..5 {
            let (mut progress, mut state, mut popup) = odin_pending();
            if case == 1 { popup = None; } // Never verified.
            let receipt = odin_step(&mut progress, &mut state, popup.as_ref(), Event::GameStarted { app_id: 42 });
            let _ = retire_verified_start(&mut popup, &mut progress, 42, receipt);
            match case {
                2 => state.playing_revision += 1,
                3 => state.playing = Some(9),
                4 => { odin_step(&mut progress, &mut state, None, Event::GameStopped { app_id: 42 }); }
                _ => {}
            }
            odin_reconnect(&mut progress, &mut state, None);
            let resumed = odin_step(&mut progress, &mut state, None, odin_login());
            assert_eq!(resumed == StartReceipt::TransportResumed, case == 0, "case {case}");
            assert_eq!(odin_step(&mut progress, &mut state, None, odin_login()), StartReceipt::Unmatched);
        }
    }

    #[test]
    fn verified_window_retires_exact_popup_without_paint_and_consumes_receipt() {
        use client::{Event, LaunchMode};
        for mode in [LaunchMode::Aurora, LaunchMode::NoSteam { reason: "fixture".into() }] {
            for owns in [false, true] {
                let (mut progress, mut state, mut popup) = pending_window(mode.clone());
                progress.record_progress_modal(popup.as_ref(), owns);
                let event = Event::GameStarted { app_id: 42 };
                let receipt = progress.observe_window_start(&event, &state, popup.as_ref());
                assert_eq!(receipt, StartReceipt::VerifiedGameWindow);
                state.apply(&event);
                assert_eq!(retire_verified_start(&mut popup, &mut progress, 42, receipt), Some(owns));
                assert!(popup.is_none());
                let duplicate = progress.observe_window_start(&event, &state, popup.as_ref());
                assert_eq!(duplicate, StartReceipt::Unmatched);
            }
        }
    }

    #[test]
    fn private_window_start_refuses_preparation_external_modes_and_wrong_app() {
        use client::{Event, LaunchMode};
        for mode in [LaunchMode::OfficialSteam { anti_cheat: "fixture".into() }, LaunchMode::HeadlessHost { steam_drm: false }] {
            let (mut progress, state, mut popup) = pending_window(mode);
            let receipt = progress.observe_window_start(&Event::GameStarted { app_id: 42 }, &state, popup.as_ref());
            assert_eq!(receipt, StartReceipt::MatchedExternalStart);
            assert_eq!(retire_verified_start(&mut popup, &mut progress, 42, receipt), None);
            assert!(popup.is_some());
        }
        let (mut progress, mut state, mut popup) = pending_window(LaunchMode::Aurora);
        let event = Event::GameLaunching { app_id: 42 };
        progress.observe_window_start(&event, &state, popup.as_ref());
        state.apply(&event);
        assert_eq!(progress.observe_window_start(&Event::GameStarted { app_id: 42 }, &state, popup.as_ref()), StartReceipt::Unmatched);
        let (mut progress, state, replacement) = pending_window(LaunchMode::Aurora);
        popup = replacement;
        let receipt = progress.observe_window_start(&Event::GameStarted { app_id: 7 }, &state, popup.as_ref());
        assert_eq!(receipt, StartReceipt::Unmatched);
        assert_eq!(retire_verified_start(&mut popup, &mut progress, 7, receipt), None);
        assert_eq!(popup.as_ref().unwrap().app_id, 42);
    }

    #[test]
    fn private_window_start_refuses_same_id_replacement_stale_account_revision_failure_and_cancel() {
        use client::{Event, LaunchMode, LaunchOutcome};
        for change in 0..5 {
            let (mut progress, mut state, mut popup, scope) = scoped_pending_window(LaunchMode::Aurora);
            progress.record_progress_modal(popup.as_ref(), true);
            match change {
                0 => popup = Some(LaunchPopup::new(42, "Replacement".into(), 1.0)),
                1 => state.steam_id = 8,
                2 => state.playing_revision = state.playing_revision.wrapping_add(1),
                3 => popup.as_mut().unwrap().stage = Stage::Failed { message: "fixture".into(), preformatted: false },
                _ => {
                    // A generic service error is not authority to retire this launch.
                    assert_eq!(odin_step(&mut progress, &mut state, popup.as_ref(), Event::Error("unrelated".into())), StartReceipt::Unmatched);
                    assert_eq!(state.launching, Some(42));
                    assert!(progress.window_start.is_some());
                    let wrong = client::LaunchScope { turn: scope.turn + 1, ..scope };
                    assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, wrong, LaunchOutcome::Failed("late".into())), None);
                    assert!(matches!(popup.as_ref().unwrap().stage, Stage::Launching));
                    assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, scope, LaunchOutcome::Failed("fixture".into())), Some(false));
                    assert_eq!(state.launching, None);
                    assert!(matches!(popup.as_ref().unwrap().stage, Stage::Failed { .. }));
                }
            }
            let receipt = progress.observe_window_start(&Event::GameStarted { app_id: 42 }, &state, popup.as_ref());
            assert_eq!(receipt, StartReceipt::Unmatched, "change {change}");
            assert_eq!(retire_verified_start(&mut popup, &mut progress, 42, receipt), None);
            assert!(popup.is_some());
        }
        // A typed cancellation retires only the exact current turn, not a stale one.
        let (mut progress, mut state, mut popup, scope) = scoped_pending_window(LaunchMode::Aurora);
        let wrong = client::LaunchScope { turn: scope.turn + 1, ..scope };
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, wrong, LaunchOutcome::Cancelled), None);
        assert!(popup.is_some());
        assert_eq!(scoped_step(&mut progress, &mut state, &mut popup, scope, LaunchOutcome::Cancelled), Some(true));
        assert!(popup.is_none());
        assert_eq!(progress.observe_window_start(&Event::GameStarted { app_id: 42 }, &state, popup.as_ref()), StartReceipt::Unmatched);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let (mut progress, mut state, popup) = pending_window(LaunchMode::Aurora);
            let event = Event::LaunchCancelled { app_id: 42 };
            progress.observe_window_start(&event, &state, popup.as_ref());
            state.apply(&event);
            assert_eq!(progress.observe_window_start(&Event::GameStarted { app_id: 42 }, &state, popup.as_ref()), StartReceipt::Unmatched);
        }
    }

    #[test]
    fn progress_only_offers_cancel_for_the_current_local_preparation() {
        use client::{Event, LaunchMode, LaunchOutcome, LaunchPhase, LaunchScope};
        let mut progress = LaunchProgress::default();
        let mut state = client::State::default();
        state.apply(&odin_login());
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 2 });
        let mut step = |event| {
            state.apply(&event);
            progress.observe(&event, &state, StartReceipt::Unmatched);
            (progress.for_app(42), progress.for_app(7))
        };
        use Preparation::{Local, Pending, Steam};
        assert_eq!(step(Event::GameLaunching { app_id: 42 }), (Local, Pending));
        assert_eq!(step(Event::SteamHandoffRequested {
            app_id: 42, request_id: 5, reason: "fixture".into(), by_preference: false,
        }), (Pending, Pending));
        for (index, mode) in [LaunchMode::OfficialSteam { anti_cheat: "fixture".into() }, LaunchMode::HeadlessHost { steam_drm: false }].into_iter().enumerate() {
            let begin = LaunchScope { owner: 7, login_epoch: 2, app_id: 42, turn: index as u64 + 1, phase: LaunchPhase::Prepare };
            let spawn = LaunchScope { phase: LaunchPhase::Spawn, ..begin };
            step(Event::LaunchScoped { scope: begin, outcome: LaunchOutcome::Begun });
            step(Event::LaunchScoped { scope: spawn, outcome: LaunchOutcome::Advanced });
            assert_eq!(step(Event::LaunchMode { app_id: 42, mode }), (Steam, Pending));
            assert_eq!(step(Event::GameLaunching { app_id: 42 }), (Steam, Pending));
            assert_eq!(step(Event::GameStopped { app_id: 7 }), (Steam, Pending));
            assert_eq!(step(Event::Error("unrelated".into())), (Steam, Pending));
            let wrong = LaunchScope { login_epoch: 1, ..spawn };
            assert_eq!(step(Event::LaunchScoped { scope: wrong, outcome: LaunchOutcome::Failed("stale".into()) }), (Steam, Pending));
            assert_eq!(step(Event::LaunchScoped { scope: spawn, outcome: LaunchOutcome::Failed("fixture".into()) }), (Pending, Pending));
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
        let mut textures = crate::test_textures::FrameTextures::default();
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
                    textures.finish(&mut out);
                    assert_eq!(out.viewport_output.len(), 1);
                    assert!(out.viewport_output.contains_key(&egui::ViewportId::ROOT));
                    assert!(ctx.memory(|m| m.focused()).is_none());
                }
                let id = egui::Id::unique(("bp-launch-progress", popup.app_id, popup.instance, popup.progress_widget_generation()));
                let card = ctx.memory(|m| m.area_rect(id)).unwrap();
                assert!(card.is_positive() && screen.contains_rect(card), "{card:?}");
            }
        }
    }

    #[test]
    fn w196_gap17_live_template_is_not_inferred_from_captured_game_or_auto() {
        use client::{BindingChoice as C, TemplateChoice as T, BuiltInTemplate as B};
        assert_eq!(gap17_layout_label(&C::Template(T::BuiltIn(B::Gamepad))), Some(t!("Gamepad")));
        assert_ne!(gap17_layout_label(&C::Auto), gap17_layout_label(&C::Template(T::BuiltIn(B::Gamepad))));
        assert_eq!(gap17_layout_label(&C::Template(T::BuiltIn(B::Keyboard))), None);
    }

    fn collect_shapes_and_texts(
        shapes: &[egui::epaint::ClippedShape],
    ) -> (Vec<egui::epaint::RectShape>, Vec<egui::epaint::CircleShape>, Vec<egui::epaint::PathShape>, Vec<String>) {
        let mut rects = Vec::new();
        let mut circles = Vec::new();
        let mut paths = Vec::new();
        let mut texts = Vec::new();
        let mut stack: Vec<&egui::Shape> = shapes.iter().map(|c| &c.shape).collect();
        while let Some(shape) = stack.pop() {
            match shape {
                egui::Shape::Rect(r) => rects.push(r.clone()),
                egui::Shape::Circle(c) => circles.push(*c),
                egui::Shape::Path(p) => paths.push(p.clone()),
                egui::Shape::Text(t) => texts.push(t.galley.job.text.clone()),
                egui::Shape::Vec(v) => stack.extend(v.iter()),
                _ => {}
            }
        }
        (rects, circles, paths, texts)
    }

    // Inspect actual emitted paint commands rather than only comparing a
    // palette enum. This proves the opaque base/clip, not final GPU pixels.
    fn assert_launch_black_viewport(shapes: &[egui::epaint::ClippedShape], screen: egui::Rect) {
        let mut stack: Vec<(&egui::Shape, egui::Rect)> = shapes.iter()
            .map(|shape| (&shape.shape, shape.clip_rect)).collect();
        let mut found = false;
        while let Some((shape, clip)) = stack.pop() {
            match shape {
                egui::Shape::Vec(items) => stack.extend(items.iter().map(|item| (item, clip))),
                egui::Shape::Rect(r) if r.rect.contains_rect(screen) && r.fill.a() > 0 => {
                    assert_eq!(r.fill, Color32::BLACK,
                        "no shared grey/D01 veil may cover the Steam launch viewport");
                    if r.rect == screen && clip.contains_rect(screen) && r.corner_radius == CornerRadius::ZERO {
                        found = true;
                    }
                }
                _ => {}
            }
        }
        assert!(found, "exact opaque #000 viewport with no clipped edges must be painted");
    }

    #[test]
    fn re8_steam_launch_stage_draws_fullscreen_black_spinner_and_abort_footer_with_zero_triangle_a() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font_medium(14.0), w::font_bold(17.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        ctx.data_mut(|d| {
            use crate::bigpicture::steam_skin_switch::ActiveSkin;
            d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1353.5, 761.5));
        let theme = ui::Theme::default();
        let popup = LaunchPopup::new(42, "TUNIC".into(), 1.0);
        let menu_label = i18n::steam_loc_or("#ActionButtonLabelMenu", t!("Menu")).to_uppercase();
        let abort_label = i18n::steam_loc_or("#Button_AbortGame", "Abort Game").to_uppercase();

        let mut early = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(5.999), ..Default::default() },
            |_| {
                assert_eq!(progress_card_scaled(&ctx, &theme, &popup, Preparation::Local,
                    ProgressPresentation { scale: 1.0, reduced_motion: false,
                        focused_action: Some(ProgressAction::Close), glyph_family: GlyphFamily::SteamDeck,
                        swap_face_ink: false }), None);
            },
        );
        textures.finish(&mut early);
        let (_, _, _, early_texts) = collect_shapes_and_texts(&early.shapes);
        assert!(early_texts.iter().all(|s| !s.eq_ignore_ascii_case(&abort_label)));
        let mut frame_time = 6.0;
        for family in [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Keyboard,
        ] {
            let mut last_out = None;
            for _ in 0..2 {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(frame_time), ..Default::default() },
                    |_| {
                        assert_eq!(
                            progress_card_scaled(
                                &ctx,
                                &theme,
                                &popup,
                                Preparation::Local,
                                ProgressPresentation {
                                    scale: 1.0,
                                    reduced_motion: false,
                                    focused_action: Some(ProgressAction::Close),
                                    glyph_family: family,
                                    swap_face_ink: false,
                                },
                            ),
                            None,
                        );
                    },
                );
                textures.finish(&mut out);
                frame_time += 0.016;
                assert_eq!(out.viewport_output.len(), 1);
                assert!(out.viewport_output.contains_key(&egui::ViewportId::ROOT));
                assert!(ctx.memory(|m| m.focused()).is_none());
                last_out = Some(out);
            }
            let out = last_out.unwrap();

            let (rects, circles, paths, texts) = collect_shapes_and_texts(&out.shapes);
            // Exact opaque black covers the entire screen; the shared grey
            // neutral and D01 veil are explicit full-screen negatives.
            assert_launch_black_viewport(&out.shapes, screen);
            // ZERO floating 480px Aurora card surface and ZERO Aurora triangle-A polyline shapes.
            assert!(
                rects.iter().all(|r| r.fill != SteamModalPalette::steam_deck().card_surface),
                "SteamGameMode launch must not paint floating #23262E card"
            );
            assert!(
                paths.iter().all(|p| p.points.len() != 4
                    || p.stroke.color != egui::epaint::ColorMode::Solid(Color32::WHITE)),
                "SteamGameMode launch must not paint Aurora triangle-A polyline mark"
            );
            // Actual ring track is centered in the 140 CSS Medium box
            // in the stage above the BasicFooter. Do not conflate the box
            // with the nontransparent pixels of the unavailable original PNG.
            let track = circles.iter().find(|c| c.radius > 20.0 && c.stroke.width > 1.0)
                .expect("expected centered smooth SteamOS spinner ring track");
            let css_s = chrome::steam_launcher_css_scale(screen, 1.0, ctx.pixels_per_point());
            let footer_h = chrome::standard_launcher_footer_height(screen, css_s);
            let stage = egui::Rect::from_min_max(screen.min, pos2(screen.right(), screen.bottom() - footer_h));
            let layout = steam_launch_spinner_box(stage, css_s).unwrap();
            assert!((layout.width() - 140.0 * css_s).abs() < 0.01
                && (layout.height() - 140.0 * css_s).abs() < 0.01);
            assert!(track.center.distance(layout.center()) < 0.01);
            assert!((track.radius - layout.width() * 0.36).abs() < 0.01);
            assert!(track.radius + track.stroke.width * 0.5 <= layout.width() * 0.5);
            // Bottom .BasicFooter displays [Guide] Menu and [B] Abort Game (#Button_AbortGame),
            // never floating Close / Cancel pill buttons.
            assert!(
                texts.iter().any(|s| s.eq_ignore_ascii_case(&menu_label) || s == &menu_label),
                "expected Menu footer prompt ({menu_label}) in {texts:?}"
            );
            assert!(
                texts.iter().any(|s| s.eq_ignore_ascii_case(&abort_label) || s == &abort_label),
                "expected #Button_AbortGame footer prompt ({abort_label}) in {texts:?}"
            );
            assert!(
                texts.iter().all(|s| s != t!("Close") && s != t!("Cancel")),
                "SteamGameMode launch must not draw legacy Close/Cancel pill labels: {texts:?}"
            );
            if family == GlyphFamily::Keyboard {
                assert!(
                    texts.iter().any(|s| s.eq_ignore_ascii_case("Home")),
                    "keyboard footer must show Home cap: {texts:?}"
                );
                assert!(
                    texts.iter().any(|s| s.eq_ignore_ascii_case("Esc")),
                    "keyboard footer must show Esc cap: {texts:?}"
                );
                assert!(texts.iter().all(|s| s != "STEAM"), "keyboard footer must not hardcode STEAM pill");
            }
        }

        // Reduced motion must hide (not freeze) the official SpinnerLoader.
        let mut reduced_out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {
                let _ = progress_card_scaled(&ctx, &theme, &popup, Preparation::Local,
                    ProgressPresentation { scale: 1.0, reduced_motion: true,
                        focused_action: Some(ProgressAction::Close),
                        glyph_family: GlyphFamily::SteamDeck, swap_face_ink: false });
            });
        textures.finish(&mut reduced_out);
        assert_launch_black_viewport(&reduced_out.shapes, screen);
        let (_, circles, _, _) = collect_shapes_and_texts(&reduced_out.shapes);
        assert!(!circles.iter().any(|c| c.radius > 20.0 && c.stroke.width > 1.0));

        // Non-cancellable launch (Preparation::Steam) hides #Button_AbortGame.
        let mut out_steam = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |_| {
                    let _ = progress_card_scaled(
                        &ctx,
                        &theme,
                        &popup,
                        Preparation::Steam,
                        ProgressPresentation {
                            scale: 1.0,
                            reduced_motion: true,
                            focused_action: Some(ProgressAction::Close),
                            glyph_family: GlyphFamily::SteamDeck,
                            swap_face_ink: false,
                        },
                    );
                },
            );
            textures.finish(&mut out);
            out_steam = Some(out);
        }
        let out_steam = out_steam.unwrap();
        assert_launch_black_viewport(&out_steam.shapes, screen);
        let (_, _, _, steam_texts) = collect_shapes_and_texts(&out_steam.shapes);
        assert!(
            steam_texts.iter().all(|s| !s.eq_ignore_ascii_case(&abort_label)),
            "non-cancellable launch must omit #Button_AbortGame: {steam_texts:?}"
        );

        // Stage::Running hides the spinner (`doneLoading = true`) while keeping dark stage.
        let mut running_popup = LaunchPopup::new(42, "TUNIC".into(), 1.0);
        running_popup.stage = Stage::Running(5.0);
        let mut out_running = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |_| {
                    let _ = progress_card_scaled(
                        &ctx,
                        &theme,
                        &running_popup,
                        Preparation::Local,
                        ProgressPresentation {
                            scale: 1.0,
                            reduced_motion: true,
                            focused_action: Some(ProgressAction::Close),
                            glyph_family: GlyphFamily::SteamDeck,
                            swap_face_ink: false,
                        },
                    );
                },
            );
            textures.finish(&mut out);
            out_running = Some(out);
        }
        let out_running = out_running.unwrap();
        assert_launch_black_viewport(&out_running.shapes, screen);
        let (_, running_circles, _, running_texts) = collect_shapes_and_texts(&out_running.shapes);
        assert!(running_texts.iter().all(|s| !s.eq_ignore_ascii_case(&abort_label)),
            "started game must never advertise Abort Game");
        assert!(
            running_circles.iter().all(|c| c.radius <= 20.0),
            "Stage::Running must hide the centered launch spinner"
        );
    }

    #[test]
    fn w112_steam_launch_medium_box_is_centered_without_boot_clamp() {
        for (stage, css_s) in [
            (egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 720.0)), 1.0),
            (egui::Rect::from_min_size(pos2(17.0, 31.0), vec2(1920.0, 1021.0)), 1.42),
            // Valid small launcher viewport: unlike the old 42% cap, the
            // ordinary CSS box is still 140px when it fits.
            (egui::Rect::from_min_size(pos2(5.0, 9.0), vec2(360.0, 280.0)), 1.0),
        ] {
            let box_rect = steam_launch_spinner_box(stage, css_s).unwrap();
            assert!(box_rect.center().distance(stage.center()) < 0.01);
            assert!((box_rect.width() - 140.0 * css_s).abs() < 0.01);
            assert!((box_rect.height() - 140.0 * css_s).abs() < 0.01);
            assert!(stage.contains_rect(box_rect));
        }
        let tiny = egui::Rect::from_min_size(pos2(10.0, 10.0), vec2(80.0, 60.0));
        assert!(tiny.contains_rect(steam_launch_spinner_box(tiny, 1.0).unwrap()));
        assert!(steam_launch_spinner_box(tiny, f32::NAN).is_none());
    }

    #[test]
    fn w112_started_game_late_b_is_close_even_if_old_local_preparation_lingers() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let popup = LaunchPopup::new(42, "Synthetic game".into(), 1.0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            // A same-AppID running receipt suppresses stale Local prep at
            // the actual fullscreen input/painter caller.
            let prep = steam_launch_preparation(Preparation::Local, popup.app_id, Some(42));
            let abort = steam_launch_abort(&popup, prep, 6.0);
            assert_eq!(abort, SteamLaunchAbort::CloseOnly);
            assert_eq!(handle_steam_launch_input(&ctx, abort, true, Some((0, false, true))),
                Some(ProgressAction::Close));
            // Do not prevent legitimate cancellation of the current prep
            // merely because another game has a running receipt.
            let prep = steam_launch_preparation(Preparation::Local, popup.app_id, Some(7));
            assert_eq!(prep, Preparation::Local);
            assert_eq!(handle_steam_launch_input(&ctx, steam_launch_abort(&popup, prep, 6.0), true, Some((0, false, true))),
                Some(ProgressAction::Cancel));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w112_launch_spinner_reduced_done_occluded_eco_unfocused_policy() {
        use LaunchSpinner::*;
        assert_eq!(launch_spinner_policy(true, false, true, true, false), Animated);
        assert_eq!(launch_spinner_policy(true, false, true, false, false), Static);
        assert_eq!(launch_spinner_policy(true, false, true, true, true), Static);
        assert_eq!(launch_spinner_policy(true, true, true, true, false), Hidden);
        assert_eq!(launch_spinner_policy(false, false, true, true, false), Hidden);
        assert_eq!(launch_spinner_policy(true, false, false, true, false), Hidden);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = egui::Rect::from_min_size(pos2(10.0,10.0), vec2(600.0,400.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(rect);
            assert!(!paint_steamos_launch_spinner(&p, rect, 1.0, 1.0, Hidden));
            assert!(!paint_steamos_launch_spinner(&p, rect, 1.0, 1.0, Static));
            assert!(paint_steamos_launch_spinner(&p, rect, 1.0, 1.0, Animated));
            let offscreen = rect.translate(vec2(2000.0,0.0));
            assert!(!paint_steamos_launch_spinner(&p, offscreen, 1.0, 1.0, Animated));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w112_launch_failure_requires_prior_aligned_buttons_and_fresh_gesture() {
        let mut focus = FailureFocus::default();
        let id = egui::Id::new("failure-instance-a");
        let rect = egui::Rect::from_min_size(pos2(20.0,20.0),vec2(100.0,48.0));
        let buttons = FailureButtonRects { retry: Some(rect), verify: None, close: Some(rect.translate(vec2(120.0,0.0))) };
        // First gate never accepts; actual row identities must agree across
        // consecutive rendered frames, and same-pass/replacement is fail closed.
        assert!(!focus.steam_geometry_stable(10,id,buttons,true,false,true));
        assert!(focus.steam_geometry_stable(11,id,buttons,true,false,true));
        assert!(!focus.steam_geometry_stable(11,id,buttons,true,false,true));
        let shifted = FailureButtonRects { retry: Some(rect.translate(vec2(4.0,0.0))), ..buttons };
        assert!(!focus.steam_geometry_stable(12,id,shifted,true,false,true));
        assert!(focus.steam_geometry_stable(13,id,shifted,true,false,true));
        assert!(!focus.steam_geometry_stable(14,id.with("new"),shifted,true,false,true));
        assert!(!focus.steam_geometry_stable(15,id.with("new"),FailureButtonRects::default(),true,false,true));
        assert!(!focus.steam_geometry_stable(16,id.with("new"),shifted,true,false,false));

        // A blocked held gesture must not cross into the newly ready card.
        assert!(!focus.steam_confirm_allowed(20,false,true,false,true,false));
        assert!(!focus.steam_confirm_allowed(21,true,true,false,true,false));
        assert!(!focus.steam_confirm_allowed(22,true,false,true,true,false));
        assert!(!focus.steam_confirm_allowed(23,true,false,false,false,true));
        assert!(!focus.steam_confirm_allowed(23,true,false,false,false,false));
        assert!(focus.steam_confirm_allowed(24,true,false,false,false,false));
        // Back is immediate and wins even if an A accompanies it.
        assert_eq!(focus.step(25,true,-1,true,true),Some(FailureAction::Close));
    }

    #[test]
    fn w49_family_recheck_has_separate_armed_focus_and_back_wins() {
        let mut focus = FailureFocus::default();
        let read = Some(FailureAction::RecheckFamily);
        assert_eq!(focus.step_secondary(1, false, read, -1, true, false), None);
        assert_eq!(focus.selected, FailureAction::RecheckFamily);
        assert_eq!(focus.step_secondary(2, false, read, 0, true, false), read);
        assert_eq!(focus.step_secondary(3, false, read, 0, true, true), Some(FailureAction::Close));
        // The old read action is not promoted to a Verify or Retry when the
        // offer is retired or replaced while its confirmation edge is held.
        assert_eq!(focus.step_secondary(4, false, Some(FailureAction::Verify), 0, true, false),
            Some(FailureAction::Close));
        assert_eq!(focus.selected, FailureAction::Close);
        assert_eq!(merge_failure_actions(read, Some(FailureAction::Close)), Some(FailureAction::Close));
        assert_eq!(merge_failure_actions(read, Some(FailureAction::Retry)), None);
    }

    #[test]
    fn w49_family_recheck_and_back_are_bounded_on_narrow_translated_card() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let pal = SteamModalPalette::steam_deck();
        let guide = "当前家人正在使用此副本。等待新的占用报告；此请求不能自动启动游戏。 ".repeat(20);
        for scale in [1.0, 1.42, 1.5] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(460.0, 500.0));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {
                let layout = steam_failure_layout_secondary(&ctx, screen, 320.0, scale, scale,
                    false, Some(FailureAction::RecheckFamily), "返回游戏详情", "Fixture", &guide,
                    Some(&guide), &pal, false);
                assert!(layout.offers(FailureAction::RecheckFamily) && layout.offers(FailureAction::Close));
                assert!(!layout.offers(FailureAction::Retry) && !layout.offers(FailureAction::Verify));
                let inner = layout.card.shrink(layout.pad);
                let footer = egui::Rect::from_min_max(pos2(inner.left(), inner.bottom() - layout.footer_h), inner.max);
                assert!(screen.contains_rect(layout.card) && footer.top() > inner.top() + layout.gap);
                assert_eq!(layout.buttons.len(), 2);
                for button in &layout.buttons {
                    assert!(footer.expand(0.01).contains_rect(button.local.translate(footer.min.to_vec2())));
                    assert!(button.local.width() >= button.label.size().x && button.local.height() > button.label.size().y);
                }
                assert!(!layout.buttons[0].local.intersect(layout.buttons[1].local).is_positive());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w45_failure_footer_plans_complete_text_and_hits_at_100_and_150() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let pal = SteamModalPalette::steam_deck();
        let long = "Synthetic recovery guidance with no live game or account. ".repeat(32);
        let label = "Return to the selected game's details and review recovery steps";
        for (size, scale) in [
            (vec2(1280.0, 720.0), 1.0), (vec2(460.0, 500.0), 1.42), (vec2(460.0, 500.0), 1.5),
        ] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {
                let width = (screen.width() - 64.0 * scale).max(1.0).min(540.0 * scale);
                let layout = steam_failure_layout(
                    &ctx, screen, width, scale, scale, true, true, label, "Fixture", &long, Some(&long), &pal, true,
                );
                assert_eq!(layout.buttons.len(), 3);
                let inner = layout.card.shrink(layout.pad);
                let footer = egui::Rect::from_min_max(pos2(inner.left(), inner.bottom() - layout.footer_h), inner.max);
                assert!(footer.top() > inner.top() + layout.gap && screen.contains_rect(layout.card));
                for (index, button) in layout.buttons.iter().enumerate() {
                    let painted = button.local.translate(footer.min.to_vec2());
                    assert!(footer.expand(0.01).contains_rect(painted));
                    assert!(button.local.width() >= button.label.size().x);
                    assert!(button.local.height() > button.label.size().y);
                    assert!(layout.buttons[..index].iter().all(|other| !other.local.intersect(button.local).is_positive()));
                }
                if scale > 1.0 { assert!(layout.buttons[2].label.rows.len() > 1); }
            });
            textures.finish(&mut output);
        }
        let tiny = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(340.0, 185.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(tiny), ..Default::default() }, |_| {
            let layout = steam_failure_layout(
                &ctx, tiny, 240.0, 1.5, 1.5, true, true, "Close", "Fixture", &long, None, &pal, true,
            );
            assert!(layout.offers(FailureAction::Close));
            assert!(!layout.offers(FailureAction::Retry));
            assert!(!layout.offers(FailureAction::Verify));
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w45_failure_reading_reflow_keeps_visit_but_retry_and_new_epoch_retire() {
        let mut focus = FailureFocus::default();
        let id = egui::Id::new(("fixture", 42_u32, 3_u64));
        let failure = id.with("failed");
        let first = focus.steam_read_visit(failure, 10);
        focus.selected = FailureAction::Retry;
        assert_eq!(focus.steam_read_visit(failure, 11), first);
        assert_eq!(focus.selected, FailureAction::Retry);
        let pending = focus.steam_read_visit(id.with("waiting"), 12);
        assert_ne!(first, pending);
        assert_eq!(focus.selected, FailureAction::Close);
        let later = focus.steam_read_visit(failure, 13);
        assert_ne!(first, later, "a repeated failure must not reopen a previous scroll offset");
        assert_ne!(later, focus.steam_read_visit(id.with(4_u64).with("failed"), 14));
    }

    #[test]
    fn w52_long_failure_reflow_reentry_has_independent_read_and_return() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let long="Synthetic reason with explicit recovery guidance. ".repeat(30);
        let mut focus=FailureFocus::default();
        let detail=egui::Id::new(("synthetic-failure",42,1));
        let first=focus.steam_read_visit(detail,10);
        assert!(!focus.steam_read_input_continuous(10,true));
        assert!(focus.steam_read_input_continuous(11,true));
        for scale in [1.0,1.38,2.07] {
            let screen=egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(620.0,600.0));
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|_|{
                let width=(screen.width()-64.0*scale).max(1.0).min(540.0*scale);
                let layout=steam_failure_layout(&ctx,screen,width,scale,scale,true,false,t!("Close"),
                    "Synthetic",&long,Some(&long),&SteamModalPalette::steam_deck(),true);
                let inner=layout.card.shrink(layout.pad);
                let footer=egui::Rect::from_min_max(pos2(inner.left(),inner.bottom()-layout.footer_h),inner.max);
                assert!(footer.top()>inner.top()+layout.gap);
                assert!(layout.offers(FailureAction::Close));
                let keys=failure_keys(&ctx,true,true,(1,true,1),false);
                assert!(keys.scroll.is_some()&&!keys.accept&&keys.direction==0);
                assert_eq!(focus.steam_read_visit(detail,12),first);
                assert_eq!(focus.step_secondary(12,true,None,0,false,true),Some(FailureAction::Close));
            });
            textures.finish(&mut out);
        }
        let next=focus.steam_read_visit(detail.with("new instance"),13);
        assert_ne!(next,first);
        assert!(!focus.steam_read_input_continuous(13,true));
        assert!(focus.steam_read_input_continuous(14,true));
        assert_eq!(focus.selected,FailureAction::Close);
    }

    #[test]
    fn w51_failure_new_read_visit_consumes_first_back_but_next_back_is_immediate() {
        let mut focus = FailureFocus::default();
        let first = egui::Id::new("synthetic-failure");
        focus.steam_read_visit(first, 10);
        assert!(!focus.steam_read_input_continuous(10, false)); // sizing/covered
        assert!(!focus.steam_read_input_continuous(11, true));
        assert!(focus.steam_read_input_continuous(12, true));
        assert_eq!(focus.step_secondary(12, true, None, 0, false, true), Some(FailureAction::Close));
        focus.steam_read_visit(first.with("waiting"), 13);
        assert!(!focus.steam_read_input_continuous(13, true));
        assert!(focus.steam_read_input_continuous(14, true));
        assert!(!focus.steam_read_input_continuous(14, true)); // same-frame replay
        focus.steam_read_visit(first, 15);
        assert!(!focus.steam_read_input_continuous(15, true));
        assert!(!focus.steam_read_input_continuous(16, false));
        assert!(!focus.steam_read_input_continuous(17, true));
        assert!(focus.steam_read_input_continuous(18, true));
    }


    #[test]
    fn m52h_failure_body_contact_retires_neighbor_and_keeps_back() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(850.0, 500.0));
        let mut focus = FailureFocus::default();
        let id = egui::Id::new("m52h-reading");
        let pal = SteamModalPalette::steam_deck();
        let long = "Synthetic permission / offline diagnostic with no live operation. ".repeat(40);
        let mut body = egui::Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
            ..Default::default() }, |_| {
            let layout = steam_failure_layout_secondary(&ctx, screen, 540.0, 1.0, 1.0,
                true, Some(FailureAction::Verify), "Return to game details", "Fixture", &long,
                Some(&long), &pal, true);
            assert!(layout.offers(FailureAction::Retry) && layout.offers(FailureAction::Verify));
            let inner = layout.card.shrink(layout.pad);
            body = egui::Rect::from_min_max(inner.min, pos2(inner.right(),
                inner.bottom() - layout.footer_h - layout.gap));
        });
        textures.finish(&mut out);
        let from = body.center();
        let to = pos2(from.x, body.bottom() + 32.0);
        let edge = |pos, pressed| egui::Event::PointerButton { pos,
            button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let mut frame = |events: Vec<egui::Event>, pad, dismiss, index| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                focused: true, events, ..Default::default() }, |ui| {
                focus.steam_read_visit(id,index);
                focus.steam_read_input_continuous(index,true);
                let mut keys = failure_keys(&ctx,true,true,pad,dismiss);
                if failure_read_pointer_gesture(&ctx,body) {keys.suppress_confirmation_while_reading();}
                let back = focus.step_secondary(index,true,Some(FailureAction::Verify),keys.direction,false,keys.back);
                let (down,released)=ctx.input(|i|(i.pointer.any_down(),i.pointer.any_released()));
                let armed=focus.steam_confirm_allowed(index,!keys.reading_gesture,keys.down,keys.released,down,released);
                let action=merge_failure_actions(back,(armed && keys.accept && keys.direction==0).then_some(focus.selected));
                let mut reader=ui.new_child(egui::UiBuilder::new().max_rect(body)
                    .layout(Layout::top_down(Align::Min)));
                reader.set_clip_rect(body.intersect(ui.clip_rect()));
                egui::ScrollArea::vertical().id_salt(id).max_height(body.height())
                    .auto_shrink([false,false]).show(&mut reader,|ui|{ui.label(&long);});
                result=Some((keys.reading_gesture,focus.selected,action));
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert_eq!(frame(vec![],(0,false,0),false,10).2,None);
        assert_eq!(frame(vec![],(-1,false,0),false,11).1,FailureAction::Verify);
        assert_eq!(frame(vec![egui::Event::PointerMoved(from),edge(from,true)],(0,true,0),false,12),
            (true,FailureAction::Verify,None));
        // Moving an owned reading contact into the footer must not make it a
        // new button gesture or spend a competing A.
        assert_eq!(frame(vec![egui::Event::PointerMoved(to)],(1,true,0),false,13), (true,FailureAction::Verify,None));
        let released=frame(vec![edge(to,false)],(0,true,0),true,14);
        assert_eq!(released.2,Some(FailureAction::Close),"B wins while retiring a reading contact");
        assert_eq!(frame(vec![],(0,false,0),false,15).2,None);
        assert_eq!(frame(vec![],(0,true,0),false,16).2,Some(FailureAction::Verify));
    }

    #[test]
    fn m52h_failure_footer_and_body_share_native_text_scale() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let pal = SteamModalPalette::steam_deck();
        use crate::bigpicture::steam_ui::settings_paint::NATIVE_TEXT_SCALE_KEY;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            let close_label = i18n::tr_for_language(lang, "Close");
            for scale in [1.0_f32,1.42,1.5] {
                let screen=egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(1280.0,720.0));
                let long = if lang == i18n::Lang::English {
                    "Permission denied / offline diagnostic / retry after review\n".repeat(24)
                } else { "\u{6743}\u{9650}\u{4e0d}\u{8db3}\u{ff0c}\u{79bb}\u{7ebf}\u{8be6}\u{60c5}\n".repeat(24) };
                let mut sizes = Vec::new();
                for pct in [100u8,150] {
                    ctx.data_mut(|d|d.insert_temp(egui::Id::unique(NATIVE_TEXT_SCALE_KEY),pct));
                    let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                        let layout=steam_failure_layout_secondary(&ctx,screen,540.0*scale,scale,scale,true,
                            Some(FailureAction::RecheckFamily),close_label,"Fixture",&long,
                            Some(&long),&pal,false);
                        assert!(layout.offers(FailureAction::Close));
                        let inner=layout.card.shrink(layout.pad);
                        let footer=egui::Rect::from_min_max(pos2(inner.left(),inner.bottom()-layout.footer_h),inner.max);
                        let body=egui::Rect::from_min_max(inner.min,pos2(inner.right(),footer.top()-layout.gap));
                        assert!(screen.contains_rect(layout.card) && body.is_positive() && footer.is_positive());
                        for (i,button) in layout.buttons.iter().enumerate() {
                            assert!(footer.expand(0.01).contains_rect(button.local.translate(footer.min.to_vec2())));
                            assert!(button.local.height()>button.label.size().y);
                            assert!(button.local.width()>=button.label.size().x);
                            assert!(layout.buttons[..i].iter().all(|prior| !prior.local.intersect(button.local).is_positive()));
                        }
                        let close=layout.buttons.iter().find(|b| b.action==FailureAction::Close).unwrap();
                        sizes.push(close.label.job.sections[0].format.font_id.size);
                        let _ = ui.interact(footer,egui::Id::new(("m52h-footer",pct)),Sense::hover());
                    });
                    textures.finish(&mut out);
                }
                assert!((sizes[1] - sizes[0]*1.5).abs()<0.01,"actual measured footer glyphs must follow text scale");
            }
        }
    }

    #[test]
    fn w45_failure_reader_does_not_take_covered_input_or_confirm_while_scrolling() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let press = |key| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        };
        let mut output = ctx.run_ui(egui::RawInput {
            events: vec![press(egui::Key::PageDown), press(egui::Key::Enter)], ..Default::default()
        }, |_| {
            let covered = failure_keys(&ctx, false, true, (1, true, 1), true);
            assert!(!covered.accept && !covered.back && covered.scroll.is_none());
            let owned = failure_keys(&ctx, true, true, (0, true, 0), false);
            assert_eq!(owned.scroll, Some((1, true)));
            assert!(!owned.accept && !owned.back);
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w51_failure_vertical_pad_reads_without_confirm_and_short_view_keeps_reason() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let pal = SteamModalPalette::steam_deck();
        for (viewport, scale) in [(vec2(240.0, 180.0), 1.5_f32), (vec2(200.0, 160.0), 1.5)] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, viewport);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {
                let keys = failure_keys(&ctx, true, true, (1, true, -1), false);
                assert_eq!(keys.scroll, Some((-1, false)));
                assert!(keys.reading_gesture && !keys.accept && keys.direction == 0);
                let mut focus = FailureFocus::default();
                assert!(!focus.steam_confirm_allowed(1, !keys.reading_gesture, false, false, true, false));
                assert!(!focus.steam_confirm_allowed(2, true, false, false, false, true));
                assert!(focus.steam_confirm_allowed(3, true, false, false, false, false));
                let long = "Synthetic long reason for offline permission or missing dependency ".repeat(20);
                let layout = steam_failure_layout(&ctx, screen, (540.0 * scale).min(viewport.x - 64.0 * scale),
                    scale, scale, true, true, "Close", "Fixture", &long, None, &pal, true);
                let reading = layout.card.height() - 2.0 * layout.pad - layout.footer_h - layout.gap;
                assert!(layout.offers(FailureAction::Close));
                assert!(reading + 0.01 >= (22.0 * scale).max(20.0), "reason viewport {reading}");
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w127_steam_abort_uses_one_instance_clock_and_consumes_early_back() {
        use SteamLaunchAbort::*;
        let mut slot = Some(LaunchPopup::new(42, "Fixture".into(), 100.0));
        let instance = slot.as_ref().unwrap().instance;
        let popup = slot.as_ref().unwrap();
        assert_eq!(steam_launch_abort(popup, Preparation::Local, 104.999), Delayed);
        assert_eq!(steam_launch_abort(popup, Preparation::Local, 105.0), Enabled);
        assert_eq!(steam_launch_abort(popup, Preparation::Local, f64::NAN), Delayed);
        assert_eq!(steam_launch_abort(popup, Preparation::Steam, 100.0), CloseOnly);
        assert_eq!(steam_launch_abort(popup, Preparation::Pending, 100.0), CloseOnly);
        on_library_launch_sent(&mut slot, true, 42, "Fixture", 104.0);
        let popup = slot.as_ref().unwrap();
        assert_eq!(popup.instance, instance);
        assert_eq!(popup.since, 100.0);
        assert_eq!(steam_launch_abort(popup, Preparation::Local, 105.0), Enabled);
        slot.take();
        on_library_launch_sent(&mut slot, true, 42, "Fixture", 105.0);
        let popup = slot.as_ref().unwrap();
        assert_ne!(popup.instance, instance);
        assert_eq!(steam_launch_abort(popup, Preparation::Local, 105.0), Delayed);
        assert_eq!(steam_launch_abort(popup, Preparation::Local, 110.0), Enabled);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut early = ctx.run_ui(egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape, physical_key: Some(egui::Key::Escape),
                pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        }, |_| {
            assert_eq!(handle_steam_launch_input(&ctx, Delayed, true, Some((0, false, true))), None);
            assert!(!ctx.input(|i| i.key_pressed(egui::Key::Escape)));
            assert_eq!(handle_steam_launch_input(&ctx, Delayed, true, Some((0, false, true))), None);
            assert_eq!(handle_steam_launch_input(&ctx, Enabled, true, Some((0, false, true))), Some(ProgressAction::Cancel));
            assert_eq!(handle_steam_launch_input(&ctx, CloseOnly, true, Some((0, false, true))), Some(ProgressAction::Close));
        });
        textures.finish(&mut early);
    }

    #[test]
    fn w52_app_running_actual_footer_agrees_with_b_at_auto_and_150() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|data|data.insert_temp(egui::Id::unique("aurora_active_skin"),
            crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
        let theme=ui::Theme::default();
        let mut popup=LaunchPopup::new(42,"Synthetic".into(),0.0);
        let screen=egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(1353.5,761.5));
        let close=t!("Close");
        let abort_label=i18n::steam_loc_or("#Button_AbortGame","Abort Game");
        let mut now=0.0;
        for scale in [1.0,1.38,2.07] {
            for (abort,action) in [
                (SteamLaunchAbort::Delayed,None),
                (SteamLaunchAbort::Enabled,Some(ProgressAction::Cancel)),
                (SteamLaunchAbort::Waiting,None),
                (SteamLaunchAbort::Unavailable,Some(ProgressAction::Close)),
                (SteamLaunchAbort::CloseOnly,Some(ProgressAction::Close)),
            ] {
                popup.cancel_request=if abort==SteamLaunchAbort::Waiting{CancelRequest::Sent(now)}else{CancelRequest::Idle};
                let mut actual=None;
                for _ in 0..2 {
                    now+=0.1;
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(now),..Default::default()},|_|{
                        assert_eq!(handle_steam_launch_input(&ctx,abort,true,Some((0,false,true))),action);
                        assert_eq!(progress_card_scaled_with_abort(&ctx,&theme,&popup,Preparation::Local,
                            Some(abort),(true,None),false,ProgressPresentation{scale,reduced_motion:true,
                                focused_action:Some(ProgressAction::Close),glyph_family:GlyphFamily::SteamDeck,
                                swap_face_ink:false}),None);
                    });
                    textures.finish(&mut out);
                    actual=Some(out);
                }
                let (_,_,_,texts)=collect_shapes_and_texts(&actual.unwrap().shapes);
                let has=|label:&str|texts.iter().any(|text|text.eq_ignore_ascii_case(label));
                assert_eq!(has(close),action==Some(ProgressAction::Close));
                assert_eq!(has(abort_label.as_str()),action==Some(ProgressAction::Cancel));
            }
        }
    }

    #[test]
    fn w53_steam_abort_held_back_cannot_dismiss_later_close_or_replay() {
        use SteamLaunchAbort::*;
        use egui::{Event, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut step = |abort, pressed, repeat, pad_back, expected| {
            let mut out = ctx.run_ui(egui::RawInput {
                events: vec![Event::Key {
                    key: Key::Escape, physical_key: Some(Key::Escape),
                    pressed, repeat, modifiers: Modifiers::NONE,
                }],
                focused: true,
                ..Default::default()
            }, |_| {
                assert_eq!(handle_steam_launch_input(&ctx, abort, true, Some((0,false,pad_back))), expected);
                assert!(!ctx.input(|i| i.key_pressed(Key::Escape)), "the edge must not leak to the next UI");
            });
            textures.finish(&mut out);
        };
        step(Enabled, true, false, false, Some(ProgressAction::Cancel));
        step(Waiting, true, true, true, None);
        // In the next interactive state the old held Escape is still
        // consumed but cannot stand in for a real new Back.
        step(CloseOnly, true, true, false, None);
        step(CloseOnly, false, false, false, None);
        step(CloseOnly, true, false, false, Some(ProgressAction::Close));
    }

    #[test]
    fn re8_steam_launch_b_and_escape_cancel_local_launch_cleanly() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        // Gamepad B cancels when can_cancel == true, closes when false.
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            assert_eq!(handle_steam_launch_input(&ctx, SteamLaunchAbort::Enabled, true, Some((0, false, true))), Some(ProgressAction::Cancel));
            assert_eq!(handle_steam_launch_input(&ctx, SteamLaunchAbort::CloseOnly, true, Some((0, false, true))), Some(ProgressAction::Close));
            // Confirm (A) and directional inputs never accidentally cancel or dismiss.
            assert_eq!(handle_steam_launch_input(&ctx, SteamLaunchAbort::Enabled, true, Some((1, true, false))), None);
            assert_eq!(handle_steam_launch_input(&ctx, SteamLaunchAbort::Enabled, false, Some((0, false, true))), None);
        });
        textures.finish(&mut out);

        // Keyboard Escape cancels local launch cleanly.
        let esc_input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: Some(egui::Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(esc_input, |_| {
            assert_eq!(handle_steam_launch_input(&ctx, SteamLaunchAbort::Enabled, true, Some((0, false, false))), Some(ProgressAction::Cancel));
        });
        textures.finish(&mut out);

        // Keyboard Enter is consumed without triggering cancel/close.
        let enter_input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: Some(egui::Key::Enter),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(enter_input, |_| {
            assert_eq!(handle_steam_launch_input(&ctx, SteamLaunchAbort::Enabled, true, Some((0, false, false))), None);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn re8_steam_failure_modal_uses_d01_backdrop_23262e_card_and_white_focus_button() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let _backdrop = modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let pal = SteamModalPalette::steam_deck();
        let card = egui::Rect::from_center_size(screen.center(), vec2(528.0, 200.0));
        let mut last_out = None;
        let mut reviewed = false;
        // Include the sizing and entrance passes, then inspect the stable
        // presentation after the 500ms animation and its review barrier.
        for now in [1.0, 1.1, 1.35, 1.7, 1.8, 1.9] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() },
                |_| {
                    let (_, _, ready, _) = show_steam_d01_failure_modal(
                        &ctx,
                        egui::Id::unique("re8-test-failure"),
                        egui::Id::new("re8-test-failure-content"),
                        screen,
                        card,
                        1.0,
                        true,
                        true,
                        |ui, shown, _, _| {
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(shown.shrink(24.0)));
                            let _ = steam_pill_button(&mut child, &pal, t!("Close"), false, true, true, 1.0);
                        },
                    );
                    if now == 1.0 { assert!(!ready, "sizing pass cannot authorize input"); }
                    reviewed = ready;
                },
            );
            textures.finish(&mut out);
            last_out = Some(out);
        }
        assert!(reviewed, "the visible launch failure card must eventually accept fresh input");
        let out = last_out.unwrap();
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            egui::Shape::Callback(cb) if cb.rect == screen
                && cb.callback.is::<eframe::egui_glow::CallbackFn>())).count(), 1);
        let (rects, _, _, _) = collect_shapes_and_texts(&out.shapes);
        // D01 rgba(0,0,0,0.85) backdrop veil.
        assert!(
            rects.iter().any(|r| r.fill == Color32::from_black_alpha(217)
                && (r.rect.width() - screen.width()).abs() < 1.0),
            "expected D01 rgba(0,0,0,0.85) backdrop"
        );
        // The opaque launch-stage base must never replace the D01 veil.
        assert!(rects.iter().all(|r| r.fill != Color32::BLACK || !r.rect.contains_rect(screen)));
        // GamepadDialogContent (sp.css:19,114,376,533) uses #23262E on
        // the 2px border and #0E141B for the interior of the same card.
        assert!(
            rects.iter().any(|r| r.rect == card && r.fill == Color32::from_rgb(0x0e, 0x14, 0x1b)
                && r.corner_radius == CornerRadius::same(2)),
            "expected #0E141B D01 surface on the measured card"
        );
        assert!(
            rects.iter().any(|r| r.rect == card
                && r.stroke == Stroke::new(2.0, Color32::from_rgb(0x23, 0x26, 0x2e))
                && r.stroke_kind == egui::StrokeKind::Inside
                && r.corner_radius == CornerRadius::same(2)),
            "expected crisp #23262E D01 border with 2px corners"
        );
        // Focused button uses pure #FFFFFF fill and zero Aurora cyan ring.
        assert!(
            rects.iter().any(|r| r.fill == Color32::WHITE && r.corner_radius == CornerRadius::same(2)),
            "expected SteamOS #FFFFFF focused button"
        );
        assert!(
            rects.iter().all(|r| r.stroke.color != pal.accent_blue),
            "SteamGameMode failure modal must emit zero blue/cyan focus ring"
        );
    }

    #[test]
    fn re8_aurora_default_launch_card_remains_intact() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font_medium(14.0), w::font_bold(17.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        ctx.data_mut(|d| {
            use crate::bigpicture::steam_skin_switch::ActiveSkin;
            d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault);
        });
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = ui::Theme::default();
        let popup = LaunchPopup::new(42, "TUNIC".into(), 1.0);
        let mut last_out = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |_| {
                    assert_eq!(progress_card(&ctx, &theme, &popup, Preparation::Local), None);
                },
            );
            textures.finish(&mut out);
            last_out = Some(out);
        }
        let (rects, _, _, texts) = collect_shapes_and_texts(&last_out.unwrap().shapes);
        // AuroraDefault keeps its existing floating card, neither a full-
        // screen neutral grey nor a black fullscreen Steam launch base.
        assert!(rects.iter().all(|r| r.fill != Color32::BLACK || !r.rect.contains_rect(screen)));
        // Legacy Close/Cancel pills remain present.
        assert!(
            rects.iter().all(|r| r.fill != Color32::from_rgb(0x0e, 0x14, 0x1b)
                || r.rect.width() < screen.width() - 10.0),
            "AuroraDefault must keep its floating card instead of full-screen SteamOS stage"
        );
        assert!(texts.iter().any(|s| s == t!("Close")));
        assert!(texts.iter().any(|s| s == t!("Cancel")));
        assert!(texts.iter().any(|s| s == t!("Preparing to launch…")));
    }

    fn m47f_legacy_failure_frame(
        ctx: &egui::Context, focus: &mut FailureFocus, events: Vec<egui::Event>,
        pad: (i8, bool, i8), back: bool,
    ) -> Option<FailureAction> {
        let mut action = None;
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            let keys = failure_keys(ctx, true, false, pad, back);
            action = legacy_failure_key_action(focus, ctx.cumulative_frame_nr(), true, None, keys, pad.1, false);
        });
        crate::test_textures::finish_frame(ctx, &mut output);
        action
    }

    fn m47f_launch_failure_key(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn m47f_legacy_failure_navigation_and_ok_do_not_start_in_same_frame() {
        use FailureAction::{Close, Retry};
        let ctx = egui::Context::default();
        let mut focus = FailureFocus::default();
        let mut apply = |keys, pad, back| m47f_legacy_failure_frame(&ctx, &mut focus, keys, pad, back);
        assert_eq!(apply(vec![], (0, false, 0), false), None);
        assert_eq!(apply(vec![], (-1, true, 0), false), None,
            "the Close confirmation must not launch when direction selects Retry in the same batch");
        assert_eq!(apply(vec![], (0, true, 0), false), Some(Retry), "fresh A on Retry is still accepted");
        assert_eq!(apply(vec![], (0, true, 0), true), Some(Close), "B wins over A on Retry");
    }

    #[test]
    fn m47f_legacy_failure_held_ok_needs_a_new_press_to_retry() {
        use egui::Key::{ArrowLeft, Enter};
        use FailureAction::Retry;
        let ctx = egui::Context::default();
        let mut focus = FailureFocus::default();
        let key = m47f_launch_failure_key;
        let mut apply = |events| m47f_legacy_failure_frame(&ctx, &mut focus, events, (0, false, 0), false);
        assert_eq!(apply(vec![key(Enter, true)]), None, "opening frame consumes affirmative input");
        assert_eq!(apply(vec![key(ArrowLeft, true)]), None, "navigation selects Retry");
        assert_eq!(apply(vec![key(Enter, true)]), None, "a repeated Enter from the opener cannot launch");
        assert_eq!(apply(vec![key(Enter, false)]), None, "release is not Retry");
        assert_eq!(apply(vec![key(Enter, true)]), Some(Retry), "a fresh Enter on Retry still works");
    }

    #[test]
    fn w37_failure_retry_dispatches_only_current_play_not_stop_or_install() {
        use crate::builtin::library::MainAction::{Install, Play, Running, Syncing, Update};
        assert!(retry_context_clear(7, None, None));
        assert!(!retry_context_clear(0, None, None));
        assert!(!retry_context_clear(7, Some(7), None));
        assert!(!retry_context_clear(7, None, Some(9)));
        let mut launches = 0;
        for action in [Running, Install, Update, Syncing] {
            assert!(!run_retry_if_playable(true, action, || launches += 1));
        }
        assert!(run_retry_if_playable(false, Play, || launches += 1));
        assert_eq!(launches, 0);
        assert!(run_retry_if_playable(true, Play, || launches += 1));
        assert_eq!(launches, 1);
    }

    #[test]
    fn w37_failure_defaults_close_and_explicit_retry_is_single_use() {
        use FailureAction::{Close, Retry};
        let mut focus = FailureFocus::default();
        assert_eq!(focus.step(1, true, 0, true, false), None);
        assert_eq!(focus.step(2, true, 0, true, false), Some(Close));
        assert_eq!(focus.step(3, true, -1, false, false), None);
        assert_eq!(focus.step(4, true, 0, true, false), Some(Retry));
        assert_eq!(focus.step(5, true, 0, false, false), None);
        assert_eq!(focus.step(6, true, 0, true, true), Some(Close));
        assert_eq!(focus.step(7, false, -1, true, false), Some(Close));
        assert_eq!(focus.step(8, true, -1, false, false), None);
        assert_eq!(focus.step(9, true, 1, true, false), Some(Close));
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
        use LaunchDismissNotice::*;
        let accepted = "Game launch cancelled.";
        let dispatched = "Launch cancelled. Close any open game window before trying again.";
        let expired = "Launch request expired or already handled.";
        assert_eq!(launch_dismiss_notice(accepted), Some(Cancelled));
        assert_eq!(launch_dismiss_notice(dispatched), Some(CancelledPending));
        assert_eq!(launch_dismiss_notice(expired), Some(Expired));
        // B already removed the exact Steam stage; a late error for that
        // request cannot close a replacement. Ordinary legacy paths still
        // retain their prior dismissal, and true expiry still dismisses.
        assert!(!should_dismiss_for_notice(true, accepted));
        assert!(!should_dismiss_for_notice(true, dispatched));
        assert!(!should_dismiss_for_notice(true, expired));
        assert!(should_dismiss_for_notice(false, accepted));
        assert!(should_dismiss_for_notice(false, dispatched));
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
        let (safe_head, safe_guide) = format_launch_failure_copy(&offline_en, false);
        let safe_guide = safe_guide.expect("discarded raw text cannot suppress visible recovery");
        assert!(!safe_head.contains(&safe_guide));
        assert!(safe_guide.to_ascii_lowercase().contains("reconnect"));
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
                assert_eq!(head, client::offline_launch_prompt("").full_message());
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

    #[test]
    fn w106_steam_pill_button_focused_uses_2px_white_fill_and_zero_blue_ring() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let pal = SteamModalPalette::steam_deck();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 120.0));
        for danger in [false, true] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let _ = steam_pill_button(ui, &pal, "Close", danger, true, true, 1.0);
                },
            );
            textures.with_frame(&mut out, |_, out| {
                let mut rects = Vec::new();
                // The layout uses Color32::PLACEHOLDER deliberately; Painter::galley
                // supplies the semantic ink as TextShape.fallback_color. Measure the
                // real tessellated Close glyphs, not the placeholder layout sections
                // (nor unrelated text). This also detects wrong effective overrides.
                let mut label_shapes = Vec::new();
                // Carry the original clipped host through nested vectors, as the
                // tessellator does: its clip is already in post-transform space.
                let mut stack: Vec<_> = out.shapes.iter().map(|c| (c, &c.shape)).collect();
                while let Some((source, shape)) = stack.pop() {
                    match shape {
                        egui::Shape::Rect(r) => rects.push(r.clone()),
                        egui::Shape::Text(t) if t.galley.job.text == "Close" => {
                            assert!(t.galley.rows.iter().any(|r| !r.visuals.glyph_vertex_range.is_empty()),
                                "the focused button must actually lay out visible label glyphs");
                            let mut clipped = (*source).clone();
                            clipped.shape = shape.clone();
                            label_shapes.push(clipped);
                        }
                        egui::Shape::Vec(v) => stack.extend(v.iter().map(|s| (source, s))),
                        _ => {}
                    }
                }
                assert_eq!(label_shapes.len(), 1, "one focused button label (danger={danger})");
                let mut text_colors = Vec::new();
                for clipped in ctx.tessellate(label_shapes, out.pixels_per_point) {
                    if let egui::epaint::Primitive::Mesh(mesh) = clipped.primitive {
                        text_colors.extend(mesh.vertices.iter().map(|v| v.color));
                    }
                }
                assert!(
                    rects.iter().any(|r| r.fill == Color32::WHITE && r.corner_radius == CornerRadius::same(2)),
                    "focused SteamGameMode button must paint CornerRadius::same(2) + Color32::WHITE fill (danger={danger})"
                );
                assert!(
                    rects.iter().all(|r| r.stroke.color != pal.accent_blue && r.stroke.width == 0.0),
                    "focused SteamGameMode button must emit zero blue/outer focus ring strokes (danger={danger}): {rects:?}"
                );
                assert!(
                    !text_colors.is_empty() && text_colors.iter().all(|c| *c == Color32::from_rgb(0x0e, 0x14, 0x1b)),
                    "focused SteamGameMode button's actual tessellated label must use #0E141B dark ink (danger={danger}): {text_colors:?}"
                );
            });
        }
    }
}
