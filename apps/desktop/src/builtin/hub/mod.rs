//! Native community pages, laid out like Steam's: a game's community hub
//! (screenshots, artwork, videos, news), Workshop item pages, guides,
//! discussions and achievements (yours, compared with a friend's).
//!
//! Data comes from `client::hub` (Steam's services, plus community pages
//! where there's no service). The same [`HubView`] draws them as pages in
//! the main window and inside windows of the Shift+Tab overlay, so nothing
//! here opens a browser except links to other websites.

mod achievements;
pub mod demo;
mod files;
mod forum;
pub mod post;
pub mod rich;

use client::hub::{self, FileEntry, FileKind, FileQuery, ReaderPage, ReaderTarget, ReaderTicket, Request};
use client::{Command, Event, State};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Ui, vec2};
use extensions::{Action, Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use model::{AppId, SteamId, art};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use ui::{Theme, icons, widgets as w};

/// Phosphor glyphs the shared icon list doesn't have yet.
pub const THUMBS_DOWN: &str = "\u{E48C}";
pub const FILM: &str = "\u{E792}";
pub const NEWSPAPER: &str = "\u{E344}";
pub const IMAGES: &str = "\u{E836}";

/// Tabs of a game's community hub, as on Steam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HubTab {
    #[default]
    All,
    Discussions,
    Screenshots,
    Artwork,
    Videos,
    Workshop,
    News,
    Guides,
}

impl HubTab {
    const ALL: [HubTab; 8] = [HubTab::All, HubTab::Discussions, HubTab::Screenshots, HubTab::Artwork, HubTab::Videos, HubTab::Workshop, HubTab::News, HubTab::Guides];

    fn label(self) -> String {
        match self {
            HubTab::All => t!("All"),
            HubTab::Discussions => t!("Discussions"),
            HubTab::Screenshots => t!("Screenshots"),
            HubTab::Artwork => t!("Artwork"),
            HubTab::Videos => t!("Videos"),
            HubTab::Workshop => t!("Workshop"),
            HubTab::News => t!("News"),
            HubTab::Guides => t!("Guides"),
        }
        .to_string()
    }

    fn slug(self) -> &'static str {
        match self {
            HubTab::All => "all",
            HubTab::Discussions => "discussions",
            HubTab::Screenshots => "screenshots",
            HubTab::Artwork => "artwork",
            HubTab::Videos => "videos",
            HubTab::Workshop => "workshop",
            HubTab::News => "news",
            HubTab::Guides => "guides",
        }
    }

    fn from_slug(s: &str) -> HubTab {
        HubTab::ALL.into_iter().find(|t| t.slug() == s).unwrap_or_default()
    }
}

/// One page of community content.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    Hub { app: AppId, tab: HubTab },
    /// A Workshop item, screenshot, artwork or guide (guides show as guides).
    Item(u64),
    /// Detail reached from an exact desktop Workshop catalog.
    WorkshopFile { app: AppId, id: u64 },
    Guides(AppId),
    Forum { app: AppId, forum: String },
    /// A discussion thread by its Steam link.
    Thread(String),
    Achievements { app: AppId, friend: Option<SteamId> },
    /// Screenshots, artwork, videos, Workshop items or guides someone shared.
    UserFiles { user: SteamId, kind: FileKind },
    /// Another page of the app (store, Workshop browser, profile).
    Page(String, Option<String>),
}

/// The pages this extension draws.
pub const PAGES: [&str; 7] = ["hub", "workshop_item", "guides", "discussions", "thread", "achievements", "user_files"];

/// URL-ish names for kinds of shared files (page arguments).
pub fn kind_slug(k: FileKind) -> &'static str {
    match k {
        FileKind::Screenshots => "screenshots",
        FileKind::Art => "artwork",
        FileKind::Videos => "videos",
        FileKind::Guides => "guides",
        FileKind::Collections => "collections",
        FileKind::Items => "workshop",
    }
}

fn kind_from_slug(s: &str) -> FileKind {
    [FileKind::Screenshots, FileKind::Art, FileKind::Videos, FileKind::Guides, FileKind::Collections, FileKind::Items].into_iter().find(|k| kind_slug(*k) == s).unwrap_or(FileKind::Screenshots)
}

#[test]
fn m26l_workshop_catalog_route_requires_both_app_and_file() {
    let target = View::WorkshopFile { app: 11, id: 7 };
    let (p, args) = target.to_page();
    assert_eq!(View::from_page(&p, args.as_deref()), Some(target));
    assert_eq!(View::from_page("workshop_item", Some("7")), Some(View::Item(7)));
    assert_eq!(View::from_page("guide", Some("7")), Some(View::Item(7)));
    for arg in ["0/7", "11/0", "11/7/2", "11/", "/7"] {
        assert_eq!(View::from_page("workshop_item", Some(arg)), None);
    }
}

impl View {
    pub fn to_page(&self) -> (String, Option<String>) {
        let p = |s: &str| s.to_string();
        match self {
            View::Hub { app, tab: HubTab::All } => (p("hub"), Some(app.to_string())),
            View::Hub { app, tab } => (p("hub"), Some(format!("{app}/{}", tab.slug()))),
            View::Item(id) => (p("workshop_item"), Some(id.to_string())),
            View::WorkshopFile { app, id } => (p("workshop_item"), Some(format!("{app}/{id}"))),
            View::Guides(app) => (p("guides"), Some(app.to_string())),
            View::Forum { app, forum } if forum.is_empty() => (p("discussions"), Some(app.to_string())),
            View::Forum { app, forum } => (p("discussions"), Some(format!("{app}/{forum}"))),
            View::Thread(url) => (p("thread"), Some(url.clone())),
            View::Achievements { app, friend: None } => (p("achievements"), Some(app.to_string())),
            View::Achievements { app, friend: Some(f) } => (p("achievements"), Some(format!("{app}/{f}"))),
            View::UserFiles { user, kind } => (p("user_files"), Some(format!("{user}/{}", kind_slug(*kind)))),
            View::Page(page, arg) => (page.clone(), arg.clone()),
        }
    }

    pub fn from_page(page: &str, arg: Option<&str>) -> Option<View> {
        let arg = arg.unwrap_or_default();
        let (first, rest) = arg.split_once('/').unwrap_or((arg, ""));
        let app = first.parse::<AppId>().ok();
        Some(match page {
            "hub" => View::Hub { app: app?, tab: HubTab::from_slug(rest) },
            "workshop_item" if !rest.is_empty() => {
                let app = app.filter(|app| *app != 0)?;
                let id = rest.parse::<u64>().ok().filter(|id| *id != 0)?;
                View::WorkshopFile { app, id }
            }
            "workshop_item" | "guide" => View::Item(arg.parse().ok()?),
            "guides" => View::Guides(app?),
            "discussions" => View::Forum { app: app?, forum: rest.to_string() },
            "thread" => View::Thread(arg.to_string()).filter_thread()?,
            "achievements" => View::Achievements { app: app?, friend: rest.parse().ok() },
            "user_files" => View::UserFiles { user: first.parse().ok()?, kind: kind_from_slug(rest) },
            _ => return None,
        })
    }

    fn filter_thread(self) -> Option<View> {
        match &self {
            View::Thread(u) if u.starts_with("https://steamcommunity.com/") => Some(self),
            _ => None,
        }
    }

    /// The game this page belongs to, if known without loading.
    fn app(&self) -> Option<AppId> {
        match self {
            View::Hub { app, .. } | View::Guides(app) | View::Forum { app, .. } | View::Achievements { app, .. } => Some(*app),
            View::Thread(url) => url.split("/app/").nth(1)?.split('/').next()?.parse().ok(),
            _ => None,
        }
    }

    /// Short name for a back button or window title.
    pub fn title(&self, state: &State) -> String {
        let game = |a: &AppId| state.app_name(*a).unwrap_or_default().to_string();
        match self {
            View::Hub { app, tab: HubTab::All } => format!("{} · {}", game(app), t!("Community hub")),
            View::Hub { app, tab } => format!("{} · {}", game(app), tab.label()),
            View::WorkshopFile { .. } => t!("Workshop").to_string(),
            View::Item(id) => match state.hub.items.get(id) {
                Some(Ok(i)) => i.entry.title.clone(),
                _ => t!("Workshop").to_string(),
            },
            View::Guides(app) => format!("{} · {}", game(app), t!("Guides")),
            View::Forum { app, .. } => format!("{} · {}", game(app), t!("Discussions")),
            View::Thread(_) => t!("Discussions").to_string(),
            View::Achievements { app, .. } => format!("{} · {}", game(app), t!("Achievements")),
            View::UserFiles { user, kind } => format!("{} · {}", state.persona(*user).name, files::kind_title(*kind)),
            View::Page(p, _) => p.clone(),
        }
    }
}

/// Where a Steam link goes in the app. `None` = not a page we draw (it then
/// opens in the browser).
pub fn route(url: &str) -> Option<View> {
    let url = rich::unwrap_link(url);
    let lower = url.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let param = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}="))).map(|v| v.split('#').next().unwrap_or(v).to_string());
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let num = |s: Option<&&str>| s.and_then(|s| s.parse::<u64>().ok());
    match host {
        "steamcommunity.com" => match parts.as_slice() {
            ["sharedfiles" | "workshop", "filedetails", ..] => Some(View::Item(param("id")?.parse().ok()?)),
            ["workshop", "browse", ..] => Some(View::Page("workshop".into(), Some(param("appid")?))),
            ["app", id, more @ ..] => {
                let app = id.parse().ok()?;
                Some(match more {
                    [] => View::Hub { app, tab: HubTab::All },
                    ["guides", ..] => View::Guides(app),
                    ["screenshots", ..] => View::Hub { app, tab: HubTab::Screenshots },
                    ["images", ..] => View::Hub { app, tab: HubTab::Artwork },
                    ["videos", ..] => View::Hub { app, tab: HubTab::Videos },
                    ["allnews" | "news", ..] => View::Hub { app, tab: HubTab::News },
                    ["workshop", ..] => View::Page("workshop".into(), Some(app.to_string())),
                    ["achievements", ..] => View::Achievements { app, friend: None },
                    [forum @ ("discussions" | "tradingforum" | "eventcomments"), tail @ ..] => {
                        // /discussions/<n>/<topic>/ is a thread; /discussions/<n>/ a forum.
                        let (sub, topic) = match (forum, tail) {
                            (&"discussions", [n, topic, ..]) => (format!("discussions/{n}/"), Some(*topic)),
                            (&"discussions", [n]) => (format!("discussions/{n}/"), None),
                            (&"discussions", []) => (String::new(), None),
                            (f, [topic, ..]) => (format!("{f}/"), Some(*topic)),
                            (f, []) => (format!("{f}/"), None),
                        };
                        match topic.filter(|t| t.chars().all(|c| c.is_ascii_digit())) {
                            Some(topic) => {
                                View::Thread(format!("https://steamcommunity.com/app/{app}/{sub}{topic}/"))
                            }
                            None => View::Forum { app, forum: sub },
                        }
                    }
                    _ => View::Hub { app, tab: HubTab::All },
                })
            }
            ["stats", id, ..] => Some(View::Achievements { app: id.parse().ok()?, friend: None }),
            ["profiles", id, "stats", app, ..] => Some(View::Achievements { app: app.parse().ok()?, friend: id.parse().ok() }),
            ["profiles", id, what @ ("screenshots" | "images" | "videos" | "myworkshopfiles"), ..] => {
                let kind = match *what {
                    "images" => FileKind::Art,
                    "videos" => FileKind::Videos,
                    "myworkshopfiles" if param("section").as_deref() == Some("guides") => FileKind::Guides,
                    "myworkshopfiles" => FileKind::Items,
                    _ => FileKind::Screenshots,
                };
                Some(View::UserFiles { user: num(Some(id))?, kind })
            }
            ["profiles", id, "inventory", ..] => Some(View::Page("inventory".into(), Some(num(Some(id))?.to_string()))),
            ["profiles", id, ..] => Some(View::Page("profile".into(), Some(num(Some(id))?.to_string()))),
            _ => None,
        },
        "store.steampowered.com" => match parts.as_slice() {
            ["app", id, ..] => Some(View::Page("store".into(), Some(format!("app:{}", id.parse::<AppId>().ok()?)))),
            _ => None,
        },
        _ => None,
    }
}

/// Receipt acceptance is local to this account, game, published file and
/// attempt. A receipt cannot create an expectation or select its own account.
#[derive(Default)]
struct WorkshopSubscriptionBook {
    owner: SteamId,
    known: HashMap<(AppId, u64), bool>,
    pending: HashMap<(AppId, u64), (client::WorkshopMutationTicket, std::time::Instant)>,
}

impl WorkshopSubscriptionBook {
    const RESPONSE_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);
    fn bind(&mut self, owner: SteamId) {
        if self.owner != owner { *self = Self { owner, ..Default::default() }; }
    }

    fn begin(&mut self, owner: SteamId, app: AppId, id: u64, on: bool, now: std::time::Instant)
        -> Option<client::WorkshopMutationTicket>
    {
        if owner == 0 || app == 0 || id == 0 { return None; }
        self.bind(owner);
        self.pending.retain(|_, (_, since)| now.saturating_duration_since(*since) < Self::RESPONSE_WINDOW);
        if self.pending.contains_key(&(app, id)) || self.pending.len() >= 256 { return None; }
        let ticket = client::WorkshopMutationTicket::new(owner, app, id, on)?;
        self.pending.insert((app, id), (ticket, now));
        Some(ticket)
    }

    fn finish(&mut self, owner: SteamId, ticket: client::WorkshopMutationTicket,
              success: bool, now: std::time::Instant) -> bool {
        let key = (ticket.app_id, ticket.file_id);
        if self.owner != owner || ticket.owner != owner || owner == 0 { return false; }
        let Some(&(expected, since)) = self.pending.get(&key) else { return false };
        if ticket != expected { return false; }
        self.pending.remove(&key);
        if now.saturating_duration_since(since) >= Self::RESPONSE_WINDOW { return false; }
        if success { self.known.insert(key, ticket.subscribe); }
        true
    }
}

static SUBSCRIBED: Mutex<Option<WorkshopSubscriptionBook>> = Mutex::new(None);

pub(super) fn begin_workshop_change(owner: SteamId, app: AppId, file: u64, on: bool) -> Option<Command> {
    SUBSCRIBED.lock().ok()?.get_or_insert_with(Default::default)
        .begin(owner, app, file, on, std::time::Instant::now()).map(Command::WorkshopMutation)
}

pub(super) fn workshop_change_pending(owner: SteamId, app: AppId, file: u64) -> bool {
    SUBSCRIBED.lock().ok().is_some_and(|b| b.as_ref().is_some_and(|b| b.owner == owner && owner != 0
        && b.pending.get(&(app,file)).is_some_and(|(_,since)| since.elapsed() < WorkshopSubscriptionBook::RESPONSE_WINDOW)))
}

pub(super) fn scoped_subscription(owner: SteamId, app: AppId, file: u64) -> Option<bool> {
    if owner == 0 || app == 0 || file == 0 { return None; }
    SUBSCRIBED.lock().ok()?.as_ref().filter(|b| b.owner == owner)?.known.get(&(app,file)).copied()
}

pub(crate) fn workshop_ready(state: &State, app: AppId) -> bool {
    app != 0 && state.steam_id != 0 && state.online() && state.account != "demo"
}

pub(crate) fn active_workshop_owner(tracked: Option<SteamId>, state: &State) -> Option<SteamId> {
    if state.steam_id != 0 && state.account != "demo" && state.online() && tracked == Some(state.steam_id) {
        Some(state.steam_id)
    } else {
        None
    }
}

pub fn clear_subscribed() {
    *SUBSCRIBED.lock().unwrap() = None;
}

// Legacy file-only callers retain their projection, but it cannot qualify a
// scoped read or acknowledge a newly reviewed mutation for a specific game.
pub fn set_subscribed_for(owner: SteamId, id: u64, on: bool) {
    if owner == 0 || id == 0 { return; }
    let mut guard = SUBSCRIBED.lock().unwrap();
    let book = guard.get_or_insert_with(Default::default);
    book.bind(owner);
    book.known.insert((0,id),on);
}

pub fn subscribed_for(owner: SteamId, id: u64) -> Option<bool> {
    if owner == 0 || id == 0 { return None; }
    let guard = SUBSCRIBED.lock().ok()?;
    let book = guard.as_ref().filter(|b| b.owner == owner)?;
    let mut found = book.known.iter().filter_map(|((_,file),on)| (*file == id).then_some(*on));
    let first = found.next()?;
    found.all(|other| other == first).then_some(first)
}

#[derive(Default)]
struct ReaderLogin {
    owner: SteamId,
    generation: u64,
}

static READER_LOGIN: Mutex<ReaderLogin> = Mutex::new(ReaderLogin { owner: 0, generation: 0 });
static READER_ATTEMPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn note_reader_login(event: &Event, state: &State) {
    let mut stamp = READER_LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    let owner = match event {
        Event::LoggedIn { steam_id, account } => if account == "demo" { 0 } else { *steam_id },
        Event::LoggedOut { .. } | Event::LoginCancelled | Event::LoginFailed(_)
        | Event::ConnectionError { .. } | Event::Link(client::Link::Offline | client::Link::Reconnecting { .. }) => 0,
        Event::Link(client::Link::Online) if state.phase == client::state::Phase::LoggedIn => {
            if stamp.owner == state.steam_id { return; }
            state.steam_id
        }
        _ => return,
    };
    stamp.owner = owner;
    stamp.generation = stamp.generation.saturating_add(1);
}

/// Login observation is independent of rendered frames, including a fast same-account relogin.
pub(crate) fn native_reader_owner(state: &State) -> Option<(SteamId, u64)> {
    if state.phase != client::state::Phase::LoggedIn || state.link != client::Link::Online || state.steam_id == 0 {
        return None;
    }
    let stamp = READER_LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    (stamp.owner == state.steam_id && stamp.generation != 0).then_some((stamp.owner, stamp.generation))
}

/// The native host is the sole arbiter of a fresh, visible contact/confirm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReaderAdmission { None, Confirm, Pointer }

enum ReaderFocus<'a> {
    Witnessed(&'a mut dyn FnMut(&Ui, &egui::Response) -> ReaderAdmission),
    // Retain the existing isolated guide-painter fixture API, not a second
    // production path for unscoped native pointer dispatch.
    #[cfg(test)]
    Fixture(&'a mut dyn FnMut(&Ui, &egui::Response) -> bool),
}

/// A frame's choices are owned by one login, app and reader visit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReaderVisit {
    pub(crate) app: AppId,
    pub(crate) generation: u64,
    pub(crate) token: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ReaderSource { Pointer, Confirm }

#[derive(Clone, Copy)]
struct ReaderHit {
    source: ReaderSource,
    anchor: Option<egui::Id>,
}

enum GuideAction {
    EditSearch, SubmitSearch, CancelSearch, Sort(u32), Days(u32),
    Category(&'static str), Language, Page(u32), Retry,
}

enum ReaderAction {
    Route(View),
    Guide { entry: Box<FileEntry>, ticket: ReaderTicket },
    MediaOpen { entry: hub::PublicMediaEntry, ticket: ReaderTicket },
    MediaPage { page: u32, ticket: ReaderTicket },
    MediaRetry { ticket: ReaderTicket },
    MediaClose { ticket: ReaderTicket },
    Filter(GuideAction),
}

pub(crate) struct ReaderChoice {
    visit: ReaderVisit,
    hit: ReaderHit,
    action: ReaderAction,
}

fn reader_offer(choice: &mut Option<ReaderChoice>, visit: ReaderVisit, hit: ReaderHit, action: ReaderAction) {
    if choice.as_ref().is_none_or(|old| old.hit.source < hit.source) {
        *choice = Some(ReaderChoice { visit, hit, action });
    }
}

#[derive(Default)]
pub(crate) struct ReaderUpdate {
    pub(crate) focus: Option<Option<egui::Id>>,
    pub(crate) show_osk: bool,
    pub(crate) retire_requests: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderLoad { Pending, Observed, Expired }

impl ReaderLoad {
    fn accept_at(&mut self, elapsed: std::time::Duration) -> bool {
        if *self == Self::Pending && elapsed >= std::time::Duration::from_secs(15) {
            *self = Self::Expired;
        }
        *self != Self::Expired
    }
}

struct GuideEdit {
    app: AppId,
    anchor: Option<egui::Id>,
    focus_field: bool,
}

/// What a view needs from the app while it draws; commands, actions and
/// pages to open are collected and handed over afterwards.
pub struct Io<'a> {
    pub state: &'a State,
    pub cmds: Vec<Command>,
    pub actions: Vec<Action>,
    pub open: Vec<View>,
    /// Drawn inside an overlay window (narrower, no app navigation).
    pub overlay: bool,
    native_app: Option<AppId>,
    reader_visit: Option<ReaderVisit>,
    reader_hit: Option<ReaderHit>,
    reader_choice: Option<ReaderChoice>,
    reader_scroll: f32,
    focus: Option<ReaderFocus<'a>>,
}

impl<'a> Io<'a> {
    pub fn new(state: &'a State, overlay: bool) -> Self {
        Self { state, cmds: Vec::new(), actions: Vec::new(), open: Vec::new(), overlay,
            native_app: None, reader_visit: None, reader_hit: None, reader_choice: None, reader_scroll: 0.0, focus: None }
    }

    pub(crate) fn new_witnessed_reader(
        state: &'a State, visit: ReaderVisit,
        focus: &'a mut dyn FnMut(&Ui, &egui::Response) -> ReaderAdmission, reader_scroll: f32,
    ) -> Self {
        Self { native_app: Some(visit.app), reader_visit: Some(visit),
            focus: Some(ReaderFocus::Witnessed(focus)), reader_scroll, ..Self::new(state, false) }
    }

    #[cfg(test)]
    pub(crate) fn new_reader(state: &'a State, visit: ReaderVisit,
        focus: &'a mut dyn FnMut(&Ui, &egui::Response) -> bool, reader_scroll: f32) -> Self {
        Self { native_app: Some(visit.app), reader_visit: Some(visit),
            focus: Some(ReaderFocus::Fixture(focus)), reader_scroll, ..Self::new(state, false) }
    }

    pub(crate) fn finish_reader(self, visit: ReaderVisit) -> (Vec<Command>, Option<ReaderChoice>) {
        if self.reader_visit != Some(visit) { return (Vec::new(), None); }
        (self.cmds, self.reader_choice)
    }

    fn native(&self) -> bool { self.native_app.is_some() }

    fn hit(&mut self, ui: &Ui, response: &egui::Response) -> Option<ReaderHit> {
        if !ui.is_enabled() || !response.enabled() { return None; }
        let source = match self.focus.as_mut() {
            Some(ReaderFocus::Witnessed(hit)) => match hit(ui, response) {
                ReaderAdmission::Confirm => ReaderSource::Confirm,
                ReaderAdmission::Pointer if response.clicked() => ReaderSource::Pointer,
                // Direct retry/header actions use hit() before host applies
                // a ReaderChoice. A clicked Response alone is insufficient.
                _ => return None,
            },
            #[cfg(test)]
            Some(ReaderFocus::Fixture(hit)) => {
                if hit(ui, response) { ReaderSource::Confirm }
                else if response.clicked() { ReaderSource::Pointer }
                else { return None; }
            }
            // Non-native desktop hub keeps its ordinary egui path.
            None if response.clicked() => ReaderSource::Pointer,
            None => return None,
        };
        Some(ReaderHit { source, anchor: Some(response.id) })
    }

    /// Register with the host even when clipped, but do not commit a partly
    /// visible or dragged-over media control. The host supplies the fresh A
    /// edge and cancels competing input on page change/back.
    fn media_hit(&mut self, ui: &Ui, response: &egui::Response) -> Option<ReaderHit> {
        let picked = self.hit(ui, response)?;
        (ui.clip_rect().contains_rect(response.rect) && !response.dragged()).then_some(picked)
    }

    /// Passive text stop. The native host registers focus/scroll geometry;
    /// no ReaderHit is retained, no ReaderChoice or command is offered.
    fn reader_text_stop(&mut self, ui:&Ui, response:&egui::Response) {
        if self.native() && !response.sense.senses_click(){
            let _=self.hit(ui,response);
        }
    }

    fn activate(&mut self, ui: &Ui, response: egui::Response) -> bool {
        self.reader_hit = self.hit(ui, &response);
        self.reader_hit.is_some()
    }

    fn offer_reader(&mut self, hit: ReaderHit, action: ReaderAction) {
        if let Some(visit) = self.reader_visit {
            reader_offer(&mut self.reader_choice, visit, hit, action);
        }
    }

    fn guide_control(&mut self, ui: &Ui, response: egui::Response, action: GuideAction) {
        if let Some(hit) = self.hit(ui, &response) {
            self.offer_reader(hit, ReaderAction::Filter(action));
        }
    }

    fn guide_key(&mut self, action: GuideAction) {
        self.offer_reader(ReaderHit { source: ReaderSource::Confirm, anchor: None }, ReaderAction::Filter(action));
    }
    fn send(&mut self, c: Command) {
        self.cmds.push(c);
    }
    fn go(&mut self, v: View) {
        if self.native() {
            let hit = self.reader_hit.take().unwrap_or(ReaderHit { source: ReaderSource::Pointer, anchor: None });
            self.offer_reader(hit, ReaderAction::Route(v));
        } else {
            self.open.push(v);
        }
    }
    fn lang(&self) -> String {
        i18n::language().steam_name().to_string()
    }
}

/// Filters and paging of a list (guides, screenshots…).
#[derive(Debug, Clone)]
struct ListState {
    sort: u32,
    days: u32,
    search: String,
    submitted: String,
    page: u32,
    tags: BTreeSet<String>,
    my_language: bool,
}

fn guide_entry_matches(app: AppId, entry: &FileEntry) -> bool {
    app != 0 && entry.app_id == app && entry.creator != 0 && entry.id != 0 && !entry.mature
}

impl ListState {
    fn commit_search(&mut self) -> bool {
        let query = self.search.trim();
        if self.submitted == query { return false; }
        self.submitted = query.to_owned();
        self.page = 1;
        true
    }
}

impl Default for ListState {
    fn default() -> Self {
        Self { sort: 3, days: 7, search: String::new(), submitted: String::new(), page: 1, tags: BTreeSet::new(), my_language: false }
    }
}

fn media_slot(kind: FileKind) -> Option<u8> {
    match kind {
        FileKind::Screenshots => Some(5),
        FileKind::Art => Some(6),
        _ => None,
    }
}

fn media_entry_matches(app: AppId, kind: FileKind, entry: &hub::PublicMediaEntry) -> bool {
    app != 0 && entry.app == app && entry.kind == kind && entry.id != 0
        && media_slot(kind).is_some()
        && hub::public_media_url(&entry.preview).is_some() && reader_image(&entry.preview)
        && hub::public_media_url(&entry.image).is_some() && reader_image(&entry.image)
}

// Capture a list viewport only from the frame that admitted a native
// opening. Keep it outside egui's ScrollArea state, which a short Loading
// page otherwise clamps before it can draw the returning list.
struct ReaderListPosition {
    visit: ReaderVisit,
    owner: SteamId,
    language: String,
    body: egui::Id,
    offset: f32,
}

enum ReaderListTarget {
    Guide { target: ReaderTarget, id: u64, creator: SteamId },
    All(Option<(FileKind, u64)>),
}

struct ReaderListReturn {
    position: ReaderListPosition,
    target: ReaderListTarget,
}

fn hub_banner_columns(banner: Rect, overlay: bool, store_width: Option<f32>) -> (Rect, Rect, Option<Rect>) {
    let pad = (if overlay { 12.0_f32 } else { 32.0_f32 }).min(banner.width() * 0.12);
    let cap_h: f32 = if overlay { 44.0 } else { 62.0 };
    let cover_width = (cap_h * 460.0 / 215.0).min((banner.width() - 2.0 * pad) * 0.42);
    let cover_h = cover_width * 215.0 / 460.0;
    let content_right = banner.right() - pad;
    let bottom = banner.bottom() - 12.0;
    let cover = Rect::from_min_size(
        egui::pos2(banner.left() + pad, bottom - cover_h), vec2(cover_width, cover_h),
    );
    let title_left = (cover.right() + 14.0).min(content_right);
    let right = store_width.filter(|width| content_right - title_left >= *width + 110.0)
        .map(|width| Rect::from_min_max(
            egui::pos2(content_right - width, bottom - cap_h),
            egui::pos2(content_right, bottom),
        ));
    let title_right = right.map_or(content_right, |rect| rect.left() - 14.0);
    let title = Rect::from_min_max(
        egui::pos2(title_left, bottom - cap_h + 4.0), egui::pos2(title_right, bottom),
    );
    (cover, title, right)
}

struct MediaSelection {
    visit: ReaderVisit,
    reset_scroll: bool,
    ticket: ReaderTicket,
    entry: hub::PublicMediaEntry,
    anchor: Option<egui::Id>,
    return_scroll: Option<ReaderListReturn>,
}

/// Draws community views and remembers their per-page state. The main
/// window has one; the overlay has its own with a back button.
#[derive(Default)]
pub struct HubView {
    /// Open views; the last one shows.
    pub stack: Vec<View>,
    language: &'static str,
    asked: HashMap<String, std::time::Instant>,
    lists: HashMap<(AppId, HubTab), ListState>,
    /// Page shown per forum / thread.
    pages: HashMap<String, u32>,
    // Only the last explicit topic click, scoped to this view and account.
    thread_origin: Option<(String, View)>,
    topic_return: Option<forum::TopicReturn>,
    scoped_workshop_item: Option<files::ScopedWorkshopPage>,
    /// Which picture of an item is large.
    media: HashMap<u64, usize>,
    /// Mature items the user chose to see.
    mature_ok: HashSet<u64>,
    lightbox: Option<String>,
    /// Open news post.
    news_open: Option<String>,
    /// Section to scroll to in a guide.
    scroll_to: Option<usize>,
    ach_filter: u8,
    ach_sort: u8,
    ach_page: achievements::AchievementPage,
    show_all_notes: bool,
    /// Game, show and sort picked on someone's files page.
    user_filters: HashMap<(SteamId, FileKind), hub::UserFilter>,
    /// The search in that page's game menu.
    user_game_search: String,
    reader_slots: HashMap<u8, (ReaderTicket, std::time::Instant, ReaderLoad)>,
    native_guide: Option<FileEntry>,
    // An accepted article opening gets a fresh scroll state, not a saved
    // section target or kinetic scroll from an earlier opening of that item.
    native_guide_scroll_reset: Option<(ReaderVisit, u64, SteamId)>,
    media_pages: HashMap<(AppId, FileKind), u32>,
    media_receipts: HashMap<FileKind, (ReaderTicket, hub::PublicMediaPage)>,
    native_media: Option<MediaSelection>,
    native_returns: Vec<(Option<egui::Id>, Option<FileEntry>, Option<ReaderListReturn>)>,
    reader_list_position: Option<ReaderListPosition>,
    reader_list_return: Option<ReaderListReturn>,
    guide_edit: Option<GuideEdit>,
}

impl HubView {
    pub fn current(&self) -> Option<&View> {
        self.stack.last()
    }

    fn observe_topic_return(&mut self, view: &View) {
        let Some(mark) = &mut self.topic_return else { return };
        let was_returning = mark.returning();
        if !mark.observe(view) {
            self.topic_return = None;
        } else if !was_returning && mark.returning() {
            // All back routes, including a direct overlay stack pop, need a
            // new exact list receipt. A prior list attempt cannot restore.
            self.reader_slots.remove(&3);
        }
    }

    /// Show a view (replacing the history when `reset`).
    pub fn open(&mut self, v: View, reset: bool) {
        self.observe_topic_return(&v);
        if !matches!((&v, &self.thread_origin), (View::Thread(url), Some((clicked, _))) if url == clicked) {
            self.thread_origin = None;
        }
        if reset {
            if matches!(&v, View::WorkshopFile { .. })
                || matches!(self.current(), Some(View::WorkshopFile { .. }))
            {
                self.media.clear();
                self.lightbox = None;
            }
            self.scoped_workshop_item = None;
            self.stack.clear();
            self.native_returns.clear();
            self.reader_list_position = None;
            self.reader_list_return = None;
            self.native_guide = None;
            self.native_guide_scroll_reset = None;
            self.native_media = None;
            self.media_receipts.clear();
            self.media_pages.clear();
            self.guide_edit = None;
            self.ach_page = achievements::AchievementPage::default();
            self.reader_slots.clear();
        }
        if self.stack.last() != Some(&v) {
            self.ach_page = achievements::AchievementPage::default();
            self.stack.push(v);
        }
        self.scroll_to = None;
    }

    fn reader_page(
        &mut self,
        io: &mut Io,
        app: AppId,
        target: ReaderTarget,
        retry: bool,
    ) -> Option<Result<ReaderPage, String>> {
        let Some((owner, login_generation)) = native_reader_owner(io.state) else {
            self.reader_slots.clear();
            return Some(Err("Sign in to Steam to read community content.".into()));
        };
        if app == 0 || io.native_app.is_some_and(|bound| bound != app) {
            return Some(Err("Not available in the read-only community reader.".into()));
        }
        let slot = match &target {
            ReaderTarget::Guides(_) => 0, ReaderTarget::Guide { .. } => 1,
            ReaderTarget::Comments { .. } => 2, ReaderTarget::Topics { .. } => 3,
            ReaderTarget::Thread { .. } => 4,
            ReaderTarget::PublicMedia { kind, .. } => match media_slot(*kind) {
                Some(slot) => slot,
                None => return Some(Err("Not available in the read-only community reader.".into())),
            },
        };
        let lang = io.lang();
        if retry || self.reader_slots.get(&slot).is_none_or(|(v, _, _)| {
            v.owner != owner || v.login_generation != login_generation
                || v.app != app || v.language != lang || v.target != target
        }) {
            let attempt = READER_ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let t = ReaderTicket { owner, login_generation, app, language: lang, attempt, target };
            self.reader_slots.insert(slot, (t.clone(), std::time::Instant::now(), ReaderLoad::Pending));
            io.send(Command::Hub(Request::Reader(t)));
        }
        let (ticket, since, status) = self.reader_slots.get_mut(&slot)?;
        if !status.accept_at(since.elapsed()) {
            return Some(Err("The community request timed out.".into()));
        }
        if let Some(result) = io.state.hub.reader(ticket) {
            *status = ReaderLoad::Observed;
            return Some(result.clone());
        }
        if *status == ReaderLoad::Observed {
            *status = ReaderLoad::Expired;
            return Some(Err("The community request timed out.".into()));
        }
        None
    }

    fn media_page_number(&self, app: AppId, kind: FileKind) -> u32 {
        self.media_pages.get(&(app, kind)).copied().unwrap_or(1)
    }

    /// The exact observed page is retained separately from the cache's raw
    /// return value. Kind/page/owner/login/app/language/attempt must all match.
    fn media_ticket(&self, visit: ReaderVisit, ticket: &ReaderTicket) -> Option<(FileKind, u32, u8)> {
        let ReaderTarget::PublicMedia { kind, page } = &ticket.target else { return None };
        let (kind, page) = (*kind, *page);
        let slot = media_slot(kind)?;
        if self.current() != Some(&View::Hub { app: visit.app, tab: HubTab::All })
            || ticket.app != visit.app || ticket.login_generation != visit.generation
            || ticket.owner == 0 || ticket.attempt == 0 || ticket.language != self.language
            || page != self.media_page_number(visit.app, kind)
            || !self.reader_slots.get(&slot).is_some_and(|(active, _, _)| active == ticket)
        { return None; }
        Some((kind, page, slot))
    }

    fn observed_media(&self, visit: ReaderVisit, ticket: &ReaderTicket) -> Option<&hub::PublicMediaPage> {
        let (kind, page, slot) = self.media_ticket(visit, ticket)?;
        if !self.reader_slots.get(&slot).is_some_and(|(_, _, status)| *status == ReaderLoad::Observed) {
            return None;
        }
        self.media_receipts.get(&kind).and_then(|(observed, result)| {
            (observed == ticket && result.kind == kind && result.page == page).then_some(result)
        })
    }

    fn read_public_media(
        &mut self, io: &mut Io, app: AppId, kind: FileKind,
    ) -> Option<Result<(ReaderTicket, hub::PublicMediaPage), String>> {
        let visit = io.reader_visit?;
        let page = self.media_page_number(app, kind);
        self.media_receipts.remove(&kind);
        let slot = media_slot(kind)?;
        let target = ReaderTarget::PublicMedia { kind, page };
        match self.reader_page(io, app, target, false)? {
            Ok(ReaderPage::PublicMedia(result))
                if result.kind == kind && result.page == page
                    && result.items.iter().all(|item| media_entry_matches(app, kind, item)) =>
            {
                let ticket = self.reader_slots.get(&slot)?.0.clone();
                if self.media_ticket(visit, &ticket).is_none() {
                    return Some(Err("The community reader session changed.".into()));
                }
                self.media_receipts.insert(kind, (ticket.clone(), result.clone()));
                Some(Ok((ticket, result)))
            }
            Ok(_) => Some(Err("Could not load community content.".into())),
            Err(error) => Some(Err(error)),
        }
    }

    fn active_media_ticket(&self, kind: FileKind) -> Option<ReaderTicket> {
        self.reader_slots.get(&media_slot(kind)?).map(|(ticket, _, _)| ticket.clone())
    }

    fn reconcile_native_media(
        &mut self, visit: Option<ReaderVisit>, owner: Option<(SteamId, u64)>,
        language: &str, cache: &hub::Cache,
    ) {
        let Some(selected) = &self.native_media else { return };
        let ticket = &selected.ticket;
        let item = &selected.entry;
        let live = visit.filter(|visit| *visit == selected.visit).is_some_and(|visit| {
            owner == Some((ticket.owner, ticket.login_generation))
                && language == ticket.language && media_entry_matches(visit.app, item.kind, item)
                && self.observed_media(visit, ticket).is_some_and(|observed| {
                    observed.items.contains(item)
                        && matches!(cache.reader(ticket), Some(Ok(ReaderPage::PublicMedia(page)))
                            if page.kind == observed.kind && page.page == observed.page && page.items.contains(item))
                })
        });
        if !live {
            // A lost receipt is not the Back action: do not arm the old
            // detail's return target or restore its focus on an empty list.
            self.native_media = None;
        }
    }

    pub(crate) fn retire_reader_commands(&mut self, commands: &[Command]) {
        self.reader_slots.retain(|_, (ticket, _, _)| {
            !commands.iter().any(|command| matches!(command, Command::Hub(Request::Reader(queued)) if queued == ticket))
        });
    }

    fn open_guide(&self, io: &mut Io, entry: &FileEntry, hit: ReaderHit) {
        if let Some(app) = io.native_app {
            if let Some((ticket, _, ReaderLoad::Observed)) = self.reader_slots.get(&0)
                && guide_entry_matches(app, entry)
            {
                io.offer_reader(hit, ReaderAction::Guide { entry: Box::new(entry.clone()), ticket: ticket.clone() });
            }
        } else {
            io.go(View::Item(entry.id));
        }
    }

    pub(crate) fn apply_reader_choice(
        &mut self, visit: ReaderVisit, choice: ReaderChoice, allows: impl FnOnce(&View) -> bool,
    ) -> ReaderUpdate {
        let mut out = ReaderUpdate::default();
        if choice.visit != visit { return out; }
        match choice.action {
            ReaderAction::MediaOpen { entry, ticket } if self.guide_edit.is_none() && self.native_media.is_none() => {
                if media_entry_matches(visit.app, entry.kind, &entry)
                    && self.observed_media(visit, &ticket).is_some_and(|page| page.items.contains(&entry))
                {
                    let return_scroll = self.capture_reader_list_return(
                        visit, ReaderListTarget::All(Some((entry.kind, entry.id))),
                    );
                    self.native_media = Some(MediaSelection {
                        visit, reset_scroll: true, ticket, entry, anchor: choice.hit.anchor, return_scroll,
                    });
                    out.focus = Some(None);
                    // Leave independent page receipts intact for back; host
                    // retires only unsubmitted requests queued this frame.
                    out.retire_requests = true;
                }
            }
            ReaderAction::MediaPage { page, ticket } if self.native_media.is_none() => {
                if let Some((kind, current, slot)) = self.media_ticket(visit, &ticket)
                    && self.reader_slots.get(&slot).is_some_and(|(_, _, status)| *status != ReaderLoad::Pending)
                    && (current > 1 && page == current - 1
                        || self.observed_media(visit, &ticket).is_some_and(|result| result.next_page() == Some(page)))
                {
                    self.media_pages.insert((visit.app, kind), page);
                    self.media_receipts.remove(&kind);
                    self.reader_slots.remove(&slot);
                    out.focus = Some(None);
                    out.retire_requests = true;
                }
            }
            ReaderAction::MediaRetry { ticket } if self.native_media.is_none() => {
                if let Some((kind, _, slot)) = self.media_ticket(visit, &ticket)
                    && self.reader_slots.get(&slot).is_some_and(|(_, _, status)| *status != ReaderLoad::Pending)
                {
                    self.media_receipts.remove(&kind);
                    self.reader_slots.remove(&slot);
                    out.focus = Some(None);
                    out.retire_requests = true;
                }
            }
            ReaderAction::MediaClose { ticket } => {
                if self.media_ticket(visit, &ticket).is_some()
                    && self.native_media.as_ref().is_some_and(|selected| selected.ticket == ticket)
                    && let Some(selected) = self.native_media.take()
                {
                    self.reader_list_return = selected.return_scroll;
                    out.focus = Some(selected.anchor);
                    out.retire_requests = true;
                }
            }
            ReaderAction::Filter(action) if self.current() == Some(&View::Guides(visit.app)) => {
                return self.apply_guide_action(visit.app, action, choice.hit);
            }
            action if self.guide_edit.is_none() => {
                let (view, selected, guide_target) = match action {
                    ReaderAction::Guide { entry, ticket }
                        if self.current() == Some(&View::Guides(visit.app))
                            && guide_entry_matches(visit.app, &entry)
                            && ticket.app == visit.app && ticket.login_generation == visit.generation
                            && self.reader_slots.get(&0).is_some_and(|(active, _, status)| *status == ReaderLoad::Observed && *active == ticket) =>
                    {
                        let goal = ReaderListTarget::Guide {
                            target: ticket.target, id: entry.id, creator: entry.creator,
                        };
                        (View::Item(entry.id), Some(*entry), Some(goal))
                    }
                    ReaderAction::Route(view) if !matches!(view, View::Item(_)) => (view, None, None),
                    _ => return out,
                };
                if self.current() != Some(&view) && allows(&view) {
                    // Commit the chosen file record and its derived route together.
                    let reset = selected.as_ref().map(|entry| (visit, entry.id, entry.creator));
                    let previous = std::mem::replace(&mut self.native_guide, selected);
                    let target = guide_target.or_else(|| {
                        matches!(self.current(), Some(View::Hub { tab: HubTab::All, .. }))
                            .then_some(ReaderListTarget::All(None))
                    });
                    let return_scroll = target.and_then(|target| self.capture_reader_list_return(visit, target));
                    self.native_returns.push((choice.hit.anchor, previous, return_scroll));
                    self.open(view, false);
                    self.native_guide_scroll_reset = reset;
                    self.native_media = None;
                    self.media_receipts.clear();
                    self.reader_slots.clear();
                    out.focus = Some(None);
                    out.retire_requests = true;
                }
            }
            _ => {}
        }
        out
    }

    fn apply_guide_action(&mut self, app: AppId, action: GuideAction, hit: ReaderHit) -> ReaderUpdate {
        let mut out = ReaderUpdate::default();
        if self.guide_edit.is_some() {
            if matches!(action, GuideAction::SubmitSearch | GuideAction::CancelSearch)
                && let Some(edit) = self.guide_edit.take()
            {
                let l = self.lists.entry((edit.app, HubTab::Guides)).or_default();
                if matches!(action, GuideAction::SubmitSearch) && l.commit_search() {
                    self.reader_slots.remove(&0);
                    out.retire_requests = true;
                } else {
                    l.search.clone_from(&l.submitted);
                }
                out.focus = Some(edit.anchor);
            }
            return out;
        }
        let l = self.lists.entry((app, HubTab::Guides)).or_default();
        let changed = match action {
            GuideAction::EditSearch => {
                l.search.clone_from(&l.submitted);
                self.guide_edit = Some(GuideEdit { app, anchor: hit.anchor, focus_field: true });
                out.show_osk = hit.source == ReaderSource::Confirm;
                out.focus = Some(hit.anchor);
                false
            }
            GuideAction::Sort(sort) if l.sort != sort => { l.sort = sort; l.page = 1; true }
            GuideAction::Days(days) if l.days != days => { l.days = days; l.page = 1; true }
            GuideAction::Category(tag) => {
                if !l.tags.remove(tag) { l.tags.insert(tag.to_owned()); }
                l.page = 1;
                true
            }
            GuideAction::Language => { l.my_language = !l.my_language; l.page = 1; true }
            GuideAction::Page(page) if l.page != page => { l.page = page; true }
            GuideAction::Retry => true,
            _ => false,
        };
        if changed {
            self.reader_slots.remove(&0);
            out.retire_requests = true;
        }
        out
    }

    pub(crate) fn reader_is_editing(&self) -> bool { self.guide_edit.is_some() }

    pub(crate) fn reader_search_draft(&mut self) -> Option<&mut String> {
        let app = self.guide_edit.as_ref()?.app;
        Some(&mut self.lists.entry((app, HubTab::Guides)).or_default().search)
    }

    pub(crate) fn reader_search_refocus(&mut self) {
        if let Some(edit) = &mut self.guide_edit { edit.focus_field = true; }
    }

    pub(crate) fn reader_search_submit(&mut self) -> ReaderUpdate {
        let Some(app) = self.guide_edit.as_ref().map(|e| e.app) else { return ReaderUpdate::default() };
        self.apply_guide_action(app, GuideAction::SubmitSearch, ReaderHit { source: ReaderSource::Confirm, anchor: None })
    }

    pub(crate) fn reader_back(&mut self) -> Option<Option<egui::Id>> {
        if let Some(app) = self.guide_edit.as_ref().map(|e| e.app) {
            return self.apply_guide_action(app, GuideAction::CancelSearch, ReaderHit { source: ReaderSource::Confirm, anchor: None }).focus;
        }
        if let Some(selected) = self.native_media.take() {
            self.reader_list_return = selected.return_scroll;
            return Some(selected.anchor);
        }
        let (anchor, previous, return_scroll) = self.native_returns.pop()?;
        self.stack.pop();
        self.reader_list_return = return_scroll;
        self.native_guide = previous;
        self.native_guide_scroll_reset = None;
        self.media_receipts.clear();
        self.reader_slots.clear();
        self.scroll_to = None;
        Some(anchor)
    }

    /// Send a request once (until `retry`).
    fn ask(&mut self, io: &mut Io, key: String, have: bool, req: impl FnOnce() -> Request) {
        if self.should_request(key, have) {
            io.send(Command::Hub(req()));
        }
    }

    fn should_request(&mut self, key: String, have: bool) -> bool {
        let retry = std::time::Duration::from_secs(15);
        if have {
            self.asked.remove(&key);
            return false;
        }
        if self.asked.get(&key).is_some_and(|sent| sent.elapsed() < retry) {
            return false;
        }
        self.asked.retain(|_, at| at.elapsed() < retry);
        self.asked.insert(key, std::time::Instant::now());
        true
    }

    fn retry(&mut self, io: &mut Io, req: Request) {
        io.send(Command::Hub(req));
    }

    /// Open a link from content: our own page when we have one, the
    /// picture viewer for pictures, the browser for other websites.
    fn follow(&mut self, io: &mut Io, click: rich::Click) {
        if io.native() { return; } // Never hand off a native reader link or image to a browser.
        match click {
            rich::Click::Image(img) => {
                if crate::links::validate_http_url(&img).is_some() {
                    self.lightbox = Some(img);
                }
            }
            rich::Click::Link(url) => {
                if let Some(v) = route(&url) {
                    io.go(v);
                } else {
                    crate::links::open_http(&url);
                }
            }
        }
    }

    fn reader_scroll_salt(&self, view:&View,native:bool)->String {
        if let Some(selected) = &self.native_media {
            format!("hub-media-detail-{view:?}-{}-{:?}", selected.entry.id, selected.entry.kind)
        } else if let Some(key)=forum::page_key(view) {
            format!("hub-scroll-{view:?}-{}",self.pages.get(&key).copied().unwrap_or(1))
        } else if native && let View::Guides(app)|View::Hub{app,tab:HubTab::Guides}=view {
            let fallback=ListState::default();
            let list=self.lists.get(&(*app,HubTab::Guides)).unwrap_or(&fallback);
            // Hash the already-committed list choice in the local UI ID only.
            // Never use a draft or label; no private text in the salt.
            let identity=egui::Id::new((list.page,list.sort,list.days,&list.submitted,&list.tags,list.my_language));
            format!("hub-scroll-{view:?}-{identity:?}")
        } else if native && let View::Hub{app,tab:HubTab::All}=view {
            format!("hub-scroll-{view:?}-{}-{}",self.media_page_number(*app,FileKind::Screenshots),
                self.media_page_number(*app,FileKind::Art))
        } else {
            format!("hub-scroll-{view:?}")
        }
    }

    /// Same body identity as the actual inner ScrollArea. No requests,
    /// account data, or inferred topic from the display title.
    pub(crate) fn reader_body_identity(&self)->Option<egui::Id>{
        self.current().map(|view|egui::Id::new(self.reader_scroll_salt(view,true)))
    }

    fn capture_reader_list_return(
        &mut self, visit: ReaderVisit, target: ReaderListTarget,
    ) -> Option<ReaderListReturn> {
        let position = self.reader_list_position.take()?;
        (position.visit == visit && self.reader_body_identity() == Some(position.body))
            .then_some(ReaderListReturn { position, target })
    }

    pub(crate) fn reader_list_return_pending(&self) -> bool {
        self.reader_list_return.is_some()
    }

    pub(crate) fn reader_list_return_waiting(&self, visit: ReaderVisit, state: &State) -> bool {
        self.reader_list_return.is_some() && self.reader_list_return_status(
            visit, state, i18n::language().steam_name(),
        ).is_none()
    }

    fn reader_list_return_status(
        &self, visit: ReaderVisit, state: &State, language: &str,
    ) -> Option<bool> {
        self.scoped_reader_list_status(visit, state, language, native_reader_owner(state))
    }

    fn scoped_reader_list_status(
        &self, visit: ReaderVisit, state: &State, language: &str, owner: Option<(SteamId, u64)>,
    ) -> Option<bool> {
        let mark = self.reader_list_return.as_ref()?;
        let position = &mark.position;
        if position.visit != visit
            || self.reader_body_identity() != Some(position.body)
            || position.language != language
            || owner != Some((position.owner, visit.generation))
        {
            return Some(false);
        }

        let page = |slot, target: &ReaderTarget| {
            let (ticket, since, status) = self.reader_slots.get(&slot)?;
            if ticket.owner != position.owner || ticket.login_generation != visit.generation
                || ticket.app != visit.app || ticket.language != language || &ticket.target != target
            {
                return None;
            }
            let mut status = *status;
            if !status.accept_at(since.elapsed()) {
                return Some(None);
            }
            match state.hub.reader(ticket) {
                Some(Ok(data)) => Some(Some(data)),
                Some(Err(_)) => Some(None),
                // An observed receipt that has disappeared is terminal.
                None if status == ReaderLoad::Observed => Some(None),
                None => None,
            }
        };
        match &mark.target {
            ReaderListTarget::Guide { target, id, creator } => {
                let data = page(0, target)?;
                Some(matches!(data, Some(ReaderPage::Guides(guides))
                    if guides.items.iter().any(|entry| guide_entry_matches(visit.app, entry)
                        && entry.id == *id && entry.creator == *creator)))
            }
            ReaderListTarget::All(selected) => {
                // Both sections must have settled before restoring a pixel
                // offset: the first section contributes to the second's Y.
                let media = |kind| {
                    let number = self.media_page_number(visit.app, kind);
                    let data = page(media_slot(kind)?, &ReaderTarget::PublicMedia {
                        kind, page: number,
                    })?;
                    Some(match data {
                        Some(ReaderPage::PublicMedia(result))
                            if result.kind == kind && result.page == number => Some(result),
                        _ => None,
                    })
                };
                let screenshots = media(FileKind::Screenshots)?;
                let art = media(FileKind::Art)?;
                Some(match selected {
                    None => screenshots.is_some() && art.is_some(),
                    Some((kind, id)) => {
                        let page = if *kind == FileKind::Screenshots { screenshots } else { art };
                        page.is_some_and(|result| result.items.iter().any(|item| {
                            item.id == *id && media_entry_matches(visit.app, *kind, item)
                        }))
                    }
                })
            }
        }
    }

    // This runs before focus callbacks so a stale scope or a manual scroll
    // cannot let even one frame restore an old row's focus.
    pub(crate) fn discard_reader_list_return(
        &mut self, visit: ReaderVisit, state: &State, manual_scroll: bool,
    ) -> bool {
        if self.reader_list_return.is_none() {
            return false;
        }
        if manual_scroll || self.reader_list_return_status(
            visit, state, i18n::language().steam_name(),
        ) == Some(false) {
            self.reader_list_return = None;
            true
        } else {
            false
        }
    }

    fn take_reader_list_return_offset(&mut self, ui: &Ui, io: &Io) -> Option<f32> {
        let visit = io.reader_visit?;
        if !ui.is_visible() || !ui.is_enabled() || !ui.clip_rect().is_positive()
            || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
            || self.reader_list_return_status(visit, io.state, &io.lang()) != Some(true)
        {
            return None;
        }
        self.reader_list_return.take().map(|mark| mark.position.offset)
    }

    fn reader_scroll_area(&mut self, ui: &Ui, view: &View, visit: Option<ReaderVisit>) -> egui::ScrollArea {
        let salt=self.reader_scroll_salt(view,visit.is_some());
        if let Some(selected) = self.native_media.as_mut()
            && selected.reset_scroll && visit == Some(selected.visit)
            && *view == (View::Hub { app: selected.visit.app, tab: HubTab::All })
            && ui.is_visible() && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        {
            // The same item may be selected again after Back or a lost
            // receipt. Never carry the former detail's offset or inertia
            // into a fresh opening; the list keeps its own scroll state.
            let id = ui.make_persistent_id(egui::IdSalt::new(&salt));
            egui::scroll_area::State::default().store(ui.ctx(), id);
            selected.reset_scroll = false;
        } else if self.native_media.is_none()
            && ui.is_visible() && !ui.ctx().will_discard()
            && let (Some(visit), View::Item(id), Some(entry)) = (visit, view, self.native_guide.as_ref())
            && entry.app_id == visit.app && entry.id == *id
            && self.native_guide_scroll_reset == Some((visit, *id, entry.creator))
        {
            // Match ScrollArea's persistent ID. Setting just the offset would
            // leave its pending scroll target and inertia intact on re-entry.
            let id = ui.make_persistent_id(egui::IdSalt::new(&salt));
            egui::scroll_area::State::default().store(ui.ctx(), id);
            self.native_guide_scroll_reset = None;
        }
        egui::ScrollArea::vertical().id_salt(&salt).auto_shrink([false, false])
    }

    /// Draw the current view, filling `ui`.
    pub fn show(&mut self, ui: &mut Ui, t: &Theme, io: &mut Io) {
        self.reader_list_position = None;
        let language = i18n::language().steam_name();
        if self.language != language {
            self.language = language;
            self.asked.clear();
            self.reader_slots.clear();
            self.media_receipts.clear();
            self.media_pages.clear();
            self.native_media = None;
            self.scroll_to = None;
        }
        if self.native_media.is_some() {
            self.reconcile_native_media(io.reader_visit, native_reader_owner(io.state), &io.lang(), &io.state.hub);
        }
        let Some(view) = self.stack.last().cloned() else {
            w::empty(ui, t, icons::USERS, t!("Community"), t!("Open a game's community hub from its library page."));
            return;
        };
        if io.overlay && self.stack.len() > 1 {
            let back = self.stack[self.stack.len() - 2].title(io.state);
            ui.horizontal(|ui| {
                if w::button(ui, t, Some(icons::BACK), &back, w::Kind::Ghost, w::Size::Sm).clicked() {
                    self.stack.pop();
                }
            });
            ui.add_space(2.0);
        }
        self.observe_topic_return(&view);
        let return_plan = forum::ready_return(self, ui, io, &view);
        let mut area = self.reader_scroll_area(ui, &view, io.reader_visit);
        let offset = return_plan.as_ref().map(|plan| plan.offset)
            .or_else(|| self.take_reader_list_return_offset(ui, io));
        if let Some(offset) = offset {
            let id = ui.make_persistent_id(egui::IdSalt::new(self.reader_scroll_salt(&view, io.native())));
            // A temporary loading page can clamp the old offset. Discard
            // its inertia and apply the saved offset only on the real list.
            egui::scroll_area::State::default().store(ui.ctx(), id);
            area = area.vertical_scroll_offset(offset);
        }
        let scroll = area.show_viewport(ui, |ui, viewport| {
            let dy = std::mem::take(&mut io.reader_scroll);
            if dy.is_finite() && dy != 0.0 && ui.is_enabled() && ui.is_visible() {
                ui.scroll_with_delta(egui::vec2(0.0, dy));
            }
            let pad = if io.overlay { 4.0 } else { 24.0 };
            match &view {
                View::Hub { app, tab: HubTab::Discussions } => {
                    self.hub_header(ui, t, io, *app, HubTab::Discussions);
                    w::centered(ui, 1240.0, pad, |ui|
                        forum::forum(self, ui, t, io, *app, "", viewport.top(), return_plan.as_ref()));
                }
                View::Hub { app, tab: HubTab::All } if io.native() => {
                    self.hub_header(ui, t, io, *app, HubTab::All);
                    w::centered(ui, 1240.0, pad, |ui| {
                        if let Some(selected) = &self.native_media {
                            files::public_media_detail(ui, t, io, selected);
                        } else {
                            files::public_media_all(self, ui, t, io, *app);
                        }
                    });
                }
                View::Hub { app, tab } => {
                    self.hub_header(ui, t, io, *app, *tab);
                    w::centered(ui, 1240.0, pad, |ui| files::hub_tab(self, ui, t, io, *app, *tab));
                }
                View::Guides(app) => {
                    self.hub_header(ui, t, io, *app, HubTab::Guides);
                    w::centered(ui, 1240.0, pad, |ui| files::guides(self, ui, t, io, *app));
                }
                View::Item(id) => w::centered(ui, 1240.0, pad, |ui| {
                    if io.native() {
                        if let Some(entry) = self.native_guide.clone().filter(|e| e.id == *id && Some(e.app_id) == io.native_app) {
                            files::native_guide(self, ui, t, io, entry);
                        } else {
                            ui.label(w::text(t!("This guide isn't available."), 14.0, t.text_dim));
                        }
                    } else {
                        files::item(self, ui, t, io, *id)
                    }
                }),
                View::WorkshopFile { app, id } if !io.native() && !io.overlay =>
                    w::centered(ui, 1240.0, pad, |ui| files::scoped_workshop_item(self, ui, t, io, *app, *id)),
                View::WorkshopFile { .. } => {}
                View::Forum { app, forum } => {
                    self.hub_header(ui, t, io, *app, HubTab::Discussions);
                    w::centered(ui, 1240.0, pad, |ui|
                        forum::forum(self, ui, t, io, *app, forum, viewport.top(), return_plan.as_ref()));
                }
                View::Thread(url) => {
                    if let Some(app) = view.app() {
                        self.hub_header(ui, t, io, app, HubTab::Discussions);
                    }
                    w::centered(ui, 1240.0, pad, |ui| forum::thread(self, ui, t, io, url));
                }
                View::Achievements { app, friend } => w::centered(ui, 1100.0, pad, |ui| achievements::show(self, ui, t, io, *app, *friend)),
                View::UserFiles { user, kind } => w::centered(ui, 1240.0, pad, |ui| files::user_files(self, ui, t, io, *user, *kind)),
                View::Page(..) => {}
            }
            ui.add_space(30.0);
        });
        let list_offset = scroll.state.clamped_offset().y;
        if self.native_media.is_none()
            && matches!(&view, View::Guides(_) | View::Hub { tab: HubTab::All, .. })
            && ui.is_enabled() && ui.is_visible() && ui.clip_rect().is_positive()
            && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            && list_offset.is_finite()
            && let (Some(visit), Some((owner, generation)), Some(body)) =
                (io.reader_visit, native_reader_owner(io.state), self.reader_body_identity())
            && generation == visit.generation
        {
            self.reader_list_position = Some(ReaderListPosition {
                visit, owner, language: language.to_owned(), body,
                offset: list_offset.max(0.0),
            });
        }
        self.show_lightbox(ui, t);
    }

    /// A picture shown large over the page.
    fn show_lightbox(&mut self, ui: &mut Ui, t: &Theme) {
        let Some(url) = self.lightbox.clone() else { return };
        if crate::links::validate_http_url(&url).is_none() {
            self.lightbox = None;
            return;
        }
        let screen = ui.max_rect().expand(8.0);
        let mut close = false;
        egui::Area::new(egui::Id::unique(("hub-lightbox", ui.scope_id()))).order(egui::Order::Foreground).fixed_pos(screen.min).show(ui.ctx(), |ui| {
            let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(r, CornerRadius::ZERO, Color32::from_black_alpha(225));
            let inner = r.shrink(28.0);
            if !w::paint_contain(ui, inner, &url, Align2::CENTER_CENTER) {
                ui.put(Rect::from_center_size(r.center(), vec2(40.0, 40.0)), egui::Spinner::new().size(32.0).color(t.accent));
            }
            let x = Rect::from_min_size(egui::pos2(r.right() - 48.0, r.top() + 12.0), vec2(36.0, 36.0));
            ui.painter().text(x.center(), Align2::CENTER_CENTER, icons::X, w::font(22.0), Color32::WHITE);
            close = resp.clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
        });
        if close {
            self.lightbox = None;
        }
    }

    /// The hub's banner and tab row, shared by the hub, guides and discussions.
    fn hub_header(&mut self, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, active: HubTab) {
        let name = io.state.app_name(app).map(String::from).unwrap_or_default();
        let full = ui.available_width();
        let h = if io.overlay { 92.0 } else { 150.0 };
        let (banner, _) = ui.allocate_exact_size(vec2(full, h), Sense::hover());
        if !w::paint_cover(ui, banner, &art::hero(app), CornerRadius::ZERO) {
            w::gradient(ui.painter(), banner, t.accent.gamma_multiply(0.3), t.accent_2.gamma_multiply(0.2), true);
        }
        w::fade_down(ui, banner, t.bg, 0.0);
        let store = t!("Store page");
        let button_pad = t.native_metrics.map(|m| m.padding[1].max(m.padding[3])).unwrap_or(12.0);
        let store_width = (!io.native()).then(|| {
            ui.painter().layout_no_wrap(format!("{}  {store}", icons::STOREFRONT),
                w::font_medium(13.0), t.text).size().x + button_pad * 2.0 + 1.0
        });
        let (cap, title, right) = hub_banner_columns(banner, io.overlay, store_width);
        let mut cover = ui.new_child(egui::UiBuilder::new().max_rect(cap));
        cover.set_clip_rect(ui.clip_rect().intersect(cap));
        w::image_or_title(&cover, t, cap, &art::header(app), &name, CornerRadius::same(4));
        if title.is_positive() {
            let painter = ui.painter().with_clip_rect(title);
            for (label, font, ink, bottom) in [
                (name.as_str(), w::font_bold(if io.overlay { 18.0 } else { 26.0 }), Color32::WHITE, false),
                (t!("Community hub"), w::font_medium(13.0), t.text_dim, true),
            ] {
                let mut job = egui::text::LayoutJob::simple(label.to_string(), font, ink, title.width());
                job.wrap.max_rows = 1;
                job.wrap.break_anywhere = true;
                let galley = painter.layout_job(job);
                let y = if bottom { title.bottom() - galley.size().y } else { title.top() };
                painter.galley(egui::pos2(title.left(), y), galley, ink);
            }
        }
        if store_width.is_some() {
            let draw_store = |ui: &mut Ui| w::button(
                ui, t, Some(icons::STOREFRONT), store, w::Kind::Secondary, w::Size::Sm,
            ).clicked();
            let clicked = if let Some(right) = right {
                let mut controls = ui.new_child(
                    egui::UiBuilder::new().max_rect(right).layout(Layout::right_to_left(Align::Center)),
                );
                controls.set_clip_rect(ui.clip_rect().intersect(right));
                draw_store(&mut controls)
            } else {
                // The narrow desktop host keeps the action on its own row.
                ui.with_layout(Layout::right_to_left(Align::Center), draw_store).inner
            };
            if clicked {
                io.go(View::Page("store".into(), Some(format!("app:{app}"))));
            }
        }
        ui.add_space(6.0);
        // Tabs.
        let side = if io.overlay { 4.0 } else { 24.0 };
        w::centered(ui, 1240.0, side, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(2.0, 4.0);
                for tab in HubTab::ALL {
                    if io.native() && !matches!(tab, HubTab::All | HubTab::Discussions | HubTab::Guides) { continue; }
                    let hit = w::nav_tab(ui, t, &tab.label(), tab == active, 34.0);
                    let picked = io.hit(ui, &hit);
                    if let Some(picked) = picked.filter(|_| tab != active) {
                        let view = match tab {
                            HubTab::Discussions => View::Forum { app, forum: String::new() },
                            HubTab::Guides => View::Guides(app),
                            HubTab::Workshop => View::Page("workshop".into(), Some(app.to_string())),
                            tab => View::Hub { app, tab },
                        };
                        if io.native() { io.offer_reader(picked, ReaderAction::Route(view)); }
                        else { io.go(view); }
                    }
                }
            });
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, CornerRadius::ZERO, t.border);
        });
        ui.add_space(12.0);
    }
}

/// Two columns side by side when there's room (main + sidebar), stacked otherwise.
fn columns<'a>(ui: &mut Ui, side: f32, hv: &mut HubView, io: &mut Io<'a>, main: impl FnOnce(&mut Ui, &mut HubView, &mut Io<'a>), right: impl FnOnce(&mut Ui, &mut HubView, &mut Io<'a>)) {
    let total = ui.available_width();
    if total > 820.0 {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            ui.vertical(|ui| {
                ui.set_width(total - side - 24.0);
                main(ui, hv, io);
            });
            ui.vertical(|ui| {
                ui.set_width(side);
                right(ui, hv, io);
            });
        });
    } else {
        main(ui, hv, io);
        ui.add_space(16.0);
        right(ui, hv, io);
    }
}

/// Paging row: Previous · Page x of y · Next. Returns the new page.
fn pager(ui: &mut Ui, t: &Theme, page: u32, pages: u32) -> Option<u32> {
    let mut to = None;
    if pages <= 1 {
        return None;
    }
    ui.horizontal(|ui| {
        ui.add_enabled_ui(page > 1, |ui| {
            if w::button(ui, t, Some(icons::CARET_LEFT), t!("Previous"), w::Kind::Secondary, w::Size::Sm).clicked() {
                to = Some(page - 1);
            }
        });
        ui.label(w::text(t!("Page {page} of {pages}", page = page, pages = pages), 13.0, t.text_dim));
        ui.add_enabled_ui(page < pages, |ui| {
            if w::button(ui, t, Some(icons::CARET_RIGHT), t!("Next"), w::Kind::Secondary, w::Size::Sm).clicked() {
                to = Some(page + 1);
            }
        });
    });
    to
}

fn reader_image(url: &str) -> bool {
    crate::links::validate_http_url(url).is_some_and(|u| {
        u.scheme() == "https" && u.username().is_empty() && u.password().is_none() && u.port().is_none()
            && matches!(u.host_str(), Some("avatars.steamstatic.com" | "avatars.akamai.steamstatic.com"
                | "cdn.akamai.steamstatic.com" | "clan.akamai.steamstatic.com" | "shared.akamai.steamstatic.com"
                | "shared.fastly.steamstatic.com" | "shared.cloudflare.steamstatic.com"
                | "steamuserimages-a.akamaihd.net" | "images.steamusercontent.com"))
    })
}

fn reader_doc(io: &Io, raw: &str) -> rich::Doc {
    let mut doc = rich::parse(raw);
    if !io.native() { return doc; }
    fn filter(blocks: &mut Vec<rich::Block>) {
        blocks.retain_mut(|block| match block {
            rich::Block::Image(url) => reader_image(url),
            rich::Block::Video(_) => false,
            rich::Block::Para(spans) => {
                for span in spans { span.style.link = None; }
                true
            }
            rich::Block::Quote(inner) => { filter(inner); true }
            _ => true,
        });
    }
    doc.links.clear();
    filter(&mut doc.blocks);
    doc
}

fn reader_button(io: &mut Io, ui: &mut Ui, t: &Theme, icon: Option<&str>, label: &str) -> bool {
    let response = w::button(ui, t, icon, label, w::Kind::Secondary, w::Size::Sm);
    io.activate(ui, response)
}

fn reader_pager(io: &mut Io, ui: &mut Ui, t: &Theme, page: u32, pages: u32) -> Option<u32> {
    if pages <= 1 && page <= 1 { return None; }
    let mut to = None;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(page > 1, |ui| {
            if reader_button(io, ui, t, Some(icons::CARET_LEFT), &t!("Previous")) { to = Some((page - 1).min(pages.max(1))); }
        });
        ui.label(w::text(t!("Page {page} of {pages}", page = page, pages = pages), 13.0, t.text_dim));
        ui.add_enabled_ui(page < pages, |ui| {
            if reader_button(io, ui, t, Some(icons::CARET_RIGHT), &t!("Next")) { to = Some(page + 1); }
        });
    });
    to
}

fn reader_error(io: &mut Io, ui: &mut Ui, t: &Theme, msg: &str) -> bool {
    let mut retry = false;
    ui.vertical_centered(|ui| {
        ui.add_space(16.0);
        ui.label(w::text(i18n::tr_dyn(msg), 14.0, t.text_dim));
        retry = reader_button(io, ui, t, Some(icons::REFRESH), &t!("Try again"));
    });
    retry
}

/// Steam's 0–5 stars, or "Not enough ratings".
fn stars(ui: &mut Ui, t: &Theme, up: u32, down: u32, size: f32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 1.0;
        match hub::stars(up, down) {
            Some(n) => {
                for i in 0..5 {
                    ui.label(w::text(icons::STAR, size, if i < n { t.away } else { t.border }));
                }
            }
            None => {
                ui.label(w::text(t!("Not enough ratings"), size - 1.0, t.text_faint));
            }
        }
    });
}

/// An error box with "Try again".
fn error(ui: &mut Ui, t: &Theme, msg: &str) -> bool {
    let mut again = false;
    ui.vertical_centered(|ui| {
        ui.add_space(40.0);
        ui.label(w::text(icons::WARNING, 34.0, t.text_faint));
        ui.add_space(6.0);
        ui.label(w::text(i18n::tr_dyn(msg), 14.0, t.text_dim));
        ui.add_space(8.0);
        again = w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Sm).clicked();
    });
    again
}

/// Avatar and name of a Steam user (name from the persona once known).
fn author(ui: &mut Ui, t: &Theme, io: &mut Io, id: SteamId, fallback: &str, size: f32) {
    let p = io.state.persona(id);
    let name = if p.name.is_empty() { fallback.to_string() } else { p.name.clone() };
    let r = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), size, None);
        ui.label(w::text_semibold(if name.is_empty() { "…".to_string() } else { name }, (size * 0.5).clamp(11.5, 14.0), t.text));
    });
    if !io.native() && id != 0 && r.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("View profile")).clicked() {
        io.go(View::Page("profile".into(), Some(id.to_string())));
    }
}

/// The extension that owns the community pages in the main window.
#[derive(Default)]
pub struct Hub {
    owner: Option<SteamId>,
    view: HubView,
}

impl Extension for Hub {
    fn manifest(&self) -> Manifest {
        Manifest { id: "community_hub", name: "Community hub", author: "Aurora", description: "Workshop items, guides, discussions and achievements", core: true, ..Manifest::DEFAULT }
    }

    fn pages(&self) -> Vec<PageSpec> {
        PAGES.iter().map(|p| PageSpec::new(*p, *p, icons::USERS).hidden().order(960)).collect()
    }

    fn on_navigate(&mut self, page: &str, arg: Option<&str>) {
        if let Some(v) = View::from_page(page, arg) {
            self.view.open(v, true);
        } else if page == "workshop_item" {
            // An invalid item route is not another visit to the last item.
            self.view = HubView::default();
        }
    }

    fn on_event(&mut self, event: &Event, ctx: &mut Ctx) {
        note_reader_login(event, ctx.state);
        if matches!(
            event,
            Event::LoggedIn { .. }
                | Event::LoggedOut { .. }
                | Event::LoginCancelled
                | Event::ConnectionError { .. }
                | Event::LoginFailed(_)
                | Event::Link(client::Link::Offline | client::Link::Reconnecting { .. })
        ) {
            clear_subscribed();
            if self.view.scoped_workshop_item.take().is_some() {
                // Even an offline/online transition between draw passes
                // retires the detail and every projection derived from it.
                self.view.media.clear();
                self.view.lightbox = None;
                self.view.reader_slots.clear();
            }
        }
        if matches!(event, Event::LoginCancelled) || matches!(event, Event::LoggedIn { account, .. } if account == "demo") {
            self.owner = None;
            self.view = HubView::default();
            return;
        }
        if super::community_home::viewer_changed(&mut self.owner, event) {
            self.view = HubView::default();
        }
        match event {
            Event::Hub(hub::Response::WorkshopItem { ticket, result }) => {
                if let Some(page) = self.view.scoped_workshop_item.as_mut() {
                    page.accept(ctx.state, ticket, result, std::time::Instant::now());
                }
            }
            Event::WorkshopMutationResult { ticket, result } => {
                let Some(owner) = active_workshop_owner(self.owner, ctx.state) else { return };
                let accepted = SUBSCRIBED.lock().ok().is_some_and(|mut book| book.as_mut()
                    .is_some_and(|b| b.finish(owner, *ticket, result.is_ok(), std::time::Instant::now())));
                if accepted {
                    match result {
                        Ok(()) if ticket.subscribe => ctx.toast(t!("Subscribed. Downloading it if the game is installed…")),
                        Ok(()) => ctx.toast(t!("Unsubscribed. Local files were kept.")),
                        Err(e) => ctx.toast(e.clone()),
                    }
                }
            }
            Event::Hub(hub::Response::Voted { result: Err(e), .. }) => ctx.toast(t!("Couldn't save your rating: {error}", error = e)),
            Event::Hub(hub::Response::Favorited { add, result, .. }) => ctx.toast(match (result, add) {
                (Ok(()), true) => t!("Added to your favorites").to_string(),
                (Ok(()), false) => t!("Removed from your favorites").to_string(),
                (Err(e), _) => t!("Couldn't change favorites: {error}", error = e),
            }),
            _ => {}
        }
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        let (cmds, actions, open) = {
            let mut io = Io::new(ctx.state, false);
            self.view.show(ui, &t, &mut io);
            (io.cmds, io.actions, io.open)
        };
        for c in cmds {
            ctx.send(c);
        }
        for a in actions {
            ctx.act(a);
        }
        for v in open {
            let (page, arg) = v.to_page();
            ctx.navigate(&page, arg);
        }
    }
}

/// Requests for the `Files` list of a hub tab.
fn file_query(app: AppId, kind: FileKind, l: &ListState, per_page: u32, page: u32, lang: String) -> FileQuery {
    let mut tags: Vec<String> = l.tags.iter().cloned().collect();
    if l.my_language && kind == FileKind::Guides && !lang.is_empty() {
        let mut name = lang.clone();
        if let Some(first) = name.get_mut(..1) { first.make_ascii_uppercase(); }
        tags.push(name);
    }
    FileQuery {
        app_id: app,
        kind,
        sort: l.sort,
        days: if l.sort == 3 { l.days } else { 0 },
        page,
        per_page,
        search: l.submitted.clone(),
        tags,
        language: lang,
        mature: false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn w52_hub_body_scope_tracks_exact_topic_page_not_title() {
        let mut hub=HubView::default();
        let one=View::Thread("https://steamcommunity.com/app/42/discussions/0/10/".into());
        let two=View::Thread("https://steamcommunity.com/app/42/discussions/0/20/".into());
        hub.open(one.clone(),true);
        let first=hub.reader_body_identity().unwrap();
        assert_eq!(first,egui::Id::new(hub.reader_scroll_salt(&one,true)));
        hub.pages.insert(forum::page_key(&one).unwrap(),2);
        let next=hub.reader_body_identity().unwrap();
        assert_ne!(first,next);
        hub.open(two.clone(),false);
        assert_ne!(hub.reader_body_identity(),Some(first));
        assert_ne!(hub.reader_body_identity(),Some(next));
        hub.stack.pop();
        assert_eq!(hub.current(),Some(&one));
        assert_eq!(hub.reader_body_identity(),Some(next));
        let guide=View::Guides(42);
        hub.open(guide.clone(),true);
        let default=hub.reader_body_identity();
        hub.lists.entry((42,HubTab::Guides)).or_default();
        assert_eq!(hub.reader_body_identity(),default);
        hub.lists.get_mut(&(42,HubTab::Guides)).unwrap().page=2;
        assert_ne!(hub.reader_body_identity(),default);
        assert_eq!(hub.reader_scroll_salt(&guide,false),"hub-scroll-Guides(42)");
        let all=View::Hub{app:42,tab:HubTab::All};
        hub.open(all.clone(),true);
        let before=hub.reader_body_identity();
        hub.media_pages.insert((42,FileKind::Screenshots),2);
        assert_ne!(hub.reader_body_identity(),before);
    }

    #[test]
    fn w52_native_direct_retry_requires_witnessed_pointer_or_confirm() {
        use super::*;
        use egui::{Event as E, Modifiers, PointerButton, RawInput, pos2, vec2};
        let state = State::default();
        let visit = ReaderVisit { app: 42, generation: 9, token: 11 };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(780.0, 530.0));
        let draw = |ctx: &egui::Context, events: Vec<E>, admission: ReaderAdmission| {
            let mut raw_clicked = false;
            let mut center = None;
            let mut retry = false;
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                let mut witness = |_: &Ui, response: &egui::Response| {
                    raw_clicked |= response.clicked();
                    center = Some(response.rect.center());
                    admission
                };
                let mut io = Io::new_witnessed_reader(&state, visit, &mut witness, 0.0);
                // The real direct guide/forum error button returns its hit
                // before a ReaderChoice is applied. No actual request here.
                retry = reader_error(&mut io, ui, &Theme::default(), "fixture");
                assert!(io.cmds.is_empty(), "fixture never performs a read");
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            (raw_clicked, retry, center)
        };
        for (admission, expected) in [(ReaderAdmission::None, false), (ReaderAdmission::Pointer, true)] {
            let ctx = egui::Context::default();
            let (_, retry, center) = draw(&ctx, vec![], admission);
            assert!(!retry, "no raw contact");
            let pos = center.unwrap();
            assert!(!draw(&ctx, vec![E::PointerMoved(pos), E::PointerButton {
                pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE,
            }], admission).1);
            let (raw_clicked, retry, _) = draw(&ctx, vec![E::PointerButton {
                pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE,
            }], admission);
            assert!(raw_clicked, "the real error control reports a click");
            assert_eq!(retry, expected, "raw clicks cannot outrun the native host witness");
        }
        let ctx = egui::Context::default();
        let (clicked, retry, _) = draw(&ctx, vec![], ReaderAdmission::Confirm);
        assert!(!clicked && retry, "fresh host confirm remains independent of pointer");
    }

    use super::*;


    fn media_fixture(visit: ReaderVisit, kind: FileKind, page: u32, attempt: u64) -> (ReaderTicket, hub::PublicMediaEntry) {
        let ticket = ReaderTicket { owner: 9, login_generation: visit.generation, app: visit.app,
            language: "english".into(), attempt, target: ReaderTarget::PublicMedia { kind, page } };
        let item = hub::PublicMediaEntry { id: 17, app: visit.app, kind, title: "anonymous".into(),
            preview: "https://images.steamusercontent.com/fixture".into(),
            image: "https://images.steamusercontent.com/fixture-full".into() };
        (ticket, item)
    }

    #[test]
    fn w29_media_exact_observed_card_and_independent_pages_restore_focus() {
        let visit = ReaderVisit { app: 42, generation: 10, token: 3 };
        let mut h = HubView::default();
        h.open(View::Hub { app: visit.app, tab: HubTab::All }, true);
        h.language = "english";
        let (shot, card) = media_fixture(visit, FileKind::Screenshots, 1, 71);
        let (art, art_card) = media_fixture(visit, FileKind::Art, 1, 72);
        for (ticket, item) in [(&shot, &card), (&art, &art_card)] {
            h.reader_slots.insert(media_slot(item.kind).unwrap(), (ticket.clone(), std::time::Instant::now(), ReaderLoad::Observed));
            h.media_receipts.insert(item.kind, (ticket.clone(), hub::PublicMediaPage {
                kind: item.kind, page: 1, total: 30, items: vec![item.clone()], incomplete: true,
            }));
        }
        let anchor = egui::Id::new("public-card");
        let hit = ReaderHit { source: ReaderSource::Confirm, anchor: Some(anchor) };
        let wrong = hub::PublicMediaEntry { id: 18, ..card.clone() };
        for (v, ticket, entry) in [
            (visit, shot.clone(), wrong),
            (visit, art.clone(), card.clone()),
            (ReaderVisit { token: 4, ..visit }, shot.clone(), card.clone()),
            (visit, ReaderTicket { attempt: 70, ..shot.clone() }, card.clone()),
            (visit, ReaderTicket { login_generation: 11, ..shot.clone() }, card.clone()),
            (visit, ReaderTicket { owner: 10, ..shot.clone() }, card.clone()),
        ] {
            assert!(!h.apply_reader_choice(visit, ReaderChoice { visit: v, hit, action: ReaderAction::MediaOpen { entry, ticket } }, |_| true).retire_requests);
        }
        assert!(h.native_media.is_none());
        let mut choice = None;
        reader_offer(&mut choice, visit, ReaderHit { source: ReaderSource::Pointer, anchor: None },
            ReaderAction::MediaOpen { entry: art_card, ticket: art.clone() });
        reader_offer(&mut choice, visit, hit, ReaderAction::MediaOpen { entry: card.clone(), ticket: shot.clone() });
        assert!(h.apply_reader_choice(visit, choice.unwrap(), |_| false).retire_requests);
        assert_eq!(h.native_media.as_ref().map(|m| &m.entry), Some(&card));
        assert_eq!(h.reader_back(), Some(Some(anchor)));
        assert_eq!(h.reader_back(), None);
        assert!(h.apply_reader_choice(visit, ReaderChoice { visit, hit, action: ReaderAction::MediaPage { page: 2, ticket: shot.clone() } }, |_| false).retire_requests);
        assert_eq!(h.media_page_number(visit.app, FileKind::Screenshots), 2);
        assert_eq!(h.media_page_number(visit.app, FileKind::Art), 1);
        assert!(h.observed_media(visit, &art).is_some());
        assert!(h.observed_media(visit, &shot).is_none());
        assert!(!h.apply_reader_choice(visit, ReaderChoice { visit, hit, action: ReaderAction::MediaRetry { ticket: shot } }, |_| false).retire_requests);
    }

    #[test]
    fn m48k_native_media_reopen_starts_at_top_without_resetting_the_list() {
        use egui::{Context, RawInput, Rect, pos2, vec2};
        let visit = ReaderVisit { app: 42, generation: 10, token: 3 };
        let (ticket, entry) = media_fixture(visit, FileKind::Screenshots, 1, 71);
        let view = View::Hub { app: visit.app, tab: HubTab::All };
        let mut hub = HubView::default();
        hub.open(view.clone(), true);
        hub.language = "english";
        hub.reader_slots.insert(5, (ticket.clone(), std::time::Instant::now(), ReaderLoad::Observed));
        hub.media_receipts.insert(entry.kind, (ticket.clone(), hub::PublicMediaPage {
            kind: entry.kind, page: 1, total: 1, items: vec![entry.clone()], incomplete: false,
        }));
        let anchor = egui::Id::unique("m48k-selected-community-post");
        let open = |hub: &mut HubView| {
            let choice = ReaderChoice { visit, hit: ReaderHit {
                source: ReaderSource::Confirm, anchor: Some(anchor),
            }, action: ReaderAction::MediaOpen { ticket: ticket.clone(), entry: entry.clone() }};
            assert!(hub.apply_reader_choice(visit, choice, |_| true).retire_requests);
        };
        let ctx = Context::default();
        let frame = |hub: &mut HubView, scroll: Option<f32>| {
            let mut y = 0.0;
            let mut output = ctx.run_ui(RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(560.0, 240.0))),
                ..Default::default()
            }, |ui| {
                let mut area = hub.reader_scroll_area(ui, &view, Some(visit));
                if let Some(scroll) = scroll { area = area.vertical_scroll_offset(scroll); }
                let painted = area.show(ui, |ui| {
                    ui.label(if hub.native_media.is_some() { "Media Back" } else { "Community list" });
                    ui.allocate_space(vec2(480.0, 960.0));
                });
                y = painted.state.clamped_offset().y;
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            y
        };
        assert_eq!(frame(&mut hub, Some(205.0)), 205.0);
        let list_scope = hub.reader_body_identity();
        open(&mut hub);
        let detail_scope = hub.reader_body_identity();
        assert_ne!(detail_scope, list_scope);
        assert_eq!(frame(&mut hub, None), 0.0);
        assert_eq!(frame(&mut hub, Some(176.0)), 176.0);
        assert_eq!(frame(&mut hub, None), 176.0, "a live detail keeps its scroll");
        assert_eq!(hub.reader_back(), Some(Some(anchor)));
        assert_eq!(hub.reader_body_identity(), list_scope);
        assert_eq!(frame(&mut hub, None), 205.0, "Back leaves the list offset untouched");
        open(&mut hub);
        assert_eq!(hub.reader_body_identity(), detail_scope, "the real same-post ID is reused");
        assert_eq!(frame(&mut hub, None), 0.0, "a new detail cannot inherit the old offset");
    }

    #[test]
    fn m48k_native_media_lost_receipt_retires_detail_and_never_reopens_from_a_fresh_empty_page() {
        let visit = ReaderVisit { app: 42, generation: 10, token: 3 };
        let (ticket, entry) = media_fixture(visit, FileKind::Screenshots, 1, 71);
        let owner = Some((ticket.owner, ticket.login_generation));
        let route = View::Hub { app: visit.app, tab: HubTab::All };
        let hit = ReaderHit { source: ReaderSource::Confirm,
            anchor: Some(egui::Id::unique("m48k-lost-community-post")) };
        let media = hub::PublicMediaPage {
            kind: entry.kind, page: 1, total: 1, items: vec![entry.clone()], incomplete: false,
        };
        let empty = hub::PublicMediaPage { total: 0, items: Vec::new(), ..media.clone() };
        assert!(empty.genuine_empty());
        let open = |h: &mut HubView, ticket: ReaderTicket| {
            h.apply_reader_choice(visit, ReaderChoice {
                visit, hit, action: ReaderAction::MediaOpen { ticket, entry: entry.clone() },
            }, |_| true)
        };
        let fixture = || {
            let mut h = HubView::default();
            h.open(route.clone(), true);
            h.language = "english";
            h.reader_slots.insert(5, (ticket.clone(), std::time::Instant::now(), ReaderLoad::Observed));
            h.media_receipts.insert(entry.kind, (ticket.clone(), media.clone()));
            let list_body = h.reader_body_identity().unwrap();
            h.reader_list_position = Some(ReaderListPosition {
                visit, owner: ticket.owner, language: ticket.language.clone(), body: list_body, offset: 128.0,
            });
            assert!(open(&mut h, ticket.clone()).retire_requests);
            assert_ne!(h.reader_body_identity(), Some(list_body));
            assert!(h.native_media.as_ref().unwrap().return_scroll.is_some());
            let mut cache = hub::Cache::default();
            cache.apply(&hub::Response::Reader { ticket: ticket.clone(), result: Ok(ReaderPage::PublicMedia(media.clone())) });
            h.reconcile_native_media(Some(visit), owner, "english", &cache);
            assert!(h.native_media.is_some(), "the exact live article is not closed");
            (h, cache, list_body)
        };
        for (observed_visit, observed_owner) in [
            (Some(visit), None), // offline / no admitted reader owner
            (Some(ReaderVisit { app: 43, ..visit }), owner),
            (Some(ReaderVisit { token: 4, ..visit }), owner),
        ] {
            let (mut h, cache, list_body) = fixture();
            h.reconcile_native_media(observed_visit, observed_owner, "english", &cache);
            assert!(h.native_media.is_none());
            assert_eq!(h.reader_body_identity(), Some(list_body));
            assert!(!h.reader_list_return_pending());
            assert_eq!(h.reader_back(), None, "no focus return from a lost detail");
        }

        let (mut h, mut cache, list_body) = fixture();
        // A reader receipt is terminal for its exact attempt, even if the
        // next result for that attempt claims an empty page.
        cache.apply(&hub::Response::Reader { ticket: ticket.clone(), result: Ok(ReaderPage::PublicMedia(empty.clone())) });
        h.reconcile_native_media(Some(visit), owner, "english", &cache);
        assert!(h.native_media.is_some(), "a duplicate terminal response is not deletion");
        // Evict the receipt using real bounded cache admission, then prove
        // the newly observed empty list cannot supply the retired selection.
        for attempt in 200..264 {
            let ticket = ReaderTicket { attempt, ..ticket.clone() };
            cache.apply(&hub::Response::Reader { ticket, result: Ok(ReaderPage::PublicMedia(empty.clone())) });
        }
        assert!(cache.reader(&ticket).is_none());
        h.reconcile_native_media(Some(visit), owner, "english", &cache);
        assert!(h.native_media.is_none());
        assert_eq!(h.reader_body_identity(), Some(list_body));
        assert_eq!(h.reader_back(), None);
        let fresh = ReaderTicket { attempt: 400, ..ticket.clone() };
        cache.apply(&hub::Response::Reader { ticket: fresh.clone(), result: Ok(ReaderPage::PublicMedia(empty.clone())) });
        h.reader_slots.insert(5, (fresh.clone(), std::time::Instant::now(), ReaderLoad::Observed));
        h.media_receipts.insert(entry.kind, (fresh.clone(), empty));
        assert!(h.observed_media(visit, &fresh).unwrap().genuine_empty());
        assert!(!open(&mut h, ticket).retire_requests);
        assert!(!open(&mut h, fresh).retire_requests);
        assert_eq!(h.reader_body_identity(), Some(list_body));
    }

    #[test]
    fn w29_media_retry_retires_only_failed_slot_and_pending_cannot_open() {
        let visit = ReaderVisit { app: 42, generation: 10, token: 3 };
        let mut h = HubView::default();
        h.open(View::Hub { app: visit.app, tab: HubTab::All }, true);
        h.language = "english";
        let (shot, item) = media_fixture(visit, FileKind::Screenshots, 1, 71);
        let (art, _) = media_fixture(visit, FileKind::Art, 1, 72);
        h.reader_slots.insert(5, (shot.clone(), std::time::Instant::now(), ReaderLoad::Pending));
        h.reader_slots.insert(6, (art, std::time::Instant::now(), ReaderLoad::Pending));
        let hit = ReaderHit { source: ReaderSource::Confirm, anchor: None };
        assert!(!h.apply_reader_choice(visit, ReaderChoice { visit, hit, action: ReaderAction::MediaOpen { entry: item, ticket: shot.clone() } }, |_| false).retire_requests);
        assert!(!h.apply_reader_choice(visit, ReaderChoice { visit, hit, action: ReaderAction::MediaRetry { ticket: shot.clone() } }, |_| false).retire_requests);
        h.reader_slots.get_mut(&5).unwrap().2 = ReaderLoad::Expired;
        assert!(h.apply_reader_choice(visit, ReaderChoice { visit, hit, action: ReaderAction::MediaRetry { ticket: shot } }, |_| false).retire_requests);
        assert!(!h.reader_slots.contains_key(&5));
        assert!(h.reader_slots.contains_key(&6));
        // An exact failed later page can return to the preceding page, but
        // cannot invent a next page or borrow another kind's page receipt.
        h.media_pages.insert((visit.app, FileKind::Screenshots), 2);
        let (failed, _) = media_fixture(visit, FileKind::Screenshots, 2, 73);
        h.reader_slots.insert(5, (failed.clone(), std::time::Instant::now(), ReaderLoad::Observed));
        assert!(!h.apply_reader_choice(visit, ReaderChoice { visit, hit, action: ReaderAction::MediaPage { page: 3, ticket: failed.clone() } }, |_| false).retire_requests);
        assert!(h.apply_reader_choice(visit, ReaderChoice { visit, hit, action: ReaderAction::MediaPage { page: 1, ticket: failed } }, |_| false).retire_requests);
        assert_eq!(h.media_page_number(visit.app, FileKind::Screenshots), 1);
        assert!(h.reader_slots.contains_key(&6));
    }

    fn guide_fixture(app: AppId, generation: u64, attempt: u64) -> ReaderTicket {
        ReaderTicket {
            owner: 9, login_generation: generation, app, language: "english".into(), attempt,
            target: ReaderTarget::Guides(file_query(app, FileKind::Guides, &ListState::default(), 20, 1, "english".into())),
        }
    }

    fn mock_choice(
        visit: ReaderVisit, ticket: ReaderTicket, id: u64, source: ReaderSource, anchor: egui::Id,
    ) -> ReaderChoice {
        let entry = FileEntry { id, app_id: visit.app, creator: 73, ..FileEntry::default() };
        ReaderChoice {
            visit, hit: ReaderHit { source, anchor: Some(anchor) },
            action: ReaderAction::Guide { entry: Box::new(entry), ticket },
        }
    }

    #[test]
    fn w53_hub_guide_return_waits_for_refetched_list_and_retires_stale_scope() {
        let visit = ReaderVisit { app: 42, generation: 10, token: 3 };
        let mut state = State::default();
        let list = View::Guides(visit.app);
        let mut hub = HubView::default();
        hub.open(list.clone(), true);
        let first = guide_fixture(visit.app, visit.generation, 12);
        let owner = Some((first.owner, visit.generation));
        let anchor = egui::Id::new("scroll-return-card");
        hub.reader_list_position = Some(ReaderListPosition {
            visit, owner: first.owner, language: first.language.clone(),
            body: hub.reader_body_identity().unwrap(), offset: 418.0,
        });
        hub.reader_slots.insert(0, (first.clone(), std::time::Instant::now(), ReaderLoad::Observed));
        let choice = mock_choice(visit, first.clone(), 1001, ReaderSource::Confirm, anchor);
        assert!(hub.apply_reader_choice(visit, choice, |_| true).retire_requests);
        assert_eq!(hub.reader_back(), Some(Some(anchor)));
        assert_eq!(hub.current(), Some(&list));
        assert!(hub.reader_list_return_pending());
        assert_eq!(hub.scoped_reader_list_status(visit, &state, "english", owner), None);

        let data = |creator| ReaderPage::Guides(hub::FilePage {
            items: vec![FileEntry { id: 1001, app_id: 42, creator, ..FileEntry::default() }],
            total: 1,
        });
        let fresh = guide_fixture(visit.app, visit.generation, 13);
        hub.reader_slots.insert(0, (fresh.clone(), std::time::Instant::now(), ReaderLoad::Pending));
        state.hub.apply(&hub::Response::Reader { ticket: first, result: Ok(data(73)) });
        assert_eq!(hub.scoped_reader_list_status(visit, &state, "english", owner), None,
            "a prior result cannot finish the loading return");
        state.hub.apply(&hub::Response::Reader { ticket: fresh, result: Ok(data(88)) });
        assert_eq!(hub.scoped_reader_list_status(visit, &state, "english", owner), Some(false),
            "the same file number from another creator isn't the exact row");
        let current = guide_fixture(visit.app, visit.generation, 14);
        hub.reader_slots.insert(0, (current.clone(), std::time::Instant::now(), ReaderLoad::Pending));
        state.hub.apply(&hub::Response::Reader { ticket: current, result: Ok(data(73)) });
        assert_eq!(hub.scoped_reader_list_status(visit, &state, "english", owner), Some(true));
        assert_eq!(hub.reader_list_return.as_ref().unwrap().position.offset, 418.0);
        assert_eq!(hub.scoped_reader_list_status(visit, &state, "french", owner), Some(false));
        assert_eq!(hub.scoped_reader_list_status(visit, &state, "english", None), Some(false));
        hub.lists.entry((visit.app, HubTab::Guides)).or_default().page = 2;
        assert_eq!(hub.scoped_reader_list_status(visit, &state, "english", owner), Some(false));
        assert!(hub.discard_reader_list_return(visit, &state, true));
        assert!(!hub.reader_list_return_pending());
    }

    #[test]
    fn w53_hub_banner_keeps_title_cover_and_store_in_separate_columns() {
        for width in [240.0, 360.0, 480.0, 640.0] {
            let banner = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 150.0));
            let (cover, title, store) = hub_banner_columns(banner, false, Some(160.0));
            assert!(banner.contains_rect(cover) && banner.contains_rect(title));
            assert!(title.is_positive() && title.left() >= cover.right());
            if let Some(store) = store {
                assert!(banner.contains_rect(store) && title.right() < store.left());
            } else {
                assert!(width < 640.0);
            }
            let (_, native_title, store) = hub_banner_columns(banner, false, None);
            assert!(native_title.width() >= title.width() && store.is_none());
        }
    }

    #[test]
    fn w16_guide_colliding_input_commits_one_matching_file_and_returns_to_its_card() {
        let visit = ReaderVisit { app: 42, generation: 10, token: 3 };
        let ticket = guide_fixture(visit.app, visit.generation, 12);
        let controller_card = egui::Id::new("controller-card");
        let touch_card = egui::Id::new("touch-card");
        for flip in [false, true] {
            let mut hub = HubView::default();
            hub.open(View::Guides(visit.app), true);
            hub.reader_slots.insert(0, (ticket.clone(), std::time::Instant::now(), ReaderLoad::Observed));
            let mut selected = None;
            let mut choices = [
                mock_choice(visit, ticket.clone(), 1001, ReaderSource::Confirm, controller_card),
                mock_choice(visit, ticket.clone(), 1002, ReaderSource::Pointer, touch_card),
            ];
            if flip { choices.reverse(); }
            for candidate in choices {
                reader_offer(&mut selected, candidate.visit, candidate.hit, candidate.action);
            }
            let update = hub.apply_reader_choice(visit, selected.take().unwrap(), |_| true);
            assert!(update.retire_requests);
            assert!(selected.is_none());
            assert_eq!(hub.current(), Some(&View::Item(1001)));
            assert_eq!(hub.native_guide.as_ref().map(|entry| (entry.id, entry.creator)), Some((1001, 73)));
            assert_eq!(hub.reader_back(), Some(Some(controller_card)));
            assert_eq!(hub.current(), Some(&View::Guides(visit.app)));
            assert!(hub.native_guide.is_none());
            assert_eq!(hub.reader_back(), None);
        }
    }

    #[test]
    fn w52_guide_reopen_retires_section_scroll_without_resetting_list_or_live_article() {
        let visit = ReaderVisit { app: 42, generation: 10, token: 3 };
        let list = View::Guides(visit.app);
        let guide = View::Item(1001);
        let opener = egui::Id::new("synthetic-guide-card");
        let mut hub = HubView::default();
        hub.open(list.clone(), true);
        let ctx = egui::Context::default();

        let draw = |hub: &mut HubView, view: &View, time: f64, seed: Option<f32>, jump: bool| {
            let mut offset = f32::NAN;
            let mut output = ctx.run_ui(egui::RawInput {
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(660.0, 370.0))),
                ..Default::default()
            }, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let mut scroll = hub.reader_scroll_area(ui, view, Some(visit));
                    if let Some(y) = seed {
                        scroll = scroll.vertical_scroll_offset(y);
                    }
                    let result = scroll.show(ui, |ui| {
                        ui.allocate_space(egui::vec2(100.0, 900.0));
                        let (_, target) = ui.allocate_exact_size(egui::vec2(100.0, 32.0), egui::Sense::hover());
                        if jump {
                            target.scroll_to_me(Some(egui::Align::TOP));
                        }
                        ui.allocate_space(egui::vec2(100.0, 850.0));
                    });
                    offset = result.state.clamped_offset().y;
                });
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            offset
        };
        let open = |hub: &mut HubView, attempt| {
            let ticket = guide_fixture(visit.app, visit.generation, attempt);
            hub.reader_slots.insert(0, (ticket.clone(), std::time::Instant::now(), ReaderLoad::Observed));
            let choice = mock_choice(visit, ticket, 1001, ReaderSource::Confirm, opener);
            assert!(hub.apply_reader_choice(visit, choice, |_| true).retire_requests);
            assert_eq!(hub.current(), Some(&guide));
        };

        assert!(draw(&mut hub, &list, 0.0, Some(95.0), false) > 90.0);
        open(&mut hub, 1);
        assert_eq!(draw(&mut hub, &guide, 0.1, None, false), 0.0);
        assert!(draw(&mut hub, &guide, 0.2, Some(280.0), false) > 275.0);
        // Ordinary passes retain the current article's anchor.
        assert!(draw(&mut hub, &guide, 0.3, None, true) > 275.0);

        assert_eq!(hub.reader_back(), Some(Some(opener)));
        assert!(draw(&mut hub, &list, 0.4, None, false) > 90.0);
        open(&mut hub, 2);
        // The same file and scroll ID were used, but the old (deep) section
        // animation must not resume after the file is opened a second time.
        assert_eq!(draw(&mut hub, &guide, 0.5, None, false), 0.0);
        assert_eq!(draw(&mut hub, &guide, 1.0, None, false), 0.0);
        assert!(draw(&mut hub, &guide, 1.1, Some(110.0), false) > 105.0);
        assert!(draw(&mut hub, &guide, 1.2, None, false) > 105.0);
    }

    #[test]
    fn w16_guide_old_selection_wrong_route_and_unobserved_ticket_cannot_open() {
        let visit = ReaderVisit { app: 42, generation: 10, token: 3 };
        let old_visit = ReaderVisit { token: 2, ..visit };
        let old = guide_fixture(42, 10, 12);
        let current = guide_fixture(42, 10, 13);
        let anchor = egui::Id::new("synthetic-card");
        let mut hub = HubView::default();
        hub.open(View::Guides(visit.app), true);
        hub.reader_slots.insert(0, (current.clone(), std::time::Instant::now(), ReaderLoad::Observed));
        for choice in [
            mock_choice(old_visit, current.clone(), 1, ReaderSource::Confirm, anchor),
            mock_choice(visit, old, 1, ReaderSource::Confirm, anchor),
            ReaderChoice {
                visit,
                hit: ReaderHit { source: ReaderSource::Confirm, anchor: Some(anchor) },
                action: ReaderAction::Route(View::Item(1)),
            },
        ] {
            let update = hub.apply_reader_choice(visit, choice, |_| true);
            assert!(!update.retire_requests);
            assert_eq!(hub.current(), Some(&View::Guides(visit.app)));
            assert!(hub.native_guide.is_none());
        }
        hub.reader_slots.insert(0, (current.clone(), std::time::Instant::now(), ReaderLoad::Pending));
        let choice = mock_choice(visit, current, 1, ReaderSource::Confirm, anchor);
        assert!(!hub.apply_reader_choice(visit, choice, |_| true).retire_requests);
        assert_eq!(hub.current(), Some(&View::Guides(visit.app)));
    }

    #[test]
    fn w16_guide_draft_cancel_submit_toggle_and_retry_are_distinct() {
        let app = 42;
        let visit = ReaderVisit { app, generation: 10, token: 3 };
        let mut hub = HubView::default();
        hub.open(View::Guides(app), true);
        hub.lists.entry((app, HubTab::Guides)).or_default().page = 3;
        let anchor = egui::Id::new("synthetic-search");
        let hit = ReaderHit { source: ReaderSource::Confirm, anchor: Some(anchor) };
        let ticket = guide_fixture(app, visit.generation, 12);
        hub.reader_slots.insert(0, (ticket.clone(), std::time::Instant::now(), ReaderLoad::Observed));
        assert!(hub.apply_guide_action(app, GuideAction::EditSearch, hit).show_osk);
        hub.reader_search_draft().unwrap().push_str(" draft   ");
        assert!(hub.lists[&(app, HubTab::Guides)].submitted.is_empty());
        assert_eq!(hub.lists[&(app, HubTab::Guides)].page, 3);
        assert_eq!(hub.reader_back(), Some(Some(anchor)));
        assert_eq!(hub.reader_slots[&0].0, ticket);
        assert!(hub.lists[&(app, HubTab::Guides)].search.is_empty());
        hub.apply_guide_action(app, GuideAction::EditSearch, hit);
        hub.reader_search_draft().unwrap().push_str("   fixture   ");
        assert_eq!(hub.reader_search_submit().focus, Some(Some(anchor)));
        assert_eq!(hub.lists[&(app, HubTab::Guides)].submitted, "fixture");
        assert_eq!(hub.lists[&(app, HubTab::Guides)].page, 1);
        assert!(!hub.reader_slots.contains_key(&0));
        hub.apply_guide_action(app, GuideAction::Category("Workshop"), hit);
        hub.apply_guide_action(app, GuideAction::Language, hit);
        assert!(hub.lists[&(app, HubTab::Guides)].my_language);
        assert!(hub.lists[&(app, HubTab::Guides)].tags.contains("Workshop"));
        hub.reader_slots.insert(0, (ticket, std::time::Instant::now(), ReaderLoad::Expired));
        assert!(hub.apply_guide_action(app, GuideAction::Retry, hit).retire_requests);
        assert!(!hub.reader_slots.contains_key(&0));
        assert_eq!(hub.lists[&(app, HubTab::Guides)].submitted, "fixture");
    }

    #[test]
    fn w16_guide_never_takes_a_late_unobserved_result() {
        let mut pending = ReaderLoad::Pending;
        assert!(pending.accept_at(std::time::Duration::from_millis(14_999)));
        assert!(!pending.accept_at(std::time::Duration::from_secs(15)));
        assert!(!pending.accept_at(std::time::Duration::ZERO));
        assert!(ReaderLoad::Observed.accept_at(std::time::Duration::from_secs(30)));
    }

    #[test]
    fn routes_steam_links() {
        assert_eq!(route("https://steamcommunity.com/sharedfiles/filedetails/?id=123456&searchtext="), Some(View::Item(123456)));
        assert_eq!(route("https://steamcommunity.com/workshop/filedetails/?id=9"), Some(View::Item(9)));
        assert_eq!(route("https://steamcommunity.com/app/413150/guides/"), Some(View::Guides(413150)));
        assert_eq!(route("https://steamcommunity.com/app/413150"), Some(View::Hub { app: 413150, tab: HubTab::All }));
        assert_eq!(route("https://steamcommunity.com/app/413150/screenshots/?p=1"), Some(View::Hub { app: 413150, tab: HubTab::Screenshots }));
        assert_eq!(route("https://steamcommunity.com/app/413150/discussions/"), Some(View::Forum { app: 413150, forum: String::new() }));
        assert_eq!(route("https://steamcommunity.com/app/413150/discussions/1/"), Some(View::Forum { app: 413150, forum: "discussions/1/".into() }));
        assert_eq!(
            route("https://steamcommunity.com/app/413150/discussions/0/564798618066955213/?ctp=2#c1"),
            Some(View::Thread("https://steamcommunity.com/app/413150/discussions/0/564798618066955213/".into()))
        );
        assert_eq!(route("https://steamcommunity.com/app/413150/tradingforum/"), Some(View::Forum { app: 413150, forum: "tradingforum/".into() }));
        assert_eq!(route("https://steamcommunity.com/app/440/workshop/"), Some(View::Page("workshop".into(), Some("440".into()))));
        assert_eq!(route("https://store.steampowered.com/app/620/Portal_2/"), Some(View::Page("store".into(), Some("app:620".into()))));
        assert_eq!(route("https://steamcommunity.com/profiles/76561197960265729"), Some(View::Page("profile".into(), Some("76561197960265729".into()))));
        assert_eq!(route("https://steamcommunity.com/profiles/76561197960265729/screenshots/"), Some(View::UserFiles { user: 76561197960265729, kind: FileKind::Screenshots }));
        assert_eq!(route("https://steamcommunity.com/profiles/76561197960265729/myworkshopfiles/?section=guides"), Some(View::UserFiles { user: 76561197960265729, kind: FileKind::Guides }));
        assert_eq!(route("https://steamcommunity.com/linkfilter/?u=https%3A%2F%2Fstardewvalleywiki.com"), None);
        assert_eq!(route("https://stardewvalleywiki.com/Tools"), None);
        assert_eq!(route("https://store.steampowered.com/checkout/"), None);
    }

    #[test]
    fn pages_round_trip() {
        for v in [
            View::Hub { app: 1, tab: HubTab::All },
            View::Hub { app: 1, tab: HubTab::Screenshots },
            View::Item(5),
            View::Guides(7),
            View::Forum { app: 1, forum: String::new() },
            View::Forum { app: 1, forum: "discussions/2/".into() },
            View::Thread("https://steamcommunity.com/app/1/discussions/0/2/".into()),
            View::Achievements { app: 3, friend: None },
            View::Achievements { app: 3, friend: Some(76561197960265729) },
            View::UserFiles { user: 76561197960265729, kind: FileKind::Guides },
        ] {
            let (page, arg) = v.to_page();
            assert_eq!(View::from_page(&page, arg.as_deref()), Some(v));
        }
        // Only Steam's own site can be a thread.
        assert_eq!(View::from_page("thread", Some("https://evil.example/x")), None);
    }

    #[test]
    fn image_prefix_link_cannot_open_lightbox() {
        let mut hv = HubView::default();
        let state = client::State::default();
        let mut io = Io::new(&state, false);
        hv.follow(&mut io, rich::Click::Link("image:file://attacker/share/a.png".into()));
        assert_eq!(hv.lightbox, None);
        hv.follow(&mut io, rich::Click::Image("file://attacker/share/a.png".into()));
        assert_eq!(hv.lightbox, None);
        hv.follow(&mut io, rich::Click::Image("https://steamuserimages-a.akamaihd.net/x.png".into()));
        assert_eq!(hv.lightbox.as_deref(), Some("https://steamuserimages-a.akamaihd.net/x.png"));
    }

    #[test]
    fn w40_workshop_subscription_book_rejects_late_and_foreign_results() {
        let now = std::time::Instant::now();
        let later = now + WorkshopSubscriptionBook::RESPONSE_WINDOW;
        let mut book = WorkshopSubscriptionBook::default();
        let first = book.begin(41, 11, 7, true, now).unwrap();
        assert!(book.begin(41, 11, 7, true, now).is_none());
        let retry = book.begin(41, 11, 7, true, later).unwrap();
        assert!(!book.finish(41, first, true, later));
        for wrong in [
            client::WorkshopMutationTicket::new(41,11,7,false).unwrap(),
            client::WorkshopMutationTicket::new(41,12,7,true).unwrap(),
            client::WorkshopMutationTicket::new(42,11,7,true).unwrap(),
        ] {
            assert!(!book.finish(41, wrong, true, later));
        }
        assert!(book.known.is_empty());
        assert!(book.finish(41, retry, false, later));
        assert!(book.known.is_empty(), "failure/timeout never means subscribed or unsubscribed");
        let old_owner = book.begin(41, 11, 7, true, later).unwrap();
        let other = book.begin(42, 11, 7, true, later).unwrap();
        assert!(!book.finish(42, old_owner, true, later));
        assert!(book.finish(42, other, true, later));
        assert!(!book.finish(42, other, false, later));
        assert_eq!(book.known.get(&(11,7)),Some(&true));
    }

    #[test]
    fn workshop_subscription_cache_is_strictly_bound_to_active_account() {
        clear_subscribed();
        set_subscribed_for(0, 100, true);
        assert_eq!(subscribed_for(0, 100), None);
        set_subscribed_for(41, 100, true);
        assert_eq!(subscribed_for(41, 100), Some(true));
        // Another account must not see account 41's subscription cache.
        assert_eq!(subscribed_for(42, 100), None);
        // Writing for account 42 replaces account 41's map cleanly.
        set_subscribed_for(42, 100, false);
        assert_eq!(subscribed_for(41, 100), None);
        assert_eq!(subscribed_for(42, 100), Some(false));
        clear_subscribed();
        assert_eq!(subscribed_for(42, 100), None);

        let mut st = State::default();
        assert_eq!(active_workshop_owner(Some(41), &st), None);
        st.steam_id = 41;
        st.account = "alice".into();
        st.link = client::Link::Online;
        assert_eq!(active_workshop_owner(Some(41), &st), Some(41));
        assert_eq!(active_workshop_owner(Some(42), &st), None);
        st.link = client::Link::Offline;
        assert_eq!(active_workshop_owner(Some(41), &st), None);
        st.link = client::Link::Online;
        st.account = "demo".into();
        assert_eq!(active_workshop_owner(Some(41), &st), None);
    }
}
