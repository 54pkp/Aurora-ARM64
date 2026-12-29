//! Big Picture: a fullscreen mode for the TV, driven by a controller or the
//! keyboard. It shows the same library, store, downloads and friends as the
//! normal window, and uses the Library's and Store's own logic for playing,
//! installing and loading, so the two never disagree.
//!
//! Controls: D-pad/stick or arrows move, A/Enter selects, B/Esc goes back,
//! LB/RB (Q/E, PageUp/PageDown, Tab) switch tabs, Start (M/F1) opens the
//! menu; in the Steam skin, pressing Guide again closes the launcher drawer.

pub(crate) mod activate_product;
mod chat_drafts;
pub(crate) mod cloud_conflict;
pub(crate) mod color_pass;
pub(crate) mod focus;
pub(crate) mod frame_pacer;
pub(crate) mod focus_arbitrator;
pub(crate) mod handoff;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod collections;
pub(crate) mod game_language;
pub(crate) mod gap8;
mod identity;
pub(crate) mod input;
mod level_hud;
pub mod login;
mod manage;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod slot;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn needs_copy_picker(ctx: &egui::Context, app: &SteamApp, id: AppId) -> bool {
    slot::needs_picker(ctx, app, id)
}
mod magnifier;
mod menu;
pub(crate) mod nav_sound;
pub(crate) mod remote_play;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod odin;
mod osk;
#[cfg(any(test, target_os = "linux"))]
mod osk_draft_text;
pub(crate) mod osk_prefs;
#[cfg(any(test, target_os = "linux"))]
pub(crate) mod web_input;
mod paint;
mod qa_cover;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod qa_download;
pub(crate) use steam_skin_switch::is_steam_skin_ctx;
pub(crate) use paint::is_reduced_motion_ctx;
pub(crate) mod perf_hud_layout;
pub(crate) mod pin_modal;
mod pinyin;
mod profile;
pub(crate) mod quick_access;
mod screens;
pub(crate) use screens::library_search::Query as LibraryQuery;
pub(crate) mod search_rank;
pub(super) mod soundtrack;
mod settings;
mod screen_saver;
pub(crate) mod startup_movie;
pub(crate) use settings::FamilyReceiptStamp;
mod shortcuts;
pub(crate) mod steam_skin;
pub(crate) mod steam_skin_modals;
pub(crate) mod steam_skin_panels;
pub(crate) mod steam_skin_switch;
pub(crate) mod steam_skin_views;
pub(crate) mod steam_ui;
pub(crate) mod steam_skin_overlay;
pub(crate) mod steam_skin_settings;
pub(crate) mod steam_skin_osk;
pub(crate) mod steam_skin_controller;
pub(crate) mod steam_skin_store_extra;
pub(crate) mod startup_scheduler;
pub(crate) mod system;
#[cfg(test)]
pub(crate) mod test_ui;
pub(crate) mod ui_motion;

use crate::app::SteamApp;
use egui::{Align2, Color32, Id, Rect, Ui, pos2, vec2};
use extensions::Action;
use focus::{Dir, Focus, Place, Scroller, since};
use i18n::t;
pub use input::ButtonHintMode;
use input::{Device, PadEvent, Press};
use model::{AppId, ChatRoomId, GroupChatId, SteamId};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::time::Instant;
use steam_ui::chrome::{top_avatar_id, top_bell_id, top_download_id, top_search_id, top_settings_id};
use ui::{Theme, icons, widgets as w};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Tab {
    #[default]
    Home,
    Library,
    Store,
    Downloads,
    Friends,
}

const TABS: [Tab; 5] = [Tab::Home, Tab::Library, Tab::Store, Tab::Downloads, Tab::Friends];

#[cfg(test)]
mod w21_download_and_settings_repaint_tests {
    use super::*;
    use model::{DownloadPhase, DownloadStatus};
    use std::time::Duration;

    fn row(app: AppId, phase: DownloadPhase, paused: bool) -> DownloadStatus {
        DownloadStatus { app_id: app, phase, paused, ..Default::default() }
    }

    // Advance only this source's clock: other periodic reasons and event wake
    // are intentionally outside its count, and no clock sleeps are involved.
    fn fake_minute(
        state: &client::State, worker: W21DownloadWorker, consumer: W21DownloadPaintConsumer,
    ) -> usize {
        let mut at = Duration::ZERO;
        let mut renewals = 0;
        while at < Duration::from_secs(60) {
            let Some(delay) = w21_transfer_repaint_after(state, worker, consumer) else { break; };
            assert_eq!(delay, Duration::from_millis(500));
            renewals += 1;
            at += delay;
        }
        renewals
    }

    #[test]
    fn w21_transfer_timer_is_zero_for_idle_queue_pause_and_terminal_rows() {
        let mut s = client::State::default();
        s.link = client::Link::Online;
        s.download_queue.push(11);
        s.downloads.insert(11, row(11, DownloadPhase::Queued, false));
        for tab in [Tab::Home, Tab::Library] {
            let consumer = W21DownloadPaintConsumer::from_draw(&Page::Tab(tab), true, true);
            assert_eq!(fake_minute(&s, W21DownloadWorker::Tracked(None), consumer), 0);
            let owner = W21DownloadWorker::Tracked(Some((11, 21)));
            for (phase, paused) in [
                (DownloadPhase::Queued, false), (DownloadPhase::Downloading, true),
                (DownloadPhase::Done, false), (DownloadPhase::Failed, false),
            ] {
                s.downloads.insert(11, row(11, phase, paused));
                assert_eq!(fake_minute(&s, owner, consumer), 0);
            }
            s.downloads.get_mut(&11).unwrap().phase = DownloadPhase::Downloading;
            s.downloads.get_mut(&11).unwrap().error = Some("synthetic failure".into());
            assert_eq!(fake_minute(&s, owner, consumer), 0);
            s.downloads.insert(11, row(11, DownloadPhase::Queued, false));
        }
    }

    #[test]
    fn w21_transfer_timer_tracks_visible_current_worker_even_at_zero_network_rate() {
        let mut s = client::State::default();
        s.link = client::Link::Online;
        let consumer = W21DownloadPaintConsumer::from_draw(&Page::Tab(Tab::Home), true, true);
        let first = W21DownloadWorker::Tracked(Some((11, 21)));
        let next = W21DownloadWorker::Tracked(Some((12, 22)));
        s.downloads.insert(11, row(11, DownloadPhase::Downloading, true));
        assert_eq!(fake_minute(&s, first, consumer), 0);
        let transfer = s.downloads.get_mut(&11).unwrap();
        transfer.paused = false;
        transfer.disk_done = 48;
        transfer.disk_total = 96;
        assert_eq!(transfer.speed, 0);
        assert_eq!(fake_minute(&s, first, consumer), 120);
        assert_eq!(fake_minute(&s, next, consumer), 0); // old AppId is not the active lease
        assert_eq!(fake_minute(&s, first, W21DownloadPaintConsumer::default()), 0);
        assert_eq!(fake_minute(&s, first, W21DownloadPaintConsumer { game: Some(12), ..Default::default() }), 0);
        let mut new = row(12, DownloadPhase::Preparing, false);
        s.downloads.insert(12, new.clone());
        assert_eq!(fake_minute(&s, next, consumer), 120);
        s.link = client::Link::Offline;
        assert!(!s.online());
        assert_eq!(fake_minute(&s, first, consumer), 0); // offline download waiting
        assert_eq!(fake_minute(&s, next, consumer), 0); // offline preparation waiting
        for phase in [DownloadPhase::Checking, DownloadPhase::Finishing] {
            new.phase = phase;
            s.downloads.insert(12, new.clone());
            assert_eq!(fake_minute(&s, next, consumer), 120); // local work
        }
        s.downloads.insert(12, row(12, DownloadPhase::Done, false));
        assert_eq!(fake_minute(&s, next, consumer), 0);
    }

    #[test]
    fn w21_transfer_timer_preserves_independent_verify_and_file_ops() {
        let mut s = client::State::default();
        let worker = W21DownloadWorker::Tracked(None);
        let consumer = W21DownloadPaintConsumer::from_draw(&Page::GameManage(7), false, true);
        s.downloads.insert(7, row(7, DownloadPhase::Verifying, false));
        assert_eq!(fake_minute(&s, worker, consumer), 120);
        s.downloads.clear(); // production retires VerifyFinished independently
        for backup in [false, true] {
            let progress = client::state::TransferProgress { done_bytes: 4, total_bytes: 8 };
            if backup { s.backing_up.insert(7, progress); } else { s.moving.insert(7, progress); }
            assert_eq!(fake_minute(&s, worker, consumer), 120);
            s.backing_up.clear();
            s.moving.clear();
            assert_eq!(fake_minute(&s, worker, consumer), 0);
        }
    }

    #[test]
    fn w21_settings_body_confirm_consumes_fresh_stamp_at_most_once() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let key = Id::unique("w21-settings-body-confirm");
            let stamp = (ctx.viewport_id(), ctx.cumulative_pass_nr());
            assert!(!w21_take_settings_body_confirm(ctx));
            ctx.data_mut(|data| data.insert_temp(key, (stamp.0, stamp.1.wrapping_add(1))));
            assert!(!w21_take_settings_body_confirm(ctx));
            ctx.data_mut(|data| data.insert_temp(key, stamp));
            assert!(w21_take_settings_body_confirm(ctx));
            assert!(!w21_take_settings_body_confirm(ctx));
        }).textures_delta.clear();
    }
}

/// Default Steam Game Mode top header background opacity on non-hero pages (`sp.css` 90%).
pub(crate) const DEFAULT_HEADER_BG_OPACITY: f32 = 0.90;

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Home => t!("Home"),
            Tab::Library => t!("Library"),
            Tab::Store => t!("Store"),
            Tab::Downloads => t!("Downloads"),
            Tab::Friends => t!("Friends"),
        }
    }
    fn index(self) -> usize {
        TABS.iter().position(|x| *x == self).unwrap_or(0)
    }
}

/// A screen: a tab, or something opened on top of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ChatTarget {
    Friend(SteamId),
    Group(GroupChatId, ChatRoomId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MarketTab {
    BuyOrders,
    History,
    Listings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StoreHandoff {
    CartCheckout,
    RedeemCode,
    StoreAppPurchase(AppId),
    StoreAppGift(AppId),
}

impl StoreHandoff {
    fn product_source(self) -> Option<(AppId, Id)> {
        match self {
            Self::StoreAppPurchase(id) => Some((id, Id::unique(("bp-sa-main", id)))),
            Self::StoreAppGift(id) => Some((id, Id::unique(("bp-sa-gift", id)))),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Page {
    Tab(Tab),
    Game(AppId),
    GameManage(AppId),
    GameLanguage(AppId),
    HiddenGames(SteamId),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    LocalCollections(SteamId, AppId),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    DeviceCollections(SteamId, Option<usize>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Workshop(SteamId, AppId, Option<u64>),
    LanguageUpdate(game_language::Update),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    CancelDownload(screens::download_queue::Review),
    Controller(AppId),
    ControllerCalibration(SteamId, AppId),
    Notifications,
    #[cfg(target_os = "linux")]
    Compatibility(AppId),
    StoreApp(AppId),
    DiscoveryQueue(usize),
    Cart,
    Wishlist,
    Market(MarketTab),
    Review(AppId, String),
    News(AppId, usize),
    Search,
    /// Screenshots of a store page, at one of them.
    Shots(AppId, usize),
    #[cfg(target_os = "linux")]
    Media(AppId),
    Settings,
    /// A friend: message, join, invite, profile.
    Friend(SteamId),
    /// Native Big Picture profile pages (your own or another user's).
    Profile(SteamId),
    ProfileGames(SteamId),
    ProfileBadges(SteamId),
    ProfileCards(SteamId, AppId, bool),
    ProfileReviews(SteamId),
    ProfileGroups(SteamId),
    ProfileEdit,
    /// A conversation with a friend.
    Group(GroupChatId),
    Chat(ChatTarget),
    /// Private, authenticated voice-control page. Navigation does not initiate a call.
    Voice(model::voice::VoiceSessionScope, steam_ui::VoiceRoute),
    Support(SteamId, Option<AppId>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Broadcasts(SteamId, Option<u64>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    CommunityNews(SteamId, screens::community_news::View),
    Embedded(String, Option<String>),
    /// A store trailer, playing over the page.
    Video(AppId, usize),
    /// Before installing: size, where, shortcut.
    Install(AppId),
}

// The install actor admits one worker with an explicit (AppId, job) on
// Odin. Desktop builds get the live, actor-published status rows instead.
#[derive(Clone, Copy)]
enum W21DownloadWorker {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    Tracked(Option<(AppId, u64)>),
    #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
    ActorRows,
}

impl W21DownloadWorker {
    fn from_state(state: &client::State) -> Self {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { Self::Tracked(state.held.worker()) }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = state; Self::ActorRows }
    }

    fn owns(self, app: AppId) -> bool {
        match self {
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::Tracked(worker) => worker.is_some_and(|(id, job)| id == app && job != 0),
            #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
            Self::ActorRows => true,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct W21DownloadPaintConsumer {
    header: bool,
    downloads: bool,
    game: Option<AppId>,
}

impl W21DownloadPaintConsumer {
    fn from_draw(page: &Page, header: bool, body: bool) -> Self {
        Self {
            header: header && *page != Page::Tab(Tab::Downloads),
            downloads: body && *page == Page::Tab(Tab::Downloads),
            game: if body {
                match page {
                    Page::Game(app) | Page::GameManage(app) | Page::Install(app) => Some(*app),
                    _ => None,
                }
            } else {
                None
            },
        }
    }

    fn shows(self, app: AppId) -> bool {
        self.header || self.downloads || self.game == Some(app)
    }
}

fn w21_transfer_repaint_after(
    state: &client::State, worker: W21DownloadWorker, consumer: W21DownloadPaintConsumer,
) -> Option<std::time::Duration> {
    use model::DownloadPhase::*;
    // These maps are already scoped to live file ops and cleared on terminal
    // events. Preserve their cadence independently of the download predicate.
    let file_op = !state.moving.is_empty() || !state.backing_up.is_empty();
    let online = state.online();
    let download = || state.downloads.iter().any(|(&app, status)| {
        if app == 0 || status.app_id != app || !consumer.shows(app)
            || status.paused || status.error.is_some()
        {
            return false;
        }
        // Verify integrity is its own actor operation, not the install worker,
        // and may run offline; VerifyFinished retires its status separately.
        if status.phase == Verifying {
            return true;
        }
        if !worker.owns(app) || state.download_held(app) {
            return false;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if state.held.paused_for_game(app) { return false; }
        // A zero network rate is not a pause: real checking/reuse, writing
        // while connected, and publication can legitimately show zero.
        match status.phase {
            Checking | Finishing => true,
            Preparing | Downloading => online,
            Queued | Verifying | Done | Failed => false,
        }
    });
    (file_op || download()).then_some(std::time::Duration::from_millis(500))
}

type W21SettingsConfirmStamp = (egui::ViewportId, u64);

fn w21_take_settings_body_confirm(ctx: &egui::Context) -> bool {
    let key = Id::unique("w21-settings-body-confirm");
    let received = ctx.data_mut(|data| {
        let accepted = data.get_temp::<W21SettingsConfirmStamp>(key);
        data.remove::<W21SettingsConfirmStamp>(key);
        accepted
    });
    received == Some((ctx.viewport_id(), ctx.cumulative_pass_nr()))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn ordinary_launcher_caret_field(page: &Page, search_open: bool, library_open: bool) -> Option<osk::LauncherCaretField> {
    match page {
        Page::Search if search_open => Some(osk::LauncherCaretField::Search),
        Page::Tab(Tab::Library) if library_open => Some(osk::LauncherCaretField::Library),
        _ => None,
    }
}

// Search policy belongs to the actual edited field, not merely to a
// page which also hosts a library-style text box (e.g. a collection name).
fn launcher_pinyin_search_field(page: &Page, library_open: bool, status_typing: bool, typing: bool) -> bool {
    typing && (*page == Page::Search
        || (*page == Page::Tab(Tab::Library) && library_open)
        || status_typing)
}

impl Page {
    fn library_field(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(self, Self::LocalCollections(..)) { return true; }
        self == &Self::Tab(Tab::Library)
    }

    fn chat_target(&self) -> Option<ChatTarget> {
        match self {
            Self::Chat(target) => Some(*target),
            _ => None,
        }
    }

    fn key(&self) -> String {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Self::CommunityNews(owner, view) = self {
            return format!("community-news/{owner}/{}", view.key());
        }
        format!("{self:?}")
    }
}

// The Page::GameManage key is app-only, so a nested Steam Input properties
// visit can overwrite its parent's ordinary focus/scroll memory. Keep the
// outer link witness separately, keyed to the exact pushed Controller entry.
#[derive(Clone, Copy, Debug)]
struct ControllerPropertyReturn {
    owner: SteamId,
    launch_epoch: u64,
    app: AppId,
    parent_depth: usize,
    parent_visit: u64,
    child_visit: u64,
    root_tab: Tab,
    property_tab: steam_ui::game_menus::GamePropertiesTab,
    link: Id,
    scroll: (f32, f32),
}

impl ControllerPropertyReturn {
    fn account_matches(self, live: Option<(SteamId, u64)>) -> bool {
        live == Some((self.owner, self.launch_epoch)) && self.owner != 0 && self.launch_epoch != 0
    }

    fn edge_exists(self, stack: &[Page], tab: Tab) -> bool {
        self.root_tab == tab && self.parent_depth > 0
            && self.child_visit == self.parent_visit.wrapping_add(1)
            && stack.get(self.parent_depth - 1) == Some(&Page::GameManage(self.app))
            && stack.get(self.parent_depth) == Some(&Page::Controller(self.app))
    }

    fn parent_is_current(self, stack: &[Page], tab: Tab) -> bool {
        self.root_tab == tab && stack.len() == self.parent_depth
            && self.parent_depth > 0 && stack.last() == Some(&Page::GameManage(self.app))
            && self.child_visit == self.parent_visit.wrapping_add(1)
    }

    fn next_in_scope(self, page: &Page) -> bool {
        match *page {
            Page::Controller(app) | Page::GameManage(app) | Page::GameLanguage(app) => app == self.app,
            Page::ControllerCalibration(owner, app) => owner == self.owner && app == self.app,
            #[cfg(target_os = "linux")]
            Page::Compatibility(app) => app == self.app,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ControllerPropertyPending {
    origin: ControllerPropertyReturn,
    returned_visit: u64,
    refresh_waited: bool,
}

#[derive(Clone, Copy, Debug)]
struct ControllerPropertyPaint {
    pending: ControllerPropertyPending,
    frame: u64,
    link_seen: bool,
}

fn controller_property_account(state: &client::State) -> Option<(SteamId, u64)> {
    (state.phase == client::state::Phase::LoggedIn && state.online()
        && state.steam_id != 0 && state.launch_epoch != 0)
        .then_some((state.steam_id, state.launch_epoch))
}

#[cfg(test)]
mod w27_outer_controller_return_tests {
    use super::*;
    use steam_ui::game_menus::GamePropertiesTab;

    const LIVE: Option<(SteamId, u64)> = Some((7, 11));
    const APP: AppId = 42;

    fn origin_id() -> Id { Id::unique(("bp-manage-controller", APP)) }

    fn opened() -> BigPicture {
        let mut bp = BigPicture::default();
        bp.open(Page::GameManage(APP), 1.0);
        bp.manage.app_id = Some(APP);
        bp.manage.property_tab = GamePropertiesTab::Controller;
        bp.focus.current = Some(origin_id());
        let sc = bp.scroller("page");
        sc.pos = 78.0;
        sc.target = 93.0;
        bp.open_controller_from_properties(APP, LIVE, origin_id(), 2.0);
        assert_eq!(bp.page(), Page::Controller(APP));
        assert_eq!(bp.controller_property_returns.len(), 1);
        bp
    }

    #[test]
    fn w27_outer_return_survives_nested_properties_without_consuming_ancestor() {
        for tab in [GamePropertiesTab::Updates, GamePropertiesTab::Compatibility] {
            let mut bp = opened();
            bp.open(Page::GameManage(APP), 3.0);
            bp.manage.app_id = Some(APP);
            bp.manage.property_tab = tab;
            bp.focus.current = Some(Id::unique("inner-properties-focus"));
            bp.scroller("page").pos = 8.0;
            bp.scroller("page").target = 12.0;
            bp.back(4.0);
            assert_eq!(bp.page(), Page::Controller(APP));
            assert_eq!(bp.controller_property_returns.len(), 1);
            assert!(bp.controller_property_pending.is_none());
            bp.back(5.0);
            assert_eq!(bp.page(), Page::GameManage(APP));
            assert!(bp.controller_property_returns.is_empty());
            assert_eq!(bp.controller_property_pending.unwrap().returned_visit, bp.page_focus_epoch);
            assert!(bp.prepare_controller_property_return(LIVE, 10, false));
            assert_eq!(bp.manage.property_tab, GamePropertiesTab::Controller);
            assert_eq!(bp.focus.current, Some(origin_id()));
            let sc = bp.scroller("page");
            assert_eq!((sc.pos, sc.target), (78.0, 93.0));
            assert!(bp.controller_property_link_restoring(LIVE, APP, origin_id(), 10));
            assert!(bp.controller_property_link_geometry(LIVE, APP, origin_id(), 10,
                Rect::from_min_size(pos2(4.0, 18.0), vec2(20.0, 12.0)),
                Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0))));
            assert!(!bp.focus.moved);
            bp.finish_controller_property_return(false);
            bp.focus.current = Some(Id::unique("moved-after-return"));
            bp.scroller("page").pos = 123.0;
            assert!(!bp.prepare_controller_property_return(LIVE, 11, false));
            assert_eq!(bp.focus.current, Some(Id::unique("moved-after-return")));
            assert_eq!(bp.scroller("page").pos, 123.0);
        }
    }

    #[test]
    fn w27_outer_return_mismatched_account_generation_app_reentry_retire() {
        for bad in [None, Some((8, 11)), Some((7, 12))] {
            let mut bp = opened();
            bp.back(3.0);
            assert!(!bp.prepare_controller_property_return(bad, 5, false));
            assert!(bp.controller_property_pending.is_none());
            assert!(!bp.prepare_controller_property_return(LIVE, 6, false));
        }
        let mut bp = opened();
        bp.open(Page::GameManage(APP + 1), 3.0);
        assert!(bp.controller_property_returns.is_empty());
        bp.back(4.0);
        bp.back(5.0);
        assert!(!bp.prepare_controller_property_return(LIVE, 7, false));
        let mut bp = opened();
        bp.back(3.0);
        bp.replace_top(Page::GameManage(APP), 4.0);
        assert!(!bp.prepare_controller_property_return(LIVE, 8, false));
        let mut bp = opened();
        let depth = bp.stack.len();
        bp.truncate_pages(depth - 1);
        assert!(bp.controller_property_returns.is_empty());
        assert!(!bp.prepare_controller_property_return(LIVE, 9, false));
        let mut bp = opened();
        bp.back(3.0);
        assert!(bp.prepare_controller_property_return(LIVE, 5, false));
        bp.finish_controller_property_return(true);
        assert!(bp.controller_property_pending.is_some());
        assert!(bp.prepare_controller_property_return(LIVE, 6, false));
        bp.finish_controller_property_return(false); // no actual exact link painted
        assert!(bp.controller_property_pending.is_none());
        assert_ne!(bp.focus.current, Some(origin_id()));
        let mut bp = opened();
        bp.back(3.0);
        bp.open(Page::Controller(APP), 4.0); // not the actual property link
        bp.back(5.0);
        assert!(!bp.prepare_controller_property_return(LIVE, 12, false));
    }

    #[test]
    fn w27_outer_return_discard_refresh_and_exact_geometry_are_one_shot() {
        for scale in [1.0, 1.42, 1.5] {
            let mut bp = opened();
            bp.back(3.0);
            assert!(bp.prepare_controller_property_return(LIVE, 5, true));
            assert!(bp.controller_property_pending.is_some());
            assert!(!bp.controller_property_link_restoring(LIVE, APP, origin_id(), 5));
            bp.manage.app_id = None;
            assert!(bp.prepare_controller_property_return(LIVE, 6, false));
            assert!(bp.controller_property_pending.is_some());
            bp.manage.app_id = Some(APP);
            assert!(bp.prepare_controller_property_return(LIVE, 7, false));
            let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
            let rect = Rect::from_min_size(pos2(10.0, 72.0 * scale), vec2(40.0, 20.0 * scale));
            assert!(!bp.controller_property_link_geometry(LIVE, APP+1, origin_id(), 7, rect, clip));
            assert!(!bp.controller_property_link_geometry(LIVE, APP, origin_id(), 6, rect, clip));
            let ctx = egui::Context::default();
            let at = rect.center();
            let input = egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary,
                        pressed: true, modifiers: egui::Modifiers::NONE },
                    egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary,
                        pressed: false, modifiers: egui::Modifiers::NONE },
                ],
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    // The suppression assertions must see the original press and release.
                    assert_eq!(
                        ui.input(|i| (i.pointer.latest_pos(), i.pointer.any_pressed(), i.pointer.any_released())),
                        (Some(at), true, true),
                    );
                    // Same production order: begin with no old navigation/A,
                    // suppress the old pointer contact, then the real link.
                    bp.focus.begin(ui, None, false);
                    bp.focus.suppress_drawer_pointer();
                    assert!(bp.controller_property_link_geometry(LIVE, APP, origin_id(), 7, rect, clip));
                    assert_eq!(bp.focus.current, Some(origin_id()));
                    assert_eq!(bp.focus.moved, !clip.contains_rect(rect));
                    let hit = bp.focus.item(ui, origin_id(), rect, clip, Place::Page);
                    assert!(!hit.activated && hit.response.is_none());
                });
            });
            out.textures_delta.clear();
            bp.finish_controller_property_return(false);
            assert!(bp.controller_property_pending.is_none());
            assert!(!bp.prepare_controller_property_return(LIVE, 8, false));
        }
    }
}

// Keep the public Page::News ordinal as routing data only. This ticket and its
// focus/scroll key belong to one actual stack entry, not to a Page value.
struct NewsEntry {
    ticket: screens::NewsVisit,
    key: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum LibrarySort {
    Title,
    #[default]
    Recent,
    Playtime,
    Size,
}

impl LibrarySort {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Title => Self::Recent,
            Self::Recent => Self::Playtime,
            Self::Playtime => Self::Size,
            Self::Size => Self::Title,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Title => t!("A–Z"),
            Self::Recent => t!("Recently played"),
            Self::Playtime => t!("Most played"),
            Self::Size => t!("Size on disk"),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum LibraryFilter {
    Installed,
    NonSteam,
    Favorites,
    RunsHere,
    All,
    Collection(String),
}

pub(crate) struct LibraryEntry {
    pub id: AppId,
    pub name: String,
    pub installed: bool,
    pub runs: bool,
    pub favorite: bool,
    pub borrowed: bool,
    pub family_busy: bool,
    pub last_played: u64,
    pub playtime_minutes: u64,
    pub size_on_disk: u64,
}

#[derive(Default)]
pub(crate) struct LibraryCache {
    pub fingerprint: u64,
    pub all_games: Vec<LibraryEntry>,
    pub collections: Vec<(String, std::collections::BTreeSet<AppId>)>,
    pub n_installed: usize,
    pub n_favorites: usize,
    pub n_runs: usize,
}

pub(crate) struct ChatLayoutCache {
    pub target: ChatTarget,
    pub fingerprint: u64,
    pub wrap_tenths: i32,
    pub font_tenths: i32,
    pub laid: Vec<(f32, egui::Vec2, bool, std::sync::Arc<egui::Galley>, u64)>,
    pub total: f32,
}

/// Profile targets come only from Aurora's own launches. Do not pick the
/// newest process when a game, shortcut or second launch might still run.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Playback {
    #[default]
    Idle,
    Steam(AppId),
    Shortcut { serial: u64, profile: Option<AppId> },
    Multiple,
}

impl Playback {
    fn resolve(steam: Option<AppId>, shortcuts: &[crate::builtin::library::RunningShortcut]) -> Self {
        match (steam.filter(|id| *id != 0), shortcuts) {
            (None, []) => Self::Idle,
            (Some(id), []) => Self::Steam(id),
            (None, [one]) => Self::Shortcut { serial: one.launch_id, profile: one.app_id.filter(|id| *id != 0) },
            _ => Self::Multiple,
        }
    }

    fn profile(self) -> Option<AppId> {
        match self {
            Self::Steam(id) => Some(id),
            Self::Shortcut { profile, .. } => profile,
            Self::Multiple | Self::Idle => None,
        }
    }
}

// A missing extension observation must not manufacture an idle edge for a
// previously observed local launch. Account/session loss is handled separately.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn unresolved_shortcut_playback(before: Playback, steam: Option<AppId>, resolved: Playback) -> Playback {
    if matches!(before, Playback::Shortcut { .. } | Playback::Multiple) {
        if steam.is_some_and(|id| id != 0) { Playback::Multiple } else { before }
    } else {
        resolved
    }
}

// A local shortcut has no Steam GameStopped event (and may have no AppID).
// Only the matching, process-derived receipt from a live library snapshot
// can authorize this edge, never a synthetic empty launch list.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn shortcut_home_return(
    before: Playback, after: Playback, previous_owner: Option<model::SteamId>,
    owner: Option<model::SteamId>, exited: Option<u64>, idle_launcher: bool,
) -> bool {
    idle_launcher && owner.is_some() && owner == previous_owner && after == Playback::Idle
        && matches!(before, Playback::Shortcut { serial, .. } if Some(serial) == exited)
}

/// Game overlays navigate in a separate Big Picture state. The launcher
/// underneath the game keeps its own page stack, focus, scroll and keyboard.
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
enum PictureSurface {
    #[default]
    Launcher,
    Drawer,
    Pages,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Default)]
struct DeckyPending {
    poll: bool,
    apps: bool,
    game: bool,
}

// Aborting the async supervisor also drops its sleep. At most the one already-running
// blocking kernel probe can finish; it never owns the UI wake callback.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct DockWatch(tokio::task::JoinHandle<()>);

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Drop for DockWatch {
    fn drop(&mut self) { self.0.abort(); }
}

#[derive(Default)]
struct EditorFooterIme {
    visit: u64,
    composing: bool,
    event_frame: Option<u64>,
}

struct LaunchMenuHandoff {
    ticket: crate::launch_popup::LaunchMenuTicket,
    first_paint: Option<u64>,
    last_input_frame: Option<u64>,
    input: TopLevelInputFence,
}
impl LaunchMenuHandoff {
    fn observe_edges(&mut self, frame: u64, transferring: bool, pointer: GestureEdges, keys: GestureEdges) -> TopLevelInputBlock {
        let opening = transferring || *self.first_paint.get_or_insert(frame) == frame;
        let replay = !transferring && self.last_input_frame.replace(frame) == Some(frame);
        self.input.observe(frame, opening || replay, pointer, keys)
    }

    fn observe(&mut self, ctx: &egui::Context, transferring: bool) -> TopLevelInputBlock {
        let frame = ctx.cumulative_frame_nr();
        let (pointer, keys) = ctx.input(|i| {
            let keys = [egui::Key::Enter, egui::Key::Space, egui::Key::Escape, egui::Key::Home, egui::Key::F2];
            (GestureEdges { down: i.pointer.any_down(), pressed: i.pointer.any_pressed(), released: i.pointer.any_released() },
             GestureEdges { down: keys.iter().any(|k| i.key_down(*k)),
                pressed: keys.iter().any(|k| i.key_pressed(*k)),
                released: keys.iter().any(|k| i.key_released(*k)) })
        });
        self.observe_edges(frame, transferring, pointer, keys)
    }
}

/// Only the actual RunningMenu achievement visit may publish these keys.
/// They are semantic controls of the existing hub renderer, not arbitrary
/// embedded eGUI widgets or simulated long-lived keyboard focus.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum RunningAchievementControl {
    RetryRefresh,RetryError,Compare,Friend(Option<SteamId>),Filter(u8),Sort(u8),Clear,
}
#[derive(Clone)]
struct RunningAchievementVisit {
    origin:menu::RunningAchievementOrigin,
    fresh:bool, compare_open:bool, friend:Option<SteamId>,
    focused:Option<RunningAchievementControl>,
    visible:Vec<(RunningAchievementControl,Rect)>, painted:Option<u64>,
    input_frame:u64, input_enabled:bool,
    confirm:Option<(RunningAchievementControl,Rect)>, clear_friend:bool,
}
#[derive(Clone)]
struct RunningAchievementFrame {
    origin:menu::RunningAchievementOrigin, frame:u64, allowed:bool, fresh:bool,
    compare_open:bool, friend:Option<SteamId>, focused:Option<RunningAchievementControl>,
    confirm:Option<(RunningAchievementControl,Rect)>, clear_friend:bool,
    visible:Vec<(RunningAchievementControl,Rect)>, seen:bool, changed:bool,
    accepted:bool, accepted_back:bool, action_taken:bool,
}
#[derive(Clone,Copy)]
pub(crate) struct RunningAchievementInput{
    pub allowed:bool,pub fresh:bool,pub compare_open:bool,pub clear_friend:bool,
}
fn achievement_visit_key(ctx:&egui::Context)->Id{Id::new(("running-achievement-visit",ctx.viewport_id()))}
fn achievement_frame_key(ctx:&egui::Context)->Id{Id::new(("running-achievement-frame",ctx.viewport_id()))}
fn begin_running_achievement_visit(ctx:&egui::Context,origin:menu::RunningAchievementOrigin){
    let frame_key=achievement_frame_key(ctx);let visit_key=achievement_visit_key(ctx);
    ctx.data_mut(|d|{
        d.remove::<RunningAchievementFrame>(frame_key);
        d.insert_temp(visit_key,RunningAchievementVisit{origin,fresh:true,compare_open:false,friend:None,
            focused:None,visible:vec![],painted:None,input_frame:0,input_enabled:false,confirm:None,clear_friend:false});
    });
}
/// Called only by the existing achievement renderer. A mismatched scope is
/// explicitly disabled; no old account or app may inherit this bridge.
pub(crate) fn running_achievement_input(ui:&Ui,state:&client::State,app:AppId,friend:Option<SteamId>)->Option<RunningAchievementInput>{
    let ctx=ui.ctx();let key=achievement_frame_key(ctx);
    let mut frame=ctx.data(|d|d.get_temp::<RunningAchievementFrame>(key))?;
    let allowed=frame.allowed && frame.frame==ctx.cumulative_frame_nr()
        && frame.origin.app==app && frame.origin.identity_current(state,ctx)
        && ui.is_enabled() && ui.is_visible() && ctx.current_pass_index()==0 && !ctx.will_discard();
    frame.allowed=allowed;
    if allowed{frame.seen=true;frame.friend=friend;}
    let input=RunningAchievementInput{allowed,fresh:frame.fresh,compare_open:frame.compare_open,
        clear_friend:frame.clear_friend};
    ctx.data_mut(|d|d.insert_temp(key,frame));Some(input)
}
fn achievement_full_response(ui:&Ui,response:&egui::Response)->bool{
    ui.is_enabled() && ui.is_visible() && response.enabled() && response.rect.is_finite()
        && response.rect.is_positive() && ui.clip_rect().contains_rect(response.rect)
}
/// Register the actual response rectangle on this paint. Pad A requires the
/// same semantic control AND consecutive geometry; no offscreen or moved row
/// can consume it. Normal pointer responses keep their actual click handler.
pub(crate) fn running_achievement_control(ui:&Ui,response:&egui::Response,control:RunningAchievementControl)->bool{
    let ctx=ui.ctx();let key=achievement_frame_key(ctx);
    let frame_nr=ctx.cumulative_frame_nr();
    let eligible=ctx.current_pass_index()==0 && !ctx.will_discard() && achievement_full_response(ui,response);
    let pointer=response.clicked();
    let (activated,focused)=ctx.data_mut(|d|{
        let Some(mut frame)=d.get_temp::<RunningAchievementFrame>(key)else{return (false,false);};
        if !frame.allowed || !frame.seen || frame.changed || frame.frame!=frame_nr || !eligible
            || (frame.compare_open && !matches!(control,RunningAchievementControl::Compare|RunningAchievementControl::Friend(_))){
            return (false,false);
        }
        if frame.visible.iter().any(|(old,_)|*old==control){return (false,false);}
        frame.visible.push((control,response.rect));
        let pointer=pointer&&!frame.action_taken;
        if pointer {frame.focused=Some(control);frame.confirm=None;}
        let pad=!pointer&&!frame.action_taken && achievement_confirm_matches(frame.confirm,frame.focused,control,response.rect);
        if pad{frame.confirm=None;frame.accepted=true;}
        frame.action_taken|=pointer||pad;
        let focused=frame.focused==Some(control);
        d.insert_temp(key,frame);(pointer||pad,focused)
    });
    if focused{
        ui.painter().rect_stroke(response.rect,egui::CornerRadius::same(3),
            egui::Stroke::new(2.0,egui::Color32::WHITE),egui::StrokeKind::Inside);
    }
    activated
}
pub(crate) fn running_achievement_compare_open(ui:&Ui,open:bool){
    let key=achievement_frame_key(ui.ctx());
    ui.ctx().data_mut(|d|{
        if let Some(mut frame)=d.get_temp::<RunningAchievementFrame>(key) && frame.allowed && frame.seen{
            frame.compare_open=open;frame.focused=Some(RunningAchievementControl::Compare);frame.changed=true;
            frame.confirm=None;d.insert_temp(key,frame);
        }
    });
    ui.ctx().request_repaint();
}
pub(crate) fn running_achievement_friend_selected(ui:&Ui,friend:Option<SteamId>,back:bool){
    let key=achievement_frame_key(ui.ctx());
    ui.ctx().data_mut(|d|{
        if let Some(mut frame)=d.get_temp::<RunningAchievementFrame>(key) && frame.allowed && frame.seen{
            frame.friend=friend;frame.compare_open=false;frame.focused=Some(RunningAchievementControl::Compare);
            frame.changed=true;frame.confirm=None;frame.accepted_back=back;d.insert_temp(key,frame);
        }
    });
    ui.ctx().request_repaint();
}
fn achievement_confirm_matches(confirm:Option<(RunningAchievementControl,Rect)>,focused:Option<RunningAchievementControl>,
    control:RunningAchievementControl,rect:Rect)->bool{
    confirm==Some((control,rect)) && focused==Some(control)
}
fn achievement_direction(controls:&[(RunningAchievementControl,Rect)],focused:Option<RunningAchievementControl>,dir:Dir)->Option<RunningAchievementControl>{
    let Some((_,from))=controls.iter().find(|(key,_)|Some(*key)==focused)else{return controls.first().map(|v|v.0);};
    controls.iter().filter(|(key,_)|Some(*key)!=focused).filter_map(|(key,r)|{
        let d=r.center()-from.center();
        let (along,across)=match dir{Dir::Up=>(-d.y,d.x),Dir::Down=>(d.y,d.x),Dir::Left=>(-d.x,d.y),Dir::Right=>(d.x,d.y)};
        (along>1.0).then_some((*key,along+2.5*across.abs()))
    }).min_by(|a,b|a.1.total_cmp(&b.1)).map(|v|v.0)
}

#[cfg(test)]
mod running_achievement_input_tests{
    use super::*;
    use RunningAchievementControl::*;
    #[test]
    fn w29_achievement_only_exact_current_geometry_confirms_and_visible_rows_navigate(){
        let a=Rect::from_min_size(pos2(10.0,10.0),vec2(80.0,40.0));
        let b=Rect::from_min_size(pos2(110.0,10.0),vec2(80.0,40.0));
        let c=Rect::from_min_size(pos2(10.0,80.0),vec2(80.0,40.0));
        let live=[(RetryRefresh,a),(Compare,b),(Filter(1),c)];
        assert_eq!(achievement_direction(&live,Some(RetryRefresh),Dir::Right),Some(Compare));
        assert_eq!(achievement_direction(&live,Some(RetryRefresh),Dir::Down),Some(Filter(1)));
        assert_eq!(achievement_direction(&live,Some(Filter(1)),Dir::Down),None);
        assert!(achievement_confirm_matches(Some((Compare,b)),Some(Compare),Compare,b));
        assert!(!achievement_confirm_matches(Some((Compare,b)),Some(Compare),Compare,b.translate(vec2(0.0,1.0))));
        assert!(!achievement_confirm_matches(Some((Compare,b)),Some(Filter(1)),Compare,b));
        assert!(!achievement_confirm_matches(Some((Compare,b)),Some(Compare),Friend(None),b));
        assert!(!achievement_confirm_matches(None,Some(Compare),Compare,b));
    }
}

// Ordinary launcher achievements own a separate view witness, never the
// RunningMenu origin. The page/owner/login/visit must match both capture
// and actual Hub paint; no arbitrary embedded egui controls are admitted.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LauncherAchievementScope {
    owner: SteamId, login: u64, app: AppId, friend: Option<SteamId>, visit: u64, online:bool,
}
fn launcher_achievement_page(page: &Page) -> Option<(AppId, Option<SteamId>)> {
    let Page::Embedded(route, Some(arg)) = page else { return None; };
    if route != "achievements" { return None; }
    let mut fields=arg.split('/');
    let app=fields.next()?.parse::<AppId>().ok().filter(|id| *id!=0)?;
    let friend=match fields.next() {
        Some(value)=>Some(value.parse::<SteamId>().ok().filter(|id| *id!=0)?),
        None=>None,
    };
    if fields.next().is_some() { return None; }
    Some((app,friend))
}
impl LauncherAchievementScope {
    fn page_current(self,bp:&BigPicture)->bool {
        bp.active && bp.is_steam_skin() && !bp.in_game()
            && bp.page_focus_epoch==self.visit
            && launcher_achievement_page(&bp.page())==Some((self.app,self.friend))
    }
    fn identity_current(self,state:&client::State)->bool{
        self.login!=0 && state.launch_epoch==self.login && state.online()==self.online
            && crate::offline_ui::session_owner(state)==Some(self.owner)
    }
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum LauncherAchievementControl {
    Tab(bool), Search, Submit, Cancel, Compare, Friend(Option<SteamId>),
    Filter(u8), Sort(u8), RetryRefresh, RetryError, Clear, Row(Id),
}
#[derive(Clone)]
struct LauncherAchievementVisit {
    scope:LauncherAchievementScope, visible:Vec<(LauncherAchievementControl,Rect)>,
    focused:Option<LauncherAchievementControl>, painted:Option<u64>, input_frame:u64,
    scroll: f32,
    enabled:bool, confirm:Option<(LauncherAchievementControl,Rect)>,
    contact:Option<(LauncherAchievementControl,Rect)>, compare_open:bool, editing:bool, cancel_search:bool,
}
#[derive(Clone)]
struct LauncherAchievementFrame {
    visit:LauncherAchievementVisit, frame:u64, allowed:bool, seen:bool,
    prior_visible:Vec<(LauncherAchievementControl,Rect)>, prior_painted:Option<u64>, changed:bool, action_taken:bool, accepted_pad:Option<LauncherAchievementControl>,
    open_search:Option<String>,
}
struct LauncherAchievementEdit { scope:LauncherAchievementScope, text:String }
#[derive(Clone)]
struct LauncherAchievementSearchResult { scope:LauncherAchievementScope, text:String }
#[derive(Clone,Copy)]
pub(crate) struct LauncherAchievementInput { pub allowed:bool,pub compare_open:bool, pub cancel_search:bool }

fn launcher_achievement_key(ctx:&egui::Context,suffix:&'static str)->Id {
    Id::new(("launcher-achievement",ctx.viewport_id(),suffix))
}
fn launcher_achievement_direction(controls:&[(LauncherAchievementControl,Rect)],
    focused:Option<LauncherAchievementControl>,dir:Dir)->Option<LauncherAchievementControl> {
    let Some((_,from))=controls.iter().find(|(key,_)|Some(*key)==focused)
        else{return controls.first().map(|v|v.0)};
    controls.iter().filter(|(key,_)|Some(*key)!=focused).filter_map(|(key,r)|{
        let d=r.center()-from.center();
        let (along,across)=match dir{Dir::Up=>(-d.y,d.x),Dir::Down=>(d.y,d.x),Dir::Left=>(-d.x,d.y),Dir::Right=>(d.x,d.y)};
        (along>1.0).then_some((*key,along+2.5*across.abs()))
    }).min_by(|a,b|a.1.total_cmp(&b.1)).map(|v|v.0)
}
fn launcher_achievement_confirm(visit:&LauncherAchievementVisit,control:LauncherAchievementControl,rect:Rect)->bool{
    visit.confirm==Some((control,rect)) && visit.focused==Some(control)
}

impl LauncherAchievementVisit {
    fn navigate(&mut self, dir: Dir, scale: f32) -> Option<nav_sound::Cue> {
        if let Some(next) = launcher_achievement_direction(&self.visible, self.focused, dir) {
            if self.focused != Some(next) {
                self.focused = Some(next);
                return Some(nav_sound::Cue::FocusMove);
            }
        } else if matches!(dir, Dir::Up | Dir::Down) {
            self.scroll = if dir == Dir::Up { 120.0 * scale } else { -120.0 * scale };
        }
        None
    }

    fn take_scroll(&mut self, allowed: bool, frame: u64) -> Option<f32> {
        let delta = std::mem::take(&mut self.scroll);
        (allowed && self.enabled && frame == self.input_frame && delta.is_finite() && delta != 0.0)
            .then_some(delta)
    }
}
pub(crate) fn launcher_achievement_input(ui:&Ui,state:&client::State,app:AppId,friend:Option<SteamId>)
    ->Option<LauncherAchievementInput>{
    let ctx=ui.ctx();let key=launcher_achievement_key(ctx,"frame");
    let mut f=ctx.data(|d|d.get_temp::<LauncherAchievementFrame>(key))?;
    f.allowed &= f.frame==ctx.cumulative_frame_nr() && f.visit.scope.app==app
        && f.visit.scope.friend==friend && f.visit.scope.identity_current(state)
        && ui.is_enabled() && ui.is_visible() && ctx.current_pass_index()==0 && !ctx.will_discard();
    f.seen=f.allowed;
    // This callback runs inside the hub's actual list. An unscoped wheel
    // injected next frame could move a different page and warp the pointer.
    if let Some(delta) = f.visit.take_scroll(f.allowed, ctx.cumulative_frame_nr()) {
        ui.scroll_with_delta(vec2(0.0, delta));
    }
    let input=LauncherAchievementInput{allowed:f.allowed,compare_open:f.allowed&&f.visit.compare_open,
        cancel_search:f.allowed&&f.visit.cancel_search};
    ctx.data_mut(|d|d.insert_temp(key,f));
    Some(input)
}
pub(crate) fn launcher_achievement_control(ui:&Ui,response:&egui::Response,control:LauncherAchievementControl)->bool{
    let ctx=ui.ctx();let key=launcher_achievement_key(ctx,"frame");
    let frame_nr=ctx.cumulative_frame_nr();
    let eligible=ctx.current_pass_index()==0 && !ctx.will_discard() && achievement_full_response(ui,response);
    let clicked=response.clicked();
    let pointer_click=response.clicked_by(egui::PointerButton::Primary);
    let (pressed,down,released,origin)=ui.input(|i|(i.pointer.primary_pressed(),i.pointer.primary_down(),
        i.pointer.primary_released(),i.pointer.press_origin().or_else(||i.pointer.interact_pos())));
    let (activated,focused)=ctx.data_mut(|d|{
        let Some(mut f)=d.get_temp::<LauncherAchievementFrame>(key) else{return (clicked&&eligible,false)};
        if !f.allowed || !f.seen || f.changed || f.frame!=frame_nr || !eligible
            || (f.visit.compare_open && !matches!(control,LauncherAchievementControl::Compare|LauncherAchievementControl::Friend(_)))
            || (f.visit.editing && !matches!(control,LauncherAchievementControl::Search|LauncherAchievementControl::Submit|LauncherAchievementControl::Cancel))
            || f.visit.visible.iter().any(|(c,_)|*c==control){
            return (false,false);
        }
        f.visit.visible.push((control,response.rect));
        let target=(control,response.rect);
        let stable=f.prior_painted.and_then(|old|old.checked_add(1))==Some(frame_nr)
            && f.prior_visible.contains(&target);
        if f.visit.contact.is_some_and(|(c,r)|c==control&&(r!=response.rect||!stable)){f.visit.contact=None;}
        if pressed && stable && origin.is_some_and(|p|response.rect.contains(p)){
            f.visit.contact=Some(target);
        }
        let pointer=pointer_click&&released&&stable&&f.visit.contact==Some(target)&&!f.action_taken;
        let keyboard=clicked&&!pointer_click&&!pressed&&!down&&!released&&stable&&!f.action_taken;
        let pad=!pointer&&!keyboard&&!f.action_taken&&launcher_achievement_confirm(&f.visit,control,response.rect);
        if pointer||keyboard{f.visit.focused=Some(control);}
        if pointer||keyboard||pad{f.visit.confirm=None;f.action_taken=true;}
        if pad{f.accepted_pad=Some(control);}
        let focused=f.visit.focused==Some(control);
        d.insert_temp(key,f);(pointer||keyboard||pad,focused)
    });
    if focused {ui.painter().rect_stroke(response.rect,egui::CornerRadius::same(3),
        egui::Stroke::new(2.0,egui::Color32::WHITE),egui::StrokeKind::Inside);}
    activated
}
pub(crate) fn launcher_achievement_compare(ui:&Ui,open:bool){
    let key=launcher_achievement_key(ui.ctx(),"frame");
    ui.ctx().data_mut(|d|{if let Some(mut f)=d.get_temp::<LauncherAchievementFrame>(key)
        && f.allowed && f.seen && f.action_taken{
        f.visit.compare_open=open;f.visit.focused=Some(LauncherAchievementControl::Compare);
        f.changed=true;f.visit.confirm=None;d.insert_temp(key,f);
    }});
    ui.ctx().request_repaint();
}
pub(crate) fn launcher_achievement_editing(ui:&Ui,editing:bool){
    let key=launcher_achievement_key(ui.ctx(),"frame");
    ui.ctx().data_mut(|d|{if let Some(mut f)=d.get_temp::<LauncherAchievementFrame>(key)
        && f.allowed && f.seen{
        if f.visit.editing!=editing {f.changed=true;f.visit.confirm=None;}
        f.visit.editing=editing;d.insert_temp(key,f);
    }});
}
pub(crate) fn launcher_achievement_request_search(ui:&Ui,draft:&str)->bool{
    let key=launcher_achievement_key(ui.ctx(),"frame");
    ui.ctx().data_mut(|d|{if let Some(mut f)=d.get_temp::<LauncherAchievementFrame>(key)
        && f.allowed && f.seen && f.accepted_pad==Some(LauncherAchievementControl::Search){
        f.open_search=Some(draft.to_owned());f.changed=true;f.visit.confirm=None;d.insert_temp(key,f);
        true
    }else{false}})
}
pub(crate) fn launcher_achievement_take_search(ui:&Ui)->Option<String>{
    let ctx=ui.ctx();let frame=launcher_achievement_key(ctx,"frame");let result=launcher_achievement_key(ctx,"result");
    ctx.data_mut(|d|{
        let f=d.get_temp::<LauncherAchievementFrame>(frame)?;
        if !f.allowed || !f.seen {return None;}
        let r=d.get_temp::<LauncherAchievementSearchResult>(result)?;
        d.remove::<LauncherAchievementSearchResult>(result);
        (r.scope==f.visit.scope).then_some(r.text)
    })
}

#[cfg(test)]
#[test]
fn w52_launcher_achievement_route_scope_and_old_hit_are_exact(){
    use LauncherAchievementControl::*;
    assert_eq!(launcher_achievement_page(&Page::Embedded("achievements".into(),Some("42/7".into()))),Some((42,Some(7))));
    assert!(launcher_achievement_page(&Page::Embedded("achievements".into(),Some("42/7/8".into()))).is_none());
    assert!(launcher_achievement_page(&Page::Embedded("achievements".into(),Some("0".into()))).is_none());
    let a=Rect::from_min_size(pos2(10.0,20.0),vec2(50.0,40.0));
    let b=a.translate(vec2(70.0,0.0));
    let v=LauncherAchievementVisit{scope:LauncherAchievementScope{owner:1,login:2,app:42,friend:None,visit:8,online:true},
        visible:vec![(Search,a),(Tab(true),b)],focused:Some(Search),painted:Some(10),input_frame:11,scroll:0.0,
        enabled:true,confirm:Some((Search,a)),contact:None,compare_open:false,editing:false,cancel_search:false};
    assert!(launcher_achievement_confirm(&v,Search,a));
    assert!(!launcher_achievement_confirm(&v,Search,b));
    assert!(!launcher_achievement_confirm(&v,Tab(true),a));
    assert_eq!(launcher_achievement_direction(&v.visible,v.focused,Dir::Right),Some(Tab(true)));
}

#[test]
fn w52_launcher_achievement_moves_before_scrolling_and_never_defers_the_edge() {
    use LauncherAchievementControl::{Search, Row};
    let row = Row(Id::new("synthetic-achievement"));
    let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(80.0, 30.0));
    let mut visit = LauncherAchievementVisit {
        scope: LauncherAchievementScope { owner: 1, login: 2, app: 42, friend: None, visit: 3, online: true },
        visible: vec![(Search, rect), (row, rect.translate(vec2(0.0, 60.0)))],
        focused: Some(Search), painted: Some(7), input_frame: 8, scroll: 0.0,
        enabled: true, confirm: None, contact: None, compare_open: false, editing: false, cancel_search: false,
    };
    assert!(visit.navigate(Dir::Down, 1.5).is_some());
    assert_eq!(visit.focused, Some(row));
    assert_eq!(visit.take_scroll(true, 8), None);
    assert!(visit.navigate(Dir::Down, 1.5).is_none());
    assert_eq!(visit.take_scroll(true, 8), Some(-180.0));
    assert_eq!(visit.take_scroll(true, 8), None);
    for (allowed, frame) in [(false, 8), (true, 9)] {
        assert!(visit.navigate(Dir::Down, 1.0).is_none());
        assert_eq!(visit.take_scroll(allowed, frame), None);
        assert_eq!(visit.take_scroll(true, 8), None);
    }
    assert!(visit.navigate(Dir::Up, 1.0).is_some());
    assert_eq!(visit.focused, Some(Search));
    assert!(visit.confirm.is_none());
}

#[derive(Default)]
pub struct BigPicture {
    editor_footer_ime: EditorFooterIme,
    surface: PictureSurface,
    playback: Playback,
    startup_movie: startup_movie::Runtime,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    shortcut_snapshot_owner: Option<model::SteamId>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    decky_pending: DeckyPending,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    decky_launches: Vec<u64>,
    pub active: bool,
    pub(crate) deck_preview: bool,
    /// `--bigpicture=window`: stay in a window (previews, testing).
    pub(crate) windowed: bool,
    fullscreen_sent: bool,
    fullscreen_asked: f64,
    /// Bounded non-Odin fullscreen retry counter (`P-P2-3`).
    fullscreen_retries: u8,
    entered_at: f64,
    tab: Tab,
    stack: Vec<Page>,
    news_entries: HashMap<usize, NewsEntry>,
    controller_property_returns: HashMap<usize, ControllerPropertyReturn>,
    controller_property_pending: Option<ControllerPropertyPending>,
    controller_property_paint: Option<ControllerPropertyPaint>,
    running_controller_return: Option<menu::RunningControllerOrigin>,
    running_controller_pending: Option<(menu::RunningControllerOrigin,u64)>,
    // A short placeholder must not clamp a saved reader's scroll to zero.
    news_body_unavailable: bool,
    pub(crate) focus: Focus,
    /// What was focused on each page, to come back to.
    memory: HashMap<String, Id>,
    /// Where focus goes first on the page being drawn (its main button).
    preferred: Option<Id>,
    // Identity of a page visit, even when reopening the same route.
    page_focus_epoch: u64,
    home_manage: Option<(SteamId, Id, AppId)>,
    scroll: HashMap<String, Scroller>,
    /// When the page changed, and from which side it slides in (-1, 0, 1).
    page_since: f64,
    slide: f32,
    top_level_motion: TopLevelMotion,
    root_return_frame: Option<u64>,
    top_level_input: TopLevelInputFence,
    menu: Option<menu::Menu>,
    launch_menu_handoff: Option<LaunchMenuHandoff>,
    retired_launch_menu_instance: Option<u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    odin: odin::GameMenu,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    unbridged_pad_owner: Option<u64>,
    quick_access: Option<quick_access::QuickAccess>,
    // One return ticket for a Settings visit explicitly entered from QAM.
    qam_return_section: Option<quick_access::Section>,
    // Only the exact original Bluetooth Settings child visit may recall a
    // typed source row. Parent section return itself keeps its old contract.
    qam_bluetooth_return: Option<(Page, usize, u64, quick_access::BluetoothQamRecall)>,
    qam_voice_return: Option<QamVoiceReturn>,
    qam_soundtrack_return: Option<quick_access::QamSoundtrackReturn>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    managed_game_hud_profile: quick_access::ManagedHudProfile,
    pub(crate) system: system::SystemMonitor,
    /// Logind capability/actions for the system power submenu. No bus work
    /// happens until the user opens that page.
    pub(crate) power: system::PowerMonitor,
    pub(crate) sys_status: system::SystemStatus,
    level_hud: level_hud::LevelHud,
    recording_fresh_a: bool,
    /// Cold-boot wall-clock vs monotonic jump detector (`> 60s` wakes Steam CM reconnect).
    clock_jump: system::clock_recovery::ClockJumpDetector,
    clock_jump_origin: Option<std::time::Instant>,
    clock_jump_last_check: Option<std::time::Instant>,
    // UI reads only a cached number. All disk I/O and NTP status queries stay off the UI thread.
    clock_anchor_utc: Option<u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    clock_anchor_worker: Option<mpsc::Receiver<Option<u64>>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    clock_anchor_started: bool,
    clock_anchor_refresh: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    dock_worker: Option<DockWatch>,
    /// Current cold-boot / TLS clock skew recovery state for the top banner.
    clock_recovery_status: system::clock_recovery::ClockRecoveryStatus,
    clock_sync_rx: Option<mpsc::Receiver<Result<i64, String>>>,
    /// Smart idle repaint coalescer & 120 Hz frame pacer (`frame_pacer.rs`).
    frame_pacer: frame_pacer::FramePacerState,
    /// Unified foreground layer stack & InputPlumber intercept arbitrator (Hard-6 Topic 4A).
    pub(crate) focus_arbitrator: focus_arbitrator::FocusArbitratorState,
    /// Guide + LB screen magnifier toggle state.
    magnifier_active: bool,
    /// Hold-Guide shortcut chord cheat-sheet overlay visibility (event-driven from `input.rs`).
    guide_chord_sheet: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    save30_witness: Option<Save30Witness>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    manual_transition_toast: Option<ManualTransitionToast>,
    /// One real Guide+B producer ticket, bound to the originating game/page.
    force_quit: Option<menu::ForceQuitAdmission>,
    /// Live Big Picture visual skin switcher (`AuroraDefault` <-> `SteamGameMode`).
    pub(crate) skin: steam_skin_switch::SteamSkinSwitcher,
    /// Last `skin.change_revision()` synced with `egui::Context` temp storage.
    skin_synced_rev: Option<u64>,
    pad: Option<mpsc::Receiver<PadEvent>>,
    last_tuned: Option<(bool, u8, u8)>,
    /// Controller presses waiting for the next frame.
    pub(crate) queued: Vec<Press>,
    // One ROOT frame only. Never feed a failure-card confirm to the library tile.
    failure_pad: Option<(i8, bool, i8)>,
    handoff_tap: Option<std::time::Instant>,
    pointer_hint: Option<Press>,
    // An actual page-local F-key edge, not a connected keyboard or mouse move.
    gap6_keyboard_active: bool,
    support_pending: Option<((SteamId, Option<AppId>), u64)>,
    pub(crate) store_handoff: Option<(StoreHandoff, u64)>,
    pub(crate) market_requested: Option<SteamId>,
    pub(crate) pads: usize,
    pub(crate) device: Device,
    /// The last hint pressed, for a little flash.
    pub(crate) flash: Option<(Press, f64)>,
    /// Library filter: installed only (None = decide from the library).
    installed_only: Option<bool>,
    /// Library filter: only games that run on this computer.
    this_os_only: bool,
    pub(crate) library_filter: Option<LibraryFilter>,
    pub(crate) library_sort: LibrarySort,
    pub(crate) library_query: String,
    pub(crate) library_search_open: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    local_groups: collections::Local,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    workshop: screens::workshop::History,
    pub(crate) library_cache_rev: u64,
    pub(crate) library_cache: Option<LibraryCache>,
    /// Collapsed friend sections on `Tab::Friends` (`0` = In-Game, `1` = Online, `2` = Offline).
    pub(crate) friends_collapsed: std::collections::BTreeSet<u8>,
    shortcut_picker: Option<shortcuts::Picker>,
    /// The install screen's choices: (game, library folder, desktop shortcut).
    install: Option<(AppId, std::path::PathBuf, bool, &'static str)>,
    pub(crate) install_plan_cache: Option<(AppId, &'static str, crate::builtin::library::InstallPlan)>,
    #[cfg(target_os = "linux")]
    pub(crate) compat_cache: Option<(AppId, Option<(bool, bool)>, Option<String>, Vec<(String, String)>)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) odin_display_cache: Option<(AppId, client::odin_display::Support)>,
    pub(crate) manage: manage::ManageState,
    pub(crate) cloud_conflict: cloud_conflict::ReviewModal,
    pub(super) activate_product: activate_product::ActivateProductModal,
    pub(crate) pin_controller: Option<system::family_pin::PinLockController>,
    pin_modal: Option<pin_modal::PinLockModal>,
    pin_pending_toast: Option<String>,
    pin_session_scope: Option<system::family_pin::PinSessionScope>,
    pin_input_boundary: bool,
    pub(super) chat_emoticon_picker: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    slot: slot::Slot,
    pub(crate) profile: profile::ProfileState,
    /// A trailer was playing (stopped when its page closes).
    video_on: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    broadcast_press: bool,
    // Search (on-screen keyboard).
    query: String,
    query_changed: f64,
    submitted: String,
    pub(crate) search_osk_open: bool,
    pub(crate) detail_status: Option<steam_ui::detail::DetailStatusDraft>,
    launcher_achievement_edit: Option<LauncherAchievementEdit>,
    status_parked: HashMap<steam_ui::detail::StatusDraftKey, steam_ui::detail::ParkedStatusDraft>,
    pub(crate) status_intent: Option<steam_ui::detail::StatusIntent>,
    status_serial: u64,
    status_retired_notice: Option<(SteamId,u64)>,
    status_home_refresh: Option<(steam_ui::detail::StatusScope,Instant,Instant)>,
    pub(crate) osk: osk::OskState,
    /// Draft text belongs to one signed-in user and conversation.
    drafts: chat_drafts::Drafts,
    chat_navigation_notice: Option<String>,
    root_view_scale_initialized: bool,
    chat_input_blocked: bool,
    pub(crate) chat_layout_cache: Option<ChatLayoutCache>,
    /// Background art: current & outgoing game with crossfade start time.
    bg_cur: Option<AppId>,
    bg_prev: Option<AppId>,
    bg_since: f64,
    /// The game whose art the background should show this frame.
    bg_want: Option<AppId>,
    game_backdrop: Option<String>,
    /// Active lower 3-tab selection on the SteamOS Game Mode Home screen (`What's New` / `Friends` / `Recommended`).
    pub(crate) steam_home_tab: steam_ui::home::HomeTab,
    steam_home_navigation: steam_ui::home::HomeNavigation,
    /// Active top category tab on the SteamOS Game Mode Library screen.
    pub(crate) steam_library_tab: steam_ui::library::LibraryTab,
    /// Active drilled-in collection when browsing inside a specific collection in SteamOS Library.
    pub(crate) steam_library_collection: Option<(steam_ui::library::CollectionKey, String)>,
    /// Active lower 4-tab selection on the SteamOS Game Mode Game Detail screen.
    pub(crate) steam_detail_tab: steam_ui::detail::DetailTab,
    // A non-cloneable client feedback lease, scoped to this actual detail visit.
    detail_compat_feedback: Option<steam_ui::compat_feedback::DetailVisit>,
    properties_compat_feedback: Option<steam_ui::compat_feedback::PropertiesVisit>,
    /// Active `⚙` Gear Context Menu overlay on Game Detail (synced with `FocusArbitratorState`).
    pub(crate) game_gear_menu: Option<steam_ui::game_menus::GameGearMenuState>,
    /// Exclusive Steam Library overlay: `X` Filter Drawer or `☰` Sort By dialog.
    pub(crate) library_filter_drawer: Option<steam_ui::library::LibraryFilterDrawerState>,
    /// Cached ambient blurred hero backdrop URI for SteamOS Home (released on leaving Home).
    pub(crate) home_backdrop: Option<String>,
    /// Outstanding achievement requests, released on reply so evicted lists can reload.
    asked: HashSet<AppId>,
    /// Sliding highlight under the selected tab.
    tab_pill: Option<Rect>,
    /// How hidden the top bar is when scrolled down (0.0 = shown, 1.0 = tucked away).
    pub(crate) bar_hide: f32,
    /// Dynamic Steam Game Mode top header background opacity (`0.0..=0.90` on hero pages, `0.90` elsewhere).
    header_bg_opacity: f32,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    resume_input: Option<crate::odin_resume::Input>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    last_resume_stamp: Option<crate::odin_resume::InputStamp>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    saw_prepare_for_sleep: bool,
    /// When the screenshot viewer last changed picture, and which way.
    shot_since: (f64, f32),
    store_shot_view: Option<screens::StoreShotView>,
    shot_step: Option<i32>,
    shot_input_open: bool,
    #[cfg(target_os = "linux")]
    media: screens::media::Gallery,
    /// The on-screen key pressed last, and when (it pops).
    pub(crate) key_pop: Option<(Id, f64)>,
    /// Mouse wheel turned in the screenshot viewer, not yet a flip.
    shot_wheel: f32,
    /// Chat: whose conversation is open, whether it sticks to the newest
    /// message, a pending up/down scroll, whether the keyboard is up, and
    /// whether the history is at its (top, bottom).
    chat_for: Option<ChatTarget>,
    chat_follow: bool,
    chat_nudge: f32,
    chat_keys: bool,
    chat_edges: (bool, bool),
    settings: settings::SettingsState,
    embedded: Option<(String, Option<String>)>,
    wheel: f32,
    pub launch_dialog: bool,
    prev_cloud_conflict_open: bool,
    prev_launch_dialog_open: bool,
    modal_keys: Vec<(egui::Key, egui::Modifiers)>,
    reviews_requested: Option<(AppId, i18n::Lang)>,
    review_cursor: Option<String>,
}

impl BigPicture {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn game_drawer() -> Self {
        // No SDL listener, second Guide guard, app startup or saved
        // navigation on this second surface. The owner supplies input.
        Self {
            surface: PictureSurface::Drawer,
            active: true,
            deck_preview: true,
            device: Device::Pad,
            entered_at: f64::NEG_INFINITY,
            header_bg_opacity: DEFAULT_HEADER_BG_OPACITY,
            ..Default::default()
        }
    }

    fn in_game(&self) -> bool {
        self.surface != PictureSurface::Launcher
    }

    pub(crate) fn in_game_normal_play(&self) -> bool {
        self.surface == PictureSurface::Drawer
    }

    fn select_page(&mut self) {
        if self.surface == PictureSurface::Drawer {
            self.surface = PictureSurface::Pages;
        }
    }

    pub fn new(ctx: &egui::Context) -> Self {
        let mode = crate::links::big_picture_request(std::env::args().skip(1)).and_then(crate::links::big_picture_mode);
        let (deck_preview, windowed) = mode.unwrap_or_default();
        let mut bp = Self {
            active: mode.is_some(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            odin: odin::GameMenu::new(ctx),
            deck_preview,
            windowed,
            fullscreen_asked: f64::NEG_INFINITY,
            pad: if cfg!(all(target_os = "linux", target_arch = "aarch64"))
                && std::env::var_os("AURORA_WAYLAND_PROBE").is_some()
            {
                None
            } else {
                Some(input::spawn(ctx.clone()))
            },
            slide: 0.0,
            top_level_motion: TopLevelMotion::default(),
            root_return_frame: None,
            top_level_input: TopLevelInputFence::default(),
            skin: steam_skin_switch::SteamSkinSwitcher::load_default(),
            pin_controller: Some(system::family_pin::PinLockController::load_from_disk(
                pin_modal::current_unix_secs(),
            )),
            header_bg_opacity: DEFAULT_HEADER_BG_OPACITY,
            ..Default::default()
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(input) = ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(egui::Id::NULL)) {
            bp.system.bind_resume(input.clone());
            // Power requests queued before sleep are dropped by the same
            // monitor generation that invalidates launcher input.
            bp.power.bind_resume(input.clone());
            bp.last_resume_stamp = Some(input.stamp());
            bp.resume_input = Some(input);
        }
        if bp.active { bp.startup_movie.arm_entry(); }
        if bp.deck_mode() {
            bp.device = Device::Pad;
        }
        // Seed the cold-boot wall-clock baseline immediately on startup so a
        // subsequent chronyd step (> 60s) wakes Steam CM reconnect right away.
        bp.check_clock_jump();
        // `--bp-page=store:<app>|game:<app>|install:<app>|shots:<app>|search|
        // chat:<steam id>|library` opens a page right away (previews and checks).
        if let Some(arg) = std::env::args().find_map(|a| a.strip_prefix("--bp-page=").map(String::from)) {
            let (kind, id) = arg.split_once(':').unwrap_or((arg.as_str(), ""));
            let wide: u64 = id.parse().unwrap_or(0);
            let id = id.parse().unwrap_or(0);
            match kind {
                "library" => bp.tab = Tab::Library,
                "settings" => {
                    bp.settings.open_at(id as usize);
                    bp.stack.push(Page::Settings);
                }
                "store" => bp.stack.push(Page::StoreApp(id)),
                "wishlist" => bp.stack.push(Page::Wishlist),
                "shots" => bp.stack.extend([Page::StoreApp(id), Page::Shots(id, 0)]),
                "search" => {
                    bp.tab = Tab::Store;
                    bp.stack.push(Page::Search);
                    bp.search_osk_open = true;
                }
                "chat" => {
                    bp.tab = Tab::Friends;
                    bp.stack.extend([Page::Friend(wide), Page::Chat(ChatTarget::Friend(wide))]);
                }
                "group" => {
                    if let Some((group, room)) = id_pair(arg.as_str()) {
                        bp.tab = Tab::Friends;
                        bp.stack.extend([Page::Group(group), Page::Chat(ChatTarget::Group(group, room))]);
                    }
                }
                "game" => bp.stack.push(Page::Game(id)),
                "install" => bp.stack.push(Page::Install(id)),
                "profile" => bp.stack.push(Page::Profile(wide)),
                "profile-edit" => bp.stack.push(Page::ProfileEdit),
                _ => {}
            }
        }
        bp
    }

    pub fn enter(&mut self, ctx: &egui::Context) {
        if self.active {
            return;
        }
        // Returning from a hidden in-game surface must not discard a full
        // parked edit cache. If it cannot be parked, reopen its existing page.
        let keep_draft_page = !self.try_chat_navigation(None);
        self.active = true;
        self.startup_movie.arm_entry();
        self.handoff_tap = None;
        self.osk.cancel_confirm();
        self.fullscreen_asked = f64::NEG_INFINITY;
        self.fullscreen_sent = false;
        self.fullscreen_retries = 0;
        self.entered_at = ctx.input(|i| i.time);
        self.home_manage = None;
        if !keep_draft_page {
            self.tab = Tab::Home;
            self.truncate_pages(0);
        }
        self.qam_return_section = None;
        self.qam_bluetooth_return = None;
        self.menu = None;
        self.quick_access = None;
        self.game_gear_menu = None;
        self.library_filter_drawer = None;
        self.guide_chord_sheet = false;
        self.activate_product.close();
        self.discard_pin_modal();
        let _ = self.focus_arbitrator.close_all_overlays();
        self.header_bg_opacity = DEFAULT_HEADER_BG_OPACITY;
        self.enforce_pin_on_login(pin_modal::current_unix_secs());
        self.ensure_mandatory_pin_prompt(pin_modal::current_unix_secs());
        if !keep_draft_page {
            self.focus.current = None;
            self.chat_keys = false;
        }
        self.chat_emoticon_picker = false;
        self.library_search_open = false;
        self.search_osk_open = false;
        self.retire_status_draft();
        self.osk.reset_focus();
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    pub(crate) fn apply_focus_event(
        &mut self,
        ev: focus_arbitrator::FocusEvent,
    ) -> focus_arbitrator::FocusTransitionEffect {
        let eff = self.focus_arbitrator.apply_event(ev);
        if eff.layer_changed || eff.routing_changed || eff.intercept_changed || eff.refocus_launcher_window {
            // A cover then close in a single root pass must still retire the
            // original one-shot screenshot request.
            crate::overlay::revoke_pending_screenshot();
            tracing::debug!(
                ?ev,
                layer = ?eff.active_layer,
                game_app_id = ?eff.active_layer.game_app_id(),
                routing = ?eff.routing_target,
                intercept = eff.intercept_desired.as_mode_u32(),
                refocus_launcher = eff.refocus_launcher_window,
                "focus_arbitrator transition"
            );
        }
        eff
    }

    /// Reconcile the actual final foreground, not a sequence of noisy
    /// Open/Close events. In particular Launch -> Cloud in one frame must
    /// not pop the Cloud dialog or deliver old Launch confirmation.
    pub(crate) fn sync_modal_focus_arbitration(&mut self) {
        let cloud = self.cloud_conflict.is_open();
        let launch = self.launch_dialog;
        let modal = self.pin_modal_open() || cloud || launch
            || self.activate_product.is_open() || self.game_gear_menu.is_some()
            || self.library_filter_drawer.is_some() || self.shortcut_picker.is_some();
        self.prev_cloud_conflict_open = cloud;
        self.prev_launch_dialog_open = launch;
        let osk_owns = self.osk_open() && !self.pin_modal_open() && !cloud && !launch
            && self.menu.is_none() && self.quick_access.is_none()
            && self.game_gear_menu.is_none() && self.library_filter_drawer.is_none();
        let prior = self.focus_arbitrator.active_layer();
        self.focus_arbitrator.reconcile_modal_owner(modal, osk_owns);
        if self.focus_arbitrator.active_layer() != prior {
            crate::overlay::revoke_pending_screenshot();
        }
    }

    /// The root app's launch progress/error renderer must use this final
    /// owner after observing current Cloud and PIN state, not earlier flags.
    pub(crate) fn launch_modal_owns_input(&self) -> bool {
        self.launch_dialog && !self.pin_modal_open() && !self.cloud_conflict.is_open()
    }

    pub(crate) fn open_game_gear_menu(&mut self, id: AppId, now: f64) {
        self.close_library_filter_drawer();
        let had_gear = self.game_gear_menu.is_some();
        self.game_gear_menu = Some(steam_ui::game_menus::GameGearMenuState::new(id, now));
        if !had_gear {
            self.apply_focus_event(focus_arbitrator::FocusEvent::OpenModal);
        }
    }

    pub(crate) fn close_game_gear_menu(&mut self) {
        if self.game_gear_menu.take().is_some() {
            self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
        }
    }

    pub(crate) fn close_library_filter_drawer(&mut self) {
        if self.library_filter_drawer.take().is_some() {
            self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
        }
    }

    pub(crate) fn toggle_library_filter_drawer(&mut self, now: f64) {
        if self.library_filter_drawer.is_some() {
            self.close_library_filter_drawer();
        } else {
            self.close_game_gear_menu();
            self.library_filter_drawer =
                Some(steam_ui::library::LibraryFilterDrawerState::new(now));
            self.apply_focus_event(focus_arbitrator::FocusEvent::OpenModal);
        }
    }

    /// Consume the Library `Y` opening frame before the base grid gets any A/D-pad,
    /// LB/RB or pointer actions. The overlay begins reading the existing sort on paint.
    fn consume_library_sort_open(&mut self, page: &Page, presses: &[(Press, bool)], now: f64) -> bool {
        if *page != Page::Tab(Tab::Library) || self.library_search_open || !self.should_route_start_to_page(page)
            || !presses.iter().any(|(press, _)| matches!(press, Press::Y))
            || presses.iter().any(|(press, _)| matches!(press, Press::Guide | Press::QuickAccess))
        {
            return false;
        }
        self.library_filter_drawer = Some(steam_ui::library::LibraryFilterDrawerState::sort_menu(now));
        self.apply_focus_event(focus_arbitrator::FocusEvent::OpenModal);
        true
    }

    pub(crate) fn close_m3_overlays(&mut self) {
        self.close_game_gear_menu();
        self.close_library_filter_drawer();
    }

    fn root_drawer_owner(&self) -> (bool, bool, bool, bool) {
        (self.menu.is_some(), self.quick_access.is_some(),
            self.game_gear_menu.is_some(), self.library_filter_drawer.is_some())
    }

    pub fn open_quick_access(&mut self, ctx: &egui::Context, section: quick_access::Section, now: f64) {
        self.qam_soundtrack_return = None;
        self.force_quit = None;
        self.qam_voice_return = None;
        self.close_m3_overlays();
        self.support_pending = None;
        self.store_handoff = None;
        self.menu = None;
        self.system.refresh_now(Some(ctx));
        if let Some(qa) = &mut self.quick_access {
            qa.open_to(section, now);
        } else {
            self.quick_access = Some(quick_access::QuickAccess::new(now, section));
        }
        self.apply_focus_event(focus_arbitrator::FocusEvent::OpenRightQam);
        ctx.request_repaint();
    }

    pub fn open_menu(&mut self, now: f64) {
        self.qam_soundtrack_return = None;
        self.force_quit = None;
        self.qam_return_section = None;
        self.qam_bluetooth_return = None;
        self.qam_voice_return = None;
        self.close_m3_overlays();
        self.support_pending = None;
        self.store_handoff = None;
        self.quick_access = None;
        let steam_skin = self.is_steam_skin();
        self.menu = Some(menu::Menu::open_from(self.menu.take(), now, steam_skin));
        self.apply_focus_event(focus_arbitrator::FocusEvent::OpenLeftMenu);
    }

    pub(super) fn open_activate_product(&mut self, owner: SteamId, frame: u64) {
        self.close_m3_overlays();
        self.menu = None;
        self.quick_access = None;
        self.support_pending = None;
        self.store_handoff = None;
        self.chat_emoticon_picker = false;
        self.osk.reset_focus();
        self.activate_product.open(owner, frame);
        self.apply_focus_event(focus_arbitrator::FocusEvent::OpenModal);
    }

    /// Request an application exit from Big Picture; if an active download is
    /// running, delegates to `SteamApp::request_exit` rather than quitting immediately.
    pub(crate) fn has_active_downloads(state: &client::State) -> bool {
        !state.download_queue.is_empty()
            || state
                .downloads
                .values()
                .any(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
    }

    /// Open the fullscreen Family View / Lock Screen PIN modal.
    pub(crate) fn open_pin_modal(&mut self, purpose: pin_modal::PinModalPurpose, now_secs: u64) {
        if self.pin_controller.as_ref().is_some_and(|ctrl| ctrl.mandatory_required()) {
            self.ensure_mandatory_pin_prompt(now_secs);
            return;
        }
        self.install_pin_modal(pin_modal::PinLockModal::open(purpose, now_secs));
    }

    fn install_pin_modal(&mut self, modal: pin_modal::PinLockModal) {
        self.discard_pin_modal();
        self.close_m3_overlays();
        self.menu = None;
        self.quick_access = None;
        self.support_pending = None;
        self.store_handoff = None;
        self.chat_emoticon_picker = false;
        self.osk.reset_focus();
        self.pin_modal = Some(modal);
        self.apply_focus_event(focus_arbitrator::FocusEvent::OpenModal);
    }

    fn ensure_mandatory_pin_prompt(&mut self, now_secs: u64) {
        let Some(challenge) = self.pin_controller.as_ref().and_then(|ctrl| ctrl.mandatory_challenge()) else {
            return;
        };
        if self.pin_modal.as_ref().is_some_and(|modal| modal.mandatory_challenge() == Some(challenge)) {
            return;
        }
        self.retire_pin_input();
        self.install_pin_modal(pin_modal::PinLockModal::open_mandatory(challenge, now_secs));
    }

    fn retire_pin_input(&mut self) {
        self.queued.clear();
        self.modal_keys.clear();
        self.pointer_hint = None;
        self.handoff_tap = None;
        self.osk.cancel_confirm();
        self.pin_input_boundary = true;
    }

    /// Rotate the existing launcher focus/input fence so controls held before
    /// a new mandatory challenge cannot be interpreted as fresh PIN entries.
    fn apply_pin_input_boundary(&mut self, ctx: &egui::Context) {
        if !std::mem::take(&mut self.pin_input_boundary) { return; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            input::pad_focus_changed(ctx, false);
            input::pad_focus_changed(ctx, handoff::focused(ctx));
        }
        // The producer's next focus generation baselines held controls. Drop
        // already-delivered old edges but retain actual connection inventory.
        let last_connected = self.pad.as_ref().and_then(|rx| rx.try_iter().filter_map(|event|
            if let PadEvent::Connected(n) = event { Some(n) } else { None }).last());
        if let Some(n) = last_connected { self.controllers_connected(n); }
        self.queued.clear();
        self.modal_keys.clear();
        self.pointer_hint = None;
        self.handoff_tap = None;
        self.osk.cancel_confirm();
        ctx.stop_dragging();
        ctx.request_repaint();
    }

    pub(crate) fn retire_pin_session(&mut self) {
        let had_pin = self.pin_modal.is_some()
            || self.pin_controller.as_ref().is_some_and(|ctrl| ctrl.mandatory_required());
        self.discard_pin_modal();
        self.pin_session_scope = None;
        if let Some(ctrl) = &mut self.pin_controller {
            ctrl.retire_mandatory();
            ctrl.bind_session_owner(None);
        }
        if had_pin { self.retire_pin_input(); }
    }

    fn sync_pin_session_scope(
        &mut self, scope: Option<system::family_pin::PinSessionScope>, now_secs: u64,
    ) {
        if self.pin_session_scope != scope {
            // A verified old session cannot donate an unlock or draft to the next.
            if self.pin_session_scope.is_some() || self.pin_modal.as_ref().is_some_and(|m| m.mandatory_challenge().is_some()) {
                self.retire_pin_session();
            }
            self.pin_session_scope = scope;
            if let Some(scope) = scope {
                if let Some(ctrl) = &mut self.pin_controller {
                    ctrl.tick(now_secs);
                    if ctrl.mandatory_required() {
                        ctrl.bind_pending_mandatory(scope);
                    } else {
                        ctrl.engage_mandatory(system::family_pin::MandatoryPinTrigger::Login, Some(scope));
                    }
                }
            }
        }
        self.ensure_mandatory_pin_prompt(now_secs);
    }

    /// Returns `true` when `surface` is currently restricted by Family View PIN.
    pub(crate) fn is_surface_pin_restricted(
        &self,
        surface: system::family_pin::RestrictedSurface,
    ) -> bool {
        self.pin_controller
            .as_ref()
            .is_some_and(|ctrl| !ctrl.can_access_surface(surface))
    }

    /// Returns `true` when Family View / Lock Screen PIN is configured and
    /// currently locked or in cooldown (consumed by Decky `window.securitystore`).
    pub(crate) fn is_lock_screen_active(&self) -> bool {
        self.pin_controller.as_ref().is_some_and(|ctrl| {
            ctrl.mandatory_required() || (ctrl.is_configured()
                && matches!(
                    ctrl.state(),
                    system::family_pin::PinLockState::Locked
                        | system::family_pin::PinLockState::CooldownUntil(_)
                ))
        })
    }

    /// Persist the current Family View PIN record and policy to disk (atomic, `0600` on Linux).
    pub(crate) fn persist_pin_controller(&self) {
        if let Some(ctrl) = &self.pin_controller
            && let Err(err) = ctrl.save_to_disk()
        {
            tracing::warn!(%err, "failed to persist Family View PIN state");
        }
    }

    /// Enforce `lock_on_login` Family View PIN policy when entering Big Picture or signing in.
    /// Returns `true` if the PIN lock screen was engaged.
    pub(crate) fn enforce_pin_on_login(&mut self, now_secs: u64) -> bool {
        let should_lock = self.pin_controller.as_mut().is_some_and(|ctrl| {
            ctrl.tick(now_secs);
            ctrl.engage_mandatory(system::family_pin::MandatoryPinTrigger::Login, self.pin_session_scope)
        });
        if should_lock {
            self.discard_pin_modal();
            self.retire_pin_input();
            self.ensure_mandatory_pin_prompt(now_secs);
        }
        should_lock
    }

    /// The settled system wake (not just logind reconnecting) reconciles an
    /// uncertain Suspend. Capability probing stays on the ordinary menu path.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn on_system_wake_confirmed(&mut self) {
        self.power.on_wake_confirmed();
        self.startup_movie.confirmed_wake();
    }

    /// Enforce `lock_on_wake` Family View PIN policy when the device resumes from sleep.
    /// Returns `true` if the PIN lock screen was engaged.
    pub(crate) fn on_wake_from_sleep(&mut self, now_secs: u64) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.saw_prepare_for_sleep = false;
        }
        self.apply_focus_event(focus_arbitrator::FocusEvent::SystemWakeFromSleep);
        let should_lock = self.pin_controller.as_mut().is_some_and(|ctrl| {
            ctrl.tick(now_secs);
            ctrl.engage_mandatory(system::family_pin::MandatoryPinTrigger::Wake, self.pin_session_scope)
        });
        if self.pin_modal.is_some() {
            self.focus.current = None;
            self.focus.by_pointer = false;
        }
        if should_lock {
            self.pin_pending_toast = Some(t!("Lock on wake from sleep").to_owned());
            // Even an existing unlock, disable or setup modal is from the old wake.
            self.discard_pin_modal();
            self.retire_pin_input();
            self.ensure_mandatory_pin_prompt(now_secs);
        } else if let Some(modal) = &mut self.pin_modal {
            // Even without a new wake challenge there is a real input
            // boundary. Keep any existing protection but not its old entry,
            // retargeted focus or pre-resume gestures.
            modal.retire_entry_after_wake();
            self.pin_pending_toast = None;
            self.retire_pin_input();
        }
        should_lock
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn poll_resume_pin_lock(&mut self) {
        let Some(input) = &self.resume_input else {
            return;
        };
        let stamp = input.stamp();
        if self.last_resume_stamp == Some(stamp) {
            return;
        }
        self.last_resume_stamp = Some(stamp);
        if !input.accepts(stamp) {
            self.saw_prepare_for_sleep = true;
        } else if self.saw_prepare_for_sleep {
            self.saw_prepare_for_sleep = false;
            self.on_wake_from_sleep(pin_modal::current_unix_secs());
        }
    }

    /// Set the Steam Game Mode top header background opacity (`0.0..=0.90`),
    /// falling back to `0.90` on non-finite (`NaN`/`inf`) inputs.
    pub(crate) fn set_header_bg_opacity(&mut self, opacity: f32) {
        self.header_bg_opacity = if opacity.is_finite() {
            opacity.clamp(0.0, DEFAULT_HEADER_BG_OPACITY)
        } else {
            DEFAULT_HEADER_BG_OPACITY
        };
    }

    /// Mutable access to the single shared Family View / Lock Screen PIN controller.
    pub(crate) fn pin_controller_mut(&mut self) -> &mut system::family_pin::PinLockController {
        self.pin_controller
            .get_or_insert_with(system::family_pin::PinLockController::unconfigured)
    }

    /// Ordinary Family View may return. Mandatory policy never closes merely
    /// because a caller requested modification/dismissal of the current popup.
    pub(crate) fn close_pin_modal(&mut self) {
        if self.pin_controller.as_ref().is_some_and(|ctrl| ctrl.mandatory_required()) {
            if let Some(modal) = &mut self.pin_modal { modal.retire_entry(); }
            self.retire_pin_input();
            self.ensure_mandatory_pin_prompt(pin_modal::current_unix_secs());
            return;
        }
        self.discard_pin_modal();
    }

    fn discard_pin_modal(&mut self) {
        if let Some(mut modal) = self.pin_modal.take() {
            modal.wipe_draft();
            self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
        }
    }

    pub(crate) fn pin_modal_open(&self) -> bool {
        self.pin_modal.is_some()
    }

    fn gate_pin_surface(&mut self, surface: system::family_pin::RestrictedSurface) -> bool {
        if !self.is_surface_pin_restricted(surface) {
            return false;
        }
        self.pin_pending_toast = Some(t!("Restricted by Family View PIN").to_owned());
        self.open_pin_modal(
            pin_modal::PinModalPurpose::Unlock,
            pin_modal::current_unix_secs(),
        );
        true
    }

    pub fn is_deck_preview(&self) -> bool {
        self.deck_preview
    }

    pub fn enter_requested(&mut self, ctx: &egui::Context, deck_preview: bool, windowed: bool) {
        if self.windowed != windowed || self.deck_preview != deck_preview {
            self.leave(ctx);
            if self.active { return; }
            self.windowed = windowed;
            self.deck_preview = deck_preview;
        }
        self.enter(ctx);
    }

    /// Returns whether the desktop window should be shown and raised.
    fn handle_pad_press(&mut self, ctx: &egui::Context, press: Press, focused: bool, playing: bool) -> bool {
        if focused && self.active {
            self.queued.push(press);
        } else if press == Press::Guide && (focused || !playing) {
            if !self.active {
                self.enter_requested(ctx, false, false);
            }
            self.device = Device::Pad;
            return true;
        }
        false
    }

    pub(crate) fn observe_settings_family(
        &mut self, state: &client::State, event: &client::Event, received: Option<FamilyReceiptStamp>,
    ) {
        self.settings.observe_family_event(state, event, received);
    }

    pub fn on_event(&mut self, event: &client::Event, client: &client::Client, my_id: SteamId, actions: &mut Vec<Action>) {
        self.bind_chat_account_with_notice(my_id, actions);
        if matches!(event, client::Event::Link(link) if !matches!(link, client::Link::Online))
            || matches!(event, client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
                | client::Event::LoginFailed(_) | client::Event::LoginCancelled | client::Event::ConnectionError { .. }
                | client::Event::GameStarted { .. })
        { self.clear_controller_property_returns(); }
        if matches!(event, client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
            | client::Event::LoginFailed(_) | client::Event::LoginCancelled | client::Event::ConnectionError { .. }
            | client::Event::GameStarted { .. })
        {
            self.qam_return_section = None;
            self.qam_bluetooth_return = None;
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if matches!(event, client::Event::Link(_) | client::Event::LoggedOut { .. }
            | client::Event::LoggedIn { .. } | client::Event::LoginFailed(_)
            | client::Event::ConnectionError { .. } | client::Event::LoginCancelled)
        {
            screens::controller_view::invalidate(self);
            screens::controller_templates_preview::invalidate(self);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(Page::CancelDownload(review)) = self.stack.last_mut() {
            review.observe(event);
        }
        if let client::Event::Achievements { app_id, .. } = event {
            self.asked.remove(app_id);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.workshop.event(event);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.manage.family_event(event, my_id);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(event, client::Event::LoggedOut { .. } | client::Event::LoggedIn { .. }
            | client::Event::LoginFailed(_) | client::Event::ConnectionError { .. } | client::Event::LoginCancelled)
        {
            self.home_manage = None;
            self.settings.layout = Default::default();
            self.slot.retire();
            // Invalidate an uncommitted compatibility draft, including a same-account relogin.
            self.compat_cache = None;
            self.odin_display_cache = None;
        }
        self.profile.on_event(event, client, my_id, actions);
        self.observe_clock_event(event);
        if let client::Event::KeyActivated(res) = event {
            self.activate_product.on_key_activated(res);
        }
        if matches!(event, client::Event::Link(link) if !matches!(link, client::Link::Online))
            || matches!(event, client::Event::ConnectionError { .. } | client::Event::LoginFailed(_)
                | client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. } | client::Event::LoginCancelled)
        {
            input::reset_voice_ptt();
            self.support_pending = None;
            self.store_handoff = None;
            self.market_requested = None;
            self.cloud_conflict.close();
            if matches!(event, client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
                | client::Event::LoginFailed(_) | client::Event::LoginCancelled) {
                // Includes a relogin to the same owner; no old capability survives.
                self.retire_pin_session();
                if matches!(event, client::Event::LoggedIn { .. }) {
                    self.enforce_pin_on_login(pin_modal::current_unix_secs());
                }
            } else {
                // A transient network event is not a grant or a reason to dismiss
                // a still-current mandatory product prompt.
                self.close_pin_modal();
            }
            self.activate_product.on_disconnect_or_account_change(matches!(
                event,
                client::Event::LoggedIn { .. }
                    | client::Event::LoggedOut { .. }
                    | client::Event::LoginFailed(_)
                    | client::Event::LoginCancelled
            ));
        }
    }


    pub(crate) fn reset_achievement_requests(&mut self) {
        self.asked.clear();
    }

    pub(crate) fn on_language_changed(&mut self, language: &'static str) {
        self.reset_achievement_requests();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.workshop.set_language(language);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = language;
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn is_game_running(&self) -> bool {
        self.playback != Playback::Idle
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn running_app_id(&self) -> Option<AppId> {
        self.playback.profile()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn is_shortcut_running(&self) -> bool {
        matches!(self.playback, Playback::Shortcut { .. } | Playback::Multiple)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn invalidate_pad_inventory(&mut self) {
        self.settings.invalidate_pad_inventory();
    }

    fn bind_chat_account_with_notice(&mut self, owner: SteamId, actions: &mut Vec<Action>) {
        if self.bind_chat_account(owner) {
            actions.push(Action::Toast(t!("Product key entry closed because the account changed.").to_owned()));
        }
    }

    fn bind_chat_account(&mut self, owner: SteamId) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.workshop.bind(owner);
        if !self.drafts.bind(owner) {
            return false;
        }
        let activation_closed = self.activate_product.is_open();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        collections::reset(self);
        // The model is applied before on_event. Logout and failed login reset its id to zero.
        self.asked.clear();
        input::reset_voice_ptt();
        // Profile drafts, picker state and deferred saves belong to the old login.
        self.profile = Default::default();
        self.query.clear();
        self.query_changed = 0.0;
        self.manage = Default::default();
        self.library_filter = None;
        self.submitted.clear();
        self.search_osk_open = false;
        self.retire_status_draft();
        self.library_query.clear();
        self.library_search_open = false;
        self.library_cache = None;
        self.install_plan_cache = None;
        self.install = None;
        self.shortcut_picker = None;
        self.chat_for = None;
        self.chat_layout_cache = None;
        self.chat_nudge = 0.0;
        self.chat_edges = (false, false);
        self.chat_keys = false;
        self.chat_emoticon_picker = false;
        self.osk.reset_focus();
        self.osk.cancel_confirm();
        self.handoff_tap = None;
        self.queued.clear();
        self.modal_keys.clear();
        self.pointer_hint = None;
        self.quick_access = None;
        self.guide_chord_sheet = false;
        self.menu = None;
        self.cloud_conflict.close();
        self.activate_product.close();
        self.retire_pin_session();
        let _ = self.focus_arbitrator.close_all_overlays();
        self.pin_pending_toast = None;
        self.chat_navigation_notice = None;
        self.focus = Default::default();
        self.memory.clear();
        self.scroll.clear();
        #[cfg(target_os = "linux")]
        { self.media = Default::default(); }
        self.home_manage = None;
        // The stack may contain account-specific search, media or installation pages.
        // Leave video_on intact until the screen dispatcher stops the player.
        self.qam_return_section = None;
        self.qam_bluetooth_return = None;
        self.truncate_pages(0);
        self.support_pending = None;
        self.store_handoff = None;
        self.market_requested = None;
        self.tab = Tab::Home;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.odin.close_for_account_change();
        activation_closed
    }

    fn chat_page_open(&self, target: ChatTarget) -> bool {
        self.active && !self.chat_input_blocked && !self.launch_dialog && self.menu.is_none()
            && self.quick_access.is_none() && !self.activate_product.is_open()
            && !self.pin_modal_open()
            && self.stack.last() == Some(&Page::Chat(target))
    }

    /// Is this exact private conversation the currently open native chat page?
    /// No stale history/composer, group identity or covered page may claim it.
    pub(crate) fn direct_chat_open(&self, friend: SteamId) -> bool {
        self.chat_page_open(ChatTarget::Friend(friend))
    }

    fn chat_back_frame(ctx: &egui::Context) -> bool {
        ctx.data(|d| d.get_temp::<u64>(Id::unique("bp-chat-back-frame"))) == Some(ctx.cumulative_frame_nr())
    }

    fn w41_chat_back_batch(presses: &mut Vec<(Press, bool)>, native_chat: bool, replay: bool) -> bool {
        if replay {
            presses.clear();
            return false;
        }
        if !native_chat {
            return false;
        }
        let Some(back) = presses.iter().find(|(press, _)| *press == Press::B).copied() else {
            return false;
        };
        presses.clear();
        presses.push(back);
        true
    }

    fn is_chat_escape_repeat(event: &egui::Event) -> bool {
        matches!(event, egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: true, .. })
    }

    fn consume_chat_search_back(&mut self, ctx: &egui::Context, app: &SteamApp, target: ChatTarget,
        ime_edge: bool) -> bool {
        if !self.chat_emoticon_picker || !self.drafts.emoticon_search.editing {
            return false;
        }
        let frame = ctx.cumulative_frame_nr();
        let scope = chat_drafts::EmoticonSearch::scope(app.state.steam_id, app.qam_identity_epochs().0,
            app.state.launch_epoch, target, self.page_focus_epoch, self.is_steam_skin()).with((self.in_game(), ctx.viewport_id()));
        if self.chat_for != Some(target) || !self.chat_visible(target, ctx)
            || !self.drafts.emoticon_search.current(scope, frame)
        {
            // A vanished visit can retire its input, never close another visit.
            self.drafts.emoticon_search = Default::default();
            return true;
        }
        let editor = scope.with("emoticon-search").with("query");
        let native = self.drafts.emoticon_search.cancel_native_preedit();
        if native || (ime_edge && ctx.memory(|m| m.has_focus(editor))) {
            ctx.memory_mut(|m| m.surrender_focus(editor));
            egui::TextEdit::store_state(ctx, editor, Default::default());
            self.drafts.emoticon_search.fence_native_cancel(frame);
        } else {
            self.drafts.emoticon_search.queue_back();
        }
        true
    }

    fn chat_visible(&self, target: ChatTarget, ctx: &egui::Context) -> bool {
        self.chat_page_open(target)
            && ctx.input(|i| i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true)
                && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
    }

    /// This only admits a layout to the existing language cycle. It does not
    /// change which fields can submit, learn, or access account assets.
    fn launcher_chat_pinyin(
        &self, state: &client::State, ctx: &egui::Context, page: &Page,
    ) -> bool {
        let Page::Chat(target) = *page else { return false; };
        self.is_steam_skin() && !self.in_game() && self.chat_keys
            && self.chat_for == Some(target) && self.chat_visible(target, ctx)
            && ctx.viewport_id() == egui::ViewportId::ROOT && handoff::focused(ctx)
            && !self.is_lock_screen_active() && !self.launch_modal_owns_input()
            && self.game_gear_menu.is_none() && self.library_filter_drawer.is_none()
            && !self.cloud_conflict.is_open() && !self.guide_chord_sheet && self.shortcut_picker.is_none()
            && !self.chat_emoticon_picker && !self.drafts.emoticon_search.editing
            && !self.drafts.quick_chat_open()
            && !settings::quick_chat_host::private_surface(self, ctx)
            && state.phase == client::state::Phase::LoggedIn && state.launch_epoch != 0
            && self.drafts.accepts_editor_input_for(state, target)
            && ctx.data(|d| d.get_temp::<Option<String>>(Id::unique(("bp-chat-pending-url", target))))
                .flatten().is_none()
    }

    /// Account assets belong to this native launcher chat visit, not to a
    /// generic shared OSK, another recipient, or the game/text-injection layer.
    fn chat_osk_asset_scope(
        &self, state: &client::State, ctx: &egui::Context, page: &Page, visit: u64,
    ) -> Option<Id> {
        let Page::Chat(target) = *page else { return None; };
        if self.in_game()
            || !self.is_steam_skin()
            || !self.chat_keys
            || self.chat_for != Some(target)
            || !self.chat_visible(target, ctx)
            || self.page_focus_epoch != visit
            || !handoff::focused(ctx)
            || self.chat_emoticon_picker
            || self.game_gear_menu.is_some()
            || self.library_filter_drawer.is_some()
            || self.cloud_conflict.is_open()
            || self.guide_chord_sheet
            || self.shortcut_picker.is_some()
            || self.launch_modal_owns_input()
            || self.is_lock_screen_active()
            || state.phase != client::state::Phase::LoggedIn
            || !state.online()
            || state.steam_id == 0
            || state.launch_epoch == 0
            || !self.drafts.accepts_editor_input(state)
        {
            return None;
        }
        let eligible = match target {
            ChatTarget::Friend(peer) => peer != 0 && peer != state.steam_id
                && state.friends.get(&peer) == Some(&model::Relationship::Friend),
            ChatTarget::Group(group, room) => state.chat_groups.get(&group)
                .and_then(|g| g.channel(room)).is_some_and(|ch| !ch.voice_allowed),
        };
        let pending_link = ctx.data(|d| d.get_temp::<Option<String>>(
            Id::unique(("bp-chat-pending-url", target)))).flatten().is_some();
        (eligible && !pending_link).then(|| Id::unique(("bp-chat-osk-assets",
            state.steam_id, state.launch_epoch, target, visit)))
    }

    pub fn navigate(&mut self, ctx: &egui::Context, page: &str, arg: Option<&str>) -> bool {
        if !self.active {
            return false;
        }
        let now = ctx.input(|i| i.time);
        let id_after = |prefix: &str| arg?.strip_prefix(prefix)?.parse().ok();
        match (page, arg) {
            ("store", Some("cart")) => self.open(Page::Cart, now),
            ("store", Some("wishlist")) | ("wishlist", _) => self.open(Page::Wishlist, now),
            ("store", Some("discovery")) => self.open(Page::DiscoveryQueue(0), now),
            ("store", Some(value)) if let Some(pos) = value.strip_prefix("discovery/").and_then(|s| s.parse::<usize>().ok()) => {
                self.open(Page::DiscoveryQueue(pos), now);
            }
            ("store", _) if let Some(id) = id_after("app:") => self.open(Page::StoreApp(id), now),
            ("market", Some("history")) => self.open(Page::Market(MarketTab::History), now),
            ("market", Some("listings")) => self.open(Page::Market(MarketTab::Listings), now),
            ("market", _) => self.open(Page::Market(MarketTab::BuyOrders), now),
            ("library", _) if let Some(id) = id_after("install:") => self.open(Page::Install(id), now),
            // Notifications and the shared shell use a plain decimal app ID.
            ("library", Some(value)) if value.bytes().all(|c| c.is_ascii_digit())
                && let Ok(id @ 1..) = value.parse::<AppId>() => self.open(Page::Game(id), now),
            #[cfg(target_os = "linux")]
            ("screenshots", Some(value)) if let Ok(id @ 1..) = value.parse::<AppId>() => self.open(Page::Media(id), now),
            ("downloads", None) => self.switch_tab(Tab::Downloads, now, true),
            ("library", None) => self.switch_tab(Tab::Library, now, true),
            ("store", None) => self.switch_tab(Tab::Store, now, true),
            ("settings", None) => self.open(Page::Settings, now),
            // The shared notification producers already emit these exact
            // deep links. In native Steam Game Mode, keep the current
            // launcher visit and its ordinary Settings/PIN navigation.
            ("settings", Some(section @ ("family" | "security"))) if self.is_steam_skin() && !self.in_game() => {
                let target = if section == "family" { settings::FAMILY_READOUT } else { settings::SECURITY };
                // Do not even stage a new section while Family View owns
                // this route. open_settings_at also goes through open_page's
                // usual authorization; never convert a PIN refusal to desktop.
                if !self.gate_pin_surface(system::family_pin::RestrictedSurface::Settings) {
                    self.open_settings_at(target, now);
                }
            }
            ("profile", arg) => {
                let (dest, edit_sec) = profile::parse_route(0, arg);
                if let Some(sec) = edit_sec {
                    self.profile.edit.section = sec;
                }
                self.open(dest, now);
            }
            ("community" | "workshop" | "hub" | "inventory" | "workshop_item" | "guides" | "discussions" | "thread" | "achievements" | "user_files", _) => self.open(Page::Embedded(page.into(), arg.map(str::to_owned)), now),
            _ => {
                // This handoff runs after show(). The desktop will navigate
                // the registry itself, invalidating the last embedded route.
                self.leave(ctx);
                if self.active {
                    // A rejected draft transition owns this route; do not
                    // publish it to the desktop registry as a fallback.
                    ctx.request_repaint();
                    return true;
                }
                self.embedded = None;
                return false;
            }
        }
        ctx.request_repaint();
        true
    }

    fn launch_menu_has_cover(&self) -> bool {
        self.pin_modal_open() || self.cloud_conflict.is_open() || self.activate_product.is_open()
            || self.is_lock_screen_active() || self.osk_open() || self.shortcut_picker.is_some()
            || self.guide_chord_sheet || self.game_gear_menu.is_some()
            || self.library_filter_drawer.is_some() || self.force_quit.is_some()
            || self.chat_input_blocked || self.in_game()
    }

    pub(crate) fn launch_menu_can_transfer(&self) -> bool {
        self.active && self.is_steam_skin() && self.launch_modal_owns_input()
            && self.launch_menu_handoff.is_none()
            && self.menu.is_none() && self.quick_access.is_none()
            && !self.launch_menu_has_cover()
    }

    /// Baseline the existing pad producer exactly as the mandatory PIN
    /// boundary does. A Guide chord's eventual release, held A/B, and delayed
    /// old-generation edges do not become native drawer input.
    fn fence_launch_menu_input(&mut self, ctx: &egui::Context) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            input::pad_focus_changed(ctx, false);
            input::pad_focus_changed(ctx, handoff::focused(ctx));
        }
        let last_connected = self.pad.as_ref().and_then(|rx| rx.try_iter().filter_map(|event|
            if let PadEvent::Connected(n) = event { Some(n) } else { None }).last());
        if let Some(n) = last_connected { self.controllers_connected(n); }
        self.queued.clear();
        self.modal_keys.clear();
        self.pointer_hint = None;
        self.handoff_tap = None;
        self.osk.cancel_confirm();
        self.wheel = 0.0;
        ctx.stop_dragging();
        // Discard the transition's own confirm/back/open edges, not text.
        ctx.input_mut(|i| i.events.retain(|event| !matches!(event,
            egui::Event::Key { key: egui::Key::Enter | egui::Key::Space | egui::Key::Escape
                | egui::Key::Home | egui::Key::F2, .. }
            | egui::Event::PointerButton { .. } | egui::Event::Touch { .. })));
        ctx.request_repaint();
    }

    pub(crate) fn begin_launch_menu(&mut self, ctx: &egui::Context,
        ticket: crate::launch_popup::LaunchMenuTicket, target: crate::launch_popup::LaunchMenuTarget,
    ) -> bool {
        use crate::launch_popup::LaunchMenuTarget;
        if !self.launch_menu_can_transfer() || !handoff::focused(ctx) || ctx.will_discard() { return false; }
        let now = ctx.input(|i| i.time);
        let mut bridge = LaunchMenuHandoff { ticket, first_paint: None, last_input_frame: None, input: TopLevelInputFence::default() };
        let _ = bridge.observe(ctx, true);
        self.fence_launch_menu_input(ctx);
        self.launch_dialog = false;
        self.sync_modal_focus_arbitration();
        match target {
            LaunchMenuTarget::Guide => self.open_menu(now),
            LaunchMenuTarget::QuickAccess => self.open_quick_access(ctx, quick_access::Section::System, now),
        }
        self.launch_menu_handoff = Some(bridge);
        ctx.request_repaint();
        true
    }

    /// A native drawer—not the launch card—owns input until its normal
    /// close animation completes. Never manufacture a popup on return.
    /// If the exact ticket retired under it, drop its drawer and its edges.
    pub(crate) fn reconcile_launch_menu(&mut self, ctx: &egui::Context,
        current: Option<crate::launch_popup::LaunchMenuTicket>, popup_instance: Option<u64>, higher: bool,
    ) -> bool {
        if self.retired_launch_menu_instance != popup_instance {
            self.retired_launch_menu_instance = None;
        }
        let retired = self.retired_launch_menu_instance.is_some();
        let Some(bridge) = self.launch_menu_handoff.as_ref() else { return retired; };
        let drawer = self.menu.is_some() || self.quick_access.is_some();
        let same_ticket = current == Some(bridge.ticket);
        let live = same_ticket && !higher
            && self.active && self.is_steam_skin() && !self.launch_menu_has_cover()
            && handoff::focused(ctx);
        if live && drawer { return true; }
        // A terminal event can precede GameStarted/retirement, leaving the
        // old Launching struct allocated. Suppress only that old instance,
        // never an unrelated new popup or a genuine Failed card.
        if !same_ticket && popup_instance == Some(bridge.ticket.popup_instance()) {
            self.retired_launch_menu_instance = popup_instance;
        }
        self.launch_menu_handoff = None;
        if drawer {
            self.menu = None;
            self.quick_access = None;
            if matches!(self.focus_arbitrator.active_layer(),
                focus_arbitrator::ForegroundLayer::LeftSteamMenu | focus_arbitrator::ForegroundLayer::RightQam)
            {
                self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
            }
        }
        self.fence_launch_menu_input(ctx);
        self.retired_launch_menu_instance.is_some()
    }

    fn launch_menu_input_block(&mut self, ctx: &egui::Context) -> TopLevelInputBlock {
        let Some(bridge) = self.launch_menu_handoff.as_mut() else { return TopLevelInputBlock::default(); };
        let block = bridge.observe(ctx, false);
        // Even after the first paint, a keyboard auto-repeat cannot become a
        // new opener, confirmation or Back on this handed-off surface.
        ctx.input_mut(|i| i.events.retain(|event| !matches!(event,
            egui::Event::Key { key: egui::Key::Enter | egui::Key::Space | egui::Key::Escape
                | egui::Key::Home | egui::Key::F2, repeat: true, .. })));
        if block.blocks_activation() {
            self.queued.clear();
            self.modal_keys.clear();
            self.pointer_hint = None;
            self.handoff_tap = None;
            ctx.stop_dragging();
            ctx.input_mut(|i| i.events.retain(|event| !matches!(event,
                egui::Event::Key { .. } | egui::Event::PointerButton { .. } | egui::Event::Touch { .. })));
            if block.unsettled || ctx.input(|i| !i.pointer.any_down()
                && ![egui::Key::Enter, egui::Key::Space, egui::Key::Escape, egui::Key::Home, egui::Key::F2]
                    .iter().any(|k| i.key_down(*k))) {
                ctx.request_repaint();
            }
        }
        block
    }

    // The error belongs to the root viewport. Never replay its dismissal
    // as Enter on the next page or let a second press reach the game tile.
    pub(crate) fn take_launch_failure(&mut self, focused: bool) -> bool {
        self.take_launch_failure_batch(focused, client::STANDALONE_ARM && self.is_steam_skin())
    }

    fn take_launch_failure_batch(&mut self, focused: bool, split_axes: bool) -> bool {
        let (direction, accept, scroll, back) = if split_axes {
            let (mut direction, mut accept, mut scroll, mut back) = (0, false, 0, false);
            for press in self.queued.drain(..) {
                match press {
                    Press::Move(Dir::Right) => direction = 1,
                    Press::Move(Dir::Left) => direction = -1,
                    Press::Move(Dir::Down) => scroll = 1,
                    Press::Move(Dir::Up) => scroll = -1,
                    Press::A => accept = true,
                    Press::B => back = true,
                    _ => {}
                }
            }
            // Same root input retirement as the preparation-card drain;
            // only the failure reader splits horizontal actions from body scrolling.
            self.modal_keys.clear();
            self.pointer_hint = None;
            self.handoff_tap = None;
            self.osk.discard_presses();
            self.osk.set_confirm_down(false);
            // Reading takes precedence over simultaneous action selection or A.
            if scroll != 0 { direction = 0; accept = false; }
            (direction, accept, scroll, back)
        } else {
            let (direction, accept, back) = self.take_launch_progress_pad();
            (direction, accept, 0, back)
        };
        self.failure_pad = Some(if focused && !back { (direction, accept, scroll) } else { (0, false, 0) });
        focused && back
    }

    pub(crate) fn take_launch_failure_pad(&mut self) -> (i8, bool, i8) {
        self.failure_pad.take().unwrap_or_default()
    }

    // Consume preparation-card controls in this frame, never inject A into the
    // following page/game when preparation ends between two rendered frames.
    pub(crate) fn take_launch_progress_pad(&mut self) -> (i8, bool, bool) {
        self.take_launch_progress_batch(false).0
    }

    pub(crate) fn take_launch_progress_controls(&mut self, ctx: &egui::Context, allow_menu: bool)
        -> ((i8, bool, bool), Option<crate::launch_popup::LaunchMenuTarget>)
    {
        use crate::launch_popup::LaunchMenuTarget;
        let (pad, target) = self.take_launch_progress_batch(allow_menu);
        let mut key_target = None;
        if allow_menu {
            // Unmodified physical down edges only; never a held Home/F2.
            ctx.input_mut(|i| i.events.retain(|event| {
                if let egui::Event::Key { key: key @ (egui::Key::Home | egui::Key::F2), pressed, repeat, modifiers, .. } = event {
                    if *pressed && !*repeat && *modifiers == egui::Modifiers::NONE && key_target.is_none() {
                        key_target = Some(if *key == egui::Key::Home { LaunchMenuTarget::Guide } else { LaunchMenuTarget::QuickAccess });
                    }
                    false
                } else { true }
            }));
        }
        let target = target.or(key_target);
        if target.is_some() {
            // A/B and other navigation in the same opening batch belong to
            // neither the new drawer nor the old Abort button.
            ctx.input_mut(|i| i.events.retain(|event| !matches!(event,
                egui::Event::Key { key: egui::Key::Enter | egui::Key::Space | egui::Key::Escape, .. })));
            ((0, false, false), target)
        } else { (pad, None) }
    }

    fn take_launch_progress_batch(&mut self, allow_menu: bool)
        -> ((i8, bool, bool), Option<crate::launch_popup::LaunchMenuTarget>)
    {
        use crate::launch_popup::LaunchMenuTarget;
        let (mut direction, mut accept, mut close) = (0, false, false);
        let mut target = None;
        for press in self.queued.drain(..) {
            match press {
                Press::Guide if allow_menu && target.is_none() => target = Some(LaunchMenuTarget::Guide),
                Press::QuickAccess if allow_menu && target.is_none() => target = Some(LaunchMenuTarget::QuickAccess),
                Press::Move(Dir::Right | Dir::Down) => direction = 1,
                Press::Move(Dir::Left | Dir::Up) => direction = -1,
                Press::A => accept = true,
                Press::B => close = true,
                _ => {}
            }
        }
        self.modal_keys.clear();
        self.pointer_hint = None;
        self.handoff_tap = None;
        self.osk.discard_presses();
        self.osk.set_confirm_down(false);
        if target.is_some() { ((0, false, false), target) }
        else if close { ((0, false, true), None) }
        else { ((direction, accept, false), None) }
    }

    pub fn feed_input(&mut self, raw: &mut egui::RawInput) {
        // Only observe focus loss on an already delivered root input event;
        // J5 owns real PTT key edges. No global key monitoring here.
        input::voice_focus_guard(raw);
        for (key, modifiers) in self.modal_keys.drain(..) {
            for pressed in [true, false] {
                raw.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
            }
        }
        let delta = std::mem::take(&mut self.wheel);
        if delta != 0.0 {
            if let Some(rect) = raw.screen_rect {
                raw.events.push(egui::Event::PointerMoved(rect.center()));
            }
            raw.events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, delta), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: egui::Modifiers::NONE });
        }
    }

    fn try_chat_navigation(&mut self, target: Option<ChatTarget>) -> bool {
        if self.drafts.try_select(target) {
            true
        } else {
            self.chat_navigation_notice = Some(t!("Draft limit reached").to_owned());
            false
        }
    }

    /// Closing the app can discard in-memory edits or unresolved RPC receipts;
    /// hiding to the tray or returning to a game does not discard them.
    pub(crate) fn chat_exit_blocked(&mut self) -> bool {
        self.drafts.exit_blocked()
    }

    pub fn leave(&mut self, ctx: &egui::Context) {
        // Leaving the launcher parks the current room before UI teardown.
        // Returning to the game is a hide, not an exit: keep its draft and page.
        if self.active && !self.in_game() && !self.try_chat_navigation(None) {
            ctx.request_repaint();
            return;
        }
        self.leave_unchecked(ctx);
    }

    /// An authoritative account departure must never be blocked by old text.
    pub(crate) fn leave_for_account_change(&mut self, ctx: &egui::Context) {
        self.leave_unchecked(ctx);
    }

    fn leave_unchecked(&mut self, ctx: &egui::Context) {
        steam_ui::compat_feedback::retire(self);
        dispatch_accessibility_reader(focus::reader::revoke_frame(ctx));
        self.startup_movie.leave(ctx);
        input::reset_voice_ptt();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::odin_sway::nested::invalidate(true);
        self.qam_return_section = None;
        self.qam_bluetooth_return = None;
        self.clear_controller_property_returns();
        self.gap6_keyboard_active = false;
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        {
            self.settings.layout_view.reset();
            self.settings.controller_templates = Default::default();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.manage.dismiss_family();
            self.settings.layout = Default::default();
        }
        self.support_pending = None;
        self.store_handoff = None;
        #[cfg(target_os = "linux")]
        { self.media = Default::default(); }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.local_groups.discard_editor();
        self.manage.launch = None;
        self.retire_status_draft();
        self.manage.clear_uninstall_review();
        shortcuts::close_picker(self);
        self.settings.stop_input_test();
        if let Some(uri) = self.game_backdrop.take() {
            ctx.forget_image(&uri);
        }
        if let Some(uri) = self.home_backdrop.take() {
            ctx.forget_image(&uri);
        }
        let was_active = std::mem::replace(&mut self.active, false);
        self.skin.restore_ctx_baseline(ctx);
        self.menu = None;
        self.quick_access = None;
        self.game_gear_menu = None;
        self.library_filter_drawer = None;
        self.guide_chord_sheet = false;
        self.cloud_conflict.close();
        self.activate_product.close();
        // The launcher may be hidden, but an outstanding mandatory challenge
        // persists until its session is retired or its current verification succeeds.
        self.discard_pin_modal();
        let _ = self.focus_arbitrator.close_all_overlays();
        self.chat_emoticon_picker = false;
        self.queued.clear();
        self.pointer_hint = None;
        self.modal_keys.clear();
        self.wheel = 0.0;
        if was_active {
            if !self.in_game() && !self.windowed {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }

    /// The desktop can still be parked on Community underneath this page.
    pub(crate) fn watching_broadcast(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.active && matches!(self.stack.last(), Some(Page::Broadcasts(_, Some(_)))) {
            return true;
        }
        false
    }

    /// Running in a window (`--bigpicture=window`), not full screen.
    pub fn is_windowed(&self) -> bool {
        self.windowed
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::odin_sway::nested::invalidate(true);
        self.windowed = !self.windowed;
        self.fullscreen_asked = f64::NEG_INFINITY;
        self.fullscreen_retries = 0;
        if self.windowed {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        ctx.request_repaint();
    }

    fn page(&self) -> Page {
        self.stack.last().cloned().unwrap_or(Page::Tab(self.tab))
    }

    // One active editor across the two native entry points. Parked text is
    // session/source-bound; UI and receipt witnesses are always visit-bound.
    fn status_draft_session(&self, app: &SteamApp) -> Option<(SteamId, u64)> {
        if app.demo || app.exiting || app.state.launch_epoch == 0 || !self.is_steam_skin() {
            return None;
        }
        crate::offline_ui::session_owner(&app.state).map(|owner| (owner, app.state.launch_epoch))
    }

    fn status_scope(&self, app: &SteamApp, app_id: Option<AppId>) -> Option<steam_ui::detail::StatusScope> {
        use steam_ui::{detail::{StatusScope, DetailTab, status_language}, home::HomeTab};
        let (owner, login) = self.status_draft_session(app)?;
        if self.in_game() { return None; }
        let surface = match app_id {
            None => self.page() == Page::Tab(Tab::Home) && self.steam_home_tab == HomeTab::Friends,
            Some(id) => id != 0 && self.page() == Page::Game(id) && self.steam_detail_tab == DetailTab::Activity
                && app.state.apps.as_ref().and_then(|apps| apps.get(&id))
                    .is_some_and(|game| game.app_id == id && !game.is_dlc()
                        && game.kind != "music" && game.kind != "soundtrack"),
        };
        surface.then_some(StatusScope {owner, login, app_id,
            visit:self.page_focus_epoch, language:status_language(app_id)})
    }

    fn status_editing_for(&self, page: &Page) -> bool {
        self.detail_status.as_ref().is_some_and(|d| d.editing && d.scope.visit == self.page_focus_epoch
            && match d.scope.app_id {
                Some(id) => *page == Page::Game(id) && self.steam_detail_tab == steam_ui::detail::DetailTab::Activity,
                None => *page == Page::Tab(Tab::Home) && self.steam_home_tab == steam_ui::home::HomeTab::Friends,
            })
    }

    fn status_osk_target(&self, page: &Page) -> Option<Id> {
        let draft = self.detail_status.as_ref().filter(|_| self.status_editing_for(page))?;
        Some(Id::unique(("status-draft-input", draft.scope, draft.serial, draft.revision)))
    }

    fn restore_status_opener(&mut self, app_id: Option<AppId>) {
        self.focus.current = Some(steam_ui::detail::status_scope_editor_id(app_id));
        self.focus.by_pointer = false;
        self.focus.moved = true;
        self.osk.reset_focus();
    }

    fn take_status_draft(&mut self) -> Option<steam_ui::detail::DetailStatusDraft> {
        use steam_ui::detail::StatusFeedback;
        let draft = self.detail_status.take();
        if let Some(d) = &draft
            && (d.pending.is_some() || matches!(d.feedback, StatusFeedback::Sending | StatusFeedback::Unknown))
        {
            self.status_retired_notice = Some((d.scope.owner, d.scope.login));
        }
        self.status_intent = None;
        self.status_home_refresh = None;
        draft
    }

    fn park_status_draft(&mut self) {
        if let Some(draft) = self.take_status_draft() {
            let key = draft.scope.draft_key();
            if let Some(text) = draft.park() {
                self.status_parked.insert(key, text);
            }
        }
    }

    fn retire_status_draft(&mut self) {
        // Session teardown is not ordinary navigation: clear the private cache
        // along with the editor, dropping any old delivery handle.
        drop(self.take_status_draft());
        self.status_parked.clear();
    }

    fn open_status_draft(&mut self, scope: steam_ui::detail::StatusScope) -> bool {
        if self.detail_status.is_some() { return false; }
        let Some(serial) = self.status_serial.checked_add(1) else { return false; };
        self.status_serial = serial;
        self.detail_status = Some(match self.status_parked.remove(&scope.draft_key()) {
            Some(text) => text.reopen(scope, serial),
            None => steam_ui::detail::DetailStatusDraft::new(scope, serial),
        });
        self.restore_status_opener(scope.app_id);
        true
    }

    fn cancel_status_draft(&mut self) -> bool {
        use steam_ui::detail::StatusFeedback;
        let Some(d) = self.detail_status.as_mut() else { return false; };
        let app_id = d.scope.app_id;
        if d.pending.is_some() || d.feedback == StatusFeedback::Sending {
            // Cancelling a local wait cannot prove an in-flight post was
            // undone. Preserve the original text and mark the outcome unknown.
            d.editing = false;
            d.mark_unknown();
        } else {
            self.detail_status = None;
        }
        self.status_intent = None;
        self.restore_status_opener(app_id);
        true
    }

    fn back_status_draft(&mut self, current: Option<steam_ui::detail::StatusScope>, link: client::Link) -> bool {
        use steam_ui::detail::StatusFeedback;
        // The offline Game Activity/Home Friends painter does not expose the
        // private composer. Never let a hidden draft consume the page's Back,
        // discard its text, or redirect focus to an unavailable editor.
        let Some(draft) = self.detail_status.as_ref().filter(|d|
            link == client::Link::Online && current == Some(d.scope)) else { return false; };
        let app_id = draft.scope.app_id;
        if draft.pending.is_some() || draft.feedback == StatusFeedback::Sending {
            // Exactly as the explicit Cancel waiting action, not cancellation
            // of a post. Unknown must not become editable/retryable.
            return self.cancel_status_draft();
        }
        if !draft.text.is_empty() || draft.feedback == StatusFeedback::Unknown {
            // Closing a visible editor is not the explicit Discard action.
            // Leave only its existing source/session-bound memory; no stale
            // review, gesture, request handle or OSK may be rehydrated.
            self.park_status_draft();
            self.restore_status_opener(app_id);
            return true;
        }
        self.cancel_status_draft()
    }

    fn consume_status_back(&mut self, app: &SteamApp) -> bool {
        let current = self.detail_status.as_ref().and_then(|d| self.status_scope(app, d.scope.app_id));
        self.back_status_draft(current, app.state.link)
    }

    fn apply_status_intent(&mut self, intent: steam_ui::detail::StatusIntent, app: &mut SteamApp, ctx: &egui::Context) {
        use steam_ui::detail::{StatusAction, StatusFeedback};
        if self.status_scope(app, intent.scope.app_id) != Some(intent.scope) || !app.state.online()
            || !handoff::focused(ctx) || ctx.will_discard() || ctx.current_pass_index() != 0
            || (intent.action == StatusAction::Confirm && self.osk_open()) || self.launch_dialog
            || self.shortcut_picker.is_some() || self.guide_chord_sheet || self.menu.is_some()
            || self.quick_access.is_some() || self.game_gear_menu.is_some() || self.pin_modal_open()
            || self.cloud_conflict.is_open() || self.activate_product.is_open() {
            return;
        }
        if intent.action == StatusAction::Open {
            if intent.serial == 0 && intent.revision == 0 && self.open_status_draft(intent.scope) {
                ctx.request_repaint();
            }
            return;
        }
        if !self.detail_status.as_ref().is_some_and(|d| d.matches(intent)) { return; }
        if intent.action == StatusAction::Discard {
            self.cancel_status_draft();
            ctx.request_repaint();
            return;
        }
        let d = self.detail_status.as_mut().expect("same draft");
        if d.start_edit(intent) {
            self.restore_status_opener(intent.scope.app_id);
        } else if let Some(text) = d.take_reviewed_text(intent) {
            let wake = ctx.clone();
            // One explicit second action after review, never OSK Enter or an
            // automatic retry. Retain the existing scoped client admission.
            if let Some(pending) = app.client.try_post_status(intent.scope.owner, intent.scope.login,
                intent.scope.app_id, intent.scope.language.to_owned(), text,
                move || wake.request_repaint()) {
                d.submitted = Some(d.text.clone());
                d.pending = Some(pending);
                d.feedback = StatusFeedback::Sending;
            } else {
                // No accepted new ticket. Keep the original draft editable.
                d.feedback = StatusFeedback::Rejected;
                d.reason = Some(t!("The post could not be queued.").to_owned());
            }
        }
        ctx.request_repaint();
    }

    fn poll_status_post(&mut self, app: &mut SteamApp, ctx: &egui::Context, actions: &mut Vec<Action>) {
        use steam_ui::detail::StatusFeedback;
        use client::feed::StatusPostReceipt;
        let session = self.status_draft_session(app);
        self.status_parked.retain(|key, _| Some(key.session()) == session);
        let Some(scope) = self.detail_status.as_ref().map(|d| d.scope) else { return; };
        if self.status_scope(app, scope.app_id) != Some(scope) {
            if Some(scope.draft_key().session()) == session {
                self.park_status_draft();
            } else {
                self.retire_status_draft();
            }
            self.osk.reset_focus();
            return;
        }
        let d = self.detail_status.as_mut().expect("current status scope");
        let completion = d.pending.as_mut().and_then(|pending| {
            let ticket = pending.ticket().clone();
            pending.try_recv().map(|result| (ticket,result))
        });
        if let Some((ticket, completion)) = completion {
            let matches = d.receipt_matches(scope, &ticket, &completion.ticket);
            d.pending = None;
            d.submitted = None;
            if !matches {
                // Never clear a newer or changed text with an unmatched receipt.
                d.mark_unknown();
            } else {
                match completion.receipt {
                    StatusPostReceipt::Confirmed => {
                        self.detail_status = None;
                        self.restore_status_opener(scope.app_id);
                        actions.push(Action::Toast(t!("Status posted").to_owned()));
                        // The actor does not emit a legacy cache receipt. Only
                        // this exact confirmed ticket refreshes its own surface.
                        if app.state.online() {
                            if let Some(app_id) = scope.app_id {
                                let language = scope.language.to_owned();
                                app.state.app_user_news.insert((app_id, language.clone()), None);
                                app.client.send(client::Command::LoadAppUserNews {app_id,language});
                            } else {
                                // The existing single-flight hub can decline a
                                // fresh read while an older one is pending or
                                // within its 5s gap. Queue exactly one read
                                // admission (not another post), scoped to this
                                // live visit, and never bypass hub throttling.
                                let now = Instant::now();
                                self.status_home_refresh = Some((scope,now,now+std::time::Duration::from_secs(20)));
                            }
                        }
                    }
                    StatusPostReceipt::Rejected { reason } => {
                        d.feedback = StatusFeedback::Rejected;
                        d.reason = Some(reason);
                        d.reviewed = false;
                        d.revision = d.revision.wrapping_add(1);
                    }
                    StatusPostReceipt::Unknown { reason } => {d.mark_unknown(); d.reason = Some(reason);},
                }
            }
            ctx.request_repaint();
        } else if !app.state.online() {
            // Preserve an account-bound draft offline, but retire the input and
            // never resubmit an attempt whose delivery might be unknown.
            if d.suspend_for_disconnect() {
                self.status_intent = None;
                self.osk.reset_focus();
                ctx.request_repaint();
            }
        }
    }

    fn poll_status_home_refresh(&mut self, app: &mut SteamApp, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some((scope,next,deadline)) = self.status_home_refresh else { return; };
        if self.status_scope(app,None) != Some(scope) || !app.state.online() {
            self.status_home_refresh = None;
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            self.status_home_refresh = None;
            actions.push(Action::Toast(t!("Status posted. Activity refresh was unavailable; refresh manually.").to_owned()));
            return;
        }
        if now < next { ctx.request_repaint_after(next.saturating_duration_since(now)); return; }
        if let Some(request) = app.state.hub.begin_home_activity(scope.owner,scope.login,scope.language,true) {
            self.status_home_refresh = None;
            app.client.send(client::Command::Hub(request));
            if let Some(wake) = app.state.hub.home_activity_wake(scope.owner,scope.language) {
                ctx.request_repaint_after(wake);
            }
        } else {
            let delay = std::time::Duration::from_millis(500);
            self.status_home_refresh = Some((scope,now+delay,deadline));
            ctx.request_repaint_after(delay);
        }
    }

    pub(crate) fn osk_open(&self) -> bool {
        if self.activate_product.is_open() {
            return self.activate_product.osk_open();
        }
        let page = self.page();
        matches!(page, Page::GameManage(id) if self.manage.launch.as_ref().is_some_and(|edit| edit.app == id))
            || self.status_editing_for(&page)
            || self.launcher_achievement_edit.as_ref().is_some_and(|e|e.scope.page_current(self))
            || (page == Page::Search && self.search_osk_open)
            || (matches!(page, Page::Chat(_)) && self.chat_keys)
            || (page.library_field() && self.library_search_open)
            || self.profile.active_text_open(&page)
    }

    /// The ordinary launcher search fields may accept caret-only touch while
    /// Root keeps all underlying content/chrome widgets disabled for the OSK.
    /// This is not an input grant for a game, protected editor or any other row.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn ordinary_launcher_caret_scope(
        &self, state: &client::State, page: &Page, visit: u64, owner_login: (u64, u64),
    ) -> Option<osk::LauncherCaretScope> {
        if !self.active || !self.is_steam_skin() || self.in_game() || self.page() != *page
            || self.page_focus_epoch != visit || state.phase != client::state::Phase::LoggedIn
            || owner_login.0 == 0 || owner_login.1 == 0
            || owner_login != (state.steam_id, state.launch_epoch)
            || self.menu.is_some() || self.quick_access.is_some() || self.game_gear_menu.is_some()
            || self.library_filter_drawer.is_some() || self.cloud_conflict.is_open()
            || self.activate_product.is_open() || self.pin_modal.is_some()
            || self.launch_dialog || self.launch_modal_owns_input() || self.is_lock_screen_active()
            || self.guide_chord_sheet || self.shortcut_picker.is_some()
            || self.manage.launch.is_some() || settings::settings_dropdown_visible(self)
        {
            return None;
        }
        let field = ordinary_launcher_caret_field(page, self.search_osk_open, self.library_search_open)?;
        Some(osk::LauncherCaretScope { field, owner: owner_login.0, login_epoch: owner_login.1, visit })
    }

    pub(crate) fn keyboard_inset(&self, ctx: &egui::Context, screen: Rect, scale: f32) -> f32 {
        let user_scale = self.settings.cached_view_scale_preference(scale)
            .map_or(scale, |p| p.effective_multiplier());
        let actual = self.launcher_page_scale(self.compute_scale(ctx, screen, user_scale));
        osk::overlay_height_for_ctx(ctx, screen, actual, &self.osk)
    }

    /// Compute `(toast_scale, bottom_inset)` for Big Picture toasts so they
    /// scale legibly with DPI and clear the bottom hint bar.
    pub(crate) fn toast_metrics(&self, ctx: &egui::Context, screen: Rect, user_scale: f32) -> (f32, f32) {
        let user_scale = self.settings.cached_view_scale_preference(user_scale)
            .map_or(user_scale, |p| p.effective_multiplier());
        let s = self.launcher_page_scale(self.compute_scale(ctx, screen, user_scale));
        let steam = self.is_steam_skin();
        // Publish a viewport-local hint rather than changing the saved corner.
        let top_inset = (steam && matches!(self.page(), Page::Settings | Page::GameManage(_)))
            .then(|| steam_ui::chrome::header_height(screen, s) + 8.0 * s);
        crate::shell::set_toast_top_inset(ctx, top_inset);
        let hint_bar_h = if steam {
            steam_ui::chrome::footer_height(screen, s)
        } else {
            hint_bar_height(screen, s)
        };
        (s.clamp(1.0, 2.2), hint_bar_h + 14.0 * s)
    }

    // Workshop draws a local search keyboard. Do not add it to osk_open():
    // the generic owner would draw again and route actions to another field.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn close_workshop_search_osk(&mut self, frame: Option<u64>) -> bool {
        if self.activate_product.is_open() || self.pin_modal_open()
            || self.cloud_conflict.is_open() || self.launch_dialog || self.launch_modal_owns_input()
            || self.menu.is_some() || self.quick_access.is_some() || self.game_gear_menu.is_some()
            || self.library_filter_drawer.is_some() || self.is_lock_screen_active()
            || self.guide_chord_sheet || self.shortcut_picker.is_some()
        {
            return false;
        }
        let page = self.page();
        let Some(field) = self.workshop.close_search_osk_for(&page, self.page_focus_epoch, frame) else {
            return false;
        };
        self.osk.reset_focus();
        self.osk.field_rect = None;
        self.focus.current = Some(field);
        self.focus.by_pointer = false;
        self.focus.moved = true;
        self.focus.take_press();
        self.preferred = Some(field);
        true
    }

    pub(crate) fn close_osk(&mut self) -> bool {
        self.chat_emoticon_picker = false;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.activate_product.is_open() && !self.pin_modal_open()
            && !self.cloud_conflict.is_open() && !self.launch_dialog
            && collections::close_account_create_keyboard(self) {
            return true;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.close_workshop_search_osk(None) {
            return true;
        }
        if self.osk_open() {
            if let Page::Chat(target) = self.page() && self.chat_keys && !self.activate_product.is_open() {
                self.osk.reset_chat_focus(Id::unique(("bp-osk-chat", target)));
            } else {
                self.osk.reset_focus();
            }
        }
        let closed = if self.activate_product.is_open() {
            self.activate_product.close_osk()
        } else {
            let page = self.page();
            if page == Page::Search && self.search_osk_open {
                self.search_osk_open = false;
                true
            } else if let Page::Chat(target) = page && self.chat_keys {
                self.chat_keys = false;
                chat_drafts::restore_overlay_focus(self, target, chat_drafts::ChatOverlay::Keyboard);
                true
            } else if page.library_field() && self.library_search_open {
                self.library_search_open = false;
                true
            } else if matches!(page, Page::GameManage(_)) && self.manage.launch.take().is_some() {
                true
            } else if self.launcher_achievement_edit.as_ref().is_some_and(|e|e.scope.page_current(self)) {
                self.launcher_achievement_edit=None;
                true
            } else if self.status_editing_for(&page) {
                let app_id = self.detail_status.as_ref().expect("status editor").scope.app_id;
                self.detail_status.as_mut().expect("status editor").hide_keyboard();
                self.restore_status_opener(app_id);
                true
            } else {
                self.profile.close_osk(&page)
            }
        };
        if closed {
            self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
        }
        closed
    }

    pub(crate) fn toggle_osk(&mut self) -> bool {
        let chat_opener = self.page().chat_target().and_then(|target| {
            if self.chat_emoticon_picker && !self.chat_keys {
                self.drafts.take_overlay_opener(target, self.page_focus_epoch, chat_drafts::ChatOverlay::Emoticons)
            } else { self.focus.current }
        });
        self.chat_emoticon_picker = false;
        if self.close_osk() {
            return true;
        }
        let opened = if self.activate_product.is_open() {
            if self.activate_product.open_osk() {
                self.osk.reset_focus();
                true
            } else {
                false
            }
        } else {
            let page = self.page();
            match page {
                Page::Search => {
                    self.search_osk_open = true;
                    self.osk.reset_focus();
                    true
                }
                Page::Chat(target) => {
                    self.drafts.remember_overlay_opener(target, self.page_focus_epoch,
                        chat_drafts::ChatOverlay::Keyboard, chat_opener);
                    self.chat_keys = true;
                    self.osk.reset_chat_focus(Id::unique(("bp-osk-chat", target)));
                    true
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Page::LocalCollections(..) if self.local_groups.deleting() => false,
                p if p.library_field() => {
                    self.library_search_open = true;
                    self.osk.reset_focus();
                    true
                }
                _ => false,
            }
        };
        if opened {
            self.apply_focus_event(focus_arbitrator::FocusEvent::OpenOsk);
        }
        opened
    }

    fn news_entry(&self) -> Option<&NewsEntry> {
        let entry = self.news_entries.get(&self.stack.len().checked_sub(1)?)?;
        (self.stack.last()? == &entry.ticket.page()).then_some(entry)
    }

    fn news_visit(&self) -> Option<&screens::NewsVisit> {
        self.news_entry().map(|entry| &entry.ticket)
    }

    fn news_visit_mut(&mut self) -> Option<&mut screens::NewsVisit> {
        self.news_entry()?;
        let depth = self.stack.len().checked_sub(1)?;
        self.news_entries.get_mut(&depth).map(|entry| &mut entry.ticket)
    }

    fn page_state_key_at(&self, page: &Page, depth: usize) -> String {
        let key = page.key();
        // The original visit keeps its key. A profile reached again within
        // the same stack must not clear or overwrite that ancestor's opener.
        if matches!(page, Page::Profile(_) | Page::ProfileGames(_) | Page::ProfileBadges(_)
            | Page::ProfileCards(..) | Page::ProfileReviews(_) | Page::ProfileGroups(_) | Page::ProfileEdit)
            && self.stack.iter().take(depth).any(|ancestor| ancestor == page)
        {
            format!("{key}/nested-{depth}/visit")
        } else {
            key
        }
    }

    fn page_state_key(&self) -> String {
        self.news_entry().map_or_else(
            || self.page_state_key_at(&self.page(), self.stack.len().saturating_sub(1)),
            |entry| entry.key.clone(),
        )
    }

    fn retain_news_entries(&mut self, mut keep: impl FnMut(usize, &screens::NewsVisit) -> bool) {
        let memory = &mut self.memory;
        let scroll = &mut self.scroll;
        self.news_entries.retain(|&depth, entry| {
            if keep(depth, &entry.ticket) {
                return true;
            }
            memory.remove(&entry.key);
            let prefix = format!("{}/", entry.key);
            scroll.retain(|key, _| !key.starts_with(&prefix));
            false
        });
    }

    fn retire_news_entries_from(&mut self, depth: usize) {
        self.retain_news_entries(|index, _| index < depth);
    }

    fn truncate_pages(&mut self, depth: usize) {
        self.clear_controller_property_returns();
        self.retire_news_entries_from(depth);
        self.stack.truncate(depth);
    }

    fn clear_controller_property_returns(&mut self) {
        self.controller_property_returns.clear();
        self.controller_property_pending = None;
        self.controller_property_paint = None;
        // Global navigation or identity reset invalidates both independent
        // Controller-origin tickets. Normal Back does not mix their restores.
        self.running_controller_return=None;
        self.running_controller_pending=None;
    }

    fn sync_controller_property_returns(&mut self, live: Option<(SteamId, u64)>) {
        let stack = &self.stack;
        let tab = self.tab;
        self.controller_property_returns.retain(|_, origin|
            origin.account_matches(live) && origin.edge_exists(stack, tab));
        if self.controller_property_pending.is_some_and(|p|
            !p.origin.account_matches(live) || !p.origin.parent_is_current(stack, tab)
                || p.returned_visit != self.page_focus_epoch)
        {
            self.controller_property_pending = None;
        }
        if self.controller_property_paint.is_some_and(|p|
            !p.pending.origin.account_matches(live) || !p.pending.origin.parent_is_current(stack, tab)
                || p.pending.returned_visit != self.page_focus_epoch)
        {
            self.controller_property_paint = None;
        }
    }

    /// Only this actual link, not a generic open(Page::Controller), creates
    /// an outer return ticket. A denied/no-op push cannot leave one behind.
    fn open_controller_from_properties(&mut self, app: AppId, live: Option<(SteamId, u64)>,
        link: Id, now: f64) {
        use steam_ui::game_menus::GamePropertiesTab;
        let depth = self.stack.len();
        let visit = self.page_focus_epoch;
        let (pos, target) = self.scroll.get(&format!("{}/page", self.page_state_key()))
            .map_or((0.0, 0.0), |s| (s.pos, s.target));
        let ticket = live.filter(|&(owner, epoch)| owner != 0 && epoch != 0)
            .filter(|_| self.page() == Page::GameManage(app) && self.manage.app_id == Some(app)
                && self.manage.property_tab == GamePropertiesTab::Controller
                && depth > 0 && app != 0 && link == Id::unique(("bp-manage-controller", app))
                && pos.is_finite() && target.is_finite() && pos >= 0.0 && target >= 0.0)
            .map(|(owner, launch_epoch)| ControllerPropertyReturn {
                owner, launch_epoch, app, parent_depth: depth, parent_visit: visit,
                child_visit: visit.wrapping_add(1), root_tab: self.tab,
                property_tab: self.manage.property_tab, link, scroll: (pos, target),
            });
        self.open(Page::Controller(app), now);
        if let Some(origin) = ticket
            && self.stack.len() == depth + 1 && self.page_focus_epoch == origin.child_visit
            && origin.edge_exists(&self.stack, self.tab)
        {
            self.controller_property_returns.insert(depth, origin);
        }
    }

    /// Before the parent renderer calculates page scroll and enrolls controls,
    /// restore once, using only current account/stack/visit and the real
    /// parent's loaded ManageState. If its mandatory refresh has not happened,
    /// fence input and allow that refresh; don't force app_id to bypass it.
    fn prepare_controller_property_return(&mut self, live: Option<(SteamId, u64)>,
        frame: u64, discard: bool) -> bool {
        self.controller_property_paint = None;
        self.sync_controller_property_returns(live);
        let Some(pending) = self.controller_property_pending else { return false; };
        if discard { return true; }
        if self.manage.app_id.is_none() {
            if pending.refresh_waited {
                self.controller_property_pending = None;
                return false;
            }
            self.controller_property_pending = Some(ControllerPropertyPending { refresh_waited: true, ..pending });
            return true;
        }
        let origin = pending.origin;
        if self.manage.app_id != Some(origin.app) {
            self.controller_property_pending = None;
            return false;
        }
        self.manage.property_tab = origin.property_tab;
        self.focus.current = Some(origin.link);
        self.focus.by_pointer = false;
        self.focus.moved = false;
        self.focus.take_press();
        self.focus.set_first_page_entry(false);
        let sc = self.scroller("page");
        // Restore the numeric scroll state only. Never carry a pointer
        // contact/drag across the two independent views.
        *sc = Scroller::default();
        (sc.pos, sc.target) = origin.scroll;
        self.controller_property_paint = Some(ControllerPropertyPaint { pending, frame, link_seen: false });
        true
    }

    /// The actual original link confirms its return frame, even when scaling
    /// has moved it outside the clip. Only the existing reveal path may
    /// reposition it, and never replay the opener's input into the link.
    fn controller_property_link_restoring(&self, live: Option<(SteamId, u64)>,
        app: AppId, link: Id, frame: u64) -> bool {
        self.controller_property_paint.is_some_and(|paint| {
            let p = paint.pending;
            paint.frame == frame && p.returned_visit == self.page_focus_epoch
                && p.origin.account_matches(live) && p.origin.app == app && p.origin.link == link
                && p.origin.parent_is_current(&self.stack, self.tab)
                && self.manage.property_tab == p.origin.property_tab
                && self.manage.app_id == Some(app)
        })
    }

    fn controller_property_link_geometry(&mut self, live: Option<(SteamId, u64)>,
        app: AppId, link: Id, frame: u64, rect: Rect, clip: Rect) -> bool {
        if !self.controller_property_link_restoring(live, app, link, frame) { return false; }
        if let Some(paint) = &mut self.controller_property_paint { paint.link_seen = true; }
        self.focus.current = Some(link);
        self.focus.by_pointer = false;
        self.focus.take_press();
        self.focus.set_first_page_entry(false);
        // Focus's native reveal uses the current-scale geometry only when
        // the stored position no longer makes this exact link fully visible.
        self.focus.moved = !clip.contains_rect(rect);
        self.preferred = Some(link);
        self.memory.insert(self.page_state_key(), link);
        true
    }

    fn finish_controller_property_return(&mut self, discard: bool) {
        let Some(paint) = self.controller_property_paint.take() else { return; };
        if !discard {
            // Even a malformed/unavailable parent cannot retain authority or
            // replay the restore on a later visit. No synthetic focus claim.
            if !paint.link_seen && self.focus.current == Some(paint.pending.origin.link) {
                self.focus.current = None;
                self.preferred = None;
            }
            self.controller_property_pending = None;
        }
    }

    fn sync_news_scope(&mut self, scope: Option<&screens::NewsScope>) {
        // Invalidate hidden reader tickets too; a return cannot resurrect a
        // previous login or a different locale's article and position.
        self.retain_news_entries(|_, ticket| scope.is_some_and(|scope| ticket.in_scope(scope)));
    }

    fn remember(&mut self) {
        // Only page items: a top-bar item remembered for a page would jump back to the bar on return.
        if let Some(c) = self.focus.current.filter(|c| !is_bar_id(*c)) {
            self.memory.insert(self.page_state_key(), c);
        }
    }

    // Compare each transition before State::apply. Two successive events can
    // restore exactly the same account and AppID before the next poll.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn before_decky_event(&mut self, event: &client::Event, old: &client::State) {
        use client::Event;
        let changed = match event {
            Event::LoggedOut { .. } | Event::LoginFailed(_) | Event::ConnectionError { .. } => {
                self.decky_pending = DeckyPending::default();
                true
            }
            Event::LoggedIn { steam_id, .. } => {
                // A direct account switch can leave the old catalog and
                // playing ID in State until their own replacement events.
                if old.steam_id != 0 && old.steam_id != *steam_id {
                    self.decky_pending.apps = old.apps.is_some();
                    self.decky_pending.game = old.playing.is_some();
                }
                old.steam_id != *steam_id || old.phase != client::state::Phase::LoggedIn
            }
            Event::Apps(_) => std::mem::take(&mut self.decky_pending.apps),
            Event::GameStarted { .. } => {
                self.decky_pending.game = false;
                true
            }
            Event::GameStopped { app_id } if old.playing == Some(*app_id) => {
                self.decky_pending.game = false;
                true
            }
            Event::Connecting | Event::QrChallenge { .. } | Event::GuardRequired { .. } => {
                old.phase == client::state::Phase::LoggedIn
            }
            _ => false,
        };
        if changed {
            self.decky_pending.poll = true;
            self.revoke_decky_session();
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn revoke_decky_session(&mut self) {
        if let Some(qa) = &mut self.quick_access {
            qa.revoke_decky();
        }
        self.odin.revoke_decky();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn refresh_decky_target(&mut self, target: Playback, shortcuts: &[crate::builtin::library::RunningShortcut]) {
        let ids = shortcuts.iter().map(|s| s.launch_id);
        // Playback::Multiple does not encode membership.
        let replaced = !self.decky_launches.iter().copied().eq(ids.clone());
        if replaced {
            self.decky_launches.clear();
            self.decky_launches.extend(ids);
        }
        if replaced || self.playback != target {
            self.revoke_decky_session();
        }
        self.decky_pending.poll = false;
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn check_decky_detail(&mut self) {
        let detail = match self.stack.last() {
            Some(Page::Game(id) | Page::GameManage(id)) => Some(*id),
            _ => None,
        };
        if let Some(qa) = &mut self.quick_access {
            qa.check_decky_detail(detail);
        }
    }

    fn direct_home_manage(&self, id: AppId) -> bool {
        client::STANDALONE_ARM && self.tab == Tab::Home && self.stack.as_slice() == [Page::GameManage(id)]
    }

    fn arrive(&mut self, now: f64, slide: f32) {
        // Only the exact direct Media detail visit can restore its QAM row.
        self.qam_soundtrack_return = None;
        // Navigation has already installed the destination. Retire the
        // Settings Audio worker before any other paint or page transition
        // can leave a live old write ticket. In-page pickers never arrive.
        if self.page() != Page::Settings || !self.settings.is_section(settings::AUDIO) {
            self.settings.retire_audio_visit();
        }
        steam_ui::compat_feedback::retire(self);
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        {
            self.settings.layout_view.reset();
            self.settings.controller_templates = Default::default();
        }
        self.close_m3_overlays();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.manage.dismiss_family();
            self.settings.layout = Default::default();
        }
        self.home_manage = None;
        self.steam_home_navigation = Default::default();
        #[cfg(target_os = "linux")]
        { self.media = Default::default(); }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.local_groups.discard_editor();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.check_decky_detail();
        self.drafts.select(self.stack.last().and_then(Page::chat_target));
        self.chat_for = None;
        self.chat_layout_cache = None;
        self.chat_nudge = 0.0;
        self.chat_edges = (false, false);
        self.manage.launch = None;
        self.park_status_draft();
        self.manage.clear_uninstall_review();
        self.select_page();
        shortcuts::close_picker(self);
        self.chat_keys = false;
        self.chat_emoticon_picker = false;
        self.library_search_open = false;
        self.support_pending = None;
        self.store_handoff = None;
        self.store_shot_view = None;
        self.shot_since = (now, 0.0);
        self.shot_step = None;
        self.shot_wheel = 0.0;
        self.shot_input_open = false;
        self.search_osk_open = matches!(self.page(), Page::Search);
        self.osk.reset_focus();
        self.focus.current = self.memory.get(&self.page_state_key()).copied();
        self.focus.clear_page_geometry();
        if slide < 0.0 && self.news_entry().is_some() {
            // Back restores the reader's scroll, not a new reveal of its
            // header button just because focus geometry was cleared.
            self.focus.moved = false;
        }
        self.preferred = None;
        self.page_focus_epoch = self.page_focus_epoch.wrapping_add(1);
        self.page_since = now;
        self.slide = slide;
        self.header_bg_opacity = DEFAULT_HEADER_BG_OPACITY;
    }

    fn page_focus_frame_current(&self, painted_page: &Page, epoch: u64) -> bool {
        self.page_focus_epoch == epoch && &self.page() == painted_page
    }

    /// A renderer or chrome may navigate while registering controls. Retire
    /// those registrations instead of letting Focus::end resurrect old rows.
    fn retire_stale_page_focus_frame(&mut self, painted_page: &Page, epoch: u64) -> bool {
        if self.page_focus_frame_current(painted_page, epoch) {
            return false;
        }
        self.focus.clear_page_geometry();
        self.preferred = None;
        true
    }

    /// A stale manual choice must never fall back to the first game row.
    fn installation<'a>(&self, app: &'a SteamApp, id: AppId) -> Option<&'a model::InstalledGame> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.slot.active(id) {
            return self.slot.selected(app, id);
        }
        app.local.games.iter().find(|g| g.app_id == id)
    }

    /// Only show verified captures in the idle, unlocked Big Picture launcher.
    pub(crate) fn open_post_game_screenshots(&mut self, app_id: AppId, now: f64) {
        if app_id != 0 && self.active && !self.in_game() && !self.pin_modal_open()
            && !self.is_surface_pin_restricted(system::family_pin::RestrictedSurface::Settings)
            && !self.launch_dialog && self.menu.is_none() && self.quick_access.is_none()
        {
            self.open(Page::Embedded("screenshots".into(), Some(app_id.to_string())), now);
        }
    }

    /// Enter voice UI only from a current authenticated session.
    /// Back from a header visit returns to the exact previous focus cell.
    fn open_voice(&mut self, state: &client::State, route: steam_ui::VoiceRoute, now: f64, header: bool) -> bool {
        let Some(scope) = steam_ui::voice_session(state) else { return false; };
        if !steam_ui::voice_route_available(state, route) { return false; }
        let page = Page::Voice(scope, route);
        if self.page() == page { return true; }
        if self.stack.len() >= 2 && self.stack[self.stack.len()-2] == page
            && matches!(self.page(), Page::Voice(..))
        {
            self.back(now);
            return self.page() == page;
        }
        let origin = self.page().key();
        self.open(page.clone(), now);
        if self.page() != page { return false; }
        if header {
            self.memory.insert(origin, steam_ui::chrome::top_voice_id());
        }
        true
    }

    fn begin_qam_voice(
        &mut self, state: &client::State, ctx: &egui::Context, route: steam_ui::VoiceRoute, now: f64,
    ) -> Option<QamVoiceOrigin> {
        let scope = steam_ui::voice_session(state)?;
        let surface = self.surface;
        let configure = qam_visible_configure_generation(ctx, self.in_game());
        if !self.active || self.chat_input_blocked || self.recording_drawer_blocked()
            || osk::painted_keyboard_rect(ctx).is_some()
            || !handoff::focused(ctx) || ctx.will_discard() || self.menu.is_some()
            || state.launch_epoch == 0 || state.launching.is_some()
            || (state.playing.is_some() && state.playing_revision == 0)
            || (self.in_game() && configure.is_none())
            || matches!(self.page(), Page::Voice(..))
        { return None; }
        let depth = self.stack.len();
        if !self.open_voice(state, route, now, false)
            || self.stack.len() != depth + 1
        { return None; }
        if self.focus_arbitrator.active_layer() == focus_arbitrator::ForegroundLayer::RightQam {
            self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
        }
        self.queued.clear();
        self.handoff_tap = None;
        self.osk.cancel_confirm();
        Some(QamVoiceOrigin {
            scope, launch_epoch: state.launch_epoch, game: state.playing, revision: state.playing_revision,
            configure, surface, route, depth,
        })
    }

    fn return_to_qam_from_voice(&mut self, state: &client::State, ctx: &egui::Context, now: f64) -> bool {
        let Some(saved) = self.qam_voice_return.as_ref() else { return false; };
        let origin = saved.origin;
        if self.stack.len() != origin.depth + 1 || self.page() != Page::Voice(origin.scope, origin.route) {
            return false;
        }
        let Some(QamVoiceReturn { mut drawer, origin }) = self.qam_voice_return.take() else { return false; };
        if !origin.matches(state, ctx) || !self.active || self.chat_input_blocked
            || self.recording_drawer_blocked() || self.quick_access.is_some() || self.menu.is_some()
            || osk::painted_keyboard_rect(ctx).is_some() || !handoff::focused(ctx) || ctx.will_discard()
        { return false; }
        self.back(now);
        self.surface = origin.surface;
        self.queued.clear();
        self.handoff_tap = None;
        drawer.resume_after_voice();
        self.quick_access = Some(drawer);
        self.apply_focus_event(focus_arbitrator::FocusEvent::OpenRightQam);
        ctx.request_repaint();
        true
    }

    fn cancel_voice_review_on_physical_back(&mut self, state: &client::State, ctx: &egui::Context) -> bool {
        let Page::Voice(scope, _) = self.page() else { return false; };
        if steam_ui::voice_session(state) != Some(scope) || self.recording_drawer_blocked()
            || !handoff::focused(ctx) || self.chat_input_blocked || ctx.will_discard()
        { return false; }
        let visit = self.page_focus_epoch;
        screens::cancel_pending_voice(self, ctx, scope, visit)
    }

    /// A lost or replaced connection invalidates voice routes even when the
    /// Steam account is unchanged. Return to the existing origin, never to a
    /// cached peer/call confirmation from a previous login.
    fn sync_voice_routes(&mut self, state: &client::State, now: f64) {
        let current = steam_ui::voice_session(state);
        let invalid = self.stack.iter().position(|page| {
            matches!(page, Page::Voice(scope, _) if Some(*scope) != current)
        });
        if self.qam_voice_return.as_ref().is_some_and(|saved| {
            Some(saved.origin.scope) != current || saved.origin.launch_epoch != state.launch_epoch
                || saved.origin.game != state.playing || saved.origin.revision != state.playing_revision
                || state.launching.is_some()
                || self.stack.get(saved.origin.depth) != Some(&Page::Voice(saved.origin.scope, saved.origin.route))
        }) {
            self.qam_voice_return = None;
        }
        if let Some(index) = invalid {
            input::reset_voice_ptt();
            self.truncate_pages(index);
            self.arrive(now, -1.0);
        }
    }

    /// Open a page on top of the current one.
    pub(crate) fn open(&mut self, page: Page, now: f64) {
        self.open_page(page, now, None);
    }

    fn open_news_visit(&mut self, ticket: screens::NewsVisit, now: f64) {
        self.open_page(ticket.page(), now, Some(ticket));
    }

    fn open_page(&mut self, page: Page, now: f64, news_ticket: Option<screens::NewsVisit>) {
        let gated_surface = match &page {
            Page::Settings | Page::ControllerCalibration(..) => Some(system::family_pin::RestrictedSurface::Settings),
            Page::Embedded(name, _) if name == "bp-family-management" => Some(system::family_pin::RestrictedSurface::Settings),
            Page::Embedded(name,arg) if name=="store"&&arg.as_deref()==Some("points") =>
                Some(system::family_pin::RestrictedSurface::Store),
            Page::StoreApp(_)
            | Page::Shots(..)
            | Page::Cart
            | Page::Wishlist
            | Page::DiscoveryQueue(_)
            | Page::Market(_) => {
                Some(system::family_pin::RestrictedSurface::Store)
            }
            _ => None,
        };
        if let Some(surface) = gated_surface
            && self.gate_pin_surface(surface)
        {
            return;
        }
        if !self.try_chat_navigation(page.chat_target()) {
            return;
        }
        self.running_controller_pending=None;
        if self.running_controller_return.as_ref().is_some_and(|origin|!origin.next_in_scope(&page)) {
            self.running_controller_return=None;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(page, Page::Game(_))
            || (matches!(page, Page::GameManage(_)) && self.page() == Page::Tab(Tab::Home))
        {
            // Home Y starts a new visit. Details -> Manage keeps this visit's copy.
            self.slot = Default::default();
        }
        self.remember();
        if matches!(page, Page::Install(_)) {
            self.install_plan_cache = None;
        }
        #[cfg(target_os = "linux")]
        if matches!(page, Page::Compatibility(_)) {
            self.compat_cache = None;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                self.odin_display_cache = None;
            }
        }
        if matches!(page, Page::GameManage(_)) {
            self.manage.app_id = None;
        }
        self.profile.on_open_page(&page);
        if matches!(page, Page::Settings) {
            self.settings.reset_for_reopen();
        }
        // A fresh visit starts at the top without clearing an equal parent entry.
        let depth = self.stack.len();
        self.controller_property_pending = None;
        self.controller_property_paint = None;
        self.controller_property_returns.retain(|&index, origin| index < depth && origin.next_in_scope(&page));
        self.retire_news_entries_from(depth);
        if let Some(ticket) = news_ticket {
            let key = format!("news-visit/{depth}/{}", self.page_focus_epoch.wrapping_add(1));
            self.news_entries.insert(depth, NewsEntry { ticket, key });
        } else {
            let key = self.page_state_key_at(&page, depth);
            self.memory.remove(&key);
            self.scroll.retain(|k, _| !k.starts_with(&key));
        }
        self.stack.push(page);
        self.arrive(now, 1.0);
    }

    /// Opening a fresh Properties visit clears old confirmations. Queue the
    /// exact Gear request after that transition, not before it.
    pub(crate) fn open_gear_uninstall_review(&mut self, request: manage::GearUninstallRequest, now: f64) {
        let depth = self.stack.len();
        self.open(Page::GameManage(request.app_id), now);
        if self.stack.len() > depth {
            self.manage.queue_gear_uninstall_review(request);
        }
    }

    /// Replace the top stacked page in place (e.g. Normal ↔ Foil card view).
    pub(crate) fn replace_top(&mut self, page: Page, now: f64) {
        if !self.try_chat_navigation(page.chat_target()) {
            return;
        }
        self.clear_controller_property_returns();
        self.retire_news_entries_from(self.stack.len().saturating_sub(1));
        self.profile.on_open_page(&page);
        if matches!(page, Page::Settings) {
            self.settings.reset_for_reopen();
        }
        let key = self.page_state_key_at(&page, self.stack.len().saturating_sub(1));
        self.memory.remove(&key);
        self.scroll.retain(|k, _| !k.starts_with(&key));
        if let Some(top) = self.stack.last_mut() {
            *top = page;
        } else {
            self.stack.push(page);
        }
        if self.qam_return_section.is_some() && !self.stack.contains(&Page::Settings) {
            self.qam_return_section = None;
            self.qam_bluetooth_return = None;
        }
        self.arrive(now, 0.0);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn cancel_layout_review(&mut self) -> bool {
        if !matches!(self.page(), Page::Controller(_)) || !self.settings.layout.back() {
            return false;
        }
        self.focus.current = None;
        self.focus.moved = true;
        true
    }

    fn consume_private_editor_exit(&mut self, ctx: &egui::Context, state: &client::State) -> bool {
        if !matches!(self.page(), Page::GameManage(_)) { return false; }
        // Existing destructive confirmation always owns the first Back.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.cancel_move_review() {
            self.focus.take_press();
            ctx.request_repaint();
            return true;
        }
        if self.manage.cancel_inline_confirm(&mut self.focus) {
            self.focus.take_press();
            ctx.request_repaint();
            return true;
        }
        steam_ui::game_menus::consume_private_beta_editor_back(self, ctx,
            (state.phase == client::state::Phase::LoggedIn && state.online()
                && state.steam_id != 0 && state.launch_epoch != 0).then_some(state.steam_id),
            state.launch_epoch)
    }

    pub(crate) fn back(&mut self, now: f64) {
        if steam_ui::compat_feedback::consume_back(self) { return; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.activate_product.is_open() && !self.pin_modal_open()
            && !self.cloud_conflict.is_open() && !self.launch_dialog
            && self.menu.is_none() && self.quick_access.is_none()
            && self.game_gear_menu.is_none() && self.library_filter_drawer.is_none()
            && (collections::close_account_create_keyboard(self)
                || collections::close_hidden_readonly_detail(self)) {
            return;
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if screens::controller_view::handle_direct_back(self)
            || screens::controller_templates_preview::handle_direct_back(self)
        {
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.cancel_layout_review() {
            return;
        }
        if matches!(self.page(), Page::GameManage(_))
            && self.manage.cancel_inline_confirm(&mut self.focus)
        {
            return;
        }
        #[cfg(target_os = "linux")]
        if matches!(self.page(), Page::Media(_))
            && self.media.dismiss_active_dialog_or_fullscreen()
        {
            return;
        }
        if self.support_pending.take().is_some() && matches!(self.page(), Page::Support(..)) {
            return;
        }
        if let Some((handoff, _)) = self.store_handoff.take()
            && matches!(self.page(), Page::Cart | Page::StoreApp(_) | Page::Wishlist)
        {
            self.focus.current = handoff.product_source()
                .filter(|(id, _)| self.page() == Page::StoreApp(*id))
                .map(|(_, source)| source);
            self.focus.by_pointer = false;
            self.focus.moved = true;
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(self.page(), Page::LocalCollections(..)) && self.local_groups.cancel() {
            self.library_search_open = false;
            self.osk.reset_focus();
            self.focus.current = None;
            return;
        }
        if self.is_steam_skin()
            && matches!(self.page(), Page::Tab(Tab::Library))
            && self.steam_library_collection.take().is_some()
        {
            self.focus.current = None;
            let key = format!("{}/page", self.page().key());
            self.scroll.remove(&key);
            return;
        }
        if shortcuts::close_picker(self) {
            return;
        }
        if self.chat_emoticon_picker {
            if self.is_steam_skin() && self.drafts.emoticon_search.editing {
                // The real, current private search owner gets the edge on its
                // next paint. A context-free Back never closes two layers.
                self.drafts.emoticon_search.queue_back();
            } else {
                self.chat_emoticon_picker = false;
                self.drafts.emoticon_search = Default::default();
                if let Page::Chat(target) = self.page() && !self.drafts.quick_chat_open() {
                    chat_drafts::restore_overlay_focus(self, target, chat_drafts::ChatOverlay::Emoticons);
                } else {
                    self.focus.redirect_direction(screens::chat_input_id());
                }
            }
            return;
        }
        if settings::consume_active_settings_back(self) {
            return;
        }
        if !self.stack.is_empty() {
            let next = self.stack.len().checked_sub(2).and_then(|i| self.stack.get(i)).and_then(Page::chat_target);
            if !self.try_chat_navigation(next) {
                return;
            }
            self.remember();
            self.retire_news_entries_from(self.stack.len() - 1);
            let running_pop=self.running_controller_return.as_ref().is_some_and(|origin|origin.root_child_current(self));
            let qam_bluetooth_child_visit = self.page_focus_epoch;
            let qam_bluetooth_section = self.settings.is_section(settings::BLUETOOTH);
            let popped = self.stack.pop();
            let running_restore=if running_pop {
                self.running_controller_return.take().filter(|origin|
                    popped==Some(Page::Controller(origin.app)) && origin.parent_is_current(self))
            } else {None};
            // Only a real Controller pop can arm its own direct parent's
            // ticket. Popping inner Properties has a different stack index.
            let restore = self.controller_property_returns.remove(&self.stack.len()).filter(|origin| {
                popped == Some(Page::Controller(origin.app)) && origin.parent_is_current(&self.stack, self.tab)
            });
            self.controller_property_paint = None;
            self.controller_property_pending = None;
            self.arrive(now, -1.0);
            self.controller_property_pending = restore.map(|origin| ControllerPropertyPending {
                origin, returned_visit: self.page_focus_epoch, refresh_waited: false,
            });
            // Only the exact AppRunning-origin Controller pop may remake its
            // original left drawer. A nested Properties return has its own ticket.
            self.running_controller_pending=running_restore.filter(|_|self.controller_property_pending.is_none())
                .map(|origin|(origin,self.page_focus_epoch));
            if matches!(popped, Some(Page::Settings))
                && !matches!(self.stack.last(), Some(Page::Settings))
            {
                let recall = self.qam_bluetooth_return.take().filter(|(parent, depth, child_visit, _)|
                    qam_bluetooth_section && *child_visit == qam_bluetooth_child_visit
                        && *depth == self.stack.len() && parent == &self.page());
                if let Some(section) = self.qam_return_section.take() && self.can_restore_qam() {
                    let mut drawer = quick_access::QuickAccess::new(now, section);
                    if section == quick_access::Section::System && let Some((_, _, _, recall)) = recall {
                        drawer.arm_bluetooth_recall(recall);
                    }
                    self.quick_access = Some(drawer);
                    self.apply_focus_event(focus_arbitrator::FocusEvent::OpenRightQam);
                }
            }
        } else if self.in_game() {
            self.active = false;
        } else if self.tab != Tab::Home {
            let restore_home = self.is_steam_skin();
            let _ = self.try_switch_tab_with_return(Tab::Home, now, true, restore_home);
        } else {
            self.open_menu(now);
        }
    }

    /// Show another tab. `take_focus`: move focus into it (LB/RB, B), or
    /// leave it on the tab bar (moving along the tabs).
    pub(crate) fn switch_tab(&mut self, tab: Tab, now: f64, take_focus: bool) {
        let _ = self.try_switch_tab(tab, now, take_focus);
    }

    fn try_switch_tab(&mut self, tab: Tab, now: f64, take_focus: bool) -> bool {
        self.try_switch_tab_with_return(tab, now, take_focus, false)
    }

    fn try_switch_tab_with_return(&mut self, tab: Tab, now: f64, take_focus: bool, restore_home: bool) -> bool {
        if tab == Tab::Store && self.gate_pin_surface(system::family_pin::RestrictedSurface::Store) {
            return false;
        }
        if tab == self.tab && self.stack.is_empty() {
            self.select_page();
            return true;
        }
        // A caller that follows navigation with another mutation must know
        // whether the active draft was actually parked.
        if !self.try_chat_navigation(None) {
            return false;
        }
        self.select_page();
        let keep = self.focus.current;
        self.remember();
        let slide = if tab.index() >= self.tab.index() { 1.0 } else { -1.0 };
        self.qam_return_section = None;
        self.qam_bluetooth_return = None;
        self.truncate_pages(0);
        self.tab = tab;
        if tab == Tab::Home {
            let home_key = format!("{}/page", Page::Tab(Tab::Home).key());
            // Explicit Home navigation retains its established reset. Back
            // returns to the remembered Home, including the existing offset.
            if !restore_home { self.scroll.remove(&home_key); }
            self.bar_hide = 0.0;
        }
        self.arrive(now, slide);
        if !take_focus {
            self.focus.current = keep;
        }
        true
    }

    pub(super) fn browse_soundtracks_from_qam(&mut self, now: f64) -> bool {
        // Even a same-tab browse changes the filter, focus and scroll. The
        // ordinary same-tab navigation itself need not park a chat draft.
        if self.tab == Tab::Library && self.stack.is_empty() && !self.try_chat_navigation(None) {
            return false;
        }
        if !self.try_switch_tab(Tab::Library, now, true) {
            return false;
        }
        self.steam_library_tab = steam_ui::library::LibraryTab::Soundtracks;
        self.steam_library_collection = None;
        self.library_search_open = false;
        self.library_query.clear();
        let scroll = self.scroller("page");
        scroll.pos = 0.0;
        scroll.target = 0.0;
        self.focus.current = Some(self.steam_library_tab.id());
        true
    }

    pub(crate) fn sync_input_tuning(&mut self, swap_ab: bool, repeat: u8, stick: u8) -> bool {
        let tune_key = (swap_ab, repeat, stick);
        if self.last_tuned != Some(tune_key) {
            input::tune(tune_key.0, tune_key.1, tune_key.2);
            self.last_tuned = Some(tune_key);
            true
        } else {
            false
        }
    }

    pub(crate) fn open_settings_at(&mut self, section: usize, now: f64) {
        self.settings.open_at(section);
        self.open(Page::Settings, now);
    }

    pub(crate) fn open_settings_from_qam(&mut self, section: usize, return_qam: quick_access::Section, now: f64) {
        let depth = self.stack.len();
        self.open_settings_at(section, now);
        if self.stack.len() == depth {
            // PIN-gated navigation did not create a Settings visit.
            return;
        }
        self.qam_bluetooth_return = None;
        self.qam_return_section = (!self.in_game() && self.playback == Playback::Idle).then_some(return_qam);
        self.quick_access = None;
        if self.focus_arbitrator.active_layer() == focus_arbitrator::ForegroundLayer::RightQam {
            self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
        }
    }

    fn open_bluetooth_settings_from_qam(&mut self, recall: quick_access::BluetoothQamRecall, now: f64) -> bool {
        // Only the already eligible launcher Settings route has a proven B
        // return. The existing Settings helper remains the sole PIN gate.
        if !self.active || self.in_game() || self.playback != Playback::Idle
            || recall.scope.page_visit != self.page_focus_epoch
            || recall.scope.account == 0 || recall.scope.login == 0 || recall.scope.launch_epoch == 0
            || recall.scope.game.is_some() || !recall.scroll.is_finite() || recall.scroll < 0.0
        { return false; }
        let parent = self.page();
        let depth = self.stack.len();
        self.open_settings_from_qam(settings::BLUETOOTH, quick_access::Section::System, now);
        if self.stack.len() != depth + 1 || self.page() != Page::Settings
            || self.qam_return_section != Some(quick_access::Section::System)
        { return false; }
        self.qam_bluetooth_return = Some((parent, depth, self.page_focus_epoch, recall));
        true
    }

    fn recording_drawer_blocked(&self) -> bool {
        self.pin_modal_open() || self.cloud_conflict.is_open() || self.activate_product.is_open()
            || self.is_lock_screen_active() || self.launch_dialog || self.osk_open()
            || self.shortcut_picker.is_some() || self.guide_chord_sheet
    }

    // The native QAM painter owns the real BigPicture while it is temporarily
    // taken out of SteamApp. Never infer this scope from app.bigpicture there.
    #[cfg(target_os = "linux")]
    fn replay_navigation_launcher(&self, app: &SteamApp, ctx: &egui::Context) -> bool {
        self.active && self.playback == Playback::Idle && !self.in_game()
            && app.state.playing.is_none() && app.state.launching.is_none()
            && !app.demo && !app.exiting && !app.recording_private_surface()
            && !self.recording_drawer_blocked() && self.menu.is_none()
            && self.game_gear_menu.is_none() && self.library_filter_drawer.is_none()
            && !self.chat_emoticon_picker
            && matches!(self.focus_arbitrator.active_layer(), focus_arbitrator::ForegroundLayer::LauncherBase
                | focus_arbitrator::ForegroundLayer::RightQam)
            && ctx.viewport_id() == egui::ViewportId::ROOT && handoff::focused(ctx)
            && ctx.current_pass_index() == 0 && !ctx.will_discard()
            && signed_recording_owner(app).is_some()
    }

    fn can_restore_qam(&self) -> bool {
        self.active && !self.in_game() && self.playback == Playback::Idle
            && self.menu.is_none() && self.quick_access.is_none()
            && self.game_gear_menu.is_none() && self.library_filter_drawer.is_none()
            && !self.cloud_conflict.is_open() && !self.activate_product.is_open()
            && !self.pin_modal_open() && !self.osk_open() && !self.launch_dialog
            && self.shortcut_picker.is_none() && !self.chat_emoticon_picker
            && self.focus_arbitrator.active_layer() == focus_arbitrator::ForegroundLayer::LauncherBase
    }

    /// Also observes shortcut launches, which do not emit the Steam GameStarted event.
    fn update_playback(&mut self, target: Playback) -> bool {
        let launched = self.playback == Playback::Idle && target != Playback::Idle;
        if launched {
            self.qam_return_section = None;
            self.qam_bluetooth_return = None;
        }
        self.playback = target;
        launched
    }

    /// Observe an explicit `(wall_utc, monotonic_ms)` clock sample and wake
    /// Steam CM reconnect when wall-clock stepped forward by `> 60s`.
    pub(crate) fn observe_clock_sample(&mut self, wall_utc: u64, monotonic_ms: u64) -> Option<u64> {
        self.evaluate_clock_recovery_status(wall_utc);
        let event = self.clock_jump.observe(wall_utc, monotonic_ms)?;
        let delta_secs = i64::try_from(event.jumped_secs).unwrap_or(i64::MAX);
        // A step wakes reconnect, but it is not by itself a trusted time source.
        self.clock_anchor_refresh = true;
        if !matches!(self.clock_recovery_status, system::clock_recovery::ClockRecoveryStatus::ColdBootEpochDetected { .. }) {
            self.clock_recovery_status = system::clock_recovery::ClockRecoveryStatus::Synced;
        }
        client::session::notify_clock_stepped(delta_secs);
        Some(event.jumped_secs)
    }

    /// Evaluate whether `wall_utc` falls behind the known-good Odin 3 post-cold-boot anchor
    /// (`2026-10-18` built-in systemd epoch + 1 day), updating `clock_recovery_status`.
    pub(crate) fn evaluate_clock_recovery_status(&mut self, wall_utc: u64) {
        if matches!(
            self.clock_recovery_status,
            system::clock_recovery::ClockRecoveryStatus::SyncInProgress
        ) {
            return;
        }
        let anchor = system::clock_recovery::SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC
            .saturating_add(86_400).max(self.clock_anchor_utc.unwrap_or_default());
        let detected = system::clock_recovery::detect_cold_boot_epoch(
            wall_utc,
            anchor,
            system::clock_recovery::DEFAULT_CLOCK_SKEW_THRESHOLD_SECS,
        );
        if detected.needs_recovery() {
            self.clock_recovery_status = detected;
        } else if matches!(
            self.clock_recovery_status,
            system::clock_recovery::ClockRecoveryStatus::ColdBootEpochDetected { .. }
        ) {
            self.clock_recovery_status = system::clock_recovery::ClockRecoveryStatus::Synced;
        }
    }

    /// Observe a client event for TLS clock-skew errors or successful reconnection.
    pub(crate) fn observe_clock_event(&mut self, event: &client::Event) {
        match event {
            client::Event::ConnectionError { message, .. } | client::Event::LoginFailed(message) => {
                if system::clock_recovery::is_tls_clock_skew_error(message)
                    || client::session::is_tls_clock_skew_error(message)
                {
                    self.clock_recovery_status =
                        system::clock_recovery::ClockRecoveryStatus::TlsErrorSuspectsClockSkew;
                }
            }
            client::Event::LoggedIn { .. } | client::Event::Link(client::Link::Online) => {
                // Becoming online can make the host time service available after boot.
                // Neither an offline login nor an online event itself certifies the time.
                if self.clock_anchor_utc.is_none() && matches!(event, client::Event::Link(client::Link::Online)) {
                    self.clock_anchor_refresh = true;
                }
                if matches!(
                    self.clock_recovery_status,
                    system::clock_recovery::ClockRecoveryStatus::TlsErrorSuspectsClockSkew
                ) {
                    self.clock_recovery_status = system::clock_recovery::ClockRecoveryStatus::Synced;
                }
            }
            _ => {}
        }
    }

    /// Returns `true` when the non-blocking cold-boot / TLS clock sync banner should be shown.
    pub(crate) fn clock_recovery_banner_visible(&self) -> bool {
        self.clock_recovery_status.needs_recovery()
            || matches!(
                self.clock_recovery_status,
                system::clock_recovery::ClockRecoveryStatus::SyncInProgress
            )
    }

    /// Poll background clock sync worker completion and wake Steam CM reconnect on success.
    pub(crate) fn poll_clock_sync(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.clock_sync_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(delta_secs)) => {
                self.clock_sync_rx = None;
                self.clock_recovery_status = system::clock_recovery::ClockRecoveryStatus::Synced;
                self.clock_anchor_refresh = true;
                client::session::notify_clock_stepped(delta_secs.max(61));
                ctx.request_repaint();
            }
            Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                self.clock_sync_rx = None;
                if matches!(
                    self.clock_recovery_status,
                    system::clock_recovery::ClockRecoveryStatus::SyncInProgress
                ) {
                    self.clock_recovery_status =
                        system::clock_recovery::ClockRecoveryStatus::TlsErrorSuspectsClockSkew;
                }
                ctx.request_repaint();
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    /// Spawn a non-blocking background clock recovery attempt (NTP ladder + plain-HTTP Date probe).
    pub(crate) fn trigger_clock_sync(&mut self, ctx: &egui::Context) {
        if self.clock_sync_rx.is_some() {
            return;
        }
        self.clock_recovery_status = system::clock_recovery::ClockRecoveryStatus::SyncInProgress;
        let (tx, rx) = mpsc::channel();
        self.clock_sync_rx = Some(rx);
        let wake_ctx = ctx.clone();
        let _ = std::thread::Builder::new().name("bp-clock-sync".into()).spawn(move || {
            let before = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            #[cfg(target_os = "linux")]
            let ntp_ok = {
                let mut ok = false;
                for cmd in system::clock_recovery::build_recovery_ladder_commands() {
                    if std::process::Command::new(&cmd.program)
                        .args(&cmd.args)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success())
                    {
                        ok = true;
                    }
                }
                ok
            };
            #[cfg(not(target_os = "linux"))]
            let ntp_ok = false;
            let after = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(before);
            let step = after.abs_diff(before);
            let mut delta = i64::try_from(step).unwrap_or(i64::MAX);
            let mut probe_aligned = false;
            if step <= 60 {
                // Fallback: probe plain-HTTP `Date:` header (works even when TLS certs are not yet valid).
                let cfg = system::clock_recovery::PlainHttpDateProbeConfig::default();
                if let Some(net_utc) = probe_plain_http_date_utc(&cfg) {
                    let skew = i128::from(net_utc) - i128::from(after);
                    let skew_i64 = skew.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
                    if skew_i64.saturating_abs() <= 60 {
                        probe_aligned = true;
                    } else {
                        delta = skew_i64;
                    }
                }
            }
            let outcome = if step > 60 {
                Ok(delta.saturating_abs().max(61))
            } else if delta.saturating_abs() > 60 {
                Err("system clock is still skewed; NTP sync did not step the clock".to_owned())
            } else if ntp_ok || probe_aligned {
                Ok(61)
            } else {
                Err("clock sync did not reach NTP or HTTP Date".to_owned())
            };
            let _ = tx.send(outcome);
            wake_ctx.request_repaint();
        });
        ctx.request_repaint();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn poll_clock_anchor(&mut self, rt: &tokio::runtime::Runtime, ctx: &egui::Context) {
        if let Some(rx) = &self.clock_anchor_worker {
            match rx.try_recv() {
                Ok(anchor) => {
                    self.clock_anchor_utc = anchor.or(self.clock_anchor_utc);
                    self.clock_anchor_worker = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.clock_anchor_worker = None,
                Err(mpsc::TryRecvError::Empty) => return,
            }
        }
        if self.clock_anchor_started && !self.clock_anchor_refresh { return; }
        self.clock_anchor_started = true;
        self.clock_anchor_refresh = false;
        let (tx, rx) = mpsc::channel();
        self.clock_anchor_worker = Some(rx);
        let wake = ctx.clone();
        rt.spawn_blocking(move || {
            use system::clock_recovery::{ClockGuard, SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC};
            let anchor = ClockGuard::default_anchor_path().and_then(|path| {
                let mut guard = ClockGuard::new(path);
                // A successful time-setting command, HTTP Date, login or an ordinary wall-clock
                // jump is not synchronization evidence. Only accept the host's positive NTP status.
                let synced = std::process::Command::new("timeout")
                    .args(["2s", "timedatectl", "show", "--property=NTPSynchronized", "--value"]).output()
                    .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "yes");
                if synced && let Ok(wall) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
                    let utc = wall.as_secs();
                    if utc >= SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC.saturating_add(86_400) {
                        if let Err(err) = guard.record_known_good(utc) {
                            tracing::warn!("could not persist trusted clock anchor: {err}");
                        }
                    }
                }
                guard.anchor_utc_secs()
            });
            let _ = tx.send(anchor);
            wake.request_repaint_of(egui::ViewportId::ROOT);
        });
    }

    // Keep hotplug detection alive even with a game in front or an entirely idle UI.
    // A stable probe schedules no UI frame. The Display settings rail has its own visible clock.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn poll_dock_background(&mut self, rt: &tokio::runtime::Runtime, ctx: &egui::Context) {
        use system::dock_profile::{dock_receipt, refresh_dock_linux};
        if self.dock_worker.as_ref().is_some_and(|watch| !watch.0.is_finished()) { return; }
        let wake = ctx.clone();
        self.dock_worker = Some(DockWatch(rt.spawn(async move {
            loop {
                let changed = tokio::task::spawn_blocking(|| {
                    let before = dock_receipt();
                    let _ = refresh_dock_linux();
                    let after = dock_receipt();
                    before.requested != after.requested || before.modes != after.modes || before.detail != after.detail
                }).await;
                match changed {
                    Ok(true) => wake.request_repaint_of(egui::ViewportId::ROOT),
                    Ok(false) => {}
                    Err(_) => break,
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        })));
    }

    /// Settings publishes its selected rail as its preferred focus target after layout, for both skins.
    /// Use that stable destination rather than keyboard focus, which may be in the settings body.
    fn settings_rail_visible(&self, sections: &[usize]) -> bool {
        self.page() == Page::Settings && sections.iter().any(|&section|
            self.preferred == Some(Id::unique(("bp-set-nav", section))))
    }

    /// Lightweight periodic wall-clock vs monotonic jump check (at most once
    /// per second). Immediately wakes Steam CM reconnect after Odin 3 cold-boot
    /// `08:00` -> real network time `chronyd` step (`> 60s`).
    pub(crate) fn check_clock_jump(&mut self) -> Option<u64> {
        let now_mono = std::time::Instant::now();
        if self
            .clock_jump_last_check
            .is_some_and(|prev| now_mono.saturating_duration_since(prev) < std::time::Duration::from_secs(1))
        {
            return None;
        }
        self.clock_jump_last_check = Some(now_mono);
        let origin = *self.clock_jump_origin.get_or_insert(now_mono);
        let mono_ms = u64::try_from(now_mono.saturating_duration_since(origin).as_millis()).unwrap_or(u64::MAX);
        let wall_utc = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.observe_clock_sample(wall_utc, mono_ms)
    }

    /// Resolve the active 2-Tier SDR Display Color / Night Mode plan (strictly
    /// bypassed whenever HDR or Auto-HDR is active).
    pub(crate) fn active_color_pass_plan(&mut self, ctx: &egui::Context) -> color_pass::ColorPassPlan {
        self.settings.active_color_pass_plan(ctx, &self.sys_status.clock)
    }

    fn scroller(&mut self, key: &str) -> &mut Scroller {
        let k = format!("{}/{key}", self.page_state_key());
        self.scroll.entry(k).or_default()
    }
}

fn id_pair(arg: &str) -> Option<(GroupChatId, ChatRoomId)> {
    let (group, room) = arg.strip_prefix("group:")?.split_once('/')?;
    Some((group.parse().ok()?, room.parse().ok()?))
}

// A destructive chord opens only a review. Isolate its whole opening
// batch, even outside reader pages. Ordinary Guide is otherwise unchanged.
#[cfg(test)]
#[test]
fn w24_force_quit_batch_isolates_opening_and_does_not_change_guide() {
    let mut batch = vec![(Press::A, false), (Press::Guide, false), (Press::ForceQuitPrompt, false),
                         (Press::Move(Dir::Down), false)];
    isolate_force_quit_opening(&mut batch);
    assert_eq!(batch, [(Press::ForceQuitPrompt, false)]);
    let mut ordinary = vec![(Press::Guide, false), (Press::A, false)];
    isolate_force_quit_opening(&mut ordinary);
    assert_eq!(ordinary, [(Press::Guide, false), (Press::A, false)]);
    let mut synthetic = vec![(Press::ForceQuitPrompt, true)];
    isolate_force_quit_opening(&mut synthetic);
    assert_eq!(synthetic, [(Press::ForceQuitPrompt, true)]);
}
fn isolate_force_quit_opening(presses: &mut Vec<(Press, bool)>) {
    let force = presses.iter().any(|&(p, from_keys)| p == Press::ForceQuitPrompt && !from_keys);
    if !force { return; }
    presses.retain(|(p, _)| matches!(p, Press::Screenshot | Press::SaveClip));
    presses.push((Press::ForceQuitPrompt, false));
}

// A page reader and its covering drawer cannot own the same input batch.
// Keep capture shortcuts independent; never replay the rest into either layer.
fn reader_drawer_opening_batch(
    presses: &mut Vec<(Press, bool)>, page_owns_start: bool, force_quit_can_open: bool,
) -> bool {
    let opener = presses.iter().rev().find(|&&(p, _)| match p {
        Press::Guide | Press::QuickAccess => true,
        Press::Start => !page_owns_start,
        Press::ForceQuitPrompt => force_quit_can_open,
        _ => false,
    }).copied();
    let Some(opener) = opener else { return false; };
    presses.retain(|(p, _)| matches!(p, Press::Screenshot | Press::SaveClip));
    presses.push(opener);
    true
}

fn hidden_card_input_batch(presses: &mut Vec<(Press, bool)>) {
    let actionable = presses.iter().filter(|(p, _)| !matches!(p, Press::Screenshot | Press::SaveClip)).count();
    if actionable != 1 {
        presses.retain(|(p, _)| !matches!(p, Press::A | Press::Start));
    }
}

fn direct_reader_page(page: &Page) -> bool {
    match page {
        Page::Review(..) | Page::News(..) | Page::Video(..) | Page::Chat(..) => true,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::CommunityNews(_, screens::community_news::View::Article { .. }) => true,
        _ => false,
    }
}

fn reader_frame_key(ctx: &egui::Context, purpose: &'static str) -> Id {
    Id::new(("native-reader-input", ctx.viewport_id(), purpose))
}

fn reader_frame_marked(ctx: &egui::Context, purpose: &'static str) -> bool {
    let key = reader_frame_key(ctx, purpose);
    ctx.data(|d| d.get_temp::<u64>(key)) == Some(ctx.cumulative_frame_nr())
}

fn mark_reader_frame(ctx: &egui::Context, purpose: &'static str) {
    let key = reader_frame_key(ctx, purpose);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(key, frame));
}

// A second layout pass may redraw, but must not apply another scroll/toggle.
fn take_direct_reader_edges(ctx: &egui::Context) -> bool {
    if reader_frame_marked(ctx, "edges") { return false; }
    mark_reader_frame(ctx, "edges");
    true
}

fn launch_draft_overlay_action_allowed(
    action: osk::OverlayAction, scope_current: bool, physical_edit: bool,
) -> bool {
    scope_current && (!physical_edit || !matches!(action, osk::OverlayAction::Submit))
}

// A vertical D-pad repeat at the edge of registered items should move through the
// activity feed. Reveals after a successful focus move stay in the normal scroller.
fn detail_edge_step(dir: Option<Dir>, moved: bool, height: f32, viewport: f32, scale: f32) -> f32 {
    if moved || !height.is_finite() || !viewport.is_finite() || height <= viewport { return 0.0; }
    match dir {
        Some(Dir::Down) => 120.0 * scale,
        Some(Dir::Up) => -120.0 * scale,
        _ => 0.0,
    }
}

/// Drain controller events even when the root window has no frame to draw.
#[derive(Clone, Copy)]
struct QamVoiceOrigin {
    scope: model::voice::VoiceSessionScope,
    launch_epoch: u64,
    game: Option<AppId>,
    revision: u64,
    configure: Option<u64>,
    surface: PictureSurface,
    route: steam_ui::VoiceRoute,
    depth: usize,
}
impl QamVoiceOrigin {
    fn matches(self, state: &client::State, ctx: &egui::Context) -> bool {
        let native = self.surface != PictureSurface::Launcher;
        steam_ui::voice_session(state) == Some(self.scope) && state.launch_epoch == self.launch_epoch
            && state.playing == self.game && state.playing_revision == self.revision
            && state.launching.is_none() && (!native || self.configure.is_some())
            && self.configure == qam_visible_configure_generation(ctx, native)
    }
}

struct QamVoiceReturn {
    drawer: quick_access::QuickAccess,
    origin: QamVoiceOrigin,
}

fn qam_configure_id(ctx: &egui::Context) -> Id {
    Id::new(("native-qam-configured-output", ctx.viewport_id()))
}

/// 06 publishes only from a real native Configure/retirement on this exact
/// layer context. No frame-count, size or cached output name substitutes.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn publish_qam_configure_generation(ctx: &egui::Context, generation: Option<u64>) {
    let id = qam_configure_id(ctx);
    ctx.data_mut(|data| {
        if let Some(generation) = generation.filter(|&value| value != 0) {
            data.insert_temp(id, generation);
        } else {
            data.remove::<u64>(id);
        }
    });
}

#[derive(Default)]
struct PrivateBetaInputBatch {
    parent: Option<(Press, bool)>,
    dir: Option<Dir>,
    confirm: bool,
}

fn private_beta_input_batch(presses: &[(Press, bool)]) -> PrivateBetaInputBatch {
    let parent = presses.iter().copied().find(|(press, _)| *press == Press::B)
        .or_else(|| presses.iter().copied().find(|(press, _)|
            matches!(press, Press::Guide | Press::QuickAccess)));
    if parent.is_some() { return PrivateBetaInputBatch { parent, ..Default::default() }; }
    let dir = presses.iter().rev().find_map(|(press, _)| match *press {
        Press::Move(dir) => Some(dir),
        _ => None,
    });
    PrivateBetaInputBatch { parent: None, dir,
        confirm: dir.is_none() && presses.iter().filter(|(p, _)| *p == Press::A).count() == 1 }
}

#[test]
fn w17_private_beta_batch_keeps_only_local_controls_and_one_parent_exit() {
    let local = private_beta_input_batch(&[(Press::Lt, false), (Press::A, false), (Press::ToggleOsk, true)]);
    assert!(local.parent.is_none() && local.dir.is_none() && local.confirm);
    let moving = private_beta_input_batch(&[(Press::A, false), (Press::Move(Dir::Down), false)]);
    assert_eq!(moving.dir, Some(Dir::Down));
    assert!(!moving.confirm);
    for batch in [[(Press::ToggleOsk, true), (Press::B, false)],
                  [(Press::B, false), (Press::A, false)],
                  [(Press::QuickAccess, false), (Press::B, false)]] {
        let routed = private_beta_input_batch(&batch);
        assert_eq!(routed.parent, Some((Press::B, false)));
        assert!(!routed.confirm && routed.dir.is_none());
    }
    let covered = private_beta_input_batch(&[(Press::A, false), (Press::QuickAccess, false)]);
    assert_eq!(covered.parent, Some((Press::QuickAccess, false)));
    assert!(!covered.confirm);
}

fn qam_visible_configure_generation(ctx: &egui::Context, native: bool) -> Option<u64> {
    if !native { return None; }
    let id = qam_configure_id(ctx);
    ctx.data(|data| data.get_temp::<u64>(id))
}

#[test]
fn w50_m4_qam_configure_context_lock_preserves_native_generation() {
    let ctx = egui::Context::default();
    let other = egui::Context::default();
    assert_eq!(qam_visible_configure_generation(&ctx, true), None);
    publish_qam_configure_generation(&ctx, Some(55));
    assert_eq!(qam_visible_configure_generation(&ctx, true), Some(55));
    assert_eq!(qam_visible_configure_generation(&ctx, false), None);
    assert_eq!(qam_visible_configure_generation(&other, true), None);
    publish_qam_configure_generation(&ctx, Some(56));
    assert_eq!(qam_visible_configure_generation(&ctx, true), Some(56));
    publish_qam_configure_generation(&ctx, Some(0));
    assert_eq!(qam_visible_configure_generation(&ctx, true), None);
    publish_qam_configure_generation(&ctx, Some(57));
    publish_qam_configure_generation(&ctx, None);
    assert_eq!(qam_visible_configure_generation(&ctx, true), None);
}

/// A read-only copy of the producer's exact same-launch native HUD evidence.
/// The optional key is not inferred from an AppId or stored profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShortcutHudObservation {
    pub(super) key: Option<crate::overlay::ManagedShortcutHudKey>,
    pub(super) receipt: Option<(crate::overlay::ManagedShortcutHudKey, crate::overlay::ManagedGameHudReceipt)>,
}

impl BigPicture {
    pub(super) fn managed_shortcut_hud_observation(&self, app: &SteamApp, covered: bool)
        -> Option<ShortcutHudObservation>
    {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let Playback::Shortcut { serial, .. } = self.playback else { return None; };
            let owner = app.state.steam_id;
            let epoch = app.state.launch_epoch;
            let admitted = !covered && self.active && !app.demo && !app.exiting
                && app.state.phase == client::state::Phase::LoggedIn && app.state.online()
                && owner != 0 && epoch != 0 && serial != 0 && self.shortcut_snapshot_owner == Some(owner)
                && app.state.playing.is_none() && app.state.launching.is_none()
                && !self.recording_drawer_blocked() && !app.recording_private_surface()
                && !app.overlay.recording_covers_game() && app.overlay.ingame.is_none()
                && !app.resume.as_ref().is_some_and(|m| m.has_pending());
            let key = admitted.then(|| self.odin.managed_shortcut_hud_context()).flatten()
                .filter(|key| key.valid() && key.owner == owner && key.launch_epoch == epoch
                    && key.serial == serial);
            let receipt = key.and_then(|key| app.overlay.managed_shortcut_hud_receipt(key)
                .map(|receipt| (key, receipt)));
            Some(ShortcutHudObservation { key, receipt })
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = (app, covered); None }
    }
}

/// 06 calls this on trusted native foreground/output observations and on loss,
/// including ordinary frames when the QAM is closed. A profile is only level
/// intent; only the present provider may write its first presentation receipt.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn sync_managed_game_hud(
    app: &mut SteamApp, ctx: &egui::Context, foreground: Option<(u32, u64, u64)>, permitted: bool,
) {
    let current = foreground.filter(|&(app_id, launch_revision, output_generation)| {
        app_id != 0 && output_generation != 0 && launch_revision != 0
            && app.state.playing == Some(app_id) && app.state.playing_revision == launch_revision
            && app.state.launch_epoch != 0 && signed_recording_owner(app).is_some()
    });
    let key = current.map(|(app_id, launch_revision, output_generation)| {
        crate::overlay::ManagedGameHudKey { app_id, launch_revision, output_generation }
    });
    let permitted = permitted && key.is_some() && !app.demo && !app.exiting
        && app.state.launching.is_none() && !app.recording_private_surface()
        && !app.bigpicture.recording_drawer_blocked()
        && !app.resume.as_ref().is_some_and(|m| m.has_pending());
    let level = key.filter(|_| permitted).and_then(|key| {
        // The current drawer's actual in-memory value wins immediately. When
        // there is no drawer, use the same read-only ProfileStore resolver.
        if let Some(drawer) = &mut app.bigpicture.quick_access {
            drawer.managed_game_hud_level(&app._rt, ctx, key.app_id)
        } else {
            app.bigpicture.managed_game_hud_profile.level(&app._rt, ctx, key.app_id)
        }
    });
    app.overlay.sync_managed_game_hud(ctx, key, level, permitted);
    // The native provider separately synchronizes the shortcut layer. ROOT
    // only consumes its exact acknowledged lease, never grants that layer
    // based on the Steam key or a profile value. Retire on every loss.
    let observation = app.bigpicture.managed_shortcut_hud_observation(app,
        app.bigpicture.quick_access.is_some() || app.bigpicture.menu.is_some());
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora-current-shortcut-hud-observation"), observation));
}

pub fn poll(app: &mut SteamApp, ctx: &egui::Context, visible: bool) -> bool {
    if soundtrack::observe(app) { ctx.request_repaint_after(std::time::Duration::from_millis(200)); }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !app.demo && !app.exiting {
        app.bigpicture.poll_clock_anchor(&app._rt, ctx);
    }
    app.bigpicture.check_clock_jump();
    app.bigpicture.poll_clock_sync(ctx);
    app.bigpicture.sync_input_tuning(
        app.prefs.bigpicture_swap_ab,
        app.prefs.bigpicture_repeat,
        app.prefs.bigpicture_stick,
    );
    let signed_in = app.state.phase == client::state::Phase::LoggedIn;
    let focused = visible && ctx.input(|i| {
        let viewport = i.viewport();
        viewport.focused.unwrap_or(i.raw.focused) && viewport.minimized != Some(true)
            && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
    });
    // A game launched by Aurora owns Guide while the client is in the background.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    // Guide can enter Big Picture from the desktop too. Include the same
    // in-memory launch set before deciding whether to raise the window.
    let tracks_launches = app.bigpicture.active || (signed_in && app.bigpicture.pad.is_some());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let shortcut_snapshot = if tracks_launches && !app.demo && !app.exiting {
        screens::with_library(app, &mut vec![], |library, _| library.take_shortcut_playback_snapshot())
    } else {
        None
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let shortcut_snapshot_available = shortcut_snapshot.is_some();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let shortcut_owner = (shortcut_snapshot_available && signed_in && app.state.steam_id != 0)
        .then_some(app.state.steam_id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (shortcuts, shortcut_exit) = shortcut_snapshot.unwrap_or_default();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let shortcuts = Vec::new();
    let force_quit_identity = menu::ForceQuitIdentity::current(app);
    let bp = &mut app.bigpicture;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let drawer_owner = bp.odin.unbridged_pad_owner();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let unbridged = drawer_owner.is_some();
    // Only the input reader needs foreground edges for the fallback. Do not
    // mark ROOT focused: its UI/OSK must remain inert under the layer.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (drawer_handoff, focus_changed) = sync_drawer_pad_focus(
        &mut bp.unbridged_pad_owner, drawer_owner, focused, |active| input::pad_focus_changed(ctx, active),
    );
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let drawer_handoff = false;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if drawer_handoff || (focus_changed && !focused) {
        bp.queued.clear();
        bp.handoff_tap = None;
        bp.osk.cancel_confirm();
        bp.osk.update_touchpads(Default::default(), false);
        // A blur and regain may share one frame. Re-evaluate final focus
        // once even when the now-hidden reader has no fresh press to send.
        ctx.request_repaint();
    }
    if !focused || drawer_handoff {
        bp.force_quit = None;
        // A hidden launcher may not paint a frame during this focus change.
        if let Some(menu) = &mut bp.menu {
            if !menu.revoke_force_quit() { menu.blur(); }
        }
        // A footer click is deferred even on pages without a menu.
        bp.modal_keys.clear();
        bp.pointer_hint = None;
        bp.queued.clear();
        bp.support_pending = None;
        bp.store_handoff = None;
    }
    bp.chat_input_blocked = !focused;
    let target = Playback::resolve(app.state.playing, &shortcuts);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let target = if !shortcut_snapshot_available && tracks_launches && signed_in && !app.demo && !app.exiting {
        unresolved_shortcut_playback(bp.playback, app.state.playing, target)
    } else { target };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let shortcut_return = {
        let previous_owner = std::mem::replace(&mut bp.shortcut_snapshot_owner, shortcut_owner);
        if previous_owner.is_some() && previous_owner != shortcut_owner
            || target != bp.playback && matches!(target, Playback::Shortcut { .. } | Playback::Multiple)
            || app.state.launching.is_some()
        {
            // A new launch or lost ownership supersedes an asynchronous
            // Home repair, just as Steam's genuine GameStarted event does.
            crate::odin_session::game_focus_transition(false);
        }
        shortcut_home_return(bp.playback, target, previous_owner, shortcut_owner, shortcut_exit,
            app.state.launching.is_none() && !app.demo && !app.exiting)
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    bp.refresh_decky_target(target, &shortcuts);
    if bp.update_playback(target) {
        // P-P1-10: Trim decoded cover textures from GPU/RAM when launching a game.
        crate::image_cache::trim_for_game_launch(ctx);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if shortcut_return && bp.can_restore_qam() && !unbridged && app.overlay.ingame.is_none() {
        // The native Sway path confirms real focus and the singleton Home
        // twice after its existing bounded delay; no synthetic Steam event.
        crate::odin_session::game_focus_transition(true);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    bp.guard_launcher(ctx, visible, &app.state);
    let playing = bp.playback != Playback::Idle;
    // poll() runs even when ROOT is hidden. Stop playback/old preview without
    // waiting for a renderer, and retire the previous account/game scope.
    bp.startup_movie.check_login(ctx,app.state.steam_id,app.state.launch_epoch);
    if !signed_in || !app.state.online() || !bp.active || playing || app.exiting || app.demo {
        bp.startup_movie.retire(ctx);
    } else if !focused {
        bp.startup_movie.hide(ctx);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if signed_in && !app.demo && !app.exiting && (bp.active || playing) {
        bp.poll_dock_background(&app._rt, ctx);
    } else {
        bp.dock_worker = None;
    }
    if !app.demo && (!focused || playing || !signed_in) {
        bp.settings.stop_input_test();
    }
    if !focused || !bp.active || bp.in_game() {
        bp.guide_chord_sheet = false;
    }
    if !focused || !bp.active || !signed_in || !bp.is_steam_skin() || !bp.osk_open() {
        bp.osk.set_launcher_osk_x_down(false);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if unbridged || drawer_handoff {
        bp.osk.set_launcher_osk_x_down(false);
    }
    let Some(rx) = bp.pad.take() else { return false };
    let mut show_window = false;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let mut save_clip_requested = false;
    let mut had_pad_activity = false;
    // Bind FPS evidence to this actual drain, not a producer-side mailbox
    // that may contain a later event than the ones collected below.
    let horizontal = |press: &Press| matches!(press, Press::Move(Dir::Left | Dir::Right));
    input::begin_qam_fps_pad_drain(ctx,
        bp.queued.iter().any(horizontal) || bp.pointer_hint.as_ref().is_some_and(horizontal));
    let events: Vec<_> = rx.try_iter().collect();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut replay_requests = Vec::new();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut screenshot_requests = Vec::new();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let replay_cover_edge = events.iter().any(|e| matches!(e,
        PadEvent::Press(Press::Guide | Press::QuickAccess | Press::ToggleOsk | Press::B | Press::ForceQuitPrompt)
        | PadEvent::ForceQuitWitness(input::ForceQuitEvent::Prompt(_))));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let native_back = unbridged && events.iter().any(|e| matches!(e, PadEvent::Press(Press::B)));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if drawer_handoff || native_back { bp.odin.cancel_native_pad(); }
    for event in events {
        // Restore the exact original X press before any existing owner makes
        // a routing decision. Only the ordinary launcher branch may use its hold.
        let (event, physical_osk_x, fps_receipt) = match event {
            PadEvent::OskHeldXPress => (PadEvent::Press(Press::X), true, None),
            PadEvent::QamFpsMove(dir, receipt) => (PadEvent::Press(Press::Move(dir)), false, Some(receipt)),
            event => (event, false, None),
        };
        if pad_event_counts_as_user_activity(&event) {
            had_pad_activity = true;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        match unbridged_pad_route(unbridged, drawer_handoff, &event) {
            DrawerPadRoute::Edge(down, start, sampled_at) => {
                if !native_back {
                    bp.odin.push_unbridged_pad_edge(down, start, sampled_at,
                        app.state.steam_id, app.state.playing.unwrap_or(0), app.state.playing_revision);
                }
                ctx.request_repaint();
                continue;
            }
            DrawerPadRoute::Press(press) => {
                if !native_back || press == Press::B {
                    bp.odin.push_unbridged_pad_press(press);
                }
                ctx.request_repaint();
                continue;
            }
            DrawerPadRoute::Discard => continue,
            DrawerPadRoute::Root => {}
        }
        match event {
            PadEvent::Connected(n) => {
                if n == 0 && bp.force_quit.is_some() {
                    bp.force_quit = None;
                    if let Some(menu) = &mut bp.menu { menu.revoke_force_quit(); }
                    bp.queued.retain(|p| *p != Press::ForceQuitPrompt && *p != Press::A);
                }
                bp.controllers_connected(n);
            }
            PadEvent::ForceQuitWitness(witness) => {
                use input::ForceQuitEvent;
                match witness {
                    ForceQuitEvent::Prompt(ticket) => {
                        bp.force_quit = None;
                        // A replacement prompt cannot re-arm an already open
                        // destructive review; it first cancels that source.
                        if let Some(menu) = &mut bp.menu {
                            menu.revoke_force_quit();
                        } else if focused && bp.active && signed_in && !show_window
                            && let Some(identity) = force_quit_identity
                        {
                            bp.force_quit = Some(menu::ForceQuitAdmission::new(bp, identity, ticket));
                            bp.queued.push(Press::ForceQuitPrompt);
                            bp.device = Device::Pad;
                        }
                    }
                    ForceQuitEvent::Neutral(ticket) => {
                        if let Some(admission) = &mut bp.force_quit { admission.release(ticket); }
                    }
                    ForceQuitEvent::Revoked(ticket) => {
                        if bp.force_quit.as_ref().is_some_and(|a| a.matches(ticket)) {
                            bp.force_quit = None;
                            bp.queued.retain(|p| *p != Press::ForceQuitPrompt && *p != Press::A);
                            if let Some(menu) = &mut bp.menu { menu.revoke_force_quit(); }
                        }
                    }
                }
                ctx.request_repaint();
            }
            PadEvent::GuideChordSheet(shown) => {
                if shown && focused && bp.active && !bp.in_game() && !show_window {
                    bp.device = Device::Pad;
                    bp.guide_chord_sheet = true;
                } else {
                    bp.guide_chord_sheet = false;
                }
            }
            // Guide raised a different input surface. Keep connection changes,
            // but do not deliver the desktop batch to its first tile or modal.
            _ if show_window => continue,
            PadEvent::Touchpads(pads) => {
                let open = if signed_in { bp.osk_open() } else { app.login.bp_osk_open };
                bp.osk.update_touchpads(pads, focused && bp.active && open);
            }
            PadEvent::CancelTouchpads => bp.osk.update_touchpads(Default::default(), false),
            PadEvent::CancelOskXHold => bp.osk.set_launcher_osk_x_down(false),
            PadEvent::ConfirmDown(down, tap, _) => {
                settings::quick_chat_host::observe_confirm_down(ctx,down);
                if settings::quick_chat_host::fenced(ctx) && bp.active && !playing {
                    bp.handoff_tap=None;
                    bp.osk.cancel_confirm();
                    continue;
                }
                if !down && let Some(menu) = &mut bp.menu
                    && menu.release_pad(tap.map(|start| start.elapsed())) && focused && bp.active
                {
                    bp.queued.push(Press::A);
                }
                if !focused || (!down && tap.is_none()) {
                    // A producer cancellation is not a short tap on the OSK.
                    bp.queued.retain(|p| *p != Press::A);
                    bp.handoff_tap = None;
                    bp.osk.cancel_confirm();
                } else {
                    bp.handoff_tap = if down { None } else { tap };
                    bp.osk.set_confirm_down(down);
                }
            }
            PadEvent::Press(Press::Screenshot) if playing => {
                // Preserve both source-edge and private-surface fences. On
                // Odin this unstamped legacy press is intent only, never consent.
                if settings::quick_chat_host::private_surface(bp,ctx)
                    || input::menu_chords::modal_fenced(ctx)
                {
                    crate::overlay::revoke_pending_screenshot();
                    continue;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if replay_cover_edge {
                    crate::overlay::revoke_pending_screenshot();
                    continue;
                }
                app.overlay.request_screenshot();
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            PadEvent::Replay(queued) => {
                if playing && !replay_cover_edge && !settings::quick_chat_host::private_surface(bp,ctx)
                    && !input::menu_chords::modal_fenced(ctx)
                { replay_requests.push(queued); }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            PadEvent::Screenshot(queued) => {
                if playing && !replay_cover_edge && !settings::quick_chat_host::private_surface(bp,ctx)
                    && !input::menu_chords::modal_fenced(ctx)
                { screenshot_requests.push(queued); }
                else { crate::overlay::revoke_pending_screenshot(); }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            PadEvent::Press(Press::SaveClip) => {} // no unscoped native fallback
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            PadEvent::Press(Press::SaveClip) if playing => {
                save_clip_requested = true;
            }
            // SDL is the fallback, not another owner. A mapped in-game UI
            // already owns gamepad input; a simultaneous bridge capture is
            // merged first by odin::logic's existing shared ChordDebouncer.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            PadEvent::Press(press) if signed_in && bp.active && !app.exiting && !app.demo
                && background_drawer_press(playing, focused, bp.focus_arbitrator.overlay_active_for_game().is_some(), press)
                && crate::odin_session::is_drm_session() =>
            {
                if app.overlay.push_odin_press(press) {
                    ctx.request_repaint();
                }
            }
            PadEvent::Press(press) if signed_in || bp.active => {
                if focused && bp.active && !playing && settings::quick_chat_host::fenced(ctx) {
                    // The root's local editor is the only current recipient.
                    // System/native branches above retain their existing gates.
                    bp.queued.push(press);
                    continue;
                }
                if press == Press::B { app.recording_ui.cancel_unconfirmed(); }
                if focused && bp.active && bp.menu.as_mut().is_some_and(|m| m.capture_pad(press)) {
                    continue;
                }
                if physical_osk_x && focused && bp.active && signed_in && bp.is_steam_skin() && bp.osk_open() {
                    bp.osk.set_launcher_osk_x_down(true);
                }
                // A visible saver may consume a normal focused ROOT wake
                // before it queues an old press. Native/background/system
                // branches and pad activity accounting stay exactly as before.
                if focused && bp.active && signed_in && !app.exiting && !playing
                    && screen_saver::consume_pad_wake(ctx,press) { continue; }
                // handle_pad_press queues only focused active ROOT. Native
                // drawer, menu capture and background branches above have
                // already returned and may not certify a ROOT FPS step.
                if focused && bp.active && signed_in && !app.exiting && !app.demo
                    && horizontal(&press)
                {
                    input::receive_qam_fps_pad(ctx, fps_receipt);
                }
                show_window |= bp.handle_pad_press(ctx, press, focused, playing);
            }
            PadEvent::Press(_) | PadEvent::OskHeldXPress | PadEvent::QamFpsMove(..) => {}
        }
    }
    bp.pad = Some(rx);
    if had_pad_activity {
        app.on_user_input_activity();
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    for queued in replay_requests {
        // Native Guard and SDL edges enter one dispatch window. A Guide/QAM
        // opener from either source must win over a same-drain replay.
        app.bigpicture.odin.enqueue_scoped_replay(queued);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    for queued in screenshot_requests {
        app.bigpicture.odin.enqueue_scoped_screenshot(queued);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if save_clip_requested {
        trigger_save_clip(app, ctx.input(|i| i.time));
    }
    show_window
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawerPadRoute { Root, Press(Press), Edge(bool, Option<std::time::Instant>, std::time::Instant), Discard }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn sync_drawer_pad_focus(previous: &mut Option<u64>, owner: Option<u64>, focused: bool,
    mut publish: impl FnMut(bool) -> bool) -> (bool, bool) {
    // Both surfaces may keep SDL active. Rotate its existing focus stamp
    // even then, so a pending Guide+B timer or held A is baselined before
    // the next owner can receive it. A replacement layer is a new owner too.
    let handoff = std::mem::replace(previous, owner) != owner;
    let active = focused || owner.is_some();
    if handoff && active { publish(false); }
    let changed = publish(active);
    (handoff, changed)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn unbridged_pad_route(owns: bool, handoff: bool, event: &PadEvent) -> DrawerPadRoute {
    match event {
        PadEvent::Connected(_) => DrawerPadRoute::Root,
        // Already delivered events have no proof of the new owner's focus.
        _ if handoff => DrawerPadRoute::Discard,
        PadEvent::Press(p) if owns => DrawerPadRoute::Press(*p),
        PadEvent::ConfirmDown(down, start, sampled_at) if owns =>
            DrawerPadRoute::Edge(*down, *start, *sampled_at),
        // Drawer holds, touches and force-quit witnesses cannot arm ROOT.
        _ if owns => DrawerPadRoute::Discard,
        _ => DrawerPadRoute::Root,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn background_drawer_press(playing: bool, focused: bool, drawer_owns_input: bool, press: Press) -> bool {
    playing && !focused && !drawer_owns_input
        && matches!(press, Press::Guide | Press::QuickAccess | Press::ToggleOsk)
}

fn pad_event_counts_as_user_activity(event: &PadEvent) -> bool {
    match event {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        PadEvent::Replay(_) | PadEvent::Screenshot(_) => true,
        PadEvent::Press(_) | PadEvent::QamFpsMove(..) | PadEvent::OskHeldXPress
            | PadEvent::ForceQuitWitness(input::ForceQuitEvent::Prompt(_)) => true,
        PadEvent::ConfirmDown(true, _, _) => true,
        PadEvent::GuideChordSheet(true) => true,
        PadEvent::Touchpads(pads) => pads.iter().any(|t| t.down || t.click),
        PadEvent::ConfirmDown(false, _, _)
        | PadEvent::GuideChordSheet(false)
        | PadEvent::Connected(_)
        | PadEvent::ForceQuitWitness(_)
        | PadEvent::CancelTouchpads
        | PadEvent::CancelOskXHold => false,
    }
}

use crate::app::client_lifecycle::{RecordingIdentity, RecordingSurface, identity as recording_scope_identity};
use system::recording::{RecordingAssetContainer, RecordingManager, RecordingMode, RecordingScope, RecordingState};
#[cfg(target_os = "linux")]
pub(crate) use screens::media::RecordingTrimJobs;

fn signed_recording_owner(app: &SteamApp) -> Option<u64> {
    (!app.demo && !app.exiting && app.state.phase == client::state::Phase::LoggedIn
        && app.state.online() && app.state.launch_epoch != 0 && app.state.steam_id != 0
        && !app.login.cancelling && app.login.signing_in.is_none())
        .then_some(app.state.steam_id)
}

/// All frames, including background/hidden gameplay, use actor truth, not
/// currently painted power rows. The actor increments the consent revision
/// on relevant events, even when pause/resume both arrive between two paints.
fn current_power_review_scope(app: &SteamApp) -> Option<system::power::PowerReviewScope> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if app.resume.as_ref().is_some_and(|m| m.has_pending()) { return None; }
    power_review_scope_from_state(&app.state, signed_recording_owner(app))
}

fn power_review_scope_from_state(state: &client::State, owner: Option<u64>)
    -> Option<system::power::PowerReviewScope> {
    let account = owner.filter(|&owner| owner != 0 && state.steam_id == owner)?;
    if state.phase != client::state::Phase::LoggedIn || !state.online()
        || state.launch_epoch == 0 || state.launching.is_some() { return None; }
    let playing_instance = match state.playing {
        Some(id) if id != 0 && state.playing_revision != 0 => Some((id, state.playing_revision)),
        Some(_) => return None,
        None => None,
    };
    Some(system::power::PowerReviewScope {
        account,
        login_generation: state.launch_epoch,
        playing_revision: state.playing_revision,
        playing_instance,
        download_consent_version: state.download_consent_revision(),
        download_consent: system::power::DownloadConsent::capture(state),
    })
}

/// Per-account, per-title preference only. It carries no capture, source,
/// media, microphone or transport permission; global Off remains a hard stop.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum GameRecordingPolicy {
    #[default]
    Inherit,
    Disabled,
    RequestBackground,
    // Appended to preserve the existing serialized preference spellings.
    RequestManual,
}

impl GameRecordingPolicy {
    pub(crate) const OPTIONS: [Self; 4] = [Self::Inherit, Self::Disabled, Self::RequestManual, Self::RequestBackground];

    fn resolve(self, global: RecordingMode) -> RecordingMode {
        match (self, global) {
            (_, RecordingMode::Off) | (Self::Disabled, _) => RecordingMode::Off,
            (Self::Inherit, mode) => mode,
            (Self::RequestBackground, _) => RecordingMode::Background,
            (Self::RequestManual, _) => RecordingMode::Manual,
        }
    }
}

type GameRecordingPolicies = std::collections::BTreeMap<u32, GameRecordingPolicy>;
const GAME_RECORDING_POLICY_LIMIT: usize = 4096;
type RecordingPolicyCache = std::sync::Mutex<std::collections::BTreeMap<u64, Result<GameRecordingPolicies, &'static str>>>;
static GAME_RECORDING_POLICIES: std::sync::OnceLock<RecordingPolicyCache> = std::sync::OnceLock::new();

fn game_recording_policy_cache() -> &'static RecordingPolicyCache {
    GAME_RECORDING_POLICIES.get_or_init(Default::default)
}

fn try_effective_recording_mode(launch: Option<RecordingIdentity>, global: RecordingMode) -> Option<RecordingMode> {
    let Some((owner, app_id, _)) = launch else { return Some(global); };
    let cache = GAME_RECORDING_POLICIES.get()?.try_lock().ok()?;
    let policies = cache.get(&owner)?.as_ref().ok()?;
    Some(policies.get(&app_id).copied().unwrap_or_default().resolve(global))
}

fn game_recording_policy_path(owner: u64) -> Result<std::path::PathBuf, &'static str> {
    if owner == 0 { return Err("Recording account unavailable"); }
    let config = system::recording::default_config_path().ok_or("Capture settings unavailable")?;
    let parent = config.parent().ok_or("Capture settings unavailable")?;
    // This is Aurora-owned local config, never Steam or Workshop storage.
    // Refuse existing non-directory or symlink parents along the path.
    for dir in parent.ancestors() {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => (),
            Ok(_) => return Err("Capture settings unavailable"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err("Capture settings unavailable"),
        }
    }
    Ok(parent.join(format!("recording-game-policy-{owner}.json")))
}

fn read_game_recording_policy(owner: u64) -> Result<GameRecordingPolicies, &'static str> {
    let path = game_recording_policy_path(owner)?;
    match std::fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 256 * 1024 => (),
        _ => return Err("Capture settings unavailable"),
    }
    let text = std::fs::read_to_string(path).map_err(|_| "Capture settings unavailable")?;
    let rows: GameRecordingPolicies = serde_json::from_str(&text).map_err(|_| "Capture settings unavailable")?;
    if rows.len() > GAME_RECORDING_POLICY_LIMIT || rows.contains_key(&0) {
        return Err("Capture settings unavailable");
    }
    Ok(rows)
}

fn policy_for(owner: u64, app_id: u32) -> Result<GameRecordingPolicy, &'static str> {
    if owner == 0 || app_id == 0 { return Err("Recording account unavailable"); }
    let mut cache = game_recording_policy_cache().lock().unwrap_or_else(|e| e.into_inner());
    match cache.entry(owner).or_insert_with(|| read_game_recording_policy(owner)) {
        Ok(policies) => Ok(policies.get(&app_id).copied().unwrap_or_default()),
        Err(reason) => Err(*reason),
    }
}

pub(crate) fn game_recording_policy(app: &SteamApp, app_id: u32) -> Result<GameRecordingPolicy, &'static str> {
    policy_for(signed_recording_owner(app).ok_or("Recording account unavailable")?, app_id)
}

fn recording_mode_for_policy(
    global: RecordingMode,
    policy: Result<GameRecordingPolicy, &'static str>,
) -> RecordingMode {
    policy.map_or(RecordingMode::Off, |policy| policy.resolve(global))
}

fn effective_recording_mode(launch: Option<RecordingIdentity>, global: RecordingMode) -> RecordingMode {
    launch.map_or(global, |(owner, app_id, _)| {
        recording_mode_for_policy(global, policy_for(owner, app_id))
    })
}

pub(crate) fn game_recording_mode(app: &SteamApp, app_id: u32, global: RecordingMode) -> RecordingMode {
    game_recording_policy(app, app_id).map_or(RecordingMode::Off, |policy| policy.resolve(global))
}

pub(crate) fn set_game_recording_policy(app: &mut SteamApp, expected_owner: u64, app_id: u32,
    expected: GameRecordingPolicy, next: GameRecordingPolicy) -> Result<(), &'static str> {
    if signed_recording_owner(app) != Some(expected_owner) || app_id == 0 {
        return Err("Recording account unavailable");
    }
    // Policy writes occur only after a deliberate dropdown choice, never on
    // render, focus, startup, or observation.
    let path = game_recording_policy_path(expected_owner)?;
    if next != expected && app.state.playing == Some(app_id) {
        // Stop first even if the preference subsequently fails to persist.
        // A changed preference never continues/starts the old permission.
        revoke_capture_for_mode_change(app);
    }
    {
        let mut cache = game_recording_policy_cache().lock().unwrap_or_else(|e| e.into_inner());
        let policies = match cache.entry(expected_owner).or_insert_with(|| read_game_recording_policy(expected_owner)) {
            Ok(policies) => policies,
            Err(reason) => return Err(*reason),
        };
        if policies.get(&app_id).copied().unwrap_or_default() != expected {
            return Err("Recording state changed");
        }
        if expected == next { return Ok(()); }
        let mut updated = policies.clone();
        if next == GameRecordingPolicy::Inherit { updated.remove(&app_id); }
        else { updated.insert(app_id, next); }
        if updated.len() > GAME_RECORDING_POLICY_LIMIT { return Err("Capture settings unavailable"); }
        let json = serde_json::to_string(&updated).map_err(|_| "Capture settings unavailable")?;
        system::display_ergonomics::save_json_atomic_private(&path, &json).map_err(|_| "Capture settings unavailable")?;
        *policies = updated;
    }
    Ok(())
}

/// This process-wide UI token belongs only to the active owner/app/view.
/// A separate drawer uses its own BigPicture; no state is lost when it is
/// temporarily moved out of SteamApp for rendering.
#[derive(Clone, Copy)]
pub(crate) struct RecordingPolicyDropdown {
    pub owner: u64,
    pub app_id: u32,
    pub visit: u64,
    pub initial: GameRecordingPolicy,
    pub frame: u64,
}
pub(crate) fn recording_policy_dropdown_key() -> Id { Id::unique("recording-policy-dropdown-visit") }

fn dismiss_recording_policy_on_back(bp: &mut BigPicture, ctx: &egui::Context, owner: Option<u64>) -> bool {
    let key = recording_policy_dropdown_key();
    let previous = ctx.data(|d| d.get_temp::<RecordingPolicyDropdown>(key));
    let Some(sheet) = previous else { return false; };
    let valid = owner == Some(sheet.owner) && bp.page() == Page::GameManage(sheet.app_id)
        && bp.page_since.to_bits() == sheet.visit && ctx.cumulative_frame_nr() <= sheet.frame.saturating_add(1);
    ctx.data_mut(|d| d.remove::<RecordingPolicyDropdown>(key));
    if !valid { return false; }
    bp.focus.take_press();
    bp.focus.set_first_page_entry(false);
    bp.focus.current = Some(Id::unique(("bp-game-recording-policy", sheet.app_id)));
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    ctx.request_repaint();
    true
}

#[derive(Clone)]
struct PropertyRecordingReview {
    scope: RecordingScope,
    mode: RecordingMode,
    visit: u64,
    frame: u64,
    audio: bool,
    action_frame: u64,
    confirmed: bool,
}
fn property_recording_review() -> &'static std::sync::Mutex<Option<PropertyRecordingReview>> {
    static REVIEW: std::sync::OnceLock<std::sync::Mutex<Option<PropertyRecordingReview>>> = std::sync::OnceLock::new();
    REVIEW.get_or_init(Default::default)
}
fn clear_property_recording_review() {
    *property_recording_review().lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PropertyRecordingAction { Review, Audio, Confirm, Cancel }

pub(crate) fn property_recording_audio_available() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
}

/// The properties review never inherits audio permission from a preference,
/// another surface, another game, or a preceding recording.
pub(crate) fn property_recording_review_state(app: &mut SteamApp, app_id: u32, visit: u64,
    frame: u64, visible: bool) -> Option<bool> {
    let launch = recording_identity(app);
    let mut pending = property_recording_review().lock().unwrap_or_else(|e| e.into_inner());
    let Some(review) = pending.as_mut() else { return None; };
    if review.confirmed { return None; } // one-shot return belongs to root
    let valid = visible && review.scope.app_id == app_id && review.visit == visit
        && frame >= review.frame && frame <= review.frame.saturating_add(1)
        && Some(recording_scope_identity(&review.scope)) == launch
        && app.recording_ui.is_reviewing(RecordingSurface::Settings);
    if !valid {
        app.recording_ui.cancel_unconfirmed();
        *pending = None;
        return None;
    }
    review.frame = frame;
    Some(review.audio)
}

/// Legacy drawing paths have no proof of the actual painted bounds or
/// input edge. Preserve harmless cancellation; never turn a mere policy-ready
/// boolean, off-screen hit or stale confirmation into capture permission.
pub(crate) fn property_recording_action(app: &mut SteamApp, app_id: u32, visit: u64,
    frame: u64, action: PropertyRecordingAction) -> Result<(), &'static str> {
    if action != PropertyRecordingAction::Cancel {
        return Err("Reveal the recording action and confirm again");
    }
    property_recording_action_inner(app, app_id, visit, frame, action)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RecordingContact {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}
#[derive(Clone, Copy)]
struct RecordingContactDown {
    contact: RecordingContact,
    at: egui::Pos2,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct RecordingRevealKey {
    identity: RecordingIdentity,
    login_epoch: u64,
    visit: u64,
    action: PropertyRecordingAction,
    id: Id,
    rect: Rect,
    clip: Rect,
}
#[derive(Clone, Copy)]
struct RecordingRevealHistory {
    key: RecordingRevealKey,
    frame: u64,
    down: Option<RecordingContactDown>,
}
impl RecordingRevealHistory {
    fn continues(self, key: RecordingRevealKey, frame: u64) -> bool {
        self.key == key && self.frame.checked_add(1) == Some(frame)
    }
}

/// Opaque same-pass evidence. Only the production pre-draw observer can
/// construct it; the corresponding post-draw consumer also checks the actual
/// response. None means the original action is not completely revealed.
pub(crate) struct PropertyRecordingReveal {
    key: Option<RecordingRevealKey>,
    cache: Id,
    frame: u64,
    pass: u64,
    down: Option<RecordingContactDown>,
    controller: bool,
    contact_release: bool,
}

fn recording_full_rect(rect: Rect, clip: Rect) -> bool {
    [rect.min.x, rect.min.y, rect.max.x, rect.max.y, clip.min.x, clip.min.y,
        clip.max.x, clip.max.y].iter().all(|x| x.is_finite())
        && rect.is_positive() && clip.is_positive() && clip.contains_rect(rect)
}

fn recording_contact_edges(events: &[egui::Event], rect: Rect, prior: Option<RecordingContactDown>,
    visible_before: bool) -> (Option<RecordingContactDown>, bool) {
    use egui::{Event, PointerButton, TouchPhase};
    if !visible_before { return (None, false); }
    let has_touch = events.iter().any(|e| matches!(e, Event::Touch { .. }))
        || prior.is_some_and(|p| matches!(p.contact, RecordingContact::Touch(..)));
    let mut down = prior;
    let mut released = false;
    let mut bad = false;
    let begin = |contact, at| RecordingContactDown { contact, at };
    for e in events {
        match *e {
            Event::WindowFocused(false) => bad = true,
            Event::Touch { device_id, id, phase, pos, .. } => {
                let contact = RecordingContact::Touch(device_id, id);
                match phase {
                    TouchPhase::Start if down.is_none() && rect.contains(pos) && !released => down = Some(begin(contact, pos)),
                    TouchPhase::Move if down.is_some_and(|p| p.contact == contact && rect.contains(pos)
                        && p.at.distance(pos) <= 12.0) => (),
                    TouchPhase::End if down.is_some_and(|p| p.contact == contact && rect.contains(pos)
                        && p.at.distance(pos) <= 12.0) && !released => { released = true; down = None; },
                    _ => bad = true,
                }
            }
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } if !has_touch => {
                if pressed && down.is_none() && rect.contains(pos) && !released {
                    down = Some(begin(RecordingContact::Mouse, pos));
                } else if !pressed && down.is_some_and(|p| p.contact == RecordingContact::Mouse
                    && rect.contains(pos) && p.at.distance(pos) <= 12.0) && !released {
                    released = true; down = None;
                } else { bad = true; }
            }
            Event::PointerMoved(pos) if !has_touch && down.is_some_and(|p|
                !rect.contains(pos) || p.at.distance(pos) > 12.0) => bad = true,
            Event::PointerGone if !has_touch && down.is_some() => bad = true,
            _ => (),
        }
    }
    if bad { (None, false) } else { (down, released) }
}

/// Painter contract: call immediately BEFORE the actual Focus::item/row
/// rendering, with the actual row rect and scroll/body clip. It captures the
/// pending one-shot controller edge while the painter has not consumed it.
pub(crate) fn begin_property_recording_reveal(bp: &BigPicture, app: &SteamApp, ui: &Ui,
    app_id: u32, visit: u64, action: PropertyRecordingAction, id: Id, rect: Rect, clip: Rect)
    -> PropertyRecordingReveal
{
    let frame = ui.ctx().cumulative_frame_nr();
    let cache = Id::unique(("property-recording-reveal", id));
    let clip = clip.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let identity = recording_identity(app).filter(|(_, current, _)| *current == app_id);
    let clear = bp.active && bp.page() == Page::GameManage(app_id) && bp.page_since.to_bits() == visit
        && bp.manage.property_tab == steam_ui::game_menus::GamePropertiesTab::GameRecording
        && ui.is_enabled() && handoff::focused(ui.ctx())
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.osk_open() && !bp.pin_modal_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.launch_dialog && !bp.is_lock_screen_active() && bp.manage.launch.is_none();
    let key = identity.filter(|_| clear && !ui.ctx().will_discard() && app.state.launch_epoch != 0 && recording_full_rect(rect, clip))
        .map(|identity| RecordingRevealKey { identity, login_epoch: app.state.launch_epoch, visit, action, id, rect, clip });
    let previous = ui.ctx().data(|d| d.get_temp::<RecordingRevealHistory>(cache));
    let continuous = key.zip(previous).is_some_and(|(key, last)| last.continues(key, frame));
    let (controller, down, contact_release) = ui.input(|input| {
        let repeated_enter = input.events.iter().any(|e| matches!(e,
            egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat: true, .. }));
        let pointer_edge = input.pointer.primary_down() || input.pointer.primary_released()
            || input.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
        let controller = continuous && bp.recording_fresh_a && !pointer_edge && !repeated_enter
            && bp.focus.controller_press_on(id) && bp.focus.last_dir.is_none() && !bp.focus.moved;
        let (down, release) = recording_contact_edges(&input.events, rect,
            previous.filter(|_| continuous).and_then(|p| p.down), continuous);
        (controller, down, release)
    });
    PropertyRecordingReveal { key, cache, frame, pass: ui.ctx().cumulative_pass_nr(), down, controller, contact_release }
}

/// Painter contract: call immediately AFTER that same row renderer on every
/// frame, even when not activated. No actual response means no reveal credit.
/// Consumes evidence at most once and authorizes against the original scope.
pub(crate) fn finish_property_recording_reveal(app: &mut SteamApp, ui: &Ui,
    witness: PropertyRecordingReveal, activated: bool) -> Result<bool, &'static str>
{
    let visible = witness.key.filter(|key| {
        witness.frame == ui.ctx().cumulative_frame_nr() && witness.pass == ui.ctx().cumulative_pass_nr()
            && !ui.ctx().will_discard() && app.state.launch_epoch == key.login_epoch
            && recording_identity(app) == Some(key.identity)
            && ui.is_enabled() && handoff::focused(ui.ctx())
            && recording_full_rect(key.rect, key.clip.intersect(ui.clip_rect()))
            && ui.ctx().read_response(key.id).is_some_and(|r| r.enabled()
                && r.rect == key.rect && r.interact_rect == key.rect)
    });
    // Do not allow two row activations (or a duplicated render) to consume
    // the same event in one frame.
    let duplicate = ui.ctx().data(|d| d.get_temp::<RecordingRevealHistory>(witness.cache))
        .is_some_and(|h| h.frame >= witness.frame);
    ui.ctx().data_mut(|d| {
        if let Some(key) = visible {
            d.insert_temp(witness.cache, RecordingRevealHistory { key, frame: witness.frame, down: witness.down });
        } else { d.remove::<RecordingRevealHistory>(witness.cache); }
    });
    if !activated { return Ok(false); }
    let Some(key) = visible.filter(|_| !duplicate) else {
        return Err("Reveal the recording action and confirm again");
    };
    let pointer = witness.contact_release && ui.ctx().read_response(key.id)
        .is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    if !witness.controller && !pointer { return Err("Reveal the recording action and confirm again"); }
    property_recording_action_inner(app, key.identity.1, key.visit, witness.frame, key.action)?;
    Ok(true)
}

fn property_recording_action_inner(app: &mut SteamApp, app_id: u32, visit: u64,
    frame: u64, action: PropertyRecordingAction) -> Result<(), &'static str> {
    if action == PropertyRecordingAction::Cancel {
        clear_property_recording_review();
        app.recording_ui.cancel();
        return Ok(());
    }
    let launch = recording_identity(app).filter(|(_, id, _)| *id == app_id)
        .ok_or("No authorized game recording session")?;
    let scope = app.recording_ui.target(Some(launch)).cloned().ok_or("Recording scope changed or expired")?;
    let mode = {
        let manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
        effective_recording_mode(Some(launch), manager.config().mode)
    };
    if mode == RecordingMode::Off { return Err("Recording is turned off"); }
    let now = Instant::now();
    let mut pending = property_recording_review().lock().unwrap_or_else(|e| e.into_inner());
    match action {
        PropertyRecordingAction::Review => {
            if pending.is_some() || !app.recording_ui.review(Some(launch), mode, RecordingSurface::Settings, now) {
                return Err("Recording state changed");
            }
            *pending = Some(PropertyRecordingReview { scope, mode, visit, frame, audio: false, action_frame: frame, confirmed: false });
            Ok(())
        }
        PropertyRecordingAction::Audio | PropertyRecordingAction::Confirm => {
            let Some(review) = pending.as_mut().filter(|r| !r.confirmed && r.scope == scope
                && r.mode == mode && r.visit == visit && frame >= r.frame && frame > r.action_frame
                && frame <= r.frame.saturating_add(1)
                && app.recording_ui.is_reviewing(RecordingSurface::Settings))
            else { return Err("Recording scope changed or expired"); };
            if action == PropertyRecordingAction::Audio {
                // This is a distinct deliberate activation, never a stored
                // toggle or a side effect of selecting Background.
                if !property_recording_audio_available() { return Err("Game audio authorization unavailable"); }
                review.audio = !review.audio;
                review.action_frame = frame;
                review.frame = frame;
                Ok(())
            } else if app.recording_ui.confirm(Some(launch), mode, RecordingSurface::Settings, now) {
                review.confirmed = true;
                review.action_frame = frame;
                Ok(())
            } else { Err("Recording state changed") }
        }
        PropertyRecordingAction::Cancel => unreachable!(),
    }
}

fn take_property_recording_audio(scope: &RecordingScope, mode: RecordingMode) -> Result<bool, &'static str> {
    let pending = property_recording_review().lock().unwrap_or_else(|e| e.into_inner()).take();
    match pending {
        None => Ok(false), // ordinary existing Settings/QAM review is video-only
        Some(p) if p.confirmed && &p.scope == scope && p.mode == mode => Ok(p.audio),
        Some(_) => Err("Recording scope changed or expired"),
    }
}

fn recording_identity(app: &SteamApp) -> Option<RecordingIdentity> {
    let account = signed_recording_owner(app)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if app.resume.as_ref().is_some_and(|m| m.has_pending()) {
        return None;
    }
    let app_id = app.state.playing.filter(|id| *id != 0)?;
    if !cfg!(all(target_os = "linux", target_arch = "aarch64"))
        || app.state.playing_revision == 0
        || app.state.launching.is_some()
        || client::store::qa_transfers_active()
    {
        return None;
    }
    Some((account, app_id, app.state.playing_revision))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplayQueueTarget {
    scope: RecordingScope,
    launch_epoch: u64,
    login_generation: u64,
    game_instance: u64,
}

// This proof is copied at the actual native queue producer, never synthesized
// from the game that happens to be running when the receiver drains.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplayQueueStamp {
    target: ReplayQueueTarget,
    generation: u64,
    queued_at: Instant,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct ReplayQueueOwner {
    target: Option<ReplayQueueTarget>,
    generation: u64,
    debounce: quick_access::chord_bridge::ChordDebouncer,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ReplayQueueOwner {
    fn publish(&mut self, target: Option<ReplayQueueTarget>) {
        if self.target != target {
            self.generation = self.generation.saturating_add(1);
            self.target = if self.generation != u64::MAX { target } else { None };
            self.debounce = Default::default();
        }
    }

    fn stamp(&self, queued_at: Instant) -> Option<ReplayQueueStamp> {
        let target = self.target.clone()?;
        (self.generation != 0).then_some(ReplayQueueStamp { target, generation: self.generation, queued_at })
    }

    fn admit(&mut self, queued: &ReplayQueueStamp, live: Option<&ReplayQueueTarget>, now: Instant) -> bool {
        use quick_access::chord_bridge::{CAPTURE_ACK_LIMIT, ChordTrigger};
        self.generation != 0 && queued.generation == self.generation
            && self.target.as_ref() == Some(&queued.target) && live == Some(&queued.target)
            && now.checked_duration_since(queued.queued_at).is_some_and(|age| age <= CAPTURE_ACK_LIMIT)
            && self.debounce.try_accept(ChordTrigger::SaveClip, queued.queued_at)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn replay_queue_owner() -> &'static std::sync::Mutex<ReplayQueueOwner> {
    static OWNER: std::sync::OnceLock<std::sync::Mutex<ReplayQueueOwner>> = std::sync::OnceLock::new();
    OWNER.get_or_init(Default::default)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn replay_queue_target(app: &SteamApp) -> Option<ReplayQueueTarget> {
    if !crate::odin_session::is_drm_session() { return None; }
    let launch = recording_identity(app)?;
    let launch_epoch = app.state.launch_epoch;
    if !app.recording_ui.matches_session(launch.0, launch_epoch, Some(launch)) {
        return None;
    }
    let (login_generation, game_instance) = app.qam_identity_epochs();
    let scope = app.recording_ui.target(Some(launch))?.clone();
    Some(ReplayQueueTarget { scope, launch_epoch, login_generation, game_instance })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn publish_replay_queue_target(target: Option<ReplayQueueTarget>) {
    replay_queue_owner().lock().unwrap_or_else(|e| e.into_inner()).publish(target);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn capture_replay_queue_stamp() -> Option<ReplayQueueStamp> {
    replay_queue_owner().lock().unwrap_or_else(|e| e.into_inner()).stamp(Instant::now())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn trigger_scoped_replay(app: &mut SteamApp, now: f64, uncovered: bool, queued: ReplayQueueStamp) {
    if !uncovered { return; }
    let live = replay_queue_target(app);
    let admitted = replay_queue_owner().lock().unwrap_or_else(|e| e.into_inner())
        .admit(&queued, live.as_ref(), Instant::now());
    if admitted {
        // Existing real authorization, active manager scope and 30s save
        // admission are still the sole authority. A stamp is not a grant.
        if let Err(reason) = request_recording_control_inner(app, RecordingSurface::Hotkey,
            RecordingUiAction::SaveRecent, Some(&queued.target.scope), false) {
            app.toast(now, t!("Recording"), i18n::tr(reason));
        }
    }
}

#[test]
fn w37_replay_queue_rejects_owner_cover_output_and_repeated_edge() {
    use std::time::Duration;
    let t0 = Instant::now();
    let a = ReplayQueueTarget {
        scope: RecordingScope { account: 1, app_id: 2, session: 3, output: "synthetic".into() },
        launch_epoch: 4, login_generation: 5, game_instance: 6,
    };
    let mut q = ReplayQueueOwner::default();
    assert!(q.stamp(t0).is_none());
    q.publish(Some(a.clone()));
    let old = q.stamp(t0).unwrap();
    assert!(q.admit(&old, Some(&a), t0));
    assert!(!q.admit(&old, Some(&a), t0 + Duration::from_millis(200)));
    let other_source = q.stamp(t0 + Duration::from_millis(20)).unwrap();
    assert!(!q.admit(&other_source, Some(&a), t0 + Duration::from_millis(250)));
    q.publish(None); // cover, exit or unavailable observation
    assert!(q.stamp(t0).is_none());
    q.publish(Some(a.clone())); // reopening the same game is a new generation
    assert!(!q.admit(&old, Some(&a), t0 + Duration::from_millis(300)));
    let fresh = q.stamp(t0 + Duration::from_millis(300)).unwrap();
    let mut b = a.clone();
    b.scope.app_id = 9;
    assert!(!q.admit(&fresh, Some(&b), t0 + Duration::from_millis(301)));
    b = a.clone(); b.login_generation += 1;
    assert!(!q.admit(&fresh, Some(&b), t0 + Duration::from_millis(301)));
    b = a.clone(); b.game_instance += 1;
    assert!(!q.admit(&fresh, Some(&b), t0 + Duration::from_millis(301)));
    b = a.clone(); b.scope.output = "other".into();
    assert!(!q.admit(&fresh, Some(&b), t0 + Duration::from_millis(301)));
    assert!(q.admit(&fresh, Some(&a), t0 + Duration::from_millis(301)));
    let stale = q.stamp(t0 + Duration::from_millis(500)).unwrap();
    assert!(!q.admit(&stale, Some(&a), t0 + Duration::from_secs(2)));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn recording_private_cover(app: &SteamApp, bp: &BigPicture) -> bool {
    app.recording_private_surface() || bp.odin.recording_private_cover() || bp.pin_modal_open()
        || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.is_lock_screen_active()
        || bp.launch_dialog
        || bp.osk_open()
        || bp.shortcut_picker.is_some()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn recording_ordinary_menu(bp: &BigPicture) -> bool {
    bp.menu.is_some() || bp.quick_access.is_some() || bp.odin.recording_cover_is_menu()
        || bp.queued.iter().any(|p| matches!(p, Press::Guide | Press::QuickAccess))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn recording_game_cover(app: &SteamApp, bp: &BigPicture, app_id: u32) -> bool {
    bp.active && bp.playback == Playback::Steam(app_id)
        && !recording_private_cover(app, bp)
        && (bp.in_game() || recording_ordinary_menu(bp) || app.overlay.recording_covers_game())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn recording_uncovered(app: &SteamApp, bp: &BigPicture, app_id: u32, now: f64) -> bool {
    !bp.guide_chord_sheet && game_scene_clear_except_guide_sheet(app, bp, app_id, now)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn game_scene_clear_except_guide_sheet(app: &SteamApp, bp: &BigPicture, app_id: u32, now: f64) -> bool {
    bp.active && bp.playback == Playback::Steam(app_id)
        && bp.focus_arbitrator.active_game_for_focus_restore() == Some(app_id)
        && !recording_game_cover(app, bp, app_id)
        && !recording_private_cover(app, bp)
        && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none()
        && !bp.level_hud.alive(bp.level_hud.presentation_time(now))
        && bp.odin.recording_uncovered()
        && !bp.queued.iter().any(|p| matches!(p, Press::ToggleOsk))
}

/// Common read-only conditions. A candidate here is not admission: the real
/// route also rejects an open Guide sheet and independently verifies its source.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn screenshot_route_precheck(
    app: &SteamApp,
    bp: &BigPicture,
    ctx: &egui::Context,
) -> Option<RecordingIdentity> {
    let launch @ (_, app_id, _) = recording_identity(app)?;
    let now = ctx.input(|i| i.time);
    (client::ingame::parent_screenshot_allowed()
        && ctx.viewport_id() == egui::ViewportId::ROOT
        && !settings::quick_chat_host::private_surface(bp, ctx)
        && !input::menu_chords::modal_fenced(ctx)
        && game_scene_clear_except_guide_sheet(app, bp, app_id, now)
        && !app.recording_ui.has_review()
        && !app.recording_ui.awaiting_return())
        .then_some(launch)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn screenshot_recording_idle(manager: &RecordingManager, launch: RecordingIdentity) -> bool {
    // Never compete with a capture intention, pending recording startup or
    // save. Unknown policy/cache is not authorization.
    matches!(manager.state(), RecordingState::Idle)
        && !manager.is_saving()
        && manager.active_scope().is_none()
        && matches!(
            try_effective_recording_mode(Some(launch), manager.config().mode),
            Some(RecordingMode::Off | RecordingMode::Manual)
        )
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn screenshot_includes_ui(app: &SteamApp, owner: u64) -> bool {
    app.prefs.bp_screenshot_include_ui && app.prefs.bp_screenshot_include_ui_owner == owner
}

/// Screenshot authorization is the actual current public game scene, never
/// just an AppID or cached recording metadata. No desktop or guest fallback.
pub(crate) fn screenshot_route_identity(app: &SteamApp, ctx: &egui::Context) -> Option<crate::overlay::shot_route::Identity> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let bp = &app.bigpicture;
        if bp.guide_chord_sheet { return None; }
        let launch @ (owner, app_id, revision) = screenshot_route_precheck(app, bp, ctx)?;
        let manager = RecordingManager::global().try_lock().ok()?;
        if !screenshot_recording_idle(&manager, launch) { return None; }
        drop(manager);
        let (login_generation, game_instance) = app.qam_identity_epochs();
        Some(crate::overlay::shot_route::Identity {
            owner, app: app_id, revision, login: app.state.launch_epoch,
            login_generation, game_instance,
            include_ui: screenshot_includes_ui(app, owner),
        })
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (app, ctx); None }
}

/// Guide paint cannot acquire or refresh capture proof. At most explain that
/// the game-only chord belongs in uncovered play, with a fresh press there.
/// In particular, the UI-inclusive path has a separate public Hook witness.
fn guide_screenshot_hint(
    app: &SteamApp,
    bp: &BigPicture,
    ctx: &egui::Context,
) -> steam_skin_overlay::GuideScreenshotHint {
    use steam_skin_overlay::GuideScreenshotHint;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if bp.guide_chord_sheet
            && let Some(launch @ (owner, _, _)) = screenshot_route_precheck(app, bp, ctx)
            && !screenshot_includes_ui(app, owner)
            && let Some(manager) = RecordingManager::try_global().and_then(|manager| manager.try_lock().ok())
            && screenshot_recording_idle(&manager, launch)
        {
            return GuideScreenshotHint::ReturnToGame;
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = (app, bp, ctx);
    GuideScreenshotHint::Unavailable
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn screenshot_route_scope(app: &SteamApp, ctx: &egui::Context,
    expected: crate::overlay::shot_route::Identity) -> Option<RecordingScope> {
    // Recheck actual ROOT authority (including current focus/private cover),
    // and pass its uncovered predicate; never turn metadata into consent.
    let now = ctx.input(|i|i.time);
    let uncovered = screenshot_route_identity(app, ctx) == Some(expected)
        && recording_uncovered(app, &app.bigpicture, expected.app, now);
    if !uncovered { return None; }
    crate::odin_sway::recording_scope::poll(expected.owner, expected.app,
        expected.revision, uncovered, &app._rt)
}

#[derive(Default)]
struct RecordingBoundaryLatch {
    seen: Option<(Option<u64>, Option<RecordingIdentity>, bool)>,
}
impl RecordingBoundaryLatch {
    fn enter(&mut self, owner: Option<u64>, launch: Option<RecordingIdentity>, hard: bool) -> bool {
        let key = (owner, launch, hard);
        let edge = hard && self.seen != Some(key);
        self.seen = Some(key);
        edge
    }
}
fn hard_recording_boundary(owner: Option<u64>, launch: Option<RecordingIdentity>, hard: bool) -> bool {
    static LATCH: std::sync::OnceLock<std::sync::Mutex<RecordingBoundaryLatch>> = std::sync::OnceLock::new();
    LATCH.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).enter(owner, launch, hard)
}

/// Odin can encounter a hard lifecycle boundary before the next root poll.
/// The signed 13 clear operation ALSO revokes pending publication permits;
/// only do that once per actual transition, not on normal repeated frames.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn fence_recording_inactive(app: &mut SteamApp) {
    retire_manual_transition_toast(app);
    app.replay_exit_notice = None;
    crate::overlay::revoke_pending_screenshot();
    publish_replay_queue_target(None);
    let edge = hard_recording_boundary(signed_recording_owner(app), recording_identity(app), true);
    clear_property_recording_review();
    app.recording_ui.revoke();
    let mut manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
    manager.observe_running_scope(None);
    if edge { manager.clear_sealed_replay(); }
}

/// Process boundary: immediately revoke grants, not just presentation state.
/// Called for suspend, logout/game changes and exit, including no-draw paths.
pub(crate) fn revoke_recording_ui(app: &mut SteamApp) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    retire_manual_transition_toast(app);
    app.replay_exit_notice = None;
    crate::overlay::revoke_pending_screenshot();
    soundtrack::revoke();
    app.bigpicture.power.publish_review_scope(None);
    clear_property_recording_review();
    app.recording_ui.revoke();
    let mut manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
    manager.observe_running_scope(None);
    manager.clear_sealed_replay();
}

pub(crate) fn revoke_capture_for_mode_change(app: &mut SteamApp) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    retire_manual_transition_toast(app);
    app.replay_exit_notice = None;
    clear_property_recording_review();
    app.recording_ui.retire_pending_notice();
    // A remembered output is only a review candidate. Preserve it when the
    // user changes the capture mode while the game is already covered.
    app.recording_ui.cancel();
    app.recording_ui.clear_seal();
    let mut manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
    manager.observe_running_scope(None);
    manager.clear_sealed_replay();
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn fence_recording_cover(app: &mut SteamApp, ordinary_menu: bool) {
    retire_manual_transition_toast(app);
    crate::overlay::revoke_pending_screenshot();
    publish_replay_queue_target(None);
    if app.demo || client::store::qa_transfers_active() { return; }
    let launch = recording_identity(app);
    let mut manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
    if ordinary_menu && !recording_private_cover(app, &app.bigpicture)
        && launch.is_some_and(|(owner, _, _)| app.recording_ui.matches_session(
            owner, app.state.launch_epoch, launch))
    {
        let now = Instant::now();
        // Only the synchronous new cover can mint an offer. ROOT's last
        // actual uncovered observation must still be fresh and agree with
        // the current capture lease and exact output -- no late poll proof.
        let witness = app.bigpicture.save30_witness.take();
        let offer = witness.as_ref().is_some_and(|proof| {
            proof.matches_cover(launch, app.state.launch_epoch, now,
                app.recording_ui.target(launch), manager.active_scope().as_ref())
                && recording_uncovered(app, &app.bigpicture, proof.scope.app_id, proof.frame_time)
        });
        seal_recording_tail(&mut manager, &mut app.recording_ui, launch, now, true, offer);
        observe_recording_cover(&mut manager, &app.recording_ui, launch, now, true);
    } else {
        clear_property_recording_review();
        app.replay_exit_notice = None;
        app.recording_ui.revoke();
        manager.clear_sealed_replay();
        manager.observe_running_scope(None);
    }
}

fn seal_recording_tail(
    manager: &mut RecordingManager,
    ui: &mut crate::app::client_lifecycle::RecordingUiLifecycle,
    launch: Option<RecordingIdentity>,
    now: Instant,
    precover: bool,
    offer: bool,
) {
    let Some(scope) = manager.active_scope().filter(|s| Some(recording_scope_identity(s)) == launch) else {
        return;
    };
    match effective_recording_mode(launch, manager.config().mode) {
        RecordingMode::Background if precover && offer && ui.target(launch) == Some(&scope)
            && !ui.has_review() && !ui.recent_busy(launch) =>
        {
            manager.fence_replay_offer_for_cover(&scope);
            if manager.covered_replay_offer_ms(&scope).is_some_and(|ms| ms > 0) {
                ui.remember_seal(scope, now);
            }
        }
        RecordingMode::Background if precover => manager.fence_replay_for_cover(&scope),
        // A poll can observe an already-visible cover but cannot prove that
        // it arrived before the overlay. Never preserve a new job in that path.
        RecordingMode::Background => manager.observe_running_scope(None),
        RecordingMode::Manual => {
            if let Ok(ticket) = manager.seal_manual_for_cover(&scope) {
                ui.remember_manual_seal(scope, ticket, now);
            }
        }
        RecordingMode::Off => {}
    }
}

/// An old replay job may survive only for its original running instance.
fn covered_replay_for_launch(manager: &RecordingManager, launch: Option<RecordingIdentity>) -> Option<&RecordingScope> {
    manager.covered_replay_scope().filter(|scope| Some(recording_scope_identity(scope)) == launch)
}

/// Never treat a covered game as a live capture scope. Manual sealed tickets
/// keep their existing observation path; background jobs cannot follow a
/// transition from Guide/QAM to another kind of covering surface.
fn observe_recording_cover(
    manager: &mut RecordingManager,
    ui: &crate::app::client_lifecycle::RecordingUiLifecycle,
    launch: Option<RecordingIdentity>,
    now: Instant,
    ordinary_menu: bool,
) {
    if let Some(scope) = ui.sealed(launch, now).cloned().or_else(||
        ordinary_menu.then(|| covered_replay_for_launch(manager, launch).cloned()).flatten())
    {
        manager.observe_covered_scope(&scope);
    } else {
        manager.observe_running_scope(None);
    }
}

fn drain_recording_save_receipts<Manager, Receipt>(
    manager: &mut Manager,
    is_saving: impl FnOnce(&Manager) -> bool,
    mut take: impl FnMut(&mut Manager) -> Option<Receipt>,
    mut consume: impl FnMut(&Manager, Receipt),
) -> bool {
    // A worker can enqueue its terminal and clear in_flight together just
    // after our empty FIFO read. Snapshot first so that last delivery still
    // gets a ROOT poll, even when its recording mode is already Off.
    let saving_before_drain = is_saving(manager);
    while let Some(receipt) = take(manager) {
        consume(manager, receipt);
    }
    saving_before_drain
}

// This one-use handoff carries no publication authority. The normal stop
// still revokes capture, sealed replay and outstanding publication permits.
pub(crate) struct ReplayExitNotice {
    scope: RecordingScope,
    job: u64,
    epoch: u64,
}

impl ReplayExitNotice {
    pub(crate) fn before_stop(app: &mut SteamApp) -> Option<Self> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        retire_manual_transition_toast(app);
        let launch = recording_identity(app)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if recording_private_cover(app, &app.bigpicture) || app.bigpicture.is_shortcut_running() {
            return None;
        }
        Self::take(&mut app.recording_ui, launch, app.state.launch_epoch)
    }

    fn take(ui: &mut crate::app::client_lifecycle::RecordingUiLifecycle,
        launch: RecordingIdentity, epoch: u64) -> Option<Self>
    {
        let (scope, job) = ui.take_stop_notice(launch, epoch)?;
        Some(Self { scope, job, epoch })
    }

    pub(crate) fn retire_if_blocked(slot: &mut Option<Self>, state: &client::State, private: bool) {
        if slot.as_ref().is_some_and(|notice| !notice.current(state, private)) { *slot = None; }
    }

    pub(crate) fn current(&self, state: &client::State, private: bool) -> bool {
        !private && state.online() && crate::app::ReplayFeedbackKey::same_exit(
            state, self.scope.account, self.epoch, self.scope.session)
    }

    // Match original identity separately from the eventual terminal outcome.
    // Even a malformed or unreportable terminal for this job spends the
    // handoff. This is presentation eligibility, never proof of publication.
    fn consume_identity(slot: &mut Option<Self>, receipt: &system::recording::RecordingSaveReceipt) -> Option<u64> {
        if slot.as_ref()?.job != receipt.job_id { return None; }
        let notice = slot.take()?;
        (receipt.scope.as_ref() == Some(&notice.scope)
            && receipt.requested_app_id == Some(notice.scope.app_id))
            .then_some(notice.epoch)
    }
}

// The terminal UI projection is intentionally distinct from the worker and
// verified asset index. Only Saved carries a publication/navigation witness.
enum RecordingTerminalNotice<Asset> {
    Saved { epoch: u64, duration_ms: u64, asset: Asset },
    Failed(crate::app::client_lifecycle::RecordingSaveFailure),
}

fn exit_failure_displayable(
    receipt: &system::recording::RecordingSaveReceipt,
    reason: crate::app::client_lifecycle::RecordingSaveFailure,
) -> bool {
    use crate::app::client_lifecycle::RecordingSaveFailure as Failure;
    // Only a real, already-terminal failure with the worker's failure shape
    // may finish its original presentation after an exact GameStopped.
    // Do not treat a failed verification of apparent success, cancellation,
    // expired authority, or an opaque/ambiguous publication as that proof.
    receipt.result.is_err() && receipt.duration_ms.is_none()
        && matches!(reason, Failure::StorageLimit | Failure::Writeback
            | Failure::UnverifiedOutput | Failure::EncoderUnavailable | Failure::Export)
}

/// Consume the admission and project at most one terminal notification.
/// The verifier is called only after the original scope/owner/one-time gate,
/// and must return a verified actual publication, not an expected pathname.
fn reduce_recording_terminal<Asset>(
    ui: &mut crate::app::client_lifecycle::RecordingUiLifecycle,
    exit_slot: &mut Option<ReplayExitNotice>,
    current_owner: Option<u64>,
    launch: Option<RecordingIdentity>,
    launch_epoch: u64,
    private: bool,
    receipt: &system::recording::RecordingSaveReceipt,
    now: Instant,
    verify: impl FnOnce(&RecordingScope) -> Option<(u64, Asset)>,
) -> Option<RecordingTerminalNotice<Asset>> {
    let exit_epoch = ReplayExitNotice::consume_identity(exit_slot, receipt)
        .filter(|epoch| !private && launch.is_none() && *epoch != 0 && *epoch == launch_epoch);
    let scope = receipt.scope.as_ref()?;
    if Some(scope.account) != current_owner || scope.app_id == 0 || scope.session == 0
        || scope.output.is_empty() || receipt.requested_app_id != Some(scope.app_id)
        || !ui.terminal_once(scope.account, receipt.job_id)
    {
        return None;
    }

    let verified = if receipt.result.is_ok() {
        verify(scope).filter(|(ms, _)| *ms != 0 && receipt.duration_ms == Some(*ms))
    } else {
        None // a failed terminal never needs an asset or navigation lookup
    };
    let result = recording_terminal_outcome(&receipt.result, verified.as_ref().map(|(ms, _)| *ms));
    // Retire the admitted worker fence even for an old launch. The library
    // revision is independent of presentation eligibility.
    let admitted = ui.record_recent_terminal(scope, receipt.job_id, result, now);
    if verified.is_some() {
        ui.mark_published(scope.account, scope.app_id);
    }
    let current = recording_notice_current(launch, recording_scope_identity(scope), private, admitted);
    match (result, verified) {
        (Ok(duration_ms), Some((_, asset))) if receipt.result.is_ok()
            && receipt.duration_ms == Some(duration_ms) && duration_ms != 0 =>
        {
            let epoch = current.then_some(launch_epoch).or(exit_epoch)?;
            Some(RecordingTerminalNotice::Saved { epoch, duration_ms, asset })
        }
        (Err(reason), _) if current || (exit_epoch.is_some() && exit_failure_displayable(receipt, reason)) =>
            Some(RecordingTerminalNotice::Failed(reason)),
        _ => None,
    }
}

// Keep the new presentation separate from save results. The existing
// explicit-operation feedback route owns the timeout, renderer and input
// policy; this scope witness lets its owner retire only its own queued card.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct ManualTransitionToast {
    scope: RecordingScope,
    login_epoch: u64,
    started: bool,
    title: &'static str,
    until: f64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ManualTransitionToast {
    fn current(
        &self, scope: Option<&RecordingScope>, login_epoch: u64, active: bool, now: f64,
    ) -> bool {
        scope == Some(&self.scope) && login_epoch == self.login_epoch
            && (!self.started || active) && now < self.until
    }

    fn is_queued_card(&self, toast: &crate::app::Toast) -> bool {
        toast.is_feedback() && !toast.is_screenshot() && toast.replay_feedback_key().is_none()
            && toast.title == self.title && toast.body.is_empty() && toast.until == self.until
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn retire_manual_transition_toast(app: &mut SteamApp) {
    if let Some(ticket) = app.bigpicture.manual_transition_toast.take() {
        app.toasts.retain(|toast| !ticket.is_queued_card(toast));
    }
}

/// Called once by App root after applying runtime events and input state.
/// This is the only destructive consumer of recording terminal receipts.
/// Returns whether ROOT needs a follow-up recording tick.
pub(crate) fn poll_recording_receipts(app: &mut SteamApp, now: f64) -> bool {
    app.bigpicture.power.publish_review_scope(current_power_review_scope(app));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { app.bigpicture.save30_witness = None; }
    if app.demo { return false; }
    let current_owner = signed_recording_owner(app);
    let launch = recording_identity(app);
    let boundary = app.recording_ui.bind_session(current_owner, app.state.launch_epoch, launch);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (covered, private, uncovered, ordinary_menu) = {
        let app_id = launch.map_or(0, |(_, id, _)| id);
        let bp = &app.bigpicture;
        (app_id != 0 && recording_game_cover(app, bp, app_id), recording_private_cover(app, bp),
            app_id != 0 && recording_uncovered(app, bp, app_id, now), recording_ordinary_menu(bp))
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (covered, private, uncovered, ordinary_menu) = (false, false, false, false);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    publish_replay_queue_target(uncovered.then(|| replay_queue_target(app)).flatten());

    let exit_blocked = private || current_owner.is_none() || launch.is_some();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let exit_blocked = exit_blocked || app.bigpicture.is_shortcut_running() || client::store::qa_transfers_active()
        || app.resume.as_ref().is_some_and(|monitor| monitor.has_pending());
    ReplayExitNotice::retire_if_blocked(&mut app.replay_exit_notice, &app.state, exit_blocked);
    let instant = Instant::now();
    let (notices, mode, saving_before_drain) = {
        let mut manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
        let mode = effective_recording_mode(launch, manager.config().mode);
        // Leaving the ordinary menu, expiry or a mode change burns only an
        // unspent offer. Previously admitted workers keep the old drain rules.
        let hard = boundary || private || launch.is_none() || mode == RecordingMode::Off || (!uncovered && !covered);
        if !hard && (mode != RecordingMode::Background || !covered || !ordinary_menu
            || app.recording_ui.sealed(launch, instant).is_none())
            && app.recording_ui.retire_replay_offer()
        {
            manager.clear_sealed_replay();
        }
        let timed_out = app.recording_ui.expire(instant, mode);
        let revoke_publication = hard_recording_boundary(current_owner, launch, hard);
        if timed_out || !app.recording_ui.has_review() || hard {
            clear_property_recording_review();
        }
        if boundary || private || launch.is_none() {
            app.recording_ui.revoke();
            if revoke_publication { manager.clear_sealed_replay(); }
            manager.observe_running_scope(None);
        } else if mode == RecordingMode::Off {
            app.recording_ui.cancel();
            app.recording_ui.clear_seal();
            if revoke_publication { manager.clear_sealed_replay(); }
            manager.observe_running_scope(None);
        } else if !uncovered && !covered {
            // A focus loss without an ordinary authorized menu is revocation,
            // not a temporary pause which could re-arm an old review.
            app.recording_ui.revoke();
            if revoke_publication { manager.clear_sealed_replay(); }
            manager.observe_running_scope(None);
        } else if covered {
            seal_recording_tail(&mut manager, &mut app.recording_ui, launch, instant, false, false);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let observed = {
            let (owner, id, revision) = launch.unwrap_or_default();
            if mode == RecordingMode::Off || private || boundary || launch.is_none() {
                None
            } else {
                crate::odin_sway::recording_scope::poll(owner, id, revision, uncovered, &app._rt)
                    .filter(|scope| uncovered && Some(recording_scope_identity(scope)) == launch)
            }
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let observed: Option<RecordingScope> = None;
        if let Some(scope) = observed.as_ref() {
            if app.recording_ui.sealed(launch, instant).is_some_and(|old| old != scope) {
                app.recording_ui.clear_seal();
                manager.clear_sealed_replay();
            }
            app.recording_ui.observe(scope);
        }
        if covered && !hard {
            observe_recording_cover(&mut manager, &app.recording_ui, launch, instant, ordinary_menu);
        } else if !hard {
            manager.observe_running_scope(observed.clone().filter(|_| uncovered));
        }
        let mut notices = Vec::new();
        if timed_out && launch.is_some() {
            notices.push((t!("Recording"), t!("Recording authorization cancelled or expired").to_owned(), None));
        }
        let awaiting_return = app.recording_ui.awaiting_return();
        if !covered && !private && let Some((scope, mode)) = app.recording_ui.consume_return(observed.as_ref(), instant) {
            // This is a one-shot, not a desired-state toggle. A failed grant or
            // early exit never resumes or retries capture without another review.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            retire_manual_transition_toast(app);
            let audio = take_property_recording_audio(&scope, mode);
            let started_unix_secs = system::recording::now_unix_secs();
            let result = match audio {
                Err(reason) => Err(reason),
                // Signed 13 b1a03036 uses 12 81090b4e: independently
                // authorized game-only audio intent is minted INSIDE the
                // scoped manager; first actual frame redeems it, never UI.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Ok(true) => match mode {
                    RecordingMode::Manual => manager.start_manual_scoped_with_game_audio(
                        &scope, started_unix_secs, mode),
                    RecordingMode::Background => manager.start_background_capture_scoped_with_game_audio(&scope, mode),
                    RecordingMode::Off => Err("Recording is turned off"),
                },
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                Ok(true) => Err("Game audio authorization unavailable"),
                // With no explicit separate audio approval, use only scoped
                // video. Mode is temporary, never update the global config.
                Ok(false) => match mode {
                    RecordingMode::Manual => manager.start_manual_scoped_in_mode(
                        &scope, started_unix_secs, mode),
                    RecordingMode::Background => manager.start_background_capture_scoped_in_mode(&scope, mode),
                    RecordingMode::Off => Err("Recording is turned off"),
                },
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if mode == RecordingMode::Manual && result.is_ok() {
                manager.watch_manual_start(scope, app.state.launch_epoch, started_unix_secs);
            }
            if let Err(reason) = result {
                notices.push((t!("Recording"), i18n::tr(reason).to_owned(), None));
            }
        } else if observed.is_some() {
            // Leaving an unapproved review may never start. Do not retain it
            // when gameplay is already visible or a different surface opens.
            app.recording_ui.cancel_unconfirmed();
            if awaiting_return && !app.recording_ui.awaiting_return() {
                notices.push((t!("Recording"), t!("Recording scope changed or expired").to_owned(), None));
            }
        }
        let active_scope = manager.active_scope().filter(|s| Some(recording_scope_identity(s)) == launch);
        if active_scope.is_some() && let Some(reason) = manager.reconcile_early_exit()
        {
            notices.push((t!("Recording"), i18n::tr(reason).to_owned(), None));
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let epoch = app.state.launch_epoch;
            let target = app.recording_ui.target(launch);
            let scope = if !hard && mode == RecordingMode::Manual && now.is_finite() && epoch != 0
                && (uncovered && observed.as_ref() == target || covered && ordinary_menu)
            {
                target
            } else {
                None
            };
            // A cached cover or a stopped tail is never evidence of a first
            // frame. A real explicit close can complete in the same game's
            // ordinary menu, but is never inferred from that menu's seal.
            let start_scope = scope.filter(|_| uncovered && !covered);
            let started = manager.take_manual_started(start_scope, epoch, active_scope.as_ref());
            let stopped = manager.take_manual_closed(scope, epoch).is_some();
            let next = scope.filter(|_| started || stopped).map(|scope| ManualTransitionToast {
                scope: scope.clone(), login_epoch: epoch, started: !stopped,
                title: if stopped { t!("Recording stopped") } else { t!("Recording active") },
                until: now + f64::from(crate::app::Toast::DURATION_MS) / 1000.0,
            });
            // On a transition, remove an older card for the same action
            // surface, without touching final save or failure feedback.
            if next.is_some() || app.bigpicture.manual_transition_toast.as_ref().is_some_and(|card|
                !card.current(scope, epoch, start_scope.is_some() && active_scope.as_ref() == start_scope, now))
            {
                retire_manual_transition_toast(app);
            }
            if let Some(card) = next {
                notices.push((card.title, String::new(), None));
                app.bigpicture.manual_transition_toast = Some(card);
            }
        }
        let saving_before_drain = drain_recording_save_receipts(
            &mut *manager,
            RecordingManager::is_saving,
            RecordingManager::take_completed_save_receipt,
            |manager, receipt| {
                let notice = reduce_recording_terminal(
                    &mut app.recording_ui, &mut app.replay_exit_notice,
                    current_owner, launch, app.state.launch_epoch, private, &receipt, instant,
                    |scope| {
                        // Match against the indexed, verified *actual*
                        // publication, not the provisional MP4 admission.
                        manager.published_asset(scope.account, receipt.job_id).filter(|asset| {
                            &asset.scope == scope && asset.job_id == receipt.job_id
                                && publication_matches(&receipt.result, receipt.duration_ms, &asset.path,
                                    asset.duration_ms, asset.container, &asset.sha256)
                        }).map(|asset| (asset.duration_ms, asset))
                    },
                );
                match notice {
                    Some(RecordingTerminalNotice::Saved { epoch, duration_ms, asset }) => {
                        // Only a verified publication can mint the success key.
                        let Some(scope) = receipt.scope.as_ref() else { return };
                        let key = crate::app::ReplayFeedbackKey::new(scope.account, scope.app_id,
                            scope.session, epoch, receipt.job_id);
                        notices.push((t!("Clip saved locally"), format!("{duration_ms} ms"),
                            Some((key, asset))));
                    }
                    Some(RecordingTerminalNotice::Failed(reason)) => {
                        // A privacy-safe category only: no path, success key,
                        // Media navigation, or new save/retry authority.
                        notices.push((t!("Recording"), reason.message().to_owned(), None));
                    }
                    None => {}
                }
            },
        );
        // No live worker and the FIFO is empty. Never retain an orphan.
        if !saving_before_drain { app.replay_exit_notice = None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if uncovered && !hard && mode == RecordingMode::Background && !saving_before_drain
            && !app.recording_ui.recent_busy(launch)
            && let Some(scope) = live_replay_scope(launch, active_scope, manager.running_scope().as_ref())
            && app.recording_ui.target(launch) == Some(&scope)
            && manager.scope_capability_readback(&scope).is_some_and(|evidence|
                matches!(evidence.phase, system::recording::RecordingReadbackPhase::Healthy { .. })
                    && evidence.sealed_replay_ms.is_some_and(|ms| ms > 0))
        {
            app.bigpicture.save30_witness = Some(Save30Witness {
                scope, frame_time: now, login_generation: app.state.launch_epoch, observed_at: instant,
            });
        }
        (notices, mode, saving_before_drain)
    };
    for (title, body, replay_key) in notices {
        if let Some((key, asset)) = replay_key {
            app.toast_verified_replay(now, key, asset, title, body);
        } else {
            app.toast(now, title, body);
        }
    }
    #[cfg(target_os = "linux")]
    screens::media::poll_recording_trim(app, current_owner, now);
    recording_poll_needs_wake(
        mode,
        launch.is_some(),
        saving_before_drain,
        app.recording_ui.has_review(),
        recording_trim_needs_wake(app),
    )
}

// The live route (including failures) still requires an exact running launch.
// No absent launch alone can imply an authorized exit handoff.
fn recording_notice_current(
    launch: Option<RecordingIdentity>, original: RecordingIdentity, private: bool, admitted: bool,
) -> bool {
    admitted && !private && launch == Some(original)
}

#[cfg(test)]
#[test]
fn w52_manual_transition_card_retires_on_scope_epoch_privacy_or_expiry() {
    let scope = RecordingScope { account: 11, app_id: 7, session: 13, output: "virtual-1".into() };
    let mut card = ManualTransitionToast {
        scope: scope.clone(), login_epoch: 2, started: true, title: "Recording active", until: 9.0,
    };
    let in_scope = Some(&scope);
    assert!(card.current(in_scope, 2, true, 4.0));
    assert!(!card.current(in_scope, 3, true, 4.0));
    assert!(!card.current(in_scope, 2, false, 4.0));
    assert!(!card.current(None, 2, true, 4.0));
    assert!(!card.current(in_scope, 2, true, 9.0));
    let mut other = scope.clone();
    other.output = "virtual-2".into();
    assert!(!card.current(Some(&other), 2, true, 4.0));
    card.started = false;
    assert!(card.current(in_scope, 2, false, 4.0));
    assert!(!card.current(Some(&other), 2, false, 4.0));
}

#[cfg(test)]
#[test]
fn w52_manual_transition_card_never_retires_the_final_save_or_other_popup() {
    let scope = RecordingScope { account: 11, app_id: 7, session: 13, output: "virtual-1".into() };
    let card = ManualTransitionToast {
        scope, login_epoch: 2, started: false, title: "Recording stopped", until: 9.0,
    };
    let feedback = crate::app::Toast::feedback_for_test;
    assert!(card.is_queued_card(&feedback("Recording stopped", "", 9.0)));
    assert!(!card.is_queued_card(&feedback("Recording stopped", "", 9.1)));
    assert!(!card.is_queued_card(&feedback("Recording stopped", "details", 9.0)));
    assert!(!card.is_queued_card(&feedback("Clip saved locally", "", 9.0)));
    assert!(!card.is_queued_card(&crate::app::Toast::chat_for_test("Recording stopped", "", 9.0)));
}

#[cfg(test)]
#[test]
fn w52_manual_stop_notice_needs_the_displayed_exact_stop_witness_and_login() {
    let scope = RecordingScope { account: 11, app_id: 7, session: 13, output: "virtual-1".into() };
    let mut other = scope.clone();
    other.output = "virtual-2".into();
    assert!(manual_stop_witness_current(Some((&scope, 3)), Some(&scope), &scope, 3));
    assert!(!manual_stop_witness_current(None, Some(&scope), &scope, 3));
    assert!(!manual_stop_witness_current(Some((&scope, 3)), None, &scope, 3));
    assert!(!manual_stop_witness_current(Some((&scope, 3)), Some(&scope), &scope, 4));
    assert!(!manual_stop_witness_current(Some((&scope, 0)), Some(&scope), &scope, 0));
    assert!(!manual_stop_witness_current(Some((&other, 3)), Some(&scope), &scope, 3));
    assert!(!manual_stop_witness_current(Some((&scope, 3)), Some(&other), &scope, 3));
}

#[cfg(test)]
#[test]
fn w39_recording_notice_never_follows_old_job_to_new_launch() {
    let original = (11, 7, 13);
    assert!(recording_notice_current(Some(original), original, false, true));
    assert!(!recording_notice_current(Some(original), original, true, true));
    assert!(!recording_notice_current(Some(original), original, false, false));
    assert!(!recording_notice_current(None, original, false, true));
    for other in [(12, 7, 13), (11, 8, 13), (11, 7, 14)] {
        assert!(!recording_notice_current(Some(other), original, false, true));
    }
}

#[cfg(test)]
#[test]
fn w52_late_replay_handoff_spends_only_the_admitted_exit_job() {
    use crate::app::client_lifecycle::RecordingUiLifecycle;
    use system::recording::RecordingSaveReceipt;
    let scope = RecordingScope { account: 11, app_id: 7, session: 13, output: "fixture".into() };
    let launch = recording_scope_identity(&scope);
    let pending = || {
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(11), 44, Some(launch));
        ui.observe(&scope);
        ui.record_recent_admission(scope.clone(), 55, false);
        ui
    };
    let stopped = || {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 11;
        state.launch_epoch = 44;
        state.playing = Some(7);
        state.playing_revision = 13;
        state.apply(&client::Event::GameStopped { app_id: 7 });
        state
    };
    let mut ui = pending();
    assert!(ReplayExitNotice::take(&mut ui, launch, 45).is_none());
    let mut slot = ReplayExitNotice::take(&mut ui, launch, 44);
    assert!(ReplayExitNotice::take(&mut ui, launch, 44).is_none());
    ui.revoke();
    ui.bind_session(Some(11), 44, None);
    ReplayExitNotice::retire_if_blocked(&mut slot, &stopped(), false);
    let receipt = RecordingSaveReceipt {
        job_id: 55, scope: Some(scope.clone()), requested_app_id: Some(7),
        expected_path: None, result: Ok("fixture.mkv".into()), duration_ms: Some(5300), recovery_path: None,
    };
    let other = RecordingSaveReceipt { job_id: 54, ..receipt.clone() };
    assert_eq!(ReplayExitNotice::consume_identity(&mut slot, &other), None);
    assert_eq!(ReplayExitNotice::consume_identity(&mut slot, &receipt), Some(44));
    assert!(ui.terminal_once(11, 55));
    assert!(!ui.terminal_once(11, 55));
    assert_eq!(ReplayExitNotice::consume_identity(&mut slot, &receipt), None);
    assert!(recording_terminal_outcome(&receipt.result, None).is_err());
    assert_eq!(recording_terminal_outcome(&receipt.result, Some(5300)), Ok(5300));

    let fresh = || ReplayExitNotice::take(&mut pending(), launch, 44);
    for bad in [
        RecordingSaveReceipt { scope: None, ..receipt.clone() },
        RecordingSaveReceipt { scope: Some(RecordingScope { output: "other".into(), ..scope.clone() }), ..receipt.clone() },
        RecordingSaveReceipt { requested_app_id: None, ..receipt.clone() },
    ] {
        let mut slot = fresh();
        assert_eq!(ReplayExitNotice::consume_identity(&mut slot, &bad), None);
        assert_eq!(ReplayExitNotice::consume_identity(&mut slot, &receipt), None);
    }
    // Same identity can be consumed even for a failed/invalid terminal, but
    // that never constitutes verified save or automatic late failure display.
    for malformed in [
        RecordingSaveReceipt { result: Err("unpublished"), duration_ms: None, ..receipt.clone() },
        RecordingSaveReceipt { duration_ms: Some(0), ..receipt.clone() },
    ] {
        let mut slot = fresh();
        assert_eq!(ReplayExitNotice::consume_identity(&mut slot, &malformed), Some(44));
        assert_eq!(ReplayExitNotice::consume_identity(&mut slot, &receipt), None);
    }
    for boundary in 0..7 {
        let mut state = stopped();
        let mut slot = fresh();
        match boundary {
            0 => state.launch_epoch += 1,
            1 => state.steam_id = 12,
            2 => state.link = client::Link::Offline,
            3 => state.launching = Some(8),
            4 => { state.apply(&client::Event::GameStarted { app_id: 8 }); }
            5 => {
                state.apply(&client::Event::GameStarted { app_id: 7 });
                state.apply(&client::Event::GameStopped { app_id: 7 });
            }
            _ => {} // private cover
        }
        ReplayExitNotice::retire_if_blocked(&mut slot, &state, boundary == 6);
        ReplayExitNotice::retire_if_blocked(&mut slot, &stopped(), false);
        assert_eq!(ReplayExitNotice::consume_identity(&mut slot, &receipt), None);
    }
    let mut revoked = pending();
    revoked.revoke();
    revoked.observe(&scope);
    assert!(ReplayExitNotice::take(&mut revoked, launch, 44).is_none());
    let mut retired = pending();
    retired.retire_pending_notice();
    assert!(ReplayExitNotice::take(&mut retired, launch, 44).is_none());
}

#[cfg(test)]
fn exit_terminal_fixture() -> (
    crate::app::client_lifecycle::RecordingUiLifecycle, client::State,
    RecordingScope, system::recording::RecordingSaveReceipt,
) {
    let scope = RecordingScope { account: 11, app_id: 7, session: 13, output: "fixture-output".into() };
    let launch = recording_scope_identity(&scope);
    let mut ui = crate::app::client_lifecycle::RecordingUiLifecycle::default();
    ui.bind_session(Some(11), 44, Some(launch));
    ui.observe(&scope);
    ui.record_recent_admission(scope.clone(), 55, false);
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.link = client::Link::Online;
    state.steam_id = 11;
    state.launch_epoch = 44;
    state.playing = Some(7);
    state.playing_revision = 13;
    let receipt = system::recording::RecordingSaveReceipt {
        job_id: 55, scope: Some(scope.clone()), requested_app_id: Some(7),
        expected_path: Some("fixture-private/expected.mkv".into()),
        result: Err("Replay writeback failed"), duration_ms: None,
        recovery_path: Some("fixture-private/recovery.mkv".into()),
    };
    (ui, state, scope, receipt)
}

#[cfg(test)]
fn exit_terminal_stop(
    ui: &mut crate::app::client_lifecycle::RecordingUiLifecycle,
    state: &mut client::State, scope: &RecordingScope,
) -> Option<ReplayExitNotice> {
    // Same sequence as App root: take before the exact GameStopped, revoke
    // live presentation/capture, and retain only the same immediate exit.
    assert_eq!(state.playing, Some(scope.app_id));
    let mut slot = ReplayExitNotice::take(ui, recording_scope_identity(scope), state.launch_epoch);
    state.apply(&client::Event::GameStopped { app_id: scope.app_id });
    ui.revoke();
    ui.bind_session(Some(scope.account), state.launch_epoch, None);
    ReplayExitNotice::retire_if_blocked(&mut slot, state, false);
    slot
}

#[cfg(test)]
#[test]
fn w52_replay_exit_failure_fifo_before_and_after_stop_is_one_generic_notice() {
    use crate::app::client_lifecycle::RecordingSaveFailure as Failure;
    use std::collections::VecDeque;
    let now = Instant::now();
    for exit_first in [false, true] {
        let (mut ui, mut state, scope, receipt) = exit_terminal_fixture();
        let original = recording_scope_identity(&scope);
        assert!(ui.recent_busy(Some(original)));
        // Worker produced exactly its original failure before ROOT drains.
        let mut fifo = VecDeque::from([receipt.clone()]);
        let mut slot = if exit_first {
            exit_terminal_stop(&mut ui, &mut state, &scope)
        } else { None };
        if exit_first { assert!(slot.is_some()); }
        let mut display = Vec::new();
        {
            let launch = if exit_first { None } else { Some(original) };
            let saving_before = drain_recording_save_receipts(
                &mut fifo, |_| false, VecDeque::pop_front,
                |_, terminal| {
                    if let Some(notice) = reduce_recording_terminal(
                        &mut ui, &mut slot, Some(11), launch, 44, false, &terminal, now,
                        |_| -> Option<(u64, ())> { panic!("a failed terminal cannot query a success asset") },
                    ) { display.push(notice); }
                });
            assert!(!saving_before && fifo.is_empty());
        }
        assert_eq!(display.len(), 1);
        assert!(matches!(&display[0], RecordingTerminalNotice::Failed(Failure::Writeback)));
        assert_eq!(Failure::Writeback.message(), t!("Recording writeback failed"));
        assert!(!Failure::Writeback.message().contains("fixture-private"));
        assert!(!ui.recent_busy(Some(original)));
        assert_eq!(ui.media_revision(11, 7), 0); // no publication/key/navigation
        if !exit_first {
            // A terminal shown in-game cannot obtain a second exit handoff.
            slot = exit_terminal_stop(&mut ui, &mut state, &scope);
        }
        assert!(slot.is_none());
        fifo.push_back(receipt.clone()); // adversarial duplicate drain
        drain_recording_save_receipts(&mut fifo, |_| false, VecDeque::pop_front,
            |_, terminal| {
                if let Some(notice) = reduce_recording_terminal(
                    &mut ui, &mut slot, Some(11), None, 44, false, &terminal, now,
                    |_| None::<(u64, ())>,
                ) { display.push(notice); }
            });
        assert_eq!(display.len(), 1);
        assert!(fifo.is_empty());
        assert!(!ui.recent_busy(Some(original)));
    }
}

#[cfg(test)]
#[test]
fn w52_replay_exit_failure_requires_identity_and_immediate_real_stop() {
    use crate::app::client_lifecycle::RecordingSaveFailure as Failure;
    let now = Instant::now();
    // Wrong job may not spend the one-use handoff; the actual job still
    // arrives exactly once even if an unrelated FIFO terminal preceded it.
    let (mut ui, mut state, scope, receipt) = exit_terminal_fixture();
    let mut slot = exit_terminal_stop(&mut ui, &mut state, &scope);
    let other = system::recording::RecordingSaveReceipt { job_id: 54, ..receipt.clone() };
    assert!(reduce_recording_terminal(&mut ui, &mut slot, Some(11), None, 44, false,
        &other, now, |_| None::<(u64, ())>).is_none());
    assert!(slot.is_some());
    assert!(matches!(reduce_recording_terminal(&mut ui, &mut slot, Some(11), None, 44, false,
        &receipt, now, |_| None::<(u64, ())>),
        Some(RecordingTerminalNotice::Failed(Failure::Writeback))));
    assert!(slot.is_none());

    for boundary in 0..13 {
        let (mut ui, mut state, scope, mut receipt) = exit_terminal_fixture();
        let mut slot = if boundary == 0 {
            // A missing live launch is not an actual GameStopped handoff.
            ui.bind_session(Some(11), 44, None);
            None
        } else { exit_terminal_stop(&mut ui, &mut state, &scope) };
        let mut private = false;
        let mut owner = Some(11);
        let mut launch = None;
        let mut epoch = 44;
        match boundary {
            0 => (),
            1 => { state.steam_id = 12; owner = Some(12); ui.bind_session(owner, 44, None); },
            2 => { state.launch_epoch = 45; epoch = 45; ui.bind_session(owner, epoch, None); },
            3 => state.link = client::Link::Offline,
            4 => state.launching = Some(8),
            5 => { state.apply(&client::Event::GameStarted { app_id: 7 });
                launch = Some((11, 7, state.playing_revision)); },
            6 => { state.apply(&client::Event::GameStarted { app_id: 7 });
                state.apply(&client::Event::GameStopped { app_id: 7 }); },
            7 => private = true,
            8 => receipt.scope = None,
            9 => receipt.scope = Some(RecordingScope { output: "other-output".into(), ..scope.clone() }),
            10 => receipt.scope = Some(RecordingScope { session: 14, ..scope.clone() }),
            11 => receipt.requested_app_id = Some(8),
            12 => receipt.scope = Some(RecordingScope { account: 12, ..scope.clone() }),
            _ => unreachable!(),
        }
        ReplayExitNotice::retire_if_blocked(&mut slot, &state, private || launch.is_some());
        let display = reduce_recording_terminal(&mut ui, &mut slot, owner, launch, epoch, private,
            &receipt, now, |_| None::<(u64, ())>);
        assert!(display.is_none(), "boundary {boundary}");
        assert_eq!(ui.media_revision(11, 7), 0, "boundary {boundary}");
    }
}

#[cfg(test)]
#[test]
fn w52_replay_exit_failure_allowlist_and_success_proof_remain_disjoint() {
    use crate::app::client_lifecycle::RecordingSaveFailure as Failure;
    let now = Instant::now();
    for (error, expected) in [
        ("Recording storage limit reached", Some(Failure::StorageLimit)),
        ("Replay writeback failed", Some(Failure::Writeback)),
        ("Replay output could not be decoded", Some(Failure::UnverifiedOutput)),
        ("Recording encoder unavailable on this device", Some(Failure::EncoderUnavailable)),
        ("Failed to export actual replay interval", Some(Failure::Export)),
        ("Recording publication authorization revoked", None),
        ("Manual recording authorization expired", None),
        ("Recording scope changed or expired", None),
        ("Recording asset index could not be committed; decoded file retained", None),
        ("Recording publication authorization or staged file changed", None),
        ("private fixture path and unclassified error", None),
    ] {
        let (mut ui, mut state, scope, mut receipt) = exit_terminal_fixture();
        receipt.result = Err(error);
        let mut slot = exit_terminal_stop(&mut ui, &mut state, &scope);
        let notice = reduce_recording_terminal(&mut ui, &mut slot, Some(11), None, 44, false,
            &receipt, now, |_| None::<(u64, ())>);
        match (notice, expected) {
            (Some(RecordingTerminalNotice::Failed(reason)), Some(expected)) => assert_eq!(reason, expected),
            (None, None) => (),
            _ => panic!("wrong late outcome for {error}"),
        }
        assert!(slot.is_none());
        assert_eq!(ui.media_revision(11, 7), 0);
    }
    // Malformed failure whose duration contradicts the real worker Err shape.
    let (mut ui, mut state, scope, mut receipt) = exit_terminal_fixture();
    let mut slot = exit_terminal_stop(&mut ui, &mut state, &scope);
    receipt.duration_ms = Some(30_000);
    assert!(reduce_recording_terminal(&mut ui, &mut slot, Some(11), None, 44, false,
        &receipt, now, |_| None::<(u64, ())>).is_none());

    // The old positive route still needs the exact asset-index proof,
    // container, full hash and positive measured duration. No fixture path
    // is opened or played; publication_matches is the real pure predicate.
    for fault in 0..5 {
        let (mut ui, mut state, scope, mut receipt) = exit_terminal_fixture();
        let mut slot = exit_terminal_stop(&mut ui, &mut state, &scope);
        receipt.result = Ok("verified.mkv".into());
        receipt.duration_ms = Some(5300);
        if fault == 1 { receipt.duration_ms = Some(0); }
        if fault == 2 { receipt.duration_ms = None; }
        let sha = if fault == 3 { "short".to_owned() } else { "a".repeat(64) };
        let actual = if fault == 4 { "different.mkv" } else { "verified.mkv" };
        let notice = reduce_recording_terminal(&mut ui, &mut slot, Some(11), None, 44, false,
            &receipt, now, |_| {
                publication_matches(&receipt.result, receipt.duration_ms, std::path::Path::new(actual),
                    5300, RecordingAssetContainer::Matroska, &sha).then_some((5300, "asset-proof"))
            });
        if fault == 0 {
            assert!(matches!(notice, Some(RecordingTerminalNotice::Saved {
                epoch: 44, duration_ms: 5300, asset: "asset-proof"
            })));
            assert_ne!(ui.media_revision(11, 7), 0);
        } else {
            assert!(notice.is_none(), "unverified success must not turn into a late failure: {fault}");
            assert_eq!(ui.media_revision(11, 7), 0);
        }
        assert!(slot.is_none());
    }
}

fn recording_terminal_outcome(
    result: &Result<std::path::PathBuf, &'static str>,
    verified_duration: Option<u64>,
) -> Result<u64, crate::app::client_lifecycle::RecordingSaveFailure> {
    use crate::app::client_lifecycle::RecordingSaveFailure as Failure;
    match result {
        Err(reason) => Err(Failure::from_receipt_error(reason)),
        Ok(_) => verified_duration.filter(|ms| *ms != 0).ok_or(Failure::PublicationUnconfirmed),
    }
}

#[test]
fn w42_replay_terminal_only_classifies_known_receipts_and_verified_publications() {
    use crate::app::client_lifecycle::RecordingSaveFailure as Failure;
    use std::path::PathBuf;
    assert_eq!(recording_terminal_outcome(&Err("Replay writeback failed"), None), Err(Failure::Writeback));
    assert_eq!(recording_terminal_outcome(&Err("Recording publication authorization revoked"), None), Err(Failure::Authorization));
    assert_eq!(recording_terminal_outcome(&Err("Replay output could not be decoded"), None), Err(Failure::UnverifiedOutput));
    assert_eq!(recording_terminal_outcome(&Err("Recording asset index could not be committed; decoded file retained"), None), Err(Failure::PublicationUnconfirmed));
    assert_eq!(recording_terminal_outcome(&Err("Unknown private path /fixture/secret and ID"), Some(12_789)), Err(Failure::Unknown));
    let received = Ok(PathBuf::from("fixture.mp4"));
    assert_eq!(recording_terminal_outcome(&received, None), Err(Failure::PublicationUnconfirmed));
    assert_eq!(recording_terminal_outcome(&received, Some(0)), Err(Failure::PublicationUnconfirmed));
    assert_eq!(recording_terminal_outcome(&received, Some(12_789)), Ok(12_789));
}

fn publication_matches(
    result: &Result<std::path::PathBuf, &'static str>,
    duration: Option<u64>,
    path: &std::path::Path,
    verified_duration: u64,
    container: RecordingAssetContainer,
    sha256: &str,
) -> bool {
    let extension = match container {
        RecordingAssetContainer::Mp4 => "mp4",
        RecordingAssetContainer::Matroska => "mkv",
    };
    result.as_ref().is_ok_and(|actual| actual.as_path() == path)
        && path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        && duration == Some(verified_duration) && verified_duration != 0
        && sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecordingUiAction {
    Review, Confirm, Cancel, Revoke, SaveRecent, SaveCoveredReplay(Instant),
    SaveManual(u64), DiscardManual(u64),
}

pub(crate) struct RecordingControlSnapshot {
    pub mode: RecordingMode,
    pub state: Option<RecordingState>,
    pub reviewing: bool,
    pub awaiting_return: bool,
    pub review_elsewhere: bool,
    pub can_review: bool,
    pub can_save: bool,
    pub sealed_ticket: Option<Instant>,
    pub manual_ticket: Option<u64>,
    pub savable_ms: Option<u64>,
    pub recent: Option<crate::app::client_lifecycle::RecentRecordingState>,
    pub can_revoke: bool,
    pub elapsed: u64,
    pub app_id: Option<u32>,
}

pub(crate) fn recording_controls(app: &SteamApp, surface: RecordingSurface) -> RecordingControlSnapshot {
    let manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
    project_recording_controls(app, surface, &manager, false)
        .expect("blocking recording state supplies the shared projection")
}

/// A busy, uninitialized or poisoned manager is unknown, not stopped.
/// Never initialize it or wait for the async-save worker on the Media draw path.
pub(crate) fn try_recording_controls(app: &SteamApp, surface: RecordingSurface) -> Option<RecordingControlSnapshot> {
    let manager = RecordingManager::try_global()?.try_lock().ok()?;
    project_recording_controls(app, surface, &manager, true)
}

/// One passive QAM read of the real same-session target. Never initialize or
/// wait for the recording manager, a backend probe or the save worker.
pub(crate) fn try_qam_recording_controls(app: &SteamApp)
    -> Option<(RecordingControlSnapshot, Result<(), &'static str>)>
{
    let manager = RecordingManager::try_global()?.try_lock().ok()?;
    let observed = recording_identity(app);
    let launch = observed.filter(|&(owner, _, _)| app.recording_ui.matches_session(
        owner, app.state.launch_epoch, observed));
    let target = app.recording_ui.target(launch)?;
    let mode = try_effective_recording_mode(launch, manager.config().mode)?;
    let (state, readiness) = manager.try_qam_readback(target)?;
    let (active, elapsed) = match &state {
        RecordingState::Recording { started_unix_secs, app_id } if *app_id == Some(target.app_id) =>
            (true, system::recording::now_unix_secs().saturating_sub(*started_unix_secs)),
        _ => (false, 0),
    };
    let review_ready = readiness.is_ok() && matches!(&state, RecordingState::Idle)
        && manager.recording_review_ready();
    let snapshot = recording_controls_snapshot(app, RecordingSurface::QuickAccess, &manager,
        launch, mode, Some(state), active, review_ready, elapsed);
    Some((snapshot, readiness))
}

/// The ROOT-owned review/sealed/recent metadata is independently scoped. It
/// remains useful while a passive manager observation is unknown. It grants
/// no new capture or confirmation, and the actual stop/save/discard actions
/// still revalidate through request_recording_control.
fn qam_recording_unknown_from_ui(
    ui: &crate::app::client_lifecycle::RecordingUiLifecycle,
    launch: Option<RecordingIdentity>, now: Instant,
) -> RecordingControlSnapshot {
    let target = ui.target(launch);
    let reviewing = launch.is_some() && ui.is_reviewing(RecordingSurface::QuickAccess);
    let awaiting_return = launch.is_some() && ui.awaiting_return();
    let review_elsewhere = launch.is_some() && !reviewing && !awaiting_return && ui.has_review();
    let manual_ticket = (!ui.recent_busy(launch)).then(|| ui.sealed_manual(launch, now)).flatten()
        .map(|(_, ticket)| ticket);
    RecordingControlSnapshot {
        // Only a real manual ticket identifies a mode. Off here is solely an
        // internal no-new-capture sentinel; the QAM must render the unknown
        // short reason instead of calling this an Off/Idle observation.
        mode: if manual_ticket.is_some() { RecordingMode::Manual } else { RecordingMode::Off },
        state: None,
        reviewing, awaiting_return, review_elsewhere,
        can_review: false, can_save: false, sealed_ticket: None, manual_ticket,
        savable_ms: None, recent: ui.recent_state_at(launch, now),
        // This negative action does not assert that capture is active. ROOT
        // checks the same target and actual manager again before revoking.
        can_revoke: target.is_some() && manual_ticket.is_none(),
        elapsed: 0, app_id: target.map(|scope| scope.app_id),
    }
}

pub(super) fn qam_recording_controls_or_unknown(
    app: &SteamApp,
) -> (RecordingControlSnapshot, Option<Result<(), &'static str>>) {
    if let Some((control, readiness)) = try_qam_recording_controls(app) {
        return (control, Some(readiness));
    }
    let observed = recording_identity(app);
    let launch = observed.filter(|&(owner, _, _)| app.recording_ui.matches_session(
        owner, app.state.launch_epoch, observed));
    (qam_recording_unknown_from_ui(&app.recording_ui, launch, Instant::now()), None)
}

fn project_recording_controls(
    app: &SteamApp, surface: RecordingSurface, manager: &RecordingManager, nonblocking: bool,
) -> Option<RecordingControlSnapshot> {
    let observed = recording_identity(app);
    let launch = observed.filter(|&(owner, _, _)| app.recording_ui.matches_session(
        owner, app.state.launch_epoch, observed));
    let target = app.recording_ui.target(launch);
    let (mode, state, active, review_ready, elapsed) = if nonblocking {
        let mode = try_effective_recording_mode(launch, manager.config().mode)?;
        let state = target.and_then(|scope| manager.try_state_for_scope(scope));
        let (active, elapsed) = match state.as_ref() {
            Some(RecordingState::Recording { started_unix_secs, app_id }) if *app_id == target.map(|s| s.app_id) =>
                (true, system::recording::now_unix_secs().saturating_sub(*started_unix_secs)),
            _ => (false, 0),
        };
        // None can mean a retired capture lane under the ordinary Media
        // cover. Keep exact sealed tickets; never infer an idle or live state.
        // Review only opens consent for a genuine target; writes revalidate.
        (mode, state, active, manager.recording_review_ready(), elapsed)
    } else {
        let mode = effective_recording_mode(launch, manager.config().mode);
        let active = manager.active_scope().is_some_and(|scope| Some(recording_scope_identity(&scope)) == launch);
        let elapsed = if active { manager.elapsed_secs(system::recording::now_unix_secs()) } else { 0 };
        (mode, target.map(|scope| manager.state_for_scope(scope)), active, true, elapsed)
    };
    Some(recording_controls_snapshot(app, surface, manager, launch, mode, state,
        active, review_ready, elapsed))
}

fn covered_replay_control_offer(
    ui: &crate::app::client_lifecycle::RecordingUiLifecycle,
    launch: Option<RecordingIdentity>, mode: RecordingMode, surface: RecordingSurface,
    public_scene: bool, now: Instant,
    trusted_duration: impl FnOnce(&RecordingScope) -> Option<u64>,
) -> Option<(Instant, u64)> {
    if !public_scene || surface != RecordingSurface::QuickAccess || mode != RecordingMode::Background {
        return None;
    }
    let scope = ui.sealed_for_save(launch, now)?;
    let ticket = ui.sealed_ticket(launch, now)?;
    let ms = trusted_duration(scope).filter(|ms| *ms > 0)?;
    Some((ticket, ms))
}

fn recording_controls_snapshot(
    app: &SteamApp, surface: RecordingSurface, manager: &RecordingManager,
    launch: Option<RecordingIdentity>, mode: RecordingMode, state: Option<RecordingState>,
    active: bool, review_ready: bool, elapsed: u64,
) -> RecordingControlSnapshot {
    let target = app.recording_ui.target(launch);
    let now = Instant::now();
    let sealed = app.recording_ui.sealed(launch, now);
    let pending_replay = mode == RecordingMode::Background && app.recording_ui.recent_busy(launch)
        && covered_replay_for_launch(manager, launch).is_some();
    let covered_offer = covered_replay_control_offer(&app.recording_ui, launch, mode, surface,
        !app.recording_private_surface() && !app.demo && !app.exiting, now,
        |scope| manager.covered_replay_offer_ms(scope));
    let manual_ticket = if mode == RecordingMode::Manual && !app.recording_ui.recent_busy(launch) {
        app.recording_ui.sealed_manual(launch, now)
            .and_then(|(scope, ticket)| (manager.sealed_manual_ticket(scope) == Some(ticket)).then_some(ticket))
    } else { None };
    let reviewing = launch.is_some() && app.recording_ui.is_reviewing(surface);
    let awaiting_return = launch.is_some() && app.recording_ui.awaiting_return();
    let review_elsewhere = launch.is_some() && !reviewing && !awaiting_return && app.recording_ui.has_review();
    RecordingControlSnapshot {
        mode,
        state,
        reviewing,
        awaiting_return,
        review_elsewhere,
        can_review: review_ready && mode != RecordingMode::Off && !active && sealed.is_none()
            && !app.recording_ui.recent_busy(launch) && target.is_some(),
        can_save: covered_offer.is_some(),
        sealed_ticket: covered_offer.map(|(ticket, _)| ticket),
        manual_ticket,
        savable_ms: covered_offer.map(|(_, ms)| ms),
        recent: app.recording_ui.recent_state_at(launch, now),
        can_revoke: active || pending_replay || covered_offer.is_some(),
        elapsed,
        app_id: target.map(|scope| scope.app_id),
    }
}

pub(crate) fn recording_game_status(app: &SteamApp) -> (bool, u64) {
    let snapshot = recording_controls(app, RecordingSurface::QuickAccess);
    (matches!(snapshot.state, Some(RecordingState::Recording { .. })), snapshot.elapsed)
}

pub(crate) fn request_recording_control(app: &mut SteamApp, surface: RecordingSurface,
    action: RecordingUiAction) -> Result<(), &'static str> {
    request_recording_control_inner(app, surface, action, None, false)
}

/// The native drawer temporarily takes both ROOT and QuickAccess out of
/// app.bigpicture. Only the live, focused QAM painter can pass its real
/// sheet and context after its own fresh contact/row admission.
pub(super) fn request_qam_covered_replay(app: &mut SteamApp, bp: &BigPicture,
    ctx: &egui::Context, ticket: Instant) -> Result<(), &'static str>
{
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let (_, app_id, _) = recording_identity(app).ok_or("Recording scope changed or expired")?;
        if !bp.active || !bp.in_game_normal_play() || bp.playback != Playback::Steam(app_id)
            || !bp.is_steam_skin() || bp.menu.is_some() || bp.chat_input_blocked
            || bp.focus_arbitrator.active_layer() != focus_arbitrator::ForegroundLayer::RightQam
            || bp.recording_drawer_blocked() || recording_private_cover(app, bp)
            || app.overlay.recording_covers_game() || app.demo || app.exiting
            || !crate::odin_session::is_drm_session()
            || qam_visible_configure_generation(ctx, true).is_none_or(|generation| generation == 0)
            || !handoff::focused(ctx) || ctx.will_discard() || ctx.current_pass_index() != 0
            || settings::quick_chat_host::private_surface(bp, ctx)
        {
            return Err("Recording scope changed or expired");
        }
        request_recording_control_inner(app, RecordingSurface::QuickAccess,
            RecordingUiAction::SaveCoveredReplay(ticket), None, true)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (app, bp, ctx, ticket); Err("No authorized saved replay is available") }
}

fn request_recording_control_inner(app: &mut SteamApp, surface: RecordingSurface,
    action: RecordingUiAction, replay_scope: Option<&RecordingScope>,
    admitted_qam_scene: bool) -> Result<(), &'static str>
{
    request_recording_control_observed(app, surface, action, replay_scope, admitted_qam_scene, None)
}

/// Carries only the native QAM row's admitted StopAndSave intent. The root
/// still executes exactly the original Revoke control, whether or not this
/// optional presentation proof remains valid.
pub(super) fn request_qam_stop_and_save(
    app: &mut SteamApp, shown: &RecordingScope, login_epoch: u64,
) -> Result<(), &'static str> {
    request_recording_control_observed(app, RecordingSurface::QuickAccess,
        RecordingUiAction::Revoke, None, false, Some((shown, login_epoch)))
}

fn manual_stop_witness_current(
    shown: Option<(&RecordingScope, u64)>, target: Option<&RecordingScope>,
    active: &RecordingScope, login_epoch: u64,
) -> bool {
    login_epoch != 0 && target == Some(active)
        && shown.is_some_and(|(scope, epoch)| scope == active && epoch == login_epoch)
}

fn request_recording_control_observed(app: &mut SteamApp, surface: RecordingSurface,
    action: RecordingUiAction, replay_scope: Option<&RecordingScope>, admitted_qam_scene: bool,
    explicit_manual_stop: Option<(&RecordingScope, u64)>) -> Result<(), &'static str>
{
    if surface == RecordingSurface::RunningMenu && action != RecordingUiAction::SaveRecent {
        // This surface has no consent rows; opening it cannot issue a grant.
        return Err("Recording state changed");
    }
    if action == RecordingUiAction::Cancel {
        clear_property_recording_review();
        app.recording_ui.cancel();
        if app.recording_ui.retire_replay_offer() {
            let mut manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
            manager.clear_sealed_replay();
        }
        return Ok(());
    }
    let property_pending = property_recording_review().lock().unwrap_or_else(|e| e.into_inner()).is_some();
    if property_pending {
        if action == RecordingUiAction::Confirm {
            // Settings/QAM cannot approve the Properties consent or its audio.
            return Err("Recording state changed");
        }
        if action == RecordingUiAction::Review {
            clear_property_recording_review();
            app.recording_ui.cancel(); // explicit fresh review, never migrate
        }
    }
    let launch = recording_identity(app).ok_or("No authorized game recording session").map(Some)?;
    let (owner, _, _) = launch.ok_or("No authorized game recording session")?;
    if !app.recording_ui.matches_session(owner, app.state.launch_epoch, launch) {
        return Err("Recording scope changed or expired");
    }
    let instant = std::time::Instant::now();
    let mut manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
    let mode = effective_recording_mode(launch, manager.config().mode);
    match action {
        RecordingUiAction::Review if manager.active_scope().is_none()
            && app.recording_ui.sealed(launch, instant).is_none()
            && !app.recording_ui.recent_busy(launch)
            && app.recording_ui.review(launch, mode, surface, instant) => Ok(()),
        RecordingUiAction::Confirm if app.recording_ui.confirm(launch, mode, surface, instant) => Ok(()),
        RecordingUiAction::SaveManual(ticket) | RecordingUiAction::DiscardManual(ticket)
            if mode == RecordingMode::Manual && matches!(surface, RecordingSurface::Media
                | RecordingSurface::QuickAccess | RecordingSurface::Settings) =>
        {
            if app.recording_ui.recent_busy(launch) { return Err("Recording save is busy"); }
            let (scope, expected) = app.recording_ui.sealed_manual(launch, instant)
                .ok_or("Manual recording ticket expired or changed")?;
            let scope = scope.clone();
            if expected != ticket || manager.sealed_manual_ticket(&scope) != Some(ticket) {
                return Err("Manual recording ticket expired or changed");
            }
            if matches!(action, RecordingUiAction::DiscardManual(_)) {
                if !manager.discard_sealed_manual(&scope, ticket) {
                    return Err("Manual recording ticket expired or changed");
                }
                app.recording_ui.spend_manual(&scope, ticket);
            } else {
                let admission = manager.save_sealed_manual(&scope, ticket)?;
                app.recording_ui.record_recent_admission(admission.scope, admission.job_id, true);
            }
            clear_property_recording_review();
            app.recording_ui.cancel();
            Ok(())
        }
        RecordingUiAction::SaveCoveredReplay(ticket) if mode == RecordingMode::Background
            && surface == RecordingSurface::QuickAccess && admitted_qam_scene && replay_scope.is_none()
            && !property_pending && !app.recording_private_surface() =>
        {
            let scope = app.recording_ui.replay_scope_for_ticket(launch, ticket, instant)
                .ok_or("Recording scope changed or expired")?.clone();
            if manager.covered_replay_offer_ms(&scope).is_none_or(|ms| ms == 0) {
                return Err("No authorized saved replay is available");
            }
            let admission = manager.save_covered_replay_scoped(&scope, 30)?;
            app.recording_ui.record_recent_admission(admission.scope, admission.job_id, true);
            Ok(())
        }
        RecordingUiAction::Revoke => {
            let active = manager.active_scope().filter(|scope| Some(recording_scope_identity(scope)) == launch);
            let unspent_replay = mode == RecordingMode::Background
                && app.recording_ui.sealed_for_save(launch, instant).is_some_and(|scope|
                    manager.covered_replay_offer_ms(scope).is_some_and(|ms| ms > 0));
            // A sealed manual tail has its own exact UI ticket. A stale generic
            // Stop cannot publish or erase a different pending recording.
            if mode == RecordingMode::Manual && active.is_none() {
                return Err("No active recording; use the current saved recording review");
            }
            if active.is_none() && !unspent_replay && covered_replay_for_launch(&manager, launch).is_none() {
                return Err("No active recording");
            }
            clear_property_recording_review();
            app.recording_ui.cancel();
            app.recording_ui.clear_seal();
            app.recording_ui.retire_pending_notice();
            manager.clear_sealed_replay();
            if mode == RecordingMode::Manual {
                let scope = active.ok_or("Recording scope changed")?;
                let epoch = app.state.launch_epoch;
                let scoped_close_feedback = surface == RecordingSurface::QuickAccess
                    && !app.recording_private_surface()
                    && manual_stop_witness_current(explicit_manual_stop, app.recording_ui.target(launch), &scope, epoch);
                let result = if scoped_close_feedback {
                    manager.stop_and_save_scoped_with_close_notice(&scope, epoch)
                } else {
                    manager.stop_and_save_scoped(&scope)
                };
                match result {
                    Ok(Some(admission)) => {
                        app.recording_ui.record_recent_admission(admission.scope, admission.job_id, false);
                        Ok(())
                    }
                    Ok(None) => Err("No recording was admitted for saving"),
                    Err(reason) => { manager.observe_running_scope(None); Err(reason) }
                }
            } else {
                manager.stop_background_capture();
                manager.observe_running_scope(None);
                Ok(())
            }
        }
        RecordingUiAction::SaveRecent if mode == RecordingMode::Background => {
            if app.recording_ui.recent_busy(launch) {
                return Err("Replay save is busy");
            }
            if surface != RecordingSurface::Hotkey
                || cfg!(all(target_os = "linux", target_arch = "aarch64")) && replay_scope.is_none()
            {
                return Err("No authorized saved replay is available");
            }
            // Only a current, uncovered game admits a new background save.
            let scope = live_replay_scope(launch, manager.active_scope(), manager.running_scope().as_ref())
                .filter(|scope| replay_scope.is_none_or(|expected| expected == scope))
                .ok_or("Recording scope changed or expired")?;
            let admission = manager.save_recent_clip_scoped(&scope, 30)?;
            app.recording_ui.record_recent_admission(admission.scope, admission.job_id, false);
            Ok(())
        }
        _ => Err("Recording state changed"),
    }
}

fn recording_poll_needs_wake(
    effective_mode: RecordingMode,
    has_launch: bool,
    saving_before_drain: bool,
    has_review: bool,
    trim_pending: bool,
) -> bool {
    (effective_mode != RecordingMode::Off && has_launch)
        || saving_before_drain
        || has_review
        || trim_pending
}

fn recording_trim_needs_wake(app: &SteamApp) -> bool {
    #[cfg(target_os = "linux")]
    { app.recording_trim.is_pending() }
    #[cfg(not(target_os = "linux"))]
    { let _ = app; false }
}

/// The action still requires the manager's exact currently active grant
/// and observed scope; owner/AppID alone never match a different launch/output.
fn live_replay_scope(
    launch: Option<RecordingIdentity>, active: Option<RecordingScope>, observed: Option<&RecordingScope>,
) -> Option<RecordingScope> {
    active.filter(|scope| Some(recording_scope_identity(scope)) == launch && observed == Some(scope))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct Save30Witness {
    scope: RecordingScope,
    frame_time: f64,
    login_generation: u64,
    observed_at: Instant,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl Save30Witness {
    fn matches_cover(&self, launch: Option<RecordingIdentity>, generation: u64, now: Instant,
        target: Option<&RecordingScope>, active: Option<&RecordingScope>) -> bool
    {
        generation != 0 && self.login_generation == generation && self.frame_time.is_finite()
            && Some(recording_scope_identity(&self.scope)) == launch
            && now.checked_duration_since(self.observed_at).is_some_and(|age|
                age <= std::time::Duration::from_millis(750))
            && target == Some(&self.scope) && active == Some(&self.scope)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn save30_shortcut_ready(
    mode: Option<RecordingMode>,
    launch: Option<RecordingIdentity>,
    target: Option<&RecordingScope>,
    current: Option<&RecordingScope>,
    proven: Option<&RecordingScope>,
    uncovered: bool,
    busy: bool,
    tools: bool,
) -> bool {
    uncovered && !busy && tools && mode == Some(RecordingMode::Background)
        && proven.is_some_and(|scope| Some(recording_scope_identity(scope)) == launch
            && target == Some(scope) && current == Some(scope))
}

/// Disclosure only. Consume this frame's ROOT witness and cached tool
/// availability. Never check a process, initialize the manager, admit a read
/// ticket, or warm the backend probe from either shortcut sheet.
pub(super) fn show_save30_shortcut(app: &SteamApp, bp: &BigPicture, now: f64) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let Some(launch @ (owner, app_id, _)) = recording_identity(app) else { return false };
        let Some(proof) = bp.save30_witness.as_ref().filter(|proof|
            proof.frame_time == now && proof.login_generation == app.state.launch_epoch)
        else { return false };
        if !app.recording_ui.matches_session(owner, proof.login_generation, Some(launch))
            || !recording_uncovered(app, bp, app_id, now)
        { return false; }
        let Some(manager) = RecordingManager::try_global().and_then(|manager| manager.try_lock().ok())
        else { return false };
        return save30_shortcut_ready(
            try_effective_recording_mode(Some(launch), manager.config().mode),
            Some(launch), app.recording_ui.target(Some(launch)), manager.running_scope().as_ref(),
            Some(&proof.scope), true, app.recording_ui.recent_busy(Some(launch)),
            system::recording::cached_clip_export_supported(),
        );
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (app, bp, now); false }
}

fn save30_unavailable_caption() -> String {
    format!("{}: {}", t!("Save 30s clip"), t!("Unavailable"))
}

#[cfg(test)]
#[test]
fn w40_save30_shortcut_requires_fresh_exact_background_scope() {
    let scope = RecordingScope { account: 1, app_id: 2, session: 10, output: "DSI-1".into() };
    let old = RecordingScope { session: 9, ..scope.clone() };
    let other_output = RecordingScope { output: "DSI-2".into(), ..scope.clone() };
    let launch = Some(recording_scope_identity(&scope));
    let current = Some(&scope);
    let background = Some(RecordingMode::Background);
    assert!(save30_shortcut_ready(background, launch, current, current, current, true, false, true));
    for mode in [None, Some(RecordingMode::Off), Some(RecordingMode::Manual)] {
        assert!(!save30_shortcut_ready(mode, launch, current, current, current, true, false, true));
    }
    for proven in [None, Some(&old), Some(&other_output)] {
        assert!(!save30_shortcut_ready(background, launch, current, current, proven, true, false, true));
    }
    assert!(!save30_shortcut_ready(background, launch, current, None, current, true, false, true));
    assert!(!save30_shortcut_ready(background, launch, current, current, current, false, false, true));
    assert!(!save30_shortcut_ready(background, launch, current, current, current, true, true, true));
    assert!(!save30_shortcut_ready(background, launch, current, current, current, true, false, false));
    assert!(live_replay_scope(launch, Some(scope.clone()), current).is_some());
    assert!(live_replay_scope(launch, Some(old), current).is_none());
}

/// The controller chord never starts/rearms capture. Root applies the same
/// owner and publication policy as the Settings and QAM save affordances.
pub(crate) fn trigger_save_clip(app: &mut SteamApp, now: f64) {
    // Bare Press::SaveClip lacks the original native producer proof. Never
    // infer a new native target from the game present at consumption time.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let _ = (app, now);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    trigger_save_clip_after_cover_check(app, now, false);
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn trigger_save_clip_after_cover_check(app: &mut SteamApp, now: f64, live: bool) {
    if app.demo || client::store::qa_transfers_active() { return; }
    // Covered hotkeys cannot create a new background replay save. Only an
    // already admitted job may survive the trusted pre-cover transition.
    let surface = if live { RecordingSurface::Hotkey } else { RecordingSurface::QuickAccess };
    if let Err(reason) = request_recording_control(app, surface, RecordingUiAction::SaveRecent) {
        app.toast(now, t!("Recording"), i18n::tr(reason));
    }
}

#[cfg(test)]
mod w20_recording_wake_tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn w39_game_recording_policy_old_serialization_and_explicit_manual_keep_master_ceiling() {
        use GameRecordingPolicy::{Disabled, Inherit, RequestBackground, RequestManual};
        assert_eq!(GameRecordingPolicy::OPTIONS,[Inherit,Disabled,RequestManual,RequestBackground]);
        for (policy, wire) in [(Inherit,"Inherit"),(Disabled,"Disabled"),
            (RequestBackground,"RequestBackground"),(RequestManual,"RequestManual")]
        {
            let json=format!("\"{wire}\"");
            assert_eq!(serde_json::from_str::<GameRecordingPolicy>(&json).unwrap(),policy);
            assert_eq!(serde_json::to_string(&policy).unwrap(),json);
            assert_eq!(policy.resolve(RecordingMode::Off),RecordingMode::Off);
        }
        let old: GameRecordingPolicies=serde_json::from_str(r#"{"11":"RequestBackground","22":"Disabled"}"#).unwrap();
        assert_eq!(old.get(&11),Some(&RequestBackground));
        assert_eq!(old.get(&22),Some(&Disabled));
        assert_eq!(old.get(&33).copied().unwrap_or_default(),Inherit);
        for global in [RecordingMode::Manual,RecordingMode::Background] {
            assert_eq!(Inherit.resolve(global),global);
            assert_eq!(Disabled.resolve(global),RecordingMode::Off);
            assert_eq!(RequestManual.resolve(global),RecordingMode::Manual);
            assert_eq!(RequestBackground.resolve(global),RecordingMode::Background);
        }
        assert_eq!(recording_mode_for_policy(RecordingMode::Background,Err("fixture")),RecordingMode::Off);
        // Preference by itself is not a launch, a sealed receipt or a grant.
        assert!(!recording_poll_needs_wake(RequestManual.resolve(RecordingMode::Background),false,false,false,false));
    }

    #[test]
    fn w20_recording_wake_off_disabled_and_config_error_do_not_request_idle_ticks() {
        let modes = [
            recording_mode_for_policy(RecordingMode::Off, Ok(GameRecordingPolicy::RequestBackground)),
            recording_mode_for_policy(RecordingMode::Manual, Ok(GameRecordingPolicy::Disabled)),
            recording_mode_for_policy(RecordingMode::Background, Err("synthetic configuration error")),
        ];
        // 300 unrelated ROOT frames at 200 ms spacing: an active game
        // identity alone must not arm a recording timer on any of them.
        for mode in modes {
            assert_eq!(mode, RecordingMode::Off);
            let requested = (0..300)
                .filter(|_| recording_poll_needs_wake(mode, true, false, false, false))
                .count();
            assert_eq!(requested, 0);
        }
    }

    #[derive(Default)]
    struct SaveFifo {
        in_flight: bool,
        done: VecDeque<u64>,
        finish_after_empty_read: Option<u64>,
    }

    impl SaveFifo {
        fn take(&mut self) -> Option<u64> {
            let read = self.done.pop_front();
            if read.is_none() && let Some(job) = self.finish_after_empty_read.take() {
                // Deterministic interleave: worker atomically completes
                // after this empty read but before our scheduler decides.
                self.in_flight = false;
                self.done.push_back(job);
            }
            read
        }

        fn poll(&mut self, seen: &mut Vec<u64>) -> bool {
            let saving = drain_recording_save_receipts(
                self,
                |fifo| fifo.in_flight,
                Self::take,
                |_, job| seen.push(job),
            );
            recording_poll_needs_wake(RecordingMode::Off, true, saving, false, false)
        }
    }

    #[test]
    fn w20_recording_wake_last_save_after_empty_read_is_delivered_exactly_once() {
        let mut fifo = SaveFifo {
            in_flight: true,
            finish_after_empty_read: Some(41),
            ..Default::default()
        };
        let mut seen = Vec::new();
        assert!(fifo.poll(&mut seen));
        assert!(!fifo.in_flight);
        assert!(seen.is_empty());
        assert!(!fifo.poll(&mut seen));
        assert_eq!(&seen[..], &[41]);
        assert!(!fifo.poll(&mut seen));
        assert_eq!(&seen[..], &[41]);
    }

    #[test]
    fn w20_recording_wake_already_completed_jobs_drain_in_fifo_order_without_extra_tick() {
        let mut fifo = SaveFifo {
            done: VecDeque::from([17, 5]),
            ..Default::default()
        };
        let mut seen = Vec::new();
        assert!(!fifo.poll(&mut seen));
        assert_eq!(&seen[..], &[17, 5]);
        assert!(!fifo.poll(&mut seen));
        assert_eq!(&seen[..], &[17, 5]);
    }

    #[test]
    fn w50_precover_witness_requires_fresh_exact_owner_login_launch_and_output() {
        let now = Instant::now();
        let game = RecordingScope { account: 11, app_id: 42, session: 3, output: "fixture".into() };
        let launch = Some(recording_scope_identity(&game));
        let proof = Save30Witness { scope: game.clone(), observed_at: now, frame_time: 1.0, login_generation: 4 };
        let changed = RecordingScope { output: "other".into(), ..game.clone() };
        assert!(proof.matches_cover(launch, 4, now, Some(&game), Some(&game)));
        assert!(!proof.matches_cover(launch, 5, now, Some(&game), Some(&game)));
        assert!(!proof.matches_cover(Some((11, 42, 4)), 4, now, Some(&game), Some(&game)));
        assert!(!proof.matches_cover(Some((12, 42, 3)), 4, now, Some(&game), Some(&game)));
        assert!(!proof.matches_cover(launch, 4, now, Some(&changed), Some(&game)));
        assert!(!proof.matches_cover(launch, 4, now, Some(&game), Some(&changed)));
        assert!(!proof.matches_cover(launch, 4, now, Some(&game), None));
        assert!(!proof.matches_cover(launch, 4, now + std::time::Duration::from_millis(751),
            Some(&game), Some(&game)));
    }

    #[test]
    fn w50_covered_replay_projection_never_substitutes_an_unavailable_manager_or_scene() {
        use crate::app::client_lifecycle::RecordingUiLifecycle;

        let now = Instant::now();
        let game = RecordingScope { account: 11, app_id: 42, session: 3, output: "fixture".into() };
        let launch = Some(recording_scope_identity(&game));
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(11), 1, launch);
        ui.observe(&game);
        let available = |scope: &RecordingScope| (scope == &game).then_some(12345);
        let project = |u: &RecordingUiLifecycle| covered_replay_control_offer(
            u, launch, RecordingMode::Background, RecordingSurface::QuickAccess, true, now, available);
        assert!(project(&ui).is_none()); // a late poll alone is never the edge
        ui.remember_seal(game.clone(), now);
        let ticket = ui.sealed_ticket(launch, now).unwrap();
        assert_eq!(project(&ui), Some((ticket, 12345)));
        for surface in [RecordingSurface::Settings, RecordingSurface::RunningMenu,
            RecordingSurface::Media, RecordingSurface::Hotkey] {
            assert!(covered_replay_control_offer(&ui, launch, RecordingMode::Background,
                surface, true, now, available).is_none());
        }
        for mode in [RecordingMode::Manual, RecordingMode::Off] {
            assert!(covered_replay_control_offer(&ui, launch, mode, RecordingSurface::QuickAccess,
                true, now, available).is_none());
        }
        assert!(covered_replay_control_offer(&ui, launch, RecordingMode::Background,
            RecordingSurface::QuickAccess, false, now, available).is_none());
        for ms in [None, Some(0)] {
            assert!(covered_replay_control_offer(&ui, launch, RecordingMode::Background,
                RecordingSurface::QuickAccess, true, now, |_| ms).is_none());
        }
        ui.record_recent_admission(game.clone(), 8, true);
        assert!(project(&ui).is_none());
    }

    #[test]
    fn w20_recording_wake_review_cleanup_precedes_idle_decision() {
        use crate::app::client_lifecycle::RecordingUiLifecycle;

        let now = Instant::now();
        let launch = Some((11, 42, 3));
        let scope = RecordingScope { account: 11, app_id: 42, session: 3, output: "synthetic".into() };
        let new_review = || {
            let mut ui = RecordingUiLifecycle::default();
            assert!(ui.bind_session(Some(11), 1, launch));
            ui.observe(&scope);
            assert!(ui.review(launch, RecordingMode::Manual, RecordingSurface::Settings, now));
            ui
        };
        let check_retired = |mut ui: RecordingUiLifecycle| {
            assert!(!ui.has_review());
            assert!(!recording_poll_needs_wake(RecordingMode::Off, true, false, ui.has_review(), false));
            assert!(ui.consume_return(Some(&scope), now + std::time::Duration::from_millis(1)).is_none());
        };

        let mut off = new_review();
        assert!(off.expire(now, RecordingMode::Off));
        check_retired(off);

        let mut private = new_review();
        private.revoke();
        check_retired(private);

        let mut switched = new_review();
        assert!(switched.bind_session(Some(11), 2, launch));
        check_retired(switched);

        let mut escape = new_review();
        escape.cancel_unconfirmed();
        check_retired(escape);
    }

    #[test]
    fn w20_recording_wake_observation_review_and_trim_keep_only_their_own_demand() {
        for mode in [RecordingMode::Manual, RecordingMode::Background] {
            assert!(recording_poll_needs_wake(mode, true, false, false, false));
            assert!(!recording_poll_needs_wake(mode, false, false, false, false));
        }
        assert!(recording_poll_needs_wake(RecordingMode::Off, false, true, false, false));
        assert!(recording_poll_needs_wake(RecordingMode::Off, false, false, true, false));
        assert!(recording_poll_needs_wake(RecordingMode::Off, false, false, false, true));
        assert!(!recording_poll_needs_wake(RecordingMode::Off, false, false, false, false));
    }
}

#[cfg(test)]
mod w12_recording_publication_tests {
    #[test]
    fn w14_recording_reveal_requires_full_stable_bounds_and_same_contact() {
        use egui::{Event, PointerButton, Modifiers, Rect, pos2};
        let rect = Rect::from_min_max(pos2(5.0, 5.0), pos2(90.0, 40.0));
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0));
        assert!(super::recording_full_rect(rect, clip));
        assert!(!super::recording_full_rect(rect, Rect::from_min_max(pos2(0.0, 12.0), clip.max)));
        let key = super::RecordingRevealKey { identity: (1,2,3), login_epoch: 4, visit: 4,
            action: super::PropertyRecordingAction::Confirm, id: egui::Id::new("row"), rect, clip };
        let history = super::RecordingRevealHistory { key, frame: 8, down: None };
        assert!(history.continues(key, 9));
        assert!(!history.continues(key, 8));
        assert!(!history.continues(key, 10));
        assert!(!history.continues(super::RecordingRevealKey { visit: 5, ..key }, 9));
        assert!(!history.continues(super::RecordingRevealKey { login_epoch: 5, ..key }, 9));
        assert!(!history.continues(super::RecordingRevealKey { identity: (1,2,4), ..key }, 9));
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let press = button(pos2(20.0,20.0),true);
        let release = button(pos2(20.0,20.0),false);
        assert!(!super::recording_contact_edges(&[press.clone(), release.clone()],rect,None,false).1);
        let (down, fired) = super::recording_contact_edges(&[press], rect, None, true);
        assert!(down.is_some() && !fired);
        assert!(super::recording_contact_edges(&[release.clone()], rect, down, true).1);
        assert!(!super::recording_contact_edges(&[release.clone()], rect, None, true).1);
        assert!(!super::recording_contact_edges(&[Event::WindowFocused(false),release],rect,down,true).1);
    }

    #[test]
    fn w13_recording_policy_is_preference_only_and_global_off_is_master() {
        use super::{GameRecordingPolicy as P, RecordingMode as M};
        for policy in P::OPTIONS { assert_eq!(policy.resolve(M::Off), M::Off); }
        assert_eq!(P::Disabled.resolve(M::Manual), M::Off);
        assert_eq!(P::Disabled.resolve(M::Background), M::Off);
        assert_eq!(P::Inherit.resolve(M::Manual), M::Manual);
        assert_eq!(P::Inherit.resolve(M::Background), M::Background);
        assert_eq!(P::RequestBackground.resolve(M::Manual), M::Background);
        let mut ui = crate::app::client_lifecycle::RecordingUiLifecycle::default();
        let scope = super::RecordingScope { account: 7, app_id: 42, session: 1, output: "synthetic".into() };
        ui.bind(Some(7), Some((7,42,1)));
        ui.observe(&scope);
        let now = std::time::Instant::now();
        assert!(ui.consume_return(Some(&scope), now).is_none());
        assert!(ui.review(Some((7,42,1)), P::RequestBackground.resolve(M::Manual), super::RecordingSurface::Settings, now));
        assert!(ui.consume_return(Some(&scope), now + std::time::Duration::from_millis(1)).is_none());
        ui.cancel();
        assert!(ui.consume_return(Some(&scope), now + std::time::Duration::from_millis(2)).is_none());
    }

    use super::*;
    use std::path::PathBuf;

    #[test]
    fn w16_power_review_root_projects_current_actor_not_visible_menu() {
        let mut state = client::State::default();
        assert!(power_review_scope_from_state(&state, None).is_none());
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 11;
        state.link = client::Link::Online;
        let idle = power_review_scope_from_state(&state, Some(7)).unwrap();
        assert_eq!(idle.account, 7);
        assert_eq!(idle.login_generation, 11);
        assert_eq!(idle.playing_instance, None);
        assert_eq!(idle.download_consent_version, state.download_consent_revision());
        assert!(power_review_scope_from_state(&state, Some(8)).is_none());
        state.playing = Some(42);
        assert!(power_review_scope_from_state(&state, Some(7)).is_none());
        state.playing_revision = 9;
        let first = power_review_scope_from_state(&state, Some(7)).unwrap();
        assert_eq!(first.playing_instance, Some((42, 9)));
        state.playing_revision = 10;
        assert_ne!(first, power_review_scope_from_state(&state, Some(7)).unwrap());
        state.launch_epoch = 12;
        let relogged = power_review_scope_from_state(&state, Some(7)).unwrap();
        assert_eq!(relogged.login_generation, 12);
        state.link = client::Link::Offline;
        assert!(power_review_scope_from_state(&state, Some(7)).is_none());
    }

    #[test]
    fn w13_recording_publication_revokes_only_at_hard_boundary_edge() {
        let mut gate = super::RecordingBoundaryLatch::default();
        let first = Some((7, 42, 9));
        assert!(!gate.enter(Some(7), first, false));
        assert!(gate.enter(Some(7), first, true));
        assert!(!gate.enter(Some(7), first, true));
        assert!(!gate.enter(Some(7), first, false));
        assert!(gate.enter(Some(7), first, true));
        assert!(gate.enter(Some(7), Some((7, 42, 10)), true));
        assert!(gate.enter(Some(8), None, true));
        assert!(!gate.enter(Some(8), None, true));
    }

    #[test]
    fn w13_recording_review_must_be_fresh_and_separate_from_policy_choice() {
        let mut ui = crate::app::client_lifecycle::RecordingUiLifecycle::default();
        let first = super::RecordingScope { account: 11, app_id: 2, session: 3, output: "test".into() };
        let launch = Some((11, 2, 3));
        let now = std::time::Instant::now();
        ui.bind(Some(11), launch);
        ui.observe(&first);
        assert!(ui.review(launch, super::RecordingMode::Background, super::RecordingSurface::Settings, now));
        assert!(!ui.confirm(launch, super::RecordingMode::Background, super::RecordingSurface::QuickAccess,
            now + std::time::Duration::from_millis(1)));
        assert!(ui.confirm(launch, super::RecordingMode::Background, super::RecordingSurface::Settings,
            now + std::time::Duration::from_millis(2)));
        let departed = super::RecordingScope { session: 4, ..first.clone() };
        assert!(ui.consume_return(Some(&departed), now + std::time::Duration::from_millis(3)).is_none());
        assert!(ui.consume_return(Some(&first), now + std::time::Duration::from_millis(4)).is_none());
    }

    #[test]
    fn w12_recording_validates_actual_mkv_not_provisional_mp4() {
        let actual = PathBuf::from("recording.mkv");
        let expected = PathBuf::from("recording.mp4");
        let digest = "a".repeat(64);
        assert!(publication_matches(&Ok(actual.clone()), Some(5300), &actual, 5300,
            RecordingAssetContainer::Matroska, &digest));
        assert!(!publication_matches(&Ok(actual.clone()), Some(5300), &expected, 5300,
            RecordingAssetContainer::Mp4, &digest));
        assert!(!publication_matches(&Ok(actual.clone()), Some(5300), &actual, 5300,
            RecordingAssetContainer::Mp4, &digest));
        assert!(!publication_matches(&Ok(actual.clone()), None, &actual, 5300,
            RecordingAssetContainer::Matroska, &digest));
        assert!(!publication_matches(&Err("unpublished"), Some(5300), &actual, 5300,
            RecordingAssetContainer::Matroska, &digest));
    }
}

/// Size everything for the screen: 1.0 on a 1080p TV, bigger on 4K, readable on 1280×800 handhelds.
fn scale(screen: Rect, pixels_per_point: f32, physical_ppi: Option<f32>, user: f32, deck_mode: bool) -> f32 {
    let width = screen.width();
    let height = screen.height();
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return 0.55;
    }
    let base = (width / 1920.0).min(height / 1080.0);
    // Only treat the viewport as a handheld screen when its logical dimensions
    // actually match a handheld display (not when a Steam Deck is docked to a
    // 1080p/4K TV or when simulating Steam Deck on a desktop monitor).
    let handheld_viewport = width <= 1366.0 && height <= 860.0;
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 { pixels_per_point } else { 1.0 };
    let effective_ppi = physical_ppi.filter(|ppi| ppi.is_finite() && *ppi > 0.0).map_or(110.0, |ppi| ppi / ppp);
    // Account for egui's existing OS scale, so high-resolution desktop monitors
    // keep their desktop sizing when the OS already compensates for their density.
    let density_boost = ((effective_ppi - 125.0) / 90.0).clamp(0.0, 1.0) * 0.38;
    let handheld_boost = if handheld_viewport {
        if deck_mode { 0.38 } else { density_boost.max(0.35) }
    } else {
        density_boost
    };
    let boost = 1.0 + handheld_boost;
    let user = if user.is_finite() && user > 0.0 { user } else { 1.0 };
    (base * boost * user).clamp(0.55, 3.0)
}

// Avoid crossing a layout breakpoint on a round trip such as 1366 / 1.15 * 1.15.
fn native_points(points: f32, zoom: f32) -> f32 {
    let value = points * zoom;
    let rounded = value.round();
    if zoom != 1.0 && (value - rounded).abs() <= 2.0 * f32::EPSILON * value.abs() { rounded } else { value }
}

// Classify the viewport after removing desktop zoom. Apply the existing scale
// limits in native logical points, then convert back for drawing.
fn picture_scale(screen: Rect, ppp: f32, zoom: f32, ppi: Option<f32>, user: f32, deck: bool) -> f32 {
    let size = vec2(native_points(screen.width(), zoom), native_points(screen.height(), zoom));
    let native = Rect::from_min_size(egui::Pos2::ZERO, size);
    scale(native, ppp / zoom, ppi, user, deck) / zoom
}

// A value from the actual launcher layout, not a second read of live settings.
struct RootViewScalePaint {
    committed: Option<system::display_ergonomics::ViewScalePreference>,
    picture: f32,
    page: f32,
    pixels_per_point: f32,
    valid_screen: bool,
}

fn layout_zoom(ctx: &egui::Context) -> f32 {
    let zoom = ctx.zoom_factor();
    if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 }
}

/// Horizontal page margin: narrower on handheld/Deck screens to keep cards and settings roomy.
pub(crate) fn side_pad(screen: Rect, s: f32, deck_mode: bool, zoom: f32) -> f32 {
    let margin = if deck_mode || native_points(screen.width(), zoom) <= 1366.0 { 48.0 } else { 80.0 };
    (margin * s).min(screen.width().max(0.0) * 0.1)
}

pub fn show_login(app: &mut SteamApp, ui: &mut Ui) {
    dispatch_accessibility_reader(focus::reader::revoke_frame(ui.ctx()));
    app.bigpicture.startup_movie.retire(ui.ctx());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    app.bigpicture.guard_decky(false, &app.state);
    qa_state::login(ui.ctx());
    login::show(app, ui);
}

// Only explicit public-label arbitration can issue this local side effect.
// Synthetic tests exercise its reducer and never invoke the speech backend.
fn dispatch_accessibility_reader(effect: focus::reader::Effect) {
    #[cfg(not(test))]
    match effect {
        focus::reader::Effect::Speak(label) => system::accessibility::reader::speak(&label),
        focus::reader::Effect::Cancel => system::accessibility::reader::cancel(),
        focus::reader::Effect::None => {}
    }
    #[cfg(test)]
    let _ = effect;
}

// The host, not a settings preference or a painted row, owns sleep admission.
// Keep ROOT's arbiter aligned even if the health/transition poll runs without
// a window or from the early raw input hook for a secondary viewport.
#[derive(Clone, Copy, Default)]
struct ReaderHostLifecycle {
    paused: bool,
    pending_root: bool,
    root_frame: Option<u64>,
}

fn reader_host_lifecycle_key() -> Id {
    Id::new("w52-reader-native-host-lifecycle")
}

fn observe_reader_host_boundary(
    ctx: &egui::Context,
    boundary: system::accessibility::reader::ResumeBoundary,
    notify_worker: impl FnOnce(system::accessibility::reader::ResumeBoundary),
) {
    use system::accessibility::reader::ResumeBoundary;
    // Even a hidden/unpainted launcher has an active/pending worker ticket.
    // This is the existing bounded mailbox operation, independent of paint.
    notify_worker(boundary);
    let root = ctx.viewport_id() == egui::ViewportId::ROOT;
    let root_frame = root.then(|| ctx.cumulative_frame_nr());
    ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<ReaderHostLifecycle>(reader_host_lifecycle_key());
        state.paused = match boundary {
            ResumeBoundary::Suspend => true,
            ResumeBoundary::Resume => false,
            ResumeBoundary::Retire => state.paused,
        };
        state.pending_root = !root;
        state.root_frame = root_frame;
    });
    if root {
        // Never re-admit an already queued label in another pass of this
        // frame. Also retire same-focus dedupe and clipped-layout pickup.
        let _ = focus::reader::revoke_frame(ctx);
    }
}

pub(crate) fn reader_resume_boundary(
    ctx: &egui::Context,
    boundary: system::accessibility::reader::ResumeBoundary,
) {
    observe_reader_host_boundary(ctx, boundary, |boundary| {
        #[cfg(not(test))]
        system::accessibility::reader::resume_boundary(boundary);
        #[cfg(test)]
        let _ = boundary;
    });
}

fn reader_host_blocks_root(ctx: &egui::Context) -> bool {
    if ctx.viewport_id() != egui::ViewportId::ROOT { return true; }
    let frame = ctx.cumulative_frame_nr();
    let (blocked, paused) = ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<ReaderHostLifecycle>(reader_host_lifecycle_key());
        if std::mem::take(&mut state.pending_root) {
            state.root_frame = Some(frame);
        }
        (state.paused || state.root_frame == Some(frame), state.paused)
    });
    if blocked {
        let _ = focus::reader::revoke_frame(ctx);
        // A visible boundary frame needs one fresh paint after suppression.
        // Never request this from a dormant host or keep repainting asleep.
        if !paused { ctx.request_repaint(); }
    }
    blocked
}

fn begin_accessibility_reader_pass(ctx: &egui::Context, enabled: bool) {
    let blocked = reader_host_blocks_root(ctx);
    focus::reader::begin(ctx, enabled && !blocked);
}

fn observe_accessibility_reader_privacy(ctx: &egui::Context, covered: bool) -> focus::reader::Effect {
    if covered || !handoff::focused(ctx) {
        focus::reader::revoke_frame(ctx)
    } else {
        focus::reader::Effect::None
    }
}

fn set_accessibility_reader(ctx: &egui::Context, settings: system::accessibility::ReaderSettings) {
    if ctx.viewport_id() != egui::ViewportId::ROOT { return; }
    #[cfg(not(test))]
    system::accessibility::reader::set_current(settings);
    if !settings.enabled {
        dispatch_accessibility_reader(focus::reader::retire(ctx));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderLink {
    Online,
    Offline,
    Reconnecting,
}

impl From<client::Link> for ReaderLink {
    fn from(link: client::Link) -> Self {
        match link {
            client::Link::Online => Self::Online,
            client::Link::Offline => Self::Offline,
            // Countdown and attempt updates are not changes of authority.
            client::Link::Reconnecting { .. } => Self::Reconnecting,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReaderBoundary {
    link: ReaderLink,
    language: i18n::Lang,
    output_generation: u64,
}

fn accessibility_reader_boundary_key() -> Id {
    Id::new("w52-reader-root-link-locale-and-output")
}

fn observe_accessibility_reader_boundary(
    ctx: &egui::Context,
    boundary: ReaderBoundary,
) -> focus::reader::Effect {
    use focus::reader::Effect;

    if ctx.viewport_id() != egui::ViewportId::ROOT {
        return Effect::None;
    }
    let key = accessibility_reader_boundary_key();
    let previous = ctx.data_mut(|d| {
        let previous = d.get_temp::<ReaderBoundary>(key);
        if previous != Some(boundary) {
            d.insert_temp(key, boundary);
        }
        previous
    });
    let Some(previous) = previous.filter(|value| *value != boundary) else {
        return Effect::None;
    };

    if previous.output_generation != boundary.output_generation {
        // The existing host snapshot saw a route change. Retire old output
        // and require a new frame even if egui repeats this frame's paint.
        let _ = focus::reader::revoke_frame(ctx);
    } else {
        // Link/locale keep their existing retained-pass semantics.
        let _ = focus::reader::retire(ctx);
    }
    ctx.request_repaint();
    Effect::Cancel
}

fn accessibility_reader_output_generation(status: &system::SystemStatus) -> u64 {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { status.controls.qam_output_generation() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        // This host has no native QAM output-generation source. Keep the
        // existing no-generation boundary; link/locale retirement still runs.
        let _ = status;
        0
    }
}

fn publish_accessibility_reader_boundary(ctx: &egui::Context, link: client::Link, output_generation: u64) {
    dispatch_accessibility_reader(observe_accessibility_reader_boundary(
        ctx,
        ReaderBoundary { link: link.into(), language: i18n::language(), output_generation },
    ));
}

fn end_accessibility_reader_pass(
    ctx: &egui::Context,
    live_language: i18n::Lang,
) -> focus::reader::Effect {
    if ctx.viewport_id() != egui::ViewportId::ROOT || reader_host_blocks_root(ctx) {
        return focus::reader::Effect::None;
    }
    // App actions can change i18n after BigPicture has returned, but before
    // the retained-pass callback would submit its previously painted text.
    if let Some(previous) = ctx.data(|d| d.get_temp::<ReaderBoundary>(accessibility_reader_boundary_key()))
        && previous.language != live_language
    {
        return observe_accessibility_reader_boundary(
            ctx,
            ReaderBoundary { language: live_language, ..previous },
        );
    }
    focus::reader::end(ctx, handoff::focused(ctx))
}

fn install_accessibility_reader_retained_pass(ctx: &egui::Context) {
    if ctx.viewport_id() != egui::ViewportId::ROOT { return; }
    nav_sound::begin_reader_feedback(ctx);
    let key = Id::new("w50-reader-retained-pass-installed");
    let install = ctx.data_mut(|d| {
        if d.get_temp::<bool>(key).unwrap_or(false) { return false; }
        d.insert_temp(key, true);
        true
    });
    if install {
        ctx.on_end_pass("w50-public-focus-retained", std::sync::Arc::new(|ui| {
            let ctx = ui.ctx();
            let speech_claimed = match end_accessibility_reader_pass(ctx, i18n::language()) {
                focus::reader::Effect::Speak(label) => {
                    system::accessibility::reader::speak_for_feedback(&label)
                }
                effect => {
                    dispatch_accessibility_reader(effect);
                    false
                }
            };
            nav_sound::finish_reader_feedback(ctx, handoff::focused(ctx), speech_claimed);
        }));
    }
}

#[cfg(test)]
mod reader_boundary_tests {
    use super::*;
    use focus::reader::{self, Effect, Layer, Scope};

    fn retained(
        ctx: &egui::Context,
        start: (client::Link, i18n::Lang),
        drawn: (client::Link, i18n::Lang),
        locale_at_end: i18n::Lang,
    ) -> (Effect, Effect, Effect) {
        let mut effects = (Effect::None, Effect::None, Effect::None);
        let boundary = |(link, language): (client::Link, i18n::Lang)| {
            ReaderBoundary { link: link.into(), language, output_generation: 0 }
        };
        ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            effects.0 = observe_accessibility_reader_boundary(ctx, boundary(start));
            reader::begin(ctx, true);
            let scope = Scope { owner: 1, login: 2, visit: 3, layer: Layer::Page };
            let row = Id::new("w52-same-public-control");
            reader::begin_layer(ctx, Some(scope));
            reader::offer_reader_label(ctx, row, true, "Public focus");
            reader::select_with_scope(ctx, Some(scope), Some(row));
            effects.1 = observe_accessibility_reader_boundary(ctx, boundary(drawn));
            effects.2 = end_accessibility_reader_pass(ctx, locale_at_end);
        }).textures_delta.clear();
        effects
    }

    use system::accessibility::{ReaderSettings, reader::ResumeBoundary};

    fn host_public_frame(
        ctx: &egui::Context,
        events: &mut Vec<ResumeBoundary>,
        before: Option<ResumeBoundary>,
        after: Option<ResumeBoundary>,
        volume: u8,
        covered: bool,
        discard: bool,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            let first = ctx.current_pass_index() == 0;
            let mut boundary = |event| observe_reader_host_boundary(ctx, event, |event| events.push(event));
            if first {
                if let Some(event) = before { boundary(event); }
            }
            let settings = ReaderSettings { enabled: true, volume, ..Default::default() };
            // An enabled configuration publication (including a changed
            // value) is not a native wake receipt. Never touch real storage.
            set_accessibility_reader(ctx, settings);
            begin_accessibility_reader_pass(ctx, settings.enabled);
            let scope = Scope { owner: 1, login: 2, visit: 3, layer: Layer::Page };
            let row = Id::new("w52-reader-host-public-row");
            reader::begin_layer(ctx, Some(scope));
            reader::offer_reader_label(ctx, row, true, "Public focus");
            reader::select_with_scope(ctx, Some(scope), Some(row));
            if first {
                if let Some(event) = after { boundary(event); }
            }
            if covered {
                // A sensitive owner only revokes public offers, never
                // contributes its own text even if the wake was genuine.
                let _ = observe_accessibility_reader_privacy(ctx, true);
            }
            if discard && first { ctx.request_discard("synthetic native reader boundary"); }
            effects.push(end_accessibility_reader_pass(ctx, i18n::Lang::English));
        }).textures_delta.clear();
        effects
    }

    #[test]
    fn w52_reader_native_suspend_retires_pending_and_configuration_never_resumes() {
        use ResumeBoundary::*;
        let ctx = egui::Context::default();
        let mut events = Vec::new();
        let fresh = || vec![Effect::Speak("Public focus".into())];
        let quiet = || vec![Effect::None];
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 75, false, false), fresh());
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 75, false, false), quiet());
        // Sleep arrives after an offer, before the retained pass. A second
        // layout pass must not replay the previous focus or offered text.
        assert_eq!(host_public_frame(&ctx, &mut events, None, Some(Suspend), 75, false, true),
            [Effect::None, Effect::None]);
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 45, false, false), quiet());
        // Monitor disconnect/reconnect is not proof of a wake.
        assert_eq!(host_public_frame(&ctx, &mut events, Some(Retire), None, 45, false, false), quiet());
        assert_eq!(host_public_frame(&ctx, &mut events, Some(Retire), None, 45, false, false), quiet());
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 60, false, false), quiet());
        assert_eq!(host_public_frame(&ctx, &mut events, Some(Resume), None, 60, false, true),
            [Effect::None, Effect::None]);
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 60, false, false), fresh());
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 60, false, false), quiet());
        assert_eq!(events, [Suspend, Retire, Retire, Resume]);
    }

    #[test]
    fn w52_reader_native_early_resume_without_prepare_retires_dedupe_and_private_cover() {
        use ResumeBoundary::*;
        let ctx = egui::Context::default();
        let mut events = Vec::new();
        let fresh = || vec![Effect::Speak("Public focus".into())];
        let quiet = || vec![Effect::None];
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 80, false, false), fresh());
        // A completed wake can overtake the Prepare edge. Already-queued
        // public focus and any same-frame redraw must be retired regardless.
        assert_eq!(host_public_frame(&ctx, &mut events, Some(Resume), None, 80, true, true),
            [Effect::None, Effect::None]);
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 80, true, false), quiet());
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 80, false, false), fresh());
        // Retire while awake revokes the old frame, but must not invent a sleep.
        assert_eq!(host_public_frame(&ctx, &mut events, None, Some(Retire), 80, false, false), quiet());
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 80, false, false), fresh());
        assert_eq!(events, [Resume, Retire]);
    }

    #[test]
    fn w52_reader_native_hidden_host_and_secondary_input_both_revoke_without_root_paint() {
        use ResumeBoundary::*;
        let ctx = egui::Context::default();
        let mut events = Vec::new();
        let fresh = || vec![Effect::Speak("Public focus".into())];
        let quiet = || vec![Effect::None];
        // No UI has been rendered or installed. The host still notifies its
        // worker immediately and keeps the pause for subsequent paint.
        observe_reader_host_boundary(&ctx, Suspend, |event| events.push(event));
        observe_reader_host_boundary(&ctx, Retire, |event| events.push(event));
        assert_eq!(events, [Suspend, Retire]);
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 90, false, false), quiet());

        // A raw-input transition on an auxiliary viewport may precede ROOT.
        // Use actual egui viewport state, not a fake ROOT focus.
        let secondary = egui::ViewportId::from_hash_of("w52-reader-host-early-secondary");
        let mut raw = egui::RawInput { viewport_id: secondary, focused: true, ..Default::default() };
        raw.viewports.insert(secondary, egui::ViewportInfo {
            parent: Some(egui::ViewportId::ROOT), ..Default::default()
        });
        let mut observed_viewport = None;
        ctx.run_ui(raw, |ui| {
            if observed_viewport.is_none() {
                observed_viewport = Some(ui.ctx().viewport_id());
                observe_reader_host_boundary(ui.ctx(), Resume, |event| events.push(event));
            }
        }).textures_delta.clear();
        assert_eq!(observed_viewport, Some(secondary));
        assert_eq!(events, [Suspend, Retire, Resume]);
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 90, false, false), quiet());
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 90, false, false), fresh());
        assert_eq!(host_public_frame(&ctx, &mut events, None, None, 90, false, false), quiet());
    }

    #[test]
    fn w52_reader_announce_output_generation_retires_the_entire_root_frame() {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let lang = i18n::Lang::English;
        let boundary = |output_generation| ReaderBoundary { link: ReaderLink::Online, language: lang, output_generation };
        let frame = |before, after, discard| {
            let mut effects = Vec::new();
            ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                let first = ctx.current_pass_index() == 0;
                let at_start = observe_accessibility_reader_boundary(ctx, boundary(if first { before } else { after }));
                reader::begin(ctx, true);
                let scope = Scope { owner: 1, login: 2, visit: 3, layer: Layer::Page };
                let row = Id::new("w52-public-output-fixture");
                reader::begin_layer(ctx, Some(scope));
                reader::offer_reader_label(ctx, row, true, "Public control");
                reader::select_with_scope(ctx, Some(scope), Some(row));
                let at_end = observe_accessibility_reader_boundary(ctx, boundary(after));
                if discard && first {
                    ctx.request_discard("synthetic observed audio output change");
                }
                effects.push((at_start, at_end, end_accessibility_reader_pass(ctx, lang)));
            }).textures_delta.clear();
            effects
        };
        let fresh = || Effect::Speak("Public control".to_owned());
        assert_eq!(frame(7, 7, false), [(Effect::None, Effect::None, fresh())]);
        assert_eq!(frame(7, 8, true), [
            (Effect::None, Effect::Cancel, Effect::None),
            (Effect::None, Effect::None, Effect::None),
        ]);
        assert_eq!(frame(8, 8, false), [(Effect::None, Effect::None, fresh())]);
        assert_eq!(frame(8, 8, false), [(Effect::None, Effect::None, Effect::None)]);
        // Observation before first paint must also prevent same-frame replay.
        assert_eq!(frame(9, 9, false), [(Effect::Cancel, Effect::None, Effect::None)]);
        assert_eq!(frame(9, 9, false), [(Effect::None, Effect::None, fresh())]);
    }

    #[derive(Clone, Copy)]
    enum PrivacyPaint {
        Public,
        CoverAtStartThenDismiss,
        LateCoverThenDismiss,
        Covered,
        NoLogicalFocus,
        DifferentUnpaintedFocus,
        VisibleUnoffered,
        ClippedSameFocus,
        Unfocused,
        Disabled,
    }

    #[derive(Default)]
    struct FakeReaderSink {
        active: Option<String>,
        pending: Option<String>,
        admitted: Vec<String>,
        cancellations: usize,
    }

    impl FakeReaderSink {
        fn consume(&mut self, effect: Effect) {
            match effect {
                Effect::None => {}
                Effect::Speak(label) => {
                    self.admitted.push(label.clone());
                    self.pending = Some(label);
                }
                Effect::Cancel => {
                    self.active = None;
                    self.pending = None;
                    self.cancellations += 1;
                }
            }
        }
    }

    fn privacy_paint(
        ctx: &egui::Context,
        sink: &mut FakeReaderSink,
        label: &str,
        paint: PrivacyPaint,
    ) -> usize {
        use PrivacyPaint::*;
        let row = Id::new("w52-reader-public-fixture");
        let moved = Id::new("w52-reader-unoffered-fixture");
        let scope = Scope { owner: 1, login: 2, visit: 3, layer: Layer::Page };
        let mut passes = 0;
        let input = egui::RawInput { focused: !matches!(paint, Unfocused), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            let ctx = ui.ctx();
            let first = passes == 0;
            passes += 1;
            let early_cover = matches!(paint, Covered) || (first && matches!(paint, CoverAtStartThenDismiss));
            sink.consume(observe_accessibility_reader_privacy(ctx, early_cover));
            if matches!(paint, Disabled) {
                // Same setting-off path as set_accessibility_reader, but no worker.
                sink.consume(reader::retire(ctx));
            }
            reader::begin(ctx, !matches!(paint, Disabled));
            reader::begin_layer(ctx, Some(scope));
            if !matches!(paint, DifferentUnpaintedFocus | VisibleUnoffered | ClippedSameFocus) {
                reader::offer_reader_label(ctx, row, true, label);
            }
            if first && matches!(paint, CoverAtStartThenDismiss | LateCoverThenDismiss) {
                if matches!(paint, LateCoverThenDismiss) {
                    sink.consume(observe_accessibility_reader_privacy(ctx, true));
                }
                // A dismissed privacy owner must not be forgotten by the
                // final select nor by the subsequent retained pass.
                sink.consume(observe_accessibility_reader_privacy(ctx, false));
                ctx.request_discard("synthetic privacy owner");
            }
            let (logical, visible) = match paint {
                NoLogicalFocus => (None, None),
                DifferentUnpaintedFocus => (Some(moved), None),
                VisibleUnoffered => (Some(moved), Some(moved)),
                ClippedSameFocus => (Some(row), None),
                _ => (Some(row), Some(row)),
            };
            sink.consume(reader::select_public(ctx, Some(scope), logical, visible));
            sink.consume(end_accessibility_reader_pass(ctx, i18n::Lang::English));
        });
        out.textures_delta.clear();
        passes
    }

    #[test]
    fn w52_reader_private_owner_cancels_on_discard_and_blocks_same_frame_reveal() {
        use PrivacyPaint::*;
        for edge in [CoverAtStartThenDismiss, LateCoverThenDismiss] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
            let mut sink = FakeReaderSink::default();
            privacy_paint(&ctx, &mut sink, "Public alpha", Public);
            sink.active = sink.pending.take();
            privacy_paint(&ctx, &mut sink, "Public beta", Public);
            assert_eq!(sink.active.as_deref(), Some("Public alpha"));
            assert_eq!(sink.pending.as_deref(), Some("Public beta"));

            assert_eq!(privacy_paint(&ctx, &mut sink, "Public beta", edge), 2);
            assert_eq!(sink.cancellations, 1);
            assert!(sink.active.is_none() && sink.pending.is_none());
            assert_eq!(sink.admitted.len(), 2);

            for _ in 0..3 {
                privacy_paint(&ctx, &mut sink, "Public beta", Covered);
            }
            assert_eq!(sink.cancellations, 1);
            privacy_paint(&ctx, &mut sink, "Public beta", Public);
            privacy_paint(&ctx, &mut sink, "Public beta", Public);
            assert_eq!(sink.admitted.iter().map(String::as_str).collect::<Vec<_>>(),
                ["Public alpha", "Public beta", "Public beta"]);
        }
    }

    #[test]
    fn w52_reader_private_owner_real_focus_loss_releases_without_reflow_dedupe() {
        use PrivacyPaint::*;
        for loss in [NoLogicalFocus, DifferentUnpaintedFocus, VisibleUnoffered, Unfocused, Disabled] {
            let ctx = egui::Context::default();
            let mut sink = FakeReaderSink::default();
            privacy_paint(&ctx, &mut sink, "Public alpha", Public);
            privacy_paint(&ctx, &mut sink, "Public alpha", loss);
            assert_eq!(sink.cancellations, 1);
            assert!(sink.active.is_none() && sink.pending.is_none());
            privacy_paint(&ctx, &mut sink, "Public alpha", loss);
            privacy_paint(&ctx, &mut sink, "Public alpha", Public);
            privacy_paint(&ctx, &mut sink, "Public alpha", Public);
            assert_eq!(sink.cancellations, 1);
            assert_eq!(sink.admitted.len(), 2);
        }
    }

    #[test]
    fn w52_reader_private_owner_keeps_only_the_proven_reflow_pickup() {
        use PrivacyPaint::*;
        let ctx = egui::Context::default();
        let mut sink = FakeReaderSink::default();
        privacy_paint(&ctx, &mut sink, "Public alpha", Public);
        privacy_paint(&ctx, &mut sink, "Public alpha", ClippedSameFocus);
        privacy_paint(&ctx, &mut sink, "Public alpha", Public);
        assert_eq!(sink.cancellations, 1);
        assert_eq!(sink.admitted.len(), 1);

        privacy_paint(&ctx, &mut sink, "Public alpha", ClippedSameFocus);
        privacy_paint(&ctx, &mut sink, "Public alpha", Covered);
        privacy_paint(&ctx, &mut sink, "Public alpha", Public);
        privacy_paint(&ctx, &mut sink, "Public alpha", Public);
        assert_eq!(sink.cancellations, 2);
        assert_eq!(sink.admitted.len(), 2);
    }

    #[test]
    fn w52_voice_friend_readout_root_candidate_retires_replaced_voice_session() {
        use model::voice::VoiceSessionScope;
        use steam_ui::VoiceRoute;
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.link = client::Link::Online;
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        state.voice_session_scope = Some(session);
        let voice = |session| Page::Voice(session, VoiceRoute::Group(11));
        assert!(BigPicture::authenticated_voice_reader_page(voice(session), &state));
        assert!(BigPicture::authenticated_voice_reader_page(Page::Voice(session, VoiceRoute::Friends(None)), &state));
        assert!(!BigPicture::authenticated_voice_reader_page(Page::Group(11), &state));
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 2 };
        assert!(!BigPicture::authenticated_voice_reader_page(voice(session), &state));
        state.link = client::Link::Online;
        let renewed = VoiceSessionScope { epoch: 9, ..session };
        state.voice_session_scope = Some(renewed);
        assert!(!BigPicture::authenticated_voice_reader_page(voice(session), &state));
        assert!(BigPicture::authenticated_voice_reader_page(voice(renewed), &state));
        state.steam_id = 9;
        assert!(!BigPicture::authenticated_voice_reader_page(voice(renewed), &state));
    }

    #[test]
    fn w52_reader_link_boundary_retires_old_focus_but_retry_ticks_do_not() {
        use client::Link::{Offline, Online, Reconnecting};
        use i18n::Lang::English;

        let ctx = egui::Context::default();
        let online = (Online, English);
        let offline = (Offline, English);
        let fresh = || Effect::Speak("Public focus".into());
        assert_eq!(retained(&ctx, online, online, English), (Effect::None, Effect::None, fresh()));
        assert_eq!(retained(&ctx, online, online, English), (Effect::None, Effect::None, Effect::None));
        // Same account, visit, and label across a real online -> offline
        // edge. Neither the stale paint nor the old dedupe may survive.
        assert_eq!(retained(&ctx, online, offline, English), (Effect::None, Effect::Cancel, Effect::None));
        assert_eq!(retained(&ctx, offline, offline, English), (Effect::None, Effect::None, fresh()));

        let reconnect = (Reconnecting { attempt: 1, retry_in: 3 }, English);
        let retry_tick = (Reconnecting { attempt: 2, retry_in: 2 }, English);
        assert_eq!(retained(&ctx, reconnect, reconnect, English), (Effect::Cancel, Effect::None, fresh()));
        assert_eq!(retained(&ctx, reconnect, retry_tick, English), (Effect::None, Effect::None, Effect::None));
        assert_eq!(retained(&ctx, online, online, English), (Effect::Cancel, Effect::None, fresh()));
    }

    #[test]
    fn w52_reader_locale_changed_after_paint_requires_a_fresh_retained_offer() {
        use client::Link::Online;
        use i18n::Lang::{English, French, Spanish};

        let ctx = egui::Context::default();
        let en = (Online, English);
        let fr = (Online, French);
        let es = (Online, Spanish);
        let fresh = || Effect::Speak("Public focus".into());
        assert_eq!(retained(&ctx, en, en, English), (Effect::None, Effect::None, fresh()));
        // Change after BigPicture draw but before the retained dispatch.
        assert_eq!(retained(&ctx, en, en, French), (Effect::None, Effect::None, Effect::Cancel));
        assert_eq!(retained(&ctx, fr, fr, French), (Effect::None, Effect::None, fresh()));
        // Change inside the draw: the second observation discards the pass.
        assert_eq!(retained(&ctx, fr, es, Spanish), (Effect::None, Effect::Cancel, Effect::None));
        assert_eq!(retained(&ctx, es, es, Spanish), (Effect::None, Effect::None, fresh()));
        assert_eq!(retained(&ctx, es, es, Spanish), (Effect::None, Effect::None, Effect::None));
    }
}

/// Draw Big Picture over the whole window.
pub fn show(app: &mut SteamApp, ui: &mut Ui, actions: &mut Vec<Action>) {
    install_accessibility_reader_retained_pass(ui.ctx());
    publish_accessibility_reader_boundary(
        ui.ctx(), app.state.link, accessibility_reader_output_generation(&app.bigpicture.sys_status),
    );
    // Sample the real view before PIN/account reconciliation or input can
    // dismiss a privacy owner during the first (possibly discarded) pass.
    app.bigpicture.observe_reader_privacy(ui.ctx(), app);
    // App UI can drain newer actor events after App logic's ROOT poll; do not
    // authorize menu input against the earlier state in that same frame.
    if ui.ctx().viewport_id() == egui::ViewportId::ROOT {
        app.bigpicture.power.publish_review_scope(current_power_review_scope(app));
    }
    // An account-generation transition must enter the existing PIN
    // reconciliation path below before a saver may own the frame.
    let saver_pin_scope=system::family_pin::PinSessionScope::new(
        crate::offline_ui::session_owner(&app.state),app.state.launch_epoch);
    if app.bigpicture.pin_session_scope==saver_pin_scope && screen_saver::intercept(app,ui) {
        // Do not let an already-open decoder keep playing under another
        // successful full-frame owner. The saver does not own real power.
        app.bigpicture.startup_movie.leave(ui.ctx());
        dispatch_accessibility_reader(focus::reader::revoke_frame(ui.ctx()));
        return;
    }
    let mut bp = std::mem::take(&mut app.bigpicture);
    let _skin_frame_guard = SteamSkinFrameGuard::enter(false);
    bp.check_clock_jump();
    bp.bind_chat_account_with_notice(app.state.steam_id, actions);
    bp.sync_pin_session_scope(system::family_pin::PinSessionScope::new(
        crate::offline_ui::session_owner(&app.state), app.state.launch_epoch), pin_modal::current_unix_secs());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    bp.poll_resume_pin_lock();
    bp.sync_skin_with_ctx(ui.ctx());
    // The launcher drains account events again between App::logic and App::ui.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    bp.guard_launcher(ui.ctx(), true, &app.state);
    let qa = qa_state::ui_enabled(ui.ctx());
    qa_state::begin_search_frame(qa);
    qa_state::begin_downloads_frame(qa);
    if qa {
        qa_state::retire_downloads_before_frame();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        bp.workshop.qa_frame(true);
        let capture = qa_state::may_capture(&bp);
        qa_cover::begin();
        paint::qa_begin_frame(capture);
        qa_state::begin_explicit_labels(capture);
        let title_id = match bp.stack.last() {
            Some(Page::Game(id)|Page::StoreApp(id)|Page::GameManage(id)) => Some(*id),
            _ => app.state.playing,
        };
        paint::qa_allow_game_title(title_id.filter(|id| *id > 0 && *id < 0x8000_0000).and_then(|id| app.state.app_name(id)));
    }
    let mut speech_settings = bp.settings.ensure_accessibility_loaded().reader_settings();
    speech_settings.enabled &= bp.active && bp.is_steam_skin() && !app.demo && !app.exiting
        && focus::reader::preference_read_known(ui.ctx());
    set_accessibility_reader(ui.ctx(), speech_settings);
    begin_accessibility_reader_pass(ui.ctx(), speech_settings.enabled && !app.demo && !app.exiting);
    // The ROOT viewport can also host in-game Pages. Retire the prior
    // launcher's receipt before settings can consume it on a different host.
    let launcher_night = |bp: &BigPicture, app: &SteamApp| {
        bp.active && !bp.in_game() && bp.playback == Playback::Idle
            && app.state.playing.is_none() && app.state.launching.is_none()
            && !app.demo && !app.exiting && !bp.magnifier_active
    };
    let night_at_start = launcher_night(&bp, app);
    if !night_at_start {
        color_pass::retire_root_night(ui.ctx());
    }
    bp.frame(app, ui, actions);
    bp.observe_reader_privacy(ui.ctx(), app);
    // If a boundary changed while this pass was being built, discard its
    // labels and wait for a fresh retained paint, never relabel old text.
    publish_accessibility_reader_boundary(
        ui.ctx(), app.state.link, accessibility_reader_output_generation(&bp.sys_status),
    );
    // Same-pass setting edits must retire an old queued utterance immediately.
    let mut speech_settings = bp.settings.ensure_accessibility_loaded().reader_settings();
    speech_settings.enabled &= bp.active && bp.is_steam_skin() && !app.demo && !app.exiting
        && focus::reader::preference_read_known(ui.ctx());
    set_accessibility_reader(ui.ctx(), speech_settings);
    if qa {
        qa_state::publish_frame(&bp, app, ui.ctx());
        qa_state::begin_search_frame(false);
        qa_state::begin_downloads_frame(false);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        bp.workshop.qa_frame(false);
        paint::qa_begin_frame(false);
        qa_state::begin_explicit_labels(false);
    }
    if bp.active {
        let plan = bp.active_color_pass_plan(ui.ctx());
        color_pass::paint_root_color_pass(ui.ctx(), &plan, night_at_start && launcher_night(&bp, app));
    }
    if !bp.active {
        color_pass::retire_root_night(ui.ctx());
        if bp.embedded.take().is_some() {
            app.restore_desktop_page();
        }
        screens::with_store(app, actions, |store, _| store.stop_trailer());
    }
    // Keep anything that arrived meanwhile (it's empty unless Guide re-entered).
    bp.queued.append(&mut app.bigpicture.queued);
    app.bigpicture = bp;
}

thread_local! {
    static FRAME_STEAM_SKIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct SteamSkinFrameGuard(bool);

impl SteamSkinFrameGuard {
    fn enter(active: bool) -> Self {
        let prev = FRAME_STEAM_SKIN.with(|cell| cell.replace(active));
        Self(prev)
    }
}

impl Drop for SteamSkinFrameGuard {
    fn drop(&mut self) {
        FRAME_STEAM_SKIN.with(|cell| cell.set(self.0));
    }
}

fn set_frame_steam_skin(active: bool) {
    FRAME_STEAM_SKIN.with(|cell| cell.set(active));
}

/// Single-source-of-truth merger for Decky live accessibility flags combining
/// `app.prefs` and `accessibility.json` (`settings.accessibility_cfg`).
pub(super) fn merged_decky_live_accessibility(
    prefs: &crate::app::Prefs,
    acc: &system::accessibility::AccessibilityConfig,
) -> (bool, bool, u8) {
    let reduced_motion = prefs.bigpicture_instant_menus || acc.reduced_motion;
    // FPS digits have their own overlay colors; they must never disable
    // native launcher geometry/material or a Decky interface theme.
    let high_contrast = acc.high_contrast;
    let prefs_scale_pct = if prefs.bigpicture_scale.is_finite() && prefs.bigpicture_scale > 0.0 {
        (prefs.bigpicture_scale * 100.0).round().clamp(100.0, 150.0) as u8
    } else {
        100_u8
    };
    let acc_scale_pct = system::accessibility::clamp_ui_text_scale_pct(acc.ui_text_scale_pct);
    (reduced_motion, high_contrast, prefs_scale_pct.max(acc_scale_pct))
}

/// Publishes merged `aurora_decky_live_{reduced_motion,high_contrast,scale_pct}`
/// once per frame (invalidating `aurora_decky_live_theme_css` only on delta).
pub(super) fn publish_decky_live_accessibility_keys(
    ctx: &egui::Context,
    prefs: &crate::app::Prefs,
    acc: &system::accessibility::AccessibilityConfig,
) -> (bool, bool, u8) {
    let (rm, hc, scale_pct) = merged_decky_live_accessibility(prefs, acc);
    ctx.data_mut(|d| {
        let rm_key = Id::unique("aurora_decky_live_reduced_motion");
        let hc_key = Id::unique("aurora_decky_live_high_contrast");
        let sc_key = Id::unique("aurora_decky_live_scale_pct");
        let changed = d.get_temp::<bool>(rm_key) != Some(rm)
            || d.get_temp::<bool>(hc_key) != Some(hc)
            || d.get_temp::<u8>(sc_key) != Some(scale_pct);
        d.insert_temp(rm_key, rm);
        d.insert_temp(hc_key, hc);
        d.insert_temp(sc_key, scale_pct);
        if changed {
            let _ = d.remove_temp::<String>(Id::unique("aurora_decky_live_theme_css"));
        }
    });
    (rm, hc, scale_pct)
}

/// What a page is drawn with this frame.
pub struct Frame<'a> {
    pub app: &'a mut SteamApp,
    pub actions: &'a mut Vec<Action>,
    pub t: Theme,
    pub s: f32,
    /// The page's visible area and its padding at the sides.
    pub view: Rect,
    pub pad: f32,
    pub now: f64,
    /// X/Y/LT/RT pressed this frame (each page decides what they do).
    pub x: bool,
    pub y: bool,
    pub lt: bool,
    pub rt: bool,
    /// LB/RB shoulder presses forwarded to the active page when not consumed by global tab switching.
    pub(crate) lb: bool,
    pub(crate) rb: bool,
    /// `☰` Start/Options press forwarded strictly to SteamOS Library (Sort) or Game Detail (Gear Menu).
    pub(crate) start: bool,
    /// Right-stick vertical scroll delta (positive = down) in logical pixels.
    pub stick_scroll: f32,
}

impl Frame<'_> {
    /// Returns `true` when `ActiveSkin::SteamGameMode` is active for this frame.
    /// Zero per-frame allocations; backed by thread-local state synced by `BigPicture::frame()`.
    pub(crate) fn is_steam_skin(&self) -> bool {
        FRAME_STEAM_SKIN.with(std::cell::Cell::get)
    }
}

// The preview/editor share Page::Controller, but only an actual read-only
// layout visit (or its retiring frame) owns this dedicated chrome.
fn controller_view_chrome_scope(page: &Page, steam_active: bool, view: bool) -> bool {
    steam_active && view && matches!(page, Page::Controller(_))
}

#[test]
fn w50_controller_view_chrome_does_not_follow_the_parent_or_template() {
    let page = Page::Controller(42);
    assert!(controller_view_chrome_scope(&page, true, true));
    // Actual view closed/retired; a preview, overview or editor is on the
    // same route but has no actual controller-view witness.
    assert!(!controller_view_chrome_scope(&page, true, false));
    assert!(!controller_view_chrome_scope(&page, false, true));
    for other in [Page::Settings, Page::Game(42), Page::ControllerCalibration(7,42)] {
        assert!(!controller_view_chrome_scope(&other, true, true));
    }
}

impl BigPicture {
    pub(in crate::bigpicture) fn controller_view_chrome_active(&self) -> bool {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let open = screens::controller_view::is_open(self);
        #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
        let open = false;
        controller_view_chrome_scope(&self.page(), self.active && self.is_steam_skin(), open)
    }

    fn controller_view_chrome_frame(&self, ctx: &egui::Context) -> bool {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let retiring = screens::controller_view::transition_frame(self, ctx);
        #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
        let retiring = { let _ = ctx; false };
        self.controller_view_chrome_active()
            || controller_view_chrome_scope(&self.page(), self.active && self.is_steam_skin(), retiring)
    }

    /// Returns `true` when `ActiveSkin::SteamGameMode` is active.
    pub(crate) fn is_steam_skin(&self) -> bool {
        self.skin.active_skin().is_steam_game_mode()
    }

    /// Publish the current skin before painting. A reused viewport may still
    /// carry a legacy skin, but its temporary data cannot change this model.
    pub(crate) fn sync_skin_with_ctx(&mut self, ctx: &egui::Context) {
        let rev = self.skin.change_revision();
        let skin_changed = self.skin_synced_rev.replace(rev).is_some_and(|old| old != rev);
        if skin_changed {
            self.scroll.clear();
            self.bar_hide = 0.0;
        }
        let reduced_motion = paint::is_reduced_motion_ctx(ctx);
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique(steam_skin_switch::ACTIVE_SKIN_CTX_KEY), self.skin.active_skin());
            let rm_key = Id::unique("aurora_decky_live_reduced_motion");
            let hc_key = Id::unique("aurora_decky_live_high_contrast");
            let sc_key = Id::unique("aurora_decky_live_scale_pct");
            let rm_changed = d.get_temp::<bool>(rm_key) != Some(reduced_motion);
            d.insert_temp(rm_key, reduced_motion);
            if d.get_temp::<bool>(hc_key).is_none() {
                d.insert_temp(hc_key, false);
            }
            if d.get_temp::<u8>(sc_key).is_none() {
                d.insert_temp(sc_key, 100_u8);
            }
            if skin_changed || rm_changed {
                let _ = d.remove_temp::<String>(Id::unique("aurora_decky_live_theme_css"));
            }
        });
        self.skin.sync_egui_style(ctx);
        set_frame_steam_skin(self.is_steam_skin());
    }
    fn system_mode_label(&self, demo: bool) -> &'static str {
        ModeLabelsInput::live(self, demo).system_mode()
    }

    fn intro_mode_label(&self, demo: bool) -> &'static str {
        ModeLabelsInput::live(self, demo).intro_label()
    }

    fn deck_mode(&self) -> bool {
        self.system.is_steam_deck() || self.deck_preview
    }

    fn controllers_connected(&mut self, count: usize) {
        if count > 0 {
            self.device = Device::Pad;
        }
        self.pads = count;
    }

    /// The first ROOT logic pass reads the existing persisted view preference
    /// before any viewport/UI scale calculation, without modifying text scale T.
    pub(crate) fn initialize_root_view_scale(&mut self, prefs: &mut crate::app::Prefs) {
        #[cfg(not(test))]
        self.apply_initial_root_view_scale(prefs, system::display_ergonomics::read_view_scale_preference);
        #[cfg(test)]
        self.apply_initial_root_view_scale(prefs, |manual| {
            system::display_ergonomics::ViewScalePreference::from_manual(manual)
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid fixture view scale"))
        });
    }

    fn apply_initial_root_view_scale(
        &mut self, prefs: &mut crate::app::Prefs,
        read: impl FnOnce(f32) -> std::io::Result<system::display_ergonomics::ViewScalePreference>,
    ) -> bool {
        if std::mem::replace(&mut self.root_view_scale_initialized, true) {
            return false;
        }
        // Invalid/corrupt read never overwrites the live/manual legacy preference.
        let Ok(mode) = read(prefs.bigpicture_scale) else { return false; };
        prefs.bigpicture_scale = mode.effective_multiplier();
        true
    }

    pub(crate) fn compute_scale(&self, ctx: &egui::Context, screen: Rect, user: f32) -> f32 {
        picture_scale(screen, ctx.pixels_per_point(), layout_zoom(ctx), self.system.display_ppi(), user, self.deck_mode())
    }

    fn root_view_scale_paint(
        &mut self, screen: Rect, pixels_per_point: f32, zoom: f32,
        ppi: Option<f32>, legacy: f32,
    ) -> RootViewScalePaint {
        use system::display_ergonomics::{ViewScalePreference, view_scale_preference};

        let committed = view_scale_preference(self.settings.ensure_accessibility_loaded(), legacy);
        // As in loaded_view_scale_multiplier, Auto's 1.0 is a neutral input
        // to the DPI pipeline, not the effective page scale.
        let multiplier = committed.map_or(legacy, ViewScalePreference::effective_multiplier);
        let picture = picture_scale(screen, pixels_per_point, zoom, ppi, multiplier, self.deck_mode());
        RootViewScalePaint {
            committed,
            picture,
            page: self.launcher_page_scale(picture),
            pixels_per_point,
            valid_screen: screen.width().is_finite() && screen.width() > 0.0
                && screen.height().is_finite() && screen.height() > 0.0,
        }
    }

    // Diagnostic eligibility snapshot at a real launcher drawing callsite.
    // Mirrors the unified `SteamHeaderGroup` chrome gate and the material admission
    // gate without claiming either painter/GL callback actually submitted.
    pub(crate) fn tb0c_qam_gate_snapshot(&self, ctx: &egui::Context, interface_high_contrast: bool) -> (bool, bool) {
        let launcher_material = self.quick_access.is_some() && quick_access::is_steam_skin(ctx)
            && !self.in_game() && !interface_high_contrast;
        let chrome_route = steam_ui::chrome::SteamHeaderGroup::for_route(&self.page())
            != steam_ui::chrome::SteamHeaderGroup::Hidden;
        let native_qam = self.is_steam_skin() && !self.in_game() && !interface_high_contrast
            && ctx.viewport_id() == egui::ViewportId::ROOT
            && chrome_route
            && self.quick_access.is_some()
            && self.menu.is_none() && self.library_filter_drawer.is_none() && self.game_gear_menu.is_none()
            && !self.cloud_conflict.is_open() && !self.activate_product.is_open()
            && !self.pin_modal_open() && !self.is_lock_screen_active()
            && !self.osk_open() && !self.launch_dialog && !self.guide_chord_sheet
            && self.shortcut_picker.is_none() && !settings::settings_dropdown_visible(self);
        (native_qam, launcher_material)
    }

    fn is_steam_home_page(&self) -> bool {
        self.is_steam_skin() && !self.in_game() && self.page() == Page::Tab(Tab::Home)
    }

    // The Home reference uses 60 px for the same 40-point footer that previously
    // measured 72 px. Apply that ratio after picture_scale without changing the
    // user's setting, the desktop zoom classification, or other pages/skins.
    fn launcher_page_scale(&self, picture_scale: f32) -> f32 {
        if self.is_steam_home_page() {
            picture_scale * (5.0 / 6.0)
        } else {
            picture_scale
        }
    }

    fn consume_steam_home_back(&mut self) -> bool {
        if !self.is_steam_home_page() {
            return false;
        }
        // Only a painted navigation model can identify the real first item.
        let first = self.steam_home_navigation.first_focus.or_else(||
            (self.steam_home_navigation.footer(&self.focus) == steam_ui::home::HomeFooter::LowerTabs).then(top_search_id));
        if let Some(first) = first {
            *self.scroller("page") = Scroller::default();
            *self.scroller("steam-home-carousel") = Scroller::default();
            self.focus.current = Some(first);
            self.focus.by_pointer = false;
        }
        true
    }

    fn gap6_keyboard_edge(&mut self) {
        self.device = Device::Keyboard;
        self.gap6_keyboard_active = true;
    }

    fn gap6_keyboard_hints(&self, pref: ButtonHintMode) -> bool {
        self.device == Device::Keyboard && match pref {
            ButtonHintMode::Controller => false,
            ButtonHintMode::Keyboard => true,
            // Auto normally remains gamepad-first on Odin. Only a real contextual F-key
            // selects this rail, never attaching a keyboard, a timer, or a pointer click.
            ButtonHintMode::Auto => self.gap6_keyboard_active,
        }
    }

    pub(crate) fn effective_pad_mode(&self, pref: ButtonHintMode) -> bool {
        if self.is_steam_skin() {
            return steam_ui::glyphs::effective_steam_pad_mode(
                pref,
                self.deck_mode(),
                self.pads,
                self.device,
                is_odin_session_env(std::env::var_os("AURORA_ODIN_SESSION").as_deref()),
            );
        }
        match pref {
            ButtonHintMode::Controller => true,
            ButtonHintMode::Keyboard => false,
            ButtonHintMode::Auto => self.deck_mode() || self.device == Device::Pad,
        }
    }

    fn handle_shoulder_tab_switch(&mut self, delta: isize, now: f64) -> bool {
        if self.is_steam_skin() {
            return false;
        }
        let len = TABS.len() as isize;
        let next = (self.tab.index() as isize + delta).rem_euclid(len) as usize;
        self.switch_tab(TABS[next], now, true);
        true
    }

    /// Routes `Press::Lb` (`delta = -1`) / `Press::Rb` (`delta = 1`).
    /// Returns `(switched_global_tab, forward_to_page)`.
    fn route_shoulder_press(&mut self, delta: isize, now: f64) -> (bool, bool) {
        #[cfg(target_os = "linux")]
        if matches!(self.stack.last(), Some(Page::Media(_))) {
            // Media shoulders never leave the page behind a modal (in either skin).
            return (false, self.menu.is_none() && self.quick_access.is_none() &&
                self.game_gear_menu.is_none() && self.library_filter_drawer.is_none() &&
                !self.cloud_conflict.is_open() && !self.activate_product.is_open() &&
                !self.pin_modal_open() && !self.osk_open() && !self.launch_dialog &&
                self.shortcut_picker.is_none() && self.media.can_switch_tabs());
        }
        if self.handle_shoulder_tab_switch(delta, now) {
            (true, false)
        } else {
            (false, true)
        }
    }

    /// Returns `true` when `Press::Start` (`☰` Menu/Options) should be routed into `Frame::start`
    /// instead of opening the Left Main Menu (SteamOS non-in-game Home, Library, Hidden Games and Game Detail;
    /// `Press::Guide` always opens the Left Main Menu and `AuroraDefault` is untouched).
    pub(crate) fn should_route_start_to_page(&self, page: &Page) -> bool {
        self.is_steam_skin()
            && !self.in_game()
            && self.menu.is_none()
            && self.quick_access.is_none()
            && self.game_gear_menu.is_none()
            && self.library_filter_drawer.is_none()
            && !self.cloud_conflict.is_open()
            && !self.activate_product.is_open()
            && !self.pin_modal_open()
            && !self.osk_open()
            && !self.launch_dialog
            && match page {
                Page::Tab(Tab::Home | Tab::Downloads) => true,
                Page::Tab(Tab::Library) | Page::HiddenGames(_) => self.shortcut_picker.is_none(),
                Page::Game(_) => true,
                _ => false,
            }
    }

    /// Storage shortcuts are independent of the Start/Options route. The
    /// selected rail is only a pre-input route; C12 must still certify the
    /// actual current-pass, fully visible copy before opening a review.
    fn storage_shortcut_page(&self) -> bool {
        self.is_steam_skin() && !self.in_game() && self.settings_rail_visible(&[settings::STORAGE])
    }

    fn storage_shortcut_input_scope(&self, ctx: &egui::Context) -> bool {
        self.storage_shortcut_page() && self.w21_settings_body_confirm_scope()
            && self.menu.is_none() && self.quick_access.is_none()
            && self.game_gear_menu.is_none() && self.library_filter_drawer.is_none()
            && !self.cloud_conflict.is_open() && !self.activate_product.is_open()
            && !self.pin_modal_open() && !self.launch_dialog && !self.launch_modal_owns_input()
            && self.shortcut_picker.is_none() && !steam_ui::chrome::footer_cover_owns_input(self, ctx)
            && handoff::focused(ctx)
    }

    fn storage_shortcut_batch(presses: &mut Vec<(Press, bool)>, allowed: bool) {
        // Mixed keys, direction, A, another layer or duplicate edges cannot
        // choose or approve a destructive review. Preserve ordinary navigation.
        let sole = allowed && presses.len() == 1
            && matches!(presses[0].0, Press::X | Press::Y);
        if !sole {
            presses.retain(|(p, _)| !matches!(p, Press::X | Press::Y));
        }
    }

    fn storage_shortcut_cue_once(ctx: &egui::Context, accepted: bool) -> bool {
        if !accepted || ctx.will_discard() { return false; }
        let key = Id::unique("w32-storage-review-accepted-sound");
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| {
            if d.get_temp::<u64>(key) == Some(frame) { return false; }
            d.insert_temp(key, frame);
            true
        })
    }

    /// Steam's shortcuts are page-local, not aliases for global controller buttons.
    /// F9 in Library is resolved against the visible card model by the Library renderer.
    fn footer_bindings(page: &Page) -> &'static [(egui::Key, Press)] {
        use egui::Key;
        match page {
            Page::Tab(Tab::Home) => &[(Key::F3, Press::Guide), (Key::F9, Press::Start)],
            Page::Tab(Tab::Library) => &[(Key::F3, Press::X), (Key::F4, Press::Start)],
            Page::Game(_) | Page::HiddenGames(_) => &[(Key::F9, Press::Start)],
            _ => &[],
        }
    }

    /// The Steam Search/Chat keyboard legend and dispatch use the same page actions.
    /// Keep these out of the global keyboard map, where X/Y must remain text.
    fn editor_footer_bindings(page: &Page) -> &'static [(egui::Key, &'static str, Press)] {
        use egui::Key;
        match page {
            Page::Search => &[(Key::F3, "F3", Press::X)],
            Page::Chat(_) => &[(Key::F3, "F3", Press::X), (Key::F4, "F4", Press::Y)],
            _ => &[],
        }
    }

    fn observe_editor_footer_ime(&mut self, ctx: &egui::Context) -> bool {
        let state = &mut self.editor_footer_ime;
        if state.visit != self.page_focus_epoch {
            *state = EditorFooterIme { visit: self.page_focus_epoch, ..Default::default() };
        }
        let frame = ctx.cumulative_frame_nr();
        ctx.input(|input| {
            if !input.raw.focused {
                state.composing = false;
            }
            for event in &input.events {
                match event {
                    egui::Event::WindowFocused(false) => state.composing = false,
                    egui::Event::Ime(ime) => {
                        state.event_frame = Some(frame);
                        match ime {
                            egui::ImeEvent::Preedit { text, .. } => state.composing = !text.is_empty(),
                            egui::ImeEvent::DeleteSurrounding { .. } => {}
                            _ => state.composing = false,
                        }
                    }
                    _ => {}
                }
            }
        });
        // Preserve outstanding platform preedit between frames, and don't let
        // a function key double as a launcher action on the commit/cancel frame.
        state.composing || state.event_frame == Some(frame) || self.osk.composing()
    }

    // Share only the edit boundary, never composition or clipboard text.
    fn native_search_replacement_frame(ctx: &egui::Context, visit: u64) -> bool {
        let key = Id::unique("bp-native-search-ime-input");
        ctx.data(|d| d.get_temp::<(u64, u64, bool)>(key)) == Some((visit, ctx.cumulative_frame_nr(), true))
    }

    fn reserve_native_search_ime_input(ctx: &egui::Context, visit: u64, was_composing: bool) {
        use egui::{Event, ImeEvent, Key};
        let key = Id::unique("bp-native-search-ime-input");
        let frame = ctx.cumulative_frame_nr();
        let earlier = ctx.data(|d| d.get_temp::<(u64, u64, bool)>(key))
            .filter(|&(old_visit, old_frame, _)| old_visit == visit && old_frame == frame);
        let replay = earlier.is_some_and(|(_, _, replacement)| replacement);
        let replacement = ctx.input_mut(|input| {
            let active = earlier.is_some() || was_composing || input.events.iter().any(|event| match event {
                Event::Ime(ImeEvent::Preedit { text, .. } | ImeEvent::Commit(text)) => !text.is_empty(),
                Event::Ime(ImeEvent::DeleteSurrounding { .. }) => true,
                _ => false,
            });
            if !active {
                return None;
            }
            let replacement = !replay && input.events.iter().any(|event|
                matches!(event, Event::Paste(_) | Event::Cut));
            input.events.retain(|event| match event {
                // A literal echo is not a second committed edit. Leave the
                // actual IME events for Search and explicit paste/cut for its
                // original physical editor, once for the physical frame.
                Event::Text(_) => false,
                Event::Paste(_) | Event::Cut => !replay,
                Event::Key { key: Key::Enter | Key::Escape | Key::Space | Key::Backspace | Key::Delete
                    | Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown | Key::Home | Key::End,
                    .. } => false,
                _ => true,
            });
            Some(replacement || replay)
        });
        if let Some(replacement) = replacement {
            ctx.data_mut(|d| d.insert_temp(key, (visit, frame, replacement)));
        }
    }

    fn take_editor_footer_presses(
        &self,
        ctx: &egui::Context,
        page: &Page,
        visit: u64,
        ime_fenced: bool,
    ) -> (bool, bool) {
        let bindings = Self::editor_footer_bindings(page);
        if bindings.is_empty() || ime_fenced || self.osk.composing()
            || !self.is_steam_skin() || self.in_game() || !self.active
            || !self.page_focus_frame_current(page, visit) || self.chat_input_blocked
            || !handoff::focused(ctx) || ctx.egui_wants_keyboard_input()
            || self.focus_arbitrator.active_layer() != focus_arbitrator::ForegroundLayer::LauncherBase
            || self.menu.is_some() || self.quick_access.is_some() || self.game_gear_menu.is_some()
            || self.library_filter_drawer.is_some() || settings::settings_dropdown_visible(self)
            || self.cloud_conflict.is_open() || self.activate_product.is_open() || self.pin_modal_open()
            || self.launch_dialog || self.shortcut_picker.is_some()
            || steam_ui::chrome::footer_cover_owns_input(self, ctx)
            || steam_ui::game_menus::private_beta_input_fenced(ctx)
            || settings::quick_chat_host::fenced(ctx)
        {
            return (false, false);
        }
        if let Page::Chat(target) = page
            && ctx.data(|d| d.get_temp::<Option<String>>(Id::unique(("bp-chat-pending-url", *target))))
                .flatten().is_some()
        {
            return (false, false);
        }
        let (mut x, mut y) = (false, false);
        for &(key, _, press) in bindings {
            if input::take_footer_key(ctx, key) {
                match press {
                    Press::X => x = true,
                    Press::Y => y = true,
                    _ => {}
                }
            }
        }
        (x, y)
    }

    pub(crate) fn ensure_fullscreen(&mut self, ctx: &egui::Context, now: f64) {
        if self.in_game() {
            return;
        }
        if !self.fullscreen_sent {
            self.fullscreen_sent = true;
            if self.entered_at == 0.0 {
                self.entered_at = now;
            }
        }
        let mut toggle_fullscreen = false;
        ctx.input_mut(|i| i.events.retain(|event| {
            if let egui::Event::Key { key: egui::Key::F11, pressed, repeat, modifiers, .. } = event
                && *modifiers == egui::Modifiers::NONE
            {
                toggle_fullscreen |= *pressed && !*repeat;
                false
            } else {
                true
            }
        }));
        if toggle_fullscreen {
            self.toggle_fullscreen(ctx);
        }
        // A second fullscreen request on Sway or standalone KWin revokes the
        // game's fullscreen state and breaks direct scanout. Only request once.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.windowed && std::env::var_os("AURORA_ODIN_SESSION").is_some() {
            if ctx.input(|i| i.viewport().fullscreen) == Some(true) && !self.fullscreen_asked.is_finite() {
                self.fullscreen_asked = now;
            }
            if self.fullscreen_asked.is_finite()
                && quick_access::chord_bridge::should_suppress_repeat_fullscreen(
                    std::env::var_os(quick_access::chord_bridge::SWAY_PID_ENV).as_deref(),
                    std::env::var_os(quick_access::chord_bridge::COMPOSITOR_ENV).as_deref(),
                    ctx.input(|i| i.viewport().focused.unwrap_or(i.raw.focused)),
                )
            {
                return;
            }
        }
        // Fullscreen, and again if something resized the window meanwhile
        // (signing in sets the normal window size). Cap retries (`P-P2-3`) so a
        // WM that refuses fullscreen never spins an infinite 500 ms repaint loop.
        const MAX_FULLSCREEN_RETRIES: u8 = 4;
        if !self.windowed && ctx.input(|i| i.viewport().fullscreen) != Some(true) {
            if self.fullscreen_retries < MAX_FULLSCREEN_RETRIES {
                if now - self.fullscreen_asked > 0.5 {
                    self.fullscreen_asked = now;
                    self.fullscreen_retries = self.fullscreen_retries.saturating_add(1);
                    if ctx.input(|i| i.viewport().maximized) == Some(true) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
                    }
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Fullscreen(true));
                }
                if self.fullscreen_retries < MAX_FULLSCREEN_RETRIES {
                    ctx.request_repaint_after(std::time::Duration::from_millis(500));
                }
            }
        } else {
            self.fullscreen_retries = 0;
        }
    }

    pub(crate) fn drain_pad_and_keys(&mut self, ctx: &egui::Context, typing: bool) -> Vec<(Press, bool)> {
        let keys = input::keyboard(ctx, typing);
        self.drain_presses(keys, ctx.input(|i| i.time))
    }

    fn drain_presses(&mut self, keys: Vec<Press>, now: f64) -> Vec<(Press, bool)> {
        let mut presses: Vec<_> = keys.into_iter().map(|p| (p, true)).collect();
        presses.extend(self.queued.drain(..).map(|p| (p, false)));
        if let Some(&(_, keyboard)) = presses.last() {
            if !keyboard { self.gap6_keyboard_active = false; }
            self.device = if keyboard { Device::Keyboard } else { Device::Pad };
        }
        presses.extend(self.pointer_hint.take().map(|press| (press, false)));
        if let Some(&(press, _)) = presses.last() {
            self.flash = Some((press, now));
        }
        presses
    }

    fn nav_sound_policy(&self, app: &SteamApp) -> nav_sound::PlaybackPolicy {
        nav_sound::PlaybackPolicy {
            ui_nav_sounds: app.prefs.ui_nav_sounds,
            do_not_disturb: app.prefs.do_not_disturb,
            system_muted: self.sys_status.volume_muted,
            volume_percent: self.sys_status.volume_percent,
        }
    }

    /// Give the embedded widget tree native egui edges, not launcher focus or D-pad scrolling.
    fn bridge_family_controls(&mut self, ctx: &egui::Context, presses: &mut Vec<(Press, bool)>, now: f64, editing: bool) {
        use egui::{Key, Modifiers};
        let submodal = ctx.data(|d| d.get_temp::<bool>(Id::unique("bp_family_submodal_open"))).unwrap_or(false);
        let back = presses.iter().any(|&(p, keyboard)| !keyboard && p == Press::B);
        // A native library search is the only family editor that acquires
        // this exact response ID. Other editors keep their prior behavior.
        let frame = ctx.cumulative_frame_nr();
        let marker_key = Id::unique("bp_family_library_search_focus");
        let hold_key = Id::unique("bp_family_search_escape_hold");
        let consumed_key = Id::unique("bp_family_search_cancel_frame");
        let (raw_escape, escape_down, ime_edge) = ctx.input(|i| (
            i.raw.events.iter().any(|e| matches!(e,
                egui::Event::Key { key: Key::Escape, pressed: true, modifiers, .. } if !modifiers.any())),
            i.key_down(Key::Escape),
            i.raw.events.iter().any(|e| matches!(e, egui::Event::Ime(_))),
        ));
        let held_escape = ctx.data(|d| d.get_temp::<bool>(hold_key)).unwrap_or(false);
        if !escape_down && !raw_escape {
            ctx.data_mut(|d| d.remove::<bool>(hold_key));
        }
        let family_page = matches!(self.page(), Page::Embedded(name, _) if name == "bp-family-management");
        let search = ctx.data(|d| d.get_temp::<(Id, u64, bool)>(marker_key))
            .filter(|(id, painted, _)| family_page && *painted <= frame && frame - *painted <= 1
                && (editing && ctx.memory(|m| m.has_focus(*id))
                    // egui may surrender native focus on raw Escape before
                    // the bridge sees the converted B. The just-painted
                    // exact owner proves that Escape, not a later pad B.
                    || raw_escape && ctx.memory(|m| m.focused().is_none())));
        let already_consumed = ctx.data(|d| d.get_temp::<u64>(consumed_key)) == Some(frame);
        if back && !submodal && family_page
            && (search.is_some() || held_escape && raw_escape || already_consumed)
        {
            self.modal_keys.clear();
            presses.retain(|(p, _)| !matches!(p, Press::A | Press::B | Press::Move(_)));
            if let Some((field, _, composing)) = search {
                // The compositor owns an active preedit and its commit/cancel
                // frame. Consume the launcher edge, never discard composition
                // or queue an Escape that could target another field later.
                if !composing && !ime_edge && !self.osk.composing() {
                    ctx.memory_mut(|m| m.surrender_focus(field));
                    ctx.data_mut(|d| {
                        d.remove::<(Id, u64, bool)>(marker_key);
                        d.remove::<bool>(Id::unique("bp_family_text_editing"));
                    });
                }
            }
            ctx.data_mut(|d| {
                d.insert_temp(consumed_key, frame);
                if raw_escape { d.insert_temp(hold_key, true); }
            });
            ctx.request_repaint();
            return;
        }
        // Cancel wins a simultaneous Enter+B, and never leaves a delayed activation behind.
        if back && (!editing || submodal) {
            self.modal_keys.clear();
            presses.retain(|(p, _)| !matches!(p, Press::A | Press::B | Press::Move(_)));
            if submodal { self.modal_keys.push((Key::Escape, Modifiers::NONE)); }
            else { self.back(now); }
        } else {
            presses.retain(|&(press, keyboard)| {
                if keyboard { return true; }
                let key = match press {
                    Press::Move(Dir::Left | Dir::Up) => (Key::Tab, Modifiers::SHIFT),
                    Press::Move(Dir::Right | Dir::Down) => (Key::Tab, Modifiers::NONE),
                    Press::A => (Key::Enter, Modifiers::NONE),
                    Press::B if editing => return false,
                    _ => return true,
                };
                if !editing { self.modal_keys.push(key); }
                false
            });
        }
        if !self.modal_keys.is_empty() { ctx.request_repaint(); }
    }

    /// Consume only the sealed RunningMenu achievement visit's navigation.
    /// Other Embedded pages retain the generic wheel/focus/input path.
    fn capture_running_achievement(&mut self,ctx:&egui::Context,app:&crate::app::SteamApp,
        presses:&mut Vec<(Press,bool)>,covered:bool,now:f64,scale:f32)->Option<nav_sound::Cue>{
        let key=achievement_visit_key(ctx);let frame=ctx.cumulative_frame_nr();
        let Some(mut visit)=ctx.data(|d|d.get_temp::<RunningAchievementVisit>(key))else{return None;};
        if !visit.origin.page_current(self,ctx){
            ctx.data_mut(|d|d.remove::<RunningAchievementVisit>(key));return None;
        }
        let current=visit.origin.identity_current(&app.state,ctx) && !app.demo && !app.exiting;
        visit.confirm=None;visit.clear_friend=false;visit.input_frame=frame;
        visit.input_enabled=current && !covered && self.active && handoff::focused(ctx)
            && ctx.current_pass_index()==0 && !ctx.will_discard() && !self.chat_input_blocked
            && !self.is_lock_screen_active() && app.overlay.ingame.is_none();
        if covered{
            visit.visible.clear();visit.painted=None;visit.focused=None;visit.compare_open=false;
            ctx.data_mut(|d|d.insert_temp(key,visit));return None; // drawer/modal still owns its own input
        }
        if !current{
            ctx.data_mut(|d|d.remove::<RunningAchievementVisit>(key));
            presses.clear();self.back(now);ctx.request_repaint();return None;
        }
        let reserved=|p:Press|matches!(p,Press::Move(_)|Press::A|Press::B|Press::Scroll(_)
            |Press::X|Press::Y|Press::Lb|Press::Rb|Press::Lt|Press::Rt|Press::L3|Press::R3|Press::Select|Press::ToggleOsk);
        let edges:Vec<_>=presses.iter().filter(|(p,_)|reserved(*p)).map(|(p,_)|*p).collect();
        let other=presses.iter().any(|(p,_)|!reserved(*p));
        presses.retain(|(p,_)|!reserved(*p));
        let stable=visit.input_enabled && visit.painted.is_some_and(|old|old.wrapping_add(1)==frame)
            && !ctx.input(|i|i.pointer.any_down()||i.pointer.any_pressed()||i.pointer.any_released());
        let mut cue=None;
        if !visit.input_enabled{
            visit.visible.clear();visit.painted=None;visit.focused=None;visit.compare_open=false;
        }else if stable && !other{
            if edges.contains(&Press::B){
                if visit.compare_open{
                    visit.compare_open=false;visit.focused=Some(RunningAchievementControl::Compare);
                    visit.visible.clear();visit.painted=None;cue=Some(nav_sound::Cue::Back);
                }else if visit.friend.is_some(){
                    visit.clear_friend=true;
                }else{
                    ctx.data_mut(|d|d.remove::<RunningAchievementVisit>(key));
                    presses.clear();visit.origin.restore(self,ctx,&app.state,now);
                    return Some(nav_sound::Cue::Back);
                }
            }else if let [Press::Move(dir)]=edges.as_slice(){
                if let Some(next)=achievement_direction(&visit.visible,visit.focused,*dir){
                    if visit.focused!=Some(next){visit.focused=Some(next);cue=Some(nav_sound::Cue::FocusMove);}
                }else if matches!(dir,Dir::Up|Dir::Down){
                    self.wheel+=if *dir==Dir::Up{120.0*scale}else{-120.0*scale};
                }
            }else if edges.as_slice()==[Press::A]{
                visit.confirm=visit.visible.iter().find(|(c,_)|Some(*c)==visit.focused).copied();
            }else if let [Press::Scroll(delta)]=edges.as_slice(){
                self.wheel-=*delta as f32*110.0*scale;
            }
        }
        if !edges.is_empty(){ctx.request_repaint();}
        ctx.data_mut(|d|d.insert_temp(key,visit));cue
    }

    fn publish_running_achievement_frame(&self,ctx:&egui::Context,app:&crate::app::SteamApp,visible:bool){
        let key=achievement_frame_key(ctx);let visit_key=achievement_visit_key(ctx);
        let visit=ctx.data(|d|d.get_temp::<RunningAchievementVisit>(visit_key));
        let publish=visit.filter(|v|v.origin.page_current(self,ctx)).map(|v|{
            let frame=ctx.cumulative_frame_nr();
            let allowed=visible && v.input_enabled && v.input_frame==frame && v.origin.identity_current(&app.state,ctx);
            RunningAchievementFrame{origin:v.origin,frame,allowed,fresh:v.fresh,compare_open:v.compare_open,
                friend:v.friend,focused:v.focused,confirm:allowed.then_some(v.confirm).flatten(),clear_friend:allowed&&v.clear_friend,
                visible:vec![],seen:false,changed:false,accepted:false,accepted_back:false,action_taken:false}
        });
        ctx.data_mut(|d|{
            d.remove::<RunningAchievementFrame>(key);
            if let Some(frame)=publish{d.insert_temp(key,frame);}
        });
    }
    fn finish_running_achievement_frame(&self,ctx:&egui::Context)->Option<nav_sound::Cue>{
        let frame_key=achievement_frame_key(ctx);let visit_key=achievement_visit_key(ctx);
        let (f,visit)=ctx.data_mut(|d|{
            let f=d.get_temp::<RunningAchievementFrame>(frame_key);d.remove::<RunningAchievementFrame>(frame_key);
            (f,d.get_temp::<RunningAchievementVisit>(visit_key))
        });
        let mut visit=visit?;
        let f=f.filter(|f|f.origin==visit.origin && f.frame==ctx.cumulative_frame_nr())?;
        if !visit.origin.page_current(self,ctx){
            ctx.data_mut(|d|d.remove::<RunningAchievementVisit>(visit_key));return None;
        }
        let cue=if f.allowed && f.seen && ctx.current_pass_index()==0 && !ctx.will_discard(){
            visit.fresh=false;visit.friend=f.friend;visit.compare_open=f.compare_open;
            visit.visible=if f.changed{vec![]}else{f.visible};
            visit.focused=f.focused.filter(|id|f.changed || visit.visible.iter().any(|(c,_)|c==id))
                .or_else(||visit.visible.first().map(|(c,_)|*c));
            visit.painted=(!f.changed).then_some(f.frame);
            if f.accepted_back{Some(nav_sound::Cue::Back)}else if f.accepted{Some(nav_sound::Cue::Confirm)}else{None}
        }else{
            visit.visible.clear();visit.painted=None;visit.focused=None;None
        };
        ctx.data_mut(|d|d.insert_temp(visit_key,visit));cue
    }

    fn launcher_achievement_scope(&self,state:&client::State)->Option<LauncherAchievementScope>{
        let (app,friend)=launcher_achievement_page(&self.page())?;
        let scope=LauncherAchievementScope{owner:crate::offline_ui::session_owner(state)?,
            login:state.launch_epoch,app,friend,visit:self.page_focus_epoch,online:state.online()};
        (scope.page_current(self)&&scope.identity_current(state)).then_some(scope)
    }
    fn capture_launcher_achievement(&mut self,ctx:&egui::Context,app:&crate::app::SteamApp,
        presses:&mut Vec<(Press,bool)>,covered:bool,now:f64,scale:f32)->Option<nav_sound::Cue>{
        let key=launcher_achievement_key(ctx,"visit");let result_key=launcher_achievement_key(ctx,"result");let frame=ctx.cumulative_frame_nr();
        let running_key=achievement_visit_key(ctx);
        let running=ctx.data(|d|d.get_temp::<RunningAchievementVisit>(running_key));
        let scope=(!app.demo&&!app.exiting&&running.is_none()).then(||self.launcher_achievement_scope(&app.state)).flatten();
        let Some(scope)=scope else{
            ctx.data_mut(|d|{d.remove::<LauncherAchievementVisit>(key);d.remove::<LauncherAchievementSearchResult>(result_key);});
            self.launcher_achievement_edit=None;
            return None;
        };
        let old=ctx.data(|d|d.get_temp::<LauncherAchievementVisit>(key));
        if old.as_ref().is_none_or(|v|v.scope!=scope){
            ctx.data_mut(|d|{d.remove::<LauncherAchievementSearchResult>(result_key);});
        }
        let mut v=old.filter(|v|v.scope==scope)
            .unwrap_or(LauncherAchievementVisit{scope,visible:vec![],focused:None,painted:None,
                input_frame:0,scroll:0.0,enabled:false,confirm:None,contact:None,compare_open:false,editing:false,cancel_search:false});
        v.confirm=None;v.cancel_search=false;v.input_frame=frame;v.scroll=0.0;
        v.enabled=!covered && self.launcher_achievement_edit.is_none() && handoff::focused(ctx)
            && ctx.current_pass_index()==0 && !ctx.will_discard() && !self.chat_input_blocked
            && !self.is_lock_screen_active() && app.overlay.ingame.is_none();
        if covered || self.launcher_achievement_edit.is_some(){
            v.visible.clear();v.painted=None;v.contact=None;
            ctx.data_mut(|d|d.insert_temp(key,v));return None;
        }
        let reserved=|p:Press|matches!(p,Press::Move(_)|Press::A|Press::B|Press::Scroll(_)
            |Press::X|Press::Y|Press::Lb|Press::Rb|Press::Lt|Press::Rt|Press::L3|Press::R3|Press::Select|Press::ToggleOsk);
        let edges:Vec<_>=presses.iter().filter(|(p,_)|reserved(*p)).map(|(p,_)|*p).collect();
        let other=presses.iter().any(|(p,_)|!reserved(*p));
        presses.retain(|(p,_)|!reserved(*p));
        let stable=v.enabled && v.painted.is_some_and(|old|old.checked_add(1)==Some(frame))
            && !ctx.input(|i|i.pointer.any_down()||i.pointer.any_pressed()||i.pointer.any_released());
        let mut cue=None;
        if !v.enabled {v.visible.clear();v.painted=None;v.focused=None;v.contact=None;}
        else if stable && !other {
            if edges.contains(&Press::B){
                if v.compare_open{v.compare_open=false;v.focused=Some(LauncherAchievementControl::Compare);
                    v.visible.clear();v.painted=None;cue=Some(nav_sound::Cue::Back);}
                else if v.editing{v.cancel_search=true;v.confirm=None;v.focused=Some(LauncherAchievementControl::Search);}
                else {ctx.data_mut(|d|{d.remove::<LauncherAchievementVisit>(key);});
                    presses.clear();self.back(now);ctx.request_repaint();return Some(nav_sound::Cue::Back);}
            }else if let [Press::Move(dir)]=edges.as_slice(){
                cue = v.navigate(*dir, scale);
            }else if edges.as_slice()==[Press::A] || (edges.as_slice()==[Press::ToggleOsk] && v.focused==Some(LauncherAchievementControl::Search)){
                v.confirm=v.visible.iter().find(|(c,_)|Some(*c)==v.focused).copied();
            }else if let [Press::Scroll(delta)]=edges.as_slice(){v.scroll = -(*delta as f32) * 110.0 * scale;}
        }
        if !edges.is_empty(){ctx.request_repaint();}
        ctx.data_mut(|d|d.insert_temp(key,v));cue
    }
    fn publish_launcher_achievement_frame(&self,ctx:&egui::Context,app:&crate::app::SteamApp,visible:bool){
        let key=launcher_achievement_key(ctx,"frame");let vk=launcher_achievement_key(ctx,"visit");
        let visit=ctx.data(|d|d.get_temp::<LauncherAchievementVisit>(vk));
        let current=self.launcher_achievement_scope(&app.state);
        let frame=ctx.cumulative_frame_nr();
        let publish=visit.filter(|v|Some(v.scope)==current).map(|mut v|{
            let allowed=visible&&v.enabled&&v.input_frame==frame&&!app.demo&&!app.exiting;
            let prior_visible=std::mem::take(&mut v.visible);let prior_painted=v.painted;
            LauncherAchievementFrame{visit:v,frame,allowed,seen:false,prior_visible,prior_painted,changed:false,action_taken:false,accepted_pad:None,open_search:None}
        });
        ctx.data_mut(|d|{d.remove::<LauncherAchievementFrame>(key);if let Some(f)=publish{d.insert_temp(key,f);}});
    }
    fn finish_launcher_achievement_frame(&mut self,ctx:&egui::Context,state:&client::State)->Option<nav_sound::Cue>{
        let key=launcher_achievement_key(ctx,"frame");let vk=launcher_achievement_key(ctx,"visit");
        let f=ctx.data_mut(|d|{let f=d.get_temp::<LauncherAchievementFrame>(key);d.remove::<LauncherAchievementFrame>(key);f})?;
        let mut v=f.visit;
        if self.launcher_achievement_scope(state)!=Some(v.scope)||f.frame!=ctx.cumulative_frame_nr(){
            ctx.data_mut(|d|{d.remove::<LauncherAchievementVisit>(vk);});return None;
        }
        if f.allowed&&f.seen&&ctx.current_pass_index()==0&&!ctx.will_discard(){
            if let Some(text)=f.open_search{
                self.launcher_achievement_edit=Some(LauncherAchievementEdit{scope:v.scope,text});
                self.osk.reset_focus();
                self.apply_focus_event(focus_arbitrator::FocusEvent::OpenOsk);
                v.focused=Some(LauncherAchievementControl::Search);
                v.editing=false;v.visible.clear();v.painted=None;
                ctx.request_repaint();
            }else{
                if f.changed{v.visible.clear();}
                v.focused=v.focused.filter(|c|f.changed||v.visible.iter().any(|(k,_)|k==c))
                    .or_else(||v.visible.first().map(|(c,_)|*c));
                v.painted=(!f.changed).then_some(f.frame);
            }
        }else{v.visible.clear();v.painted=None;}
        let held=ctx.input(|i|i.pointer.primary_down());
        if !held||f.changed||v.contact.is_some_and(|c|!v.visible.contains(&c)){v.contact=None;}
        ctx.data_mut(|d|d.insert_temp(vk,v));
        f.accepted_pad.map(|_|nav_sound::Cue::Confirm)
    }

    /// The right stick remains a native wheel; the family D-pad belongs exclusively to egui.
    fn embedded_wheel(page: &str, dir: &mut Option<Dir>, stick: &mut f32, scale: f32) -> f32 {
        let mut delta = -std::mem::take(stick);
        if !matches!(page, "inventory" | "bp-family-management" | "bp-shortcut-detail" | "bp-native-hub-reader")
            && let Some(d @ (Dir::Up | Dir::Down)) = *dir
        {
            delta += if d == Dir::Up { 120.0 } else { -120.0 } * scale;
            *dir = None;
        }
        delta
    }

    fn apply_level_press(&mut self, key: Press, ctx: &egui::Context, now: f64, _suppress: bool) -> bool {
        use level_hud::Kind;
        if !matches!(key, Press::VolumeStep(_) | Press::VolumeMute | Press::BrightnessStep(_)) { return false; }
        // Refresh before every edge. The backend coalesces against its own current device and
        // projects bounded pending writes so a held key advances, without hardware access here.
        self.sys_status = self.system.snapshot(true, Some(ctx));
        let status = &self.sys_status;
        match key {
            Press::VolumeStep(d) if status.can_set_volume => {
                if let Some(cur) = status.volume_percent {
                    let next = (i16::from(cur) + i16::from(d) * 5).clamp(0, 100) as u8;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some(output) = &status.controls.current {
                        self.system.set_levels(output, Some(next), false, ctx);
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    self.system.set_volume(next, Some(ctx.clone()));
                }
            }
            Press::VolumeMute if status.can_set_volume => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !status.controls.pending_audio && let Some(output) = &status.controls.current {
                    if !status.volume_muted { self.system.set_levels(output, None, true, ctx); }
                    else if let Some(seen) = status.controls.raw_volume { self.system.unmute(output, seen, ctx); }
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                self.system.toggle_mute(Some(ctx.clone()));
            }
            Press::BrightnessStep(d) if status.can_set_brightness => {
                if let Some(cur) = status.brightness_percent {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some(light) = &status.controls.light
                        && let Some(next) = light.step_level_target(Some(cur), d)
                    {
                        // Existing set_light CAS rechecks the actual target
                        // and displayed snapshot at enqueue; QAM absolute
                        // touch calls set_light separately with its own target.
                        self.system.set_light(light, next, ctx);
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    {
                        let next = (i16::from(cur) + i16::from(d) * 5).clamp(5, 100) as u8;
                        self.system.set_brightness(next, Some(ctx.clone()));
                    }
                }
            }
            _ => {}
        }
        self.sys_status = self.system.snapshot(true, Some(ctx));
        self.level_hud.show_for(&self.sys_status,
            if matches!(key, Press::BrightnessStep(_)) { Kind::brightness(&self.sys_status) }
                else { Kind::volume(&self.sys_status) }, now);
        ctx.request_repaint();
        true
    }

    fn reader_sensitive_cover(&self, ctx: &egui::Context) -> bool {
        self.pin_modal_open() || self.is_lock_screen_active() || self.activate_product.is_open()
            || self.cloud_conflict.is_open() || self.launch_dialog || self.launch_modal_owns_input()
            || self.osk_open() || self.shortcut_picker.is_some() || self.guide_chord_sheet
            || self.game_gear_menu.is_some() || self.library_filter_drawer.is_some()
            || self.chat_emoticon_picker || settings::settings_dropdown_visible(self)
            || steam_ui::game_menus::private_beta_input_fenced(ctx)
    }

    fn reader_private_owner(&self, ctx: &egui::Context, app: &SteamApp) -> bool {
        self.reader_sensitive_cover(ctx) || app.launch_popup.is_some()
            || settings::quick_chat_host::private_surface(self, ctx)
            || input::menu_chords::modal_fenced(ctx)
    }

    fn observe_reader_privacy(&self, ctx: &egui::Context, app: &SteamApp) {
        if ctx.viewport_id() == egui::ViewportId::ROOT {
            dispatch_accessibility_reader(observe_accessibility_reader_privacy(
                ctx, self.reader_private_owner(ctx, app),
            ));
        }
    }

    fn authenticated_voice_reader_page(page: Page, state: &client::State) -> bool {
        matches!(page, Page::Voice(session, _) if steam_ui::voice_session(state) == Some(session))
    }

    fn public_reader_scope(&self, ctx: &egui::Context, app: &SteamApp,
        layer: focus::reader::Layer) -> Option<focus::reader::Scope> {
        use focus::reader::Layer;
        use focus_arbitrator::ForegroundLayer;
        if ctx.viewport_id() != egui::ViewportId::ROOT || !handoff::focused(ctx)
            || !self.active || !self.is_steam_skin() || app.demo || app.exiting
            || !focus::reader::preference_read_known(ctx)
            || self.reader_private_owner(ctx, app)
        {
            return None;
        }
        let allowed = match layer {
            Layer::Page => self.focus_arbitrator.active_layer() == ForegroundLayer::LauncherBase
                && !self.in_game() && self.menu.is_none() && self.quick_access.is_none()
                && ((self.page() == Page::Settings && (self.settings.is_section(settings::ACCESSIBILITY)
                    || self.settings.is_section(settings::DISPLAY)))
                    || Self::authenticated_voice_reader_page(self.page(), &app.state)),
            Layer::Menu => self.focus_arbitrator.active_layer() == ForegroundLayer::LeftSteamMenu
                && self.menu.is_some() && self.quick_access.is_none(),
            Layer::Qam => self.focus_arbitrator.active_layer() == ForegroundLayer::RightQam
                && self.quick_access.is_some(),
        };
        if !allowed || app.state.launch_epoch == 0 { return None; }
        Some(focus::reader::Scope {
            owner: crate::offline_ui::session_owner(&app.state)?,
            login: app.state.launch_epoch,
            visit: self.page_focus_epoch,
            layer,
        })
    }

    fn frame(&mut self, app: &mut SteamApp, ui: &mut Ui, actions: &mut Vec<Action>) {
        self.recording_fresh_a = false;
        self.bind_chat_account_with_notice(app.state.steam_id, actions);
        self.sync_controller_property_returns(controller_property_account(&app.state).filter(|_| !app.demo));
        let ctx = ui.ctx().clone();
        self.sync_pin_session_scope(system::family_pin::PinSessionScope::new(
            crate::offline_ui::session_owner(&app.state), app.state.launch_epoch), pin_modal::current_unix_secs());
        self.apply_pin_input_boundary(&ctx);
        let launch_menu_input = self.launch_menu_input_block(&ctx);
        let _nav_frame = nav_sound::input_frame(&ctx);
        let now = ctx.input(|i| i.time);
        let restoring_running_controller=menu::sync_running_controller_return(self,app,&ctx,now);
        self.sync_voice_routes(&app.state, now);
        self.drafts.select(self.stack.last().and_then(Page::chat_target));
        if !app.demo {
            let target = self.page().chat_target();
            chat_drafts::fence_composer_input(self, &ctx, &app.state, app.qam_identity_epochs().0, target);
        }
        self.poll_clock_sync(&ctx);
        let (reduced_motion, _, _) = {
            let acc = self.settings.ensure_accessibility_loaded();
            publish_decky_live_accessibility_keys(&ctx, &app.prefs, acc)
        };
        paint::set_reduced_motion_ctx(&ctx, reduced_motion);
        self.sync_skin_with_ctx(&ctx);
        let _skin_frame_guard = SteamSkinFrameGuard::enter(self.is_steam_skin());
        cloud_conflict::sync_state(self, app, actions, ctx.cumulative_frame_nr());
        self.sync_modal_focus_arbitration();
        steam_ui::compat_feedback::reconcile(self, app, &ctx);
        let quick_chat_owned = settings::quick_chat_host::prepare_root(self,&app.state,app.demo,app.exiting,&ctx);
        // The real view is on this stack, not app.bigpicture's temporary
        // placeholder. Retire the worker before private rows can paint.
        if settings::quick_chat_host::private_surface(self,&ctx) || input::menu_chords::modal_fenced(&ctx) {
            crate::overlay::revoke_pending_screenshot();
        }
        if let Some(msg) = self.pin_pending_toast.take() {
            self.apply_focus_event(focus_arbitrator::FocusEvent::ToastArrived);
            actions.push(Action::Toast(msg));
        }
        if let Some(msg) = self.chat_navigation_notice.take() {
            actions.push(Action::Toast(msg));
        }
        let conflict_open = self.cloud_conflict.is_open();
        let activate_open = self.activate_product.is_open();
        let pin_open = self.pin_modal.is_some();
        // A sensitive owner present at the start of this paint may close on
        // this very input edge; never speak its underlying pre-reveal frame.
        let speech_sensitive_at_start = self.reader_sensitive_cover(&ctx) || app.launch_popup.is_some();
        self.observe_reader_privacy(&ctx, app);
        // A sensitive owner can close midway through a pass. Require the
        // same public launcher page on both sides of all input handling.
        let lens_start = if self.magnifier_active { magnifier::public_page(self, app, &ctx) } else { None };
        let t = steam_skin_switch::resolved_frame_theme(&app.prefs.theme, self.skin.active_skin());
        let screen = ui.max_rect();
        let ppi = self.system.display_ppi();
        let root_view_scale = self.root_view_scale_paint(
            screen, ctx.pixels_per_point(), layout_zoom(&ctx), ppi, app.prefs.bigpicture_scale,
        );
        let picture_scale = root_view_scale.picture;
        let s = root_view_scale.page;
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        osk::set_launcher_caret_scope(&ctx, None, screen, s);
        self.sys_status = self.system.snapshot(self.quick_access.is_some() || self.level_hud.needs_audio_refresh(now), Some(&ctx));
        self.level_hud.observe(&self.sys_status, now, self.quick_access.is_some());
        let signed_private_owner = (app.state.phase == client::state::Phase::LoggedIn
            && app.state.online() && app.state.steam_id != 0 && app.state.launch_epoch != 0)
            .then_some(app.state.steam_id);
        let private_beta_owned = steam_ui::game_menus::prepare_private_beta_input(
            self, &ctx, signed_private_owner, app.state.launch_epoch,
            self.is_steam_skin() && !app.demo && !app.exiting && !self.in_game()
                && !conflict_open && !activate_open && !pin_open && !self.launch_dialog
                && !self.launch_modal_owns_input() && !self.is_lock_screen_active()
                && self.menu.is_none() && self.quick_access.is_none() && self.game_gear_menu.is_none()
                && self.library_filter_drawer.is_none() && !self.guide_chord_sheet
                && self.shortcut_picker.is_none() && !self.osk_open(),
        );
        if !self.launch_dialog && !conflict_open && !activate_open && !pin_open && exit_shortcut(&ctx) {
            if settings::quick_chat_host::consume_exit(self,&ctx) {
                self.queued.clear();
                self.pointer_hint=None;
                ctx.request_repaint();
                return;
            }
            if self.menu.is_none() && self.quick_access.is_none() && self.game_gear_menu.is_none()
                && self.library_filter_drawer.is_none() && !self.guide_chord_sheet
                && self.shortcut_picker.is_none() && !self.is_lock_screen_active()
                && self.consume_private_editor_exit(&ctx, &app.state)
            {
                // This input belongs only to the private field; never hide or
                // expose another page on the same edge.
                self.queued.clear();
                self.pointer_hint = None;
                return;
            }
            self.leave(&ctx);
            return;
        }
        self.osk.restore_function_key(&ctx);
        self.osk.hover_haptics = app.prefs.osk_touchpad_haptics;
        self.ensure_fullscreen(&ctx, now);

        // Movie is a temporary root presentation, never a background
        // decoration over an interactive page. Login/PIN/exit/launch and
        // in-game surfaces have already taken their ordinary safety paths.
        let movie_safe=self.startup_movie_surface_safe(app,ui,screen);
        let preview_visit=(self.page()==Page::Settings && self.settings.is_section(settings::APPEARANCE))
            .then_some(self.page_focus_epoch);
        if self.startup_movie.prepare(app,&ctx,movie_safe,preview_visit) {
            dispatch_accessibility_reader(focus::reader::revoke_frame(&ctx));
            settings::quick_chat_host::retire_for_cover(self,&ctx);
            let mut cancel=false;
            if ctx.current_pass_index()==0 && !ctx.will_discard() {
                let presses=self.drain_pad_and_keys(&ctx,false);
                cancel=startup_movie::route_cover_presses(&presses, |press| {
                    self.apply_level_press(press, &ctx, now, false);
                });
                self.queued.clear();self.pointer_hint=None;
                self.focus.pause_frame();
            }
            let result=self.startup_movie.frame(app,ui,screen,cancel,self.sys_status.volume_muted,s);
            match result {
                startup_movie::FrameResult::Covered=>return,
                startup_movie::FrameResult::RestartIntro|startup_movie::FrameResult::Completed
                |startup_movie::FrameResult::PreviewFailed=>{
                    // Retire all input from the movie-owned frame; B and a
                    // pointer release must not act on the underlying menu.
                    ctx.input_mut(|i|{
                        i.events.retain(|e|matches!(e,egui::Event::WindowFocused(_)));
                        i.raw.events.retain(|e|matches!(e,egui::Event::WindowFocused(_)));
                        i.pointer=Default::default();
                    });
                    self.queued.clear();self.pointer_hint=None;
                    self.focus.take_press();
                    if result==startup_movie::FrameResult::RestartIntro {self.entered_at=now;}
                    if result==startup_movie::FrameResult::PreviewFailed {
                        actions.push(Action::Toast(t!("Could not play startup movie.").to_owned()));
                    }
                    ctx.request_repaint();
                }
                startup_movie::FrameResult::Pass=>{}
            }
        }

        // ---- input ----
        let root_frame = ctx.cumulative_frame_nr();
        let root_return_replay = self.root_return_frame == Some(root_frame);
        let root_drawer_before = self.root_drawer_owner();
        let drawer_open = self.menu.is_some()
            || self.quick_access.is_some()
            || self.game_gear_menu.is_some()
            || self.library_filter_drawer.is_some();
        let page = self.page();
        let input_page_epoch = self.page_focus_epoch;
        let achievement_input_origin=self.launcher_achievement_scope(&app.state)
            .filter(|scope|self.launcher_achievement_edit.as_ref().is_some_and(|e|e.scope==*scope)
                && !drawer_open && !self.pin_modal_open() && !self.cloud_conflict.is_open()
                && !self.launch_dialog && !self.launch_modal_owns_input() && !self.activate_product.is_open()
                && !self.is_lock_screen_active() && handoff::focused(&ctx) && !app.demo && !app.exiting);
        if self.launcher_achievement_edit.is_some()&&achievement_input_origin.is_none(){
            self.launcher_achievement_edit=None;self.osk.reset_focus();
        }
        let achievement_typing=achievement_input_origin.is_some();
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let caret_owner_login = (app.state.steam_id, app.state.launch_epoch);
        self.poll_status_post(app, &ctx, actions);
        self.poll_status_home_refresh(app, &ctx, actions);
        if let Some((owner,login)) = self.status_retired_notice.take() {
            if crate::offline_ui::session_owner(&app.state) == Some(owner) && app.state.launch_epoch == login {
                actions.push(Action::Toast(t!("A status post may have been delivered. Check activity before trying again.").to_owned()));
            }
        }
        self.status_intent = None;
        let status_typing = self.status_editing_for(&page) && app.state.online();
        let status_input_origin = if status_typing && !self.activate_product.is_open() {
            self.status_osk_target(&page)
        } else { None };
        // Retire a previous account/login draft before it can be drawn or
        // receive an input edge. Same-account revision conflicts keep the draft.
        if self.manage.launch.as_ref().is_some_and(|edit| !matches!(page,
            Page::GameManage(id) if edit.owns(app.state.steam_id, id, app.state.launch_epoch))) {
            self.manage.launch = None;
            self.osk.reset_focus();
        }
        let launch_edit_scope = if let Page::GameManage(id) = page {
            self.manage.launch.as_ref().filter(|edit| edit.owns(app.state.steam_id, id, app.state.launch_epoch)
                && !edit.needs_snapshot())
                .map(|_| (app.state.steam_id, app.state.launch_epoch))
        } else { None };
        let chat = matches!(page, Page::Chat(_));
        let native_chat_back = chat && self.is_steam_skin();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let collection_page = self.is_steam_skin() && !self.in_game()
            && matches!(page, Page::DeviceCollections(..) | Page::LocalCollections(..));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let collection_page = false;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let collection_keyboard = collections::account_create_keyboard_open(self);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let collection_keyboard = false;
        let shortcut_keyboard = shortcuts::property_keyboard(self, app, &ctx);
        let local_keyboard = collection_keyboard || shortcut_keyboard.is_some();
        // Controller B is already a button edge. Physical Esc repeats must
        // not become subsequent Back edges, even after the tray is gone.
        let escape_hold = Id::unique("bp-chat-escape-hold");
        let was_escape_held = ctx.data(|d| d.get_temp::<bool>(escape_hold)).unwrap_or(false);
        if native_chat_back || collection_page || shortcut_keyboard.is_some() || was_escape_held {
            let held = ctx.input_mut(|i| {
                i.events.retain(|e| !Self::is_chat_escape_repeat(e));
                i.key_down(egui::Key::Escape)
            });
            ctx.data_mut(|d| d.insert_temp(escape_hold, held));
        }
        let chat_ime_edge = native_chat_back && self.drafts.emoticon_search.editing
            && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Ime(
                egui::ImeEvent::Preedit { .. } | egui::ImeEvent::Commit(_) | egui::ImeEvent::Disabled
            ))));
        let search_system_preedit = page == Page::Search
            && self.editor_footer_ime.visit == self.page_focus_epoch && self.editor_footer_ime.composing;
        let editor_footer_ime_fenced = self.is_steam_skin()
            && !Self::editor_footer_bindings(&page).is_empty()
            && self.observe_editor_footer_ime(&ctx);
        let was_composing = chat && self.osk.composing();
        // The compositor need not repeat a preedit on the next frame. Never store IME text.
        let ime_changed = chat && ctx.input(|i| {
            let mut changed = false;
            for event in &i.events {
                match event {
                    egui::Event::Ime(ime) => {
                        changed = true;
                        match ime {
                            egui::ImeEvent::Preedit { text, .. } => self.drafts.system_preedit(!text.is_empty()),
                            egui::ImeEvent::DeleteSurrounding { .. } => {}
                            _ => self.drafts.system_preedit(false),
                        }
                    }
                    egui::Event::WindowFocused(false) => self.drafts.system_preedit(false),
                    _ => {}
                }
            }
            changed
        });
        let lib_typing = page.library_field() && self.library_search_open;
        let prof_typing = self.profile.active_text_open(&page);
        let activate_typing = activate_open && !self.activate_product.is_busy();
        // The private editor owns its own OskState. Never advertise it as the
        // shared OSK or send its events through split_osk_field.
        let private_beta_fenced = steam_ui::game_menus::private_beta_input_fenced(&ctx)
            || settings::quick_chat_host::fenced(&ctx);
        let typing = !private_beta_fenced && if activate_open {
            activate_typing && !drawer_open && !conflict_open && !pin_open && !self.launch_dialog
        } else {
            (page == Page::Search || chat || lib_typing || prof_typing || self.manage.launch.is_some()
                || status_typing || achievement_typing)
                && !drawer_open && !conflict_open && !pin_open && !self.launch_dialog
        };
        let chinese_ui = i18n::language() == i18n::Lang::SimplifiedChinese;
        let ordinary_chat_pinyin = typing && !activate_open && !local_keyboard
            && !app.demo && !app.exiting && self.launcher_chat_pinyin(&app.state, &ctx, &page);
        if shortcut_keyboard.is_some() && !activate_open && !pin_open && !private_beta_fenced {
            self.osk.configure_private_field_pinyin(true, chinese_ui);
        } else {
            self.osk.configure_launcher_pinyin(
                launcher_pinyin_search_field(&page, self.library_search_open, status_typing, typing)
                    || (typing && achievement_typing) || ordinary_chat_pinyin,
                activate_open || pin_open || private_beta_fenced, chinese_ui,
            );
        }
        let osk_active = !private_beta_fenced && self.osk_open()
            && !drawer_open && !conflict_open && !pin_open && !self.launch_dialog;
        // MT01 transforms paint, not its live hit rectangles. Fence input
        // against the last DISPLAYED pose, even if its deadline expired or
        // reduce-motion changed before the next paint. A pointer/key gesture
        // which began under that pose stays retired through its release.
        let top_input_owner = !private_beta_fenced && self.is_steam_skin() && !self.in_game()
            && !drawer_open && !osk_active && !local_keyboard && !conflict_open && !activate_open && !pin_open
            && !self.launch_dialog && !self.guide_chord_sheet && self.shortcut_picker.is_none();
        let top_unsettled = top_input_owner && self.top_level_motion.input_unsettled(
            self.page_focus_epoch, now - self.page_since, !reduced_motion && top_level_route(&page),
        );
        let (top_pointer, top_confirm_keys) = ctx.input(|i| (
            GestureEdges {
                down: i.pointer.any_down(), pressed: i.pointer.any_pressed(),
                released: i.pointer.any_released(),
            },
            GestureEdges {
                down: i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space),
                pressed: i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space),
                released: i.key_released(egui::Key::Enter) || i.key_released(egui::Key::Space),
            },
        ));
        let mut top_input = self.top_level_input.observe(
            root_frame, top_unsettled || root_return_replay, top_pointer, top_confirm_keys,
        );
        // Raw keyboard/pointer events have already reached egui's state.
        // Strip retired raw events as well as disabling the actual live
        // body below; there must be no press/release leak into a later pass.
        if top_input.pointer {
            ctx.stop_dragging();
            ctx.input_mut(|i| i.events.retain(|event| {
                !matches!(event, egui::Event::PointerButton { .. } | egui::Event::Touch { .. })
            }));
        }
        if top_input.confirm_keys {
            ctx.input_mut(|i| i.events.retain(|event| {
                !matches!(event, egui::Event::Key { key: egui::Key::Enter | egui::Key::Space, .. })
            }));
        }
        // The release/pass fence must have one subsequent enabled frame,
        // but don't create a continuous repaint while a gesture is held.
        if (top_input.pointer && !top_pointer.down)
            || (top_input.confirm_keys && !top_confirm_keys.down)
        {
            ctx.request_repaint();
        }
        let mut submit = false;

        let field_focused = if activate_open {
            self.activate_product.field_focused()
        } else {
            match page {
                Page::Search => self.focus.current == Some(screens::search_input_id()),
                Page::Chat(_) => self.focus.current == Some(screens::chat_input_id()),
                _ => true,
            }
        };
        let owns_launch_edit = !activate_open && launch_edit_scope.is_some();
        // Search's body is painted after physical editing and key routing.
        // Reserve only native Search's system IME edges before either can
        // turn the same candidate into literal input, submission or Back.
        if page == Page::Search && typing && self.is_steam_skin() && self.active && !self.in_game()
            && !app.exiting && !activate_open && !self.osk.composing()
            && ctx.viewport_id() == egui::ViewportId::ROOT && handoff::focused(&ctx)
            && self.menu.is_none() && self.quick_access.is_none() && self.game_gear_menu.is_none()
            && !self.guide_chord_sheet && !self.launch_modal_owns_input()
            && !self.is_lock_screen_active() && self.shortcut_picker.is_none()
        {
            Self::reserve_native_search_ime_input(&ctx, self.page_focus_epoch, search_system_preedit);
        }
        while typing && (!(owns_launch_edit || status_typing || achievement_typing) || handoff::focused(&ctx))
            && (activate_open || !matches!(page, Page::Chat(target)
                if !self.drafts.accepts_editor_input_for(&app.state, target)))
            && let Some(id) = typing_target_id(self, &page)
            && let Some((osk, field)) = split_osk_field(self, &page)
        {
            osk.sync_target(id, field);
            let (edited, tab) = match page {
                Page::Chat(target) if !activate_open && id == Id::unique(("bp-osk-chat", target)) =>
                    osk::edit_chat_physical(osk, field, &ctx, osk_active || !field_focused, target),
                _ => osk::edit_physical_segment(
                    osk, field, &ctx, osk_active || !field_focused, false, !activate_open, !activate_open && page == Page::ProfileEdit,
                ),
            };
            if edited {
                if owns_launch_edit || status_typing || achievement_typing {
                    // The signed OSK helper fences the same-frame RT/Enter and
                    // stale overlay clicks; B can still cancel the editor.
                    osk.reserve_physical_draft_frame(&ctx);
                }
                if activate_open {
                    self.activate_product.on_key_edited();
                } else if page == Page::Search {
                    self.query_changed = now;
                }
                self.device = Device::Keyboard;
            }
            if tab == 0 {
                break;
            }
            if !activate_open && self.profile.cycle_edit_field(tab) {
                self.device = Device::Keyboard;
            }
        }
        let family = matches!(&page, Page::Embedded(p, _) if p == "bp-family-management");
        let family_owns_input = family && !drawer_open && !osk_active && !conflict_open && !activate_open && !pin_open && !self.launch_dialog;
        let embedded_typing = matches!(page, Page::Embedded(..)) && !drawer_open && ctx.egui_wants_keyboard_input()
            && (!family || ctx.data(|d| d.get_temp::<bool>(Id::unique("bp_family_text_editing"))).unwrap_or(false));
        // Leave raw text/Enter for the authorized native Web editor and shield
        // opening/post-close frames from Enter or menu-hijack leaks.
        #[cfg(target_os = "linux")]
        let shield_now = std::time::Instant::now();
        #[cfg(target_os = "linux")]
        let web_route = {
            let receipt_owner = (!conflict_open && !activate_open && !pin_open && !self.launch_dialog
                && !self.is_lock_screen_active() && !self.guide_chord_sheet && self.menu.is_none()
                && !self.chat_input_blocked && app.state.phase == client::state::Phase::LoggedIn)
                .then_some(app.state.steam_id);
            self.quick_access.as_mut().map_or(
                quick_access::web_input_guard::KeyboardRouteMode::Normal,
                |qa| {
                    qa.capture_receipt_text(&ctx, receipt_owner);
                    qa.sync_web_input_shield(&ctx, shield_now)
                },
            )
        };
        // The shortcut editor is a ROOT-only Settings visit. Quick-chat's
        // actual private-surface/closed-input fence, PIN, OSK, existing text
        // owners and game/launch state win over all launcher hotkeys.
        use input::menu_chords as menu_keys;
        #[cfg(target_os = "linux")]
        let menu_web_normal = matches!(&web_route, quick_access::web_input_guard::KeyboardRouteMode::Normal);
        #[cfg(not(target_os = "linux"))]
        let menu_web_normal = true;
        let menu_owner = (self.active && self.is_steam_skin() && !self.in_game()
            && !app.demo && !app.exiting && app.state.playing.is_none() && app.state.launching.is_none()
            && handoff::focused(&ctx) && ctx.viewport_id() == egui::ViewportId::ROOT
            && !pin_open && !conflict_open && !activate_open && !self.launch_dialog
            && !self.is_lock_screen_active() && !self.guide_chord_sheet
            && !quick_chat_owned && !settings::quick_chat_host::private_surface(self,&ctx)
            && !private_beta_fenced && !private_beta_owned && !family_owns_input
            && !embedded_typing && !typing && !local_keyboard && !self.osk_open()
            && !restoring_running_controller && menu_web_normal)
            .then(|| crate::app::ScreenshotUiScope::current(&app.state)).flatten();
        let menu_edit_scope = menu_owner.filter(|_| !drawer_open && page == Page::Settings
            && self.settings.is_section(settings::OVERLAY))
            .map(|owner| menu_keys::EditScope {owner,visit:self.page_focus_epoch,
                opened:self.page_since.to_bits(),viewport:ctx.viewport_id()});
        let menu_editor = menu_keys::retain_draft(&ctx,menu_edit_scope);
        let menu_fenced = menu_keys::modal_fenced(&ctx);
        let menu_shortcut = if !menu_fenced && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i|i.events.iter().any(|e|matches!(e,egui::Event::Key{pressed:true,..})))
            && let Some(owner) = menu_owner
        {
            let view = app.prefs.menu_chord_view(Some(owner));
            menu_keys::take_press(&ctx,&view.pair,true)
                .filter(|_|self.queued.is_empty() && self.pointer_hint.is_none())
        } else { None };
        // Capture provenance before drain_presses appends synthesized footer
        // pointer_hint. An aged/held Enter, footer click, multi-edge batch
        // or newly navigated row cannot become a fresh controller consent.
        let raw_a_count = self.queued.iter().filter(|p| **p == Press::A).count()
            + ctx.input(|i| i.events.iter().filter(|e| matches!(e, egui::Event::Key {
                key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: false, .. })).count());
        // drain_presses gives footer pointer hints the same flag as pad edges.
        // Require a B already in the real pad queue, not a synthesized hint.
        let physical_note_back = self.queued.iter().any(|p| *p == Press::B);
        let raw_recording_a = raw_a_count == 1 && self.pointer_hint.is_none()
            && !typing && !private_beta_fenced && !embedded_typing && !family_owns_input && !menu_fenced;
        // Revalidate the actual host immediately before keyboard routing:
        // a private Settings row alone is not a live editor, and a cover or
        // ROOT return pass must not inherit an old draft's Home edge.
        let quick_chat_home = input::route_quick_chat_home(&ctx,
            quick_chat_owned && settings::quick_chat::is_editing(self, &ctx)
                && !root_return_replay && !restoring_running_controller && menu_web_normal);
        let mut presses = if pin_open {
            // A new mandatory challenge covers the old launch/editor as well:
            // its keyboard confirm and Back are routed solely to the PIN.
            self.drain_pad_and_keys(&ctx, false)
        } else if menu_fenced && !quick_chat_owned && !settings::quick_chat_host::private_surface(self,&ctx)
            && !family_owns_input && !embedded_typing && !self.launch_dialog
        {
            if menu_editor {
                if self.queued.iter().any(|p|*p==Press::B) {
                    menu_keys::queue_draft_pad(&ctx,menu_keys::DraftEdge::Cancel);
                } else if self.queued.as_slice()==[Press::A] && self.pointer_hint.is_none() {
                    menu_keys::queue_draft_pad(&ctx,menu_keys::DraftEdge::Confirm);
                }
            }
            // The modal consumes raw keyboard locally on its actual draw.
            // Do not convert an editor's input/pointer hint into a lower page action.
            self.queued.clear();
            self.pointer_hint=None;
            self.focus.pause_frame();
            Vec::new()
        } else if family_owns_input || embedded_typing || self.launch_dialog {
            self.drain_presses(Vec::new(), now)
        } else {
            #[cfg(target_os = "linux")]
            let presses = match web_route {
                quick_access::web_input_guard::KeyboardRouteMode::WebDraftExclusive => {
                    self.drain_presses(input::keyboard_for_web_draft(&ctx), now)
                }
                quick_access::web_input_guard::KeyboardRouteMode::PostCloseDrain => {
                    let mut p = self.drain_presses(input::keyboard_post_close_drain(&ctx), now);
                    if let Some(qa) = &self.quick_access {
                        qa.filter_web_shield_presses(&ctx, shield_now, &mut p);
                    }
                    p
                }
                quick_access::web_input_guard::KeyboardRouteMode::Normal => {
                    self.drain_presses(input::keyboard_root(
                        &ctx, typing || local_keyboard || private_beta_owned || quick_chat_owned, quick_chat_home), now)
                }
            };
            #[cfg(not(target_os = "linux"))]
            let presses = self.drain_presses(input::keyboard_root(
                &ctx, typing || local_keyboard || private_beta_owned || quick_chat_owned, quick_chat_home), now);
            presses
        };
        if let Some(shortcut)=menu_shortcut {
            presses.insert(0,(shortcut,true));
            self.device=Device::Keyboard;
            self.flash=Some((shortcut,now));
        }
        if root_return_replay {
            // The previous pass of this frame already spent the navigation
            // edge. Drain, but never replay the old batch into a second owner.
            presses.clear();
            retire_root_return_events(&ctx);
        }
        settings::quick_chat_host::route_root(self,&ctx,&mut presses);
        if quick_chat_home && (!settings::quick_chat::is_editing(self, &ctx)
            || settings::quick_chat::preedit_back_this_frame(self, &ctx))
        {
            // Guide/F1/F2 or Back may have revoked the editor in this batch.
            // Do not leave a raw Home for the newly exposed surface.
            input::route_quick_chat_home(&ctx, false);
        }
        if settings::quick_chat_host::private_surface(self,&ctx) {
            presses.retain(|(press,_)|!matches!(press,Press::Screenshot|Press::SaveClip));
        }
        if restoring_running_controller {
            // No old child input may be replayed into the fresh drawer.
            presses.clear();
        }

        if !self.in_game() {
            let qam = self.quick_access.is_some();
            presses.retain(|&(key, _)| !self.apply_level_press(key, &ctx, now, qam));
        }
        if matches!(&page,Page::Embedded(name,arg) if name=="store"&&arg.as_deref()==Some("points")) {
            // Exact read-only Points visit; never broaden the other embedded
            // pages or let an inherited Family View authorization linger.
            let restricted=self.is_surface_pin_restricted(system::family_pin::RestrictedSurface::Store);
            let active=self.active && self.is_steam_skin() && !self.in_game()
                && !drawer_open && !osk_active && !conflict_open && !activate_open
                && !pin_open && !self.launch_dialog && self.menu.is_none()
                && !self.guide_chord_sheet && !self.is_lock_screen_active()
                && handoff::focused(&ctx) && !app.exiting && !app.demo
                && app.state.phase==client::state::Phase::LoggedIn
                && app.state.steam_id!=0 && app.state.launch_epoch!=0;
            crate::builtin::store::Store::route_native_points_input(&ctx,app.state.steam_id,
                app.state.launch_epoch,self.page_focus_epoch,active,restricted,&mut presses);
        }
        if family_owns_input {
            let submodal = ctx.data(|d| d.get_temp::<bool>(Id::unique("bp_family_submodal_open"))).unwrap_or(false);
            if !submodal && !embedded_typing && handoff::focused(&ctx) && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                presses.push((Press::B, false));
            }
            self.bridge_family_controls(&ctx, &mut presses, now, embedded_typing);
        }
        if private_beta_owned {
            let routed = private_beta_input_batch(&presses);
            presses.clear();
            if let Some(edge) = routed.parent {
                if edge.0 != Press::B {
                    // Guide/QAM may cover the editor, but only after revoking
                    // it and disposing of the rest of the old input batch.
                    steam_ui::game_menus::prepare_private_beta_input(
                        self, &ctx, signed_private_owner, app.state.launch_epoch, false);
                }
                presses.push(edge);
            } else {
                steam_ui::game_menus::route_private_beta_edges(&ctx, routed.dir, routed.confirm);
            }
        } else if private_beta_fenced {
            presses.clear();
        }
        let storage_shortcut_page = self.storage_shortcut_page();
        let storage_shortcut_ready = storage_shortcut_page && !private_beta_fenced
            && !family_owns_input && !typing && !app.exiting && !app.demo
            && self.storage_shortcut_input_scope(&ctx);
        if storage_shortcut_ready {
            // No dependency on the Start/Options route. A physical unmodified
            // F-key is the same edge as its Storage-specific X/Y legend.
            let uninstall = input::take_footer_key(&ctx, egui::Key::F3);
            let move_content = input::take_footer_key(&ctx, egui::Key::F4);
            if uninstall || move_content { self.gap6_keyboard_edge(); }
            if uninstall { presses.push((Press::X, true)); }
            if move_content { presses.push((Press::Y, true)); }
        }
        if !private_beta_fenced && !family_owns_input && !typing
            && self.should_route_start_to_page(&page) && handoff::focused(&ctx) {
            for &(key, press) in Self::footer_bindings(&page) {
                if input::take_footer_key(&ctx, key) {
                    self.gap6_keyboard_edge();
                    // F4 remains the keyboard sort shortcut. Its legacy virtual Start
                    // binding is not the physical controller's new context-menu button.
                    let routed = if page == Page::Tab(Tab::Library) && key == egui::Key::F4 { Press::Y } else { press };
                    presses.push((routed, true));
                }
            }
        }
        // Settle on the first input edge, but do not reinterpret an A/click
        // aimed at the previous image as an action on the unseen new page.
        // Keep B/Back, Guide and QAM on their existing routing paths.
        if top_input_owner && top_input.unsettled && !root_return_replay
            && (!presses.is_empty() || top_pointer.any() || top_confirm_keys.any())
        {
            self.top_level_motion = TopLevelMotion::default();
            ctx.request_repaint();
        }
        presses.retain(|(press, from_keys)| !top_input.blocks_press(*press, *from_keys, top_input_owner));
        if launch_menu_input.blocks_activation() {
            presses.clear();
        } else if self.launch_menu_handoff.is_some()
            && let Some(edge) = presses.iter().find(|(p, _)| matches!(p, Press::B | Press::Guide | Press::QuickAccess)).copied()
        {
            // A closing/switching drawer's entire batch is one edge.
            presses.clear();
            presses.push(edge);
        }
        if settings::input_test(self, ui, &t, s, &presses, app.prefs.bigpicture_swap_ab) {
            dispatch_accessibility_reader(focus::reader::revoke_frame(&ctx));
            return;
        }
        // A simultaneous B always belongs to the current top surface. It
        // cannot also activate an A, move a selection or open a second layer.
        let collection_frame_key = Id::unique("bp-collection-back-frame");
        let frame = ctx.cumulative_frame_nr();
        let replay_collection_back = ctx.data(|d| d.get_temp::<u64>(collection_frame_key)) == Some(frame);
        let collection_owns_back = collection_page && !app.exiting && !drawer_open && !conflict_open
            && !activate_open && !pin_open && !self.launch_dialog && !self.launch_modal_owns_input()
            && !self.guide_chord_sheet && !private_beta_fenced && self.shortcut_picker.is_none();
        if collection_owns_back && !handoff::focused(&ctx) {
            presses.retain(|(p, _)| *p != Press::B);
        }
        let fresh_collection_back = Self::w41_chat_back_batch(&mut presses, collection_owns_back, replay_collection_back);
        if fresh_collection_back {
            ctx.data_mut(|d| d.insert_temp(collection_frame_key, frame));
        }
        let collection_back_frame = replay_collection_back || fresh_collection_back;
        let collection_pointer_key = Id::unique("bp-collection-back-pointer-drain");
        let collection_pointer_fenced = collection_back_frame
            || ctx.data(|d| d.get_temp::<bool>(collection_pointer_key)).unwrap_or(false);
        if collection_pointer_fenced {
            ctx.stop_dragging();
            let down = ctx.input(|i| i.pointer.any_down());
            ctx.data_mut(|d| d.insert_temp(collection_pointer_key, down));
        }
        let replay_chat_back = Self::chat_back_frame(&ctx);
        let fresh_chat_back = Self::w41_chat_back_batch(&mut presses, native_chat_back, replay_chat_back);
        if fresh_chat_back {
            let frame = ctx.cumulative_frame_nr();
            ctx.data_mut(|d| d.insert_temp(Id::unique("bp-chat-back-frame"), frame));
        } else if !replay_chat_back && let Some(back) =
            presses.iter().find(|(press, _)| *press == Press::B).copied()
        {
            presses.clear();
            presses.push(back);
        }
        let chat_back_frame = fresh_chat_back || replay_chat_back;
        let pointer_key = Id::unique("bp-chat-back-pointer-drain");
        let chat_pointer_fenced = chat_back_frame || ctx.data(|d| d.get_temp::<bool>(pointer_key)).unwrap_or(false);
        if chat_pointer_fenced {
            ctx.stop_dragging();
            let down = ctx.input(|i| i.pointer.any_down());
            ctx.data_mut(|d| d.insert_temp(pointer_key, down));
        }
        if chat_pointer_fenced || chat_back_frame || collection_pointer_fenced || collection_back_frame {
            // Retire raw events from the old surface along with the mapped
            // batch; an in-flight pointer owns its release but not new keys.
            ctx.input_mut(|i| i.events.retain(|e| match e {
                egui::Event::PointerButton { .. } | egui::Event::Touch { .. } => !chat_pointer_fenced && !collection_pointer_fenced,
                egui::Event::Ime(_) | egui::Event::Text(_) | egui::Event::Paste(_)
                | egui::Event::Copy | egui::Event::Cut | egui::Event::Key { .. } => !chat_back_frame && !collection_back_frame,
                _ => true,
            }));
        }
        isolate_force_quit_opening(&mut presses);
        let native_reader = self.is_steam_skin() && !self.in_game() && direct_reader_page(&page);
        let native_hidden = self.is_steam_skin() && !self.in_game() && matches!(page, Page::HiddenGames(_));
        // The hidden card list accepts only one fresh confirm/options edge.
        // A direction or X/Y filter/sort in the same batch cannot open a new card.
        if native_hidden {
            hidden_card_input_batch(&mut presses);
        }
        let reader_page = native_reader || native_hidden;
        let reader_cover_at_start = drawer_open || osk_active || conflict_open || activate_open || pin_open
            || self.launch_dialog || self.launch_modal_owns_input() || self.guide_chord_sheet
            || self.shortcut_picker.is_some() || self.is_lock_screen_active();
        let reader_was_covered_this_frame = reader_page && reader_frame_marked(&ctx, "covered");
        let reader_window_focused = !reader_page || handoff::focused(&ctx);
        if reader_was_covered_this_frame {
            // A discarded/duplicate pass must not reopen a layer just dismissed
            // by B or run any action against the old page.
            presses.clear();
        } else if !reader_window_focused && !reader_cover_at_start {
            presses.retain(|(p, _)| matches!(p, Press::Screenshot | Press::SaveClip));
        }
        let reader_opening = reader_page && !reader_was_covered_this_frame && !reader_cover_at_start
            && reader_window_focused && reader_drawer_opening_batch(
                &mut presses, self.should_route_start_to_page(&page), app.state.playing.is_some(),
            );
        if reader_page && (drawer_open || reader_opening || (native_hidden && reader_cover_at_start)) {
            mark_reader_frame(&ctx, "covered");
        }
        let reader_frame_covered = reader_page && reader_frame_marked(&ctx, "covered");
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !reader_frame_covered && !settings::quick_chat_host::fenced(&ctx)
            && self.is_steam_skin() && !self.in_game_normal_play()
            && !drawer_open && !osk_active && !conflict_open && !activate_open && !pin_open
            && !self.launch_dialog && !self.guide_chord_sheet && self.shortcut_picker.is_none()
            && !self.launch_modal_owns_input() && !app.exiting && !app.demo
            && !self.is_lock_screen_active() && !self.chat_input_blocked && handoff::focused(&ctx)
        {
            screens::hub_reader::route_input(self, &ctx, &mut presses);
        }
        if self.launch_modal_owns_input() {
            for (press, _) in presses.drain(..) {
                let key = match press {
                    Press::A => (egui::Key::Enter, egui::Modifiers::NONE),
                    Press::B => (egui::Key::Escape, egui::Modifiers::NONE),
                    Press::Move(Dir::Left | Dir::Up) => (egui::Key::Tab, egui::Modifiers::SHIFT),
                    Press::Move(Dir::Right | Dir::Down) => (egui::Key::Tab, egui::Modifiers::NONE),
                    _ => continue,
                };
                self.modal_keys.push(key);
            }
            if !self.modal_keys.is_empty() {
                ctx.request_repaint();
            }
        }
        if self.in_game() && !conflict_open && !pin_open && !activate_open && !self.launch_dialog
            && presses.iter().any(|(p, _)| *p == Press::Guide) {
            self.leave(&ctx);
            return;
        }
        let conflict_presses = if conflict_open && !pin_open {
            std::mem::take(&mut presses)
        } else {
            Vec::new()
        };
        let pin_presses = if pin_open {
            std::mem::take(&mut presses)
        } else {
            Vec::new()
        };
        let activate_presses = if activate_open && !conflict_open && !pin_open && !self.launch_dialog && !drawer_open && !osk_active {
            std::mem::take(&mut presses)
        } else {
            Vec::new()
        };
        let nav_sounds = nav_sound::set_input_policy(
            &ctx, self.nav_sound_policy(app).with_local_enabled(
                !private_beta_fenced && handoff::focused(&ctx),
            ),
        );
        let had_user_input = !presses.is_empty();
        if let Some(owner) = shortcut_keyboard
            && !drawer_open && !osk_active && !conflict_open && !activate_open && !pin_open
            && !self.launch_dialog && !self.launch_modal_owns_input() && !self.guide_chord_sheet
            && self.shortcut_picker.is_none() && !private_beta_fenced && !menu_fenced
            && self.page_focus_frame_current(&page, input_page_epoch)
        {
            shortcuts::route_property_keyboard(&ctx, owner, &mut presses);
        }
        // Consume one chord per batch, including when the left menu owns
        // navigation. Closing the lens never depends on a still-public page.
        if presses.iter().any(|(key, _)| *key == Press::ToggleMagnifier) {
            presses.retain(|(key, _)| *key != Press::ToggleMagnifier);
            if self.magnifier_active || magnifier::public_page(self, app, &ctx).is_some() {
                self.magnifier_active = !self.magnifier_active;
                ctx.request_repaint();
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            }
        }
        let settings_dropdown_frame = settings::capture_settings_dropdown(
            self, &ctx, &mut presses,
            !drawer_open && !osk_active && !conflict_open && !activate_open && !pin_open && !self.launch_dialog,
            handoff::focused(&ctx),
        );
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let view_layout_frame = {
            let foreground = !drawer_open && !osk_active && !conflict_open && !activate_open && !pin_open && !self.launch_dialog;
            screens::controller_view::capture(self, &ctx, &mut presses, foreground)
                || screens::controller_templates_preview::capture(self, &ctx, &mut presses, foreground)
        };
        #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
        let view_layout_frame = false;
        if let Some(cue)=self.capture_running_achievement(&ctx,app,&mut presses,
            drawer_open||osk_active||conflict_open||activate_open||pin_open||self.launch_dialog
            ||self.launch_modal_owns_input()||self.guide_chord_sheet||self.shortcut_picker.is_some()
            ||settings_dropdown_frame.blocks_background||view_layout_frame||private_beta_fenced,
            now,s){
            nav_sound::play_with_policy(cue,nav_sounds);
        }
        if let Some(cue)=self.capture_launcher_achievement(&ctx,app,&mut presses,
            drawer_open||osk_active||conflict_open||activate_open||pin_open||self.launch_dialog
            ||self.launch_modal_owns_input()||self.guide_chord_sheet||self.shortcut_picker.is_some()
            ||settings_dropdown_frame.blocks_background||view_layout_frame||private_beta_fenced,now,s){
            nav_sound::play_with_policy(cue,nav_sounds);
        }
        if storage_shortcut_page {
            Self::storage_shortcut_batch(&mut presses, storage_shortcut_ready
                && !settings_dropdown_frame.blocks_background && !view_layout_frame);
        }
        let mut dir = None;
        let mut press = false;
        let mut deferred_settings_body_confirm = false;
        let mut defer_settings_confirm_destination = false;
        let settings_direction_in_batch = page == Page::Settings
            && presses.iter().any(|(p, _)| matches!(p, Press::Move(_)));
        let (mut x, mut y, mut lt, mut rt, mut lb, mut rb, mut start) =
            (false, false, false, false, false, false, false);
        let mut stick_scroll = 0.0f32;
        let mut osk_input = osk::OskInput::default();
        let steam_launcher = !self.in_game() && self.is_steam_skin();
        let root_nav_eligible = steam_launcher && !typing && !osk_active && !conflict_open
            && !activate_open && !pin_open && !self.launch_dialog && !self.launch_modal_owns_input()
            && !self.guide_chord_sheet && !private_beta_fenced && !family_owns_input
            && !settings_dropdown_frame.blocks_background && !view_layout_frame
            && self.shortcut_picker.is_none() && handoff::focused(&ctx);
        let start_is_page = self.should_route_start_to_page(&page);
        let root_nav_edge = isolate_root_return_batch(&mut presses, root_nav_eligible,
            root_return_replay, drawer_open, top_level_route(&page), start_is_page);
        // Reopening the same closing drawer is still an ownership edge,
        // even though its discriminant remains unchanged.
        let root_drawer_reopening = root_nav_eligible
            && (self.menu.as_ref().is_some_and(|m| m.wants_guide_reopen(&presses))
                || self.quick_access.as_ref().is_some_and(|qa| qa.is_closing())
                    && presses.iter().any(|(p, _)| *p == Press::QuickAccess));
        let mut restored_note_focus = None;
        if self.menu.is_some() {
            if presses.iter().any(|(p, _)| *p == Press::QuickAccess) {
                self.open_quick_access(&ctx, quick_access::Section::System, now);
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            } else if steam_launcher && self.menu.as_ref().is_some_and(|m| m.wants_guide_reopen(&presses)) {
                // This drain still belongs to the drawer, including any B/A suffix.
                self.open_menu(now);
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                ctx.request_repaint();
            } else if let Some(m) = &mut self.menu {
                if steam_launcher {
                    m.input_steam_launcher_for_frame(&presses, now, nav_sounds);
                } else if m.input_for_frame(&presses, now, nav_sounds) == menu::Outcome::LeaveBigPicture {
                    // Legacy skin only: leave still requires an explicit confirmation.
                    m.ask_leave();
                    ctx.request_repaint();
                }
            }
        } else if let Some(qa) = &mut self.quick_access {
            #[cfg(target_os = "linux")]
            let blocks_menu = qa.blocks_menu_hijack(&ctx, shield_now);
            #[cfg(not(target_os = "linux"))]
            let blocks_menu = false;
            if !blocks_menu && presses.iter().any(|(p, _)| matches!(p, Press::Start | Press::Guide)) {
                self.open_menu(now);
            } else if qa.is_closing() && presses.iter().any(|(p, _)| *p == Press::QuickAccess) {
                self.open_quick_access(&ctx, quick_access::Section::System, now);
            } else {
                qa.input(&presses, now);
            }
        } else if self.game_gear_menu.is_some() {
            if presses.iter().any(|(p, _)| *p == Press::Guide) {
                self.open_menu(now);
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            } else if presses.iter().any(|(p, _)| *p == Press::QuickAccess) {
                self.open_quick_access(&ctx, quick_access::Section::System, now);
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            } else {
                let mut should_close = false;
                if let Some(gear) = &mut self.game_gear_menu {
                    for (p, _) in &presses {
                        match p {
                            Press::Move(_) => {
                                nav_sound::play_with_policy(nav_sound::Cue::FocusMove, nav_sounds);
                            }
                            // A is only a request: the drawn row owns acceptance.
                            Press::B | Press::Start => {
                                nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                            }
                            _ => {}
                        }
                        if gear.handle_press(*p, now) {
                            should_close = true;
                            break;
                        }
                    }
                }
                if should_close {
                    self.close_game_gear_menu();
                    ctx.request_repaint();
                }
            }
        } else if self.library_filter_drawer.is_some() {
            if presses.iter().any(|(p, _)| *p == Press::Guide) {
                self.open_menu(now);
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            } else if presses.iter().any(|(p, _)| *p == Press::QuickAccess) {
                self.open_quick_access(&ctx, quick_access::Section::System, now);
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            } else {
                let mut should_close = false;
                if let Some(drawer) = &mut self.library_filter_drawer {
                    for (p, _) in &presses {
                        if drawer.handle_press_with_feedback(*p, now, nav_sounds) {
                            should_close = true;
                            break;
                        }
                    }
                }
                if should_close {
                    self.close_library_filter_drawer();
                    ctx.request_repaint();
                }
            }
        } else if osk_active {
            for (p, from_keys) in presses {
                match p {
                    Press::Scroll(delta) => stick_scroll += delta as f32 * 110.0 * s,
                    Press::Start | Press::Guide => {
                        self.close_osk();
                        if !activate_open {
                            self.open_menu(now);
                        }
                    }
                    Press::QuickAccess => {
                        self.close_osk();
                        if !activate_open {
                            self.open_quick_access(&ctx, quick_access::Section::System, now);
                        }
                    }
                    Press::Rt if (owns_launch_edit || status_typing || achievement_typing) && self.osk.physical_draft_frame(&ctx) => {}
                    _ => osk_input.handle_press(p, from_keys),
                }
            }
        } else if self.consume_library_sort_open(&page, &presses, now) {
            nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            ctx.request_repaint();
        } else {
            for (p, from_keys) in presses {
                match p {
                    Press::Move(d) => dir = Some(d),
                    // Typing on a real keyboard with OSK closed: Enter submits cleanly.
                    Press::A if typing && from_keys && chat && field_focused && !self.drafts.text.trim().is_empty() => {
                        if let Page::Chat(target) = page {
                            self.drafts.request(target);
                        }
                        nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                    }
                    Press::A if typing && from_keys && lib_typing => {
                        self.library_search_open = false;
                        nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                    }
                    Press::A if typing && from_keys && prof_typing => {
                        self.profile.close_osk(&page);
                        nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                    }
                    Press::A if typing && from_keys && !chat && self.query.trim() != self.submitted => {
                        submit = true;
                        nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                    }
                    Press::A => {
                        press = true;
                        if self.is_steam_skin() && page == Page::Settings
                            && self.w21_settings_body_confirm_scope()
                        {
                            // The ordinary Settings renderer, not raw input,
                            // owns the accepted cue for a visible body action.
                            deferred_settings_body_confirm = true;
                        } else if self.is_steam_skin() && settings_direction_in_batch {
                            // Rail + Right + A can become body input within this pass.
                            defer_settings_confirm_destination = true;
                        } else {
                            nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                        }
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    Press::B if collections::queue_account_create_keyboard_back(self, &ctx) => {
                        // The real local OSK consumes this edge on its own paint
                        // (including pinyin/popup/extra-page cancellation).
                        press = false;
                        dir = None;
                        submit = false;
                        (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
                        stick_scroll = 0.0;
                        ctx.request_repaint();
                        break;
                    }
                    Press::B if handoff::focused(&ctx) && self.consume_status_back(app) => {
                        press = false;
                        dir = None;
                        submit = false;
                        (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
                        stick_scroll = 0.0;
                        nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                        ctx.request_repaint();
                        break;
                    }
                    Press::B if !from_keys && !app.exiting && !app.demo
                        && self.cancel_voice_review_on_physical_back(&app.state, &ctx) => {
                        // The visible voice review owns this B before Properties or navigation.
                        press = false;
                        dir = None;
                        submit = false;
                        nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                        ctx.request_repaint();
                        break;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    Press::B if self.cancel_move_review() || self.cancel_family_review() || self.cancel_layout_review() => {
                        press = false;
                        dir = None;
                        nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                        break;
                    }
                    Press::B => {
                        if self.consume_private_editor_exit(&ctx, &app.state)
                            || steam_ui::compat_feedback::consume_back(self)
                            || dismiss_recording_policy_on_back(self, &ctx, signed_recording_owner(app))
                            || (!from_keys && steam_ui::game_menus::consume_properties_physical_back(
                                self, &ctx, (app.state.steam_id != 0).then_some(app.state.steam_id)))
                            || steam_ui::game_menus::dismiss_properties_dropdown_on_back(
                            self, &ctx, (app.state.steam_id != 0).then_some(app.state.steam_id))
                            || self.consume_steam_home_back() || settings::consume_active_settings_back(self)
                            || screens::close_download_options_on_back(self, &ctx, app.state.steam_id)
                            || (native_hidden && screens::close_hidden_options_on_back(self, &ctx, app)) {
                            // Drop every old-frame action including a duplicate Back.
                            // Do not replay movement or activation on the newly exposed parent.
                            press = false;
                            dir = None;
                            submit = false;
                            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
                            stick_scroll = 0.0;
                            ctx.request_repaint();
                            nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                            break;
                        }
                        if !app.exiting && !app.demo && self.return_to_qam_from_voice(&app.state, &ctx, now) {
                            dispatch_accessibility_reader(focus::reader::revoke_frame(&ctx));
                            nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                            ctx.request_repaint();
                            // The exact old drawer becomes interactive only in a later pass.
                            return;
                        }
                        // Read-only Activity friend disclosure owns a real
                        // Back only with the same uncovered live page and
                        // prior painted member/strip witness. Keep higher
                        // priority routes above it and retire this batch.
                        if ((physical_note_back && !from_keys) || from_keys)
                            && steam_launcher && self.active
                            && !reader_cover_at_start && !private_beta_owned && !private_beta_fenced
                            && !typing && !top_input.pointer && !top_input.unsettled
                            && !settings_dropdown_frame.blocks_background && !view_layout_frame
                            && !self.chat_input_blocked && handoff::focused(&ctx)
                            && self.focus_arbitrator.active_layer() == focus_arbitrator::ForegroundLayer::LauncherBase
                            && self.page_focus_frame_current(&page, input_page_epoch)
                            && !ctx.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released())
                            && self.steam_detail_tab == steam_ui::detail::DetailTab::Activity
                            && let Some(back) = steam_ui::detail::consume_friend_overflow_back(self, &ctx, app, from_keys)
                        {
                            press = false;
                            dir = None;
                            submit = false;
                            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
                            stick_scroll = 0.0;
                            if let steam_ui::detail::FriendOverflowBack::Collapsed(row) = back {
                                self.focus.current = Some(row);
                                self.focus.by_pointer = false;
                                nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                                ctx.request_repaint();
                            }
                            // The detail's scoped restore marker re-registers
                            // the exact strip and reveals it through existing
                            // Focus scroll, even when it is now outside clip.
                            break;
                        }
                        // Give a visibly expanded note first refusal only
                        // after the existing higher-priority Back handlers.
                        if physical_note_back && !from_keys && steam_launcher && self.active
                            && !reader_cover_at_start && !private_beta_owned && !private_beta_fenced
                            && !typing && !top_input.pointer && !top_input.unsettled
                            && !settings_dropdown_frame.blocks_background && !view_layout_frame
                            && !self.chat_input_blocked && handoff::focused(&ctx)
                            && self.focus_arbitrator.active_layer() == focus_arbitrator::ForegroundLayer::LauncherBase
                            && self.page_focus_frame_current(&page, input_page_epoch)
                            && !ctx.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released())
                            && self.steam_detail_tab == steam_ui::detail::DetailTab::YourStuff
                            && let Page::Game(id) = page
                            && let Some(scope) = screens::game_notes_scope(self, app, id, true)
                            && let Some(back) = screens::consume_game_note_back(&ctx, scope, self.focus.current)
                        {
                            press = false;
                            dir = None;
                            submit = false;
                            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
                            stick_scroll = 0.0;
                            if let screens::GameNoteBack::Collapsed(row) = back {
                                self.focus.current = Some(row);
                                self.focus.by_pointer = false;
                                restored_note_focus = Some(row);
                                nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                                ctx.request_repaint();
                            }
                            // The entire old batch (including any repeated B)
                            // belongs to the closed note, not the underlying page.
                            break;
                        }
                        let leaving_search = self.is_steam_skin() && self.page() == Page::Search;
                        let search_owns_back = native_chat_back && page.chat_target()
                            .is_some_and(|target| self.consume_chat_search_back(&ctx, app, target, chat_ime_edge));
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            let frame = ctx.cumulative_frame_nr();
                            if matches!(page, Page::Workshop(_, _, None))
                                && (self.workshop.search_back_fenced(frame)
                                    || (self.page_focus_frame_current(&page, input_page_epoch)
                                        && handoff::focused(&ctx) && self.close_workshop_search_osk(Some(frame))))
                            {
                                // Keep other Back owners above this branch. No A,
                                // movement, or same-frame click falls to the list.
                                press = false;
                                dir = None;
                                submit = false;
                                (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
                                stick_scroll = 0.0;
                                ctx.request_repaint();
                                nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                                break;
                            }
                        }
                        if !search_owns_back {
                            if !reader_cover_at_start && !private_beta_owned && !private_beta_fenced
                                && !typing && !top_input.pointer && !top_input.unsettled
                                && !settings_dropdown_frame.blocks_background && !view_layout_frame
                                && self.page_focus_frame_current(&page, input_page_epoch)
                                && quick_access::return_from_qam_soundtrack_detail(self, app, &ctx, now)
                            {
                                dispatch_accessibility_reader(focus::reader::revoke_frame(&ctx));
                                nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                                ctx.request_repaint();
                                return;
                            }
                            self.back(now);
                        }
                        if chat_back_frame {
                            ctx.request_repaint();
                        }
                        nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                        if self.controller_property_pending.is_some()
                            || (self.is_steam_skin() && (leaving_search || self.page() == Page::Search)) {
                            // The prior frame's input cannot target either
                            // the restored result list or the Search parent.
                            press = false;
                            submit = false;
                            dir = None;
                            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
                            stick_scroll = 0.0;
                            ctx.request_repaint();
                            break;
                        }
                    }
                    Press::X => {
                        x = true;
                        // Storage's review admission is checked by the body,
                        // never by the raw edge (including footer touch).
                        if !storage_shortcut_page {
                            nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                        }
                    }
                    Press::Y => {
                        y = true;
                        if !storage_shortcut_page {
                            nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                        }
                    }
                    Press::Lt => {
                        lt = true;
                        nav_sound::play_with_policy(nav_sound::Cue::TabSwitch, nav_sounds);
                    }
                    Press::Rt => {
                        rt = true;
                        nav_sound::play_with_policy(nav_sound::Cue::TabSwitch, nav_sounds);
                    }
                    Press::ToggleOsk => {
                        if !self.toggle_osk() && matches!(page, Page::Profile(_) | Page::ProfileGames(_) | Page::ProfileEdit) {
                            // Profile fields use the focused control to select the edit target.
                            x = true;
                        }
                    }
                    Press::L3 | Press::R3 | Press::Select => {}
                    // Physical levels were routed before UI input ownership was chosen.
                    Press::BrightnessStep(_) | Press::VolumeStep(_) | Press::VolumeMute => {}
                    Press::ToggleMagnifier => {} // consumed before drawer dispatch
                    Press::ForceQuitPrompt => {
                        if !from_keys && menu::open_force_quit(self, ui, app, now) {
                            // The original input batch never reaches the new
                            // confirm button or the background tile.
                            dir = None;
                            press = false;
                            submit = false;
                            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
                            stick_scroll = 0.0;
                            nav_sound::play_with_policy(nav_sound::Cue::Back, nav_sounds);
                        }
                        break;
                    }
                    Press::Scroll(delta) => stick_scroll += delta as f32 * 110.0 * s,
                    Press::Lb => {
                        let (switched, forward) = self.route_shoulder_press(-1, now);
                        if switched {
                            nav_sound::play_with_policy(nav_sound::Cue::TabSwitch, nav_sounds);
                        } else if forward {
                            lb = true;
                        }
                    }
                    Press::Rb => {
                        let (switched, forward) = self.route_shoulder_press(1, now);
                        if switched {
                            nav_sound::play_with_policy(nav_sound::Cue::TabSwitch, nav_sounds);
                        } else if forward {
                            rb = true;
                        }
                    }
                    Press::Guide => {
                        self.open_menu(now);
                        nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                    }
                    Press::Start => {
                        if self.should_route_start_to_page(&page) {
                            start = true;
                            nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                        } else {
                            self.open_menu(now);
                            nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                        }
                    }
                    Press::QuickAccess => {
                        self.open_quick_access(&ctx, quick_access::Section::System, now);
                        nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
                    }
                    Press::Screenshot => {
                        if !settings::quick_chat_host::private_surface(self,&ctx) {
                            app.overlay.request_screenshot();
                        }
                    }
                    Press::SaveClip => {
                        if !settings::quick_chat_host::private_surface(self,&ctx) {
                            trigger_save_clip(app, now);
                        }
                    }
                }
            }
        }
        let root_drawer_changed = root_nav_eligible && root_drawer_before != self.root_drawer_owner();
        let root_page_changed = self.page_focus_epoch != input_page_epoch
            && (top_level_route(&page) || top_level_route(&self.page()));
        let root_return_fenced = root_return_replay || (root_nav_eligible
            && (root_nav_edge || root_drawer_changed || root_drawer_reopening || root_page_changed));
        if root_return_fenced {
            self.root_return_frame = Some(root_frame);
            top_input = self.top_level_input.observe(root_frame, true, top_pointer, top_confirm_keys);
            retire_root_return_events(&ctx);
            self.pointer_hint = None;
            self.handoff_tap = None;
            // Preserve the destination's remembered position and logical focus.
            // Neither stick/wheel nor any suffix may act on the exposed parent.
            dir = None;
            press = false;
            submit = false;
            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
            stick_scroll = 0.0;
            ctx.request_repaint();
        }
        if submit {
            self.submitted = self.query.trim().to_string();
        }
        // The page changed this frame: a move meant for the old one is dropped.
        if self.page() != page || (steam_launcher && top_level_route(&self.page())
            && self.page_focus_epoch != input_page_epoch)
        {
            dir = None;
            press = false;
            // A back/shoulder press can land on an actionable page.
            // Never replay shortcuts collected for the previous page.
            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
            stick_scroll = 0.0;
        }
        // Check the resulting owner before any direct page side effect. The
        // ordinary focus gate later in the frame is too late for these paths.
        if reader_page {
            let reader_current = !reader_frame_covered && !reader_cover_at_start && self.page() == page
                && self.page_focus_epoch == input_page_epoch && reader_window_focused
                && self.menu.is_none() && self.quick_access.is_none() && self.game_gear_menu.is_none()
                && self.library_filter_drawer.is_none() && !self.osk_open()
                && !self.launch_dialog && !self.launch_modal_owns_input()
                && !settings_dropdown_frame.blocks_background && !app.exiting;
            let direct_input = dir.is_some() || press || stick_scroll != 0.0
                || (native_hidden && (start || x || y));
            if !reader_current || (direct_input && !take_direct_reader_edges(&ctx)) {
                dir = None;
                press = false;
                stick_scroll = 0.0;
                if native_hidden { (x, y, start) = (false, false, false); }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let watching = self.watching_broadcast();
            self.broadcast_press = watching && press;
            if watching {
                // The Community player owns A. Do not activate the tab bar behind it.
                press = false;
                dir = None;
            }
        }
        // A trailer: A pauses, left/right move 10 seconds.
        if let Page::Video(..) = self.page() {
            let seconds = match dir {
                Some(Dir::Left) => -10.0,
                Some(Dir::Right) => 10.0,
                _ => 0.0,
            };
            if press || seconds != 0.0 {
                screens::with_store(app, actions, |st, _| st.trailer_control(press, seconds));
            }
            dir = None;
            press = false;
        }
        // Chat: up/down on the history scroll it; past its ends they move on.
        if let (Page::Chat(_), Some(d @ (Dir::Up | Dir::Down))) = (self.page(), dir) {
            let (at_top, at_bottom) = self.chat_edges;
            let leave = (d == Dir::Up && at_top) || (d == Dir::Down && at_bottom);
            if self.focus.current == Some(screens::chat_history_id()) && !leave {
                self.chat_nudge += if d == Dir::Up { -1.0 } else { 1.0 };
                dir = None;
            }
        }
        if matches!(self.page(), Page::Chat(_)) && stick_scroll != 0.0 {
            self.chat_nudge += stick_scroll / (180.0 * s).max(1.0);
            stick_scroll = 0.0;
        }
        if let Page::Embedded(page, _) = self.page() {
            let wheel = Self::embedded_wheel(&page, &mut dir, &mut stick_scroll, s);
            if wheel != 0.0 { self.wheel += wheel; ctx.request_repaint(); }
        }
        let reading = matches!(self.stack.last(), Some(Page::Review(..) | Page::News(..)));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let reading = if let Some(Page::CommunityNews(owner, view @ screens::community_news::View::Article { .. })) = self.stack.last_mut() {
            // A belongs to this reader, never to the tab behind it.
            if press && dir.is_none() && ctx.current_pass_index() == 0
                && self.menu.is_none() && self.quick_access.is_none() && !self.launch_dialog
                && !app.demo && !app.exiting && app.state.playing.is_none()
                && identity::viewer(&app.state) == Some(*owner) && handoff::focused(&ctx)
            {
                view.toggle();
            }
            press = false;
            true
        } else {
            reading
        };
        if reading && let Some(d @ (Dir::Up | Dir::Down)) = dir {
            self.scroller("page").target += if d == Dir::Up { -120.0 } else { 120.0 } * s;
            dir = None;
        }
        #[cfg(target_os = "linux")]
        if matches!(self.page(), Page::Media(_)) && self.menu.is_none() && self.quick_access.is_none()
            && !osk_active && !conflict_open && !activate_open && !pin_open && !self.launch_dialog
            && self.game_gear_menu.is_none() && self.library_filter_drawer.is_none() && self.shortcut_picker.is_none()
            && !settings_dropdown_frame.blocks_background && !self.focus.current.is_some_and(is_bar_id)
            && let Some(d @ (Dir::Left | Dir::Right)) = dir
        {
            let steam = self.is_steam_skin();
            if self.media.step_carousel(if d == Dir::Left { -1 } else { 1 }, self.focus.current, steam) {
                dir = None;
            }
        }
        let other_drawer_open = self.menu.is_some()
            || self.quick_access.is_some()
            || self.game_gear_menu.is_some();
        let drawer_open = other_drawer_open || self.library_filter_drawer.is_some();
        let other_cover_blocks_bg = other_drawer_open || osk_active || conflict_open || activate_open || pin_open
            || settings_dropdown_frame.blocks_background || reader_frame_covered;
        let mut overlay_blocks_bg = other_cover_blocks_bg || self.library_filter_drawer.is_some();
        // A single viewer consumer arbitrates controller, pointer and wheel.
        // Never mutate the page index here or let old-page input open a shot.
        self.shot_step = None;
        self.shot_input_open = matches!(page, Page::Shots(..)) && self.page() == page
            && self.page_focus_epoch == input_page_epoch && !overlay_blocks_bg
            && !self.launch_dialog && self.shortcut_picker.is_none() && !top_input.pointer;
        if self.shot_input_open && !self.focus.current.is_some_and(is_bar_id)
            && let Some(d @ (Dir::Left | Dir::Right)) = dir
        {
            self.shot_step = Some(if d == Dir::Left { -1 } else { 1 });
            dir = None;
        }
        let restoring_controller_parent = self.prepare_controller_property_return(
            controller_property_account(&app.state).filter(|_| !app.demo),
            ctx.cumulative_frame_nr(), ctx.will_discard() || overlay_blocks_bg);
        if restoring_controller_parent {
            dir = None;
            press = false;
            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
            stick_scroll = 0.0;
            self.queued.clear();
            self.handoff_tap = None;
            ctx.request_repaint();
        }
        let before = self.focus.current;
        self.recording_fresh_a = raw_recording_a && press && dir.is_none()
            && !overlay_blocks_bg && !top_input.pointer && self.page_focus_epoch == input_page_epoch
            && self.page() == page;
        if overlay_blocks_bg || top_input.pointer {
            self.focus.pause_frame();
        } else {
            self.focus.begin(ui, dir, press);
            // Up from a page into the tab bar lands on this page's tab (the
            // nearest one could be another tab, which would switch pages).
            // Moving sideways while already in the top bar moves freely to Bell, Quick Access, Avatar, Logo.
            if !self.is_steam_skin()
                && self.focus.moved
                && before.is_some_and(|b| !is_bar_id(b))
                && self.focus.current.is_some_and(is_bar_id)
            {
                self.focus.current = Some(tab_id(self.tab));
            }
            if self.focus.moved && self.focus.current != before {
                let switching_tabs = before.is_some_and(is_tab_id) && self.focus.current.is_some_and(is_tab_id);
                if !switching_tabs {
                    nav_sound::play_with_policy(nav_sound::Cue::FocusMove, nav_sounds);
                }
            }
        }

        if restoring_controller_parent { self.focus.suppress_drawer_pointer(); }
        // Input can navigate to a different page before this frame is painted.
        let s = self.launcher_page_scale(picture_scale);
        // ---- draw ----
        let steam_skin = self.is_steam_skin();
        let chrome_mode = if steam_skin && !self.in_game() {
            let acc = self.settings.ensure_accessibility_loaded();
            if !acc.high_contrast && acc.ui_text_scale_pct == 100 {
                root_view_scale.committed
            } else {
                None
            }
        } else {
            None
        };
        steam_ui::chrome::publish_root_launcher_geometry(&ctx, screen, chrome_mode, picture_scale);
        let controller_layout_chrome_frame = self.controller_view_chrome_frame(&ctx);
        let top_h = if steam_skin {
            steam_ui::chrome::reserved_header_height(self, ui, screen, s,
                view_layout_frame && !controller_layout_chrome_frame)
        } else {
            (98.0 * s).min(screen.height() * 0.32).max(0.0)
        };
        let hint_h = if steam_skin {
            steam_ui::chrome::reserved_footer_height(self, ui, screen, s)
        } else {
            hint_bar_height(screen, s)
        };
        let view = Rect::from_min_max(pos2(screen.left(), screen.top() + top_h), pos2(screen.right(), screen.bottom() - hint_h));
        self.preferred = None;
        if !self.news_entries.is_empty() {
            self.sync_news_scope(screens::news_scope(app).as_ref());
        }

        let key = format!("{}/page", self.page_state_key());
        let pos = self.scroll.get(&key).map(|sc| sc.pos).unwrap_or(0.0);
        let scroll_pos = match self.page() {
            Page::Settings => self.scroll.get(&format!("{}/rows", self.page().key())).map(|sc| sc.pos).unwrap_or(0.0),
            Page::ProfileEdit => self.profile.edit.body_scroll.pos,
            _ => pos,
        };
        let focus_in_bar = self.focus.current.is_some_and(is_bar_id);
        let pointer_at_top = !overlay_blocks_bg
            && ui.input(|i| i.pointer.latest_pos().is_some_and(|p| p.y <= screen.top() + 32.0 * s));
        let target_hide = if steam_skin || focus_in_bar || pointer_at_top {
            0.0
        } else {
            ((scroll_pos - 12.0 * s) / (top_h * 0.85).max(1.0)).clamp(0.0, 1.0)
        };
        let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
        if reduced_motion {
            self.bar_hide = target_hide;
        } else {
            let dt = ui.input(|i| i.stable_dt.min(0.1));
            let k = 1.0 - (-dt * 14.0).exp();
            self.bar_hide += (target_hide - self.bar_hide) * k;
            if (target_hide - self.bar_hide).abs() < 0.005 {
                self.bar_hide = target_hide;
            } else {
                ui.ctx().request_repaint();
            }
        }

        // Steam TopLevelTransition paints the native page once at its real
        // input geometry. The optional outgoing picture contains no handlers.
        let top_elapsed=now-self.page_since;
        let (top_boundary, top_boundary_blocked) = steam_ui::content_transition::tab_motion_boundary(&ctx);
        let top_enabled=steam_skin && self.active && !self.in_game() && !overlay_blocks_bg
            && !self.launch_dialog && self.game_gear_menu.is_none() && self.shortcut_picker.is_none()
            && !self.guide_chord_sheet && ui.is_enabled() && ui.is_visible() && ui.is_rect_visible(view)
            && handoff::focused(&ctx) && !reduced_motion && !app.exiting
            && !self.settings.ensure_accessibility_loaded().high_contrast
            && !steam_ui::modals::zoo::motion_low_power() && top_level_route(&self.page())
            && !top_input.pointer && !top_input.confirm_keys && !top_pointer.any() && !top_boundary_blocked;
        let top_scope=top_enabled.then_some(TopLevelScope{
            owner:(app.state.steam_id,app.state.phase==client::state::Phase::LoggedIn),
            login_epoch: app.state.launch_epoch,
            text_pct: steam_ui::settings_paint::native_text_scale_pct(&ctx),
            viewport: ctx.viewport_id(),
            boundary: top_boundary,
            pane:view,pixels_per_point:ctx.pixels_per_point(),layer:ui.layer_id(),
        });
        self.top_level_motion.observe(top_scope,self.page_focus_epoch,ctx.cumulative_frame_nr(),top_elapsed);
        let (top_exit,top_enter)=if self.top_level_motion.sliding {
            top_level_poses(top_elapsed)
        } else {(None,TopLevelPose::SETTLED)};
        // The first animated frame can begin after input navigation. Even
        // if a widget's own handler checks raw focus, there is no live press
        // or shortcut behind a translated/transparent page. Disable the
        // real page Ui without dimming the animation's authored paint.
        let top_block_body = self.top_level_motion.sliding || top_input.blocks_activation();
        if top_input.unsettled && !self.top_level_motion.sliding {
            // A last translated frame can precede this settled paint. The
            // block is retired when a subsequent frame is actually painted.
            ctx.request_repaint();
        }
        if top_block_body {
            self.focus.pause_frame();
            (x, y, lt, rt, lb, rb, start) = (false, false, false, false, false, false, false);
            stick_scroll = 0.0;
        }
        // Legacy Aurora retains its own slide. Steam keeps the exact same
        // page/scroll/input coordinates and applies its CSS pose to paint.
        let e=if steam_skin {top_enter.alpha} else {motion_since(ui,self.page_since,0.32,reduced_motion)};
        let dx=if steam_skin {0.0} else {(1.0-e)*80.0*s*self.slide};
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let root_caret_scope = {
            let clear = osk_active && !app.demo && !app.exiting
                && !private_beta_owned && !private_beta_fenced && !reader_frame_covered
                && !status_typing && !owns_launch_edit && !view_layout_frame
                && !top_block_body && !restoring_controller_parent && !top_input.pointer
                && !osk_input.back && !osk_input.toggle && !osk_input.rt && !osk_input.confirm
                && !ctx.will_discard() && ctx.viewport_id() == egui::ViewportId::ROOT
                && ui.is_enabled() && ui.is_visible() && ui.is_rect_visible(screen)
                && handoff::focused(&ctx);
            let scope = clear.then(|| self.ordinary_launcher_caret_scope(
                &app.state, &page, input_page_epoch, caret_owner_login)).flatten();
            osk::set_launcher_caret_scope(&ctx, scope, screen, s);
            scope
        };
        let mut content=paint::faded(ui,screen,if steam_skin {1.0} else {e.max(0.0)});
        if chat_pointer_fenced || collection_pointer_fenced {
            // Still register exact restored token geometry, without arming
            // clicks or giving a moving pointer the just-restored focus.
            self.focus.suppress_drawer_pointer();
        }
        if overlay_blocks_bg {
            let ordinary_library = steam_skin && !other_cover_blocks_bg
                && self.library_filter_drawer.is_some() && !app.demo && !app.exiting
                && !self.settings.ensure_accessibility_loaded().high_contrast;
            self.disable_covered_launcher_body(&mut content, other_cover_blocks_bg, ordinary_library);
        } else if top_block_body || restoring_controller_parent {
            disable_top_level_ui(&mut content);
        } else if chat_back_frame && content.is_enabled() {
            let paint_only = (ctx.cumulative_frame_nr(), self.page_focus_epoch);
            ctx.data_mut(|d| d.insert_temp(Id::unique("bp-chat-back-paint-only"), paint_only));
            disable_top_level_ui(&mut content);
        }
        let clip_top = if steam_skin {
            screen.top()
        } else {
            screen.top() + (top_h - 28.0 * s).max(0.0) * (1.0 - self.bar_hide)
        };
        let mut page_view = view.translate(vec2(dx, 0.0));
        if osk_active && (status_typing || page.library_field() || matches!(page, Page::GameManage(_) | Page::Profile(_) | Page::ProfileGames(_) | Page::ProfileEdit)) {
            let visible_bottom = screen.bottom() - osk::overlay_height_for_ctx(&ctx, screen, s, &self.osk);
            page_view.max.y = page_view.bottom().min(visible_bottom).max(page_view.top());
        }
        content.set_clip_rect(Rect::from_min_max(
            pos2(screen.left(), clip_top),
            pos2(screen.right(), page_view.bottom()),
        ));
        // Same-frame companion to the actual Settings renderer's rail trace.
        // Its first 8 changed geometry samples may end before the slide settles.
        // This log is explicitly transform-only; it never estimates a rail edge.
        if steam_skin && !self.in_game() && self.page() == Page::Settings
            && steam_ui::settings_paint::launcher_rail_trace_enabled()
        {
            use std::sync::atomic::AtomicU8;
            static TRANSFORMS: AtomicU8 = AtomicU8::new(0);
            let ppp = ctx.pixels_per_point();
            let content_left = ctx.content_rect().left();
            if ppp.is_finite() && ppp > 0.0 && dx.is_finite() && content_left.is_finite()
                && page_view.is_finite()
                && let Some(phase) = tb0c_settings_transform_phase(&TRANSFORMS, e)
            {
                tracing::info!(frame = ctx.cumulative_frame_nr(), scope = "settings_transform",
                    phase, transition_started_at = self.page_since, transition_progress = e,
                    pixels_per_point = ppp, page_slide_px = dx * ppp,
                    base_view_left_px = (view.left() - content_left) * ppp,
                    view_left_px = (page_view.left() - content_left) * ppp,
                    user_scale = app.prefs.bigpicture_scale, frame_scale = s,
                    transform_only = true, rail_measured = false, "tb0c_settings_frame_transform");
            }
        }
        let visible_h = page_view.height();
        let pad = side_pad(screen, s, self.deck_mode(), layout_zoom(ui.ctx()));
        // Only project these edges into the existing page action frame, never
        // into global shortcuts, a cover, or a new visit entered by this batch.
        if typing && !private_beta_owned && !overlay_blocks_bg && !top_block_body
            && content.is_enabled() && !had_user_input && !app.exiting
            && (!chat || app.demo || self.drafts.accepts_editor_input(&app.state))
        {
            let (keyboard_x, keyboard_y) =
                self.take_editor_footer_presses(&ctx, &page, input_page_epoch, editor_footer_ime_fenced);
            if let Some(action) = keyboard_x.then_some(Press::X).or(keyboard_y.then_some(Press::Y)) {
                self.gap6_keyboard_edge();
                self.flash = Some((action, now));
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            }
            x |= keyboard_x;
            y |= keyboard_y;
        }
        // A previous Settings visit, cover or in-pass navigation is not an
        // authorization for Storage. Recheck before passing the sole edge.
        let storage_shortcut_candidate = storage_shortcut_ready
            && page == Page::Settings && self.page() == page
            && self.page_focus_epoch == input_page_epoch
            // preferred is deliberately cleared at draw start. Do not
            // reread the old rail sentinel here; C12 validates the actual
            // section and copy against this pass's witness.
            && self.w21_settings_body_confirm_scope() && handoff::focused(&ctx)
            && !steam_ui::chrome::footer_cover_owns_input(self, &ctx)
            && !overlay_blocks_bg && !top_block_body && content.is_enabled()
            && content.is_visible() && !app.exiting && (x ^ y);
        if storage_shortcut_page && !storage_shortcut_candidate {
            x = false;
            y = false;
        }
        let mut f = Frame { app, actions, t: t.clone(), s, view: page_view, pad, now, x, y, lt, rt, lb, rb, start, stick_scroll };

        self.background(ui, &f);
        self.osk.field_rect = None;
        self.header_bg_opacity = DEFAULT_HEADER_BG_OPACITY;
        let pin_policy_before = self.pin_controller.as_ref().map(|c| c.policy());
        // Capture the actual painted visit after any input-time navigation.
        let painted_page = self.page();
        let painted_focus_epoch = self.page_focus_epoch;
        self.observe_reader_privacy(&ctx, f.app);
        let speech_page_scope = (!speech_sensitive_at_start && !overlay_blocks_bg && !view_layout_frame)
            .then(|| self.public_reader_scope(&ctx, f.app, focus::reader::Layer::Page)).flatten();
        focus::reader::begin_layer(&ctx, speech_page_scope);
        let motion_layer=content.layer_id();
        let top_paint=self.top_level_motion.scope.is_some().then(||ctx.graphics_mut(|g| {
            let list=g.entry(motion_layer);
            let start=list.next_idx();
            if let Some(pose)=top_exit {
                for saved in &self.top_level_motion.outgoing {
                    let mut entry=saved.clone();
                    top_level_pose_shape(&mut entry,screen,pose);
                    if entry.clip_rect.is_positive() && !matches!(entry.shape,egui::Shape::Noop) {
                        let idx=list.add(entry.clip_rect,entry.shape);
                        list.mutate_shape(idx,|item|item.transform_after_tessellation=entry.transform_after_tessellation);
                    }
                }
            }
            (start,list.next_idx())
        }));
        if qa_state::downloads_frame_enabled() {
            let visible_body = steam_skin && !overlay_blocks_bg && !top_block_body
                && content.is_enabled() && content.is_visible() && content.is_rect_visible(page_view)
                && content.opacity() >= 0.99 && handoff::focused(&ctx);
            qa_state::begin_downloads_draw(self, visible_body);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            qa_state::mark_search_origin(&ctx, self, visible_body);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            qa_state::mark_downloads_pass(&ctx);
        }
        self.news_body_unavailable = false;
        let settings_confirm_candidate = press && !overlay_blocks_bg && !top_block_body
            && content.is_enabled() && painted_page == Page::Settings
            && painted_focus_epoch == input_page_epoch;
        let confirm_nonbody_move = defer_settings_confirm_destination
            && !deferred_settings_body_confirm && !self.w21_settings_body_confirm_scope();
        if painted_page == Page::Settings {
            // Drop any stale producer state before drawing this visit.
            let _ = w21_take_settings_body_confirm(&ctx);
        }
        self.publish_running_achievement_frame(&ctx,f.app,!overlay_blocks_bg&&!top_block_body
            && content.is_enabled()&&content.is_visible()&&handoff::focused(&ctx));
        self.publish_launcher_achievement_frame(&ctx,f.app,!overlay_blocks_bg&&!top_block_body
            &&content.is_enabled()&&content.is_visible()&&handoff::focused(&ctx));
        let height = screens::draw(self, &mut content, &mut f, pos);
        // C12 certifies the actual one-pass review admission. It can navigate
        // to the existing review UI, so the original page's post-draw receipt,
        // not the destination page or the raw X/Y edge, owns the cue.
        if storage_shortcut_candidate && painted_page == Page::Settings
            && Self::storage_shortcut_cue_once(&ctx, self.settings_storage_action_accepted(&ctx))
        {
            nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
        }
        if let Some(intent) = self.status_intent.take() {
            if !overlay_blocks_bg && !top_block_body && content.is_enabled() && content.is_visible()
                && self.page_focus_frame_current(&painted_page, painted_focus_epoch)
                && self.page_focus_epoch == input_page_epoch && self.page() == page
                && !f.lb && !f.rb && !f.start {
                self.apply_status_intent(intent, f.app, &ctx);
            }
        }
        if let Some(cue)=self.finish_running_achievement_frame(&ctx){
            nav_sound::play_with_policy(cue,nav_sounds);
        }
        if let Some(cue)=self.finish_launcher_achievement_frame(&ctx,&f.app.state){
            nav_sound::play_with_policy(cue,nav_sounds);
        }
        self.finish_controller_property_return(ctx.will_discard());
        if let Some(row) = restored_note_focus
            && !overlay_blocks_bg && !top_block_body && content.is_enabled()
            && self.page_focus_frame_current(&painted_page, painted_focus_epoch)
            && self.steam_detail_tab == steam_ui::detail::DetailTab::YourStuff
            && self.focus.exists(row)
        {
            // The original row registers even outside the clip. The existing
            // Focus/DetailReveal path below scrolls it into the live body.
            self.focus.current = Some(row);
            self.focus.by_pointer = false;
            self.focus.moved = true;
        }
        if painted_page == Page::Settings {
            let accepted = w21_take_settings_body_confirm(&ctx);
            if settings_confirm_candidate
                && ((deferred_settings_body_confirm || defer_settings_confirm_destination) && accepted
                    || confirm_nonbody_move && !self.w21_settings_body_confirm_scope())
            {
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            }
        }
        let general_margin = steam_ui::game_menus::general_reveal_margin(&ctx, &self.page());
        let detail_reveal = steam_ui::detail::detail_reveal(&ctx, &painted_page, painted_focus_epoch)
            .filter(|_| steam_skin && self.page_focus_frame_current(&painted_page, painted_focus_epoch));
        overlay_blocks_bg |= settings::settings_dropdown_visible(self);
        if let Some((start,live))=top_paint {
            let (boundary, blocked) = steam_ui::content_transition::tab_motion_boundary(&ctx);
            let current_domain = self.top_level_motion.scope.is_some_and(|scope|
                scope.login_epoch == f.app.state.launch_epoch
                    && scope.owner == (f.app.state.steam_id, f.app.state.phase == client::state::Phase::LoggedIn)
                    && scope.text_pct == steam_ui::settings_paint::native_text_scale_pct(&ctx)
                    && scope.viewport == ctx.viewport_id() && scope.boundary == boundary && !blocked);
            if !current_domain || overlay_blocks_bg || !self.active || self.launch_dialog
                || settings::quick_chat_host::private_surface(self,&ctx)
                || !self.page_focus_frame_current(&painted_page,painted_focus_epoch) {
                // A draw-time navigation or new cover retires old visuals.
                ctx.graphics_mut(|g| {
                    let list=g.entry(motion_layer);
                    for i in start.0..live.0 {
                        list.mutate_shape(egui::layers::ShapeIdx(i),|s|s.shape=egui::Shape::Noop);
                    }
                });
                self.top_level_motion=TopLevelMotion::default();
            } else {
                self.top_level_motion.painted=ctx.graphics_mut(|g| {
                    let list=g.entry(motion_layer);
                    let end=list.next_idx().0;
                    if top_enter!=TopLevelPose::SETTLED {
                        for i in live.0..end {
                            list.mutate_shape(egui::layers::ShapeIdx(i),|s|top_level_pose_shape(s,screen,top_enter));
                        }
                    }
                    capture_top_level_paint(list.all_entries(), start.0, live.0, end, top_enter)
                });
                self.top_level_motion.painted_frame = Some(root_frame);
                if ctx.will_discard() {
                    self.top_level_motion.painted.clear();
                }
                if let Some(delay) = top_level_repaint_delay(self.top_level_motion.sliding, top_elapsed) {
                    ctx.request_repaint_after(delay);
                }
            }
        }
        if self.pin_controller.as_ref().map(|c| c.policy()) != pin_policy_before {
            self.persist_pin_controller();
        }
        // If Settings toggled the visual skin live during this frame, sync `self.skin`,
        // `ctx` temp data, global `egui::Style`, and frame flag immediately.
        self.sync_skin_with_ctx(&ctx);
        // If Settings toggled A/B swap (or repeat/stick tuning) during this frame,
        // propagate immediately before hint_bar / OSK render so labels stay in lockstep.
        if self.sync_input_tuning(
            f.app.prefs.bigpicture_swap_ab,
            f.app.prefs.bigpicture_repeat,
            f.app.prefs.bigpicture_stick,
        ) {
            ctx.request_repaint();
        }
        // A same-page read-only transition may return a zero-height retired
        // surface. Never clamp the restored parent scroll against that frame.
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let view_layout_transition = screens::controller_view::transition_frame(self, &ctx)
            || screens::controller_templates_preview::transition_frame(self, &ctx);
        #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
        let view_layout_transition = false;
        // Scroll the page: follow the focus, right-stick, or mouse wheel (only while no drawer/OSK blocks background).
        if !self.news_body_unavailable && !drawer_open && !view_layout_transition && !reader_frame_covered
            && !root_return_fenced && !top_input.pointer
            && !steam_ui::game_menus::private_beta_input_fenced(&ctx)
            && !settings::quick_chat_host::fenced(&ctx)
            && self.page_focus_frame_current(&painted_page, painted_focus_epoch)
        {
            let page_has_own_scroll = matches!(self.page(), Page::Settings | Page::ProfileEdit);
            let mut wheel = if restoring_controller_parent { 0.0 } else { ui.input(|i| i.smooth_scroll_delta.y) };
            if native_reader && wheel != 0.0 && ui.rect_contains_pointer(view) && !page_has_own_scroll {
                if reader_frame_marked(&ctx, "wheel") {
                    wheel = 0.0;
                } else {
                    mark_reader_frame(&ctx, "wheel");
                }
            }
            let moved = self.focus.moved;
            let focused = self.focus.focused();
            let home_news_anchor = if self.is_steam_home_page() && !osk_active && !overlay_blocks_bg
                && wheel == 0.0 && f.stick_scroll == 0.0 {
                self.steam_home_navigation.news_reveal(&self.focus)
            } else { None };
            let detail_step = if steam_skin && matches!(self.page(), Page::Game(_))
                && self.page() == page && !overlay_blocks_bg && !self.launch_dialog
                && !self.focus.current.is_some_and(is_bar_id) {
                detail_edge_step(dir, moved, height, visible_h, s)
            } else { 0.0 };
            let focused_id = self.focus.current;
            let sc = self.scroll.entry(key).or_default();
            sc.target += match (detail_reveal, focused_id, focused) {
                (Some(g), Some(id), Some((r, Place::Page))) => g.edge_delta(sc.target, id, r, detail_step),
                _ => detail_step,
            };
            if wheel != 0.0 && ui.rect_contains_pointer(view) && !page_has_own_scroll {
                sc.target -= wheel;
            }
            if f.stick_scroll != 0.0 && !page_has_own_scroll {
                sc.target += f.stick_scroll;
            }
            if osk_active && !page_has_own_scroll && let Some(field) = self.osk.take_field_reveal() {
                let top = field.top() - view.top() + pos;
                sc.reveal(top, top + field.height(), visible_h, 16.0 * s);
            }
            if !osk_active && !page_has_own_scroll && let (true, Some((r, Place::Page))) = (moved, focused) {
                if let (Some(g), Some(id)) = (detail_reveal, focused_id) {
                    g.reveal(sc, id, r);
                } else {
                    let top = r.top() - (view.top() - sc.pos);
                    sc.reveal(top, top + r.height(), view.height(), general_margin.unwrap_or(view.height() * 0.2));
                    // Near the start: show the very top (the page title, the hero).
                    if general_margin.is_none() && qa_reveal_may_snap_to_top(sc.target, top, r.height(), view.height(), s) {
                        sc.target = 0.0;
                    }
                }
            }
            if moved && let Some(offset) = home_news_anchor { sc.target = offset; }
            sc.clamp(height, visible_h);
            sc.step(ui);
        }

        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let view_layout_live = screens::controller_view::is_open(self)
            || screens::controller_templates_preview::is_open(self);
        #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
        let view_layout_live = false;
        let controller_layout_chrome_live = self.controller_view_chrome_active();
        // Reserve, backdrop and chrome must refer to the same painted visit.
        // A view opened during body paint gets its own bars on the next pass;
        // a closed/revoked view cannot reactivate its parent's chrome now.
        let controller_layout_bars = controller_layout_chrome_frame && controller_layout_chrome_live;
        let draw_header = self.bar_hide < 0.99
            && (controller_layout_bars || (!controller_layout_chrome_frame && !view_layout_frame && !view_layout_live));
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        {
            // Body rendering can navigate, change login or open another modal.
            // Retire the old one-pass permission before chrome can consume it.
            let scope = root_caret_scope.filter(|scope| draw_header
                && !view_layout_transition && !view_layout_live && !f.app.demo && !f.app.exiting
                && !steam_ui::game_menus::private_beta_input_fenced(&ctx)
                && !settings::quick_chat_host::fenced(&ctx)
                && !ctx.will_discard() && handoff::focused(&ctx)
                && self.ordinary_launcher_caret_scope(&f.app.state, &page,
                    input_page_epoch, caret_owner_login) == Some(*scope));
            osk::set_launcher_caret_scope(&ctx, scope, screen, s);
        }
        if draw_header {
            let mut bar_ui = paint::faded(ui, screen, (1.0 - self.bar_hide).clamp(0.0, 1.0));
            if controller_layout_bars {
                // Real current status ink, no new header targets during the
                // read-only layout visit, including pointer, B and modal edges.
                disable_top_level_ui(&mut bar_ui);
            } else if overlay_blocks_bg {
                bar_ui.disable();
            } else if restoring_controller_parent || top_input.pointer || root_return_fenced
                || steam_ui::game_menus::private_beta_input_fenced(&ctx)
                || settings::quick_chat_host::fenced(&ctx) {
                // A held pointer can cross into the stationary chrome; do not
                // turn its release into a fresh navigation action there.
                disable_top_level_ui(&mut bar_ui);
            }
            self.top_bar(&mut bar_ui, &mut f, screen, top_h, -top_h * self.bar_hide);
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        osk::set_launcher_caret_scope(&ctx, None, screen, s);
        if self.clock_recovery_banner_visible() && !overlay_blocks_bg && !view_layout_live && !view_layout_frame {
            self.paint_clock_recovery_banner(ui, &f, screen, top_h);
        }
        if !self.active {
            return;
        }
        if self.retire_stale_page_focus_frame(&painted_page, painted_focus_epoch) {
            ctx.request_repaint();
        } else if !overlay_blocks_bg && !view_layout_transition {
            let first: Vec<Id> = self.preferred.into_iter().collect();
            let bar_fallback = if self.is_steam_skin() {
                top_search_id()
            } else {
                tab_id(self.tab)
            };
            let assigned = self.focus.end(&first, bar_fallback);
            if assigned && !self.news_body_unavailable
                && let Some((r, Place::Page)) = self.focus.focused()
            {
                let key = format!("{}/page", self.page_state_key());
                let sc = self.scroll.entry(key).or_default();
                if let (Some(g), Some(id)) = (detail_reveal, self.focus.current) {
                    // sc.step above may already have moved pos. Geometry is
                    // relative to the actual earlier paint, not this new pos.
                    g.reveal(sc, id, r);
                } else {
                    let top = r.top() - (view.top() - sc.pos);
                    sc.reveal(top, top + r.height(), view.height(), general_margin.unwrap_or(view.height() * 0.2));
                    if general_margin.is_none() && qa_reveal_may_snap_to_top(sc.target, top, r.height(), view.height(), s) {
                        sc.target = 0.0;
                    }
                }
                sc.clamp(height, view.height());
                ui.ctx().request_repaint();
            }
            if self.is_steam_skin() && self.page() == Page::Settings {
                self.focus.hide_ring();
            }
            let ring_clip = match (detail_reveal, self.focus.current) {
                (Some(g), Some(id)) => content.clip_rect().intersect(g.ring_clip(id)),
                _ => content.clip_rect(),
            };
            self.focus.paint_ring(ui, &t, s, 12.0 * s, ring_clip);
        }
        let drawer_screen = Rect::from_min_max(screen.min, pos2(screen.right(), view.bottom().max(screen.top())));
        // Chrome/body input may have opened a covering owner after the
        // page offer. Observe it before any drawer or modal can close it.
        self.observe_reader_privacy(&ctx, f.app);
        let modal_covers_drawers = self.pin_modal_open() || self.cloud_conflict.is_open() || self.launch_dialog || self.activate_product.is_open();
        let root_drawer_fenced = root_drawer_changed || root_drawer_reopening || root_return_replay
            || (steam_launcher && (top_input.pointer || top_input.confirm_keys));
        if !modal_covers_drawers && self.menu.is_some() {
            let speech_menu_scope = (!speech_sensitive_at_start && !launch_menu_input.blocks_activation() && !root_drawer_fenced)
                .then(|| self.public_reader_scope(&ctx, f.app, focus::reader::Layer::Menu)).flatten();
            focus::reader::begin_layer(&ctx, speech_menu_scope);
            // Use the aperture reserved for the painted ROOT bars, not a
            // second header calculation on the already shortened drawer rect.
            let chrome_body = steam_ui::chrome::root_launcher_geometry_scale(&ctx).map(|_| view);
            if launch_menu_input.blocks_activation() || root_drawer_fenced {
                ui.scope(|ui| {
                    disable_top_level_ui(ui);
                    menu::show_with_picture_scale(self, ui, &mut f, drawer_screen, picture_scale, chrome_body);
                });
            } else {
                menu::show_with_picture_scale(self, ui, &mut f, drawer_screen, picture_scale, chrome_body);
            }
        }
        if !modal_covers_drawers && self.quick_access.is_some() {
            let speech_qam_scope = (!speech_sensitive_at_start && !launch_menu_input.blocks_activation() && !root_drawer_fenced)
                .then(|| self.public_reader_scope(&ctx, f.app, focus::reader::Layer::Qam)).flatten();
            focus::reader::begin_layer(&ctx, speech_qam_scope);
            // Once per process on the first native launcher QAM admission.
            // The rail is measured separately by the actual Settings renderer.
            static FIRST_QAM_GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if self.is_steam_skin() && !self.in_game()
                && !FIRST_QAM_GATE.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                let (high_contrast, ui_text_scale_pct) = {
                    let acc = self.settings.ensure_accessibility_loaded();
                    (acc.high_contrast, acc.ui_text_scale_pct)
                };
                // Decouple launcher chrome gates from `aurora_decky_live_high_contrast`
                // (FPS counter high-contrast ink); rely solely on `accessibility.high_contrast`.
                let (native_qam, launcher_material) = self.tb0c_qam_gate_snapshot(&ctx, high_contrast);
                let live_scale_pct = ctx.data(|d| d.get_temp::<u8>(Id::unique("aurora_decky_live_scale_pct")));
                tracing::info!(frame = ctx.cumulative_frame_nr(), scope = "qam_gate",
                    standard = !high_contrast && ui_text_scale_pct == 100,
                    acc_high_contrast = high_contrast, ui_text_scale_pct,
                    fps_high_contrast = f.app.prefs.fps_high_contrast,
                    user_scale = f.app.prefs.bigpicture_scale, live_scale_pct = ?live_scale_pct,
                    native_qam, launcher_material, rail_right_px = ?Option::<f32>::None,
                    rail_source = "settings_renderer_only", eligibility_only = true, "tb0c_launcher_gates");
            }
            // The launcher QAM is not page content. Pass the full output for
            // scale and the same chrome-bounded view that ROOT just laid out.
            let launcher_qam = quick_access::LauncherQamFrame {
                full: screen,
                body: view,
                picture_scale,
                auto_view: root_view_scale.committed.is_some_and(|view| view.is_auto()),
            };
            if launch_menu_input.blocks_activation() || root_drawer_fenced {
                ui.scope(|ui| {
                    disable_top_level_ui(ui);
                    quick_access::show(self, ui, &mut f, drawer_screen, launcher_qam);
                });
            } else {
                quick_access::show(self, ui, &mut f, drawer_screen, launcher_qam);
            }
        }
        if modal_covers_drawers && let Some(gear) = self.game_gear_menu.as_mut() {
            gear.retire_account_privacy();
        }
        if !modal_covers_drawers && let Some(mut gear) = self.game_gear_menu.take() {
            let mut gear_model = screens::build_gear_menu_model(self, &mut f, gear.app_id);
            let keyboard = self.gap6_keyboard_hints(f.app.prefs.bigpicture_hints);
            let gap6_page = match self.page() {
                Page::Game(id) => id == gear.app_id,
                Page::Tab(Tab::Library) => !self.library_search_open
                    && self.steam_library_tab == steam_ui::library::LibraryTab::AllGames,
                Page::Tab(Tab::Home) => true,
                _ => false,
            };
            if gap6_page && !gear_model.is_soundtrack && gear.view == steam_ui::game_menus::GearMenuView::Root
                && steam_ui::chrome::gap6_keyboard_unit(self, ui, screen, s, keyboard).is_some()
            {
                gear_model.gap6_keyboard_play = Some(gear_model.installed && screens::gap6_can_play(self, &mut f, gear.app_id));
            }
            let detail_launcher_gear = self.is_steam_skin()
                && matches!(self.page(), Page::Game(id) if id == gear.app_id)
                && !self.in_game() && !gear_model.is_soundtrack;
            let gear_scale = steam_ui::game_menus::launcher_detail_panel_scale(
                drawer_screen, s, ui.ctx().pixels_per_point(), detail_launcher_gear,
            );
            if detail_launcher_gear {
                steam_ui::game_menus::paint_launcher_detail_gear_header(
                    self, ui, drawer_screen, gear_scale, now, &gear,
                );
            }
            gear.observe_login(f.app.state.steam_id, f.app.state.launch_epoch);
            gear.sync_account_privacy(self, ui, &f, &gear_model);
            let (action, close) = steam_ui::game_menus::draw_gear_menu(
                &mut gear,
                ui,
                drawer_screen,
                gear_scale,
                now,
                0.0,
                &gear_model,
            );
            // The provider grants one receipt only to an actually accepted
            // controller action; pointer confirmation is already local.
            if gear.take_accepted_confirm() {
                nav_sound::play_with_policy(nav_sound::Cue::Confirm, nav_sounds);
            }
            if close {
                gear.retire_account_privacy();
                self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
                ctx.request_repaint();
            } else {
                self.game_gear_menu = Some(gear);
            }
            if let Some(act) = action {
                screens::apply_gear_menu_action(self, ui, &mut f, act);
            }
        }
        if !modal_covers_drawers && let Some(mut drawer) = self.library_filter_drawer.take() {
            let gap16 = !f.app.demo && self.is_steam_skin() && !drawer.is_sort_menu()
                && !self.settings.ensure_accessibility_loaded().high_contrast;
            let shared_model = cached_launcher_drawer_model(self, ui, &mut f, gap16);
            let fresh_model;
            let lib_model = if let Some(model) = shared_model.as_deref() {
                model
            } else {
                fresh_model = screens::build_library_model_impl(self, ui, &mut f, gap16);
                &fresh_model
            };
            let (action, close, batch) = steam_ui::library::draw_library_overlay_with_filter_batch(
                &mut drawer,
                ui,
                drawer_screen,
                s,
                now,
                lib_model,
                gap16,
            );
            if close {
                self.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
                ctx.request_repaint();
            } else {
                self.library_filter_drawer = Some(drawer);
            }
            // Each filter action reads and writes the current owner-bound
            // library view. Drain the accepted batch in this same frame,
            // after close and before any subsequent model/paint.
            for act in library_overlay_actions(action, close, batch) {
                screens::apply_library_action(self, ui, &mut f, act);
            }
        }
        self.observe_reader_privacy(&ctx, f.app);
        if self.cloud_conflict.is_open() && !self.pin_modal_open() {
            cloud_conflict::show(self, ui, &mut f, drawer_screen, &conflict_presses);
            self.sync_modal_focus_arbitration();
        }
        if !self.cloud_conflict.is_open() && !self.pin_modal_open() && !self.launch_dialog && self.activate_product.is_open() {
            activate_product::show(self, ui, &mut f, drawer_screen, &activate_presses);
        }
        if let Some(mut modal) = self.pin_modal.take()
        {
            let frame_nr = ctx.cumulative_frame_nr();
            modal.feed_presses(&pin_presses, frame_nr);
            let mut ctrl = self
                .pin_controller
                .take()
                .unwrap_or_else(system::family_pin::PinLockController::unconfigured);
            let now_secs = pin_modal::current_unix_secs();
            let outcome = modal.show(self, ui, &f, &mut ctrl, now_secs);
            self.pin_controller = Some(ctrl);
            match outcome {
                pin_modal::PinModalOutcome::Pending => {
                    self.pin_modal = Some(modal);
                }
                pin_modal::PinModalOutcome::Unlocked => {
                    modal.wipe_draft();
                    self.persist_pin_controller();
                    f.actions.push(Action::Toast(t!("Unlock Family View").to_owned()));
                }
                pin_modal::PinModalOutcome::Configured => {
                    modal.wipe_draft();
                    self.persist_pin_controller();
                    let notice = modal
                        .status_notice()
                        .unwrap_or_else(|| t!("PIN saved securely on this device"));
                    f.actions.push(Action::Toast(notice.to_owned()));
                }
                pin_modal::PinModalOutcome::Disabled => {
                    modal.wipe_draft();
                    self.persist_pin_controller();
                    f.actions.push(Action::Toast(t!("Family View PIN").to_owned()));
                }
                pin_modal::PinModalOutcome::Cancelled => {
                    modal.wipe_draft();
                    self.persist_pin_controller();
                }
            }
            // Intent/lifecycle can invalidate an old result, but cannot
            // remove a still-required current challenge.
            self.ensure_mandatory_pin_prompt(now_secs);
        }
        self.sync_modal_focus_arbitration();
        if let Some(msg) = self.pin_pending_toast.take() {
            f.actions.push(Action::Toast(msg));
        }
        if let Some(msg) = self.chat_navigation_notice.take() {
            f.actions.push(Action::Toast(msg));
        }
        // Sealing is part of the actual opening frame, after either Properties
        // layout created the draft, before any submit can be consumed.
        if let Page::GameManage(id) = page
            && self.page() == page
            && self.manage.launch.as_ref().is_some_and(|edit| edit.needs_snapshot()) {
            let (owner, epoch) = (f.app.state.steam_id, f.app.state.launch_epoch);
            let saved = screens::with_library(f.app, f.actions, |lib, _|
                lib.launch_options_snapshot(owner, id)).flatten();
            if let Some(edit) = self.manage.launch.as_mut() {
                edit.seal(owner, id, epoch, saved);
            }
        }
        let private_beta_fenced = steam_ui::game_menus::private_beta_input_fenced(&ctx)
            || settings::quick_chat_host::fenced(&ctx);
        if !private_beta_fenced && !drawer_open && !self.cloud_conflict.is_open()
            && !self.pin_modal_open() && !self.launch_dialog && self.osk_open() {
            let overlay_page = self.page();
            let status_keyboard = !self.activate_product.is_open() && self.status_editing_for(&overlay_page);
            // A same-frame navigation, cover or chat handoff must not lend
            // the earlier composer's language policy to a different field.
            let live_chat_pinyin = !local_keyboard && !f.app.demo && !f.app.exiting
                && self.launcher_chat_pinyin(&f.app.state, &ctx, &overlay_page);
            if live_chat_pinyin != ordinary_chat_pinyin {
                let achievement_keyboard = self.launcher_achievement_edit.as_ref()
                    .is_some_and(|edit| edit.scope.page_current(self));
                self.osk.configure_launcher_pinyin(
                    live_chat_pinyin || achievement_keyboard || launcher_pinyin_search_field(
                        &overlay_page, self.library_search_open, status_keyboard, true),
                    self.activate_product.is_open() || self.pin_modal_open() || private_beta_fenced,
                    chinese_ui,
                );
            }
            let go_label = if self.activate_product.is_open() {
                t!("Done")
            } else if self.launcher_achievement_edit.is_some() {
                t!("Search")
            } else if status_keyboard {
                t!("Review")
            } else {
                match self.page() {
                    Page::Search | Page::ProfileGames(_) => t!("Search"),
                    Page::Chat(_) => t!("Send"),
                    Page::GameManage(_) => t!("Save"),
                    Page::Game(_) => t!("Send"),
                    Page::Profile(_) => t!("Post comment"),
                    _ => t!("Done"),
                }
            };
            if status_keyboard && let Some(draft) = self.detail_status.as_ref() {
                // A real, scale-aware editor immediately above the OSK even
                // when the Activity entry is below today's page scroll.
                let keyboard_top = screen.bottom() - osk::overlay_height_for_ctx(&ctx, screen, s, &self.osk);
                let width = (820.0*s).min(screen.width()-24.0*s).max(1.0);
                let bottom = keyboard_top.max(screen.top()+1.0);
                let rect = Rect::from_min_max(pos2(screen.center().x-width/2.0,(bottom-76.0*s).max(screen.top())),
                    pos2(screen.center().x+width/2.0,bottom));
                let p = ui.painter().with_clip_rect(rect);
                p.rect_filled(rect, egui::CornerRadius::ZERO, Color32::from_rgb(27,31,40));
                paint::line(&p,pos2(rect.left()+10.0*s,rect.top()+4.0*s),Align2::LEFT_TOP,
                    t!("Status draft · Friends"), w::font(15.0*s),Color32::WHITE,(width-20.0*s).max(1.0));
                let inner = Rect::from_min_max(pos2(rect.left()+10.0*s,(rect.top()+27.0*s).min(rect.bottom())),
                    pos2((rect.right()-10.0*s).max(rect.left()+10.0*s),rect.bottom()));
                osk::paint_single_line_field(&p,inner,&draft.text,t!("Write your status…"),w::font(18.0*s),
                    &t,now,true,self.osk.caret,self.osk.selected_all);
            }
            if let Some(edit)=self.launcher_achievement_edit.as_ref().filter(|e|e.scope.page_current(self)){
                let keyboard_top=screen.bottom()-osk::overlay_height_for_ctx(&ctx,screen,s,&self.osk);
                let width=(820.0*s).min(screen.width()-24.0*s).max(1.0);
                let bottom=keyboard_top.max(screen.top()+1.0);
                let rect=Rect::from_min_max(pos2(screen.center().x-width/2.0,(bottom-56.0*s).max(screen.top())),
                    pos2(screen.center().x+width/2.0,bottom));
                let p=ui.painter().with_clip_rect(rect);
                p.rect_filled(rect,egui::CornerRadius::ZERO,Color32::from_rgb(27,31,40));
                let inner=rect.shrink(8.0*s);
                osk::paint_single_line_field(&p,inner,&edit.text,t!("Search"),w::font(18.0*s),
                    &t,now,true,self.osk.caret,self.osk.selected_all);
            }
            let chat_assets = (!f.app.demo && !f.app.exiting && !submit)
                .then(|| self.chat_osk_asset_scope(&f.app.state, &ctx, &page, input_page_epoch))
                .flatten()
                .map(|scope| osk::ChatOskAssets { scope, inventory: f.app.state.owned_osk_assets() });
            let (key_actions, owned_emoticon) = osk::draw_overlay_for_chat(
                &mut self.osk, ui, &t, s, screen, now, go_label, osk_input, chat_assets,
            );
            if let (Some(assets), Some(name)) = (chat_assets, owned_emoticon)
                && ctx.current_pass_index() == 0 && !ctx.will_discard()
                && self.chat_osk_asset_scope(&f.app.state, &ctx, &page, input_page_epoch) == Some(assets.scope)
            {
                // This writes only to the current draft. It never passes
                // through Action::Submit or the outbound chat request path.
                if osk::insert_owned_emoticon(&mut self.osk, &mut self.drafts.text, name) {
                    self.drafts.cancel_confirmation();
                    ctx.request_repaint();
                } else {
                    f.actions.push(Action::Toast(t!("Character limit").to_owned()));
                }
            }
            for action in key_actions {
                ctx.request_repaint();
                if matches!(page, Page::GameManage(_)) && !self.activate_product.is_open() {
                    let (owner, login_epoch) = (f.app.state.steam_id, f.app.state.launch_epoch);
                    let scope_current = owner != 0 && launch_edit_scope == Some((owner, login_epoch))
                        && self.page() == page && self.page_focus_epoch == input_page_epoch
                        && handoff::focused(&ctx);
                    if !launch_draft_overlay_action_allowed(
                        action, scope_current, self.osk.physical_draft_frame(&ctx),
                    ) {
                        continue;
                    }
                }
                // An opener/retry rendered this frame did not own the events
                // collected at its start. Shield the newly opened OSK too.
                if status_keyboard && (status_input_origin.is_none()
                    || self.status_osk_target(&page) != status_input_origin
                    || ctx.will_discard() || ctx.current_pass_index() != 0
                    || !handoff::focused(&ctx) || self.page() != page
                    || self.page_focus_epoch != input_page_epoch || !f.app.state.online()
                    || self.detail_status.as_ref().is_none_or(|d| self.status_scope(f.app,d.scope.app_id) != Some(d.scope))
                    || !launch_draft_overlay_action_allowed(action,true,self.osk.physical_draft_frame(&ctx))) {
                    continue;
                }
                if self.launcher_achievement_edit.is_some() && (achievement_input_origin.is_none()
                    || self.launcher_achievement_scope(&f.app.state)!=achievement_input_origin
                    || self.page_focus_epoch!=input_page_epoch || ctx.will_discard()
                    || ctx.current_pass_index()!=0 || !handoff::focused(&ctx)
                    || !launch_draft_overlay_action_allowed(action,true,self.osk.physical_draft_frame(&ctx))){
                    continue;
                }
                self.osk.queue_function_key(action);
                if let Some(outcome) = apply_field_overlay_action(self, &page, action, &ctx, f.app.state.steam_id, &f.app.client, visible_h) {
                    if outcome.submitted && let Page::GameManage(id) = page && self.page() == page {
                        let (owner, epoch) = (f.app.state.steam_id, f.app.state.launch_epoch);
                        if owner != 0 {
                            let submitted = if let Some(draft) = self.manage.launch.as_ref() {
                                if draft.unchanged(owner, id, epoch) {
                                    true // no mutation requested
                                } else if let Some((expected, text)) = draft.exact_submission(owner, id, epoch) {
                                    screens::with_library(f.app, f.actions, |lib, _| {
                                        lib.try_save_launch_options(owner, id, expected, text).is_ok()
                                    }) == Some(true)
                                } else { false }
                            } else { false };
                            if submitted {
                                self.manage.launch = None;
                                self.osk.reset_focus();
                            } else {
                                // Keep both original revision and entered text.
                                // In particular, don't rebase after a plugin
                                // changed the value, or fake a persistent receipt.
                                f.actions.push(Action::Toast(t!("Launch options could not be saved; try again.").to_owned()));
                                ctx.request_repaint();
                            }
                        }
                    }
                    if outcome.submitted && status_keyboard
                        && let Some(draft) = self.detail_status.as_ref()
                        && draft.submission_len() > steam_ui::detail::DetailStatusDraft::MAX_CHARS
                    {
                        f.actions.push(Action::Toast(format!("{}: {} / {}",
                            t!("Character limit"), draft.submission_len(), steam_ui::detail::DetailStatusDraft::MAX_CHARS)));
                    }
                    if outcome.submitted && status_keyboard
                        && self.detail_status.as_ref().is_some_and(|draft|draft.submission_len()==0) {
                        f.actions.push(Action::Toast(t!("Write a status first").to_owned()));
                    }
                    if outcome.changed && page == Page::Search {
                        self.query_changed = now;
                    }
                }
                if !self.osk_open() || action == osk::OverlayAction::Submit {
                    break;
                }
            }
        } else {
            self.osk.sync_owned_asset_view(None);
            let mut hint_ui = ui.new_child(egui::UiBuilder::new().max_rect(screen));
            if top_input.pointer || root_return_fenced || private_beta_fenced || chat_pointer_fenced {
                disable_top_level_ui(&mut hint_ui);
                if private_beta_fenced { self.pointer_hint = None; }
            }
            let hints = f.app.prefs.bigpicture_hints;
            if settings::draw_settings_dropdown(
                self, ui, &mut f, drawer_screen, &settings_dropdown_frame,
                |bp| {
                    let pad_mode = bp.effective_pad_mode(hints);
                    steam_ui::chrome::draw_footer_items(
                        bp, &mut hint_ui, s, screen, pad_mode, now, &[(Press::B, t!("Cancel").into())],
                    );
                },
            ) {
                self.sync_skin_with_ctx(&ctx);
            } else if steam_ui::chrome::controller_view_footer_available(self, &hint_ui) {
                if controller_layout_bars {
                    if view_layout_transition { disable_top_level_ui(&mut hint_ui); }
                    let pad_mode = self.effective_pad_mode(hints) && !self.gap6_keyboard_hints(hints);
                    steam_ui::chrome::draw_controller_view_footer(
                        self, &mut hint_ui, s, screen, pad_mode, now,
                    );
                } else {
                    ctx.request_repaint();
                }
            } else if view_layout_live && !controller_layout_chrome_live
                && !drawer_open && !conflict_open && !activate_open && !pin_open {
                // Existing template preview remains its own B-only rail.
                let pad_mode = self.effective_pad_mode(f.app.prefs.bigpicture_hints);
                steam_ui::chrome::draw_footer_items(
                    self, &mut hint_ui, s, screen, pad_mode, now, &[(Press::B, t!("Back").into())],
                );
            } else if !view_layout_frame
                && (!controller_layout_chrome_frame || controller_layout_chrome_live) {
                // An existing modal/overlay owns its own footer while the
                // layout is covered; only the retiring layout's parent is fenced.
                if settings_dropdown_frame.blocks_background {
                    hint_ui.disable();
                }
                self.hint_bar(&mut hint_ui, &mut f, screen);
            }
        }
        if private_beta_fenced || chat_pointer_fenced || Self::chat_back_frame(&ctx) {
            self.pointer_hint = None;
        }
        // Draw-time chrome/menu navigation can retire the owner after the
        // input dispatch above. A discarded/repeated pass must not reuse that
        // prior surface's edge or carry its footer into the next frame.
        if root_nav_eligible && ((self.page_focus_epoch != input_page_epoch
                && (top_level_route(&page) || top_level_route(&self.page())))
            || self.root_drawer_owner() != root_drawer_before)
        {
            self.root_return_frame = Some(root_frame);
            let _ = self.top_level_input.observe(root_frame, true, top_pointer, top_confirm_keys);
            retire_root_return_events(&ctx);
            self.pointer_hint = None;
            ctx.request_repaint();
        }
        if top_block_body && self.pointer_hint.is_some_and(top_level_activation) {
            // Footer/body synthesized activation is also a stale edge. Never
            // let it enter the queued presses of the next settled frame.
            self.pointer_hint = None;
        }
        if !self.active {
            return;
        }
        // Resolve all input paths after navigation, including OSK actions from this frame.
        if let Some(target) = self.stack.last().and_then(Page::chat_target) {
            let unblocked = !f.app.demo && page.chat_target() == Some(target)
                && !was_composing && self.chat_visible(target, &ctx)
                && f.app.state.phase == client::state::Phase::LoggedIn
                && !ime_changed && !Self::chat_back_frame(&ctx);
            if self.drafts.queue_send(f.app.state.steam_id, target, unblocked && f.app.state.online(), self.osk.composing(), &f.app.client) {
                self.chat_follow = true;
                ctx.request_repaint();
            }
        }
        if self.is_steam_skin()
            && self.guide_chord_sheet
            && !self.pin_modal_open()
            && !self.cloud_conflict.is_open()
            && !self.activate_product.is_open()
            && !self.launch_dialog
            && !osk_active
        {
            let pad_mode = self.effective_pad_mode(f.app.prefs.bigpicture_hints);
            let _ = steam_skin_overlay::paint_chord_sheet_for_family(
                ui.painter(),
                screen,
                1.0,
                self.active_glyph_family(pad_mode),
                show_save30_shortcut(f.app, self, now),
                guide_screenshot_hint(f.app, self, &ctx),
            );
        }
        let intro_reduced_motion=paint::is_reduced_motion_ctx(ui.ctx());
        if self.startup_movie.legacy_intro() && self.active && !self.in_game()
            && !f.app.exiting && f.app.state.playing.is_none() && f.app.state.launching.is_none()
            && !self.pin_modal_open() && !self.is_lock_screen_active() && !self.cloud_conflict.is_open()
            && !self.activate_product.is_open() && !self.launch_dialog && f.app.launch_popup.is_none()
        {
            self.intro(ui,&t,screen,s,now,f.app.demo,intro_reduced_motion);
        }
        if qa_state::ui_enabled(&ctx) && !ctx.will_discard() {
            // A successful save may already have replaced the cache and queued
            // a repaint. This pass still used the geometry captured above.
            let text = self.settings.ensure_accessibility_loaded().ui_text_scale_pct;
            qa_state::record_root_render_readback(&ctx, text, root_view_scale);
        }

        if !self.in_game() {
            let suppressed = !modal_covers_drawers && !self.pin_modal_open()
                && !self.cloud_conflict.is_open() && !self.launch_dialog && !self.activate_product.is_open()
                && self.level_hud.same_target_slider_visible_for_visit(
                    &ctx, self.quick_access.as_ref(), &self.sys_status, Some(self.page_focus_epoch));
            self.level_hud.paint(&ctx, &t, self.level_hud.presentation_time(now), paint::is_reduced_motion_ctx(&ctx),
                suppressed, self.is_steam_skin());
        } else {
            self.level_hud.publish_exclusion(&ctx, now, true, self.is_steam_skin());
        }

        quick_access::perf_profile::paint_root_launcher_hud(
            &ctx, &f.app._rt, f.app.demo,
            self.active && self.is_steam_skin() && !self.in_game() && handoff::focused(&ctx)
                && !self.pin_modal_open() && !self.cloud_conflict.is_open()
                && !self.activate_product.is_open() && !self.launch_dialog && !osk_active,
            f.app.state.playing, self.sys_status.battery_percent,
        );

        // Idle Home must not wake ROOT to poll audio/hardware telemetry. Observe real worker
        // results and user input normally; request the bounded telemetry clock only for a live consumer.
        if self.quick_access.is_some() || (!self.in_game() && self.level_hud.alive(now))
            || self.settings_rail_visible(&[settings::AUDIO, settings::SYSTEM, settings::CONTROLLER,
                settings::BLUETOOTH, settings::POWER]) {
            ctx.request_repaint_after(std::time::Duration::from_secs(4));
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.settings_rail_visible(&[settings::DISPLAY]) {
            ctx.request_repaint_after(std::time::Duration::from_secs(5));
        }

        // Event-driven repaint scheduling via `FramePacerState` (zero unconditional 33ms idle loop):
        self.frame_pacer.begin_frame();
        if had_user_input {
            self.frame_pacer.mark_reason(frame_pacer::RepaintReason::UserInput);
        }
        if e < 1.0 && !reduced_motion {
            self.frame_pacer.mark_reason(frame_pacer::RepaintReason::ActiveAnimation);
        }
        // - Search debounce timer
        if self.page() == Page::Search {
            let q = self.query.trim();
            if q != self.submitted && screens::store_auto_query(q) {
                let wait = (0.6 - (now - self.query_changed)).max(0.05);
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
            }
        }
        // - Caret blink only on typing pages (calm 500ms cadence instead of 30fps)
        if typing {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        // - Only visible live download progress and existing file ops
        // need this 500 ms clock. Queue/state/terminal events still wake ROOT
        // immediately; exit/power predicates and Downloads graph own clocks.
        let same_visit = self.page_focus_frame_current(&painted_page, painted_focus_epoch);
        let header_clip = Rect::from_min_max(screen.min, pos2(screen.right(), screen.top() + top_h));
        let transfer_consumer = W21DownloadPaintConsumer::from_draw(
            &painted_page,
            same_visit && steam_skin && draw_header && ui.is_visible() && top_h > 0.0
                && ui.clip_rect().intersect(header_clip).is_positive(),
            same_visit && content.is_visible() && content.clip_rect().intersect(page_view).is_positive(),
        );
        if let Some(delay) = w21_transfer_repaint_after(
            &f.app.state, W21DownloadWorker::from_state(&f.app.state), transfer_consumer,
        ) {
            ctx.request_repaint_after(delay);
        }
        // - Top-bar clock rollover at the next minute boundary via FramePacerState
        self.frame_pacer
            .set_clock_boundary_ms(self.sys_status.secs_until_next_minute.clamp(1, 60) * 1_000);
        let now_ms = (now.max(0.0) * 1_000.0) as u64;
        let plan = self.frame_pacer.plan_repaint(now_ms);
        plan.apply(&ctx);

        // Only the last painted owner can supply the final focused, fully
        // visible row. A later owner or sensitive modal retires old offers.
        use focus::reader::Layer as SpeechLayer;
        let (speech_scope, public_focus) = if speech_sensitive_at_start || modal_covers_drawers || osk_active || view_layout_transition
            || private_beta_fenced || self.reader_private_owner(&ctx, f.app)
            || !self.page_focus_frame_current(&painted_page, painted_focus_epoch)
        {
            (None, None)
        } else if let Some(qam) = self.quick_access.as_ref() {
            (self.public_reader_scope(&ctx, f.app, SpeechLayer::Qam), Some(qam.active_focus()))
        } else if let Some(menu) = self.menu.as_ref() {
            (self.public_reader_scope(&ctx, f.app, SpeechLayer::Menu), Some(menu.focus()))
        } else {
            (self.public_reader_scope(&ctx, f.app, SpeechLayer::Page), Some(&self.focus))
        };
        dispatch_accessibility_reader(focus::reader::select_public(
            &ctx,
            speech_scope,
            public_focus.and_then(|focus| focus.current),
            public_focus.and_then(|focus| focus.reader_visible_focus(&ctx)),
        ));
        if self.magnifier_active && let Some(scope)=lens_start
            && !speech_sensitive_at_start && !modal_covers_drawers && !osk_active
            && !view_layout_transition && !private_beta_fenced
            && self.page_focus_frame_current(&painted_page, painted_focus_epoch)
            && magnifier::public_page(self, f.app, &ctx) == Some(scope)
        {
            let prefs = self.settings.ensure_accessibility_loaded();
            let zoom = system::accessibility::effective_magnifier_zoom(prefs);
            let focus = self.menu.as_ref().map_or(&self.focus, |menu| menu.focus());
            magnifier::present(&ctx, screen, focus, zoom, scope);
        }
    }

    fn profile_backdrop_subject(&self, state: &client::State) -> Option<SteamId> {
        let raw = match self.page() {
            Page::Profile(id) | Page::ProfileGames(id) | Page::ProfileBadges(id)
            | Page::ProfileCards(id, _, _) | Page::ProfileReviews(id) | Page::ProfileGroups(id) => id,
            Page::ProfileEdit => 0,
            _ => return None,
        };
        self.profile.backdrop_subject(self.page_focus_epoch, state, raw)
    }

    pub(crate) fn paint_backdrop(&self, ui: &mut Ui, t: &Theme, screen: Rect) {
        let p = ui.painter();
        if self.is_steam_skin() {
            p.rect_filled(screen, 0.0, steam_skin::SpPalette::GREYNEUTRAL_3);
            return;
        }
        p.rect_filled(screen, 0.0, t.bg);
        // Two calm theme glows in fixed balanced positions (zero idle animation cost).
        let a = screen.center() + vec2(-screen.width() * 0.24, -screen.height() * 0.22);
        let b = screen.center() + vec2(screen.width() * 0.28, screen.height() * 0.24);
        paint::glow(p, a, screen.width() * 0.45, t.accent.gamma_multiply(0.10));
        paint::glow(p, b, screen.width() * 0.4, t.accent_2.gamma_multiply(0.09));
    }

    /// The focused game's art, cross-faded cleanly with two slots (no per-frame idle spin);
    /// soft static theme glow behind everything.
    fn background(&mut self, ui: &mut Ui, f: &Frame) {
        let (t, _s, now) = (&f.t, f.s, f.now);
        let screen = ui.max_rect();
        let p = ui.painter().clone();
        if self.controller_view_chrome_frame(ui.ctx()) {
            // Do not sample or dim the old Hero at all. The normal art cache
            // remains untouched and can resume when the parent is restored.
            steam_ui::chrome::paint_controller_view_background(&p, screen);
            return;
        }
        self.paint_backdrop(ui, t, screen);
        if !self.is_steam_skin() || self.page() != Page::Tab(Tab::Home) {
            if let Some(uri) = self.home_backdrop.take() {
                ui.ctx().forget_image(&uri);
            }
        }

        if let Some(pid) = self.profile_backdrop_subject(&f.app.state) {
            if let Some(bg_url) = f.app.state.profiles.get(&pid).and_then(|i| i.background.as_deref()) {
                if w::paint_cover(ui, screen, bg_url, egui::CornerRadius::ZERO) {
                    p.rect_filled(screen, 0.0, t.bg.gamma_multiply(0.58));
                    w::gradient(&p, screen, t.bg.gamma_multiply(0.25), t.bg.gamma_multiply(0.88), false);
                    return;
                }
            }
        }

        let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
        if let Page::Game(id) | Page::GameManage(id) | Page::GameLanguage(id) = self.page() {
            let e = motion_since(ui, self.page_since, 0.7, reduced_motion);
            let rect = paint::grow(screen, 1.0 + (1.0 - e) * 0.04);
            let artwork = paint::faded(ui, screen, motion_since(ui, self.page_since, 0.35, reduced_motion));
            let uri = w::paint_blurred_cover_first(&artwork, screen, rect, &[&model::art::hero(id), &model::art::header(id)]);
            if self.game_backdrop != uri {
                if let Some(old) = self.game_backdrop.take() {
                    ui.ctx().forget_image(&old);
                }
                self.game_backdrop = uri;
            }
            let scrim_base = if self.is_steam_skin() {
                steam_skin::SpPalette::GREYNEUTRAL_3
            } else {
                t.bg
            };
            w::gradient(&p, screen, scrim_base.gamma_multiply(0.08), scrim_base.gamma_multiply(0.94), false);
            w::fade_right(ui, screen, scrim_base.gamma_multiply(0.65), 0.58);
            return;
        }
        if let Some(uri) = self.game_backdrop.take() {
            ui.ctx().forget_image(&uri);
        }

        if self.is_steam_skin() && self.page() == Page::Tab(Tab::Home) {
            // Steam Home draws its one focused Hero over a plain canvas.
            // A previous page's Hero/header or generic scrim must not show
            // through the Home slide, Off/high-contrast, or pending art.
            self.bg_want = None;
            self.bg_cur = None;
            self.bg_prev = None;
            return;
        }

        // Pages say which game is focused while drawing: crossfade cleanly with 2 slots.
        if let Some(want) = self.bg_want.take()
            && self.bg_cur != Some(want)
        {
            self.bg_prev = self.bg_cur;
            self.bg_cur = Some(want);
            self.bg_since = now;
        }
        let fade = motion_since(ui, self.bg_since, 0.55, reduced_motion);
        if fade >= 1.0 {
            self.bg_prev = None;
        }
        let big = paint::grow(screen, 1.06);
        if let Some(prev) = self.bg_prev {
            let c = paint::faded(ui, screen, (1.0 - fade) * 0.38);
            w::paint_cover_first(&c, big, &[&model::art::hero(prev), &model::art::header(prev)], egui::CornerRadius::ZERO);
        }
        if let Some(cur) = self.bg_cur {
            let c = paint::faded(ui, screen, fade * 0.38);
            w::paint_cover_first(&c, big, &[&model::art::hero(cur), &model::art::header(cur)], egui::CornerRadius::ZERO);
        }
        // Darken toward the bottom and left so text stays readable.
        let scrim_base = if self.is_steam_skin() {
            steam_skin::SpPalette::GREYNEUTRAL_3
        } else {
            t.bg
        };
        w::gradient(&p, screen, scrim_base.gamma_multiply(0.55), scrim_base.gamma_multiply(0.97), false);
        w::fade_right(ui, screen, scrim_base.gamma_multiply(0.75), 0.6);
    }

    fn paint_clock_recovery_banner(&mut self, ui: &mut Ui, f: &Frame, screen: Rect, top_h: f32) {
        let s = f.s;
        let banner_h = paint::row_height(52.0, s);
        let pad = f.pad;
        let banner = Rect::from_min_size(
            pos2(screen.left() + pad, screen.top() + top_h + 8.0 * s),
            vec2((screen.width() - pad * 2.0).max(200.0), banner_h),
        );
        let p = ui.painter().clone();
        let steam = self.is_steam_skin();
        let r = paint::radius(if steam { 4.0 * s } else { 10.0 * s });

        let btn_label = t!("Sync Clock Now");
        let btn_w = (paint::text_width(&p, btn_label, w::font_semibold(15.0 * s)) + 28.0 * s).max(120.0 * s);
        let btn_h = (banner_h - 12.0 * s).max(paint::MIN_HIT_TARGET_PX.min(banner_h));
        let btn_rect = Rect::from_min_size(
            pos2(banner.right() - btn_w - 10.0 * s, banner.center().y - btn_h * 0.5),
            vec2(btn_w, btn_h),
        );
        let btn_hit = self.focus.item(ui, clock_sync_now_id(), btn_rect, screen, Place::Bar);
        suppress_clock_sync_ring_if_steam(&mut self.focus, steam, btn_hit.focused);
        let (bg, border, fg, btn_fill, btn_fg) =
            clock_recovery_banner_colors(steam, btn_hit.focused, &f.t);
        p.rect_filled(banner, r, bg);
        p.rect_stroke(banner, r, egui::Stroke::new(1.5, border), egui::StrokeKind::Inside);
        p.rect_filled(btn_rect, paint::radius(4.0 * s), btn_fill);
        paint::line(
            &p,
            btn_rect.center(),
            Align2::CENTER_CENTER,
            btn_label,
            w::font_semibold(15.0 * s),
            btn_fg,
            (btn_rect.width() - 12.0 * s).max(1.0),
        );
        if btn_hit.activated {
            self.trigger_clock_sync(ui.ctx());
        }

        let icon_pos = pos2(banner.left() + 14.0 * s, banner.center().y);
        p.text(icon_pos, Align2::LEFT_CENTER, icons::WARNING, w::font(18.0 * s), border);
        paint::line(
            &p,
            pos2(banner.left() + 40.0 * s, banner.center().y),
            Align2::LEFT_CENTER,
            t!("System clock appears out of sync. Sync time to reconnect."),
            w::font_medium(15.0 * s),
            fg,
            (btn_rect.left() - banner.left() - 52.0 * s).max(1.0),
        );
    }

    fn top_bar(&mut self, ui: &mut Ui, f: &mut Frame, screen: Rect, h: f32, y_off: f32) {
        if self.is_steam_skin() {
            if let Page::GameManage(id) = self.page()
                && !crate::builtin::is_soundtrack_app(&f.app.state, &f.app.local, id)
                && h.is_finite() && h > 0.0
                && let Some(rail_scale) = steam_ui::game_menus::properties_header_panel_scale(self, ui, f.view, f.s)
            {
                let band = Rect::from_min_size(screen.min, vec2(screen.width(), h.min(screen.height())));
                steam_ui::game_menus::paint_properties_header_backdrop(ui.painter(), band, rail_scale);
                self.set_header_bg_opacity(0.0);
            }
            steam_ui::chrome::draw_top_bar(self, ui, f, screen);
            return;
        }
        let (t, s) = (f.t.clone(), f.s);
        let bar = Rect::from_min_size(pos2(screen.left(), screen.top() + y_off), vec2(screen.width(), h));
        let p = ui.painter().clone();
        w::gradient(&p, bar, t.bg.gamma_multiply(0.96), t.bg.gamma_multiply(0.0), false);
        let pad = side_pad(screen, s, self.deck_mode(), layout_zoom(ui.ctx()));
        // Place the right cluster first so the tab strip can use its measured left edge.
        // All interactive buttons are registered with `Focus` so the controller can navigate across them!
        let cluster_gap = 12.0 * s;
        let mut rx = bar.right() - pad;
        let me = f.app.state.me().cloned();
        let av = Rect::from_center_size(pos2(rx - 23.0 * s, bar.center().y), vec2(46.0 * s, 46.0 * s));
        let av_hit = self.focus.item(ui, top_avatar_id(), av, screen, Place::Bar);
        let url = model::art::avatar_full(me.as_ref().and_then(|m| m.avatar_hash.as_deref()));
        if !w::paint_cover(ui, av, &url, paint::radius(23.0 * s)) {
            p.circle_filled(av.center(), 23.0 * s, t.raised);
        }
        if let Some(m) = &me {
            p.circle_stroke(av.center(), 24.5 * s, egui::Stroke::new(2.5 * s, crate::shell::status_color(&t, m)));
        }
        if av_hit.focused {
            self.focus.ring_around(av.expand(2.0 * s), 25.0 * s);
        }
        if av_hit.activated && f.app.state.steam_id != 0 {
            self.open(Page::Profile(f.app.state.steam_id), f.now);
        }
        rx = av.left() - cluster_gap;

        // The non-Steam skin shares the same scoped, navigation-only badge.
        if !f.app.demo && let Some(link) = steam_ui::voice_header_link(&f.app.state) {
            let rect = Rect::from_center_size(pos2(rx - 22.0 * s, bar.center().y), vec2(44.0 * s, 44.0 * s));
            let id = steam_ui::chrome::top_voice_id();
            p.text(rect.center(), Align2::CENTER_CENTER, icons::USERS, w::font(24.0*s), t.text);
            if link.incoming { p.circle_filled(rect.right_top() + vec2(-7.0, 7.0)*s, 3.0*s, t.accent); }
            if ui.is_enabled() && steam_ui::chrome::voice_bar_interactive(self, ui, &self.page()) {
                let hit = self.focus.item(ui, id, rect, screen, Place::Bar);
                if let Some(response) = &hit.response {
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, link.label()));
                }
                if hit.focused { self.focus.ring_around(rect, 4.0*s); }
                if hit.activated { self.open_voice(&f.app.state, link.route, f.now, true); }
            }
            rx = rect.left() - cluster_gap;
        }

        // Quick Access button (`⋯`, controller-focusable).
        let qa_r = Rect::from_center_size(pos2(rx - 22.0 * s, bar.center().y), vec2(44.0 * s, 44.0 * s));
        let qa_hit = self.focus.item(ui, top_qa_id(), qa_r, screen, Place::Bar);
        p.circle_filled(qa_r.center(), 22.0 * s, w::mix(Color32::from_white_alpha(18), Color32::from_white_alpha(44), qa_hit.glow));
        p.text(qa_r.center(), Align2::CENTER_CENTER, icons::DOTS, w::font(22.0 * s), t.text);
        if qa_hit.focused {
            self.focus.ring_around(qa_r, 22.0 * s);
        }
        if qa_hit.activated {
            self.open_quick_access(&ui.ctx().clone(), quick_access::Section::System, f.now);
        }
        rx = qa_r.left() - cluster_gap;

        // Wall clock (`HH:MM`).
        if !self.sys_status.clock.is_empty() {
            let clk_r = p.text(pos2(rx, bar.center().y), Align2::RIGHT_CENTER, &self.sys_status.clock, w::font_semibold(20.0 * s), t.text);
            rx = clk_r.left() - cluster_gap;
        }

        // Battery telemetry (when a system battery is present, e.g. Steam Deck / laptop).
        let battery = self.sys_status.battery_display(icons::LIGHTNING);
        if let Some(label) = battery {
            let pct = self.sys_status.battery_percent;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let alert = self.sys_status.battery_alert();
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let alert = false;
            let color = if alert {
                t.danger
            } else if self.sys_status.battery_charging {
                t.play
            } else if pct.is_some_and(|v| v <= 15) {
                t.danger
            } else if pct.is_some_and(|v| v <= 30) {
                t.away
            } else {
                t.text_dim
            };
            let br = p.text(pos2(rx, bar.center().y), Align2::RIGHT_CENTER, label, w::font_semibold(18.0 * s), color);
            rx = br.left() - cluster_gap;
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let width = self.sys_status.paint_wifi(&p, pos2(rx, bar.center().y), s, t.text_dim);
            if width > 0.0 { rx -= width + 12.0 * s; }
        }
        // Notifications bell (always shown & controller-focusable; opens Quick Access on Notifications).
        let unread = f.app.state.notification_badge();
        let bell_r = Rect::from_center_size(pos2(rx - 22.0 * s, bar.center().y), vec2(44.0 * s, 44.0 * s));
        let bell_hit = self.focus.item(ui, top_bell_id(), bell_r, screen, Place::Bar);
        let bell_idle = if unread > 0 { t.accent.gamma_multiply(0.24) } else { Color32::from_white_alpha(14) };
        let bell_active = if unread > 0 { t.accent.gamma_multiply(0.44) } else { Color32::from_white_alpha(38) };
        p.circle_filled(bell_r.center(), 22.0 * s, w::mix(bell_idle, bell_active, bell_hit.glow));
        p.text(bell_r.center(), Align2::CENTER_CENTER, icons::BELL, w::font(21.0 * s), if unread > 0 || bell_hit.focused { t.text } else { t.text_dim });
        if unread > 0 {
            paint::badge(&p, bell_r.right_top() + vec2(3.0 * s, -2.0 * s), Align2::CENTER_CENTER, &unread.min(99).to_string(), s * (14.5 / 15.0), t.accent, t.on_accent);
        }
        if bell_hit.focused {
            self.focus.ring_around(bell_r, 22.0 * s);
        }
        if bell_hit.activated {
            self.open_quick_access(&ui.ctx().clone(), quick_access::Section::Notifications, f.now);
        }
        rx = bell_r.left() - cluster_gap;

        // Offline indicator pill.
        if !f.app.state.online() && !f.app.demo {
            let label = match f.app.state.link {
                client::Link::Reconnecting { .. } => t!("Reconnecting…"),
                _ => t!("Steam offline"),
            };
            let off_r = paint::badge(&p, pos2(rx, bar.center().y), Align2::RIGHT_CENTER, label, s * 0.9, t.away.gamma_multiply(0.28), t.away);
            rx = off_r.left() - cluster_gap;
        }

        // Connected controllers indicator.
        if self.pads > 0 {
            let indicator = p.text(pos2(rx, bar.center().y), Align2::RIGHT_CENTER, icons::CONTROLLER, w::font(24.0 * s), t.text_dim);
            rx = indicator.left() - cluster_gap;
        }

        // Left cluster: Logo (opens Menu) + Exit Big Picture (balanced against the right status cluster).
        let logo_rect = Rect::from_center_size(pos2(bar.left() + pad + 20.0 * s, bar.center().y), vec2(44.0 * s, 44.0 * s));
        let logo_hit = self.focus.item(ui, top_logo_id(), logo_rect, screen, Place::Bar);
        if logo_hit.glow > 0.0 {
            p.circle_filled(logo_rect.center(), 24.0 * s, Color32::from_white_alpha((26.0 * logo_hit.glow) as u8));
        }
        let mut logo = ui.new_child(egui::UiBuilder::new().max_rect(logo_rect.shrink(2.0 * s)));
        w::logo(&mut logo, &t, 40.0 * s);
        if logo_hit.focused {
            self.focus.ring_around(logo_rect.expand(2.0 * s), 24.0 * s);
        }
        if logo_hit.activated {
            self.open_menu(f.now);
        }

        let mut left_edge = logo_rect.right() + cluster_gap;
        let exit = Rect::from_center_size(pos2(left_edge + 22.0 * s, bar.center().y), vec2(44.0 * s, 44.0 * s));
        let exit_hit = self.focus.item(ui, top_exit_id(), exit, screen, Place::Bar);
        p.circle_filled(exit.center(), 22.0 * s, w::mix(Color32::from_white_alpha(18), Color32::from_white_alpha(44), exit_hit.glow));
        let exit_icon = if self.in_game() { icons::PLAY } else { icons::DESKTOP };
        p.text(exit.center(), Align2::CENTER_CENTER, exit_icon, w::font(22.0 * s), t.text);
        if let Some(response) = exit_hit.response {
            response.on_hover_text(if self.in_game() { t!("Return to game") } else { t!("Exit Big Picture") });
        }
        if exit_hit.focused {
            self.focus.ring_around(exit, 22.0 * s);
        }
        if exit_hit.activated && !self.launch_dialog {
            if !self.consume_private_editor_exit(ui.ctx(), &f.app.state) {
                self.leave(&ui.ctx().clone());
            }
            return;
        }
        left_edge = exit.right() + cluster_gap;

        // Running-game pill beside the left cluster when a game is active (controller-focusable).
        if let Some(playing_id) = f.app.state.playing {
            let name = f.app.state.app_name(playing_id).unwrap_or("Game");
            let pill_label = format!("{}  {}", icons::PLAY, name);
            let font = w::font_semibold(17.0 * s);
            let pw = (paint::text_width(&p, &pill_label, font.clone()) + 28.0 * s).min(200.0 * s).min((rx - left_edge - bar.width() * 0.35).max(0.0));
            if pw >= 32.0 * s {
                let pill_w = pw.max(44.0 * s).min((rx - left_edge - bar.width() * 0.35).max(pw));
                let pill_h = 44.0 * s;
                let pr = Rect::from_min_size(pos2(left_edge, bar.center().y - pill_h * 0.5), vec2(pill_w, pill_h));
                let hit = self.focus.item(ui, top_playing_id(), pr, screen, Place::Bar);
                p.rect_filled(pr, paint::radius(pill_h * 0.5), w::mix(t.play.gamma_multiply(0.28), t.play.gamma_multiply(0.48), hit.glow));
                p.rect_stroke(pr, paint::radius(pill_h * 0.5), egui::Stroke::new(1.5 * s, t.play.gamma_multiply(0.7)), egui::StrokeKind::Inside);
                paint::line(&p, pr.center(), Align2::CENTER_CENTER, &pill_label, font, t.text, pill_w - 20.0 * s);
                if hit.focused {
                    self.focus.ring_around(pr, pill_h * 0.5);
                }
                if hit.activated {
                    self.open(Page::Game(playing_id), f.now);
                }
                left_edge = pr.right() + 14.0 * s;
            }
        }

        // Tabs in the middle, leaving room on both sides so the focused tab's glow ring never clips.
        let ring_guard = 10.0 * s;
        let available = egui::Rangef::new(left_edge + ring_guard, (rx - ring_guard).max(left_edge + ring_guard));
        if available.span() < 1.0 {
            self.tab_pill = None;
            return;
        }
        let labels = TABS.map(|tab| tab_label(f, tab));
        let natural = labels.each_ref().map(|label| paint::text_width(&p, label, w::font_bold(24.0 * s)));
        let (mut x, fit, gap, widths) = fit_tabs(available, bar.center().x, s, natural);
        let font = w::font_bold((24.0 * s * fit).max(1.0));
        let tab_h = 52.0 * s;
        let mut tabs = Vec::with_capacity(TABS.len());
        for (i, tab) in TABS.iter().enumerate() {
            let r = Rect::from_min_size(pos2(x, bar.center().y - tab_h / 2.0), vec2(widths[i], tab_h));
            x += widths[i] + gap;
            let hit = {
                let _owned_cue = nav_sound::mute_generic_focus_cues(ui.ctx());
                self.focus.item(ui, tab_id(*tab), r, screen, Place::Bar)
            };
            if hit.focused {
                self.focus.ring_around(r, tab_h / 2.0);
            }
            let selected = *tab == self.tab;
            if hit.focused && !hit.activated && !selected && !self.focus.by_pointer {
                // Moving along the tabs (D-pad, keys) shows each one; the
                // mouse only highlights a tab until it's clicked.
                self.switch_tab(*tab, f.now, false);
                nav_sound::play_input_cue(ui.ctx(), nav_sound::Cue::TabSwitch, ui.is_enabled() && ui.is_visible());
            }
            if hit.activated {
                if !self.stack.is_empty() || !selected {
                    // Clicking the current tab from a subpage returns to its root.
                    self.switch_tab(*tab, f.now, true);
                    nav_sound::play_input_cue(ui.ctx(), nav_sound::Cue::TabSwitch, ui.is_enabled() && ui.is_visible());
                } else {
                    nav_sound::play_input_cue(ui.ctx(), nav_sound::Cue::Confirm, ui.is_enabled() && ui.is_visible());
                    // A on the current tab goes into its page without an Id::NULL focus flash.
                    self.focus.current = self.memory.get(&Page::Tab(*tab).key()).copied().or(self.preferred);
                    self.focus.moved = true;
                }
            }
            tabs.push((r, hit.glow));
        }
        // The selected tab's fill, underline and focus outline share one animation.
        let target = tabs[self.tab.index()].0;
        let cur = if paint::is_reduced_motion_ctx(ui.ctx()) {
            target
        } else {
            let dt = ui.input(|i| i.stable_dt.min(0.1));
            let k = 1.0 - (-dt * 14.0).exp();
            let cur = self.tab_pill.map(|c| Rect::from_min_max(c.min + (target.min - c.min) * k, c.max + (target.max - c.max) * k)).unwrap_or(target);
            if (cur.min - target.min).length() > 0.5 || (cur.max - target.max).length() > 0.5 {
                ui.ctx().request_repaint();
                cur
            } else {
                target
            }
        };
        self.tab_pill = Some(cur);
        // A resize or cluster change can overtake the sliding highlight.
        let clip = Rect::from_min_max(pos2(available.min - ring_guard, bar.top()), pos2(available.max + ring_guard, bar.bottom())).intersect(screen);
        let p = p.with_clip_rect(clip);
        let cur = cur.intersect(clip);
        if !cur.is_positive() {
            return;
        }
        p.rect_filled(cur, paint::radius(cur.height() / 2.0), Color32::from_white_alpha(18));
        let line = Rect::from_center_size(pos2(cur.center().x, cur.bottom() + 6.0 * s), vec2(cur.width() * 0.4, 4.0 * s));
        w::gradient(&p.with_clip_rect(line), line, t.accent, t.accent_2, true);
        if self.focus.current == Some(tab_id(self.tab)) {
            self.focus.ring_around_clipped(cur, cur.height() / 2.0, clip);
        }
        for (i, (r, glow)) in tabs.into_iter().enumerate() {
            let color = if TABS[i] == self.tab { t.text } else { w::mix(t.text_dim, t.text, glow) };
            paint::line(&p, r.center(), Align2::CENTER_CENTER, &labels[i], font.clone(), color, r.width());
        }
    }

    fn hint_bar(&mut self, ui: &mut Ui, f: &Frame, screen: Rect) {
        if self.is_steam_skin() {
            steam_ui::chrome::draw_footer_bar(self, ui, f, screen);
            return;
        }
        let (t, s) = (&f.t, f.s);
        let pad_mode = self.effective_pad_mode(f.app.prefs.bigpicture_hints);
        let drawer_open = self.menu.is_some() || self.quick_access.is_some();
        let shoulders = if pad_mode { "LB / RB" } else { "Q / E" };
        let arrows = hint_arrows(pad_mode);
        let conflict_open = self.cloud_conflict.is_open();
        let activate_open = self.activate_product.is_open();
        let pin_open = self.pin_modal_open();
        let modal_open = conflict_open || activate_open || pin_open;
        let left = if modal_open {
            String::new()
        } else if self.quick_access.is_some() {
            format!("{shoulders}  {}     {arrows}  {}", t!("Switch section"), t!("Adjust"))
        } else if self.menu.is_some() {
            String::new()
        } else {
            match self.page() {
                Page::Tab(_) => format!("{shoulders}  {}", t!("Switch tabs")),
                Page::Settings | Page::ProfileEdit => format!("{arrows}  {}", t!("Adjust value")),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Page::CommunityNews(_, screens::community_news::View::Article { .. }) => format!("↑ ↓  {}", t!("Scroll")),
                Page::Wishlist => format!("{arrows}  {}", t!("Wishlist")),
                _ => String::new(),
            }
        };
        let osk_open = self.osk_open();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let osk_open = osk_open || collections::account_create_keyboard_open(self);
        let back = if pin_open && self.pin_controller.as_ref().is_some_and(|ctrl| ctrl.mandatory_required()) {
            t!("Clear")
        } else if conflict_open || pin_open {
            t!("Cancel")
        } else if activate_open {
            if self.activate_product.is_activated() { t!("Close") } else { t!("Cancel") }
        } else if let Some(menu) = &self.menu {
            menu.back_label()
        } else if drawer_open || osk_open {
            t!("Close")
        } else {
            t!("Back")
        };
        let mut hints = vec![(Press::A, t!("Select").into()), (Press::B, back.into())];
        if !drawer_open && !modal_open {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if matches!(self.page(), Page::Broadcasts(_, Some(_))) {
                hints[0].1 = t!("Play / pause").into();
                hints.push((Press::X, t!("Mute / unmute").into()));
            } else if let Some(Page::CommunityNews(_, screens::community_news::View::Article { alternate, revealed, .. })) = self.stack.last() {
                if alternate.is_some() {
                    hints[0].1 = if *revealed { t!("Hide spoilers") } else { t!("Show spoilers") }.into();
                } else {
                    hints.remove(0);
                }
            } else if matches!(self.stack.last(), Some(Page::Broadcasts(_, None) | Page::CommunityNews(_, screens::community_news::View::Headlines(_)))) && f.app.state.online() {
                hints.push((Press::Y, t!("Refresh").into()));
            }
            if let Some(x) = screens::x_hint(self) {
                hints.push((Press::X, x));
            }
            if let Some(y) = screens::y_hint(self) {
                hints.push((Press::Y, y));
            }
            hints.push((Press::QuickAccess, t!("Quick Access").into()));
            hints.push((Press::Start, t!("Menu").into()));
        }
        let pad = side_pad(screen, s, self.deck_mode(), layout_zoom(ui.ctx()));
        self.draw_hint_bar_items(ui, t, s, screen, pad, pad_mode, f.now, &left, &hints);
    }

    /// Resolve the active controller / keyboard [`paint::GlyphFamily`] for prompts and chord sheets.
    pub(crate) fn active_glyph_family(&self, pad_mode: bool) -> paint::GlyphFamily {
        if !pad_mode { return paint::GlyphFamily::Keyboard; }
        if self.is_steam_skin() && let Some(family) = input::active_pad_glyph_family() {
            return family;
        }
        paint::GlyphFamily::from_pad_mode(true, input::swapped_ab())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_hint_bar_items(
        &mut self, ui: &mut Ui, t: &Theme, s: f32, screen: Rect, pad: f32, pad_mode: bool, now: f64, left: &str,
        hints: &[(Press, String)],
    ) {
        if self.is_steam_skin() {
            steam_ui::chrome::draw_footer_items(self, ui, s, screen, pad_mode, now, hints);
            return;
        }
        let bar = Rect::from_min_max(pos2(screen.left(), screen.bottom() - hint_bar_height(screen, s)), screen.max);
        let p = ui.painter().with_clip_rect(screen);
        let drawer_open = self.menu.is_some()
            || self.quick_access.is_some()
            || self.cloud_conflict.is_open()
            || self.activate_product.is_open()
            || self.pin_modal_open();
        if drawer_open {
            p.rect_filled(bar, 0.0, t.bg);
        } else {
            let fade = Rect::from_min_max(pos2(bar.left(), bar.top() - 36.0 * s), pos2(bar.right(), bar.top()));
            w::gradient(&p, fade, t.bg.gamma_multiply(0.0), t.bg.gamma_multiply(0.85), false);
            w::gradient(&p, bar, t.bg.gamma_multiply(0.85), t.bg.gamma_multiply(0.97), false);
        }
        p.hline(bar.x_range().shrink(pad), bar.top() + 6.0 * s, egui::Stroke::new(1.0, Color32::from_white_alpha(18)));
        let left_edge = bar.left() + pad;
        let right_edge = bar.right() - pad;
        let available = (right_edge - left_edge).max(0.0);
        if available < 1.0 {
            return;
        }

        let page = self.page();
        let keyboard_delete = matches!(page, Page::Search | Page::Chat(_))
            || (page.library_field() && self.library_search_open)
            || self.profile.active_text_mut(&page).is_some();
        let swap_ab = input::swapped_ab();
        let glyph = |press| {
            if !pad_mode && press == Press::X && keyboard_delete {
                ("Backspace", false)
            } else {
                glyph_for(press, pad_mode, swap_ab)
            }
        };
        let width = |press, label: &str, scale| {
            let (key, round) = glyph(press);
            paint::glyph_width(&p, key, round, scale) + paint::text_width(&p, label, w::font_medium(19.0 * scale))
        };
        let natural = hints.iter().map(|(press, label)| width(*press, label, s) + 36.0 * s).sum::<f32>();
        let s = s * (available / natural.max(1.0)).min(1.0);
        let mut x = right_edge;
        let flash = self.flash.filter(|(_, at)| (0.0..0.3).contains(&(now - at)));
        let font = w::font_medium(19.0 * s);
        for (press, label) in hints.iter().rev() {
            let lw = paint::text_width(&p, label, font.clone());
            x -= lw;
            p.text(pos2(x, bar.center().y), Align2::LEFT_CENTER, label, font.clone(), t.text_dim);
            let (key, round) = glyph(*press);
            let fl = flash.filter(|(fp, _)| fp == press).map_or(0.0, |(_, at)| 1.0 - ((now - at) / 0.3) as f32);
            let gw = paint::glyph_width(&p, key, round, s);
            x -= gw + 10.0 * s;
            let r = paint::glyph(&p, t, pos2(x, bar.center().y), key, round, s, fl);
            let raw_hit = Rect::from_min_max(r.min, r.max + vec2(lw + 10.0 * s, 0.0));
            let min_target = 44.0 * s;
            let hit = Rect::from_center_size(
                raw_hit.center(),
                vec2(raw_hit.width().max(min_target), raw_hit.height().max(min_target)),
            ).intersect(bar);
            let resp = ui.interact(hit, Id::unique(("bp-hint", label)), egui::Sense::click());
            if resp.clicked() {
                self.pointer_hint = Some(*press);
                ui.ctx().request_repaint();
            }
            x -= 26.0 * s;
        }
        if !left.is_empty() && x > left_edge + 2.0 {
            paint::line(&p, pos2(left_edge, bar.center().y), Align2::LEFT_CENTER, left, w::font_medium(18.0 * s), t.text_dim, x - left_edge);
        }
        if flash.is_some() {
            ui.ctx().request_repaint();
        }
    }

    fn startup_movie_surface_safe(&self,app:&SteamApp,ui:&Ui,screen:Rect)->bool {
        let ctx=ui.ctx();
        self.active && self.is_steam_skin() && !self.in_game() && !app.demo && !app.exiting
            && app.state.playing.is_none() && app.state.launching.is_none()
            && app.launch_popup.is_none() && app.overlay.ingame.is_none()
            && ctx.viewport_id()==egui::ViewportId::ROOT && handoff::focused(ctx)
            && ui.is_visible() && ui.is_enabled() && ui.is_rect_visible(screen)
            && !paint::is_reduced_motion_ctx(ctx) && !qa_state::ui_enabled(ctx)
            && !self.is_lock_screen_active() && !self.pin_modal_open()
            && !self.cloud_conflict.is_open() && !self.activate_product.is_open()
            && !self.launch_dialog && !self.launch_modal_owns_input()
            && self.menu.is_none() && self.quick_access.is_none() && self.game_gear_menu.is_none()
            && self.library_filter_drawer.is_none() && self.shortcut_picker.is_none()
            && !self.guide_chord_sheet && !self.osk_open()
            && !settings::settings_dropdown_visible(self)
            && !self.is_surface_pin_restricted(system::family_pin::RestrictedSurface::Settings)
    }

    /// Entering: the logo blooms and fades as the screen appears.
    fn intro(&self, ui: &mut Ui, t: &Theme, screen: Rect, s: f32, now: f64, demo: bool, reduced_motion: bool) {
        let duration = motion_duration(0.9, reduced_motion);
        if duration <= 0.0 {
            return;
        }
        let e = ((now - self.entered_at) / f64::from(duration)) as f32;
        if !(0.0..1.0).contains(&e) {
            return;
        }
        ui.ctx().request_repaint();
        let fade = 1.0 - focus::ease(((e - 0.35) / 0.65).max(0.0));
        let p = ui.painter().clone();
        p.rect_filled(screen, 0.0, t.bg.gamma_multiply(fade));
        paint::glow(&p, screen.center(), screen.height() * (0.25 + 0.5 * e), t.accent.gamma_multiply(0.35 * fade));
        let size = 120.0 * s * (0.8 + 0.35 * focus::ease(e));
        let mut c = paint::faded(ui, Rect::from_center_size(screen.center(), vec2(size, size)), fade);
        w::logo(&mut c, t, size);
        p.text(screen.center() + vec2(0.0, size * 0.75 + 20.0 * s), Align2::CENTER_TOP, self.intro_mode_label(demo), w::font_bold(30.0 * s), t.text.gamma_multiply(fade));
    }
}

/// Collapse slide/fade animation duration to `0.0` when reduced-motion /
/// instant-menus accessibility mode is active.
pub(crate) fn motion_duration(secs: f32, reduced_motion: bool) -> f32 {
    if reduced_motion || !secs.is_finite() {
        0.0
    } else {
        secs.max(0.0)
    }
}

// MT01, TopLevelTransition (mod 26030). Only ordinary native, non-editor
// launcher routes are eligible for an outgoing visual. No old private
// dialogs, OSK, account settings, embedded browser, or chat are replayed.
fn top_level_route(page: &Page) -> bool {
    matches!(page, Page::Tab(Tab::Home | Tab::Library | Tab::Store)
        | Page::Game(_) | Page::StoreApp(_) | Page::News(..))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TopLevelPose { scale: f32, alpha: f32 }
impl TopLevelPose {
    const SETTLED: Self=Self{scale:1.0,alpha:1.0};
}

const TOP_LEVEL_EXIT_SECS: f64 = 0.2;
const TOP_LEVEL_ENTER_SECS: f64 = 0.6;
const TOP_LEVEL_SETTLE_SECS: f64 = TOP_LEVEL_EXIT_SECS + TOP_LEVEL_ENTER_SECS;
const TOP_LEVEL_PAINT_MAX_SHAPES: usize = 1024;

fn top_level_active(elapsed: f64) -> bool {
    (0.0..TOP_LEVEL_SETTLE_SECS).contains(&elapsed)
}

fn top_level_repaint_delay(sliding: bool, elapsed: f64) -> Option<std::time::Duration> {
    (sliding && top_level_active(elapsed)).then(|| {
        std::time::Duration::from_secs_f64((TOP_LEVEL_SETTLE_SECS - elapsed).min(1.0 / 60.0))
    })
}

fn top_level_poses(elapsed: f64) -> (Option<TopLevelPose>, TopLevelPose) {
    use steam_ui::modals::zoo::css_motion_progress;
    if !top_level_active(elapsed) {
        return (None, TopLevelPose::SETTLED);
    }
    if elapsed < TOP_LEVEL_EXIT_SECS {
        let p = css_motion_progress((elapsed / TOP_LEVEL_EXIT_SECS) as f32, 0.6, 0.0, 1.0, 1.0);
        return (
            Some(TopLevelPose { scale: 1.0 - 0.05 * p, alpha: 1.0 - p }),
            TopLevelPose { scale: 0.95, alpha: 0.0 },
        );
    }
    let p = css_motion_progress(
        ((elapsed - TOP_LEVEL_EXIT_SECS) / TOP_LEVEL_ENTER_SECS) as f32, 0.0, 0.0, 0.1, 1.0,
    );
    (None, TopLevelPose { scale: 0.95 + 0.05 * p, alpha: p })
}

fn capture_top_level_paint<'a>(
    entries: impl Iterator<Item = &'a egui::epaint::ClippedShape>,
    start: usize,
    live: usize,
    end: usize,
    enter: TopLevelPose,
) -> Vec<egui::epaint::ClippedShape> {
    // During the enter delay, the native incoming shapes were turned into
    // no-ops. Do not charge their raw slots against the outgoing snapshot:
    // a second navigation must be able to reuse the picture actually seen.
    let capture_end = if enter.alpha == 0.0 { live } else { end };
    let len = capture_end.saturating_sub(start);
    if len > TOP_LEVEL_PAINT_MAX_SHAPES {
        return Vec::new();
    }
    entries.skip(start).take(len)
        .filter(|s| s.clip_rect.is_positive() && !matches!(s.shape, egui::Shape::Noop)
            && steam_ui::modals::zoo::native_shape_can_animate(&s.shape))
        .cloned().collect()
}

#[derive(Clone,Copy,PartialEq)]
struct TopLevelScope {
    owner: (SteamId,bool),
    login_epoch: u64,
    text_pct: u8,
    viewport: egui::ViewportId,
    boundary: steam_ui::content_transition::TabMotionBoundary,
    pane: Rect,
    pixels_per_point: f32,
    layer: egui::LayerId,
}

// A paint-only transition must not inherit a controller activation or a
// pointer release from a prior visible picture. Keep gesture retirement
// independent of TopLevelMotion, which can reset on any owner/route change.
#[derive(Clone, Copy, Debug, Default)]
struct GestureEdges {
    down: bool,
    pressed: bool,
    released: bool,
}
impl GestureEdges {
    fn any(self) -> bool {
        self.down || self.pressed || self.released
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TopLevelInputBlock {
    unsettled: bool,
    pointer: bool,
    confirm_keys: bool,
}
impl TopLevelInputBlock {
    fn blocks_activation(self) -> bool {
        self.unsettled || self.pointer || self.confirm_keys
    }

    fn blocks_press(self, press: Press, from_keys: bool, page_owner: bool) -> bool {
        top_level_activation(press)
            && ((page_owner && (self.unsettled || self.pointer))
                || (from_keys && self.confirm_keys))
    }
}

#[derive(Default)]
struct TopLevelInputFence {
    unsettled_frame: Option<u64>,
    pointer_frame: Option<u64>,
    key_frame: Option<u64>,
    pointer_held: bool,
    key_held: bool,
}
impl TopLevelInputFence {
    fn observe(
        &mut self, frame: u64, unsettled: bool, pointer: GestureEdges, keys: GestureEdges,
    ) -> TopLevelInputBlock {
        // Keep the block for all egui passes of the same frame, even when an
        // early pass already settled the animation or consumed the release.
        let unsettled = unsettled || self.unsettled_frame == Some(frame);
        self.unsettled_frame = unsettled.then_some(frame);
        let pointer_pending = self.pointer_held || self.pointer_frame == Some(frame);
        let key_pending = self.key_held || self.key_frame == Some(frame);
        // If a new gesture begins while another retired gesture still owns
        // the frame, its activation was also suppressed. Retire its release
        // too, rather than allowing a mixed touch+Enter to leak next frame.
        let retiring = unsettled || pointer_pending || key_pending;
        let pointer_block = pointer_pending || (retiring && pointer.any());
        let key_block = key_pending || (retiring && keys.any());
        self.pointer_frame = pointer_block.then_some(frame);
        self.key_frame = key_block.then_some(frame);
        self.pointer_held = pointer_block && pointer.down;
        self.key_held = key_block && keys.down;
        TopLevelInputBlock { unsettled, pointer: pointer_block, confirm_keys: key_block }
    }
}

// The opening/Back edge is routed through the same existing owner. Only
// its stale suffix and logical re-pass are retired, not a fresh next-frame B.
fn isolate_root_return_batch(
    presses: &mut Vec<(Press, bool)>, eligible: bool, replay: bool,
    drawer: bool, top_route: bool, start_is_page: bool,
) -> bool {
    if replay { presses.clear(); return false; }
    if !eligible { return false; }
    let edge = presses.iter().copied().find(|(p, _)| *p == Press::B && (drawer || top_route))
        .or_else(|| {
            if drawer { None } else {
                presses.iter().copied().find(|(p, _)|
                    matches!(p, Press::Guide | Press::QuickAccess) || (*p == Press::Start && !start_is_page))
            }
        });
    if let Some(edge) = edge {
        presses.clear();
        presses.push(edge);
        true
    } else { false }
}

#[cfg(test)]
#[test]
fn w52_quick_chat_home_keeps_root_event_order_and_other_keyboard_edges() {
    use egui::{Event, ImeEvent, Key, Modifiers};
    let down = |key| Event::Key {
        key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE,
    };
    for (events, expected) in [
        (vec![down(Key::Home), Event::Text("\u{5408}".into())], "\u{5408}ab"),
        (vec![Event::Text("\u{5408}".into()), down(Key::Home)], "ab\u{5408}"),
    ] {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut osk = osk::OskState::local_draft();
        let mut text = "ab".to_owned();
        osk.sync_target(Id::unique("quick-chat-home-root-fixture"), &text);
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            let home = input::route_quick_chat_home(ctx, true);
            assert!(home);
            let keys = input::keyboard_root(ctx, true, home);
            assert!(bp.drain_presses(keys, 1.0).is_empty());
            osk::edit_template_search_physical(&mut osk, &mut text, ctx, false);
            assert_eq!(text, expected);
            assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e,
                Event::Key { key: Key::Home, pressed: true, .. }))));
        });
        output.textures_delta.clear();
    }

    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput {
        events: vec![down(Key::Home), down(Key::Enter), down(Key::F1), down(Key::F2),
            Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None })],
        ..Default::default()
    }, |ui| {
        let ctx = ui.ctx();
        let home = input::route_quick_chat_home(ctx, true);
        assert_eq!(input::keyboard_root(ctx, true, home), vec![Press::A, Press::Start, Press::QuickAccess]);
        assert!(ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Ime(_)))));
    });
    output.textures_delta.clear();
}

#[cfg(test)]
#[test]
fn w52_quick_chat_home_retires_on_cover_and_restores_only_fresh_root_press() {
    use egui::{Event, Key, Modifiers};
    let home_key = |pressed, repeat| Event::Key {
        key: Key::Home, physical_key: Some(Key::Home), pressed, repeat, modifiers: Modifiers::NONE,
    };
    let contains_home = |ctx: &egui::Context| ctx.input(|i| i.events.iter().any(|e| {
        matches!(e, Event::Key { key: Key::Home, .. })
    }));
    let ctx = egui::Context::default();
    let mut bp = BigPicture::default();
    bp.queued.push(Press::Guide);
    let mut output = ctx.run_ui(egui::RawInput {
        events: vec![home_key(true, false)], ..Default::default()
    }, |ui| {
        let ctx = ui.ctx();
        let home = input::route_quick_chat_home(ctx, true);
        let keys = input::keyboard_root(ctx, true, home);
        // The real Guide is unchanged and reaches the host's forced-close
        // route with pad provenance, even alongside a retained editor Home.
        assert_eq!(bp.drain_presses(keys, 1.0), vec![(Press::Guide, false)]);
        assert!(contains_home(ctx));
        // Represent the same-frame revocation after that forced close, or
        // after another overlay wins. There must be no synthetic Guide.
        let home = input::route_quick_chat_home(ctx, false);
        assert!(!contains_home(ctx));
        assert!(input::keyboard_root(ctx, false, home).is_empty());
    });
    output.textures_delta.clear();

    for (event, expected) in [
        (home_key(true, true), vec![]), // held in the retired editor
        (home_key(false, false), vec![]),
        (home_key(true, false), vec![Press::Guide]), // fresh outside the editor
    ] {
        let mut output = ctx.run_ui(egui::RawInput {
            events: vec![event], ..Default::default()
        }, |ui| {
            let ctx = ui.ctx();
            let home = input::route_quick_chat_home(ctx, false);
            assert_eq!(input::keyboard_root(ctx, false, home), expected);
        });
        output.textures_delta.clear();
    }
}

fn retire_root_return_events(ctx: &egui::Context) {
    ctx.stop_dragging();
    ctx.input_mut(|i| {
        i.events.retain(|e| !matches!(e, egui::Event::PointerButton { .. }
            | egui::Event::Touch { .. } | egui::Event::Key { .. } | egui::Event::MouseWheel { .. }));
        i.smooth_scroll_delta = egui::Vec2::ZERO;
    });
}

fn top_level_activation(press: Press) -> bool {
    matches!(press, Press::A | Press::X | Press::Y | Press::Lt | Press::Rt
        | Press::Start | Press::ToggleOsk)
}

impl BigPicture {
    // Library's own centered Steam sort/filter overlay paints the official
    // 85% veil over the current page. Freeze its input as before, but don't
    // pre-attenuate the same source in egui before the backdrop samples it.
    // Keep the disabled-paint treatment for other, nested and legacy covers.
    fn disable_covered_launcher_body(&self, ui: &mut Ui, other_cover: bool, ordinary_library: bool) {
        if ordinary_library && !other_cover && self.active && self.is_steam_skin() && !self.in_game()
            && ui.ctx().viewport_id() == egui::ViewportId::ROOT
            && matches!(self.page(), Page::Tab(Tab::Library)) && self.library_filter_drawer.is_some()
            && self.menu.is_none() && self.quick_access.is_none() && self.game_gear_menu.is_none()
            && !self.pin_modal_open() && !self.cloud_conflict.is_open() && !self.activate_product.is_open()
            && !self.launch_dialog && !self.guide_chord_sheet && self.shortcut_picker.is_none()
            && !self.is_lock_screen_active() && !self.osk_open()
        {
            disable_top_level_ui(ui);
        } else {
            ui.disable();
        }
    }
}

fn disable_top_level_ui(ui: &mut Ui) {
    let opacity = ui.opacity();
    ui.disable();
    ui.set_opacity(opacity);
}

#[derive(Default)]
struct TopLevelMotion {
    scope: Option<TopLevelScope>,
    epoch: u64,
    frame: u64,
    // One bounded last *displayed* paint, not a second execution of pages.
    painted: Vec<egui::epaint::ClippedShape>,
    painted_frame: Option<u64>,
    outgoing: Vec<egui::epaint::ClippedShape>,
    sliding: bool,
}
impl TopLevelMotion {
    fn input_unsettled(&self, epoch: u64, elapsed: f64, can_start: bool) -> bool {
        // Sliding means the last visible paint was not settled. Do not
        // infer that it changed just because the clock crossed its deadline.
        self.sliding || (can_start && self.scope.is_some() && self.epoch != epoch
            && !self.painted.is_empty() && top_level_active(elapsed))
    }

    fn observe(&mut self,scope: Option<TopLevelScope>,epoch:u64,frame:u64,elapsed:f64) {
        if scope.is_none() || scope!=self.scope || frame<self.frame || frame>self.frame.saturating_add(1) {
            *self=Self{scope,epoch,frame,..Self::default()};
            return;
        }
        // A new egui pass in the same logical frame proves that its previous
        // capture was discarded, even if the discard was requested after paint.
        if self.painted_frame == Some(frame) {
            self.painted.clear();
            self.painted_frame = None;
        }
        self.frame=frame;
        if self.epoch!=epoch {
            self.epoch=epoch;
            self.outgoing=std::mem::take(&mut self.painted);
            self.sliding=!self.outgoing.is_empty();
        }
        if !top_level_active(elapsed) {
            self.sliding=false;
            self.outgoing.clear();
        } else if elapsed >= TOP_LEVEL_EXIT_SECS {
            self.outgoing.clear();
        }
    }
}

#[test]
fn w52_top_return_batch_retires_same_frame_suffix_and_keeps_fresh_back() {
    let mut batch = vec![(Press::A, false), (Press::Guide, false), (Press::QuickAccess, false),
        (Press::Move(Dir::Right), false)];
    assert!(isolate_root_return_batch(&mut batch, true, false, false, true, true));
    assert_eq!(batch, [(Press::Guide, false)]);
    let mut batch = vec![(Press::A, false), (Press::B, true), (Press::B, false), (Press::QuickAccess, false)];
    assert!(isolate_root_return_batch(&mut batch, true, false, true, true, false));
    assert_eq!(batch, [(Press::B, true)]);
    batch.extend([(Press::B, false), (Press::A, false)]);
    assert!(!isolate_root_return_batch(&mut batch, true, true, false, true, true));
    assert!(batch.is_empty(), "late same-frame pass cannot pop the restored page");
    batch.push((Press::B, false));
    assert!(isolate_root_return_batch(&mut batch, true, false, false, true, true));
    assert_eq!(batch, [(Press::B, false)]);
    let mut batch = vec![(Press::Start, false), (Press::A, false)];
    let original = batch.clone();
    assert!(!isolate_root_return_batch(&mut batch, true, false, false, true, true));
    assert_eq!(batch, original, "page's real Options action is not Guide");
    assert!(!isolate_root_return_batch(&mut batch, false, false, false, true, false));
    assert_eq!(batch, original, "higher owner retains its own batch");
}

#[test]
fn w52_top_return_home_back_restores_memory_without_changing_explicit_home_reset() {
    let mut bp = BigPicture::default();
    bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
    bp.switch_tab(Tab::Library, 1.0, true);
    let key = Page::Tab(Tab::Home).key();
    let saved = Id::new("w52-home-restored-row");
    bp.memory.insert(key.clone(), saved);
    let scroll_key = format!("{key}/page");
    let mut scroll = Scroller::default();
    scroll.pos = 211.0; scroll.target = 228.0;
    bp.scroll.insert(scroll_key.clone(), scroll);
    bp.back(2.0);
    assert_eq!(bp.page(), Page::Tab(Tab::Home));
    assert_eq!(bp.focus.current, Some(saved));
    assert_eq!(bp.scroll.get(&scroll_key).map(|sc| (sc.pos, sc.target)), Some((211.0, 228.0)));
    bp.switch_tab(Tab::Library, 3.0, true);
    bp.switch_tab(Tab::Home, 4.0, true);
    assert!(!bp.scroll.contains_key(&scroll_key), "explicit Home retains its established reset");
}

#[test]
fn w52_top_return_retargets_only_presented_ink_in_exact_login_and_text_scope() {
    let ctx = egui::Context::default();
    let pane = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
    let scope = TopLevelScope {
        owner: (1, true), login_epoch: 1, text_pct: 100, viewport: egui::ViewportId::ROOT,
        boundary: steam_ui::content_transition::tab_motion_boundary(&ctx).0,
        pane, pixels_per_point: 1.0, layer: egui::LayerId::new(egui::Order::Middle, Id::new("w52-top-return")),
    };
    let ink = || vec![egui::epaint::ClippedShape::new(pane, egui::Shape::rect_filled(pane, 0.0, Color32::WHITE))];
    let mut motion = TopLevelMotion::default();
    motion.observe(Some(scope), 1, 10, 1.0);
    motion.painted = ink();
    motion.painted_frame = Some(10);
    motion.observe(Some(scope), 2, 10, 0.0);
    assert!(!motion.sliding && motion.outgoing.is_empty(), "discarded same-frame source is not presented");
    motion.painted = ink();
    motion.painted_frame = Some(10);
    motion.observe(Some(scope), 3, 11, 0.0);
    assert!(motion.sliding && motion.outgoing.len() == 1, "previous presented source remains valid");
    motion.painted = ink();
    motion.painted_frame = Some(11);
    let scaled = TopLevelScope { text_pct: 150, ..scope };
    motion.observe(Some(scaled), 4, 12, 0.0);
    assert!(!motion.sliding && motion.outgoing.is_empty() && motion.painted.is_empty());
    motion.painted = ink();
    motion.painted_frame = Some(12);
    let relogged = TopLevelScope { login_epoch: 2, ..scaled };
    motion.observe(Some(relogged), 5, 13, 0.0);
    assert!(!motion.sliding && motion.outgoing.is_empty() && motion.painted.is_empty());
}

#[test]
fn w112_top_level_mt01_retires_held_pointer_and_confirm_through_release() {
    let mut fence = TopLevelInputFence::default();
    let idle = GestureEdges::default();
    let down = GestureEdges { down: true, pressed: true, released: false };
    let held = GestureEdges { down: true, ..idle };
    let up = GestureEdges { released: true, ..idle };

    // A pristine reduced-motion / settled page takes a fresh input immediately.
    let open = fence.observe(1, false, down, down);
    assert!(!open.blocks_activation());
    assert!(!open.blocks_press(Press::A, false, true));

    // On a translated/transparent picture, no activation reaches the new
    // page, including through a second pass which already settled the motion.
    let blocked = fence.observe(2, true, down, down);
    assert!(blocked.unsettled && blocked.pointer && blocked.confirm_keys);
    for press in [Press::A, Press::X, Press::Y, Press::Start] {
        assert!(blocked.blocks_press(press, false, true));
        assert!(blocked.blocks_press(press, true, true));
    }
    for press in [Press::B, Press::Guide, Press::QuickAccess, Press::Move(Dir::Right)] {
        assert!(!blocked.blocks_press(press, false, true));
        assert!(!blocked.blocks_press(press, true, true));
    }
    let same_pass = fence.observe(2, false, held, held);
    assert!(same_pass.unsettled && same_pass.pointer && same_pass.confirm_keys);

    // New scene may now be fully opaque, reduce-motion toggled or B may
    // have popped it. Old physical release still cannot become a click.
    let after_snap = fence.observe(3, false, held, held);
    assert!(!after_snap.unsettled && after_snap.pointer && after_snap.confirm_keys);
    assert!(after_snap.blocks_press(Press::A, true, false));
    let release = fence.observe(4, false, up, up);
    assert!(release.pointer && release.confirm_keys);
    let second_pass = fence.observe(4, false, idle, idle);
    assert!(second_pass.pointer && second_pass.confirm_keys);
    let fresh = fence.observe(5, false, down, down);
    assert!(!fresh.blocks_activation());
    assert!(!fresh.blocks_press(Press::A, false, true));

    // One-frame controller A without touch cannot be replayed in a
    // subsequent egui pass; a new A next frame is allowed.
    let mut fence = TopLevelInputFence::default();
    assert!(fence.observe(8, true, idle, idle).blocks_press(Press::A, false, true));
    assert!(fence.observe(8, false, idle, idle).blocks_press(Press::A, false, true));
    assert!(!fence.observe(9, false, idle, idle).blocks_press(Press::A, false, true));

    // A held touch and a newly pressed Enter overlap the first settled
    // frame. Release of the touch alone must not unretire that Enter.
    let mut fence = TopLevelInputFence::default();
    assert!(fence.observe(10, true, down, idle).pointer);
    let mixed = fence.observe(11, false, up, down);
    assert!(mixed.pointer && mixed.confirm_keys);
    let keys_only = fence.observe(12, false, idle, held);
    assert!(!keys_only.pointer && keys_only.blocks_press(Press::A, true, true));
    assert!(fence.observe(13, false, idle, up).confirm_keys);
    assert!(!fence.observe(14, false, idle, idle).blocks_activation());
}

#[test]
fn w112_top_level_mt01_disabled_body_prevents_focus_and_pointer_activation() {
    let ctx = egui::Context::default();
    let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(100.0, 50.0));
    let id = Id::new("mt01-live-hidden-body");
    let mut focus = Focus::default();
    focus.current = Some(id);
    let mut fence = TopLevelInputFence::default();
    let button = |pressed| egui::Event::PointerButton {
        pos: rect.center(), button: egui::PointerButton::Primary,
        pressed, modifiers: egui::Modifiers::NONE,
    };
    for (frame, events, unsettled, allow_a, expected) in [
        (1, vec![], false, false, false), // seed real widget hit geometry
        (2, vec![button(true)], true, true, false), // hidden body, press
        (3, vec![button(false)], false, true, false), // settled paint, retired release
        (4, vec![], false, false, false), // enabled layout re-registered
        (5, vec![], false, true, true), // fresh A now permitted
    ] {
        let mut result = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            let edges = ui.input(|i| GestureEdges {
                down: i.pointer.any_down(), pressed: i.pointer.any_pressed(),
                released: i.pointer.any_released(),
            });
            let block = fence.observe(frame, unsettled, edges, GestureEdges::default());
            let opacity = ui.opacity();
            if block.blocks_activation() {
                focus.pause_frame();
                disable_top_level_ui(ui);
                assert!(!ui.is_enabled());
                assert_eq!(ui.opacity(), opacity);
            } else {
                focus.begin(ui, None, allow_a && !block.blocks_press(Press::A, false, true));
            }
            let hit = focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
            assert_eq!(hit.activated, expected, "frame {frame}");
            focus.end(&[id], id);
        });
        result.textures_delta.clear();
    }
}

#[test]
fn w52_library_veil_keeps_the_live_disabled_source_color_without_extra_dim_on_reopen() {
    use steam_ui::{library::LibraryFilterDrawerState, modal_backdrop_paint};
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 240.0));
    let body = screen.shrink2(vec2(12.0, 24.0));
    let card = Rect::from_min_size(pos2(22.0, 34.0), vec2(74.0, 106.0));
    let sheet = Rect::from_center_size(body.center(), vec2(96.0, 108.0));
    let source_ink = Color32::from_rgb(232, 124, 76);
    let sheet_ink = Color32::from_rgb(61, 73, 89);
    let saved = Id::new("w52-library-veil-saved-focus");
    let other = Id::new("w52-library-veil-other-card");
    let direct = Id::new("w52-library-veil-direct-click");
    let mut bp = BigPicture { active: true, tab: Tab::Library, ..Default::default() };
    bp.focus.current = Some(saved);
    let dim = Color32::from_black_alpha(217);
    let click = |pressed| egui::Event::PointerButton {
        pos: card.center(), button: egui::PointerButton::Primary,
        pressed, modifiers: egui::Modifiers::NONE,
    };
    let wheel = || egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -80.0),
        phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    };

    // Same context, actual egui shapes and input. In particular do not
    // simulate the old blanket disabled state in the Library owner's test.
    // (drawer: none/sort/filter, other cover, ordinary, nested, legacy,
    //   authored opacity, keep source opacity, real raw pointer/wheel events)
    for (drawer, other_cover, ordinary, nested, legacy, fade, keep, events) in [
        (0, false, true, false, false, 1.0, true, vec![]),
        (1, false, true, false, false, 1.0, true, vec![egui::Event::PointerMoved(card.center()), click(true), wheel()]),
        (1, false, true, false, false, 1.0, true, vec![click(false), wheel()]),
        (1, false, true, false, false, 0.6, true, vec![]),
        (2, false, true, false, false, 1.0, true, vec![click(true), wheel()]),
        (2, true, true, false, false, 1.0, false, vec![click(false)]),
        (2, false, true, true, false, 1.0, false, vec![]),
        (2, false, false, false, false, 1.0, false, vec![]),
        (2, false, true, false, true, 1.0, false, vec![]),
        (2, false, true, false, false, 1.0, true, vec![]),
        (0, false, true, false, false, 1.0, true, vec![]),
        (1, false, true, false, false, 1.0, true, vec![]),
        (0, false, true, false, false, 1.0, true, vec![]),
    ] {
        bp.library_filter_drawer = match drawer {
            1 => Some(LibraryFilterDrawerState::sort_menu(0.0)),
            2 => Some(LibraryFilterDrawerState::new(0.0)),
            _ => None,
        };
        bp.launch_dialog = nested;
        bp.skin.set_skin(if legacy {
            steam_skin_switch::ActiveSkin::AuroraDefault
        } else {
            steam_skin_switch::ActiveSkin::SteamGameMode
        });
        let covered = drawer != 0 || other_cover;
        let own_veil = drawer != 0 && !other_cover && !nested;
        let want_marker = own_veil && ordinary && !legacy;
        let mut source_alpha = 0;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), events, ..Default::default()
        }, |ui| {
            ui.set_clip_rect(screen);
            let mut content = paint::faded(ui, body, fade);
            content.set_clip_rect(body);
            let authored = content.opacity();
            if covered {
                // Even a pending controller confirm is retired; pointer
                // geometry may paint but no focus response or click is live.
                bp.focus.begin(ui, None, true);
                bp.focus.pause_frame();
                bp.disable_covered_launcher_body(&mut content, other_cover, ordinary);
                assert!(!content.is_enabled());
                let hit = bp.focus.item(&content, other, card, body, Place::Page);
                assert!(!hit.activated && hit.response.is_none());
                assert!(!bp.focus.controller_press_on(saved));
                assert_eq!(bp.focus.current, Some(saved));
                let direct = content.interact(card, direct, egui::Sense::click_and_drag());
                assert!(!direct.clicked() && !direct.dragged() && !direct.hovered());
            }
            let expected = if keep { authored } else { authored * content.visuals().disabled_alpha() };
            assert!((content.opacity() - expected).abs() < 0.001);
            source_alpha = (255.0 * expected).round() as u8;
            content.painter().rect_filled(card, 0.0, source_ink);
            if own_veil {
                let p = ui.painter().with_clip_rect(body);
                if want_marker {
                    modal_backdrop_paint::paint_dialog_backdrop(&p, body, 1.0, 1.0,
                        |blur| Some(std::sync::Arc::new(blur)));
                } else {
                    modal_backdrop_paint::paint_power_backdrop(&p, body, 0.0, 1.0, |_| None);
                }
                p.rect_filled(sheet, 0.0, sheet_ink);
            }
        });
        out.textures_delta.clear();
        let mut order = Vec::new();
        for entry in &out.shapes {
            match &entry.shape {
                egui::Shape::Rect(r) if r.rect == card => {
                    assert!((i16::from(r.fill.a()) - i16::from(source_alpha)).abs() <= 1);
                    if keep && fade == 1.0 { assert_eq!(r.fill, source_ink); }
                    order.push(0);
                }
                egui::Shape::Callback(marker) if marker.rect == body => {
                    let blur = marker.callback.downcast_ref::<modal_backdrop_paint::BackdropBlur>().unwrap();
                    assert!((blur.sigma_points() - 3.0).abs() < 0.001);
                    assert!(blur.kernel(1.0).unwrap().preserve_destination_alpha);
                    order.push(1);
                }
                egui::Shape::Rect(r) if r.rect == body && r.fill == dim => order.push(2),
                egui::Shape::Rect(r) if r.rect == sheet && r.fill == sheet_ink => order.push(3),
                _ => (),
            }
        }
        assert_eq!(order, if want_marker { vec![0, 1, 2, 3] }
            else if own_veil { vec![0, 2, 3] } else { vec![0] });
    }
}

#[test]
fn w113_top_level_mt01_pose_scope_and_terminal_repaint_gate() {
    let (old,new)=top_level_poses(0.0);
    assert_eq!(old,Some(TopLevelPose::SETTLED));
    assert_eq!(new,TopLevelPose{scale:0.95,alpha:0.0});
    let (old,new)=top_level_poses(0.1);
    assert!(old.unwrap().scale>0.95 && old.unwrap().alpha<1.0);
    assert_eq!(new.alpha,0.0);
    assert_eq!(top_level_poses(0.2).0,None);
    let (_,new)=top_level_poses(0.5);
    assert!(new.scale>0.95 && new.scale<1.0 && new.alpha>0.0 && new.alpha<1.0);
    for t in [0.8,1.0,f64::NAN,-1.0] {
        assert_eq!(top_level_poses(t),(None,TopLevelPose::SETTLED));
    }
    assert!(top_level_route(&Page::Tab(Tab::Home)));
    assert!(!top_level_route(&Page::GameManage(42)));
    assert!(!top_level_route(&Page::Settings));
    assert!(!top_level_route(&Page::Search));
    let pane=Rect::from_min_size(pos2(0.0,0.0),vec2(100.0,100.0));
    let scope=TopLevelScope{owner:(1,true),login_epoch:1,text_pct:100,viewport:egui::ViewportId::ROOT,boundary:Default::default(),pane,pixels_per_point:1.0,layer:egui::LayerId::new(egui::Order::Middle,Id::new("top-test"))};
    let capture=||vec![egui::epaint::ClippedShape::new(pane,egui::Shape::rect_filled(pane,0.0,Color32::WHITE))];
    let mut motion=TopLevelMotion::default();
    motion.observe(Some(scope),1,1,1.0);
    motion.painted=capture();
    assert!(motion.input_unsettled(2, 0.0, true));
    assert!(!motion.input_unsettled(2, 0.0, false)); // reduced-motion, never started
    motion.observe(Some(scope),2,2,0.0);
    assert!(motion.sliding && !motion.outgoing.is_empty());
    assert!(motion.input_unsettled(2, 1.0, false)); // previous paint still unsettled
    motion.observe(Some(scope),2,3,0.2);
    assert!(motion.sliding && motion.outgoing.is_empty());
    motion.observe(Some(scope),2,4,0.8);
    assert!(!motion.sliding);
    assert!(!motion.input_unsettled(2, 0.8, false));
    motion.painted=capture();
    motion.observe(None,2,5,0.3);
    assert!(motion.painted.is_empty() && motion.outgoing.is_empty() && !motion.sliding);
    motion.observe(Some(scope),2,6,0.4);
    assert!(!motion.sliding);
    motion.painted=capture();
    let changed=TopLevelScope{owner:(2,true),..scope};
    motion.observe(Some(changed),3,7,0.0);
    assert!(!motion.sliding && motion.painted.is_empty() && motion.outgoing.is_empty());
}

#[test]
fn w120_top_level_mt01_hidden_enter_does_not_evict_visible_outgoing_on_retarget() {
    let pane = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
    let scope = TopLevelScope {
        owner: (1, true), login_epoch: 1, text_pct: 100, viewport: egui::ViewportId::ROOT,
        boundary: Default::default(), pane,
        pixels_per_point: 1.0,
        layer: egui::LayerId::new(egui::Order::Middle, Id::new("mt01-busy-page")),
    };
    let shape = egui::epaint::ClippedShape::new(
        pane, egui::Shape::rect_filled(pane, 0.0, Color32::WHITE),
    );
    let (exit, enter) = top_level_poses(0.1);
    let mut outgoing = shape.clone();
    top_level_pose_shape(&mut outgoing, pane, exit.unwrap());
    let mut hidden = shape.clone();
    top_level_pose_shape(&mut hidden, pane, enter);
    assert!(matches!(hidden.shape, egui::Shape::Noop));

    // One unrelated shape, the visible outgoing paint, then a full incoming
    // page. The 1,025 raw slots must not evict the one visible body shape.
    let entries = [shape.clone(), outgoing.clone()].into_iter()
        .chain(std::iter::repeat_n(hidden, TOP_LEVEL_PAINT_MAX_SHAPES))
        .collect::<Vec<_>>();
    let mut motion = TopLevelMotion::default();
    motion.observe(Some(scope), 1, 1, 0.1);
    motion.painted = capture_top_level_paint(entries.iter(), 1, 2, entries.len(), enter);
    assert_eq!(motion.painted.len(), 1);
    assert_eq!(motion.painted[0].clip_rect, outgoing.clip_rect);
    assert_eq!(motion.painted[0].transform_after_tessellation, outgoing.transform_after_tessellation);
    assert!(motion.input_unsettled(2, 0.0, true));
    motion.observe(Some(scope), 2, 2, 0.0);
    assert!(motion.sliding && motion.outgoing.len() == 1);
    assert_eq!(motion.outgoing[0].transform_after_tessellation, outgoing.transform_after_tessellation);

    // The actual visible capture budget is still hard; no huge paint is
    // retained even during an eligible, unoccluded settled frame.
    let oversized = std::iter::repeat_n(&shape, TOP_LEVEL_PAINT_MAX_SHAPES + 1);
    assert!(capture_top_level_paint(
        oversized, 0, 0, TOP_LEVEL_PAINT_MAX_SHAPES + 1, TopLevelPose::SETTLED,
    ).is_empty());
}

#[test]
fn w120_top_level_mt01_repaint_deadline_is_shared_with_the_css_timeline() {
    use std::time::Duration;
    assert_eq!(TOP_LEVEL_SETTLE_SECS, 0.8);
    assert_eq!(top_level_poses(0.2), (None, TopLevelPose { scale: 0.95, alpha: 0.0 }));
    assert!(top_level_repaint_delay(true, 0.0).unwrap() <= Duration::from_secs_f64(1.0 / 60.0));
    assert_eq!(top_level_repaint_delay(true, 0.799), Some(Duration::from_millis(1)));

    // Reduced motion or an occlusion resets sliding, so no timer survives.
    assert_eq!(top_level_repaint_delay(false, 0.2), None);
    for t in [0.8, 1.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(top_level_repaint_delay(true, t), None);
        assert_eq!(top_level_poses(t), (None, TopLevelPose::SETTLED));
    }
}

fn top_level_pose_shape(entry:&mut egui::epaint::ClippedShape,screen:Rect,pose:TopLevelPose) {
    use steam_ui::modals::zoo::{native_shape_can_animate,fade_native_shape};
    if !native_shape_can_animate(&entry.shape) { return; }
    fade_native_shape(&mut entry.shape,pose.alpha);
    if pose.scale!=1.0 {
        let tx=egui::emath::TSTransform{
            scaling:pose.scale,translation:screen.center().to_vec2()*(1.0-pose.scale),
        };
        entry.clip_rect=tx.mul_rect(entry.clip_rect).intersect(screen);
        entry.transform_after_tessellation=tx*entry.transform_after_tessellation;
    }
}

/// Eased `0.0..=1.0` transition progress that collapses immediately to `1.0`
/// (without requesting extra repaints) when reduced-motion is active.
pub(crate) fn motion_since(ui: &Ui, start: f64, secs: f32, reduced_motion: bool) -> f32 {
    let duration = motion_duration(secs, reduced_motion);
    if duration <= 0.0 {
        1.0
    } else {
        since(ui, start, duration)
    }
}

// At most the first transitional and first settled transform per armed
// process. Starting already settled consumes both slots (no later false pair).
fn tb0c_settings_transform_phase(
    claimed: &std::sync::atomic::AtomicU8, progress: f32,
) -> Option<&'static str> {
    use std::sync::atomic::Ordering::Relaxed;
    if !progress.is_finite() || !(0.0..=1.0).contains(&progress) { return None; }
    if progress == 1.0 {
        (claimed.fetch_or(3, Relaxed) & 2 == 0).then_some("first_settled")
    } else {
        claimed.compare_exchange(0, 1, Relaxed, Relaxed).ok().map(|_| "first_transition")
    }
}

#[cfg(test)]
mod tb0c_gate_tests {
    use super::*;

    #[test]
    fn tb0c_diagnostic_gate_covers_the_native_route_set_without_fps_contrast() {
        let ctx = egui::Context::default();
        let _restore = SteamSkinFrameGuard::enter(false);
        let mut bp = BigPicture::default();
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        bp.quick_access = Some(quick_access::QuickAccess::new(0.0, quick_access::Section::System));
        let mut prefs = crate::app::Prefs::default();
        prefs.fps_high_contrast = true;
        prefs.bigpicture_scale = 1.3;
        let mut cfg = system::accessibility::AccessibilityConfig::default();
        cfg.ui_text_scale_pct = 100;
        assert_eq!(publish_decky_live_accessibility_keys(&ctx, &prefs, &cfg).1, false);
        assert_eq!(ctx.data(|d| d.get_temp::<u8>(Id::unique("aurora_decky_live_scale_pct"))), Some(130));
        for page in [Page::Tab(Tab::Home), Page::Tab(Tab::Library), Page::Tab(Tab::Store),
            Page::Tab(Tab::Downloads), Page::Tab(Tab::Friends), Page::Game(1), Page::GameManage(1),
            Page::Controller(1), Page::Settings, Page::Search, Page::Market(MarketTab::BuyOrders),
            Page::Embedded("community".into(), None), Page::Embedded("market".into(), None),
            Page::Embedded("inventory".into(), None), Page::Embedded("workshop".into(), None)] {
            bp.stack = vec![page];
            assert_eq!(bp.tb0c_qam_gate_snapshot(&ctx, false), (true, true), "{:?}", bp.page());
            assert_eq!(bp.tb0c_qam_gate_snapshot(&ctx, true), (false, false));
        }
        for page in [Page::Shots(1, 0), Page::Video(1, 0)] {
            bp.stack = vec![page];
            assert_eq!(bp.tb0c_qam_gate_snapshot(&ctx, false), (false, true), "{:?}", bp.page());
        }
        bp.stack = vec![Page::Settings];
        bp.launch_dialog = true;
        assert_eq!(bp.tb0c_qam_gate_snapshot(&ctx, false), (false, true));
        bp.launch_dialog = false;
        cfg.high_contrast = true;
        let (_, interface_hc, _) = publish_decky_live_accessibility_keys(&ctx, &prefs, &cfg);
        assert_eq!(bp.tb0c_qam_gate_snapshot(&ctx, interface_hc), (false, false));
        bp.surface = PictureSurface::Pages;
        assert_eq!(bp.tb0c_qam_gate_snapshot(&ctx, false), (false, false));
        bp.surface = PictureSurface::Launcher;
        bp.quick_access = None;
        assert_eq!(bp.tb0c_qam_gate_snapshot(&ctx, false), (false, false));
    }

    #[test]
    fn tb0c_settings_transform_budget_separates_motion_from_settled() {
        use std::sync::atomic::AtomicU8;
        let phases = AtomicU8::new(0);
        assert_eq!(tb0c_settings_transform_phase(&phases, f32::NAN), None);
        assert_eq!(tb0c_settings_transform_phase(&phases, -1.0), None);
        assert_eq!(tb0c_settings_transform_phase(&phases, 0.028), Some("first_transition"));
        assert_eq!(tb0c_settings_transform_phase(&phases, 0.995), None);
        assert_eq!(tb0c_settings_transform_phase(&phases, 1.0), Some("first_settled"));
        assert_eq!(tb0c_settings_transform_phase(&phases, 1.0), None);
        assert_eq!(tb0c_settings_transform_phase(&phases, 0.2), None);
        let already_settled = AtomicU8::new(0);
        assert_eq!(tb0c_settings_transform_phase(&already_settled, 1.0), Some("first_settled"));
        assert_eq!(tb0c_settings_transform_phase(&already_settled, 0.2), None);
    }
}

fn is_odin_session_env(val: Option<&std::ffi::OsStr>) -> bool {
    val == Some(std::ffi::OsStr::new("1"))
}

/// Narrow pure classifier for System Mode and opening splash labels so dedicated
/// Odin 3 sessions (`AURORA_ODIN_SESSION=1`) do not mislabel themselves as Deck preview.
#[derive(Clone, Copy)]
struct ModeLabelsInput {
    linux_arm64: bool,
    odin_session: bool,
    steam_deck: bool,
    deck_preview: bool,
    windowed: bool,
    probe: bool,
    demo: bool,
}

impl ModeLabelsInput {
    fn live(bp: &BigPicture, demo: bool) -> Self {
        Self {
            linux_arm64: cfg!(all(target_os = "linux", target_arch = "aarch64")),
            odin_session: is_odin_session_env(std::env::var_os("AURORA_ODIN_SESSION").as_deref()),
            steam_deck: bp.system.is_steam_deck(),
            deck_preview: bp.deck_preview,
            windowed: bp.windowed,
            probe: std::env::var_os("AURORA_WAYLAND_PROBE").is_some(),
            demo,
        }
    }

    fn is_dedicated_odin_session(self) -> bool {
        self.linux_arm64
            && self.odin_session
            && !self.steam_deck
            && self.deck_preview
            && !self.windowed
            && !self.probe
            && !self.demo
    }

    fn system_mode(self) -> &'static str {
        if self.steam_deck {
            t!("Steam Deck")
        } else if self.is_dedicated_odin_session() {
            t!("Odin 3 game mode")
        } else if self.deck_preview {
            t!("Steam Deck preview")
        } else {
            t!("Big Picture")
        }
    }

    fn intro_label(self) -> &'static str {
        if self.is_dedicated_odin_session() {
            t!("Odin 3 game mode")
        } else if self.deck_preview {
            t!("Deck preview")
        } else {
            t!("Big Picture")
        }
    }
}

fn typing_target_id(bp: &BigPicture, page: &Page) -> Option<Id> {
    if bp.activate_product.is_open() {
        return Some(activate_product::key_field_id());
    }
    if let Some(edit)=bp.launcher_achievement_edit.as_ref().filter(|e|e.scope.page_current(bp)){
        return Some(screens::private_ui_id(("launcher-achievement-osk",edit.scope)));
    }
    if let Some(target) = bp.status_osk_target(page) {
        return Some(target);
    }
    match page {
        Page::GameManage(id) if bp.manage.launch.is_some() => Some(Id::unique(("bp-launch-options", *id))),
        Page::Search => Some(Id::unique("bp-osk-search")),
        Page::Chat(target) => Some(Id::unique(("bp-osk-chat", target))),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Page::LocalCollections(owner, app) if bp.library_search_open => Some(Id::unique(("local-name", owner, app))),
        Page::Tab(Tab::Library) if bp.library_search_open => Some(Id::unique("bp-osk-lib")),
        _ => bp.profile.active_target_id(page),
    }
}

fn split_osk_field<'a>(bp: &'a mut BigPicture, page: &Page) -> Option<(&'a mut osk::OskState, &'a mut String)> {
    if bp.activate_product.is_open() {
        let field = bp.activate_product.key_mut()?;
        return Some((&mut bp.osk, field));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(page, Page::LocalCollections(..)) && bp.library_search_open {
        return Some((&mut bp.osk, &mut bp.local_groups.draft));
    }
    if let Page::GameManage(id) = page {
        let draft = bp.manage.launch.as_mut().filter(|edit| edit.app == *id)?;
        return Some((&mut bp.osk, &mut draft.text));
    }
    if bp.launcher_achievement_edit.as_ref().is_some_and(|e|e.scope.page_current(bp)){
        let edit=bp.launcher_achievement_edit.as_mut()?;
        return Some((&mut bp.osk,&mut edit.text));
    }
    if bp.status_editing_for(page) {
        let draft = bp.detail_status.as_mut()?;
        return Some((&mut bp.osk, &mut draft.text));
    }
    let BigPicture { osk, query, drafts, library_query, profile, library_search_open, .. } = bp;
    let field: &mut String = if matches!(page, Page::Chat(_)) {
        &mut drafts.text
    } else if *page == Page::Tab(Tab::Library) && *library_search_open {
        library_query
    } else if let Some(s) = profile.active_text_mut(page) {
        s
    } else if *page == Page::Search {
        query
    } else {
        return None;
    };
    Some((osk, field))
}

// Activation owns the field even when the underlying page is ordinary Search.
// Filter both direct Copy/Cut buttons and Ctrl+C/X results before any side effect.
fn apply_launcher_field_edit(
    bp: &mut BigPicture,
    page: &Page,
    action: osk::OverlayAction,
    ctx: &egui::Context,
) -> Option<osk::EditOutcome> {
    let copy_allowed = !bp.activate_product.is_open() && bp.launcher_achievement_edit.is_none();
    let (osk, field) = split_osk_field(bp, page)?;
    let mut outcome = osk::apply_overlay_action(osk, field, action, None, false);
    if !copy_allowed {
        outcome.copy = false;
        outcome.cut = false;
    }
    if outcome.copy {
        ctx.copy_text(field.clone());
    }
    if outcome.cut {
        outcome.changed = osk::delete_before_caret(osk, field, false);
    }
    Some(outcome)
}

fn apply_field_overlay_action(
    bp: &mut BigPicture,
    page: &Page,
    action: osk::OverlayAction,
    ctx: &egui::Context,
    my_id: SteamId,
    client: &client::Client,
    view_h: f32,
) -> Option<osk::EditOutcome> {
    let outcome = apply_launcher_field_edit(bp, page, action, ctx)?;
    if outcome.request_paste {
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }
    if bp.activate_product.is_open() {
        if outcome.changed {
            bp.activate_product.on_key_edited();
        }
        if outcome.submitted {
            bp.activate_product.on_osk_submit();
        } else if outcome.hide {
            bp.close_osk();
        }
        return Some(outcome);
    }
    if outcome.tab_dir != 0 && *page == Page::ProfileEdit {
        if bp.profile.cycle_edit_field(outcome.tab_dir) {
            if let Some(new_id) = typing_target_id(bp, page)
                && let Some((osk, new_field)) = split_osk_field(bp, page)
            {
                osk.sync_target(new_id, new_field);
            }
        }
    }
    if outcome.scroll_page != 0 {
        if matches!(page, Page::Chat(_)) {
            bp.chat_nudge += outcome.scroll_page as f32 * 2.5;
        } else if *page == Page::ProfileEdit {
            bp.profile.edit.body_scroll.target += outcome.scroll_page as f32 * view_h * 0.65;
        } else {
            bp.scroller("page").target += outcome.scroll_page as f32 * view_h * 0.65;
        }
    }
    if bp.launcher_achievement_edit.as_ref().is_some_and(|e|e.scope.page_current(bp)){
        if outcome.submitted {
            let edit=bp.launcher_achievement_edit.take()?;
            let key=launcher_achievement_key(ctx,"result");
            ctx.data_mut(|d|d.insert_temp(key,LauncherAchievementSearchResult{scope:edit.scope,text:edit.text}));
            bp.osk.reset_focus();
            bp.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
            ctx.request_repaint();
        } else if outcome.hide {bp.close_osk();}
        return Some(outcome);
    }
    if bp.status_editing_for(page) {
        if outcome.submitted {
            let app_id = bp.detail_status.as_ref()?.scope.app_id;
            if bp.detail_status.as_mut()?.finish_edit() {
                bp.restore_status_opener(app_id);
            }
        } else if outcome.hide {
            bp.close_osk();
        }
        return Some(outcome);
    }
    if outcome.submitted {
        match page {
            Page::Search => {
                bp.submitted = bp.query.trim().to_string();
                bp.search_osk_open = false;
            }
            p if p.library_field() => bp.library_search_open = false,
            Page::Chat(target) => bp.drafts.request(*target),
            Page::Profile(raw_id) => {
                let target = if *raw_id == 0 { my_id } else { *raw_id };
                let trimmed = bp.profile.comment_draft.trim().to_string();
                if !trimmed.is_empty() && trimmed.chars().count() <= 1000 {
                    client.send(client::Command::PostComment { steam_id: target, text: trimmed });
                }
                bp.profile.comment_open = false;
            }
            Page::ProfileGames(_) => bp.profile.games_search_open = false,
            Page::ProfileEdit => bp.profile.edit.active_field = None,
            _ => {}
        }
    }
    if outcome.hide {
        bp.close_osk();
    }
    Some(outcome)
}

fn hint_arrows(pad_mode: bool) -> String {
    if pad_mode {
        format!("{} / {}", icons::CARET_LEFT, icons::CARET_RIGHT)
    } else {
        "← / →".to_string()
    }
}

fn hint_bar_height(screen: Rect, s: f32) -> f32 {
    (74.0 * s).min(screen.height() * 0.30).max(0.0)
}

fn fit_tabs(available: egui::Rangef, center: f32, s: f32, text: [f32; TABS.len()]) -> (f32, f32, f32, [f32; TABS.len()]) {
    let count = TABS.len() as f32;
    let available_width = available.span();
    let text_total = text.iter().sum::<f32>();
    // Reduce whitespace first, then reduce text and padding together.
    let spacing = 10.0 * s * (count - 1.0);
    let padding = ((available_width - text_total - spacing) / count).clamp(12.0 * s, 38.0 * s);
    let natural = text_total + padding * count + spacing;
    let fit = (available_width / natural).min(1.0);
    let widths = text.map(|width| (width + padding) * fit);
    let gap = 10.0 * s * fit;
    let total = (widths.iter().sum::<f32>() + gap * (count - 1.0)).min(available_width);
    let start = (center - total / 2.0).clamp(available.min, (available.max - total).max(available.min));
    (start, fit, gap, widths)
}

fn exit_shortcut(ctx: &egui::Context) -> bool {
    let mut exit = false;
    ctx.input_mut(|i| i.events.retain(|event| {
        if let egui::Event::Key { key, pressed, repeat, modifiers, .. } = event
            && !modifiers.alt && !modifiers.mac_cmd && modifiers.shift
            && match key {
                egui::Key::Escape => !modifiers.ctrl,
                egui::Key::B => modifiers.ctrl,
                _ => false,
            }
        {
            exit |= *pressed && !*repeat;
            false
        } else {
            true
        }
    }));
    exit
}

pub(crate) fn tab_id(tab: Tab) -> Id {
    Id::unique(("bp-tab", tab.index()))
}

fn top_logo_id() -> Id {
    Id::unique("bp-top-logo")
}

fn top_playing_id() -> Id {
    Id::unique("bp-top-playing")
}

fn top_exit_id() -> Id {
    Id::unique("bp-top-exit")
}

fn top_qa_id() -> Id {
    Id::unique("bp-top-qa")
}

fn clock_sync_now_id() -> Id {
    Id::unique("bp-clock-sync-now")
}

fn clock_recovery_banner_colors(
    steam: bool,
    focused: bool,
    theme: &Theme,
) -> (Color32, Color32, Color32, Color32, Color32) {
    let bg = if steam { steam_skin::SpPalette::GREYNEUTRAL_6 } else { theme.raised };
    let border = if steam { steam_skin::SpPalette::BLUE_8 } else { theme.away };
    let fg = if steam { steam_skin::SpPalette::HIGH_EMPHASIS } else { theme.text };
    let btn_fill = if focused {
        steam_skin::SpPalette::FOCUS_BG
    } else if steam {
        steam_skin::SpPalette::BLUE_8
    } else {
        theme.accent
    };
    let btn_fg = if focused || steam {
        steam_skin::SpPalette::FOCUS_INK
    } else {
        theme.on_accent
    };
    (bg, border, fg, btn_fill, btn_fg)
}

fn suppress_clock_sync_ring_if_steam(focus: &mut Focus, steam: bool, focused: bool) {
    if steam && focused {
        focus.hide_ring();
    }
}

fn active_download_summary(downloads: &HashMap<AppId, model::DownloadStatus>) -> Option<(f32, String)> {
    let dl = downloads
        .values()
        .find(|d| !d.paused && !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))?;
    let frac = if dl.download_total > 0 {
        (dl.downloaded as f64 / dl.download_total as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let pct = (frac * 100.0).round().clamp(0.0, 100.0) as u8;
    Some((frac, format!("{pct}%")))
}

/// Perform a short, bounded plain-HTTP `HEAD` probe to read the `Date:` header when TLS is blocked by clock skew.
fn probe_plain_http_date_utc(cfg: &system::clock_recovery::PlainHttpDateProbeConfig) -> Option<u64> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    if !cfg.is_valid() {
        return None;
    }
    for url in &cfg.endpoints {
        let Some(rest) = url.strip_prefix("http://") else {
            continue;
        };
        let (host, path) = rest.split_once('/').map_or((rest, "/"), |(h, p)| (h, p));
        let path_with_slash = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        let Ok(mut addrs) = (host, 80u16).to_socket_addrs() else {
            continue;
        };
        let Some(addr) = addrs.next() else {
            continue;
        };
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, cfg.timeout) else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(cfg.timeout));
        let _ = stream.set_write_timeout(Some(cfg.timeout));
        let req = format!("HEAD {path_with_slash} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        if stream.write_all(req.as_bytes()).is_err() {
            continue;
        }
        let mut buf = [0u8; 2048];
        let Ok(n) = stream.read(&mut buf) else {
            continue;
        };
        if n > 0 {
            let headers = String::from_utf8_lossy(&buf[..n]);
            if let Some(utc) = system::clock_recovery::parse_http_response_date_header(&headers) {
                return Some(utc);
            }
        }
    }
    None
}

fn is_tab_id(id: Id) -> bool {
    TABS.iter().any(|t| tab_id(*t) == id)
}

fn is_bar_id(id: Id) -> bool {
    is_tab_id(id)
        || id == top_logo_id()
        || id == top_playing_id()
        || id == top_bell_id()
        || id == top_qa_id()
        || id == top_exit_id()
        || id == top_avatar_id()
        || id == top_search_id()
        || id == top_download_id()
        || id == top_settings_id()
        || id == steam_ui::chrome::top_voice_id()
        || id == clock_sync_now_id()
}

/// Tab names, with a count where it helps (downloads, friends online).
pub(crate) fn tab_label(f: &Frame, tab: Tab) -> String {
    match tab {
        Tab::Downloads => {
            let n = f.app.state.downloads.values().filter(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)).count() + f.app.state.download_queue.len();
            if n > 0 { format!("{} · {n}", tab.label()) } else { tab.label().to_string() }
        }
        _ => tab.label().to_string(),
    }
}

/// The glyph for a press: controller buttons, or keys.
pub(crate) fn glyph_for(p: Press, pad: bool, swap_ab: bool) -> (&'static str, bool) {
    match (p, pad) {
        (Press::A, true) => (if swap_ab { "B" } else { "A" }, true),
        (Press::B, true) => (if swap_ab { "A" } else { "B" }, true),
        (Press::X, true) => ("X", true),
        (Press::Y, true) => ("Y", true),
        (Press::Lb, true) => ("LB", false),
        (Press::Rb, true) => ("RB", false),
        (Press::Lb, false) => ("Q", false),
        (Press::Rb, false) => ("E", false),
        (Press::Lt, true) => ("LT", false),
        (Press::Rt, true) => ("RT", false),
        (Press::Start, true) => (icons::LIST, true),
        (Press::A, false) => ("Enter", false),
        (Press::B, false) => ("Esc", false),
        (Press::X, false) => ("X", false),
        (Press::Y, false) => ("Y", false),
        (Press::Lt, false) => ("[", false),
        (Press::Rt, false) => ("]", false),
        (Press::Start, false) => ("M", false),
        (Press::QuickAccess, true) => (icons::DOTS, true),
        (Press::QuickAccess, false) => ("F2", false),
        (_, true) => ("LB", false),
        (_, false) => ("Q", false),
    }
}

#[cfg(test)]
mod guide_tests {
    use super::*;

    #[test]
    fn hints_follow_the_physical_buttons_but_not_on_keyboard() {
        for (swap, confirm, back) in [(false, "A", "B"), (true, "B", "A")] {
            assert_eq!(glyph_for(Press::A, true, swap), (confirm, true));
            assert_eq!(glyph_for(Press::B, true, swap), (back, true));
            assert_eq!(glyph_for(Press::A, false, swap), ("Enter", false));
            assert_eq!(glyph_for(Press::B, false, swap), ("Esc", false));
            assert_eq!(glyph_for(Press::X, true, swap), ("X", true));
        }
    }

    #[test]
    fn sync_input_tuning_tracks_changes_immediately_without_stale_cache() {
        let mut bp = BigPicture::default();
        assert!(bp.sync_input_tuning(false, 1, 1));
        assert!(!bp.sync_input_tuning(false, 1, 1));
        assert!(bp.sync_input_tuning(false, 2, 1));
        assert!(!bp.sync_input_tuning(false, 2, 1));
        assert_eq!(bp.last_tuned, Some((false, 2, 1)));
    }

    #[test]
    fn w177_launch_card_consumes_pad_without_replaying_confirm_on_detail() {
        let mut bp = BigPicture::default();
        bp.queued.extend([Press::Move(Dir::Right), Press::A]);
        bp.modal_keys.push((egui::Key::Enter, egui::Modifiers::NONE));
        assert_eq!(bp.take_launch_progress_pad(), (1, true, false));
        assert!(bp.modal_keys.is_empty());
        assert_eq!(bp.take_launch_progress_pad(), (0, false, false));
        bp.queued.push(Press::B);
        assert_eq!(bp.take_launch_progress_pad(), (0, false, true));
    }

    #[test]
    fn w26_launch_menu_opening_batch_is_exclusive() {
        use crate::launch_popup::LaunchMenuTarget;
        let mut bp = BigPicture::default();
        for (opener, second, wanted) in [
            (Press::Guide, Press::QuickAccess, LaunchMenuTarget::Guide),
            (Press::QuickAccess, Press::Guide, LaunchMenuTarget::QuickAccess),
        ] {
            bp.queued.extend([Press::A, Press::B, opener, Press::Move(Dir::Down), opener, second]);
            bp.modal_keys.push((egui::Key::Enter, egui::Modifiers::NONE));
            bp.pointer_hint = Some(Press::A);
            assert_eq!(bp.take_launch_progress_batch(true), ((0, false, false), Some(wanted)));
            assert!(bp.modal_keys.is_empty());
            assert!(bp.pointer_hint.is_none());
            assert_eq!(bp.take_launch_progress_batch(true), ((0, false, false), None));
            bp.queued.extend([opener, Press::B]);
            assert_eq!(bp.take_launch_progress_batch(false), ((0, false, true), None));
        }
    }

    #[test]
    fn w26_launch_menu_retires_opening_hold_release_and_duplicate_frame() {
        let mut bridge = LaunchMenuHandoff { ticket: crate::launch_popup::LaunchMenuTicket::fixture(),
            first_paint: None, last_input_frame: None, input: TopLevelInputFence::default() };
        let held = GestureEdges { down: true, pressed: true, released: false };
        let still_held = GestureEdges { down: true, pressed: false, released: false };
        let released = GestureEdges { down: false, pressed: false, released: true };
        let clean = GestureEdges::default();
        assert!(bridge.observe_edges(10, true, held, held).blocks_activation());
        assert!(bridge.observe_edges(15, false, still_held, still_held).blocks_activation()); // first actual paint even after skipped frames
        assert!(bridge.observe_edges(16, false, released, released).blocks_activation());
        assert!(bridge.observe_edges(16, false, clean, clean).blocks_activation());
        assert!(!bridge.observe_edges(17, false, clean, clean).blocks_activation());
        assert!(bridge.observe_edges(17, false, clean, clean).blocks_activation()); // no replay on second egui pass
        assert!(!bridge.observe_edges(18, false, held, clean).blocks_activation()); // fresh input now legal
    }

    #[test]
    fn w26_launch_menu_opens_native_drawers_and_returns_only_current_ticket() {
        use crate::launch_popup::{LaunchMenuTicket, LaunchMenuTarget};
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput { focused: true, ..Default::default() };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx();
            for target in [LaunchMenuTarget::Guide, LaunchMenuTarget::QuickAccess] {
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.launch_dialog = true;
                bp.sync_modal_focus_arbitration();
                let ticket = LaunchMenuTicket::fixture();
                assert!(bp.begin_launch_menu(ctx, ticket, target));
                assert_eq!(bp.menu.is_some(), target == LaunchMenuTarget::Guide);
                assert_eq!(bp.quick_access.is_some(), target == LaunchMenuTarget::QuickAccess);
                assert!(!bp.launch_dialog);
                let instance = Some(ticket.popup_instance());
                assert!(bp.reconcile_launch_menu(ctx, Some(ticket), instance, false));
                // An asynchronous terminal can leave the old Launching
                // struct allocated. Retire its drawer and never revive it.
                assert!(bp.reconcile_launch_menu(ctx, None, instance, false));
                assert!(bp.menu.is_none() && bp.quick_access.is_none());
                assert!(bp.launch_menu_handoff.is_none());
                assert!(bp.reconcile_launch_menu(ctx, None, instance, false));
                // A genuinely different popup instance remains eligible.
                assert!(!bp.reconcile_launch_menu(ctx, None, Some(ticket.popup_instance() + 1), false));

                bp.launch_dialog = true;
                bp.sync_modal_focus_arbitration();
                assert!(bp.begin_launch_menu(ctx, ticket, LaunchMenuTarget::Guide));
                bp.menu = None; // the real drawer's normal close animation retired it
                bp.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
                assert!(!bp.reconcile_launch_menu(ctx, Some(ticket), instance, false));
                assert!(bp.launch_menu_handoff.is_none());
                assert!(bp.queued.is_empty());
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w26_launch_menu_rejects_an_unfocused_root_without_consuming_the_card() {
        use crate::launch_popup::{LaunchMenuTarget, LaunchMenuTicket};
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput { focused: false, ..Default::default() };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(false);
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx();
            assert!(!handoff::focused(ctx));
            for target in [LaunchMenuTarget::Guide, LaunchMenuTarget::QuickAccess] {
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.launch_dialog = true;
                bp.sync_modal_focus_arbitration();
                assert!(!bp.begin_launch_menu(ctx, LaunchMenuTicket::fixture(), target));
                assert!(bp.launch_dialog);
                assert!(bp.menu.is_none() && bp.quick_access.is_none());
                assert!(bp.launch_menu_handoff.is_none());
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w40b_unbridged_presses_never_activate_the_obscured_root() {
        for p in [Press::Guide, Press::QuickAccess, Press::A, Press::B, Press::Move(Dir::Left),
            Press::Move(Dir::Right), Press::Move(Dir::Up), Press::Move(Dir::Down), Press::Screenshot, Press::SaveClip] {
            let ev = PadEvent::Press(p);
            assert_eq!(unbridged_pad_route(true, false, &ev), DrawerPadRoute::Press(p));
            assert_eq!(unbridged_pad_route(false, true, &ev), DrawerPadRoute::Discard);
            assert_eq!(unbridged_pad_route(false, false, &ev), DrawerPadRoute::Root);
        }
        let sampled = std::time::Instant::now();
        assert_eq!(unbridged_pad_route(true, false, &PadEvent::ConfirmDown(false, None, sampled)), DrawerPadRoute::Edge(false, None, sampled));
        assert_eq!(unbridged_pad_route(true, false, &PadEvent::GuideChordSheet(true)), DrawerPadRoute::Discard);
        assert_eq!(unbridged_pad_route(true, false, &PadEvent::Connected(1)), DrawerPadRoute::Root);
    }

    #[test]
    fn w51_drawer_handoff_baselines_held_chords_even_when_reader_stays_active() {
        let mut owner = None;
        let mut active = true;
        for (next, focused, handoff, expected_changes) in [
            (None, true, false, 0),
            (Some(3), true, true, 2),
            (Some(3), false, false, 0),
            (Some(4), false, true, 2),
            (None, true, true, 2),
            (None, true, false, 0),
            (Some(5), false, true, 2),
            (None, false, true, 1),
            (None, true, false, 1),
        ] {
            let mut changes = 0;
            let (changed_owner, changed_focus) = sync_drawer_pad_focus(&mut owner, next, focused, |level| {
                let changed = std::mem::replace(&mut active, level) != level;
                if changed { changes += 1; }
                changed
            });
            assert_eq!(owner, next);
            assert_eq!(changed_owner, handoff);
            assert_eq!(active, focused || next.is_some());
            assert_eq!(changes, expected_changes);
            assert_eq!(changed_focus, changes != 0);
        }
    }

    #[test]
    fn w51_drawer_transfer_discards_previous_confirm_and_force_quit_witnesses() {
        use input::{ForceQuitEvent, ForceQuitTicket};
        let ticket = ForceQuitTicket::fixture(7, 3);
        let now = std::time::Instant::now();
        for owns in [true, false] {
            assert_eq!(unbridged_pad_route(owns, true, &PadEvent::Connected(0)), DrawerPadRoute::Root);
        }
        for event in [
            PadEvent::Press(Press::Guide), PadEvent::Press(Press::B), PadEvent::Press(Press::A),
            PadEvent::ConfirmDown(true, Some(now), now), PadEvent::ConfirmDown(false, Some(now), now),
            PadEvent::ForceQuitWitness(ForceQuitEvent::Prompt(ticket)),
            PadEvent::ForceQuitWitness(ForceQuitEvent::Neutral(ticket)),
            PadEvent::ForceQuitWitness(ForceQuitEvent::Revoked(ticket)),
        ] {
            for owns in [true, false] {
                assert_eq!(unbridged_pad_route(owns, true, &event), DrawerPadRoute::Discard);
            }
            if matches!(event, PadEvent::ForceQuitWitness(_)) {
                assert_eq!(unbridged_pad_route(true, false, &event), DrawerPadRoute::Discard);
            }
            assert_eq!(unbridged_pad_route(false, false, &event), DrawerPadRoute::Root);
        }
    }

    #[test]
    fn w37_only_unowned_fullscreen_system_edges_enter_the_drawer() {
        for press in [Press::Guide, Press::QuickAccess, Press::ToggleOsk, Press::A, Press::B,
            Press::ForceQuitPrompt, Press::Screenshot] {
            for (playing, focused, owned) in [(true, false, false), (false, false, false),
                (true, true, false), (true, false, true)] {
                assert_eq!(background_drawer_press(playing, focused, owned, press),
                    playing && !focused && !owned && matches!(press, Press::Guide | Press::QuickAccess | Press::ToggleOsk));
            }
        }
    }

    #[test]
    fn launch_failure_consumes_the_whole_pad_batch_without_forwarding_enter() {
        let mut bp = BigPicture::default();
        for (focused, press, expected) in [
            (false, Press::A, false), (true, Press::Guide, false),
            (true, Press::A, false), (true, Press::B, true),
        ] {
            bp.queued.extend([press, Press::Guide]);
            bp.modal_keys.push((egui::Key::Enter, egui::Modifiers::NONE));
            bp.pointer_hint = Some(Press::A);
            assert_eq!(bp.take_launch_failure(focused), expected);
            assert_eq!(bp.take_launch_failure_pad(), (0, focused && press == Press::A, 0));
            assert_eq!(bp.take_launch_failure_pad(), (0, false, 0));
            assert!(bp.modal_keys.is_empty());
            assert!(bp.drain_presses(Vec::new(), 1.0).is_empty());
        }
    }

    #[test]
    fn w51_launch_failure_split_axes_reading_vetoes_accept_without_leaking_root() {
        let mut bp = BigPicture::default();
        for (focused, presses, expected, back) in [
            (true, vec![Press::Move(Dir::Right), Press::A], (1, true, 0), false),
            (true, vec![Press::Move(Dir::Down), Press::Move(Dir::Left), Press::A], (0, false, 1), false),
            (true, vec![Press::Move(Dir::Up)], (0, false, -1), false),
            (true, vec![Press::Move(Dir::Down), Press::B, Press::A], (0, false, 0), true),
            (false, vec![Press::Move(Dir::Down), Press::A, Press::B], (0, false, 0), false),
        ] {
            bp.queued.extend(presses);
            bp.modal_keys.push((egui::Key::Enter, egui::Modifiers::NONE));
            bp.pointer_hint = Some(Press::A);
            assert_eq!(bp.take_launch_failure_batch(focused, true), back);
            assert_eq!(bp.take_launch_failure_pad(), expected);
            assert_eq!(bp.take_launch_failure_pad(), (0, false, 0));
            assert!(bp.modal_keys.is_empty() && bp.pointer_hint.is_none());
            assert!(bp.drain_presses(Vec::new(), 1.0).is_empty());
        }
        bp.queued.extend([Press::Move(Dir::Down), Press::A]);
        assert_eq!(bp.take_launch_progress_pad(), (1, true, false));
    }

    #[test]
    fn launched_shortcuts_keep_their_own_profiles_and_never_resolve_an_ambiguous_target() {
        use crate::builtin::library::RunningShortcut;
        let one = RunningShortcut { launch_id: 7, pid: 1234, app_id: Some(3_000_000_123) };
        let two = RunningShortcut { launch_id: 8, ..one };
        assert_eq!(Playback::resolve(None, &[]), Playback::Idle);
        assert_eq!(Playback::resolve(Some(70300), &[]).profile(), Some(70300));
        assert_ne!(Playback::resolve(None, &[one]), Playback::resolve(None, &[two]));
        assert_eq!(Playback::resolve(None, &[one]).profile(), one.app_id);
        for selection in [Playback::resolve(None, &[one, two]), Playback::resolve(Some(70300), &[one])] {
            assert_eq!(selection, Playback::Multiple);
            assert!(selection.profile().is_none());
        }
        let unknown = Playback::resolve(None, &[RunningShortcut { app_id: Some(0), ..one }]);
        assert!(unknown.profile().is_none());
        assert_ne!(unknown, Playback::Idle);
    }

    #[test]
    fn w127_shortcut_home_return_requires_real_matching_exit_and_live_owner() {
        let old = Playback::Shortcut { serial: 7, profile: None };
        assert_eq!(unresolved_shortcut_playback(old, None, Playback::Idle), old);
        assert_eq!(unresolved_shortcut_playback(old, Some(123), Playback::Steam(123)), Playback::Multiple);
        assert_eq!(unresolved_shortcut_playback(Playback::Idle, None, Playback::Idle), Playback::Idle);
        assert!(shortcut_home_return(old, Playback::Idle, Some(42), Some(42), Some(7), true));
        assert!(shortcut_home_return(Playback::Shortcut { serial: 7, profile: Some(123) },
            Playback::Idle, Some(42), Some(42), Some(7), true));
        for (before, after, previous, owner, receipt, idle) in [
            (old, Playback::Idle, Some(42), Some(42), None, true),
            (old, Playback::Idle, Some(42), Some(42), Some(8), true),
            (old, Playback::Idle, Some(42), None, Some(7), true),
            (old, Playback::Idle, Some(42), Some(43), Some(7), true),
            (old, Playback::Idle, None, None, Some(7), true),
            (old, Playback::Idle, Some(42), Some(42), Some(7), false),
            (Playback::Multiple, Playback::Idle, Some(42), Some(42), Some(7), true),
            (Playback::Steam(42), Playback::Idle, Some(42), Some(42), Some(7), true),
            (old, Playback::Multiple, Some(42), Some(42), Some(7), true),
            (old, Playback::Shortcut { serial: 8, profile: None }, Some(42), Some(42), Some(7), true),
            (old, Playback::Steam(123), Some(42), Some(42), Some(7), true),
        ] {
            assert!(!shortcut_home_return(before, after, previous, owner, receipt, idle));
        }
    }

    #[test]
    fn qam_reorder_returns_only_after_the_last_settings_layer() {
        use quick_access::Section;
        use focus_arbitrator::{FocusEvent, ForegroundLayer};
        for skin in [steam_skin_switch::ActiveSkin::AuroraDefault, steam_skin_switch::ActiveSkin::SteamGameMode] {
            let mut bp = BigPicture { active: true, ..Default::default() };
            bp.skin.set_skin(skin);
            bp.open(Page::Game(570), 0.0);
            bp.quick_access = Some(quick_access::QuickAccess::new(1.0, Section::System));
            bp.apply_focus_event(FocusEvent::OpenRightQam);
            bp.open_settings_from_qam(settings::CONTROLLER, Section::System, 2.0);
            assert_eq!(bp.page(), Page::Settings);
            assert!(bp.quick_access.is_none());
            bp.open(Page::Settings, 3.0);
            bp.back(4.0);
            assert_eq!(bp.page(), Page::Settings);
            assert_eq!(bp.qam_return_section, Some(Section::System));
            assert!(bp.quick_access.is_none());
            bp.back(5.0);
            assert_eq!(bp.page(), Page::Game(570));
            assert_eq!(bp.quick_access.as_ref().map(|qa| qa.section), Some(Section::System));
            assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::RightQam);
            assert_eq!(bp.qam_return_section, None);
            bp.quick_access = None;
            bp.apply_focus_event(FocusEvent::CloseTopOverlay);
            bp.open_settings_at(settings::CONTROLLER, 6.0);
            bp.back(7.0);
            assert!(bp.quick_access.is_none());
        }
    }

    #[test]
    fn w52_bluetooth_settings_back_recalls_only_exact_original_child_and_row() {
        use quick_access::{BluetoothQamRecall, Section};
        use steam_ui::qam::quick_settings::{BluetoothSettingsEntry, QuickSettingsDragScope};
        use focus_arbitrator::{FocusEvent, ForegroundLayer};
        for entry in [BluetoothSettingsEntry::AddDevice, BluetoothSettingsEntry::Options] {
            for boundary in 0..3 {
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.bind_chat_account(1);
                bp.open(Page::Game(570), 0.0);
                bp.quick_access = Some(quick_access::QuickAccess::new(1.0, Section::System));
                bp.apply_focus_event(FocusEvent::OpenRightQam);
                let recall = BluetoothQamRecall { entry, scroll: 72.0, scope: QuickSettingsDragScope {
                    account: 1, login: 2, launch_epoch: 3, game: None, launch_revision: 0,
                    drawer: 4, visit: 5, page_visit: bp.page_focus_epoch, configure: None,
                    viewport: egui::ViewportId::ROOT, pixels_per_point: 1.0f32.to_bits(),
                    bounds: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440.0, 800.0)),
                } };
                let stale = BluetoothQamRecall { scope: QuickSettingsDragScope {
                    page_visit: recall.scope.page_visit.wrapping_add(1), ..recall.scope
                }, ..recall };
                assert!(!bp.open_bluetooth_settings_from_qam(stale, 1.5));
                assert_eq!(bp.page(), Page::Game(570));
                assert!(bp.open_bluetooth_settings_from_qam(recall, 2.0));
                assert_eq!(bp.page(), Page::Settings);
                assert!(bp.settings.is_section(settings::BLUETOOTH));
                assert!(bp.quick_access.is_none());
                if boundary == 1 {
                    bp.open(Page::Settings, 2.5);
                    bp.back(2.6);
                    assert_eq!(bp.page(), Page::Settings);
                } else if boundary == 2 {
                    bp.bind_chat_account(2);
                    assert!(bp.qam_bluetooth_return.is_none() && bp.qam_return_section.is_none());
                    continue;
                }
                bp.back(3.0);
                assert_eq!(bp.page(), Page::Game(570));
                assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::RightQam);
                let drawer = bp.quick_access.as_ref().unwrap();
                assert_eq!(drawer.section, Section::System);
                assert_eq!(drawer.pending_bluetooth_recall(), (boundary == 0).then_some(recall));
                assert!(bp.qam_bluetooth_return.is_none() && bp.qam_return_section.is_none());
            }
        }
    }

    #[test]
    fn qam_reorder_return_is_discarded_at_lifecycle_boundaries() {
        use quick_access::Section;
        let mut bp = BigPicture { active: true, ..Default::default() };
        let arm = |bp: &mut BigPicture| {
            bp.open_settings_from_qam(settings::CONTROLLER, Section::System, 1.0);
            assert_eq!(bp.qam_return_section, Some(Section::System));
        };
        bp.bind_chat_account(1);
        arm(&mut bp);
        bp.bind_chat_account(2);
        assert!(bp.qam_return_section.is_none());
        arm(&mut bp);
        bp.switch_tab(Tab::Library, 2.0, true);
        assert!(bp.stack.is_empty() && bp.qam_return_section.is_none());
        arm(&mut bp);
        assert!(bp.update_playback(Playback::Steam(570)));
        assert!(bp.qam_return_section.is_none());
        assert!(!bp.update_playback(Playback::Idle));
        bp.back(3.0);
        assert!(bp.quick_access.is_none());
        arm(&mut bp);
        bp.open_menu(4.0);
        assert!(bp.qam_return_section.is_none());
        bp.menu = None;
        bp.apply_focus_event(focus_arbitrator::FocusEvent::CloseTopOverlay);
        arm(&mut bp);
        bp.leave(&egui::Context::default());
        assert!(bp.qam_return_section.is_none());
    }

    #[test]
    fn qam_reorder_never_reopens_over_modal_or_game_surface() {
        use quick_access::Section;
        for (modal, surface) in [(true, PictureSurface::Launcher), (false, PictureSurface::Pages)] {
            let mut bp = BigPicture { active: true, ..Default::default() };
            bp.open_settings_from_qam(settings::CONTROLLER, Section::System, 1.0);
            bp.launch_dialog = modal;
            bp.surface = surface;
            bp.back(2.0);
            assert!(bp.qam_return_section.is_none() && bp.quick_access.is_none());
        }
    }

    #[test]
    fn game_drawer_navigation_has_an_independent_root_and_back_path() {
        let mut launcher = BigPicture::default();
        launcher.switch_tab(Tab::Library, 0.0, true);
        launcher.open(Page::Game(12), 0.1);
        let mut game = BigPicture::game_drawer();
        assert!(game.pad.is_none() && game.active && game.in_game());
        assert_eq!(game.surface, PictureSurface::Drawer);
        game.switch_tab(Tab::Home, 0.3, true);
        assert_eq!(game.surface, PictureSurface::Pages);
        game.switch_tab(Tab::Friends, 0.4, true);
        game.open(Page::Settings, 0.5);
        game.back(0.6);
        assert!(game.active && game.page() == Page::Tab(Tab::Friends));
        game.back(0.7);
        assert!(!game.active);
        assert!(launcher.page() == Page::Game(12));
        assert!(!launcher.in_game());
    }

    #[test]
    fn w112_retired_friend_list_frame_cannot_focus_invite_or_replay_confirm() {
        let ctx = egui::Context::default();
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let old = Id::unique("w112-wide-friend-row");
        let old_rect = Rect::from_min_size(pos2(80.0, 250.0), vec2(1760.0, 70.0));
        let chat = screens::friend_chat_id();
        let invite = Id::unique(("bp-friend-act", "invite0"));
        let join = Id::unique(("bp-friend-act", "join"));
        let chat_rect = Rect::from_min_size(pos2(80.0, 250.0), vec2(300.0, 70.0));
        let invite_rect = Rect::from_min_size(pos2(780.0, 250.0), vec2(350.0, 70.0));
        let join_rect = Rect::from_min_size(pos2(1250.0, 250.0), vec2(260.0, 70.0));
        let frame = || egui::RawInput { screen_rect: Some(canvas), ..Default::default() };
        let mut bp = BigPicture::game_drawer();
        bp.switch_tab(Tab::Friends, 0.1, true);

        let mut out = ctx.run_ui(frame(), |ui| {
            bp.focus.begin(ui, None, false);
            bp.focus.item(ui, old, old_rect, canvas, Place::Page);
            bp.focus.end(&[old], tab_id(Tab::Friends));
            assert_eq!(bp.focus.current, Some(old));
        });
        out.textures_delta.clear();
        // Arrival retired the previous page. The fallback was chosen by end(),
        // after its item was painted; it has not been shown as focused yet.
        let mut out = ctx.run_ui(frame(), |ui| {
            bp.focus.begin(ui, None, true);
            let reveal = bp.focus.item(ui, old, old_rect, canvas, Place::Page);
            assert!(reveal.focused && !reveal.activated);
            assert!(!bp.focus.end(&[old], tab_id(Tab::Friends)));
            assert_eq!(bp.page(), Page::Tab(Tab::Friends));
        });
        out.textures_delta.clear();

        // A fresh edge after that visible focused frame can open this row once.
        let mut out = ctx.run_ui(frame(), |ui| {
            let painted_page = bp.page();
            let epoch = bp.page_focus_epoch;
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.item(ui, old, old_rect, canvas, Place::Page).activated);
            assert!(!bp.focus.take_press());
            bp.open(Page::Friend(41), 1.0);
            // The retired list continues painting after opening Friend.
            bp.preferred = Some(old);
            let late_row = Id::unique("w112-retired-list-row");
            assert!(!bp.focus.item(ui, late_row, old_rect, canvas, Place::Page).activated);
            assert!(bp.retire_stale_page_focus_frame(&painted_page, epoch));
            assert!(bp.focus.current.is_none() && bp.focus.focused().is_none());
        });
        out.textures_delta.clear();

        let mut out = ctx.run_ui(frame(), |ui| {
            bp.focus.begin(ui, None, false);
            // Join is registered first, invite is nearest the old wide row.
            assert!(!bp.focus.item(ui, join, join_rect, canvas, Place::Page).activated);
            assert!(!bp.focus.item(ui, chat, chat_rect, canvas, Place::Page).activated);
            assert!(!bp.focus.item(ui, invite, invite_rect, canvas, Place::Page).activated);
            assert!(!bp.retire_stale_page_focus_frame(&Page::Friend(41), bp.page_focus_epoch));
            assert!(bp.focus.end(&[chat], tab_id(Tab::Friends)));
            assert_eq!(bp.focus.current, Some(chat));
        });
        out.textures_delta.clear();

        // The fallback was assigned at end(), after Chat's previous item
        // painted. Register the restored opener visibly as focused before a
        // new directional edge can leave it (W47 return contract).
        let mut out = ctx.run_ui(frame(), |ui| {
            bp.focus.begin(ui, None, false);
            assert!(!bp.focus.item(ui, join, join_rect, canvas, Place::Page).activated);
            let reveal = bp.focus.item(ui, chat, chat_rect, canvas, Place::Page);
            assert!(reveal.focused && !reveal.activated);
            assert!(!bp.focus.item(ui, invite, invite_rect, canvas, Place::Page).activated);
            assert!(!bp.focus.end(&[chat], tab_id(Tab::Friends)));
            assert_eq!(bp.focus.current, Some(chat));
        });
        out.textures_delta.clear();

        // Explicit gamepad navigation still reaches the invite; no auto-send
        // or real friend/account is involved in this geometry-only fixture.
        let mut out = ctx.run_ui(frame(), |ui| {
            bp.focus.begin(ui, Some(Dir::Right), false);
            assert_eq!(bp.focus.current, Some(invite));
            assert!(!bp.focus.item(ui, invite, invite_rect, canvas, Place::Page).activated);
            bp.open(Page::Chat(ChatTarget::Friend(41)), 2.0);
            bp.back(3.0);
            assert_eq!(bp.page(), Page::Friend(41));
            assert_eq!(bp.focus.current, Some(invite)); // deliberate Back memory
            bp.focus.begin(ui, Some(Dir::Left), false);
            assert_eq!(bp.focus.current, Some(invite)); // no old rect to step from
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w112_same_route_reopen_retires_frame_epoch() {
        let mut bp = BigPicture::default();
        bp.open(Page::Friend(41), 1.0);
        let page = bp.page();
        let epoch = bp.page_focus_epoch;
        bp.open(page.clone(), 1.0);
        assert_eq!(bp.page(), page);
        assert!(bp.retire_stale_page_focus_frame(&page, epoch));
        assert!(!bp.retire_stale_page_focus_frame(&page, bp.page_focus_epoch));
    }

    #[test]
    fn game_settings_from_quick_access_do_not_change_launcher_fullscreen() {
        let mut game = BigPicture::game_drawer();
        game.open_settings_at(settings::GENERAL, 0.1);
        assert!(game.surface == PictureSurface::Pages && game.page() == Page::Settings);
        let ctx = egui::Context::default();
        game.ensure_fullscreen(&ctx, 0.2);
        assert!(!game.fullscreen_sent);
        game.leave(&ctx);
        assert!(!game.active);
    }

    #[test]
    fn library_notification_returns_to_its_source_without_leaving() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.open(Page::Notifications, 0.0);
        assert!(bp.navigate(&ctx, "library", Some("42")));
        assert_eq!(bp.page(), Page::Game(42));
        bp.back(1.0);
        assert!(bp.active && bp.page() == Page::Notifications);
        assert!(bp.navigate(&ctx, "library", Some("install:42")));
        assert_eq!(bp.page(), Page::Install(42));
    }

    #[test]
    fn w96_steam_open_games_details_navigates_to_game_detail_not_library_tab() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, tab: Tab::Home, ..Default::default() };

        // Steam AppId deep-link: steam://open/games/details/3405340 -> Page::Game(3405340)
        let (page, arg) = crate::links::in_app("steam://open/games/details/3405340")
            .expect("steam://open/games/details/3405340 must route in-app");
        assert!(bp.navigate(&ctx, &page, arg.as_deref()));
        assert_eq!(bp.page(), Page::Game(3405340));

        // Non-Steam shortcut AppId (>= 0x8000_0000) deep-link -> Page::Game(shortcut_id)
        let shortcut_id: AppId = 0x8000_0001;
        let (ns_page, ns_arg) = crate::links::in_app(&format!("steam://open/games/details/{shortcut_id}"))
            .expect("non-steam details deep-link must route in-app");
        assert!(bp.navigate(&ctx, &ns_page, ns_arg.as_deref()));
        assert_eq!(bp.page(), Page::Game(shortcut_id));
    }

    #[test]
    fn w34_notification_settings_native_routes_and_back_keep_exact_source() {
        let ctx = egui::Context::default();
        for (route, section) in [("family",settings::FAMILY_READOUT),("security",settings::SECURITY)] {
            let mut bp = BigPicture { active:true, ..Default::default() };
            bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.open(Page::Notifications,0.0);
            let origin_depth = bp.stack.len();
            assert!(bp.navigate(&ctx,"settings",Some(route)));
            assert!(bp.active && bp.page() == Page::Settings);
            assert_eq!(bp.stack.len(),origin_depth+1);
            assert_eq!(bp.settings.opened_section_for_test(),section);
            bp.back(1.0);
            assert!(bp.active && bp.page() == Page::Notifications);
            assert_eq!(bp.stack.len(),origin_depth);
        }
        let mut inactive = BigPicture::default();
        assert!(!inactive.active);
        assert!(!inactive.navigate(&ctx,"settings",Some("security")));
    }

    #[test]
    fn w34_notification_settings_never_bypasses_family_pin() {
        use system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};
        let ctx=egui::Context::default();
        for route in ["family","security"] {
            let mut bp=BigPicture{active:true,..Default::default()};
            bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.open(Page::Notifications,0.0);
            bp.settings.open_at(settings::GENERAL);
            let original=bp.settings.opened_section_for_test();
            let depth=bp.stack.len();
            let code=PinCode::from_digits("1234").unwrap();
            let record=PinLockRecord::with_salt(&code,"abcdef0123456789",LockScreenPolicy::default());
            bp.pin_controller=Some(PinLockController::from_record(record));
            assert!(bp.navigate(&ctx,"settings",Some(route)));
            assert!(bp.active && bp.pin_modal_open() && bp.page() == Page::Notifications);
            assert_eq!(bp.stack.len(),depth);
            assert_eq!(bp.settings.opened_section_for_test(),original);
        }
    }

    #[test]
    fn desktop_handoff_retires_the_embedded_page_and_pending_scroll() {
        let ctx = egui::Context::default();
        use steam_skin_switch::ActiveSkin;
        for (skin, page, arg) in [(ActiveSkin::AuroraDefault,"settings","security"),
            (ActiveSkin::AuroraDefault,"settings","family"),(ActiveSkin::SteamGameMode,"settings","unrecognized"),
            (ActiveSkin::SteamGameMode,"support","ticket:1"),(ActiveSkin::SteamGameMode,"library","add")] {
            let mut bp = BigPicture { active: true, embedded: Some(("inventory".into(), None)), wheel: 120.0, ..Default::default() };
            bp.skin.set_skin(skin);
            bp.queued.push(Press::A);
            assert!(!bp.navigate(&ctx, page, Some(arg)));
            assert!(!bp.active && bp.queued.is_empty() && bp.embedded.is_none());
            assert_eq!(bp.wheel, 0.0);
        }
    }

    #[test]
    fn guide_opens_fullscreen_big_picture_from_the_desktop() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { windowed: true, ..Default::default() };

        assert!(bp.handle_pad_press(&ctx, Press::Guide, false, false));
        assert!(bp.active);
        assert!(!bp.is_windowed());
        assert_eq!(bp.device, Device::Pad);
        assert!(bp.queued.is_empty());
    }

    #[test]
    fn guide_restores_unfocused_big_picture_without_opening_the_menu() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, tab: Tab::Library, ..Default::default() };

        assert!(!bp.handle_pad_press(&ctx, Press::A, false, false));
        assert!(!bp.handle_pad_press(&ctx, Press::Guide, false, true));
        assert!(bp.handle_pad_press(&ctx, Press::Guide, false, false));
        assert_eq!(bp.tab.index(), Tab::Library.index());
        assert!(bp.queued.is_empty());

        assert!(!bp.handle_pad_press(&ctx, Press::Guide, true, true));
        assert_eq!(bp.queued, [Press::Guide]);
    }
}

#[cfg(test)]
mod w25_editor_footer_tests {
    use super::*;
    use egui::{Event, ImeEvent, Key, Modifiers};

    fn key(key: Key, pressed: bool, repeat: bool, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: Some(key), pressed, repeat, modifiers }
    }

    fn launcher() -> BigPicture {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        bp
    }

    #[test]
    fn w52_english_launcher_pinyin_is_scoped_to_the_visible_ordinary_chat_composer() {
        use osk_prefs::{OskInputLanguage, OskPreferences};
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};

        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 1;
        state.launch_epoch = 5;
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![
                model::ChatRoomChannel { id: 4, ..Default::default() },
                model::ChatRoomChannel { id: 7, voice_allowed: true, ..Default::default() },
            ],
            ..Default::default()
        });
        let mut bp = launcher();
        bp.drafts.bind(1);
        let ctx = egui::Context::default();
        let mut once = true;
        ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            if !std::mem::take(&mut once) { return; }
            let ctx = ui.ctx();
            for target in [ChatTarget::Friend(2), ChatTarget::Group(3, 4)] {
                let page = Page::Chat(target);
                bp.stack = vec![page.clone()];
                bp.chat_for = Some(target);
                bp.drafts.select(Some(target));
                bp.chat_keys = true;
                assert!(bp.launcher_chat_pinyin(&state, ctx, &page));
                assert!(!bp.launcher_chat_pinyin(&state, ctx, &Page::Search));
                assert!(!bp.launcher_chat_pinyin(&state, ctx, &Page::Chat(ChatTarget::Friend(8))));

                let mut keyboard = osk::OskState::default();
                let policy = bp.launcher_chat_pinyin(&state, ctx, &page);
                keyboard.apply_preferences(OskPreferences { enabled_languages: vec![En, Zh], ..Default::default() });
                keyboard.configure_launcher_pinyin(policy, false, false);
                assert_eq!(keyboard.qa_language(), "EnUsQwerty"); // English still starts English.
                keyboard.apply_preferences(OskPreferences { enabled_languages: vec![Zh], ..Default::default() });
                assert_eq!(keyboard.qa_language(), "ZhCnPinyin");
                keyboard.apply_preferences(OskPreferences { enabled_languages: vec![En], ..Default::default() });
                assert_eq!(keyboard.qa_language(), "EnUsQwerty");
                keyboard.apply_preferences(OskPreferences { enabled_languages: vec![Zh], ..Default::default() });
                keyboard.configure_launcher_pinyin(policy, true, false);
                assert_eq!(keyboard.qa_language(), "EnUsQwerty"); // protected path has priority

                state.steam_id = 9;
                assert!(!bp.launcher_chat_pinyin(&state, ctx, &page));
                state.steam_id = 1;
                bp.chat_emoticon_picker = true;
                assert!(!bp.launcher_chat_pinyin(&state, ctx, &page));
                bp.chat_emoticon_picker = false;
                bp.chat_keys = false;
                assert!(!bp.launcher_chat_pinyin(&state, ctx, &page));
                bp.chat_keys = true;
                ctx.input_mut(|i| i.events.push(Event::WindowFocused(false)));
                assert!(!bp.launcher_chat_pinyin(&state, ctx, &page));
                ctx.input_mut(|i| { i.events.pop(); });
            }
            let voice = ChatTarget::Group(3, 7);
            let page = Page::Chat(voice);
            bp.stack = vec![page.clone()];
            bp.chat_for = Some(voice);
            bp.drafts.select(Some(voice));
            assert!(!bp.launcher_chat_pinyin(&state, ctx, &page));
        }).textures_delta.clear();
    }

    #[test]
    fn w25_search_chat_function_edges_project_once_without_rebinding_library() {
        let mut bp = launcher();
        let ctx = egui::Context::default();
        for (i, (page, expected)) in [
            (Page::Search, (true, false)),
            (Page::Chat(ChatTarget::Friend(42)), (true, true)),
        ].into_iter().enumerate() {
            bp.open(page.clone(), 1.0 + i as f64);
            bp.close_osk();
            bp.sync_modal_focus_arbitration();
            let visit = bp.page_focus_epoch;
            let mut first_pass = true;
            ctx.run_ui(Default::default(), |ui| {
                if !std::mem::take(&mut first_pass) { return; }
                let ctx = ui.ctx();
                ctx.input_mut(|input| input.events.extend([
                    key(Key::F3, true, false, Modifiers::NONE),
                    key(Key::F4, true, false, Modifiers::NONE),
                ]));
                assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit, false), expected);
                assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit, false), (false, false));

                ctx.input_mut(|input| input.events.extend([
                    key(Key::F3, true, true, Modifiers::NONE),
                    key(Key::F4, true, true, Modifiers::NONE),
                    key(Key::F4, false, false, Modifiers::NONE),
                    key(Key::F3, true, false, Modifiers::CTRL),
                ]));
                assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit, false), (false, false));
            }).textures_delta.clear();
        }
        let library = Page::Tab(Tab::Library);
        assert!(BigPicture::editor_footer_bindings(&library).is_empty());
        assert_eq!(BigPicture::footer_bindings(&library), &[(Key::F3, Press::X), (Key::F4, Press::Start)]);
        let typing = input::key_map(true);
        assert!(!typing.iter().any(|&(k, _)| matches!(k, Key::X | Key::Y | Key::Backspace)));
    }

    #[test]
    fn w25_editor_footer_preserves_backspace_letters_and_composition() {
        let mut bp = launcher();
        bp.open(Page::Search, 1.0);
        bp.close_osk();
        let ctx = egui::Context::default();
        ctx.input_mut(|input| input.events.extend([
            key(Key::X, true, false, Modifiers::NONE), Event::Text("x".into()),
            key(Key::Y, true, false, Modifiers::NONE), Event::Text("y".into()),
            key(Key::Backspace, true, false, Modifiers::NONE),
        ]));
        let mut text = String::from("原");
        bp.osk.sync_target(screens::search_input_id(), &text);
        assert!(osk::edit_physical_segment(&mut bp.osk, &mut text, &ctx, false, false, true, false).0);
        assert_eq!(text, "原x"); // Backspace deletes one character, not the query.

        let page = Page::Search;
        let visit = bp.page_focus_epoch;
        for (ime, fenced) in [
            (Some(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None }), true),
            (None, true), // The compositor need not resend live preedit.
            (Some(ImeEvent::Commit("你".into())), true),
            (None, false),
        ] {
            let mut events: Vec<_> = ime.into_iter().map(Event::Ime).collect();
            events.push(key(Key::F3, true, false, Modifiers::NONE));
            let mut first_pass = true;
            ctx.run_ui(Default::default(), |ui| {
                if !std::mem::take(&mut first_pass) { return; }
                let ctx = ui.ctx();
                ctx.input_mut(|input| input.events.append(&mut events));
                let actual_fence = bp.observe_editor_footer_ime(ctx);
                assert_eq!(actual_fence, fenced);
                assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit, actual_fence), (!fenced, false));
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w52_search_ime_host_routes_literal_paste_once_before_entry() {
        use egui::{Event, ImeEvent, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut bp = launcher();
        bp.open(Page::Search, 1.0);
        bp.close_osk();
        let visit = bp.page_focus_epoch;
        let mut draft = String::new();
        bp.osk.sync_target(screens::search_input_id(), &draft);
        let paste = "  newest \u{661f}\u{6cb3}  ";
        let mut first = true;
        ctx.run_ui(Default::default(), |ui| {
            if !std::mem::take(&mut first) { return; }
            let ctx = ui.ctx();
            ctx.input_mut(|i| i.events.extend([
                Event::Ime(ImeEvent::Commit("\u{65e7}".into())),
                Event::Text("\u{65e7}".into()),
                key(Key::Enter, true, false, Modifiers::NONE),
                Event::Paste(paste.into()),
            ]));
            BigPicture::reserve_native_search_ime_input(ctx, visit, true);
            assert!(BigPicture::native_search_replacement_frame(ctx, visit));
            assert!(!BigPicture::native_search_replacement_frame(ctx, visit + 1));
            assert!(ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Ime(ImeEvent::Commit(_))))));
            assert!(osk::edit_physical_segment(&mut bp.osk, &mut draft, ctx, false, false, true, false).0);
            assert_eq!(draft, paste);
            assert!(!input::keyboard_root(ctx, true, false).contains(&Press::A));
            ctx.input_mut(|i| i.events.extend([Event::Text("echo".into()), Event::Paste(paste.into())]));
            BigPicture::reserve_native_search_ime_input(ctx, visit, false);
            assert!(!osk::edit_physical_segment(&mut bp.osk, &mut draft, ctx, false, false, true, false).0);
            assert_eq!(draft, paste);
        }).textures_delta.clear();
        let mut first = true;
        ctx.run_ui(Default::default(), |ui| {
            if !std::mem::take(&mut first) { return; }
            let ctx = ui.ctx();
            ctx.input_mut(|i| i.events.push(Event::Text("z".into())));
            BigPicture::reserve_native_search_ime_input(ctx, visit, false);
            assert!(!BigPicture::native_search_replacement_frame(ctx, visit));
            assert!(osk::edit_physical_segment(&mut bp.osk, &mut draft, ctx, false, false, true, false).0);
            assert_eq!(draft, format!("{paste}z"));
        }).textures_delta.clear();
    }

    #[test]
    fn w25_editor_footer_rejects_osk_stale_visit_inactive_window_and_modal() {
        let mut bp = launcher();
        let target = ChatTarget::Friend(42);
        let page = Page::Chat(target);
        bp.open(page.clone(), 1.0);
        let visit = bp.page_focus_epoch;
        let ctx = egui::Context::default();
        let mut first_pass = true;
        ctx.run_ui(Default::default(), |ui| {
            if !std::mem::take(&mut first_pass) { return; }
            let ctx = ui.ctx();
            ctx.input_mut(|i| i.events.push(key(Key::F4, true, false, Modifiers::NONE)));
            bp.toggle_osk();
            assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit, false), (false, false));
            bp.close_osk();
            bp.sync_modal_focus_arbitration();
            assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit.wrapping_add(1), false), (false, false));

            ctx.input_mut(|i| i.events.push(Event::WindowFocused(false)));
            assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit, false), (false, false));
            ctx.input_mut(|i| i.events.retain(|e| !matches!(e, Event::WindowFocused(false))));

            let pending = Id::unique(("bp-chat-pending-url", target));
            ctx.data_mut(|d| d.insert_temp(pending, Some(String::new())));
            assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit, false), (false, false));
            ctx.data_mut(|d| d.insert_temp(pending, None::<String>));
            bp.open_activate_product(88, ctx.cumulative_frame_nr());
            assert_eq!(bp.take_editor_footer_presses(ctx, &page, visit, false), (false, false));
            // The rejected presses have not been consumed from the actual owners.
            assert!(ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Key { key: Key::F4, .. }))));
        }).textures_delta.clear();
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn w19_reader_opening_retires_both_press_orders_and_preserves_global_capture() {
        for page in [
            Page::Review(7, String::new()), Page::News(7, 1),
            Page::Video(7, 1), Page::Chat(ChatTarget::Friend(3)),
        ] {
            assert!(direct_reader_page(&page));
            for opener in [Press::Guide, Press::QuickAccess] {
                for (edge, from_keys) in [
                    (Press::Move(Dir::Up), false), (Press::Move(Dir::Down), true),
                    (Press::Move(Dir::Left), false), (Press::Move(Dir::Right), true), (Press::A, false),
                ] {
                    for opener_first in [true, false] {
                        let mut batch = vec![(edge, from_keys), (opener, false)];
                        if opener_first { batch.reverse(); }
                        batch.extend([(Press::Screenshot, false), (Press::SaveClip, false)]);
                        assert!(reader_drawer_opening_batch(&mut batch, true, false));
                        assert_eq!(batch, [(Press::Screenshot, false), (Press::SaveClip, false), (opener, false)]);
                    }
                }
            }
        }
        let mut reader = vec![(Press::Move(Dir::Down), false), (Press::Start, false)];
        assert!(!reader_drawer_opening_batch(&mut reader, true, false));
        assert_eq!(reader.len(), 2);
    }

    #[test]
    fn w19_reader_edges_and_dismissal_fence_do_not_replay() {
        let ctx = egui::Context::default();
        let mut passes = 0;
        ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            if passes == 0 {
                assert!(take_direct_reader_edges(ctx));
                mark_reader_frame(ctx, "covered");
                ctx.request_discard("synthetic drawer dismissal");
            } else {
                assert!(reader_frame_marked(ctx, "covered"));
                assert!(!take_direct_reader_edges(ctx));
            }
            passes += 1;
        }).textures_delta.clear();
        assert!(passes >= 2);
        ctx.run_ui(Default::default(), |ui| {
            assert!(!reader_frame_marked(ui.ctx(), "covered"));
            assert!(take_direct_reader_edges(ui.ctx()));
            assert!(!take_direct_reader_edges(ui.ctx()));
        }).textures_delta.clear();
    }

    #[test]
    fn w19_launch_physical_text_paste_and_backspace_reserve_save_frame() {
        use egui::{Event, Key, Modifiers};
        let key = |key| Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
        };
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
        for edit in [Event::Text("z".into()), Event::Paste("w".into()), key(Key::Backspace)] {
            let ctx = egui::Context::default();
            let mut osk = osk::OskState::default();
            let mut text = String::from("fixture");
            osk.sync_target(Id::new("w19-launch-draft"), &text);
            let mut writes = 0;
            for (now, events, rt, scope_current, expected_writes) in [
                (1.0, vec![], false, true, 0),
                (1.2, vec![edit], true, true, 0),
                (1.4, vec![], true, false, 0), // old owner/window has no write authority
                (1.6, vec![], true, true, 1), // only a fresh RT after the edit frame
                (1.8, vec![], false, true, 1),
            ] {
                let mut edge = Some(rt);
                ctx.run_ui(egui::RawInput { events, screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let Some(rt) = edge.take() else { return; };
                    let (edited, _) = osk::edit_physical_segment(
                        &mut osk, &mut text, ui.ctx(), true, false, true, false,
                    );
                    if edited { osk.reserve_physical_draft_frame(ui.ctx()); }
                    let input = osk::OskInput { rt, ..Default::default() };
                    for action in osk::draw_overlay(&mut osk, ui, &Theme::default(), 0.72, screen, now, "Save", input) {
                        if launch_draft_overlay_action_allowed(action, scope_current, osk.physical_draft_frame(ui.ctx()))
                            && matches!(action, osk::OverlayAction::Submit)
                        {
                            writes += 1;
                        }
                    }
                }).textures_delta.clear();
                assert_eq!(writes, expected_writes);
            }
        }
    }

    #[test]
    fn scale_preserves_desktop_geometry_and_enlarges_handheld_ui() {
        let rect = |w, h| Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));
        let deck = rect(1280.0, 800.0);
        for (ppi, deck_mode) in [(Some(215.0), true), (None, true), (None, false)] {
            assert!((0.89..=0.94).contains(&scale(deck, 1.0, ppi, 1.0, deck_mode)));
        }
        // Docked Steam Deck or desktop monitor at 1080p/1440p/4K must NOT get the +38% handheld bloat.
        assert_eq!(scale(rect(1920.0, 1080.0), 1.0, Some(96.0), 1.0, true), 1.0);
        assert_eq!(scale(rect(1920.0, 1080.0), 1.0, Some(110.0), 1.0, false), 1.0);
        assert!((scale(rect(2560.0, 1440.0), 1.0, Some(110.0), 1.0, true) - 4.0 / 3.0).abs() < 0.001);
        assert_eq!(scale(rect(3840.0, 2160.0), 1.0, Some(110.0), 1.0, true), 2.0);
        assert_eq!(scale(rect(1920.0, 1080.0), 2.0, Some(220.0), 1.0, false), 1.0);
        assert_eq!(scale(Rect::ZERO, 0.0, Some(f32::NAN), f32::NAN, false), 0.55);
    }

    #[test]
    fn desktop_zoom_does_not_reclassify_big_picture() {
        for (width, height, native, ppi, deck) in [
            (1920.0, 1080.0, 1.0, Some(96.0), false),
            (1366.0, 860.0, 1.0, None, false),
            (1280.0, 800.0, 1.0, None, true),
            (1920.0, 1080.0, 2.0, Some(300.0), false),
            (960.0, 540.0, 1.0, None, false),
        ] {
            let screen = |zoom: f32| Rect::from_min_size(egui::Pos2::ZERO, vec2(width / zoom, height / zoom));
            for user in [0.85, 1.0, 1.15, 1.3, 1.5] {
                let original = scale(screen(1.0), native, ppi, user, deck);
                let pad = side_pad(screen(1.0), original, deck, 1.0);
                for zoom in [0.8, 1.0, 1.15, 1.4, 1.45, 1.6] {
                    let s = picture_scale(screen(zoom), native * zoom, zoom, ppi, user, deck);
                    assert!((s * zoom - original).abs() < 0.001);
                    assert!((side_pad(screen(zoom), s, deck, zoom) * zoom - pad).abs() < 0.001);
                }
            }
        }
    }

    #[test]
    fn localized_tabs_fit_between_both_clusters_at_135_percent() {
        // Offline and charging indicators, a running-game pill, and the full
        // set of interactive icons leave a narrow, off-center tab strip.
        let free = egui::Rangef::new(260.0, 790.0);
        let (start, fit, gap, widths) = fit_tabs(free, 640.0, 0.92 * 1.35, [105.0, 150.0, 118.0, 170.0, 96.0]);
        let end = start + widths.iter().sum::<f32>() + gap * 4.0;
        assert!(start >= free.min && end <= free.max + 0.01);
        assert!((0.6..1.0).contains(&fit));
        assert!(widths.into_iter().all(|width| width > 0.0));
    }

    #[test]
    fn pad_connection_and_presses_update_the_last_input_device() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.controllers_connected(1);
        assert_eq!(bp.device, Device::Pad);
        bp.drain_presses(vec![Press::B], 0.0);
        assert_eq!(bp.device, Device::Keyboard);
        bp.pointer_hint = Some(Press::A);
        assert_eq!(bp.drain_presses(Vec::new(), 0.5), [(Press::A, false)]);
        assert_eq!(bp.device, Device::Keyboard);
        bp.handle_pad_press(&ctx, Press::A, true, false);
        assert_eq!(bp.drain_presses(Vec::new(), 1.0), [(Press::A, false)]);
        assert_eq!(bp.device, Device::Pad);
    }

    #[test]
    fn only_explicit_exit_shortcuts_leave_big_picture() {
        use egui::{Key, Modifiers};

        for (key, modifiers, repeat, expected) in [
            (Key::Escape, Modifiers::SHIFT, false, true),
            (Key::B, Modifiers::CTRL | Modifiers::SHIFT, false, true),
            (Key::Escape, Modifiers::NONE, false, false),
            (Key::B, Modifiers::CTRL, false, false),
            (Key::Escape, Modifiers::SHIFT, true, false),
        ] {
            let ctx = egui::Context::default();
            // Egui computes repeat from held keys when parsing RawInput.
            // Exercise the shortcut against the already-normalized event.
            ctx.input_mut(|i| {
                i.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat, modifiers });
            });
            assert_eq!(exit_shortcut(&ctx), expected);
        }
    }

    #[test]
    fn deck_preview_keeps_auto_controller_hints_after_keyboard_navigation() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { deck_preview: true, device: Device::Pad, ..Default::default() };
        let mut output = ctx.run_ui(egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        }, |_| {
            assert_eq!(bp.drain_pad_and_keys(&ctx, false), [(Press::Move(Dir::Down), true)]);
            assert_eq!(bp.device, Device::Keyboard);
            assert!(bp.effective_pad_mode(ButtonHintMode::Auto));
            assert!(!bp.effective_pad_mode(ButtonHintMode::Keyboard));
            assert!(bp.effective_pad_mode(ButtonHintMode::Controller));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn w11_initial_root_view_read_applies_persisted_v_once_without_changing_t() {
        use system::display_ergonomics::ViewScalePreference as V;
        let mut bp = BigPicture::default();
        let mut prefs = crate::app::Prefs::default();
        prefs.bigpicture_scale = 0.85;
        let cfg = system::accessibility::AccessibilityConfig {
            ui_view_scale: Some(V::Auto { restore: 1.25 }), ui_text_scale_pct: 150, ..Default::default()
        };
        bp.settings.set_accessibility_for_test(cfg.clone());
        assert!(bp.apply_initial_root_view_scale(&mut prefs, |legacy| {
            assert_eq!(legacy, 0.85);
            Ok(V::Auto { restore: 1.25 })
        }));
        assert_eq!(prefs.bigpicture_scale, 1.0);
        assert_eq!(bp.settings.ensure_accessibility_loaded().ui_text_scale_pct, 150);
        assert_eq!(bp.settings.cached_view_scale_preference(prefs.bigpicture_scale), Some(V::Auto { restore: 1.25 }));
        prefs.bigpicture_scale = 1.15; // a later user choice must not be overwritten
        assert!(!bp.apply_initial_root_view_scale(&mut prefs, |_| panic!("must not reread after initialization")));
        assert_eq!(prefs.bigpicture_scale, 1.15);

        let mut bad = BigPicture::default();
        assert!(!bad.apply_initial_root_view_scale(&mut prefs, |_| Err(std::io::ErrorKind::InvalidData.into())));
        assert_eq!(prefs.bigpicture_scale, 1.15);
        let mut saved = BigPicture::default();
        assert!(saved.apply_initial_root_view_scale(&mut prefs, |_| Ok(V::Manual(1.5))));
        assert_eq!(prefs.bigpicture_scale, 1.5);
    }

    #[test]
    fn w11_host_draft_navigation_refusal_preserves_visible_page_focus_and_owner() {
        // DraftDisk::for_owner is disabled in cfg(test): no user files are read.
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(7);
        for i in 0..17_u64 {
            let target = ChatTarget::Friend(100 + i);
            bp.open(Page::Chat(target), i as f64);
            bp.drafts.text = format!("synthetic-{i}");
        }
        let current = ChatTarget::Friend(116);
        let focus = egui::Id::unique("w11-draft-focus-fixture");
        bp.focus.current = Some(focus);
        let page = Page::Chat(current);
        let depth = bp.stack.len();
        bp.open(Page::Chat(ChatTarget::Friend(999)), 20.0);
        assert_eq!(bp.stack.len(), depth);
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(focus));
        bp.replace_top(Page::Settings, 21.0);
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(focus));
        bp.switch_tab(Tab::Home, 22.0, true);
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(focus));

        // Test an actual pop whose destination is not a parked chat.
        bp.stack = vec![page.clone()];
        bp.back(23.0);
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(focus));
        bp.leave(&egui::Context::default());
        assert!(bp.active);
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(focus));
        assert_eq!(bp.drafts.text, "synthetic-16");
        assert!(bp.chat_exit_blocked());
        assert!(bp.chat_navigation_notice.is_some());

        // A parked room may be swapped in without evicting any draft.
        bp.open(Page::Chat(ChatTarget::Friend(100)), 24.0);
        assert_eq!(bp.drafts.text, "synthetic-0");
        assert!(bp.drafts.has(current));
        // Account revocation is stronger than the draft gate.
        bp.bind_chat_account(8);
        assert!(bp.stack.is_empty() && bp.drafts.text.is_empty());
        assert!(!bp.drafts.has(current));
        assert!(!bp.chat_exit_blocked());
        assert!(bp.chat_navigation_notice.is_none());
    }

    #[test]
    fn w33_qam_unknown_keeps_only_exact_root_tickets_and_negative_actions() {
        use crate::app::client_lifecycle::{RecordingUiLifecycle, RecentRecordingState};
        let mut ui = RecordingUiLifecycle::default();
        let now = Instant::now();
        let launch = Some((17, 42, 5));
        let scope = RecordingScope { account: 17, app_id: 42, session: 5, output: "synthetic".into() };
        ui.bind_session(Some(17), 11, launch);
        ui.observe(&scope);
        let unknown = qam_recording_unknown_from_ui(&ui, launch, now);
        assert!(unknown.state.is_none() && !unknown.can_review && !unknown.can_save);
        assert!(unknown.can_revoke); // negative, ROOT revalidates; not an active receipt
        assert!(unknown.manual_ticket.is_none());

        ui.remember_manual_seal(scope.clone(), 9, now);
        let sealed = qam_recording_unknown_from_ui(&ui, launch, now);
        assert_eq!(sealed.manual_ticket, Some(9));
        assert!(sealed.state.is_none() && !sealed.can_revoke && !sealed.can_review);
        ui.record_recent_admission(scope.clone(), 13, true);
        let saving = qam_recording_unknown_from_ui(&ui, launch, now);
        assert_eq!(saving.recent, Some(RecentRecordingState::Saving));
        assert!(saving.manual_ticket.is_none() && saving.state.is_none() && !saving.can_review);

        let stale = qam_recording_unknown_from_ui(&ui, Some((17, 42, 6)), now);
        assert!(stale.manual_ticket.is_none() && stale.recent.is_none() && !stale.can_revoke);
        assert!(stale.state.is_none() && !stale.can_review && !stale.can_save);
    }

    #[test]
    fn w33_launcher_caret_root_only_admits_open_ordinary_search_fields() {
        use osk::LauncherCaretField::*;
        assert_eq!(ordinary_launcher_caret_field(&Page::Search, true, false), Some(Search));
        assert_eq!(ordinary_launcher_caret_field(&Page::Search, false, true), None);
        assert_eq!(ordinary_launcher_caret_field(&Page::Tab(Tab::Library), false, true), Some(Library));
        assert_eq!(ordinary_launcher_caret_field(&Page::Tab(Tab::Library), true, false), None);
        for page in [Page::GameManage(1), Page::Chat(ChatTarget::Friend(2)), Page::Settings,
            Page::Game(1), Page::Tab(Tab::Home)] {
            assert_eq!(ordinary_launcher_caret_field(&page, true, true), None);
        }
    }

    #[test]
    fn w33_browse_soundtracks_requires_draft_admission_before_mutating_library() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(7);
        for i in 0..17_u64 {
            bp.open(Page::Chat(ChatTarget::Friend(100 + i)), i as f64);
            bp.drafts.text = format!("synthetic-{i}");
        }
        let page = bp.page();
        let focus = Id::unique("w33-soundtrack-refusal");
        bp.focus.current = Some(focus);
        let tab = bp.steam_library_tab;
        bp.library_search_open = true;
        bp.library_query = "synthetic filter".into();
        let scroll = bp.scroller("page");
        scroll.pos = 11.0;
        scroll.target = 22.0;
        assert!(!bp.browse_soundtracks_from_qam(40.0));
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(focus));
        assert_eq!(bp.steam_library_tab, tab);
        assert!(bp.library_search_open);
        assert_eq!(bp.library_query, "synthetic filter");
        let scroll = bp.scroller("page");
        assert_eq!((scroll.pos, scroll.target), (11.0, 22.0));
        assert_eq!(bp.drafts.text, "synthetic-16");
        assert!(bp.chat_navigation_notice.is_some());

        bp.drafts.text.clear();
        assert!(bp.browse_soundtracks_from_qam(41.0));
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert_eq!(bp.steam_library_tab, steam_ui::library::LibraryTab::Soundtracks);
        assert!(!bp.library_search_open);
        assert!(bp.library_query.is_empty());
        let scroll = bp.scroller("page");
        assert_eq!((scroll.pos, scroll.target), (0.0, 0.0));
        assert_eq!(bp.focus.current, Some(bp.steam_library_tab.id()));
    }

    #[test]
    fn w24_direct_chat_open_reports_only_active_exact_uncovered_native_page() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(1);
        assert!(!bp.direct_chat_open(2));
        bp.open(Page::Chat(ChatTarget::Friend(2)), 1.0);
        assert!(bp.direct_chat_open(2));
        assert!(!bp.direct_chat_open(3));
        bp.launch_dialog = true;
        assert!(!bp.direct_chat_open(2));
        bp.launch_dialog = false;
        bp.open(Page::Chat(ChatTarget::Group(2, 4)), 2.0);
        assert!(!bp.direct_chat_open(2));
        bp.back(3.0);
        assert!(bp.direct_chat_open(2));
        bp.active = false;
        assert!(!bp.direct_chat_open(2));
        bp.active = true;
        bp.bind_chat_account(0);
        assert!(!bp.direct_chat_open(2));
    }

    #[test]
    fn nested_chats_restore_only_the_current_draft_and_revoke_on_logout() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        let a = ChatTarget::Friend(2);
        let b = ChatTarget::Group(3, 4);
        bp.bind_chat_account(1);
        bp.open(Page::Chat(a), 1.0);
        bp.drafts.text = "甲".into();
        bp.open(Page::Chat(b), 2.0);
        assert!(bp.drafts.text.is_empty());
        bp.drafts.text = "乙".into();
        bp.drafts.request(b);
        bp.back(3.0);
        bp.drafts.rendered(a);
        assert!(bp.drafts.take_send(1, a, true, false).is_none());
        assert_eq!(bp.drafts.text, "甲");
        assert!(bp.drafts.has(b));
        bp.bind_chat_account(0);
        assert!(bp.stack.is_empty() && !bp.chat_keys && bp.chat_layout_cache.is_none());
        bp.bind_chat_account(5);
        bp.open(Page::Chat(b), 4.0);
        assert!(bp.drafts.text.is_empty() && !bp.drafts.has(a));
    }

    #[test]
    fn profile_draft_survives_reconnect_but_not_logout_or_replacement() {
        for next in [0, 2] {
            let mut bp = BigPicture::default();
            bp.bind_chat_account(1);
            bp.profile.edit.draft = Some(model::ProfileEdit { summary: "fixture".into(), ..Default::default() });
            bp.profile.edit.filter = "fixture".into();
            bp.bind_chat_account(1);
            assert!(bp.profile.edit.draft.is_some());
            bp.bind_chat_account(next);
            assert!(bp.profile.edit.draft.is_none() && bp.profile.edit.filter.is_empty());
        }
    }

    #[test]
    fn profile_drafts_survive_reconnect_but_not_logout_or_account_replacement() {
        for next in [0, 2] {
            let mut bp = BigPicture::default();
            bp.bind_chat_account(1);
            bp.profile.comment_draft = "draft".into();
            bp.profile.edit.draft = Some(model::ProfileEdit::default());
            bp.bind_chat_account(1);
            assert!(bp.profile.edit.draft.is_some());
            assert_eq!(bp.profile.comment_draft, "draft");
            bp.bind_chat_account(next);
            assert!(bp.profile.edit.draft.is_none());
            assert!(bp.profile.comment_draft.is_empty());
            bp.bind_chat_account(1);
            assert!(bp.profile.edit.draft.is_none());
        }
    }

    #[test]
    fn manage_confirmation_expires_on_navigation_or_account_change() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(1);
        bp.open(Page::GameManage(7), 1.0);
        bp.manage.confirm_uninstall = true;
        bp.open(Page::GameLanguage(7), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), Page::GameManage(7));
        assert!(!bp.manage.confirm_uninstall);
        bp.manage.confirm_uninstall = true;
        bp.bind_chat_account(2);
        assert!(!bp.manage.confirm_uninstall && bp.stack.is_empty());
    }

    #[test]
    fn search_and_page_requests_survive_reconnect_but_not_an_identity_change() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(1);
        bp.tab = Tab::Store;
        bp.open(Page::Search, 1.0);
        bp.query = "查询".into();
        bp.submitted = bp.query.clone();
        bp.library_query = "游戏库".into();
        bp.library_search_open = true;
        bp.asked.extend([0, 123]);
        bp.bind_chat_account(1);
        assert!(bp.search_osk_open && !bp.query.is_empty() && !bp.asked.is_empty());
        assert_eq!(bp.page(), Page::Search);
        bp.bind_chat_account(2);
        assert!(bp.query.is_empty() && bp.submitted.is_empty() && bp.library_query.is_empty());
        assert!(!bp.search_osk_open && !bp.library_search_open && bp.asked.is_empty());
        assert!(bp.stack.is_empty() && bp.tab == Tab::Home);
    }

    #[test]
    fn search_route_stack_restores_query_scroll_and_result_focus() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.tab = Tab::Library;
        bp.open(Page::Search, 1.0);
        bp.close_osk();
        bp.query = "Portal".into();
        bp.submitted = bp.query.clone();
        let hit = egui::Id::unique(("bp-search-test-source", 42u32));
        bp.focus.current = Some(hit);
        bp.scroller("global-library-hits").pos = 90.0;
        bp.scroller("page").pos = 40.0;
        bp.open(Page::Game(42), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Search);
        assert_eq!(bp.query.as_str(), "Portal");
        assert_eq!(bp.submitted.as_str(), "Portal");
        assert_eq!(bp.focus.current, Some(hit));
        assert_eq!(bp.scroller("global-library-hits").pos, 90.0);
        assert_eq!(bp.scroller("page").pos, 40.0);
    }

    #[test]
    fn toggle_osk_and_b_close_overlay_before_page_back() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.open(Page::Search, 1.0);
        assert!(bp.search_osk_open);
        assert!(bp.osk_open());
        assert!(bp.close_osk());
        assert!(!bp.search_osk_open);
        assert!(!bp.osk_open());
        assert!(bp.toggle_osk());
        assert!(bp.search_osk_open);
        assert!(bp.toggle_osk());
        assert!(!bp.search_osk_open);

        bp.open(Page::Chat(ChatTarget::Friend(42)), 2.0);
        assert!(!bp.chat_keys);
        assert!(bp.toggle_osk());
        assert!(bp.chat_keys && bp.osk_open());
        assert!(bp.close_osk());
        assert!(!bp.chat_keys && bp.page() == Page::Chat(ChatTarget::Friend(42)));
    }

    #[test]
    fn w52_workshop_embedded_back_keeps_shared_route() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.open(Page::Search, 1.0);
        assert!(bp.close_osk());

        assert!(bp.navigate(&ctx, "workshop", Some("app:11")));
        let page = Page::Embedded("workshop".into(), Some("app:11".into()));
        assert_eq!(bp.page(), page);
        assert!(!bp.close_osk());
        assert_eq!(bp.page(), page);
        bp.back(2.0);
        assert_eq!(bp.page(), Page::Search);
    }

    #[test]
    fn dedicated_odin_session_uses_odin_label_without_changing_preview_or_deck_naming() {
        use std::ffi::OsStr;

        assert!(is_odin_session_env(Some(OsStr::new("1"))));
        assert!(!is_odin_session_env(Some(OsStr::new("0"))));
        assert!(!is_odin_session_env(Some(OsStr::new(""))));
        assert!(!is_odin_session_env(None));

        let odin = ModeLabelsInput {
            linux_arm64: true,
            odin_session: true,
            steam_deck: false,
            deck_preview: true,
            windowed: false,
            probe: false,
            demo: false,
        };
        assert_eq!(odin.system_mode(), t!("Odin 3 game mode"));
        assert_eq!(odin.intro_label(), t!("Odin 3 game mode"));

        // Windowed, probe, demo, non-ARM64, or missing AURORA_ODIN_SESSION=1 keep preview labels.
        for case in [
            ModeLabelsInput { windowed: true, ..odin },
            ModeLabelsInput { probe: true, ..odin },
            ModeLabelsInput { demo: true, ..odin },
            ModeLabelsInput { linux_arm64: false, ..odin },
            ModeLabelsInput { odin_session: false, ..odin },
        ] {
            assert_eq!(case.system_mode(), t!("Steam Deck preview"));
            assert_eq!(case.intro_label(), t!("Deck preview"));
        }

        // Plain Big Picture (deck_preview=false) keeps Big Picture naming.
        let plain = ModeLabelsInput { deck_preview: false, ..odin };
        assert_eq!(plain.system_mode(), t!("Big Picture"));
        assert_eq!(plain.intro_label(), t!("Big Picture"));

        // Real Steam Deck naming is never overridden.
        let deck = ModeLabelsInput { steam_deck: true, deck_preview: false, ..odin };
        assert_eq!(deck.system_mode(), t!("Steam Deck"));
        assert_eq!(deck.intro_label(), t!("Big Picture"));
        let deck_with_preview = ModeLabelsInput { steam_deck: true, deck_preview: true, ..odin };
        assert_eq!(deck_with_preview.system_mode(), t!("Steam Deck"));
        assert_eq!(deck_with_preview.intro_label(), t!("Deck preview"));

        // Reused deck_preview controls stay intact on BigPicture.
        let bp = BigPicture { deck_preview: true, ..Default::default() };
        assert!(bp.is_deck_preview() && bp.deck_mode());
    }

    #[test]
    fn reduced_motion_collapses_animation_durations_to_zero_and_preserves_focus() {
        assert_eq!(motion_duration(0.32, true), 0.0);
        assert_eq!(motion_duration(0.9, true), 0.0);
        assert_eq!(motion_duration(f32::NAN, false), 0.0);
        assert_eq!(motion_duration(-0.5, false), 0.0);
        assert_eq!(motion_duration(0.32, false), 0.32);

        let ctx = egui::Context::default();
        let mut instant_progress = 0.0;
        let mut normal_progress = 1.0;
        let mut out = ctx.run_ui(egui::RawInput { time: Some(10.0), ..Default::default() }, |ui| {
            instant_progress = motion_since(ui, 10.0, 0.32, true);
            normal_progress = motion_since(ui, 10.0, 0.32, false);
        });
        out.textures_delta.clear();
        assert_eq!(instant_progress, 1.0);
        assert_eq!(normal_progress, 0.0);

        // Opening and closing main menu, QAM drawer, and modal overlays under
        // reduced motion must not clear or skip background focus restoration.
        let saved_focus = Id::unique("bp-test-game-tile");
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.focus.current = Some(saved_focus);
        bp.open_menu(1.0);
        assert!(bp.menu.is_some());
        bp.focus.pause_frame();
        bp.menu = None;
        assert_eq!(bp.focus.current, Some(saved_focus));

        bp.open_quick_access(&ctx, quick_access::Section::System, 2.0);
        assert!(bp.quick_access.is_some());
        bp.focus.pause_frame();
        bp.quick_access = None;
        assert_eq!(bp.focus.current, Some(saved_focus));

        bp.cloud_conflict.close();
        assert_eq!(bp.focus.current, Some(saved_focus));
    }

    #[test]
    fn steam_skin_defaults_to_steam_game_mode_and_syncs_style_idempotently() {
        let ctx = egui::Context::default();
        let baseline_panel_fill = ctx.global_style().visuals.panel_fill;

        let mut bp = BigPicture::default();
        assert_eq!(bp.skin.active_skin(), steam_skin_switch::ActiveSkin::SteamGameMode);
        assert!(bp.is_steam_skin());
        bp.skin.sync_egui_style(&ctx);
        assert_eq!(ctx.global_style().visuals.panel_fill, Color32::from_rgb(0x14, 0x1A, 0x21));

        bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
        assert!(!bp.is_steam_skin());
        bp.skin.sync_egui_style(&ctx);
        assert_eq!(ctx.global_style().visuals.panel_fill, baseline_panel_fill);

        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        assert!(bp.is_steam_skin());
        bp.skin.sync_egui_style(&ctx);
        assert_eq!(ctx.global_style().visuals.panel_fill, Color32::from_rgb(0x14, 0x1A, 0x21));

        assert!(is_bar_id(top_search_id()));
        assert!(is_bar_id(top_download_id()));
        assert!(is_bar_id(top_bell_id()));
        assert!(is_bar_id(top_avatar_id()));

        // Thread-local frame guard restores cleanly on drop.
        assert!(!FRAME_STEAM_SKIN.with(std::cell::Cell::get));
        {
            let _guard = SteamSkinFrameGuard::enter(true);
            assert!(FRAME_STEAM_SKIN.with(std::cell::Cell::get));
        }
        assert!(!FRAME_STEAM_SKIN.with(std::cell::Cell::get));

        // Every new context receives the authoritative Game Mode skin.
        let ctx2 = egui::Context::default();
        let mut bp2 = BigPicture::default();
        bp2.sync_skin_with_ctx(&ctx2);
        assert_eq!(
            ctx2.data(|d| d.get_temp::<steam_skin_switch::ActiveSkin>(Id::unique("aurora_active_skin"))),
            Some(steam_skin_switch::ActiveSkin::SteamGameMode)
        );
        assert!(bp2.is_steam_skin());
        assert!(FRAME_STEAM_SKIN.with(std::cell::Cell::get));
        assert_eq!(ctx2.global_style().visuals.panel_fill, Color32::from_rgb(0x14, 0x1A, 0x21));
        // Stale data from an older viewport must be overwritten, never adopted.
        ctx2.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                steam_skin_switch::ActiveSkin::AuroraDefault,
            )
        });
        bp2.sync_skin_with_ctx(&ctx2);
        assert!(bp2.is_steam_skin());
        assert!(FRAME_STEAM_SKIN.with(std::cell::Cell::get));
        assert_eq!(
            ctx2.data(|d| d.get_temp::<steam_skin_switch::ActiveSkin>(Id::unique("aurora_active_skin"))),
            Some(steam_skin_switch::ActiveSkin::SteamGameMode)
        );
        assert_eq!(ctx2.global_style().visuals.panel_fill, Color32::from_rgb(0x14, 0x1A, 0x21));
    }

    #[test]
    fn close_osk_on_chat_restores_chat_input_focus() {
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Chat(ChatTarget::Friend(42)));
        bp.chat_keys = true;
        bp.focus.current = Some(screens::chat_history_id());
        assert!(bp.close_osk());
        assert!(!bp.chat_keys);
        assert_eq!(bp.focus.current, Some(screens::chat_input_id()));
    }

    #[test]
    fn detail_feed_edge_scrolls_only_when_a_vertical_move_hits_the_end() {
        assert_eq!(detail_edge_step(Some(Dir::Down), false, 1000.0, 600.0, 1.0), 120.0);
        assert_eq!(detail_edge_step(Some(Dir::Up), false, 1000.0, 600.0, 1.5), -180.0);
        assert_eq!(detail_edge_step(Some(Dir::Down), true, 1000.0, 600.0, 1.0), 0.0);
        assert_eq!(detail_edge_step(Some(Dir::Down), false, 600.0, 600.0, 1.0), 0.0);
        assert_eq!(detail_edge_step(Some(Dir::Right), false, 1000.0, 600.0, 1.0), 0.0);
    }

    #[test]
    fn persisted_anchor_flags_a_backwards_clock_after_the_build_epoch() {
        let mut bp = BigPicture::default();
        let floor = system::clock_recovery::SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC + 86_400;
        bp.clock_anchor_utc = Some(floor + 30 * 86_400);
        bp.evaluate_clock_recovery_status(floor + 86_400);
        assert!(bp.clock_recovery_banner_visible());
        bp.evaluate_clock_recovery_status(floor + 31 * 86_400);
        assert!(!bp.clock_recovery_banner_visible());
    }

    #[test]
    fn cold_boot_clock_banner_triggers_on_epoch_or_tls_skew_and_clears_after_sync() {
        let mut bp = BigPicture::default();
        assert!(!bp.clock_recovery_banner_visible());

        // 1. Cold-boot systemd built-in epoch (2026-10-18 00:00 UTC) triggers banner.
        bp.evaluate_clock_recovery_status(system::clock_recovery::SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC);
        assert!(bp.clock_recovery_banner_visible());

        // 2. Forward wall-clock jump clears the banner cleanly.
        let synced_utc = system::clock_recovery::SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC + 5_155_145;
        bp.observe_clock_sample(system::clock_recovery::SYSTEMD_BUILT_IN_EPOCH_2026_10_18_UTC, 0);
        let jumped = bp.observe_clock_sample(synced_utc, 1_000);
        assert!(jumped.is_some());
        assert!(!bp.clock_recovery_banner_visible());

        // 3. TLS clock-skew error triggers banner and clears when async sync completes.
        bp.observe_clock_event(&client::Event::LoginFailed(
            "rustls: certificate is not yet valid (CERT_NOT_YET_VALID)".into(),
        ));
        assert!(bp.clock_recovery_banner_visible());
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        bp.clock_sync_rx = Some(rx);
        tx.send(Ok(5_155_145)).unwrap();
        bp.poll_clock_sync(&ctx);
        assert!(!bp.clock_recovery_banner_visible());
    }

    #[test]
    fn active_download_summary_formats_progress_for_steam_top_bar() {
        let mut downloads = HashMap::new();
        assert_eq!(active_download_summary(&downloads), None);
        downloads.insert(
            570,
            model::DownloadStatus {
                app_id: 570,
                phase: model::DownloadPhase::Downloading,
                downloaded: 420,
                download_total: 1000,
                paused: false,
                ..Default::default()
            },
        );
        let (frac, label) = active_download_summary(&downloads).expect("active download pill");
        assert!((frac - 0.42).abs() < 1e-4);
        assert_eq!(label, "42%");
    }

    #[test]
    fn skin_toggle_clears_scroll_and_home_tab_switch_resets_scroll_and_bar_hide() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let home_key = format!("{}/page", Page::Tab(Tab::Home).key());
        let make_scroller = |y: f32| {
            let mut sc = Scroller::default();
            sc.pos = y;
            sc.target = y;
            sc
        };

        // Initial sync publishes default skin; subsequent steady-state frames must preserve scroll.
        bp.sync_skin_with_ctx(&ctx);
        bp.scroll.insert(home_key.clone(), make_scroller(180.0));
        bp.bar_hide = 0.85;
        bp.sync_skin_with_ctx(&ctx);
        assert!(bp.scroll.contains_key(&home_key));
        assert!((bp.bar_hide - 0.85).abs() < 1e-4);

        // A stale skin in the context should not interrupt scrolling.
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_decky_live_theme_css"), String::from(":root { --stale: 1; }"));
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                steam_skin_switch::ActiveSkin::AuroraDefault,
            );
        });
        bp.sync_skin_with_ctx(&ctx);
        assert!(bp.is_steam_skin());
        assert!(steam_skin_switch::is_steam_skin_ctx(&ctx));
        assert!(bp.scroll.contains_key(&home_key));
        assert!((bp.bar_hide - 0.85).abs() < 1e-4);

        // An explicit model change still invalidates layout and Decky CSS.
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
        bp.sync_skin_with_ctx(&ctx);
        assert!(!bp.is_steam_skin());
        assert!(bp.scroll.is_empty());
        assert_eq!(bp.bar_hide, 0.0);
        assert!(
            ctx.data(|d| d.get_temp::<String>(Id::unique("aurora_decky_live_theme_css"))).is_none(),
            "skin toggle must invalidate cached Decky live CSS"
        );
        assert_eq!(ctx.data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_reduced_motion"))), Some(false));
        assert_eq!(ctx.data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast"))), Some(false));
        assert_eq!(ctx.data(|d| d.get_temp::<u8>(Id::unique("aurora_decky_live_scale_pct"))), Some(100_u8));

        // Direct skin toggle via `bp.skin.set_skin` also clears scroll and resets bar_hide.
        bp.scroll.insert(home_key.clone(), make_scroller(240.0));
        bp.bar_hide = 1.0;
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        assert!(bp.is_steam_skin());
        assert!(bp.scroll.is_empty());
        assert_eq!(bp.bar_hide, 0.0);

        // Switching from another tab back to Home resets Home scroll & bar_hide, and marks focus moved when restored.
        bp.switch_tab(Tab::Library, 1.0, true);
        let saved_home_focus = Id::unique("home-hero-card");
        bp.memory.insert(Page::Tab(Tab::Home).key(), saved_home_focus);
        bp.scroll.insert(home_key.clone(), make_scroller(320.0));
        bp.bar_hide = 1.0;
        bp.focus.moved = false;
        bp.switch_tab(Tab::Home, 2.0, true);
        assert!(!bp.scroll.contains_key(&home_key));
        assert_eq!(bp.bar_hide, 0.0);
        assert_eq!(bp.focus.current, Some(saved_home_focus));
        assert!(bp.focus.moved);
    }

    #[test]
    fn hint_arrows_avoid_missing_triangle_glyphs_and_toast_metrics_clear_footer() {
        let pad_arrows = hint_arrows(true);
        assert!(!pad_arrows.contains('◀'));
        assert!(!pad_arrows.contains('▶'));
        assert!(pad_arrows.contains(icons::CARET_LEFT));
        assert!(pad_arrows.contains(icons::CARET_RIGHT));
        assert_eq!(hint_arrows(false), "← / →");

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
        let (ts_aurora, inset_aurora) = bp.toast_metrics(&ctx, screen, 1.0);
        assert!((1.0..=2.2).contains(&ts_aurora));
        let s = bp.compute_scale(&ctx, screen, 1.0);
        assert!(inset_aurora > hint_bar_height(screen, s));

        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        let (ts_steam, inset_steam) = bp.toast_metrics(&ctx, screen, 1.0);
        assert!((1.0..=2.2).contains(&ts_steam));
        let steam_footer_h = steam_ui::chrome::footer_height(screen, bp.launcher_page_scale(s));
        assert!(inset_steam > steam_footer_h);
    }

    #[test]
    fn toast_avoidance_tracks_steam_settings_and_properties_without_leaking_to_home() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        for page in [Page::Settings, Page::GameManage(570)] {
            bp.stack = vec![page];
            let s = bp.launcher_page_scale(bp.compute_scale(&ctx, screen, 1.0));
            bp.toast_metrics(&ctx, screen, 1.0);
            assert_eq!(crate::shell::toast_top_inset(&ctx), Some(steam_ui::chrome::header_height(screen, s) + 8.0 * s));
        }
        bp.stack = vec![Page::Tab(Tab::Home)];
        bp.toast_metrics(&ctx, screen, 1.0);
        assert_eq!(crate::shell::toast_top_inset(&ctx), None);
        bp.stack = vec![Page::Settings];
        bp.toast_metrics(&ctx, screen, 1.0);
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
        bp.toast_metrics(&ctx, screen, 1.0);
        assert_eq!(crate::shell::toast_top_inset(&ctx), None);
    }

    #[test]
    fn steam_skin_effective_pad_mode_stays_gamepad_first_and_suppresses_shoulder_tab_switch() {
        let mut bp = BigPicture::default();
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.pads = 1;
        bp.device = Device::Keyboard;
        assert!(
            bp.effective_pad_mode(ButtonHintMode::Auto),
            "SteamGameMode must stay gamepad-first in Auto mode when a pad is connected even after keyboard events"
        );
        assert!(bp.effective_pad_mode(ButtonHintMode::Controller));
        assert!(!bp.effective_pad_mode(ButtonHintMode::Keyboard));

        // LB/RB must NOT switch global Aurora tabs in SteamGameMode.
        bp.tab = Tab::Home;
        assert!(!bp.handle_shoulder_tab_switch(1, 1.0));
        assert_eq!(bp.tab, Tab::Home);
        assert!(!bp.handle_shoulder_tab_switch(-1, 2.0));
        assert_eq!(bp.tab, Tab::Home);

        // AuroraDefault continues to switch global tabs via LB/RB.
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
        assert!(bp.handle_shoulder_tab_switch(1, 3.0));
        assert_eq!(bp.tab, Tab::Library);
        assert!(bp.handle_shoulder_tab_switch(-1, 4.0));
        assert_eq!(bp.tab, Tab::Home);
    }

    #[test]
    fn steam_skin_routes_lb_rb_to_frame_instead_of_global_tabs() {
        let mut bp = BigPicture::default();
        bp.tab = Tab::Home;
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);

        // SteamGameMode: LB/RB do NOT switch global Tab; they forward to Frame::{lb, rb}.
        assert_eq!(bp.route_shoulder_press(1, 1.0), (false, true));
        assert_eq!(bp.tab, Tab::Home);
        assert_eq!(bp.route_shoulder_press(-1, 2.0), (false, true));
        assert_eq!(bp.tab, Tab::Home);
        assert_eq!(bp.steam_home_tab, steam_ui::home::HomeTab::WhatsNew);

        // AuroraDefault: LB/RB switch global Tab and do NOT forward to Frame::{lb, rb}.
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
        assert_eq!(bp.route_shoulder_press(1, 3.0), (true, false));
        assert_eq!(bp.tab, Tab::Library);
        assert_eq!(bp.route_shoulder_press(-1, 4.0), (true, false));
        assert_eq!(bp.tab, Tab::Home);
    }

    #[test]
    fn ui_w41_chat_back_batch_retires_mixed_sources_and_held_escape() {
        let mut presses = vec![(Press::A, false), (Press::B, true), (Press::B, false),
            (Press::Move(Dir::Down), false)];
        assert!(BigPicture::w41_chat_back_batch(&mut presses, true, false));
        assert_eq!(presses, [(Press::B, true)]);
        presses.extend([(Press::B, false), (Press::A, true)]);
        assert!(!BigPicture::w41_chat_back_batch(&mut presses, true, true));
        assert!(presses.is_empty());

        let edge = |pressed, repeat| egui::Event::Key { key: egui::Key::Escape,
            physical_key: None, pressed, repeat, modifiers: egui::Modifiers::NONE };
        assert!(!BigPicture::is_chat_escape_repeat(&edge(true, false)));
        for _ in 0..16 { assert!(BigPicture::is_chat_escape_repeat(&edge(true, true))); }
        assert!(!BigPicture::is_chat_escape_repeat(&edge(false, false)));
        for keyboard in [false, true, false] {
            presses.push((Press::B, keyboard)); // fresh pad, physical Esc, then footer
            assert!(BigPicture::w41_chat_back_batch(&mut presses, true, false));
            assert_eq!(presses, [(Press::B, keyboard)]);
            presses.clear();
        }
    }

    #[test]
    fn chat_emoticon_picker_dismisses_before_popping_chat_and_clears_on_transitions() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(1);
        let target = ChatTarget::Friend(99);
        bp.open(Page::Chat(target), 1.0);
        bp.chat_emoticon_picker = true;

        // First back() dismisses picker and focuses chat input without popping Page::Chat.
        bp.back(2.0);
        assert!(!bp.chat_emoticon_picker);
        assert_eq!(bp.page(), Page::Chat(target));
        assert_eq!(bp.focus.current, Some(screens::chat_input_id()));

        // toggle_osk() and close_osk() clear chat_emoticon_picker.
        bp.chat_emoticon_picker = true;
        assert!(bp.toggle_osk());
        assert!(!bp.chat_emoticon_picker && bp.chat_keys);
        bp.chat_emoticon_picker = true;
        assert!(bp.close_osk());
        assert!(!bp.chat_emoticon_picker && !bp.chat_keys);

        // arrive() (via open) clears chat_emoticon_picker.
        bp.chat_emoticon_picker = true;
        bp.open(Page::Settings, 3.0);
        assert!(!bp.chat_emoticon_picker);

        // leave(), enter(), and account switch clear chat_emoticon_picker.
        bp.chat_emoticon_picker = true;
        bp.leave(&ctx);
        assert!(!bp.chat_emoticon_picker);

        bp.chat_emoticon_picker = true;
        bp.enter(&ctx);
        assert!(!bp.chat_emoticon_picker);

        bp.chat_emoticon_picker = true;
        bp.bind_chat_account(2);
        assert!(!bp.chat_emoticon_picker);
    }

    #[test]
    fn ui_w05_activation_blocks_clipboard_output_without_cutting_the_draft() {
        use osk::OverlayAction::{Char, Copy, Cut, Paste, SelectAll};
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(10);
        bp.open_activate_product(10, 5);
        let page = Page::Search;
        split_osk_field(&mut bp, &page).unwrap().1.push_str("synthetic");
        let mut frame = ctx.run_ui(Default::default(), |ui| {
            for action in [Copy, Cut, Char('c'), Char('x')] {
                apply_launcher_field_edit(&mut bp, &page, SelectAll, ui.ctx()).unwrap();
                bp.osk.ctrl = matches!(action, Char(_));
                let effect = apply_launcher_field_edit(&mut bp, &page, action, ui.ctx()).unwrap();
                assert!(!effect.copy && !effect.cut && !effect.changed && !effect.submitted);
            }
            assert!(apply_launcher_field_edit(&mut bp, &page, Paste, ui.ctx()).unwrap().request_paste);
        });
        // Headless fixture: no renderer consumes the font/texture changes.
        frame.textures_delta.clear();
        assert_eq!(split_osk_field(&mut bp, &page).unwrap().1.as_str(), "synthetic");
        assert!(!frame.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_))));
    }

    #[test]
    fn ui_w05_activation_clipboard_guard_leaves_ordinary_search_editing_enabled() {
        use osk::OverlayAction::{Copy, Cut, SelectAll};
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        let page = Page::Search;
        split_osk_field(&mut bp, &page).unwrap().1.push_str("synthetic search");
        assert!(!bp.activate_product.is_open());

        let mut frame = ctx.run_ui(Default::default(), |ui| {
            apply_launcher_field_edit(&mut bp, &page, SelectAll, ui.ctx()).unwrap();
            let copy = apply_launcher_field_edit(&mut bp, &page, Copy, ui.ctx()).unwrap();
            assert!(copy.copy && !copy.cut && !copy.changed && !copy.submitted);
            assert_eq!(split_osk_field(&mut bp, &page).unwrap().1.as_str(), "synthetic search");
            let cut = apply_launcher_field_edit(&mut bp, &page, Cut, ui.ctx()).unwrap();
            assert!(cut.copy && cut.cut && cut.changed && !cut.submitted);
        });
        // Inspect egui output commands without applying them to the host clipboard.
        frame.textures_delta.clear();
        assert!(split_osk_field(&mut bp, &page).unwrap().1.is_empty());
        assert!(frame.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(text) if text == "synthetic search")));
    }

    #[test]
    fn activate_product_modal_hooks_and_account_switch_wipe_draft() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(10);
        bp.open_activate_product(10, 5);
        assert!(bp.activate_product.is_open());
        assert!(!bp.osk_open());

        assert!(bp.toggle_osk());
        assert!(bp.osk_open());
        let cur_page = bp.page();
        assert_eq!(typing_target_id(&bp, &cur_page), Some(activate_product::key_field_id()));
        {
            let (_osk, field) = split_osk_field(&mut bp, &cur_page).expect("modal key field");
            field.push_str("ABCDE-12345");
        }
        assert!(bp.close_osk());
        assert!(!bp.osk_open());
        assert!(bp.activate_product.is_open());

        // Account switch wipes draft and closes modal.
        let mut notices = Vec::new();
        bp.bind_chat_account_with_notice(11, &mut notices);
        bp.bind_chat_account_with_notice(11, &mut notices);
        assert!(matches!(notices.as_slice(), [Action::Toast(msg)] if msg == t!("Product key entry closed because the account changed.")));
        assert!(!bp.activate_product.is_open());

        // leave() and enter() also close modal cleanly.
        bp.open_activate_product(11, 20);
        assert!(bp.activate_product.is_open());
        bp.leave(&ctx);
        assert!(!bp.activate_product.is_open());

        bp.open_activate_product(11, 30);
        bp.enter(&ctx);
        assert!(!bp.activate_product.is_open());
    }

    #[test]
    fn family_pad_uses_egui_edges_and_native_scroll_and_restores_family_row() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        let section = settings::FAMILY_READOUT;
        bp.open_settings_at(section, 0.5);
        let row = Id::unique(("bp-set-row", section, "family-manage"));
        bp.focus.current = Some(row);
        let page = Page::Embedded("bp-family-management".into(), None);
        bp.open(page.clone(), 1.0);
        let mut presses = vec![(Press::Move(Dir::Up), false), (Press::Move(Dir::Down), false),
            (Press::A, false), (Press::Scroll(1), false)];
        bp.bridge_family_controls(&ctx, &mut presses, 1.1, false);
        assert_eq!(bp.modal_keys, [(egui::Key::Tab, egui::Modifiers::SHIFT), (egui::Key::Tab, egui::Modifiers::NONE),
            (egui::Key::Enter, egui::Modifiers::NONE)]);
        assert_eq!(presses, [(Press::Scroll(1), false)]);
        assert_eq!(bp.wheel, 0.0);
        let mut dir = Some(Dir::Down);
        let mut stick = 80.0;
        assert_eq!(BigPicture::embedded_wheel("bp-family-management", &mut dir, &mut stick, 1.0), -80.0);
        assert_eq!(dir, Some(Dir::Down));
        assert_eq!(stick, 0.0);
        let mut shortcut_dir=Some(Dir::Up);
        let mut shortcut_stick=0.0;
        assert_eq!(BigPicture::embedded_wheel("bp-shortcut-detail",&mut shortcut_dir,&mut shortcut_stick,1.0),0.0);
        assert_eq!(shortcut_dir,Some(Dir::Up));
        let mut raw = egui::RawInput::default();
        bp.feed_input(&mut raw);
        assert_eq!(raw.events.len(), 6);
        ctx.data_mut(|d| d.insert_temp(Id::unique("bp_family_submodal_open"), true));
        bp.bridge_family_controls(&ctx, &mut vec![(Press::A, false), (Press::B, false)], 1.2, true);
        assert_eq!(bp.modal_keys, [(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert_eq!(bp.page(), page);
        bp.modal_keys.clear();
        ctx.data_mut(|d| d.insert_temp(Id::unique("bp_family_submodal_open"), false));
        bp.bridge_family_controls(&ctx, &mut vec![(Press::B, false)], 1.3, false);
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(row));
    }

    #[test]
    fn w52_family_library_search_b_leaves_only_exact_editor_and_respects_ime() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open(Page::Settings, 1.0);
        let family = Page::Embedded("bp-family-management".into(), None);
        bp.open(family.clone(), 1.1);
        let id = Id::unique("family-library-search-fixture");
        for composing in [true, false] {
            let out = ctx.run_ui(Default::default(), |ui| {
                ctx.memory_mut(|m| m.request_focus(id));
                let frame = ctx.cumulative_frame_nr();
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("bp_family_library_search_focus"), (id, frame, composing));
                    d.insert_temp(Id::unique("bp_family_text_editing"), true);
                });
                let mut presses = vec![(Press::A, false), (Press::B, false), (Press::Move(Dir::Down), false)];
                bp.bridge_family_controls(ui.ctx(), &mut presses, 1.2, true);
                assert!(presses.is_empty() && bp.modal_keys.is_empty());
                assert_eq!(bp.page(), family);
                assert_eq!(ctx.memory(|m| m.has_focus(id)), composing);
                if !composing {
                    assert!(ctx.data(|d| d.get_temp::<(Id,u64,bool)>(Id::unique("bp_family_library_search_focus"))).is_none());
                    // Same-frame duplicate cannot pop the embedded page.
                    let mut repeated = vec![(Press::B, false)];
                    bp.bridge_family_controls(ui.ctx(), &mut repeated, 1.3, false);
                    assert!(repeated.is_empty());
                    assert_eq!(bp.page(), family);
                }
            });
            out.drop_without_applying_deltas();
        }
        let out = ctx.run_ui(Default::default(), |ui| {
            // Another editor (rename/invite) never uses the search marker.
            let other = Id::unique("other-family-field");
            ctx.memory_mut(|m| m.request_focus(other));
            bp.bridge_family_controls(ui.ctx(), &mut vec![(Press::B, false)], 1.4, true);
            assert!(ctx.memory(|m| m.has_focus(other)));
            assert_eq!(bp.page(), family);
            ctx.memory_mut(|m| m.surrender_focus(other));
            bp.bridge_family_controls(ui.ctx(), &mut vec![(Press::B, false)], 1.5, false);
            assert_eq!(bp.page(), Page::Settings);
        });
        out.drop_without_applying_deltas();
    }

    #[test]
    fn w52_family_library_search_raw_escape_after_native_focus_loss_is_not_page_back() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open(Page::Settings, 1.0);
        let family = Page::Embedded("bp-family-management".into(), None);
        bp.open(family.clone(), 1.1);
        let id = Id::unique("family-library-escape-fixture");
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(Id::unique("bp_family_library_search_focus"), (id, frame, false)));
        for repeat in [false, true] {
            let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true,
                repeat, modifiers: egui::Modifiers::NONE };
            let out = ctx.run_ui(egui::RawInput { events: vec![escape], ..Default::default() }, |ui| {
                // Host may have already converted raw Esc to B after egui
                // removed focus. The actual prior editor still owns it.
                bp.bridge_family_controls(ui.ctx(), &mut vec![(Press::B, false)], 1.2, false);
                assert_eq!(bp.page(), family);
                assert!(bp.modal_keys.is_empty());
            });
            out.drop_without_applying_deltas();
        }
        let release = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: false,
            repeat: false, modifiers: egui::Modifiers::NONE };
        let out = ctx.run_ui(egui::RawInput { events: vec![release], ..Default::default() }, |ui| {
            bp.bridge_family_controls(ui.ctx(), &mut vec![(Press::B, false)], 1.4, false);
            assert_eq!(bp.page(), Page::Settings);
        });
        out.drop_without_applying_deltas();
    }

    #[test]
    fn w181_family_management_and_postgame_gallery_use_guarded_bp_routes() {
        use system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};
        let family = || Page::Embedded("bp-family-management".into(), None);
        let mut bp = BigPicture { active: true, ..Default::default() };
        let home = bp.page();
        bp.open(family(), 1.0);
        assert_eq!(bp.page(), family());
        bp.back(2.0);
        assert_eq!(bp.page(), home);

        bp.open_post_game_screenshots(7, 3.0);
        assert_eq!(bp.page(), Page::Embedded("screenshots".into(), Some("7".into())));
        bp.back(4.0);
        bp.launch_dialog = true;
        bp.open_post_game_screenshots(7, 5.0);
        assert_eq!(bp.page(), home);
        bp.launch_dialog = false;

        let code = PinCode::from_digits("1234").unwrap();
        let rec = PinLockRecord::with_salt(&code, "abcdef0123456789", LockScreenPolicy::default());
        bp.pin_controller = Some(PinLockController::from_record(rec));
        bp.open_post_game_screenshots(7, 6.0);
        assert_eq!(bp.page(), home);
        bp.open(family(), 7.0);
        assert_eq!(bp.page(), home);
        assert!(bp.pin_modal_open());
    }

    #[test]
    fn family_view_pin_gating_restricts_store_and_settings_and_clears_on_switch() {
        use system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord, RestrictedSurface};

        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.bind_chat_account(100);

        // Unconfigured PIN allows Store & Settings.
        assert!(!bp.is_surface_pin_restricted(RestrictedSurface::Store));
        assert!(!bp.is_surface_pin_restricted(RestrictedSurface::Settings));

        // Configure and lock PIN.
        let code = PinCode::from_digits("1234").expect("valid pin");
        let rec = PinLockRecord::with_salt(&code, "abcdef0123456789", LockScreenPolicy::default());
        bp.pin_controller = Some(PinLockController::from_record(rec));

        assert!(bp.is_surface_pin_restricted(RestrictedSurface::Store));
        assert!(bp.is_surface_pin_restricted(RestrictedSurface::Settings));
        assert!(!bp.is_surface_pin_restricted(RestrictedSurface::Library));

        // Attempting to switch to Store or open Settings opens the PIN modal and blocks navigation.
        bp.switch_tab(Tab::Store, 1.0, true);
        assert_eq!(bp.tab, Tab::Home);
        assert!(bp.pin_modal_open());
        assert!(bp.pin_pending_toast.is_some());

        bp.close_pin_modal();
        bp.pin_pending_toast = None;

        bp.open(Page::Settings, 2.0);
        assert_ne!(bp.page(), Page::Settings);
        assert!(bp.pin_modal_open());
        assert!(bp.pin_pending_toast.is_some());

        // Account switch and leave() close the PIN modal cleanly.
        bp.bind_chat_account(200);
        assert!(!bp.pin_modal_open());

        bp.open_pin_modal(pin_modal::PinModalPurpose::Unlock, 500);
        assert!(bp.pin_modal_open());
        bp.leave(&ctx);
        assert!(!bp.pin_modal_open());
    }

    #[test]
    fn has_active_downloads_detects_active_transfers_and_queue() {
        let mut state = client::State::default();
        assert!(!BigPicture::has_active_downloads(&state));

        // Done and Failed entries alone do not count as active downloads.
        state.downloads.insert(
            10,
            model::DownloadStatus {
                app_id: 10,
                phase: model::DownloadPhase::Done,
                ..Default::default()
            },
        );
        state.downloads.insert(
            11,
            model::DownloadStatus {
                app_id: 11,
                phase: model::DownloadPhase::Failed,
                ..Default::default()
            },
        );
        assert!(!BigPicture::has_active_downloads(&state));

        // Non-empty download queue counts as active.
        state.download_queue.push(20);
        assert!(BigPicture::has_active_downloads(&state));
        state.download_queue.clear();
        assert!(!BigPicture::has_active_downloads(&state));

        // In-progress download phase counts as active.
        state.downloads.insert(
            30,
            model::DownloadStatus {
                app_id: 30,
                phase: model::DownloadPhase::Downloading,
                ..Default::default()
            },
        );
        assert!(BigPicture::has_active_downloads(&state));
    }

    #[test]
    fn is_lock_screen_active_reflects_locked_and_cooldown_pin_state() {
        use system::family_pin::{
            LockScreenPolicy, PinCode, PinLockController, PinLockRecord, PinLockState,
            PinVerifyOutcome,
        };

        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();

        // None or unconfigured controller is never active as a lock screen.
        assert!(!bp.is_lock_screen_active());
        bp.pin_controller = Some(PinLockController::unconfigured());
        assert!(!bp.is_lock_screen_active());

        // Configured & Locked -> active.
        let pin = PinCode::from_digits("1234").expect("valid pin");
        let wrong = PinCode::from_digits("9999").expect("valid pin");
        let rec = PinLockRecord::with_salt(&pin, "abcdef0123456789", LockScreenPolicy::default());
        bp.pin_controller = Some(PinLockController::from_record(rec));
        assert!(bp.is_lock_screen_active());

        // Unlock -> inactive for the anonymous synthetic current session.
        let scope = system::family_pin::PinSessionScope::new(Some(101), 1).unwrap();
        bp.pin_session_scope = Some(scope);
        bp.pin_controller_mut().bind_session_owner(Some(scope.owner));
        let outcome = bp.pin_controller_mut().verify_pin(&pin, 100);
        assert_eq!(outcome, PinVerifyOutcome::Unlocked);
        assert!(!bp.is_lock_screen_active());

        // Wake from sleep enforces lock_on_wake and opens PIN modal.
        assert!(bp.on_wake_from_sleep(110));
        assert!(bp.is_lock_screen_active());
        assert!(bp.pin_modal_open());
        assert!(bp.pin_pending_toast.is_some());
        let wake = bp.pin_controller_mut().mandatory_challenge().unwrap();
        bp.close_pin_modal();
        assert!(bp.pin_modal_open(), "ordinary close cannot dismiss the mandatory prompt");
        bp.pin_pending_toast = None;

        // Trigger exponential cooldown via 3 wrong attempts -> still active.
        let _ = bp.pin_controller_mut().verify_mandatory(wake, &wrong, 120);
        let _ = bp.pin_controller_mut().verify_mandatory(wake, &wrong, 121);
        let cooldown = bp.pin_controller_mut().verify_mandatory(wake, &wrong, 122);
        assert!(matches!(cooldown, PinVerifyOutcome::WrongPinCooldown { .. }));
        assert!(matches!(
            bp.pin_controller_mut().state(),
            PinLockState::CooldownUntil(_)
        ));
        assert!(bp.is_lock_screen_active());

        // Unlock after cooldown expires, then test enter() with lock_on_login enabled vs disabled.
        assert_eq!(bp.pin_controller_mut().verify_mandatory(wake, &pin, 10_000), PinVerifyOutcome::Unlocked);
        assert!(bp.pin_controller_mut().finish_mandatory(wake));
        bp.close_pin_modal();
        assert!(!bp.is_lock_screen_active());
        bp.active = false;
        bp.enter(&ctx);
        assert!(bp.is_lock_screen_active());
        assert!(bp.pin_modal_open());

        // Disabling lock_on_login and lock_on_wake prevents automatic re-lock.
        let login = bp.pin_controller_mut().mandatory_challenge().unwrap();
        assert_eq!(bp.pin_controller_mut().verify_mandatory(login, &pin, 10_010), PinVerifyOutcome::Unlocked);
        assert!(bp.pin_controller_mut().finish_mandatory(login));
        bp.close_pin_modal();
        let mut pol = bp.pin_controller_mut().policy();
        pol.lock_on_login = false;
        pol.lock_on_wake = false;
        bp.pin_controller_mut().set_policy(pol);
        assert!(!bp.on_wake_from_sleep(10_020));
        assert!(!bp.is_lock_screen_active());
        assert!(!bp.pin_modal_open());
        bp.active = false;
        bp.enter(&ctx);
        assert!(!bp.is_lock_screen_active());
        assert!(!bp.pin_modal_open());
    }

    #[test]
    fn header_bg_opacity_clamps_range_and_handles_nan() {
        let mut bp = BigPicture { active: true, ..Default::default() };

        bp.set_header_bg_opacity(0.0);
        assert!((bp.header_bg_opacity - 0.0).abs() < 1e-6);

        bp.set_header_bg_opacity(0.45);
        assert!((bp.header_bg_opacity - 0.45).abs() < 1e-6);

        bp.set_header_bg_opacity(0.90);
        assert!((bp.header_bg_opacity - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-6);

        // Out-of-range values clamp to 0.0..=0.90.
        bp.set_header_bg_opacity(1.75);
        assert!((bp.header_bg_opacity - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-6);
        bp.set_header_bg_opacity(-0.5);
        assert!((bp.header_bg_opacity - 0.0).abs() < 1e-6);

        // Non-finite values fall back safely to 0.90.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            bp.set_header_bg_opacity(bad);
            assert!(bp.header_bg_opacity.is_finite());
            assert!((bp.header_bg_opacity - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-6);
        }

        // Navigating to a non-hero page resets header_bg_opacity to 0.90.
        bp.set_header_bg_opacity(0.15);
        assert!((bp.header_bg_opacity - 0.15).abs() < 1e-6);
        bp.open(Page::Settings, 1.0);
        assert!((bp.header_bg_opacity - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-6);
    }

    #[test]
    fn page_wishlist_routing_and_family_pin_restriction() {
        use system::family_pin::{
            LockScreenPolicy, PinCode, PinLockController, PinLockRecord, RestrictedSurface,
        };

        let ctx = egui::Context::default();
        let mut bp = BigPicture { active: true, ..Default::default() };

        // Unlocked navigation routes both ("store", Some("wishlist")) and ("wishlist", None) to Page::Wishlist.
        assert!(bp.navigate(&ctx, "store", Some("wishlist")));
        assert_eq!(bp.page(), Page::Wishlist);

        // Pressing B cancels an active store browser handoff before popping Page::Wishlist.
        bp.store_handoff = Some((StoreHandoff::StoreAppPurchase(440), 10));
        bp.back(1.0);
        assert!(bp.store_handoff.is_none());
        assert_eq!(bp.page(), Page::Wishlist);

        bp.back(2.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Home));

        assert!(bp.navigate(&ctx, "wishlist", None));
        assert_eq!(bp.page(), Page::Wishlist);
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Home));

        // Family View PIN restricts Page::Wishlist via RestrictedSurface::Store.
        let code = PinCode::from_digits("1234").expect("valid pin");
        let rec = PinLockRecord::with_salt(&code, "abcdef0123456789", LockScreenPolicy::default());
        bp.pin_controller = Some(PinLockController::from_record(rec));
        assert!(bp.is_surface_pin_restricted(RestrictedSurface::Store));

        bp.open(Page::Wishlist, 4.0);
        assert_ne!(bp.page(), Page::Wishlist);
        assert!(bp.pin_modal_open());
        assert!(bp.pin_pending_toast.is_some());

        bp.close_pin_modal();
        bp.pin_pending_toast = None;

        assert!(bp.navigate(&ctx, "store", Some("wishlist")));
        assert_ne!(bp.page(), Page::Wishlist);
        assert!(bp.pin_modal_open());
        assert!(bp.pin_pending_toast.is_some());
    }

    #[test]
    fn sync_modal_focus_arbitration_tracks_launch_dialog_transitions() {
        let mut bp = BigPicture::default();
        assert_eq!(
            bp.focus_arbitrator.active_layer(),
            focus_arbitrator::ForegroundLayer::LauncherBase
        );

        bp.launch_dialog = true;
        bp.sync_modal_focus_arbitration();
        assert_eq!(
            bp.focus_arbitrator.active_layer(),
            focus_arbitrator::ForegroundLayer::ModalDialog
        );

        // Idempotent while launch_dialog remains open.
        bp.sync_modal_focus_arbitration();
        assert_eq!(
            bp.focus_arbitrator.active_layer(),
            focus_arbitrator::ForegroundLayer::ModalDialog
        );

        bp.launch_dialog = false;
        bp.sync_modal_focus_arbitration();
        assert_eq!(
            bp.focus_arbitrator.active_layer(),
            focus_arbitrator::ForegroundLayer::LauncherBase
        );
    }

    #[test]
    fn w23_login_wake_retires_every_older_modal_and_session_generation() {
        use system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord, PinSessionScope, PinVerifyOutcome};
        let mut bp = BigPicture { active: true, ..Default::default() };
        let code = PinCode::from_digits("1234").unwrap(); // anonymous synthetic fixture
        bp.pin_controller = Some(PinLockController::from_record(
            PinLockRecord::with_salt(&code, "synthetic-w23-fixture-04", LockScreenPolicy::default())));
        let original = PinSessionScope::new(Some(101), 7).unwrap();
        bp.pin_session_scope = Some(original);
        for purpose in [pin_modal::PinModalPurpose::ConfigureNew, pin_modal::PinModalPurpose::VerifyToDisable,
            pin_modal::PinModalPurpose::Unlock] {
            bp.open_pin_modal(purpose, 100);
            bp.queued.push(Press::A);
            bp.pointer_hint = Some(Press::A);
            assert!(bp.on_wake_from_sleep(101));
            let first = bp.pin_controller_mut().mandatory_challenge().unwrap();
            assert_eq!(first.scope, original);
            assert_eq!(bp.pin_modal.as_ref().unwrap().mandatory_challenge(), Some(first));
            assert!(bp.queued.is_empty() && bp.pointer_hint.is_none());
            assert!(bp.on_wake_from_sleep(102));
            let next = bp.pin_controller_mut().mandatory_challenge().unwrap();
            assert_ne!(next, first);
            assert_eq!(bp.pin_controller_mut().verify_mandatory(first, &code, 103), PinVerifyOutcome::ChallengeRequired);
            assert_eq!(bp.pin_controller_mut().verify_pin(&code, 103), PinVerifyOutcome::ChallengeRequired);
            bp.close_pin_modal();
            assert_eq!(bp.pin_modal.as_ref().unwrap().mandatory_challenge(), Some(next));
            assert!(bp.is_lock_screen_active());
            assert_eq!(bp.pin_controller_mut().verify_mandatory(next, &code, 104), PinVerifyOutcome::Unlocked);
            assert!(bp.is_lock_screen_active(), "verification alone does not consume current challenge");
            assert!(bp.pin_controller_mut().finish_mandatory(next));
            bp.close_pin_modal();
            assert!(!bp.pin_modal_open());
        }
        bp.enforce_pin_on_login(110);
        let login = bp.pin_controller_mut().mandatory_challenge().unwrap();
        bp.sync_pin_session_scope(PinSessionScope::new(Some(101), 8), 111);
        let relogin = bp.pin_controller_mut().mandatory_challenge().unwrap();
        assert_ne!(login, relogin);
        assert_eq!(bp.pin_controller_mut().verify_mandatory(login, &code, 112), PinVerifyOutcome::ChallengeRequired);
        bp.sync_pin_session_scope(PinSessionScope::new(Some(202), 9), 113);
        let other = bp.pin_controller_mut().mandatory_challenge().unwrap();
        assert_ne!(other, relogin);
        assert_eq!(other.scope.owner, 202);
        assert_eq!(bp.pin_controller_mut().verify_mandatory(relogin, &code, 114), PinVerifyOutcome::ChallengeRequired);
        assert!(bp.pin_modal_open() && bp.is_lock_screen_active());
    }

    #[test]
    fn w52_pin_wake_retires_old_entry_even_without_a_new_wake_challenge() {
        use pin_modal::{KeypadCell, PinModalPurpose};
        use system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord, PinSessionScope};

        for prior_login_challenge in [false, true] {
            let mut bp = BigPicture { active: true, ..Default::default() };
            bp.pin_session_scope = PinSessionScope::new(Some(101), 7);
            if prior_login_challenge {
                let code = PinCode::from_digits("1234").unwrap(); // synthetic, never verified
                let record = PinLockRecord::with_salt(&code, "synthetic-w52-wake-fixture", LockScreenPolicy {
                    lock_on_login: true, lock_on_wake: false, ..Default::default()
                });
                bp.pin_controller = Some(PinLockController::from_record(record));
                assert!(bp.enforce_pin_on_login(100));
            } else {
                bp.pin_controller = Some(PinLockController::unconfigured());
                bp.open_pin_modal(PinModalPurpose::ConfigureNew, 100);
            }
            let ctrl = bp.pin_controller.as_ref().unwrap();
            let challenge = ctrl.mandatory_challenge();
            assert_eq!(challenge.is_some(), prior_login_challenge);
            let modal = bp.pin_modal.as_mut().unwrap();
            assert!(modal.push_digit(2, ctrl, 100)); // synthetic entry
            assert_eq!(modal.entered_len(), 1);
            modal.feed_presses(&[(Press::A, false)], 20);
            bp.queued.push(Press::A);
            bp.pointer_hint = Some(Press::A);
            bp.focus.current = Some(egui::Id::new("old synthetic opener"));
            bp.focus.by_pointer = true;
            bp.pin_input_boundary = false;

            assert!(!bp.on_wake_from_sleep(101));
            let ctrl = bp.pin_controller.as_ref().unwrap();
            assert_eq!(ctrl.mandatory_challenge(), challenge);
            assert_eq!(ctrl.failed_attempts(), 0);
            let modal = bp.pin_modal.as_ref().unwrap();
            assert_eq!(modal.mandatory_challenge(), challenge);
            assert_eq!(modal.entered_len(), 0);
            assert_eq!(modal.focused_cell(), KeypadCell::Digit(1));
            assert!(bp.queued.is_empty() && bp.pointer_hint.is_none() && bp.pin_input_boundary);
            assert!(bp.focus.current.is_none() && !bp.focus.by_pointer);
        }
    }

    #[test]
    fn on_wake_from_sleep_resets_prepare_flag_and_enforces_lock_policy() {
        use system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};

        let mut bp = BigPicture::default();
        let code = PinCode::from_digits("1234").expect("valid pin");
        let policy = LockScreenPolicy {
            lock_on_wake: true,
            ..LockScreenPolicy::default()
        };
        let rec = PinLockRecord::with_salt(&code, "abcdef0123456789", policy);
        bp.pin_controller = Some(PinLockController::from_record(rec));
        bp.pin_session_scope = system::family_pin::PinSessionScope::new(Some(101), 1);

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            bp.saw_prepare_for_sleep = true;
        }
        assert!(bp.on_wake_from_sleep(100));
        assert!(bp.pin_modal_open());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert!(
            !bp.saw_prepare_for_sleep,
            "on_wake_from_sleep must clear saw_prepare_for_sleep so poll_resume_pin_lock never double-fires"
        );
    }

    #[test]
    fn p1_02_pad_activity_trigger_ignores_neutral_and_release_events() {
        let neutral = [client::TouchpadFinger::default(); 2];
        let touched = [
            client::TouchpadFinger {
                down: true,
                click: false,
                x: 0.5,
                y: 0.5,
            },
            client::TouchpadFinger::default(),
        ];
        let clicked = [
            client::TouchpadFinger::default(),
            client::TouchpadFinger {
                down: false,
                click: true,
                x: 0.0,
                y: 0.0,
            },
        ];

        assert!(super::pad_event_counts_as_user_activity(&PadEvent::Press(
            Press::Move(super::focus::Dir::Down),
        )));
        assert!(super::pad_event_counts_as_user_activity(&PadEvent::ConfirmDown(
            true,
            Some(std::time::Instant::now()),
            std::time::Instant::now(),
        )));
        assert!(super::pad_event_counts_as_user_activity(&PadEvent::GuideChordSheet(true)));
        assert!(super::pad_event_counts_as_user_activity(&PadEvent::Touchpads(touched)));
        assert!(super::pad_event_counts_as_user_activity(&PadEvent::Touchpads(clicked)));

        // Neutral touchpads, button release, connection updates, and touchpad cancels must NOT reset idle.
        assert!(!super::pad_event_counts_as_user_activity(&PadEvent::Touchpads(neutral)));
        assert!(!super::pad_event_counts_as_user_activity(&PadEvent::ConfirmDown(
            false,
            Some(std::time::Instant::now()),
            std::time::Instant::now(),
        )));
        assert!(!super::pad_event_counts_as_user_activity(&PadEvent::ConfirmDown(false, None, std::time::Instant::now())));
        assert!(!super::pad_event_counts_as_user_activity(&PadEvent::GuideChordSheet(false)));
        assert!(!super::pad_event_counts_as_user_activity(&PadEvent::Connected(1)));
        assert!(!super::pad_event_counts_as_user_activity(&PadEvent::CancelTouchpads));
    }

    #[test]
    fn clock_recovery_banner_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
        let theme = ui::Theme::default();
        assert_eq!(
            clock_recovery_banner_colors(true, true, &theme),
            (
                steam_skin::SpPalette::GREYNEUTRAL_6,
                steam_skin::SpPalette::BLUE_8,
                steam_skin::SpPalette::HIGH_EMPHASIS,
                steam_skin::SpPalette::FOCUS_BG,
                steam_skin::SpPalette::FOCUS_INK,
            )
        );
        assert_eq!(
            clock_recovery_banner_colors(true, false, &theme),
            (
                steam_skin::SpPalette::GREYNEUTRAL_6,
                steam_skin::SpPalette::BLUE_8,
                steam_skin::SpPalette::HIGH_EMPHASIS,
                steam_skin::SpPalette::BLUE_8,
                steam_skin::SpPalette::FOCUS_INK,
            )
        );
        assert_eq!(
            clock_recovery_banner_colors(false, true, &theme),
            (
                theme.raised,
                theme.away,
                theme.text,
                steam_skin::SpPalette::FOCUS_BG,
                steam_skin::SpPalette::FOCUS_INK,
            )
        );
        assert_eq!(
            clock_recovery_banner_colors(false, false, &theme),
            (theme.raised, theme.away, theme.text, theme.accent, theme.on_accent)
        );

        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(640.0, 200.0));
            let btn_rect = Rect::from_min_size(pos2(420.0, 48.0), vec2(180.0, 40.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(clock_sync_now_id());
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, clock_sync_now_id(), btn_rect, screen, Place::Bar);
                suppress_clock_sync_ring_if_steam(&mut bp.focus, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &theme, 1.0, if steam_skin { 4.0 } else { 10.0 }, screen);
            });
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }

    #[test]
    fn w32_storage_shortcuts_keep_single_request_and_cancel_conflicts() {
        for edge in [Press::X, Press::Y] {
            let mut p = vec![(edge, true)];
            BigPicture::storage_shortcut_batch(&mut p, true);
            assert_eq!(p, [(edge, true)]);
            BigPicture::storage_shortcut_batch(&mut p, false);
            assert!(p.is_empty());
        }
        for conflicting in [Press::A, Press::B, Press::Move(Dir::Down), Press::Guide, Press::Start] {
            let mut p = vec![(Press::X, true), (conflicting, false)];
            BigPicture::storage_shortcut_batch(&mut p, true);
            assert_eq!(p, [(conflicting, false)]);
        }
        let mut both = vec![(Press::X, true), (Press::Y, false)];
        BigPicture::storage_shortcut_batch(&mut both, true);
        assert!(both.is_empty());
        let mut repeated = vec![(Press::X, true), (Press::X, false)];
        BigPicture::storage_shortcut_batch(&mut repeated, true);
        assert!(repeated.is_empty());
        let mut bp = BigPicture::default();
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.stack.push(Page::Settings);
        bp.preferred = Some(Id::unique(("bp-set-nav", settings::STORAGE)));
        assert!(bp.storage_shortcut_page());
        assert!(!bp.should_route_start_to_page(&Page::Settings));
        bp.preferred = Some(Id::unique(("bp-set-nav", settings::SYSTEM)));
        assert!(!bp.storage_shortcut_page());
        bp.preferred = Some(Id::unique(("bp-set-nav", settings::STORAGE)));
        bp.surface = PictureSurface::Drawer;
        assert!(!bp.storage_shortcut_page());
    }

    #[test]
    fn w32_storage_review_cue_requires_acceptance_and_is_single_per_frame() {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                assert!(!BigPicture::storage_shortcut_cue_once(ctx, false));
                assert!(BigPicture::storage_shortcut_cue_once(ctx, true));
                assert!(!BigPicture::storage_shortcut_cue_once(ctx, true));
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn press_start_routes_to_page_only_on_steam_non_ingame_home_library_and_game() {
        let mut bp = BigPicture::default();
        // AuroraDefault: Press::Start always opens Left Main Menu (never routed to page).
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
        assert!(!bp.should_route_start_to_page(&Page::Tab(Tab::Library)));
        assert!(!bp.should_route_start_to_page(&Page::Game(570)));
        assert!(!bp.should_route_start_to_page(&Page::Tab(Tab::Home)));
        assert!(!bp.should_route_start_to_page(&Page::Tab(Tab::Downloads)));
        assert!(!bp.should_route_start_to_page(&Page::HiddenGames(42)));

        // SteamGameMode non-ingame: Home, Library and Game route Start to the page.
        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        assert!(bp.should_route_start_to_page(&Page::Tab(Tab::Library)));
        assert!(bp.should_route_start_to_page(&Page::Game(570)));
        assert!(bp.should_route_start_to_page(&Page::Tab(Tab::Home)));
        assert!(bp.should_route_start_to_page(&Page::Tab(Tab::Downloads)));
        assert!(bp.should_route_start_to_page(&Page::HiddenGames(42)));
        assert_eq!(BigPicture::footer_bindings(&Page::HiddenGames(42)), &[(egui::Key::F9, Press::Start)]);
        // Other pages still open Left Main Menu.
        assert!(!bp.should_route_start_to_page(&Page::Settings));
        assert!(!bp.should_route_start_to_page(&Page::GameManage(570)));

        // When an M3 overlay or Main Menu is open, Press::Start never leaks to background page.
        bp.open_game_gear_menu(570, 1.0);
        assert!(!bp.should_route_start_to_page(&Page::Game(570)));
        bp.close_game_gear_menu();
        assert!(bp.should_route_start_to_page(&Page::Game(570)));

        // In-game drawer: Press::Start stays mapped to Menu.
        bp.surface = PictureSurface::Drawer;
        assert!(!bp.should_route_start_to_page(&Page::Tab(Tab::Home)));
        assert!(!bp.should_route_start_to_page(&Page::Tab(Tab::Downloads)));
        assert!(!bp.should_route_start_to_page(&Page::Tab(Tab::Library)));
        assert!(!bp.should_route_start_to_page(&Page::Game(570)));
        assert!(!bp.should_route_start_to_page(&Page::HiddenGames(42)));
    }

    #[test]
    fn w34_hidden_card_batch_preserves_filter_sort_and_back() {
        for edge in [Press::A, Press::Start] {
            let mut single = vec![(edge, false)];
            hidden_card_input_batch(&mut single);
            assert_eq!(single, vec![(edge, false)]);
            assert!(!reader_drawer_opening_batch(&mut single, true, false));
            for other in [Press::X, Press::Y, Press::Move(Dir::Down), Press::B, Press::Guide, Press::QuickAccess] {
                let mut mixed = vec![(edge, false), (other, false)];
                hidden_card_input_batch(&mut mixed);
                assert_eq!(mixed, vec![(other, false)]);
            }
            let mut repeated = vec![(edge, false), (edge, true)];
            hidden_card_input_batch(&mut repeated);
            assert!(repeated.is_empty());
        }
    }

    #[test]
    fn chrome_home_back_restores_live_first_item_and_scroll_only_on_steam() {
        for skin in steam_skin_switch::ActiveSkin::ALL {
            let mut bp = BigPicture::default();
            bp.skin.set_skin(skin);
            bp.tab = Tab::Home;
            bp.stack.clear();
            let first = Id::unique("first-painted");
            let other = Id::unique("later-painted");
            bp.steam_home_navigation.first_focus = Some(first);
            bp.focus.current = Some(other);
            bp.scroller("page").pos = 73.0;
            bp.scroller("steam-home-carousel").target = 140.0;
            let steam = skin.is_steam_game_mode();
            assert_eq!(bp.consume_steam_home_back(), steam);
            assert_eq!(bp.focus.current, Some(if steam { first } else { other }));
            assert_eq!(bp.scroller("page").pos, if steam { 0.0 } else { 73.0 });
            assert_eq!(bp.scroller("steam-home-carousel").target, if steam { 0.0 } else { 140.0 });
        }
    }

    #[test]
    fn w108_library_sort_y_is_exclusive_and_never_opens_a_sort_dialog_in_aurora_default() {
        use focus_arbitrator::ForegroundLayer;
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.stack.clear();
        let page = Page::Tab(Tab::Library);
        let source = Id::unique(("bp-lib", 570u32));
        let sort = [(Press::Y, false)];
        bp.focus.current = Some(source);
        bp.library_sort = LibrarySort::Playtime;

        bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
        assert!(!bp.consume_library_sort_open(&page, &sort, 1.0));
        assert!(bp.library_filter_drawer.is_none());

        bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
        assert!(!bp.consume_library_sort_open(&Page::Game(570), &sort, 2.0));
        assert!(!bp.consume_library_sort_open(&page, &[sort[0], (Press::Guide, false)], 2.0));
        bp.library_search_open = true;
        assert!(!bp.consume_library_sort_open(&page, &sort, 2.0));
        bp.library_search_open = false;
        bp.toggle_library_filter_drawer(2.0);
        assert!(!bp.consume_library_sort_open(&page, &sort, 3.0));
        assert!(!bp.library_filter_drawer.as_ref().unwrap().is_sort_menu());
        bp.close_library_filter_drawer();

        assert!(!bp.consume_library_sort_open(&page, &[(Press::Start, false)], 4.0));
        assert!(bp.consume_library_sort_open(&page, &sort, 4.0));
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::ModalDialog);
        assert_eq!(bp.focus.current, Some(source));
        assert_eq!(bp.library_sort, LibrarySort::Playtime);
        assert!(bp.library_filter_drawer.as_mut().unwrap().handle_press(Press::Y, 4.1));
        bp.close_library_filter_drawer();
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::LauncherBase);
        assert_eq!(bp.focus.current, Some(source));
        assert_eq!(bp.library_sort, LibrarySort::Playtime);
    }

    #[test]
    fn m3_overlays_synchronize_focus_arbitrator_without_focus_escape() {
        use focus_arbitrator::ForegroundLayer;

        let mut bp = BigPicture::default();
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::LauncherBase);

        // 1. Open & close Game Gear Menu.
        bp.open_game_gear_menu(570, 10.0);
        assert!(bp.game_gear_menu.is_some());
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::ModalDialog);
        bp.close_game_gear_menu();
        assert!(bp.game_gear_menu.is_none());
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::LauncherBase);

        // 2. Toggle Library Filter Drawer on & off.
        bp.toggle_library_filter_drawer(20.0);
        assert!(bp.library_filter_drawer.is_some());
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::ModalDialog);
        bp.toggle_library_filter_drawer(21.0);
        assert!(bp.library_filter_drawer.is_none());
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::LauncherBase);

        // 3. Opening Left Main Menu closes any open M3 overlay cleanly without leaking ModalDialog.
        bp.open_game_gear_menu(570, 30.0);
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::ModalDialog);
        bp.open_menu(31.0);
        assert!(bp.game_gear_menu.is_none());
        assert!(bp.library_filter_drawer.is_none());
        assert_eq!(bp.focus_arbitrator.active_layer(), ForegroundLayer::LeftSteamMenu);
    }
}

fn qa_reveal_may_snap_to_top(target: f32, top: f32, row_height: f32, view_height: f32, scale: f32) -> bool {
    target < 0.35 * view_height && top + row_height + 24.0 * scale <= view_height
}

// Only the Downloads painter supplies these anonymous, observed group counts.
// No report outside an admitted visible draw; absence is not an idle queue.
pub(super) fn qa_downloads_observed(
    active: bool, upcoming: usize, scheduled: usize, unscheduled: usize,
    completed: usize, skip_policies: usize, has_warning: bool, paused: bool,
) {
    qa_state::record_downloads(active, upcoming, scheduled, unscheduled, completed, skip_policies, has_warning, paused);
}

pub(crate) fn qa_state_sync_running_game(state: &client::State, ctx: &egui::Context) {
    qa_state::sync_game(state, ctx);
}

#[cfg(test)]
mod w28_reveal_tests {
    use super::qa_reveal_may_snap_to_top as snap;
    #[test]
    fn near_top_snap_keeps_all_of_the_focus_above_footer() {
        assert!(snap(40., 100., 64., 600., 1.));
        assert!(snap(40., 512., 64., 600., 1.));
        assert!(!snap(40., 513., 64., 600., 1.));
        assert!(!snap(40., 512., 64., 600., 1.5));
        assert!(!snap(211., 10., 64., 600., 1.));
    }
}

// The launch-failure modal paints *after* BigPicture's normal QA capture.
pub(crate) fn record_launch_failure_focus(app: &SteamApp, ui: &egui::Ui, response: &egui::Response, retry: bool) {
    qa_state::record_failure(app, ui, response, retry);
}

mod qa_state {
    // Self-contained filesystem policy shared by the writer and the synthetic tests.
    mod qa_io {
        use std::{ffi::OsStr, fs, io::{self, Write}, path::{Component, Path, PathBuf}};
        fn reject() -> io::Error { io::Error::new(io::ErrorKind::PermissionDenied, "invalid QA state target") }
        fn linked(m: &fs::Metadata) -> bool {
            #[cfg(windows)] {
                use std::os::windows::fs::MetadataExt;
                if m.file_attributes() & 0x400 != 0 { return true; }
            }
            m.file_type().is_symlink()
        }
        fn plain_chain(parent: &Path) -> bool {
            parent.ancestors().all(|p| fs::symlink_metadata(p).is_ok_and(|m| !linked(&m) && m.is_dir()))
        }
        fn plain_target(path: &Path) -> bool {
            match fs::symlink_metadata(path) {
                Ok(m) => !linked(&m) && m.is_file(),
                Err(e) => e.kind() == io::ErrorKind::NotFound,
            }
        }
        #[cfg(target_os = "linux")]
        fn linux_root(path: &Path, runtime: Option<&Path>) -> bool {
            use std::os::unix::fs::MetadataExt;
            if ["/etc","/var","/home","/usr","/run/vela-npu","/root","/dev","/sys","/proc"]
                .iter().any(|deny| path.starts_with(deny)) { return false; }
            // A writable unowned parent could exchange the staging entry between close and rename.
            // The sticky system /tmp itself is safe; below it use only trusted, non-writable ancestry.
            let uid=unsafe{libc::geteuid()};
            if path.ancestors().any(|p|!fs::symlink_metadata(p).is_ok_and(|m|
                (m.uid()==0 || m.uid()==uid) && (m.mode() & 0o022 == 0 ||
                 (p==Path::new("/tmp") && m.uid()==0 && m.mode() & 0o1000 != 0)))) {return false;}
            if path.starts_with("/tmp") { return true; }
            runtime.filter(|root| root.is_absolute() && root.parent().is_some() && plain_chain(root))
                .and_then(|root| Some((root.canonicalize().ok()?, fs::symlink_metadata(root).ok()?)))
                .is_some_and(|(root, meta)| path.starts_with(root) && meta.mode() & 0o077 == 0 &&
                    meta.uid() == unsafe { libc::geteuid() })
        }
        pub(super) fn validate(path: &Path) -> Option<PathBuf> {
            if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) ||
                path.extension() != Some(OsStr::new("json")) { return None; }
            let name=path.file_name()?.to_str()?;
            if name.len()>200 || name.contains([':', '\\', '/', '\0']) || name.chars().any(char::is_control) { return None; }
            #[cfg(windows)] {
                // Reject alternate streams, DOS aliases and device namespaces.
                let stem=name.split('.').next()?.trim_end().to_ascii_uppercase();
                if ["CON","NUL","PRN","AUX","CLOCK$","CONIN$","CONOUT$"].contains(&stem.as_str()) ||
                    (["COM","LPT"].iter().any(|p| stem.starts_with(p)) &&
                     stem[3..].chars().any(|c| c.is_numeric())) { return None; }
            }
            let parent=path.parent()?;
            if !plain_chain(parent) || !plain_target(path) { return None; }
            let canonical=parent.canonicalize().ok()?;
            #[cfg(target_os = "linux")]
            let allowed=linux_root(&canonical, std::env::var_os("XDG_RUNTIME_DIR").as_deref().map(Path::new));
            #[cfg(windows)]
            let allowed=std::env::temp_dir().canonicalize().is_ok_and(|tmp| canonical.starts_with(tmp));
            #[cfg(not(any(target_os = "linux", windows)))]
            let allowed=false;
            if !allowed {return None;}
            Some(canonical.join(name))
        }
        #[cfg(target_os = "linux")]
        fn pin(parent: &Path) -> io::Result<fs::File> {
            use std::{ffi::CString, os::{fd::{AsRawFd,FromRawFd},unix::ffi::OsStrExt}};
            let mut dir=fs::File::open("/")?;
            for component in parent.components() {
                let Component::Normal(name)=component else {
                    if component==Component::RootDir {continue;} return Err(reject());
                };
                let name=CString::new(name.as_bytes()).map_err(|_|reject())?;
                let fd=unsafe{libc::openat(dir.as_raw_fd(),name.as_ptr(),libc::O_RDONLY|libc::O_CLOEXEC|libc::O_DIRECTORY|libc::O_NOFOLLOW)};
                if fd<0 {return Err(io::Error::last_os_error());}
                dir=unsafe{fs::File::from_raw_fd(fd)};
            }
            Ok(dir)
        }
        fn replace(path: &Path, bytes: &[u8], commit: impl FnOnce(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
            let target=validate(path).ok_or_else(reject)?;
            let parent=target.parent().ok_or_else(reject)?;
            let name=target.file_name().and_then(OsStr::to_str).ok_or_else(reject)?;
            #[cfg(target_os = "linux")]
            let _pinned=pin(parent)?;
            #[cfg(target_os = "linux")]
            let anchor={ use std::os::fd::AsRawFd; PathBuf::from(format!("/proc/self/fd/{}",_pinned.as_raw_fd())) };
            #[cfg(not(target_os = "linux"))]
            let anchor=parent.to_path_buf();
            let dst=anchor.join(name);
            let tmp=anchor.join(format!(".{name}.tmp.{}", std::process::id()));
            let mut opts=fs::OpenOptions::new(); opts.write(true).create_new(true);
            #[cfg(target_os = "linux")] {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600).custom_flags(libc::O_NOFOLLOW|libc::O_CLOEXEC);
            }
            let mut file=opts.open(&tmp)?; // Never truncate/remove a pre-existing temporary.
            let result=(|| {
                file.write_all(bytes)?;
                file.sync_all()?;
                drop(file);
                if validate(path).as_ref()!=Some(&target) || !plain_target(&dst) { return Err(reject()); }
                #[cfg(target_os = "linux")] {
                    use std::os::unix::fs::MetadataExt;
                    let a=_pinned.metadata()?;let b=fs::symlink_metadata(parent)?;
                    if a.dev()!=b.dev() || a.ino()!=b.ino() { return Err(reject()); }
                }
                commit(&tmp, &dst)
            })();
            if result.is_err() {let _=fs::remove_file(&tmp);}
            result
        }
        pub(super) fn write_changed_guarded(path: &Path, json: String, last_json: &mut Option<String>,
            commit: impl FnOnce(&Path, &Path) -> io::Result<()>) -> io::Result<bool> {
            if last_json.as_ref()==Some(&json) {return Ok(false);}
            replace(path, json.as_bytes(), commit)?;
            *last_json=Some(json);
            Ok(true)
        }

        #[cfg(test)]
        pub(super) fn write_changed(path: &Path, json: String, last_json: &mut Option<String>) -> io::Result<bool> {
            write_changed_guarded(path, json, last_json, |tmp, dst| fs::rename(tmp, dst))
        }
        #[cfg(test)]
        mod tests {
            use super::*;
            struct Sandbox(PathBuf);
            impl Sandbox {
                fn new()->Self {
                    static N:std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
                    let n=N.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                    let p=std::env::temp_dir().join(format!("aurora-qa-test-{}-{n}",std::process::id()));
                    fs::create_dir(&p).unwrap();Self(p)
                }
            }
            impl Drop for Sandbox {fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
            #[test] fn only_absolute_json_in_scoped_directory() {
                let d=Sandbox::new();let p=d.0.join("state.json");
                assert!(validate(&p).is_some());
                assert!(validate(Path::new("state.json")).is_none());
                assert!(validate(&d.0.join("..").join("elsewhere.json")).is_none());
                assert!(validate(&p.with_extension("vdf")).is_none());
                assert!(validate(&d.0.join("private:stream.json")).is_none());
                assert!(validate(&d.0.join("missing").join("qa.json")).is_none());
                for forbidden in ["/etc/a.json","/var/a.json","/home/a.json","/usr/a.json","/run/vela-npu/a.json"] {
                    assert!(validate(Path::new(forbidden)).is_none());
                }
            }
            #[test] fn only_replace_on_change_and_preserve_existing_temporary() {
                let d=Sandbox::new();let p=d.0.join("qa.json");let mut last=None;
                assert!(write_changed(&p,"one".into(),&mut last).unwrap());
                let temp=d.0.join(format!(".qa.json.tmp.{}",std::process::id()));
                fs::write(&temp,"untouched").unwrap();
                assert!(!write_changed(&p,"one".into(),&mut last).unwrap());
                assert!(write_changed(&p,"two".into(),&mut last).is_err());
                assert_eq!(fs::read_to_string(&temp).unwrap(),"untouched");
                assert_eq!(fs::read_to_string(&p).unwrap(),"one");
                assert_eq!(last.as_deref(),Some("one"));
                fs::remove_file(&temp).unwrap();
                assert!(write_changed(&p,"two".into(),&mut last).unwrap());
                assert_eq!(fs::read_to_string(&p).unwrap(),"two");assert!(!temp.exists());
            }
            #[test]
            fn concurrent_reader_observes_only_complete_json() {
                use std::sync::atomic::{AtomicBool, Ordering};
                let d = Sandbox::new();
                let p = d.0.join("qa.json");
                let first = serde_json::json!({"screen": "InGameQam", "focused_label": "A".repeat(4096)}).to_string();
                let second = serde_json::json!({"screen": "InGameQam", "focused_label": "B".repeat(4096)}).to_string();
                let mut last = None;
                write_changed(&p, first.clone(), &mut last).unwrap();
                let done = AtomicBool::new(false);
                let ready = std::sync::Barrier::new(2);
                std::thread::scope(|scope| {
                    let reader = scope.spawn(|| {
                        ready.wait();
                        loop {
                            let got = fs::read_to_string(&p).unwrap();
                            assert!(got == first || got == second);
                            if done.load(Ordering::Acquire) { break; }
                        }
                    });
                    ready.wait();
                    let result = (0..24).try_for_each(|i| {
                        let json = if i % 2 == 0 { &second } else { &first };
                        write_changed(&p, json.clone(), &mut last).map(|_| ())
                    });
                    done.store(true, Ordering::Release);
                    result.unwrap();
                    reader.join().unwrap();
                });
            }

            #[cfg(windows)]
            #[test] fn rejects_junction_parent_and_preserves_locked_target() {
                use std::os::windows::fs::OpenOptionsExt;
                let d=Sandbox::new();let target=d.0.join("actual");fs::create_dir(&target).unwrap();
                // Constant arguments in a private synthetic directory: no user paths or mount setup.
                let j=std::process::Command::new("cmd.exe").args(["/d","/c","mklink /J junction actual"])
                    .current_dir(&d.0).output().unwrap();
                assert!(j.status.success());let link=d.0.join("junction");
                assert!(validate(&link.join("qa.json")).is_none());fs::remove_dir(link).unwrap();
                let p=target.join("qa.json");write_changed(&p,"old".into(),&mut None).unwrap();
                let guard=fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
                assert!(write_changed(&p,"new".into(),&mut None).is_err());drop(guard);
                assert_eq!(fs::read_to_string(&p).unwrap(),"old");
                assert!(!target.join(format!(".qa.json.tmp.{}",std::process::id())).exists());
            }
            #[cfg(target_os="linux")]
            #[test] fn rejects_links_and_exports_owner_only() {
                use std::os::unix::fs::{symlink,MetadataExt};
                let d=Sandbox::new();let p=d.0.join("qa.json");let link=d.0.join("linked");
                symlink(&d.0,&link).unwrap();assert!(validate(&link.join("qa.json")).is_none());
                symlink(d.0.join("not-there"),&p).unwrap();assert!(validate(&p).is_none());
                fs::remove_file(&p).unwrap();write_changed(&p,"{}".into(),&mut None).unwrap();
                assert_eq!(fs::metadata(p).unwrap().mode()&0o777,0o600);
            }
        }
    }
    mod qa_text {
        // Never turn user input, credentials, codes, paths or account identifiers into a QA label.
        pub(super) fn label(raw: &str, limit: usize) -> Option<String> {
            if raw.len()>2048 {return None;}
            let cleaned:String=raw.chars().filter(|c| !c.is_control() && !matches!(c,'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')).collect();
            let s=cleaned.trim();
            if s.is_empty() || s.contains(['@','\\','/','=', '\u{2022}','\u{2023}']) {return None;}
            let low=s.to_lowercase();
            if ["password","passcode","passwd","activation","activate a product","product key","redeem code","steam guard",
                "authorization","bearer ","private key","secret","token","username","email","sign in","login","密码","密碼","口令","激活","啟用碼","激活码","验证码","驗證碼","暗証","パスワード","認証コード","비밀번호","인증 코드"].iter().any(|w| low.contains(*w)) ||
                low.split(|c:char|!c.is_alphanumeric()).any(|word|matches!(word,"pin"|"otp"|"2fa"|"totp"|"auth")) {return None;}
            if s.split(|c:char|!c.is_ascii_digit()).any(|d|d.len()>=4) ||
                s.split(|c:char| !c.is_ascii_alphanumeric()).any(|w|w.len()>=16 && w.bytes().any(|b|b.is_ascii_digit())) ||
                s.split_whitespace().any(|w|w.split('-').filter(|p|p.len()>=4 && p.chars().all(|c|c.is_ascii_alphanumeric())).count()>=3) {return None;}
            Some(s.chars().take(limit).collect())
        }
        #[cfg(test)] mod tests {
            use super::*;
            #[test] fn secrets_and_codes_are_never_labels(){
                for bad in ["PIN","password entry","Activation code","激活码","A@B.invalid","Secret","ABCD-EFGH-IJKL","4321","/private/file","password\u{200b}"]{
                    assert_eq!(label(bad,120),None,"{bad}");
                }
            }
            #[test] fn sanitizes_controls_and_limits_unicode_scalars(){
                assert_eq!(label(" \nPlay\u{202e}\t ",120).as_deref(),Some("Play"));
                assert_eq!(label(&"画".repeat(200),120).unwrap().chars().count(),120);
                assert_eq!(label(&"画".repeat(200),64).unwrap().chars().count(),64);
            }
        }
    }
    // END QA PURE
    use super::{BigPicture, Page, SteamApp, Tab, paint, settings};
    use std::{path::PathBuf, sync::{OnceLock, mpsc::{self, SyncSender}}};
    use serde::Serialize;

    static REQUEST: OnceLock<Option<PathBuf>> = OnceLock::new();
    static TARGET: OnceLock<Option<PathBuf>> = OnceLock::new();
    // A bounded coalescing mailbox: signals may merge, the most recently
    // submitted snapshot (including game-only updates) must never be dropped.
    static WRITER: OnceLock<Option<SyncSender<()>>> = OnceLock::new();
    static LATEST: std::sync::Mutex<Latest> =
        std::sync::Mutex::new(Latest { root: None, layer: None });

    // Kept internally only; account identity must never enter the JSON.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) struct LayerEpoch(model::SteamId, bool, u64);

    impl LayerEpoch {
        pub(super) fn of(state: &client::State) -> Self {
            Self(state.steam_id, state.phase == client::state::Phase::LoggedIn, state.playing_revision)
        }
    }

    pub(super) struct LayerFrame {
        epoch: LayerEpoch,
        snapshot: Snapshot,
    }

    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    impl LayerFrame {
        pub(super) fn keyboard_focus_for_test(self) -> (Option<String>, Option<String>) {
            (self.snapshot.focused_id, self.snapshot.focused_label)
        }
    }

    struct LayerSnapshot {
        token: u64,
        frame: LayerFrame,
    }

    #[derive(Default)]
    struct Latest {
        root: Option<Snapshot>,
        layer: Option<LayerSnapshot>,
    }

    impl Latest {
        fn visible(&self) -> Option<&Snapshot> {
            self.layer.as_ref().map(|s| &s.frame.snapshot).or(self.root.as_ref())
        }

        fn retire_downloads(&mut self) {
            if let Some(root) = &mut self.root {
                root.downloads_state = None;
                root.native_visit = None;
            }
        }

        fn downloads_current(&self, expected: Option<DownloadsReport>) -> bool {
            self.visible().is_some_and(|s| s.downloads_state == expected)
        }
        fn native_visit_current(&self, expected: Option<NativeVisitReport>) -> bool {
            self.visible().is_some_and(|s| s.native_visit == expected)
        }

        fn update_root(&mut self, mut snapshot: Snapshot, epoch: Option<LayerEpoch>) {
            self.retire_stale_layer(epoch);
            // A layer may own presentation even while the root is rendering.
            if self.layer.is_some() { snapshot.downloads_state = None; snapshot.native_visit = None; }
            self.root = Some(snapshot);
        }

        fn game_changed(&mut self, epoch: LayerEpoch, running_game: Option<Game>) {
            self.retire_stale_layer(Some(epoch));
            // Game/account events are not a Downloads paint receipt.
            self.retire_downloads();
            update_running(&mut self.root, running_game);
        }

        fn retire_stale_layer(&mut self, epoch: Option<LayerEpoch>) {
            if let Some(token) = self.layer.as_ref()
                .filter(|s| Some(s.frame.epoch) != epoch).map(|s| s.token)
            {
                self.remove_layer(token);
            }
        }

        fn remove_layer(&mut self, token: u64) -> bool {
            if !self.layer.as_ref().is_some_and(|s| s.token == token) { return false; }
            self.layer = None;
            self.retire_downloads();
            true
        }

        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        fn show_layer(&mut self, token: u64, mut frame: LayerFrame) {
            self.retire_downloads();
            frame.snapshot.downloads_state = None;
            frame.snapshot.native_visit = None;
            // If the launcher has never painted, retain only the known game
            // as a fallback when the drawer leaves. Never copy its QAM focus.
            if self.root.is_none() {
                update_running(&mut self.root, frame.snapshot.running_game.clone());
            }
            self.layer = Some(LayerSnapshot { token, frame });
        }
    }
    fn requested() -> Option<&'static PathBuf> {
        REQUEST.get_or_init(|| std::env::var_os("AURORA_QA_STATE_FILE").filter(|p| !p.is_empty()).map(PathBuf::from)).as_ref()
    }
    pub(in crate::bigpicture) fn qa_state_target() -> Option<&'static PathBuf> {
        TARGET.get_or_init(|| qa_io::validate(requested()?)).as_ref()
    }
    // No disk access, channel, allocation or repaint on the normal (unset) frame path.
    fn writer(ctx: &egui::Context) -> Option<&'static SyncSender<()>> {
        requested()?;
        if TARGET.get().is_some_and(Option::is_none) { return None; }
        WRITER.get_or_init(|| {
            let (tx,rx)=mpsc::sync_channel::<()>(1);
            let ctx=ctx.clone();
            std::thread::Builder::new().name("bp-qa-state".into()).spawn(move || {
                let Some(path)=qa_state_target() else {return;};
                ctx.request_repaint();
                let mut last_json=None;
                while rx.recv().is_ok() {
                    let latest = LATEST.lock().ok().and_then(|s| s.visible().cloned());
                    if let Some(current) = latest
                        && let Ok(json) = serde_json::to_string(&current) {
                        // Prepare/sync the temporary file asynchronously. Recheck
                        // the anonymous report under the mailbox lock only at
                        // rename, so a retired report cannot be published late.
                        let expected = current.downloads_state;
                        let expected_visit = current.native_visit;
                        let _ = qa_io::write_changed_guarded(path, json, &mut last_json, |tmp, dst| {
                            let latest = LATEST.lock().map_err(|_| std::io::ErrorKind::Interrupted)?;
                            if !latest.downloads_current(expected) || !latest.native_visit_current(expected_visit) {
                                return Err(std::io::ErrorKind::Interrupted.into());
                            }
                            std::fs::rename(tmp, dst)
                        });
                    }
                }
            }).ok()?;
            Some(tx)
        }).as_ref()
    }
    pub(super) fn ui_enabled(ctx: &egui::Context) -> bool {
        writer(ctx).is_some() && TARGET.get().is_some_and(Option::is_some)
    }
    fn submit(snapshot: Snapshot, epoch: Option<LayerEpoch>, ctx: &egui::Context) {
        if let Some(writer) = writer(ctx) && let Ok(mut latest) = LATEST.lock() {
            latest.update_root(snapshot, epoch);
            let _ = writer.try_send(());
        }
    }
    fn game(state: &client::State) -> Option<Game> {
        state.playing.map(|app_id| Game { app_id, name: (app_id > 0 && app_id < 0x8000_0000)
            .then(|| state.app_name(app_id)).flatten().and_then(|name| qa_text::label(name,120))
            .unwrap_or_else(|| "Game".to_owned()) })
    }
    fn update_running(latest: &mut Option<Snapshot>, running_game: Option<Game>) {
        // Before the first paint, no UI is known. In particular, do not fabricate focus or a page.
        let s = latest.get_or_insert_with(|| Snapshot { native_visit: None, render_readback: None, osk_trigger: None, cover_paint: None, search: SearchReport::default(), downloads_state: None, screen: "Unknown", tab: None, focused_id: None,
            focused_label: None, modal: None, online: false, osk_language: None, osk_preedit_len: None,
            decky_plugin: None, running_game: None,
            #[cfg(target_os = "linux")]
            decky_management: None });
        s.running_game = running_game;
        // A game-only update is not a freshly rendered scale receipt.
        s.render_readback = None;
        s.native_visit = None;
    }
    pub(super) fn sync_game(state: &client::State, ctx: &egui::Context) {
        // Disabled => no queue, snapshot, title lookup, allocation, disk access or repaint.
        let Some(writer) = writer(ctx) else { return; };
        if let Ok(mut latest) = LATEST.lock() {
            latest.game_changed(LayerEpoch::of(state), game(state));
            // Full means a signal is already queued; it will read the newest data.
            let _ = writer.try_send(());
        }
    }
    #[derive(Clone, Serialize)]
    struct Game {app_id:u32,name:String}
    // Only the fixed stage and optional count cross the QA boundary. There is
    // no free-form text or request/owner/locale/error information to serialize.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(in crate::bigpicture) enum SearchStoreStage { Debounce, LocaleWait, Loading, Ready, Failed, Unavailable }

    impl SearchStoreStage {
        pub(in crate::bigpicture) fn from_response<T, E>(locale: bool, result: Option<&Result<T, E>>) -> Self {
            match result {
                Some(Ok(_)) => Self::Ready,
                Some(Err(_)) => Self::Failed,
                None if locale => Self::Loading,
                None => Self::LocaleWait,
            }
        }
    }

    #[derive(Clone, Copy, Default, Serialize)]
    struct SearchReport {
        search_store_state: Option<SearchStoreStage>,
        search_store_total: Option<usize>,
    }

    // This identity is never serialized or logged. Two edits in the same egui
    // frame can share a timestamp (e.g. input and a later OSK edit). Compare
    // their private in-process query identity as well before exporting a count.
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct SearchStamp { page: u64, edit: u64, query: u64 }
    impl SearchStamp {
        fn of(bp: &BigPicture) -> Self {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bp.query.trim().hash(&mut h);
            Self { page: bp.page_since.to_bits(), edit: bp.query_changed.to_bits(), query: h.finish() }
        }
    }
    thread_local! {
        static SEARCH_FRAME_ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static SEARCH_FRAME: std::cell::Cell<Option<(SearchStamp, SearchReport)>> =
            const { std::cell::Cell::new(None) };
    }

    pub(super) fn begin_search_frame(enabled: bool) {
        SEARCH_FRAME_ENABLED.set(enabled);
        SEARCH_FRAME.set(None);
    }
    pub(in crate::bigpicture) fn record_search_store(bp: &BigPicture, stage: SearchStoreStage, total: Option<usize>) {
        if SEARCH_FRAME_ENABLED.get() {
            SEARCH_FRAME.set(Some((SearchStamp::of(bp), SearchReport {
                search_store_state: Some(stage),
                search_store_total: if stage == SearchStoreStage::Ready { total } else { None },
            })));
        }
    }
    fn search_report(bp: &BigPicture, page: &Page, modal: Option<&str>) -> SearchReport {
        if *page != Page::Search || bp.query.trim().is_empty()
            || !matches!(modal, None | Some("osk")) || bp.is_lock_screen_active() {
            return SearchReport::default();
        }
        SEARCH_FRAME.get()
            .filter(|(stamp, _)| *stamp == SearchStamp::of(bp))
            .map(|(_, report)| report).unwrap_or_default()
    }

    #[cfg(test)]
    #[test]
    fn search_store_reports_only_this_frame_no_query_and_no_stale_count() {
        use SearchStoreStage as S;
        assert_eq!(S::from_response::<(), ()>(false, None), S::LocaleWait);
        assert_eq!(S::from_response::<(), ()>(true, None), S::Loading);
        assert_eq!(S::from_response(true, Some(&Ok::<_, ()>(()))), S::Ready);
        assert_eq!(S::from_response(true, Some(&Err::<(), _>("private body"))), S::Failed);
        let mut bp = BigPicture::default();
        bp.query = "private-query".into();
        bp.query_changed = 1.0;
        begin_search_frame(true);
        for (state, wire) in [(S::Debounce, "debounce"), (S::LocaleWait, "locale_wait"),
            (S::Loading, "loading"), (S::Ready, "ready"), (S::Failed, "failed"), (S::Unavailable, "unavailable")] {
            record_search_store(&bp, state, Some(0));
            let value = serde_json::to_value(search_report(&bp, &Page::Search, None)).unwrap();
            assert_eq!(value, serde_json::json!({"search_store_state":wire,
                "search_store_total":if state==S::Ready {Some(0)} else {None}}));
        }
        record_search_store(&bp, S::Ready, None);
        assert_eq!(search_report(&bp, &Page::Search, None).search_store_total, None);
        assert!(search_report(&bp, &Page::Tab(Tab::Library), None).search_store_state.is_none());
        assert!(search_report(&bp, &Page::Search, Some("pin_modal")).search_store_state.is_none());
        bp.query.push('b'); // A late OSK edit can share the same timestamp.
        assert!(search_report(&bp, &Page::Search, None).search_store_state.is_none());
        record_search_store(&bp, S::Ready, Some(5));
        bp.query_changed = 2.0;
        assert!(search_report(&bp, &Page::Search, None).search_store_state.is_none());
        bp.query.clear();
        record_search_store(&bp, S::Ready, Some(7));
        assert!(search_report(&bp, &Page::Search, None).search_store_state.is_none());
        begin_search_frame(false);
        assert!(SEARCH_FRAME.get().is_none());
    }

    // One frame, one actual painter observation. Never synthesize zero from
    // an absent painter, from client state, or from the previous visit.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
    struct DownloadsReport {
        active: bool,
        upcoming: usize,
        scheduled: usize,
        unscheduled: usize,
        completed: usize,
        skip_policies: usize,
        has_warning: bool,
        paused: bool,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct DownloadsStamp(u64, u64);

    impl DownloadsStamp {
        fn of(bp: &BigPicture) -> Self { Self(bp.page_focus_epoch, bp.page_since.to_bits()) }
    }

    thread_local! {
        static DOWNLOADS_ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        static DOWNLOADS_PASS: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        static DOWNLOADS_EXTRA: std::cell::Cell<Option<(u64, DownloadsStamp, model::SteamId, super::qa_download::Sample)>> = const { std::cell::Cell::new(None) };
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        static DOWNLOADS_SEQUENCE: std::cell::RefCell<super::qa_download::Continuity> = Default::default();
        static DOWNLOADS_DRAW: std::cell::Cell<Option<DownloadsStamp>> = const { std::cell::Cell::new(None) };
        static DOWNLOADS_FRAME: std::cell::Cell<Option<(DownloadsStamp, DownloadsReport)>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn begin_downloads_frame(enabled: bool) {
        DOWNLOADS_ENABLED.set(enabled);
        reset_native_visit_candidate();
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        DOWNLOADS_EXTRA.set(None);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        DOWNLOADS_PASS.set(None);
        DOWNLOADS_DRAW.set(None);
        DOWNLOADS_FRAME.set(None);
    }

    pub(super) fn downloads_frame_enabled() -> bool { DOWNLOADS_ENABLED.get() }

    pub(super) fn retire_downloads_before_frame() {
        // Invalidate any in-flight clone at the start of a new root pass.
        // Normal completion submits the fresh frame; the omitted-launch-modal
        // branch below explicitly wakes the writer even without a root submit.
        if let Ok(mut latest) = LATEST.lock() { latest.retire_downloads(); }
    }

    // A pre-navigation QA witness only. Keep the public snapshot unchanged.
    // Never copy, trim or derive a fingerprint from the global Search buffer.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct SearchOrigin {
        page: &'static str,
        visit: DownloadsStamp,
        query_empty: bool,
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn search_origin(bp: &BigPicture, visible: bool, admitted: bool) -> Option<SearchOrigin> {
        if !admitted || !visible || !bp.active || bp.in_game() || bp.is_lock_screen_active()
            || bp.chat_input_blocked || bp.guide_chord_sheet || bp.osk_open() || !may_capture(bp)
        { return None; }
        let page = bp.page();
        if modal(bp, &page).is_some() { return None; }
        let page = match page {
            Page::Tab(Tab::Home) => "Home",
            Page::Tab(Tab::Downloads) => "Downloads",
            _ => return None,
        };
        Some(SearchOrigin { page, visit: DownloadsStamp::of(bp), query_empty: bp.query.is_empty() })
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn stage_search_origin(ctx: &egui::Context, sample: Option<SearchOrigin>) {
        let key = egui::Id::unique("qa-search-origin-draw");
        let pass = ctx.cumulative_pass_nr();
        let sample = sample.filter(|_| ctx.viewport_id() == egui::ViewportId::ROOT && !ctx.will_discard());
        ctx.data_mut(|d| d.insert_temp(key, sample.map(|s| (pass, s))));
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn finish_search_origin(ctx: &egui::Context, current: Option<SearchOrigin>,
        emit: fn(&egui::Context, u64, SearchOrigin)) {
        let key = egui::Id::unique("qa-search-origin-draw");
        let pass = ctx.cumulative_pass_nr();
        let Some(now) = current else { return };
        let Some((mark, drawn)) = ctx.data_mut(|d|
            d.remove_temp::<Option<(u64, SearchOrigin)>>(key).flatten()) else { return };
        if now != drawn || !matching_downloads_pass(Some(mark), pass,
            ctx.viewport_id() == egui::ViewportId::ROOT, ctx.will_discard()) { return; }
        let pending = key.with("pending");
        let installed = key.with("installed");
        let frame = ctx.cumulative_frame_nr();
        let index = ctx.current_pass_index();
        let install = ctx.data_mut(|d| {
            d.insert_temp(pending, Some((pass, frame, index, now)));
            if d.get_temp::<bool>(installed).unwrap_or(false) { return false; }
            d.insert_temp(installed, true);
            true
        });
        if !install { return; }
        ctx.on_end_pass("qa-search-origin-retained", std::sync::Arc::new(move |ui| {
            let ctx = ui.ctx();
            let row = ctx.data_mut(|d| d.remove_temp::<Option<(u64,u64,usize,SearchOrigin)>>(pending).flatten());
            let Some((mark, frame, index, row)) = row else { return };
            let pass = ctx.cumulative_pass_nr();
            if !matching_downloads_pass(Some(mark), pass, ctx.viewport_id() == egui::ViewportId::ROOT,
                ctx.will_discard()) || frame != ctx.cumulative_frame_nr() || index != ctx.current_pass_index()
                || !super::handoff::focused(ctx) { return; }
            // No repeated events during continuous visible passes. Gaps, visits,
            // page transitions and boolean changes each start a fresh observation.
            let changed = ctx.data_mut(|d| {
                let last = key.with("retained");
                let old = d.get_temp::<(u64, SearchOrigin)>(last);
                d.insert_temp(last, (pass, row));
                !old.is_some_and(|(prev, prior)| prior == row && prev.checked_add(1) == Some(pass))
            });
            if changed { emit(ctx, pass, row); }
        }));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn search_origin_admitted() -> bool {
        client::store::qa_transfers_active()
            && std::env::var_os("AURORA_QA_PRESENT").as_deref() == Some(std::ffi::OsStr::new("1"))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn mark_search_origin(ctx: &egui::Context, bp: &BigPicture, visible: bool) {
        if search_origin_admitted() {
            stage_search_origin(ctx, search_origin(bp, visible, true));
        }
    }

    fn downloads_visible(bp: &BigPicture, page: &Page, modal: Option<&str>) -> bool {
        *page == Page::Tab(Tab::Downloads) && bp.active && !bp.in_game()
            && modal.is_none() && !bp.is_lock_screen_active()
            && !bp.chat_input_blocked && !bp.guide_chord_sheet && !bp.osk_open()
    }

    // Keep this opt-in paint receipt separate from the eight-field QA snapshot.
    // It does not assert that the swap succeeded or the compositor displayed it.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn mark_downloads_pass(ctx: &egui::Context) {
        let admitted = DOWNLOADS_DRAW.get().is_some() && ctx.viewport_id() == egui::ViewportId::ROOT
            && client::store::qa_transfers_active()
            && std::env::var_os("AURORA_QA_PRESENT").as_deref() == Some(std::ffi::OsStr::new("1"));
        DOWNLOADS_PASS.set(admitted.then(|| ctx.cumulative_pass_nr()));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(in crate::bigpicture) fn downloads_pass_marked(ctx: &egui::Context) -> bool {
        DOWNLOADS_PASS.get() == Some(ctx.cumulative_pass_nr())
            && ctx.viewport_id() == egui::ViewportId::ROOT && !ctx.will_discard()
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture) fn stage_downloads_sample(pass: u64, owner: model::SteamId,
        sample: super::qa_download::Sample) {
        DOWNLOADS_EXTRA.set(DOWNLOADS_DRAW.get().map(|stamp| (pass, stamp, owner, sample)));
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn take_downloads_sample(mark: u64, stamp: DownloadsStamp, owner: model::SteamId,
        current: u64, root: bool, discard: bool, visible: bool, isolated_opt_in: bool)
        -> Option<super::qa_download::Sample> {
        let (pass, stamped, who, sample) = DOWNLOADS_EXTRA.take()?;
        if !visible || !isolated_opt_in || stamp != stamped || owner != who || pass != mark
            || !matching_downloads_pass(Some(mark), current, root, discard) { return None; }
        Some(sample)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn matching_downloads_pass(mark: Option<u64>, current: u64, root: bool, discard: bool) -> bool {
        root && !discard && mark == Some(current)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[derive(Clone, Copy)]
    struct DownloadEnd {
        pass: u64, frame: u64, index: usize, visit: DownloadsStamp,
        row: DownloadsReport, sample: Option<super::qa_download::Sample>,
    }

    // Publishing the page precedes other UI and egui's final discard decision.
    // Register only on an admitted isolated QA pass; never use the observer as a swap receipt.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn at_downloads_end(ctx: &egui::Context, row: DownloadEnd,
        kept: fn(&egui::Context, DownloadEnd)) {
        let key = egui::Id::unique("qa-downloads-end-pending");
        let installed = key.with("installed");
        let install = ctx.data_mut(|d| {
            d.insert_temp(key, Some(row));
            if d.get_temp::<bool>(installed).unwrap_or(false) { return false; }
            d.insert_temp(installed, true);
            true
        });
        if install {
            ctx.on_end_pass("qa-downloads-retained", std::sync::Arc::new(move |ui| {
                let ctx = ui.ctx();
                // A nested viewport ending after the page staged its paint invalidates the mark.
                let Some(row) = ctx.data_mut(|d| d.remove_temp::<Option<DownloadEnd>>(key).flatten()) else { return };
                if matching_downloads_pass(Some(row.pass), ctx.cumulative_pass_nr(),
                    ctx.viewport_id() == egui::ViewportId::ROOT, ctx.will_discard())
                    && row.frame == ctx.cumulative_frame_nr() && row.index == ctx.current_pass_index() {
                    kept(ctx, row);
                }
            }));
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn trace_downloads_draw(ctx: &egui::Context, bp: &BigPicture, owner: model::SteamId, observed: Option<DownloadsReport>) {
        let (Some(mark), Some(row)) = (DOWNLOADS_PASS.take(), observed) else { return };
        let current = ctx.cumulative_pass_nr();
        let root = ctx.viewport_id() == egui::ViewportId::ROOT;
        let isolated_opt_in = client::store::qa_transfers_active()
            && std::env::var_os("AURORA_QA_PRESENT").as_deref() == Some(std::ffi::OsStr::new("1"));
        if isolated_opt_in && matching_downloads_pass(Some(mark), current, root, ctx.will_discard()) {
            let visit = DownloadsStamp::of(bp);
            let sample = take_downloads_sample(mark, visit, owner, current, root,
                ctx.will_discard(), true, isolated_opt_in);
            at_downloads_end(ctx, DownloadEnd { pass: mark, frame: ctx.cumulative_frame_nr(),
                index: ctx.current_pass_index(), visit, row, sample }, |_ctx, end| {
                if !client::store::qa_transfers_active()
                    || std::env::var_os("AURORA_QA_PRESENT").as_deref() != Some(std::ffi::OsStr::new("1"))
                    || !LATEST.lock().is_ok_and(|latest| latest.downloads_current(Some(end.row))) { return; }
                // Serialize only numeric/boolean projections and explicit nulls. Assign the
                // anonymous segment only after the retained/root/late-layer checks succeed.
                let evidence = end.sample.and_then(|sample| DOWNLOADS_SEQUENCE.with_borrow_mut(|seq|
                    serde_json::to_string(&seq.retained((end.visit.0,end.visit.1),end.pass,sample)).ok()));
                let row = end.row;
                tracing::info!(target: "aurora::qa_present", egui_pass = end.pass,
                    active = row.active, upcoming = row.upcoming, scheduled = row.scheduled,
                    unscheduled = row.unscheduled, completed = row.completed,
                    skip_policies = row.skip_policies, has_warning = row.has_warning,
                    paused = row.paused, download_evidence = evidence.as_deref(), "qa_downloads_draw_pass");
            });
        }
    }

    pub(super) fn begin_downloads_draw(bp: &BigPicture, visible_body: bool) {
        if !DOWNLOADS_ENABLED.get() { return; }
        DOWNLOADS_FRAME.set(None);
        let page = bp.page();
        DOWNLOADS_DRAW.set((visible_body && downloads_visible(bp, &page, modal(bp, &page)))
            .then(|| DownloadsStamp::of(bp)));
    }

    pub(super) fn record_downloads(
        active: bool, upcoming: usize, scheduled: usize, unscheduled: usize,
        completed: usize, skip_policies: usize, has_warning: bool, paused: bool,
    ) {
        if !DOWNLOADS_ENABLED.get() { return; }
        // Consume admission: duplicate observations cannot stand for a unique paint.
        DOWNLOADS_FRAME.set(DOWNLOADS_DRAW.take().map(|stamp| (stamp, DownloadsReport {
            active, upcoming, scheduled, unscheduled, completed, skip_policies, has_warning, paused,
        })));
    }

    fn downloads_report(bp: &BigPicture, page: &Page, modal: Option<&str>, capture: bool) -> Option<DownloadsReport> {
        let report = DOWNLOADS_FRAME.take();
        DOWNLOADS_DRAW.set(None);
        if !DOWNLOADS_ENABLED.get() || !capture || !downloads_visible(bp, page, modal) {
            return None;
        }
        report.filter(|(stamp, _)| *stamp == DownloadsStamp::of(bp)).map(|(_, counts)| counts)
    }

    #[cfg(test)]
    mod w114_downloads_observation_tests {
        #[test]
        fn w114_downloads_draw_pass_requires_the_original_retained_root() {
            assert!(super::matching_downloads_pass(Some(0), 0, true, false));
            assert!(!super::matching_downloads_pass(None, 0, true, false));
            assert!(!super::matching_downloads_pass(Some(3), 4, true, false));
            assert!(!super::matching_downloads_pass(Some(3), 3, false, false));
            assert!(!super::matching_downloads_pass(Some(3), 3, true, true));
        }

        use super::*;

        const PAGE: Page = Page::Tab(Tab::Downloads);
        const NONEMPTY: DownloadsReport = DownloadsReport {
            active: true, upcoming: 1, scheduled: 2, unscheduled: 3, completed: 4,
            skip_policies: 5, has_warning: true, paused: false,
        };
        const EMPTY: DownloadsReport = DownloadsReport {
            active: false, upcoming: 0, scheduled: 0, unscheduled: 0, completed: 0,
            skip_policies: 0, has_warning: false, paused: false,
        };

        #[test]
        fn w122_query_origin_rejects_foreign_covered_and_unadmitted_pages() {
            let mut bp = bp();
            bp.library_query = "unrelated".into();
            assert!(search_origin(&bp, true, true).unwrap().query_empty);
            bp.query = " ".into();
            assert!(!search_origin(&bp, true, true).unwrap().query_empty);
            bp.query = "private".into();
            assert!(!search_origin(&bp, true, true).unwrap().query_empty);
            assert!(search_origin(&bp, false, true).is_none());
            assert!(search_origin(&bp, true, false).is_none());
            bp.launch_dialog = true;
            assert!(search_origin(&bp, true, true).is_none());
            bp.launch_dialog = false;
            bp.stack.push(Page::Search);
            assert!(search_origin(&bp, true, true).is_none());
            bp.stack.clear();
            bp.tab = Tab::Library;
            assert!(search_origin(&bp, true, true).is_none());
            bp.tab = Tab::Home;
            assert_eq!(search_origin(&bp, true, true).unwrap().page, "Home");
            bp.active = false;
            assert!(search_origin(&bp, true, true).is_none());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            assert!(!search_origin_admitted());
        }

        #[test]
        fn w122_query_origin_keeps_first_visible_pass_and_edges_only() {
            type Events = Vec<(u64, &'static str, bool)>;
            fn emit(ctx: &egui::Context, pass: u64, row: SearchOrigin) {
                ctx.data_mut(|d| d.get_temp_mut_or_default::<Events>(egui::Id::unique("fixture-query"))
                    .push((pass, row.page, row.query_empty)));
            }
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
            let mut bp = bp();
            bp.tab = Tab::Home;
            let run = |bp: &BigPicture, valid: bool, discard: bool| {
                let mut raw = egui::RawInput { focused: true, ..Default::default() };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
                let mut pass = 0;
                ctx.run_ui(raw, |ui| {
                    let ctx = ui.ctx();
                    pass = ctx.cumulative_pass_nr();
                    stage_search_origin(ctx, search_origin(bp, true, true));
                    finish_search_origin(ctx, search_origin(bp, valid, true), emit);
                    if discard && ctx.current_pass_index() == 0 { ctx.request_discard("late cover"); }
                }).textures_delta.clear();
                pass
            };
            let first = run(&bp, true, false);
            run(&bp, true, false);
            bp.query = " ".into();
            let text = run(&bp, true, false);
            bp.query = "private".into();
            run(&bp, true, false);
            bp.tab = Tab::Downloads;
            let page = run(&bp, true, false);
            run(&bp, false, false);
            let fresh = run(&bp, true, false);
            bp.query.clear();
            let kept = run(&bp, true, true);
            assert_eq!(ctx.data(|d| d.get_temp::<Events>(egui::Id::unique("fixture-query"))).unwrap(),
                vec![(first,"Home",true),(text,"Home",false),(page,"Downloads",false),
                    (fresh,"Downloads",false),(kept,"Downloads",true)]);
            assert!(!matching_downloads_pass(Some(kept),kept,false,false));
        }

        #[test]
        fn w122_downloads_end_pass_drops_late_discard_and_never_replays_it() {
            fn kept(ctx: &egui::Context, row: DownloadEnd) {
                ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<u64>>(egui::Id::unique("fixture-kept")).push(row.pass));
            }
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
            let mut marks = Vec::new();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx(); let pass = ctx.cumulative_pass_nr(); marks.push(pass);
                at_downloads_end(ctx, DownloadEnd { pass, frame:ctx.cumulative_frame_nr(),
                    index:ctx.current_pass_index(),visit:DownloadsStamp(1,0),row:EMPTY,sample:None }, kept);
                if ctx.current_pass_index() == 0 { ctx.request_discard("after downloads publication"); }
            });
            out.textures_delta.clear();
            assert_eq!(marks.len(),2);
            assert_eq!(ctx.data(|d| d.get_temp::<Vec<u64>>(egui::Id::unique("fixture-kept"))),Some(vec![marks[1]]));
            let mut out = ctx.run_ui(Default::default(), |_| {}); out.textures_delta.clear();
            assert_eq!(ctx.data(|d| d.get_temp::<Vec<u64>>(egui::Id::unique("fixture-kept"))),Some(vec![marks[1]]));
        }

        #[test]
        fn w122_downloads_staging_refuses_sibling_discarded_hidden_late_and_foreign_frames() {
            let bp = bp(); let stamp = DownloadsStamp::of(&bp);
            let stage = |visible| {
                begin_downloads_frame(true);
                begin_downloads_draw(&bp, visible);
                stage_downloads_sample(7, 33, super::super::qa_download::Sample::new(33,
                    None,None,0,0,0,None,None,None,Default::default()));
                record_downloads(false,0,0,0,0,0,false,false);
            };
            for (owner, pass, root, discard, capture, opt_in, draw, changed) in [
                (33,7,true,false,true,true,true,false), (33,8,true,false,true,true,true,false),
                (33,7,false,false,true,true,true,false), (33,7,true,true,true,true,true,false),
                (33,7,true,false,false,true,true,false), (33,7,true,false,true,false,true,false),
                (33,7,true,false,true,true,false,false), (34,7,true,false,true,true,true,false),
                (33,7,true,false,true,true,true,true),
            ] {
                stage(draw);
                let row = downloads_report(&bp,&PAGE,None,capture);
                let expect = owner == 33 && pass == 7 && root && !discard && capture && opt_in && draw && !changed;
                let sample = take_downloads_sample(7,if changed {DownloadsStamp(stamp.0+1,stamp.1)} else {stamp},
                    owner,pass,root,discard,row.is_some(),opt_in);
                assert_eq!(sample.is_some(),expect);
                assert!(take_downloads_sample(7,stamp,33,7,true,false,true,true).is_none());
            }
            begin_downloads_frame(false);
        }

        fn bp() -> BigPicture {
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.tab = Tab::Downloads;
            bp
        }

        fn observe(bp: &BigPicture, report: DownloadsReport, visible: bool) {
            begin_downloads_frame(true);
            begin_downloads_draw(bp, visible);
            // Same exact parent API used by screens.rs.
            super::super::qa_downloads_observed(report.active, report.upcoming, report.scheduled,
                report.unscheduled, report.completed, report.skip_policies, report.has_warning, report.paused);
        }

        fn snapshot(report: Option<DownloadsReport>) -> Snapshot {
            Snapshot { native_visit: None, render_readback: None, downloads_state: report, osk_trigger: None, cover_paint: None,
                search: SearchReport::default(), screen: "Tab", tab: Some("Downloads".into()),
                focused_id: None, focused_label: None, modal: None, online: false,
                osk_language: None, osk_preedit_len: None, decky_plugin: None, running_game: None,
                #[cfg(target_os = "linux")]
                decky_management: None }
        }

        #[test]
        fn w114_downloads_absence_is_not_empty_and_eight_fields_are_exact() {
            let bp = bp();
            begin_downloads_frame(false);
            begin_downloads_draw(&bp, true);
            record_downloads(false, 0, 0, 0, 0, 0, false, false);
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None);

            begin_downloads_frame(true); // A dropped/omitted draw.
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None);
            assert!(serde_json::to_value(snapshot(None)).unwrap().get("downloads_state").is_none());

            observe(&bp, EMPTY, true);
            let empty = downloads_report(&bp, &PAGE, None, true);
            assert_eq!(empty, Some(EMPTY));
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None); // consumed, never replayed
            let json = serde_json::to_value(snapshot(empty)).unwrap();
            assert_eq!(json["downloads_state"], serde_json::json!({
                "active": false, "upcoming": 0, "scheduled": 0, "unscheduled": 0,
                "completed": 0, "skip_policies": 0, "has_warning": false, "paused": false
            }));

            observe(&bp, NONEMPTY, true);
            let json = serde_json::to_value(snapshot(downloads_report(&bp, &PAGE, None, true))).unwrap();
            assert_eq!(json["downloads_state"], serde_json::json!({
                "active": true, "upcoming": 1, "scheduled": 2, "unscheduled": 3,
                "completed": 4, "skip_policies": 5, "has_warning": true, "paused": false
            }));
            begin_downloads_frame(false);
        }

        #[test]
        fn w114_downloads_retires_hidden_duplicate_transition_and_private_receipts() {
            use super::super::system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};
            let mut bp = bp();
            observe(&bp, EMPTY, false); // hidden/transitional paint
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None);
            observe(&bp, EMPTY, true);
            record_downloads(true, 1, 1, 1, 1, 1, true, true); // ambiguous double emission
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None);
            observe(&bp, EMPTY, true);
            bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None);
            observe(&bp, EMPTY, true);
            bp.tab = Tab::Library;
            assert_eq!(downloads_report(&bp, &Page::Tab(Tab::Library), None, true), None);
            bp.tab = Tab::Downloads;
            observe(&bp, EMPTY, true);
            assert_eq!(downloads_report(&bp, &PAGE, Some("quick_access"), true), None);
            observe(&bp, EMPTY, true);
            assert_eq!(downloads_report(&bp, &PAGE, None, false), None);
            observe(&bp, EMPTY, true);
            bp.guide_chord_sheet = true;
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None);
            bp.guide_chord_sheet = false;
            observe(&bp, EMPTY, true);
            let pin = PinCode::from_digits("1234").unwrap();
            bp.pin_controller = Some(PinLockController::from_record(PinLockRecord::with_salt(
                &pin, "abcdef0123456789", LockScreenPolicy::default())));
            assert!(bp.is_lock_screen_active());
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None);
            bp.pin_controller = None;
            observe(&bp, EMPTY, true);
            bp.active = false;
            assert_eq!(downloads_report(&bp, &PAGE, None, true), None);
            begin_downloads_frame(false);
        }

        #[test]
        fn w114_downloads_async_and_layer_cannot_republish_retired_report() {
            let epoch = LayerEpoch(1, true, 1);
            let mut latest = Latest::default();
            latest.update_root(snapshot(Some(EMPTY)), Some(epoch));
            assert!(latest.downloads_current(Some(EMPTY)));
            let clone = latest.visible().unwrap().clone();
            latest.retire_downloads();
            assert!(!latest.downloads_current(clone.downloads_state));
            assert!(latest.downloads_current(None));

            latest.update_root(snapshot(Some(NONEMPTY)), Some(epoch));
            assert!(!latest.downloads_current(clone.downloads_state));
            latest.game_changed(epoch, None);
            assert!(latest.downloads_current(None));

            latest.update_root(snapshot(Some(EMPTY)), Some(epoch));
            let mut layer = snapshot(Some(NONEMPTY)); // even erroneous layer data is scrubbed
            layer.modal = Some("quick_access");
            latest.show_layer(8, LayerFrame { epoch, snapshot: layer });
            assert!(latest.downloads_current(None));
            latest.update_root(snapshot(Some(EMPTY)), Some(epoch));
            assert!(latest.remove_layer(8));
            assert!(latest.downloads_current(None)); // no resurrection behind the closed layer
            latest.update_root(snapshot(Some(NONEMPTY)), Some(epoch));
            assert!(latest.downloads_current(Some(NONEMPTY))); // only a fresh root paint re-arms
        }
    }

    #[derive(Clone, Copy, Debug, Serialize)]
    struct RenderReadback {
        text_scale_pct: u8,
        view_auto: bool,
        view_manual_restore: f32,
        actual_picture_scale: f32,
        actual_page_scale: f32,
        physical_page_scale: f32,
        root_policy_validated: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        settings_text_scale_pct: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        settings_actual_page_scale: Option<f32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        settings_physical_page_scale: Option<f32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        settings_scale_preview: Option<bool>,
    }

    /// Called only in the paint pass that really consumed the effective
    /// preference. Numbers and a validation flag only: absolutely no path,
    /// account/app identity, preview text or credentials.
    pub(super) fn record_render_readback(ctx: &egui::Context, text: u8,
        view: Option<super::system::display_ergonomics::ViewScalePreference>,
        picture: f32, page: f32) {
        record_scale_readback(ctx, |settings| {
            render_readback_sample(text, view, picture, page, ctx.pixels_per_point(), settings)
        });
    }

    pub(super) fn record_root_render_readback(
        ctx: &egui::Context, text: u8, paint: super::RootViewScalePaint,
    ) {
        record_scale_readback(ctx, |settings| {
            root_render_readback_sample(ctx.viewport_id(), text, paint, settings)
        });
    }

    type SettingsScaleReadback = (u8, f32, f32, bool);

    fn record_scale_readback(
        ctx: &egui::Context,
        sample: impl FnOnce(Option<SettingsScaleReadback>) -> Option<RenderReadback>,
    ) {
        if !ui_enabled(ctx) || ctx.will_discard() || !TARGET.get().is_some_and(Option::is_some) {
            return;
        }
        // Independent of ROOT's loaded preferences. Only Settings' own live
        // painter can report the actual CSS scale and unsaved-preview bit.
        let settings = super::steam_ui::settings_paint::settings_scale_readback(ctx);
        if let Some(sample) = sample(settings) {
            store_render_readback(ctx, sample);
        }
    }

    fn root_render_readback_sample(
        viewport: egui::ViewportId, text: u8, paint: super::RootViewScalePaint,
        settings: Option<SettingsScaleReadback>,
    ) -> Option<RenderReadback> {
        if viewport != egui::ViewportId::ROOT || !paint.valid_screen {
            return None;
        }
        render_readback_sample(
            text, paint.committed, paint.picture, paint.page, paint.pixels_per_point, settings,
        )
    }

    fn render_readback_sample(
        text: u8, view: Option<super::system::display_ergonomics::ViewScalePreference>,
        picture: f32, page: f32, pixels_per_point: f32, settings: Option<SettingsScaleReadback>,
    ) -> Option<RenderReadback> {
        let view = view?;
        if !(picture.is_finite() && picture > 0.0 && page.is_finite() && page > 0.0
            && pixels_per_point.is_finite() && pixels_per_point > 0.0)
        {
            return None;
        }
        let actual_physical = page * pixels_per_point;
        if !actual_physical.is_finite() { return None; }
        let settings = settings.filter(|(_, page, physical, _)| page.is_finite() && *page > 0.0
            && physical.is_finite() && *physical > 0.0);
        Some(RenderReadback { text_scale_pct: text,
            view_auto: view.is_auto(), view_manual_restore: view.manual_restore_value(),
            actual_picture_scale: picture, actual_page_scale: page,
            physical_page_scale: actual_physical, root_policy_validated: true,
            settings_text_scale_pct: settings.map(|(text, _, _, _)| text),
            settings_actual_page_scale: settings.map(|(_, page, _, _)| page),
            settings_physical_page_scale: settings.map(|(_, _, physical, _)| physical),
            settings_scale_preview: settings.map(|(_, _, _, preview)| preview),
        })
    }

    fn store_render_readback(ctx: &egui::Context, sample: RenderReadback) {
        let key = egui::Id::unique("aurora-qa-root-render-readback");
        // Context metadata access must finish before the data store's write lock.
        let receipt = (ctx.cumulative_pass_nr(), ctx.viewport_id(), sample);
        ctx.data_mut(|d| d.insert_temp(key, receipt));
    }

    #[test]
    fn w35_root_render_readback_tracks_the_painted_view_through_a_save() {
        use super::system::{accessibility::AccessibilityConfig, display_ergonomics::ViewScalePreference as V};

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let (ppp, zoom, ppi) = (1.40, 1.10, Some(172.0));
        let mut bp = super::BigPicture::default();
        let cfg = |view| AccessibilityConfig { ui_view_scale: Some(view), ..Default::default() };
        let preview = Some((130, 1.8, 2.52, true));
        let root = egui::ViewportId::ROOT;

        for restore in [1.0, 1.25, 1.5] {
            let manual = V::Manual(restore);
            let auto = V::Auto { restore };
            for (old, new) in [(manual, auto), (auto, manual)] {
                bp.settings.publish_view_scale_config(cfg(old));
                let before = bp.root_view_scale_paint(screen, ppp, zoom, ppi, old.effective_multiplier());

                // Same cache publication as the successful Settings/QAM save,
                // after the preceding geometry was already calculated.
                bp.settings.publish_view_scale_config(cfg(new));
                assert_eq!(bp.settings.cached_view_scale_preference(new.effective_multiplier()), Some(new));
                let painted = root_render_readback_sample(root, 110, before, preview).unwrap();
                assert_eq!(painted.view_auto, old.is_auto());
                assert_eq!(painted.view_manual_restore, restore);
                let old_picture = super::picture_scale(
                    screen, ppp, zoom, ppi, old.effective_multiplier(), bp.deck_mode(),
                );
                assert_eq!(painted.actual_picture_scale, old_picture);
                assert_eq!(painted.actual_page_scale, bp.launcher_page_scale(old_picture));
                assert_eq!(painted.physical_page_scale, painted.actual_page_scale * ppp);
                assert_eq!(painted.text_scale_pct, 110);
                assert_eq!(painted.settings_text_scale_pct, Some(130));
                assert_eq!(painted.settings_actual_page_scale, Some(1.8));
                assert_eq!(painted.settings_physical_page_scale, Some(2.52));
                assert_eq!(painted.settings_scale_preview, Some(true));

                let after = bp.root_view_scale_paint(screen, ppp, zoom, ppi, new.effective_multiplier());
                let repainted = root_render_readback_sample(root, 110, after, None).unwrap();
                assert_eq!(repainted.view_auto, new.is_auto());
                assert_eq!(repainted.view_manual_restore, restore);
                let new_picture = super::picture_scale(
                    screen, ppp, zoom, ppi, new.effective_multiplier(), bp.deck_mode(),
                );
                assert_eq!(repainted.actual_picture_scale, new_picture);
                assert_eq!(repainted.actual_page_scale, bp.launcher_page_scale(new_picture));
                assert_eq!(repainted.physical_page_scale, repainted.actual_page_scale * ppp);
                assert_eq!(old_picture == new_picture, restore == 1.0);
                assert!(repainted.settings_scale_preview.is_none());
            }
        }
    }

    #[test]
    fn w35_root_render_readback_rejects_secondary_or_invalid_scale() {
        use super::system::{accessibility::AccessibilityConfig, display_ergonomics::ViewScalePreference as V};

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let mut bp = super::BigPicture::default();
        let cfg = |view| AccessibilityConfig { ui_view_scale: Some(view), ..Default::default() };
        let root = egui::ViewportId::ROOT;
        let secondary = egui::ViewportId::from_hash_of("w35-root-readback-secondary");
        bp.settings.publish_view_scale_config(cfg(V::Manual(1.25)));

        let paint = bp.root_view_scale_paint(screen, 1.4, 1.0, None, 1.0);
        assert!(root_render_readback_sample(secondary, 100, paint, None).is_none());
        let paint = bp.root_view_scale_paint(egui::Rect::NOTHING, 1.4, 1.0, None, 1.0);
        assert!(root_render_readback_sample(root, 100, paint, None).is_none());
        let paint = bp.root_view_scale_paint(screen, f32::NAN, 1.0, None, 1.0);
        assert!(root_render_readback_sample(root, 100, paint, None).is_none());

        bp.settings.publish_view_scale_config(cfg(V::Auto { restore: f32::NAN }));
        let fallback = bp.root_view_scale_paint(screen, 1.4, 1.0, None, 1.25);
        assert!(fallback.picture > 0.0); // keep the legacy layout fallback, not a claimed mode
        assert!(root_render_readback_sample(root, 100, fallback, None).is_none());
    }

    #[test]
    fn w14_render_readback_context_lock_regression() {
        // Exercise the real insertion path without enabling the QA target/writer.
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let key = egui::Id::unique("aurora-qa-root-render-readback");
        let sample = RenderReadback { text_scale_pct: 120, view_auto: true, view_manual_restore: 1.25,
            actual_picture_scale: 1.5, actual_page_scale: 1.2,
            physical_page_scale: 2.4, root_policy_validated: true,
            settings_text_scale_pct: None,
            settings_actual_page_scale: None,
            settings_physical_page_scale: None,
            settings_scale_preview: None,
        };
        for first in [true, false] {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                let pass = ctx.cumulative_pass_nr();
                let viewport = ctx.viewport_id();
                if first { store_render_readback(ctx, sample); }
                let (stored_pass, stored_viewport, stored) =
                    ctx.data(|d| d.get_temp::<(u64, egui::ViewportId, RenderReadback)>(key)).unwrap();
                assert_eq!(stored_viewport, viewport);
                assert_eq!(stored_pass == pass, first);
                assert_eq!(stored.text_scale_pct, sample.text_scale_pct);
                assert_eq!(stored.view_auto, sample.view_auto);
                assert_eq!(stored.view_manual_restore, sample.view_manual_restore);
                assert_eq!(stored.actual_picture_scale, sample.actual_picture_scale);
                assert_eq!(stored.actual_page_scale, sample.actual_page_scale);
                assert_eq!(stored.physical_page_scale, sample.physical_page_scale);
                assert!(stored.root_policy_validated);
            }).textures_delta.clear();
        }
    }

    fn render_readback(ctx: &egui::Context) -> Option<RenderReadback> {
        if ctx.will_discard() || !TARGET.get().is_some_and(Option::is_some) { return None; }
        ctx.data(|d| d.get_temp::<(u64, egui::ViewportId, RenderReadback)>(
            egui::Id::unique("aurora-qa-root-render-readback")))
            .filter(|(pass, viewport, _)| *pass == ctx.cumulative_pass_nr() && *viewport == ctx.viewport_id())
            .map(|(_, _, sample)| sample)
    }

    // Only these fixed public discriminants/ordinals may enter the new field.
    // Private identities are used exclusively for current-pass admission.
    #[derive(Clone, Copy, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(in crate::bigpicture) enum EditorSection {
        Buttons, Dpad, Triggers, Joysticks, Trackpads, Gyro, VirtualMenus, ActionSets,
    }

    impl EditorSection {
        pub(in crate::bigpicture) fn from_index(index: usize) -> Option<Self> {
            use EditorSection::*;
            [Buttons, Dpad, Triggers, Joysticks, Trackpads, Gyro, VirtualMenus, ActionSets]
                .get(index).copied()
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq, Serialize)]
    #[serde(tag = "surface", rename_all = "snake_case")]
    pub(in crate::bigpicture) enum NativeVisit {
        ControllerEditor {
            section: EditorSection,
            section_index: usize,
            section_count: usize,
            // None means the visible focus is inside the editor body, not a rail.
            focused_section: Option<EditorSection>,
        },
        StorageVolumes {
            // Zero-based indexes in the actual painted order; no device key.
            focused_index: usize,
            selected_index: Option<usize>,
            total: usize,
        },
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct NativeVisitStamp {
        viewport: egui::ViewportId,
        frame: u64,
        pass: u64,
        visit: u64,
        owner: model::SteamId,
        login: u64,
        focus: egui::Id,
        editor_epoch: Option<u64>,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Serialize)]
    struct NativeVisitReport {
        #[serde(skip)]
        stamp: NativeVisitStamp,
        #[serde(flatten)]
        public: NativeVisit,
    }

    #[derive(Clone, Copy, Default)]
    enum NativeVisitCandidate {
        #[default]
        None,
        Painted(NativeVisitReport),
        Ambiguous,
    }

    thread_local! {
        static NATIVE_VISIT_CANDIDATE: std::cell::Cell<NativeVisitCandidate> =
            const { std::cell::Cell::new(NativeVisitCandidate::None) };
    }

    fn reset_native_visit_candidate() {
        NATIVE_VISIT_CANDIDATE.set(NativeVisitCandidate::None);
    }

    // Reuse the existing private QA begin/end flag; there is no new switch,
    // writer, allocation or probe on ordinary disabled launcher frames.
    pub(in crate::bigpicture) fn native_visit_enabled() -> bool {
        downloads_frame_enabled()
    }

    fn native_visit_stamp(bp: &BigPicture, state: &client::State, ctx: &egui::Context,
        focus: egui::Id, editor_epoch: Option<u64>) -> NativeVisitStamp
    {
        NativeVisitStamp { viewport: ctx.viewport_id(), frame: ctx.cumulative_frame_nr(),
            pass: ctx.cumulative_pass_nr(), visit: bp.page_focus_epoch,
            owner: state.steam_id, login: state.launch_epoch, focus, editor_epoch }
    }

    fn native_visit_public_scope(bp: &BigPicture, state: &client::State, ctx: &egui::Context) -> bool {
        bp.active && bp.is_steam_skin() && !bp.in_game() && !bp.is_lock_screen_active()
            && !bp.chat_input_blocked && !bp.guide_chord_sheet && !bp.osk_open()
            && modal(bp, &bp.page()).is_none() && super::handoff::focused(ctx)
            && ctx.viewport_id() == egui::ViewportId::ROOT && !ctx.will_discard()
            && state.phase == client::state::Phase::LoggedIn
            && state.steam_id != 0 && state.launch_epoch != 0
    }

    pub(in crate::bigpicture) fn record_native_visit(
        bp: &BigPicture, app: &SteamApp, ui: &egui::Ui, focus: egui::Id,
        editor_epoch: Option<u64>, public: NativeVisit,
    ) {
        if !native_visit_enabled() || app.demo || app.exiting || !ui.is_enabled()
            || !ui.is_visible() || !native_visit_public_scope(bp, &app.state, ui.ctx())
            || bp.focus.reader_visible_focus(ui.ctx()) != Some(focus)
        { return; }
        let candidate = NativeVisitReport {
            stamp: native_visit_stamp(bp, &app.state, ui.ctx(), focus, editor_epoch), public,
        };
        NATIVE_VISIT_CANDIDATE.set(match NATIVE_VISIT_CANDIDATE.get() {
            NativeVisitCandidate::None => NativeVisitCandidate::Painted(candidate),
            _ => NativeVisitCandidate::Ambiguous,
        });
    }

    fn native_visit_matches(candidate: NativeVisitReport, observed: NativeVisitStamp,
        visible_focus: Option<egui::Id>) -> bool {
        candidate.stamp == observed && visible_focus == Some(candidate.stamp.focus)
    }

    fn current_native_visit(bp: &BigPicture, app: &SteamApp, ctx: &egui::Context,
        capture: bool) -> Option<NativeVisitReport>
    {
        let NativeVisitCandidate::Painted(candidate) =
            NATIVE_VISIT_CANDIDATE.replace(NativeVisitCandidate::None) else { return None };
        if !capture || app.demo || app.exiting || !native_visit_public_scope(bp, &app.state, ctx)
            || !native_visit_matches(candidate, native_visit_stamp(bp, &app.state, ctx,
                candidate.stamp.focus, candidate.stamp.editor_epoch), bp.focus.reader_visible_focus(ctx))
        { return None; }
        let same_surface = match candidate.public {
            NativeVisit::StorageVolumes { .. } => candidate.stamp.editor_epoch.is_none()
                && bp.storage_shortcut_page() && bp.w21_settings_body_confirm_scope(),
            NativeVisit::ControllerEditor { section, .. } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { candidate.stamp.editor_epoch.is_some_and(|epoch|
                    super::screens::controller_layout::qa_editor_current(bp, epoch, section)) }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                { let _ = section; false }
            }
        };
        same_surface.then_some(candidate)
    }

    #[cfg(test)]
    #[test]
    fn w52_json_visit_public_projection_and_retirement_never_export_private_stamp() {
        let stamp = NativeVisitStamp {
            viewport: egui::ViewportId::ROOT, frame: 123, pass: 456, visit: 789,
            owner: 987654321, login: 23456789, focus: egui::Id::new("synthetic-private-device-path"),
            editor_epoch: Some(3456789),
        };
        let candidate = NativeVisitReport {
            stamp, public: NativeVisit::ControllerEditor { section: EditorSection::Gyro,
                section_index: 5, section_count: 8, focused_section: Some(EditorSection::Buttons) },
        };
        assert_eq!(serde_json::to_value(candidate).unwrap(), serde_json::json!({
            "surface": "controller_editor", "section": "gyro", "section_index": 5,
            "section_count": 8, "focused_section": "buttons"
        }));
        assert!(native_visit_matches(candidate, stamp, Some(stamp.focus)));
        assert!(!native_visit_matches(candidate, NativeVisitStamp { pass: 457, ..stamp }, Some(stamp.focus)));
        assert!(!native_visit_matches(candidate, NativeVisitStamp { frame: 124, ..stamp }, Some(stamp.focus)));
        assert!(!native_visit_matches(candidate, NativeVisitStamp { visit: 790, ..stamp }, Some(stamp.focus)));
        assert!(!native_visit_matches(candidate, NativeVisitStamp { login: 1, ..stamp }, Some(stamp.focus)));
        assert!(!native_visit_matches(candidate, NativeVisitStamp { owner: 1, ..stamp }, Some(stamp.focus)));
        assert!(!native_visit_matches(candidate, NativeVisitStamp { editor_epoch: Some(7), ..stamp }, Some(stamp.focus)));
        assert!(!native_visit_matches(candidate, stamp, None));
        assert!(!native_visit_matches(candidate, stamp, Some(egui::Id::new("other-private-focus"))));
        let mut mailbox = Latest::default();
        update_running(&mut mailbox.root, None);
        mailbox.root.as_mut().unwrap().native_visit = Some(candidate);
        assert!(mailbox.native_visit_current(Some(candidate)));
        mailbox.retire_downloads();
        assert!(!mailbox.native_visit_current(Some(candidate)));
        assert!(mailbox.native_visit_current(None));
        NATIVE_VISIT_CANDIDATE.set(NativeVisitCandidate::Painted(candidate));
        reset_native_visit_candidate();
        assert!(matches!(NATIVE_VISIT_CANDIDATE.get(), NativeVisitCandidate::None));
        assert!(serde_json::to_value(mailbox.visible().unwrap()).unwrap().get("native_visit").is_none());
    }

    #[derive(Clone, Serialize)]
    struct Snapshot {
        #[serde(skip_serializing_if = "Option::is_none")]
        native_visit: Option<NativeVisitReport>,
        #[serde(skip_serializing_if = "Option::is_none")]
        render_readback: Option<RenderReadback>,
        #[serde(skip_serializing_if = "Option::is_none")]
        downloads_state: Option<DownloadsReport>,
        #[serde(flatten)]
        search: SearchReport,
        #[serde(skip_serializing_if = "Option::is_none")]
        cover_paint: Option<super::qa_cover::Report>,
        #[serde(skip_serializing_if = "Option::is_none")]
        osk_trigger: Option<&'static str>,
        screen:&'static str,tab:Option<String>,focused_id:Option<String>,focused_label:Option<String>,
        modal:Option<&'static str>,online:bool,osk_language:Option<&'static str>,
        osk_preedit_len:Option<usize>,decky_plugin:Option<String>,running_game:Option<Game>,
        #[cfg(target_os = "linux")]
        #[serde(skip_serializing_if = "Option::is_none")]
        decky_management: Option<super::quick_access::ManagementTelemetry>,
    }
    // Management renders into the Context's temporary store. Closing QAM does
    // not paint its page again, so the cache may still describe an open route.
    // Only publish it while the owning QAM is the visible modal, and discard
    // stale metadata when it closes, before a later QAM visit can reuse it.
    #[cfg(any(test, target_os = "linux"))]
    fn visible_decky_management<T: Clone + Send + Sync + 'static>(
        bp: &BigPicture, modal: Option<&str>, ctx: &egui::Context, key: egui::Id,
    ) -> Option<T> {
        if bp.quick_access.is_none() || modal != Some("quick_access") {
            ctx.data_mut(|d| d.remove::<T>(key));
            return None;
        }
        ctx.data(|d| d.get_temp::<T>(key))
    }

    #[cfg(target_os = "linux")]
    fn decky_management(
        bp: &BigPicture, modal: Option<&str>, ctx: &egui::Context,
    ) -> Option<super::quick_access::ManagementTelemetry> {
        visible_decky_management(bp, modal, ctx, egui::Id::unique(
            super::quick_access::QA_DECKY_MANAGEMENT_TELEMETRY_CTX_KEY,
        ))
    }

    #[cfg(test)]
    #[test]
    fn qa_state_closing_qam_discards_decky_management() {
        use super::quick_access::{QuickAccess, Section};

        let ctx = egui::Context::default();
        let key = egui::Id::unique("qa_decky_management_lifetime_test");
        let page = Page::Tab(Tab::Home);
        let mut bp = BigPicture::default();
        #[cfg(target_os = "linux")]
        let section = Section::Decky;
        // The Windows harness has no Decky section; the same QAM lifetime
        // projection still gets the exact synthetic management cache record.
        #[cfg(not(target_os = "linux"))]
        let section = Section::System;
        bp.quick_access = Some(QuickAccess::new(0.0, section));
        let management = serde_json::json!({"open": true, "route": "catalog_list"});
        ctx.data_mut(|d| d.insert_temp(key, management.clone()));
        let read = |bp: &BigPicture| {
            visible_decky_management::<serde_json::Value>(bp, modal(bp, &page), &ctx, key)
        };
        assert_eq!(modal(&bp, &page), Some("quick_access"));
        assert_eq!(read(&bp), Some(management.clone()));

        // No management render runs after this close; the cached open record
        // is deliberately still present before the root projection runs.
        bp.quick_access = None;
        assert!(modal(&bp, &page).is_none());
        assert_eq!(ctx.data(|d| d.get_temp::<serde_json::Value>(key)), Some(management.clone()));
        assert!(read(&bp).is_none());
        assert!(ctx.data(|d| d.get_temp::<serde_json::Value>(key)).is_none());

        // Reopening QAM alone cannot resurrect the previous visit's route.
        bp.quick_access = Some(QuickAccess::new(1.0, section));
        assert!(read(&bp).is_none());
        // A new actual management publication can still be exported.
        ctx.data_mut(|d| d.insert_temp(key, management));
        assert!(read(&bp).is_some());
        // A higher-priority modal cannot expose the cached management route.
        assert!(visible_decky_management::<serde_json::Value>(
            &bp, Some("pin_modal"), &ctx, key,
        ).is_none());
    }
    pub(super) fn login(ctx:&egui::Context) {
        if ui_enabled(ctx) {submit(Snapshot { native_visit: None, render_readback: None,osk_trigger: None, cover_paint: None, search: SearchReport::default(), downloads_state: None, screen:"Login",tab:None,focused_id:None,focused_label:None,
            modal:None,online:false,osk_language:None,osk_preedit_len:None,decky_plugin:None,running_game:None,
            #[cfg(target_os = "linux")]
            decky_management:None},None,ctx);}
    }
    fn modal(bp:&BigPicture,page:&Page)->Option<&'static str> {
        if bp.pin_modal_open() {Some("pin_modal")}
        else if bp.activate_product.is_open() {Some("activate_product")}
        else if (matches!(page,Page::GameManage(id) if bp.manage.launch.as_ref().is_some_and(|v|v.app==*id))) ||
            bp.status_editing_for(page) ||
            (matches!(page,Page::Search) && bp.search_osk_open) || (matches!(page,Page::Chat(_)) && bp.chat_keys) ||
            (page.library_field() && bp.library_search_open) || bp.profile.active_text_open(page) {Some("osk")}
        else if bp.shortcut_picker.is_some(){Some("shortcut_picker")}
        else if bp.cloud_conflict.is_open(){Some("cloud_conflict")}
        else if bp.quick_access.is_some(){Some("quick_access")}
        else if bp.menu.is_some(){Some("left_menu")}
        else if bp.launch_dialog {Some("launch_dialog")}
        else if bp.game_gear_menu.is_some(){Some("game_gear_menu")}
        else if bp.library_filter_drawer.is_some(){Some("library_filter")}
        else if settings::settings_dropdown_visible(bp){Some("settings_dropdown")} else {None}
    }
    fn osk_language(bp: &BigPicture, modal: Option<&str>) -> Option<&'static str> {
        // Only a typed layout name, never the draft or candidate text.
        (modal == Some("osk")).then(|| bp.osk.qa_language())
    }
    fn osk_preedit_len(bp: &BigPicture, modal: Option<&str>) -> Option<usize> {
        // Only a preedit length, never the draft or candidate text.
        (modal == Some("osk")).then(|| bp.osk.qa_preedit_len())
    }
    fn public_screen(page:&Page)->bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(page, Page::CancelDownload(..)) { return true; }
        matches!(page,Page::Tab(Tab::Home|Tab::Library|Tab::Store|Tab::Downloads)|Page::Game(_)|Page::GameManage(_)|
            Page::GameLanguage(_)|Page::Controller(_)|Page::Settings|Page::StoreApp(_)|Page::DiscoveryQueue(_)|Page::Install(_))
    }
    pub(super) fn may_capture(bp:&BigPicture)->bool {
        let fallback=Page::Tab(bp.tab);let page=bp.stack.last().unwrap_or(&fallback);
        // Voice pages contain private participant names and consent state.
        // Even a partially visible overlay must not sample their paint labels.
        if matches!(page, Page::Voice(..)) { return false; }
        let m=modal(bp,page);
        !matches!(m,Some("pin_modal"|"activate_product"|"osk"|"shortcut_picker"|"cloud_conflict")) &&
            (public_screen(page) || matches!(m,Some("quick_access"|"left_menu")))
    }
    // Store view metadata only for the lifetime of the native view that owns the reporter.
    #[cfg(target_os="linux")]
    struct DeckyFocus {token:u64,plugin:String,text:Option<String>,tab:Option<String>}
    #[cfg(target_os="linux")]
    static QA_DECKY_FOCUS:std::sync::Mutex<Option<DeckyFocus>>=std::sync::Mutex::new(None);
    #[cfg(target_os="linux")]
    pub(in crate::bigpicture) struct QaDeckyLease(u64);
    #[cfg(target_os="linux")]
    impl QaDeckyLease {
        pub(in crate::bigpicture) fn begin(token:u64,plugin:&str)->Option<Self>{
            qa_state_target()?;
            let plugin=qa_text::label(plugin,120)?;
            *QA_DECKY_FOCUS.lock().ok()?=Some(DeckyFocus{token,plugin,text:None,tab:None});
            Some(Self(token))
        }
        pub(in crate::bigpicture) fn publish_qa_decky_focus_update(&self,text:Option<&str>,tab:Option<&str>){
            if let Ok(mut state)=QA_DECKY_FOCUS.lock() {
                if let Some(s)=state.as_mut().filter(|s|s.token==self.0) {
                    s.text=text.and_then(|v|qa_text::label(v,120));s.tab=tab.and_then(|v|qa_text::label(v,64));
                }
            }
        }
    }
    #[cfg(target_os="linux")]
    impl Drop for QaDeckyLease {
        fn drop(&mut self){if let Ok(mut s)=QA_DECKY_FOCUS.lock(){if s.as_ref().is_some_and(|v|v.token==self.0){*s=None;}}}
    }
    #[cfg(target_os="linux")]
    pub(in crate::bigpicture) fn qa_decky_plugin()->Option<String>{
        Some(QA_DECKY_FOCUS.try_lock().ok()?.as_ref()?.plugin.clone())
    }
    #[cfg(target_os="linux")]
    fn qa_decky_labels(plugin:&str)->Option<(Option<String>,Option<String>)>{
        let guard=QA_DECKY_FOCUS.try_lock().ok()?;let d=guard.as_ref().filter(|v|v.plugin==plugin)?;
        Some((d.text.clone(),d.tab.clone()))
    }
    struct QamFields {
        tab: String,
        id: Option<egui::Id>,
        label: Option<String>,
        plugin: Option<String>,
    }

    thread_local! {
        static QA_EXPLICIT_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static QA_EXPLICIT_LABELS: std::cell::RefCell<Vec<(egui::Id, egui::Rect, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub(in crate::bigpicture) fn begin_explicit_labels(enabled: bool) {
        let was = QA_EXPLICIT_ON.with(|v| v.replace(enabled));
        if was || enabled {
            QA_EXPLICIT_LABELS.with(|v| v.borrow_mut().clear());
        }
    }

    pub(in crate::bigpicture) fn record_focus_label(id: egui::Id, rect: egui::Rect, label: &str) {
        if !QA_EXPLICIT_ON.with(|v| v.get()) || !rect.is_positive() {
            return;
        }
        let Some(clean) = qa_text::label(label, 120) else {
            return;
        };
        QA_EXPLICIT_LABELS.with(|v| {
            let mut items = v.borrow_mut();
            if items.len() < 512 {
                items.push((id, rect, clean));
            }
        });
    }

    pub(in crate::bigpicture) fn lookup_explicit_label(id: Option<egui::Id>, rect: egui::Rect) -> Option<String> {
        if !QA_EXPLICIT_ON.with(|v| v.get()) || !rect.is_positive() {
            return None;
        }
        QA_EXPLICIT_LABELS.with(|v| {
            let items = v.borrow();
            if let Some(target_id) = id
                && let Some((_, _, label)) = items.iter().rev().find(|(k, r, _)| *k == target_id && r.intersects(rect))
            {
                return Some(label.clone());
            }
            items
                .iter()
                .rev()
                .filter(|(_, r, _)| rect.contains(r.center()) || r.contains(rect.center()))
                .min_by(|(_, a, _), (_, b, _)| {
                    a.center()
                        .distance_sq(rect.center())
                        .total_cmp(&b.center().distance_sq(rect.center()))
                })
                .map(|(_, _, label)| label.clone())
        })
    }

    fn label_at(rect: egui::Rect, state: &client::State) -> Option<String> {
        paint::qa_lookup_label(rect).or_else(|| {
            let id = paint::qa_lookup_catalog(rect)?;
            qa_text::label(state.app_name(id)?, 120)
        })
    }

    fn label_for(id: Option<egui::Id>, rect: egui::Rect, state: &client::State) -> Option<String> {
        lookup_explicit_label(id, rect).or_else(|| label_at(rect, state))
    }

    fn qam_fields(q: &super::quick_access::QuickAccess, state: &client::State) -> QamFields {
        let (section, id, rect, plugin) = q.qa_snapshot();
        #[cfg(target_os = "linux")]
        let (text, tab) = plugin.as_deref().and_then(qa_decky_labels).unwrap_or_default();
        #[cfg(not(target_os = "linux"))]
        let (text, tab): (Option<String>, Option<String>) = (None, None);
        QamFields {
            tab: tab.unwrap_or_else(|| format!("{section:?}")),
            id,
            label: text.or_else(|| rect.and_then(|r| label_for(id, r, state))),
            plugin,
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn layer_metadata_allowed(bp: &BigPicture) -> bool {
        let fallback = Page::Tab(bp.tab);
        let page = bp.stack.last().unwrap_or(&fallback);
        !bp.chat_input_blocked && !bp.is_lock_screen_active()
            && modal(bp, page) == Some("quick_access")
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn layer_frame(bp: &BigPicture, state: &client::State) -> Option<LayerFrame> {
        let q = bp.quick_access.as_ref()?;
        let fields = layer_metadata_allowed(bp).then(|| qam_fields(q, state));
        let (tab, focused_id, focused_label, decky_plugin) = fields
            .map(|f| (Some(f.tab), f.id.map(|id| format!("0x{:016x}", id.value())), f.label, f.plugin))
            .unwrap_or_default();
        Some(LayerFrame { epoch: LayerEpoch::of(state), snapshot: Snapshot { native_visit: None, render_readback: None,
            osk_trigger: None, cover_paint: None, search: SearchReport::default(), downloads_state: None, screen: "InGameQam", tab, focused_id, focused_label, modal: Some("quick_access"),
            online: state.online(), osk_language: None, osk_preedit_len: None,
            decky_plugin, running_game: game(state),
            #[cfg(target_os = "linux")]
            decky_management: None,
        }})
    }

    // The native editor paints before the drawer's QA snapshot, in the same
    // egui pass. Only a real, visible registered key can supply this receipt;
    // its label describes a static key or slot, never a draft/IME candidate.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[derive(Clone)]
    struct KeyboardFocus {
        pass: u64,
        viewport: egui::ViewportId,
        id: egui::Id,
        label: String,
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn keyboard_focus_key() -> egui::Id { egui::Id::unique("qa-game-keyboard-public-focus") }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn clear_keyboard_focus(ctx: &egui::Context) {
        ctx.data_mut(|d| d.remove::<KeyboardFocus>(keyboard_focus_key()));
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn keyboard_focus_label(id: egui::Id, latin: bool, composing: bool) -> Option<String> {
        let cap = |row: usize, col: usize| egui::Id::unique(("bp-osk-k", row, col));
        for ((row, col), label) in [
            ((0, 13), "osk_backspace"), ((1, 0), "osk_tab_or_end"),
            ((2, 0), "osk_caps"), ((2, 12), "osk_confirm"),
            ((3, 0), "osk_shift"), ((3, 11), "osk_shift"),
            ((4, 0), "osk_line_start"), ((4, 1), "language"),
            ((4, 2), "osk_space"), ((4, 3), "osk_previous"),
            ((4, 4), "osk_next"), ((4, 5), "osk_edit"), ((4, 6), "osk_cancel"),
        ] {
            if id == cap(row, col) { return Some(label.into()); }
        }
        if id == egui::Id::unique("bp-osk-emoji-tab") { return Some("osk_emoji_or_abc".into()); }
        if id == egui::Id::unique("bp-steam-osk-symbols-entry") { return Some("osk_symbols".into()); }
        for col in 3usize..=4 {
            if id == egui::Id::unique(("bp-osk-vertical", col)) {
                return Some(if col == 3 { "osk_page_up" } else { "osk_page_down" }.into());
            }
        }
        if composing {
            for slot in 1usize..=7 {
                if id == egui::Id::unique(("bp-osk-pinyin", slot)) {
                    return Some(match slot {
                        1 => "candidate_previous".into(),
                        7 => "candidate_next".into(),
                        _ => format!("candidate_slot_{}", slot - 1),
                    });
                }
            }
        }
        // Physical labels for the common QWERTY keys (EN and Pinyin), not
        // the character being typed. Other keycap positions stay positional.
        for (row, keys, start, end) in [
            (0usize, "", 0usize, 12usize), (1, "qwertyuiop", 1, 13),
            (2, "asdfghjkl", 1, 11), (3, "zxcvbnm", 1, 10),
        ] {
            for col in start..=end {
                if id == cap(row, col) {
                    return Some(if latin && col >= 1 && let Some(key) = keys.chars().nth(col - 1) {
                        format!("key_{key}")
                    } else { format!("key_r{row}_c{col}") });
                }
            }
        }
        None
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn record_keyboard_focus(ctx: &egui::Context, osk: &super::osk::OskState, visible: egui::Rect) {
        clear_keyboard_focus(ctx);
        if osk.has_extended_popup() || !visible.is_finite() || !visible.is_positive() { return; }
        let Some((id, (rect, place))) = osk.focus.current.zip(osk.focus.focused()) else { return; };
        if place != super::focus::Place::Page || !rect.is_finite() || !rect.intersect(visible).is_positive()
            || !ctx.read_response(id).is_some_and(|r| r.enabled() && r.interact_rect.intersect(visible).is_positive())
        { return; }
        let Some(label) = keyboard_focus_label(id, !osk.cyrillic, osk.composing()) else { return; };
        let receipt = KeyboardFocus { pass: ctx.cumulative_pass_nr(), viewport: ctx.viewport_id(), id, label };
        ctx.data_mut(|d| d.insert_temp(keyboard_focus_key(), receipt));
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn take_keyboard_focus(ctx: &egui::Context) -> Option<(egui::Id, String)> {
        let receipt = ctx.data_mut(|d| {
            let receipt = d.get_temp::<KeyboardFocus>(keyboard_focus_key());
            d.remove::<KeyboardFocus>(keyboard_focus_key());
            receipt
        })?;
        (receipt.pass == ctx.cumulative_pass_nr() && receipt.viewport == ctx.viewport_id())
            .then_some((receipt.id, receipt.label))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[derive(Clone, Copy)]
    pub(super) enum DrawerView {
        Keyboard(&'static str, Option<(&'static str, usize)>), Guide, Pages, Qam,
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn drawer_frame(view: DrawerView, bp: &BigPicture, state: &client::State,
        ctx: &egui::Context) -> Option<LayerFrame> {
        use super::PictureSurface;
        if !bp.active || bp.chat_input_blocked {
            clear_keyboard_focus(ctx);
            return None;
        }
        let private = bp.is_lock_screen_active() || bp.pin_modal_open() || bp.activate_product.is_open();
        let mut snapshot = match view {
            DrawerView::Qam => {
                let mut frame = layer_frame(bp, state)?;
                if !private && layer_metadata_allowed(bp) { frame.snapshot.render_readback = render_readback(ctx); }
                return Some(frame);
            },
            DrawerView::Pages if bp.surface == PictureSurface::Pages => {
                let page = bp.page();
                let modal = modal(bp, &page);
                let mut s = snapshot_for_page(bp, state, ctx, &page, modal, false);
                // Never consult painted profile, invite or chat text. Only a
                // precise currently registered page control may be projected.
                if !private && modal.is_none()
                    && let Some(id) = bp.focus.current
                    && bp.focus.focused().is_some_and(|(rect, place)|
                        rect.is_positive() && rect.is_finite() && place == super::focus::Place::Page)
                    && let Some(label) = super::screens::qa_social_page_action_label(&page, id)
                {
                    s.focused_id = Some(format!("0x{:016x}", id.value()));
                    s.focused_label = Some(label);
                }
                s
            }
            DrawerView::Pages => return None,
            v => {
                let (screen, modal, osk, osk_trigger, focused) = match v {
                    DrawerView::Keyboard(trigger, keys) => {
                        let observed = take_keyboard_focus(ctx);
                        let focus = if !private && keys.is_some() { observed } else { None };
                        ("InGameKeyboard", "osk", if private { None } else { keys },
                            (!private).then_some(trigger), focus)
                    }
                    DrawerView::Guide if bp.surface == PictureSurface::Drawer => {
                        let focus = bp.menu.as_ref()?.focus();
                        let item = (!private).then(|| focus.current.zip(focus.focused())).flatten()
                            .and_then(|(id, (rect, _))| paint::qa_menu_label(id, rect).map(|label| (id, label)));
                        ("InGameGuide", "left_menu", None, None, item)
                    }
                    _ => return None,
                };
                let (focused_id, focused_label) = focused.map(|(id, label)|
                    (Some(format!("0x{:016x}", id.value())), Some(label))).unwrap_or_default();
                Snapshot {
                    native_visit: None, render_readback: None, osk_trigger, cover_paint: None, search: SearchReport::default(), downloads_state: None, screen, tab: None, focused_id, focused_label,
                    modal: Some(modal), online: state.online(), osk_language: osk.map(|x| x.0),
                    osk_preedit_len: osk.map(|x| x.1), decky_plugin: None, running_game: game(state),
                    #[cfg(target_os = "linux")] decky_management: None,
                }
            }
        };
        if !private { snapshot.render_readback = render_readback(ctx); }
        Some(LayerFrame {epoch: LayerEpoch::of(state), snapshot})
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) struct LayerLabels(bool);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn page_witness(bp: &BigPicture) -> (Page, Option<&'static str>) {
        let page = bp.page();
        let mode = modal(bp, &page);
        (page, mode)
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    impl LayerLabels {
        pub(super) fn enabled(ctx: &egui::Context) -> bool {
            if writer(ctx).is_none() { return false; }
            match TARGET.get() {
                Some(target) => target.is_some(),
                None => {
                    // ROOT may have started validation; this layer needs its own wake.
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                    false
                }
            }
        }
        pub(super) fn begin(ctx: &egui::Context, bp: &BigPicture) -> Option<Self> {
            if !Self::enabled(ctx) { return None; }
            let capture = layer_metadata_allowed(bp) || (bp.menu.is_some()
                && !bp.chat_input_blocked && !bp.is_lock_screen_active() && may_capture(bp));
            if capture {
                paint::qa_begin_frame(true);
                begin_explicit_labels(true);
            }
            Some(Self(capture))
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    impl Drop for LayerLabels {
        fn drop(&mut self) {
            if self.0 {
                paint::qa_begin_frame(false);
                begin_explicit_labels(false);
            }
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[derive(Default)]
    pub(super) struct LayerQam {
        lease: Option<(u64, LayerEpoch)>,
        pending: Option<LayerFrame>,
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    impl LayerQam {
        pub(super) fn submitted(&mut self, frame: Option<LayerFrame>) {
            self.pending = frame;
        }

        pub(super) fn redraw(&mut self) {
            self.pending = None;
        }

        fn take_ready(&mut self, epoch: LayerEpoch) -> Option<LayerFrame> {
            self.pending.take().filter(|f| f.epoch == epoch)
        }

        pub(super) fn ready(&mut self, epoch: LayerEpoch) {
            if let Some(frame) = self.take_ready(epoch) {
                self.publish(frame);
            }
        }

        fn unchanged_frame(mapped: bool, frame: Option<LayerFrame>) -> Option<LayerFrame> {
            frame.filter(|_| mapped)
        }

        pub(super) fn unchanged(&mut self, mapped: bool, frame: Option<LayerFrame>) {
            if let Some(frame) = Self::unchanged_frame(mapped, frame) {
                self.publish(frame);
            }
        }

        fn publish(&mut self, frame: LayerFrame) {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            self.retain_epoch(frame.epoch);
            let token = self.lease
                .get_or_insert_with(|| (NEXT.fetch_add(1, Ordering::Relaxed), frame.epoch)).0;
            if let Some(writer) = WRITER.get().and_then(Option::as_ref)
                && let Ok(mut latest) = LATEST.lock()
            {
                latest.show_layer(token, frame);
                let _ = writer.try_send(());
            }
        }

        pub(super) fn retain_epoch(&mut self, epoch: LayerEpoch) {
            if self.lease.is_some_and(|(_, old)| old != epoch) {
                self.clear();
            } else if self.pending.as_ref().is_some_and(|f| f.epoch != epoch) {
                self.redraw();
            }
        }

        pub(super) fn clear(&mut self) {
            self.pending = None;
            if let Some((token, _)) = self.lease.take()
                && let Some(writer) = WRITER.get().and_then(Option::as_ref)
                && let Ok(mut latest) = LATEST.lock()
                && latest.remove_layer(token)
            {
                let _ = writer.try_send(());
            }
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    impl Drop for LayerQam {
        fn drop(&mut self) {
            self.clear();
        }
    }

    pub(super) fn record_failure(app: &SteamApp, ui: &egui::Ui, response: &egui::Response, retry: bool) {
        let bp = &app.bigpicture;
        if !ui_enabled(ui.ctx()) || !may_capture(bp) || !response.rect.intersect(ui.clip_rect()).is_positive() { return; }
        let fallback = Page::Tab(bp.tab);
        let page = bp.stack.last().unwrap_or(&fallback);
        let label = if retry { i18n::t!("Retry") } else { i18n::t!("Close") };
        paint::qa_begin_frame(true);
        paint::qa_record_control(ui.painter(), response.rect, label);
        // Retry is not in the generic painter allowlist. Fall back only to
        // this typed two-action vocabulary, never the text of the error/game.
        let focused_label = paint::qa_lookup_label(response.rect).filter(|s| s == label)
            .unwrap_or_else(|| label.to_owned());
        paint::qa_begin_frame(false);
        submit(Snapshot { native_visit: None, render_readback: None,
            osk_trigger: None, cover_paint: None, search: SearchReport::default(), downloads_state: None, screen: screen(page), tab: Some(format!("{:?}", bp.tab)),
            focused_id: Some(format!("0x{:016x}", response.id.value())), focused_label: Some(focused_label),
            modal: Some("launch_failure"), online: app.state.online(), osk_language: None,
            osk_preedit_len: None, decky_plugin: None, running_game: game(&app.state),
            #[cfg(target_os = "linux")]
            decky_management: None,
        }, Some(LayerEpoch::of(&app.state)), ui.ctx());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn workshop_qa_metadata_allowed(bp: &BigPicture, page: &Page, modal: Option<&str>) -> bool {
        matches!(page, Page::Workshop(..)) && bp.active && modal.is_none()
            && !bp.chat_input_blocked && !bp.is_lock_screen_active() && !bp.guide_chord_sheet
            && !bp.osk_open()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn workshop_qa_focus(
        bp: &BigPicture, page: &Page, modal: Option<&str>,
    ) -> Option<(&'static str, &'static str)> {
        if !workshop_qa_metadata_allowed(bp, page, modal) {
            return None;
        }
        bp.workshop.qa_focus_codes(page, bp.focus.current?)
    }

    pub(super) fn publish_frame(bp:&BigPicture,app:&SteamApp,ctx:&egui::Context){
        let fallback=Page::Tab(bp.tab);let page=bp.stack.last().unwrap_or(&fallback);
        let modal=modal(bp,page);
        // The later ROOT modal publishes its own actual focus after painting.
        if modal == Some("launch_dialog") && bp.failure_pad.is_some() && may_capture(bp)
            && app.launch_popup.as_ref().is_some_and(|p| matches!(p.stage, crate::launch_popup::Stage::Failed { .. })) {
            let _ = downloads_report(bp, page, modal, false);
            if let Some(writer) = writer(ctx) { let _ = writer.try_send(()); }
            return;
        }
        let capture = may_capture(bp);
        let mut snapshot = snapshot_for_page(bp, &app.state, ctx, page, modal, capture);
        snapshot.downloads_state = downloads_report(bp, page, modal, capture);
        snapshot.native_visit = current_native_visit(bp, app, ctx, capture);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        trace_downloads_draw(ctx, bp, app.state.steam_id, snapshot.downloads_state);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if search_origin_admitted() {
            finish_search_origin(ctx, search_origin(bp, capture, true), |_ctx, pass, row| {
                if search_origin_admitted() {
                    tracing::info!(target: "aurora::qa_present", pid = std::process::id(),
                        egui_pass = pass, page = row.page, query_empty = row.query_empty, "QA_SEARCH_QUERY");
                }
            });
        }
        if capture && modal.is_none() && let Page::Tab(tab) = page {
            snapshot.cover_paint = super::qa_cover::finish(*tab);
        }
        submit(snapshot, Some(LayerEpoch::of(&app.state)), ctx);
    }

    // Shared page projection. Private surfaces never consult painter strings. The layer
    // uses a fresh, deliberately narrow static Friend/Chat focus witness.
    fn snapshot_for_page(bp: &BigPicture, state: &client::State, _ctx: &egui::Context,
        page: &Page, modal: Option<&'static str>, capture: bool) -> Snapshot {
        let mut tab=Some(format!("{:?}",match page {Page::Tab(t)=>*t,_=>bp.tab}));
        let mut decky_plugin=None;
        let (mut id,mut rect,mut label)=(None,None,None);
        if capture {
            let focus=match modal {
                Some("left_menu")=>bp.menu.as_ref().map(|m| m.focus()),
                Some("game_gear_menu")=>bp.game_gear_menu.as_ref().map(|m|&m.focus),
                Some("library_filter")=>bp.library_filter_drawer.as_ref().map(|m|&m.focus),
                None|Some("settings_dropdown"|"launch_dialog")=>Some(&bp.focus),
                _=>None,
            };
            if let Some(f)=focus { id=f.current;rect=f.focused().map(|v|v.0); }
            if modal==Some("quick_access") {
                if let Some(q)=bp.quick_access.as_ref() {
                    let fields = qam_fields(q, state);
                    tab = Some(fields.tab);
                    id = fields.id;
                    label = fields.label;
                    decky_plugin = fields.plugin;
                }
            }
            if modal == Some("left_menu") {
                label = id.zip(rect).and_then(|(i, r)| paint::qa_menu_label(i, r));
            } else if label.is_none() {
                label = rect.and_then(|r| label_for(id, r, state));
            }
        }
        // No account names/IDs, notifications, page parameters, text buffers or URLs enter the snapshot.
        let running_game = game(state);
        let focused_id = id.map(|v| format!("0x{:016x}", v.value()));
        // Workshop remains outside may_capture / the general label lookup.
        // Only render-registered, static action codes enter this ROOT snapshot.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (focused_id, label) = match workshop_qa_focus(bp, page, modal) {
            Some((code, action)) => (Some(code.to_owned()), Some(action.to_owned())),
            None => (focused_id, label),
        };
        Snapshot { native_visit: None, render_readback: capture.then(|| render_readback(_ctx)).flatten(),osk_trigger: None, cover_paint: None, search: search_report(bp, page, modal), downloads_state: None, screen:screen(page),tab,focused_id,
            focused_label:label,modal,online:state.online(),osk_language:osk_language(bp,modal),
            osk_preedit_len:osk_preedit_len(bp,modal),decky_plugin,running_game,
            #[cfg(target_os = "linux")]
            decky_management: decky_management(bp, modal, _ctx)}
    }
    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    mod workshop_qa_tests {
        use super::*;

        #[test]
        fn workshop_qa_respects_private_and_overlay_gates() {
            use super::super::quick_access::{QuickAccess, Section};
            let mut bp = BigPicture::default();
            bp.active = true;
            let page = Page::Workshop(41, 11, None);
            bp.open(page.clone(), 1.0);
            assert!(workshop_qa_metadata_allowed(&bp, &page, modal(&bp, &page)));
            assert!(!public_screen(&page));
            assert!(!may_capture(&bp));

            bp.quick_access = Some(QuickAccess::new(0.0, Section::System));
            assert!(may_capture(&bp)); // Existing overlay projection is separate.
            assert!(!workshop_qa_metadata_allowed(&bp, &page, modal(&bp, &page)));
            bp.activate_product.open(41, 1);
            assert!(!may_capture(&bp));
            assert!(!workshop_qa_metadata_allowed(&bp, &page, modal(&bp, &page)));

            bp.active = false;
            assert!(!workshop_qa_metadata_allowed(&bp, &page, None));
            assert!(!workshop_qa_metadata_allowed(&bp, &Page::Tab(Tab::Home), None));
        }
    }

    #[cfg(test)]
    mod w28_state_tests {
        use super::*;
        #[test]
        fn w103_osk_language_snapshot_is_static_and_modal_scoped() {
            use super::super::osk_prefs::{OskInputLanguage, OskPreferences};
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open(Page::Search, 1.0);
            bp.query = "synthetic-private-draft".into();
            let snapshot = |bp: &BigPicture| {
                let page = bp.page();
                let modal = modal(bp, &page);
                let mut latest = None;
                update_running(&mut latest, None);
                let mut snapshot = latest.unwrap();
                snapshot.modal = modal;
                snapshot.osk_language = osk_language(bp, modal);
                snapshot.osk_preedit_len = osk_preedit_len(bp, modal);
                serde_json::to_value(snapshot).unwrap()
            };
            bp.osk.allow_pinyin(true);
            for (lang, expected) in [
                (OskInputLanguage::EnUsQwerty, "EnUsQwerty"),
                (OskInputLanguage::ZhCnPinyin, "ZhCnPinyin"),
                (OskInputLanguage::RuRu, "RuRu"),
            ] {
                bp.osk.apply_preferences(OskPreferences { enabled_languages: vec![lang], ..Default::default() });
                let json = snapshot(&bp);
                assert_eq!(json["modal"], "osk");
                assert_eq!(json["online"], false);
                assert_eq!(json["osk_language"], expected);
                assert_eq!(json["osk_preedit_len"], 0);
                assert!(json["focused_label"].is_null() && json["focused_id"].is_null());
                assert!(!json.to_string().contains(&bp.query));
            }
            bp.activate_product.open(41, 1);
            let json = snapshot(&bp);
            assert_eq!(json["modal"], "activate_product");
            assert!(json["osk_language"].is_null());
            assert!(json["osk_preedit_len"].is_null());
            assert!(osk_language(&bp, Some("pin_modal")).is_none());
            assert!(osk_language(&bp, Some("quick_access")).is_none());
            assert!(osk_preedit_len(&bp, Some("pin_modal")).is_none());
            assert!(osk_preedit_len(&bp, Some("quick_access")).is_none());
            bp.activate_product = Default::default();
            assert!(bp.close_osk());
            let json = snapshot(&bp);
            assert!(json["modal"].is_null() && json["osk_language"].is_null() && json["osk_preedit_len"].is_null());
        }

        #[test]
        fn event_updates_only_game_even_without_a_subsequent_frame() {
            let mut latest = Some(Snapshot { native_visit: None, render_readback: None, osk_trigger: None, cover_paint: None, search: SearchReport::default(), downloads_state: None, screen: "GameManage", tab: Some("Installed Files".into()),
                focused_id: Some("0x27".into()), focused_label: Some("Verify".into()), modal: None, online: false,
                osk_language: None, osk_preedit_len: None,
                decky_plugin: None, running_game: None,
                #[cfg(target_os = "linux")]
                decky_management: None });
            let original = serde_json::to_value(&latest).unwrap();
            update_running(&mut latest, Some(Game { app_id: 27, name: "Catalog game".into() }));
            assert_eq!(latest.as_ref().unwrap().running_game.as_ref().unwrap().app_id, 27);
            update_running(&mut latest, None);
            assert_eq!(serde_json::to_value(&latest).unwrap(), original);
            let mut before_first_paint = None;
            update_running(&mut before_first_paint, None);
            assert_eq!(before_first_paint.unwrap().screen, "Unknown");
        }
    }
    #[cfg(test)]
    mod w46_layer_tests {
        use super::*;
        use super::super::quick_access::{QuickAccess, Section};

        const PLAYING: LayerEpoch = LayerEpoch(1, true, 4);
        const REPLACEMENT: LayerEpoch = LayerEpoch(1, true, 5);

        fn candidate(label: &str, plugin: Option<&str>) -> LayerFrame {
            LayerFrame { epoch: PLAYING, snapshot: Snapshot { native_visit: None, render_readback: None,
                osk_trigger: None, cover_paint: None, search: SearchReport::default(), downloads_state: None, screen: "InGameQam",
                tab: Some(if plugin.is_some() { "Decky" } else { "System" }.to_owned()),
                focused_id: Some("0xaa".to_owned()),
                focused_label: Some(label.to_owned()),
                modal: Some("quick_access"),
                online: false,
                osk_language: None,
                osk_preedit_len: None,
                decky_plugin: plugin.map(str::to_owned),
                running_game: Some(Game { app_id: 27, name: "Catalog game".to_owned() }),
                #[cfg(target_os = "linux")]
                decky_management: None,
            }}
        }

        #[test]
        fn configure_ready_and_redraw_cannot_publish_unpresented_qam() {
            let mut drawer = LayerQam::default();
            let mut latest = Latest::default();
            drawer.ready(PLAYING); // Initial slot without a submitted frame.
            assert!(drawer.lease.is_none() && latest.visible().is_none());
            drawer.submitted(Some(candidate("System", None)));
            assert!(latest.visible().is_none());
            drawer.redraw(); // Rejected layout, not a presentation receipt.
            assert!(drawer.take_ready(PLAYING).is_none());
            drawer.submitted(Some(candidate("System", None)));
            let first = drawer.take_ready(PLAYING).unwrap();
            latest.show_layer(1, first);
            assert_eq!(latest.visible().unwrap().screen, "InGameQam");
            assert!(drawer.take_ready(PLAYING).is_none());
            drawer.submitted(Some(candidate("Power", Some("Plugin"))));
            drawer.retain_epoch(REPLACEMENT);
            assert!(drawer.take_ready(REPLACEMENT).is_none());
        }

        #[test]
        fn same_frame_root_and_game_only_writes_do_not_clobber_live_qam() {
            let mut latest = Latest::default();
            latest.show_layer(2, candidate("System", None));
            let mut root = candidate("Launcher", None).snapshot;
            root.screen = "Tab";
            root.modal = None;
            root.focused_id = None;
            latest.update_root(root, Some(PLAYING));
            latest.game_changed(PLAYING, Some(Game { app_id: 27, name: "Catalog game".to_owned() }));
            assert_eq!(latest.visible().unwrap().focused_label.as_deref(), Some("System"));

            let update = LayerQam::unchanged_frame(true, Some(candidate("Brightness", Some("Plugin")))).unwrap();
            latest.show_layer(2, update);
            let current = serde_json::to_value(latest.visible().unwrap()).unwrap();
            assert_eq!(current["tab"], "Decky");
            assert_eq!(current["decky_plugin"], "Plugin");
            assert_eq!(current["focused_id"], "0xaa");
            assert_eq!(current["focused_label"], "Brightness");
            assert_eq!(current["running_game"]["app_id"].as_u64(), Some(27));
            assert!(LayerQam::unchanged_frame(false, Some(candidate("Hidden", None))).is_none());

            let mut drawer = LayerQam::default();
            drawer.unchanged(false, Some(candidate("Hidden", None)));
            assert!(drawer.lease.is_none());
        }

        #[test]
        fn close_and_game_switch_cannot_revive_old_plugin() {
            let mut latest = Latest::default();
            latest.show_layer(4, candidate("Control", Some("Plugin")));
            assert!(!latest.remove_layer(3)); // stale owner cannot clear the live one
            assert!(latest.remove_layer(4));
            let fallback = latest.visible().unwrap();
            assert_eq!(fallback.screen, "Unknown");
            assert!(fallback.focused_id.is_none() && fallback.decky_plugin.is_none());

            latest.show_layer(5, candidate("Control", Some("Plugin")));
            latest.game_changed(REPLACEMENT, Some(Game { app_id: 28, name: "Next game".to_owned() }));
            let fallback = latest.visible().unwrap();
            assert!(fallback.focused_id.is_none() && fallback.decky_plugin.is_none());
            assert_eq!(fallback.running_game.as_ref().unwrap().app_id, 28);
            latest.game_changed(LayerEpoch(1, true, 6), None);
            assert!(latest.visible().unwrap().running_game.is_none());
        }

        #[test]
        fn w112_drawer_social_witnesses_are_registered_static_and_modal_scoped() {
            use super::super::{ChatTarget, PictureSurface};
            use super::super::focus::Place;
            let mut state = client::State::default();
            state.playing = Some(27);
            let ctx = egui::Context::default();
            let mut bp = BigPicture::game_drawer();
            bp.surface = PictureSurface::Pages;
            let target = ChatTarget::Friend(987654321);
            bp.open(Page::Friend(987654321), 1.0);
            let friend_cases = [
                (super::super::screens::friend_chat_id(), i18n::t!("Send a message").to_string()),
                (egui::Id::unique(("bp-friend-act", "invite0")), "invite_action".into()),
                (egui::Id::unique(("bp-friend-act", "invite1")), "invite_action".into()),
                (egui::Id::unique(("bp-friend-act", "join")), "join_game".into()),
                (egui::Id::unique(("bp-friend-act", "game")), "game_details".into()),
                (egui::Id::unique(("bp-friend-act", "profile")), "view_profile".into()),
            ];
            let witness = |bp: &BigPicture| {
                let frame = drawer_frame(DrawerView::Pages, bp, &state, &ctx).unwrap();
                serde_json::to_value(frame.snapshot).unwrap()
            };
            bp.focus.current = Some(friend_cases[0].0);
            assert!(witness(&bp)["focused_id"].is_null()); // not registered
            let mut out = ctx.run_ui(Default::default(), |ui| {
                for (id, _) in &friend_cases {
                    bp.focus.item(ui, *id, ui.max_rect(), ui.max_rect(), Place::Page);
                }
            });
            out.textures_delta.clear();
            for (id, ref label) in friend_cases {
                bp.focus.current = Some(id);
                let j = witness(&bp);
                assert_eq!(j["focused_id"], format!("0x{:016x}", id.value()));
                assert_eq!(j["focused_label"], label.as_str());
            }

            bp.open(Page::Chat(target), 2.0);
            bp.drafts.text = "synthetic-private-draft".into();
            let input = super::super::screens::chat_input_id();
            let emo = egui::Id::unique("bp-chat-emoticon");
            let send = super::super::screens::chat_send_id(target);
            let wrong_target = super::super::screens::chat_send_id(ChatTarget::Friend(41));
            let unknown = egui::Id::unique("synthetic-private-message");
            let mut out = ctx.run_ui(Default::default(), |ui| {
                for id in [input, emo, send, wrong_target, unknown] {
                    bp.focus.item(ui, id, ui.max_rect(), ui.max_rect(), Place::Page);
                }
            });
            out.textures_delta.clear();
            for (id, label) in [(input, "chat_input"), (emo, "emoticons"), (send, "send")] {
                bp.focus.current = Some(id);
                let j = witness(&bp);
                assert_eq!(j["focused_label"], label);
                assert_eq!(j["focused_id"], format!("0x{:016x}", id.value()));
                assert!(!j.to_string().contains("synthetic-private-draft"));
                assert!(!j.to_string().contains("987654321"));
            }
            for id in [wrong_target, unknown] {
                bp.focus.current = Some(id);
                let j = witness(&bp);
                assert!(j["focused_id"].is_null() && j["focused_label"].is_null());
            }
            bp.focus.current = Some(input);
            bp.chat_keys = true;
            let j = witness(&bp);
            assert_eq!(j["modal"], "osk");
            assert!(j["focused_id"].is_null() && j["focused_label"].is_null());
            bp.chat_keys = false;
            bp.activate_product.open(41, 1);
            let j = witness(&bp);
            assert_eq!(j["modal"], "activate_product");
            assert!(j["focused_id"].is_null() && j["focused_label"].is_null());
        }

        #[test]
        fn qa_state_w120_g11_keyboard_public_focus_is_real_fresh_and_private_safe() {
            use super::super::osk::{self, OskInput, OskState};
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
            let mut state = client::State::default();
            state.playing = Some(27);
            let mut bp = BigPicture::game_drawer();
            let mut keyboard = OskState::owned_game_layer_draft();
            keyboard.instant_menus = true;
            keyboard.nav_sounds = false;
            let key = |row: usize, col: usize| egui::Id::unique(("bp-osk-k", row, col));
            let q = key(1, 1);
            let d = key(2, 3);
            let view = DrawerView::Keyboard("manual_toggle", Some(("EnUsQwerty", 0)));
            let capture = |bp: &BigPicture, keyboard: &mut OskState, id, keys, now| {
                let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
                let mut snapshot = serde_json::Value::Null;
                ctx.run_ui(raw, |ui| {
                    clear_keyboard_focus(ui.ctx());
                    keyboard.focus.current = id;
                    let _ = osk::draw_overlay(keyboard, ui, &::ui::Theme::default(), 1.0, screen, now, "Insert text", OskInput::default());
                    record_keyboard_focus(ui.ctx(), keyboard, screen);
                    let receipt = drawer_frame(keys, bp, &state, ui.ctx()).unwrap();
                    snapshot = serde_json::to_value(receipt.snapshot).unwrap();
                    // An unpainted second read cannot reuse the receipt.
                    let second = serde_json::to_value(drawer_frame(view, bp, &state, ui.ctx()).unwrap().snapshot).unwrap();
                    assert!(second["focused_id"].is_null() && second["focused_label"].is_null());
                }).textures_delta.clear();
                snapshot
            };
            // Seed the actual layout, then observe the same registered key IDs
            // that the renderer and focus engine use, never a synthetic label.
            let _ = capture(&bp, &mut keyboard, None, view, 1.0);
            for (id, label, now) in [(q, "key_q", 1.3), (d, "key_d", 1.6), (key(2, 12), "osk_confirm", 1.9)] {
                let snapshot = capture(&bp, &mut keyboard, Some(id), view, now);
                assert_eq!(snapshot["focused_id"], format!("0x{:016x}", id.value()));
                assert_eq!(snapshot["focused_label"], label);
            }
            let private = capture(&bp, &mut keyboard, Some(q), DrawerView::Keyboard("steamworks_modal", None), 2.2);
            assert!(private["focused_id"].is_null() && private["focused_label"].is_null());
            bp.activate_product.open(41, 1);
            let private = capture(&bp, &mut keyboard, Some(q), view, 2.5);
            assert!(private["focused_id"].is_null() && private["focused_label"].is_null());
            // Candidate identities describe only their public slot, without
            // consulting the real word, spelling, draft or the field text.
            assert_eq!(keyboard_focus_label(egui::Id::unique(("bp-osk-pinyin", 2usize)), true, true).as_deref(), Some("candidate_slot_1"));
            assert!(keyboard_focus_label(egui::Id::unique(("bp-osk-pinyin", 2usize)), true, false).is_none());
            assert!(keyboard_focus_label(egui::Id::unique("unregistered"), true, true).is_none());
            // A pass that was painted but not presented cannot contribute to a
            // later pass even if its editor remains selected.
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(2.8), focused: true, ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
            ctx.run_ui(raw, |ui| {
                keyboard.focus.current = Some(q);
                let _ = osk::draw_overlay(&mut keyboard, ui, &::ui::Theme::default(), 1.0, screen, 2.8, "Insert text", OskInput::default());
                record_keyboard_focus(ui.ctx(), &keyboard, screen);
                assert!(ui.ctx().data(|d| d.get_temp::<KeyboardFocus>(keyboard_focus_key())).is_some());
                assert!(keyboard.open_extended_popup(q, screen, 'a'));
                record_keyboard_focus(ui.ctx(), &keyboard, screen);
                assert!(take_keyboard_focus(ui.ctx()).is_none());
                assert!(keyboard.extended_popup_cancel());
                record_keyboard_focus(ui.ctx(), &keyboard, screen);
                assert!(ui.ctx().data(|d| d.get_temp::<KeyboardFocus>(keyboard_focus_key())).is_some());
            }).textures_delta.clear();
            ctx.run_ui(Default::default(), |ui| assert!(take_keyboard_focus(ui.ctx()).is_none())).textures_delta.clear();
            keyboard.focus.current = Some(q);
            keyboard.focus.pause_frame();
            record_keyboard_focus(&ctx, &keyboard, screen);
            assert!(take_keyboard_focus(&ctx).is_none());
        }

        #[test]
        fn qa_state_odin_drawer_actual_variants_close_and_private_fields() {
            use super::super::{ChatTarget, PictureSurface};
            let mut state = client::State::default();
            state.playing = Some(27);
            let mut bp = BigPicture::game_drawer();
            let ctx = egui::Context::default();
            let mut latest = Latest::default();
            let mut present = |bp: &BigPicture, view| {
                let frame = drawer_frame(view, bp, &state, &ctx).expect("visible drawer frame");
                latest.show_layer(81, frame);
                let json = serde_json::to_value(latest.visible()).unwrap();
                assert_eq!(json["running_game"]["app_id"], 27);
                assert!(!json.to_string().contains("private-draft"));
                assert!(!json.to_string().contains("987654321"));
                assert!(latest.remove_layer(81));
                let closed = serde_json::to_value(latest.visible()).unwrap();
                assert!(closed["modal"].is_null() && closed["focused_label"].is_null()
                    && closed["osk_preedit_len"].is_null() && closed["osk_trigger"].is_null());
                json
            };
            bp.query = "private-draft".into();
            let j = present(&bp, DrawerView::Keyboard("manual_toggle", Some(("ZhCnPinyin", 2))));
            assert_eq!((&j["screen"], &j["modal"]), (&serde_json::json!("InGameKeyboard"), &serde_json::json!("osk")));
            assert_eq!(j["osk_language"], "ZhCnPinyin");
            assert_eq!(j["osk_preedit_len"], 2);
            assert_eq!(j["osk_trigger"], "manual_toggle");
            for trigger in ["steamworks_modal", "steamworks_floating"] {
                let j = present(&bp, DrawerView::Keyboard(trigger, None));
                assert_eq!(j["osk_trigger"], trigger);
                assert!(j["osk_preedit_len"].is_null() && j["osk_language"].is_null());
            }
            bp.open_menu(1.0);
            let j = present(&bp, DrawerView::Guide);
            assert!(j.get("osk_trigger").is_none());
            assert_eq!(j["screen"], "InGameGuide");
            assert_eq!(j["modal"], "left_menu");
            assert!(j["focused_label"].is_null()); // no rendered static row
            bp.menu = None;
            bp.surface = PictureSurface::Pages;
            bp.stack.push(Page::Tab(Tab::Friends));
            assert_eq!(present(&bp, DrawerView::Pages)["tab"], "Friends");
            bp.stack.push(Page::Friend(987654321));
            let j = present(&bp, DrawerView::Pages);
            assert_eq!(j["screen"], "Friend");
            assert!(j["focused_label"].is_null());
            let chat = egui::Id::unique(("bp-friend-act", "chat"));
            let invite = egui::Id::unique(("bp-friend-act", "invite0"));
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let row = ui.max_rect();
                bp.focus.item(ui, chat, row, row, super::super::focus::Place::Page);
                bp.focus.item(ui, invite, row, row, super::super::focus::Place::Page);
            });
            output.textures_delta.clear(); // Projection-only fixture; nothing is rendered.
            bp.focus.current = Some(chat);
            assert_eq!(present(&bp, DrawerView::Pages)["focused_label"], i18n::t!("Send a message").to_string());
            bp.focus.current = Some(invite);
            assert_eq!(present(&bp, DrawerView::Pages)["focused_label"], "invite_action");
            bp.stack.push(Page::Chat(ChatTarget::Friend(987654321)));
            bp.chat_keys = true;
            let j = present(&bp, DrawerView::Pages);
            assert_eq!(j["screen"], "Chat");
            assert_eq!(j["modal"], "osk");
            assert!(j["osk_language"].is_string() && j["osk_preedit_len"].is_number());
            bp.stack.clear(); bp.chat_keys = false;
            bp.surface = PictureSurface::Drawer;
            bp.quick_access = Some(QuickAccess::new(0.0, Section::System));
            assert_eq!(present(&bp, DrawerView::Qam)["screen"], "InGameQam");
            bp.chat_input_blocked = true;
            assert!(drawer_frame(DrawerView::Guide, &bp, &state, &ctx).is_none());
        }

        #[test]
        fn real_qam_projection_redacts_protected_editing() {
            let mut state = client::State::default();
            state.playing = Some(27);
            let mut bp = BigPicture::game_drawer();
            assert!(layer_frame(&bp, &state).is_none());
            bp.quick_access = Some(QuickAccess::new(0.0, Section::System));
            let first = layer_frame(&bp, &state).unwrap().snapshot;
            assert_eq!(first.screen, "InGameQam");
            assert_eq!(first.tab.as_deref(), Some("System"));
            assert_eq!(first.running_game.as_ref().unwrap().app_id, 27);

            bp.activate_product.open(1, 1);
            let protected = layer_frame(&bp, &state).unwrap().snapshot;
            assert_eq!(protected.modal, Some("quick_access"));
            assert!(protected.tab.is_none() && protected.decky_plugin.is_none());
            assert!(protected.focused_id.is_none() && protected.focused_label.is_none());
            assert_eq!(protected.running_game.unwrap().app_id, 27);
        }

        #[test]
        fn unset_environment_leaves_writer_uninitialized() {
            const CHILD: &str = "AURORA_TEST_QAM_QA_UNSET_CHILD";
            if std::env::var_os(CHILD).is_some() {
                assert!(std::env::var_os("AURORA_QA_STATE_FILE").is_none());
                let ctx = egui::Context::default();
                assert!(!ui_enabled(&ctx));
                sync_game(&client::State::default(), &ctx);
                assert!(WRITER.get().is_none() && TARGET.get().is_none());
                assert!(LATEST.lock().unwrap().visible().is_none());
                return;
            }

            let module = module_path!().split_once("::").unwrap().1;
            let filter = format!("{module}::unset_environment_leaves_writer_uninitialized");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &filter])
                .env_remove("AURORA_QA_STATE_FILE")
                .env(CHILD, "1")
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}");
        }
    }

    fn screen(page:&Page)->&'static str {
        match page {
            Page::Tab(..) => "Tab",
            Page::Game(..) => "Game",
            Page::GameManage(..) => "GameManage",
            Page::GameLanguage(..) => "GameLanguage",
            Page::HiddenGames(..) => "HiddenGames",
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::LocalCollections(..) => "LocalCollections",
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::DeviceCollections(..) => "DeviceCollections",
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::Workshop(..) => "Workshop",
            Page::LanguageUpdate(..) => "LanguageUpdate",
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::CancelDownload(..) => "CancelDownload",
            Page::Controller(..) => "Controller",
            Page::ControllerCalibration(..) => "ControllerCalibration",
            Page::Notifications => "Notifications",
            #[cfg(target_os = "linux")]
            Page::Compatibility(..) => "Compatibility",
            Page::StoreApp(..) => "StoreApp",
            Page::DiscoveryQueue(..) => "DiscoveryQueue",
            Page::Cart => "Cart",
            Page::Wishlist => "Wishlist",
            Page::Market(..) => "Market",
            Page::Review(..) => "Review",
            Page::News(..) => "News",
            Page::Search => "Search",
            Page::Shots(..) => "Shots",
            #[cfg(target_os = "linux")]
            Page::Media(..) => "Media",
            Page::Settings => "Settings",
            Page::Friend(..) => "Friend",
            Page::Profile(..) => "Profile",
            Page::ProfileGames(..) => "ProfileGames",
            Page::ProfileBadges(..) => "ProfileBadges",
            Page::ProfileCards(..) => "ProfileCards",
            Page::ProfileReviews(..) => "ProfileReviews",
            Page::ProfileGroups(..) => "ProfileGroups",
            Page::ProfileEdit => "ProfileEdit",
            Page::Group(..) => "Group",
            Page::Chat(..) => "Chat",
            Page::Voice(..) => "Voice",
            Page::Support(..) => "Support",
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::Broadcasts(..) => "Broadcasts",
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::CommunityNews(..) => "CommunityNews",
            Page::Embedded(..) => "Embedded",
            Page::Video(..) => "Video",
            Page::Install(..) => "Install",
        }
    }
    pub(super) fn safe_title(s:&str)->Option<String>{qa_text::label(s,120)}
}


// Keep the drawer on the same immutable projection layer as the Library body.
// The existing producer samples and checks owner/visit, catalog and filter
// inputs before each hit, with separate buckets for language collection.
fn cached_launcher_drawer_model(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame<'_>,
    collect_languages: bool,
) -> Option<std::sync::Arc<steam_ui::library::LibraryModel>> {
    if bp.in_game() || !bp.is_steam_skin() || bp.page() != Page::Tab(Tab::Library) {
        return None;
    }
    Some(screens::cached_library_model(bp, ui, f, collect_languages))
}

/// Accept either an ordinary overlay action or a completed filter draft,
/// never both. A malformed batch must not partially change the current view
/// or trigger a shortcut/game action.
fn library_overlay_actions(
    action: Option<steam_ui::library::LibraryAction>,
    close: bool,
    batch: Vec<steam_ui::library::LibraryAction>,
) -> Vec<steam_ui::library::LibraryAction> {
    use steam_ui::library::LibraryAction;
    if batch.is_empty() {
        return action.into_iter().collect();
    }
    if action.is_some() || !close || !batch.iter().all(|act| matches!(act,
        LibraryAction::ToggleDeckFilter(_) | LibraryAction::SetSteamOsFilter(_)
        | LibraryAction::ToggleControllerFull | LibraryAction::ToggleCategory(_)
        | LibraryAction::SetPlayed(_) | LibraryAction::SetFacetLanguage(_)
        | LibraryAction::SetInstallScope(_) | LibraryAction::ToggleTag(_)
        | LibraryAction::ClearFilters))
    {
        return Vec::new();
    }
    batch
}

#[cfg(test)]
#[test]
fn w52_library_drawer_projection_reuses_and_retires_live_cache() {
    use std::sync::Arc;
    use steam_ui::library::{LibraryModel, LibraryTab};

    // Same isolated demo-process harness as the other Big Picture frame tests.
    // No real profile, installed games, media, or connections.
    const CHILD: &str = "AURORA_W52_DRAWER_PROJECTION_CHILD";
    const DONE: &str = "W52_DRAWER_PROJECTION_OK";
    if std::env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir().unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let test = format!("{module}::w52_library_drawer_projection_reuses_and_retires_live_cache");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
            .env(CHILD, "1")
            .env("AURORA_WAYLAND_PROBE", "1")
            .env("RUST_MIN_STACK", "8388608");
        for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
            "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
            child.env(key, home.path());
        }
        let out = child.output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
        return;
    }

    let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
    store::disable_for_preview().unwrap();
    let ctx = egui::Context::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    let mut app = SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
    assert!(app.demo && app.local.games.is_empty());
    app.registry = extensions::Registry::default();
    let mut bp = BigPicture { active: true, tab: Tab::Library, ..Default::default() };
    bp.surface = PictureSurface::Launcher;
    bp.skin.set_skin(steam_skin_switch::ActiveSkin::SteamGameMode);
    bp.steam_library_tab = LibraryTab::AllGames;
    bp.page_since = 1.0;
    bp.page_focus_epoch = 7;

    fn read_projection(
        ctx: &egui::Context,
        bp: &mut BigPicture,
        app: &mut SteamApp,
        collect_languages: bool,
    ) -> Option<Arc<LibraryModel>> {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.0, 761.0));
        let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 120.0;
        let mut projection = None;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), time: Some(now), ..Default::default() },
            |ui| {
                let mut actions = Vec::new();
                let mut f = Frame { app, actions: &mut actions, t: Theme::default(),
                    s: 1.0, view, pad: 24.0, now, x: false, y: false, lb: false, rb: false,
                    lt: false, rt: false, start: false, stick_scroll: 0.0 };
                projection = cached_launcher_drawer_model(bp, ui, &mut f, collect_languages);
                assert!(actions.is_empty());
            },
        );
        out.textures_delta.clear();
        projection
    }

    let owner = model::account_to_steam_id(91);
    app.state = client::State::default();
    app.state.account = "synthetic-drawer".into();
    app.state.phase = client::state::Phase::LoggedIn;
    app.state.link = client::Link::Online;
    app.state.steam_id = owner;
    app.state.launch_epoch = 1;

    const FIRST: model::AppId = 1_800_000;
    const LEN: u32 = 12_288;
    let entry = |app_id| model::OwnedApp {
        app_id, name: format!("Synthetic library title {app_id}"), kind: "game".into(),
        supported_languages: vec!["english".into()], ..Default::default()
    };
    app.state.apps = Some((FIRST..FIRST + LEN).map(|id| (id, entry(id))).collect());
    app.apps_rev = 1;
    let filter = read_projection(&ctx, &mut bp, &mut app, true).unwrap();
    let sort = read_projection(&ctx, &mut bp, &mut app, false).unwrap();
    assert_eq!(filter.games.len(), LEN as usize);
    assert_eq!(filter.filter_scope.as_ref().unwrap().owner, owner);
    assert!(filter.gap16_languages.iter().any(|lang| lang == "english"));
    assert!(sort.gap16_languages.is_empty());

    // Hold real Arcs so cutting the allocation at this call site is tested,
    // rather than detecting cache-hit timing or relying on reused addresses.
    assert!(!Arc::ptr_eq(&filter, &sort));
    for _ in 0..120 {
        assert!(Arc::ptr_eq(&filter, &read_projection(&ctx, &mut bp, &mut app, true).unwrap()));
        assert!(Arc::ptr_eq(&sort, &read_projection(&ctx, &mut bp, &mut app, false).unwrap()));
    }

    // The normal Apps event also bumps apps_rev on an equal-size replacement.
    let apps = app.state.apps.as_mut().unwrap();
    assert!(apps.remove(&FIRST).is_some());
    assert!(apps.insert(FIRST + LEN, entry(FIRST + LEN)).is_none());
    assert_eq!(apps.len(), LEN as usize);
    app.apps_rev += 1;
    let replaced = read_projection(&ctx, &mut bp, &mut app, true).unwrap();
    let replaced_sort = read_projection(&ctx, &mut bp, &mut app, false).unwrap();
    assert!(!Arc::ptr_eq(&filter, &replaced));
    assert!(!Arc::ptr_eq(&sort, &replaced_sort));
    assert!(!replaced.games.iter().any(|r| r.app_id == FIRST));
    assert!(replaced.games.iter().any(|r| r.app_id == FIRST + LEN));

    bp.page_since = 2.0;
    bp.page_focus_epoch += 1;
    let visit = read_projection(&ctx, &mut bp, &mut app, true).unwrap();
    assert!(!Arc::ptr_eq(&replaced, &visit));
    assert_eq!(visit.filter_scope.as_ref().unwrap().epoch, bp.page_focus_epoch);
    app.state.launch_epoch += 1;
    let login = read_projection(&ctx, &mut bp, &mut app, true).unwrap();
    assert!(!Arc::ptr_eq(&visit, &login));
    app.state.steam_id = model::account_to_steam_id(92);
    let other_owner = read_projection(&ctx, &mut bp, &mut app, true).unwrap();
    assert!(!Arc::ptr_eq(&login, &other_owner));
    assert_eq!(other_owner.filter_scope.as_ref().unwrap().owner, app.state.steam_id);
    app.exiting = true;
    let retired = read_projection(&ctx, &mut bp, &mut app, true).unwrap();
    assert!(!Arc::ptr_eq(&other_owner, &retired));
    assert!(retired.filter_scope.is_none());

    bp.surface = PictureSurface::Drawer;
    assert!(read_projection(&ctx, &mut bp, &mut app, false).is_none());
    bp.surface = PictureSurface::Launcher;
    bp.tab = Tab::Home;
    assert!(read_projection(&ctx, &mut bp, &mut app, false).is_none());
    bp.tab = Tab::Library;
    bp.skin.set_skin(steam_skin_switch::ActiveSkin::AuroraDefault);
    assert!(read_projection(&ctx, &mut bp, &mut app, false).is_none());
    println!("{DONE}");
}

#[cfg(test)]
#[test]
fn w09_library_host_drains_only_completed_ordered_filter_batches() {
    use steam_ui::library::LibraryAction;
    let actions = vec![LibraryAction::ClearFilters, LibraryAction::ToggleCategory(12),
        LibraryAction::SetPlayed(Some(true))];
    assert_eq!(library_overlay_actions(None, true, actions.clone()), actions);
    assert!(library_overlay_actions(None, false, actions.clone()).is_empty());
    assert!(library_overlay_actions(Some(LibraryAction::OpenSort), true, actions).is_empty());
    let shortcut = egui::Id::unique(("w11-filter-batch-shortcut", 7_u64));
    assert!(library_overlay_actions(None, true, vec![LibraryAction::ClearFilters,
        LibraryAction::OpenShortcut { owner: 7, key: shortcut }]).is_empty());
    assert!(library_overlay_actions(None, true, vec![LibraryAction::ClearFilters,
        LibraryAction::StopShortcut { owner: 7, key: shortcut, launch_id: 42 }]).is_empty());
    assert_eq!(library_overlay_actions(Some(LibraryAction::OpenSort), false, Vec::new()),
        vec![LibraryAction::OpenSort]);
}

#[cfg(test)]
mod w08_voice_navigation_tests {
    use super::*;
    use model::voice::VoiceSessionScope;
    use steam_ui::VoiceRoute;

    fn online() -> client::State {
        let mut state = client::State::default();
        state.steam_id = model::account_to_steam_id(6);
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedIn;
        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id, epoch: 1 });
        state
    }

    #[test]
    fn w15_qam_voice_return_uses_actual_configure_and_launch() {
        let mut state = online();
        state.launch_epoch = 7;
        state.playing = Some(19);
        state.playing_revision = 11;
        let ctx = egui::Context::default();
        publish_qam_configure_generation(&ctx, Some(55));
        let origin = QamVoiceOrigin { scope: state.voice_session_scope.unwrap(), launch_epoch: 7,
            game: Some(19), revision: 11, configure: Some(55), surface: PictureSurface::Drawer,
            route: VoiceRoute::Friends(None), depth: 0 };
        assert!(origin.matches(&state, &ctx));
        publish_qam_configure_generation(&ctx, Some(56));
        assert!(!origin.matches(&state, &ctx));
        publish_qam_configure_generation(&ctx, Some(55));
        state.playing_revision = 12;
        assert!(!origin.matches(&state, &ctx));
        state.playing_revision = 11;
        state.voice_session_scope = None;
        assert!(!origin.matches(&state, &ctx));
        publish_qam_configure_generation(&ctx, None);
        assert_eq!(qam_visible_configure_generation(&ctx, true), None);
    }

    #[test]
    fn w08_voice_navigation_header_returns_to_origin_and_stale_scope_closes() {
        let mut bp = BigPicture::default();
        let mut state = online();
        bp.tab = Tab::Library;
        let header = steam_ui::chrome::top_voice_id();
        bp.focus.current = Some(header);
        assert!(bp.open_voice(&state, VoiceRoute::Friends(None), 1.0, true));
        assert_eq!(bp.page(), Page::Voice(state.voice_session_scope.unwrap(), VoiceRoute::Friends(None)));
        assert_eq!(bp.stack.len(), 1);
        assert!(bp.open_voice(&state, VoiceRoute::Friends(None), 1.1, true));
        assert_eq!(bp.stack.len(), 1);
        bp.back(2.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert_eq!(bp.focus.current, Some(header));
        assert!(bp.open_voice(&state, VoiceRoute::Friends(None), 3.0, true));
        state.voice_session_scope.as_mut().unwrap().epoch += 1;
        bp.sync_voice_routes(&state, 4.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert_eq!(bp.focus.current, Some(header));
        state.voice_session_scope = None;
        assert!(!bp.open_voice(&state, VoiceRoute::Friends(None), 5.0, true));
    }
}

#[cfg(test)]
mod w11_foreground_tests {
    use super::*;
    use focus_arbitrator::{FocusArbitratorState,FocusEvent,ForegroundLayer};
    #[test]
    fn same_frame_modal_replacement_keeps_exactly_one_owner_and_restores_drawer() {
        let mut focus=FocusArbitratorState::new();
        focus.apply_event(FocusEvent::OpenLeftMenu);
        focus.reconcile_modal_owner(true,false);
        focus.reconcile_modal_owner(true,false);
        assert_eq!(focus.active_layer(),ForegroundLayer::ModalDialog);
        assert_eq!(focus.layer_stack().iter().filter(|l| **l==ForegroundLayer::ModalDialog).count(),1);
        focus.reconcile_modal_owner(false,false);
        assert_eq!(focus.active_layer(),ForegroundLayer::LeftSteamMenu);
    }
    #[test]
    fn simultaneous_launch_back_beats_confirm_and_direction() {
        let mut bp=BigPicture::default();
        bp.queued.extend([Press::A,Press::Move(Dir::Right),Press::B,Press::A]);
        assert_eq!(bp.take_launch_progress_pad(),(0,false,true));
        assert!(bp.queued.is_empty());
    }
}

#[cfg(test)]
mod w52_profile_visit_tests {
    use super::*;

    #[test]
    fn profile_reentry_keeps_each_exact_opener_and_scroll() {
        let mut bp = BigPicture::default();
        let a = Page::Profile(20);
        let b = Page::Profile(30);
        let outer_opener = Id::unique("fixture-outer-opener");
        let friend_opener = Id::unique("fixture-friend-opener");
        let inner_other = Id::unique("fixture-inner-other");
        bp.open(a.clone(), 1.0);
        bp.focus.current = Some(outer_opener);
        let outer_key = bp.page_state_key();
        bp.scroll.entry(format!("{outer_key}/page")).or_default().pos = 63.0;
        bp.open(b.clone(), 2.0);
        bp.focus.current = Some(friend_opener);
        let friend_key = bp.page_state_key();
        bp.scroll.entry(format!("{friend_key}/page")).or_default().pos = 29.0;
        bp.open(a.clone(), 3.0);
        let inner_key = bp.page_state_key();
        assert_ne!(inner_key, outer_key);
        assert_eq!(bp.focus.current, None);
        bp.focus.current = Some(inner_other);
        bp.scroll.entry(format!("{inner_key}/page")).or_default().pos = 85.0;

        bp.back(4.0);
        assert_eq!(bp.page(), b);
        assert_eq!(bp.focus.current, Some(friend_opener));
        assert_eq!(bp.scroll[&format!("{friend_key}/page")].pos, 29.0);
        bp.open(a.clone(), 4.5);
        assert_eq!(bp.page_state_key(), inner_key);
        assert_eq!(bp.focus.current, None, "fresh re-entry does not inherit a popped visit");
        assert!(!bp.scroll.contains_key(&format!("{inner_key}/page")));
        bp.back(4.75);
        bp.back(5.0);
        assert_eq!(bp.page(), a);
        assert_eq!(bp.focus.current, Some(outer_opener));
        assert_eq!(bp.scroll[&format!("{outer_key}/page")].pos, 63.0);
    }

}
