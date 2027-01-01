//! The Community home: built around what players do, in three sections:
//!
//! - **Friends activity**: your friends' screenshots, artwork, reviews,
//!   achievements, new games and posts, as a feed, plus posting your own status.
//! - **Explore**: the community-wide feed of popular and recent screenshots,
//!   artwork, broadcasts, videos, Workshop items, guides and reviews.
//! - **Developers**: news from the developers of the games you play, and
//!   announcements of games you follow.
//!
//! Also includes the Discussions landing and links to Aurora's Friends & Chat
//! page, Workshop, Market listings, and Broadcasts.
//!
//! Ported and adapted from upstream SteamInRust (PR #101 & PR #107 by madonchik123).

mod demo_data;

pub use demo_data::events as demo_events;

use crate::builtin::hub::{self, post};
use client::feed::{ExploreQuery, Post, PostKind, Section};
use client::hub::{News, Request, NEWS_LIST, NEWS_SUMMARY};
use client::{Command, Event, State};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use model::{AppId, art};
use std::collections::HashSet;
use ui::widgets::EditMenu;
use ui::{Theme, icons, widgets as w};

/// The page's id.
pub const PAGE: &str = "community_home";

/// How many days of friends' activity show at first (one page is a day).
const FIRST_DAYS: usize = 7;
/// Games whose news the Developers section reads.
const NEWS_GAMES: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Part {
    #[default]
    Friends,
    Explore,
    Developers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarTab {
    Home,
    Discussions,
    Workshop,
    Market,
    Broadcasts,
    FriendsChat,
}

/// Filters of the friends feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FriendFilter {
    #[default]
    All,
    Screenshots,
    Artwork,
    Workshop,
    Reviews,
    Achievements,
    Games,
    Posts,
}

impl FriendFilter {
    const ALL: [FriendFilter; 8] = [
        FriendFilter::All,
        FriendFilter::Screenshots,
        FriendFilter::Artwork,
        FriendFilter::Workshop,
        FriendFilter::Reviews,
        FriendFilter::Achievements,
        FriendFilter::Games,
        FriendFilter::Posts,
    ];

    fn label(self) -> String {
        match self {
            FriendFilter::All => t!("All"),
            FriendFilter::Screenshots => t!("Screenshots"),
            FriendFilter::Artwork => t!("Artwork"),
            FriendFilter::Workshop => t!("Workshop"),
            FriendFilter::Reviews => t!("Reviews"),
            FriendFilter::Achievements => t!("Achievements"),
            FriendFilter::Games => t!("New games"),
            FriendFilter::Posts => t!("Posts"),
        }
        .to_string()
    }

    fn keeps(self, p: &Post) -> bool {
        match self {
            // Game announcements belong to Developers.
            FriendFilter::All => p.kind != PostKind::Announcement,
            FriendFilter::Screenshots => matches!(p.kind, PostKind::Screenshot | PostKind::Video),
            FriendFilter::Artwork => p.kind == PostKind::Artwork,
            FriendFilter::Workshop => matches!(p.kind, PostKind::Workshop | PostKind::Guide),
            FriendFilter::Reviews => p.kind == PostKind::Review,
            FriendFilter::Achievements => p.kind == PostKind::Achievement,
            FriendFilter::Games => p.kind == PostKind::Purchase,
            FriendFilter::Posts => matches!(p.kind, PostKind::Status | PostKind::Other),
        }
    }
}

fn section_label(s: Section) -> String {
    match s {
        Section::All => t!("All"),
        Section::Screenshots => t!("Screenshots"),
        Section::Artwork => t!("Artwork"),
        Section::Broadcasts => t!("Broadcasts"),
        Section::Videos => t!("Videos"),
        Section::Workshop => t!("Workshop"),
        Section::Guides => t!("Guides"),
        Section::Reviews => t!("Reviews"),
    }
    .to_string()
}

/// Which news the Developers section shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DevFilter {
    #[default]
    All,
    Played,
    Followed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum View {
    #[default]
    Home,
    Discussions,
}

#[derive(Default)]
pub struct CommunityHome {
    owner: Option<model::SteamId>,
    edit_epoch: u64,
    view: View,
    part: Part,
    friend_filter: FriendFilter,
    explore_section: Section,
    explore_recent: bool,
    /// Pages of the community-wide feed shown.
    explore_pages: u32,
    /// Days of friends' activity shown.
    days: usize,
    dev_filter: DevFilter,
    /// Requests already sent (until "Try again").
    asked: std::collections::HashMap<String, std::time::Instant>,
    search: String,
    bar_search: String,
    /// Scroll back to the top on the next frame.
    to_top: bool,
    /// The status you're writing for your friends.
    status: StatusBox,
    /// Optional runtime/context for native Steam Broadcast HLS playback.
    rt: Option<tokio::runtime::Handle>,
    egui: Option<egui::Context>,
    /// Active in-app Steam Broadcast player modal.
    broadcast: Option<BroadcastModal>,
    broadcast_drawn: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pad_broadcast: Option<(model::SteamId, u64)>,
}

struct BroadcastLoad {
    reply: std::sync::mpsc::Receiver<Result<BroadcastStream, String>>,
    task: tokio::task::JoinHandle<()>,
}

impl BroadcastLoad {
    fn start(rt: &tokio::runtime::Handle, egui: Option<egui::Context>, steam_id: u64) -> Self {
        let (send, reply) = std::sync::mpsc::channel();
        let task = rt.spawn(async move {
            let res = fetch_broadcast_stream(steam_id).await;
            if send.send(res).is_ok() && let Some(c) = egui {
                c.request_repaint();
            }
        });
        Self { reply, task }
    }
}

impl Drop for BroadcastLoad {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum BroadcastState {
    Loading(BroadcastLoad),
    Playing { stream: BroadcastStream, player: video::live::LivePlayer },
    Failed(String),
}

struct BroadcastStream {
    hls_url: String,
    auth_params: String,
    title: String,
    viewers: u64,
}

struct BroadcastModal {
    steam_id: u64,
    page_url: String,
    state: BroadcastState,
    sound: video::live::LiveSound,
}

impl BroadcastModal {
    fn stalled(&self, ctx: &egui::Context) -> bool {
        matches!(&self.state, BroadcastState::Playing { player, .. }
            if player.error().is_none() && !player.ended() && player.video_stalled(ctx))
    }

    fn can_retry(&self, stalled: bool) -> bool {
        match &self.state {
            BroadcastState::Loading(_) => false,
            BroadcastState::Failed(_) => true,
            BroadcastState::Playing { player, .. } => stalled || player.ended() || player.error().is_some(),
        }
    }

    fn retry(&mut self, ctx: &egui::Context, load: impl FnOnce(u64) -> BroadcastLoad) {
        // A decoder may have recovered between rendering and activation.
        if !self.can_retry(self.stalled(ctx)) {
            return;
        }
        if let BroadcastState::Playing { player, .. } = &self.state {
            self.sound = player.sound();
        }
        // Fetch fresh metadata instead of replaying the old signed URL.
        self.state = BroadcastState::Loading(load(self.steam_id));
        ctx.request_repaint();
    }
}

/// Extract the broadcaster SteamID64 from a Steam broadcast URL
/// (`https://steamcommunity.com/broadcast/watch/7656119...`).
fn broadcast_steam_id(url: &str) -> Option<u64> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    if parsed.scheme() != "https" || !parsed.host_str().is_some_and(|h| h.eq_ignore_ascii_case("steamcommunity.com")) {
        return None;
    }
    let rest = parsed.path().strip_prefix("/broadcast/watch/")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let id: u64 = digits.parse().ok()?;
    (id > 0).then_some(id)
}

async fn fetch_broadcast_stream(steam_id: u64) -> Result<BroadcastStream, String> {
    static HTTP: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(12))
            .user_agent("Mozilla/5.0 Aurora")
            .build()
            .unwrap_or_default()
    });
    let url = format!("https://steamcommunity.com/broadcast/getbroadcastmpd/?steamid={steam_id}&broadcastid=0&viewertoken=0&sessionid=");
    let v: serde_json::Value = HTTP
        .get(&url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let hls = v
        .get("hls_url")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            let status = v.get("success").and_then(|s| s.as_str()).unwrap_or("offline");
            format!("Broadcast stream unavailable ({status})")
        })?;
    let hls = video::live::validate_live_hls_url(hls)?;
    let auth_params = v
        .get("cdn_auth_url_parameters")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let title = v.get("title").and_then(|s| s.as_str()).unwrap_or("").to_string();
    let viewers = v
        .get("num_viewers")
        .or_else(|| v.get("num_view"))
        .and_then(|n| n.as_u64().or_else(|| n.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(0);
    Ok(BroadcastStream { hls_url: hls, auth_params, title, viewers })
}

/// The "post a status" box at the top of your friends' activity, like
/// Steam's activity page has.
#[derive(Default)]
struct StatusBox {
    text: String,
    /// The game it's tagged with.
    game: Option<(AppId, String)>,
    /// Typed in the game menu's search.
    game_search: String,
    /// Only an actual C02 engine ticket owns a real request.
    sending: Option<PendingStatus>,
    edit_revision: u64,
    last_settled_attempt: u64,
    unknown: Option<UnconfirmedStatus>,
    error: Option<String>,
    /// Confirmed posts, or demo-only local posts, until feed readback contains them.
    posted: Vec<Post>,
    refresh_ticket: Option<client::StatusPostTicket>,
}

struct StatusDraftStamp {
    raw: String,
    app: Option<AppId>,
    revision: u64,
}

struct SubmittedStatus {
    ticket: client::StatusPostTicket,
    draft: StatusDraftStamp,
    post: Post,
}

struct PendingStatus {
    handle: client::StatusPostPending,
    submission: SubmittedStatus,
}

/// An uncertain send is never an invitation to automatically post again.
/// A separate explicit review action can unlock the same draft.
struct UnconfirmedStatus {
    owner: model::SteamId,
    app: Option<AppId>,
    text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusDecision { Ignored, Confirmed, Rejected, Unknown }

fn current_status_scope(state: &State, ticket: &client::StatusPostTicket, lang: &str) -> bool {
    state.online() && state.phase == client::state::Phase::LoggedIn
        && state.account != "demo" && !state.account.is_empty()
        && ticket.owner != 0 && ticket.launch_epoch != 0
        && ticket.owner == state.steam_id && ticket.launch_epoch == state.launch_epoch
        && ticket.language == lang && ticket.app_id != Some(0) && ticket.attempt != 0
}

impl StatusBox {
    fn app_id(&self) -> Option<AppId> { self.game.as_ref().map(|(app,_)| *app) }
    fn changed(&mut self) { self.edit_revision = self.edit_revision.saturating_add(1); }
    fn draft(&self) -> Option<StatusDraftStamp> {
        let text = self.text.trim();
        if text.is_empty() || text.chars().count() > 1000 || self.app_id() == Some(0) { return None; }
        Some(StatusDraftStamp { raw: self.text.clone(), app: self.app_id(), revision: self.edit_revision })
    }
    fn same_draft(&self, draft: &StatusDraftStamp) -> bool {
        self.edit_revision == draft.revision && self.text == draft.raw && self.app_id() == draft.app
    }
    fn clear_confirmed_draft(&mut self) {
        self.text.clear();
        self.game = None;
        self.changed();
    }
    fn review_required(&self, owner: model::SteamId) -> bool {
        self.unknown.as_ref().is_some_and(|old| old.owner == owner
            && old.app == self.app_id() && old.text == self.text.trim())
    }
    fn remember_unknown(&mut self, sent: &SubmittedStatus) {
        self.unknown = Some(UnconfirmedStatus { owner: sent.ticket.owner, app: sent.draft.app,
            text: sent.draft.raw.trim().to_owned() });
        self.error = Some(t!("Steam did not confirm whether the status was posted. Check your activity before trying again.").to_owned());
    }
    fn settle(&mut self, state: &State, language: &str, sent: &SubmittedStatus,
        done: client::StatusPostCompletion) -> StatusDecision {
        use client::feed::StatusPostReceipt as R;
        if !current_status_scope(state, &sent.ticket, language)
            || done.ticket != sent.ticket || done.ticket.app_id != sent.draft.app
            || done.ticket.attempt <= self.last_settled_attempt {
            return StatusDecision::Ignored;
        }
        self.last_settled_attempt = done.ticket.attempt;
        match done.receipt {
            R::Confirmed => {
                self.posted.push(sent.post.clone());
                if self.same_draft(&sent.draft) { self.clear_confirmed_draft(); }
                if self.unknown.as_ref().is_some_and(|old| old.owner == sent.ticket.owner
                    && old.app == sent.draft.app && old.text == sent.draft.raw.trim()) {
                    self.unknown = None;
                }
                self.error = None;
                self.refresh_ticket = Some(sent.ticket.clone());
                StatusDecision::Confirmed
            }
            R::Rejected { reason } => {
                self.error = Some(t!("Couldn't post your status: {error}", error = i18n::tr_dyn(&reason)));
                StatusDecision::Rejected
            }
            R::Unknown { .. } => {
                self.remember_unknown(sent);
                StatusDecision::Unknown
            }
        }
    }
}

impl CommunityHome {
    pub fn new(rt: tokio::runtime::Handle, egui: egui::Context) -> Self {
        Self { rt: Some(rt), egui: Some(egui), ..Default::default() }
    }

    fn open_broadcast(&mut self, steam_id: u64, page_url: String) {
        let Some(rt) = self.rt.clone() else {
            crate::links::open_http(&page_url);
            return;
        };
        self.broadcast = Some(BroadcastModal {
            steam_id, page_url, sound: Default::default(),
            state: BroadcastState::Loading(BroadcastLoad::start(&rt, self.egui.clone(), steam_id)),
        });
    }

    pub(crate) fn close_broadcast(&mut self) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.pad_broadcast = None; }
        self.broadcast_drawn = false;
        self.broadcast = None;
    }

    fn finish_broadcast_frame(&mut self) {
        // Registry ticks follow page rendering, including frames owned by
        // Big Picture. Do not keep playing behind a different page.
        if !std::mem::take(&mut self.broadcast_drawn) {
            self.close_broadcast();
        }
    }

    fn send(&mut self, ctx: &mut Ctx, key: String, cmd: impl FnOnce() -> Command) {
        let retry = std::time::Duration::from_secs(15);
        if self.asked.get(&key).is_none_or(|sent| sent.elapsed() >= retry) {
            self.asked.retain(|_, sent| sent.elapsed() < retry);
            self.asked.insert(key, std::time::Instant::now());
            ctx.send(cmd());
        }
    }

    fn request_game_news(&self, ctx: &Ctx, app: AppId, count: u32, retry: bool) -> bool {
        let state = ctx.state;
        if !state.online() || state.phase != client::state::Phase::LoggedIn || state.account == "demo" { return false; }
        let lang = i18n::language().steam_name();
        let Some(request) = state.hub.request_news(state.steam_id, app, lang, count, retry) else { return false; };
        ctx.send(Command::Hub(request));
        true
    }

    fn feed_error(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, msg: &str, key: String, request: Request) {
        // Reuse the missing-page throttle. An actual response unlocks retry immediately.
        if let Some(wait) = self.asked.get(&key).and_then(|at| std::time::Duration::from_secs(15).checked_sub(at.elapsed())) {
            w::loading(ui, t, t!("Loading…"));
            ui.ctx().request_repaint_after(wait);
        } else if error(ui, t, msg) {
            self.send(ctx, key, || Command::Hub(request));
        }
    }

    fn open(&mut self, ui: &Ui, ctx: &mut Ctx, click: post::Click) {
        match click {
            post::Click::Open(url) => {
                if let Some(id) = broadcast_steam_id(&url) {
                    if !broadcast_hidden(ui.ctx()) && crate::bigpicture::handoff::focused(ui.ctx()) {
                        self.open_broadcast(id, url);
                    }
                    return;
                }
                match hub::route(&url) {
                    Some(v) => {
                        let (page, arg) = v.to_page();
                        ctx.navigate(&page, arg);
                    }
                    None => {
                        crate::links::open_page(ui.ctx(), &url);
                    }
                }
            }
            post::Click::Hub(app) => ctx.navigate("hub", Some(app.to_string())),
            post::Click::Store(app) => ctx.navigate("store", Some(format!("app:{app}"))),
            post::Click::Profile(id) => ctx.navigate("profile", Some(id.to_string())),
            post::Click::News(app) => ctx.navigate("hub", Some(format!("{app}/news"))),
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl CommunityHome {
    pub(crate) fn pad_news_wait(&self, ctx: &Ctx, owner: model::SteamId, app: AppId) -> Option<std::time::Duration> {
        if ctx.state.steam_id != owner || !ctx.state.online() { return None; }
        ctx.state.hub.news_read(owner, app, i18n::language().steam_name(), NEWS_LIST, false).wait
    }

    pub(crate) fn pad_news(&mut self, ctx: &mut Ctx, owner: model::SteamId, app: AppId, retry: bool) -> bool {
        if app == 0 || ctx.state.steam_id != owner { return false; }
        self.request_game_news(ctx, app, NEWS_LIST, retry) || self.pad_news_wait(ctx, owner, app).is_some()
    }

    pub(crate) fn pad_feed(&mut self, ctx: &mut Ctx, query: ExploreQuery) {
        self.send(ctx, format!("explore:{}", query.key()), || Command::Hub(Request::Explore(query)));
    }

    pub(crate) fn pad_open(&mut self, owner: model::SteamId, id: u64) -> bool {
        // The controller path never falls back to the external browser.
        if self.rt.is_none() || owner == 0 || id == 0 {
            return false;
        }
        self.open_broadcast(id, format!("https://steamcommunity.com/broadcast/watch/{id}"));
        self.pad_broadcast = Some((owner, id));
        self.broadcast_drawn = true;
        true
    }

    pub(crate) fn pad_show(&mut self, ui: &mut Ui, theme: &Theme, key: (model::SteamId, u64), pause: bool, mute: bool, retry: bool) -> bool {
        if self.pad_broadcast != Some(key) || !self.broadcast.as_ref().is_some_and(|m| m.steam_id == key.1) {
            return false;
        }
        if broadcast_hidden(ui.ctx()) {
            self.close_broadcast();
            return false;
        }
        if !ui.is_enabled() {
            // Let the drawer own input and paint over the player.
            self.broadcast_drawn = true;
            return true;
        }
        if let Some(BroadcastModal { state: BroadcastState::Playing { player, .. }, .. }) = &self.broadcast
            && player.has_frame() && !player.ended()
        {
            if pause {
                player.toggle_pause();
            }
            if mute {
                player.toggle_mute();
            }
        }
        self.draw_broadcast(ui, theme, Some(retry));
        self.broadcast.is_some()
    }
}

// A reconnect emits LoggedIn again. Preserve unsent input for that viewer,
// but never let the next login inherit drafts, request locks or dialogs.
pub(super) fn viewer_changed(owner: &mut Option<model::SteamId>, event: &Event) -> bool {
    match event {
        Event::LoggedIn { steam_id, .. } => owner.replace(*steam_id).is_some_and(|old| old != *steam_id),
        Event::LoggedOut { .. } | Event::ConnectionError { .. } | Event::LoginFailed(_) => {
            *owner = None;
            true
        }
        _ => false,
    }
}

impl Extension for CommunityHome {
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn tick(&mut self, ctx: &mut Ctx) {
        self.finish_broadcast_frame();
        self.settle_status(ctx);
    }

    fn manifest(&self) -> Manifest {
        Manifest {
            id: "community_home",
            name: "Community",
            author: "Aurora",
            description: "Friends activity, community content and developer news",
            core: true,
            ..Manifest::DEFAULT
        }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new(PAGE, "Community", icons::USERS_THREE).main().order(30)]
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        // Subpages share the same registry entry and may never miss a tick.
        let previous = (self.view, self.part, self.explore_section);
        self.to_top = true;
        match arg.unwrap_or_default() {
            "discussions" => self.view = View::Discussions,
            "broadcasts" => {
                self.view = View::Home;
                self.part = Part::Explore;
                self.explore_section = Section::Broadcasts;
                self.explore_pages = 1;
            }
            "explore" => (self.view, self.part) = (View::Home, Part::Explore),
            "developers" => (self.view, self.part) = (View::Home, Part::Developers),
            "friends" => (self.view, self.part) = (View::Home, Part::Friends),
            _ => self.view = View::Home,
        }
        if previous != (self.view, self.part, self.explore_section) {
            self.close_broadcast();
        }
    }

    fn on_event(&mut self, event: &Event, ctx: &mut Ctx) {
        // Registry delivers these lifecycle events to CommunityHome even when
        // another view owns the screen. Same-account re-login is a new book.
        if matches!(event, Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::LoginCancelled
            | Event::ConnectionError { .. } | Event::LoginFailed(_))
            || matches!(event, Event::Link(link) if !matches!(link, client::Link::Online))
        {
            ctx.state.hub.retire_news();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.pad_broadcast.is_some()
            && (matches!(event, Event::LoggedIn { .. } | Event::LoginCancelled)
                || matches!(event, Event::Link(link) if !matches!(link, client::Link::Online)))
        {
            self.close_broadcast();
        }
        if viewer_changed(&mut self.owner, event) {
            // TextEdit keeps undo and focus by widget ID beyond the String lifetime.
            *self = Self {
                owner: self.owner,
                edit_epoch: self.edit_epoch.wrapping_add(1),
                rt: self.rt.take(),
                egui: self.egui.take(),
                ..Default::default()
            };
        }
        match event {
            // Signed in again (or as someone else): load the feeds afresh.
            Event::LoggedIn { .. } => self.asked.clear(),
            // The old unscoped Hub status event belongs to other/legacy
            // surfaces. It has no authority over this draft or its refresh.
            Event::Hub(client::hub::Response::StatusPosted { .. }) => {}
            Event::Hub(client::hub::Response::Activity { start, result }) => {
                self.asked.remove(&format!("activity:{start}"));
                if *start == 0
                    && let Some(ticket) = self.status.refresh_ticket.as_ref()
                    && current_status_scope(ctx.state, ticket, i18n::language().steam_name())
                    && let Ok(feed) = result {
                    // A generic activity read is not the status receipt.
                    // Retire only confirmed preview rows actually seen in
                    // this current owner's feed, never the draft.
                    self.status.posted.retain(|p| !feed.posts.iter().any(|actual|
                        actual.kind == PostKind::Status && actual.author == p.author
                        && actual.app_id == p.app_id && actual.text.trim() == p.text.trim()
                        && actual.time >= p.time.saturating_sub(5)));
                    if self.status.posted.is_empty() { self.status.refresh_ticket = None; }
                }
            }
            Event::Hub(client::hub::Response::ScopedActivity { start, language, result }) => {
                self.asked.remove(&format!("activity:{language}:{start}"));
                self.asked.remove(&format!("activity:{start}"));
                if *start == 0
                    && language == i18n::language().steam_name()
                    && let Some(ticket) = self.status.refresh_ticket.as_ref()
                    && current_status_scope(ctx.state, ticket, language)
                    && let Ok(feed) = result {
                    self.status.posted.retain(|p| !feed.posts.iter().any(|actual|
                        actual.kind == PostKind::Status && actual.author == p.author
                        && actual.app_id == p.app_id && actual.text.trim() == p.text.trim()
                        && actual.time >= p.time.saturating_sub(5)));
                    if self.status.posted.is_empty() { self.status.refresh_ticket = None; }
                }
            }
            Event::Hub(client::hub::Response::Explore { key, .. }) => {
                self.asked.remove(&format!("explore:{key}"));
            }
            _ => {}
        }
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.pad_broadcast.is_some() {
            self.close_broadcast();
        }
        let t = ctx.theme.clone();
        if self.days == 0 {
            self.days = FIRST_DAYS;
        }
        if self.explore_pages == 0 {
            self.explore_pages = 1;
        }
        let bar_tab = match (self.view, self.part, self.explore_section) {
            (View::Discussions, ..) => BarTab::Discussions,
            (View::Home, Part::Explore, Section::Broadcasts) => BarTab::Broadcasts,
            _ => BarTab::Home,
        };
        let mut scroll = egui::ScrollArea::vertical().id_salt(("community-home", self.view as u8)).auto_shrink([false, false]);
        if std::mem::take(&mut self.to_top) {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show(ui, |ui| {
            if self.view == View::Home {
                self.paint_hero_bg(ui, &t, ctx);
            }
            if let Some(q) = page_bar(ui, &t, ctx, bar_tab, &mut self.bar_search) {
                self.search = q;
            }
            match self.view {
                View::Home => self.home(ui, &t, ctx),
                View::Discussions => self.discussions(ui, &t, ctx),
            }
        });
        self.broadcast_modal(ui, &t);
    }
}

pub(crate) fn broadcast_hidden(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().minimized == Some(true) || i.viewport().close_requested())
}

impl CommunityHome {
    fn broadcast_modal(&mut self, ui: &mut Ui, t: &Theme) {
        self.draw_broadcast(ui, t, None);
    }

    fn draw_broadcast(&mut self, ui: &mut Ui, t: &Theme, pad_retry: Option<bool>) {
        let desktop = pad_retry.is_none();
        if self.broadcast.is_some() && broadcast_hidden(ui.ctx()) {
            self.close_broadcast();
            return;
        }
        let Some(modal) = self.broadcast.as_mut() else { return };
        self.broadcast_drawn = true;
        // Menus and IMEs can briefly take focus from a still visible video.
        // Keep displaying it, but do not start new playback or process keys.
        let accepting = crate::bigpicture::handoff::focused(ui.ctx());
        let stalled = modal.stalled(ui.ctx());
        let can_retry = cfg!(target_os = "linux") && self.rt.is_some() && modal.can_retry(stalled);
        let mut retry = false;
        let mut retry_audio = false;
        let mut external = false;
        let mut close = false;
        let screen = ui.ctx().content_rect();
        let wdt = (screen.width() - 80.0).clamp(480.0, 960.0);
        let hgt = (wdt * 9.0 / 16.0 + 116.0).min(screen.height() - 80.0);
        w::modal(ui.ctx(), egui::Id::unique("community-broadcast-modal"))
            .show(ui.ctx(), |ui| {
                if !accepting {
                    ui.disable();
                }
                egui::Frame::new()
                    .fill(t.chrome)
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(t.corner())
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                    ui.set_width(wdt);
                    ui.set_min_height(hgt);
                    ui.horizontal(|ui| {
                        let is_live = match &modal.state {
                            BroadcastState::Playing { player, .. } => !stalled && player.is_live(),
                            _ => false,
                        };
                        let pill_bg = if is_live { t.danger } else { t.surface };
                        let pill_fg = if is_live { Color32::WHITE } else { t.text_dim };
                        let pill_label = match &modal.state {
                            BroadcastState::Failed(_) => t!("Offline").to_string(),
                            BroadcastState::Loading(_) => t!("Connecting…").to_string(),
                            BroadcastState::Playing { player, .. } if player.error().is_some() => t!("Offline").to_string(),
                            BroadcastState::Playing { player, .. } if player.ended() => t!("Stream stopped").to_string(),
                            BroadcastState::Playing { .. } if stalled => t!("Waiting for video").to_string(),
                            BroadcastState::Playing { player, .. } if !player.has_frame() => t!("Connecting…").to_string(),
                            BroadcastState::Playing { player, .. } if player.is_paused() => t!("Paused").to_string(),
                            BroadcastState::Playing { player, .. } if !player.is_live() => format!("-{}s", player.behind_secs().round() as u32),
                            _ => t!("LIVE").to_string(),
                        };
                        w::pill(ui, &pill_label, pill_fg, pill_bg);
                        if can_retry {
                            ui.push_id(("broadcast-retry", modal.steam_id), |ui| {
                                if !desktop { ui.label(w::text("Y", 14.0, t.text_dim)); }
                                retry = w::button(ui, t, None, t!("Retry"), w::Kind::Primary, w::Size::Sm).clicked();
                            });
                        }
                        if !can_retry && let BroadcastState::Playing { player, .. } = &modal.state
                            && player.audio_failed() && !player.ended()
                        {
                            ui.push_id(("broadcast-sound", modal.steam_id), |ui| {
                                if !desktop { ui.label(w::text("Y", 14.0, t.text_dim)); }
                                if w::button(ui, t, None, t!("Retry audio"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                    retry_audio = true;
                                }
                            });
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                                close = true;
                            }
                            if desktop && w::button(ui, t, Some(icons::EXTERNAL), t!("Open on Steam"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                external = true;
                            }
                            // Reserve the controls before truncating a long stream title.
                            if let BroadcastState::Playing { stream, .. } = &modal.state
                                && stream.viewers > 0 && ui.available_width() > 240.0
                            {
                                ui.label(w::text(t!("{n} watching", n = stream.viewers), 12.5, t.text_dim));
                            }
                            if ui.available_width() > 48.0 {
                                let heading = match &modal.state {
                                    BroadcastState::Playing { stream, .. } if !stream.title.is_empty() => stream.title.as_str(),
                                    _ => t!("Steam Broadcast"),
                                };
                                ui.add(egui::Label::new(w::text_semibold(heading, 15.0, t.text)).truncate());
                            }
                        });
                    });
                    ui.add_space(8.0);
                    let vid_h = (hgt - 102.0).max(240.0);
                    match &mut modal.state {
                        BroadcastState::Loading(_) => {
                            ui.allocate_ui(vec2(wdt, vid_h), |ui| {
                                ui.centered_and_justified(|ui| {
                                    w::loading(ui, t, t!("Connecting to Steam Broadcast…"));
                                });
                            });
                        }
                        BroadcastState::Playing { player, .. } => {
                            if let Some(err) = player.error() {
                                ui.allocate_ui(vec2(wdt, vid_h), |ui| {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(40.0);
                                        w::empty(ui, t, icons::WARNING, t!("Couldn't play broadcast"), &err);
                                    });
                                });
                            } else if let Some(tex) = player.texture(ui.ctx()) {
                                let (rect, resp) = ui.allocate_exact_size(vec2(wdt, vid_h), Sense::click());
                                ui.painter().rect_filled(rect, t.corner_small(), Color32::BLACK);
                                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                                ui.painter().image(tex, rect, uv, Color32::WHITE);
                                if accepting && !player.ended() && !retry && !retry_audio
                                    && (resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                                        || (desktop && !ui.ctx().egui_wants_keyboard_input() && ui.input(|i| i.events.iter().any(|event| {
                                            matches!(event, egui::Event::Key { key: egui::Key::Space, pressed: true,
                                                repeat: false, modifiers, .. } if modifiers.is_none())
                                        }))))
                                {
                                    player.toggle_pause();
                                }
                                if !player.ended() && player.is_paused() {
                                    ui.painter().circle_filled(rect.center(), 30.0, Color32::from_black_alpha(160));
                                    ui.painter().text(rect.center() + vec2(2.0, 0.0), Align2::CENTER_CENTER, icons::PLAY, w::font(26.0), Color32::WHITE);
                                }
                            } else {
                                ui.allocate_ui(vec2(wdt, vid_h), |ui| {
                                    ui.centered_and_justified(|ui| {
                                        if stalled {
                                            ui.label(w::text(t!("Waiting for video"), 15.0, t.text_dim));
                                        } else {
                                            w::loading(ui, t, t!("Connecting to Steam Broadcast…"));
                                        }
                                    });
                                });
                            }
                            ui.add_space(8.0);
                            if !player.has_frame() {
                                return;
                            }
                            // Bottom transport bar: play/pause, -10s/+10s rewind, DVR scrubber, LIVE, mute & volume.
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let paused = player.is_paused();
                                let play_icon = if paused { icons::PLAY } else { "\u{E39E}" };
                                let play_tip = if paused { t!("Play") } else { t!("Pause") };
                                if ui.add_enabled_ui(!player.ended(), |ui| {
                                    w::icon_button(ui, t, play_icon, play_tip, paused, 0)
                                }).inner.clicked() {
                                    player.toggle_pause();
                                }
                                let buffered = player.buffered_secs();
                                let behind = player.behind_secs();
                                if ui
                                    .add_enabled_ui(buffered >= 1.0, |ui| {
                                        w::icon_button(ui, t, icons::ARROW_LEFT, t!("Rewind 10s"), false, 0)
                                    })
                                    .inner
                                    .clicked()
                                {
                                    player.rewind(10.0);
                                }
                                if ui
                                    .add_enabled_ui(behind > 0.15, |ui| {
                                        w::icon_button(ui, t, icons::ARROW_RIGHT, t!("Forward 10s"), false, 0)
                                    })
                                    .inner
                                    .clicked()
                                {
                                    player.forward(10.0);
                                }
                                let muted = player.is_muted();
                                let mut vol = if muted { 0.0 } else { player.volume() };
                                let vol_icon = if muted || vol <= 0.01 {
                                    icons::SPEAKER_X
                                } else if vol < 0.5 {
                                    "\u{E44C}"
                                } else {
                                    icons::SPEAKER_HIGH
                                };
                                let vol_tip = if muted { t!("Unmute") } else { t!("Mute") };
                                if w::icon_button(ui, t, vol_icon, vol_tip, muted, 0).clicked() {
                                    player.toggle_mute();
                                }
                                ui.spacing_mut().slider_width = 84.0;
                                if ui.add(egui::Slider::new(&mut vol, 0.0..=1.0).show_value(false)).changed() {
                                    player.set_volume(vol);
                                }
                                // DVR timeline scrubber fills remaining space before Back to Live button.
                                let max_buf = buffered.max(1.0);
                                let mut pos = (max_buf - behind).clamp(0.0, max_buf);
                                let scrub_w = (ui.available_width() - 120.0).max(80.0);
                                ui.spacing_mut().slider_width = scrub_w;
                                if ui.add_enabled(buffered >= 1.0, egui::Slider::new(&mut pos, 0.0..=max_buf).show_value(false)).changed() {
                                    player.seek_behind((max_buf - pos).max(0.0));
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let kind = if player.is_live() { w::Kind::Ghost } else { w::Kind::Primary };
                                    if !stalled && !player.ended() && w::button(ui, t, None, t!("Back to live"), kind, w::Size::Sm).clicked() {
                                        player.jump_to_live();
                                    }
                                });
                            });
                        }
                        BroadcastState::Failed(err) => {
                            ui.allocate_ui(vec2(wdt, vid_h), |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.add_space(40.0);
                                    w::empty(ui, t, icons::WARNING, t!("Couldn't play broadcast"), err);
                                    ui.add_space(10.0);
                                    if desktop && w::button(ui, t, Some(icons::EXTERNAL), t!("Open on Steam"), w::Kind::Primary, w::Size::Md).clicked() {
                                        external = true;
                                    }
                                });
                            });
                        }
                    }
                });
            });
        if !accepting {
            return;
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            close = true;
        }
        if close {
            self.close_broadcast();
            return;
        }
        // Closing wins over a ready metadata reply in the same frame. Never
        // start a decoder (or a retry) on the way out.
        if desktop && external {
            let page_url = modal.page_url.clone();
            self.close_broadcast();
            crate::links::open_page(ui.ctx(), &page_url);
            return;
        }
        // The pad uses the same retry gates as the visible buttons. Close always wins.
        if pad_retry == Some(true) && !retry && !retry_audio {
            retry = can_retry;
            retry_audio = !retry && matches!(&modal.state, BroadcastState::Playing { player, .. }
                if player.audio_failed() && !player.ended());
        }
        if retry_audio && let BroadcastState::Playing { player, .. } = &modal.state {
            player.retry_audio();
        } else if retry && let Some(rt) = &self.rt {
            let egui = self.egui.clone();
            modal.retry(ui.ctx(), |id| BroadcastLoad::start(rt, egui, id));
        } else if let BroadcastState::Loading(load) = &modal.state {
            let ready = match load.reply.try_recv() {
                Ok(answer) => Some(answer),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(t!("Couldn't play broadcast").to_string())),
            };
            if let Some(res) = ready {
                ui.ctx().request_repaint();
                match res {
                    Ok(mut stream) => {
                        let player = video::live::LivePlayer::start_with_sound(
                            ui.ctx(),
                            std::mem::take(&mut stream.hls_url),
                            std::mem::take(&mut stream.auth_params),
                            modal.sound,
                        );
                        modal.state = BroadcastState::Playing { stream, player };
                    }
                    Err(e) => {
                        modal.state = BroadcastState::Failed(e);
                    }
                }
            }
        }
    }
}

/// Top sub-navigation bar for Community Home: merged seamlessly into the page.
fn page_bar(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, current: BarTab, search: &mut String) -> Option<String> {
    let mut out = None;
    egui::Frame::new().inner_margin(Margin::symmetric(20, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            let tabs = [
                (BarTab::Home, t!("Home"), PAGE, None),
                (BarTab::Discussions, t!("Discussions"), PAGE, Some("discussions")),
                (BarTab::Workshop, t!("Workshop"), "workshop", None),
                (BarTab::Market, t!("Market"), "inventory", Some("listings")),
                (BarTab::Broadcasts, t!("Broadcasts"), PAGE, Some("broadcasts")),
                (BarTab::FriendsChat, t!("Friends & Chat"), "community", None),
            ];
            for (tab, label, page, arg) in tabs {
                if w::chip(ui, t, label, current == tab).clicked() {
                    ctx.navigate(page, arg.map(String::from));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let width = ui.available_width().clamp(160.0, 320.0);
                let r = w::search_sized(ui, t, search, t!("Search for a game's community…"), width, 30.0);
                if !search.trim().is_empty() {
                    let matches = game_matches(ctx.state, search, 8);
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if let Some((app, _)) = matches.first() {
                            ctx.navigate("hub", Some(app.to_string()));
                            search.clear();
                        }
                    }
                    if r.has_focus() {
                        out = Some(search.clone());
                    }
                    let id = egui::Id::unique("community-bar-search");
                    egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(r.rect.left_bottom() + vec2(0.0, 4.0)).show(ui.ctx(), |ui| {
                        search_menu(ui, t, ctx, search, r.rect.width().max(220.0), &matches);
                    });
                }
            });
        });
    });
    out
}

fn search_menu(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, search: &mut String, width: f32, matches: &[(AppId, &str)]) {
    egui::Frame::new()
        .fill(t.chrome)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(t.corner_small())
        .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(120) })
        .inner_margin(Margin::same(6))
        .show(ui, |ui| {
            ui.set_width((width - 12.0).max(160.0));
            w::menu_spacing(ui);
            if matches.is_empty() {
                ui.label(w::text(t!("No games found"), 13.0, t.text_dim));
            }
            for (app, name) in matches {
                if w::menu_item(ui, t, icons::USERS_THREE, name).clicked() {
                    ctx.navigate("hub", Some(app.to_string()));
                    search.clear();
                }
            }
        });
}

/// Games whose name has `query`: yours first (most played), then the rest
/// of your library.
fn game_matches<'a>(state: &'a State, query: &str, max: usize) -> Vec<(AppId, &'a str)> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || max == 0 {
        return Vec::new();
    }
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<_> = my_games(state).into_iter()
        .filter(|(app, name)| model::contains_ignore_case(name, &q) && seen.insert(*app))
        .take(max)
        .collect();
    if out.len() < max && let Some(apps) = &state.apps {
        let mut rest: Vec<_> = apps.values()
            .filter(|a| !a.is_dlc() && model::contains_ignore_case(&a.name, &q))
            .map(|a| (a.app_id, a.name.as_str()))
            .collect();
        rest.sort_by_key(|(_, name)| *name);
        let remaining = max - out.len();
        out.extend(rest.into_iter().filter(|(app, _)| seen.insert(*app)).take(remaining));
    }
    out
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn pad_news_games(state: &State) -> Vec<(AppId, String)> {
    let mut seen = HashSet::new();
    my_games(state).into_iter()
        .filter(|(id, _)| *id != 0 && seen.insert(*id))
        .filter(|(id, _)| state.online() || state.hub.news_read(
            state.steam_id, *id, i18n::language().steam_name(), NEWS_LIST, state.account == "demo"
        ).result.as_deref().is_some_and(Result::is_ok))
        .take(NEWS_GAMES)
        .map(|(id, name)| (id, name.to_owned()))
        .collect()
}

/// Your games, most played recently first: Steam's list when it came,
/// else your library.
fn my_games(state: &State) -> Vec<(AppId, &str)> {
    if let Some(Ok(list)) = state.player_games.get(&state.steam_id) && !list.is_empty() {
        let mut list: Vec<_> = list.iter().collect();
        list.sort_by_key(|g| (std::cmp::Reverse(g.playtime_2weeks), std::cmp::Reverse(g.last_played.unwrap_or(0)), std::cmp::Reverse(g.playtime_minutes)));
        return list.into_iter().map(|g| (g.app_id, g.name.as_str())).collect();
    }
    let mut apps: Vec<_> = state.apps.as_ref().map(|a| a.values().filter(|a| !a.is_dlc() && a.kind == "game")
        .map(|a| (a.app_id, a.name.as_str())).collect()).unwrap_or_default();
    apps.sort_by_key(|(_, name)| *name);
    apps
}

// ---------- home ----------

impl CommunityHome {
    fn home(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        self.hero(ui, t, ctx);
        w::centered(ui, 1564.0, 20.0, |ui| {
            ui.spacing_mut().item_spacing.y = 16.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (part, label) in [(Part::Friends, t!("Friends activity")), (Part::Explore, t!("Explore")), (Part::Developers, t!("Developers"))] {
                    if w::nav_tab(ui, t, label, self.part == part, 34.0).clicked() {
                        self.part = part;
                    }
                }
            });
            match self.part {
                Part::Friends => self.friends(ui, t, ctx),
                Part::Explore => self.explore(ui, t, ctx),
                Part::Developers => self.developers(ui, t, ctx),
            }
            ui.add_space(40.0);
        });
    }

    /// Paint the hero game-art collage from the very top of the scroll area
    /// so the Community sub-navigation bar blends seamlessly into the banner.
    fn paint_hero_bg(&self, ui: &mut Ui, t: &Theme, ctx: &Ctx) {
        let full = ui.available_width();
        let rect = Rect::from_min_size(ui.cursor().min, vec2(full, 296.0));
        let games: Vec<AppId> = my_games(ctx.state).into_iter().map(|g| g.0).take(4).collect();
        let pieces = [(0.0, 0.0, 0.37, 0.9), (0.34, 0.0, 0.36, 0.8), (0.57, 0.0, 0.28, 0.96), (0.83, 0.0, 0.2, 0.87)];
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        for (i, app) in games.iter().enumerate() {
            let (x, y, wf, hf) = pieces[i];
            let r = Rect::from_min_size(rect.min + vec2(rect.width() * x, rect.height() * y), vec2(rect.width() * wf, rect.height() * hf)).intersect(rect);
            w::paint_cover(ui, r, &art::hero(*app), CornerRadius::ZERO);
        }
        painter.rect_filled(rect, CornerRadius::ZERO, t.bg.gamma_multiply(0.76));
        w::fade_down(ui, rect, t.bg, 0.0);
    }

    /// The welcome heading and game community search inside the hero banner.
    fn hero(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let full = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(full, 224.0), Sense::hover());
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let title = t!("Welcome to the Community. Search for a game to get started.");
        painter.text(pos2(rect.center().x, rect.top() + 68.0), Align2::CENTER_CENTER, title, w::font_bold(22.0), t.text);
        let sw = 514.0f32.min(full - 40.0).max(120.0);
        let sr = Rect::from_min_size(pos2(rect.center().x - sw / 2.0, rect.top() + 112.0), vec2(sw, 44.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(sr).layout(Layout::left_to_right(Align::Center)));
        let r = w::search_sized(&mut child, t, &mut self.search, t!("Search…"), sw, 44.0);
        if !self.search.trim().is_empty() {
            let matches = game_matches(ctx.state, &self.search, 6);
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Some((app, _)) = matches.first() {
                    ctx.navigate("hub", Some(app.to_string()));
                    self.search.clear();
                }
            }
            let id = egui::Id::unique("community-hero-search");
            egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(r.rect.left_bottom() + vec2(0.0, 4.0)).show(ui.ctx(), |ui| {
                search_menu(ui, t, ctx, &mut self.search, sw, &matches);
            });
        }
    }

    /// A row of filter chips in a bar, and optionally a "Viewing" sort on the right.
    fn filter_row<T: PartialEq + Copy>(ui: &mut Ui, t: &Theme, value: &mut T, options: &[(T, String)], right: impl FnOnce(&mut Ui)) -> bool {
        let mut changed = false;
        egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).inner_margin(Margin::same(10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (opt, label) in options {
                    if w::chip(ui, t, label, *value == *opt).clicked() && *value != *opt {
                        *value = *opt;
                        changed = true;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), right);
            });
        });
        changed
    }

    // ----- friends -----

    fn friends(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        if ctx.state.steam_id != 0 {
            self.status_box(ui, t, ctx);
        }
        let options: Vec<(FriendFilter, String)> = FriendFilter::ALL.iter().map(|f| (*f, f.label())).collect();
        Self::filter_row(ui, t, &mut self.friend_filter, &options, |_| {});
        if ctx.state.steam_id == 0 {
            w::empty(ui, t, icons::USERS, t!("Sign in to see your friends"), t!("Your friends' screenshots, reviews and achievements show here."));
            return;
        }
        // What you just posted, on top until Steam's feed has it.
        let mine: Vec<Post> = self.status.posted.iter().rev().filter(|p| self.friend_filter.keeps(p)).cloned().collect();
        // Day pages, newest first, until we have the days asked for.
        let lang = i18n::language().steam_name().to_string();
        let live_activity = ctx.state.account != "demo";
        if live_activity {
            ctx.state.hub.bind_activity_language(&lang);
        }
        let mut posts: Vec<&Post> = mine.iter().collect();
        // The parser already removes exact records inside each page.
        // Across historical pages, only the same proven source event can
        // be collapsed. An unknown event with identical text/time may
        // represent a distinct record; post::masonry already separates repeats.
        let mut seen = mine.iter().filter_map(Post::activity_record_identity).collect::<HashSet<_>>();
        let mut start = 0u64;
        let mut loading = false;
        let mut failed: Option<String> = None;
        let mut more = true;
        let mut shown_days = 0;
        let state = ctx.state;
        while shown_days < self.days {
            let cached = if live_activity {
                state.hub.activity_page(start, &lang)
            } else {
                state.hub.activity.get(&start)
            };
            match cached {
                None => {
                    let l = lang.clone();
                    self.send(ctx, format!("activity:{lang}:{start}"), || Command::Hub(Request::Activity { start, language: l }));
                    loading = true;
                    break;
                }
                Some(Err(e)) => {
                    failed = Some(e.clone());
                    break;
                }
                Some(Ok(feed)) => {
                    // Keep the newest observed copy of a proven event,
                    // preserve unknown occurrences rather than guessing.
                    for p in feed.posts.iter().filter(|p| self.friend_filter.keeps(p)) {
                        if p.activity_record_identity().is_none_or(|identity| seen.insert(identity)) {
                            posts.push(p);
                        }
                    }
                    shown_days += 1;
                    if feed.next == 0 || (start != 0 && feed.next >= start) {
                        more = false;
                        break;
                    }
                    start = feed.next;
                }
            }
        }
        // A quiet week: keep reading back a little further on its own.
        if !loading && failed.is_none() && more && posts.len() < 6 && self.days < 30 && shown_days >= self.days {
            self.days += FIRST_DAYS;
            loading = true;
            ui.ctx().request_repaint();
        }
        if posts.is_empty() && failed.is_none() {
            if loading {
                skeletons(ui, t);
                return;
            }
            w::empty(ui, t, icons::USERS, t!("Nothing new from your friends"), t!("When your friends share screenshots, write reviews or unlock achievements, it shows here."));
            if !more {
                return;
            }
        }
        if !posts.is_empty() && let Some(c) = post::masonry(ui, t, state, &posts, "friends", true) {
            self.open(ui, ctx, c);
        }
        if loading {
            w::loading(ui, t, t!("Loading…"));
        } else if let Some(e) = failed {
            self.feed_error(ui, t, ctx, &e, format!("activity:{lang}:{start}"), Request::Activity { start, language: lang });
        } else if more {
            ui.vertical_centered(|ui| {
                if w::button(ui, t, Some(icons::CARET_DOWN), t!("Show older activity"), w::Kind::Secondary, w::Size::Md).clicked() {
                    self.days += FIRST_DAYS;
                }
            });
        }
    }

    /// "Post a status for your friends…": your avatar, the text, a game to
    /// tag it with, and Post (Steam's activity page has the same).
    fn status_box(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let me = ctx.state.persona(ctx.state.steam_id);
        let sending = self.status.sending.is_some();
        let review_required = self.status.review_required(ctx.state.steam_id);
        let mut submit = false;
        let mut reviewed = false;
        egui::Frame::new()
            .fill(t.surface)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(t.corner())
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    w::avatar(ui, t, &art::avatar(me.avatar_hash.as_deref()), 40.0, None);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;
                        let id = egui::Id::unique(("community-status-text", self.edit_epoch));
                        let focused = ui.memory(|m| m.has_focus(id));
                        if focused && !sending && !review_required && ui.input(|i|
                            i.events.iter().any(|event| matches!(event, egui::Event::Key {
                                key: egui::Key::Enter, pressed:true, repeat:false, modifiers,.. }
                                if modifiers.matches_logically(egui::Modifiers::COMMAND))))
                            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)) {
                            submit = true;
                        }
                        let border = if focused { t.accent.gamma_multiply(0.6) } else { t.border };
                        egui::Frame::new()
                            .fill(t.raised)
                            .stroke(Stroke::new(1.0, border))
                            .corner_radius(t.corner_small())
                            .inner_margin(Margin::symmetric(12, 10))
                            .show(ui, |ui| {
                                let response=ui.add_enabled(
                                    !sending,
                                    egui::TextEdit::multiline(&mut self.status.text)
                                        .id(id)
                                        .hint_text(w::text(t!("Post a status for your friends…"), 13.5, t.text_dim))
                                        .font(w::font(13.5))
                                        .text_color(t.text)
                                        .frame(egui::Frame::NONE)
                                        .desired_rows(2)
                                        .char_limit(1000)
                                        .desired_width(f32::INFINITY),
                                );
                                let changed=response.changed();
                                response.with_edit_menu();
                                if changed { self.status.changed(); }
                            });
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let old_tag=self.status.app_id();
                            self.game_menu(ui, t, ctx.state);
                            if old_tag!=self.status.app_id() { self.status.changed(); }
                            ui.label(w::text(t!("Your friends see what you post here."), 12.0, t.text_faint));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let ready = !self.status.text.trim().is_empty() && !sending
                                    && !self.status.review_required(ctx.state.steam_id);
                                let label = if sending { t!("Posting…") } else { t!("Post") };
                                let posted = ui.add_enabled_ui(ready, |ui| w::button(ui, t, Some(icons::SEND), label, w::Kind::Primary, w::Size::Md).clicked()).inner;
                                submit |= posted;
                            });
                        });
                        if let Some(e) = &self.status.error {
                            ui.label(w::text(e, 12.0, t.danger));
                        }
                        if self.status.review_required(ctx.state.steam_id) && !sending {
                            reviewed = w::button(ui,t,None,t!("I checked my activity"),
                                w::Kind::Secondary,w::Size::Sm).clicked();
                        }
                    });
                });
            });
        if reviewed {
            // Acknowledging review is not a send edge and does not read/repost.
            self.status.unknown=None;
            self.status.error=None;
        } else if submit {
            self.post_status(ctx);
        }
    }

    /// "Tag with game": your games, with a search.
    fn game_menu(&mut self, ui: &mut Ui, t: &Theme, state: &State) {
        let label = match &self.status.game {
            Some((_, name)) => name.clone(),
            None => t!("Tag with game").to_string(),
        };
        let r = w::button(ui, t, Some(icons::CONTROLLER), &format!("{label}  {}", icons::CARET_DOWN), w::Kind::Secondary, w::Size::Sm);
        egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(280.0).show(|ui| {
            let width = ui.available_width();
            w::search(ui, t, &mut self.status.game_search, t!("Find a game"), width);
            ui.add_space(4.0);
            w::menu_spacing(ui);
            if w::menu_item(ui, t, icons::X, t!("No game")).clicked() {
                self.status.game = None;
                ui.close();
            }
            let q = self.status.game_search.trim().to_lowercase();
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for (app, name) in my_games(state).into_iter().filter(|(_, n)| q.is_empty() || n.to_lowercase().contains(&q)).take(40) {
                    if w::menu_item(ui, t, icons::CONTROLLER, &name).clicked() {
                        self.status.game = Some((app, name.to_owned()));
                        ui.close();
                    }
                }
            });
        });
    }

    /// Sole real send edge: the C02 engine allocates and owns one attempt.
    fn post_status(&mut self, ctx: &mut Ctx) {
        let demo = ctx.state.account == "demo" || std::env::args().any(|a| a == "--demo");
        if demo {
            self.post_demo_status(ctx.state);
            return;
        }
        if self.status.sending.is_some() || self.status.review_required(ctx.state.steam_id) { return; }
        let Some(draft) = self.status.draft() else { return; };
        let owner=ctx.state.steam_id;
        let launch_epoch=ctx.state.launch_epoch;
        let language=i18n::language().steam_name().to_owned();
        if self.owner != Some(owner) || owner==0 || launch_epoch==0
            || !ctx.state.online() || ctx.state.phase != client::state::Phase::LoggedIn
            || ctx.state.account.is_empty() {
            self.status.error=Some(t!("The posting session is no longer available. Sign in again.").to_owned());
            return;
        }
        let post=self.make_status_post(ctx.state,&draft);
        let egui=self.egui.clone();
        let Some(handle)=ctx.try_post_status(owner,launch_epoch,draft.app,language.clone(),
            draft.raw.trim().to_owned(),move || {
                if let Some(ctx)=&egui { ctx.request_repaint(); }
            }) else {
                self.status.error=Some(t!("Request not queued").to_owned());
                return;
            };
        let ticket=handle.ticket().clone();
        let submission=SubmittedStatus { ticket,draft,post };
        if !current_status_scope(ctx.state,&submission.ticket,&language)
            || submission.ticket.app_id!=submission.draft.app {
            handle.revoke();
            self.status.remember_unknown(&submission);
            return;
        }
        self.status.error=None;
        self.status.sending=Some(PendingStatus { handle,submission });
    }

    fn make_status_post(&self, state: &State, draft: &StatusDraftStamp) -> Post {
        let me = state.persona(state.steam_id);
        let (app_id, game) = self.status.game.clone().unwrap_or_default();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        Post {
            kind: PostKind::Status,
            author: state.steam_id,
            author_name: me.name.clone(),
            avatar: Some(art::avatar(me.avatar_hash.as_deref())),
            app_id,
            game: game.clone(),
            action: if app_id != 0 { t!("posted a status about {game}", game = game) } else { String::new() },
            text: draft.raw.trim().to_owned(),
            when: t!("Today").to_string(),
            time: now,
            ..Default::default()
        }
    }

    /// Explicit demo path cannot construct a real request or a fake receipt.
    fn post_demo_status(&mut self, state: &State) -> bool {
        if self.status.sending.is_some() { return false; }
        let Some(draft)=self.status.draft() else { return false; };
        let post=self.make_status_post(state,&draft);
        self.status.posted.push(post);
        self.status.clear_confirmed_draft();
        self.status.error=None;
        true
    }

    /// Registry tick also runs off-page: only our exact pending handle may be
    /// consumed. No generic Hub::StatusPosted broadcast reaches this path.
    fn settle_status(&mut self, ctx: &mut Ctx) {
        let language=i18n::language().steam_name();
        if self.status.refresh_ticket.as_ref().is_some_and(|ticket|
            !current_status_scope(ctx.state,ticket,language)) {
            self.status.refresh_ticket=None;
        }
        let Some(mut pending)=self.status.sending.take() else { return; };
        let same_owner=ctx.state.steam_id==pending.submission.ticket.owner
            && self.owner==Some(pending.submission.ticket.owner);
        let current=same_owner && current_status_scope(ctx.state,&pending.submission.ticket,language)
            && pending.handle.ticket()==&pending.submission.ticket;
        if !current {
            pending.handle.revoke();
            if same_owner {
                // Reconnect or locale change cannot claim an old receipt for
                // a new session. Preserve the draft and only show conservative
                // feedback. A started request may already have posted.
                match pending.handle.try_recv().map(|done|done.receipt) {
                    Some(client::feed::StatusPostReceipt::Rejected { .. }) =>
                        self.status.error=Some(t!("The posting session is no longer available. Sign in again.").to_owned()),
                    _ => self.status.remember_unknown(&pending.submission),
                }
            } else {
                self.status=StatusBox::default();
                self.edit_epoch=self.edit_epoch.wrapping_add(1);
            }
            return;
        }
        let Some(done)=pending.handle.try_recv() else {
            self.status.sending=Some(pending);
            return;
        };
        if self.status.settle(ctx.state,language,&pending.submission,done)==StatusDecision::Confirmed {
            ctx.toast(t!("Status posted"));
            // C02 never emits the old status event nor refreshes itself.
            // Exactly one read-only refresh after this exact confirmation.
            self.asked.retain(|k,_|!k.starts_with("activity:"));
            self.asked.insert("activity:0".into(),std::time::Instant::now());
            ctx.send(Command::Hub(Request::Activity { start:0,language:pending.submission.ticket.language.clone() }));
        }
    }

    // ----- explore -----

    fn explore(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let options: Vec<(Section, String)> = Section::ALL.iter().map(|s| (*s, section_label(*s))).collect();
        let mut recent = self.explore_recent;
        let changed = Self::filter_row(ui, t, &mut self.explore_section, &options, |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            // Right to left: the last one first.
            if w::chip(ui, t, t!("Most Recent"), recent).clicked() {
                recent = true;
            }
            if w::chip(ui, t, t!("Most Popular"), !recent).clicked() {
                recent = false;
            }
            ui.add_space(6.0);
            ui.label(w::text(t!("Viewing"), 13.5, t.text_dim));
        });
        if changed || recent != self.explore_recent {
            self.explore_recent = recent;
            self.explore_pages = 1;
        }
        let lang = i18n::language().steam_name().to_string();
        let state = ctx.state;
        let mut posts: Vec<&Post> = Vec::new();
        let mut seen = HashSet::new();
        let mut loading = false;
        let mut failed = None;
        let mut last_full = false;
        for page in 1..=self.explore_pages {
            let q = ExploreQuery { section: self.explore_section, recent: self.explore_recent, page, language: lang.clone(), ..Default::default() };
            match state.hub.explore.get(&q.key()) {
                None => {
                    self.send(ctx, format!("explore:{}", q.key()), || Command::Hub(Request::Explore(q)));
                    loading = true;
                    break;
                }
                Some(Err(e)) => {
                    failed = Some((e.clone(), q));
                    break;
                }
                Some(Ok(feed)) => {
                    last_full = !feed.posts.is_empty();
                    // A pinned post can return on multiple pages. Only a
                    // proven resource, not blank/equal URL and guessed file ID,
                    // witnesses the same post. Keep every unknown occurrence.
                    for p in &feed.posts {
                        if keep_feed_resource(&mut seen, p) {
                            posts.push(p);
                        }
                    }
                }
            }
        }
        if posts.is_empty() && failed.is_none() {
            if loading {
                skeletons(ui, t);
            } else if self.explore_section == Section::Broadcasts {
                w::empty(ui, t, icons::MONITOR, t!("No one is broadcasting right now"), t!("Check back later."));
            } else {
                w::empty(ui, t, icons::USERS_THREE, t!("Nothing here yet"), t!("Check back later."));
            }
            return;
        }
        // The outer ScrollArea paints absolute screen coordinates. When
        // the feed origin is clipped, keep already-read current rows in
        // their order and append new members; at the top restore source order.
        // This memory is presentation-only, scoped to a continuous visit;
        // unknown occurrences stay separate, and no cached Post can revive.
        let scope = egui::Id::unique(("explore-news-order", state.steam_id, state.launch_epoch,
            lang.as_str(), self.explore_section, self.explore_recent));
        let order = progressive_feed_order(ui, scope, &posts, posts.len());
        let posts: Vec<_> = order.into_iter().map(|i| posts[i]).collect();
        if !posts.is_empty() && let Some(c) = post::masonry(ui, t, state, &posts, "explore", true) {
            self.open(ui, ctx, c);
        }
        if loading {
            w::loading(ui, t, t!("Loading…"));
        } else if let Some((e, q)) = failed {
            self.feed_error(ui, t, ctx, &e, format!("explore:{}", q.key()), Request::Explore(q));
        } else if last_full && self.explore_pages < 10 {
            ui.vertical_centered(|ui| {
                if w::button(ui, t, Some(icons::CARET_DOWN), t!("See more"), w::Kind::Secondary, w::Size::Md).clicked() {
                    self.explore_pages += 1;
                }
            });
        }
    }

    // ----- developers -----

    fn developers(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let options = [
            (DevFilter::All, t!("All").to_string()),
            (DevFilter::Played, t!("Games you play").to_string()),
            (DevFilter::Followed, t!("Games you follow").to_string()),
        ];
        Self::filter_row(ui, t, &mut self.dev_filter, &options, |_| {});
        let state = ctx.state;
        if state.steam_id == 0 {
            w::empty(ui, t, hub::NEWSPAPER, t!("Sign in to see news"), t!("News from the developers of your games shows here."));
            return;
        }
        if !state.player_games.contains_key(&state.steam_id) {
            let (me, lang) = (state.steam_id, i18n::language().steam_name().to_string());
            self.send(ctx, "player-games".into(), || Command::LoadPlayerGames { steam_id: me, language: lang });
        }
        let mut news: Vec<Post> = Vec::new();
        let mut seen_resources = HashSet::new();
        let mut seen_news_gids = HashSet::new();
        let mut loading = false;
        let mut failed_news = false;
        let mut retries = Vec::new();
        if self.dev_filter != DevFilter::Followed {
            let lang = i18n::language().steam_name();
            let demo = state.account == "demo";
            for (app, name) in my_games(state).into_iter().take(NEWS_GAMES) {
                let read = state.hub.news_read(state.steam_id, app, lang, NEWS_SUMMARY, demo);
                if let Some(wait) = read.wait.or(read.retry_wait) {
                    ui.ctx().request_repaint_after(wait.min(std::time::Duration::from_secs(60)));
                }
                match read.result.as_deref() {
                    None => {
                        loading |= read.wait.is_some() || self.request_game_news(ctx, app, NEWS_SUMMARY, false);
                        if !state.online() && !demo { failed_news = true; }
                    }
                    Some(Ok(list)) => {
                        for n in list.iter().take(NEWS_SUMMARY as usize) {
                            // This API has an explicit GID even when the
                            // linked resource is external/unknown. Keep its
                            // per-app namespace distinct from other sources.
                            if developer_news_gid(app, n).is_some_and(|key| !seen_news_gids.insert(key)) { continue; }
                            let p = news_post(app, &name, n);
                            if keep_feed_resource(&mut seen_resources, &p) {
                                news.push(p);
                            }
                        }
                    }
                    Some(Err(_)) => {
                        failed_news = true;
                        if read.can_retry() && state.online() && !demo { retries.push(app); }
                    }
                }
            }
        }
        if self.dev_filter != DevFilter::Played {
            // Announcements of games you follow come in your activity feed.
            let lang = i18n::language().steam_name().to_string();
            let live_activity = state.account != "demo";
            if live_activity {
                state.hub.bind_activity_language(&lang);
            }
            let page0 = if live_activity {
                state.hub.activity_page(0, &lang)
            } else {
                state.hub.activity.get(&0)
            };
            match page0 {
                None => {
                    let l = lang.clone();
                    self.send(ctx, format!("activity:{lang}:0"), || Command::Hub(Request::Activity { start: 0, language: l }));
                    loading = true;
                }
                Some(Ok(_)) => {
                    // Iterate the current reachable cursor chain, newest
                    // response first, rather than arbitrary cache-map order.
                    // The scoped publisher result above wins a duplicate
                    // resource; an unscoped activity row cannot replace
                    // its current-language title/body.
                    let mut cursor = 0;
                    for _ in 0..64 {
                        let page = if live_activity {
                            state.hub.activity_page(cursor, &lang)
                        } else {
                            state.hub.activity.get(&cursor)
                        };
                        match page {
                            Some(Ok(feed)) => {
                                for p in feed.posts.iter().filter(|p| p.kind == PostKind::Announcement) {
                                    if keep_feed_resource(&mut seen_resources, p) {
                                        news.push(p.clone());
                                    }
                                }
                                if feed.next == 0 || (cursor != 0 && feed.next >= cursor) { break; }
                                cursor = feed.next;
                            }
                            Some(Err(_)) => { failed_news = true; break; }
                            None => break,
                        }
                    }
                }
                Some(Err(_)) => { failed_news = true; }
            }
        }
        // Do not rank/display out-of-range Steam date values as a future
        // article. Keep the body and the existing unknown-time sentinel.
        for p in &mut news {
            if u32::try_from(p.time).is_err() { p.time = 0; }
        }
        news.sort_by_key(|p| std::cmp::Reverse(p.time));
        // A newly completing game-news source must not insert above the
        // current viewport and push all the articles a reader was looking at.
        // Preserve the prior visible order while below the feed origin;
        // only currently present rows qualify, and new rows join the tail.
        // Returning to the top (or starting a new scope/visit) restores
        // normal chronology. The cache contains opaque presentation IDs only.
        let scope = egui::Id::unique(("developers-news-order", state.steam_id, state.launch_epoch,
            i18n::language().steam_name(), self.dev_filter as u8));
        let order = progressive_feed_order(ui, scope, &news.iter().collect::<Vec<_>>(), 40);
        let mut slots: Vec<_> = news.into_iter().map(Some).collect();
        let news: Vec<_> = order.into_iter().filter_map(|i| slots[i].take()).collect();
        if failed_news {
            if !retries.is_empty() {
                if error(ui, t, t!("Couldn't load news")) {
                    for app in retries { self.request_game_news(ctx, app, NEWS_SUMMARY, true); }
                }
            } else {
                w::empty(ui, t, hub::NEWSPAPER, t!("Couldn't load news"), t!("Check back later."));
            }
        }
        if news.is_empty() {
            if loading {
                skeletons(ui, t);
            } else if !failed_news {
                w::empty(ui, t, hub::NEWSPAPER, t!("No news yet"), t!("News from the developers of your games shows here."));
            }
            return;
        }
        let refs: Vec<&Post> = news.iter().take(40).collect();
        if let Some(c) = post::masonry(ui, t, state, &refs, "developers", true) {
            self.open(ui, ctx, c);
        }
        if loading {
            w::loading(ui, t, t!("Loading…"));
        }
    }

    // ----- discussions -----

    /// The Discussions landing: your games' forums.
    fn discussions(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        ui.add_space(36.0);
        ui.vertical_centered(|ui| {
            ui.label(w::text_bold(t!("Welcome to the discussions"), 24.0, t.text));
            ui.add_space(8.0);
            ui.label(w::text(t!("Pick a forum to start the conversation."), 15.0, t.text_dim));
        });
        ui.add_space(32.0);
        let state = ctx.state;
        if state.steam_id != 0 && !state.player_games.contains_key(&state.steam_id) {
            let (me, lang) = (state.steam_id, i18n::language().steam_name().to_string());
            self.send(ctx, "player-games".into(), || Command::LoadPlayerGames { steam_id: me, language: lang });
        }
        let games = my_games(state);
        w::centered(ui, 1564.0, 20.0, |ui| {
            ui.label(w::text_bold(t!("Your game forums"), 16.0, t.text));
            ui.add_space(8.0);
            if games.is_empty() {
                w::empty(ui, t, icons::CHATS, t!("No games yet"), t!("The forums of the games you own show here."));
                return;
            }
            let gap = 16.0;
            let cols = ((ui.available_width() + gap) / (360.0 + gap)).floor().clamp(1.0, 4.0) as usize;
            let cw = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
            for row in games.iter().take(24).collect::<Vec<_>>().chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (app, name) in row {
                        if forum_tile(ui, t, state, *app, name, cw).clicked() {
                            ctx.navigate("discussions", Some(app.to_string()));
                        }
                    }
                });
                ui.add_space(8.0);
            }
            ui.add_space(32.0);
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 10.0;
                ui.label(w::text_bold(t!("About discussions"), 16.0, t.text_dim));
                for (bold, rest) in [
                    (t!("Everyone is invited!"), t!("The discussions are for everyone, new and advanced players alike.")),
                    (t!("Searching is key!"), t!("Before you post a question, search the forum to see whether it has been answered.")),
                    (t!("Be kind."), t!("If someone is spamming or harassing, report the post and let the moderators take a look.")),
                ] {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(w::text_bold(bold, 14.0, t.text));
                        ui.label(w::text(rest, 14.0, t.text));
                    });
                }
            });
        });
        ui.add_space(40.0);
    }
}

/// A forum in the Discussions landing: the game's icon, name and a caret.
fn forum_tile(ui: &mut Ui, t: &Theme, state: &State, app: AppId, name: &str, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 72.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect_filled(rect, t.corner(), w::mix(t.surface, t.surface_hover, hover));
    let icon = Rect::from_center_size(pos2(rect.left() + 36.0, rect.center().y), vec2(32.0, 32.0));
    let hash = state.apps.as_ref().and_then(|a| a.get(&app)).and_then(|o| o.icon.clone());
    let drawn = hash.is_some_and(|h| w::paint_cover(ui, icon, &art::icon(app, &h), t.corner_small()));
    if !drawn && !w::paint_cover(ui, icon, &art::capsule(app), t.corner_small()) {
        ui.painter().rect_filled(icon, t.corner_small(), t.raised);
    }
    let text_rect = Rect::from_min_max(pos2(icon.right() + 18.0, rect.top()), pos2(rect.right() - 40.0, rect.bottom()));
    let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), w::font(14.5), t.text);
    job.wrap.max_width = text_rect.width();
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let g = ui.painter().layout_job(job);
    ui.painter().galley(pos2(text_rect.left(), rect.center().y - g.size().y / 2.0), g, t.text);
    ui.painter().text(pos2(rect.right() - 22.0, rect.center().y), Align2::CENTER_CENTER, icons::CARET_RIGHT, w::font(16.0), t.text_dim);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn keep_feed_resource(seen: &mut HashSet<client::feed::RecordIdentity>, post: &Post) -> bool {
    post.community_record_identity().is_none_or(|identity| seen.insert(identity))
}

fn developer_news_gid(app: AppId, news: &News) -> Option<(AppId, u64)> {
    (app != 0 && news.id.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
    news.id.parse::<u64>().ok().filter(|&id| id != 0).map(|id| (app, id))
}

// Opaque IDs govern presentation order only, never click/record authority.
// A proven resource has a stable key; unknown rows each keep their own
// occurrence (not an equality-based dedup). No Post or body is cached.
fn feed_order_keys(posts: &[&Post]) -> Vec<egui::Id> {
    posts.iter().zip(post::post_ids("progressive-feed-order", posts)).map(|(p, occurrence)| {
        p.community_record_identity().map(|key| egui::Id::unique(("community-record", key)))
            .unwrap_or(occurrence)
    }).collect()
}

#[derive(Clone, Default)]
struct FeedOrderMemory {
    scope: Option<egui::Id>,
    frame: u64,
    visible: Vec<egui::Id>,
}

impl FeedOrderMemory {
    fn project(&mut self, scope: egui::Id, frame: u64, below_origin: bool,
        keys: &[egui::Id], cap: usize) -> Vec<usize> {
        let continuous = self.scope == Some(scope) && matches!(frame.checked_sub(self.frame), Some(0 | 1));
        let mut order: Vec<_> = (0..keys.len()).collect();
        if below_origin && continuous {
            let ranks: std::collections::HashMap<_, _> = self.visible.iter().copied().enumerate()
                .map(|(rank, key)| (key, rank)).collect();
            // Stable sort: surviving current rows keep their preceding
            // order; new members append in freshly supplied source order.
            order.sort_by_key(|&i| ranks.get(&keys[i]).copied().unwrap_or(usize::MAX));
        }
        self.scope = Some(scope);
        self.frame = frame;
        self.visible = order.iter().take(cap).map(|&i| keys[i]).collect();
        order
    }
}

fn progressive_feed_order(ui: &Ui, scope: egui::Id, posts: &[&Post], cap: usize) -> Vec<usize> {
    let below_origin = ui.cursor().top() + 1.0 < ui.clip_rect().top();
    let frame = ui.ctx().cumulative_frame_nr();
    let keys = feed_order_keys(posts);
    ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<FeedOrderMemory>(
        egui::Id::unique("community-progressive-feed-order"))
        .project(scope, frame, below_origin, &keys, cap))
}

#[cfg(test)]
#[test]
fn w52_news_multi_source_resource_dedup_keeps_unknown_occurrences_and_proven_gids() {
    let mut seen = HashSet::new();
    let first = Post { kind: PostKind::Announcement, app_id: 42, title: "Same title".into(),
        url: "https://store.steampowered.com/news/app/42/view/101".into(), ..Default::default() };
    let mut repeat = first.clone();
    repeat.title = "Older locale".into();
    repeat.app_id = 0;
    repeat.url = "https://store.steampowered.com/news/app/00042/view/000101/?l=english".into();
    let mut different = first.clone();
    different.url = "https://store.steampowered.com/news/app/42/view/102".into();
    assert!(keep_feed_resource(&mut seen, &first));
    assert!(!keep_feed_resource(&mut seen, &repeat));
    assert!(keep_feed_resource(&mut seen, &different));
    assert_eq!(feed_order_keys(&[&first]), feed_order_keys(&[&repeat]));
    let unknown = Post { title: first.title.clone(), ..Default::default() };
    assert!(keep_feed_resource(&mut seen, &unknown));
    assert!(keep_feed_resource(&mut seen, &unknown));
    let keys = feed_order_keys(&[&unknown, &unknown]);
    assert_ne!(keys[0], keys[1]);
    let news = News { id: "00101".into(), ..Default::default() };
    assert_eq!(developer_news_gid(42, &news), Some((42, 101)));
    assert_ne!(developer_news_gid(43, &news), developer_news_gid(42, &news));
    assert!(developer_news_gid(42, &News { id: "invalid".into(), ..Default::default() }).is_none());
}

#[cfg(test)]
#[test]
fn w52_news_progressive_order_preserves_visible_visit_without_retaining_withdrawals() {
    let make = |id| Post { kind: PostKind::Announcement, app_id: 42, title: "Same title".into(),
        url: format!("https://store.steampowered.com/news/app/42/view/{id}"), ..Default::default() };
    let (a, b, added) = (make(101), make(102), make(103));
    let (en, fr) = (egui::Id::new("en"), egui::Id::new("fr"));
    let mut order = FeedOrderMemory::default();
    assert_eq!(order.project(en, 1, false, &feed_order_keys(&[&a, &b]), 40), vec![0, 1]);
    assert_eq!(order.project(en, 2, true, &feed_order_keys(&[&added, &a, &b]), 40), vec![1, 2, 0]);
    assert_eq!(order.project(en, 3, true, &feed_order_keys(&[&added, &b]), 40), vec![1, 0]);
    assert_eq!(order.project(en, 4, false, &feed_order_keys(&[&added, &b]), 40), vec![0, 1]);
    assert_eq!(order.project(fr, 4, true, &feed_order_keys(&[&b, &added]), 40), vec![0, 1]);
    assert_eq!(order.project(en, 4, true, &feed_order_keys(&[&added, &b]), 40), vec![0, 1]);
    assert_eq!(order.project(en, 7, true, &feed_order_keys(&[&b, &added]), 40), vec![0, 1]);
    // At the display cap, existing rows remain on screen until the user
    // returns to the top. No unseen/refreshed row can evict them by rank.
    let mut capped = FeedOrderMemory::default();
    assert_eq!(capped.project(en, 1, false, &feed_order_keys(&[&a, &b]), 1), vec![0, 1]);
    let next = capped.project(en, 2, true, &feed_order_keys(&[&added, &a, &b]), 1);
    assert_eq!(next, vec![1, 0, 2]);
    assert_eq!(capped.visible, feed_order_keys(&[&a]));
}

/// A game's news post as a feed post. Opens in the game's hub.
fn news_post(app: AppId, game: &str, n: &News) -> Post {
    let doc = hub::rich::parse(&n.contents);
    let image = doc.blocks.iter().find_map(|b| if let hub::rich::Block::Image(u) = b { Some(u.clone()) } else { None });
    // The words of the post's paragraphs (not its pictures' links).
    let plain: String = doc
        .blocks
        .iter()
        .filter_map(|b| if let hub::rich::Block::Para(spans) = b { Some(spans.iter().map(|s| s.text.as_str()).collect::<String>()) } else { None })
        .filter(|p| !p.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Post {
        kind: PostKind::Announcement,
        app_id: app,
        game: game.to_string(),
        author_name: if n.author.is_empty() { n.feed.clone() } else { n.author.clone() },
        title: n.title.clone(),
        text: plain.chars().take(400).collect(),
        images: vec![image.unwrap_or_else(|| art::header(app))],
        url: n.url.clone(),
        time: n.time,
        ..Default::default()
    }
}

/// Grey boxes while the first posts load.
fn skeletons(ui: &mut Ui, t: &Theme) {
    let gap = 16.0;
    let w2 = (ui.available_width() - gap) / 2.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for h in [420.0, 300.0] {
            let (r, _) = ui.allocate_exact_size(vec2(w2, h), Sense::hover());
            w::skeleton(ui, t, r, t.corner());
        }
    });
}

/// An error and "Try again"; true when clicked.
fn error(ui: &mut Ui, t: &Theme, msg: &str) -> bool {
    let mut again = false;
    ui.vertical_centered(|ui| {
        ui.add_space(40.0);
        ui.label(w::text(icons::WARNING, 34.0, t.text_faint));
        ui.label(w::text(i18n::tr_dyn(msg), 13.5, t.text_dim));
        again = w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Sm).clicked();
    });
    again
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_focus_loss_defers_ready_metadata_but_minimize_discards_it() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let theme = Theme::default();
        for mode in 0..3 {
            let ctx = egui::Context::default();
            let mut raw = egui::RawInput::default();
            match mode {
                0 => raw.focused = false,
                1 => raw.events = vec![egui::Event::WindowFocused(false), egui::Event::WindowFocused(true)],
                _ => raw.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(true),
            }
            let (send, reply) = std::sync::mpsc::channel();
            let task = rt.spawn(std::future::pending::<()>());
            let mut home = CommunityHome::default();
            home.broadcast = Some(BroadcastModal {
                steam_id: 17, page_url: String::new(), sound: Default::default(),
                state: BroadcastState::Loading(BroadcastLoad { reply, task }),
            });
            assert!(send.send(Err("queued".into())).is_ok());
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(raw, |ui| home.broadcast_modal(ui, &theme)));
            if mode < 2 {
                assert!(home.broadcast_drawn);
                let Some(BroadcastModal { state: BroadcastState::Loading(load), .. }) = &home.broadcast else {
                    panic!("focus alone must neither start playback nor close the modal");
                };
                assert!(matches!(load.reply.try_recv(), Ok(Err(msg)) if msg == "queued"));
                home.close_broadcast();
            }
            assert!(home.broadcast.is_none());
            assert!(!home.broadcast_drawn);
            assert!(send.send(Err("stale".into())).is_err());
        }
    }

    #[test]
    fn broadcast_retry_has_one_receiver_and_ignores_the_old_reply() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut modal = BroadcastModal {
            steam_id: 17, page_url: String::new(), sound: Default::default(),
            state: BroadcastState::Failed(String::new()),
        };
        let load = |id| {
            assert_eq!(id, 17);
            let (send, reply) = std::sync::mpsc::channel();
            let task = rt.spawn(std::future::pending::<()>());
            (send, BroadcastLoad { reply, task })
        };
        let (old, first) = load(17);
        modal.retry(&ctx, |_| first);
        modal.retry(&ctx, |_| panic!("duplicate retry while loading"));
        assert!(!modal.can_retry(false));
        modal.state = BroadcastState::Failed(String::new());
        let (new, second) = load(17);
        modal.retry(&ctx, |_| second);
        assert!(old.send(Err("stale".into())).is_err());
        assert!(new.send(Err("current".into())).is_ok());
        let BroadcastState::Loading(active) = &modal.state else { panic!("missing retry") };
        assert!(matches!(active.reply.try_recv(), Ok(Err(message)) if message == "current"));
    }

    #[test]
    fn broadcast_load_ends_on_first_undrawn_frame() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (send, reply) = std::sync::mpsc::channel();
        let (guard, dropped) = tokio::sync::oneshot::channel::<()>();
        let task = rt.spawn(async move {
            let _keep = (send, guard);
            std::future::pending::<()>().await;
        });
        let mut home = CommunityHome::default();
        home.broadcast = Some(BroadcastModal {
            steam_id: 17, page_url: String::new(), sound: Default::default(),
            state: BroadcastState::Loading(BroadcastLoad { reply, task }),
        });
        home.broadcast_drawn = true;
        home.finish_broadcast_frame();
        assert!(home.broadcast.is_some());
        home.finish_broadcast_frame();
        assert!(home.broadcast.is_none());
        home.close_broadcast();
        rt.block_on(async {
            let released = tokio::time::timeout(std::time::Duration::from_secs(1), dropped).await.unwrap();
            assert!(released.is_err());
        });
    }

    fn signed_in() -> State {
        let mut state = State::default();
        state.steam_id = 76561197960265729;
        state.phase=client::state::Phase::LoggedIn;
        state.link=client::Link::Online;
        state.launch_epoch=11;
        state.account="fixture".into();
        state
    }

    fn synthetic_submission(home: &CommunityHome,state: &State,attempt:u64) -> SubmittedStatus {
        let draft=home.status.draft().unwrap();
        SubmittedStatus {
            ticket:client::StatusPostTicket{owner:state.steam_id,launch_epoch:state.launch_epoch,
                app_id:draft.app,language:"english".into(),attempt},
            post:home.make_status_post(state,&draft),draft,
        }
    }

    fn synthetic_completion(sent:&SubmittedStatus,receipt:client::feed::StatusPostReceipt)
        -> client::StatusPostCompletion {
        client::StatusPostCompletion { ticket:sent.ticket.clone(),receipt }
    }

    #[test]
    fn a_demo_status_shows_at_once() {
        let mut home = CommunityHome::default();
        home.status.text = "  one more round?  ".into();
        home.status.game = Some((570, "Dota 2".into()));
        assert!(home.post_demo_status(&signed_in()));
        assert_eq!(home.status.posted.len(), 1);
        let p = &home.status.posted[0];
        assert_eq!((p.kind, p.app_id, p.text.as_str(), p.author), (PostKind::Status, 570, "one more round?", 76561197960265729));
        assert!(home.status.text.is_empty() && home.status.game.is_none());
        // Nothing to post: nothing happens.
        assert!(!home.post_demo_status(&signed_in()));
        assert_eq!(home.status.posted.len(), 1);
    }

    #[test]
    fn w31_classic_status_ctx_no_engine_never_dispatches_or_consumes_draft() {
        let state = signed_in();
        let theme = Theme::default();
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (send, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(send);
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        let mut home = CommunityHome::default();
        home.owner = Some(state.steam_id + 1);
        home.status.text = " synthetic draft ".into();
        home.status.game = Some((42, "Fixture".into()));

        home.post_status(&mut ctx);
        assert_eq!(
            home.status.error.as_deref(),
            Some(t!("The posting session is no longer available. Sign in again.").to_string().as_str()),
        );
        home.owner = Some(state.steam_id);
        home.post_status(&mut ctx);
        assert_eq!(home.status.error.as_deref(), Some(t!("Request not queued").to_string().as_str()));
        assert!(matches!(commands.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
        assert_eq!(home.status.text, " synthetic draft ");
        assert_eq!(home.status.app_id(), Some(42));
        assert!(home.status.sending.is_none() && home.status.refresh_ticket.is_none());
        assert!(home.status.posted.is_empty());
    }

    #[test]
    fn a_status_waits_for_steam() {
        use client::feed::StatusPostReceipt as R;
        let state=signed_in();
        let mut home = CommunityHome::default();
        home.status.text = "gg".into();
        let sent=synthetic_submission(&home,&state,1);
        assert_eq!(sent.ticket.app_id,None);
        assert!(home.status.posted.is_empty() && home.status.text=="gg");
        let mut wrong=synthetic_completion(&sent,R::Confirmed);
        wrong.ticket.attempt=2;
        assert_eq!(home.status.settle(&state,"english",&sent,wrong),StatusDecision::Ignored);
        assert_eq!(home.status.text,"gg");
        assert!(home.status.refresh_ticket.is_none());
        // A typed refusal keeps text and allows another explicit attempt.
        assert_eq!(home.status.settle(&state,"english",&sent,
            synthetic_completion(&sent,R::Rejected{reason:"Fixture rejection".into()})),StatusDecision::Rejected);
        assert_eq!(home.status.text,"gg");
        assert!(home.status.error.is_some() && home.status.refresh_ticket.is_none());
        let next=synthetic_submission(&home,&state,2);
        assert_eq!(home.status.settle(&state,"english",&next,synthetic_completion(&next,R::Confirmed)),
            StatusDecision::Confirmed);
        assert_eq!(home.status.posted.len(),1);
        assert!(home.status.text.is_empty() && home.status.refresh_ticket.as_ref()==Some(&next.ticket));
        // Repeat success is not another read-only refresh or another clear.
        home.status.text="new unsent draft".into();
        assert_eq!(home.status.settle(&state,"english",&next,synthetic_completion(&next,R::Confirmed)),
            StatusDecision::Ignored);
        assert_eq!(home.status.text,"new unsent draft");
        assert_eq!(home.status.posted.len(),1);
    }

    #[test]
    fn w31_classic_status_exact_ticket_preserves_aba_edit_and_other_tag() {
        use client::feed::StatusPostReceipt as R;
        let state=signed_in();
        let mut home=CommunityHome::default();
        home.status.text=" original ".into();
        home.status.game=Some((42,"Fixture".into()));
        let sent=synthetic_submission(&home,&state,12);
        assert_eq!(sent.ticket.app_id,Some(42));
        home.status.text="new".into();home.status.changed();
        home.status.text=" original ".into();home.status.changed(); // text equality is not revision equality
        home.status.game=Some((43,"Other".into()));home.status.changed();
        assert_eq!(home.status.settle(&state,"english",&sent,synthetic_completion(&sent,R::Confirmed)),
            StatusDecision::Confirmed);
        assert_eq!(home.status.text," original ");
        assert_eq!(home.status.app_id(),Some(43));
        assert_eq!(home.status.posted.len(),1);
        assert_eq!(home.status.refresh_ticket.as_ref(),Some(&sent.ticket));
    }

    #[test]
    fn w31_classic_status_unknown_does_not_refresh_or_repost_and_scope_change_is_ignored() {
        use client::feed::StatusPostReceipt as R;
        let state=signed_in();
        let mut home=CommunityHome::default();
        home.status.text="check before retry".into();
        let sent=synthetic_submission(&home,&state,21);
        let mut other=signed_in();other.steam_id+=1;
        let mut epoch=signed_in();epoch.launch_epoch+=1;
        for (live,lang) in [(&other,"english"),(&epoch,"english"),(&state,"japanese")] {
            assert_eq!(home.status.settle(live,lang,&sent,synthetic_completion(&sent,R::Confirmed)),
                StatusDecision::Ignored);
        }
        assert!(home.status.refresh_ticket.is_none());
        assert_eq!(home.status.settle(&state,"english",&sent,
            synthetic_completion(&sent,R::Unknown{reason:"fixture".into()})),StatusDecision::Unknown);
        assert_eq!(home.status.text,"check before retry");
        assert!(home.status.posted.is_empty() && home.status.refresh_ticket.is_none());
        assert!(home.status.review_required(state.steam_id));
        assert!(!home.status.review_required(other.steam_id));
        // Fresh late confirmation of the old terminal attempt cannot convert
        // Unknown into success or clear a new unsent draft.
        home.status.text="new unsent".into();home.status.changed();
        assert_eq!(home.status.settle(&state,"english",&sent,synthetic_completion(&sent,R::Confirmed)),
            StatusDecision::Ignored);
        assert_eq!(home.status.text,"new unsent");
        assert!(home.status.refresh_ticket.is_none());
        assert!(!home.status.review_required(state.steam_id));
        home.status.text="check before retry ".into();home.status.changed();
        assert!(home.status.review_required(state.steam_id)); // whitespace cannot bypass review
    }

    #[test]
    fn w52_history_record_identity_keeps_distinct_same_second_and_unknown_rows() {
        let event = |id| Post {
            kind: PostKind::Status, author: 8, time: 120,
            action: "posted a status".into(), when: "12 Sep".into(),
            text: "same caption".into(),
            url: format!("https://steamcommunity.com/profiles/8/status/{id}"),
            ..Default::default()
        };
        let newest = event(101);
        let mut overlap = newest.clone();
        overlap.comments = 9;
        let different = event(102);
        let unknown = Post { kind: PostKind::Screenshot, author: 8, time: 120,
            text: "same screenshot event".into(), when: "12 Sep".into(),
            url: "https://steamcommunity.com/sharedfiles/filedetails/?id=103".into(),
            file_id: 103, ..Default::default() };
        let unknown_again = unknown.clone();
        assert!(newest.activity_record_identity().is_some());
        assert_eq!(newest.activity_record_identity(), overlap.activity_record_identity());
        assert_ne!(newest.activity_record_identity(), different.activity_record_identity());
        assert!(unknown.activity_record_identity().is_none());
        // Same source witness used by the history consumer, with no fallback
        // to a content key. The real masonry ID allocator separates the
        // remaining ambiguous occurrences instead of hiding one.
        let mut rows = vec![&newest];
        let mut seen = rows.iter().filter_map(|p| p.activity_record_identity()).collect::<HashSet<_>>();
        for p in [&overlap, &different, &unknown, &unknown_again] {
            if p.activity_record_identity().is_none_or(|identity| seen.insert(identity)) {
                rows.push(p);
            }
        }
        assert_eq!(rows.len(), 4);
        assert!(std::ptr::eq(rows[0], &newest));
        assert!(std::ptr::eq(rows[1], &different));
        assert!(std::ptr::eq(rows[2], &unknown));
        assert!(std::ptr::eq(rows[3], &unknown_again));
        let ids = post::post_ids("w52-history-fixture", &rows);
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), rows.len());
    }

    #[test]
    fn friend_filters_sort_posts() {
        let p = |kind| Post { kind, ..Default::default() };
        assert!(FriendFilter::All.keeps(&p(PostKind::Review)));
        assert!(!FriendFilter::All.keeps(&p(PostKind::Announcement)));
        assert!(FriendFilter::Screenshots.keeps(&p(PostKind::Screenshot)));
        assert!(!FriendFilter::Screenshots.keeps(&p(PostKind::Artwork)));
        assert!(FriendFilter::Workshop.keeps(&p(PostKind::Guide)));
        assert!(FriendFilter::Games.keeps(&p(PostKind::Purchase)));
        assert!(FriendFilter::Posts.keeps(&p(PostKind::Status)));
    }

    #[test]
    fn news_becomes_a_post() {
        let n = News {
            id: "1".into(),
            title: "Patch".into(),
            contents: "[img]https://x/a.png[/img]Fixed [b]bugs[/b].".into(),
            feed: "Announcements".into(),
            time: 5,
            ..Default::default()
        };
        let p = news_post(620, "Portal 2", &n);
        assert_eq!((p.kind, p.app_id, p.title.as_str(), p.time), (PostKind::Announcement, 620, "Patch", 5));
        assert_eq!(p.images, ["https://x/a.png"]);
        assert!(p.text.contains("Fixed") && p.text.contains("bugs") && !p.text.contains("[b]") && !p.text.contains("https://"), "{}", p.text);
        assert_eq!(p.author_name, "Announcements");
        assert_eq!(p.url, "");
    }

    #[test]
    fn demo_events_populate_activity_and_explore() {
        let mut state = State::default();
        for e in demo_events() {
            state.apply(&e);
        }
        let act = state.hub.activity.get(&0).expect("demo activity loaded").as_ref().unwrap();
        assert!(!act.posts.is_empty());
        let lang = i18n::language().steam_name().to_string();
        for section in Section::ALL {
            let key = ExploreQuery { section, recent: false, page: 1, language: lang.clone(), ..Default::default() }.key();
            assert!(state.hub.explore.get(&key).is_some_and(|r| r.is_ok()), "missing demo explore for {section:?}");
        }
    }

    #[test]
    fn community_tab_sits_next_to_library() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let ctx = egui::Context::default();
        let flags = std::sync::Arc::new(std::sync::Mutex::new(crate::builtin::settings::AppFlags::default()));
        let themes = std::sync::Arc::new(std::sync::Mutex::new(crate::app::ThemeState {
            manager: themes::ThemeManager::new(std::env::temp_dir(), std::env::temp_dir()),
            hot_reload: false,
            last_error: None,
            dirty: false,
            revision: 0,
        }));
        let layout = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let reg = crate::builtin::registry(rt.handle().clone(), ctx, flags, themes, layout);
        let main_ids: Vec<String> = reg
            .pages()
            .into_iter()
            .filter(|p| p.placement == extensions::Placement::Main)
            .map(|p| p.id)
            .collect();
        assert_eq!(main_ids, vec!["store", "library", PAGE, "profile"]);
    }

    #[test]
    fn broadcast_steam_id_only_accepts_steamcommunity_https() {
        assert_eq!(broadcast_steam_id("https://steamcommunity.com/broadcast/watch/76561198000000001"), Some(76561198000000001));
        assert_eq!(broadcast_steam_id("http://steamcommunity.com/broadcast/watch/76561198000000001"), None);
        assert_eq!(broadcast_steam_id("https://evil.example/broadcast/watch/76561198000000001"), None);
        assert_eq!(broadcast_steam_id("https://steamcommunity.com.evil.example/broadcast/watch/76561198000000001"), None);
    }


    // SteamGameMode reads the scoped Home book, not the community history
    // pages. Replaying a result must not retire a fresh Home presentation.
    #[test]
    fn w53_m47r_home_reconnect_preserves_current_activity_until_an_admitted_replacement() {
        use client::feed::Feed;
        use client::hub::{Request, Response};

        let owner = 41;
        let author = 100;
        let mut state = State::default();
        state.apply(&Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 0 }));
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch: 31 });
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::Friends(vec![(author, model::Relationship::Friend)]));

        let begin = |state: &mut State, login, language| {
            let Some(Request::ScopedHomeActivity(ticket)) =
                state.hub.begin_home_activity(owner, login, language, false)
            else {
                panic!("current Home read for {login}/{language}");
            };
            ticket
        };
        let post = |text: String| Post {
            author, time: 1_700_000_000, kind: PostKind::Status, text, ..Default::default()
        };
        let publish = |state: &mut State, ticket, result| {
            state.apply(&Event::Hub(Response::ScopedHomeActivity { ticket, result }));
        };
        let before_disconnect = begin(&mut state, 31, "english");
        publish(&mut state, before_disconnect.clone(), Ok(Feed {
            posts: vec![post("Before reconnect".into())], next: 0,
        }));
        assert!(state.hub.home_activity(owner, "english").is_some());

        state.apply(&Event::Link(client::Link::Offline));
        assert!(state.hub.home_activity(owner, "english").is_none());
        state.apply(&Event::Link(client::Link::Online));
        assert!(state.hub.begin_home_activity(owner, 31, "english", false).is_none(),
            "Online alone must not revive retired Home read authority");
        state.apply(&Event::LaunchEpoch { owner, epoch: 32 });
        state.apply(&Event::Friends(vec![(author, model::Relationship::Friend)]));

        let previous_language = begin(&mut state, 32, "english");
        let current = begin(&mut state, 32, "schinese");
        publish(&mut state, previous_language.clone(), Ok(Feed::default()));
        assert!(state.hub.home_activity(owner, "schinese").is_none(),
            "wrong-language empty result cannot replace current Loading");
        let body = "Synthetic activity text \u{1f642} ".repeat(40);
        publish(&mut state, current.clone(), Ok(Feed {
            posts: vec![post(body.clone())], next: 0,
        }));
        publish(&mut state, before_disconnect, Ok(Feed::default()));
        publish(&mut state, previous_language, Err("obsolete language".into()));
        publish(&mut state, current.clone(), Ok(Feed::default()));
        publish(&mut state, current, Err("duplicate terminal result".into()));
        let ready = state.hub.home_activity(owner, "schinese").unwrap().as_ref().unwrap();
        assert_eq!(ready.posts.len(), 1);
        assert_eq!(ready.posts[0].text, body);
        assert!(state.hub.home_activity(owner, "english").is_none());

        let empty = begin(&mut state, 32, "english");
        publish(&mut state, empty, Ok(Feed::default()));
        assert!(state.hub.home_activity(owner, "english").unwrap().as_ref().unwrap().posts.is_empty());
        assert!(state.hub.home_activity(owner, "schinese").is_none());
        let unavailable = begin(&mut state, 32, "schinese");
        publish(&mut state, unavailable, Err("current read failed".into()));
        assert_eq!(state.hub.home_activity(owner, "schinese").unwrap().as_ref().unwrap_err(),
            "current read failed");
    }

    #[test]
    fn w53_friends_auto_expand_no_empty_flicker_and_older_button_clickable_across_locales_and_scales() {
        struct LangGuard(i18n::Lang);
        impl Drop for LangGuard {
            fn drop(&mut self) {
                i18n::set_language(self.0);
            }
        }
        let _guard = LangGuard(i18n::language());

        fn collect_texts(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Text(t) => {
                    out.push((t.galley.text().to_owned(), t.galley.rect.translate(t.pos.to_vec2())));
                }
                egui::Shape::Vec(list) => {
                    for s in list {
                        collect_texts(s, out);
                    }
                }
                _ => {}
            }
        }

        fn run_friends_frame(
            egui_ctx: &egui::Context,
            textures: &mut crate::test_textures::FrameTextures,
            scale: f32,
            click: Option<egui::Pos2>,
            home: &mut CommunityHome,
            state: &State,
            theme: &Theme,
            local: &local::LocalState,
            client: &client::Client,
            registry: &mut extensions::Registry,
            actions: &mut Vec<extensions::Action>,
        ) -> Vec<(String, Rect)> {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 1400.0)));
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
            if let Some(pos) = click {
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                });
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut out = egui_ctx.run_ui(raw, |ui| {
                let mut ctx = Ctx::new(state, local, theme, 1.0, client, registry, actions);
                home.friends(ui, theme, &mut ctx);
            });
            textures.finish(&mut out);
            let mut texts = Vec::new();
            for clipped in &out.shapes {
                collect_texts(&clipped.shape, &mut texts);
            }
            texts
        }

        let seed_status_pages = |state: &mut State, steam_lang: &str, count: usize, tail_next: u64| {
            state.hub.set_activity_language(steam_lang);
            let mut start = 0u64;
            for idx in 0..count {
                let next = if idx + 1 < count {
                    ((count - idx) as u64) * 100
                } else {
                    tail_next
                };
                state.apply(&Event::Hub(client::hub::Response::ScopedActivity {
                    start,
                    language: steam_lang.to_owned(),
                    result: Ok(client::feed::Feed {
                        posts: vec![Post {
                            kind: PostKind::Status,
                            author: 76561198000000002,
                            text: format!("status-{idx}"),
                            ..Default::default()
                        }],
                        next,
                    }),
                }));
                start = next;
            }
        };

        let egui_ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();

        for (lang, other_lang) in [
            (i18n::Lang::English, i18n::Lang::SimplifiedChinese),
            (i18n::Lang::SimplifiedChinese, i18n::Lang::English),
        ] {
            for scale in [1.0f32, 1.5f32] {
                i18n::set_language(lang);
                let steam_lang = lang.steam_name();
                let empty_title = t!("Nothing new from your friends").to_string();
                let older_label = t!("Show older activity").to_string();

                // 1) Auto-expand frame (< 30 days, filtered empty, more == true):
                //    must show skeletons without flashing empty state or the older button.
                let (send, mut cmds) = tokio::sync::mpsc::unbounded_channel();
                let client = client::Client::from_sender(send);
                let mut state = signed_in();
                seed_status_pages(&mut state, steam_lang, FIRST_DAYS, 50);
                let mut home = CommunityHome::default();
                home.days = FIRST_DAYS;
                home.friend_filter = FriendFilter::Reviews;

                let texts = run_friends_frame(
                    &egui_ctx, &mut textures, scale, None, &mut home, &state, &theme, &local, &client, &mut registry, &mut actions,
                );
                assert_eq!(home.days, FIRST_DAYS * 2, "auto-expand should advance days ({lang:?} @{scale}x)");
                assert!(
                    !texts.iter().any(|(s, _)| s == &empty_title),
                    "auto-expand frame must not flicker empty state ({lang:?} @{scale}x)"
                );
                assert!(
                    !texts.iter().any(|(s, _)| s.contains(&older_label)),
                    "auto-expand frame should show skeletons instead of older button ({lang:?} @{scale}x)"
                );

                // 2) After 30 days with 0 matching posts and feed.next != 0:
                //    renders empty state AND keeps 'Show older activity' visible and clickable.
                let mut state30 = signed_in();
                seed_status_pages(&mut state30, steam_lang, 30, 50);
                let mut home30 = CommunityHome::default();
                home30.days = 30;
                home30.friend_filter = FriendFilter::Reviews;

                let texts30 = run_friends_frame(
                    &egui_ctx, &mut textures, scale, None, &mut home30, &state30, &theme, &local, &client, &mut registry, &mut actions,
                );
                assert_eq!(home30.days, 30);
                assert!(
                    texts30.iter().any(|(s, _)| s == &empty_title),
                    "30-day filtered empty state should render empty copy ({lang:?} @{scale}x)"
                );
                let older_rect = texts30
                    .iter()
                    .find(|(s, _)| s.contains(&older_label))
                    .map(|(_, r)| *r)
                    .expect("Show older activity button must remain rendered when feed.next != 0");

                let _ = run_friends_frame(
                    &egui_ctx, &mut textures, scale, Some(older_rect.center()), &mut home30, &state30, &theme, &local, &client, &mut registry, &mut actions,
                );
                assert_eq!(
                    home30.days,
                    30 + FIRST_DAYS,
                    "clicking Show older activity must expand days ({lang:?} @{scale}x)"
                );

                let _ = run_friends_frame(
                    &egui_ctx, &mut textures, scale, None, &mut home30, &state30, &theme, &local, &client, &mut registry, &mut actions,
                );
                let mut requested_next = false;
                while let Ok(cmd) = cmds.try_recv() {
                    if let Command::Hub(Request::Activity { start: 50, language }) = cmd && language == steam_lang {
                        requested_next = true;
                    }
                }
                assert!(requested_next, "expanding past 30 days should request next cursor 50 in {steam_lang}");

                // 3) Switching UI language must not reuse old-language cached pages and must request start=0 in new language.
                i18n::set_language(other_lang);
                let other_steam = other_lang.steam_name();
                let other_empty = t!("Nothing new from your friends").to_string();
                let switched_texts = run_friends_frame(
                    &egui_ctx, &mut textures, scale, None, &mut home30, &state30, &theme, &local, &client, &mut registry, &mut actions,
                );
                assert!(
                    !switched_texts.iter().any(|(s, _)| s == &other_empty),
                    "language switch should show loading skeletons instead of empty state ({other_lang:?} @{scale}x)"
                );
                let mut requested_new_lang = false;
                while let Ok(cmd) = cmds.try_recv() {
                    if let Command::Hub(Request::Activity { start: 0, language }) = cmd && language == other_steam {
                        requested_new_lang = true;
                    }
                }
                assert!(requested_new_lang, "language switch should request activity start=0 for {other_steam}");
            }
        }
    }
}
