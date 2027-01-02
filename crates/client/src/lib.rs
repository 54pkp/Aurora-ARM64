//! The Steam client "engine". It runs on a tokio runtime and talks to the rest
//! of the app through two plain message types:
//!
//! - [`Command`]: what the UI (or an extension) asks for.
//! - [`Event`]: what happened. Every event goes to one [`Sink`] callback; the
//!   desktop app fans it out to the UI state and to all extensions.
//!
//! [`State`] is a ready-made reducer that folds events into a snapshot the UI
//! can render, so extensions see exactly the same data as built-in pages.

pub mod download;
pub mod peer_content;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_install_finish;
pub mod feed;
pub mod workshop;
pub mod hub;
pub mod read_cache;
pub mod ingame;
pub mod ipc;
mod invite_receipt;
pub use invite_receipt::{LobbyInviteOffer, LobbyInvitePending, LobbyInviteRequest, LobbyInviteResult, LobbyInviteStatus};
pub mod text_request;
pub use launch::STANDALONE_ARM;
pub use launch::armada_session;
pub use launch::odin_sway_direct_resolution;
pub use launch::{managed_render_policy, managed_resolution_status, managed_resolution_request, ManagedResolutionStatus, ManagedResolutionLimit, verify_managed_launch_process};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use launch::{observe_managed_render_launch, begin_managed_resolution_observation, ManagedResolutionObserver};
pub use launch::device_emulation;

#[cfg(test)]
#[test]
fn w21_managed_render_exports_retain_exact_scope_contract() {
    let policy: fn(u64, u64, model::AppId, u64, u32, u64) -> Option<(bool, bool)> =
        crate::managed_render_policy;
    // A zero-scope synthetic request can never select an active launch ticket.
    assert_eq!(policy(0, 0, 0, 0, 0, 0), None);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let _: fn((u64, u64, Option<model::AppId>, u64), &crate::State, &crate::Event, bool, bool) =
        crate::observe_managed_render_launch;
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use launch::{compatibility_build, odin_display, previous_shortcut_prefix};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod odin_uri;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod odin_storage;
#[cfg(target_os="linux")]
pub mod odin_turnip;
mod launch;
#[cfg(not(windows))]
pub mod shaders;
mod installscript;
pub mod market;
pub mod profile_edit;
pub mod social;
pub mod showcases;
pub mod profile_page;
pub mod cloud;
pub mod compat;
pub mod reviews;
pub mod discovery;
pub mod store_recs;
pub mod rich_presence;
pub mod wishlist;
pub mod wishlist_categories;
pub mod collections;
pub mod regions;
pub mod a2s;
pub mod game_language;
pub mod game_ugc;
pub mod game_inventory;
pub mod game_servers;
mod input_config;
pub mod account;
pub mod family;
pub mod chat_delivery;
pub mod friend_history_cursor;
pub mod chat_policy;
pub mod chat_groups;
mod friend_groups;
pub use friend_groups::{FriendGroup, FriendGroupsReceipt, FriendGroupsSnapshot};
// MIT SteamInRust contributors (2026); source SteamInRust-MIT-voice@0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8.
pub mod voice;
mod chat_attachments;
mod notify;
mod notification_receipt;
pub mod pads;
pub(crate) mod vpad;

/// One HTTP client for plain requests (one connection pool and TLS setup,
/// instead of a new client per request).
pub(crate) fn http() -> reqwest::Client {
    static HTTP: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(reqwest::Client::new);
    HTTP.clone()
}
pub mod offline;
pub mod perf_profile;
pub mod support;
mod pics;
pub mod session;
mod network_privacy;
pub use network_privacy::publish_steam_networking_share_ip;
pub mod state;
pub mod store;

pub use auth::Guard;
pub use input_config::community::{CurrentControllerLookup, CurrentControllerPreview, CurrentControllerPreviewResult,
    CurrentControllerSource, CurrentControllerStatus, CurrentControllerVisit};
pub use input_config::current::CurrentReadError;
pub use input_config::{
    ActionSetSummary, BindingChoice, BindingOption, BindingOrigin, BuiltInTemplate, CommunityCursor, CommunityQuery, CommunitySort, CommunityLayout,
    CommunityDownload, CommunityPage, Control, InputConfigReport, LayoutDocument, LayoutId, LayoutRequest, Output, TemplateChoice,
    TemplateFileName, app_binding, app_bindings, binding_document, controller_key_name,
    inspect_local as inspect_input_config_local,
    managed_bindings_dir, managed_options, parse_vdf_summary, player_config_dir, read_layout, save_custom_layout,
    select_saved_custom_checked, set_app_binding, set_app_bindings,
};
pub use pads::{
    ConnectedPadSummary, ConnectionKind, ControllerFamily, ControllerSettings, DetectedController, DetectionSnapshot,
    FamilyToggles, HapticSide, TouchpadHaptic, LauncherPadFrame, LauncherPadSample, LiveInput, PadCalibration, SteamInputDecision, TouchpadFinger,
    app_controller, connected_summary as connected_pad_summary, effective_controller_override, poll_ui as poll_controllers,
    refresh_ui as refresh_controllers, resolve_steam_input, set_app_controller, set_app_controllers,
    set_settings as set_controller_settings, settings as controller_settings, subscribe_launcher_pads,
    trigger_touchpad_haptic, trigger_test_rumble, virtual_pad_available, virtual_pad_backend, virtual_pad_hint,
};
pub use launch::{LaunchArgs, LaunchMode, STEAM_DRM, HandoffFailureKind, HANDOFF_IMMEDIATE_CRASH_SECS, classify_handoff_failure, handoff_failure_notice, handoff_failure_notice_zh, diagnose_ordinary_launch_error, offline_launch_prompt, localized_launch_guidance_zh, stale_compat_preference_prompt, reset_compat_preference, acknowledge_anti_cheat, app_overlay_enabled, mode as launch_mode, mode_cached as launch_mode_cached, mode_peek as launch_mode_peek, overlay_enabled, proton_builds, proton_override, app_proton, app_protons, default_proton, native_build, NATIVE, DEFAULT_PROTON, non_steam_compat_data, runtime_config, safe_connect_args, set_app_overlay, set_app_proton, try_set_app_proton, set_app_protons, set_anti_cheat_acknowledged, set_overlay_disabled_apps, set_overlay_enabled, set_overlay_hotkeys, set_prefer_official as launch_through_steam, set_proton_override, set_steam_setting, steam_setting, steam_settings_locked, steamclient_dll_for_app, SteamSetting, apply_steam_prefs, gameplay_downloads, set_gameplay_downloads, spawn_non_steam, format_missing_compat_tool, missing_compat_tool_name};
pub use launch::runtime_config::OrdinaryLaunchFault;
pub use state::State;
pub use session::compatibility_feedback;
pub use session::friend_request::{FriendRequestAction, FriendRequestDecision, FriendRequestReceipt,
    FriendRequestRoster, FriendRequestStatus, FriendRequestWitness};

impl State {
    /// Both game Properties and Detail use an ephemeral, per-presentation inbox.
    /// Keep the View only while this exact page is open. Dispatch the returned
    /// read once; poll its private typed events with the current State and app.
    pub fn open_compatibility_feedback(&self, app: AppId) -> Option<(compatibility_feedback::View, Command)> {
        compatibility_feedback::View::open(self, app)
    }
}
pub use session::beta_access::{AppBetaReceipt, AppBetaRequest, AppBetaResult};
#[doc(hidden)]
pub use wishlist_categories::WishlistCategoryRequest;
pub use wishlist_categories::{
    WishlistCategory, WishlistCategoryEdit, WishlistCategoryError, WishlistCategoryReadout,
    WishlistCategoryResult, WishlistCategorySnapshot, WishlistCategoryWatch,
};
#[doc(hidden)]
pub use session::notifications::NotificationPreferencesRequest;
pub use session::notifications::{
    NotificationDelivery, NotificationPopupProof, NotificationPreference, NotificationPreferenceResult,
    NotificationPreferencesError, NotificationPreferencesSnapshot, NotificationPreferencesState,
    ConfirmedEmailOptionChange, EmailOption, EmailOptionsAvailability, EmailOptionsError,
    EmailOptionsResult, EmailOptionsSnapshot, EmailOptionsState, EmailOptionsWatch,
};
#[doc(hidden)]
pub use session::private_apps::PrivateAppRequest;
pub use session::private_apps::{
    ConfirmedPrivateAppIntent, PrivateAppActorError, PrivateAppChangeResult,
    PrivateAppReadback, PrivateAppViewState, PrivateAppWatch,
};
pub use store::SavedAccount;

use model::{
    AppId, ChatGroup, ChatGroupMember, ChatMessage, ChatRoomChannel, ChatRoomId, GroupBanInfo, GroupChatId, GroupInviteInfo, GroupInviteLink,
    GroupInviteRef, GroupMessage, OwnedApp, Persona, PersonaState, ProfileInfo, Relationship, SteamId,
};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

// A fresh Online event after an observed loss for the SAME account is the
// authority for a bounded sweep. Ordinary startup, ticks and error strings
// never grant it. Only tickets from the observed batch can be consumed.
#[derive(Default)]
pub struct ReconnectSweep {
    last: Option<(u64, crate::Link)>,
    offline: Option<u64>,
    online: Option<u64>,
    generation: Option<u64>,
    in_flight: Option<(model::AppId, u64)>,
    pending: std::collections::VecDeque<u64>,
    issued: std::collections::BTreeSet<u64>,
    // Both sets are subsets of the already bounded, issued reconnect batch.
    // An ordinary HeldDownloads snapshot never settles an issue.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    awaiting: std::collections::BTreeMap<u64, HeldReconnectAttempt>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    deferred: std::collections::BTreeMap<u64, HeldReconnectAttempt>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    last_check: Option<std::time::Instant>,
}

impl ReconnectSweep {
    pub fn link(&mut self, owner: u64, link: crate::Link, worker: Option<(model::AppId, u64)>,
        generation: Option<u64>, snapshot: impl IntoIterator<Item = u64>) {
        use crate::Link;
        let previous = self.last.filter(|(id, _)| *id == owner).map(|(_, link)| link);
        match (previous, link) {
            (Some(Link::Online), Link::Reconnecting { .. }) if owner != 0 => {
                *self = Self { offline: Some(owner), in_flight: worker, ..Self::default() };
            }
            (Some(Link::Reconnecting { .. }), Link::Online)
                if owner != 0 && self.offline == Some(owner) && generation.is_some() => {
                self.offline = None;
                self.online = Some(owner);
                self.generation = generation;
                for key in snapshot { self.remember(key); }
            }
            (Some(Link::Reconnecting { .. }), Link::Reconnecting { .. })
            | (Some(Link::Online), Link::Online) if owner != 0 => {}
            _ => *self = Self::default(),
        }
        self.last = (owner != 0).then_some((owner, link));
    }

    pub fn late(&mut self, worker: Option<(model::AppId, u64)>,
        lookup: impl FnOnce((model::AppId, u64)) -> Option<u64>) {
        if let Some(original) = self.in_flight {
            if let Some(key) = lookup(original) {
                self.remember(key);
                self.in_flight = None;
            } else if worker != Some(original) {
                self.in_flight = None;
            }
        }
    }

    fn remember(&mut self, ticket: u64) {
        if !self.issued.contains(&ticket) && !self.pending.contains(&ticket) { self.pending.push_back(ticket); }
    }

    pub fn logged_in(&mut self, owner:u64, generation:Option<u64>) {
        if owner==0 || self.last!=Some((owner,crate::Link::Online)) || self.online!=Some(owner)
            || self.generation.is_none() || self.generation!=generation { *self=Self::default(); }
    }

    fn next_ticket(&mut self, admitted:impl Fn(u64)->bool)->Option<u64> {
        while let Some(ticket)=self.pending.pop_front() {
            if admitted(ticket)&&self.issued.insert(ticket){return Some(ticket);}
        }
        None
    }
}



/// A sweep issues only a capability already present in its observed offline/online
/// batch. Its retry additionally carries the actor's next real half-open interval.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldReconnectAttempt {
    owner: SteamId,
    login: u64,
    generation: u64,
    visit: u64,
    ticket: u64,
    reopening: Option<download::HeldReopening>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldReconnectOutcome {
    /// Includes successful commits and non-window failures. Neither can retry.
    Settled,
    WindowNotCommitted(download::HeldReopening),
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ReconnectSweep {
    pub fn last_owner(&self) -> Option<SteamId> { self.last.map(|(id, _)| id) }

    pub fn active(&self) -> Option<(SteamId, u64)> { Some((self.online?, self.generation?)) }

    pub fn may_poll(&mut self, now: std::time::Instant) -> bool {
        if self.pending.is_empty() && self.deferred.is_empty() {
            if self.in_flight.is_none() && self.awaiting.is_empty() {
                self.online = None;
                self.generation = None;
            }
            return false;
        }
        if self.last_check.is_some_and(|t| now.saturating_duration_since(t).as_secs() < 5) { return false; }
        self.last_check = Some(now);
        true
    }

    pub fn prune_issues(&mut self, owner: SteamId, login: u64, visit: u64, valid: impl Fn(u64) -> bool) {
        let batch = self.active();
        let current = |a: &HeldReconnectAttempt| batch == Some((a.owner, a.generation))
            && (a.owner, a.login, a.visit) == (owner, login, visit) && valid(a.ticket);
        self.awaiting.retain(|_, a| current(a));
        self.deferred.retain(|_, a| current(a));
    }

    pub fn receive(&mut self, issue: HeldReconnectAttempt, result: HeldReconnectOutcome) {
        if self.active() != Some((issue.owner, issue.generation))
            || self.awaiting.get(&issue.ticket) != Some(&issue) { return; }
        self.awaiting.remove(&issue.ticket);
        if let (None, HeldReconnectOutcome::WindowNotCommitted(window)) = (issue.reopening, result) {
            self.deferred.insert(issue.ticket, HeldReconnectAttempt { reopening: Some(window), ..issue });
        }
    }

    pub fn issue(&mut self, owner: SteamId, login: u64, visit: u64, valid: impl Fn(u64) -> bool,
        phase: impl Fn(download::HeldReopening) -> download::HeldReopeningPhase) -> Option<HeldReconnectAttempt> {
        let (batch_owner, generation) = self.active()?;
        if batch_owner != owner || owner == 0 || login == 0 { return None; }
        self.prune_issues(owner, login, visit, &valid);
        let mut replay = None;
        self.deferred.retain(|_, a| match a.reopening.map(&phase) {
            Some(download::HeldReopeningPhase::Waiting) => true,
            Some(download::HeldReopeningPhase::Open) if replay.is_none() => { replay = Some(*a); false }
            Some(download::HeldReopeningPhase::Open) => true,
            _ => false,
        });
        let issue = replay.or_else(|| self.next_ticket(valid).map(|ticket|
            HeldReconnectAttempt { owner, login, generation, visit, ticket, reopening: None }))?;
        self.awaiting.insert(issue.ticket, issue);
        Some(issue)
    }
}

#[cfg(test)]
mod reconnect_sweep_origin_tests {
    use super::*;
    #[test]
    fn wave33_network_sweep_requires_an_observed_same_account_edge_and_deduplicates() {
        let mut sweep = ReconnectSweep::default();
        use crate::Link;
        let loss = Link::Reconnecting { attempt: 1, retry_in: 2 };
        sweep.link(9, Link::Online, None, None, []);
        assert_eq!(sweep.online, None); // Ordinary startup must not resume held content.
        sweep.link(9, loss, Some((17, 31)), None, []);
        sweep.link(9, loss, None, None, []); // Keep the original worker.
        sweep.link(8, Link::Online, None, Some(51), [13]);
        assert_eq!(sweep.online, None);
        sweep.link(9, Link::Online, None, None, []);
        sweep.link(9, loss, Some((17, 31)), None, []);
        sweep.link(9, Link::Online, None, Some(52), [7, 7]);
        sweep.link(9, Link::Online, None, Some(52), [99]); // No second snapshot.
        assert_eq!(sweep.generation, Some(52));
        assert_eq!(sweep.in_flight, Some((17, 31)));
        sweep.remember(7); sweep.remember(9); sweep.remember(7);
        assert_eq!(sweep.pending.into_iter().collect::<Vec<_>>(), vec![7, 9]);
    }

    #[test]
    fn w53_reconnect_login_retains_exact_generation_and_ticket_once() {
        use crate::Link;
        let loss=Link::Reconnecting{attempt:1,retry_in:2};
        let mut sweep=ReconnectSweep::default();
        sweep.link(9,Link::Online,None,None,[]);
        sweep.link(9,loss,None,None,[]);
        sweep.link(9,Link::Online,None,Some(71),[5,5,6]);
        sweep.logged_in(9,Some(71));
        assert_eq!(sweep.next_ticket(|_|true),Some(5));
        sweep.remember(5);
        assert_eq!(sweep.next_ticket(|_|true),Some(6));
        assert_eq!(sweep.next_ticket(|_|true),None);
        sweep.logged_in(9,Some(72));
        assert!(sweep.generation.is_none());
        sweep.link(9,Link::Online,None,None,[]);
        sweep.link(9,loss,None,None,[]);
        sweep.link(9,Link::Online,None,Some(73),[7]);
        sweep.logged_in(8,Some(73));
        assert!(sweep.pending.is_empty());
    }

    #[test]
    fn m31t_sweep_accepts_only_its_exact_uncommitted_attempt_and_next_interval() {
        use crate::download::{ScheduleWindow, ThrottlePolicy, schedule};
        use HeldReconnectOutcome::{Settled, WindowNotCommitted};
        const H: i64 = 3600;
        let policy = ThrottlePolicy { allowed_window: Some(ScheduleWindow::from_hours(22, 6)), ..Default::default() };
        let Err(refused @ WindowNotCommitted(_)) = schedule::reconnect_admission_at(
            &policy, 1, None, Some(30 * H), |_| Some(0), || panic!("closed commit")) else { panic!("missing receipt"); };
        let mut sweep = ReconnectSweep::default();
        sweep.link(41, Link::Online, None, None, []);
        sweep.link(41, Link::Reconnecting { attempt: 1, retry_in: 2 }, None, None, []);
        sweep.link(41, Link::Online, None, Some(15), [17]);
        let first = sweep.issue(41, 7, 2, |_| true, |_| panic!()).unwrap();
        for stale in [
            HeldReconnectAttempt { owner: 42, ..first },
            HeldReconnectAttempt { login: 8, ..first },
            HeldReconnectAttempt { generation: 16, ..first },
            HeldReconnectAttempt { visit: 3, ..first },
            HeldReconnectAttempt { ticket: 18, ..first },
        ] { sweep.receive(stale, refused); }
        assert!(sweep.issue(41, 7, 2, |_| true, |_| panic!("stale receipt armed")).is_none());
        sweep.receive(first, refused);
        sweep.receive(first, refused);
        assert!(sweep.issue(41, 7, 2, |_| true, |w| w.phase(&policy, 1, 46*H - 1, |_| Some(0))).is_none());
        let retry = sweep.issue(41, 7, 2, |_| true, |w| w.phase(&policy, 1, 46*H, |_| Some(0))).unwrap();
        assert_ne!(retry, first);
        sweep.receive(first, refused);
        sweep.receive(retry, Settled);
        sweep.receive(first, refused);
        assert!(sweep.issue(41, 7, 2, |_| true, |_| panic!("spent receipt armed")).is_none());

        for expired in [false, true] {
            let mut sweep = ReconnectSweep::default();
            sweep.link(41, Link::Online, None, None, []);
            sweep.link(41, Link::Reconnecting { attempt: 2, retry_in: 2 }, None, None, []);
            sweep.link(41, Link::Online, None, Some(19), [20]);
            let first = sweep.issue(41, 7, 2, |_| true, |_| panic!()).unwrap();
            sweep.receive(first, refused);
            if expired {
                assert!(sweep.issue(41, 7, 2, |_| true, |w| w.phase(&policy, 1, 70*H, |_| Some(0))).is_none());
            } else {
                let retry = sweep.issue(41, 7, 2, |_| true, |w| w.phase(&policy, 1, 46*H, |_| Some(0))).unwrap();
                sweep.receive(retry, refused); // no second reservation, ever
            }
            assert!(sweep.issue(41, 7, 2, |_| true, |_| panic!("expired or second refusal armed")).is_none());
        }
    }

    #[test]
    fn wave44_manual_offline_clears_batch_and_late_worker_admission_is_once_only() {
        use crate::Link;
        let loss = Link::Reconnecting { attempt: 1, retry_in: 2 };
        let mut sweep = ReconnectSweep::default();
        sweep.link(9, Link::Online, None, None, []);
        sweep.link(9, loss, Some((17, 31)), None, []);
        sweep.link(9, Link::Offline, None, None, []);
        sweep.link(9, loss, None, None, []);
        sweep.link(9, Link::Online, None, Some(71), [5]);
        assert!(sweep.pending.is_empty() && sweep.generation.is_none());
        sweep.link(9, loss, Some((17, 32)), None, []);
        sweep.link(9, Link::Online, None, Some(72), [5]);
        sweep.late(Some((17, 32)), |_| None);
        sweep.late(None, |original| (original == (17, 32)).then_some(6));
        sweep.late(None, |_| panic!("a late capability is admitted once"));
        assert_eq!(sweep.pending.iter().copied().collect::<Vec<_>>(), [5, 6]);
        sweep.link(9, loss, Some((17, 33)), None, []);
        sweep.link(9, Link::Online, None, Some(73), []);
        sweep.late(Some((17, 34)), |original| (original == (17, 34)).then_some(9));
        assert!(sweep.pending.is_empty() && sweep.in_flight.is_none());
    }

}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChatRecipient {
    Friend(SteamId),
    Group { group_id: GroupChatId, chat_id: ChatRoomId },
}

#[derive(Clone, Debug)]
pub enum ChatAttachment {
    Image(PathBuf),
    LastScreenshot,
    TradeOfferUrl,
}

/// Each actionable state is unique to one connection and one completed
/// request. The engine consumes its ticket before polling any network work.
#[derive(Clone, Debug, Default)]
pub enum WishlistStatus {
    #[default]
    Unavailable,
    Initial(Arc<()>),
    Loading,
    Ready(Arc<()>),
    Saving,
    Failed(Arc<()>),
    Unconfirmed(Arc<()>),
}

/// The cart and its single-use tickets are specific to one connection.
#[derive(Clone, Debug, Default)]
pub enum CartStatus {
    #[default]
    Unavailable,
    Initial(Arc<()>),
    Loading,
    Ready(Arc<()>),
    Updating,
    Failed(Arc<()>),
    Unconfirmed(Arc<()>),
}

/// Anonymous in-process QA identity; never contains the account, path or manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VerifyQaEpoch {
    pub(crate) login: std::num::NonZeroU64,
    pub(crate) ui: std::num::NonZeroU64,
}
/// A scoped nickname edit is not successful until the Steam nickname list
/// reports the requested value. No nickname text belongs in Debug/receipts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NicknameOutcome { Observed, Rejected, Unknown }

#[derive(Clone)]
pub struct NicknameEditRequest {
    owner: SteamId,
    login: u64,
    friend: SteamId,
    expected: Option<String>,
    desired: Option<String>,
    reply: Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<NicknameOutcome>>>>,
}

impl NicknameEditRequest {
    fn claim(&self) -> Option<tokio::sync::oneshot::Sender<NicknameOutcome>> {
        self.reply.lock().ok()?.take().filter(|sender| !sender.is_closed())
    }
}

pub struct NicknameEditPending(tokio::sync::oneshot::Receiver<NicknameOutcome>);
impl NicknameEditPending {
    pub fn poll(&mut self) -> Option<NicknameOutcome> {
        match self.0.try_recv() {
            Ok(result) => Some(result),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => None,
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => Some(NicknameOutcome::Unknown),
        }
    }
}
#[test]
fn w52_nickname_request_claim_is_once_and_debug_does_not_reveal_draft() {
    let (reply,received)=tokio::sync::oneshot::channel();
    let request=NicknameEditRequest { owner:7,login:8,friend:9,expected:Some("previous-fixture".into()),
        desired:Some("private-fixture".into()),reply:Arc::new(std::sync::Mutex::new(Some(reply))) };
    assert_eq!(format!("{:?}",Command::SetNicknameScoped(request.clone())),"SetNicknameScoped");
    assert_eq!(format!("{:?}",Command::SetNickname{steam_id:9,nickname:Some("private-fixture".into())}),"SetNickname");
    let sender=request.claim().unwrap();
    assert!(request.clone().claim().is_none());
    let mut pending=NicknameEditPending(received);
    assert_eq!(pending.poll(),None);
    assert!(sender.send(NicknameOutcome::Observed).is_ok());
    assert_eq!(pending.poll(),Some(NicknameOutcome::Observed));
    let (reply,received)=tokio::sync::oneshot::channel();
    drop(received);
    let revoked=NicknameEditRequest{reply:Arc::new(std::sync::Mutex::new(Some(reply))),..request};
    assert!(revoked.claim().is_none());
}
/// Anonymous observation identity, not an authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VerifyQaRequest {
    pub(crate) seq: std::num::NonZeroU64,
    pub(crate) epoch: VerifyQaEpoch,
}
impl VerifyQaRequest {
    pub fn sequence(self) -> u64 { self.seq.get() }
    pub fn account_epoch(self) -> u64 { self.epoch.ui.get() }
    pub fn login_epoch(self) -> u64 { self.epoch.login.get() }
    pub fn belongs_to(self, epoch: VerifyQaEpoch) -> bool { self.epoch == epoch }
}

/// One deliberate read-only integrity check of the visible installed copy.
/// Constructed from a UI-held login epoch and already scanned storage
/// identity; issuing a request performs no file I/O. No repair authority.
#[derive(Clone)]
pub struct IntegrityVerifyRequest {
    owner: SteamId,
    login_epoch: u64,
    attempt: u64,
    game: model::InstalledGame,
    steam_root: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    volume: Option<local::odin_storage::LibraryId>,
}
impl std::fmt::Debug for IntegrityVerifyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntegrityVerifyRequest").field("app_id", &self.game.app_id)
            .field("attempt", &self.attempt).finish_non_exhaustive()
    }
}
impl PartialEq for IntegrityVerifyRequest {
    fn eq(&self, other: &Self) -> bool {
        let same = self.matches_context(other.owner, other.login_epoch) && self.attempt == other.attempt
            && self.matches_game(&other.game) && self.steam_root == other.steam_root;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { same && self.volume == other.volume }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { same }
    }
}
impl Eq for IntegrityVerifyRequest {}

impl IntegrityVerifyRequest {
    pub fn issue(owner: SteamId, login_epoch: u64, game: &model::InstalledGame, steam_root: PathBuf,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume: local::odin_storage::LibraryId,
    ) -> Option<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if owner == 0 || login_epoch == 0 || game.app_id == 0
            || !matches!(game.state, model::InstallState::Installed | model::InstallState::UpdateRequired)
            || !game.library.is_absolute() || !steam_root.is_absolute()
            || game.install_dir.file_name().is_none()
            || game.install_dir.parent() != Some(game.library.join("steamapps/common").as_path())
            || [&game.library, &game.install_dir, &steam_root].iter().any(|p| p.components()
                .any(|c| c == std::path::Component::ParentDir))
        { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if volume.root() != game.library.as_path() { return None; }
        let attempt = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        Some(Self { owner, login_epoch, attempt, game: game.clone(), steam_root,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume: Some(volume) })
    }
    pub fn owner(&self) -> SteamId { self.owner }
    pub fn login_epoch(&self) -> u64 { self.login_epoch }
    pub fn attempt(&self) -> u64 { self.attempt }
    pub fn app_id(&self) -> AppId { self.game.app_id }
    pub fn matches_context(&self, owner: SteamId, epoch: u64) -> bool {
        owner != 0 && epoch != 0 && self.owner == owner && self.login_epoch == epoch
    }
    pub fn matches_game(&self, game: &model::InstalledGame) -> bool {
        self.game.app_id == game.app_id && self.game.library == game.library
            && self.game.install_dir == game.install_dir && self.game.last_updated == game.last_updated
            && self.game.state == game.state
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn matches_volume(&self, volume: &local::odin_storage::LibraryId) -> bool {
        self.volume.as_ref() == Some(volume)
    }
}

/// Exact actor-issued worker identity, not an AppID or a download job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegrityVerifyTicket {
    request: IntegrityVerifyRequest,
    worker: u64,
}
impl IntegrityVerifyTicket {
    pub fn request(&self) -> &IntegrityVerifyRequest { &self.request }
    pub fn worker(&self) -> u64 { self.worker }
    pub fn app_id(&self) -> AppId { self.request.app_id() }
    pub fn matches_context(&self, owner: SteamId, epoch: u64) -> bool {
        self.worker != 0 && self.request.matches_context(owner, epoch)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IntegrityVerifyProgress {
    pub done_bytes: u64,
    /// None means not yet determined (including a zero counter before enumeration).
    pub total_bytes: Option<u64>,
}

#[derive(Clone, Debug)]
pub enum IntegrityVerifyOutcome {
    Passed { report: local::manage::VerifyReport },
    NeedsReview { report: local::manage::VerifyReport },
    Failed { reason: String },
    Cancelled,
}
#[derive(Clone, Debug)]
pub enum IntegrityVerifyPhase {
    Running,
    CancelRequested,
    Terminal(IntegrityVerifyOutcome),
}
impl IntegrityVerifyPhase {
    pub fn active(&self) -> bool { !matches!(self, Self::Terminal(_)) }
}

#[derive(Clone, Debug)]
pub struct IntegrityVerifySnapshot {
    pub ticket: IntegrityVerifyTicket,
    pub progress: IntegrityVerifyProgress,
    pub phase: IntegrityVerifyPhase,
}
#[derive(Clone, Debug)]
pub enum IntegrityVerifyEvent {
    Accepted(IntegrityVerifySnapshot),
    Progress(IntegrityVerifySnapshot),
    Terminal(IntegrityVerifySnapshot),
    Rejected { request: IntegrityVerifyRequest, reason: String },
}

#[cfg(test)]
fn w28_integrity_fixture(owner: SteamId, epoch: u64, app: AppId, attempt: u64, worker: u64) -> IntegrityVerifyTicket {
    let library = PathBuf::from("fixture/library");
    let game = model::InstalledGame {
        app_id: app, name: "fixture".into(), install_dir: library.join("steamapps/common/game"),
        library, size_on_disk: 100, last_updated: Some(1), last_update_bytes: None,
        last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
    };
    IntegrityVerifyTicket { request: IntegrityVerifyRequest { owner, login_epoch: epoch,
        attempt, game, steam_root: PathBuf::from("fixture/root"),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] volume: None }, worker }
}

/// A receipt for a single dispatched local worker. Neither an AppID nor a
/// cached launch mode can reconstruct it, and it cannot keep a game alive.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
pub struct LaunchAbortTicket {
    app: AppId,
    owner: SteamId,
    run: std::sync::Weak<std::sync::atomic::AtomicBool>,
    claimed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl std::fmt::Debug for LaunchAbortTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LaunchAbortTicket")
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl LaunchAbortTicket {
    pub fn matches(&self, app: AppId, owner: SteamId) -> bool {
        self.app == app && self.owner == owner && owner != 0 && self.run.strong_count() > 0
            && !self.claimed.load(std::sync::atomic::Ordering::Acquire)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug)]
pub enum LaunchAbortStatus { Waiting, Unavailable, Stopped }

/// Server-confirmed notification status. A pending request never changes the unread count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationReadStatus { Unknown, Unread, Pending, Read, Failed }

/// Volatile authorization from a particular authenticated inbox refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationReadRequest {
    pub owner: SteamId,
    pub login_epoch: u64,
    pub request: u64,
    pub refresh: u64,
    /// Explicit Mark all freezes the entire attested unread cohort, even
    /// if it contained only one item. No request may carry an empty ID list.
    pub frozen_all: bool,
    pub ids: Vec<u64>,
}

impl NotificationReadRequest {
    pub(crate) fn identifies(&self, owner: SteamId, login_epoch: u64) -> bool {
        owner != 0 && self.owner == owner && login_epoch != 0 && self.login_epoch == login_epoch
            && self.request != 0 && self.refresh != 0
            && !self.ids.is_empty() && (self.frozen_all || self.ids.len() == 1)
            && self.ids.iter().all(|id| *id != 0)
            && self.ids.windows(2).all(|pair| pair[0] < pair[1])
    }
    pub(crate) fn covers(&self, id: Option<u64>) -> bool {
        id.map_or(self.frozen_all, |id| self.ids.contains(&id))
    }
    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.ids.iter().any(|id| other.ids.contains(id))
    }
    pub(crate) fn confirmed_by(&self, data: &model::Notifications) -> bool {
        notification_receipt::NotificationReadEvidence::from_data(data).confirms(&self.ids)
    }
}

/// The last *applied* UI owner and transport, not actor state sampled after
/// a queued legacy mode change. Countdown ticks do not change link identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyLinkKind { Online, Offline, Reconnecting }

impl LegacyLinkKind {
    pub(crate) fn of(link: Link) -> Self {
        match link {
            Link::Online => Self::Online,
            Link::Offline => Self::Offline,
            Link::Reconnecting { .. } => Self::Reconnecting,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LegacyLinkOrigin {
    pub(crate) owner: SteamId,
    pub(crate) transport: u64,
    pub(crate) kind: LegacyLinkKind,
}

/// Private, one-use feedback address for one positive official-Steam answer.
pub type SteamHandoffResult = Option<(HandoffFailureKind, Option<String>)>;
#[derive(Clone)]
pub struct SteamHandoffReply {
    owner: SteamId,
    epoch: u64,
    app_id: AppId,
    request_id: u64,
    tx: Arc<std::sync::Mutex<Option<std::sync::mpsc::Sender<SteamHandoffResult>>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl SteamHandoffReply {
    pub fn channel(owner: SteamId, epoch: u64, app_id: AppId, request_id: u64,
        wake: impl Fn() + Send + Sync + 'static) -> (Self, std::sync::mpsc::Receiver<SteamHandoffResult>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self { owner, epoch, app_id, request_id, tx: Arc::new(std::sync::Mutex::new(Some(tx))),
            wake: Arc::new(wake) }, rx)
    }

    pub(crate) fn matches_answer(&self, owner: SteamId, epoch: u64, app_id: AppId, request_id: u64) -> bool {
        self.request_id == request_id && request_id != 0 && self.current(owner, epoch, app_id)
    }

    pub(crate) fn current(&self, owner: SteamId, epoch: u64, app_id: AppId) -> bool {
        owner != 0 && epoch != 0 && app_id != 0 && (self.owner, self.epoch, self.app_id) == (owner, epoch, app_id)
    }

    pub(crate) fn finish(self, result: SteamHandoffResult) {
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if tx.is_some_and(|tx| tx.send(result).is_ok()) { (self.wake)(); }
    }
}

/// A manual offline-to-online operation is tied to the UI's originating
/// account and globally unique launch/transport epoch. A transport epoch
/// also identifies its login; the UI independently retains its login lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoOnlineTicket { pub operation: u64, pub owner: SteamId, pub transport: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoOnlineResult {
    Authenticated { transport: u64 },
    AuthenticationRequired,
    FailedStillOffline,
    Replaced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoOnlineReceipt { pub ticket: GoOnlineTicket, pub result: GoOnlineResult }

#[derive(Clone)]
pub struct GoOnlineRequest {
    pub(crate) ticket: GoOnlineTicket,
    reply: Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<GoOnlineReceipt>>>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl GoOnlineRequest {
    pub(crate) fn new(ticket: GoOnlineTicket) -> Option<(Self, tokio::sync::oneshot::Receiver<GoOnlineReceipt>)> {
        if ticket.operation == 0 || ticket.owner == 0 || ticket.transport == 0 { return None; }
        let (tx, rx) = tokio::sync::oneshot::channel();
        Some((Self { ticket, reply: Arc::new(std::sync::Mutex::new(Some(tx))), wake: None }, rx))
    }

    pub(crate) fn same_reply(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.reply, &other.reply)
    }

    pub(crate) fn finish(self, result: GoOnlineResult) {
        let sender = self.reply.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = sender {
            let _ = tx.send(GoOnlineReceipt { ticket: self.ticket, result });
            if let Some(wake) = self.wake { wake(); }
        }
    }
}

/// Identity of a single explicit status submission. The attempt id is
/// allocated by Client, across all surfaces, never inferred from a cache event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPostTicket {
    pub owner: SteamId,
    pub launch_epoch: u64,
    pub app_id: Option<AppId>,
    pub language: String,
    pub attempt: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPostCompletion {
    pub ticket: StatusPostTicket,
    pub receipt: feed::StatusPostReceipt,
}

enum StatusPostPhase {
    Queued,
    Started,
    Terminal(Option<feed::StatusPostReceipt>),
}

const STATUS_POST_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

struct StatusPostControlInner {
    phase: std::sync::Mutex<StatusPostPhase>,
    // A revoked UI can already be Unknown while an actual worker is winding down.
    // Do not admit a second status on the same transport during that interval.
    worker_running: std::sync::atomic::AtomicBool,
    deadline: std::time::Instant,
    wake: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Clone)]
pub(crate) struct StatusPostControl(Arc<StatusPostControlInner>);

impl StatusPostControl {
    fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(StatusPostControlInner {
            phase: std::sync::Mutex::new(StatusPostPhase::Queued),
            worker_running: std::sync::atomic::AtomicBool::new(false),
            deadline: std::time::Instant::now() + STATUS_POST_BUDGET,
            wake: Arc::new(wake),
        }))
    }

    pub(crate) fn same(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }

    pub(crate) fn remaining(&self) -> std::time::Duration {
        self.0.deadline.saturating_duration_since(std::time::Instant::now())
    }

    pub(crate) fn pending(&self) -> bool {
        self.0.worker_running.load(std::sync::atomic::Ordering::Acquire) ||
            matches!(&*self.0.phase.lock().unwrap_or_else(|e| e.into_inner()), StatusPostPhase::Queued | StatusPostPhase::Started)
    }

    pub(crate) fn begin(&self) -> bool {
        let mut phase = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
        if self.remaining().is_zero() || !matches!(&*phase, StatusPostPhase::Queued) { return false; }
        *phase = StatusPostPhase::Started;
        self.0.worker_running.store(true, std::sync::atomic::Ordering::Release);
        true
    }

    pub(crate) fn live(&self) -> bool {
        !self.remaining().is_zero() &&
            matches!(&*self.0.phase.lock().unwrap_or_else(|e| e.into_inner()), StatusPostPhase::Started)
    }

    fn terminal(&self, result: impl FnOnce(&StatusPostPhase) -> feed::StatusPostReceipt) {
        let changed = {
            let mut phase = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*phase, StatusPostPhase::Terminal(_)) { false }
            else {
                *phase = StatusPostPhase::Terminal(Some(result(&phase)));
                true
            }
        };
        if changed { (self.0.wake)(); }
    }

    pub(crate) fn reject(&self, reason: &'static str) {
        self.terminal(|phase| if matches!(phase, StatusPostPhase::Started) {
            feed::StatusPostReceipt::unknown()
        } else { feed::StatusPostReceipt::rejected(reason) });
    }

    pub(crate) fn revoke(&self) {
        self.reject("The status request is no longer current.");
    }

    pub(crate) fn finish(&self, receipt: feed::StatusPostReceipt) {
        self.0.worker_running.store(false, std::sync::atomic::Ordering::Release);
        self.terminal(|phase| if !matches!(phase, StatusPostPhase::Started) {
            feed::StatusPostReceipt::session_changed()
        } else if self.remaining().is_zero() {
            feed::StatusPostReceipt::unknown()
        } else { receipt });
    }

    fn take(&self) -> Option<feed::StatusPostReceipt> {
        if self.remaining().is_zero() { self.reject("The status request expired before it was sent."); }
        let mut phase = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
        if let StatusPostPhase::Terminal(result) = &mut *phase { result.take() } else { None }
    }
}

/// UI-owned one-time handle. Dropping it prevents a queued post from being
/// sent, and an already started operation becomes Unknown (never auto retry).
pub struct StatusPostPending {
    ticket: StatusPostTicket,
    control: StatusPostControl,
}

impl StatusPostPending {
    pub fn ticket(&self) -> &StatusPostTicket { &self.ticket }
    pub fn try_recv(&mut self) -> Option<StatusPostCompletion> {
        self.control.take().map(|receipt| StatusPostCompletion { ticket: self.ticket.clone(), receipt })
    }
    pub fn revoke(&self) { self.control.revoke(); }
}

impl Drop for StatusPostPending {
    fn drop(&mut self) { self.revoke(); }
}

impl std::fmt::Debug for StatusPostPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusPostPending").field("attempt", &self.ticket.attempt).finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct StatusPostRequest {
    pub(crate) ticket: StatusPostTicket,
    pub(crate) status_text: String,
    pub(crate) control: StatusPostControl,
}

impl StatusPostRequest {
    fn new(ticket: StatusPostTicket, status_text: String, wake: impl Fn() + Send + Sync + 'static)
        -> (Self, StatusPostPending) {
        let control = StatusPostControl::new(wake);
        (Self { ticket: ticket.clone(), status_text, control: control.clone() },
            StatusPostPending { ticket, control })
    }
}

/// Opaque authorization to review stopping one exact, already verified run.
/// The actor owns the original worker and gate. The AppId alone cannot forge
/// or refresh this ticket; even same-title restart gets a different nonce.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StopReviewTicket {
    owner: SteamId, launch_epoch: u64, app_id: AppId, route_nonce: u64, worker_nonce: u64,
}
impl std::fmt::Debug for StopReviewTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StopReviewTicket").field("app_id", &self.app_id)
            .field("route_nonce", &self.route_nonce).finish_non_exhaustive()
    }
}
impl StopReviewTicket {
    fn matches(self, owner: SteamId, epoch: u64, app: AppId) -> bool {
        owner != 0 && epoch != 0 && app != 0 && self.route_nonce != 0 && self.worker_nonce != 0
            && self.owner == owner && self.launch_epoch == epoch && self.app_id == app
    }
}

/// Distinct second review, issued only after a real ordinary reviewed stop
/// sent to the original pinned game peer. Neither AppId nor ordinary ticket
/// can be converted into this actor-minted, one-use capability by a caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForceExitReviewTicket {
    ordinary: StopReviewTicket,
    nonce: u64,
}

impl ForceExitReviewTicket {
    fn matches(self, owner: SteamId, epoch: u64, app: AppId) -> bool {
        self.nonce > self.ordinary.route_nonce && self.ordinary.matches(owner, epoch, app)
    }
}

/// Readback of ordinary game exit. Closing means a real actor admission,
/// never merely that a UI command was queued. GameStopped alone ends play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameExitStatus {
    Available,
    Unavailable,
    Closing,
    Rejected,
    Failed,
}

/// One explicit group action on the authenticated actor, not a cache event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupOp { Resolve, Join, CreateGroup, InviteFriend, CreateVoiceChannel }

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GroupRequestTicket {
    pub owner: SteamId, pub launch_epoch: u64, pub nonce: u64, pub op: GroupOp,
}
impl std::fmt::Debug for GroupRequestTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupRequestTicket").field("nonce", &self.nonce).field("op", &self.op).finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub enum GroupReceipt {
    Resolved(GroupInviteInfo),
    Joined { group_id: GroupChatId, chat_id: ChatRoomId, already_member: bool },
    GroupCreated { group_id: GroupChatId, name_saved: bool },
    InviteAccepted { group_id: GroupChatId, chat_id: Option<ChatRoomId>, friend: SteamId },
    VoiceChannelCreated { group_id: GroupChatId, chat_id: ChatRoomId },
    Rejected(&'static str),
    Unknown(&'static str),
}
impl std::fmt::Debug for GroupReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Resolved(_) => "Resolved(<redacted>)",
            Self::Joined { .. } => "Joined(<redacted>)",
            Self::GroupCreated { name_saved: true, .. } => "GroupCreated",
            Self::GroupCreated { name_saved: false, .. } => "GroupCreated(name_unconfirmed)",
            Self::InviteAccepted { .. } => "InviteAccepted(<redacted>)",
            Self::VoiceChannelCreated { .. } => "VoiceChannelCreated(<redacted>)",
            Self::Rejected(_) => "Rejected",
            Self::Unknown(_) => "Unknown",
        })
    }
}

#[derive(Clone, Debug)]
pub struct GroupCompletion { pub ticket: GroupRequestTicket, pub receipt: GroupReceipt }

#[derive(Clone)]
pub(crate) enum GroupAction {
    Resolve { invite: GroupInviteRef },
    Join { resolve_nonce: u64, invite: GroupInviteRef, group_id: GroupChatId, chat_id: ChatRoomId },
    CreateGroup { name: Option<String>, invitees: Vec<SteamId> },
    InviteFriend { group_id: GroupChatId, chat_id: Option<ChatRoomId>, friend: SteamId },
    CreateVoiceChannel { group_id: GroupChatId, name: String },
}
impl GroupAction {
    fn op(&self) -> GroupOp {
        match self {
            Self::Resolve { .. } => GroupOp::Resolve, Self::Join { .. } => GroupOp::Join,
            Self::CreateGroup { .. } => GroupOp::CreateGroup, Self::InviteFriend { .. } => GroupOp::InviteFriend,
            Self::CreateVoiceChannel { .. } => GroupOp::CreateVoiceChannel,
        }
    }
}

enum GroupPhase {
    Queued,
    Started { wrote: bool, created: Option<GroupChatId> },
    Terminal { receipt: Option<GroupReceipt>, resolved: bool, uncertain_write: bool },
}
struct GroupControlInner {
    phase: std::sync::Mutex<GroupPhase>,
    management: std::sync::Mutex<Option<chat_groups::GroupManagementTicket>>,
    running: std::sync::atomic::AtomicBool,
    deadline: std::time::Instant,
    wake: Arc<dyn Fn() + Send + Sync>,
}
#[derive(Clone)]
pub(crate) struct GroupControl(Arc<GroupControlInner>);
impl GroupControl {
    fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(GroupControlInner {
            phase: std::sync::Mutex::new(GroupPhase::Queued),
            management: Default::default(),
            running: std::sync::atomic::AtomicBool::new(false),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(30),
            wake: Arc::new(wake),
        }))
    }
    pub(crate) fn same(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
    pub(crate) fn remaining(&self) -> std::time::Duration {
        self.0.deadline.saturating_duration_since(std::time::Instant::now())
    }
    pub(crate) fn begin(&self) -> bool {
        let mut p = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
        if self.remaining().is_zero() || !matches!(*p, GroupPhase::Queued) { return false; }
        *p = GroupPhase::Started { wrote: false, created: None };
        self.0.running.store(true, std::sync::atomic::Ordering::Release);
        true
    }
    pub(crate) fn live(&self) -> bool {
        !self.remaining().is_zero() && matches!(*self.0.phase.lock().unwrap_or_else(|e| e.into_inner()), GroupPhase::Started { .. })
    }
    pub(crate) fn running(&self) -> bool { self.0.running.load(std::sync::atomic::Ordering::Acquire) }
    pub(crate) fn mark_write(&self) -> bool {
        let mut p = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
        if self.remaining().is_zero() { return false; }
        let GroupPhase::Started { wrote, .. } = &mut *p else { return false; };
        *wrote = true;
        true
    }
    pub(crate) fn created(&self, group_id: GroupChatId) {
        let mut p = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
        if let GroupPhase::Started { created, .. } = &mut *p { *created = Some(group_id); }
    }
    pub(crate) fn resolved(&self) -> bool {
        matches!(*self.0.phase.lock().unwrap_or_else(|e| e.into_inner()), GroupPhase::Terminal { resolved: true, .. })
    }
    pub(crate) fn uncertain_write(&self) -> bool {
        matches!(*self.0.phase.lock().unwrap_or_else(|e| e.into_inner()), GroupPhase::Terminal { uncertain_write: true, .. })
    }
    fn terminal(&self, receipt: Option<GroupReceipt>) {
        let changed = {
            let mut p = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*p, GroupPhase::Terminal { .. }) { false }
            else {
                let (wrote, partial) = match *p {
                    GroupPhase::Started { wrote, created } => (wrote, created),
                    _ => (false, None),
                };
                let receipt = receipt.unwrap_or_else(|| {
                    if let Some(group_id) = partial { GroupReceipt::GroupCreated { group_id, name_saved: false } }
                    else if wrote { GroupReceipt::Unknown("Result unknown; refresh before any further action.") }
                    else { GroupReceipt::Rejected("Request expired or its session changed before being sent.") }
                });
                let resolved = matches!(receipt, GroupReceipt::Resolved(_));
                let uncertain_write = wrote && matches!(receipt, GroupReceipt::Unknown(_));
                *p = GroupPhase::Terminal { receipt: Some(receipt), resolved, uncertain_write };
                true
            }
        };
        if changed { (self.0.wake)(); }
    }
    pub(crate) fn reject(&self, reason: &'static str) { self.terminal(Some(GroupReceipt::Rejected(reason))); }
    pub(crate) fn revoke(&self) { self.terminal(None); }
    pub(crate) fn finish(&self, receipt: GroupReceipt) {
        if self.live() { self.terminal(Some(receipt)); } else { self.revoke(); }
        self.0.running.store(false, std::sync::atomic::Ordering::Release);
    }
    pub(crate) fn bind_management(&self, stamp: chat_groups::GroupManagementTicket) {
        let mut bound = self.0.management.lock().unwrap_or_else(|e| e.into_inner());
        if bound.is_none() { *bound = Some(stamp); }
    }

    fn take(&self) -> Option<GroupReceipt> {
        if self.remaining().is_zero() { self.revoke(); }
        // Release the phase lock before consulting the actor registry, since
        // its first-poll boundary can lock the phase to mark an actual write.
        let receipt = {
            let mut p = self.0.phase.lock().unwrap_or_else(|e| e.into_inner());
            if let GroupPhase::Terminal { receipt, .. } = &mut *p { receipt.take() } else { None }
        }?;
        if matches!(receipt, GroupReceipt::InviteAccepted { .. } | GroupReceipt::VoiceChannelCreated { .. }) {
            let stamp = self.0.management.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if stamp.as_ref().is_some_and(|original| !original.still_current()) {
                return Some(GroupReceipt::Unknown("The original group or permission changed before delivery."));
            }
        }
        Some(receipt)
    }
}

pub struct GroupPending { ticket: GroupRequestTicket, control: GroupControl }
impl GroupPending {
    pub fn ticket(&self) -> &GroupRequestTicket { &self.ticket }
    pub fn try_recv(&mut self) -> Option<GroupCompletion> {
        self.control.take().map(|receipt| GroupCompletion { ticket: self.ticket, receipt })
    }
    pub fn revoke(&self) { self.control.revoke(); }
}
impl Drop for GroupPending { fn drop(&mut self) { self.revoke(); } }
impl std::fmt::Debug for GroupPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupPending").field("ticket", &self.ticket).finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct GroupRequest {
    pub(crate) ticket: GroupRequestTicket, pub(crate) action: GroupAction, pub(crate) control: GroupControl,
}
impl GroupRequest {
    fn new(owner: SteamId, launch_epoch: u64, nonce: u64, action: GroupAction,
        wake: impl Fn() + Send + Sync + 'static) -> (Self, GroupPending) {
        let ticket = GroupRequestTicket { owner, launch_epoch, nonce, op: action.op() };
        let control = GroupControl::new(wake);
        (Self { ticket, action, control: control.clone() }, GroupPending { ticket, control })
    }
}

#[cfg(test)]
mod w32_group_ticket_tests {
    use super::*;
    #[test]
    fn w32_group_private_receipt_only_once_and_redacted() {
        let invite = GroupInviteRef::Link { code: "fixture-secret".into() };
        let (request, mut pending) = GroupRequest::new(2, 3, 4, GroupAction::Resolve { invite }, || {});
        assert!(!format!("{:?}", Command::GroupScoped(request.clone())).contains("fixture-secret"));
        assert!(request.control.begin());
        assert!(pending.try_recv().is_none());
        pending.revoke();
        assert!(!request.control.mark_write());
        request.control.finish(GroupReceipt::Unknown("late"));
        assert!(matches!(pending.try_recv().unwrap().receipt, GroupReceipt::Rejected(_)));
        assert!(pending.try_recv().is_none());
        let (write, mut pending) = GroupRequest::new(2, 3, 5, GroupAction::CreateGroup { name: None, invitees: vec![] }, || {});
        assert!(write.control.begin() && write.control.mark_write());
        pending.revoke();
        assert!(matches!(pending.try_recv().unwrap().receipt, GroupReceipt::Unknown(_)));
        assert!(write.control.uncertain_write());
    }
}

#[cfg(test)]
mod scoped_status_ticket_tests {
    use super::*;
    use feed::StatusPostReceipt as R;

    fn ticket(app_id: Option<AppId>) -> StatusPostTicket {
        StatusPostTicket { owner: 7, launch_epoch: 13, app_id, language: "english".into(), attempt: 91 }
    }

    #[test]
    fn w31_status_ticket_revocation_and_receipt_are_single_use() {
        let (request, mut pending) = StatusPostRequest::new(ticket(None), "synthetic only".into(), || {});
        assert_eq!(pending.ticket(), &ticket(None));
        pending.revoke();
        assert!(!request.control.begin());
        assert!(matches!(pending.try_recv().unwrap().receipt, R::Rejected { .. }));
        request.control.finish(R::Confirmed);
        assert!(pending.try_recv().is_none());

        let (request, mut pending) = StatusPostRequest::new(ticket(Some(42)), "synthetic".into(), || {});
        assert!(request.control.begin());
        pending.revoke();
        assert!(request.control.pending()); // worker winding down, never a second actual send
        assert!(matches!(pending.try_recv().unwrap().receipt, R::Unknown { .. }));
        request.control.finish(R::Confirmed); // fake late response
        assert!(!request.control.pending());
        assert!(pending.try_recv().is_none());

        let (request, mut pending) = StatusPostRequest::new(ticket(Some(42)), "fixture".into(), || {});
        assert!(request.control.begin());
        request.control.finish(R::Confirmed);
        assert_eq!(pending.try_recv().unwrap(), StatusPostCompletion { ticket: ticket(Some(42)), receipt: R::Confirmed });
        assert!(pending.try_recv().is_none());
    }

    #[test]
    fn w31_expired_status_cannot_claim_late_confirmation_and_debug_is_redacted() {
        let control = StatusPostControl(Arc::new(StatusPostControlInner {
            phase: std::sync::Mutex::new(StatusPostPhase::Started),
            worker_running: std::sync::atomic::AtomicBool::new(true),
            deadline: std::time::Instant::now(),
            wake: Arc::new(|| {}),
        }));
        assert!(!control.live());
        control.finish(R::Confirmed);
        assert!(matches!(control.take(), Some(R::Unknown { .. })));
        assert!(control.take().is_none());

        let secret = "synthetic PRIVATE DO NOT PRINT".to_owned();
        let (request, _pending) = StatusPostRequest::new(ticket(None), secret.clone(), || {});
        assert!(!format!("{:?}", Command::PostStatusScoped(request)).contains(&secret));
        assert!(!format!("{:?}", Command::JoinChatGroup { group_id: None, chat_id: None, invite_code: Some(secret.clone()) }).contains(&secret));
        assert!(!format!("{:?}", Command::ResolveGroupInvite { invite: GroupInviteRef::Link { code: secret.clone() } }).contains(&secret));
        assert!(!format!("{:?}", Command::DeleteGroupInviteLink { group_id: 1, code: secret.clone() }).contains(&secret));
    }
}


#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadReorderWitness {
    owner: SteamId,
    login_epoch: u64,
    revision: u64,
    link: Link,
    worker: Option<(AppId, u64)>,
    queue: Vec<AppId>,
    upcoming: Vec<AppId>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl DownloadReorderWitness {
    /// Both the complete actor queue and the rendered movable projection are
    /// captured, not reconstructed after activation. Unpublished, ambiguous,
    /// or unknown scopes do not produce a command witness.
    fn from_snapshot(
        owner: SteamId, login_epoch: u64, revision: u64, link: Link,
        worker: Option<(AppId, u64)>, queue: &[AppId], upcoming: &[AppId],
        published: bool,
    ) -> Option<Self> {
        if !published || owner == 0 || login_epoch == 0 || revision == 0
            || worker.is_some_and(|(app, job)| app == 0 || job == 0)
            || queue.iter().any(|id| *id == 0)
            || queue.iter().copied().collect::<std::collections::HashSet<_>>().len() != queue.len()
            || upcoming.iter().copied().collect::<std::collections::HashSet<_>>().len() != upcoming.len()
            || upcoming.iter().any(|id| *id == 0 || worker.is_some_and(|(app, _)| app == *id))
            || queue.iter().copied().filter(|id| upcoming.contains(id)).ne(upcoming.iter().copied())
        {
            return None;
        }
        Some(Self { owner, login_epoch, revision, link, worker,
            queue: queue.to_vec(), upcoming: upcoming.to_vec() })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn capture(
        state: &State, queue_published: bool, upcoming: &[AppId],
        worker: Option<(AppId, u64)>,
    ) -> Option<Self> {
        use download::held::CancelTarget;
        if state.phase != state::Phase::LoggedIn || state.account == "demo"
            || !state.held.catalog_ready || state.held.worker() != worker {
            return None;
        }
        let CancelTarget::Queued { revision } = state.held.queued_target()? else { return None; };
        let projected = Self::project(&state.download_queue, worker, |id| state.download_held(id));
        if projected != upcoming { return None; }
        Self::from_snapshot(state.steam_id, state.launch_epoch, revision, state.link,
            worker, &state.download_queue, upcoming, queue_published)
    }

    fn project(queue: &[AppId], worker: Option<(AppId, u64)>, held: impl Fn(AppId) -> bool) -> Vec<AppId> {
        let mut seen = std::collections::HashSet::new();
        queue.iter().copied().filter(|&id| id != 0 && worker.is_none_or(|(app, _)| app != id)
            && !held(id) && seen.insert(id)).collect()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn actor_snapshot(
        owner: SteamId, login_epoch: u64, link: Link,
        held: &download::held::Queue, queue: &[AppId],
        active: Option<AppId>, active_request: Option<AppId>,
    ) -> Option<Self> {
        let worker = held.worker();
        if !held.catalog_ready || worker.map(|(app, _)| app) != active || active != active_request {
            return None;
        }
        let download::held::CancelTarget::Queued { revision } = held.queued_target()? else { return None; };
        let upcoming = Self::project(queue, worker, |id| held.has(id));
        Self::from_snapshot(owner, login_epoch, revision, link, worker, queue, &upcoming, true)
    }

    // Indices only in the verified original queue. Mutate by adjacent swaps
    // of movable rows (hidden/held rows retain their slots), not by filtering
    // a stale order and appending whatever arrived later.
    pub(crate) fn move_swaps(
        &self, current: &Self, moved: AppId, target: AppId,
    ) -> Option<Vec<(usize, usize)>> {
        if self != current || moved == target { return None; }
        let from = self.upcoming.iter().position(|id| *id == moved)?;
        let to = self.upcoming.iter().position(|id| *id == target)?;
        let slots: Vec<_> = self.queue.iter().enumerate()
            .filter_map(|(index, id)| self.upcoming.contains(id).then_some(index)).collect();
        if slots.len() != self.upcoming.len() { return None; }
        Some(if from < to {
            (from..to).map(|i| (slots[i], slots[i + 1])).collect()
        } else {
            (to..from).rev().map(|i| (slots[i + 1], slots[i])).collect()
        })
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadReorderOutcome {
    /// The actor changed its live order. Persistence failure is separately
    /// published via the existing HeldDownloads unsaved flag.
    Applied,
    Stale,
    Unavailable,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
pub struct DownloadReorderRequest {
    pub(crate) witness: DownloadReorderWitness,
    pub(crate) moved: AppId,
    pub(crate) target: AppId,
    reply: Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<DownloadReorderOutcome>>>>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl DownloadReorderRequest {
    pub(crate) fn take_reply(&self) -> Option<tokio::sync::oneshot::Sender<DownloadReorderOutcome>> {
        self.reply.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

#[cfg(test)]
mod w35_checked_reorder_tests {
    use super::*;

    fn witness(owner: SteamId, epoch: u64, revision: u64, worker: Option<(AppId, u64)>,
        queue: &[AppId], projected: &[AppId]) -> DownloadReorderWitness {
        DownloadReorderWitness::from_snapshot(owner, epoch, revision, Link::Online,
            worker, queue, projected, true).unwrap()
    }

    #[test]
    fn w35_checked_reorder_exact_order_scope_and_once() {
        let old = witness(41, 7, 12, Some((99, 3)), &[1, 8, 2, 3], &[1, 2, 3]);
        let mut q = old.queue.clone();
        for (a, b) in old.move_swaps(&old, 1, 3).unwrap() { q.swap(a, b); }
        assert_eq!(q, [2, 8, 3, 1]); // invisible row stays at its slot
        let next = witness(41, 7, 13, Some((99, 3)), &q, &[2, 3, 1]);
        assert!(old.move_swaps(&next, 1, 3).is_none());
        for different in [
            witness(41, 7, 12, Some((99, 3)), &[1, 8, 4, 2, 3], &[1, 4, 2, 3]),
            witness(41, 7, 12, Some((99, 3)), &[2, 8, 1, 3], &[2, 1, 3]),
            witness(41, 7, 13, Some((99, 3)), &[1, 8, 2, 3], &[1, 2, 3]), // ABA/re-entry
            witness(41, 8, 12, Some((99, 3)), &[1, 8, 2, 3], &[1, 2, 3]),
            witness(42, 7, 12, Some((99, 3)), &[1, 8, 2, 3], &[1, 2, 3]),
            witness(41, 7, 12, Some((99, 4)), &[1, 8, 2, 3], &[1, 2, 3]),
            witness(41, 7, 12, Some((99, 3)), &[1, 8, 2, 3], &[1, 8, 2, 3]),
        ] {
            assert!(old.move_swaps(&different, 1, 3).is_none());
        }
        let mut offline = old.clone(); offline.link = Link::Offline;
        assert!(old.move_swaps(&offline, 1, 3).is_none());
        assert!(old.move_swaps(&old, 8, 3).is_none());
        assert!(old.move_swaps(&old, 1, 1).is_none());
        assert!(old.move_swaps(&old, 1, 99).is_none());
        // Moving upward uses the original destination row just like downward.
        let mut q = old.queue.clone();
        for (a, b) in old.move_swaps(&old, 3, 1).unwrap() { q.swap(a, b); }
        assert_eq!(q, [3, 8, 1, 2]);
    }

    #[test]
    fn w35_checked_reorder_unpublished_and_ambiguous_are_unavailable() {
        let snapshot = |revision, queue: &[AppId], upcoming: &[AppId], published|
            DownloadReorderWitness::from_snapshot(41, 7, revision, Link::Online, None, queue, upcoming, published);
        assert!(snapshot(12, &[1, 2], &[1, 2], false).is_none());
        assert!(snapshot(0, &[1, 2], &[1, 2], true).is_none());
        assert!(snapshot(12, &[1, 1, 2], &[1, 2], true).is_none());
        assert!(snapshot(12, &[1, 2], &[2, 1], true).is_none());
        assert!(snapshot(12, &[1, 2], &[1, 3], true).is_none());
        assert_eq!(DownloadReorderWitness::project(&[1, 8, 99, 2, 2, 0], Some((99, 3)), |id| id == 8), [1, 2]);
    }
}

/// A local UI operation, never serialized into the service request. Distinct
/// even across views, account changes and repeated actions in one direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkshopMutationTicket {
    pub owner: SteamId,
    pub app_id: AppId,
    pub file_id: u64,
    pub subscribe: bool,
    attempt: u64,
}

impl WorkshopMutationTicket {
    pub fn new(owner: SteamId, app_id: AppId, file_id: u64, subscribe: bool) -> Option<Self> {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if owner == 0 || app_id == 0 || file_id == 0 { return None; }
        let attempt = NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).ok()?;
        Some(Self { owner, app_id, file_id, subscribe, attempt })
    }

    pub fn may_dispatch(self, owner: SteamId, online: bool) -> bool {
        online && self.owner == owner && owner != 0 && self.app_id != 0 && self.file_id != 0 && self.attempt != 0
    }
}

/// Region observed in an authenticated Store queue snapshot. A legacy
/// response with no country is a known domain, not a wildcard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscoveryQueueRegion(Option<[u8; 2]>);

impl DiscoveryQueueRegion {
    pub const LEGACY_DEFAULT: Self = Self(None);

    pub fn explicit(code: &str) -> Option<Self> {
        let [a, b] = *code.as_bytes() else { return None; };
        (a.is_ascii_alphabetic() && b.is_ascii_alphabetic())
            .then(|| Self(Some([a.to_ascii_uppercase(), b.to_ascii_uppercase()])))
    }

    fn wire_code(self) -> Option<String> {
        self.0.map(|[a, b]| [char::from(a), char::from(b)].into_iter().collect())
    }
}

/// A write carries the exact field the user saw; it cannot be constructed
/// from a desired value alone or from an unknown/ambiguous displayed field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscoveryPreferenceEdit {
    kind: u8,
    region: DiscoveryQueueRegion,
    index: u8,
    before: bool,
    wanted: bool,
}

impl DiscoveryPreferenceEdit {
    pub fn intent(self) -> (u8, bool) { (self.index, self.wanted) }
}

/// Readback provenance for the current authenticated category. A valid
/// post-write conflict is not a transport error and must not erase the
/// independent GET's current values. AlreadyCurrent proves only a no-op.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryPreferencesVerification {
    Read,
    AlreadyCurrent,
    Matched,
    Mismatch,
    Unverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscoveryPreferencesReadback {
    pub kind: u8,
    pub region: DiscoveryQueueRegion,
    pub change: Option<(u8, bool)>,
    pub values: [Option<bool>; 6],
    pub verification: DiscoveryPreferencesVerification,
}

impl DiscoveryPreferencesReadback {
    pub fn bind_edit(self, kind: u8, index: u8, wanted: bool) -> Option<DiscoveryPreferenceEdit> {
        if !matches!(kind, 0 | 3) || self.kind != kind { return None; }
        let before = self.values.get(usize::from(index)).copied().flatten()?;
        Some(DiscoveryPreferenceEdit { kind, region: self.region, index, before, wanted })
    }

    /// The one-use reply channel still carries its own immutable lease.
    /// Independently check category, intended value and status consistency
    /// before a consumer uses this payload to refresh its panel.
    pub fn matches_request(&self, kind: u8, change: Option<(u8, bool)>) -> bool {
        use DiscoveryPreferencesVerification as V;
        if !matches!(kind, 0 | 3) || self.kind != kind || self.change != change { return false; }
        match change {
            None => self.verification == V::Read,
            Some((index, wanted)) => {
                let Some(actual) = self.values.get(usize::from(index)) else { return false; };
                match self.verification {
                    V::AlreadyCurrent | V::Matched => *actual == Some(wanted),
                    V::Mismatch => *actual == Some(!wanted),
                    V::Unverified => actual.is_none(),
                    V::Read => false,
                }
            }
        }
    }
}

/// Single-use response capability for a native Discovery preferences request.
/// Command is cloneable for the existing host contract, but a cloned command
/// can neither duplicate the RPC nor send a second terminal receipt.
#[derive(Clone)]
pub struct DiscoveryPreferencesReply(
    std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<DiscoveryPreferencesReadback, String>>>>>,
);

impl DiscoveryPreferencesReply {
    pub fn new(reply: tokio::sync::oneshot::Sender<Result<DiscoveryPreferencesReadback, String>>) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(Some(reply))))
    }

    pub(crate) fn take(&self) -> Option<tokio::sync::oneshot::Sender<Result<DiscoveryPreferencesReadback, String>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub(crate) fn reject(&self, reason: &str) {
        if let Some(reply) = self.take() {
            let _ = reply.send(Err(reason.to_owned()));
        }
    }
}

#[cfg(test)]
#[test]
fn w50_discovery_preferences_command_clone_has_one_reply_claim() {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let token = std::sync::Arc::new(());
    let cmd = Command::DiscoveryPreferences {
        owner: 7, launch_epoch: 9, kind: 0, change: Some(DiscoveryPreferenceEdit {
            kind: 0, region: DiscoveryQueueRegion::LEGACY_DEFAULT, index: 0, before: false, wanted: true,
        }),
        request: std::sync::Arc::downgrade(&token),
        reply: DiscoveryPreferencesReply::new(tx),
    };
    let duplicate = cmd.clone();
    let Command::DiscoveryPreferences { reply, .. } = duplicate else { unreachable!() };
    reply.reject("session changed");
    let Command::DiscoveryPreferences { reply, .. } = cmd else { unreachable!() };
    assert!(reply.take().is_none());
    assert_eq!(rx.try_recv().unwrap(), Err("session changed".to_owned()));
}

/// Optional current Steam account Store preferences. This is a distinct
/// source from a discovery queue, never a local filter or a write response.
/// Only the needed fields are materialized: no excluded-tag names, age
/// descriptors, country, or other personal content. This is not serializable
/// or printable, and the current-session consumer must not persist it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreAccountPreferences {
    pub platform_windows: Option<bool>,
    pub platform_mac: Option<bool>,
    pub platform_linux: Option<bool>,
    pub hide_store_broadcast: Option<bool>,
    pub disable_microtrailers: Option<bool>,
    pub excluded_tag_count: Option<usize>,
    /// Sorted, unique, nonzero identities from the same authorized reply.
    /// Missing or ambiguous collection is None, not a verified empty set.
    pub excluded_tag_ids: Option<StoreAccountExcludedTags>,
}

const STORE_ACCOUNT_TAG_LIMIT: usize = 128;

/// Bounded, in-memory identities only. Keep existing settings consumers Copy;
/// a larger valid wire list can still supply the existing presentation count.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StoreAccountExcludedTags {
    ids: [u32; STORE_ACCOUNT_TAG_LIMIT],
    len: usize,
}

impl StoreAccountExcludedTags {
    pub fn as_slice(&self) -> &[u32] {
        &self.ids[..self.len]
    }

    pub(crate) fn from_sorted(ids: &[u32]) -> Option<Self> {
        if ids.len() > STORE_ACCOUNT_TAG_LIMIT || ids.first() == Some(&0)
            || ids.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return None;
        }
        let mut slot = Self { ids: [0; STORE_ACCOUNT_TAG_LIMIT], len: ids.len() };
        slot.ids[..ids.len()].copy_from_slice(ids);
        Some(slot)
    }
}

/// A cloned command shares a single claim; no duplicate read or receipt.
#[derive(Clone)]
pub struct StoreAccountPreferencesReply(
    std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<StoreAccountPreferences, String>>>>>,
);
impl StoreAccountPreferencesReply {
    pub fn new(sender: tokio::sync::oneshot::Sender<Result<StoreAccountPreferences, String>>) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(Some(sender))))
    }
    pub(crate) fn take(&self) -> Option<tokio::sync::oneshot::Sender<Result<StoreAccountPreferences, String>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
    pub(crate) fn reject(&self, reason: &str) {
        if let Some(reply) = self.take() { let _ = reply.send(Err(reason.to_owned())); }
    }
}

#[cfg(test)]
#[test]
fn w52_store_account_command_clone_has_one_read_claim() {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let token = std::sync::Arc::new(());
    let cmd = Command::StoreAccountPreferences {
        owner: 7, launch_epoch: 9, request: std::sync::Arc::downgrade(&token),
        reply: StoreAccountPreferencesReply::new(tx),
    };
    let Command::StoreAccountPreferences { reply, .. } = cmd.clone() else { unreachable!() };
    reply.reject("retired");
    let Command::StoreAccountPreferences { reply, .. } = cmd else { unreachable!() };
    assert!(reply.take().is_none());
    assert!(matches!(rx.try_recv().unwrap(), Err(reason) if reason == "retired"));
}

/// Positive failed read witness; never derive a retry from missing/empty data.
pub fn failed_cloud_pending_key(state: &State) -> Option<cloud::CloudPendingKey> {
    state.failed_cloud_pending_key()
}

/// A read-only request identity bound to the current online connection.
#[derive(Clone, Debug)]
pub struct FamilySettingsRead {
    pub(crate) owner: SteamId,
    pub(crate) epoch: u64,
    pub(crate) connection: std::sync::Weak<()>,
    request: Arc<std::sync::atomic::AtomicBool>,
}

impl FamilySettingsRead {
    pub fn new(state: &State) -> Option<Self> {
        let owner = family::viewer(state)?;
        (state.online() && state.launch_epoch != 0).then_some(())?;
        Some(Self { owner, epoch: state.launch_epoch,
            connection: Arc::downgrade(state.inventory_access.as_ref()?),
            request: Arc::new(std::sync::atomic::AtomicBool::new(false)) })
    }

    pub fn matches_state(&self, state: &State) -> bool {
        state.online() && family::viewer(state) == Some(self.owner)
            && state.launch_epoch == self.epoch
            && state.inventory_access.as_ref().is_some_and(|key| self.connection.ptr_eq(&Arc::downgrade(key)))
    }

    pub fn same_request(&self, other: &Self) -> bool {
        self.owner == other.owner && self.epoch == other.epoch
            && self.connection.ptr_eq(&other.connection) && Arc::ptr_eq(&self.request, &other.request)
    }

    pub(crate) fn take(&self) -> bool {
        !self.request.swap(true, std::sync::atomic::Ordering::AcqRel)
    }
}

/// A refusal belongs to this admission only; it is never a MoveFinished
/// event or a receipt for an older/newer worker on the same AppID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveAdmissionDenial {
    Running,
    Downloading,
    FileBusy,
    PendingTask,
    SignIn,
    StorageChanged,
    Unavailable,
}

impl MoveAdmissionDenial {
    /// Existing UI translation keys; do not attach the reason to an AppID.
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Running => "Available when no game is running",
            Self::Downloading => "Wait for the download to finish first.",
            Self::FileBusy => "Another operation is in progress. Please wait.",
            Self::PendingTask => "Review the pending task in Downloads first.",
            Self::SignIn => "Sign in",
            Self::StorageChanged => "Storage or session changed. Review the move again.",
            Self::Unavailable => "Unavailable",
        }
    }
}

/// Transport/admission status is intentionally separate from worker progress.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveAdmissionView {
    Clear,
    Waiting,
    OtherSource,
    Rejected(MoveAdmissionDenial),
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl MoveAdmissionView {
    pub fn blocks_move(self) -> bool {
        matches!(self, Self::Waiting | Self::OtherSource)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
enum MoveAdmissionPhase {
    Queued,
    Claimed,
    Accepted(odin_storage::MoveTicket),
    Rejected(MoveAdmissionDenial),
}

/// A single UI-originated request with a shared, one-shot acceptance cell.
/// The actor owns the cell's only terminal admission writes. An uncertain
/// send remains occupied; neither an unrelated AppID event nor timeout
/// authorizes a replay of the user's reviewed selection.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
pub struct MoveAdmissionRequest {
    owner: SteamId,
    login_epoch: u64,
    attempt: u64,
    game: model::InstalledGame,
    destination: PathBuf,
    selection: odin_storage::Selection,
    phase: Arc<std::sync::Mutex<MoveAdmissionPhase>>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl MoveAdmissionRequest {
    fn matches_source(&self, game: &model::InstalledGame) -> bool {
        let g = &self.game;
        (g.app_id, &g.library, &g.install_dir, g.last_updated, g.size_on_disk, g.state)
            == (game.app_id, &game.library, &game.install_dir, game.last_updated, game.size_on_disk, game.state)
    }

    pub(crate) fn claim(&self) -> bool {
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*phase, MoveAdmissionPhase::Queued) { return false; }
        *phase = MoveAdmissionPhase::Claimed;
        true
    }

    pub(crate) fn reject(&self, reason: MoveAdmissionDenial) {
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*phase, MoveAdmissionPhase::Queued | MoveAdmissionPhase::Claimed) {
            *phase = MoveAdmissionPhase::Rejected(reason);
        }
    }

    pub(crate) fn accept(&self, ticket: &odin_storage::MoveTicket) -> bool {
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*phase, MoveAdmissionPhase::Claimed)
            || !ticket.matches_session(self.owner, self.login_epoch)
            || !ticket.matches_source(&self.game)
            || ticket.selection() != &self.selection
        {
            return false;
        }
        *phase = MoveAdmissionPhase::Accepted(ticket.clone());
        true
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Default)]
struct MoveAdmissionRegistry {
    scope: Option<(SteamId, u64)>,
    next: u64,
    jobs: std::collections::HashMap<AppId, MoveAdmissionRequest>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl MoveAdmissionRegistry {
    fn observe(&mut self, state: &State) -> bool {
        if state.phase != state::Phase::LoggedIn || state.steam_id == 0
            || state.launch_epoch == 0 || state.account == "demo"
        {
            return false;
        }
        let scope = Some((state.steam_id, state.launch_epoch));
        if self.scope != scope {
            // The engine's next_launch_epoch is monotonic within this Client.
            // A stale view must never roll the registry back to its old owner.
            if self.scope.is_some_and(|(_, epoch)| state.launch_epoch <= epoch) {
                return false;
            }
            // The old command retains its own cell and may still reply. It
            // cannot write any entry of this new authenticated generation.
            self.jobs.clear();
            self.scope = scope;
        }
        true
    }

    fn view(&mut self, state: &State, game: &model::InstalledGame,
        selected: impl FnOnce(&MoveAdmissionRequest) -> bool) -> MoveAdmissionView {
        if !self.observe(state) { return MoveAdmissionView::Clear; }
        let Some(request) = self.jobs.get(&game.app_id) else { return MoveAdmissionView::Clear; };
        let phase = request.phase.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let MoveAdmissionPhase::Accepted(ref ticket) = phase
            && state.move_status(game.app_id).is_some_and(|snapshot| &snapshot.ticket == ticket)
        {
            // Only the actual matching MoveAccepted reduction takes over.
            // Until then, even a real actor acceptance cell is not UI progress.
            self.jobs.remove(&game.app_id);
            return MoveAdmissionView::Clear;
        }
        let exact = request.matches_source(game) && selected(request);
        match phase {
            MoveAdmissionPhase::Rejected(reason) => {
                if exact { MoveAdmissionView::Rejected(reason) }
                else { MoveAdmissionView::Clear }
            }
            _ if exact => MoveAdmissionView::Waiting,
            _ => MoveAdmissionView::OtherSource,
        }
    }
}

/// One explicit profile-review retry. The UI owns the sole strong request
/// handle; the authenticated State owns a revocable connection witness.
/// Neither the worker nor a receipt can keep a retired request alive.
#[derive(Clone, Debug)]
pub struct ProfileReviewRequest {
    viewer: SteamId,
    login: u64,
    subject: SteamId,
    page: u32,
    connection: std::sync::Weak<std::sync::atomic::AtomicBool>,
    request: std::sync::Weak<()>,
}

impl ProfileReviewRequest {
    pub fn scope(&self) -> (SteamId, u64, SteamId, u32) {
        (self.viewer, self.login, self.subject, self.page)
    }

    pub fn same_request(&self, other: &Self) -> bool {
        self.scope() == other.scope() && self.connection.ptr_eq(&other.connection)
            && self.request.ptr_eq(&other.request)
    }

    pub(crate) fn live(&self) -> bool {
        self.viewer != 0 && self.login != 0 && self.subject != 0 && self.page != 0
            && self.request.strong_count() != 0 && self.connection.upgrade().is_some_and(|retired|
                !retired.load(std::sync::atomic::Ordering::Acquire))
    }

    pub(crate) fn current(&self, viewer: SteamId, login: u64, online: bool) -> bool {
        online && self.viewer == viewer && self.login == login && self.live()
    }
}

/// An ordinary Profile read's internal actor-owned admission/terminal
/// receipt. Unlike the explicit retry ticket, only the actor connection
/// owns the strong transport token. No wire format or extra read is implied.
#[derive(Clone)]
pub struct ProfileReviewRead {
    viewer: SteamId,
    login: u64,
    subject: SteamId,
    page: u32,
    order: u64,
    connection: std::sync::Weak<()>,
    // State alone records acceptance of the exact terminal. The UI marker
    // is neither a request token nor a new permission, and is revoked on
    // replacement/connection transition or rejected replay.
    accepted: Arc<std::sync::atomic::AtomicBool>,
    result: Option<Result<model::UserReviews,String>>,
}
impl std::fmt::Debug for ProfileReviewRead {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        let phase=match &self.result{None=>"started",Some(Ok(_))=>"success",Some(Err(_))=>"failed"};
        f.debug_struct("ProfileReviewRead").field("phase",&phase).finish_non_exhaustive()
    }
}
impl ProfileReviewRead {
    /// Non-authorizing terminal routing witness for the UI request marker.
    /// It carries no review content and cannot revive a retired connection.
    pub fn terminal_scope_for(&self,viewer:SteamId)->Option<(SteamId,u64,SteamId,u32)>{
        (self.result.is_some() && self.current(viewer,self.login,true)
            && self.accepted.load(std::sync::atomic::Ordering::Acquire))
            .then_some((self.viewer,self.login,self.subject,self.page))
    }
    pub(crate) fn current(&self,viewer:SteamId,login:u64,online:bool)->bool {
        online && viewer!=0 && login!=0 && self.viewer==viewer && self.login==login
            && self.subject!=0 && self.page!=0 && self.order!=0 && self.connection.strong_count()>0
    }
    pub(crate) fn same_read(&self,other:&Self)->bool {
        self.viewer==other.viewer && self.login==other.login && self.subject==other.subject
            && self.page==other.page && self.order==other.order && self.connection.ptr_eq(&other.connection)
            && Arc::ptr_eq(&self.accepted,&other.accepted)
    }
}

#[derive(Clone)]
pub enum Command {
    /// Log in with account name and password.
    LoginPassword { account: String, password: String },
    /// Log in by scanning a QR code with the Steam Mobile app.
    LoginQr,
    /// Whether an interactive password/QR login should persist credentials to disk.
    SetRememberLogin(bool),
    /// Log in with a refresh token saved from an earlier login.
    LoginSaved { account: String },
    /// Start a saved account in offline mode, from what was cached at its
    /// last sign-in (no network needed).
    StartOffline { account: String },
    /// Leave offline mode / reconnect now.
    GoOnline,
    /// Explicit reviewed request; legacy background recovery remains GoOnline.
    GoOnlineScoped(GoOnlineRequest),
    /// Explicit one-use continuation of a currently advertised private
    /// StoreOs coverage sweep. Contains no app IDs or new query.
    ResumeStoreOsCoverage(StoreOsResumeOffer),
    /// Disconnect from Steam and keep going in offline mode.
    GoOffline,
    /// Answer a Steam Guard prompt.
    SubmitCode(String),
    /// Give up on the login in progress.
    CancelLogin,
    /// Remove a saved login from this machine.
    ForgetAccount { account: String },
    SetPersonaState(PersonaState),
    /// Start an installed game from its folder.
    Launch { app_id: AppId, install_dir: PathBuf, args: LaunchArgs },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    LaunchSelected { ticket: LaunchCopyTicket, args: LaunchArgs },
    /// Start a game without the Steam Cloud check (after a conflict, "play anyway").
    LaunchWithoutCloud { app_id: AppId, install_dir: PathBuf, args: LaunchArgs },
    /// Answer exactly one pending handoff. No remembered consent.
    ResolveSteamHandoff { app_id: AppId, request_id: u64, allow: bool, feedback: Option<SteamHandoffReply> },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    ResolveSteamExit { app_id: AppId, request_id: u64, allow: bool },
    /// Stop compiling a game's shaders and start it now.
    SkipShaderCompile { app_id: AppId },
    /// Skip only the shader worker identified by a currently visible preparation receipt.
    SkipShaderCompileScoped { ticket: ShaderPreparationTicket },
    /// Where Steam keeps `userdata`, and games with Steam Cloud turned off.
    CloudSettings { steam_root: Option<PathBuf>, disabled: Vec<AppId> },
    /// Complete settings for the current account. Global off applies to future
    /// library entries too and never discards per-title exclusions.
    CloudPreferences { account: SteamId, steam_root: Option<PathBuf>, enabled: bool, disabled: Vec<AppId> },
    /// Sync a game's saves now. Use Client::resolve_cloud to attach the
    /// report for side choices. Bare names alone cannot authorize writes.
    CloudSync { app_id: AppId, install_dir: PathBuf, mode: cloud::Mode, keep_local: Vec<String>, keep_cloud: Vec<String>, then_launch: Option<LaunchArgs> },
    /// Delete files from a game's Steam Cloud (`CloudFile::raw` names),
    /// then report the cloud again.
    CloudDelete { app_id: AppId, install_dir: PathBuf, names: Vec<String> },
    /// Cancel this preparation only. Never turn a late click into a game stop.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    CancelLaunch { scope: LaunchScope },
    CancelHeldCloudLaunch { scope: LaunchScope },
    ReviewCloudChoice { ticket: CloudChoiceTicket, install_dir: PathBuf, keep_local: Vec<String>, keep_cloud: Vec<String>, then_launch: Option<LaunchArgs> },
    CancelCloudChoice { ticket: CloudChoiceTicket },
    /// Continue the exact authenticated held review without selecting either save.
    PlayWithoutCloudChoice { ticket: CloudChoiceTicket, install_dir: PathBuf },
    ContinueFailedCloudLaunch(CloudFailureTicket),
    /// Explicit Abort Game on the currently displayed local launch stage.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    AbortPendingLaunch { scope: LaunchScope, ticket: LaunchAbortTicket },
    /// Close a running game (and the processes it started).
    StopGame { app_id: AppId },
    /// Exact instance reviewed when the UI opened the stop confirmation.
    StopGameReviewed { ticket: StopReviewTicket },
    /// Fresh explicit second confirmation (not a retry or automatic escalation).
    ForceExitReviewed { ticket: ForceExitReviewTicket },
    CancelForceExitReview { ticket: ForceExitReviewTicket },
    /// For developers: let a game started by hand (a debugger, a test probe)
    /// use this session's Steam features. Answered with
    /// [`Event::GameAttached`]; nothing is reported to Steam as played.
    AttachGame { app_id: AppId, install_dir: PathBuf },
    /// The player accepted an invite (or "Join game") for a game that's
    /// running: hand it to the game like Steam does (GameLobbyJoinRequested_t
    /// for "+connect_lobby <id>", else GameRichPresenceJoinRequested_t).
    /// Start a game that isn't running with `connect` as its arguments instead.
    JoinRunningGame { app_id: AppId, friend: SteamId, connect: String },
    SendMessage { to: SteamId, text: String },
    SendChatAttachment { recipient: ChatRecipient, attachment: ChatAttachment },
    /// Invite a friend into the running game's lobby: lets them in (private
    /// lobbies) and sends a game invite that joins it.
    InviteToLobby { owner: SteamId, app_id: AppId, lobby: u64, friend: SteamId },
    InviteToLobbyScoped(LobbyInviteRequest),
    /// Send a friend request, or accept one you received.
    AddFriend { steam_id: SteamId },
    /// Remove a friend, or ignore a friend request.
    RemoveFriend { steam_id: SteamId },
    /// Decide one observed incoming/outgoing request, never a general friend removal.
    DecideFriendRequest(FriendRequestAction),
    /// Set (or clear, with `None`) your nickname for someone.
    SetNickname { steam_id: SteamId, nickname: Option<String> },
    SetNicknameScoped(NicknameEditRequest),
    /// Block (or unblock) all communication with someone.
    BlockFriend { steam_id: SteamId, block: bool },
    /// Ask a game server about itself ("ip:port").
    QueryServer { addr: String },
    /// Browse Internet master game servers matching a `\key\value` filter.
    BrowseGameServers { request_id: u64, filter: String, max: u32 },
    /// Discover game servers on the LAN via UDP A2S_INFO broadcast.
    DiscoverLanServers { request_id: u64 },
    /// Read A2S info and optionally players/rules for a single browser visit.
    QueryBrowserServer { request_id: u64, addr: String, details: bool },
    /// Load Steam Community's "Recently Played With" coplay list.
    LoadRecentPlayers,
    /// Tell a friend you're typing.
    Typing { to: SteamId },
    /// Fetch recent chat history with a friend.
    LoadHistory { friend: SteamId },
    /// Read the previous DM page, only with the original actor-issued frontier.
    ReadOlderDirectHistory(friend_history_cursor::Frontier),
    /// Load all group chats you belong to.
    LoadChatGroups,
    /// Mark a group chat as active in this session and fetch its full state (channels, members, roles).
    OpenChatGroup { group_id: GroupChatId },
    /// Fetch message history for a group chat channel (`before`: `(server_timestamp, ordinal)` for older messages).
    LoadGroupHistory { group_id: GroupChatId, chat_id: ChatRoomId, before: Option<(u32, u32)> },
    SendGroupMessage { group_id: GroupChatId, chat_id: ChatRoomId, text: String },
    AckFriendMessage { friend: SteamId, timestamp: u32 },
    AckGroupMessage { group_id: GroupChatId, chat_id: ChatRoomId, timestamp: u32 },
    /// Create a new group chat with optional initial name and invited friends.
    CreateChatGroup { name: Option<String>, invitees: Vec<SteamId> },
    InviteToChatGroup { owner: SteamId, group_id: GroupChatId, chat_id: Option<ChatRoomId>, friend: SteamId },
    JoinChatGroup { group_id: Option<GroupChatId>, chat_id: Option<ChatRoomId>, invite_code: Option<String> },
    LeaveChatGroup { group_id: GroupChatId },
    SaveChatGroup { group_id: GroupChatId, name: String },
    RenameChatGroup { group_id: GroupChatId, name: String },
    SetChatGroupTagline { group_id: GroupChatId, tagline: String },
    CreateChatChannel { group_id: GroupChatId, name: String, allow_voice: bool },
    RenameChatChannel { group_id: GroupChatId, chat_id: ChatRoomId, name: String },
    DeleteChatChannel { group_id: GroupChatId, chat_id: ChatRoomId },
    CreateGroupInviteLink { group_id: GroupChatId, chat_id: Option<ChatRoomId>, seconds_valid: u32 },
    LoadGroupInviteLinks { group_id: GroupChatId },
    DeleteGroupInviteLink { group_id: GroupChatId, code: String },
    ResolveGroupInvite { invite: GroupInviteRef },
    GroupScoped(GroupRequest),
    KickGroupMember { group_id: GroupChatId, steam_id: SteamId, expiration_secs: i32 },
    BanGroupMember { group_id: GroupChatId, steam_id: SteamId, ban: bool },
    LoadGroupBanList { group_id: GroupChatId },
    UpdateGroupReaction { group_id: GroupChatId, chat_id: ChatRoomId, timestamp: u32, ordinal: u32, reaction_type: i32, reaction: String, add: bool },
    DeleteGroupMessages { group_id: GroupChatId, chat_id: ChatRoomId, messages: Vec<(u32, u32)> },
    SetGroupNotificationPrefs { group_id: GroupChatId, unread_muted: bool, desktop_level: Option<i32> },
    SearchGroupMembers { group_id: GroupChatId, query: String },
    /// Fetch someone's profile background, frame and bio.
    LoadProfile { steam_id: SteamId },
    /// Fetch one game's inventory for an account (753/6 is the Steam
    /// inventory: cards, backgrounds, emoticons). `language` is Steam's name.
    LoadInventory { steam_id: SteamId, app_id: AppId, context_id: u64, language: String },
    /// Send a trade offer (`token` from the partner's trade URL, for non-friends).
    SendTradeOffer { ticket: Arc<()>, partner: SteamId, token: Option<String>, message: String, give: Vec<model::TradeAsset>, take: Vec<model::TradeAsset> },
    /// Find every game that has items in an account's inventory.
    LoadInventoryApps { steam_id: SteamId },
    /// Community Market price of an item in your wallet currency. `full` also
    /// reads the order book (highest buy order, cheapest listing in cents).
    /// retry_web is only set by an explicit native Retry activation.
    MarketPrice { app_id: AppId, hash_name: String, currency: i32, country: String, full: bool, retry_web: bool },
    /// List an item on the Community Market. `receive` is what you get, in cents.
    /// The request may take effect without a further confirmation prompt.
    SellItem { ticket: Arc<()>, currency: i32, app_id: AppId, context_id: u64, asset_id: u64, amount: u64, receive: u64 },
    LoadMyListings,
    LoadMarketHistory,
    /// Your profile's editable details, privacy, owned items, themes, and featured badge.
    LoadProfileEdit { language: String },
    /// Read the current actor's startup-movie ownership over CM alone.
    LoadStartupMovies { language: String },
    SaveProfileInfo(Box<model::ProfileEdit>),
    SaveGeneralProfile { ticket: profile_edit::GeneralTicket, values: profile_edit::GeneralValues },
    ReadGeneralProfile { write: profile_edit::GeneralTicket, attempt: profile_edit::GeneralTicket },
    SaveProfilePrivacy(model::ProfilePrivacy),
    /// Upload a picture file as your avatar.
    UploadAvatar { path: std::path::PathBuf },
    /// Equip a profile item (0 background, 1 mini profile background, 2 avatar
    /// frame, 3 animated avatar); `id` 0 takes it off.
    EquipProfileItem { kind: u8, id: u64 },
    /// Steam's "Full Screen" vs "Original Size" flag for an equipped background.
    SetBackgroundFullScreen { id: u64, full: bool },
    /// Feature a community badge on your profile (0 takes it off).
    SetFavoriteBadge { badge: u32 },
    SetProfileTheme(String),
    /// Countries, a country's states, or a state's cities.
    LoadLocations { country: Option<String>, state: Option<String> },
    /// Your library collections from Steam (Favorites, Hidden, your own).
    LoadSteamCollections,
    /// Write library collections to Steam: `save` are created or replaced
    /// (by Steam id), `delete` removed.
    SaveSteamCollections {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        owner: SteamId,
        save: Vec<(String, collections::Entry)>, delete: Vec<String>,
    },
    /// Comments on a profile (newest first), from `start`.
    LoadComments { steam_id: SteamId, start: u32 },
    /// An exact selected comment page on one authenticated visit.
    LoadCommentsForVisit { read: social::CommentPageRead },
    /// A profile's showcases (favorite game, group, artwork…). `language` is Steam's name.
    LoadShowcases { steam_id: SteamId, language: String },
    /// Steam's profile page: right column, top friends, recent activity.
    LoadProfilePage { steam_id: SteamId, language: String, read: model::ProfilePageRead },
    /// A profile's previous names.
    LoadAliases { steam_id: SteamId },
    /// The SteamID behind a custom profile URL (steamcommunity.com/id/<vanity>).
    ResolveProfileUrl { vanity: String },
    /// Clear your own previous names.
    ClearAliases,
    /// Leave a comment on a profile.
    PostComment { steam_id: SteamId, text: String },
    /// Delete a comment (on your profile, or one you wrote).
    DeleteComment { steam_id: SteamId, comment_id: u64 },
    LoadBadges { steam_id: SteamId },
    /// A page (1-based) of a profile's reviews.
    LoadReviews { steam_id: SteamId, page: u32 },
    /// Explicit current-profile Retry; never publishes into the legacy sidebar cache.
    LoadProfileReviewsScoped { request: ProfileReviewRequest },
    /// A game's reviews (Steam language name or "all"). `cursor`: the next
    /// page after the ones loaded (`AppReviews::cursor`); `None` for the first.
    LoadAppReviews { app_id: AppId, language: String, cursor: Option<String>, filter: model::ReviewFilter },
    /// Public feed read consumed only by the review window that owns the request.
    LoadAppReviewsScoped { app_id: AppId, language: String, cursor: Option<String>,
        filter: model::ReviewFilter, request: std::sync::Weak<()> },
    /// Your store discovery queue (`rebuild` skips the current one and asks Steam for a fresh dozen).
    LoadDiscoveryQueue { country: String, rebuild: bool },
    /// Same queue request, scoped to one current logged-in presentation.
    /// The caller retains the sole strong request handle while current.
    LoadDiscoveryQueueScoped { country: String, rebuild: bool, owner: SteamId,
        launch_epoch: u64, request: std::sync::Weak<()> },
    /// Read or explicitly change one flag in the current authenticated Store
    /// queue (kind 0 New or 3 EveryNewRelease). None is read-only. The caller
    /// holds the sole strong request token for the owning presentation.
    DiscoveryPreferences { owner: SteamId, launch_epoch: u64, kind: u8,
        change: Option<DiscoveryPreferenceEdit>, request: std::sync::Weak<()>, reply: DiscoveryPreferencesReply },
    /// Scoped open or a user-confirmed, single-consumption feedback action.
    CompatibilityFeedback(compatibility_feedback::Dispatch),
    /// Read-only global Store account preferences through the current authenticated CM.
    StoreAccountPreferences { owner: SteamId, launch_epoch: u64,
        request: std::sync::Weak<()>, reply: StoreAccountPreferencesReply },
    /// Load your Steam Points Shop balance.
    LoadPointsBalance,
    /// Mark a game in your discovery queue as seen ("Next in queue").
    SkipDiscoveryQueueItem { app_id: AppId, owner: SteamId, request: std::sync::Weak<()> },
    /// "Not interested" (or undo it) on a store game.
    IgnoreApp { app_id: AppId, ignore: bool },
    /// Follow or unfollow a game's store hub.
    FollowApp { app_id: AppId, follow: bool },
    /// Your own review of a game, if any.
    LoadMyReview { app_id: AppId },
    /// Write or replace your review of a game.
    PostReview { app_id: AppId, ticket: Arc<()>, request: Arc<()>, text: String, recommended: bool, public: bool, allow_comments: bool, language: String },
    DeleteReview { app_id: AppId, ticket: Arc<()>, request: Arc<()> },
    /// The store's personal picks (discovery queues, friends, tags).
    LoadStoreRecommendations { ticket: store_recs::StoreRecsTicket },
    /// The groups a profile belongs to.
    LoadGroups { steam_id: SteamId },
    /// A game's trading-card collection on a profile (`foil`: the foil set).
    LoadCardSet { steam_id: SteamId, app_id: AppId, foil: bool },
    LoadNotifications,
    #[doc(hidden)]
    NotificationPreferences(NotificationPreferencesRequest),
    #[doc(hidden)]
    WishlistCategoryNotifications(WishlistCategoryRequest),
    #[doc(hidden)]
    PrivateApps(PrivateAppRequest),
    #[doc(hidden)]
    ReadChatPolicy(chat_policy::ChatPolicyRequest),
    #[doc(hidden)]
    ReadTextFilterWords(chat_policy::TextFilterWordsRequest),
    #[doc(hidden)]
    ReadBigPictureGroup(session::group_board::Request),
    /// Mark only these explicitly observed notification IDs as read.
    MarkNotificationsRead { ticket: std::sync::Weak<()>, ids: Vec<u64>, read: NotificationReadRequest },
    /// Your Steam Support requests.
    LoadSupportTickets,
    /// The messages in one support request.
    LoadSupportTicket { id: String, url: String },
    /// Authenticated Support presentation read. The UI owns the revocable lease.
    LoadScopedSupport { read: support::ReadRequest, url: Option<String> },
    /// Steam Guard, authenticator, phone, remembered devices (read only).
    LoadAccountSecurity,
    /// Purchase history: the first page, or the next after `cursor`.
    LoadPurchases { language: String, cursor: Option<String> },
    /// Licenses and product key activations.
    LoadLicenses { language: String },
    /// Your Steam Family and its shared library.
    LoadFamily { language: String },
    /// Explicit read-only retry of the current failed owner queue read.
    RetryCloudPending(cloud::CloudPendingKey),
    /// A real Settings roster read, not an unsolicited roster observation.
    LoadSettingsFamily { request: FamilySettingsRead, language: String },
    RecheckFamilyCopies(family::FamilyRecheckRequest),
    ReadInitialFamilyRunning(family::InitialFamilyRunningRead),
    /// Create a new Steam Family with you as its first adult member.
    CreateFamily { name: String, language: String },
    /// Rename your Steam Family (adult role required).
    RenameFamily { family_id: u64, name: String, language: String },
    /// Invite a Steam user to your family.
    InviteToFamily { family_id: u64, steam_id: SteamId, role: model::FamilyRole, language: String },
    /// Cancel a pending outgoing invite, or decline an incoming invite (`steam_id == me`).
    CancelFamilyInvite { family_id: u64, steam_id: SteamId, language: String },
    /// Resend a pending family invitation.
    ResendFamilyInvite { family_id: u64, steam_id: SteamId },
    /// Accept a pending invitation and join a Steam Family.
    JoinFamily { family_id: u64, language: String },
    /// Remove a member from the family, or leave the family (`steam_id == me`).
    RemoveFromFamily { family_id: u64, steam_id: SteamId, language: String },
    /// Delete a Steam Family (adult role required).
    DeleteFamily { family_id: u64, language: String },
    /// Play `lender`'s copy of a family-shared game.
    SetPreferredLender { request_id: u64, family_id: u64, app_id: AppId, lender: SteamId },
    CancelListing { ticket: Arc<()>, listing_id: u64 },
    CancelBuyOrder { ticket: Arc<()>, order_id: u64 },
    /// Fetch the games on someone's profile with their playtime.
    LoadPlayerGames { steam_id: SteamId, language: String },
    /// Your achievement progress (unlocked / total) for these games.
    LoadAchievementProgress { app_ids: Vec<AppId> },
    /// A game's achievements with which ones you've unlocked.
    LoadAchievements { app_id: AppId, language: String },
    CheckAchievementUnlocks { app_id: AppId, language: String, since: u64, seen: Vec<u32> },
    /// Redeem a product key (CD key).
    ActivateKey { key: String },
    /// Install or update a game (queued; one download runs at a time).
    Install(download::InstallRequest),
    /// Separate frozen DLC intent. Never downgrade this to a legacy Install.
    SubmitFrozenDlc(download::FrozenDlcPlan),
    /// Nonpersistent, per-login language-content confirmation.
    SubmitLanguage(game_language::ContentRequest),
    /// Revoke an unadmitted frozen review, never another worker by AppID.
    CancelFrozenDlc { owner: SteamId, login_epoch: u64, app_id: AppId, ticket: u64 },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    AutoInstall(download::InstallRequest, download::AutomaticUpdateIntent),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    HeldDownload { ticket: u64, visit: u64, action: download::held::Action },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    ReconnectHeldDownload(HeldReconnectAttempt),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    RetryQueueSave,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    GameDownloadPause { job: u64, game: AppId, playing: bool },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    ManualDownloadScoped(ManualDownloadRequest),
    PauseDownload { app_id: AppId },
    ResumeDownload { app_id: AppId },
    CancelDownload { app_id: AppId },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    CancelReviewedDownload { owner: SteamId, app_id: AppId, expected: download::held::CancelTarget, online: bool },
    /// Put the queued downloads in this order (games left out keep their
    /// place after the ones listed). The running download isn't touched.
    ReorderDownloads(Vec<AppId>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    ReorderDownloadsChecked(DownloadReorderRequest),
    /// Whether downloads may resume by themselves on startup ("Automatic
    /// updates"). Sent at launch and whenever the setting changes.
    SetAutoDownloads(bool),
    /// Measure every download region from this PC, scoped to the originating login and request.
    ProbeRegions { owner: SteamId, epoch: u64, request_id: u64 },
    /// Download from this Steam region (`None` = automatic), or prefer one
    /// content host (a partner CDN such as Akamai).
    DownloadRegion { cell_id: Option<u32>, host: Option<String> },
    /// Speed limit (KB/s, 0 = none) and parallel chunk downloads.
    DownloadLimits { limit_kbps: u64, concurrency: u32 },
    ApplyDownloadSettings { owner: SteamId, epoch: u64, request_id: u64, settings: DownloadSettings },
    PeerContentSettings(peer_content::PeerContentRequest),
    /// Unsubscribe from a workshop item (Steam removes it from the game).
    UnsubscribeWorkshop { app_id: AppId, file_id: u64 },
    /// Only the specific confirmation that offers to remove downloaded files.
    UnsubscribeWorkshopAndDeleteLocal { owner: SteamId, app_id: AppId, file_id: u64 },
    /// Browse a game's Workshop. `query_type` is Steam's
    /// EPublishedFileQueryType (0 top rated, 1 newest, 3 trending, 9 most subscribed, 12 text search).
    WorkshopQuery { request_id: u64, language: String, app_id: AppId, query_type: u32, page: u32, search: String, days: u32, tags: Vec<String> },
    /// Native Workshop query: failures go only to the requesting view.
    QueryNativeWorkshop { request_id: u64, language: String, app_id: AppId, query_type: u32, page: u32, search: String, days: u32, tags: Vec<String> },
    WorkshopSubscribe { app_id: AppId, file_id: u64 },
    /// Subscribe or unsubscribe-and-keep, bound to its original local attempt.
    WorkshopMutation(WorkshopMutationTicket),
    /// Independent authenticated Workshop favorite read/change, with single-use reply.
    WorkshopFavorite(workshop::FavoriteRequest),
    /// Exact authenticated Workshop vote read or explicitly confirmed update.
    WorkshopVote(workshop::VoteRequest),
    /// Check an installed game's files against Steam's manifests, shown on
    /// the Downloads page like Steam's "Verify integrity of game files".
    VerifyGame {
        game: model::InstalledGame, steam_root: PathBuf,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        selection: Result<local::odin_storage::LibraryId, local::odin_storage::StorageError>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        qa_request: Option<VerifyQaRequest>,
    },
    CancelVerify { app_id: AppId },
    /// Native independent read-only check. It never starts a download/repair.
    VerifyGameScoped { request: IntegrityVerifyRequest },
    /// Stop only the exact accepted integrity worker, not a download or newer check.
    CancelVerifyScoped { ticket: IntegrityVerifyTicket },
    /// Move an installed game (and its manifest / workshop content) to another library folder.
    MoveGame {
        game: model::InstalledGame, dest_library: PathBuf,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        selection: Result<odin_storage::Selection, local::odin_storage::StorageError>,
    },
    /// Initial admission for the exact reviewed native move, not worker progress.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    MoveGameReviewed(MoveAdmissionRequest),
    CancelMove { app_id: AppId },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    CancelMoveScoped { ticket: odin_storage::MoveTicket },
    /// Back up an installed game's manifest and files into `dest_dir`.
    BackupGame {
        game: model::InstalledGame, dest_dir: PathBuf,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        selection: (local::odin_storage::LibraryId, local::odin_storage::BackupFolder),
    },
    CancelBackup { app_id: AppId },
    /// Restore a game backup (Aurora or standard Steam `.acf` backup) into `dest_library`.
    RestoreGame {
        backup_dir: PathBuf, dest_library: PathBuf,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        selection: (local::odin_storage::LibraryId, local::manage::BackupInfo),
    },
    CancelRestore,
    /// Add a free-to-play game to the account, like Steam's "Play Game" /
    /// "Add to Library" on a free game's store page.
    RequestFreeLicense { app_id: AppId },
    /// Download every subscribed Workshop item of an installed game that
    /// is missing or outdated (also done before each launch, like Steam).
    SyncWorkshop { app_id: AppId },
    /// Native UI already bound this manual attempt to one scanned copy.
    SyncWorkshopScoped(workshop::SyncTicket),
    /// Inspect Steam Input controller configurations (local + Workshop + official) for a game.
    InspectInputConfig { key: LayoutRequest, install_dir: PathBuf },
    QueryControllerLayouts { key: LayoutRequest, cursor: Option<CommunityCursor> },
    QueryControllerLayoutsScoped { key: LayoutRequest, cursor: Option<CommunityCursor>,
        owner: model::SteamId, epoch: u64, visit: std::sync::Weak<()>, query: CommunityQuery },
    /// Memory-only review and PICS-only official source report, separate
    /// from the cache-writing download path and active-selection inspection.
    ReviewCommunityLayout { owner: model::SteamId, epoch: u64, app_id: AppId,
        device: (String, u32), visit: std::sync::Weak<()>, row: CommunityLayout,
        reply: Arc<std::sync::Mutex<Option<std::sync::mpsc::SyncSender<Result<LayoutDocument, String>>>>> },
    ReadOfficialControllerSources { owner: model::SteamId, epoch: u64, app_id: AppId,
        device: (String, u32), visit: std::sync::Weak<()>,
        reply: Arc<std::sync::Mutex<Option<std::sync::mpsc::SyncSender<Result<InputConfigReport, String>>>>> },
    DownloadControllerLayout { ticket: CommunityDownload },
    /// Explicit read-only current Steam Input selection/preview, not a personal catalog.
    InspectCurrentControllerConfig { lookup: CurrentControllerLookup },
    /// The game's own Workshop tag groups (for filters).
    LoadWorkshopTags { app_id: AppId, language: String, request_id: u64 },
    LoadWishlist { ticket: Arc<()> },
    WishlistAdd { app_id: AppId, ticket: Arc<()> },
    WishlistRemove { app_id: AppId, ticket: Arc<()> },
    /// Put wishlisted `app_id` at `to` (0-based in "Your rank" order).
    WishlistMove { app_id: AppId, to: usize, ticket: Arc<()> },
    LoadCart { ticket: Arc<()> },
    /// Add a package to the cart, optionally as a gift for a friend.
    /// Add a copy to the cart: for this account, or as a gift (optionally
    /// already for a friend).
    CartAdd { package_id: u32, gift: bool, gift_to: Option<SteamId>, ticket: Arc<()> },
    /// Switch a cart line between "For my account" and "This is a gift"
    /// (optionally for a friend), like the dropdown in Steam's cart.
    CartModify { line_item_id: u64, gift: bool, gift_to: Option<SteamId>, ticket: Arc<()> },
    CartRemove { line_item_id: u64, ticket: Arc<()> },
    /// Community pages: Workshop items, guides, discussions, hub, achievements.
    LoadFriendsGameplayInfo { app_id: AppId },
    /// Read-only verification of the requested copy (no write or launch arguments).
    CheckCloudCopy { source: CloudReportSource, request: u64 },
    /// Account/app quota, without enumerating any cloud or local files.
    ReadPropertiesQuota(cloud::PropertiesQuotaTicket),
    /// Read only the remote metadata for this visible Properties visit.
    BrowsePropertiesFiles(cloud::BrowseTicket),
    /// Refresh a still-held launch review without consuming its offer or permitting launch.
    CheckHeldCloudCopy { source: CloudReportSource, scope: LaunchScope, review: Arc<()>, request: u64 },
    LoadAppUserNews { app_id: AppId, language: String, read: DetailNewsRead },
    /// Explicit actual-login-scoped status post; receipt only via its handle.
    PostStatusScoped(StatusPostRequest),
    ReadHomeFriendThread(HomeFriendThreadRequest),
    ReadDetailFriendThread(HomeFriendThreadRequest),
    HomeFriendThreadAction(FriendThreadActionRequest),
    DetailFriendThreadAction(FriendThreadActionRequest),
    Hub(hub::Request),
    /// Reply to a game's `ISteamUtils::ShowGamepadTextInput` or
    /// `ShowFloatingGamepadTextInput` request (`714` / `738`).
    TextInputReply {
        key: text_request::TextRequestKey,
        floating: bool,
        submitted: bool,
        text: String,
    },
    /// Notify a running game that the host overlay / QAM / Menu / OSK opened
    /// or closed (`GameOverlayActivated_t`, `331`).
    OverlayActivated {
        app_id: AppId,
        active: bool,
        user_initiated: bool,
    },
    /// Voice operations use the authenticated connection that queued them.
    Voice(model::voice::VoiceOp),
    /// User-confirmed action for the exact displayed call, never retargeted.
    VoiceScoped(model::voice::VoiceCallScope, model::voice::VoiceOp),
    /// Initiating/ringing actions carry the actual displayed authenticated session.
    VoiceSessionScoped(model::voice::VoiceSessionScope, model::voice::VoiceOp),
    VoiceRoomJoinScoped(model::voice::VoiceRoomTicket),
    CheckAppBeta(AppBetaRequest),
    LogOut,
}

/// One actor-issued offer for a failed first cloud read. A failure report
/// or an AppID by itself cannot construct it.
#[derive(Clone, Debug)]
pub struct CloudFailureTicket {
    scope: LaunchScope,
    step: Arc<std::sync::atomic::AtomicU8>,
}

impl CloudFailureTicket {
    fn new(scope: LaunchScope) -> Self {
        Self { scope, step: Arc::new(std::sync::atomic::AtomicU8::new(0)) }
    }

    fn same(&self, other: &Self) -> bool {
        self.scope == other.scope && Arc::ptr_eq(&self.step, &other.step)
    }

    fn advance(&self, from: u8, to: u8) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.step.compare_exchange(from, to, SeqCst, SeqCst).is_ok()
    }

    fn offered(&self) -> bool { self.step.load(std::sync::atomic::Ordering::SeqCst) == 0 }

    fn queued(&self) -> bool { self.step.load(std::sync::atomic::Ordering::SeqCst) == 1 }

    fn retire(&self) {
        if !self.advance(0, 3) { let _ = self.advance(1, 3); }
    }

    /// Authenticates the successor preparation, not an actual game start.
    pub fn admitted_for(&self, scope: &LaunchScope) -> bool {
        self.step.load(std::sync::atomic::Ordering::SeqCst) == 2
            && self.scope.turn.checked_add(1) == Some(scope.turn)
            && scope.owner == self.scope.owner && scope.login_epoch == self.scope.login_epoch
            && scope.app_id == self.scope.app_id && scope.phase == LaunchPhase::Prepare
    }
}

/// Identity of the actual installed directory observed by a cloud read.
/// This is neither a right to change saves nor a launch continuation ticket.
#[derive(Clone, PartialEq, Eq)]
pub struct CloudReportSource {
    owner: SteamId,
    login_epoch: u64,
    app_id: AppId,
    dir: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    library: local::odin_storage::LibraryId,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mount: u64,
    #[cfg(unix)]
    directory: (u64, u64),
    #[cfg(not(unix))]
    directory: (PathBuf, std::time::SystemTime),
}
impl std::fmt::Debug for CloudReportSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudReportSource").field("app_id", &self.app_id).finish_non_exhaustive()
    }
}
fn next_cloud_copy_request() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static REQUESTS: AtomicU64 = AtomicU64::new(1);
    REQUESTS.fetch_add(1, Ordering::Relaxed)
}

/// Read-only terminal of the exact held Check request. No variant is a
/// save choice, transfer, sync-success or launch-continuation receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldCloudCheckOutcome { NoConflict, ReadFailed, Busy, Unavailable }

pub(crate) fn held_cloud_copy_command(source: CloudReportSource, scope: LaunchScope,
    report: &model::CloudReport) -> Option<(Command, u64)> {
    if !source.is_owner(scope.owner, scope.login_epoch) || source.app_id() != scope.app_id
        || scope.app_id != report.app_id || scope.turn == 0 || scope.phase != LaunchPhase::Cloud {
        return None;
    }
    let review = report.review.clone()?;
    let request = next_cloud_copy_request();
    (request != 0).then_some((Command::CheckHeldCloudCopy { source, scope, review, request }, request))
}

impl CloudReportSource {
    pub fn capture(owner: SteamId, login_epoch: u64, app_id: AppId, dir: &std::path::Path) -> Option<Self> {
        if owner == 0 || login_epoch == 0 || app_id == 0 || !dir.is_absolute()
            || dir.components().any(|part| matches!(part, std::path::Component::ParentDir)) {
            return None;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let library = {
            let common = dir.parent()?;
            let apps = common.parent()?;
            if common.file_name()? != "common" || apps.file_name()? != "steamapps" { return None; }
            local::odin_storage::scanned_library(apps.parent()?).ok()?
        };
        let meta = std::fs::symlink_metadata(dir).ok()?;
        if !meta.is_dir() || meta.file_type().is_symlink() { return None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mount = {
            use std::os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}};
            let pin = std::fs::OpenOptions::new().read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(dir).ok()?;
            let current = pin.metadata().ok()?;
            if (meta.dev(), meta.ino()) != (current.dev(), current.ino()) { return None; }
            let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", pin.as_raw_fd())).ok()?;
            let mut ids = info.lines().filter_map(|line| line.strip_prefix("mnt_id:"));
            let id: u64 = ids.next()?.trim().parse().ok()?;
            if id == 0 || ids.next().is_some() { return None; }
            id
        };
        #[cfg(unix)]
        let directory = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let directory = (std::fs::canonicalize(dir).ok()?, meta.created().ok()?);
        Some(Self { owner, login_epoch, app_id, dir: dir.to_owned(), directory,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            library,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            mount,
        })
    }
    pub fn app_id(&self) -> AppId { self.app_id }
    pub fn install_dir(&self) -> &std::path::Path { &self.dir }
    pub(crate) fn is_owner(&self, owner: SteamId, epoch: u64) -> bool {
        self.owner != 0 && self.owner == owner && self.login_epoch != 0 && self.login_epoch == epoch
    }
    pub fn still_current(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use std::{io::Read, os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}}};
            let Ok(pin) = local::odin_storage::recheck(self.library.root(), Some(&self.library)) else { return false; };
            let Some(common) = pin.common() else { return false; };
            let Some(name) = self.dir.file_name().and_then(|name| name.to_str())
                .filter(|name| local::is_valid_folder_name(name)) else { return false; };
            // The selected folder must actually belong to this AppID, not
            // just exist on a registered volume. Read only the pinned ACF.
            let manifest = PathBuf::from(format!("/proc/self/fd/{}", pin.steamapps().as_raw_fd()))
                .join(format!("appmanifest_{}.acf", self.app_id));
            let Ok(acf) = std::fs::OpenOptions::new().read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(manifest)
                else { return false; };
            const MANIFEST_MAX: u64 = 1024 * 1024;
            if !acf.metadata().is_ok_and(|m| m.is_file() && m.len() <= MANIFEST_MAX) { return false; }
            let mut txt = String::new();
            if !acf.take(MANIFEST_MAX + 1).read_to_string(&mut txt)
                .is_ok_and(|n| n as u64 <= MANIFEST_MAX) { return false; }
            let Ok(doc) = vdf::parse(txt.trim_start_matches('\u{feff}')) else { return false; };
            let Some(app) = doc.obj("AppState") else { return false; };
            if app.str("appid").and_then(|v| v.parse::<AppId>().ok()) != Some(self.app_id)
                || app.str("installdir") != Some(name) { return false; }
            // Check relative to the mounted common directory just opened by recheck.
            let p = PathBuf::from(format!("/proc/self/fd/{}", common.as_raw_fd())).join(name);
            if !std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && (m.dev(), m.ino()) == self.directory) {
                return false;
            }
        }
        Self::capture(self.owner, self.login_epoch, self.app_id, &self.dir).as_ref() == Some(self)
    }
}

impl Command {
    /// A click made while preparing is never consent to stop a newly running game.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn cancel_launch(scope: LaunchScope) -> Self {
        Self::CancelLaunch { scope }
    }
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::LoginPassword { account, .. } => f.debug_struct("LoginPassword").field("account", account).field("password", &"[REDACTED]").finish(),
            Command::LoginQr => f.write_str("LoginQr"),
            Command::SetRememberLogin(remember) => f.debug_tuple("SetRememberLogin").field(remember).finish(),
            Command::LoginSaved { account } => f.debug_struct("LoginSaved").field("account", account).finish(),
            Command::StartOffline { account } => f.debug_struct("StartOffline").field("account", account).finish(),
            Command::GoOnline => f.write_str("GoOnline"),
            Command::GoOnlineScoped(request) => f.debug_tuple("GoOnlineScoped").field(&request.ticket).finish(),
            Command::GoOffline => f.write_str("GoOffline"),
            Command::SubmitCode(_) => f.debug_tuple("SubmitCode").field(&"[REDACTED]").finish(),
            Command::CancelLogin => f.write_str("CancelLogin"),
            Command::ForgetAccount { account } => f.debug_struct("ForgetAccount").field("account", account).finish(),
            Command::SetPersonaState(s) => f.debug_tuple("SetPersonaState").field(s).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::LaunchSelected { ticket, .. } => f.debug_tuple("LaunchSelected").field(ticket).finish(),
            Command::Launch { app_id, install_dir, args } => f.debug_struct("Launch").field("app_id", app_id).field("install_dir", install_dir).field("args", args).finish(),
            Command::LaunchWithoutCloud { app_id, install_dir, args } => f.debug_struct("LaunchWithoutCloud").field("app_id", app_id).field("install_dir", install_dir).field("args", args).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::ResolveSteamExit { app_id, request_id, allow } => f.debug_tuple("ResolveSteamExit").field(app_id).field(request_id).field(allow).finish(),
            Command::ResolveSteamHandoff { app_id, request_id, allow, .. } => f.debug_tuple("ResolveSteamHandoff").field(app_id).field(request_id).field(allow).finish(),
            Command::SkipShaderCompile { app_id } => f.debug_struct("SkipShaderCompile").field("app_id", app_id).finish(),
            Command::SkipShaderCompileScoped { ticket } => f.debug_struct("SkipShaderCompileScoped").field("ticket", ticket).finish(),
            Command::CloudPreferences { enabled, disabled, .. } => f.debug_struct("CloudPreferences").field("enabled", enabled).field("excluded", &disabled.len()).finish(),
            Command::CloudSettings { steam_root, disabled } => f.debug_struct("CloudSettings").field("steam_root", steam_root).field("disabled", disabled).finish(),
            Command::BrowsePropertiesFiles(_) => f.write_str("BrowsePropertiesFiles"),
            Command::ReadPropertiesQuota(_) => f.write_str("ReadPropertiesQuota"),
            Command::CheckCloudCopy { source, request } => f.debug_struct("CheckCloudCopy").field("source", source).field("request", request).finish(),
            Command::CheckHeldCloudCopy { source, request, .. } => f.debug_struct("CheckHeldCloudCopy").field("source", source).field("request", request).finish_non_exhaustive(),
            Command::CloudSync { app_id, install_dir, mode, keep_local, keep_cloud, then_launch } => f.debug_struct("CloudSync").field("app_id", app_id).field("install_dir", install_dir).field("mode", mode).field("keep_local", keep_local).field("keep_cloud", keep_cloud).field("then_launch", then_launch).finish(),
            Command::CloudDelete { app_id, install_dir, names } => f.debug_struct("CloudDelete").field("app_id", app_id).field("install_dir", install_dir).field("names", names).finish(),
            Command::CancelHeldCloudLaunch { .. } => f.write_str("CancelHeldCloudLaunch"),
            Command::ReviewCloudChoice { ticket, .. } => f.debug_tuple("ReviewCloudChoice").field(ticket).finish(),
            Command::PlayWithoutCloudChoice { ticket, .. } => f.debug_tuple("PlayWithoutCloudChoice").field(ticket).finish(),
            Command::ContinueFailedCloudLaunch(ticket) => f.debug_tuple("ContinueFailedCloudLaunch").field(ticket).finish(),
            Command::CancelCloudChoice { ticket } => f.debug_tuple("CancelCloudChoice").field(ticket).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::CancelLaunch { scope } => f.debug_struct("CancelLaunch").field("app_id", &scope.app_id).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::AbortPendingLaunch { .. } => f.write_str("AbortPendingLaunch"),
            Command::StopGame { app_id } => f.debug_struct("StopGame").field("app_id", app_id).finish(),
            Command::StopGameReviewed { ticket } => f.debug_struct("StopGameReviewed").field("ticket", ticket).finish(),
            Command::ForceExitReviewed { ticket } => f.debug_struct("ForceExitReviewed").field("ticket", ticket).finish(),
            Command::CancelForceExitReview { ticket } => f.debug_struct("CancelForceExitReview").field("ticket", ticket).finish(),
            Command::AttachGame { app_id, install_dir } => f.debug_struct("AttachGame").field("app_id", app_id).field("install_dir", install_dir).finish(),
            Command::JoinRunningGame { app_id, friend, connect } => f.debug_struct("JoinRunningGame").field("app_id", app_id).field("friend", friend).field("connect", connect).finish(),
            Command::TextInputReply { key, floating, submitted, text } => f
                .debug_struct("TextInputReply")
                .field("key", key)
                .field("floating", floating)
                .field("submitted", submitted)
                .field("text_len", &text.len())
                .finish(),
            Command::OverlayActivated { app_id, active, user_initiated } => f
                .debug_struct("OverlayActivated")
                .field("app_id", app_id)
                .field("active", active)
                .field("user_initiated", user_initiated)
                .finish(),
            Command::SendMessage { to, text } => f.debug_struct("SendMessage").field("to", to).field("text", text).finish(),
            Command::SendChatAttachment { recipient, .. } => f.debug_struct("SendChatAttachment").field("recipient", recipient).finish_non_exhaustive(),
            Command::InviteToLobby { owner: _, app_id, lobby, friend } => f.debug_struct("InviteToLobby").field("app_id", app_id).field("lobby", lobby).field("friend", friend).finish(),
            Command::InviteToLobbyScoped(_) => f.write_str("InviteToLobbyScoped"),
            Command::AddFriend { steam_id } => f.debug_struct("AddFriend").field("steam_id", steam_id).finish(),
            Command::RemoveFriend { steam_id } => f.debug_struct("RemoveFriend").field("steam_id", steam_id).finish(),
            Command::DecideFriendRequest(_) => f.debug_struct("DecideFriendRequest").finish_non_exhaustive(),
            Command::SetNickname { .. } => f.write_str("SetNickname"),
            Command::SetNicknameScoped(_) => f.write_str("SetNicknameScoped"),
            Command::BlockFriend { steam_id, block } => f.debug_struct("BlockFriend").field("steam_id", steam_id).field("block", block).finish(),
            Command::QueryServer { addr } => f.debug_struct("QueryServer").field("addr", addr).finish(),
            Command::BrowseGameServers { request_id, filter, max } => f.debug_struct("BrowseGameServers").field("request_id", request_id).field("filter", filter).field("max", max).finish(),
            Command::DiscoverLanServers { request_id } => f.debug_struct("DiscoverLanServers").field("request_id", request_id).finish(),
            Command::QueryBrowserServer { request_id, addr, details } => f.debug_struct("QueryBrowserServer").field("request_id", request_id).field("addr", addr).field("details", details).finish(),
            Command::LoadRecentPlayers => f.write_str("LoadRecentPlayers"),
            Command::Typing { to } => f.debug_struct("Typing").field("to", to).finish(),
            Command::ReadOlderDirectHistory(_) => f.write_str("ReadOlderDirectHistory"),
            Command::LoadHistory { friend } => f.debug_struct("LoadHistory").field("friend", friend).finish(),
            Command::LoadChatGroups => f.write_str("LoadChatGroups"),
            Command::OpenChatGroup { group_id } => f.debug_struct("OpenChatGroup").field("group_id", group_id).finish(),
            Command::LoadGroupHistory { group_id, chat_id, before } => f.debug_struct("LoadGroupHistory").field("group_id", group_id).field("chat_id", chat_id).field("before", before).finish(),
            Command::SendGroupMessage { group_id, chat_id, text } => f.debug_struct("SendGroupMessage").field("group_id", group_id).field("chat_id", chat_id).field("text", text).finish(),
            Command::AckFriendMessage { friend, timestamp } => f.debug_struct("AckFriendMessage").field("friend", friend).field("timestamp", timestamp).finish(),
            Command::AckGroupMessage { group_id, chat_id, timestamp } => f.debug_struct("AckGroupMessage").field("group_id", group_id).field("chat_id", chat_id).field("timestamp", timestamp).finish(),
            Command::CreateChatGroup { name, invitees } => f.debug_struct("CreateChatGroup").field("name", name).field("invitees", invitees).finish(),
            Command::InviteToChatGroup { owner: _, group_id, chat_id, friend } => f.debug_struct("InviteToChatGroup").field("group_id", group_id).field("chat_id", chat_id).field("friend", friend).finish(),
            Command::JoinChatGroup { group_id, chat_id, invite_code } => f.debug_struct("JoinChatGroup").field("group_id", group_id).field("chat_id", chat_id).field("has_invite_code", &invite_code.is_some()).finish(),
            Command::LeaveChatGroup { group_id } => f.debug_struct("LeaveChatGroup").field("group_id", group_id).finish(),
            Command::SaveChatGroup { group_id, name } => f.debug_struct("SaveChatGroup").field("group_id", group_id).field("name", name).finish(),
            Command::RenameChatGroup { group_id, name } => f.debug_struct("RenameChatGroup").field("group_id", group_id).field("name", name).finish(),
            Command::SetChatGroupTagline { group_id, tagline } => f.debug_struct("SetChatGroupTagline").field("group_id", group_id).field("tagline", tagline).finish(),
            Command::CreateChatChannel { group_id, name, allow_voice } => f.debug_struct("CreateChatChannel").field("group_id", group_id).field("name", name).field("allow_voice", allow_voice).finish(),
            Command::RenameChatChannel { group_id, chat_id, name } => f.debug_struct("RenameChatChannel").field("group_id", group_id).field("chat_id", chat_id).field("name", name).finish(),
            Command::DeleteChatChannel { group_id, chat_id } => f.debug_struct("DeleteChatChannel").field("group_id", group_id).field("chat_id", chat_id).finish(),
            Command::CreateGroupInviteLink { group_id, chat_id, seconds_valid } => f.debug_struct("CreateGroupInviteLink").field("group_id", group_id).field("chat_id", chat_id).field("seconds_valid", seconds_valid).finish(),
            Command::LoadGroupInviteLinks { group_id } => f.debug_struct("LoadGroupInviteLinks").field("group_id", group_id).finish(),
            Command::DeleteGroupInviteLink { group_id, .. } => f.debug_struct("DeleteGroupInviteLink").field("group_id", group_id).finish_non_exhaustive(),
            Command::ResolveGroupInvite { .. } => f.debug_struct("ResolveGroupInvite").finish_non_exhaustive(),
            Command::GroupScoped(request) => f.debug_struct("GroupScoped").field("ticket", &request.ticket).finish_non_exhaustive(),
            Command::KickGroupMember { group_id, steam_id, expiration_secs } => f.debug_struct("KickGroupMember").field("group_id", group_id).field("steam_id", steam_id).field("expiration_secs", expiration_secs).finish(),
            Command::BanGroupMember { group_id, steam_id, ban } => f.debug_struct("BanGroupMember").field("group_id", group_id).field("steam_id", steam_id).field("ban", ban).finish(),
            Command::LoadGroupBanList { group_id } => f.debug_struct("LoadGroupBanList").field("group_id", group_id).finish(),
            Command::UpdateGroupReaction { group_id, chat_id, timestamp, ordinal, reaction_type, reaction, add } => f.debug_struct("UpdateGroupReaction").field("group_id", group_id).field("chat_id", chat_id).field("timestamp", timestamp).field("ordinal", ordinal).field("reaction_type", reaction_type).field("reaction", reaction).field("add", add).finish(),
            Command::DeleteGroupMessages { group_id, chat_id, messages } => f.debug_struct("DeleteGroupMessages").field("group_id", group_id).field("chat_id", chat_id).field("messages", messages).finish(),
            Command::SetGroupNotificationPrefs { group_id, unread_muted, desktop_level } => f.debug_struct("SetGroupNotificationPrefs").field("group_id", group_id).field("unread_muted", unread_muted).field("desktop_level", desktop_level).finish(),
            Command::SearchGroupMembers { group_id, query } => f.debug_struct("SearchGroupMembers").field("group_id", group_id).field("query", query).finish(),
            Command::LoadProfile { steam_id } => f.debug_struct("LoadProfile").field("steam_id", steam_id).finish(),
            Command::LoadInventory { steam_id, app_id, context_id, language } => f.debug_struct("LoadInventory").field("steam_id", steam_id).field("app_id", app_id).field("context_id", context_id).field("language", language).finish(),
            Command::SendTradeOffer { .. } => f.write_str("SendTradeOffer([REDACTED])"),
            Command::LoadInventoryApps { steam_id } => f.debug_struct("LoadInventoryApps").field("steam_id", steam_id).finish(),
            Command::MarketPrice { app_id, hash_name, currency, country, full, retry_web } => f.debug_struct("MarketPrice").field("app_id", app_id).field("hash_name", hash_name).field("currency", currency).field("country", country).field("full", full).field("retry_web", retry_web).finish(),
            Command::SellItem { .. } => f.write_str("SellItem([REDACTED])"),
            Command::LoadMyListings => f.write_str("LoadMyListings"),
            Command::LoadMarketHistory => f.write_str("LoadMarketHistory"),
            Command::SaveGeneralProfile { ticket, .. } => f.debug_tuple("SaveGeneralProfile").field(ticket).finish(),
            Command::ReadGeneralProfile { write, attempt } => f.debug_tuple("ReadGeneralProfile").field(write).field(attempt).finish(),
            Command::LoadProfileEdit { language } => f.debug_struct("LoadProfileEdit").field("language", language).finish(),
            Command::LoadStartupMovies { language } => f.debug_struct("LoadStartupMovies").field("language", language).finish(),
            Command::SaveProfileInfo(_) => f.write_str("SaveProfileInfo"),
            Command::SaveProfilePrivacy(p) => f.debug_tuple("SaveProfilePrivacy").field(p).finish(),
            Command::UploadAvatar { path } => f.debug_struct("UploadAvatar").field("path", path).finish(),
            Command::EquipProfileItem { kind, id } => f.debug_struct("EquipProfileItem").field("kind", kind).field("id", id).finish(),
            Command::SetBackgroundFullScreen { id, full } => f.debug_struct("SetBackgroundFullScreen").field("id", id).field("full", full).finish(),
            Command::SetFavoriteBadge { badge } => f.debug_struct("SetFavoriteBadge").field("badge", badge).finish(),
            Command::SetProfileTheme(t) => f.debug_tuple("SetProfileTheme").field(t).finish(),
            Command::LoadLocations { country, state } => f.debug_struct("LoadLocations").field("country", country).field("state", state).finish(),
            Command::LoadSteamCollections => f.write_str("LoadSteamCollections"),
            Command::SaveSteamCollections { .. } => f.write_str("SaveSteamCollections"),
            Command::LoadComments { steam_id, start } => f.debug_struct("LoadComments").field("steam_id", steam_id).field("start", start).finish(),
            Command::LoadCommentsForVisit { read } => f.debug_tuple("LoadCommentsForVisit").field(read).finish(),
            Command::LoadShowcases { steam_id, language } => f.debug_struct("LoadShowcases").field("steam_id", steam_id).field("language", language).finish(),
            Command::LoadProfilePage { steam_id, language, read } => f.debug_struct("LoadProfilePage").field("steam_id", steam_id).field("language", language).field("read", read).finish(),
            Command::LoadAliases { steam_id } => f.debug_struct("LoadAliases").field("steam_id", steam_id).finish(),
            Command::ResolveProfileUrl { vanity } => f.debug_struct("ResolveProfileUrl").field("vanity", vanity).finish(),
            Command::ClearAliases => f.write_str("ClearAliases"),
            Command::PostComment { steam_id, text } => f.debug_struct("PostComment").field("steam_id", steam_id).field("text", text).finish(),
            Command::DeleteComment { steam_id, comment_id } => f.debug_struct("DeleteComment").field("steam_id", steam_id).field("comment_id", comment_id).finish(),
            Command::LoadBadges { steam_id } => f.debug_struct("LoadBadges").field("steam_id", steam_id).finish(),
            Command::LoadReviews { steam_id, page } => f.debug_struct("LoadReviews").field("steam_id", steam_id).field("page", page).finish(),
            Command::LoadProfileReviewsScoped { request } => f.debug_struct("LoadProfileReviewsScoped")
                .field("scope", &request.scope()).finish_non_exhaustive(),
            Command::LoadAppReviews { app_id, language, cursor, filter } => {
                f.debug_struct("LoadAppReviews").field("app_id", app_id).field("language", language).field("cursor", cursor).field("filter", filter).finish()
            }
            Command::LoadAppReviewsScoped { app_id, language, filter, .. } => f.debug_struct("LoadAppReviewsScoped").field("app_id", app_id).field("language", language).field("filter", filter).finish_non_exhaustive(),
            Command::LoadDiscoveryQueue { country, rebuild } => f.debug_struct("LoadDiscoveryQueue").field("country", country).field("rebuild", rebuild).finish(),
            Command::LoadDiscoveryQueueScoped { country, rebuild, .. } => f.debug_struct("LoadDiscoveryQueueScoped").field("country", country).field("rebuild", rebuild).finish(),
            Command::DiscoveryPreferences { kind, change, .. } => f.debug_struct("DiscoveryPreferences").field("kind", kind).field("write", &change.is_some()).finish_non_exhaustive(),
            Command::CompatibilityFeedback(_) => f.write_str("CompatibilityFeedback"),
            Command::StoreAccountPreferences { .. } => f.debug_struct("StoreAccountPreferences").finish_non_exhaustive(),
            Command::LoadPointsBalance => write!(f, "LoadPointsBalance"),
            Command::SkipDiscoveryQueueItem { app_id, .. } => f.debug_struct("SkipDiscoveryQueueItem").field("app_id", app_id).finish(),
            Command::IgnoreApp { app_id, ignore } => f.debug_struct("IgnoreApp").field("app_id", app_id).field("ignore", ignore).finish(),
            Command::FollowApp { app_id, follow } => f.debug_struct("FollowApp").field("app_id", app_id).field("follow", follow).finish(),
            Command::LoadMyReview { app_id } => f.debug_struct("LoadMyReview").field("app_id", app_id).finish(),
            Command::PostReview { app_id, .. } => f.debug_struct("PostReview").field("app_id", app_id).finish_non_exhaustive(),
            Command::DeleteReview { app_id, .. } => f.debug_struct("DeleteReview").field("app_id", app_id).finish(),
            Command::LoadStoreRecommendations { ticket } => f.debug_struct("LoadStoreRecommendations").field("ticket", ticket).finish(),
            Command::LoadGroups { steam_id } => f.debug_struct("LoadGroups").field("steam_id", steam_id).finish(),
            Command::LoadCardSet { steam_id, app_id, foil } => f.debug_struct("LoadCardSet").field("steam_id", steam_id).field("app_id", app_id).field("foil", foil).finish(),
            Command::LoadNotifications => f.write_str("LoadNotifications"),
            Command::NotificationPreferences(_) => f.write_str("NotificationPreferences"),
            Command::WishlistCategoryNotifications(_) => f.write_str("WishlistCategoryNotifications(<private>)"),
            Command::PrivateApps(_) => f.write_str("PrivateApps(<redacted>)"),
            Command::ReadChatPolicy(_) => f.write_str("ChatPolicy(<scoped preference>)"),
            Command::ReadTextFilterWords(_) => f.write_str("TextFilterWords(<scoped read>)"),
            Command::ReadBigPictureGroup(_) => f.write_str("ReadBigPictureGroup(<scoped read>)"),
            Command::MarkNotificationsRead { ids, .. } => f.debug_struct("MarkNotificationsRead").field("count", &ids.len()).finish(),
            Command::LoadSupportTickets => f.write_str("LoadSupportTickets"),
            Command::LoadSupportTicket { id, url } => f.debug_struct("LoadSupportTicket").field("id", id).field("url", url).finish(),
        Command::LoadScopedSupport { .. } => f.write_str("LoadScopedSupport"),
            Command::LoadAccountSecurity => f.write_str("LoadAccountSecurity"),
            Command::LoadPurchases { language, cursor } => f.debug_struct("LoadPurchases").field("language", language).field("cursor", cursor).finish(),
            Command::LoadLicenses { language } => f.debug_struct("LoadLicenses").field("language", language).finish(),
            Command::LoadFamily { language } => f.debug_struct("LoadFamily").field("language", language).finish(),
            Command::RetryCloudPending(_) => f.debug_struct("RetryCloudPending").finish_non_exhaustive(),
            Command::LoadSettingsFamily { .. } => f.debug_struct("LoadSettingsFamily").finish_non_exhaustive(),
            Command::RecheckFamilyCopies(_) => f.debug_struct("RecheckFamilyCopies").finish_non_exhaustive(),
            Command::ReadInitialFamilyRunning(_) => f.debug_struct("ReadInitialFamilyRunning").finish_non_exhaustive(),
            Command::CreateFamily { name, language } => f.debug_struct("CreateFamily").field("name", name).field("language", language).finish(),
            Command::RenameFamily { family_id, name, language } => f.debug_struct("RenameFamily").field("family_id", family_id).field("name", name).field("language", language).finish(),
            Command::InviteToFamily { family_id, steam_id, role, language } => {
                f.debug_struct("InviteToFamily").field("family_id", family_id).field("steam_id", steam_id).field("role", role).field("language", language).finish()
            }
            Command::CancelFamilyInvite { family_id, steam_id, language } => {
                f.debug_struct("CancelFamilyInvite").field("family_id", family_id).field("steam_id", steam_id).field("language", language).finish()
            }
            Command::ResendFamilyInvite { family_id, steam_id } => f.debug_struct("ResendFamilyInvite").field("family_id", family_id).field("steam_id", steam_id).finish(),
            Command::JoinFamily { family_id, language } => f.debug_struct("JoinFamily").field("family_id", family_id).field("language", language).finish(),
            Command::RemoveFromFamily { family_id, steam_id, language } => {
                f.debug_struct("RemoveFromFamily").field("family_id", family_id).field("steam_id", steam_id).field("language", language).finish()
            }
            Command::DeleteFamily { family_id, language } => f.debug_struct("DeleteFamily").field("family_id", family_id).field("language", language).finish(),
            Command::SetPreferredLender { request_id, family_id, app_id, lender } => {
                f.debug_struct("SetPreferredLender").field("request_id", request_id).field("family_id", family_id).field("app_id", app_id).field("lender", lender).finish()
            }
            Command::CancelListing { .. } => f.write_str("CancelListing([REDACTED])"),
            Command::CancelBuyOrder { .. } => f.write_str("CancelBuyOrder([REDACTED])"),
            Command::LoadPlayerGames { steam_id, language } => f.debug_struct("LoadPlayerGames").field("steam_id", steam_id).field("language", language).finish(),
            Command::LoadAchievementProgress { app_ids } => f.debug_struct("LoadAchievementProgress").field("app_ids", app_ids).finish(),
            Command::LoadAchievements { app_id, language } => f.debug_struct("LoadAchievements").field("app_id", app_id).field("language", language).finish(),
            Command::CheckAchievementUnlocks { app_id, .. } => f.debug_struct("CheckAchievementUnlocks").field("app_id", app_id).finish(),
            Command::ActivateKey { .. } => f.debug_struct("ActivateKey").field("key", &"[REDACTED]").finish(),
            Command::Install(req) => f.debug_tuple("Install").field(req).finish(),
            Command::SubmitLanguage(r) => f.debug_tuple("SubmitLanguage").field(&r.plan.app_id).finish(),
            Command::SubmitFrozenDlc(plan) => f.debug_tuple("SubmitFrozenDlc").field(plan).finish(),
            Command::CancelFrozenDlc { app_id, ticket, .. } => f.debug_tuple("CancelFrozenDlc").field(app_id).field(ticket).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::AutoInstall(req, _) => f.debug_tuple("AutoInstall").field(&req.app_id).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::ReconnectHeldDownload(issue) => f.debug_tuple("ReconnectHeldDownload").field(&issue.ticket).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::HeldDownload { ticket, action, .. } => f.debug_tuple("HeldDownload").field(ticket).field(action).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::RetryQueueSave => f.write_str("RetryQueueSave"),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::GameDownloadPause { job, game, playing } => f.debug_tuple("GameDownloadPause").field(job).field(game).field(playing).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::ManualDownloadScoped(request) => f.debug_tuple("ManualDownloadScoped").field(&request.intent.direction).finish(),
            Command::PauseDownload { app_id } => f.debug_struct("PauseDownload").field("app_id", app_id).finish(),
            Command::ResumeDownload { app_id } => f.debug_struct("ResumeDownload").field("app_id", app_id).finish(),
            Command::CancelDownload { app_id } => f.debug_struct("CancelDownload").field("app_id", app_id).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::CancelReviewedDownload { app_id, expected, .. } => f.debug_struct("CancelReviewedDownload")
                .field("app_id", app_id).field("expected", expected).finish(),
            Command::ReorderDownloads(ids) => f.debug_tuple("ReorderDownloads").field(ids).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::ReorderDownloadsChecked(_) => f.write_str("ReorderDownloadsChecked"),
            Command::SetAutoDownloads(on) => f.debug_tuple("SetAutoDownloads").field(on).finish(),
            Command::ProbeRegions { request_id, .. } => f.debug_struct("ProbeRegions").field("request_id", request_id).finish(),
            Command::DownloadRegion { cell_id, host } => f.debug_struct("DownloadRegion").field("cell_id", cell_id).field("host", host).finish(),
            Command::PeerContentSettings(_) => f.write_str("PeerContentSettings"),
            Command::ApplyDownloadSettings { request_id, .. } => f.debug_struct("ApplyDownloadSettings").field("request_id", request_id).finish(),
            Command::DownloadLimits { limit_kbps, concurrency } => f.debug_struct("DownloadLimits").field("limit_kbps", limit_kbps).field("concurrency", concurrency).finish(),
            Command::UnsubscribeWorkshop { app_id, file_id } => f.debug_struct("UnsubscribeWorkshop").field("app_id", app_id).field("file_id", file_id).finish(),
            Command::UnsubscribeWorkshopAndDeleteLocal { app_id, file_id, .. } => f.debug_struct("UnsubscribeWorkshopAndDeleteLocal").field("app_id", app_id).field("file_id", file_id).finish(),
            Command::WorkshopQuery { request_id, app_id, query_type, page, search, days, tags, .. } => f.debug_struct("WorkshopQuery").field("request_id", request_id).field("app_id", app_id).field("query_type", query_type).field("page", page).field("search", search).field("days", days).field("tags", tags).finish(),
            Command::QueryNativeWorkshop { request_id, app_id, query_type, page, search, days, tags, .. } => f.debug_struct("QueryNativeWorkshop").field("request_id", request_id).field("app_id", app_id).field("query_type", query_type).field("page", page).field("search", search).field("days", days).field("tags", tags).finish(),
            Command::WorkshopMutation(ticket) => f.debug_struct("WorkshopMutation").field("app_id", &ticket.app_id).field("file_id", &ticket.file_id).field("subscribe", &ticket.subscribe).finish(),
            Command::WorkshopFavorite(_) => f.write_str("WorkshopFavorite"),
            Command::WorkshopVote(_) => f.write_str("WorkshopVote"),
            Command::WorkshopSubscribe { app_id, file_id } => f.debug_struct("WorkshopSubscribe").field("app_id", app_id).field("file_id", file_id).finish(),
            Command::VerifyGame { game, steam_root, .. } => f.debug_struct("VerifyGame").field("game", game).field("steam_root", steam_root).finish(),
            Command::CancelVerify { app_id } => f.debug_struct("CancelVerify").field("app_id", app_id).finish(),
            Command::VerifyGameScoped { request } => f.debug_struct("VerifyGameScoped").field("request", request).finish(),
            Command::CancelVerifyScoped { ticket } => f.debug_struct("CancelVerifyScoped").field("ticket", ticket).finish(),
            Command::MoveGame { game, dest_library, .. } => f.debug_struct("MoveGame").field("app_id", &game.app_id).field("dest_library", dest_library).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::MoveGameReviewed(request) => f.debug_struct("MoveGameReviewed").field("app_id", &request.game.app_id).field("attempt", &request.attempt).finish(),
            Command::CancelMove { app_id } => f.debug_struct("CancelMove").field("app_id", app_id).finish(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::CancelMoveScoped { ticket } => f.debug_struct("CancelMoveScoped").field("app_id", &ticket.app()).field("job", &ticket.job()).finish(),
            Command::BackupGame { game, dest_dir, .. } => f.debug_struct("BackupGame").field("app_id", &game.app_id).field("dest_dir", dest_dir).finish(),
            Command::CancelBackup { app_id } => f.debug_struct("CancelBackup").field("app_id", app_id).finish(),
            Command::RestoreGame { backup_dir, dest_library, .. } => f.debug_struct("RestoreGame").field("backup_dir", backup_dir).field("dest_library", dest_library).finish(),
            Command::CancelRestore => f.write_str("CancelRestore"),
            Command::RequestFreeLicense { app_id } => f.debug_struct("RequestFreeLicense").field("app_id", app_id).finish(),
            Command::SyncWorkshop { app_id } => f.debug_struct("SyncWorkshop").field("app_id", app_id).finish(),
            Command::SyncWorkshopScoped(ticket) => f.debug_tuple("SyncWorkshopScoped").field(ticket).finish(),
            Command::InspectInputConfig { key, .. } => f.debug_tuple("InspectInputConfig").field(key).finish(),
            Command::QueryControllerLayouts { key, .. } | Command::QueryControllerLayoutsScoped { key, .. } => f.debug_tuple("QueryControllerLayouts").field(key).finish(),
            Command::ReviewCommunityLayout { app_id, row, .. } => f.debug_tuple("ReviewCommunityLayout").field(app_id).field(&row.id).finish(),
            Command::ReadOfficialControllerSources { app_id, .. } => f.debug_tuple("ReadOfficialControllerSources").field(app_id).finish(),
            Command::DownloadControllerLayout { ticket } => f.debug_tuple("DownloadControllerLayout").field(&ticket.key()).finish(),
            Command::InspectCurrentControllerConfig { .. } => f.write_str("InspectCurrentControllerConfig"),
            Command::LoadWorkshopTags { app_id, language, .. } => f.debug_struct("LoadWorkshopTags").field("app_id", app_id).field("language", language).finish(),
            Command::LoadWishlist { .. } => f.write_str("LoadWishlist"),
            Command::WishlistAdd { app_id, .. } => f.debug_struct("WishlistAdd").field("app_id", app_id).finish(),
            Command::WishlistRemove { app_id, .. } => f.debug_struct("WishlistRemove").field("app_id", app_id).finish(),
            Command::WishlistMove { app_id, to, .. } => f.debug_struct("WishlistMove").field("app_id", app_id).field("to", to).finish(),
            Command::LoadCart { .. } => f.write_str("LoadCart"),
            Command::CartAdd { .. } => f.write_str("CartAdd"),
            Command::CartModify { .. } => f.write_str("CartModify"),
            Command::CartRemove { .. } => f.write_str("CartRemove"),
            Command::LoadFriendsGameplayInfo { app_id } => f.debug_struct("LoadFriendsGameplayInfo").field("app_id",app_id).finish(),
            Command::LoadAppUserNews { app_id,language,.. } => f.debug_struct("LoadAppUserNews").field("app_id",app_id).field("language",language).finish(),
            Command::PostStatusScoped(request) => f.debug_struct("PostStatusScoped")
                .field("app_id", &request.ticket.app_id).field("attempt", &request.ticket.attempt).finish_non_exhaustive(),
            Command::Hub(hub::Request::PostStatus { app_id, .. }) => f.debug_struct("HubPostStatus").field("app_id", app_id).finish_non_exhaustive(),
            Command::ReadHomeFriendThread(_) => f.write_str("ReadHomeFriendThread"),
            Command::ReadDetailFriendThread(_) => f.write_str("ReadDetailFriendThread"),
            Command::HomeFriendThreadAction(_) => f.write_str("HomeFriendThreadAction"),
            Command::DetailFriendThreadAction(_) => f.write_str("DetailFriendThreadAction"),
            Command::Hub(req) => f.debug_tuple("Hub").field(req).finish(),
            // Do not log the voice target, device names or per-person volume map.
            Command::Voice(_) => f.write_str("Voice(..)"),
            Command::VoiceScoped(_, _) => f.write_str("VoiceScoped(..)"),
            Command::VoiceSessionScoped(_, _) => f.write_str("VoiceSessionScoped(..)"),
            Command::VoiceRoomJoinScoped(_) => f.write_str("VoiceRoomJoinScoped(..)"),
            Command::CheckAppBeta(_) => f.write_str("CheckAppBeta(<redacted>)"),
            Command::ResumeStoreOsCoverage(_) => f.write_str("ResumeStoreOsCoverage"),
            Command::LogOut => f.write_str("LogOut"),
        }
    }
}

/// One process-local presentation receipt, minted by a real download worker
/// and bound to its original login. Clones share the same one-shot claim.
#[derive(Clone, Debug)]
pub struct DownloadCompletionNotice {
    consumed: Arc<std::sync::atomic::AtomicBool>,
    login: std::sync::Weak<std::sync::RwLock<bool>>,
}

impl DownloadCompletionNotice {
    pub(crate) fn new(
        consumed: Arc<std::sync::atomic::AtomicBool>,
        login: std::sync::Weak<std::sync::RwLock<bool>>,
    ) -> Self {
        Self { consumed, login }
    }

    /// Claim before evaluating presentation policy, even if both effects
    /// will be muted. No download, inbox, or history state is changed.
    pub fn claim(&self) -> bool {
        let Some(login) = self.login.upgrade() else { return false };
        let Ok(open) = login.read() else { return false };
        *open && !self.consumed.swap(true, std::sync::atomic::Ordering::Relaxed)
    }
}

/// Only an explicit worker cancellation, never its diagnostic text, creates Cancelled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadFinishError {
    Cancelled,
    Failed(String),
}

impl From<String> for DownloadFinishError {
    fn from(message: String) -> Self { Self::Failed(message) }
}

impl From<&str> for DownloadFinishError {
    fn from(message: &str) -> Self { Self::Failed(message.to_owned()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadSettings {
    Limits { limit_kbps: u64, concurrency: u32 },
    Region { cell_id: Option<u32>, host: Option<String> },
}

/// An immutable capability for precisely one displayed Cloud report. Pointer
/// identity is local to this process/session and is never copied from disk.
#[derive(Clone)]
pub struct CloudChoiceTicket(Arc<CloudChoiceInner>);
struct CloudChoiceInner {
    owner: SteamId, epoch: u64, app_id: AppId, request_id: u64,
    origin: Option<LaunchScope>, report: Arc<()>, names: Vec<String>,
    phase: std::sync::atomic::AtomicU8,
}
impl PartialEq for CloudChoiceTicket {
    fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
}
impl Eq for CloudChoiceTicket {}
impl std::fmt::Debug for CloudChoiceTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudChoiceTicket").field("request_id", &self.request_id()).finish_non_exhaustive()
    }
}
impl CloudChoiceTicket {
    pub fn prepare(owner: SteamId, epoch: u64, origin: Option<LaunchScope>, report: &model::CloudReport) -> Option<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let key = report.review.clone()?;
        if owner == 0 || epoch == 0 || report.app_id == 0 || report.conflicts.is_empty()
            || !report.errors.is_empty() || origin.is_some_and(|s| s.owner != owner || s.login_epoch != epoch
                || s.app_id != report.app_id || s.phase != LaunchPhase::Cloud) { return None; }
        Some(Self(Arc::new(CloudChoiceInner { owner, epoch, app_id: report.app_id,
            request_id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed), origin, report: key,
            names: report.conflicts.iter().map(|c| c.name.clone()).collect(),
            phase: std::sync::atomic::AtomicU8::new(0),
        })))
    }
    pub fn owner(&self) -> SteamId { self.0.owner }
    pub fn epoch(&self) -> u64 { self.0.epoch }
    pub fn app_id(&self) -> AppId { self.0.app_id }
    pub fn request_id(&self) -> u64 { self.0.request_id }
    pub fn origin(&self) -> Option<LaunchScope> { self.0.origin }

    pub fn resolve_command(&self, install_dir: PathBuf, choice: cloud::ConflictChoice, then_launch: Option<LaunchArgs>) -> Option<Command> {
        if then_launch.is_some() != self.origin().is_some() { return None; }
        let (keep_local, keep_cloud) = match choice {
            cloud::ConflictChoice::Cancel => return None,
            cloud::ConflictChoice::KeepLocal => (self.0.names.clone(), Vec::new()),
            cloud::ConflictChoice::KeepCloud => (Vec::new(), self.0.names.clone()),
            cloud::ConflictChoice::PerFile { keep_local, keep_cloud } => (keep_local, keep_cloud),
        };
        Some(Command::ReviewCloudChoice { ticket: self.clone(), install_dir, keep_local, keep_cloud, then_launch })
    }
    pub fn cancel_command(&self) -> Command { Command::CancelCloudChoice { ticket: self.clone() } }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudChoiceStatus {
    Accepted { scope: Option<LaunchScope> },
    Irrevocable,
    Cancelled,
    Completed { continued_launch: bool },
    Rejected(String),
    Failed(String),
    CancelRejected(String),
}

/// Worker-issued identity of a single Play turn, never inferred from a popup or generic Error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LaunchPhase { Prepare, Cloud, Spawn }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LaunchScope {
    pub owner: SteamId,
    pub login_epoch: u64,
    pub app_id: AppId,
    pub turn: u64,
    pub phase: LaunchPhase,
}
impl LaunchScope {
    /// Stable input identity while preparation advances through Cloud and Spawn.
    pub fn turn_key(self) -> (SteamId, u64, AppId, u64) {
        (self.owner, self.login_epoch, self.app_id, self.turn)
    }

    pub fn same_turn(&self, other: &Self) -> bool {
        self.turn_key() == other.turn_key()
    }
}

/// Scoped feedback from the worker. No outcome authorizes an automatic retry, kick or save choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOutcome {
    Begun, Advanced, Failed(String), CloudFailed(String), HeldCloudReview, Cancelled, Started,
}
impl LaunchOutcome {
    pub fn terminal(&self) -> bool {
        !matches!(self, Self::Begun | Self::Advanced)
    }
}

/// One deliberate Play admission for one installed copy. Path and mount
/// evidence are local-only, never Debug or transport text. Retry issues a new
/// attempt with the same identity, not a new default AppID selection.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
pub struct LaunchCopyTicket {
    owner: SteamId,
    login_epoch: u64,
    attempt: u64,
    game: model::InstalledGame,
    volume: local::odin_storage::LibraryId,
    canonical: PathBuf,
    expires: std::time::Instant,
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl std::fmt::Debug for LaunchCopyTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchCopyTicket").field("app_id", &self.game.app_id)
            .field("attempt", &self.attempt).finish_non_exhaustive()
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl LaunchCopyTicket {
    pub fn issue(owner: SteamId, login_epoch: u64, game: &model::InstalledGame,
        volume: local::odin_storage::LibraryId) -> Option<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if owner == 0 || login_epoch == 0 || game.app_id == 0
            || game.state != model::InstallState::Installed || volume.root() != game.library.as_path()
        { return None; }
        volume.check_launch(&game.install_dir).ok()?;
        let canonical = game.install_dir.canonicalize().ok()?;
        let attempt = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        Some(Self { owner, login_epoch, attempt, game: game.clone(), volume, canonical,
            expires: std::time::Instant::now() + std::time::Duration::from_secs(15) })
    }
    pub fn app_id(&self) -> AppId { self.game.app_id }
    pub fn attempt(&self) -> u64 { self.attempt }
    pub fn expired(&self) -> bool { std::time::Instant::now() >= self.expires }
    pub fn matches_context(&self, owner: SteamId, epoch: u64) -> bool {
        owner != 0 && epoch != 0 && self.owner == owner && self.login_epoch == epoch
    }
    pub fn matches_row(&self, game: &model::InstalledGame) -> bool {
        game.app_id == self.game.app_id && game.install_dir == self.game.install_dir
            && game.library == self.game.library && game.state == model::InstallState::Installed
    }
    pub fn retry_candidate(&self, game: &model::InstalledGame, volume: &local::odin_storage::LibraryId) -> bool {
        // Legacy mount IDs can be recycled after an unplug; no retry if the
        // kernel cannot distinguish a remount from the original selection.
        self.matches_row(game) && self.volume == *volume && self.volume.can_restore()
    }
    pub fn copy_matches(&self, game: &model::InstalledGame, volume: &local::odin_storage::LibraryId) -> bool {
        self.retry_candidate(game, volume) && self.current_copy()
    }
    fn current_copy(&self) -> bool {
        self.volume.check_launch(&self.game.install_dir).is_ok()
            && self.game.install_dir.canonicalize().ok().as_ref() == Some(&self.canonical)
    }
    pub fn same_attempt(&self, other: &Self) -> bool {
        self.attempt == other.attempt && self.matches_context(other.owner, other.login_epoch)
            && self.matches_row(&other.game) && self.volume == other.volume && self.canonical == other.canonical
    }
    pub fn retry(&self, owner: SteamId, epoch: u64, game: &model::InstalledGame,
        volume: local::odin_storage::LibraryId) -> Option<Self> {
        if !self.matches_context(owner, epoch) || !self.copy_matches(game, &volume) { return None; }
        let fresh = Self::issue(owner, epoch, game, volume)?;
        (fresh.canonical == self.canonical).then_some(fresh)
    }
}
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod launch_copy_tests {
    use super::*;
    #[test]
    fn w20_cancel_copy_only_admits_the_original_installed_row_and_attempt() {
        let ticket = fixture(1, 2);
        let scope = LaunchScope { owner: 7, login_epoch: 11, app_id: 42, turn: 3, phase: LaunchPhase::Prepare };
        let mut state = State::default();
        state.phase = state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 11;
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
        state.launch_copy_receipt = Some(LaunchCopyReceipt { ticket: ticket.clone(), status: LaunchCopyStatus::Accepted(scope) });
        assert_eq!(state.pending_launch_cancel_for_copy(&ticket.game), Some(scope));
        let mut wrong_volume = ticket.game.clone();
        wrong_volume.library = PathBuf::from("/fixture/A");
        wrong_volume.install_dir = PathBuf::from("/fixture/A/steamapps/common/Play");
        assert_eq!(state.pending_launch_cancel_for_copy(&wrong_volume), None);
        // Both checks short-circuit before any mount/canonical path probes.
        assert!(!state.accepts_pending_launch_cancel_from_ticket(&scope, &fixture(2, 2)));
        assert!(!state.accepts_pending_launch_cancel_from_ticket(&scope, &fixture(1, 3)));
        state.apply(&Event::LaunchScoped { scope: LaunchScope { turn: 4, ..scope }, outcome: LaunchOutcome::Begun });
        assert_eq!(state.pending_launch_cancel_for_copy(&ticket.game), None);
    }

    pub(crate) fn fixture(attempt: u64, mount: u64) -> LaunchCopyTicket {
        // Synthetic identity only: do not probe a device, filesystem or login.
        let volume = serde_json::from_value(serde_json::json!({
            "root":"/fixture/B", "canonical":"/fixture/B", "boot":"fixture",
            "mount":mount, "unique_mount":mount, "mount_point":"/fixture/B",
            "device":1, "root_inode":2, "apps_inode":3, "apps_device":1
        })).unwrap();
        LaunchCopyTicket { owner: 7, login_epoch: 11, attempt, volume,
            canonical: PathBuf::from("/fixture/B/steamapps/common/Play"),
            game: model::InstalledGame {
                app_id: 42, name:"fixture".into(), library:PathBuf::from("/fixture/B"),
                install_dir:PathBuf::from("/fixture/B/steamapps/common/Play"), size_on_disk:0,
                last_updated:None,last_update_bytes:None,last_played:None,playtime_minutes:None,
                state:model::InstallState::Installed,
            },
            expires:std::time::Instant::now()+std::time::Duration::from_secs(15),
        }
    }
    #[test]
    fn exact_copy_ticket_does_not_follow_default_or_remount() {
        let b = fixture(1, 19);
        let mut a=b.game.clone();
        a.library=PathBuf::from("/fixture/A");
        a.install_dir=PathBuf::from("/fixture/A/steamapps/common/Play");
        assert!(!b.matches_row(&a));
        assert!(b.matches_row(&b.game));
        assert!(b.retry_candidate(&b.game,&b.volume));
        assert!(!b.retry_candidate(&b.game,&fixture(2,20).volume));
        assert!(!b.matches_context(7,12));
        assert!(!b.matches_context(8,11));
        assert!(!b.same_attempt(&fixture(2,19)));
        assert!(!b.same_attempt(&fixture(1,20)));
        assert!(b.same_attempt(&fixture(1,19)));
        let mut stale=b.clone(); stale.expires=std::time::Instant::now();
        assert!(stale.expired());
        a=b.game.clone();a.state=model::InstallState::UpdateRequired;
        assert!(!b.matches_row(&a));
    }
    #[test]
    fn copy_receipt_rejects_replay_and_relogin() {
        let mut state = State::default();
        state.steam_id=7;state.launch_epoch=11;state.account="fixture".into();
        state.phase=state::Phase::LoggedIn;state.link=Link::Online;
        let b=fixture(1,19);
        let scope=LaunchScope { owner:7,login_epoch:11,app_id:42,turn:1,phase:LaunchPhase::Prepare };
        let event=|ticket,status| Event::LaunchCopyReceipt(LaunchCopyReceipt {ticket,status});
        state.apply(&event(b.clone(),LaunchCopyStatus::Accepted(scope)));
        assert!(matches!(state.launch_copy_receipt.as_ref().unwrap().status,LaunchCopyStatus::Accepted(_)));
        state.apply(&event(b,LaunchCopyStatus::Rejected));
        assert!(matches!(state.launch_copy_receipt.as_ref().unwrap().status,LaunchCopyStatus::Accepted(_)));
        state.apply(&Event::LaunchScoped {scope,outcome:LaunchOutcome::Begun});
        let fresh=fixture(2,19);
        state.apply(&event(fresh.clone(),LaunchCopyStatus::Accepted(scope)));
        assert_eq!(state.launch_copy_receipt.as_ref().unwrap().ticket.attempt(),1);
        state.apply(&event(fresh.clone(),LaunchCopyStatus::Rejected));
        assert_eq!(state.launch_copy_receipt.as_ref().unwrap().ticket.attempt(),2);
        state.apply(&Event::LaunchEpoch {owner:7,epoch:12});
        assert!(state.launch_copy_receipt.is_none());
        state.apply(&event(fresh,LaunchCopyStatus::Rejected));
        assert!(state.launch_copy_receipt.is_none());
    }

    #[test]
    fn w27_typed_copy_busy_receipt_keeps_original_attempt_and_rejects_revoked_owner() {
        let mut state = State::default();
        state.steam_id=7; state.launch_epoch=11; state.account="fixture".into();
        state.phase=state::Phase::LoggedIn; state.link=Link::Online;
        let original=fixture(1,19);
        let event=|ticket,status| Event::LaunchCopyReceipt(LaunchCopyReceipt {ticket,status});
        state.apply(&event(original.clone(),LaunchCopyStatus::RejectedOtherDeviceBusy));
        let receipt=state.launch_copy_receipt.as_ref().unwrap();
        assert!(receipt.ticket.same_attempt(&original));
        assert!(matches!(receipt.status,LaunchCopyStatus::RejectedOtherDeviceBusy));
        assert!(state.launch_scope.is_none());
        assert!(state.launching.is_none());
        let retry=fixture(2,19);
        state.apply(&event(retry.clone(),LaunchCopyStatus::Rejected));
        state.apply(&event(original.clone(),LaunchCopyStatus::RejectedOtherDeviceBusy));
        assert!(state.launch_copy_receipt.as_ref().unwrap().ticket.same_attempt(&retry));
        assert!(matches!(state.launch_copy_receipt.as_ref().unwrap().status,LaunchCopyStatus::Rejected));
        state.apply(&Event::LaunchEpoch {owner:7,epoch:12});
        assert!(state.launch_copy_receipt.is_none());
        state.apply(&event(fixture(3,19),LaunchCopyStatus::RejectedOtherDeviceBusy));
        assert!(state.launch_copy_receipt.is_none());
        state.apply(&Event::Link(Link::Offline));
        state.apply(&event(retry,LaunchCopyStatus::RejectedOtherDeviceBusy));
        assert!(state.launch_copy_receipt.is_none());
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Debug, Clone, Copy)]
pub enum LaunchCopyStatus {
    Accepted(LaunchScope),
    Rejected,
    /// The original valid selected-copy attempt was refused before a launch
    /// turn because the authenticated same-account CM busy witness was fresh.
    /// Not family lender occupancy, and never a takeover or launch admission.
    RejectedOtherDeviceBusy,
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Debug, Clone)]
pub struct LaunchCopyReceipt { pub ticket: LaunchCopyTicket, pub status: LaunchCopyStatus }

/// Opaque identity of a specific worker, launch turn and installed copy.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ShaderPreparationTicket {
    scope: LaunchScope,
    worker: u64,
    connection: u64,
    canonical_copy: std::path::PathBuf,
}
impl std::fmt::Debug for ShaderPreparationTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShaderPreparationTicket").field("scope",&self.scope)
            .field("worker",&self.worker).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchPreparationStage {
    /// The current launch admitted its exact copy to the Proton prefix worker.
    RuntimePreparing,
    /// Retire the running label without implying success or verified cleanup.
    RuntimePreparationEnded,
    InstallPreparing,
    InstallCompleted,
    InstallFailed,
    InstallPartial { completed: usize },
    InstallExecutedUnconfirmed { completed: usize },
    ShaderCompiling { done: u32, total: u32 },
    ShaderSkipRequested,
    ShaderReaping,
    ShaderReapFailed,
    ShaderReaped,
    ShaderCompiled,
    ShaderSkipped,
    ShaderDegraded,
    ShaderStorageFull,
    ShaderInputsChanged,
    ShaderNotStarted,
}

#[derive(Clone, PartialEq, Eq)]
pub struct LaunchPreparationReceipt {
    pub stage: LaunchPreparationStage,
    pub skip: Option<ShaderPreparationTicket>,
    ticket: ShaderPreparationTicket,
    selected_dir: std::path::PathBuf,
    sequence: u64,
}
impl std::fmt::Debug for LaunchPreparationReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchPreparationReceipt").field("stage",&self.stage)
            .field("ticket",&self.ticket).field("sequence",&self.sequence).finish_non_exhaustive()
    }
}

/// Coverage of the exact current PICS catalogue, not a compatibility verdict
/// for any individual app. Unknown/incomplete never certify an empty tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StoreOsCoverage {
    #[default]
    Unknown,
    Loading,
    Incomplete,
    Complete,
    Stale,
}
/// Opaque local actor-issued one-use offer. No AppID, roster, query or
/// credentials are carried to the UI; the actor retains the bounded remainder.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct StoreOsResumeOffer {
    pub(crate) owner:SteamId,
    pub(crate) epoch:u64,
    pub(crate) generation:u64,
    pub(crate) turn:u64,
    pub(crate) serial:u64,
    pub(crate) expires:std::time::Instant,
}
impl std::fmt::Debug for StoreOsResumeOffer {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str("StoreOsResumeOffer(<redacted>)")}
}
impl StoreOsResumeOffer {
    pub(crate) fn matches_scope(self,owner:SteamId,epoch:u64,generation:u64,turn:u64)->bool{
        self.owner!=0&&self.epoch!=0&&self.turn!=0&&self.serial!=0
            &&(self.owner,self.epoch,self.generation,self.turn)==(owner,epoch,generation,turn)
    }
    pub fn valid_at(self,now:std::time::Instant)->bool{now<self.expires}
    pub fn remaining(self,now:std::time::Instant)->std::time::Duration{self.expires.saturating_duration_since(now)}
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StoreOsCoveragePublication {
    pub owner: SteamId,
    pub epoch: u64,
    pub generation: u64,
    pub turn: u64,
    pub status: StoreOsCoverage,
    pub resume:Option<StoreOsResumeOffer>,
}
impl std::fmt::Debug for StoreOsCoveragePublication {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        f.debug_struct("StoreOsCoveragePublication").field("epoch",&self.epoch)
            .field("turn",&self.turn).field("status",&self.status).finish_non_exhaustive()
    }
}

/// Current transport's catalogue membership readout. A new turn with no apps
/// begins and revokes the old proof; no apps on the same turn retires it.
/// Only matched complete personal license membership publishes a confirmed set.
/// This is not a launch or download capability.
#[derive(Clone)]
pub struct CurrentCatalogLicense {
    pub owner: SteamId,
    pub epoch: u64,
    pub turn: u64,
    pub apps: Option<Arc<std::collections::BTreeSet<AppId>>>,
}

impl std::fmt::Debug for CurrentCatalogLicense {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurrentCatalogLicense")
            .field("epoch", &self.epoch).field("turn", &self.turn)
            .field("confirmed", &self.apps.is_some()).finish()
    }
}

/// Exact terminal evidence from an already verified native game launcher.
/// This is the launcher process's result, not a game crash classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeLauncherReason {
    Code(i32),
    Signal(i32),
}

/// A validated first selectable directory, or the original final probe result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionProbeStage {
    Catalog,
    Final,
}

/// The actual result of a region probe, retaining its original account,
/// launch epoch and request identity even if the requesting view changes.
#[derive(Debug, Clone)]
pub struct RegionProbeReceipt {
    pub owner: SteamId,
    pub epoch: u64,
    pub request_id: u64,
    pub stage: RegionProbeStage,
    pub regions: Vec<model::DownloadRegion>,
}

/// Validated, bounded, account-private CM publication; never persisted.
#[derive(Debug, Clone)]
pub struct OwnedOskAssets {
    emoticons: Vec<String>,
    stickers: Vec<String>,
}

/// Reducer-owned scope. A transport coming back online alone cannot rearm an old read.
#[derive(Debug, Clone, Default)]
pub struct OskInventory {
    scope: Option<(SteamId, u64)>,
    ready: Option<Arc<OwnedOskAssets>>,
}

/// Actor-issued identity for an admitted Recent Players read. The
/// reducer only accepts this ticket from the current authenticated login
/// and its latest started turn; it is not a permission or write token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecentPlayersReadTicket {
    pub owner: SteamId,
    pub epoch: u64,
    pub ordinal: u64,
}

/// Exact actor-owned read identity; a room id alone cannot authorize a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupHistoryReadTicket {
    pub(crate) owner: SteamId,
    pub(crate) epoch: u64,
    pub(crate) group: GroupChatId,
    pub(crate) room: ChatRoomId,
    pub(crate) before: Option<(u32, u32)>,
    pub(crate) membership: u64,
    pub(crate) visit: u64,
    pub(crate) order: u64,
}

#[derive(Debug, Clone)]
pub enum GroupHistoryOutcome {
    Loading,
    Failed,
    Page { more: bool, messages: Vec<GroupMessage> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupHistoryStatus { Loading, Failed, Ready }

/// In-memory readout identity captured from the accepted worker, never a file-operation grant.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Debug)]
pub struct ArchiveTicket {
    pub(crate) serial: u64,
    pub(crate) owner: SteamId,
    pub(crate) epoch: u64,
    pub(crate) app: AppId,
    pub(crate) volume: local::odin_storage::LibraryId,
    pub(crate) folder: PathBuf,
    pub(crate) library: PathBuf,
    // Restore targets are new folders; backup sources additionally need their manifest fingerprint.
    pub(crate) source: Option<(u64, Option<u64>, model::InstallState)>,
    pub(crate) name: String,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl ArchiveTicket {
    pub fn backup(serial: u64, owner: SteamId, epoch: u64, game: &model::InstalledGame,
        volume: local::odin_storage::LibraryId) -> Self {
        Self { serial, owner, epoch, app: game.app_id, volume, library: game.library.clone(),
            folder: game.install_dir.clone(), source: Some((game.size_on_disk, game.last_updated, game.state)), name: String::new() }
    }

    pub fn restore(serial: u64, owner: SteamId, epoch: u64, app: AppId, name: String,
        library: PathBuf, install_dir: &str, volume: local::odin_storage::LibraryId) -> Self {
        let folder = library.join("steamapps/common").join(install_dir);
        Self { serial, owner, epoch, app, volume, library, folder, source: None, name }
    }

    /// Compare only against the unique published row and its paired volume, never probe a path.
    pub fn proves_copy(&self, owner: SteamId, epoch: u64, selected: Option<&model::InstalledGame>,
        rows: &[model::InstalledGame], volume_current: impl FnOnce(&local::odin_storage::LibraryId) -> bool) -> bool {
        let Some(game) = selected else { return false; };
        let matches = |g: &model::InstalledGame| self.app == g.app_id && self.folder == g.install_dir
            && self.library == g.library && self.volume.root() == self.library.as_path()
            && self.source.is_none_or(|stamp| stamp == (g.size_on_disk, g.last_updated, g.state));
        let mut at_path = rows.iter().filter(|g| g.install_dir == self.folder);
        self.owner != 0 && self.epoch != 0 && self.owner == owner && self.epoch == epoch
            && matches(game) && at_path.next().is_some_and(matches) && at_path.next().is_none()
            && volume_current(&self.volume)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug)]
pub enum ArchiveUpdate { Accepted(u64), Bytes(u64, u64), Finished }

#[derive(Debug, Clone)]
pub enum Event {
    OwnedOskAssets { owner: SteamId, epoch: u64, assets: Arc<OwnedOskAssets> },
    /// Invalidation only: no account preferences are supplied by a CM hint.
    StoreAccountPreferencesChanged { owner: SteamId, launch_epoch: u64, revision: u64 },
    LaunchEpoch { owner: SteamId, epoch: u64 },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    LaunchCopyReceipt(LaunchCopyReceipt),
    CloudReviewOrigin { owner: SteamId, epoch: u64, app_id: AppId, report: Arc<()>, origin: Option<LaunchScope> },
    DlcPlanReceipt { owner: SteamId, login_epoch: u64, app_id: AppId, ticket: u64, accepted: bool },
    CloudChoiceReceipt { ticket: CloudChoiceTicket, status: CloudChoiceStatus },
    CloudHoldCancelRejected { scope: LaunchScope, reason: String },
    OtherDevicePlaying { owner: SteamId, epoch: u64, blocked: Option<bool>, app_id: Option<AppId> },
    LaunchScoped { scope: LaunchScope, outcome: LaunchOutcome },
    LaunchPreparation(LaunchPreparationReceipt),
    ChatAttachmentFailed(String),
    ChatTextUnconfirmed,
    Connecting,
    /// Native actor login attempt. The desktop projects an admitted event to
    /// the existing Connecting view; a stale attempt must never reset it.
    ConnectingScoped { attempt: u64 },
    /// Show this URL as a QR code (it may be replaced by a newer one).
    QrChallenge { url: String },
    /// Steam Guard needs the user. `guards` lists allowed options, preferred first.
    GuardRequired { guards: Vec<Guard> },
    GuardCodeRejected(String),
    LoginFailed(String),
    /// The user left a pending sign-in before it completed.
    LoginCancelled,
    /// A saved login couldn't reach Steam (no network, servers down). The
    /// login itself is fine; offline mode is possible if `offline_ready`.
    ConnectionError { account: String, message: String, offline_ready: bool },
    /// A saved-account connection failure carries the actual login attempt.
    ConnectionErrorScoped { attempt: u64, account: String, message: String, offline_ready: bool },
    /// The connection to Steam changed (online, offline mode, reconnecting).
    Link(Link),
    /// Play sessions recorded while not connected: (game, seconds in all,
    /// seconds not on Steam yet). Replaces the earlier list.
    OfflinePlaytime(Vec<(AppId, u64, u64)>),
    /// Atomic persisted duration/date snapshot, emitted on the originating login's sink.
    OfflinePlayHistory { owner: SteamId, rows: Vec<(AppId, u64, u64, Option<u64>)> },
    /// Games whose Steam Cloud upload waits for a connection (full list).
    CloudPending(Vec<AppId>),
    /// Same owner/login/connection/read publication, not two independent list events.
    CloudPendingPaired(crate::cloud::CloudPendingPublication),
    /// Full-owner subset of the current pending list, for display only.
    CloudPendingOwned { owner: SteamId, apps: Vec<AppId> },
    /// A game started offline without its Steam Cloud download.
    CloudSkipped { app_id: AppId },
    LoggedIn { steam_id: SteamId, account: String },
    AccountInfo { persona_name: String, country: String },
    /// Number of licenses; owned apps follow in [`Event::Apps`].
    Licenses { count: usize },
    CurrentCatalogLicense(CurrentCatalogLicense),
    Apps(Vec<OwnedApp>),
    /// Current authenticated StoreOS coverage, independent of cached Apps.
    StoreOsCoverage(StoreOsCoveragePublication),
    /// Read-only witness of the accepted general catalogue used for StoreOS display.
    /// Never grants a personal license, request, or action.
    StoreOsCatalogWitness(state::StoreOsCatalogWitness),
    /// Full friends list (replaces any earlier one).
    Friends(Vec<(SteamId, Relationship)>),
    /// A receive-only category snapshot from an authenticated CM generation.
    FriendGroupsRead(FriendGroupsReceipt),
    /// Authenticated request directions, independent of cached display data.
    FriendRequestRoster(FriendRequestRoster),
    /// Personas whose details changed (friends and yourself).
    Personas(Vec<Persona>),
    /// Current authenticated CM persona-state observation, separate from
    /// cached/async group Personas which cannot attest a Library playing fact.
    LibraryFriendPresence { owner: SteamId, epoch: u64, deltas: Vec<state::LibraryFriendPresenceDelta> },
    /// Names of games outside your library (e.g. what friends are playing).
    AppNames(Vec<(AppId, String)>),
    /// A game has been asked to launch and is preparing (workshop/cloud/host startup).
    GameLaunching { app_id: AppId },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    LaunchAbortReady(LaunchAbortTicket),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    LaunchAbortStatus { app_id: AppId, status: LaunchAbortStatus },
    /// Only a pending launch was cancelled. No assertion about process exit.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    LaunchCancelled { app_id: AppId },
    GameStarted { app_id: AppId },
    /// Same actor FIFO, immediately after the authenticated GameStarted edge.
    StopReviewReady { ticket: StopReviewTicket },
    /// The exact reviewed run was retired or its one use was consumed.
    StopReviewRevoked { ticket: StopReviewTicket },
    /// Exact, single-use actor receipt; not a GameStopped event.
    StopReviewOutcome { ticket: StopReviewTicket, status: GameExitStatus },
    ForceExitReviewReady { ticket: ForceExitReviewTicket },
    ForceExitReviewRevoked { ticket: ForceExitReviewTicket },
    /// The `STEAMINRUST_IPC` value for a game started by hand ([`Command::AttachGame`]).
    GameAttached { app_id: AppId, env: String },
    /// A game asked for Steam's overlay (see `ipc::protocol::Request::Overlay`
    /// for `dialog` and `target`): Aurora's overlay should open there.
    GameOverlay { app_id: AppId, dialog: String, target: String },
    /// A running game requested the on-screen keyboard (`ShowGamepadTextInput`
    /// or `ShowFloatingGamepadTextInput`).
    GameTextInputOpen {
        app_id: AppId,
        token: String,
        pid: u32,
        request_id: u64,
        floating: bool,
        password: bool,
        multiline: bool,
        description: String,
        char_max: u32,
        existing_text: String,
        rect: Option<(i32, i32, i32, i32)>,
    },
    /// A running game dismissed its active on-screen keyboard request.
    GameTextInputDismiss {
        app_id: AppId,
        token: String,
        pid: u32,
        request_id: u64,
    },
    /// Launch paused before a detected anti-cheat game uses the headless host.
    AntiCheatWarning { app_id: AppId, install_dir: PathBuf, args: LaunchArgs, skip_cloud: bool },
    SteamHandoffRequested { app_id: AppId, request_id: u64, reason: String, by_preference: bool },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    SteamExitRequested { app_id: AppId, request_id: u64 },
    /// How a game is being started.
    LaunchMode { app_id: AppId, mode: LaunchMode },
    /// A game's shaders are compiling before it starts (`done` of `total`
    /// pipelines; `total` is 0 until Fossilize has counted them).
    ShaderCompile { app_id: AppId, done: u32, total: u32 },
    /// Shader compiling ended (finished or skipped); the game starts next.
    ShaderCompileDone { app_id: AppId },
    /// The game's install script is running (first launch): the step's
    /// name, or `None` once it's done and the game starts next.
    InstallScript { app_id: AppId, step: Option<String> },
    /// Steam Cloud is syncing a game's saves (before launch or after exit).
    CloudSyncing { app_id: AppId },
    /// A revoked automatic exit upload released this read. No sync outcome,
    /// retry, pending-queue change, or user-visible error is implied.
    CloudExitUploadRetired { owner: SteamId, epoch: u64, app_id: AppId, read: u64 },
    /// Result of a Steam Cloud sync. `held_launch` is set when the game
    /// wasn't started because of conflicts (its launch arguments).
    CloudReport { report: model::CloudReport, held_launch: Option<LaunchArgs> },
    /// Read-only, non-launch Check produced this exact actionable conflict.
    /// Presentation only: never authorizes a write, a choice, or a launch.
    CloudInitialConflictCheck { owner: SteamId, epoch: u64, app_id: AppId, read: u64, review: Arc<()> },
    /// Independently signed worker result, including an empty successful list.
    CloudSourceRead { source: CloudReportSource, read: u64, request: Option<u64>, report: model::CloudReport },
    /// The selected read did not yield a verified result for this copy.
    CloudSourceReadRejected { source: CloudReportSource, request: u64, busy: bool },
    /// A terminal read-only Check on the original still-held launch; never
    /// dispatch a generic CloudReport or release its old choice.
    HeldCloudCheckReceipt { source: CloudReportSource, scope: LaunchScope,
        review: Arc<()>, request: u64, outcome: HeldCloudCheckOutcome },
    /// Presentation only: never applied as a sync report, review or selection.
    PropertiesFilesResult(cloud::BrowseReceipt),
    /// Compatibility observation for older quota producers.
    PropertiesQuotaResult { ticket: cloud::PropertiesQuotaTicket, result: Option<cloud::PropertiesQuota> },
    /// Actual single Properties Cloud quota readback, scoped to the same read ticket.
    PropertiesQuotaTypedResult { ticket: cloud::PropertiesQuotaTicket, outcome: cloud::PropertiesQuotaOutcome },
    /// Same actor read as CloudSyncing / CloudReport; optional quota is not a sentinel.
    CloudQuotaReadStarted { owner: SteamId, epoch: u64, app_id: AppId, read: u64 },
    CloudQuotaReadFinished { owner: SteamId, epoch: u64, app_id: AppId, read: u64, limit: Option<u64> },
    /// A verified native launcher's unexpected terminal result. The original
    /// producer sends this immediately before its one matching GameStopped.
    /// It does not itself change gameplay, launch, cloud or error state.
    NativeLauncherExit { owner: SteamId, epoch: u64, app_id: AppId, reason: NativeLauncherReason },
    /// The matching admitted worker ended after an explicit stop request.
    /// Ordered immediately before GameStopped; not proof of the process's
    /// precise exit code or authority to stop any process.
    RequestedGameExit { owner: SteamId, app_id: AppId },
    GameStopped { app_id: AppId },
    /// A game was stopped because its Steam DRM refused Aurora's
    /// steamclient; Play it again (it now starts on Valve's engine).
    RelaunchForSteamDrm { app_id: AppId },
    /// The running game entered (`Some`) or left a matchmaking lobby, so
    /// friends can be invited to it.
    GameLobby { app_id: AppId, lobby: Option<u64> },
    /// The running game's join string (rich presence `connect`), so friends
    /// can be invited to the game itself.
    GameConnect { app_id: AppId, connect: Option<String> },
    /// A chat message, incoming or sent by you (`from == your SteamID`).
    Message(ChatMessage),
    Typing { from: SteamId },
    History { friend: SteamId, messages: Vec<ChatMessage> },
    DirectHistoryStarted(friend_history_cursor::Read),
    DirectHistoryPage { read: friend_history_cursor::Read, rows: Option<Vec<((u32, u32), ChatMessage)>>, more: bool },
    ChatGroups(Vec<ChatGroup>),
    ChatGroupUpdated(ChatGroup),
    GroupHeaderUpdated(ChatGroup),
    GroupMembersUpdated { group_id: GroupChatId, members: Vec<ChatGroupMember>, total: Option<u32>, virtualized: bool },
    ChatGroupRemoved(GroupChatId),
    GroupJoined(GroupChatId),
    GroupHistory { group_id: GroupChatId, chat_id: ChatRoomId, prepend: bool, more: bool, messages: Vec<GroupMessage> },
    GroupHistoryReadback { ticket: GroupHistoryReadTicket, outcome: GroupHistoryOutcome },
    GroupMessage(GroupMessage),
    GroupMessageDeleted { group_id: GroupChatId, chat_id: ChatRoomId, messages: Vec<(u32, u32)> },
    GroupMessageReaction { group_id: GroupChatId, chat_id: ChatRoomId, timestamp: u32, ordinal: u32, reaction_type: i32, reaction: String, reactor: SteamId, is_add: bool },
    GroupAck { group_id: GroupChatId, chat_id: ChatRoomId, timestamp: u32 },
    /// Unread direct-message session counts returned on connect.
    UnreadFriendMessages(Vec<(SteamId, usize)>),
    /// Direct-message read receipt confirmed locally or via multi-device echo.
    FriendMessagesAcked { friend: SteamId, timestamp: u32 },
    /// Localized status returned to the session actor and accepted for the
    /// exact current activity request. Not a new persona or permission grant.
    FriendRichPresence { owner: SteamId, epoch: u64, steam_id: SteamId, app_id: AppId, rich_status: String },
    GroupMemberChanged { group_id: GroupChatId, member: ChatGroupMember, change: i32 },
    GroupRoomsChanged { group_id: GroupChatId, default_chat_id: ChatRoomId, rooms: Vec<ChatRoomChannel> },
    GroupInviteResolved { key: String, result: Result<GroupInviteInfo, String> },
    /// Receipt tied to the original native management command, not a bare group ID.
    GroupManagement(chat_groups::GroupManagementReceipt),
    GroupInviteLinks { group_id: GroupChatId, result: Result<Vec<GroupInviteLink>, String> },
    GroupBanList { group_id: GroupChatId, result: Result<Vec<GroupBanInfo>, String> },
    GroupMemberSearch { group_id: GroupChatId, results: Vec<Persona> },
    /// Your Steam level.
    Level(u32),
    /// Steam Wallet balance in cents, with Steam's currency code.
    /// `pending` is money Steam hasn't released yet (recent Market sales, refunds).
    Wallet { balance: i64, currency: i32, pending: i64 },
    Profile(ProfileInfo),
    /// Your account's email address (shown in Settings → Account).
    Email { address: String, validated: bool },
    /// The exact transport has admitted a new request for this item category.
    InventoryReadStarted { steam_id: SteamId, app_id: AppId, context_id: u64 },
    Inventory(model::Inventory),
    MarketPrice { app_id: AppId, hash_name: String, full: bool, result: Result<model::MarketPrice, String> },
    /// A listing receipt is not an inventory snapshot. Ok(true) requires a further confirmation.
    ItemListed { app_id: AppId, context_id: u64, asset_id: u64, result: Result<bool, String> },
    MyListings(Result<model::MyListings, String>),
    MarketHistory(Result<model::MarketHistory, String>),
    ProfileEdit(Result<model::ProfileEdit, String>),
    GeneralProfileSaved { ticket: profile_edit::GeneralTicket, values: profile_edit::GeneralValues, outcome: profile_edit::GeneralOutcome },
    GeneralProfileRead { write: profile_edit::GeneralTicket, attempt: profile_edit::GeneralTicket, result: Result<profile_edit::GeneralValues, String> },
    StartupMoviesStarted { ticket: model::StartupMovieTicket },
    StartupMoviesFinished {
        ticket: model::StartupMovieTicket,
        result: Result<model::StartupMovieInventory, model::StartupMovieFailure>,
    },
    ProfileSaved { what: model::ProfileSave, result: Result<(), String> },
    /// (code, name) for [`Command::LoadLocations`].
    Locations { country: Option<String>, state: Option<String>, result: Result<Vec<(String, String)>, String> },
    SteamCollections(Result<Vec<model::SteamCollection>, String>),
    SteamCollectionRules { owner: SteamId, epoch: u64, result: Result<model::CollectionRules, String> },
    /// Actual worker acceptance, not completion of any transfer or a measured speed.
    DownloadSettingsApplied { owner: SteamId, epoch: u64, request_id: u64, result: Result<DownloadSettings, String> },
    /// A `SaveSteamCollections` finished (the same lists, so the library
    /// knows what Steam now has).
    SteamCollectionsSaved { save: Vec<(String, collections::Entry)>, delete: Vec<String>, result: Result<(), String> },
    /// Comments on a profile, or why they can't be shown (private, turned off).
    Comments { steam_id: SteamId, result: Result<model::Comments, String> },
    CommentPageStarted { read: social::CommentPageRead },
    CommentPageFinished { read: social::CommentPageRead, result: Result<model::Comments, String> },
    /// An actual successful mutation invalidating only prior reads of its target.
    ProfileCommentsChanged { owner: SteamId, epoch: u64, subject: SteamId, order: u64 },
    Showcases { steam_id: SteamId, result: Result<Vec<model::Showcase>, String> },
    // Legacy unattributed notifications are not a current page read receipt.
    ProfilePage { steam_id: SteamId, result: Result<model::ProfilePage, String> },
    ProfilePageReadStarted { read: model::ProfilePageRead },
    ProfilePageReadFinished { read: model::ProfilePageRead, result: Result<model::ProfilePage, String> },
    Aliases { steam_id: SteamId, result: Result<Vec<model::Alias>, String> },
    /// A custom profile URL's SteamID (`vanity` as asked, lowercase).
    ProfileUrlResolved { vanity: String, result: Result<SteamId, String> },
    /// Outcome of "Clear Previous Aliases".
    AliasesCleared(Result<(), String>),
    CommentPosted { steam_id: SteamId, result: Result<(), String> },
    ServerInfo { addr: String, result: Result<crate::a2s::ServerInfo, String> },
    GameServerList { request_id: u64, result: Result<Vec<model::GameServerEntry>, String> },
    LanServerList { request_id: u64, servers: Vec<model::GameServerEntry> },
    BrowserServerPart { request_id: u64, addr: String, part: game_servers::BrowserServerPart },
    RecentPlayersStarted { ticket: RecentPlayersReadTicket },
    RecentPlayers { ticket: RecentPlayersReadTicket, result: Result<Vec<model::RecentPlayer>, String> },
    CoplayRecorded { steam_id: SteamId, app_id: AppId, time: u64 },
    Blocked { steam_id: SteamId, result: Result<bool, String> },
    Badges { steam_id: SteamId, result: Result<model::Badges, String> },
    Reviews { steam_id: SteamId, page: u32, result: Result<model::UserReviews, String> },
    /// Ordinary current actor-bound Profile admission (None) or terminal
    /// success/failure (Some). Retains no strong connection token.
    ProfileReviewsCurrent(ProfileReviewRead),
    /// Claimable only by the exact living explicit retry, not a sidebar page.
    ProfileReviewsScoped { request: ProfileReviewRequest, result: Result<model::UserReviews, String> },
    /// A page of a game's reviews (`more`: added after the loaded ones).
    AppReviews { app_id: AppId, filter: model::ReviewFilter, more: bool, result: Result<model::AppReviews, String> },
    /// Does not update the shared, unscoped Store cache.
    AppReviewsScoped { request: std::sync::Weak<()>, result: Result<model::AppReviews, String> },
    /// Your store discovery queue (app ids, next to see first).
    DiscoveryQueue(Result<Vec<AppId>, String>),
    /// A response never holds a strong handle that could revive a retired request.
    DiscoveryQueueScoped { owner: SteamId, launch_epoch:u64, request:std::sync::Weak<()>,
        result:Result<Vec<AppId>,String> },
    /// The existing companion followed-list refresh, bound to the same queue read.
    DiscoveryQueueFollowedScoped { owner: SteamId, launch_epoch:u64, request:std::sync::Weak<()>,
        ids:Vec<AppId> },
    DiscoverySkipped { request: Arc<()>, confirmed: bool },
    /// Your Steam Points Shop balance.
    PointsBalance(Result<u64, String>),
    /// "Not interested" was saved (or reverted if `result.is_err()`).
    AppIgnored { app_id: AppId, ignored: bool, result: Result<(), String> },
    /// Games you follow on Steam.
    FollowedApps(Vec<AppId>),
    /// Follow/unfollow finished (`result` holds the new followed state on `Ok`).
    AppFollowed { app_id: AppId, result: Result<bool, String> },
    MyReview { app_id: AppId, ticket: Arc<()>, result: Result<Option<model::UserReview>, String> },
    /// A review was posted (`deleted`: removed) or failed.
    ReviewSaved { app_id: AppId, request: Arc<()>, deleted: bool, result: Result<(), String> },
    /// Real worker admission of the exact scoped recommendation read.
    StoreRecsStarted(store_recs::StoreRecsTicket),
    StoreRecommendations {
        ticket: store_recs::StoreRecsTicket,
        result: store_recs::StoreRecsResult,
    },
    TradeOfferSent { partner: SteamId, result: Result<model::TradeOfferSent, String> },
    Groups { steam_id: SteamId, result: Result<Vec<model::UserGroup>, String> },
    /// Local demo fixture only. Live network reads must publish a viewer-bound snapshot.
    CardSet { steam_id: SteamId, app_id: AppId, foil: bool, result: Result<model::CardSet, String> },
    /// One network reply, including failures, bound to the viewer and login
    /// generation at dispatch (not the profile being viewed or the later session).
    CardSetSnapshot {
        viewer: SteamId, login_epoch: u64, steam_id: SteamId, app_id: AppId, foil: bool,
        result: Result<model::CardSet, String>,
    },
    /// The full notification list (replaces the old one).
    Notifications(model::Notifications),
    /// Follows a fresh online inbox. Old snapshots are view-only.
    NotificationAccess { owner: SteamId, ticket: std::sync::Weak<()> },
    /// One authoritative actor refresh with its revocable capability.
    NotificationSnapshot { owner: SteamId, login_epoch: u64, refresh: u64,
        ticket: std::sync::Weak<()>, data: model::Notifications },
    /// A complete frozen unread cohort for exactly this published inbox.
    /// Missing proof is not an empty cohort.
    NotificationReadCohort { owner: SteamId, login_epoch: u64, refresh: u64,
        ticket: std::sync::Weak<()>, ids: Vec<u64> },
    NotificationReadPending(NotificationReadRequest),
    NotificationReadReceipt { request: NotificationReadRequest, confirmed: bool },
    /// Legacy arrival data without presentation authority; never an inbox update.
    NotificationsArrived(Vec<model::Notification>),
    /// Preview only; the authoritative Feed refresh is independent.
    NotificationPopupOffer { proof: NotificationPopupProof, rows: Vec<model::Notification> },
    /// Repaint after a popup-only witness has retired; not an inbox mutation.
    NotificationPopupRetired,
    // Legacy diagnostic callbacks; these have no authenticated UI cache authority.
    SupportTickets(Result<Vec<model::SupportTicket>, String>),
    SupportTicket { id: String, result: Result<Vec<model::SupportMessage>, String> },
    SupportReadStarted { read: support::ReadRequest },
    SupportReadFinished { read: support::ReadRequest, result: support::ReadResult },
    /// Seed only the explicit local demo, never an authenticated account.
    DemoSupportTickets(Vec<model::SupportTicket>),
    DemoSupportTicket { id: String, messages: Vec<model::SupportMessage> },
    AccountSecurity(Result<model::AccountSecurity, String>),
    /// A page of purchase history; `more` is true when it continues the list.
    Purchases { more: bool, result: Result<model::PurchasePage, String> },
    LicenseList(Result<Vec<model::License>, String>),
    Family { steam_id: SteamId, result: Result<model::FamilyStatus, String> },
    /// Completion of the exact Settings read. The ordinary Family event remains the shared roster input.
    SettingsFamilyReadback { request: FamilySettingsRead, result: Result<model::FamilyStatus, String> },
    /// Live family copy occupancy from `FamilyGroupsClient.NotifyRunningApps`.
    FamilyRunningApps { steam_id: SteamId, family_id: u64, apps: Vec<model::FamilyRunningApp> },
    /// Steam's response to a preferred-copy change from the Library.
    PreferredCopyChanged { request_id: u64, steam_id: SteamId, family_id: u64, app_id: AppId, lender: SteamId, result: Result<(), String> },
    /// Outcome of a Steam Family management action.
    FamilyAction(Result<model::FamilyActionDone, String>),
    /// Community Market fee rules for your wallet currency.
    FeeRules(model::fees::Rules),
    ListingCancelled { listing_id: u64, result: Result<(), String> },
    BuyOrderCancelled { order_id: u64, result: Result<(), String> },
    /// The exact transport has admitted a new directory read for this owner.
    InventoryAppsReadStarted { steam_id: SteamId },
    /// Games with inventories for an account, or why it's unknown ("private").
    InventoryApps { steam_id: SteamId, result: Result<Vec<model::InventoryApp>, String> },
    /// Games on a profile, or why they can't be shown ("private").
    PlayerGames { steam_id: SteamId, result: Result<Vec<model::PlayerGame>, String> },
    /// Your achievement progress: (game, unlocked, total).
    AchievementProgress(Vec<(AppId, u32, u32)>),
    Achievements { app_id: AppId, language: String, result: Result<Vec<model::Achievement>, String> },
    AchievementUnlocks { app_id: AppId, since: u64, achievements: Vec<(u32, model::Achievement)> },
    GameAchievementsUnlocked { app_id: AppId, achievements: Vec<model::Achievement> },
    /// Result of [`Command::ActivateKey`]: `Ok(items)` or `Err(reason)`.
    KeyActivated(Result<Vec<String>, String>),
    Download(model::DownloadStatus),
    /// Download regions, fastest first, with the probe's original login/request scope.
    Regions(RegionProbeReceipt),
    DownloadQueue(Vec<AppId>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    HeldDownloads { owner: SteamId, state: download::held::Queue },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    HeldReconnectResult { issue: HeldReconnectAttempt, result: HeldReconnectOutcome },
    DownloadFinished {
        app_id: AppId,
        result: Result<String, DownloadFinishError>,
        /// Only a successful real worker terminal carries a presentation receipt.
        notice: Option<DownloadCompletionNotice>,
    },
    WorkshopUnsubscribed { file_id: u64, result: Result<(), String> },
    WorkshopMutationResult { ticket: WorkshopMutationTicket, result: Result<(), String> },
    WorkshopResults { request_id: u64, total: u64, items: Vec<model::WorkshopEntry> },
    /// A failed catalog request, correlated by the submitted request ID.
    /// Deliver to its requesting view; not a store-wide error or an empty page.
    WorkshopQueryFailed { request_id: u64, error: String },
    WorkshopSubscribed { file_id: u64, result: Result<(), String> },
    /// A verification ended (its row leaves the Downloads page).
    VerifyFinished {
        app_id: AppId, result: Result<local::manage::VerifyReport, String>,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        qa_request: Option<VerifyQaRequest>,
    },
    /// Scoped integrity work is independent of legacy DownloadStatus.
    IntegrityVerify(IntegrityVerifyEvent),
    MoveProgress { app_id: AppId, done_bytes: u64, total_bytes: u64 },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    MoveAccepted(odin_storage::MoveSnapshot),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    MoveProgressScoped(odin_storage::MoveSnapshot),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    MoveTerminal { snapshot: odin_storage::MoveSnapshot, result: Result<local::manage::MoveReport, String> },
    MoveFinished { app_id: AppId, result: Result<local::manage::MoveReport, String> },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    ArchiveReadback(std::sync::Arc<ArchiveTicket>, ArchiveUpdate),
    BackupProgress { app_id: AppId, done_bytes: u64, total_bytes: u64 },
    BackupFinished { app_id: AppId, result: Result<local::manage::BackupReport, String> },
    RestoreProgress { app_id: AppId, name: String, done_bytes: u64, total_bytes: u64 },
    RestoreFinished { result: Result<local::manage::RestoreReport, String> },
    /// Answer to [`Command::RequestFreeLicense`].
    FreeLicense { app_id: AppId, result: Result<(), String> },
    /// Workshop items were downloaded (or failed) for a game.
    WorkshopSync { app_id: AppId, result: Result<crate::workshop::Report, String> },
    WorkshopSyncStarted { ticket: workshop::SyncTicket },
    WorkshopSyncScoped { ticket: workshop::SyncTicket, result: workshop::SyncResult },
    /// Controller bindings / action sets inspected for a game.
    InputConfigInspected { key: LayoutRequest, report: InputConfigReport },
    ControllerLayouts { key: LayoutRequest, result: Result<CommunityPage, String> },
    ControllerLayoutDownloaded { key: LayoutRequest, result: Result<BindingChoice, String> },
    ControllerLayoutRoute { app_id: AppId, enabled: bool },
    ControllerLayoutApplied { app_id: AppId, source: String },
    WorkshopTags { app_id: AppId, request_id: u64, result: Result<Vec<model::WorkshopTagCategory>, String> },
    /// (app id, date added)
    Wishlist(Vec<(AppId, u64)>),
    WishlistStatus(WishlistStatus),
    /// A wishlist add/remove is in flight.
    WishlistChanging { app_id: AppId, add: bool },
    Cart(Vec<model::CartLine>),
    CartStatus(CartStatus),
    InventoryAccess { owner: SteamId, key: Arc<()> },
    /// A store action failed (cart, wishlist).
    StoreError(String),
    /// A message the client doesn't handle yet; useful for extension authors.
    Unhandled { emsg: u32, name: String },
    /// Actual state, audio preferences, devices and call termination from the voice actor.
    Voice(model::voice::VoiceEvent),
    /// The actor's actual active-call grant scope, published after its State event.
    VoiceScope(Option<model::voice::VoiceCallScope>),
    /// Emitted by the bound actor; the UI must never synthesize the epoch.
    VoiceSessionScope(Option<model::voice::VoiceSessionScope>),
    /// A rejected voice command is not a call-ended event or generic launch failure.
    VoiceRejected(String),
    LoggedOut { reason: String },
    Error(String),
    /// Answer to a [`Command::Hub`] request.
    Hub(hub::Response),
    DetailFriendsGameplay { owner: SteamId, app_id: AppId, result: Result<model::detail_social::FriendsGameplayInfo,String> },
    DetailUserNews { read: DetailNewsRead, result: Result<Vec<model::detail_social::AppUserNewsEvent>,String> },
}

/// How the client is connected to Steam right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Link {
    #[default]
    Online,
    /// Offline mode: everything from the local cache, no connection attempts.
    Offline,
    /// The connection dropped; trying again (`attempt` from 1, next try in
    /// `retry_in` seconds, 0 = trying now).
    Reconnecting { attempt: u32, retry_in: u32 },
}

pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// Direction chosen on the native queue. This is a deliberate manual action,
/// never an automatic sleep/wake grant or an AppID-only toggle.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualDownloadDirection { Pause, Resume }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
pub struct ManualDownloadIntent {
    owner: SteamId,
    login_epoch: u64,
    app: AppId,
    job: u64,
    phase: model::DownloadPhase,
    direction: ManualDownloadDirection,
    consumed: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ManualDownloadIntent {
    /// Use the original raw sample admitted by the native frame; display-only
    /// labels such as Waiting and Paused intentionally do not encode depot phase.
    pub fn permits(sample: &model::DownloadStatus, direction: ManualDownloadDirection) -> bool {
        // Ordinary depot checking has pause checkpoints; independent
        // integrity verification and publishing/terminal phases do not.
        sample.error.is_none() && matches!(sample.phase,
            model::DownloadPhase::Preparing | model::DownloadPhase::Checking | model::DownloadPhase::Downloading)
            && sample.paused == (direction == ManualDownloadDirection::Resume)
    }

    pub fn capture(owner: SteamId, login_epoch: u64, worker: (AppId, u64),
        sample: &model::DownloadStatus, direction: ManualDownloadDirection) -> Option<Self> {
        let (app, job) = worker;
        if owner == 0 || login_epoch == 0 || app == 0 || job == 0
            || sample.app_id != app || !Self::permits(sample, direction) { return None; }
        Some(Self { owner, login_epoch, app, job, phase: sample.phase, direction,
            consumed: Arc::new(std::sync::atomic::AtomicBool::new(false)) })
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
pub struct ManualDownloadRequest {
    intent: ManualDownloadIntent,
    origin: Arc<std::sync::Mutex<TransferOrigin>>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ManualDownloadRequest {
    /// Actor-only gate. Validate before storage preflight, which runs outside
    /// the phase lock, then recheck phase, bit and origin at the actual mutation.
    fn consume<T>(&self, owner: SteamId, login_epoch: u64, worker: Option<(AppId, u64)>,
        active: AppId, active_request: AppId, progress: &depot::Progress,
        prepare: impl FnOnce() -> T,
        apply: impl FnOnce(T, &std::sync::atomic::AtomicBool)) -> bool {
        use std::sync::atomic::Ordering::{Acquire, AcqRel};
        let i = &self.intent;
        if i.consumed.swap(true, AcqRel) || (i.owner, i.login_epoch) != (owner, login_epoch)
            || worker != Some((i.app, i.job)) || active != i.app || active_request != i.app {
            return false;
        }
        let resume = i.direction == ManualDownloadDirection::Resume;
        let current = |p: depot::Phase, origin: &TransferOrigin| {
            origin.worker == Some((owner, active, i.job)) && !origin.cancelled
                && !progress.cancel.load(Acquire) && !progress.ended.load(Acquire)
                && progress.paused.load(Acquire) == resume
                && matches!((i.phase, p),
                    (model::DownloadPhase::Preparing, depot::Phase::Preparing)
                    | (model::DownloadPhase::Checking, depot::Phase::Checking)
                    | (model::DownloadPhase::Downloading, depot::Phase::Downloading))
        };
        {
            let Ok(origin) = self.origin.lock() else { return false; };
            let Ok(phase) = progress.phase.lock() else { return false; };
            if !current(*phase, &origin) { return false; }
        }
        let prepared = prepare();
        let Ok(mut origin) = self.origin.lock() else { return false; };
        let Ok(phase) = progress.phase.lock() else { return false; };
        if !current(*phase, &origin) { return false; }
        // Only the accepted manual intent can supersede this worker's sleep
        // lease. A stale click never touches a replacement's origin or flags.
        origin.revoke();
        origin.origin = (!resume).then_some(download::PauseOrigin::Manual);
        apply(prepared, &progress.paused);
        true
    }
}

// A typed front-door command keeps the old public PauseDownload syntax intact.
// The transfer ticket and its origin never survive a session or job replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SleepTransfer { owner: SteamId, app: AppId, job: u64, resume: bool }

impl SleepTransfer {
    fn command(self) -> Command {
        if self.resume { Command::ResumeDownload { app_id: self.app } }
        else { Command::PauseDownload { app_id: self.app } }
    }

    fn matches(self, owner: SteamId, worker: Option<(AppId, u64)>) -> bool {
        owner != 0 && self.app != 0 && self.job != 0
            && self.owner == owner && worker == Some((self.app, self.job))
    }
}

// A queued sleep/wake is revocable even before the command consumer catches up.
// Serialize the final pause-bit transition with superseding input from all Client clones.
#[derive(Clone)]
struct SleepGrant { request: SleepTransfer, cycle: u64, live: Arc<std::sync::Mutex<bool>> }

impl SleepGrant {
    fn while_live(&self, apply: impl FnOnce() -> bool) -> bool {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        *live && apply()
    }
}

impl Command {
    pub fn sleep_download(owner: SteamId, worker: (AppId, u64), resume: bool) -> SleepTransfer {
        SleepTransfer { owner, app: worker.0, job: worker.1, resume }
    }
}

#[derive(Default)]
struct TransferOrigin {
    worker: Option<(SteamId, AppId, u64)>,
    origin: Option<download::PauseOrigin>,
    lease: Option<Arc<std::sync::Mutex<bool>>>,
    cancelled: bool,
    cycle: u64,
}

impl TransferOrigin {
    fn observe(&mut self, owner: SteamId, worker: Option<(AppId, u64)>) {
        let next = worker.filter(|(app, job)| owner != 0 && *app != 0 && *job != 0)
            .map(|(app, job)| (owner, app, job));
        if next != self.worker {
            self.revoke();
            self.worker = next;
            self.cancelled = false;
        }
    }

    fn revoke(&mut self) {
        if let Some(lease) = self.lease.take() { *lease.lock().unwrap_or_else(|e| e.into_inner()) = false; }
        self.origin = None;
    }

    fn manual(&mut self, cmd: &Command) {
        let (app, paused, cancel) = match cmd {
            Command::PauseDownload { app_id } => (*app_id, true, false),
            Command::ResumeDownload { app_id } => (*app_id, false, false),
            Command::CancelDownload { app_id } => (*app_id, false, true),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::CancelReviewedDownload { owner, app_id, expected, .. } => {
                let download::held::CancelTarget::Active { job, .. } = expected else { return };
                if self.worker != Some((*owner, *app_id, *job)) { return; }
                (*app_id, false, true)
            }
            _ => return,
        };
        if self.worker.is_some_and(|(_, active, _)| active == app) {
            self.revoke();
            self.cancelled |= cancel;
            self.origin = paused.then_some(download::PauseOrigin::Manual);
        }
    }

    fn control(&mut self, request: SleepTransfer) -> Option<SleepGrant> {
        use download::PauseOrigin::Sleep;
        if self.cancelled || self.worker != Some((request.owner, request.app, request.job)) { return None; }
        self.origin = match (request.resume, self.origin) {
            (false, None) => { self.cycle = self.cycle.checked_add(1)?; Some(Sleep) },
            (true, Some(Sleep)) => None,
            _ => return None,
        };
        let live = self.lease.get_or_insert_with(|| Arc::new(std::sync::Mutex::new(true))).clone();
        Some(SleepGrant { request, cycle: self.cycle, live })
    }
}

#[cfg(test)]
mod w38_manual_download_tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::Ordering::{Acquire, Release};
    use ManualDownloadDirection::{Pause, Resume};

    fn fixture(job: u64, direction: ManualDownloadDirection) -> (ManualDownloadRequest, depot::Progress) {
        let mut origin = TransferOrigin::default();
        origin.observe(7, Some((19, job)));
        let paused = direction == Resume;
        let sample = model::DownloadStatus { app_id: 19, phase: model::DownloadPhase::Downloading,
            paused, ..Default::default() };
        let request = ManualDownloadRequest {
            intent: ManualDownloadIntent::capture(7, 3, (19, job), &sample, direction).unwrap(),
            origin: Arc::new(std::sync::Mutex::new(origin)),
        };
        let progress = depot::Progress::default();
        progress.set_phase(depot::Phase::Downloading);
        progress.paused.store(paused, Release);
        (request, progress)
    }

    fn checking_fixture(job: u64, direction: ManualDownloadDirection) -> (ManualDownloadRequest, depot::Progress) {
        let progress = depot::Progress::default();
        progress.set_phase(depot::Phase::Checking);
        progress.paused.store(direction == Resume, Release);
        let sample = download::status(19, &progress, 0);
        assert_eq!(sample.phase, model::DownloadPhase::Checking);
        let mut origin = TransferOrigin::default();
        origin.observe(7, Some((19, job)));
        let request = ManualDownloadRequest {
            intent: ManualDownloadIntent::capture(7, 3, (19, job), &sample, direction).unwrap(),
            origin: Arc::new(std::sync::Mutex::new(origin)),
        };
        (request, progress)
    }

    #[test]
    fn w52_manual_download_ordinary_checking_allows_only_direction_and_same_phase_once() {
        for direction in [Pause, Resume] {
            let (r, p) = checking_fixture(41, direction);
            let resume = direction == Resume;
            let sample = download::status(19, &p, 0);
            let other = if resume { Pause } else { Resume };
            assert!(ManualDownloadIntent::permits(&sample, direction));
            assert!(!ManualDownloadIntent::permits(&sample, other));
            assert!(ManualDownloadIntent::capture(7, 3, (19, 41), &sample, other).is_none());
            for (owner, epoch, worker) in [(0, 3, (19, 41)), (7, 0, (19, 41)),
                (7, 3, (0, 41)), (7, 3, (19, 0)), (7, 3, (20, 41))] {
                assert!(ManualDownloadIntent::capture(owner, epoch, worker, &sample, direction).is_none());
            }
            let mut error = sample.clone();
            error.error = Some("synthetic failure".into());
            assert!(!ManualDownloadIntent::permits(&error, direction));
            let mut verify = sample.clone();
            verify.phase = model::DownloadPhase::Verifying;
            assert!(ManualDownloadIntent::capture(7, 3, (19, 41), &verify, direction).is_none());

            let grant = r.origin.lock().unwrap()
                .control(Command::sleep_download(7, (19, 41), false)).unwrap();
            let prepares = Cell::new(0);
            let writes = Cell::new(0);
            let clone = r.clone();
            assert!(r.consume(7, 3, Some((19, 41)), 19, 19, &p, || {
                prepares.set(prepares.get() + 1);
                assert_eq!(p.paused.load(Acquire), resume);
                41
            }, |job, bit| {
                assert_eq!(job, 41);
                bit.store(!resume, Release);
                writes.set(writes.get() + 1);
            }));
            assert_eq!(p.phase(), depot::Phase::Checking);
            assert_eq!(p.paused.load(Acquire), !resume);
            assert_eq!(r.origin.lock().unwrap().origin, (!resume).then_some(download::PauseOrigin::Manual));
            assert!(!grant.while_live(|| true));
            p.paused.store(resume, Release); // later independent action does not revive old intent
            assert!(!clone.consume(7, 3, Some((19, 41)), 19, 19, &p,
                || panic!("consumed Checking intent must not preflight again"),
                |_: (), _| panic!("no old write")));
            assert_eq!((prepares.get(), writes.get()), (1, 1));
        }
    }

    #[test]
    fn w52_manual_download_checking_rejects_wrong_phase_identity_and_retirement_before_preflight() {
        for direction in [Pause, Resume] {
            for case in 0..15 {
                let (r, p) = checking_fixture(41, direction);
                let resume = direction == Resume;
                let (mut owner, mut epoch, mut worker, mut active, mut req) = (7, 3, Some((19, 41)), 19, 19);
                match case {
                    0 => owner = 8, 1 => epoch = 4, 2 => worker = None,
                    3 => worker = Some((19, 42)), 4 => worker = Some((20, 41)),
                    5 => active = 20, 6 => req = 20,
                    7 => p.set_phase(depot::Phase::Preparing),
                    8 => p.set_phase(depot::Phase::Downloading),
                    9 => p.set_phase(depot::Phase::Finishing),
                    10 => p.set_phase(depot::Phase::Done),
                    11 => p.paused.store(!resume, Release),
                    12 => p.cancel.store(true, Release), 13 => p.ended.store(true, Release),
                    _ => r.origin.lock().unwrap().observe(7, Some((19, 42))),
                }
                let before = p.paused.load(Acquire);
                let origin = r.origin.lock().unwrap().origin;
                assert!(!r.consume(owner, epoch, worker, active, req, &p,
                    || panic!("case {case}: no preflight"),
                    |_: (), _| panic!("case {case}: no write")));
                assert_eq!(p.paused.load(Acquire), before);
                assert_eq!(r.origin.lock().unwrap().origin, origin);
            }
        }
    }

    #[test]
    fn w52_manual_download_checking_rechecks_phase_and_worker_after_preflight() {
        for direction in [Pause, Resume] {
            for case in 0..7 {
                let (r, p) = checking_fixture(41, direction);
                let resume = direction == Resume;
                let origin = r.origin.clone();
                let grant = origin.lock().unwrap()
                    .control(Command::sleep_download(7, (19, 41), false)).unwrap();
                let prepared = Cell::new(false);
                assert!(!r.consume(7, 3, Some((19, 41)), 19, 19, &p, || {
                    prepared.set(true);
                    match case {
                        0 => p.set_phase(depot::Phase::Downloading),
                        1 => p.set_phase(depot::Phase::Finishing),
                        2 => p.paused.store(!resume, Release),
                        3 => p.cancel.store(true, Release),
                        4 => p.ended.store(true, Release),
                        5 => origin.lock().unwrap().cancelled = true,
                        _ => origin.lock().unwrap().observe(7, Some((19, 42))),
                    }
                }, |(), _| panic!("post-preflight race may not apply")));
                assert!(prepared.get());
                // Replacement retires its old lease by itself. Otherwise
                // rejecting a manual envelope must not revoke the prior lease.
                assert_eq!(grant.while_live(|| true), case != 6);
                assert_eq!(p.paused.load(Acquire), if case == 2 { !resume } else { resume });
                if case < 3 {
                    // Even when the same worker returns to the originally
                    // observed phase/bit, the rejected gesture is spent.
                    p.set_phase(depot::Phase::Checking);
                    p.paused.store(resume, Release);
                    assert!(!r.clone().consume(7, 3, Some((19, 41)), 19, 19, &p,
                        || panic!("no replay after a preflight race"), |_: (), _| panic!("no write")));
                }
            }
        }
    }

    #[test]
    fn w52_manual_download_checking_failed_preflight_result_is_not_an_unpause_grant() {
        let (r, p) = checking_fixture(41, Resume);
        // In-memory callback models the existing actor's storage-result
        // handling: even an admitted envelope may not unpause on Err.
        assert!(r.consume(7, 3, Some((19, 41)), 19, 19, &p,
            || Err::<(), _>("synthetic unavailable storage"),
            |result, bit| {
                assert_eq!(result, Err("synthetic unavailable storage"));
                assert!(bit.load(Acquire));
                if result.is_ok() { bit.store(false, Release); }
            }));
        assert!(p.paused.load(Acquire));
        assert!(!r.consume(7, 3, Some((19, 41)), 19, 19, &p,
            || panic!("a retry requires a new explicit intent"), |_: (), _| panic!("no write")));
    }

    #[test]
    fn old_41_is_inert_on_same_app_42_including_live_sleep_ownership() {
        for direction in [Pause, Resume] {
            let (r, p) = fixture(41, direction);
            let grant = {
                let mut origin = r.origin.lock().unwrap();
                origin.observe(7, Some((19, 42)));
                origin.control(Command::sleep_download(7, (19, 42), false)).unwrap()
            };
            let paused = p.paused.load(Acquire);
            let entered = r.consume(7, 3, Some((19, 42)), 19, 19, &p,
                || panic!("stale action must not probe storage"),
                |_: (), _| panic!("replacement must not change"));
            assert!(!entered);
            assert_eq!(p.paused.load(Acquire), paused);
            assert!(grant.while_live(|| true));
            assert_eq!(r.origin.lock().unwrap().origin, Some(download::PauseOrigin::Sleep));
        }
    }

    #[test]
    fn fresh_41_applies_once_even_after_pause_bit_returns_to_original_value() {
        for direction in [Pause, Resume] {
            let (r, p) = fixture(41, direction);
            let clone = r.clone();
            let writes = Cell::new(0);
            let resume = direction == Resume;
            let applied = r.consume(7, 3, Some((19, 41)), 19, 19, &p, || (), |(), bit| {
                bit.store(!resume, Release);
                writes.set(writes.get() + 1);
            });
            assert!(applied);
            assert_eq!(p.paused.load(Acquire), !resume);
            assert_eq!(r.origin.lock().unwrap().origin, (!resume).then_some(download::PauseOrigin::Manual));
            p.paused.store(resume, Release); // an independent later action: no replay
            assert!(!clone.consume(7, 3, Some((19, 41)), 19, 19, &p, || (), |(), _| writes.set(99)));
            assert_eq!(writes.get(), 1);
        }
    }

    #[test]
    fn wrong_identity_phase_direction_and_worker_flags_reject_before_preflight() {
        for case in 0..13 {
            let (r, p) = fixture(41, Pause);
            let (mut owner, mut epoch, mut job, mut active, mut req) = (7, 3, Some((19, 41)), 19, 19);
            match case {
                0 => owner = 8, 1 => epoch = 4, 2 => job = None, 3 => job = Some((20, 41)),
                4 => active = 20, 5 => req = 20, 6 => p.set_phase(depot::Phase::Preparing),
                7 => p.set_phase(depot::Phase::Checking), 8 => p.set_phase(depot::Phase::Finishing),
                9 => p.set_phase(depot::Phase::Done), 10 => p.paused.store(true, Release),
                11 => p.cancel.store(true, Release), _ => p.ended.store(true, Release),
            }
            assert!(!r.consume(owner, epoch, job, active, req, &p,
                || panic!("case {case}: no storage inspection"), |_: (), _| panic!("no effects")));
        }
        for phase in [model::DownloadPhase::Verifying,
            model::DownloadPhase::Queued, model::DownloadPhase::Finishing,
            model::DownloadPhase::Done, model::DownloadPhase::Failed] {
            let d = model::DownloadStatus { app_id: 19, phase, ..Default::default() };
            assert!(ManualDownloadIntent::capture(7, 3, (19, 41), &d, Pause).is_none());
        }
    }

    #[test]
    fn phase_or_pause_or_origin_changed_during_storage_check_cannot_commit() {
        for case in 0..3 {
            let (r, p) = fixture(41, Resume);
            let origin = r.origin.clone();
            assert!(!r.consume(7, 3, Some((19, 41)), 19, 19, &p, || match case {
                0 => p.set_phase(depot::Phase::Finishing),
                1 => p.paused.store(false, Release),
                _ => origin.lock().unwrap().observe(7, Some((19, 42))),
            }, |(), _| panic!("no commit after a preflight race")));
        }
    }
}

#[cfg(test)]
mod sleep_transfer_origin_tests {
    use super::*;

    fn engine() -> (Client, mpsc::UnboundedReceiver<session::Queued>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Client { tx: ClientTx::Engine(tx, session::CloudInbox::default()),
            transfer_origin: Default::default(), legacy_link_origin: Default::default(),
            generations: Default::default(), voice_rooms: Default::default(), current_controller: Default::default(), invite_lane: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            move_admissions: Default::default() }, rx)
    }

    fn grant(rx: &mut mpsc::UnboundedReceiver<session::Queued>) -> SleepGrant {
        rx.try_recv().unwrap().transfer_parts().1.unwrap().clone()
    }

    #[test]
    fn queued_worker_wake_is_exact_one_shot_and_revocable() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for supersede in 0..5 {
            let (client, mut rx) = engine();
            let worker = Some((12, 91));
            let (mut throttle, paused) = (download::WorkerThrottle::default(), AtomicBool::new(false));
            client.observe_transfer_worker(7, worker);
            assert!(client.send_sleep_download(Command::sleep_download(7, worker.unwrap(), false)));
            let sleep = grant(&mut rx);
            assert!(!throttle.accept_sleep(&sleep, 7, Some((12, 92)), false, &paused));
            assert!(throttle.accept_sleep(&sleep, 7, worker, false, &paused));
            assert!(client.send_sleep_download(Command::sleep_download(7, worker.unwrap(), true)));
            let wake = grant(&mut rx);
            assert!(throttle.accept_sleep(&wake, 7, worker, false, &paused));
            assert!(!throttle.release_sleep(7, worker, false, &paused));
            match supersede {
                0 => {},
                1 => client.clone().send(Command::PauseDownload { app_id: 12 }),
                2 => client.observe_transfer_worker(8, worker),
                3 => client.observe_transfer_worker(7, Some((12, 92))),
                _ => client.send(Command::CancelDownload { app_id: 12 }),
            }
            assert_eq!(throttle.release_sleep(7, worker, true, &paused), supersede == 0);
            assert_eq!(paused.load(Ordering::Acquire), supersede != 0);
            assert!(!throttle.release_sleep(7, worker, true, &paused));
            assert!(!throttle.accept_sleep(&wake, 7, worker, false, &paused));
        }
    }

    #[test]
    fn custom_command_channels_do_not_downgrade_sleep_to_manual() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        client.observe_transfer_worker(7, Some((12, 91)));
        assert!(!client.send_sleep_download(Command::sleep_download(7, (12, 91), false)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn manual_commands_from_any_clone_supersede_a_sleep_ticket() {
        let (client, mut rx) = engine();
        let other = client.clone();
        client.observe_transfer_worker(7, Some((12, 91)));
        let sleep = Command::sleep_download(7, (12, 91), false);
        let wake = Command::sleep_download(7, (12, 91), true);
        other.send(Command::PauseDownload { app_id: 12 });
        assert!(matches!(rx.try_recv().unwrap().transfer_parts().0, Command::PauseDownload { app_id: 12 }));
        assert!(!client.send_sleep_download(sleep) && !client.send_sleep_download(wake));
        other.send(Command::ResumeDownload { app_id: 12 });
        assert!(matches!(rx.try_recv().unwrap().transfer_parts().0, Command::ResumeDownload { app_id: 12 }));
        assert!(client.send_sleep_download(sleep));
        assert!(!client.send_sleep_download(sleep));
        assert!(matches!(rx.try_recv().unwrap().transfer_parts().0, Command::PauseDownload { app_id: 12 }));
        other.send(Command::PauseDownload { app_id: 12 });
        assert!(matches!(rx.try_recv().unwrap().transfer_parts().0, Command::PauseDownload { app_id: 12 }));
        assert!(!client.send_sleep_download(wake));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn disconnected_queue_never_creates_sleep_ownership() {
        let (client, rx) = engine();
        client.observe_transfer_worker(4, Some((19, 50)));
        drop(rx);
        assert!(!client.send_sleep_download(Command::sleep_download(4, (19, 50), false)));
        assert!(!client.send_sleep_download(Command::sleep_download(4, (19, 50), true)));
    }

    #[test]
    fn sleep_recovers_only_once_and_never_crosses_account_or_job() {
        let (client, mut rx) = engine();
        for (owner, job) in [(4, 50), (4, 51), (5, 51)] {
            client.observe_transfer_worker(owner, Some((19, job)));
            let sleep = Command::sleep_download(owner, (19, job), false);
            let wake = Command::sleep_download(owner, (19, job), true);
            assert!(!client.send_sleep_download(wake));
            assert!(client.send_sleep_download(sleep));
            assert!(matches!(rx.try_recv().unwrap().transfer_parts().0, Command::PauseDownload { app_id: 19 }));
            assert!(!client.send_sleep_download(Command::sleep_download(owner + 1, (19, job), true)));
            assert!(!client.send_sleep_download(Command::sleep_download(owner, (19, job + 1), true)));
            assert!(client.send_sleep_download(wake));
            assert!(matches!(rx.try_recv().unwrap().transfer_parts().0, Command::ResumeDownload { app_id: 19 }));
            assert!(!client.send_sleep_download(wake));
            assert!(client.send_sleep_download(sleep));
            let _ = rx.try_recv().unwrap();
        }
        client.observe_transfer_worker(0, None);
        assert!(!client.send_sleep_download(Command::sleep_download(5, (19, 51), true)));
        assert!(rx.try_recv().is_err());
    }
}

/// Handle used to send commands to the running engine. Cheap to clone.
/// Shared readout of the exact authenticated voice actor and its membership
/// registry. Session is the sole writer; UI cannot synthesize a lease.
#[derive(Clone, Default)]
pub(crate) struct VoiceRooms(Arc<std::sync::Mutex<Option<(model::voice::VoiceSessionScope, chat_groups::ActiveGroups)>>>);
impl VoiceRooms {
    pub(crate) fn bind(&self, session: model::voice::VoiceSessionScope, groups: chat_groups::ActiveGroups) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some((session, groups));
    }
    pub(crate) fn retire(&self) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
    pub(crate) fn ticket(&self, expected: model::voice::VoiceSessionScope, group: u64, room: u64)
        -> Option<model::voice::VoiceRoomTicket> {
        if expected.account == 0 || expected.epoch == 0 || group == 0 || room == 0 { return None; }
        let lock = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let (actual, groups) = lock.as_ref()?;
        if *actual != expected { return None; }
        let lease = groups.voice_room_lease(group, room).filter(|lease| *lease != 0)?;
        Some(model::voice::VoiceRoomTicket { session: expected, group, room, lease })
    }
    fn room_member_count(&self, ticket: model::voice::VoiceRoomTicket, observed: &model::ChatRoomChannel)
        -> Option<usize>
    {
        let lock = self.0.lock().ok()?;
        let (actual, groups) = lock.as_ref()?;
        if !ticket.identifies(*actual) { return None; }
        groups.voice_room_member_count(ticket, observed)
    }

    fn group_member_count(&self, expected: model::voice::VoiceSessionScope, observed: &model::ChatGroup)
        -> Option<usize>
    {
        if expected.account == 0 || expected.epoch == 0 || observed.id == 0 { return None; }
        let lock = self.0.lock().ok()?;
        let (actual, groups) = lock.as_ref()?;
        if *actual != expected { return None; }
        groups.voice_group_member_count(observed.id, &observed.rooms)
    }

    pub(crate) fn matches(&self, ticket: model::voice::VoiceRoomTicket) -> bool {
        self.ticket(ticket.session, ticket.group, ticket.room) == Some(ticket)
    }
}

// Only the actual Home page may keep this short-lived read lease warm. One
// page attempt at a time; the worker holds a weak reference and cannot renew it.
struct HomeFriendThreadLease {
    refreshed: std::sync::Mutex<std::time::Instant>,
    active: std::sync::atomic::AtomicU64,
    action_revision: std::sync::atomic::AtomicU64,
    // Absent only on the existing Home source. A Detail read has a weak
    // capability to the exact successful UserNews snapshot.
    detail_snapshot: Option<std::sync::Weak<std::sync::atomic::AtomicBool>>,
}

impl HomeFriendThreadLease {
    fn action_current(&self, attempt: u64, revision: u64) -> bool {
        use std::sync::atomic::Ordering;
        attempt != 0 && revision != 0 && self.source_current()
            && self.active.load(Ordering::Acquire) == attempt
            && self.action_revision.load(Ordering::Acquire) == revision
            && self.refreshed.lock().is_ok_and(|at| at.elapsed() < std::time::Duration::from_secs(2))
    }
    fn source_current(&self) -> bool {
        self.detail_snapshot.as_ref().is_none_or(|weak| weak.upgrade()
            .is_some_and(|v| v.load(std::sync::atomic::Ordering::Acquire)))
    }
}

fn fresh_home_thread_number(counter: &std::sync::atomic::AtomicU64) -> Option<u64> {
    use std::sync::atomic::Ordering::Relaxed;
    counter.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).ok()
}

// Both source domains share one unique visit namespace, so an older-page
// cursor from Home can never collide with a Detail visit of the same post.
static FRIEND_THREAD_VISITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static FRIEND_THREAD_ATTEMPTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct HomeFriendThreadVisit {
    target: feed::FriendStatusThread,
    family_id: u64,
    lease: Arc<HomeFriendThreadLease>,
}

impl HomeFriendThreadVisit {
    // Missing/unknown/child is not an authorization. The existing account
    // model does not preserve explicit "not a family member" separately
    // from omitted fields, so absence is not a positive grant either.
    pub(crate) fn adult_family(viewer: SteamId, status: &model::FamilyStatus) -> Option<u64> {
        (status.role == model::FamilyRole::Adult && family::status_matches_viewer(viewer, status))
            .then(|| status.family.as_ref().map(|group| group.id)).flatten()
    }

    pub fn verified_home_family(state: &State) -> Option<u64> {
        if !state.online() || state.phase != state::Phase::LoggedIn || state.account == "demo" {
            return None;
        }
        Self::adult_family(state.steam_id, state.family.as_ref()?.as_ref().ok()?)
    }

    pub fn open(state: &State, post: &feed::Post, language: &str) -> Option<Self> {
        let family_id = Self::verified_home_family(state)?;
        let visit = fresh_home_thread_number(&FRIEND_THREAD_VISITS)?;
        // launch_epoch rotates on login and on every actual CM reconnect.
        let target = feed::FriendStatusThread::from_current_home_activity(feed::FriendThreadView {
            viewer: state.steam_id, login_generation: state.launch_epoch, link_generation: state.launch_epoch,
            access_generation: visit, reader_visit: visit, language: language.into(),
        }, state, post)?;
        Some(Self {
            target, family_id,
            lease: Arc::new(HomeFriendThreadLease {
                refreshed: std::sync::Mutex::new(std::time::Instant::now()),
                active: std::sync::atomic::AtomicU64::new(0),
                action_revision: std::sync::atomic::AtomicU64::new(1),
                detail_snapshot: None,
            }),
        })
    }

    pub fn is_current(&self, state: &State, post: &feed::Post, language: &str) -> bool {
        Self::verified_home_family(state) == Some(self.family_id)
            && self.target.still_current_home_activity(state, post, language)
    }

    pub fn keep_visible(&self, state: &State, post: &feed::Post, language: &str) -> bool {
        if !self.is_current(state, post, language) { self.cancel_actions(); return false; }
        self.renew_visible()
    }

    fn renew_visible(&self) -> bool {
        if !self.lease.source_current() { return false; }
        let Ok(mut refreshed) = self.lease.refreshed.lock() else { return false; };
        // An expired in-flight attempt cannot be renewed. After the attempt
        // has been dropped, an explicit Retry on this still-exact visit can
        // renew an idle lease and start from the first page.
        if refreshed.elapsed() >= std::time::Duration::from_secs(2) {
            if self.lease.active.load(std::sync::atomic::Ordering::Acquire) != 0 { return false; }
            // Even idle renewal after a visibility gap must not resurrect
            // a previous explicit action review.
            if self.lease.action_revision.fetch_update(std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire, |n| (n != 0).then(|| n.checked_add(1)).flatten()).is_err() {
                self.lease.action_revision.store(0,std::sync::atomic::Ordering::Release);
                return false;
            }
        }
        *refreshed = std::time::Instant::now();
        true
    }

    /// B/close/selection/permission loss retires unsubmitted reviews.
    /// An already-admitted remote operation may be indeterminate; cancel its
    /// pending handle as well. Never resubmit an unknown result automatically.
    pub fn cancel_actions(&self) {
        use std::sync::atomic::Ordering;
        if self.lease.action_revision.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |n| (n != 0).then(|| n.checked_add(1)).flatten()).is_err() {
            self.lease.action_revision.store(0,Ordering::Release);
        }
    }
    pub fn target(&self) -> &feed::FriendStatusThread { &self.target }
}

/// Separate native Detail admission. The internal actor queue and one-claim
/// machinery are shared with the Home read; no Home feed object is created.
pub struct DetailFriendThreadVisit {
    inner: HomeFriendThreadVisit,
    snapshot: DetailNewsRead,
}

impl DetailFriendThreadVisit {
    fn target_for(state: &State, post: &model::detail_social::AppUserNewsEvent,
        language: &str, visit: u64) -> Option<feed::FriendStatusThread>
    {
        feed::FriendStatusThread::from_current_detail_activity(feed::FriendThreadView {
            viewer: state.steam_id, login_generation: state.launch_epoch,
            link_generation: state.launch_epoch, access_generation: visit,
            reader_visit: visit, language: language.into(),
        }, state, post)
    }

    /// A verified status locator can remain readable as an Activity row even
    /// when comment access lacks the positive family grant. It is not a lease.
    pub fn has_current_source(state: &State, post: &model::detail_social::AppUserNewsEvent,
        language: &str) -> bool
    {
        Self::target_for(state, post, language, 1).is_some()
    }

    /// Opaque identity only for the current admitted display source. Opening
    /// still checks the exact current row, adult-family grant and source.
    pub fn source_revision(state: &State, post: &model::detail_social::AppUserNewsEvent,
        language: &str) -> Option<u64>
    {
        HomeFriendThreadVisit::verified_home_family(state)?;
        Self::target_for(state, post, language, 1)?;
        Some(state.detail_news_snapshot(post.app_id, language)?.serial)
    }

    pub fn open(state: &State, post: &model::detail_social::AppUserNewsEvent,
        language: &str) -> Option<Self>
    {
        let family_id = HomeFriendThreadVisit::verified_home_family(state)?;
        let snapshot = state.detail_news_snapshot(post.app_id, language)?;
        let target = Self::target_for(state, post, language, fresh_home_thread_number(&FRIEND_THREAD_VISITS)?)?;
        Some(Self {
            snapshot: snapshot.read.clone(),
            inner: HomeFriendThreadVisit {
                target, family_id,
                lease: Arc::new(HomeFriendThreadLease {
                    refreshed: std::sync::Mutex::new(std::time::Instant::now()),
                    active: std::sync::atomic::AtomicU64::new(0),
                    action_revision: std::sync::atomic::AtomicU64::new(1),
                    detail_snapshot: Some(Arc::downgrade(&snapshot.live)),
                }),
            },
        })
    }

    pub fn is_current(&self, state: &State, post: &model::detail_social::AppUserNewsEvent,
        language: &str) -> bool
    {
        self.inner.lease.source_current()
            && HomeFriendThreadVisit::verified_home_family(state) == Some(self.inner.family_id)
            && state.detail_news_snapshot(post.app_id, language).is_some_and(|s| s.read == self.snapshot)
            && self.inner.target.still_current_detail_activity(state, post, language)
    }

    pub fn keep_visible(&self, state: &State, post: &model::detail_social::AppUserNewsEvent,
        language: &str) -> bool
    {
        if !self.is_current(state, post, language) { self.cancel_actions(); return false; }
        self.inner.renew_visible()
    }

    pub fn cancel_actions(&self) { self.inner.cancel_actions(); }
    pub fn target(&self) -> &feed::FriendStatusThread { self.inner.target() }
}

/// Clones of the public command share this one move-only work item. Claim
/// the entire request (not just its reply) before accepting or rejecting it.
#[derive(Clone)]
pub struct HomeFriendThreadRequest(Arc<std::sync::Mutex<Option<ClaimedHomeFriendThreadRequest>>>);

pub(crate) struct ClaimedHomeFriendThreadRequest {
    pub(crate) target: feed::FriendStatusThread,
    pub(crate) cursor: Option<feed::FriendThreadCursor>,
    pub(crate) family_id: u64,
    pub(crate) attempt: u64,
    valid: std::sync::Weak<HomeFriendThreadLease>,
    reply: tokio::sync::oneshot::Sender<HomeFriendThreadReply>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

pub enum HomeFriendThreadReply {
    Receipt(feed::FriendThreadReceipt, HomeFriendThreadAccess),
    Unknown,
}

pub struct HomeFriendThreadAccess(pub(crate) std::sync::Weak<std::sync::atomic::AtomicBool>);
impl HomeFriendThreadAccess {
    pub fn is_current(&self) -> bool {
        self.0.upgrade().is_some_and(|v| v.load(std::sync::atomic::Ordering::Acquire))
    }
}

impl HomeFriendThreadRequest {
    fn new(request: ClaimedHomeFriendThreadRequest) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Some(request))))
    }

    /// A queue rejection also consumes the shared item. A clone of an
    /// already-running request must not send Unknown into that live attempt.
    pub(crate) fn claim_for_slot(self, occupied: bool) -> Option<ClaimedHomeFriendThreadRequest> {
        let request = self.0.lock().ok()?.take()?;
        if occupied {
            request.send(HomeFriendThreadReply::Unknown);
            None
        } else {
            Some(request)
        }
    }
}

impl ClaimedHomeFriendThreadRequest {
    pub(crate) fn is_detail_source(&self) -> Option<bool> {
        Some(self.valid.upgrade()?.detail_snapshot.is_some())
    }

    pub(crate) fn current(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let (valid, attempt) = (self.valid.clone(), self.attempt);
        move || valid.upgrade().is_some_and(|lease| {
            lease.source_current()
                && lease.active.load(std::sync::atomic::Ordering::Acquire) == attempt
                && lease.refreshed.lock().is_ok_and(|at| at.elapsed() < std::time::Duration::from_secs(2))
        })
    }

    pub(crate) fn send(self, reply: HomeFriendThreadReply) {
        if self.reply.send(reply).is_ok() { (self.wake)(); }
    }
}

pub struct HomeFriendThreadPending {
    attempt: u64,
    recv: tokio::sync::oneshot::Receiver<HomeFriendThreadReply>,
    valid: std::sync::Weak<HomeFriendThreadLease>,
}

impl HomeFriendThreadPending {
    pub fn attempt(&self) -> u64 { self.attempt }

    pub fn poll(&mut self) -> Option<HomeFriendThreadReply> {
        use tokio::sync::oneshot::error::TryRecvError;
        match self.recv.try_recv() {
            Ok(reply) => Some(reply),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => Some(HomeFriendThreadReply::Unknown),
        }
    }
}
impl Drop for HomeFriendThreadPending {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        if let Some(lease) = self.valid.upgrade() {
            let _ = lease.active.compare_exchange(self.attempt, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }
}

/// Opaque, move-only action review. A caller can display the original intent
/// and server-read rating, but cannot change its destination or mint a write.
pub struct FriendThreadActionOffer {
    reviewed: feed::PreparedAction,
    valid: std::sync::Weak<HomeFriendThreadLease>,
    revision: u64,
    access: HomeFriendThreadAccess,
    review_live: std::sync::Weak<std::sync::atomic::AtomicBool>,
}
impl FriendThreadActionOffer {
    pub fn intent(&self) -> &feed::FriendThreadIntent { self.reviewed.intent() }
    pub fn rating(&self) -> Option<feed::FriendThreadRating> { self.reviewed.rating() }
    /// A live actor review is necessary, not sufficient: the UI also checks
    /// its exact visibly selected source via visit.is_current before Confirm.
    pub fn is_live(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.access.is_current() && std::time::Instant::now() < self.reviewed.expires()
            && self.review_live.upgrade().is_some_and(|live| live.load(Ordering::Acquire))
            && self.valid.upgrade().is_some_and(|lease| lease.source_current()
                && lease.action_revision.load(Ordering::Acquire) == self.revision
                && lease.refreshed.lock().is_ok_and(|at| at.elapsed() < std::time::Duration::from_secs(2)))
    }
}

pub enum FriendThreadActionReply {
    Review(FriendThreadActionOffer),
    Confirmed(feed::FriendThreadActionEffect),
    Unavailable,
    Changed,
    Unknown,
}
struct ActionDelivery {
    reply: FriendThreadActionReply,
    access: Option<HomeFriendThreadAccess>,
}

/// Cloneable queue envelope, with a single move-only claimed action.
#[derive(Clone)]
pub struct FriendThreadActionRequest(Arc<std::sync::Mutex<Option<ClaimedFriendThreadAction>>>);
pub(crate) struct ClaimedFriendThreadAction {
    pub(crate) target: feed::FriendStatusThread,
    pub(crate) family_id: u64,
    pub(crate) phase: Option<feed::ActionPhase>,
    pub(crate) previous_access: Option<HomeFriendThreadAccess>,
    pub(crate) previous_review: Option<std::sync::Weak<std::sync::atomic::AtomicBool>>,
    attempt: u64,
    revision: u64,
    deadline: Option<std::time::Instant>,
    valid: std::sync::Weak<HomeFriendThreadLease>,
    reply: tokio::sync::oneshot::Sender<ActionDelivery>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
impl FriendThreadActionRequest {
    fn new(request: ClaimedFriendThreadAction) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Some(request))))
    }
    pub(crate) fn claim_for_slot(self, occupied: bool) -> Option<ClaimedFriendThreadAction> {
        let request = self.0.lock().ok()?.take()?;
        if occupied { request.finish(None, None); None } else { Some(request) }
    }
}
impl ClaimedFriendThreadAction {
    pub(crate) fn is_detail_source(&self) -> Option<bool> {
        Some(self.valid.upgrade()?.detail_snapshot.is_some())
    }
    pub(crate) fn current(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let (valid, attempt, revision, deadline) =
            (self.valid.clone(), self.attempt, self.revision, self.deadline);
        move || deadline.is_none_or(|time| std::time::Instant::now() < time)
            && valid.upgrade().is_some_and(|lease| lease.action_current(attempt, revision))
    }
    pub(crate) fn review_current(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        use std::sync::atomic::Ordering;
        let (valid, revision) = (self.valid.clone(), self.revision);
        move || valid.upgrade().is_some_and(|lease| lease.source_current()
            && lease.action_revision.load(Ordering::Acquire) == revision
            && lease.refreshed.lock().is_ok_and(|at| at.elapsed() < std::time::Duration::from_secs(2)))
    }
    pub(crate) fn finish(self, result: Option<(Result<feed::ActionResult, feed::FriendThreadActionError>, HomeFriendThreadAccess)>,
        review_live: Option<std::sync::Weak<std::sync::atomic::AtomicBool>>) {
        use feed::{ActionResult, FriendThreadActionError as Error};
        let (reply, access) = match result {
            Some((result, access)) if access.is_current() && (self.current())() => {
                let reply = match result {
                    Ok(ActionResult::Review(reviewed)) => match review_live {
                        Some(review_live) => FriendThreadActionReply::Review(FriendThreadActionOffer {
                            reviewed, valid: self.valid.clone(), revision: self.revision,
                            access: HomeFriendThreadAccess(access.0.clone()), review_live,
                        }),
                        None => FriendThreadActionReply::Unknown,
                    },
                    Ok(ActionResult::Confirmed(effect)) => FriendThreadActionReply::Confirmed(effect),
                    Err(Error::Unavailable) => FriendThreadActionReply::Unavailable,
                    Err(Error::Changed) => FriendThreadActionReply::Changed,
                    Err(Error::Unverified | Error::Retired) => FriendThreadActionReply::Unknown,
                };
                (reply, Some(access))
            }
            _ => (FriendThreadActionReply::Unknown, None),
        };
        if self.reply.send(ActionDelivery { reply, access }).is_ok() { (self.wake)(); }
    }
}

pub struct FriendThreadActionPending {
    attempt: u64,
    revision: u64,
    recv: tokio::sync::oneshot::Receiver<ActionDelivery>,
    valid: std::sync::Weak<HomeFriendThreadLease>,
    done: bool,
}
impl FriendThreadActionPending {
    fn release(&mut self) {
        use std::sync::atomic::Ordering;
        if self.done { return; }
        self.done = true;
        if let Some(lease) = self.valid.upgrade() {
            let _ = lease.active.compare_exchange(self.attempt, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }
    pub fn is_finished(&self) -> bool { self.done }
    fn poll_current(&mut self, visit: &HomeFriendThreadVisit, current: bool) -> Option<FriendThreadActionReply> {
        use tokio::sync::oneshot::error::TryRecvError;
        if self.done { return None; }
        if !current || !self.valid.ptr_eq(&Arc::downgrade(&visit.lease))
            || !visit.lease.action_current(self.attempt, self.revision) {
            self.release();
            return None; // obsolete outcome must not appear in the new visit
        }
        let result = match self.recv.try_recv() {
            Ok(delivery) if delivery.access.as_ref().is_some_and(|access| !access.is_current()) =>
                { self.release(); return None; }
            Ok(delivery) => match delivery.reply {
                FriendThreadActionReply::Review(offer) if !offer.review_live.upgrade().is_some_and(|live|
                    live.load(std::sync::atomic::Ordering::Acquire)) => { self.release(); return None; }
                reply => reply,
            },
            Err(TryRecvError::Closed) => FriendThreadActionReply::Unknown,
            Err(TryRecvError::Empty) => return None,
        };
        self.release(); // only then may the reviewed offer be confirmed
        Some(result)
    }
    pub fn poll_home(&mut self, visit: &HomeFriendThreadVisit, state: &State,
        post: &feed::Post, language: &str) -> Option<FriendThreadActionReply> {
        let current=visit.is_current(state, post, language);
        if !current { visit.cancel_actions(); }
        self.poll_current(visit, current)
    }
    pub fn poll_detail(&mut self, visit: &DetailFriendThreadVisit, state: &State,
        post: &model::detail_social::AppUserNewsEvent, language: &str) -> Option<FriendThreadActionReply> {
        let current=visit.is_current(state, post, language);
        if !current { visit.cancel_actions(); }
        self.poll_current(&visit.inner, current)
    }
}
impl Drop for FriendThreadActionPending {
    fn drop(&mut self) { self.release(); }
}

#[cfg(test)]
mod home_friend_thread_claim_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn visit() -> HomeFriendThreadVisit {
        let viewer = model::account_to_steam_id(21);
        let actor = model::account_to_steam_id(22);
        let mut state = State::default();
        state.phase = state::Phase::LoggedIn;
        state.steam_id = viewer;
        state.friends.insert(actor, model::Relationship::Friend);
        let post = model::detail_social::AppUserNewsEvent {
            app_id: 42, actor, time: 101,
            kind: model::detail_social::AppUserNewsKind::UserStatus("synthetic".into()),
        };
        let target = feed::FriendStatusThread::from_native_post(feed::FriendThreadView {
            viewer, login_generation: 2, link_generation: 2,
            access_generation: 4, reader_visit: 5, language: "english".into(),
        }, &state, &post).unwrap();
        // Fixture only: test the real enqueue/claim/pending path without a
        // running actor, a CM connection or a real account/family lookup.
        HomeFriendThreadVisit {
            target, family_id: 2,
            lease: Arc::new(HomeFriendThreadLease {
                refreshed: std::sync::Mutex::new(std::time::Instant::now()),
                active: std::sync::atomic::AtomicU64::new(0),
                action_revision: std::sync::atomic::AtomicU64::new(1),
                detail_snapshot: None,
            }),
        }
    }

    fn engine() -> (Client, mpsc::UnboundedReceiver<session::Queued>) {
        let (custom_tx, _custom_rx) = mpsc::unbounded_channel();
        let (tx, rx) = mpsc::unbounded_channel();
        (Client { tx: ClientTx::Engine(tx, session::CloudInbox::default()),
            ..Client::from_sender(custom_tx) }, rx)
    }

    fn enqueue(client: &Client, visit: &HomeFriendThreadVisit, wakes: &Arc<AtomicUsize>)
        -> HomeFriendThreadPending {
        let wakes = wakes.clone();
        client.try_read_home_friend_thread(visit, None, move || {
            wakes.fetch_add(1, Ordering::Relaxed);
        }).unwrap()
    }

    fn queued(rx: &mut mpsc::UnboundedReceiver<session::Queued>) -> HomeFriendThreadRequest {
        let queued = rx.try_recv().unwrap();
        // Exercise the actual public Command::clone, not a fixture substitute.
        let Command::ReadHomeFriendThread(request) = Command::clone(queued.transfer_parts().0) else {
            panic!("wrong home-thread command");
        };
        request
    }

    #[test]
    fn w52_friend_action_queue_claim_cancel_and_revision_are_one_shot() {
        let visit=visit();
        let (client, mut rx)=engine();
        let pending=client.enqueue_friend_thread_action(&visit,
            Some(feed::FriendThreadIntent::Reply("synthetic".into())),None,||{}).unwrap();
        assert!(client.enqueue_friend_thread_action(&visit,
            Some(feed::FriendThreadIntent::SetUpvoted(true)),None,||{}).is_none());
        let queued=rx.try_recv().unwrap();
        let Command::HomeFriendThreadAction(request)=Command::clone(queued.transfer_parts().0)
            else{panic!("wrong scope")};
        let duplicate=request.clone();
        let claim=request.claim_for_slot(false).unwrap();
        assert!(duplicate.claim_for_slot(false).is_none());
        let active=claim.current();
        let review=claim.review_current();
        assert!(active() && review());
        drop(pending);
        assert!(!active()); // no live submission after cancellation
        visit.cancel_actions();
        assert!(!review()); // no resurrecting a previously reviewed intent
        let next=client.enqueue_friend_thread_action(&visit,
            Some(feed::FriendThreadIntent::SetUpvoted(true)),None,||{}).unwrap();
        claim.finish(None,None);
        assert!(!active());
        assert!(visit.lease.active.load(Ordering::Acquire)!=0);
        drop(next);
        assert_eq!(visit.lease.active.load(Ordering::Acquire),0);
    }

    fn detail_fixture(posts: Vec<model::detail_social::AppUserNewsEvent>) -> State {
        let viewer = model::account_to_steam_id(21);
        let actor = model::account_to_steam_id(22);
        let mut state = State::default();
        state.phase = state::Phase::LoggedIn;
        state.steam_id = viewer;
        state.account = "fixture".into();
        state.friends.insert(actor, model::Relationship::Friend);
        state.apply(&Event::LaunchEpoch { owner: viewer, epoch: 2 });
        state.family = Some(Ok(model::FamilyStatus {
            role: model::FamilyRole::Adult,
            family: Some(model::Family { id: 2,
                members: vec![model::FamilyMember { steam_id: viewer, role: model::FamilyRole::Adult,
                    ..Default::default() }], ..Default::default() }),
            ..Default::default()
        }));
        let Command::LoadAppUserNews { read, .. } = state.refresh_app_user_news(42, "english").unwrap()
            else { panic!("actual detail ticket"); };
        state.apply(&Event::DetailUserNews { read, result: Ok(posts) });
        state
    }

    fn detail_post(time: u64, text: &str) -> model::detail_social::AppUserNewsEvent {
        model::detail_social::AppUserNewsEvent {
            app_id: 42, actor: model::account_to_steam_id(22), time,
            kind: model::detail_social::AppUserNewsKind::UserStatus(text.into()),
        }
    }

    fn detail_row(state: &State, i: usize) -> &model::detail_social::AppUserNewsEvent {
        &state.app_user_news.get(&(42, "english".into())).unwrap().as_ref().unwrap().as_ref().unwrap()[i]
    }

    #[test]
    fn w52_detail_thread_uses_exact_current_app_news_not_home_or_copies() {
        let state = detail_fixture(vec![detail_post(101, "first"), detail_post(102, "second")]);
        let row = detail_row(&state, 0);
        let serial = DetailFriendThreadVisit::source_revision(&state, row, "english").unwrap();
        let visit = DetailFriendThreadVisit::open(&state, row, "english").unwrap();
        assert!(visit.is_current(&state, row, "english"));
        assert!(!visit.is_current(&state, detail_row(&state, 1), "english"));
        let copied = (*row).clone();
        assert!(DetailFriendThreadVisit::open(&state, &copied, "english").is_none());
        assert!(DetailFriendThreadVisit::open(&state, row, "french").is_none());
        assert!(visit.target() != DetailFriendThreadVisit::open(&state, detail_row(&state, 1), "english").unwrap().target());
        assert_eq!(DetailFriendThreadVisit::source_revision(&state, row, "english"), Some(serial));
        for posts in [
            vec![detail_post(101, "one"), detail_post(101, "different text")],
            vec![detail_post(0, "invalid post ID")],
            vec![model::detail_social::AppUserNewsEvent { app_id: 99, ..detail_post(103, "wrong app") }],
            vec![model::detail_social::AppUserNewsEvent { actor: model::account_to_steam_id(23), ..detail_post(104, "not friend") }],
        ] {
            let rejected = detail_fixture(posts);
            assert!(DetailFriendThreadVisit::open(&rejected, detail_row(&rejected, 0), "english").is_none());
        }
        let mut child = detail_fixture(vec![detail_post(101, "fixture")]);
        child.family.as_mut().unwrap().as_mut().unwrap().role = model::FamilyRole::Child;
        assert!(DetailFriendThreadVisit::has_current_source(&child, detail_row(&child, 0), "english"));
        assert!(DetailFriendThreadVisit::open(&child, detail_row(&child, 0), "english").is_none());
    }

    #[test]
    fn w52_detail_thread_refresh_retires_queued_claim_and_same_post_new_receipt() {
        let mut state = detail_fixture(vec![detail_post(101, "fixture")]);
        let previous = DetailFriendThreadVisit::source_revision(&state, detail_row(&state, 0), "english").unwrap();
        let visit = DetailFriendThreadVisit::open(&state, detail_row(&state, 0), "english").unwrap();
        let (client, mut queue) = engine();
        let _pending = client.try_read_detail_friend_thread(&visit, None, || {}).unwrap();
        let queued = queue.try_recv().unwrap();
        let Command::ReadDetailFriendThread(request) = Command::clone(queued.transfer_parts().0)
            else { panic!("native Detail must not fabricate Home command"); };
        let duplicate = request.clone();
        let claim = request.claim_for_slot(false).unwrap();
        assert_eq!(claim.is_detail_source(), Some(true));
        assert!((claim.current())());
        assert!(duplicate.claim_for_slot(false).is_none());
        let Command::LoadAppUserNews { read, .. } = state.refresh_app_user_news(42, "english").unwrap()
            else { panic!("refresh ticket"); };
        assert!(!(claim.current())());
        assert!(client.try_read_detail_friend_thread(&visit, None, || {}).is_none());
        state.apply(&Event::DetailUserNews { read, result: Ok(vec![detail_post(101, "fixture")]) });
        let row = detail_row(&state, 0);
        assert_ne!(DetailFriendThreadVisit::source_revision(&state, row, "english"), Some(previous));
        assert!(!visit.is_current(&state, row, "english"));
        let next = DetailFriendThreadVisit::open(&state, row, "english").unwrap();
        assert!(next.is_current(&state, row, "english"));
        state.apply(&Event::LaunchEpoch { owner: model::account_to_steam_id(21), epoch: 3 });
        assert!(!next.inner.lease.source_current());
        assert!(client.try_read_detail_friend_thread(&next, None, || {}).is_none());
    }

    #[test]
    fn w52_home_thread_command_clones_claim_once_and_reply_once() {
        let (client, mut rx) = engine();
        let visit = visit();
        let wakes = Arc::new(AtomicUsize::new(0));
        let mut pending = enqueue(&client, &visit, &wakes);
        let request = queued(&mut rx);
        let duplicate = request.clone();
        let winners: Vec<_> = std::thread::scope(|scope| {
            let start = Arc::new(std::sync::Barrier::new(4));
            let workers: Vec<_> = (0..4).map(|_| {
                let (start, request) = (start.clone(), request.clone());
                scope.spawn(move || {
                    start.wait();
                    request.claim_for_slot(false)
                })
            }).collect();
            workers.into_iter().filter_map(|task| task.join().unwrap()).collect()
        });
        assert_eq!(winners.len(), 1);
        assert!(duplicate.claim_for_slot(true).is_none());
        assert!(request.claim_for_slot(false).is_none());
        assert!(pending.poll().is_none(), "duplicate rejection must not consume the live reply");
        winners.into_iter().next().unwrap().send(HomeFriendThreadReply::Unknown);
        assert!(matches!(pending.poll(), Some(HomeFriendThreadReply::Unknown)));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn w52_home_thread_distinct_busy_reject_claims_only_its_own_reply() {
        let (client, mut rx) = engine();
        let first = visit();
        let second = visit();
        let wakes_a = Arc::new(AtomicUsize::new(0));
        let wakes_b = Arc::new(AtomicUsize::new(0));
        let mut a = enqueue(&client, &first, &wakes_a);
        let ra = queued(&mut rx);
        let active = ra.clone().claim_for_slot(false).unwrap();
        assert!(ra.claim_for_slot(true).is_none());
        let mut b = enqueue(&client, &second, &wakes_b);
        let rb = queued(&mut rx);
        assert!(rb.clone().claim_for_slot(true).is_none());
        assert!(rb.claim_for_slot(false).is_none(), "busy rejection cannot be replayed after free");
        assert!(matches!(b.poll(), Some(HomeFriendThreadReply::Unknown)));
        assert_eq!(wakes_b.load(Ordering::Relaxed), 1);
        assert!(a.poll().is_none());
        active.send(HomeFriendThreadReply::Unknown);
        assert!(matches!(a.poll(), Some(HomeFriendThreadReply::Unknown)));
        assert_eq!(wakes_a.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn w52_home_thread_stale_drop_and_new_attempt_keep_single_weak_scope() {
        let (client, mut rx) = engine();
        let visit = visit();
        let old_wakes = Arc::new(AtomicUsize::new(0));
        let pending = enqueue(&client, &visit, &old_wakes);
        let old_attempt = pending.attempt();
        let old = queued(&mut rx);
        let claim = old.clone().claim_for_slot(false).unwrap();
        assert_eq!(claim.attempt, old_attempt);
        let current = claim.current();
        assert!(current());
        // Expiry is independent of clone ownership; retained clones can't
        // warm the visit, and the next explicit attempt has a different id.
        *visit.lease.refreshed.lock().unwrap() =
            std::time::Instant::now() - std::time::Duration::from_secs(3);
        assert!(!current());
        drop(pending);
        assert_eq!(visit.lease.active.load(Ordering::Acquire), 0);
        *visit.lease.refreshed.lock().unwrap() = std::time::Instant::now();
        let new_wakes = Arc::new(AtomicUsize::new(0));
        let mut next = enqueue(&client, &visit, &new_wakes);
        assert_ne!(old_attempt, next.attempt());
        assert!(!current());
        assert!(old.claim_for_slot(false).is_none());
        claim.send(HomeFriendThreadReply::Unknown); // receiver cancelled
        assert_eq!(old_wakes.load(Ordering::Relaxed), 0);
        let new = queued(&mut rx).claim_for_slot(false).unwrap();
        let new_current = new.current();
        assert!(new_current());
        drop(visit); // only weak references on the request and pending
        assert!(!new_current());
        new.send(HomeFriendThreadReply::Unknown);
        assert!(matches!(next.poll(), Some(HomeFriendThreadReply::Unknown)));
        assert_eq!(new_wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn w52_home_thread_unclaimed_drop_and_closed_queue_release_pending() {
        let (client, mut rx) = engine();
        let visit = visit();
        let wakes = Arc::new(AtomicUsize::new(0));
        let mut pending = enqueue(&client, &visit, &wakes);
        let request = queued(&mut rx);
        let clone = request.clone();
        drop(request);
        assert!(pending.poll().is_none());
        drop(clone);
        assert!(matches!(pending.poll(), Some(HomeFriendThreadReply::Unknown)));
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        drop(pending);
        assert_eq!(visit.lease.active.load(Ordering::Acquire), 0);
        // The queued item can still be taken after cancellation, but its
        // original Weak/attempt cannot authorize a request or wake UI.
        let cancelled = enqueue(&client, &visit, &wakes);
        let stale = queued(&mut rx);
        let duplicate = stale.clone();
        drop(cancelled);
        let claimed = stale.claim_for_slot(false).unwrap();
        assert!(!(claimed.current())());
        assert!(duplicate.claim_for_slot(true).is_none());
        claimed.send(HomeFriendThreadReply::Unknown);
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        assert_eq!(visit.lease.active.load(Ordering::Acquire), 0);
        drop(rx);
        assert!(client.try_read_home_friend_thread(&visit, None, || {
            panic!("closed queue must not wake")
        }).is_none());
        assert_eq!(visit.lease.active.load(Ordering::Acquire), 0);
    }
}

#[derive(Clone)]
pub struct Client {
    tx: ClientTx,
    transfer_origin: Arc<std::sync::Mutex<TransferOrigin>>,
    legacy_link_origin: Arc<std::sync::Mutex<Option<LegacyLinkOrigin>>>,
    generations: Arc<std::sync::Mutex<launch::LaunchGenerations>>,
    voice_rooms: VoiceRooms,
    current_controller: input_config::community::CurrentControllerSlot,
    invite_lane: invite_receipt::InviteLane,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    move_admissions: Arc<std::sync::Mutex<MoveAdmissionRegistry>>,
}

#[cfg(test)]
mod m50k_boot_mailbox_tests {
    use super::*;

    #[test]
    fn startup_mailbox_admission_distinguishes_closed_and_open_engine() {
        for auto_connect in [false, true] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut client = Client::from_sender(mpsc::unbounded_channel().0);
            client.tx = ClientTx::Engine(tx, session::CloudInbox::default());
            assert!(client.try_startup_saved_login("fixture".into(), auto_connect));
            let queued = rx.try_recv().expect("actual engine mailbox admission");
            assert_eq!(queued.auto_connect, auto_connect);
            assert!(queued.cloud_review.is_none());
            assert!(rx.try_recv().is_err());
            rx.close();
            assert!(!client.try_startup_saved_login("fixture".into(), auto_connect));
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn startup_mailbox_admission_keeps_legitimate_custom_transport() {
        for auto_connect in [false, true] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let client = Client::from_sender(tx);
            assert!(client.try_startup_saved_login("fixture".into(), auto_connect));
            assert!(matches!(rx.try_recv(), Ok(Command::LoginSaved {account}) if account == "fixture"));
            assert!(rx.try_recv().is_err());
            rx.close();
            assert!(!client.try_startup_saved_login("fixture".into(), auto_connect));
            assert!(rx.try_recv().is_err());
        }
    }
}

#[derive(Clone)]
enum ClientTx {
    Engine(mpsc::UnboundedSender<session::Queued>, session::CloudInbox),
    Custom(mpsc::UnboundedSender<Command>),
}

/// Isolated desktop Home test transport: exercise the real ranked-command
/// admission and queue without a runner, network, or profile. The reader
/// exposes only recommendation tickets, and rejects every other command.
#[cfg(feature = "desktop-chat-roster-test")]
#[doc(hidden)]
pub fn home_store_recs_test_channel() -> (Client, impl FnMut() -> Option<store_recs::StoreRecsTicket>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut client = Client::from_sender(mpsc::unbounded_channel().0);
    client.tx = ClientTx::Engine(tx, session::CloudInbox::default());
    (client, move || rx.try_recv().ok().map(|queued: session::Queued| {
        queued.into_fixture_store_recs_ticket().expect("non-ranked command on the isolated Home test channel")
    }))
}

impl Client {
    /// Start the engine on `rt`. `sink` is called for every event, from a
    /// background thread.
    pub fn spawn(rt: &tokio::runtime::Handle, sink: Sink) -> Self {
        Self::spawn_with_friends_startup(rt, sink, true)
    }

    /// Supply the saved device preference before the engine can accept its first login.
    /// It seeds each new login; manual persona changes belong to that login across reconnects.
    pub fn spawn_with_friends_startup(rt: &tokio::runtime::Handle, sink: Sink, sign_in: bool) -> Self {
        Self::spawn_engine(rt, sink, sign_in, None)
    }

    /// Startup injection for an independently authenticated, managed
    /// local clientSettings provider. Existing startup paths deliberately
    /// pass None; a Client clone or extension cannot install a host.
    pub fn spawn_with_managed_peer_content(rt: &tokio::runtime::Handle, sink: Sink, sign_in: bool,
        source: peer_content::ManagedPeerContentSource) -> Self {
        Self::spawn_engine(rt, sink, sign_in, Some(source))
    }

    fn spawn_engine(rt: &tokio::runtime::Handle, sink: Sink, sign_in: bool,
        peer_content_source: Option<peer_content::ManagedPeerContentSource>) -> Self {
        let initial_persona = if sign_in { PersonaState::Online } else { PersonaState::Offline };
        let (tx, rx) = mpsc::unbounded_channel();
        let inbox = session::CloudInbox::default();
        let voice_rooms = VoiceRooms::default();
        rt.spawn(session::run(rx, sink, inbox.clone(), voice_rooms.clone(), initial_persona, peer_content_source));
        Self { tx: ClientTx::Engine(tx, inbox), transfer_origin: Default::default(),
            legacy_link_origin: Default::default(), generations: Default::default(), voice_rooms, current_controller: Default::default(), invite_lane: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            move_admissions: Default::default() }
    }

    /// Create a client whose commands go to a custom channel (e.g. demo mode or tests).
    pub fn from_sender(tx: mpsc::UnboundedSender<Command>) -> Self {
        Self { tx: ClientTx::Custom(tx), transfer_origin: Default::default(),
            legacy_link_origin: Default::default(), generations: Default::default(), voice_rooms: Default::default(), current_controller: Default::default(), invite_lane: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            move_admissions: Default::default() }
    }

    /// Admission only: a closed engine mailbox or a presentation-only custom client cannot skip.
    pub fn try_skip_shader_compile(&self, ticket: ShaderPreparationTicket) -> bool {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return false; };
        tx.send(session::Queued::new(Command::SkipShaderCompileScoped { ticket }, inbox)).is_ok()
    }

    /// Event-driven mirror of the actual GUI state revision, never a polling clock.
    /// The host publishes only its accepted State after the event reducer.
    /// An actor/UI race must not stamp a press with the actor's newer session.
    pub fn observe_recovery_state(&self, state: &State) {
        *self.legacy_link_origin.lock().unwrap_or_else(|e| e.into_inner()) = state.legacy_link_origin();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.move_admissions.lock().unwrap_or_else(|e| e.into_inner()).observe(state);
    }

    pub fn observe_playing_revision(&self, owner: SteamId, revision: u64) {
        self.generations.lock().unwrap_or_else(|e| e.into_inner()).observe(owner, revision);
    }

    /// Observe the authoritative worker ticket already supplied by the event stream.
    pub fn observe_transfer_worker(&self, owner: SteamId, worker: Option<(AppId, u64)>) {
        self.transfer_origin.lock().unwrap_or_else(|e| e.into_inner()).observe(owner, worker);
    }

    /// Admission only, not a pause/resume success receipt. Custom/demo senders
    /// cannot consume authoritative worker identities.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn try_manual_download(&self, intent: ManualDownloadIntent) -> bool {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return false; };
        let request = ManualDownloadRequest { intent, origin: self.transfer_origin.clone() };
        tx.send(session::Queued::new(Command::ManualDownloadScoped(request), inbox)).is_ok()
    }

    /// Enqueue at most once, serialized with manual input from all Client clones.
    pub fn send_sleep_download(&self, request: SleepTransfer) -> bool {
        // A raw custom/demo Command channel has no worker identity receiver. Never
        // silently downgrade an automatic wake to an ordinary manual ResumeDownload.
        let ClientTx::Engine(tx, inbox) = &self.tx else { return false };
        let mut guard = self.transfer_origin.lock().unwrap_or_else(|e| e.into_inner());
        let Some(grant) = guard.control(request) else { return false };
        let sent = tx.send(session::Queued::for_sleep(grant, inbox)).is_ok();
        if !sent { guard.revoke(); }
        sent
    }

    /// True means the explicit abort ticket was enqueued to the real engine,
    /// not that the worker accepted it or that a game stopped.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn try_cancel_pending_launch(&self, scope: LaunchScope, ticket: LaunchAbortTicket) -> bool {
        matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::AbortPendingLaunch { scope, ticket }, None)
    }

    /// Only enqueues the exact preparation turn. The actor rechecks the scope,
    /// generation and original preparation; await its typed terminal receipt.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn try_cancel_launch_scope(&self, scope: LaunchScope) -> bool {
        scope.owner != 0 && scope.login_epoch != 0 && scope.app_id != 0 && scope.turn != 0
            && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::cancel_launch(scope), None)
    }

    /// True only for admission into the real worker channel, not effect.
    /// Admission to the real actor; actor independently checks exact in-flight Cloud turn.
    /// This revokes launch continuation only, not already-performed save operations.
    pub fn try_cancel_held_cloud_launch(&self, scope: LaunchScope) -> bool {
        scope.phase == LaunchPhase::Cloud && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::CancelHeldCloudLaunch { scope }, None)
    }

    /// Returns a ticket only if the request entered the real engine channel.
    /// Await its exact Accepted/Rejected receipt; no choice is acted on here.
    pub fn try_resolve_cloud_choice_scoped(&self, owner: SteamId, epoch: u64, origin: Option<LaunchScope>,
        report: &model::CloudReport, install_dir: PathBuf, choice: cloud::ConflictChoice,
        then_launch: Option<LaunchArgs>) -> Option<CloudChoiceTicket> {
        if !matches!(&self.tx, ClientTx::Engine(..)) { return None; }
        let ticket = CloudChoiceTicket::prepare(owner, epoch, origin, report)?;
        let cmd = ticket.resolve_command(install_dir, choice, then_launch)?;
        self.send_with_review(cmd, None).then_some(ticket)
    }

    /// When this returns Some only the real engine mailbox has accepted delivery.
    /// Admission and read-back stay on this invocation's own watch channel.
    pub fn try_submit_language(&self, req: download::InstallRequest, login: u64, source: ipc::LanguageContent,
        all_source: Vec<(u32,u64)>, build: u64, required: Vec<(u32,u64)>, copy: Option<download::LanguageCopy>) -> Option<game_language::PendingContent> {
        if !matches!(&self.tx, ClientTx::Engine(..)) {return None;}
        if copy.is_none() {return None;}
        let (request,pending)=game_language::ContentRequest::new(req,login,source,all_source,build,required,copy)?;
        self.send_with_review(Command::SubmitLanguage(request),None).then_some(pending)
    }

    /// Channel delivery is not queue admission. Wait for the exact receipt.
    pub fn try_submit_frozen_dlc(&self, plan: download::FrozenDlcPlan) -> bool {
        matches!(&self.tx, ClientTx::Engine(..)) && plan.is_well_formed()
            && self.send_with_review(Command::SubmitFrozenDlc(plan), None)
    }

    /// Pending-only cancellation. An already accepted transfer remains on the
    /// existing verified Download worker controls; do not replay this as Stop.
    pub fn try_cancel_frozen_dlc(&self, owner: SteamId, login_epoch: u64, app_id: AppId, ticket: u64) -> bool {
        owner != 0 && login_epoch != 0 && app_id != 0 && ticket != 0
            && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::CancelFrozenDlc { owner, login_epoch, app_id, ticket }, None)
    }

    /// Only enqueue; never erase a holder or swap caller-supplied launch args.
    /// The actor must consume the exact ticket under its cloud lock.
    pub fn try_play_without_cloud_scoped(&self, owner: SteamId, epoch: u64,
        origin: LaunchScope, report: &model::CloudReport, install_dir: PathBuf) -> Option<CloudChoiceTicket> {
        if !matches!(&self.tx, ClientTx::Engine(..)) || install_dir.as_os_str().is_empty() { return None; }
        let ticket = CloudChoiceTicket::prepare(owner, epoch, Some(origin), report)?;
        self.send_with_review(Command::PlayWithoutCloudChoice { ticket: ticket.clone(), install_dir }, None)
            .then_some(ticket)
    }

    pub fn failed_cloud_launch_offer(&self, scope: LaunchScope) -> Option<CloudFailureTicket> {
        let ClientTx::Engine(_, inbox) = &self.tx else { return None };
        inbox.failed_launch_offer(scope).filter(CloudFailureTicket::offered)
    }

    /// A repeated activation cannot enqueue another continuation.
    pub fn try_continue_failed_cloud_launch(&self, ticket: &CloudFailureTicket) -> bool {
        if !self.failed_cloud_launch_offer(ticket.scope).is_some_and(|current| current.same(ticket))
            || !ticket.advance(0, 1) { return false; }
        if self.send_with_review(Command::ContinueFailedCloudLaunch(ticket.clone()), None) {
            return true;
        }
        ticket.retire();
        false
    }

    pub fn try_cancel_cloud_choice(&self, ticket: &CloudChoiceTicket) -> bool {
        matches!(&self.tx, ClientTx::Engine(..)) && self.send_with_review(ticket.cancel_command(), None)
    }

    /// Enqueue a reviewed Go online operation to the genuine actor, not a demo
    /// channel. The receipt means this exact attempt ended, not just a Link hint.
    pub fn try_go_online(&self, ticket: GoOnlineTicket, wake: impl Fn() + Send + Sync + 'static) -> Option<tokio::sync::oneshot::Receiver<GoOnlineReceipt>> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        let (mut request, rx) = GoOnlineRequest::new(ticket)?;
        request.wake = Some(Arc::new(wake));
        tx.send(session::Queued::new(Command::GoOnlineScoped(request), inbox)).ok()?;
        Some(rx)
    }

    /// Enqueue only a single scoped read on the real engine channel.
    /// No fallback to a Custom/demo client or any Web request.
    pub fn try_read_home_friend_thread(&self, visit: &HomeFriendThreadVisit,
        cursor: Option<feed::FriendThreadCursor>, wake: impl Fn() + Send + Sync + 'static,
    ) -> Option<HomeFriendThreadPending> {
        self.enqueue_friend_thread_read(visit, cursor, wake)
    }

    pub fn try_read_detail_friend_thread(&self, visit: &DetailFriendThreadVisit,
        cursor: Option<feed::FriendThreadCursor>, wake: impl Fn() + Send + Sync + 'static,
    ) -> Option<HomeFriendThreadPending> {
        self.enqueue_friend_thread_read(&visit.inner, cursor, wake)
    }

    fn enqueue_friend_thread_read(&self, visit: &HomeFriendThreadVisit,
        cursor: Option<feed::FriendThreadCursor>, wake: impl Fn() + Send + Sync + 'static,
    ) -> Option<HomeFriendThreadPending> {
        use std::sync::atomic::Ordering;
        if !visit.lease.source_current() { return None; }
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        let attempt = fresh_home_thread_number(&FRIEND_THREAD_ATTEMPTS)?;
        visit.lease.active.compare_exchange(0, attempt, Ordering::AcqRel, Ordering::Acquire).ok()?;
        let (reply, recv) = tokio::sync::oneshot::channel();
        let valid = Arc::downgrade(&visit.lease);
        let pending = HomeFriendThreadPending { attempt, recv, valid: valid.clone() };
        let request = HomeFriendThreadRequest::new(ClaimedHomeFriendThreadRequest {
            target: visit.target.clone(), cursor, family_id: visit.family_id,
            attempt, valid, reply, wake: Arc::new(wake),
        });
        let command = if visit.lease.detail_snapshot.is_some() {
            Command::ReadDetailFriendThread(request)
        } else { Command::ReadHomeFriendThread(request) };
        tx.send(session::Queued::new(command, inbox)).ok()?;
        Some(pending)
    }

    /// First distinct explicit gesture. Performs a fresh read, not a write.
    pub fn try_prepare_home_friend_thread_action(&self, visit: &HomeFriendThreadVisit,
        state: &State, post: &feed::Post, language: &str, intent: feed::FriendThreadIntent,
        wake: impl Fn() + Send + Sync + 'static) -> Option<FriendThreadActionPending> {
        if !visit.is_current(state, post, language) { visit.cancel_actions(); return None; }
        self.enqueue_friend_thread_action(visit, Some(intent), None, wake)
    }
    pub fn try_prepare_detail_friend_thread_action(&self, visit: &DetailFriendThreadVisit,
        state: &State, post: &model::detail_social::AppUserNewsEvent, language: &str,
        intent: feed::FriendThreadIntent, wake: impl Fn() + Send + Sync + 'static)
        -> Option<FriendThreadActionPending> {
        if !visit.is_current(state, post, language) { visit.cancel_actions(); return None; }
        self.enqueue_friend_thread_action(&visit.inner, Some(intent), None, wake)
    }

    /// Second distinct explicit confirmation gesture, consuming its exact
    /// review once. No caller can substitute new text, target, or rating.
    pub fn try_confirm_home_friend_thread_action(&self, visit: &HomeFriendThreadVisit,
        state: &State, post: &feed::Post, language: &str, offer: FriendThreadActionOffer,
        wake: impl Fn() + Send + Sync + 'static) -> Option<FriendThreadActionPending> {
        if !visit.is_current(state, post, language) { visit.cancel_actions(); return None; }
        self.enqueue_friend_thread_action(visit, None, Some(offer), wake)
    }
    pub fn try_confirm_detail_friend_thread_action(&self, visit: &DetailFriendThreadVisit,
        state: &State, post: &model::detail_social::AppUserNewsEvent, language: &str,
        offer: FriendThreadActionOffer, wake: impl Fn() + Send + Sync + 'static)
        -> Option<FriendThreadActionPending> {
        if !visit.is_current(state, post, language) { visit.cancel_actions(); return None; }
        self.enqueue_friend_thread_action(&visit.inner, None, Some(offer), wake)
    }

    fn enqueue_friend_thread_action(&self, visit: &HomeFriendThreadVisit,
        intent: Option<feed::FriendThreadIntent>, offer: Option<FriendThreadActionOffer>,
        wake: impl Fn() + Send + Sync + 'static) -> Option<FriendThreadActionPending> {
        use std::sync::atomic::Ordering;
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        if !visit.lease.source_current() { return None; }
        let refreshed = visit.lease.refreshed.lock().ok()?;
        if refreshed.elapsed() >= std::time::Duration::from_secs(2) { return None; }
        let attempt = fresh_home_thread_number(&FRIEND_THREAD_ATTEMPTS)?;
        visit.lease.active.compare_exchange(0, attempt, Ordering::AcqRel, Ordering::Acquire).ok()?;
        let (reply, recv) = tokio::sync::oneshot::channel();
        let valid = Arc::downgrade(&visit.lease);
        // RAII releases the active claim on every rejected/failed enqueue.
        let mut pending = FriendThreadActionPending {
            attempt, revision: 0, recv, valid: valid.clone(), done: false,
        };
        let (phase, revision, deadline, previous_access, previous_review) = match (intent, offer) {
            (Some(intent), None) if intent.valid() => {
                let revision = visit.lease.action_revision.fetch_update(
                    Ordering::AcqRel, Ordering::Acquire, |n| (n != 0).then(|| n.checked_add(1)).flatten()).ok()?.checked_add(1)?;
                (feed::ActionPhase::Prepare(intent), revision, None, None, None)
            }
            (None, Some(offer)) if offer.valid.ptr_eq(&valid)
                && offer.revision == visit.lease.action_revision.load(Ordering::Acquire)
                && offer.access.is_current() && offer.reviewed.matches(&visit.target)
                && offer.review_live.upgrade().is_some_and(|live| live.load(Ordering::Acquire)) => {
                let deadline = offer.reviewed.expires();
                (feed::ActionPhase::Confirm(offer.reviewed), offer.revision, Some(deadline), Some(offer.access), Some(offer.review_live))
            }
            _ => return None,
        };
        pending.revision = revision;
        drop(refreshed);
        let request = FriendThreadActionRequest::new(ClaimedFriendThreadAction {
            target: visit.target.clone(), family_id: visit.family_id, phase: Some(phase),
            previous_access, previous_review, attempt, revision, deadline, valid, reply, wake: Arc::new(wake),
        });
        let command = if visit.lease.detail_snapshot.is_some() {
            Command::DetailFriendThreadAction(request)
        } else { Command::HomeFriendThreadAction(request) };
        tx.send(session::Queued::new(command, inbox)).ok()?;
        Some(pending)
    }

    /// Submit one scoped post from an explicit confirmation. Custom/demo clients
    /// cannot manufacture admission; no legacy Event or blind retry is generated.
    pub fn try_post_status(&self, owner: SteamId, launch_epoch: u64, app_id: Option<AppId>,
        language: String, status_text: String, wake: impl Fn() + Send + Sync + 'static) -> Option<StatusPostPending> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        if owner == 0 || launch_epoch == 0 || app_id == Some(0) { return None; }
        let text = status_text.trim();
        if text.is_empty() || text.chars().count() > 1000 { return None; }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let attempt = NEXT.fetch_update(std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        let ticket = StatusPostTicket { owner, launch_epoch, app_id, language, attempt };
        let (request, pending) = StatusPostRequest::new(ticket, text.to_string(), wake);
        tx.send(session::Queued::new(Command::PostStatusScoped(request), inbox)).ok()?;
        Some(pending)
    }

    fn try_group_action(&self, owner: SteamId, launch_epoch: u64, action: GroupAction,
        wake: impl Fn() + Send + Sync + 'static) -> Option<GroupPending> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        if owner == 0 || launch_epoch == 0 { return None; }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let nonce = NEXT.fetch_update(std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        let (request, pending) = GroupRequest::new(owner, launch_epoch, nonce, action, wake);
        tx.send(session::Queued::new(Command::GroupScoped(request), inbox)).ok()?;
        Some(pending)
    }
    pub fn try_resolve_group_invite(&self, owner: SteamId, launch_epoch: u64, invite: GroupInviteRef,
        wake: impl Fn() + Send + Sync + 'static) -> Option<GroupPending> {
        self.try_group_action(owner, launch_epoch, GroupAction::Resolve { invite }, wake)
    }
    pub fn try_join_group_invite(&self, owner: SteamId, launch_epoch: u64, resolve_nonce: u64, invite: GroupInviteRef,
        group_id: GroupChatId, chat_id: ChatRoomId, wake: impl Fn() + Send + Sync + 'static) -> Option<GroupPending> {
        self.try_group_action(owner, launch_epoch, GroupAction::Join { resolve_nonce, invite, group_id, chat_id }, wake)
    }
    pub fn try_create_chat_group(&self, owner: SteamId, launch_epoch: u64, name: Option<String>,
        invitees: Vec<SteamId>, wake: impl Fn() + Send + Sync + 'static) -> Option<GroupPending> {
        self.try_group_action(owner, launch_epoch, GroupAction::CreateGroup { name, invitees }, wake)
    }
    pub fn try_invite_to_chat_group(&self, owner: SteamId, launch_epoch: u64, group_id: GroupChatId,
        chat_id: Option<ChatRoomId>, friend: SteamId, wake: impl Fn() + Send + Sync + 'static) -> Option<GroupPending> {
        self.try_group_action(owner, launch_epoch, GroupAction::InviteFriend { group_id, chat_id, friend }, wake)
    }
    pub fn try_create_voice_channel(&self, owner: SteamId, launch_epoch: u64, group_id: GroupChatId,
        name: String, wake: impl Fn() + Send + Sync + 'static) -> Option<GroupPending> {
        self.try_group_action(owner, launch_epoch, GroupAction::CreateVoiceChannel { group_id, name }, wake)
    }

    /// Login recovery UI may restore its error view when the actual engine channel is closed.
    pub fn try_login_recovery(&self, command: Command) -> bool {
        if !matches!(&self.tx, ClientTx::Engine(..)) || !matches!(&command,
            Command::LoginSaved { .. } | Command::StartOffline { .. } | Command::GoOnline | Command::GoOffline) { return false; }
        if matches!(&command, Command::LoginSaved { .. } | Command::StartOffline { .. }) {
            self.transfer_origin.lock().unwrap_or_else(|e| e.into_inner()).observe(0, None);
        }
        if matches!(&command, Command::LoginSaved { .. } | Command::StartOffline { .. })
            || !cfg!(all(target_os = "linux", target_arch = "aarch64")) && matches!(&command, Command::GoOffline)
        {
            self.voice_rooms.retire();
        }
        self.send_with_review(command, None)
    }

    /// Query or change this device's outbound sharing scope. Queue admission is not an ACK.
    /// Only consume the returned receipt while its originating settings view/login is current.
    pub fn try_peer_content_settings(&self, owner: SteamId, login_epoch: u64, request_id: u64,
        op: peer_content::PeerContentOp) -> Option<tokio::sync::oneshot::Receiver<peer_content::PeerContentReceipt>> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        let (req, rx) = peer_content::PeerContentRequest::new(owner, login_epoch, request_id, op)?;
        tx.send(session::Queued::new(Command::PeerContentSettings(req), inbox)).ok()?;
        Some(rx)
    }

    /// The native Downloads view uses this typed receipt. A Set requires
    /// the latest actor-issued writable read from the same managed lease.
    /// Admission is not a confirmation. Request IDs are allocated across
    /// view instances rather than reusing a canceled view's counter.
    pub fn try_peer_content_view(&self, owner: SteamId, login_epoch: u64,
        op: peer_content::PeerContentOp, reviewed: Option<peer_content::PeerContentObservation>)
        -> Option<(u64, tokio::sync::oneshot::Receiver<peer_content::PeerContentViewReceipt>)> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        let id = NEXT.fetch_update(std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        let (req, rx) = peer_content::PeerContentRequest::new_view(owner, login_epoch, id, op, reviewed)?;
        tx.send(session::Queued::new(Command::PeerContentSettings(req), inbox)).ok()?;
        Some((id, rx))
    }

    /// Explicit user Read/Retry of chat filtering settings, never a write or
    /// startup/default fetch. Keep the same visit and poll its typed status;
    /// drop/revoke it on navigation. Only the real engine is admitted.
    pub fn try_read_chat_policy(&self, state: &State, visit: &mut chat_policy::ChatPolicyVisit,
        wake: impl Fn() + Send + Sync + 'static) -> bool {
        let Some(request) = visit.begin(state, Arc::new(wake)) else { return false; };
        let ClientTx::Engine(tx, inbox) = &self.tx else {
            request.reject(chat_policy::ChatPolicyStatus::Restricted);
            return false;
        };
        tx.send(session::Queued::new(Command::ReadChatPolicy(request), inbox)).is_ok()
    }

    /// Queue only an explicit read on the engine. A true return means local
    /// admission, not a server request or readback. Until a transport adapter
    /// is supplied the session returns NotDispatched, never an empty word list.
    pub fn try_read_text_filter_words(&self, state: &State, visit: &mut chat_policy::TextFilterWordsVisit,
        wake: impl Fn() + Send + Sync + 'static) -> bool {
        let Some(request) = visit.begin(state, Arc::new(wake)) else { return false; };
        let ClientTx::Engine(tx, inbox) = &self.tx else {
            request.reject(chat_policy::ChatPolicyStatus::Restricted); return false;
        };
        tx.send(session::Queued::new(Command::ReadTextFilterWords(request), inbox)).is_ok()
    }

    /// Explicit second confirmation of a current chat-filter review. This
    /// reuses the same private scoped preference lane; generic send still
    /// cannot admit either reads or edits.
    pub fn try_edit_chat_policy(&self, state: &State, visit: &mut chat_policy::ChatPolicyVisit,
        review: chat_policy::ChatPolicyReview, edit: chat_policy::ChatPolicyEdit,
        wake: impl Fn() + Send + Sync + 'static) -> bool {
        let Some(request) = visit.begin_edit(state, review, edit, Arc::new(wake)) else { return false; };
        let ClientTx::Engine(tx, inbox) = &self.tx else {
            request.reject(chat_policy::ChatPolicyStatus::Restricted);
            return false;
        };
        tx.send(session::Queued::new(Command::ReadChatPolicy(request), inbox)).is_ok()
    }

    /// Every explicit root/page/thread/Retry gesture must freshly provide the
    /// current native local gate and exact visit/target. Queue admission does
    /// not authorize a GET or claim a result. Revoke on any access/view loss,
    /// and poll the same visit only with current authority; never retain its Page.
    pub fn try_read_big_picture_group(&self,state:&State,visit:&mut session::group_board::GroupBoardVisit,
        visit_id:u64,read:hub::big_picture_topics::Read,access:session::group_board::LocalAccess,
        wake:impl Fn()+Send+Sync+'static)->bool {
        let Some(request)=visit.begin(state,visit_id,read,access,Arc::new(wake)) else{return false;};
        let ClientTx::Engine(tx,inbox)=&self.tx else{
            request.reject(session::group_read_scope::GroupReadStatus::Restricted);
            return false;
        };
        // Keep a clone for exact enqueue failure; no fallback or defer.
        if tx.send(session::Queued::new(Command::ReadBigPictureGroup(request.clone()),inbox)).is_err() {
            request.reject(session::group_read_scope::GroupReadStatus::Failed);
            return false;
        }
        true
    }

    pub fn try_download_settings(&self, owner: SteamId, epoch: u64, request_id: u64, settings: DownloadSettings) -> bool {
        owner != 0 && epoch != 0 && request_id != 0 && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::ApplyDownloadSettings { owner, epoch, request_id, settings }, None)
    }

    /// Explicit one-time beta-code check. None means not admitted to the real
    /// engine. The receipt contains only the same request's status/branch names.
    /// Callers must drop the receiver when leaving or switching accounts.
    pub fn try_check_app_beta(&self, owner: SteamId, epoch: u64, app_id: AppId, request_id: u64, secret: String)
        -> Option<tokio::sync::oneshot::Receiver<AppBetaReceipt>> {
        let (request, reply) = AppBetaRequest::new(owner, epoch, app_id, request_id, secret)?;
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        tx.send(session::Queued::new(Command::CheckAppBeta(request), inbox)).ok()?;
        Some(reply)
    }

    pub fn voice_room_ticket(&self, expected: model::voice::VoiceSessionScope, group: u64, room: u64)
        -> Option<model::voice::VoiceRoomTicket> {
        self.voice_rooms.ticket(expected, group, room)
    }
    /// Read-only count: the current lease, exact roster version and observed
    /// membership must all match. A missing proof is None, not zero.
    pub fn voice_room_member_count(&self, ticket: model::voice::VoiceRoomTicket,
        observed: &model::ChatRoomChannel) -> Option<usize> {
        self.voice_rooms.room_member_count(ticket, observed)
    }

    /// Deduplicate across every currently admitted room in one atomic registry
    /// read; a partially applied State is unknown, not a partial total.
    pub fn voice_group_member_count(&self, expected: model::voice::VoiceSessionScope,
        observed: &model::ChatGroup) -> Option<usize> {
        self.voice_rooms.group_member_count(expected, observed)
    }

    #[cfg(feature = "desktop-chat-roster-test")]
    #[doc(hidden)]
    pub fn test_profile_review_receipts(&self,state:&State,subject:SteamId,page:u32,
        result:Result<model::UserReviews,String>)->Option<(Arc<()>,Event,Event)>{
        // Desktop dev-dependency feature and the isolated Custom command
        // channel only. Never mint a receipt on the actual engine or for a
        // real account. The normal State reducer must still accept the pair.
        if !matches!(&self.tx,ClientTx::Custom(_)) || state.account!="fixture"
            || state.steam_id==0 || state.launch_epoch==0 || !state.online()
            || subject==0 || page==0{return None;}
        let connection=Arc::new(());
        let mut read=ProfileReviewRead{viewer:state.steam_id,login:state.launch_epoch,subject,page,
            order:1,connection:Arc::downgrade(&connection),accepted:Default::default(),result:None};
        let started=Event::ProfileReviewsCurrent(read.clone());
        read.result=Some(result);
        Some((connection,started,Event::ProfileReviewsCurrent(read)))
    }

    #[cfg(feature = "desktop-chat-roster-test")]
    #[doc(hidden)]
    pub fn test_publish_voice_roster(&self, session: model::voice::VoiceSessionScope,
        groups: Vec<model::ChatGroup>) -> Option<Event> {
        // A synthetic custom-channel Client cannot enqueue actual scoped joins
        // or other Engine operations; never install a fixture on a real actor.
        if !matches!(&self.tx, ClientTx::Custom(_)) || session.account == 0 || session.epoch == 0 { return None; }
        let mut lock = self.voice_rooms.0.lock().ok()?;
        let actor = if let Some((actual, registry)) = lock.as_ref() && *actual == session {
            registry.clone()
        } else {
            if let Some((_, old)) = lock.take() { old.retire(); }
            let actor = chat_groups::ActiveGroups::default();
            *lock = Some((session, actor.clone()));
            actor
        };
        drop(lock);
        actor.test_voice_roster_event(groups)
    }

    /// Submit this exact call generation. None means the command was not
    /// queued. A returned receipt observes only this submission, never a
    /// generic voice diagnostic or the outcome of a subsequent retry.
    pub fn try_leave_voice_call(&self, call: model::voice::VoiceCallScope) -> Option<voice::LeaveReceipt> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        if call.session.account == 0 || call.session.epoch == 0 || call.generation == 0 { return None; }
        let (delivery, receipt) = voice::LeaveDelivery::new(call);
        let mut item = session::Queued::new(Command::VoiceScoped(call, model::voice::VoiceOp::Leave), inbox);
        item.voice_leave = Some(delivery);
        tx.send(item).ok()?;
        Some(receipt)
    }

    pub fn try_join_voice_room(&self, ticket: model::voice::VoiceRoomTicket) -> bool {
        // Compatibility callers only need queue admission; their click must still
        // travel with its own identity rather than borrowing another request.
        self.try_join_voice_room_tracked(ticket).is_some()
    }

    /// The lease authorizes this room; the private channel identifies this particular submission.
    pub fn try_join_voice_room_tracked(&self, ticket: model::voice::VoiceRoomTicket) -> Option<voice::RoomJoinReceipt> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        if !self.voice_rooms.matches(ticket) { return None; }
        let (delivery, receipt) = voice::RoomJoinDelivery::new(ticket);
        let mut item = session::Queued::new(Command::VoiceRoomJoinScoped(ticket), inbox);
        item.voice_join = Some(delivery);
        tx.send(item).ok()?;
        Some(receipt)
    }

    /// Observe current account notification preference targets on the real engine.
    /// Keep the receiver for the active settings view; it is retired on login,
    /// reconnect or view change. Use the scope of the current logged-in State.
    pub fn try_watch_notification_preferences(
        &self, owner: SteamId, login_epoch: u64,
    ) -> Option<tokio::sync::watch::Receiver<NotificationPreferencesState>> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        let (request, rx) = NotificationPreferencesRequest::watch(owner, login_epoch)?;
        tx.send(session::Queued::new(Command::NotificationPreferences(request), inbox)).ok()?;
        Some(rx)
    }

    /// Set an explicitly selected NotificationDelivery target, preserving all
    /// other bits except the disclosed Feed prerequisite for Popup or Mobile.
    /// This is not email opt-out. Await the scoped service readback;
    /// channel admission alone is not success. Never retry a write on timeout.
    pub fn try_set_notification_preference(
        &self, snapshot: &NotificationPreferencesSnapshot, notification_type: i32,
        target_bit: u32, enabled: bool,
    ) -> Option<tokio::sync::oneshot::Receiver<NotificationPreferenceResult>> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        let (request, rx) = NotificationPreferencesRequest::set(snapshot, notification_type, target_bit, enabled)?;
        tx.send(session::Queued::new(Command::NotificationPreferences(request), inbox)).ok()?;
        Some(rx)
    }

    /// Explicitly read the current owner's wishlist category notification
    /// preferences. Keep the non-Clone watch only for the active UI visit;
    /// never pass category names to logs, reader/QA or other account surfaces.
    pub fn try_watch_wishlist_categories(&self, state:&State)->Option<WishlistCategoryWatch> {
        let ClientTx::Engine(tx,inbox)=&self.tx else{return None;};
        let (request,view)=WishlistCategoryRequest::watch(state)?;
        tx.send(session::Queued::new(Command::WishlistCategoryNotifications(request),inbox)).ok()?;
        Some(view)
    }

    /// Explicit owner-only wishlist group read, bound to the current wishlist
    /// membership ticket. This watch never authorizes a notification write.
    pub fn try_watch_wishlist_category_membership(&self, state:&State)->Option<WishlistCategoryWatch> {
        let ClientTx::Engine(tx,inbox)=&self.tx else{return None;};
        let (request,view)=WishlistCategoryRequest::watch_membership(state)?;
        tx.send(session::Queued::new(Command::WishlistCategoryNotifications(request),inbox)).ok()?;
        Some(view)
    }

    /// Explicit user gesture only. Flip one observed real ID, or disable all
    /// currently opted-in categories. This API never touches general promotion
    /// delivery preferences; receive actual readback, not a queued "Saved".
    /// Keep the exact watch alive until the receipt; do not retry an ambiguous write.
    pub fn try_set_wishlist_category_notifications(&self,state:&State,view:&WishlistCategoryWatch,
        snapshot:&WishlistCategorySnapshot,edit:WishlistCategoryEdit)
        ->Option<tokio::sync::oneshot::Receiver<WishlistCategoryResult>> {
        let ClientTx::Engine(tx,inbox)=&self.tx else{return None;};
        let (request,reply)=WishlistCategoryRequest::set(state,view,snapshot,edit)?;
        tx.send(session::Queued::new(Command::WishlistCategoryNotifications(request),inbox)).ok()?;
        Some(reply)
    }

    /// Explicit current-account Settings visit. No default request or email delivery mask.
    /// Drop on leaving/cover/account change and read only from the matching current State.
    pub fn try_watch_account_email_options(&self, state: &State) -> Option<EmailOptionsWatch> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        let (request, watch) = NotificationPreferencesRequest::email_watch(state)?;
        tx.send(session::Queued::new(Command::NotificationPreferences(request), inbox)).ok()?;
        Some(watch)
    }

    /// Explicitly confirmed desired option from the live self snapshot. Queue
    /// admission is not success; the same request must return an actual readback.
    /// Never automatically retry an uncertain write.
    pub fn try_set_account_email_option_confirmed(&self, state: &State, confirmed: ConfirmedEmailOptionChange)
        -> Option<tokio::sync::oneshot::Receiver<EmailOptionsResult>> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        if !confirmed.is_current(state) { return None; }
        let (request, reply) = NotificationPreferencesRequest::email_set(confirmed);
        tx.send(session::Queued::new(Command::NotificationPreferences(request), inbox)).ok()?;
        Some(reply)
    }

    /// Explicitly inspect the current personally owned game and its proved DLC.
    /// Keep the handle only while this exact properties view is open. The
    /// readback is unknown until the native actor returns a matching Get.
    pub fn try_watch_private_app(&self, state: &State, app_id: AppId) -> Option<PrivateAppWatch> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        let selection = state.private_app_selection(app_id)?;
        let (request, view) = PrivateAppRequest::watch(selection);
        tx.send(session::Queued::new(Command::PrivateApps(request), inbox)).ok()?;
        Some(view)
    }

    /// Submit an explicit desired change confirmed against one live readback.
    /// Admission does not indicate success; await the independent native Get
    /// after Toggle. Dropping the view or reply retires the request, not an
    /// already issued server operation. Never auto-retry an uncertain write.
    pub fn try_set_private_app_confirmed(
        &self, state: &State, confirmed: ConfirmedPrivateAppIntent,
    ) -> Option<tokio::sync::oneshot::Receiver<PrivateAppChangeResult>> {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        if !state.private_app_readback_current(confirmed.readback()) { return None; }
        let (request, reply) = PrivateAppRequest::set(confirmed);
        tx.send(session::Queued::new(Command::PrivateApps(request), inbox)).ok()?;
        Some(reply)
    }

    /// Queue an explicitly selected notification read without changing the badge.
    pub fn request_notification_read(&self, state: &mut State, id: Option<u64>) -> bool {
        let Some(cmd) = state.notification_read(id) else { return false; };
        let Command::MarkNotificationsRead { read, .. } = &cmd else { return false; };
        let read = read.clone();
        if matches!(&self.tx, ClientTx::Engine(..)) && self.send_with_review(cmd, None) {
            state.note_notification_queued(read);
            true
        } else {
            state.note_notification_queue_failed(read);
            false
        }
    }

    /// True only when this exact read entered the real engine command channel.
    /// It does not imply actor admission; await the matching StoreRecsStarted.
    pub fn try_store_recs(&self, ticket: store_recs::StoreRecsTicket) -> bool {
        ticket.owner != 0
            && ticket.launch_epoch != 0
            && ticket.attempt != 0
            && !ticket.language.is_empty()
            && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::LoadStoreRecommendations { ticket }, None)
    }

    /// Enqueue the original reviewed integrity request on the real engine
    /// channel. True is transport admission only, never actor acceptance,
    /// progress or a terminal verification result.
    pub fn try_enqueue_verify_scoped(&self, request: IntegrityVerifyRequest) -> bool {
        matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::VerifyGameScoped { request }, None)
    }

    /// The exact accepted worker ticket is required; no AppID-only fallback.
    /// True means the cancellation request entered the real actor transport.
    pub fn try_enqueue_cancel_verify_scoped(&self, ticket: IntegrityVerifyTicket) -> bool {
        matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::CancelVerifyScoped { ticket }, None)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn try_enqueue_cancel_move_scoped(&self, ticket: odin_storage::MoveTicket) -> bool {
        matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::CancelMoveScoped { ticket }, None)
    }

    /// Passive read for the current source and its original selection. The
    /// capture reads the already-discovered volume registry, not live disk.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn reviewed_move_admission(&self, state: &State, game: &model::InstalledGame) -> MoveAdmissionView {
        self.reviewed_move_admission_with(state, game, |request| {
            odin_storage::Selection::capture(&game.library, &request.destination).as_ref() == Ok(&request.selection)
        })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn reviewed_move_admission_with(&self, state: &State, game: &model::InstalledGame,
        selected: impl FnOnce(&MoveAdmissionRequest) -> bool) -> MoveAdmissionView {
        self.move_admissions.lock().unwrap_or_else(|e| e.into_inner()).view(state, game, selected)
    }

    /// Real reviewed UI path. A successful send installs the exact pending
    /// lease under the same mutex that excludes the second destination.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn try_enqueue_reviewed_move_scoped(&self, state: &State, game: model::InstalledGame,
        destination: PathBuf, selection: odin_storage::Selection) -> bool {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return false; };
        let mut registry = self.move_admissions.lock().unwrap_or_else(|e| e.into_inner());
        if !registry.observe(state) || game.app_id == 0
            || selection.destination_requested() != destination.as_path()
            || state.moving.contains_key(&game.app_id)
            || registry.view(state, &game, |old| old.selection == selection).blocks_move()
        {
            return false;
        }
        let Some(attempt) = registry.next.checked_add(1) else { return false; };
        registry.next = attempt;
        let request = MoveAdmissionRequest {
            owner: state.steam_id, login_epoch: state.launch_epoch, attempt,
            game, destination, selection,
            phase: Arc::new(std::sync::Mutex::new(MoveAdmissionPhase::Queued)),
        };
        if tx.send(session::Queued::new(Command::MoveGameReviewed(request.clone()), inbox)).is_err() {
            return false; // No command was sent, no pending lease is installed.
        }
        registry.jobs.insert(request.game.app_id, request);
        true
    }

    /// Try to enqueue one already-reviewed move on the engine channel.
    /// Compatibility transport helper; the launcher review uses the scoped API.
    /// True means enqueued in the transport, never a MoveAccepted or a transfer start.
    /// Actor admission and the mover's existing scope and lock checks stay authoritative.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn try_enqueue_reviewed_move(
        &self, game: model::InstalledGame, dest_library: PathBuf, selection: odin_storage::Selection,
    ) -> bool {
        matches!(&self.tx, ClientTx::Engine(..)) && self.send_with_review(
            Command::MoveGame { game, dest_library, selection: Ok(selection) }, None,
        )
    }


    /// Enqueue one checked move to the real actor channel. The receiver is a
    /// terminal result, not an optimistic acknowledgement of the send.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn try_reorder_downloads(
        &self, witness: DownloadReorderWitness, moved: AppId, target: AppId,
    ) -> Option<tokio::sync::oneshot::Receiver<DownloadReorderOutcome>> {
        witness.move_swaps(&witness, moved, target)?;
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        let (reply, received) = tokio::sync::oneshot::channel();
        let request = DownloadReorderRequest { witness, moved, target,
            reply: Arc::new(std::sync::Mutex::new(Some(reply))) };
        tx.send(session::Queued::new(Command::ReorderDownloadsChecked(request), inbox)).ok()?;
        Some(received)
    }

    /// Queue admission is not actor submission or provider readback.
    /// Custom/demo clients cannot admit this write.
    pub fn try_friend_request_decision(&self, witness: FriendRequestWitness,
        decision: FriendRequestDecision) -> Option<FriendRequestReceipt>
    {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None };
        if !witness.permits(decision) { return None; }
        let (action, receipt) = FriendRequestAction::new(witness, decision, std::time::Instant::now());
        tx.send(session::Queued::new(Command::DecideFriendRequest(action), inbox)).ok()?;
        Some(receipt)
    }

    /// True means enqueued; the original ticket still needs a terminal receipt.
    pub fn try_sync_workshop(&self, ticket: workshop::SyncTicket) -> bool {
        ticket.is_manual() && ticket.copy().is_ok() && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::SyncWorkshopScoped(ticket), None)
    }

    /// Explicit edit only. The actor independently compares the current
    /// authoritative nickname and relationship on this login/transport.
    pub fn try_set_nickname(&self, owner: SteamId, login: u64, friend: SteamId,
        expected: Option<String>, desired: Option<String>) -> Option<NicknameEditPending> {
        if owner == 0 || login == 0 || friend == 0 || friend == owner || expected == desired
            || desired.as_ref().is_some_and(|s| s.is_empty() || s.len()>512 || s.chars().any(char::is_control)) {
            return None;
        }
        let ClientTx::Engine(tx, inbox) = &self.tx else { return None; };
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let request = NicknameEditRequest { owner, login, friend, expected, desired,
            reply: Arc::new(std::sync::Mutex::new(Some(sender))) };
        tx.send(session::Queued::new(Command::SetNicknameScoped(request), inbox)).ok()?;
        Some(NicknameEditPending(receiver))
    }
    /// Admission only; the actor independently rechecks all four read fields.
    pub fn try_retry_cloud_pending(&self, state: &State, key: cloud::CloudPendingKey) -> bool {
        failed_cloud_pending_key(state) == Some(key)
            && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::RetryCloudPending(key), None)
    }

    /// Queue delivery is not completion. Only the scoped readback settles the Settings wait.
    pub fn try_load_settings_family(&self, state: &State, request: FamilySettingsRead, language: String) -> bool {
        request.matches_state(state) && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::LoadSettingsFamily { request, language }, None)
    }

    /// Reports local queue admission only; the call actor remains authoritative for playback.
    pub fn try_set_voice_deaf(&self, call: model::voice::VoiceCallScope, desired: bool) -> bool {
        self.send_with_review(Command::VoiceScoped(call, model::voice::VoiceOp::SetDeaf(desired)), None)
    }

    pub fn try_load_profile_comments(&self, state: &State, read: social::CommentPageRead) -> bool {
        read.matches(state.comment_page_scope(), read.subject)
            && self.send_with_review(Command::LoadCommentsForVisit { read }, None)
    }

    pub fn send(&self, cmd: Command) {
        if matches!(&cmd, Command::RetryCloudPending(_) | Command::LoadSettingsFamily { .. }) { return; }
        let cmd = match cmd {
            Command::LoadStoreRecommendations { ticket } => {
                let _ = self.try_store_recs(ticket);
                return;
            }
            cmd => cmd,
        };
        if let Command::VoiceRoomJoinScoped(ticket) = &cmd {
            let _ = self.try_join_voice_room(*ticket);
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(&cmd, Command::ManualDownloadScoped(_) | Command::MoveGameReviewed(_)) { return; } // engine-owned reviewed APIs
        if matches!(&cmd, Command::DecideFriendRequest(_) | Command::SetNicknameScoped(_)) { return; }
        if matches!(&cmd, Command::CheckAppBeta(_) | Command::PeerContentSettings(_) | Command::NotificationPreferences(_) | Command::WishlistCategoryNotifications(_) | Command::PrivateApps(_) | Command::ReadChatPolicy(_) | Command::ReadTextFilterWords(_) | Command::ReadBigPictureGroup(_)) { return; } // use deliberate scoped APIs above
        if matches!(&cmd, Command::LogOut | Command::CancelLogin | Command::LoginQr | Command::LoginSaved { .. }
            | Command::LoginPassword { .. } | Command::StartOffline { .. })
            || !cfg!(all(target_os = "linux", target_arch = "aarch64")) && matches!(&cmd, Command::GoOffline)
        {
            self.voice_rooms.retire();
        }
        if matches!(&cmd, Command::LogOut | Command::CancelLogin | Command::LoginQr | Command::LoginSaved { .. }
            | Command::LoginPassword { .. } | Command::StartOffline { .. }) {
            let mut guard = self.transfer_origin.lock().unwrap_or_else(|e| e.into_inner());
            guard.observe(0, None);
            self.send_with_review(cmd, None);
            return;
        }
        if matches!(&cmd, Command::PauseDownload { .. } | Command::ResumeDownload { .. } | Command::CancelDownload { .. }) {
            let mut guard = self.transfer_origin.lock().unwrap_or_else(|e| e.into_inner());
            guard.manual(&cmd);
            self.send_with_review(cmd, None);
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(&cmd, Command::CancelReviewedDownload { .. }) {
            let mut guard = self.transfer_origin.lock().unwrap_or_else(|e| e.into_inner());
            guard.manual(&cmd);
            self.send_with_review(cmd, None);
            return;
        }
        self.send_with_review(cmd, None);
    }

    /// Sign in with a saved account during initial app startup, allowing a
    /// bounded automatic retry loop if the OS network/DNS stack is still coming up.
    pub fn auto_login_saved(&self, account: String) {
        let _ = self.try_startup_saved_login(account, true);
    }

    /// Report local queue admission for the saved-account boot wait only.
    /// A Custom client may receive ordinary LoginSaved, just as send() does.
    /// Admission is not a login result; the engine and its auth checks remain authoritative.
    pub fn try_startup_saved_login(&self, account: String, auto_connect: bool) -> bool {
        if !auto_connect {
            // Match the ordinary LoginSaved send path's retirement and ordering.
            self.voice_rooms.retire();
        }
        let mut transfer = self.transfer_origin.lock().unwrap_or_else(|e| e.into_inner());
        transfer.observe(0, None);
        let cmd = Command::LoginSaved { account };
        if !auto_connect {
            return self.send_with_review(cmd, None);
        }
        match &self.tx {
            ClientTx::Engine(tx, inbox) => {
                let mut queued = session::Queued::new(cmd, inbox);
                queued.auto_connect = true;
                tx.send(queued).is_ok()
            }
            ClientTx::Custom(tx) => tx.send(cmd).is_ok(),
        }
    }

    /// None means deliver only to the current game. Never retry as a launch.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn join_friend(&self, owner: SteamId, friend: SteamId, app_id: AppId, connect: String, install_dir: Option<PathBuf>) -> bool {
        let ClientTx::Engine(tx, inbox) = &self.tx else { return false };
        let cmd = match install_dir {
            Some(install_dir) => Command::Launch { app_id, install_dir, args: LaunchArgs::connect(connect) },
            None => Command::JoinRunningGame { app_id, friend, connect },
        };
        tx.send(session::Queued::for_friend(cmd, inbox, owner, friend)).is_ok()
    }

    /// Answer the exact report the player saw, even if newer reports are queued.
    pub fn resolve_cloud(
        &self, report: &model::CloudReport, install_dir: PathBuf, keep_local: Vec<String>,
        keep_cloud: Vec<String>, then_launch: Option<LaunchArgs>,
    ) {
        let cmd = Command::CloudSync {
            app_id: report.app_id, install_dir, mode: cloud::Mode::Sync, keep_local, keep_cloud, then_launch,
        };
        // A deserialized or synthetic report must still be treated as an
        // attempted answer, never as an unqualified "Sync now" request.
        self.send_with_review(cmd, Some(report.review.clone().unwrap_or_default()));
    }

    /// Answer a reviewed cloud conflict using an explicit [`cloud::ConflictChoice`]
    /// (including [`cloud::ConflictChoice::PerFile`]). `ConflictChoice::Cancel` is a no-op.
    pub fn resolve_cloud_choice(
        &self,
        report: &model::CloudReport,
        install_dir: PathBuf,
        choice: cloud::ConflictChoice,
        then_launch: Option<LaunchArgs>,
    ) {
        let (keep_local, keep_cloud) = match choice {
            cloud::ConflictChoice::Cancel => return,
            cloud::ConflictChoice::KeepLocal => (
                report.conflicts.iter().map(|c| c.name.clone()).collect(),
                Vec::new(),
            ),
            cloud::ConflictChoice::KeepCloud => (
                Vec::new(),
                report.conflicts.iter().map(|c| c.name.clone()).collect(),
            ),
            cloud::ConflictChoice::PerFile { keep_local, keep_cloud } => (keep_local, keep_cloud),
        };
        self.resolve_cloud(report, install_dir, keep_local, keep_cloud, then_launch);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn try_launch_selected(&self, ticket: LaunchCopyTicket, args: LaunchArgs) -> bool {
        !ticket.expired() && matches!(&self.tx, ClientTx::Engine(..))
            && self.send_with_review(Command::LaunchSelected { ticket, args }, None)
    }

    /// Called once per admitted event, immediately after the actual UI reducer.
    pub fn maybe_read_initial_family_running(&self, state: &mut State, event: &Event) {
        if matches!(&self.tx, ClientTx::Engine(..))
            && let Some(read) = family::InitialFamilyRunningRead::after_event(state, event) {
            self.send_with_review(Command::ReadInitialFamilyRunning(read), None);
        }
    }

    /// Deliberate read-only family occupancy request, not a launch permission.
    pub fn try_recheck_family_copies(&self, offer: family::FamilyRecheckOffer)
        -> Option<(family::FamilyRecheckLease, tokio::sync::oneshot::Receiver<family::FamilyRecheckResult>)> {
        if !matches!(&self.tx, ClientTx::Engine(..)) { return None; }
        let (request, lease, received) = family::FamilyRecheckRequest::new(offer);
        self.send_with_review(Command::RecheckFamilyCopies(request), None).then_some((lease, received))
    }

    pub fn try_read_properties_quota(&self, ticket: cloud::PropertiesQuotaTicket) -> bool {
        self.send_with_review(Command::ReadPropertiesQuota(ticket), None)
    }

    pub fn try_check_cloud_copy(&self, source: CloudReportSource) -> Option<u64> {
        if !matches!(&self.tx, ClientTx::Engine(..)) { return None; }
        let request = next_cloud_copy_request();
        (request != 0 && self.send_with_review(Command::CheckCloudCopy { source, request }, None))
            .then_some(request)
    }

    pub fn try_check_held_cloud_copy(&self, source: CloudReportSource, scope: LaunchScope,
        report: &model::CloudReport) -> Option<u64> {
        if !matches!(&self.tx, ClientTx::Engine(..)) { return None; }
        let (command, request) = held_cloud_copy_command(source, scope, report)?;
        self.send_with_review(command, None).then_some(request)
    }

    /// Call from the explicit current-config preview action, with that UI's
    /// witnessed account/LaunchEpoch and the exact connected controller's
    /// Steam serial/type, not a name, SDL identifier, or guessed default.
    pub fn try_inspect_current_controller_config(&self, owner: SteamId, epoch: u64, key: LayoutRequest,
        steam_serial: String, steam_controller_type: i32)
        -> Option<tokio::sync::oneshot::Receiver<CurrentControllerPreviewResult>>
    {
        if !matches!(&self.tx, ClientTx::Engine(..)) { return None; }
        let (lookup, receipt) = CurrentControllerLookup::begin(owner, epoch, key, steam_serial, steam_controller_type)?;
        if !self.current_controller.install(&lookup) { return None; }
        self.send_with_review(Command::InspectCurrentControllerConfig { lookup }, None).then_some(receipt)
    }

    /// Explicit "preview current cloud configuration" only. Keep the returned
    /// visit for this menu, call visit.poll(state, key, serial, ty) while shown,
    /// and drop it on Back or when the hardware changes. No enumeration, apply
    /// or write is performed. Starting again never reuses the prior readout.
    pub fn open_current_controller_preview(&self, state: &State, key: LayoutRequest, serial: String, ty: i32)
        -> Result<CurrentControllerVisit, CurrentReadError> {
        if !matches!(&self.tx, ClientTx::Engine(..)) { return Err(CurrentReadError::Offline); }
        let (owner, epoch) = CurrentControllerVisit::scope(state)?;
        if key.account != model::account_id(owner) { return Err(CurrentReadError::WrongOwner); }
        let (lookup, visit) = CurrentControllerLookup::begin_visit(owner, epoch, key, serial, ty)
            .ok_or(CurrentReadError::WrongTarget)?;
        if !self.current_controller.install(&lookup) { return Err(CurrentReadError::Revoked); }
        if !self.send_with_review(Command::InspectCurrentControllerConfig { lookup }, None) {
            return Err(CurrentReadError::Transport);
        }
        Ok(visit)
    }

    fn send_with_review(&self, mut cmd: Command, review: Option<Arc<()>>) -> bool {
        match &mut cmd {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::LaunchSelected { ticket, args } => {
                args.generation = self.generations.lock().unwrap_or_else(|e| e.into_inner()).grant(ticket.app_id());
            }
            Command::Launch { app_id, args, .. } | Command::LaunchWithoutCloud { app_id, args, .. }
                | Command::CloudSync { app_id, then_launch: Some(args), .. } => {
                args.generation = self.generations.lock().unwrap_or_else(|e| e.into_inner()).grant(*app_id);
            }
            Command::ReviewCloudChoice { ticket, then_launch: Some(args), .. } => {
                args.generation = self.generations.lock().unwrap_or_else(|e| e.into_inner()).grant(ticket.app_id());
            }
            _ => {}
        }
        match &self.tx {
            ClientTx::Engine(tx, inbox) => {
                let legacy = matches!(&cmd, Command::GoOnline | Command::GoOffline);
                let mut queued = session::Queued::new(cmd, inbox);
                if legacy {
                    let origin = *self.legacy_link_origin.lock().unwrap_or_else(|e| e.into_inner());
                    // Native legacy UI actions cannot acquire a later actor
                    // identity or retire voice before the actor's admission.
                    if cfg!(all(target_os = "linux", target_arch = "aarch64")) && origin.is_none() {
                        return false;
                    }
                    queued.stamp_legacy_link(origin);
                }
                queued.cloud_review = review;
                tx.send(queued).is_ok()
            }
            ClientTx::Custom(tx) => tx.send(cmd).is_ok(),
        }
    }
}

#[cfg(test)]
#[test]
fn shader_skip_requires_engine_queue_admission() {
    let ticket = ShaderPreparationTicket { scope: LaunchScope { owner: 7, login_epoch: 9,
        app_id: 42, turn: 11, phase: LaunchPhase::Spawn }, worker: 5, connection: 2,
        canonical_copy: std::path::PathBuf::from("synthetic-copy") };
    let (custom_tx, mut custom_rx) = mpsc::unbounded_channel();
    let custom = Client::from_sender(custom_tx);
    assert!(!custom.try_skip_shader_compile(ticket.clone()));
    assert!(matches!(custom_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let engine = Client { tx: ClientTx::Engine(tx, session::CloudInbox::default()), ..custom };
    assert!(engine.try_skip_shader_compile(ticket.clone()));
    let queued = rx.try_recv().unwrap();
    assert!(matches!(queued.transfer_parts().0, Command::SkipShaderCompileScoped { ticket: sent } if sent == &ticket));
    assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    drop(rx);
    assert!(!engine.try_skip_shader_compile(ticket));
}

#[cfg(test)]
#[test]
fn w52_group_board_explicit_client_engine_only_and_no_generic_send() {
    use session::group_board::{GroupBoardVisit,LocalAccess,LocalGate,BoardStatus};
    use hub::big_picture_topics::{Language,Read};
    let owner=76_561_198_000_074_217;
    let mut s=State::default();
    s.apply(&Event::ConnectingScoped{attempt:8});
    s.apply(&Event::LoggedIn{steam_id:owner,account:"synthetic".into()});
    s.apply(&Event::LaunchEpoch{owner,epoch:3});
    s.apply(&Event::Link(Link::Online));
    let access=LocalAccess{normal_visible_entry:LocalGate::Clear,family:LocalGate::Clear,pin:LocalGate::Clear,
        oobe:LocalGate::Clear,kiosk:LocalGate::Clear,remote_lock:LocalGate::Clear};
    let read=Read::root(Language::from_steam("english").unwrap());
    let (custom_tx,mut custom_rx)=mpsc::unbounded_channel();
    let custom=Client::from_sender(custom_tx);
    let mut custom_visit=GroupBoardVisit::new(&s,1,access).unwrap();
    assert!(!custom.try_read_big_picture_group(&s,&mut custom_visit,1,read,access,||{}));
    assert!(matches!(custom_visit.poll(&s,1,read,access),BoardStatus::Failed(_)));
    assert!(matches!(custom_rx.try_recv(),Err(mpsc::error::TryRecvError::Empty)));
    let (tx,mut rx)=mpsc::unbounded_channel();
    let engine=Client{tx:ClientTx::Engine(tx,session::CloudInbox::default()),..custom};
    let mut generic=GroupBoardVisit::new(&s,2,access).unwrap();
    let req=generic.begin(&s,2,read,access,Arc::new(||{})).unwrap();
    engine.send(Command::ReadBigPictureGroup(req));
    assert!(matches!(rx.try_recv(),Err(mpsc::error::TryRecvError::Empty)));
    generic.revoke();
    let mut real=GroupBoardVisit::new(&s,3,access).unwrap();
    assert!(engine.try_read_big_picture_group(&s,&mut real,3,read,access,||{}));
    assert!(!engine.try_read_big_picture_group(&s,&mut real,3,read,access,||{}));
    let item=rx.try_recv().unwrap();
    assert!(matches!(item.transfer_parts().0,Command::ReadBigPictureGroup(_)));
    assert!(matches!(rx.try_recv(),Err(mpsc::error::TryRecvError::Empty)));
    assert!(matches!(real.poll(&s,3,read,access),BoardStatus::Pending));
    real.revoke();
    rx.close();
    let mut failed=GroupBoardVisit::new(&s,4,access).unwrap();
    assert!(!engine.try_read_big_picture_group(&s,&mut failed,4,read,access,||{}));
    assert!(matches!(failed.poll(&s,4,read,access),BoardStatus::Failed(_)));
}

#[cfg(test)]
#[test]
fn w52_current_session_ui_uses_only_its_private_command_and_stamped_visit() {
    // Queue the production command into memory, without starting a CM or actor.
    let (custom_tx, mut custom_rx) = mpsc::unbounded_channel();
    let custom = Client::from_sender(custom_tx);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let client = Client { tx: ClientTx::Engine(tx, session::CloudInbox::default()), ..custom.clone() };
    let owner = model::account_to_steam_id(7);
    let key = LayoutRequest { account: 7, app_id: 41, request_id: 6 };
    let mut state = State::default();
    state.apply(&Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
    state.apply(&Event::LaunchEpoch { owner, epoch: 13 });
    state.apply(&Event::Link(Link::Online));
    assert!(matches!(custom.open_current_controller_preview(&state, key, "fixture".into(), 2), Err(CurrentReadError::Offline)));
    assert!(matches!(custom_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    let mut view = client.open_current_controller_preview(&state, key, "fixture".into(), 2).unwrap();
    let queued = rx.try_recv().unwrap();
    let Command::InspectCurrentControllerConfig { lookup } = queued.transfer_parts().0 else { panic!("not a current-preview query") };
    lookup.take_reply().unwrap().finish(Err(CurrentReadError::Duplicate));
    assert!(matches!(view.poll(&state, key, "fixture", 2), CurrentControllerStatus::Failed(CurrentReadError::Duplicate)));
    // Same visible SteamId, same numeric epoch until the new LaunchEpoch arrives.
    state.apply(&Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
    assert!(matches!(view.poll(&state, key, "fixture", 2), CurrentControllerStatus::Failed(CurrentReadError::Revoked)));
    assert!(matches!(client.open_current_controller_preview(&state, key, "fixture".into(), 2), Err(CurrentReadError::Revoked)));
    assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Net(#[from] net::Error),
    #[error(transparent)]
    Auth(#[from] auth::Error),
    #[error("{0}")]
    Other(String),
}

// Setters publish their new value before advancing this revision. The desktop
// reads the revision before copying preferences, so concurrent writes get
// picked up again on its next pass.
static PREFERENCES_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn preferences_revision() -> u64 {
    PREFERENCES_REVISION.load(std::sync::atomic::Ordering::Acquire)
}

fn preferences_changed() {
    PREFERENCES_REVISION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

mod detail_social;
pub use detail_social::DetailNewsRead;

#[cfg(test)]
mod w13_explicit_admission_tests {
    use super::*;

    #[test]
    fn w52_integrity_transport_admission_preserves_request_ticket_and_definite_rejection() {
        let ticket = w28_integrity_fixture(10, 3, 42, 7, 9);
        let request = ticket.request().clone();
        let newer = w28_integrity_fixture(10, 4, 42, 8, 10);
        let (custom_tx, mut custom_rx) = mpsc::unbounded_channel();
        let custom = Client::from_sender(custom_tx);
        assert!(!custom.try_enqueue_verify_scoped(request.clone()));
        assert!(!custom.try_enqueue_cancel_verify_scoped(ticket.clone()));
        assert!(matches!(custom_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

        // Real engine transport, but no actor/CM or local storage operation.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let engine = Client { tx: ClientTx::Engine(tx, session::CloudInbox::default()), ..custom };
        assert!(engine.try_enqueue_verify_scoped(request.clone()));
        let queued = rx.try_recv().unwrap();
        assert!(matches!(queued.transfer_parts().0,
            Command::VerifyGameScoped { request: sent } if sent == &request));
        assert!(engine.try_enqueue_cancel_verify_scoped(ticket.clone()));
        let queued = rx.try_recv().unwrap();
        assert!(matches!(queued.transfer_parts().0,
            Command::CancelVerifyScoped { ticket: sent } if sent == &ticket));
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        // Neither transport result is an actor admission/terminal event, or
        // a permit to silently rebind a request to the next login/worker.
        let state = State::default();
        assert!(state.integrity_verifies.is_empty());
        rx.close();
        assert!(!engine.try_enqueue_verify_scoped(newer.request().clone()));
        assert!(!engine.try_enqueue_cancel_verify_scoped(newer));
        assert!(rx.try_recv().is_err());
    }

    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_move_transport_pending_blocks_second_review_until_scoped_admission() {
        use MoveAdmissionView::*;
        use MoveAdmissionDenial as Denial;
        // Discovery identities are all synthetic; no mount lookup, filesystem,
        // live actor, transfer or account is used by this delayed transport.
        fn volume(root: &str, mount: u64) -> local::odin_storage::LibraryId {
            serde_json::from_value(serde_json::json!({"root":root,"canonical":root,"boot":"fixture-boot",
                "mount":mount,"unique_mount":mount,"mount_point":"/fixture","device":mount,
                "root_inode":1,"apps_inode":2,"apps_device":mount})).unwrap()
        }
        let source="/fixture/source";
        let game = model::InstalledGame { app_id: 42, name: "Fixture".into(), library: source.into(),
            install_dir: "/fixture/source/steamapps/common/fixture".into(),
            size_on_disk: 32, last_updated: Some(1), last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed };
        let choose = |target: &str, mount| odin_storage::Selection::selected(
            volume(source, 10), volume(target, mount)).unwrap();
        let a = choose("/fixture/target-a", 20);
        let b = choose("/fixture/target-b", 30);
        let (custom_tx, _custom_rx) = mpsc::unbounded_channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client { tx: ClientTx::Engine(tx, session::CloudInbox::default()),
            ..Client::from_sender(custom_tx) };
        let mut state = State::default();
        state.steam_id = 10;
        state.launch_epoch = 3;
        state.phase = state::Phase::LoggedIn;
        state.account = "fixture".into();
        client.observe_recovery_state(&state);
        let submit = |client: &Client, state: &State, game: &model::InstalledGame, s: &odin_storage::Selection|
            client.try_enqueue_reviewed_move_scoped(state,game.clone(), s.destination_requested().into(), s.clone());
        let observe = |client: &Client, state: &State, g: &model::InstalledGame, s: &odin_storage::Selection|
            client.reviewed_move_admission_with(state,g, |request| &request.selection == s);
        let unwrap_request = |queued: session::Queued| {
            let Command::MoveGameReviewed(request) = queued.transfer_parts().0 else { panic!("not scoped move"); };
            request.clone()
        };

        assert_eq!(observe(&client,&state,&game,&a), Clear); // cancelled unsubmitted review
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        assert!(submit(&client,&state,&game,&a));
        // A reopened Properties view/client clone must not send the same or a
        // new selection while the original is still held in the receiver.
        let reopened = client.clone();
        assert_eq!(observe(&reopened,&state,&game,&a), Waiting);
        assert!(!submit(&reopened,&state,&game,&a));
        assert!(!submit(&reopened,&state,&game,&b));
        let changed_mount = choose("/fixture/target-a", 99);
        assert_eq!(observe(&reopened,&state,&game,&changed_mount), OtherSource);
        assert!(!submit(&reopened,&state,&game,&changed_mount));
        let mut other_source = game.clone();
        other_source.install_dir = "/fixture/source/steamapps/common/other".into();
        assert_eq!(observe(&client,&state,&other_source,&a), OtherSource);
        assert!(!submit(&client,&state,&other_source,&b));
        assert!(state.move_status(game.app_id).is_none());

        let original = unwrap_request(rx.try_recv().unwrap());
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        assert!(original.claim());
        assert!(!original.claim());
        // In-memory exact explicit rejection releases only this request.
        original.reject(Denial::FileBusy);
        assert_eq!(observe(&client,&state,&game,&a), Rejected(Denial::FileBusy));
        assert_eq!(observe(&client,&state,&game,&b), Clear);
        assert_eq!(observe(&client,&state,&other_source,&a), Clear);
        let mut other_app = game.clone();
        other_app.app_id = 43;
        assert_eq!(observe(&client,&state,&other_app,&a), Clear);

        assert!(submit(&client,&state,&game,&b)); // deliberate new reviewed action
        let second = unwrap_request(rx.try_recv().unwrap());
        original.reject(Denial::Unavailable); // old request cannot reject the successor
        assert_eq!(observe(&client,&state,&game,&b), Waiting);
        assert!(second.claim());
        let unrelated = odin_storage::MoveTicket::new(10,3,42,1,a.clone(),&game);
        let actual = odin_storage::MoveTicket::new(10,3,42,2,b.clone(),&game);
        let wrong_login = odin_storage::MoveTicket::new(10,4,42,3,b.clone(),&game);
        let wrong_app = odin_storage::MoveTicket::new(10,3,43,3,b.clone(),&other_app);
        for wrong in [&unrelated, &wrong_login, &wrong_app] { assert!(!second.accept(wrong)); }
        assert!(second.accept(&actual));
        assert!(!second.accept(&actual));
        second.reject(Denial::Unavailable); // acceptance cannot be rolled back by a denial

        let progress = local::manage::Progress::default();
        state.apply(&Event::MoveAccepted(odin_storage::MoveSnapshot::read(unrelated,&progress)));
        assert_eq!(observe(&client,&state,&game,&b), Waiting); // only exact actor ticket consumes
        state.apply(&Event::MoveAccepted(odin_storage::MoveSnapshot::read(actual.clone(),&progress)));
        assert_eq!(observe(&client,&state,&game,&b), Clear);
        assert_eq!(state.move_status(game.app_id).unwrap().ticket, actual);
        assert!(!submit(&client,&state,&game,&a)); // established live worker still owns files
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

        // New login cannot see/release the old request and a late old State
        // cannot retire a new generation's pending entry.
        let mut current = State::default();
        current.steam_id = 10;
        current.launch_epoch = 4;
        current.phase = state::Phase::LoggedIn;
        current.account = "fixture".into();
        client.observe_recovery_state(&current);
        assert_eq!(observe(&client,&current,&game,&a), Clear);
        assert!(submit(&client,&current,&game,&a));
        let third = unwrap_request(rx.try_recv().unwrap());
        assert_eq!(observe(&client,&state,&game,&b), Clear);
        assert!(!submit(&client,&state,&game,&b));
        assert_eq!(observe(&client,&current,&game,&a), Waiting);
        // Drop an uncertain receiver/request clone. No automatic retry and no
        // synthetic move begins even on the same exact reviewed selection.
        drop(third);
        rx.close();
        assert!(!submit(&client,&current,&game,&a));
        assert_eq!(observe(&client,&current,&game,&a), Waiting);
        assert!(current.move_status(game.app_id).is_none());
        let mut after = State::default();
        after.steam_id = 10;
        after.launch_epoch = 5;
        after.phase = state::Phase::LoggedIn;
        after.account = "fixture".into();
        assert!(!submit(&client,&after,&game,&a)); // first transport failure
        assert_eq!(observe(&client,&after,&game,&a), Clear);
    }



    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w34_reviewed_move_enqueue_is_not_actor_acceptance() {
        let ticket = session::ui_w18_move_fixture(9, 3);
        let game = model::InstalledGame {
            app_id: ticket.app(), name: "Fixture".into(),
            library: ticket.source_library().into(), install_dir: ticket.source_path().into(),
            size_on_disk: 32, last_updated: Some(1), last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: model::InstallState::Installed,
        };
        assert!(ticket.matches_source(&game));
        let dest = ticket.selection().destination_requested().to_owned();
        let selection = ticket.selection().clone();

        let (custom_tx, mut custom_rx) = mpsc::unbounded_channel();
        let custom = Client::from_sender(custom_tx);
        assert!(!custom.try_enqueue_reviewed_move(game.clone(), dest.clone(), selection.clone()));
        assert!(!custom.try_enqueue_cancel_move_scoped(ticket.clone()));
        assert!(matches!(custom_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        // The unrelated ordinary send keeps its existing behavior.
        custom.send(Command::MoveGame { game: game.clone(), dest_library: dest.clone(), selection: Ok(selection.clone()) });
        assert!(matches!(custom_rx.try_recv(), Ok(Command::MoveGame {
            game: forwarded, dest_library, selection: Ok(forwarded_selection),
        }) if ticket.matches_source(&forwarded) && dest_library == dest && forwarded_selection == selection));

        // Real transport type with an in-memory receiver only. No actor or worker is started.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let engine = Client { tx: ClientTx::Engine(tx, session::CloudInbox::default()), ..custom };
        let mut state = State::default();
        state.steam_id = ticket.owner();
        state.launch_epoch = ticket.login_epoch();
        state.phase = state::Phase::LoggedIn;
        assert!(engine.try_enqueue_reviewed_move(game.clone(), dest.clone(), selection.clone()));
        assert!(rx.try_recv().is_ok());
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        assert!(state.move_status(ticket.app()).is_none());

        let progress = local::manage::Progress::default();
        let snapshot = odin_storage::MoveSnapshot::read(ticket.clone(), &progress);
        state.apply(&Event::MoveProgressScoped(snapshot.clone()));
        assert!(state.move_status(ticket.app()).is_none());
        let stale = session::ui_w18_move_fixture(8, 2);
        state.apply(&Event::MoveAccepted(odin_storage::MoveSnapshot::read(stale, &progress)));
        assert!(state.move_status(ticket.app()).is_none());
        let wrong_owner = odin_storage::MoveTicket::new(
            ticket.owner() + 1, ticket.login_epoch(), ticket.app(), ticket.job(), selection.clone(), &game,
        );
        state.apply(&Event::MoveAccepted(odin_storage::MoveSnapshot::read(wrong_owner, &progress)));
        assert!(state.move_status(ticket.app()).is_none());
        state.apply(&Event::MoveAccepted(snapshot));
        assert_eq!(state.move_status(ticket.app()).unwrap().ticket, ticket);
        let reviewed_phase = state.move_status(ticket.app()).unwrap().phase;
        assert!(engine.try_enqueue_cancel_move_scoped(ticket.clone()));
        let queued = rx.try_recv().unwrap();
        assert!(matches!(queued.transfer_parts().0, Command::CancelMoveScoped { ticket: sent } if sent == &ticket));
        // Queue success alone changes no worker phase.
        assert_eq!(state.move_status(ticket.app()).unwrap().phase, reviewed_phase);
        assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

        rx.close();
        assert!(!engine.try_enqueue_cancel_move_scoped(ticket));
        assert!(!engine.try_enqueue_reviewed_move(game, dest, selection));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w33_store_recs_admission_reports_only_real_channel_enqueue() {
        let (custom_tx, mut custom_rx) = mpsc::unbounded_channel();
        let custom = Client::from_sender(custom_tx);
        let ticket = store_recs::StoreRecsTicket::new(41, 2, "french");
        assert!(!custom.try_store_recs(ticket.clone()));
        custom.send(Command::LoadStoreRecommendations { ticket: ticket.clone() });
        assert!(custom_rx.try_recv().is_err());

        // In-memory engine channel, not a spawned worker. No external request.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let real = Client { tx: ClientTx::Engine(tx, session::CloudInbox::default()), ..custom };
        let bad = store_recs::StoreRecsTicket { attempt: 0, ..ticket.clone() };
        assert!(!real.try_store_recs(bad));
        assert!(rx.try_recv().is_err());
        assert!(real.try_store_recs(ticket.clone()));
        assert!(rx.try_recv().is_ok());
        real.send(Command::LoadStoreRecommendations { ticket: ticket.clone() });
        assert!(rx.try_recv().is_ok());
        drop(rx);
        assert!(!real.try_store_recs(ticket));
    }
    #[test]
    fn w13_beta_and_room_admission_reject_custom_channels_without_dispatch() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        assert!(client.try_check_app_beta(7, 11, 42, 3, "synthetic".into()).is_none());
        assert!(client.try_go_online(GoOnlineTicket { operation: 1, owner: 7, transport: 11 }, || {}).is_none());
        assert!(client.try_post_status(7, 11, None, "english".into(), "fixture".into(), || {}).is_none());
        let scope = model::voice::VoiceSessionScope { account: 7, epoch: 11 };
        assert!(client.voice_room_ticket(scope, 2, 3).is_none());
        assert!(!client.try_join_voice_room(model::voice::VoiceRoomTicket {
            session: scope, group: 2, room: 3, lease: 4,
        }));
        assert!(rx.try_recv().is_err());
    }
}


#[cfg(test)]
mod w53_runtime_preparation_receipt_tests {
    use super::*;
    use LaunchPreparationStage::{RuntimePreparing, RuntimePreparationEnded};

    #[test]
    fn same_copy_proton_runtime_readback_retires_without_reviving_on_next_turn() {
        let mut state = state::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 2 });
        let scope = LaunchScope { owner: 7, login_epoch: 2, app_id: 42, turn: 3,
            phase: LaunchPhase::Cloud };
        state.apply(&Event::LaunchScoped { scope, outcome: LaunchOutcome::Begun });
        let a = std::path::PathBuf::from("/fixture/copy-a");
        let b = std::path::PathBuf::from("/fixture/copy-b");
        let ticket = ShaderPreparationTicket { scope: LaunchScope { phase: LaunchPhase::Spawn,
            ..scope }, worker: 9, connection: 4, canonical_copy: a.clone() };
        let receipt = |stage, sequence| Event::LaunchPreparation(LaunchPreparationReceipt {
            ticket: ticket.clone(), stage, skip: None, selected_dir: a.clone(), sequence,
        });
        state.apply(&receipt(RuntimePreparing, 1));
        let observed = state.launch_preparation_for(42, &a).unwrap();
        assert_eq!(observed.stage, RuntimePreparing);
        assert!(observed.skip.is_none());
        assert!(state.launch_preparation_for(42, &b).is_none());
        assert!(state.launch_preparation_for(99, &a).is_none());
        state.apply(&receipt(RuntimePreparationEnded, 2));
        state.apply(&receipt(RuntimePreparing, 1));
        assert_eq!(state.launch_preparation_for(42, &a).unwrap().stage, RuntimePreparationEnded);
        let next = LaunchScope { turn: 4, phase: LaunchPhase::Prepare, ..scope };
        state.apply(&Event::LaunchScoped { scope: next, outcome: LaunchOutcome::Begun });
        state.apply(&receipt(RuntimePreparing, 3));
        assert!(state.launch_preparation_for(42, &a).is_none());
    }
}
