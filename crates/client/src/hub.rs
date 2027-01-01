//! Community content for the native hub pages: Workshop items, guides,
//! discussions, a game's community hub and achievement comparisons.
//!
//! Data comes from Steam's unified services where they exist
//! (`PublishedFile.*`, `Player.*`) and from steamcommunity.com pages where
//! they don't (discussion forums, guide sections, comments). Everything here
//! only reads, except [`Request::Vote`] and [`Request::Favorite`], which the
//! user starts with a button.

use crate::market::Web;
use crate::{Event, Sink};
use model::{AppId, SteamId};
use net::Connection;
use proto::*;
use std::collections::HashMap;
use std::sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}};
use std::time::{Duration, Instant};

pub mod big_picture_topics;

const COMMUNITY: &str = "https://steamcommunity.com";
const BASE_ID: u64 = 76561197960265728;

/// Content descriptors left out of lists unless mature content is turned on
/// (sexual content; violence alone is shown, like Steam's default).
pub const MATURE: [i32; 3] = [1, 3, 4];

/// Identity of a single native Workshop detail read, not a mutation grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkshopItemTicket {
    pub owner: u64,
    pub launch_epoch: u64,
    pub app_id: AppId,
    pub file_id: u64,
    pub language: String,
    pub attempt: u64,
}

impl WorkshopItemTicket {
    fn valid_for(&self, owner: SteamId) -> bool {
        owner != 0 && self.owner == owner && self.launch_epoch != 0 && self.app_id != 0
            && self.file_id != 0 && self.attempt != 0 && !self.language.is_empty()
    }
}

/// Bounded, non-sensitive terminal reasons for the native detail view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkshopItemFailure {
    Rejected,
    TimedOut,
    Missing,
    Private,
    Hidden,
    Unavailable,
}

pub const WORKSHOP_ITEM_READ_TIMEOUT: Duration = Duration::from_secs(12);

/// A selected native tab, not permission to ask for anyone's achievements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalAchievementsScope {
    pub owner: SteamId,
    pub epoch: u64,
    pub login: u64,
    pub app: AppId,
    pub language: String,
    pub visit: u64,
}

/// No personal or friend identity, lock state, time, or hidden metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalAchievement {
    pub name: String,
    pub description: String,
    pub icon: Option<String>,
    pub percent: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalAchievementsFailure {
    Unavailable,
    TimedOut,
}

pub type GlobalAchievementsResult = Result<Arc<[GlobalAchievement]>, GlobalAchievementsFailure>;
const GLOBAL_ACHIEVEMENTS_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug)]
struct GlobalAchievementsAttempt {
    scope: GlobalAchievementsScope,
    issued: Instant,
    // The same per-login/launch-epoch lifetime already published by State.
    // Never shares Home's feed request, result, cache or permissions.
    session: Arc<AtomicBool>,
    live: AtomicBool,
    claimed: AtomicBool,
    answer: std::sync::Mutex<Option<GlobalAchievementsResult>>,
}

/// An opaque per-attempt receipt. Only the active page holds the reading
/// end; returning to the same app or retrying cannot adopt a previous reply.
#[derive(Debug, Clone)]
pub struct GlobalAchievementsTicket(Arc<GlobalAchievementsAttempt>);

impl GlobalAchievementsTicket {
    fn live(&self) -> bool {
        self.0.live.load(Ordering::Acquire) && self.0.session.load(Ordering::Acquire)
    }

    pub fn current(&self, scope: &GlobalAchievementsScope) -> bool {
        self.live() && self.0.scope == *scope
    }

    fn remaining_at(&self, at: Instant) -> Option<Duration> {
        self.live().then(|| GLOBAL_ACHIEVEMENTS_TIMEOUT
            .checked_sub(at.saturating_duration_since(self.0.issued)))
            .flatten().filter(|time| !time.is_zero())
    }

    pub fn remaining(&self) -> Option<Duration> {
        self.remaining_at(Instant::now())
    }

    pub fn retire(&self) {
        self.0.live.store(false, Ordering::Release);
    }

    pub fn read(&self, scope: &GlobalAchievementsScope) -> Option<GlobalAchievementsResult> {
        if !self.current(scope) {
            return None;
        }
        let answer = self.0.answer.lock().unwrap_or_else(|p| p.into_inner());
        self.current(scope).then(|| answer.clone()).flatten()
    }

    fn claim(&self, me: SteamId, at: Instant) -> Option<Duration> {
        if me == 0 || me != self.0.scope.owner {
            return None;
        }
        self.remaining_at(at)?;
        self.0.claimed.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok()?;
        self.remaining_at(at)
    }

    fn publish(&self, result: GlobalAchievementsResult, at: Instant) -> bool {
        let mut answer = self.0.answer.lock().unwrap_or_else(|p| p.into_inner());
        if answer.is_some() || !self.0.claimed.load(Ordering::Acquire) || self.remaining_at(at).is_none() {
            return false;
        }
        *answer = Some(result);
        true
    }
}

/// What to ask Steam for. Send it as [`crate::Command::Hub`]; the answer
/// comes back as [`crate::Event::Hub`] and lands in [`Cache`].
#[derive(Debug, Clone)]
pub enum Request {
    /// One Workshop item or guide: previews, required items, change notes,
    /// your vote.
    Item { file_id: u64, language: String },
    /// Native Workshop detail, with an exact read attempt and session identity.
    WorkshopItem { ticket: WorkshopItemTicket },
    /// A page of a game's Workshop items, guides, screenshots, artwork or videos.
    Files(FileQuery),
    /// A page of what someone shared (their screenshots, Workshop items…)
    /// or favorited, for one game or all, in the order asked for.
    /// Answered as [`Response::Files`] with [`localized_user_files_key`].
    UserFiles { steam_id: SteamId, kind: FileKind, filter: UserFilter, page: u32, language: String },
    /// The games someone has shared files of (Steam's "All games" menu on
    /// their screenshots page), read from that page.
    UserFileGames { steam_id: SteamId, kind: FileKind, language: String },
    /// A guide's sections, read from its page.
    Guide { file_id: u64, language: String },
    /// Comments under a Workshop item or guide.
    FileComments { file_id: u64, creator: SteamId, start: u32 },
    /// Read-only native reader request with a per-login, per-attempt receipt.
    Reader(ReaderTicket),
    /// A page of a discussion forum. `forum` is the forum's path after
    /// `/app/<id>/` (`discussions/0/`, `tradingforum/`); empty = the game's
    /// main forum. Also lists the game's other forums.
    Topics { app_id: AppId, forum: String, page: u32, language: String },
    /// A page of a discussion thread (`url` is the thread's Steam link).
    Thread { url: String, page: u32, language: String },
    /// A game's news posts.
    News { app_id: AppId, count: u32 },
    /// Live production read. Legacy News is retained for old demo constructors.
    ScopedNews(NewsTicket),
    /// Authenticated read of a game's public achievement schema.
    GlobalAchievements(GlobalAchievementsTicket),
    /// Someone's achievements in a game (to compare with yours).
    Achievements { steam_id: SteamId, app_id: AppId, language: String },
    /// Rate an item or guide up or down.
    Vote { file_id: u64, up: bool },
    /// Add an item or guide to your favorites, or take it out.
    Favorite { app_id: AppId, file_id: u64, add: bool },
    /// Read one list, or perform an explicit favorites update and confirm it
    /// with a read of the same owner/App/author/file/request afterward.
    FileMembership { ticket: MembershipTicket, set_favorite: Option<bool> },
    /// Your friends' activity feed (`start` = 0 for the newest, else the
    /// `next` time of the page before). Read-only (madonchik123 PR #101).
    Activity { start: u64, language: String },
    /// Legacy constructor retained for source compatibility. Live Steam
    /// Home callers must use Cache::begin_home_activity.
    HomeActivity { owner: SteamId, language: String },
    /// Live Home reads use a login- and request-scoped receipt.
    ScopedHomeActivity(HomeActivityTicket),
    /// Steam's community-wide feed of popular or recent posts (madonchik123 PR #101).
    Explore(crate::feed::ExploreQuery),
    /// Post a status for your friends (public to them, under your name),
    /// tagged with a game (`app_id` 0: none). The user starts it (madonchik123 PR #107).
    PostStatus { text: String, app_id: AppId },
}

#[derive(Debug, Clone)]
pub enum Response {
    Item { file_id: u64, language: String, result: Result<Item, String> },
    WorkshopItem { ticket: WorkshopItemTicket, result: Result<Item, WorkshopItemFailure> },
    Files { key: String, result: Result<FilePage, String> },
    UserFileGames { steam_id: SteamId, kind: FileKind, language: String, result: Result<Vec<(AppId, String)>, String> },
    Guide { file_id: u64, language: String, result: Result<Guide, String> },
    FileComments { file_id: u64, result: Result<model::Comments, String> },
    Reader { ticket: ReaderTicket, result: Result<ReaderPage, String> },
    Topics { key: String, result: Result<TopicPage, String> },
    Thread { key: String, result: Result<Thread, String> },
    News { app_id: AppId, result: Result<Vec<News>, String> },
    ScopedNews { ticket: NewsTicket, result: Result<Vec<News>, NewsFailure> },
    Achievements { steam_id: SteamId, app_id: AppId, language: String, result: Result<Vec<model::Achievement>, String> },
    /// Repaint wake; the result is only readable from the original receipt.
    GlobalAchievementsRead,
    Voted { file_id: u64, up: bool, result: Result<(), String> },
    Favorited { file_id: u64, add: bool, result: Result<(), String> },
    FileMembership { ticket: MembershipTicket, result: Result<bool, String> },
    Activity { start: u64, result: Result<crate::feed::Feed, String> },
    ScopedActivity { start: u64, language: String, result: Result<crate::feed::Feed, String> },
    HomeActivity { owner: SteamId, language: String, result: Result<crate::feed::Feed, String> },
    ScopedHomeActivity { ticket: HomeActivityTicket, result: Result<crate::feed::Feed, String> },
    Explore { key: String, result: Result<crate::feed::Feed, String> },
    StatusPosted { result: Result<(), String> },
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
pub enum MembershipList { Favorites, Subscriptions }

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
pub struct MembershipTarget {
    pub owner: SteamId,
    pub app: AppId,
    pub creator: SteamId,
    pub file: u64,
    pub kind: FileKind,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
pub struct MembershipTicket {
    target: MembershipTarget,
    list: MembershipList,
    scope: MembershipScope,
    request: u64,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
struct MembershipScope(u64);

fn membership_serial() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    SERIAL.fetch_add(1, Relaxed)
}

impl Default for MembershipScope {
    fn default() -> Self { Self(membership_serial()) }
}

impl MembershipTarget {
    pub fn is_valid(self) -> bool {
        self.owner != 0 && self.app != 0 && self.creator != 0 && self.file != 0
    }
}

/// Kinds of shared files a game can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FileKind {
    #[default]
    Items,
    Collections,
    Art,
    Videos,
    Screenshots,
    Guides,
}

impl FileKind {
    /// Steam's EPublishedFileInfoMatchingFileType.
    fn matching(self) -> u32 {
        match self {
            FileKind::Items => 0,
            FileKind::Collections => 1,
            FileKind::Art => 2,
            FileKind::Videos => 3,
            FileKind::Screenshots => 4,
            FileKind::Guides => 11,
        }
    }
}

/// How someone's files are filtered and ordered, like the controls on
/// their screenshots page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct UserFilter {
    /// One game's files; 0 = all games.
    pub app_id: AppId,
    /// Their favorites instead of what they shared.
    pub favorites: bool,
    pub sort: UserSort,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum UserSort {
    MostPopular,
    #[default]
    Newest,
    Oldest,
}

impl UserSort {
    pub const ALL: [UserSort; 3] = [UserSort::MostPopular, UserSort::Newest, UserSort::Oldest];

    /// GetUserFiles' sort name.
    fn method(self) -> &'static str {
        match self {
            UserSort::MostPopular => "score",
            UserSort::Newest => "created",
            UserSort::Oldest => "createdasc",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct FileQuery {
    pub app_id: AppId,
    pub kind: FileKind,
    /// Steam's EPublishedFileQueryType (0 top rated, 1 newest, 3 trending,
    /// 9 most subscribed, 12 text search, 21 recently updated).
    pub sort: u32,
    /// For trending: how many days back (0 = Steam's default).
    pub days: u32,
    pub page: u32,
    pub per_page: u32,
    pub search: String,
    pub tags: Vec<String>,
    pub language: String,
    /// Include sexual content.
    pub mature: bool,
}

impl FileQuery {
    /// Cache key for this query.
    pub fn key(&self) -> String {
        format!("{self:?}")
    }
}

/// All dimensions that distinguish an asynchronous native reader result.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReaderTicket {
    pub owner: SteamId,
    pub login_generation: u64,
    pub app: AppId,
    pub language: String,
    pub attempt: u64,
    pub target: ReaderTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ReaderTarget {
    Guides(FileQuery),
    /// Public, non-sensitive screenshots or artwork from the ticket's app only.
    PublicMedia { kind: FileKind, page: u32 },
    Guide { file_id: u64, creator: SteamId },
    Comments { file_id: u64, creator: SteamId, start: u32 },
    Topics { forum: String, page: u32 },
    Thread { url: String, page: u32 },
}

#[derive(Debug, Clone)]
pub enum ReaderPage {
    Guides(FilePage),
    PublicMedia(PublicMediaPage),
    Guide(Guide),
    Comments(model::Comments),
    Topics(TopicPage),
    Thread(Thread),
}

/// Dedicated public image receipt, deliberately without profile identity,
/// comments, links, descriptions, action capabilities or private file metadata.
pub const PUBLIC_MEDIA_PAGE_SIZE: u32 = 12;
pub const PUBLIC_MEDIA_MAX_PAGE: u32 = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicMediaEntry {
    pub id: u64,
    pub app: AppId,
    pub kind: FileKind,
    pub title: String,
    pub preview: String,
    pub image: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicMediaPage {
    pub kind: FileKind,
    pub page: u32,
    pub total: u32,
    pub items: Vec<PublicMediaEntry>,
    /// The service listed more records than we can safely show, or gave
    /// an incomplete page. This is not proof of an empty community.
    pub incomplete: bool,
}

impl PublicMediaPage {
    pub fn genuine_empty(&self) -> bool {
        self.page == 1 && self.total == 0 && self.items.is_empty() && !self.incomplete
    }

    pub fn next_page(&self) -> Option<u32> {
        (self.page < PUBLIC_MEDIA_MAX_PAGE
            && self.page < self.total.div_ceil(PUBLIC_MEDIA_PAGE_SIZE)).then(|| self.page + 1)
    }
}

/// One entry in a list of shared files.
#[derive(Debug, Clone, Default)]
pub struct FileEntry {
    pub id: u64,
    pub app_id: AppId,
    pub title: String,
    pub preview: Option<String>,
    /// Full-size image (screenshots, artwork).
    pub image: Option<String>,
    pub youtube: Option<String>,
    pub description: String,
    pub creator: SteamId,
    pub size: u64,
    pub subscriptions: u64,
    pub favorited: u64,
    pub views: u64,
    pub created: u64,
    pub updated: u64,
    pub votes_up: u32,
    pub votes_down: u32,
    pub score: f32,
    pub comments: u32,
    pub tags: Vec<String>,
    /// Flagged by Steam as sexual content.
    pub mature: bool,
    pub spoiler: bool,
}

impl FileEntry {
    /// Steam's star rating, 0–5 (`None` = not enough ratings yet).
    pub fn stars(&self) -> Option<u8> {
        stars(self.votes_up, self.votes_down)
    }
}

/// Steam shows stars once an item has a few ratings.
pub fn stars(up: u32, down: u32) -> Option<u8> {
    let total = up + down;
    if total < 3 {
        return None;
    }
    Some((up as f32 / total as f32 * 5.0).round().clamp(1.0, 5.0) as u8)
}

#[derive(Debug, Clone, Default)]
pub struct FilePage {
    pub total: u64,
    pub items: Vec<FileEntry>,
}

#[derive(Debug, Clone, Default)]
pub struct Preview {
    pub url: Option<String>,
    pub youtube: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ChangeNote {
    pub time: u64,
    pub text: String,
}

/// Coverage of the separately fetched children of a native Workshop detail.
#[derive(Debug, Clone, Default)]
pub struct WorkshopDependencies {
    /// Visible and unresolved declared IDs, in the parent's order.
    pub order: Vec<u64>,
    /// Only these unresolved IDs can reuse previously authorized metadata.
    pub unresolved: Vec<u64>,
    /// Explicitly restricted IDs; never carry names or other child metadata.
    pub hidden: Vec<u64>,
    pub incomplete: bool,
}

/// A Workshop item or guide with everything its page shows.
#[derive(Debug, Clone, Default)]
pub struct Item {
    pub entry: FileEntry,
    pub app_name: String,
    /// Description in Steam's BBCode.
    pub description: String,
    pub previews: Vec<Preview>,
    /// Items this one needs (title, preview), in Steam's order.
    pub required: Vec<FileEntry>,
    /// Only signed native Workshop detail replies carry dependency coverage.
    pub workshop_dependencies: Option<WorkshopDependencies>,
    pub change_notes: Vec<ChangeNote>,
    pub change_total: u32,
    pub lifetime_subscriptions: u64,
    pub file_type: u32,
    /// Your vote: `Some(true)` up, `Some(false)` down.
    pub my_vote: Option<bool>,
    pub subscribed: bool,
    pub banned: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Section {
    pub title: String,
    /// Steam's HTML.
    pub html: String,
}

#[derive(Debug, Clone, Default)]
pub struct Guide {
    pub title: String,
    pub authors: String,
    pub overview: String,
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forum {
    pub name: String,
    /// Path after `/app/<id>/`, e.g. `discussions/0/`.
    pub path: String,
    pub threads: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Topic {
    pub id: u64,
    pub title: String,
    pub author: String,
    pub replies: u32,
    pub last_post: u64,
    pub pinned: bool,
    pub locked: bool,
    /// The first lines of the opening post.
    pub preview: String,
    pub url: String,
}

#[derive(Debug, Clone, Default)]
pub struct TopicPage {
    pub forum: String,
    pub total: u64,
    pub page_size: u32,
    pub topics: Vec<Topic>,
    pub forums: Vec<Forum>,
}

#[derive(Debug, Clone, Default)]
pub struct Post {
    pub id: u64,
    pub author: SteamId,
    pub name: String,
    pub avatar: Option<String>,
    pub time: u64,
    /// Steam's HTML.
    pub html: String,
}

#[derive(Debug, Clone, Default)]
pub struct Thread {
    pub title: String,
    pub forum: String,
    pub forum_url: String,
    pub op: Post,
    pub posts: Vec<Post>,
    pub total: u32,
    pub page_size: u32,
    /// A lock indicator on the topic itself, independent of this viewer's permissions.
    pub locked: bool,
    /// Readback for this viewer and page only. Never authorizes a write.
    pub reply_permission: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct News {
    pub id: String,
    pub title: String,
    pub url: String,
    pub author: String,
    /// BBCode or HTML.
    pub contents: String,
    pub feed: String,
    pub time: u64,
    pub external: bool,
}

/// News coverage distinguishes a three-post summary from a twenty-post list.
pub const NEWS_SUMMARY: u32 = 3;
pub const NEWS_LIST: u32 = 20;
const NEWS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
fn news_serial() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Relaxed)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NewsTicket {
    pub owner: SteamId,
    pub scope: u64,
    pub app: AppId,
    pub language: String,
    pub attempt: u64,
    pub count: u32,
}
impl NewsTicket {
    fn key(&self) -> NewsKey { (self.owner, self.app, self.language.clone()) }
    fn valid(&self) -> bool {
        self.owner != 0 && self.scope != 0 && self.app != 0 && self.attempt != 0
            && (1..=NEWS_LIST).contains(&self.count) && !self.language.is_empty()
            && self.language.len() <= 48
    }
}

#[derive(Debug, Clone)]
pub struct NewsFailure {
    pub message: String,
    pub region: bool,
    pub retry_after: Option<std::time::Duration>,
}
impl NewsFailure {
    fn ordinary(message: &str) -> Self {
        Self { message: message.into(), region: false, retry_after: None }
    }
    fn http(status: u16, retry: Option<&str>) -> Self {
        match status {
            451 => Self { message: "Steam reports that this content is restricted in your region (HTTP 451).".into(),
                region: true, retry_after: None },
            429 => {
                let delay = retry.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60).max(1);
                Self { message: "Steam rate limited this news read (HTTP 429). Try again later.".into(),
                    region: false, retry_after: Some(std::time::Duration::from_secs(delay)) }
            }
            n => Self { message: format!("News request failed (HTTP {n})."), region: false, retry_after: None },
        }
    }
}
type NewsKey = (SteamId, AppId, String);
#[derive(Debug, Clone)]
struct NewsAnswer {
    ticket: NewsTicket,
    result: Arc<Result<Vec<News>, String>>,
    received: std::time::Instant,
    region: bool,
    retry_after: Option<std::time::Duration>,
}
#[derive(Debug, Default)]
struct NewsSlot {
    pending: Option<(NewsTicket, std::time::Instant)>,
    answer: Option<NewsAnswer>,
}
impl NewsSlot {
    fn expire(&mut self, now: std::time::Instant) {
        if self.pending.as_ref().is_some_and(|(_, at)| now.saturating_duration_since(*at) >= NEWS_TIMEOUT) {
            if let Some((ticket, _)) = self.pending.take() {
                self.answer = Some(NewsAnswer::new(ticket, Err(NewsFailure::ordinary("News request timed out.")), now));
            }
        }
    }
}
impl NewsAnswer {
    fn new(ticket: NewsTicket, result: Result<Vec<News>, NewsFailure>, now: std::time::Instant) -> Self {
        let (result, region, retry_after) = match result {
            Ok(mut list) => { list.truncate(ticket.count as usize); (Ok(list), false, None) }
            Err(err) => (Err(err.message), err.region, err.retry_after),
        };
        Self { ticket, result: Arc::new(result), received: now, region, retry_after }
    }
    fn retry_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.retry_after.and_then(|delay| delay.checked_sub(now.saturating_duration_since(self.received)))
            .filter(|v| !v.is_zero())
    }
}
#[derive(Debug)]
struct NewsBook {
    scope: u64,
    // This book is shared by the desktop/BP read-only State views. Only its
    // session-scoped receipt state is mutable, and no lock spans network I/O.
    slots: crate::read_cache::ReadCache<NewsKey, NewsSlot, 128>,
}
impl Default for NewsBook {
    fn default() -> Self { Self { scope: news_serial(), slots: Default::default() } }
}
#[derive(Debug, Clone, Default)]
pub struct NewsRead {
    pub result: Option<Arc<Result<Vec<News>, String>>>,
    pub wait: Option<std::time::Duration>,
    pub retry_wait: Option<std::time::Duration>,
    pub region: bool,
}
impl NewsRead {
    pub fn can_retry(&self) -> bool { !self.region && self.retry_wait.is_none() && self.wait.is_none() }
}
impl NewsBook {
    fn read(&mut self, key: &NewsKey, count: u32, now: std::time::Instant) -> NewsRead {
        let Some(slot) = self.slots.get_mut(key) else { return NewsRead::default(); };
        slot.expire(now);
        let answer = slot.answer.as_ref();
        NewsRead {
            result: answer.filter(|a| a.ticket.count >= count || a.region || a.retry_wait(now).is_some())
                .map(|a| Arc::clone(&a.result)),
            wait: slot.pending.as_ref().filter(|(t,_)| t.count >= count)
                .and_then(|(_,at)| NEWS_TIMEOUT.checked_sub(now.saturating_duration_since(*at)))
                .filter(|v| !v.is_zero()),
            retry_wait: answer.and_then(|a| a.retry_wait(now)),
            region: answer.is_some_and(|a| a.region),
        }
    }
    fn begin(&mut self, owner: SteamId, app: AppId, language: &str, count: u32,
        retry: bool, now: std::time::Instant) -> Option<NewsTicket> {
        let mut ticket = NewsTicket { owner, scope: self.scope, app, language: language.into(),
            attempt: news_serial(), count };
        if !ticket.valid() { return None; }
        let key = ticket.key();
        let slot = self.slots.get_or_default(key);
        slot.expire(now);
        if slot.answer.as_ref().is_some_and(|a| a.region || a.retry_wait(now).is_some()
            || (!retry && a.ticket.count >= count)) { return None; }
        if slot.pending.as_ref().is_some_and(|(t,_)| t.count >= count) { return None; }
        // Upgrade a pending summary, never downgrade an already covered list.
        if let Some(a) = slot.answer.as_ref() { ticket.count = ticket.count.max(a.ticket.count); }
        slot.pending = Some((ticket.clone(), now));
        Some(ticket)
    }
    fn complete(&mut self, ticket: &NewsTicket, result: &Result<Vec<News>, NewsFailure>, now: std::time::Instant) {
        if ticket.scope != self.scope || !ticket.valid() { return; }
        let key = ticket.key();
        let Some(slot) = self.slots.get_mut_without_touch(&key) else { return; };
        slot.expire(now);
        if slot.pending.as_ref().is_none_or(|(sent,_)| sent != ticket) { return; }
        // Only the currently pending, unexpired receipt may refresh recency.
        let Some(slot) = self.slots.get_mut(&key) else { return; };
        slot.pending = None;
        slot.answer = Some(NewsAnswer::new(ticket.clone(), result.clone(), now));
    }
}

pub fn localized_user_files_key(steam_id: SteamId, kind: FileKind, filter: UserFilter, page: u32, language: &str) -> String {
    format!("{}/{}", user_files_key(steam_id, kind, filter, page), language)
}

pub fn user_files_key(steam_id: SteamId, kind: FileKind, filter: UserFilter, page: u32) -> String {
    format!("user{steam_id}/{kind:?}/{}/{}/{:?}#{page}", filter.app_id, filter.favorites, filter.sort)
}

/// Someone's page of this kind of file on steamcommunity.com.
fn user_files_url(steam_id: SteamId, kind: FileKind, language: &str) -> String {
    let (path, section) = match kind {
        FileKind::Screenshots => ("screenshots", ""),
        FileKind::Art => ("images", ""),
        FileKind::Videos => ("videos", ""),
        FileKind::Guides => ("myworkshopfiles", "&section=guides"),
        FileKind::Items | FileKind::Collections => ("myworkshopfiles", ""),
    };
    let lang = if language.is_empty() { "english" } else { language };
    format!("{COMMUNITY}/profiles/{steam_id}/{path}/?l={lang}{section}")
}

/// The game menu on someone's files page: each
/// `SelectSharedFilesContentFilter({ 'appid': '730' });">Counter-Strike 2</div>`,
/// without "All games".
fn parse_user_file_games(html: &str) -> Vec<(AppId, String)> {
    const MARK: &str = "SelectSharedFilesContentFilter({ 'appid': '";
    let mut out: Vec<(AppId, String)> = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find(MARK) {
        rest = &rest[i + MARK.len()..];
        let Some(app) = rest.split('\'').next().and_then(|a| a.parse::<AppId>().ok()) else { continue };
        let name = rest.split_once("\">").map(|x| x.1).and_then(|s| s.split("</div>").next()).map(|s| decode(s.trim())).unwrap_or_default();
        if app != 0 && !name.is_empty() && !out.iter().any(|(a, _)| *a == app) {
            out.push((app, name));
        }
    }
    out
}

pub fn topics_key(app_id: AppId, forum: &str, page: u32) -> String {
    format!("{app_id}/{forum}#{page}")
}

pub fn thread_key(url: &str, page: u32) -> String {
    format!("{url}#{page}")
}

const HOME_ACTIVITY_TTL:Duration=Duration::from_secs(60);
const HOME_ACTIVITY_RETRY:Duration=Duration::from_secs(45);
const HOME_ACTIVITY_TIMEOUT:Duration=Duration::from_secs(15);
const HOME_ACTIVITY_EXPLICIT_GAP:Duration=Duration::from_secs(5);

type HomeActivityResult=Result<crate::feed::Feed,String>;

#[derive(Debug,Clone)]
struct HomeActivityAuthority {
    owner:SteamId, login:u64, online:bool, live:Arc<AtomicBool>,
}

#[derive(Debug)]
struct HomeActivityLease {
    live:AtomicBool, started:AtomicBool,
}

/// The public Request variant carries this receipt from begin_home_activity.
/// Private lease fields prevent manufacturing a request for another login.
#[derive(Debug,Clone)]
pub struct HomeActivityTicket {
    owner:SteamId, login:u64, language:String, attempt:u64,
    issued:Instant, session:Arc<AtomicBool>, lease:Arc<HomeActivityLease>,
}
impl HomeActivityTicket {
    pub fn owner(&self)->SteamId{self.owner}
    pub fn login(&self)->u64{self.login}
    pub fn language(&self)->&str{&self.language}
    pub fn attempt(&self)->u64{self.attempt}
    fn matches(&self,other:&Self)->bool {
        self.owner==other.owner && self.login==other.login && self.language==other.language
            && self.attempt==other.attempt && Arc::ptr_eq(&self.session,&other.session)
            && Arc::ptr_eq(&self.lease,&other.lease)
    }
    fn remaining(&self,now:Instant)->Option<Duration>{
        (self.session.load(Ordering::Acquire) && self.lease.live.load(Ordering::Acquire))
            .then(||HOME_ACTIVITY_TIMEOUT.checked_sub(now.saturating_duration_since(self.issued)))
            .flatten().filter(|d|!d.is_zero())
    }
    fn claim(&self,me:SteamId,now:Instant)->Option<Duration>{
        if me==0 || self.owner!=me || self.login==0{return None;}
        let remaining=self.remaining(now)?;
        self.lease.started.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).ok()?;
        self.remaining(now).map(|fresh|fresh.min(remaining))
    }
    fn cancel(&self){self.lease.live.store(false,Ordering::Release);}
}

#[derive(Debug,Clone)]
struct HomeActivityAnswer {
    result:HomeActivityResult, expires:Instant, live:Arc<AtomicBool>,
}
impl HomeActivityAnswer {
    fn new(result:HomeActivityResult,now:Instant)->Self{
        let ttl=if result.is_ok(){HOME_ACTIVITY_TTL}else{HOME_ACTIVITY_RETRY};
        Self{result,expires:now+ttl,live:Arc::new(AtomicBool::new(true))}
    }
    fn remaining(&self,now:Instant)->Option<Duration>{
        self.live.load(Ordering::Acquire).then(||self.expires.checked_duration_since(now))
            .flatten().filter(|d|!d.is_zero())
    }
    fn revoke(&self){self.live.store(false,Ordering::Release);}
}

/// Opaque identity of a successful exact live Home answer. The reader
/// captures it when its existing attempt is admitted; it cannot create a
/// command or revive a newer/retired answer.
#[derive(Clone)]
pub struct HomeStatusSnapshot {
    owner:SteamId,login:u64,language:String,live:Arc<AtomicBool>,
    target:crate::feed::FriendStatusThread,attempt:u64,
}

/// At most one live language/read for the current Home presentation. The
/// legacy fixture cache is separate and never a live account fallback.
#[derive(Debug,Clone,Default)]
struct HomeActivityBook {
    authority:Option<HomeActivityAuthority>,
    language:Option<String>,
    pending:Option<HomeActivityTicket>,
    answer:Option<HomeActivityAnswer>,
    last_sent:Option<Instant>,
}
impl HomeActivityBook {
    fn matches(&self,owner:SteamId,login:u64)->bool{
        self.authority.as_ref().is_some_and(|a|a.owner==owner && a.login==login && a.online
            && a.live.load(Ordering::Acquire))
    }
    fn replace_answer(&mut self,result:HomeActivityResult,now:Instant){
        if let Some(old)=self.answer.take(){old.revoke();}
        self.answer=Some(HomeActivityAnswer::new(result,now));
    }
    fn invalidate(&mut self){
        if let Some(ticket)=self.pending.take(){ticket.cancel();}
        if let Some(old)=self.answer.take(){old.revoke();}
        self.language=None;
        self.last_sent=None;
    }
    fn retire(&mut self){
        if let Some(a)=self.authority.take(){a.live.store(false,Ordering::Release);}
        self.invalidate();
    }
    fn activate(&mut self,owner:SteamId,login:u64,online:bool){
        self.retire();
        if owner!=0 && login!=0{
            self.authority=Some(HomeActivityAuthority{owner,login,online,live:Arc::new(AtomicBool::new(true))});
        }
    }
    fn online(&mut self,owner:SteamId,login:u64){
        // Link::Online may follow a new LaunchEpoch, but cannot manufacture
        // or revive a retired authorization by itself.
        if let Some(a)=self.authority.as_mut().filter(|a|a.owner==owner && a.login==login
            && a.live.load(Ordering::Acquire)){a.online=true;}
    }
    fn expire_pending(&mut self,now:Instant){
        if self.pending.as_ref().is_some_and(|t|t.remaining(now).is_none()){
            if let Some(ticket)=self.pending.take(){ticket.cancel();}
            self.replace_answer(Err("The friends activity read timed out.".into()),now);
        }
    }
    fn begin(&mut self,owner:SteamId,login:u64,language:&str,explicit:bool,now:Instant)->Option<HomeActivityTicket>{
        if !self.matches(owner,login) || language.is_empty() || language.len()>48
            || !language.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'_' || b==b'-'){return None;}
        if self.language.as_deref()!=Some(language){
            self.invalidate();
            self.language=Some(language.into());
        }
        self.expire_pending(now);
        // Explicit and background reads share the same single-flight lease.
        if self.pending.is_some(){return None;}
        if !explicit && self.answer.as_ref().is_some_and(|a|a.remaining(now).is_some()){return None;}
        if explicit && self.last_sent.is_some_and(|t|now.saturating_duration_since(t)<HOME_ACTIVITY_EXPLICIT_GAP){return None;}
        static NEXT:AtomicU64=AtomicU64::new(1);
        let attempt=NEXT.fetch_add(1,Ordering::Relaxed);
        if attempt==0{return None;}
        let ticket=HomeActivityTicket{owner,login,language:language.into(),attempt,issued:now,
            session:self.authority.as_ref()?.live.clone(),
            lease:Arc::new(HomeActivityLease{live:AtomicBool::new(true),started:AtomicBool::new(false)})};
        self.last_sent=Some(now);
        self.pending=Some(ticket.clone());
        Some(ticket)
    }
    fn complete(&mut self,ticket:&HomeActivityTicket,result:&HomeActivityResult,now:Instant){
        if !self.matches(ticket.owner,ticket.login) || self.language.as_deref()!=Some(ticket.language.as_str())
            || self.pending.as_ref().is_none_or(|sent|!sent.matches(ticket))
            || ticket.remaining(now).is_none(){return;}
        if let Some(sent)=self.pending.take(){sent.cancel();}
        // A success, including an empty feed, replaces the whole prior answer;
        // errors replace it too rather than keeping revoked or expired text.
        self.replace_answer(result.clone(),now);
    }
    fn status_snapshot(&self,owner:SteamId,login:u64,language:&str,
        target:&crate::feed::FriendStatusThread,attempt:u64,now:Instant)->Option<HomeStatusSnapshot>{
        if attempt==0 || !self.matches(owner,login) || self.language.as_deref()!=Some(language){return None;}
        let answer=self.answer.as_ref()?;
        if answer.remaining(now).is_none() || answer.result.is_err(){return None;}
        Some(HomeStatusSnapshot{owner,login,language:language.to_owned(),live:answer.live.clone(),
            target:target.clone(),attempt})
    }
    fn retire_status(&mut self,source:&HomeStatusSnapshot,receipt:&crate::feed::FriendThreadReceipt,
        target:&crate::feed::FriendStatusThread,attempt:u64,now:Instant)->bool{
        if source.attempt!=attempt || &source.target!=target || !self.matches(source.owner,source.login)
            || self.language.as_deref()!=Some(source.language.as_str()){return false;}
        let Some(answer)=self.answer.as_mut().filter(|a|a.remaining(now).is_some()
            && Arc::ptr_eq(&a.live,&source.live)) else{return false;};
        let Ok(feed)=&mut answer.result else{return false;};
        let mut matches=feed.posts.iter().enumerate().filter(|(_,post)|
            receipt.matches_current_home_withdrawal(target,attempt,source.owner,source.login,&source.language,post));
        let Some((index,_))=matches.next() else{return false;};
        if matches.next().is_some(){return false;} // ambiguity is not a retirement proof
        drop(matches);
        feed.posts.remove(index);
        // Revoke previous cloned read witnesses without refreshing the TTL or
        // changing its surviving rows/order/next cursor. An older in-flight
        // refresh cannot restore the withdrawn row. Only a later genuinely
        // admitted, verified feed read may do that; no new request is sent.
        answer.revoke();
        answer.live=Arc::new(AtomicBool::new(true));
        if let Some(pending)=self.pending.take(){pending.cancel();}
        true
    }
    fn read(&self,owner:SteamId,language:&str,now:Instant)->Option<&HomeActivityResult>{
        let a=self.authority.as_ref()?;
        if !self.matches(owner,a.login) || self.language.as_deref()!=Some(language){return None;}
        self.answer.as_ref().filter(|a|a.remaining(now).is_some()).map(|a|&a.result)
    }
    fn wake(&self,owner:SteamId,language:&str,now:Instant)->Option<Duration>{
        let a=self.authority.as_ref()?;
        if !self.matches(owner,a.login){return None;}
        if self.language.as_deref()!=Some(language){return Some(Duration::ZERO);}
        let pending=self.pending.as_ref().and_then(|t|t.remaining(now));
        let answer=self.answer.as_ref().and_then(|a|a.remaining(now));
        Some(match (pending,answer){
            (Some(p),Some(a))=>p.min(a),
            (Some(p),None)=>p,
            (None,Some(a)) if self.pending.is_none()=>a,
            _=>Duration::ZERO,
        })
    }
}

/// One comparison's verified offline rows and its latest localized terminal.
/// A transient read failure never rewrites a verified offline snapshot.
#[derive(Debug, Clone, Default)]
pub struct FriendAchievementRead {
    language: String,
    verified: Option<(String, Vec<model::Achievement>)>,
    error: Option<String>,
}

impl FriendAchievementRead {
    fn complete(&mut self, language: &str, result: &Result<Vec<model::Achievement>, String>) {
        self.language.clear();
        self.language.push_str(language);
        match result {
            Ok(rows) => {
                self.verified = Some((language.to_owned(), rows.clone()));
                self.error = None;
            }
            Err(error) => {
                if !comparison_achievement_retryable(error) {
                    self.verified = None;
                }
                self.error = Some(error.clone());
            }
        }
    }

    pub fn read(&self, language: &str, online: bool) -> Option<Result<&[model::Achievement], &str>> {
        if online {
            if self.language != language {
                return None;
            }
            if let Some(error) = &self.error {
                return Some(Err(error));
            }
        }
        self.verified.as_ref()
            .filter(|(verified_language, _)| verified_language == language)
            .map(|(_, rows)| Ok(rows.as_slice()))
    }
}

/// Privacy and unavailable-game replies are authoritative denials, not
/// transient failures. A re-entry may read again; never show the old rows.
pub fn comparison_achievement_retryable(error: &str) -> bool {
    !matches!(error, "private" | "none")
}

/// Everything loaded so far, kept in [`crate::State::hub`].
#[derive(Debug, Clone, Default)]
pub struct Cache {
    pub items: crate::read_cache::ReadCache<u64, Result<Item, String>, 64>,
    pub files: crate::read_cache::ReadCache<String, Result<FilePage, String>, 64>,
    /// The games someone has shared each kind of file of.
    pub user_file_games: crate::read_cache::ReadCache<(SteamId, FileKind), Result<Vec<(AppId, String)>, String>, 32>,
    pub guides: crate::read_cache::ReadCache<u64, Result<Guide, String>, 32>,
    pub comments: crate::read_cache::ReadCache<u64, Result<model::Comments, String>, 64>,
    reader: crate::read_cache::ReadCache<ReaderTicket, Result<ReaderPage, String>, 48>,
    pub topics: crate::read_cache::ReadCache<String, Result<TopicPage, String>, 64>,
    pub threads: crate::read_cache::ReadCache<String, Result<Thread, String>, 64>,
    /// Legacy demo news, never a live fallback.
    pub news: crate::read_cache::ReadCache<AppId, Result<Vec<News>, String>, 64>,
    scoped_news: Arc<std::sync::Mutex<NewsBook>>,
    pub achievements: crate::read_cache::ReadCache<(SteamId, AppId), FriendAchievementRead, 32>,
    /// Favorites you changed this session.
    pub favorites: HashMap<u64, bool>,
    membership_scope: MembershipScope,
    membership_receipts: crate::read_cache::ReadCache<MembershipTicket, Result<bool, String>, 32>,
    /// Pages of your friends' activity by their start time.
    pub activity: crate::read_cache::ReadCache<u64, Result<crate::feed::Feed, String>, 64>,
    /// Steam language of the pages currently stored in [`Self::activity`]; `None` for legacy/unscoped demo data.
    activity_language: Option<String>,
    /// Active Steam language bound by the live UI consumer (readable/writable through `&State`).
    activity_target_language: Arc<std::sync::Mutex<Option<String>>>,
    // Home reads only its exact account and language. The unscoped Community cache is not a fallback.
    home_activity: HomeActivityBook,
    // Retained only for direct synthetic/demo Response constructors.
    fixture_home_activity: crate::read_cache::ReadCache<(SteamId,String),HomeActivityAnswer,8>,
    /// Pages of the community-wide feed by [`crate::feed::ExploreQuery::key`].
    pub explore: crate::read_cache::ReadCache<String, Result<crate::feed::Feed, String>, 64>,
}

impl Cache {
    pub fn membership_epoch(&self) -> u64 { self.membership_scope.0 }

    pub fn membership_ticket(&self, target: MembershipTarget, list: MembershipList) -> Option<MembershipTicket> {
        target.is_valid().then(|| MembershipTicket {
            target, list, scope: self.membership_scope, request: membership_serial(),
        })
    }

    pub fn membership_receipt(&self, ticket: &MembershipTicket) -> Option<&Result<bool, String>> {
        if ticket.scope != self.membership_scope { return None; }
        self.membership_receipts.get(ticket)
    }

    pub fn activity_language(&self) -> Option<String> {
        self.activity_target_language
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .or_else(|| self.activity_language.clone())
    }

    /// Bind the active Steam language for [`Self::activity`] through `&self`
    /// (used by UI readers that hold `&State`). Any cached pages from a
    /// different language are immediately hidden from [`Self::activity_page`]
    /// and evicted on the next apply, while late responses for other languages
    /// are rejected.
    pub fn bind_activity_language(&self, language: &str) {
        if language.is_empty() { return; }
        let mut target = self.activity_target_language.lock().unwrap_or_else(|p| p.into_inner());
        if target.as_deref() != Some(language) {
            *target = Some(language.to_owned());
        }
    }

    /// Bind the active Steam language for [`Self::activity`] and immediately
    /// clear any cached pages belonging to a different (or unscoped) language.
    pub fn set_activity_language(&mut self, language: &str) {
        if language.is_empty() { return; }
        self.bind_activity_language(language);
        if self.activity_language.as_deref() != Some(language) {
            self.activity.clear();
            self.activity_language = Some(language.to_owned());
        }
    }

    /// Read a cached activity page only if it belongs to `language` (or if the
    /// cache is still in unscoped legacy/demo mode with no language bound).
    pub fn activity_page(&self, start: u64, language: &str) -> Option<&Result<crate::feed::Feed, String>> {
        if language.is_empty() { return None; }
        let target = self.activity_target_language.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if target.as_deref().is_some_and(|t| t != language) {
            return None;
        }
        match self.activity_language.as_deref() {
            Some(cached) if cached == language => self.activity.get(&start),
            Some(_) => None,
            None if target.is_none() => self.activity.get(&start),
            None => None,
        }
    }

    // Historical community pages are a backwards chain, not an arbitrary
    // set of timestamp buckets. Only the current head's reachable cursors
    // may populate/prolong history. No timestamp is used as a post identity.
    fn activity_chain(&self) -> std::collections::HashSet<u64> {
        let mut chain = std::collections::HashSet::new();
        let mut start = 0u64;
        // Same bound as the actual ReadCache; malformed/cyclic or unknown
        // cursor terminates and cannot cause an optimistic history read.
        for _ in 0..64 {
            if !chain.insert(start) { break; }
            let Some(Ok(feed)) = self.activity.get(&start) else { break; };
            let next = feed.next;
            if next == 0 || (start != 0 && next >= start) { break; }
            start = next;
        }
        chain
    }

    fn apply_activity_page_scoped(
        &mut self,
        start: u64,
        language: Option<&str>,
        result: &Result<crate::feed::Feed, String>,
    ) {
        let target = self.activity_target_language.lock().unwrap_or_else(|p| p.into_inner()).clone();
        match (language, target.as_deref()) {
            (Some(lang), Some(active)) => {
                if lang.is_empty() || lang != active {
                    if self.activity_language.as_deref() != Some(active) {
                        self.activity.clear();
                        self.activity_language = Some(active.to_owned());
                    }
                    return;
                }
                if self.activity_language.as_deref() != Some(lang) {
                    self.activity.clear();
                    self.activity_language = Some(lang.to_owned());
                }
            }
            (Some(lang), None) => {
                if lang.is_empty() { return; }
                if self.activity_language.as_deref() != Some(lang) {
                    if start != 0 {
                        return;
                    }
                    self.activity.clear();
                    self.activity_language = Some(lang.to_owned());
                }
            }
            (None, Some(active)) => {
                if self.activity_language.as_deref() != Some(active) {
                    self.activity.clear();
                    self.activity_language = Some(active.to_owned());
                }
                return;
            }
            (None, None) => {
                if self.activity_language.is_some() {
                    return;
                }
            }
        }
        self.apply_activity_page(start, result);
    }

    fn apply_activity_page(&mut self, start: u64, result: &Result<crate::feed::Feed, String>) {
        // A late historical response belonging to an evicted/changed head
        // path must not appear in the current feed (or the other read-only
        // consumer that iterates cached announcements). The actor already
        // rejects retired login events; do not manufacture a request ticket
        // for the legacy Activity API which has none.
        if start != 0 && !self.activity_chain().contains(&start) { return; }
        self.activity.insert(start, result.clone());
        let reachable = self.activity_chain();
        self.activity.retain(|cursor, _| reachable.contains(cursor));
    }

    pub fn home_activity(&self, owner: SteamId, language: &str) -> Option<&Result<crate::feed::Feed,String>> {
        let now=Instant::now();
        if self.home_activity.authority.is_some(){return self.home_activity.read(owner,language,now);}
        self.fixture_home_activity.get(&(owner,language.to_owned()))
            .filter(|a|a.remaining(now).is_some()).map(|a|&a.result)
    }
    pub fn home_status_snapshot(&self,owner:SteamId,login:u64,language:&str,
        target:&crate::feed::FriendStatusThread,attempt:u64)->Option<HomeStatusSnapshot>{
        self.home_activity.status_snapshot(owner,login,language,target,attempt,Instant::now())
    }
    /// Consume only an exact, currently admitted reader's negative receipt.
    /// This is local projection retirement; never sends a CM mutation.
    pub fn retire_home_status(&mut self,source:&HomeStatusSnapshot,receipt:&crate::feed::FriendThreadReceipt,
        target:&crate::feed::FriendStatusThread,attempt:u64)->bool{
        self.home_activity.retire_status(source,receipt,target,attempt,Instant::now())
    }
    pub fn begin_home_activity(&mut self,owner:u64,login:u64,language:&str,explicit:bool)->Option<Request>{
        self.home_activity.begin(owner,login,language,explicit,Instant::now()).map(Request::ScopedHomeActivity)
    }
    #[cfg(test)]
    pub(crate) fn begin_home_activity_fixture_at(&mut self,owner:u64,login:u64,language:&str,now:Instant)->Option<Request>{
        self.home_activity.begin(owner,login,language,true,now).map(Request::ScopedHomeActivity)
    }
    pub fn home_activity_wake(&self,owner:u64,language:&str)->Option<Duration>{
        self.home_activity.wake(owner,language,Instant::now())
    }
    pub(crate) fn activate_home_activity(&mut self,owner:SteamId,login:u64,online:bool){
        self.retire_home_activity();
        self.home_activity.activate(owner,login,online);
    }
    pub(crate) fn home_activity_online(&mut self,owner:SteamId,login:u64){
        self.home_activity.online(owner,login);
    }
    pub(crate) fn invalidate_home_activity(&mut self){
        self.home_activity.invalidate();
        for (_,answer) in self.fixture_home_activity.iter(){answer.revoke();}
        self.fixture_home_activity.clear();
    }
    pub(crate) fn retire_home_activity(&mut self){
        self.invalidate_home_activity();
        self.home_activity.retire();
    }

    pub fn news_scope(&self) -> u64 {
        self.scoped_news.lock().unwrap_or_else(|p| p.into_inner()).scope
    }
    /// The app-wide community event owner retires this book even for a same-account login.
    pub fn retire_news(&self) {
        *self.scoped_news.lock().unwrap_or_else(|p| p.into_inner()) = NewsBook::default();
    }
    pub fn news_read(&self, owner: SteamId, app: AppId, language: &str, count: u32, demo: bool) -> NewsRead {
        if demo { return NewsRead { result: self.news.get(&app).cloned().map(Arc::new), ..Default::default() }; }
        self.scoped_news.lock().unwrap_or_else(|p| p.into_inner())
            .read(&(owner, app, language.to_owned()), count, std::time::Instant::now())
    }
    pub fn request_news(&self, owner: SteamId, app: AppId, language: &str, count: u32, retry: bool) -> Option<Request> {
        self.scoped_news.lock().unwrap_or_else(|p| p.into_inner())
            .begin(owner, app, language, count, retry, std::time::Instant::now()).map(Request::ScopedNews)
    }
    pub fn has_news(&self, owner: SteamId, language: &str, count: u32, demo: bool) -> bool {
        if demo { return self.news.values().any(Result::is_ok); }
        self.scoped_news.lock().unwrap_or_else(|p| p.into_inner()).slots.iter()
            .any(|((who, _, lang), slot)| *who == owner && lang == language
                && slot.answer.as_ref().is_some_and(|a| a.ticket.count >= count && a.result.is_ok()))
    }

    /// Independent public schema request, admitted under the existing live
    /// auth/launch epoch. The caller still owns the exact tab visit.
    pub fn begin_global_achievements(&self, scope: GlobalAchievementsScope) -> Option<GlobalAchievementsTicket> {
        if scope.app == 0 || scope.login == 0 || scope.visit == 0
            || scope.language.is_empty() || scope.language.len() > 48
            || !scope.language.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || !self.home_activity.matches(scope.owner, scope.epoch)
        {
            return None;
        }
        let session = self.home_activity.authority.as_ref()?.live.clone();
        Some(GlobalAchievementsTicket(Arc::new(GlobalAchievementsAttempt {
            scope, issued: Instant::now(), session,
            live: AtomicBool::new(true), claimed: AtomicBool::new(false),
            answer: std::sync::Mutex::new(None),
        })))
    }

    pub fn reader(&self, ticket: &ReaderTicket) -> Option<&Result<ReaderPage, String>> {
        self.reader.get(ticket)
    }

    pub fn apply(&mut self, r: &Response) {
        match r {
            // Scoped results are consumed by the exact native page visit, never
            // by the legacy shared item cache (which is keyed only by file ID).
            Response::WorkshopItem { .. } => {}
            Response::Item { file_id, result, .. } => {
                self.items.insert(*file_id, result.clone());
            }
            Response::Files { key, result } => {
                self.files.insert(key.clone(), result.clone());
            }
            Response::UserFileGames { steam_id, kind, result, .. } => {
                self.user_file_games.insert((*steam_id, *kind), result.clone());
            }
            Response::Guide { file_id, result, .. } => {
                self.guides.insert(*file_id, result.clone());
            }
            Response::FileComments { file_id, result } => {
                self.comments.insert(*file_id, result.clone());
            }
            Response::Reader { ticket, result } => {
                // One terminal result per exact request. Other attempts can arrive in any order.
                if !self.reader.contains_key(ticket) {
                    self.reader.insert(ticket.clone(), result.clone());
                }
            }
            Response::Topics { key, result } => {
                self.topics.insert(key.clone(), result.clone());
            }
            Response::Thread { key, result } => {
                self.threads.insert(key.clone(), result.clone());
            }
            Response::News { app_id, result } => {
                self.news.insert(*app_id, result.clone());
            }
            Response::ScopedNews { ticket, result } => {
                self.scoped_news.lock().unwrap_or_else(|p| p.into_inner())
                    .complete(ticket, result, std::time::Instant::now());
            }
            Response::GlobalAchievementsRead => {}
            Response::Achievements { steam_id, app_id, language, result } => {
                self.achievements.get_or_default((*steam_id, *app_id)).complete(language, result);
            }
            Response::Voted { file_id, up, result: Ok(()) } => {
                if let Some(Ok(item)) = self.items.get_mut(file_id) {
                    // Move our vote over in the counts.
                    match item.my_vote {
                        Some(true) => item.entry.votes_up = item.entry.votes_up.saturating_sub(1),
                        Some(false) => item.entry.votes_down = item.entry.votes_down.saturating_sub(1),
                        None => {}
                    }
                    if *up {
                        item.entry.votes_up += 1;
                    } else {
                        item.entry.votes_down += 1;
                    }
                    item.my_vote = Some(*up);
                }
            }
            Response::Favorited { file_id, add, result: Ok(()) } => {
                self.favorites.insert(*file_id, *add);
            }
            Response::FileMembership { ticket, result } => {
                if ticket.scope == self.membership_scope && !self.membership_receipts.contains_key(ticket) {
                    self.membership_receipts.insert(*ticket, result.clone());
                }
            }
            Response::Activity { start, result } => {
                self.apply_activity_page_scoped(*start, None, result);
            }
            Response::ScopedActivity { start, language, result } => {
                self.apply_activity_page_scoped(*start, Some(language.as_str()), result);
            }
            Response::HomeActivity { owner, language, result } => {
                // Compatibility for direct synthetic/demo cache population;
                // State does not admit an unscoped network response.
                if self.home_activity.authority.is_none(){
                    self.fixture_home_activity.insert((*owner,language.clone()),HomeActivityAnswer::new(result.clone(),Instant::now()));
                }
            }
            Response::ScopedHomeActivity { ticket, result } => {
                self.home_activity.complete(ticket,result,Instant::now());
            }
            Response::Explore { key, result } => {
                self.explore.insert(key.clone(), result.clone());
            }
            Response::StatusPosted { result } => {
                // The feed changed: read it again.
                if result.is_ok() {
                    self.activity.clear();
                    self.invalidate_home_activity();
                }
            }
            Response::Voted { .. } | Response::Favorited { .. } => {}
        }
    }
}

/// Steam's ELanguage number for a language name (`english`, `russian`).
pub fn language_id(name: &str) -> i32 {
    match name {
        "german" => 1,
        "french" => 2,
        "italian" => 3,
        "koreana" => 4,
        "spanish" => 5,
        "schinese" => 6,
        "tchinese" => 7,
        "russian" => 8,
        "japanese" => 10,
        "portuguese" => 11,
        "polish" => 14,
        "ukrainian" => 22,
        _ => 0,
    }
}

/// Items per page of someone's files.
pub const USER_PAGE: u32 = 30;

const PERSONA_FLAGS: u32 = 1 | 2 | 16 | 64 | 256 | 4096;

/// Ask Steam for names and avatars (they arrive as persona updates).
fn want_personas(conn: &Connection, ids: Vec<SteamId>) {
    let mut ids: Vec<SteamId> = ids.into_iter().filter(|i| *i > BASE_ID).collect();
    ids.sort_unstable();
    ids.dedup();
    if !ids.is_empty() {
        let _ = conn.send(net::emsg::CLIENT_REQUEST_FRIEND_DATA, &CMsgClientRequestFriendData { persona_state_requested: Some(PERSONA_FLAGS), friends: ids });
    }
}

fn guide_url(file_id: u64, language: &str) -> String {
    let mut url = reqwest::Url::parse(&format!("{COMMUNITY}/sharedfiles/filedetails/")).expect("static Steam URL");
    url.query_pairs_mut()
        .append_pair("id", &file_id.to_string())
        .append_pair("l", language);
    url.into()
}

fn topics_url(app_id: AppId, forum: &str, page: u32, language: &str) -> Result<String, String> {
    let path = if forum.is_empty() { "discussions/" } else { forum };
    if path.starts_with('/') || path.contains('?') || path.contains('#') || path.contains("://") || path.contains('\\') {
        return Err("not a forum".to_string());
    }
    let mut url = crate::market::validate_steam_url(&format!("{COMMUNITY}/app/{app_id}/{path}"), "steamcommunity.com")
        .map_err(|_| "not a forum".to_string())?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("not a forum".to_string());
    }
    url.query_pairs_mut()
        .append_pair("fp", &page.max(1).to_string())
        .append_pair("l", language);
    Ok(url.into())
}

fn thread_url(url: &str, page: u32, language: &str) -> Result<String, String> {
    let mut parsed = crate::market::validate_steam_url(url, "steamcommunity.com")
        .map_err(|_| "not a Steam discussion".to_string())?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("not a Steam discussion".to_string());
    }
    parsed
        .query_pairs_mut()
        .append_pair("ctp", &page.max(1).to_string())
        .append_pair("l", language);
    Ok(parsed.into())
}

/// Run one request; called by the session with the signed-in web session.
pub(crate) async fn handle(conn: Connection, me: SteamId, web: Result<Arc<Web>, String>, req: Request, sink: Sink) {
    let anon = Arc::new(Web::anonymous());
    let web_or_anon = web.clone().unwrap_or(anon);
    let out = |r: Response| sink(Event::Hub(r));
    match req {
        Request::WorkshopItem { ticket } => {
            let result = if ticket.valid_for(me) {
                item_with_scope(&conn, me, ticket.file_id, &ticket.language, Some(&ticket))
                    .await
                    .map_err(|(reason, _)| reason)
            } else {
                Err(WorkshopItemFailure::Rejected)
            };
            if let Ok(i) = &result {
                let mut ids = vec![i.entry.creator];
                ids.extend(i.required.iter().filter(|r| r.app_id == ticket.app_id && !r.mature && !r.spoiler)
                    .map(|r| r.creator));
                want_personas(&conn, ids);
            }
            out(Response::WorkshopItem { ticket, result });
        }
        Request::Item { file_id, language } => {
            let result = item(&conn, me, file_id, &language).await;
            if let Ok(i) = &result {
                let mut ids = vec![i.entry.creator];
                ids.extend(i.required.iter().map(|r| r.creator));
                want_personas(&conn, ids);
            }
            out(Response::Item { file_id, result, language });
        }
        Request::Files(q) => {
            let key = q.key();
            let result = files(&conn, &q).await;
            if let Ok(p) = &result {
                want_personas(&conn, p.items.iter().map(|i| i.creator).collect());
            }
            out(Response::Files { key, result });
        }
        Request::UserFileGames { steam_id, kind, language } => {
            let result = crate::market::page(&web_or_anon, &user_files_url(steam_id, kind, &language)).await.map(|b| parse_user_file_games(&b));
            out(Response::UserFileGames { steam_id, kind, result, language });
        }
        Request::UserFiles { steam_id, kind, filter, page, language } => {
            let key = localized_user_files_key(steam_id, kind, filter, page, &language);
            let req = CPublishedFileGetUserFilesRequest {
                steamid: Some(steam_id),
                appid: Some(filter.app_id),
                page: Some(page.max(1)),
                numperpage: Some(USER_PAGE),
                r#type: Some(if filter.favorites { "myfavorites" } else { "myfiles" }.into()),
                sortmethod: Some(filter.sort.method().into()),
                filetype: Some(kind.matching()),
                language: Some(language_id(&language)),
                excluded_content_descriptors: MATURE.to_vec(),
                return_vote_data: Some(true),
                return_tags: Some(true),
                return_previews: Some(true),
                return_short_description: Some(true),
                ..Default::default()
            };
            let result = match conn.call::<_, CPublishedFileGetUserFilesResponse>("PublishedFile.GetUserFiles#1", &req).await {
                Ok(r) => Ok(FilePage { total: r.total() as u64, items: r.publishedfiledetails.iter().filter(|d| d.result() == 1).map(entry).filter(|e| !e.mature).collect() }),
                Err(net::Error::EResult(code, _)) if code == net::eresult::ACCESS_DENIED => Err("private".to_string()),
                Err(e) => Err(e.to_string()),
            };
            out(Response::Files { key, result });
        }
        Request::Guide { file_id, language } => {
            let url = guide_url(file_id, &language);
            let result = crate::market::page(&web_or_anon, &url).await.and_then(|b| parse_guide(&b));
            out(Response::Guide { file_id, result, language });
        }
        Request::FileComments { file_id, creator, start } => {
            let result = file_comments(&web_or_anon, file_id, creator, start, None).await;
            out(Response::FileComments { file_id, result });
        }
        Request::Reader(ticket) => {
            let result = if ticket.owner != me || ticket.owner == 0 || ticket.login_generation == 0
                || ticket.attempt == 0 || ticket.app == 0 || ticket.language.is_empty()
            {
                Err("The community reader session changed.".into())
            } else {
                read_reader_page(&conn, &web_or_anon, &ticket).await
            };
            out(Response::Reader { ticket, result });
        }
        Request::Topics { app_id, forum, page, language } => {
            let key = topics_key(app_id, &forum, page);
            let result = match topics_url(app_id, &forum, page, &language) {
                Ok(url) => crate::market::page(&web_or_anon, &url).await.and_then(|b| parse_topics(&b, app_id)),
                Err(e) => Err(e),
            };
            out(Response::Topics { key, result });
        }
        Request::Thread { url, page, language } => {
            let key = thread_key(&url, page);
            let result = match thread_url(&url, page, &language) {
                Ok(full) => crate::market::page(&web_or_anon, &full).await.and_then(|b| parse_thread(&b)),
                Err(e) => Err(e),
            };
            out(Response::Thread { key, result });
        }
        Request::News { app_id, count } => {
            out(Response::News { app_id, result: news(app_id, count, &crate::detail_social::active_language()).await.map_err(|e| e.message) });
        }
        Request::ScopedNews(ticket) => {
            let alive = || !conn.is_closed() && conn.steam_id() == me && ticket.owner == me && ticket.valid();
            let result = if !alive() {
                Err(NewsFailure::ordinary("The community news session changed."))
            } else {
                let result = tokio::time::timeout(std::time::Duration::from_secs(12),
                    news(ticket.app, ticket.count, &ticket.language)).await
                    .unwrap_or_else(|_| Err(NewsFailure::ordinary("News request timed out.")));
                if alive() { result } else { Err(NewsFailure::ordinary("The community news session changed.")) }
            };
            out(Response::ScopedNews { ticket, result });
        }
        Request::GlobalAchievements(ticket) => {
            if conn.is_closed() || conn.steam_id() != me {
                return;
            }
            let Some(remaining) = ticket.claim(me, Instant::now()) else { return; };
            let scope = &ticket.0.scope;
            if !ticket.live() || conn.is_closed() || conn.steam_id() != me {
                return;
            }
            let response: Result<Result<CPlayerGetGameAchievementsResponse, _>, _> =
                tokio::time::timeout(remaining, conn.call("Player.GetGameAchievements#1",
                    &CPlayerGetGameAchievementsRequest {
                        appid: Some(scope.app), language: Some(scope.language.clone()), hash_only: Some(false),
                    })).await;
            // Only this exact RPC and original authenticated connection can
            // complete the read. No private query and no web fallback.
            if !conn.is_closed() && conn.steam_id() == me && ticket.live() {
                let result = match response {
                    Ok(Ok(schema)) => public_global_achievements(scope.app, schema),
                    Ok(Err(_)) => Err(GlobalAchievementsFailure::Unavailable),
                    Err(_) => Err(GlobalAchievementsFailure::TimedOut),
                };
                if ticket.publish(result, Instant::now()) {
                    out(Response::GlobalAchievementsRead);
                }
            }
        }
        // Comparison reads require the authenticated actor's ordered sink.
        // Never run them through an unstamped generic web request.
        Request::Achievements { .. } => {}
        Request::Vote { file_id, up } => {
            let r: Result<CPublishedFileVoteResponse, _> = conn.call("PublishedFile.Vote#1", &CPublishedFileVoteRequest { publishedfileid: Some(file_id), vote_up: Some(up) }).await;
            out(Response::Voted { file_id, up, result: r.map(|_| ()).map_err(|e| e.to_string()) });
        }
        Request::Favorite { app_id, file_id, add } => {
            let result = match web {
                Ok(w) => favorite(&w, app_id, file_id, add).await,
                Err(e) => Err(e),
            };
            out(Response::Favorited { file_id, add, result });
        }
        Request::FileMembership { ticket, set_favorite } => {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(8),
                scoped_membership(&conn, me, web.as_ref().ok().map(Arc::as_ref), ticket, set_favorite),
            ).await.unwrap_or_else(|_| Err("The membership check timed out.".into()));
            out(Response::FileMembership { ticket, result });
        }
        Request::Activity { start, language } => {
            let result = match web {
                Ok(w) => crate::feed::activity(&w, me, start, &language).await,
                Err(e) => Err(e),
            };
            if let Ok(f) = &result {
                want_personas(&conn, f.posts.iter().map(|p| p.author).collect());
            }
            out(Response::ScopedActivity { start, language, result });
        }
        Request::HomeActivity { .. } => {
            // Legacy constructors remain source-compatible, but an unscoped
            // live request has no authenticated Home read lifetime.
        }
        Request::ScopedHomeActivity(ticket) => {
            // The owner must match this authenticated web session, and a
            // queued or retired login/language ticket cannot start a read.
            let Some(wait)=ticket.claim(me,Instant::now()) else{return;};
            let result=match web {
                Ok(w)=>tokio::time::timeout(wait,crate::feed::activity(&w,me,0,&ticket.language)).await
                    .unwrap_or_else(|_|Err("The friends activity read timed out.".into())),
                Err(e)=>Err(e),
            };
            if ticket.remaining(Instant::now()).is_some(){
                out(Response::ScopedHomeActivity{ticket,result});
            }
        }
        Request::Explore(q) => {
            let key = q.key();
            let mut result = crate::feed::explore(&web_or_anon, &q).await;
            // Ask Steam about the shared files: the page leaves most authors
            // out, and only its label (in the reader's language) tells a
            // screenshot from artwork.
            if let Ok(f) = &mut result {
                let ids: Vec<u64> = f.posts.iter().filter(|p| p.file_id != 0).map(|p| p.file_id).collect();
                if !ids.is_empty() {
                    if let Ok(found) = details(&conn, ids, &q.language, false).await {
                        for d in found.iter().filter(|d| d.result() == 1) {
                            for p in f.posts.iter_mut().filter(|p| p.file_id == d.publishedfileid()) {
                                crate::feed::fill_from_details(p, d.creator(), d.file_type(), d.title(), d.time_created() as u64);
                            }
                        }
                    }
                }
                want_personas(&conn, f.posts.iter().map(|p| p.author).collect());
            }
            out(Response::Explore { key, result });
        }
        Request::PostStatus { text, app_id } => {
            let result = match web {
                Ok(w) => crate::feed::post_status(&w, me, &text, app_id).await,
                Err(e) => Err(e),
            };
            out(Response::StatusPosted { result });
        }
    }
}

fn valid_http_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.chars().any(|c| c.is_control()) {
        return None;
    }
    let rest = if s.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
        &s[8..]
    } else if s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://")) {
        &s[7..]
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('\\') {
        return None;
    }
    let parsed = reqwest::Url::parse(s).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none_or(|h| h.is_empty()) {
        return None;
    }
    Some(s.to_string())
}

fn valid_youtube_id(raw: &str) -> Option<String> {
    let id = raw.trim();
    (!id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then(|| id.to_string())
}

fn entry(d: &PublishedFileDetails) -> FileEntry {
    let votes = d.vote_data.as_ref();
    let youtube = valid_youtube_id(d.youtubevideoid());
    FileEntry {
        id: d.publishedfileid(),
        app_id: d.consumer_appid(),
        title: d.title().to_string(),
        preview: valid_http_url(d.preview_url()),
        image: valid_http_url(d.image_url()).or_else(|| (d.file_type() == 5).then(|| valid_http_url(d.file_url())).flatten()),
        youtube,
        description: d.short_description().to_string(),
        creator: d.creator(),
        size: d.file_size(),
        subscriptions: d.subscriptions() as u64,
        favorited: d.favorited() as u64,
        views: d.views() as u64,
        created: d.time_created() as u64,
        updated: d.time_updated() as u64,
        votes_up: votes.map(|v| v.votes_up()).unwrap_or(0),
        votes_down: votes.map(|v| v.votes_down()).unwrap_or(0),
        score: votes.map(|v| v.score()).unwrap_or(0.0),
        comments: d.num_comments_public().max(0) as u32,
        tags: d.tags.iter().filter(|t| !t.adminonly()).map(|t| if t.display_name().is_empty() { t.tag() } else { t.display_name() }.to_string()).filter(|t| !t.is_empty()).collect(),
        mature: d.maybe_inappropriate_sex() || d.content_descriptorids.iter().any(|c| MATURE.contains(c)),
        spoiler: d.spoiler_tag(),
    }
}

async fn files(conn: &Connection, q: &FileQuery) -> Result<FilePage, String> {
    let search = q.search.trim();
    let req = CPublishedFileQueryFilesRequest {
        query_type: Some(if search.is_empty() { q.sort } else { 12 }),
        page: Some(q.page.max(1)),
        numperpage: Some(q.per_page.clamp(1, 100)),
        creator_appid: (q.kind == FileKind::Items).then_some(q.app_id),
        appid: Some(q.app_id),
        filetype: Some(q.kind.matching()),
        search_text: Some(search.to_string()).filter(|s| !s.is_empty()),
        days: Some(q.days).filter(|d| *d > 0),
        include_recent_votes_only: Some(q.sort == 3 && q.days > 0),
        requiredtags: q.tags.clone(),
        match_all_tags: Some(true),
        excluded_content_descriptors: if q.mature { vec![] } else { MATURE.to_vec() },
        language: Some(language_id(&q.language)),
        return_previews: Some(true),
        return_short_description: Some(true),
        return_vote_data: Some(true),
        return_tags: Some(true),
        return_details: Some(true),
        ..Default::default()
    };
    let r: CPublishedFileQueryFilesResponse = conn.call("PublishedFile.QueryFiles#1", &req).await.map_err(|e| e.to_string())?;
    let items = r.publishedfiledetails.iter().filter(|d| d.result() == 1 || d.result == None).map(entry).filter(|e| q.mature || !e.mature).collect();
    Ok(FilePage { total: r.total() as u64, items })
}

/// Same approved HTTPS image origins as the read-only native reader.
/// Reject unknown origin, userinfo, nonstandard ports, fragment and URL
/// ambiguities before any image loader ever sees the URL.
pub fn public_media_url(raw: &str) -> Option<String> {
    if raw.contains('\\') || raw.chars().any(char::is_control) { return None; }
    let clean = valid_http_url(raw)?;
    if clean.get(8..)?.split(['/', '?', '#']).next()?.contains('@') { return None; }
    let url = reqwest::Url::parse(&clean).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
        || url.port().is_some() || url.fragment().is_some()
        || !matches!(url.host_str(), Some("avatars.steamstatic.com" | "avatars.akamai.steamstatic.com"
            | "cdn.akamai.steamstatic.com" | "clan.akamai.steamstatic.com" | "shared.akamai.steamstatic.com"
            | "shared.fastly.steamstatic.com" | "shared.cloudflare.steamstatic.com"
            | "steamuserimages-a.akamaihd.net" | "images.steamusercontent.com"))
    {
        return None;
    }
    Some(url.to_string())
}

fn public_media_type(kind: FileKind) -> Option<u32> {
    match kind {
        FileKind::Screenshots => Some(5),
        FileKind::Art => Some(3),
        _ => None,
    }
}

fn public_media_entry(app: AppId, kind: FileKind, d: &PublishedFileDetails) -> Option<PublicMediaEntry> {
    // An omitted result is legal on QueryFiles' successful envelope, but
    // public visibility, app and exact file type must be explicitly present.
    if app == 0 || d.consumer_appid != Some(app) || d.visibility != Some(0)
        || d.file_type != Some(public_media_type(kind)?)
        || d.result.is_some_and(|r| r != 1) || d.publishedfileid() == 0
        || d.creator() == 0 || d.banned() || d.maybe_inappropriate_sex()
        || d.maybe_inappropriate_violence() || d.spoiler_tag()
        || !d.content_descriptorids.is_empty()
    {
        return None;
    }
    let preview = public_media_url(d.preview_url());
    let image = public_media_url(d.image_url())
        .or_else(|| (kind == FileKind::Screenshots).then(|| public_media_url(d.file_url())).flatten())
        .or_else(|| preview.clone())?;
    let preview = preview.unwrap_or_else(|| image.clone());
    Some(PublicMediaEntry {
        id: d.publishedfileid(), app, kind,
        title: d.title().chars().filter(|c| !c.is_control()).take(180).collect(),
        preview, image,
    })
}

fn public_media_page(
    app: AppId, kind: FileKind, page: u32, response: CPublishedFileQueryFilesResponse,
) -> Result<PublicMediaPage, String> {
    if app == 0 || public_media_type(kind).is_none() || !(1..=PUBLIC_MEDIA_MAX_PAGE).contains(&page) {
        return Err("Not available in the read-only community reader.".into());
    }
    let total = response.total.ok_or_else(|| "Steam didn't send a community content count.".to_string())?;
    let offset = (page - 1).saturating_mul(PUBLIC_MEDIA_PAGE_SIZE);
    let expected = total.saturating_sub(offset).min(PUBLIC_MEDIA_PAGE_SIZE) as usize;
    let raw_count = response.publishedfiledetails.len();
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    // Do not present inconsistent or extra unrequested records as a valid page.
    if raw_count <= expected {
        for row in &response.publishedfiledetails {
            if let Some(e) = public_media_entry(app, kind, row)
                && seen.insert(e.id)
            {
                items.push(e);
            }
        }
    }
    let incomplete = raw_count != expected || items.len() != expected;
    Ok(PublicMediaPage { kind, page, total, items, incomplete })
}

async fn public_media(conn: &Connection, ticket: &ReaderTicket, kind: FileKind, page: u32) -> Result<PublicMediaPage, String> {
    if public_media_type(kind).is_none() || !(1..=PUBLIC_MEDIA_MAX_PAGE).contains(&page) {
        return Err("Not available in the read-only community reader.".into());
    }
    // No profile query, adult override, arbitrary filters, external link or
    // write. The authenticated connection's existing community access applies.
    let req = CPublishedFileQueryFilesRequest {
        query_type: Some(1), page: Some(page), numperpage: Some(PUBLIC_MEDIA_PAGE_SIZE),
        appid: Some(ticket.app), filetype: Some(kind.matching()),
        language: Some(language_id(&ticket.language)),
        excluded_content_descriptors: vec![1, 2, 3, 4, 5],
        return_previews: Some(true), return_details: Some(true),
        ..Default::default()
    };
    let response = conn.call::<_, CPublishedFileQueryFilesResponse>("PublishedFile.QueryFiles#1", &req).await
        .map_err(|e| match e {
            net::Error::EResult(code, _) if code == net::eresult::ACCESS_DENIED =>
                "Community content access was denied.".to_string(),
            _ => "Could not load community content.".to_string(),
        })?;
    public_media_page(ticket.app, kind, page, response)
}

async fn details(conn: &Connection, ids: Vec<u64>, language: &str, full: bool) -> Result<Vec<PublishedFileDetails>, net::Error> {
    let req = CPublishedFileGetDetailsRequest {
        publishedfileids: ids,
        includetags: Some(true),
        includeadditionalpreviews: Some(full),
        includechildren: Some(full),
        includevotes: Some(true),
        short_description: Some(!full),
        language: Some(language_id(language)),
        ..Default::default()
    };
    let r: CPublishedFileGetDetailsResponse = conn.call("PublishedFile.GetDetails#1", &req).await?;
    Ok(r.publishedfiledetails)
}

fn workshop_child_ids(parent: &PublishedFileDetails) -> (Vec<u64>, bool) {
    let mut incomplete = parent.num_children.is_some_and(|n| n as usize != parent.children.len());
    let mut children: Vec<_> = parent.children.iter().filter(|c| c.file_type() == 0).collect();
    children.sort_by_key(|c| c.sortorder());
    let mut ids = Vec::new();
    for child in children {
        let id = child.publishedfileid();
        if id == 0 || id == parent.publishedfileid() {
            incomplete = true;
        } else if !ids.contains(&id) {
            if ids.len() == crate::workshop::MAX_DEPENDENCY_ITEMS {
                incomplete = true;
                break;
            }
            ids.push(id);
        }
    }
    (ids, incomplete)
}

enum WorkshopChildReply<'a> {
    Returned(&'a [PublishedFileDetails]),
    Unavailable,
    Denied,
}

fn workshop_child_snapshot(
    app: AppId, ids: &[u64], incomplete: bool, reply: WorkshopChildReply<'_>,
) -> (Vec<FileEntry>, WorkshopDependencies) {
    let mut coverage = WorkshopDependencies { incomplete, ..Default::default() };
    let mut required = Vec::new();
    let rows = match reply {
        WorkshopChildReply::Returned(rows) => rows,
        // Transient lookup failure is not evidence of a removed relation.
        WorkshopChildReply::Unavailable => {
            coverage.incomplete |= !ids.is_empty();
            coverage.order.extend_from_slice(ids);
            coverage.unresolved.extend_from_slice(ids);
            return (required, coverage);
        }
        // Explicit service denial grants no authority to reuse child content.
        WorkshopChildReply::Denied => {
            coverage.incomplete |= !ids.is_empty();
            return (required, coverage);
        }
    };

    for &id in ids {
        let mut matches = rows.iter().filter(|row| row.publishedfileid() == id);
        // A restricted duplicate wins over any visible copy. Do not hand its
        // metadata to the caller or request the creator's persona.
        if matches.clone().any(|row| row.result() == 15 || (row.consumer_appid() == app
            && (row.banned() || row.maybe_inappropriate_sex() || row.spoiler_tag()
                || row.content_descriptorids.iter().any(|c| MATURE.contains(c)))))
        {
            coverage.hidden.push(id);
            continue;
        }
        match (matches.next(), matches.next()) {
            (Some(row), None) if row.result() == 1 && row.consumer_appid() == app && row.file_type() == 0 => {
                coverage.order.push(id);
                required.push(entry(row));
            }
            (None, None) => {
                coverage.incomplete = true;
                coverage.order.push(id);
                coverage.unresolved.push(id);
            }
            (Some(row), None) if !matches!(row.result(), 1 | 9) => {
                coverage.incomplete = true;
                coverage.order.push(id);
                coverage.unresolved.push(id);
            }
            // Contradictory scope, definite removal, or ambiguous duplicates:
            // do not pick a payload or resurrect an earlier one.
            _ => coverage.incomplete = true,
        }
    }
    (required, coverage)
}

async fn item(conn: &Connection, me: SteamId, file_id: u64, language: &str) -> Result<Item, String> {
    item_with_scope(conn, me, file_id, language, None).await.map_err(|(_, error)| error)
}

const WORKSHOP_CHANGE_HISTORY_LIMIT: u32 = 10;

fn workshop_change_history_request(ticket: &WorkshopItemTicket) -> CPublishedFileGetChangeHistoryRequest {
    CPublishedFileGetChangeHistoryRequest {
        publishedfileid: Some(ticket.file_id),
        total_only: Some(false),
        startindex: Some(0),
        count: Some(WORKSHOP_CHANGE_HISTORY_LIMIT),
        language: Some(language_id(&ticket.language)),
    }
}

async fn workshop_change_history_within<F>(
    deadline: tokio::time::Instant,
    live: impl Fn() -> bool,
    read: impl FnOnce() -> F,
) -> Option<CPublishedFileGetChangeHistoryResponse>
where
    F: std::future::Future<Output = Option<CPublishedFileGetChangeHistoryResponse>>,
{
    if !live() || tokio::time::Instant::now() >= deadline {
        return None;
    }
    tokio::time::timeout_at(deadline, read()).await.ok().flatten()
        .filter(|_| live() && tokio::time::Instant::now() < deadline)
}

fn apply_workshop_change_history(it: &mut Item, history: Option<CPublishedFileGetChangeHistoryResponse>) {
    if let Some(history) = history {
        it.change_total = history.total();
        it.change_notes = history.changes.into_iter().take(WORKSHOP_CHANGE_HISTORY_LIMIT as usize)
            .map(|note| ChangeNote { time: note.timestamp() as u64, text: note.change_description.unwrap_or_default() })
            .collect();
    }
}

async fn item_with_scope(
    conn: &Connection, me: SteamId, file_id: u64, language: &str, workshop_ticket: Option<&WorkshopItemTicket>,
) -> Result<Item, (WorkshopItemFailure, String)> {
    let workshop_app = workshop_ticket.map(|ticket| ticket.app_id);
    let deadline = workshop_app.map(|_| tokio::time::Instant::now() + WORKSHOP_ITEM_READ_TIMEOUT);
    let parent = details(conn, vec![file_id], language, true);
    let parent = if let Some(deadline) = deadline {
        tokio::time::timeout_at(deadline, parent).await
            .map_err(|_| (WorkshopItemFailure::TimedOut, "Workshop item lookup timed out.".to_owned()))?
    } else {
        parent.await
    };
    let d = parent
        .map_err(|e| (WorkshopItemFailure::Unavailable, e.to_string()))?
        .into_iter()
        .next()
        .ok_or_else(|| (WorkshopItemFailure::Missing, "Steam didn't find this item".into()))?;
    if d.result() != 1 {
        return Err(match d.result() {
            9 => (WorkshopItemFailure::Missing, "This item doesn't exist or was removed.".into()),
            15 => (WorkshopItemFailure::Private, "This item is private or friends-only.".into()),
            r => (WorkshopItemFailure::Unavailable, format!("Steam couldn't show this item (error {r})")),
        });
    }
    if let Some(app) = workshop_app
        && (d.publishedfileid() != file_id || d.consumer_appid() != app || d.file_type() != 0)
    {
        return Err((WorkshopItemFailure::Rejected, "Unexpected Workshop item.".into()));
    }
    let mut it = Item {
        entry: entry(&d),
        app_name: d.app_name().to_string(),
        description: d.file_description().to_string(),
        lifetime_subscriptions: d.lifetime_subscriptions() as u64,
        file_type: d.file_type(),
        subscribed: d.time_subscribed() > 0,
        banned: d.banned(),
        ..Default::default()
    };
    if workshop_app.is_some() && (it.banned || it.entry.mature || it.entry.spoiler) {
        return Err((WorkshopItemFailure::Hidden, "Workshop item is not visible.".into()));
    }
    // The main preview first, then the extra pictures and videos.
    let mut previews: Vec<_> = d.previews.clone();
    previews.sort_by_key(|p| p.sortorder());
    if let Some(p) = &it.entry.preview {
        it.previews.push(Preview { url: Some(p.clone()), youtube: None });
    }
    for p in previews {
        let yt = valid_youtube_id(p.youtubevideoid());
        let url = valid_http_url(p.url());
        if yt.is_some() || url.is_some() {
            it.previews.push(Preview { url, youtube: yt });
        }
    }
    if let (Some(ticket), Some(deadline)) = (workshop_ticket, deadline) {
        let (ids, incomplete) = workshop_child_ids(&d);
        let children = async {
            if ids.is_empty() {
                None
            } else {
                Some(tokio::time::timeout_at(deadline, details(conn, ids.clone(), language, false)).await)
            }
        };
        // Keep the authenticated connection, exact validated parent and visit.
        // Optional history competes only for the remaining single detail budget,
        // not a fresh timeout, and cannot turn available detail into a failure.
        let live = || !conn.is_closed() && conn.is_logged_on() && conn.steam_id() == ticket.owner;
        let history = workshop_change_history_within(deadline, &live, || async {
            let req = workshop_change_history_request(ticket);
            conn.call::<_, CPublishedFileGetChangeHistoryResponse>("PublishedFile.GetChangeHistory#1", &req)
                .await.ok()
        });
        let (queried, history) = tokio::join!(children, history);
        let reply = match &queried {
            None => WorkshopChildReply::Returned(&[]),
            Some(Ok(Ok(rows))) => WorkshopChildReply::Returned(rows),
            Some(Ok(Err(net::Error::EResult(code, _)))) if *code == net::eresult::ACCESS_DENIED =>
                WorkshopChildReply::Denied,
            _ => WorkshopChildReply::Unavailable,
        };
        let (required, coverage) = workshop_child_snapshot(ticket.app_id, &ids, incomplete, reply);
        it.required = required;
        it.workshop_dependencies = Some(coverage);
        apply_workshop_change_history(&mut it, history.filter(|_| live()));
        return Ok(it);
    }
    // Legacy generic detail: one more lookup for required item names.
    let mut children: Vec<_> = d.children.iter().filter(|c| c.file_type() == 0).collect();
    children.sort_by_key(|c| c.sortorder());
    let ids: Vec<u64> = children.iter().map(|c| c.publishedfileid()).collect();
    if !ids.is_empty() {
        if let Ok(list) = details(conn, ids.clone(), language, false).await {
            let by_id: HashMap<u64, FileEntry> = list.iter().filter(|c| c.result() == 1).map(|c| (c.publishedfileid(), entry(c))).collect();
            it.required = ids.iter().filter_map(|i| by_id.get(i).cloned()).collect();
        }
    }
    // Change notes (Workshop items only; guides have none).
    if it.file_type == 0 {
        let req = CPublishedFileGetChangeHistoryRequest { publishedfileid: Some(file_id), total_only: Some(false), startindex: Some(0), count: Some(10), language: Some(language_id(language)) };
        if let Ok(r) = conn.call::<_, CPublishedFileGetChangeHistoryResponse>("PublishedFile.GetChangeHistory#1", &req).await {
            it.change_total = r.total();
            it.change_notes = r.changes.iter().map(|c| ChangeNote { time: c.timestamp() as u64, text: c.change_description().to_string() }).collect();
        }
    }
    if me != 0 {
        if let Ok(r) = conn.call::<_, CPublishedFileGetUserVoteSummaryResponse>("PublishedFile.GetUserVoteSummary#1", &CPublishedFileGetUserVoteSummaryRequest { publishedfileids: vec![file_id] }).await {
            if let Some(s) = r.summaries.first() {
                it.my_vote = if s.vote_for() { Some(true) } else if s.vote_against() { Some(false) } else { None };
            }
        }
    }
    Ok(it)
}

fn public_global_achievements(app: AppId, schema: CPlayerGetGameAchievementsResponse) -> GlobalAchievementsResult {
    // The repeated field has no presence bit. An otherwise blank envelope
    // cannot prove there were zero achievements.
    if app == 0 || schema.achievements.len() > 16_384 || schema.groups.len() > 4_096
        || (schema.achievements.is_empty() && schema.schema_version.is_none() && schema.schema_hash.is_none())
    {
        return Err(GlobalAchievementsFailure::Unavailable);
    }
    let mut groups = HashMap::new();
    for group in &schema.groups {
        if let Some(id) = group.groupid.filter(|id| *id != 0) {
            let public = group.ispublic == Some(true) && !group.archived() && !group.developeronly();
            // Repeated group identities have ambiguous visibility.
            groups.entry(id).and_modify(|value| *value = false).or_insert(public);
        }
    }

    let mut rows = Vec::new();
    for a in schema.achievements {
        if a.hidden() || a.archived()
            || a.groupid.is_some_and(|id| id != 0 && groups.get(&id) != Some(&true))
        {
            continue;
        }
        let name = a.localized_name().trim();
        if name.is_empty() || name.len() > 4_096 || a.localized_desc().len() > 16_384 {
            return Err(GlobalAchievementsFailure::Unavailable);
        }
        let icon = a.icon();
        let icon = (!icon.is_empty() && icon.len() <= 128 && !icon.contains("..")
            && icon.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
            .then(|| format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/{app}/{icon}"));
        let percent = a.player_percent_unlocked().trim().parse::<f32>().ok()
            .filter(|n| n.is_finite() && (0.0..=100.0).contains(n));
        rows.push(GlobalAchievement {
            name: name.to_owned(),
            description: a.localized_desc().to_owned(),
            icon,
            percent,
        });
    }
    Ok(Arc::from(rows))
}

pub(crate) async fn load_comparison_achievements(
    conn: Connection, steam_id: SteamId, app_id: AppId, language: String, sink: Sink,
) {
    let result = achievements(&conn, steam_id, app_id, &language).await;
    sink(Event::Hub(Response::Achievements { steam_id, app_id, result, language }));
}

async fn achievements(conn: &Connection, steam_id: SteamId, app_id: AppId, language: &str) -> Result<Vec<model::Achievement>, String> {
    let schema: CPlayerGetGameAchievementsResponse = conn
        .call("Player.GetGameAchievements#1", &CPlayerGetGameAchievementsRequest { appid: Some(app_id), language: Some(language.to_string()), hash_only: Some(false) })
        .await
        .map_err(|e| e.to_string())?;
    let theirs: CPlayerGetUserAchievementsResponse = match conn.call("Player.GetUserAchievements#1", &CPlayerGetUserAchievementsRequest { steamid: Some(steam_id), appid: Some(app_id) }).await {
        Ok(r) => r,
        Err(net::Error::EResult(code, _)) if code == net::eresult::ACCESS_DENIED => return Err("private".into()),
        Err(e) => return Err(e.to_string()),
    };
    if theirs.achievements.is_empty() && !schema.achievements.is_empty() {
        // Steam answers with nothing at all when they don't own the game
        // or hide their game details.
        return Err("none".into());
    }
    let unlocked: HashMap<u32, u64> = theirs.achievements.iter().filter(|a| a.unlocked()).map(|a| (a.internal_key(), a.unlock_time() as u64)).collect();
    let image = |file: &str| if file.is_empty() { String::new() } else { format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/{app_id}/{file}") };
    Ok(schema
        .achievements
        .iter()
        .filter(|a| !a.archived())
        .map(|a| model::Achievement {
            name: a.localized_name().to_string(),
            description: a.localized_desc().to_string(),
            icon: image(a.icon()),
            icon_gray: image(a.icon_gray()),
            hidden: a.hidden(),
            unlocked: unlocked.contains_key(&a.internal_key()),
            unlock_time: unlocked.get(&a.internal_key()).copied().unwrap_or(0),
            global_percent: a.player_percent_unlocked().parse().unwrap_or(0.0),
        })
        .collect())
}

async fn scoped_membership(
    conn: &Connection, owner: SteamId, web: Option<&Web>, ticket: MembershipTicket,
    set_favorite: Option<bool>,
) -> Result<bool, String> {
    let key = ticket.target;
    let live = || key.is_valid() && owner == key.owner && conn.steam_id() == owner && !conn.is_closed();
    if !live() || ticket.request == 0 || ticket.scope.0 == 0 { return Err("The Workshop session changed.".into()); }
    if set_favorite.is_some() && ticket.list != MembershipList::Favorites { return Err("Invalid membership action.".into()); }

    // Do not trust a row's App or creator from a different request. This
    // authenticates the exact target on the same connection before writing.
    let d = details(conn, vec![key.file], "english", false).await
        .map_err(|_| "Could not verify the Workshop item.")?;
    if !live() || !matches!(d.as_slice(), [item] if item.result() == 1 && !item.banned()
        && item.publishedfileid() == key.file && item.consumer_appid() == key.app
        && item.creator() == key.creator)
    { return Err("The Workshop item or session changed.".into()); }

    if let Some(desired) = set_favorite {
        let web = web.ok_or("Favorites are unavailable for this session.")?;
        favorite(web, key.app, key.file, desired).await
            .map_err(|_| "Steam did not accept the favorites action.")?;
    }
    let verified = membership_read(conn, ticket).await?;
    if !live() { return Err("The Workshop session changed.".into()); }
    if set_favorite.is_some_and(|desired| verified != desired) {
        return Err("Steam has not confirmed the requested favorite state.".into());
    }
    Ok(verified)
}

const MEMBERSHIP_PAGE: u32 = 100;

/// One complete, bounded page can prove absence. Across several pages the
/// service supplies no stable snapshot token; a positive exact ID is usable,
/// but changing, incomplete or filtered pagination cannot prove a negative.
fn single_page_absence(total: Option<u32>, rows: &[PublishedFileDetails]) -> bool {
    let Some(total) = total else { return false; };
    if total > MEMBERSHIP_PAGE || rows.len() != total as usize { return false; }
    let mut ids = std::collections::HashSet::with_capacity(rows.len());
    rows.iter().all(|row| row.result.is_none_or(|r| r == 1)
        && row.publishedfileid() != 0 && ids.insert(row.publishedfileid()))
}

async fn membership_read(conn: &Connection, ticket: MembershipTicket) -> Result<bool, String> {
    let key = ticket.target;
    for page in 1..=4 {
        if conn.is_closed() || conn.steam_id() != key.owner { return Err("The Workshop session changed.".into()); }
        let request = CPublishedFileGetUserFilesRequest {
            steamid: Some(key.owner), appid: Some(key.app), page: Some(page), numperpage: Some(MEMBERSHIP_PAGE),
            r#type: Some(match ticket.list {
                MembershipList::Favorites => "myfavorites",
                MembershipList::Subscriptions => "mysubscriptions",
            }.into()),
            ids_only: Some(true),
            // Subscription membership must not exclude dependencies or item subtypes.
            filetype: (ticket.list == MembershipList::Favorites).then(|| key.kind.matching()),
            return_vote_data: Some(false),
            ..Default::default()
        };
        let result: CPublishedFileGetUserFilesResponse =
            conn.call("PublishedFile.GetUserFiles#1", &request).await
                .map_err(|_| "Could not read the Workshop membership list.")?;
        let rows = result.publishedfiledetails.as_slice();
        if rows.iter().any(|row| row.publishedfileid() == key.file && row.result.is_none_or(|r| r == 1)) {
            return Ok(true);
        }
        if page == 1 && single_page_absence(result.total, rows) { return Ok(false); }
        if rows.len() < MEMBERSHIP_PAGE as usize { break; }
    }
    Err("Steam did not provide a complete membership result.".into())
}

async fn favorite(web: &Web, app_id: AppId, file_id: u64, add: bool) -> Result<(), String> {
    let what = if add { "favorite" } else { "unfavorite" };
    let r = web
        .http
        .post(format!("{COMMUNITY}/sharedfiles/{what}"))
        .header("Referer", format!("{COMMUNITY}/sharedfiles/filedetails/?id={file_id}"))
        .form(&[("id", file_id.to_string()), ("appid", app_id.to_string()), ("sessionid", web.session_id.clone())])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if r.status().is_success() { Ok(()) } else { Err(format!("Steam answered {}", r.status())) }
}

async fn read_reader_page(conn: &Connection, web: &Web, t: &ReaderTicket) -> Result<ReaderPage, String> {
    match &t.target {
        ReaderTarget::Guides(q) if q.app_id == t.app && q.kind == FileKind::Guides && !q.mature => {
            files(conn, q).await.map(ReaderPage::Guides)
        }
        ReaderTarget::PublicMedia { kind, page } => {
            public_media(conn, t, *kind, *page).await.map(ReaderPage::PublicMedia)
        }
        ReaderTarget::Guide { file_id, creator } if *file_id != 0 && *creator != 0 => {
            let url = guide_url(*file_id, &t.language);
            let g = crate::market::page(web, &url).await.and_then(|body| parse_guide(&body))?;
            if g.title.is_empty() && g.overview.is_empty() && g.sections.is_empty() {
                return Err("Steam didn't send the guide".into());
            }
            Ok(ReaderPage::Guide(g))
        }
        ReaderTarget::Comments { file_id, creator, start } if *file_id != 0 && *creator != 0 && *start % 10 == 0 => {
            file_comments(web, *file_id, *creator, *start, Some(&t.language))
                .await.map(ReaderPage::Comments)
        }
        ReaderTarget::Topics { forum, page } if *page > 0 && reader_forum(forum) => {
            let url = topics_url(t.app, forum, *page, &t.language)?;
            crate::market::page(web, &url).await
                .and_then(|b| parse_topics(&b, t.app)).map(ReaderPage::Topics)
        }
        ReaderTarget::Thread { url, page } if *page > 0 && reader_thread(t.app, url) => {
            let page_url = thread_url(url, *page, &t.language)?;
            crate::market::page(web, &page_url).await
                .and_then(|b| observed_thread(t.app, url, &b)).map(ReaderPage::Thread)
        }
        _ => Err("Not available in the read-only community reader.".into()),
    }
}

fn numeric_segment(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn reader_forum(forum: &str) -> bool {
    let s = forum.strip_suffix('/').unwrap_or(forum);
    match s.split('/').collect::<Vec<_>>().as_slice() {
        [""] | ["discussions"] | ["tradingforum"] | ["eventcomments"] => true,
        ["discussions" | "tradingforum" | "eventcomments", n] => numeric_segment(n),
        _ => false,
    }
}

fn reader_thread(app: AppId, url: &str) -> bool {
    let prefix = format!("{COMMUNITY}/app/{app}/");
    let Some(s) = url.strip_prefix(&prefix) else { return false };
    let s = s.strip_suffix('/').unwrap_or(s);
    match s.split('/').collect::<Vec<_>>().as_slice() {
        ["discussions" | "tradingforum" | "eventcomments", n, topic] => {
            numeric_segment(n) && numeric_segment(topic) && topic.parse::<u64>().is_ok_and(|id| id != 0)
        }
        ["tradingforum" | "eventcomments", topic] => numeric_segment(topic)
            && topic.parse::<u64>().is_ok_and(|id| id != 0),
        _ => false,
    }
}

/// Only the ordinary app discussion topology is evidenced here; its public OP
/// number is not a Community.PostCommentToThread transport actor or feature.
fn observed_thread(app: AppId, url: &str, body: &str) -> Result<Thread, String> {
    if !reader_thread(app, url) { return Err("Steam didn't send the discussion".into()); }
    let mut thread = parse_thread(body)?;
    if url.starts_with(&format!("{COMMUNITY}/app/{app}/discussions/")) {
        let expected = url.trim_end_matches('/').rsplit('/').next().and_then(|s| s.parse::<u64>().ok());
        if expected.is_none() {
            return Err("Steam didn't send the discussion".into());
        }
        if thread.op.id == 0 {
            thread.reply_permission = None; // Legacy/partial page is readable, not permission evidence.
        } else if expected != Some(thread.op.id) {
            return Err("Steam didn't send the discussion".into());
        }
    }
    Ok(thread)
}

async fn file_comments(web: &Web, file_id: u64, creator: SteamId, start: u32, language: Option<&str>) -> Result<model::Comments, String> {
    let mut req = web.http
        .get(format!("{COMMUNITY}/comment/PublishedFile_Public/render/{creator}/{file_id}/"))
        .query(&[("start", start.to_string()), ("count", "10".to_string())]);
    if let Some(language) = language { req = req.query(&[("l", language)]); }
    let v: serde_json::Value = req.send().await
        .and_then(|r| r.error_for_status())
        .map_err(|_| "Comments aren't available".to_string())?
        .json().await
        .map_err(|_| "Steam sent an unreadable comments page.".to_string())?;
    parse_reader_comments(&v, start)
}

fn parse_reader_comments(v: &serde_json::Value, start: u32) -> Result<model::Comments, String> {
    if v.get("success").and_then(|s| s.as_bool()) != Some(true) {
        return Err("Comments aren't available".into());
    }
    let invalid = || "Steam sent an unreadable comments page.".to_string();
    let total = v.get("total_count").and_then(|n| n.as_u64().or_else(|| n.as_str()?.parse().ok()))
        .and_then(|n| u32::try_from(n).ok()).ok_or_else(invalid)?;
    let html = match v.get("comments_html") {
        Some(v) => v.as_str().ok_or_else(invalid)?,
        None if start >= total => "", // The explicit count proves a now-empty page.
        None => return Err(invalid()),
    };
    let items = crate::social::parse_comments(html);
    if items.is_empty() && start < total {
        return Err(invalid());
    }
    Ok(model::Comments { items, total })
}

async fn news(app_id: AppId, count: u32, language: &str) -> Result<Vec<News>, NewsFailure> {
    let response = crate::http()
        .get("https://api.steampowered.com/ISteamNews/GetNewsForApp/v2/")
        .query(&[("appid", app_id.to_string()), ("count", count.to_string()), ("maxlength", "0".into()), ("format", "json".into()), ("l", language.to_owned())])
        .send().await.map_err(|_| NewsFailure::ordinary("Could not reach Steam news."))?;
    if !response.status().is_success() {
        return Err(NewsFailure::http(response.status().as_u16(),
            response.headers().get("retry-after").and_then(|v| v.to_str().ok())));
    }
    let v: serde_json::Value = response.json().await
        .map_err(|_| NewsFailure::ordinary("Steam returned invalid news JSON."))?;
    parse_news(app_id, count, &v)
}
fn parse_news(app_id: AppId, count: u32, v: &serde_json::Value) -> Result<Vec<News>, NewsFailure> {
    let bad = || NewsFailure::ordinary("Steam returned an invalid news list.");
    let app_matches = |app: &serde_json::Value| {
        app.as_u64().or_else(|| app.as_str()?.parse().ok()) == Some(u64::from(app_id))
    };
    let appnews = v.get("appnews").and_then(|x| x.as_object()).ok_or_else(bad)?;
    if appnews.get("appid").is_some_and(|app| !app_matches(app)) {
        return Err(bad());
    }
    let items = appnews.get("newsitems").and_then(|n| n.as_array()).ok_or_else(bad)?;
    let string = |i: &serde_json::Value, k: &str| i.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
    let mut list = Vec::new();
    for i in items {
        // Aggregated news may omit appid, but an explicit value must match the request.
        if i.get("appid").is_some_and(|app| !app_matches(app)) {
            return Err(bad());
        }
        let id = i.get("gid").and_then(|v| v.as_str()).filter(|v| v.parse::<u64>().is_ok_and(|n| n != 0))
            .ok_or_else(bad)?;
        let title = i.get("title").and_then(|v| v.as_str()).ok_or_else(bad)?;
        let contents = i.get("contents").and_then(|v| v.as_str()).ok_or_else(bad)?;
        list.push(News {
            id: id.to_owned(), title: title.to_owned(), url: string(i, "url"), author: string(i, "author"),
            contents: contents.replace("{STEAM_CLAN_IMAGE}", "https://clan.akamai.steamstatic.com/images/"),
            feed: string(i, "feedlabel"), time: i.get("date").and_then(|d| d.as_u64()).unwrap_or(0),
            external: i.get("is_external_url").and_then(|d| d.as_bool()).unwrap_or(false),
        });
    }
    list.truncate(count as usize);
    Ok(list)
}

// ---------- HTML ----------

fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let a = s.find(start)? + start.len();
    let b = s[a..].find(end)? + a;
    Some(&s[a..b])
}

/// Decode the HTML entities Steam uses.
pub fn decode(s: &str) -> String {
    let mut out = s.replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ");
    // Numeric entities (&#8217;).
    while let Some(i) = out.find("&#") {
        let Some(end) = out[i..].find(';').map(|e| e + i) else { break };
        let num = &out[i + 2..end];
        let c = if let Some(hex) = num.strip_prefix('x') { u32::from_str_radix(hex, 16).ok() } else { num.parse().ok() }.and_then(char::from_u32);
        match c {
            Some(c) if end - i < 10 => out.replace_range(i..=end, &c.to_string()),
            _ => break,
        }
    }
    out.replace("&amp;", "&")
}

/// Text with tags removed and whitespace tidied.
pub fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode(&out).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The inside of the element whose opening tag starts at `at`, matching
/// nested tags of the same name.
fn inner(s: &str, at: usize) -> Option<&str> {
    let rest = &s[at..];
    let name: String = rest.get(1..)?.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    let body_start = at + rest.find('>')? + 1;
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut depth = 1;
    let mut i = body_start;
    while depth > 0 {
        let next_close = s[i..].find(&close)? + i;
        // An opening tag only counts if the name ends there (`<div` not `<divider`).
        let next_open = s[i..next_close].match_indices(&open).map(|(p, _)| p + i).find(|p| s[p + open.len()..].starts_with([' ', '>', '\n', '\t', '/']));
        match next_open {
            Some(o) => {
                depth += 1;
                i = o + open.len();
            }
            None => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[body_start..next_close]);
                }
                i = next_close + close.len();
            }
        }
    }
    None
}

/// The inside of the first element with this exact opening text
/// (e.g. `<div class="subSectionDesc"`).
fn element<'a>(s: &'a str, open: &str) -> Option<&'a str> {
    inner(s, s.find(open)?)
}

pub fn parse_guide(body: &str) -> Result<Guide, String> {
    if !body.contains("class=\"guideTop\"") && !body.contains("guide subSections") {
        if body.contains("error_ctn") || body.contains("There was a problem accessing the item") {
            return Err("This guide is private, friends-only or was removed.".into());
        }
        return Err("Steam didn't send the guide".into());
    }
    let text = |open: &str| element(body, open).map(|h| decode(h.trim())).unwrap_or_default();
    let mut sections = Vec::new();
    if let Some(list) = element(body, "<div class=\"guide subSections\"") {
        let mut rest = list;
        while let Some(at) = rest.find("<div class=\"subSection detailBox\"") {
            let block = inner(rest, at).unwrap_or_default();
            let title = element(block, "<div class=\"subSectionTitle\"").map(strip_tags).unwrap_or_default();
            let html = element(block, "<div class=\"subSectionDesc\"").unwrap_or_default().trim().to_string();
            sections.push(Section { title, html });
            rest = &rest[at + 10..];
        }
    }
    Ok(Guide {
        title: strip_tags(&text("<div class=\"workshopItemTitle\"")),
        authors: strip_tags(&text("<div class=\"guideAuthors\"")).trim_start_matches("By ").to_string(),
        overview: element(body, "<div class=\"guideTopDescription\"").unwrap_or_default().trim().to_string(),
        sections,
    })
}

#[cfg(test)]
mod parse_topics_loop_tests {
    #[test]
    fn parse_topics_truncated_open_tag_does_not_hang() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let html = concat!(
                r#"<div class="forum_topics">"#,
                r#"<div class="forum_topic " data-gidforumtopic="42">"#,
                r#"<a class="forum_topic_overlay" href="https://steamcommunity.com/app/10/discussions/0/42/"></a>"#,
                r#"<div class="forum_topic_name">Valid topic</div></div>"#,
                r#"<div class="forum_topic "#,
            );
            let _ = tx.send(super::parse_topics(html, 10));
        });
        let page = rx
            .recv_timeout(std::time::Duration::from_millis(200))
            .expect("parse_topics hung on truncated forum_topic tag")
            .unwrap();
        assert_eq!(page.topics.len(), 1);
        assert_eq!(page.topics[0].title, "Valid topic");
    }
}

/// The number in Steam's "Showing 1-15 of 247" paging line.
fn paging_total(s: &str) -> Option<u64> {
    let span = between(s, "_pagetotal\">", "<")?;
    span.trim().replace([',', '.', ' '], "").parse().ok()
}

/// Read a JSON string from the forum's script, not from user-written post HTML.
fn extract_json_string_field(body: &str, field: &str) -> Option<String> {
    let key = format!("\"{field}\"");
    for script in body.split("<script").skip(1) {
        let Some((_, contents)) = script.split_once('>') else { continue };
        let Some((js, _)) = contents.split_once("</script>") else { continue };
        for (at, _) in js.match_indices(&key) {
            if !js[..at].trim_end().ends_with(['{', ',']) { continue; }
            let Some(raw) = js[at + key.len()..].trim_start().strip_prefix(':').map(str::trim_start)
                .filter(|v| v.starts_with('"')) else { continue };
            // Find the closing unescaped quote in bytes; serde validates JSON
            // escapes, surrogate pairs and UTF-8 content before HTML is decoded.
            let mut escaped = false;
            for (i, &b) in raw.as_bytes().iter().enumerate().skip(1) {
                if b < 0x20 { break; }
                if !escaped && b == b'"' {
                    if let Ok(s) = serde_json::from_str::<String>(&raw[..=i]) {
                        return Some(decode(&s));
                    }
                    break;
                }
                escaped = !escaped && b == b'\\';
            }
        }
    }
    None
}

fn forum_breadcrumb(body: &str) -> &str {
    element(body, "<div class=\"forum_breadcrumbs\"").unwrap_or("")
}

fn breadcrumb_forum_link(crumb: &str) -> Option<(String, String)> {
    crumb.split("<a ").skip(1).filter_map(|a| {
        let (tag, text) = a.split_once('>')?;
        let url = decode(between(tag, "href=\"", "\"")?);
        let path = url.strip_prefix("https://steamcommunity.com/app/")?.trim_end_matches('/');
        let mut parts = path.split('/');
        let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !numeric(parts.next()?) { return None; }
        let kind = parts.next()?;
        let sub = parts.next();
        if !(matches!(kind, "discussions" | "tradingforum" | "eventcomments")
            && sub.is_none_or(numeric) && parts.next().is_none()) { return None; }
        Some((url, strip_tags(text.split_once("</a>")?.0)))
    }).last()
}

fn breadcrumb_name(crumb: &str, thread: bool) -> String {
    if thread && let Some((_, name)) = breadcrumb_forum_link(crumb) { return name; }
    let text = strip_tags(crumb);
    text.rsplit(['>', '»', '›']).map(str::trim).find(|s| !s.is_empty()).unwrap_or("").to_owned()
}

pub fn parse_topics(body: &str, app_id: AppId) -> Result<TopicPage, String> {
    if !body.contains("forum_topics") && !body.contains("forum_list") {
        if body.contains("is private") || body.contains("must be logged in") {
            return Err("This forum is private.".into());
        }
        return Err("This game has no discussions.".into());
    }
    let base = format!("{COMMUNITY}/app/{app_id}/");
    let mut forums = Vec::new();
    if let Some(list) = element(body, "<div class=\"rightbox forum_list\"") {
        for block in list.split("<div class=\"rightbox_list_option").skip(1) {
            let threads = between(block, "<div class=\"forum_list_postcount\">", "</div>").map(|n| n.trim().replace([',', '.', ' ', '\u{a0}'], "")).and_then(|n| n.parse().ok()).unwrap_or(0);
            let Some(href) = between(block, "href=\"", "\"") else { continue };
            if crate::market::validate_steam_url(href, "steamcommunity.com").is_err() {
                continue;
            }
            let Some(path) = href.strip_prefix(&base) else { continue };
            if path.contains('?') || path.contains('#') {
                continue;
            }
            let name = between(block, "\">", "</a>").map(strip_tags).unwrap_or_default();
            let name = block.find("<a ").and_then(|i| between(&block[i..], ">", "</a>")).map(strip_tags).unwrap_or(name);
            forums.push(Forum { name, path: path.to_string(), threads });
        }
    }
    let crumb = forum_breadcrumb(body);
    let forum = extract_json_string_field(body, "forum_display_name")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| breadcrumb_name(crumb, false));
    let mut topics = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find("class=\"forum_topic ") {
        let start = rest[..at].rfind("<div").unwrap_or(at);
        let Some(open_end) = rest[at..].find('>').map(|e| e + at) else { break };
        let open = &rest[start..open_end];
        let block = inner(rest, start).unwrap_or_default();
        rest = &rest[open_end..];
        if open.contains("forum_topic_mini") {
            continue;
        }
        let classes = between(open, "class=\"", "\"").unwrap_or_default();
        let Some(id) = between(open, "data-gidforumtopic=\"", "\"").and_then(|i| i.parse().ok()) else { continue };
        let url = between(block, "class=\"forum_topic_overlay\" href=\"", "\"").unwrap_or_default().to_string();
        let name_html = element(block, "<div class=\"forum_topic_name").unwrap_or_default();
        let name_html = match name_html.find("</span>") {
            Some(i) if name_html.contains("forum_topic_label") => &name_html[i + 7..],
            _ => name_html,
        };
        let tooltip = between(open, "data-tooltip-forum=\"", "\"").map(decode).unwrap_or_default();
        let preview = element(&tooltip, "<div class=\"topic_hover_text\"").map(strip_tags).unwrap_or_default();
        topics.push(Topic {
            id,
            title: strip_tags(name_html),
            author: element(block, "<div class=\"forum_topic_op\"").map(strip_tags).unwrap_or_default(),
            replies: element(block, "<div class=\"forum_topic_reply_count\"").map(strip_tags).and_then(|n| n.replace([',', '.', ' '], "").parse().ok()).unwrap_or(0),
            last_post: between(block, "data-timestamp=\"", "\"").and_then(|t| t.parse().ok()).unwrap_or(0),
            pinned: classes.split_whitespace().any(|c| c == "sticky"),
            locked: classes.split_whitespace().any(|c| c == "locked"),
            preview,
            url,
        });
    }
    let total = paging_total(body).unwrap_or(topics.len() as u64);
    Ok(TopicPage { forum, total, page_size: 15, topics, forums })
}

fn post(block: &str, author_class: &str, content_open: &str) -> Post {
    let author_at = block.find(author_class).unwrap_or(0);
    let author_block = &block[author_at..];
    let account: u64 = between(author_block, "data-miniprofile=\"", "\"").and_then(|a| a.parse().ok()).unwrap_or(0);
    let name = between(author_block, ">", "</a>").map(strip_tags).unwrap_or_default();
    // The avatar is the image inside the profile link (after any frame).
    let avatar = block.find("Avatar").and_then(|i| {
        let rest = &block[i..];
        let link = rest.find("<a href=")?;
        let img = between(&rest[link..], "<img src=\"", "\"")?;
        valid_http_url(img)
    });
    Post {
        id: 0,
        author: if account > 0 { account + BASE_ID } else { 0 },
        name,
        avatar,
        time: between(block, "data-timestamp=\"", "\"").and_then(|t| t.parse().ok()).unwrap_or(0),
        html: element(block, content_open).unwrap_or_default().trim().to_string(),
    }
}

/// The page chrome around one complete div; partial markup supplies no evidence.
fn forum_outside_div(body: &str, start: usize) -> Option<(&str, &str)> {
    let content = inner(body, start)?;
    let (_, inside) = body.get(start..)?.split_once('>')?;
    Some((body.get(..start)?, inside.get(content.len()..)?.strip_prefix("</div>")?))
}

/// Do not scan the OP or reply bodies for metadata, even if they contain markup.
fn forum_reply_permission(body: &str, op_start: usize) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct TopicConfig { permissions: Permissions }
    #[derive(serde::Deserialize)]
    struct Permissions { can_reply: serde_json::Value }
    let (before_op, after_op) = forum_outside_div(body, op_start)?;
    let (before_replies, after_replies) =
        if let Some(attr) = after_op.find("class=\"commentthread_comments\"") {
            forum_outside_div(after_op, after_op.get(..attr)?.rfind("<div")?)?
        } else {
            (after_op, "")
        };
    let mut calls = [before_op, before_replies, after_replies].into_iter()
        .flat_map(|part| part.split("<script").skip(1)).filter_map(|rest| {
        if !rest.as_bytes().first().is_some_and(|b| *b == b'>' || b.is_ascii_whitespace()) {
            return None;
        }
        let (_, inside) = rest.split_once('>')?;
        let (script, _) = inside.split_once("</script>")?;
        script.trim().strip_prefix("InitializeForumTopic")
    });
    let call = calls.next()?;
    if calls.next().is_some() { return None; }
    let args = call.trim().strip_suffix(';').unwrap_or(call.trim()).trim_end();
    let config = args.strip_prefix('(')?.strip_suffix(')')?;
    let config: TopicConfig = serde_json::from_str(config).ok()?;
    match config.permissions.can_reply {
        serde_json::Value::Bool(b) => Some(b),
        serde_json::Value::Number(n) => match n.as_u64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
        _ => None,
    }
}

fn forum_topic_has_lock(op: &str) -> bool {
    // The marker is a class on the topic chrome, not a substring of the author's post.
    let Some((header, footer)) = op.find("<div class=\"content\"")
        .and_then(|start| forum_outside_div(op, start)) else { return false; };
    [header, footer].into_iter().flat_map(|part| part.split('<').skip(1))
        .filter_map(|tag| tag.split_once('>'))
        .filter_map(|(tag, _)| tag.split_once(" class=\""))
        .filter_map(|(_, classes)| classes.split_once('"'))
        .any(|(classes, _)| classes.split_ascii_whitespace().any(|c| c == "forum_icon_Locked"))
}

/// Read the OP number only from its own id attribute, not a child id or quoted title.
fn forum_op_id(tag: &str) -> Option<u64> {
    let mut attrs = tag.strip_prefix("<div")?.trim_start();
    let mut id = None;
    while !attrs.is_empty() {
        let end = attrs.find(|c: char| c.is_ascii_whitespace() || c == '=').unwrap_or(attrs.len());
        if end == 0 { return None; }
        let key = &attrs[..end];
        attrs = attrs[end..].trim_start();
        let Some(rest) = attrs.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let (value, tail) = match rest.as_bytes().first()? {
            b'"' => rest[1..].split_once('"')?,
            b'\'' => rest[1..].split_once('\'')?,
            _ => rest.split_at(rest.find(|c: char| c.is_ascii_whitespace()).unwrap_or(rest.len())),
        };
        if key.eq_ignore_ascii_case("id") {
            let n = value.strip_prefix("forum_op_")?;
            if id.is_some() || !numeric_segment(n) { return None; }
            let parsed = n.parse::<u64>().ok()?;
            if parsed == 0 { return None; }
            id = Some(parsed);
        }
        attrs = tail.trim_start();
    }
    id
}

pub fn parse_thread(body: &str) -> Result<Thread, String> {
    let Some(op_at) = body.find("class=\"forum_op ") else {
        if body.contains("is private") || body.contains("not available") {
            return Err("This discussion is private or was removed.".into());
        }
        return Err("Steam didn't send the discussion".into());
    };
    let op_start = body[..op_at].rfind("<div").unwrap_or(op_at);
    let op_block = inner(body, op_start).unwrap_or_default();
    let mut op = post(op_block, "forum_op_author", "<div class=\"content\"");
    op.id = body[op_start..].split_once('>').and_then(|(tag, _)| forum_op_id(tag)).unwrap_or(0);
    let title = element(op_block, "<div class=\"topic\"").map(strip_tags).unwrap_or_default();
    let json = between(body, "InitializeCommentThread(", "</script>").unwrap_or_default();
    let total = between(json, "\"total_count\":", ",").and_then(|n| n.trim().parse().ok()).unwrap_or(0);
    let page_size = between(json, "\"pagesize\":", ",").and_then(|n| n.trim().parse().ok()).unwrap_or(15);
    let crumb = forum_breadcrumb(body);
    let forum = extract_json_string_field(body, "forum_display_name")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| breadcrumb_name(crumb, true));
    let forum_url = extract_json_string_field(body, "forum_url").filter(|url| !url.trim().is_empty())
        .or_else(|| breadcrumb_forum_link(crumb).map(|(url, _)| url)).unwrap_or_default();
    let reply_permission = forum_reply_permission(body, op_start);
    let mut posts = Vec::new();
    if let Some(list) = body.find("class=\"commentthread_comments\"").map(|i| &body[i..]) {
        let mut rest = list;
        while let Some(at) = rest.find("class=\"commentthread_comment ") {
            let start = rest[..at].rfind("<div").unwrap_or(at);
            let block = inner(rest, start).unwrap_or_default();
            let mut p = post(block, "commentthread_author_link", "<div class=\"commentthread_comment_text\"");
            p.id = between(&rest[start..], "id=\"comment_", "\"").and_then(|i| i.parse().ok()).unwrap_or(0);
            posts.push(p);
            rest = &rest[at + 10..];
        }
    }
    Ok(Thread { title, forum, forum_url, op, posts, total, page_size, locked: forum_topic_has_lock(op_block), reply_permission })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w34_workshop_child_coverage_distinguishes_failed_empty_and_partial_lookup() {
        let parent = PublishedFileDetails {
            publishedfileid: Some(7),
            num_children: Some(2),
            children: vec![
                published_file_details::Child { publishedfileid: Some(9), sortorder: Some(20), ..Default::default() },
                published_file_details::Child { publishedfileid: Some(8), sortorder: Some(10), ..Default::default() },
            ],
            ..Default::default()
        };
        let (ids, incomplete) = workshop_child_ids(&parent);
        assert_eq!(ids, [8, 9]);
        assert!(!incomplete);
        for reply in [WorkshopChildReply::Unavailable, WorkshopChildReply::Returned(&[])] {
            let (rows, evidence) = workshop_child_snapshot(11, &ids, incomplete, reply);
            assert!(rows.is_empty());
            assert!(evidence.incomplete);
            assert_eq!(evidence.order, ids);
            assert_eq!(evidence.unresolved, ids);
        }
        let child = PublishedFileDetails {
            result: Some(1), publishedfileid: Some(9), consumer_appid: Some(11),
            title: Some("authorized child".into()), ..Default::default()
        };
        let rows = [child.clone()];
        let (visible, evidence) = workshop_child_snapshot(11, &ids, false, WorkshopChildReply::Returned(&rows));
        assert_eq!(visible.iter().map(|row| row.id).collect::<Vec<_>>(), [9]);
        assert_eq!(evidence.order, [8, 9]);
        assert_eq!(evidence.unresolved, [8]);

        let denied = workshop_child_snapshot(11, &ids, false, WorkshopChildReply::Denied).1;
        assert!(denied.incomplete && denied.order.is_empty() && denied.unresolved.is_empty());

        let duplicates = [child.clone(), PublishedFileDetails { banned: Some(true), ..child.clone() }];
        let (visible, evidence) =
            workshop_child_snapshot(11, &[9], false, WorkshopChildReply::Returned(&duplicates));
        assert!(visible.is_empty() && evidence.order.is_empty() && evidence.unresolved.is_empty());
        assert_eq!(evidence.hidden, [9]);

        let wrong = [PublishedFileDetails { consumer_appid: Some(12), ..child }];
        let (visible, evidence) = workshop_child_snapshot(11, &[9], false, WorkshopChildReply::Returned(&wrong));
        assert!(visible.is_empty() && evidence.order.is_empty() && evidence.unresolved.is_empty());
        assert!(evidence.incomplete);

        let empty = PublishedFileDetails { children: Vec::new(), num_children: Some(0), ..parent };
        let (ids, incomplete) = workshop_child_ids(&empty);
        let (_, complete_empty) = workshop_child_snapshot(11, &ids, incomplete, WorkshopChildReply::Returned(&[]));
        assert!(!complete_empty.incomplete && complete_empty.order.is_empty());
        let truncated = PublishedFileDetails { num_children: Some(2), ..empty };
        let (ids, incomplete) = workshop_child_ids(&truncated);
        let (_, unknown_empty) = workshop_child_snapshot(11, &ids, incomplete, WorkshopChildReply::Returned(&[]));
        assert!(unknown_empty.incomplete);
    }

    #[tokio::test]
    async fn m26t_workshop_optional_history_obeys_deadline_and_live_account() {
        use std::{cell::Cell, future::{pending, ready}};
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let issued = Cell::new(false);
        assert!(workshop_change_history_within(deadline, || false, || {
            issued.set(true);
            ready(Some(CPublishedFileGetChangeHistoryResponse::default()))
        }).await.is_none());
        assert!(workshop_change_history_within(tokio::time::Instant::now(), || true, || {
            issued.set(true);
            ready(Some(CPublishedFileGetChangeHistoryResponse::default()))
        }).await.is_none());
        assert!(!issued.get(), "stale account or spent budget must not start history");
        let live = Cell::new(true);
        assert!(workshop_change_history_within(deadline, || live.get(), || async {
            live.set(false);
            Some(CPublishedFileGetChangeHistoryResponse::default())
        }).await.is_none());
        assert!(workshop_change_history_within(deadline, || true, || ready(None)).await.is_none());
        let near = tokio::time::Instant::now() + Duration::from_millis(20);
        assert!(workshop_change_history_within(near, || true, pending).await.is_none());
        assert!(workshop_change_history_within(
            tokio::time::Instant::now() + Duration::from_secs(1), || true,
            || ready(Some(CPublishedFileGetChangeHistoryResponse::default())),
        ).await.is_some());
    }

    #[test]
    fn m26t_workshop_history_uses_exact_visit_file_and_preserves_detail() {
        let ticket = WorkshopItemTicket {
            owner: 41, launch_epoch: 2, app_id: 11, file_id: 7,
            language: "french".into(), attempt: 3,
        };
        let req = workshop_change_history_request(&ticket);
        assert_eq!((req.publishedfileid, req.language), (Some(7), Some(language_id("french"))));
        assert_eq!((req.total_only, req.startindex, req.count), (Some(false), Some(0), Some(10)));
        let mut item = Item {
            entry: FileEntry { id: 7, app_id: 11, ..Default::default() },
            required: vec![FileEntry { id: 8, app_id: 11, ..Default::default() }],
            change_total: 1,
            change_notes: vec![ChangeNote { time: 1, text: "retained".into() }],
            my_vote: Some(false),
            ..Default::default()
        };
        apply_workshop_change_history(&mut item, None);
        assert_eq!((item.change_total, item.change_notes[0].text.as_str()), (1, "retained"));
        let mut history = CPublishedFileGetChangeHistoryResponse {
            total: Some(21), ..Default::default()
        };
        history.changes.resize(11, Default::default());
        history.changes[0].timestamp = Some(2);
        history.changes[0].change_description = Some("current".into());
        apply_workshop_change_history(&mut item, Some(history));
        assert_eq!((item.change_total, item.change_notes.len()), (21, 10));
        assert_eq!((item.change_notes[0].time, item.change_notes[0].text.as_str()), (2, "current"));
        assert_eq!((item.entry.id, item.entry.app_id, item.required[0].id, item.my_vote), (7, 11, 8, Some(false)));
    }

    #[test]
    fn w33_workshop_item_ticket_owner_and_legacy_cache_isolation() {
        let ticket = WorkshopItemTicket {
            owner: 41, launch_epoch: 2, app_id: 11, file_id: 7,
            language: "english".into(), attempt: 1,
        };
        assert!(ticket.valid_for(41));
        assert!(!ticket.valid_for(42));
        assert!(!WorkshopItemTicket { launch_epoch: 0, ..ticket.clone() }.valid_for(41));
        assert!(!WorkshopItemTicket { attempt: 0, ..ticket.clone() }.valid_for(41));
        let mut cache = Cache::default();
        cache.apply(&Response::WorkshopItem { ticket, result: Err(WorkshopItemFailure::TimedOut) });
        assert!(cache.items.get(&7).is_none());
        cache.apply(&Response::Item { file_id: 7, language: "english".into(), result: Err("legacy".into()) });
        assert_eq!(cache.items.get(&7).and_then(|r| r.as_ref().err()).map(String::as_str), Some("legacy"));
    }


    #[test]
    fn reads_the_game_menu_of_someones_files() {
        // As on steamcommunity.com/profiles/<id>/screenshots/.
        let html = r#"<div role="button" class="option ellipsis" id="sharedfiles_filterselect_app_option_0" onclick="javascript:SelectSharedFilesContentFilter({ 'appid': '0' });">All games</div>
<div id="sharedfiles_filterselect_app_filterable">
<div role="button" class="option ellipsis" id="sharedfiles_filterselect_app_option_2" onclick="javascript:SelectSharedFilesContentFilter({ 'appid': '730' });">Counter-Strike 2</div>
<div role="button" class="option ellipsis" id="sharedfiles_filterselect_app_option_3" onclick="javascript:SelectSharedFilesContentFilter({ 'appid': '3489700' });">Stellar Blade™</div>
<div role="button" class="option ellipsis" id="sharedfiles_filterselect_app_option_4" onclick="javascript:SelectSharedFilesContentFilter({ 'appid': '1' });">Tom &amp; Jerry</div>
</div>"#;
        assert_eq!(
            parse_user_file_games(html),
            [(730, "Counter-Strike 2".to_string()), (3489700, "Stellar Blade™".to_string()), (1, "Tom & Jerry".to_string())]
        );
        assert!(parse_user_file_games("<html></html>").is_empty());
        assert_eq!(user_files_url(5, FileKind::Guides, "french"), "https://steamcommunity.com/profiles/5/myworkshopfiles/?l=french&section=guides");
        // Each filter is its own page in the cache.
        let a = user_files_key(5, FileKind::Screenshots, UserFilter::default(), 1);
        let b = user_files_key(5, FileKind::Screenshots, UserFilter { sort: UserSort::Oldest, ..Default::default() }, 1);
        assert_ne!(a, b);
    }

    const TOPICS: &str = r#"
<div class="rightbox forum_list"><div class="content">
  <div class="rightbox_list_header"><div class="forum_list_postcount">THREADS</div><div class="forum_list_name">SUB FORUMS</div></div>
  <div class="rightbox_list_option selected "><div class="rightbox_list_option_content">
    <div class="forum_list_postcount">50,411</div>
    <div class="forum_list_name"><a class="whiteLink" href="https://steamcommunity.com/app/413150/discussions/0/">General Discussions</a></div>
  </div></div>
  <div class="rightbox_list_option "><div class="rightbox_list_option_content">
    <div class="forum_list_postcount">1,203</div>
    <div class="forum_list_name"><a class="whiteLink" href="https://steamcommunity.com/app/413150/tradingforum/">Trading</a></div>
  </div></div>
</div></div>
<script>InitializeForum({"forum_display_name":"General Discussions"})</script>
<div class="forum_paging_summary ellipsis">Showing <span id="x_pagestart">1</span>-<span id="x_pageend">15</span> of <span id="x_pagetotal">247</span> active topics</div>
<div id="forum_General_topics" class="forum_topics">
<div role="button" class="forum_topic  unread locked sticky" id="forum_General_1"  data-gidforumtopic="582806854239890446" data-tooltip-forum="&lt;div class=&quot;topic_hover_text&quot;&gt; Welcome to Stardew Valley! &lt;/div&gt;">
  <a class="forum_topic_overlay" href="https://steamcommunity.com/app/413150/discussions/0/582806854239890446/"></a>
  <div class="forum_topic_details "><div class="forum_topic_reply_count"><img src="x.png"> 0</div>
    <div class="forum_topic_lastpost" title="t" data-timestamp="1788104417">Aug 30</div></div>
  <div class="forum_topic_icon"><img src="lock.png"></div>
  <div class="forum_topic_name "><span class="forum_topic_label sticky_label">PINNED:</span> Community Guidelines</div>
  <div class="forum_topic_op">ChrillBill</div>
</div>
<div role="button" class="forum_topic  unread" id="forum_General_2" data-gidforumtopic="564798618066955213" data-tooltip-forum="">
  <a class="forum_topic_overlay" href="https://steamcommunity.com/app/413150/discussions/0/564798618066955213/"></a>
  <div class="forum_topic_details "><div class="forum_topic_reply_count"><img src="x.png"> 2</div>
    <div class="forum_topic_lastpost" data-timestamp="1794078381">49 minutes ago</div></div>
  <div class="forum_topic_name ">how do i delete old tools?</div>
  <div class="forum_topic_op">someone</div>
</div>
</div>"#;

    #[test]
    fn forum_json_unicode_quotes_and_surrogate_pairs_decode_before_html() {
        let literal = r#""forum_display_name" : "\u7efc\u5408\u8ba8\u8bba &amp; \"QA\" \ud83d\ude00""#;
        let html = format!(r#"<div class="forum_topics"></div><script>InitializeForum({{{literal}}})</script>"#);
        assert_eq!(parse_topics(&html, 42).unwrap().forum, "综合讨论 & \"QA\" 😀");
        let thread = THREAD.replace(r#""forum_display_name":"General Discussions""#, literal);
        let parsed = parse_thread(&thread).unwrap();
        assert_eq!(parsed.forum, "综合讨论 & \"QA\" 😀");
        assert_eq!(parsed.forum_url, "https://steamcommunity.com/app/413150/discussions/0/");
    }

    #[test]
    fn malformed_field_uses_forum_breadcrumb_not_the_thread_title() {
        let crumb = r#"<div class="forum_breadcrumbs"><a href="https://steamcommunity.com/app/42/">Game</a> &gt; <a href="https://steamcommunity.com/app/42/discussions/0/">综合讨论</a> › Topic</div>"#;
        let bad = THREAD.replace("General Discussions", r"\uD800")
            .replace(r#""forum_url":"https:\/\/steamcommunity.com\/app\/413150\/discussions\/0\/""#, r#""forum_url": null"#);
        let t = parse_thread(&format!("{crumb}{bad}")).unwrap();
        assert_eq!((t.forum.as_str(), t.forum_url.as_str()), ("综合讨论", "https://steamcommunity.com/app/42/discussions/0/"));
        assert_eq!(parse_topics(&format!("<div class=\"forum_topics\"></div>{}", crumb.replace(" › Topic", "")), 42).unwrap().forum, "综合讨论");
    }

    #[test]
    fn reads_forum_pages() {
        let p = parse_topics(TOPICS, 413150).unwrap();
        assert_eq!(p.total, 247);
        assert_eq!(p.forum, "General Discussions");
        assert_eq!(p.forums, vec![
            Forum { name: "General Discussions".into(), path: "discussions/0/".into(), threads: 50411 },
            Forum { name: "Trading".into(), path: "tradingforum/".into(), threads: 1203 },
        ]);
        assert_eq!(p.topics.len(), 2);
        let t = &p.topics[0];
        assert_eq!((t.id, t.title.as_str(), t.author.as_str(), t.replies), (582806854239890446, "Community Guidelines", "ChrillBill", 0));
        assert!(t.pinned && t.locked);
        assert_eq!(t.preview, "Welcome to Stardew Valley!");
        assert_eq!(p.topics[1].replies, 2);
        assert_eq!(p.topics[1].last_post, 1794078381);
        assert!(p.topics[1].url.ends_with("/564798618066955213/"));
    }

    const THREAD: &str = r#"
<div data-panel="x" class="forum_op " id="forum_op_564798618066955213">
  <div class="forum_op_header commentthread_comment_author">
    <div class="forum_op_avatar playerAvatar online">
      <div class="profile_avatar_frame"><img src="https://frame.png"></div>
      <a href="https://steamcommunity.com/profiles/76561197960265731"><img src="https://avatars.example/op.jpg" data-miniprofile="3"></a>
    </div>
    <div class="authorline"><a class="hoverunderline forum_op_author " href="x" data-miniprofile="3">Asker<span class="forum_author_action_pulldown"></span></a>
    <div class="date commentthread_comment_timestamp" data-timestamp="1794053854">7 hours ago</div></div>
  </div>
  <div class="topic" id="forum_op_topic_564798618066955213">how do i delete old tools?</div>
  <div class="content" id="forum_op_content_564798618066955213">I have <b>too many</b><div class="bb_h1">tools</div> help</div>
  <div class="forum_op_footer"><div></div></div>
</div>
<script>InitializeForumTopic( {"forum_display_name":"General Discussions","forum_url":"https:\/\/steamcommunity.com\/app\/413150\/discussions\/0\/","permissions":{"can_reply":1,"can_post":1}});</script>
<script>$J( function() { InitializeCommentThread( "ForumTopic", "x", {"total_count":2,"start":0,"pagesize":15,"has_upvoted":0}); } );</script>
<div class="commentthread_comments" id="x_posts">
  <div data-panel="y" class="commentthread_comment responsive_body_text   " id="comment_564798618066956854" style="">
    <div class="commentthread_comment_content"><div class="commentthread_comment_author">
      <div class="commentthread_comment_avatar playerAvatar offline"><a href="https://steamcommunity.com/profiles/76561197960265732" data-miniprofile="4"><img src="https://avatars.example/a.jpg" srcset="x"></a></div>
      <div class="author_name_group"><a class="hoverunderline commentthread_author_link " href="x" data-miniprofile="4"><bdi>Aluvard<span class="forum_author_action_pulldown"></span></bdi></a>
      <div class="commentthread_comment_timestamp" data-timestamp="1794055275">7 hours ago</div></div></div>
      <div class="commentthread_comment_text" id="comment_content_564798618066956854">Put the old one in a <div class="bb_blockquote">quote</div> chest.</div>
    </div>
  </div>
  <div data-panel="y" class="commentthread_comment responsive_body_text   " id="comment_2">
    <div class="commentthread_comment_author"><a class="hoverunderline commentthread_author_link " data-miniprofile="1"><bdi>Two</bdi></a></div>
    <div class="commentthread_comment_text" id="comment_content_2">Second</div>
  </div>
</div>"#;

    #[test]
    fn w35_forum_readback_is_bound_to_the_requested_discussion_not_a_child_id() {
        let url = "https://steamcommunity.com/app/413150/discussions/0/564798618066955213/";
        let valid = observed_thread(413150, url, THREAD).unwrap();
        assert_eq!((valid.op.id, valid.reply_permission), (564798618066955213, Some(true)));
        assert!(observed_thread(99, url, THREAD).is_err());
        assert!(observed_thread(413150, &url.replace("564798618066955213", "77"), THREAD).is_err());
        let hidden = THREAD.replacen(r#" id="forum_op_564798618066955213""#, "", 1)
            .replace("I have", r#"<b id="forum_op_564798618066955213">x</b>"#);
        let missing = observed_thread(413150, url, &hidden).unwrap();
        assert_eq!((missing.op.id, missing.reply_permission), (0, None));
        assert_eq!(forum_op_id(r#"<div title=' id="forum_op_8"' class="forum_op " id = 'forum_op_7'"#), Some(7));
        assert_eq!(forum_op_id(r#"<div id="forum_op_7" id="forum_op_8""#), None);
    }

    #[test]
    fn w35_forum_reply_permission_is_not_topic_lock_or_write_authority() {
        let permitted = parse_thread(THREAD).unwrap();
        assert_eq!((permitted.locked, permitted.reply_permission), (false, Some(true)));
        let denied = THREAD.replace(r#""can_reply":1,"can_post":1"#, r#""can_post":1, "can_reply": 0"#);
        let denied = parse_thread(&denied).unwrap();
        assert_eq!((denied.locked, denied.reply_permission), (false, Some(false)));
        let closed = THREAD.replace("<div class=\"topic\"", "<i class=\"forum_icon_Locked\"></i><div class=\"topic\"");
        let closed = parse_thread(&closed).unwrap();
        assert_eq!((closed.locked, closed.reply_permission), (true, Some(true)));
    }

    #[test]
    fn w35_forum_missing_or_ambiguous_page_permissions_stay_unknown() {
        for field in [r#""unrelated":1"#, r#""can_reply":"1""#, r#""can_reply":2"#,
            r#""can_reply":null"#, r#""can_reply":0,"can_reply":1"#] {
            let body = THREAD.replace(r#""can_reply":1"#, field)
                .replace("I have", r#"someone wrote "can_reply":1, forum_icon_Locked / I have"#);
            let t = parse_thread(&body).unwrap();
            assert_eq!((t.locked, t.reply_permission), (false, None));
        }
        let with_second = format!(r#"{THREAD}<script>InitializeForumTopic({{"permissions":{{"can_reply":false}}}});</script>"#);
        assert_eq!(parse_thread(&with_second).unwrap().reply_permission, None);
        let injected = r#"<script>InitializeForumTopic({"permissions":{"can_reply":1}});</script><i class="forum_icon_Locked"></i>"#;
        let fake = THREAD.replace("InitializeForumTopic(", "OtherPage(")
            .replace("I have", injected).replace("Second</div>", &format!("{injected}</div>"));
        let t = parse_thread(&fake).unwrap();
        assert_eq!((t.locked, t.reply_permission), (false, None));
    }

    #[test]
    fn reads_threads() {
        let t = parse_thread(THREAD).unwrap();
        assert_eq!(t.title, "how do i delete old tools?");
        assert_eq!(t.forum, "General Discussions");
        assert_eq!(t.forum_url, "https://steamcommunity.com/app/413150/discussions/0/");
        assert_eq!((t.total, t.page_size), (2, 15));
        assert_eq!(t.op.name, "Asker");
        assert_eq!(t.op.author, 76561197960265731);
        assert_eq!(t.op.avatar.as_deref(), Some("https://avatars.example/op.jpg"));
        assert_eq!(t.op.html, "I have <b>too many</b><div class=\"bb_h1\">tools</div> help");
        assert_eq!(t.posts.len(), 2);
        assert_eq!(t.posts[0].name, "Aluvard");
        assert_eq!(t.posts[0].id, 564798618066956854);
        assert_eq!(t.posts[0].time, 1794055275);
        assert!(t.posts[0].html.ends_with("chest."), "{}", t.posts[0].html);
        assert_eq!(t.posts[1].html, "Second");
        assert!(!t.locked);
    }

    #[test]
    fn reads_guides() {
        let page = r#"<div class="guideTop"><div class="workshopItemTitle">How to farm</div><div class="guideAuthors">By Ferris</div>
<div class="guideTopDescription" id="highlightContent">The basics &amp; more</div></div>
<div class="guide subSections">
  <div class="subSection detailBox" id="1"><div class="subSectionTitle">Getting started	</div><div class="subSectionDesc">Plant <b>seeds</b>.<div class="bb_h2">Water</div></div></div>
  <div style="clear: both"></div>
  <div class="subSection detailBox" id="2"><div class="subSectionTitle">Selling</div><div class="subSectionDesc"><img src="https://img/1.png"></div></div>
</div>"#;
        let g = parse_guide(page).unwrap();
        assert_eq!(g.title, "How to farm");
        assert_eq!(g.authors, "Ferris");
        assert_eq!(g.overview, "The basics &amp; more");
        assert_eq!(g.sections.len(), 2);
        assert_eq!(g.sections[0].title, "Getting started");
        assert_eq!(g.sections[0].html, "Plant <b>seeds</b>.<div class=\"bb_h2\">Water</div>");
        assert_eq!(g.sections[1].html, "<img src=\"https://img/1.png\">");
    }

    #[test]
    fn decodes_entities() {
        assert_eq!(decode("Tom&#39;s &amp; Jerry&#8217;s &lt;3"), "Tom's & Jerry\u{2019}s <3");
        assert_eq!(strip_tags("<b>a</b>   b\n<br>c"), "a b c");
    }

    #[test]
    fn star_rating() {
        assert_eq!(stars(1, 0), None);
        assert_eq!(stars(100, 0), Some(5));
        assert_eq!(stars(50, 50), Some(3));
        assert_eq!(stars(1, 99), Some(1));
    }

    #[test]
    fn rejects_non_http_avatar_and_media_urls() {
        let bad = post(
            r#"<div class="Avatar"><a href="https://steamcommunity.com/profiles/1"><img src="http:file://attacker/share/a.png"></a></div>"#,
            "commentthread_comment_author",
            "<div class=\"commentthread_comment_text\"",
        );
        assert_eq!(bad.avatar, None);

        let details = PublishedFileDetails {
            preview_url: Some("file://attacker/share/a.png".into()),
            image_url: Some("javascript:alert(1)".into()),
            file_type: Some(5),
            file_url: Some("http:file://attacker/share/b.png".into()),
            youtubevideoid: Some("bad&list=evil".into()),
            ..Default::default()
        };
        let e = entry(&details);
        assert_eq!(e.preview, None);
        assert_eq!(e.image, None);
        assert_eq!(e.youtube, None);
    }
}

/// `HUB_HTML=<folder with forums.html, thread.html, guide.html> cargo test -p client real_pages -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn real_pages() {
    let dir = std::env::var("HUB_HTML").expect("HUB_HTML");
    let read = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).unwrap();
    let p = parse_topics(&read("forums.html"), 413150).unwrap();
    println!("forum {:?} total {} forums {:?}", p.forum, p.total, p.forums);
    for t in p.topics.iter().take(4) {
        println!("  {:?} by {} replies {} pinned {} locked {} at {} | {:.60}", t.title, t.author, t.replies, t.pinned, t.locked, t.last_post, t.preview);
    }
    let t = parse_thread(&read("thread.html")).unwrap();
    println!("thread {:?} in {:?} total {} op {:?} {:?} posts {}", t.title, t.forum, t.total, t.op.name, t.op.avatar, t.posts.len());
    for p in &t.posts {
        println!("  {} {} {:?} {:?}", p.id, p.name, p.avatar, p.html);
    }
    let g = parse_guide(&read("guide.html")).unwrap();
    println!("guide {:?} by {:?} sections {}", g.title, g.authors, g.sections.len());
    for s in g.sections.iter().take(3) {
        println!("  {:?}: {:.100}", s.title, s.html);
    }
}

#[cfg(test)]
mod url_tests {
    use super::*;

    #[test]
    fn rejects_host_and_traversal_bypasses_and_encodes_query() {
        for bad in [
            "https://steamcommunity.com.evil.tld/app/440/discussions/0/1/",
            "https://user@steamcommunity.com/app/440/discussions/0/1/",
            "http://steamcommunity.com/app/440/discussions/0/1/",
            "https://steamcommunity.com/app/440/%2e%2e/market/",
            "https://steamcommunity.com/app/440/../market/",
        ] {
            assert!(thread_url(bad, 1, "english").is_err(), "thread_url must reject {bad}");
        }
        assert!(topics_url(440, "%2e%2e/market/", 1, "english").is_err());
        assert!(topics_url(440, "../market/", 1, "english").is_err());
        assert!(topics_url(440, "discussions/#frag", 1, "english").is_err());

        let g = guide_url(123, "english&evil=1");
        assert!(!g.contains("&evil=1"), "language must be percent-encoded: {g}");
        let t = thread_url("https://steamcommunity.com/app/440/discussions/0/1/", 2, "english&evil=1").unwrap();
        assert!(!t.contains("&evil=1"), "language must be percent-encoded: {t}");
        let top = topics_url(440, "discussions/0/", 1, "english&evil=1").unwrap();
        assert!(!top.contains("&evil=1"), "language must be percent-encoded: {top}");
    }
}


#[cfg(test)]
#[test]
fn w30_home_activity_single_flight_order_empty_replaces_and_finite_body(){
    let t=Instant::now();
    let mut book=HomeActivityBook::default();
    book.activate(7,11,true);
    let old=book.begin(7,11,"english",false,t).unwrap();
    assert!(old.claim(7,t).is_some());
    assert!(old.claim(7,t).is_none(),"duplicate backend command");
    assert!(book.begin(7,11,"english",false,t).is_none());
    assert!(book.begin(7,11,"english",true,t+Duration::from_secs(6)).is_none());
    let body=Ok(crate::feed::Feed{posts:vec![crate::feed::Post{
        author:8,text:"fixture old".into(),..Default::default()}],next:0});
    let got=t+Duration::from_secs(7);
    book.complete(&old,&body,got);
    assert_eq!(book.read(7,"english",got).unwrap().as_ref().unwrap().posts.len(),1);
    assert_eq!(book.wake(7,"english",got),Some(HOME_ACTIVITY_TTL));
    let fresh=book.begin(7,11,"english",true,got).unwrap();
    assert!(fresh.attempt()>old.attempt());
    assert!(book.begin(7,11,"english",false,got).is_none());
    book.complete(&old,&body,got);
    let empty_at=got+Duration::from_secs(1);
    book.complete(&fresh,&Ok(Default::default()),empty_at);
    assert!(book.read(7,"english",empty_at).unwrap().as_ref().unwrap().posts.is_empty());
    book.complete(&old,&body,empty_at+Duration::from_secs(1));
    assert!(book.read(7,"english",empty_at).unwrap().as_ref().unwrap().posts.is_empty());
    let end=empty_at+HOME_ACTIVITY_TTL;
    assert!(book.read(7,"english",end).is_none());
    assert_eq!(book.wake(7,"english",end),Some(Duration::ZERO));
    let new=book.begin(7,11,"english",false,end).unwrap();
    book.complete(&new,&body,end);
    assert_eq!(book.read(7,"english",end).unwrap().as_ref().unwrap().posts.len(),1);
}

#[cfg(test)]
#[test]
fn w30_home_activity_expiry_timeout_and_language_revoke_old_tickets(){
    let t=Instant::now();
    let mut book=HomeActivityBook::default();
    book.activate(7,11,true);
    let old=book.begin(7,11,"english",false,t).unwrap();
    assert_eq!(book.wake(7,"english",t),Some(HOME_ACTIVITY_TIMEOUT));
    let later=t+HOME_ACTIVITY_TIMEOUT;
    assert!(old.claim(7,later).is_none());
    assert!(book.begin(7,11,"english",false,later).is_none());
    assert!(book.read(7,"english",later).unwrap().is_err());
    assert_eq!(book.wake(7,"english",later),Some(HOME_ACTIVITY_RETRY));
    let fresh=book.begin(7,11,"english",true,later).unwrap();
    book.complete(&old,&Ok(Default::default()),later);
    assert!(book.read(7,"english",later).unwrap().is_err());
    let chinese=book.begin(7,11,"schinese",false,later).unwrap();
    assert!(fresh.remaining(later).is_none());
    book.complete(&fresh,&Ok(Default::default()),later);
    assert!(book.read(7,"english",later).is_none());
    assert!(book.read(7,"schinese",later).is_none());
    book.complete(&chinese,&Ok(Default::default()),later);
    assert!(book.read(7,"schinese",later).unwrap().is_ok());
    assert!(book.read(8,"schinese",later).is_none());
    book.invalidate();
    assert!(book.read(7,"schinese",later).is_none());
    assert!(book.begin(7,12,"schinese",false,later).is_none());
}

#[cfg(test)]
#[test]
fn w30_home_activity_same_owner_relogin_retires_shared_publication_and_old_request(){
    let t=Instant::now();
    let mut book=HomeActivityBook::default();
    book.activate(7,11,true);
    assert!(book.begin(8,11,"english",false,t).is_none());
    let old=book.begin(7,11,"english",false,t).unwrap();
    assert!(old.claim(8,t).is_none());
    book.complete(&old,&Ok(Default::default()),t);
    let stale_view=book.clone();
    let pending=book.begin(7,11,"english",true,t+HOME_ACTIVITY_EXPLICIT_GAP).unwrap();
    book.retire();
    assert!(pending.claim(7,t+HOME_ACTIVITY_EXPLICIT_GAP).is_none());
    assert!(stale_view.read(7,"english",t).is_none());
    assert!(book.begin(7,11,"english",false,t).is_none());
    book.activate(7,12,true);
    let now=t+HOME_ACTIVITY_EXPLICIT_GAP;
    let current=book.begin(7,12,"english",false,now).unwrap();
    book.complete(&pending,&Ok(Default::default()),now);
    assert!(book.read(7,"english",now).is_none());
    book.complete(&current,&Ok(Default::default()),now);
    assert!(book.read(7,"english",now).unwrap().is_ok());
}

#[cfg(test)]
#[test]
fn w52_historical_activity_current_cursor_chain_retires_detached_pages() {
    let page = |next, text: &str| Ok(crate::feed::Feed {
        posts: vec![crate::feed::Post { text: text.into(), ..Default::default() }],
        next,
    });
    let mut cache = Cache::default();
    cache.apply_activity_page(100, &page(90, "unrequested tail"));
    assert!(!cache.activity.contains_key(&100));
    cache.apply_activity_page(0, &page(100, "head"));
    cache.apply_activity_page(100, &page(90, "older"));
    cache.apply_activity_page(90, &page(0, "oldest"));
    assert_eq!(cache.activity.len(), 3);
    // Refresh still references exactly the same known history.
    cache.apply_activity_page(0, &page(100, "new head same chain"));
    assert_eq!(cache.activity.len(), 3);
    // A different head invalidates the disconnected old chain, including
    // replies arriving late after refresh.
    cache.apply_activity_page(0, &page(80, "new branch"));
    assert_eq!(cache.activity.len(), 1);
    cache.apply_activity_page(90, &page(0, "late old page"));
    assert!(!cache.activity.contains_key(&90));
    cache.apply_activity_page(80, &page(100, "invalid nondecreasing cursor"));
    assert!(cache.activity.contains_key(&80));
    cache.apply_activity_page(100, &page(0, "stale next"));
    assert!(!cache.activity.contains_key(&100));
    cache.apply_activity_page(0, &Ok(Default::default()));
    assert_eq!(cache.activity.len(), 1);
    assert!(cache.activity.get(&0).unwrap().as_ref().unwrap().posts.is_empty());
}

#[cfg(test)]
#[test]
fn w53_activity_cache_language_switch_clears_old_pages_and_rejects_late_old_language_responses() {
    let page = |next, text: &str| Ok(crate::feed::Feed {
        posts: vec![crate::feed::Post { text: text.into(), ..Default::default() }],
        next,
    });
    let mut cache = Cache::default();
    cache.apply(&Response::ScopedActivity { start: 0, language: "english".into(), result: page(100, "en-head") });
    cache.apply(&Response::ScopedActivity { start: 100, language: "english".into(), result: page(0, "en-tail") });
    assert_eq!(cache.activity.len(), 2);
    assert_eq!(cache.activity_page(0, "english").unwrap().as_ref().unwrap().posts[0].text, "en-head");
    assert_eq!(cache.activity_page(100, "english").unwrap().as_ref().unwrap().posts[0].text, "en-tail");
    assert!(cache.activity_page(0, "schinese").is_none());

    // Switching language clears old pages immediately and rejects late old-language or unscoped responses.
    cache.set_activity_language("schinese");
    assert!(cache.activity.is_empty());
    assert!(cache.activity_page(0, "english").is_none());
    cache.apply(&Response::ScopedActivity { start: 0, language: "english".into(), result: page(90, "late-en-head") });
    cache.apply(&Response::ScopedActivity { start: 100, language: "english".into(), result: page(0, "late-en-tail") });
    cache.apply(&Response::Activity { start: 0, result: page(50, "late-unscoped") });
    assert!(cache.activity.is_empty());

    // New-language chain populates and still enforces strictly decreasing activity_chain cursors.
    cache.apply(&Response::ScopedActivity { start: 0, language: "schinese".into(), result: page(80, "zh-head") });
    assert_eq!(cache.activity_page(0, "schinese").unwrap().as_ref().unwrap().posts[0].text, "zh-head");
    // Late old-language head must not overwrite the active language.
    cache.apply(&Response::ScopedActivity { start: 0, language: "english".into(), result: page(70, "late-en-overwrite") });
    assert_eq!(cache.activity_page(0, "schinese").unwrap().as_ref().unwrap().posts[0].text, "zh-head");
    // Non-decreasing cursor is rejected by activity_chain.
    cache.apply(&Response::ScopedActivity { start: 80, language: "schinese".into(), result: page(100, "zh-bad-next") });
    cache.apply(&Response::ScopedActivity { start: 100, language: "schinese".into(), result: page(0, "zh-stale") });
    assert!(cache.activity_page(100, "schinese").is_none());
    // Valid decreasing continuation is accepted.
    cache.apply(&Response::ScopedActivity { start: 80, language: "schinese".into(), result: page(60, "zh-mid") });
    cache.apply(&Response::ScopedActivity { start: 60, language: "schinese".into(), result: page(0, "zh-tail") });
    assert_eq!(cache.activity.len(), 3);
    assert_eq!(cache.activity_page(60, "schinese").unwrap().as_ref().unwrap().posts[0].text, "zh-tail");

    // Binding through &self (as desktop UI does via &State) immediately hides old pages and rejects late replies.
    cache.bind_activity_language("english");
    assert!(cache.activity_page(0, "schinese").is_none());
    assert!(cache.activity_page(0, "english").is_none());
    cache.apply(&Response::ScopedActivity { start: 0, language: "schinese".into(), result: page(40, "late-zh") });
    assert!(cache.activity.is_empty());
    cache.apply(&Response::ScopedActivity { start: 0, language: "english".into(), result: page(0, "fresh-en") });
    assert_eq!(cache.activity_page(0, "english").unwrap().as_ref().unwrap().posts[0].text, "fresh-en");
}

#[cfg(test)]
#[test]
fn home_activity_isolated_by_owner_and_language_and_cleared_after_post() {
    let mut cache = Cache::default();
    cache.apply(&Response::Activity { start: 0, result: Ok(crate::feed::Feed::default()) });
    assert!(cache.home_activity(1, "english").is_none());
    cache.apply(&Response::HomeActivity {
        owner: 1, language: "schinese".into(), result: Ok(crate::feed::Feed {
            posts: vec![crate::feed::Post { time: 1_700_000_000, ..Default::default() }], next: 0,
        }),
    });
    cache.apply(&Response::HomeActivity {
        owner: 2, language: "english".into(), result: Err("another owner".into()),
    });
    cache.apply(&Response::HomeActivity {
        owner: 1, language: "english".into(), result: Err("another language".into()),
    });
    assert_eq!(cache.home_activity(1, "schinese").unwrap().as_ref().unwrap().posts[0].time, 1_700_000_000);
    assert!(cache.home_activity(1, "english").unwrap().is_err());
    assert!(cache.home_activity(2, "schinese").is_none());
    cache.apply(&Response::StatusPosted { result: Ok(()) });
    assert!(cache.home_activity(1, "schinese").is_none());
}

#[cfg(test)]
mod w14_reader_tests {
    use super::*;

    #[test]
    fn w52_global_schema_drops_restricted_rows_before_public_projection() {
        let mut schema = CPlayerGetGameAchievementsResponse { schema_version: Some(9), ..Default::default() };
        schema.groups.push(Default::default());
        schema.groups[0].groupid = Some(7);
        schema.groups[0].developeronly = Some(true);
        schema.groups[0].ispublic = Some(true);
        schema.groups.push(Default::default());
        schema.groups[1].groupid = Some(8);
        schema.groups[1].ispublic = Some(true);
        for i in 0..7 {
            schema.achievements.push(Default::default());
            let row = schema.achievements.last_mut().unwrap();
            row.localized_name = Some(format!("fixture-{i}"));
            row.localized_desc = Some(format!("fixture-description-{i}"));
            row.icon = Some("abc123.jpg".into());
            row.player_percent_unlocked = Some("0".into());
            match i {
                1 => row.hidden = Some(true),
                2 => row.archived = Some(true),
                3 => row.groupid = Some(7),
                4 => row.groupid = Some(99),
                5 => {
                    row.groupid = Some(8);
                    row.player_percent_unlocked = Some("NaN".into());
                    row.icon = Some("../wrong.jpg".into());
                }
                6 => row.player_percent_unlocked = Some("101".into()),
                _ => {}
            }
        }
        let rows = public_global_achievements(17, schema).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].name, "fixture-0");
        assert_eq!(rows[0].percent, Some(0.0));
        assert!(rows[0].icon.as_deref().unwrap().ends_with("/17/abc123.jpg"));
        assert_eq!(rows[1].name, "fixture-5");
        assert_eq!(rows[1].percent, None);
        assert_eq!(rows[1].icon, None);
        assert_eq!(rows[2].percent, None);
    }

    #[test]
    fn w52_global_schema_proven_empty_is_not_blank_or_invalid_reply() {
        let confirmed = CPlayerGetGameAchievementsResponse { schema_hash: Some(1), ..Default::default() };
        assert!(public_global_achievements(17, confirmed).unwrap().is_empty());
        assert_eq!(public_global_achievements(17, Default::default()), Err(GlobalAchievementsFailure::Unavailable));
        let mut protected = CPlayerGetGameAchievementsResponse::default();
        protected.achievements.push(Default::default());
        protected.achievements[0].hidden = Some(true);
        assert!(public_global_achievements(17, protected).unwrap().is_empty());
        let mut malformed = CPlayerGetGameAchievementsResponse::default();
        malformed.achievements.push(Default::default());
        assert_eq!(public_global_achievements(17, malformed), Err(GlobalAchievementsFailure::Unavailable));
    }

    #[test]
    fn w52_global_receipt_matches_owner_epoch_login_app_language_visit_and_attempt() {
        let mut cache = Cache::default();
        let scope = GlobalAchievementsScope { owner: 9, epoch: 11, login: 13,
            app: 17, language: "english".into(), visit: 19 };
        assert!(cache.begin_global_achievements(scope.clone()).is_none());
        cache.activate_home_activity(9, 11, false);
        assert!(cache.begin_global_achievements(scope.clone()).is_none());
        cache.home_activity_online(9, 11);
        let original = cache.begin_global_achievements(scope.clone()).unwrap();
        let at = Instant::now();
        assert!(!original.publish(Ok(Arc::from(Vec::<GlobalAchievement>::new())), at));
        assert!(original.claim(10, at).is_none());
        assert!(original.claim(9, at).is_some());
        assert!(original.claim(9, at).is_none());
        assert!(original.publish(Ok(Arc::from(Vec::<GlobalAchievement>::new())), at));
        assert!(!original.publish(Err(GlobalAchievementsFailure::Unavailable), at));
        for wrong in [
            GlobalAchievementsScope { owner: 4, ..scope.clone() },
            GlobalAchievementsScope { epoch: 4, ..scope.clone() },
            GlobalAchievementsScope { login: 4, ..scope.clone() },
            GlobalAchievementsScope { app: 4, ..scope.clone() },
            GlobalAchievementsScope { language: "german".into(), ..scope.clone() },
            GlobalAchievementsScope { visit: 4, ..scope.clone() },
        ] {
            assert!(original.read(&wrong).is_none());
        }
        assert!(original.read(&scope).unwrap().unwrap().is_empty());
        let retry = cache.begin_global_achievements(scope.clone()).unwrap();
        assert!(retry.read(&scope).is_none());
        original.retire();
        assert!(original.read(&scope).is_none());
        assert!(retry.claim(9, Instant::now()).is_some());
        cache.retire_home_activity();
        assert!(!retry.publish(Err(GlobalAchievementsFailure::Unavailable), Instant::now()));
        assert!(retry.read(&scope).is_none());
    }

    #[test]
    fn w52_global_late_reply_cannot_turn_timeout_into_empty() {
        let mut cache = Cache::default();
        cache.activate_home_activity(5, 13, true);
        let scope = GlobalAchievementsScope { owner: 5, epoch: 13, login: 21,
            app: 23, language: "schinese".into(), visit: 18 };
        let ticket = cache.begin_global_achievements(scope.clone()).unwrap();
        let now = Instant::now();
        assert!(ticket.claim(5, now).is_some());
        assert!(!ticket.publish(Ok(Arc::from(Vec::<GlobalAchievement>::new())), now + GLOBAL_ACHIEVEMENTS_TIMEOUT));
        assert!(ticket.read(&scope).is_none());
    }

    #[test]
    fn w29_public_media_receipt_rejects_wrong_scope_type_sensitivity_and_unsafe_image() {
        let safe_url = "https://images.steamusercontent.com/test-only";
        let row = PublishedFileDetails {
            result: Some(1), publishedfileid: Some(31), creator: Some(40),
            consumer_appid: Some(17), visibility: Some(0), file_type: Some(5),
            preview_url: Some(safe_url.into()), title: Some("anonymous fixture".into()),
            ..Default::default()
        };
        assert!(public_media_entry(17, FileKind::Screenshots, &row).is_some());
        assert!(public_media_entry(18, FileKind::Screenshots, &row).is_none());
        assert!(public_media_entry(17, FileKind::Art, &row).is_none());
        for bad in [
            PublishedFileDetails { visibility: None, ..row.clone() },
            PublishedFileDetails { visibility: Some(1), ..row.clone() },
            PublishedFileDetails { visibility: Some(2), ..row.clone() },
            PublishedFileDetails { visibility: Some(3), ..row.clone() },
            PublishedFileDetails { file_type: None, ..row.clone() },
            PublishedFileDetails { banned: Some(true), ..row.clone() },
            PublishedFileDetails { maybe_inappropriate_sex: Some(true), ..row.clone() },
            PublishedFileDetails { maybe_inappropriate_violence: Some(true), ..row.clone() },
            PublishedFileDetails { content_descriptorids: vec![5], ..row.clone() },
            PublishedFileDetails { spoiler_tag: Some(true), ..row.clone() },
            PublishedFileDetails { result: Some(15), ..row.clone() },
            PublishedFileDetails { preview_url: Some("https://images.steamusercontent.com.evil.invalid/".into()), ..row.clone() },
        ] {
            assert!(public_media_entry(17, FileKind::Screenshots, &bad).is_none());
        }
        assert!(public_media_entry(17, FileKind::Art, &PublishedFileDetails {
            file_type: Some(3), ..row.clone()
        }).is_some());
        for bad in ["http://images.steamusercontent.com/a", "https://x@images.steamusercontent.com/a",
            "https://images.steamusercontent.com:9000/a", "https://images.steamusercontent.com.evil.invalid/a",
            "https://images.steamusercontent.com/a#fragment", "file:///private/image"] {
            assert!(public_media_url(bad).is_none());
        }
    }

    #[test]
    fn w29_public_media_empty_partial_page_and_receipt_dimensions() {
        let empty = public_media_page(17, FileKind::Art, 1,
            CPublishedFileQueryFilesResponse { total: Some(0), ..Default::default() }).unwrap();
        assert!(empty.genuine_empty());
        assert!(empty.next_page().is_none());
        let filtered = public_media_page(17, FileKind::Art, 1,
            CPublishedFileQueryFilesResponse { total: Some(20), ..Default::default() }).unwrap();
        assert!(filtered.incomplete && !filtered.genuine_empty());
        assert_eq!(filtered.next_page(), Some(2));
        assert!(public_media_page(17, FileKind::Art, 1, Default::default()).is_err());
        assert!(public_media_page(17, FileKind::Guides, 1, Default::default()).is_err());
        assert!(public_media_page(17, FileKind::Screenshots, 0, Default::default()).is_err());
        let row = PublishedFileDetails { result: Some(1), publishedfileid: Some(31),
            creator: Some(40), consumer_appid: Some(17), visibility: Some(0), file_type: Some(3),
            preview_url: Some("https://images.steamusercontent.com/fixture".into()), ..Default::default() };
        let private = PublishedFileDetails { publishedfileid: Some(32), visibility: Some(2), ..row.clone() };
        let response = CPublishedFileQueryFilesResponse { total: Some(3),
            publishedfiledetails: vec![row.clone(), private, row.clone()], ..Default::default() };
        let partial = public_media_page(17, FileKind::Art, 1, response).unwrap();
        assert!(partial.incomplete && !partial.genuine_empty());
        assert_eq!(partial.items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![31]);
        let contradictory = public_media_page(17, FileKind::Art, 1, CPublishedFileQueryFilesResponse {
            total: Some(0), publishedfiledetails: vec![row], ..Default::default()
        }).unwrap();
        assert!(contradictory.incomplete && contradictory.items.is_empty() && !contradictory.genuine_empty());

        let ticket = ReaderTicket { owner: 11, login_generation: 4, app: 17,
            language: "english".into(), attempt: 1,
            target: ReaderTarget::PublicMedia { kind: FileKind::Art, page: 1 } };
        let mut cache = Cache::default();
        cache.apply(&Response::Reader { ticket: ticket.clone(), result: Ok(ReaderPage::PublicMedia(empty)) });
        for other in [
            ReaderTicket { owner: 12, ..ticket.clone() },
            ReaderTicket { login_generation: 5, ..ticket.clone() },
            ReaderTicket { app: 18, ..ticket.clone() },
            ReaderTicket { language: "schinese".into(), ..ticket.clone() },
            ReaderTicket { attempt: 2, ..ticket.clone() },
            ReaderTicket { target: ReaderTarget::PublicMedia { kind: FileKind::Screenshots, page: 1 }, ..ticket.clone() },
            ReaderTicket { target: ReaderTarget::PublicMedia { kind: FileKind::Art, page: 2 }, ..ticket.clone() },
        ] { assert!(cache.reader(&other).is_none()); }
    }

    fn ticket(start: u32, attempt: u64, language: &str) -> ReaderTicket {
        ReaderTicket { owner: 11, login_generation: 4, app: 17, language: language.into(), attempt,
            target: ReaderTarget::Comments { file_id: 27, creator: 37, start } }
    }

    #[test]
    fn w14_reader_out_of_order_pages_retries_and_language_do_not_alias() {
        let mut cache = Cache::default();
        let page_zero = ticket(0, 1, "english");
        let older = ticket(10, 2, "english");
        let current = ticket(10, 3, "english");
        cache.apply(&Response::Reader { ticket: current.clone(), result: Err("new failure".into()) });
        for ticket in [older, page_zero, current.clone()] {
            cache.apply(&Response::Reader {
                ticket,
                result: Ok(ReaderPage::Comments(model::Comments { items: vec![], total: 10 })),
            });
        }
        assert!(matches!(cache.reader(&current), Some(Err(reason)) if reason == "new failure"));
        assert!(cache.reader(&ticket(10, 3, "schinese")).is_none());
        assert!(cache.reader(&ReaderTicket { login_generation: 5, .. current.clone() }).is_none());
        assert!(cache.reader(&ReaderTicket { owner: 12, .. current.clone() }).is_none());
        assert!(cache.reader(&ReaderTicket { app: 18, .. current.clone() }).is_none());
        assert!(cache.reader(&ReaderTicket { target: ReaderTarget::Comments { file_id: 27, creator: 38, start: 10 }, .. current }).is_none());
    }

    #[test]
    fn w14_reader_empty_is_not_missing_or_malformed() {
        let ok = serde_json::json!({"success": true, "total_count": "10", "comments_html": ""});
        assert!(parse_reader_comments(&ok, 10).unwrap().items.is_empty());
        assert!(parse_reader_comments(&ok, 0).is_err());
        assert!(parse_reader_comments(&serde_json::json!({"success": true}), 0).is_err());
        assert!(parse_reader_comments(&serde_json::json!({"success": false, "total_count": 0, "comments_html": ""}), 0).is_err());
    }

    #[test]
    fn w14_reader_discussions_stay_on_exact_app_and_read_route() {
        assert!(reader_thread(42, "https://steamcommunity.com/app/42/discussions/0/7/"));
        assert!(!reader_thread(42, "https://steamcommunity.com/app/41/discussions/0/7/"));
        assert!(!reader_thread(42, "https://steamcommunity.com/app/42/discussions/0/7/?foo=1"));
        assert!(!reader_thread(42, "https://steamcommunity.com/app/42/workshop/7/"));
        assert!(!reader_forum("discussions/../edit"));
    }
}

#[cfg(test)]
#[test]
fn ui_w15_membership_cache_rejects_previous_scope_app_creator_list_request_and_duplicate() {
    let mut c = Cache::default();
    let k = MembershipTarget { owner: 11, app: 12, creator: 13, file: 14, kind: FileKind::Items };
    let current = c.membership_ticket(k, MembershipList::Favorites).unwrap();
    for other in [
        Cache::default().membership_ticket(k, MembershipList::Favorites).unwrap(),
        c.membership_ticket(MembershipTarget { app: 20, ..k }, MembershipList::Favorites).unwrap(),
        c.membership_ticket(MembershipTarget { creator: 20, ..k }, MembershipList::Favorites).unwrap(),
        c.membership_ticket(k, MembershipList::Subscriptions).unwrap(),
        c.membership_ticket(k, MembershipList::Favorites).unwrap(),
    ] {
        c.apply(&Response::FileMembership { ticket: other, result: Ok(true) });
        assert!(c.membership_receipt(&current).is_none());
    }
    c.apply(&Response::FileMembership { ticket: current, result: Err("denied".into()) });
    c.apply(&Response::FileMembership { ticket: current, result: Ok(false) });
    assert_eq!(c.membership_receipt(&current), Some(&Err("denied".into())));
    assert!(Cache::default().membership_receipt(&current).is_none());
}

#[cfg(test)]
#[test]
fn ui_w15_membership_negative_requires_complete_scope_page() {
    assert!(single_page_absence(Some(0), &[]));
    assert!(!single_page_absence(None, &[]));
    let row = PublishedFileDetails { publishedfileid: Some(7), ..Default::default() };
    assert!(single_page_absence(Some(1), &[row.clone()]));
    assert!(!single_page_absence(Some(3), &[row.clone()]));
    assert!(!single_page_absence(Some(2), &[row.clone(), row]));
}

#[cfg(test)]
mod w17_scoped_news_tests {
    use super::*;
    use std::time::{Duration, Instant};
    fn news_rows(count: u32) -> Vec<News> {
        (1..=count).map(|n| News { id: n.to_string(), title: format!("fixture {n}"), ..Default::default() }).collect()
    }
    #[test]
    fn w17_scoped_news_summary_upgrade_and_out_of_order_receipts() {
        let now = Instant::now();
        let mut book = NewsBook::default();
        let three = book.begin(11, 42, "english", NEWS_SUMMARY, false, now).unwrap();
        assert!(book.begin(11, 42, "english", NEWS_SUMMARY, false, now).is_none());
        let twenty = book.begin(11, 42, "english", NEWS_LIST, false, now).unwrap();
        assert_ne!(three.attempt, twenty.attempt);
        book.complete(&three, &Ok(news_rows(3)), now);
        let read = book.read(&twenty.key(), NEWS_LIST, now);
        assert!(read.result.is_none() && read.wait.is_some());
        for invalid in [
            NewsTicket { owner: 12, ..twenty.clone() },
            NewsTicket { app: 43, ..twenty.clone() },
            NewsTicket { count: 3, ..twenty.clone() },
            NewsTicket { attempt: three.attempt, ..twenty.clone() },
        ] {
            book.complete(&invalid, &Ok(vec![]), now);
            assert!(book.read(&twenty.key(), NEWS_LIST, now).wait.is_some());
        }
        book.complete(&twenty, &Ok(news_rows(20)), now);
        let summary = book.read(&twenty.key(), NEWS_SUMMARY, now);
        assert_eq!(summary.result.as_deref().unwrap().as_ref().unwrap().iter().take(3).count(), 3);
        assert_eq!(book.read(&twenty.key(), NEWS_LIST, now).result.as_deref().unwrap().as_ref().unwrap().len(), 20);
        book.complete(&three, &Ok(vec![]), now);
        book.complete(&twenty, &Ok(vec![]), now); // terminal duplicate
        assert_eq!(book.read(&twenty.key(), NEWS_LIST, now).result.as_deref().unwrap().as_ref().unwrap().len(), 20);
        assert!(book.begin(11, 42, "english", NEWS_SUMMARY, false, now).is_none());
    }


    // Make the news slot oldest, then fill the real 128-entry book without
    // reading it (a real read would refresh and conceal the eviction bug).
    fn fill_news_book_after_first(book: &mut NewsBook, now: Instant) {
        for app in 100..227 {
            let ticket = book.begin(11, app, "english", NEWS_LIST, false, now).unwrap();
            book.complete(&ticket, &Ok(vec![]), now);
        }
        assert_eq!(book.slots.len(), 128);
    }

    fn add_news_pressure(book: &mut NewsBook, now: Instant) {
        let ticket = book.begin(11, 227, "english", NEWS_LIST, false, now).unwrap();
        assert!(book.read(&ticket.key(), NEWS_LIST, now).wait.is_some());
        assert_eq!(book.slots.len(), 128);
    }

    #[test]
    fn retired_summary_and_duplicate_list_do_not_refresh_news_eviction_order() {
        let now = Instant::now();
        for duplicate_list in [false, true] {
            let mut book = NewsBook::default();
            let summary = book.begin(11, 42, "english", NEWS_SUMMARY, false, now).unwrap();
            let list = book.begin(11, 42, "english", NEWS_LIST, false, now).unwrap();
            book.complete(&list, &Ok(news_rows(NEWS_LIST)), now);
            fill_news_book_after_first(&mut book, now);
            let stale = if duplicate_list { &list } else { &summary };
            book.complete(stale, &Ok(vec![]), now);
            let kept = book.slots.iter().find(|(key, _)| **key == list.key()).unwrap().1;
            assert_eq!(kept.answer.as_ref().unwrap().result.as_ref().as_ref().unwrap().len(), NEWS_LIST as usize);
            add_news_pressure(&mut book, now);
            assert!(!book.slots.contains_key(&list.key()), "stale receipt refreshed oldest slot");
            assert!(book.slots.contains_key(&(11, 100, "english".into())));
        }
    }

    #[test]
    fn timed_out_matching_news_ticket_expires_without_refreshing_eviction_order() {
        let now = Instant::now();
        let mut book = NewsBook::default();
        let summary = book.begin(11, 42, "english", NEWS_SUMMARY, false, now).unwrap();
        fill_news_book_after_first(&mut book, now);
        let expired = now + NEWS_TIMEOUT;
        book.complete(&summary, &Ok(news_rows(NEWS_SUMMARY)), expired);
        let stale = book.slots.iter().find(|(key, _)| **key == summary.key()).unwrap().1;
        assert!(stale.pending.is_none());
        assert!(stale.answer.as_ref().unwrap().result.is_err());
        add_news_pressure(&mut book, expired);
        assert!(!book.slots.contains_key(&summary.key()), "expired receipt refreshed oldest slot");
        assert!(book.slots.contains_key(&(11, 100, "english".into())));
    }

    #[test]
    fn accepted_news_list_receipt_refreshes_even_when_old_summary_does_not() {
        let now = Instant::now();
        let mut book = NewsBook::default();
        let summary = book.begin(11, 42, "english", NEWS_SUMMARY, false, now).unwrap();
        let list = book.begin(11, 42, "english", NEWS_LIST, false, now).unwrap();
        fill_news_book_after_first(&mut book, now);
        book.complete(&summary, &Ok(vec![]), now);
        book.complete(&list, &Ok(news_rows(NEWS_LIST)), now);
        add_news_pressure(&mut book, now);
        assert!(!book.slots.contains_key(&(11, 100, "english".into())));
        assert_eq!(book.read(&list.key(), NEWS_LIST, now).result.as_deref().unwrap().as_ref().unwrap().len(), NEWS_LIST as usize);
    }

    #[test]
    fn previous_owner_and_scope_do_not_warm_occupied_news_key() {
        let now = Instant::now();
        let mut original = NewsBook::default();
        let retired = original.begin(11, 42, "english", NEWS_LIST, false, now).unwrap();
        for moved_scope in [false, true] {
            let mut current = NewsBook::default();
            let active = current.begin(12, 42, "english", NEWS_LIST, false, now).unwrap();
            fill_news_book_after_first(&mut current, now);
            let old = if moved_scope {
                NewsTicket { owner: active.owner, ..retired.clone() }
            } else {
                // Keep the new scope and exact owner key but retain the old
                // owner's attempt; key presence alone must not count as a hit.
                NewsTicket { owner: active.owner, scope: active.scope, ..retired.clone() }
            };
            current.complete(&old, &Ok(vec![]), now);
            let slot = current.slots.iter().find(|(key, _)| **key == active.key()).unwrap().1;
            assert_eq!(slot.pending.as_ref().unwrap().0, active);
            assert!(slot.answer.is_none());
            add_news_pressure(&mut current, now);
            assert!(!current.slots.contains_key(&active.key()), "prior owner/scope receipt warmed the current key");
            assert!(current.slots.contains_key(&(11, 100, "english".into())));
        }
    }

    #[test]
    fn w17_scoped_news_language_and_same_owner_retirement() {
        let mut cache = Cache::default();
        let Request::ScopedNews(en) = cache.request_news(11, 42, "english", NEWS_LIST, false).unwrap() else { panic!("scoped") };
        let Request::ScopedNews(zh) = cache.request_news(11, 42, "schinese", NEWS_LIST, false).unwrap() else { panic!("scoped") };
        cache.apply(&Response::ScopedNews { ticket: en.clone(), result: Ok(news_rows(20)) });
        assert!(cache.news_read(11, 42, "schinese", NEWS_LIST, false).wait.is_some());
        assert!(cache.news_read(12, 42, "english", NEWS_LIST, false).result.is_none());
        cache.retire_news(); // same-account LoggedIn / reconnect boundary
        let Request::ScopedNews(fresh) = cache.request_news(11, 42, "schinese", NEWS_LIST, false).unwrap() else { panic!("scoped") };
        assert_ne!(fresh.scope, zh.scope);
        cache.apply(&Response::ScopedNews { ticket: zh, result: Ok(news_rows(20)) });
        cache.apply(&Response::News { app_id: 42, result: Ok(news_rows(20)) }); // legacy demo only
        assert!(cache.news_read(11, 42, "schinese", NEWS_LIST, false).result.is_none());
        assert!(cache.news_read(11, 42, "schinese", NEWS_LIST, false).wait.is_some());
        assert!(cache.news_read(11, 42, "schinese", NEWS_LIST, true).result.is_some());
        cache.apply(&Response::ScopedNews { ticket: fresh, result: Ok(vec![]) });
        assert!(cache.news_read(11, 42, "schinese", NEWS_LIST, false).result.as_deref().unwrap().as_ref().unwrap().is_empty());
    }

    #[test]
    fn w17_scoped_news_status_cooldown_timeout_and_retry_ticket() {
        let start = Instant::now();
        let mut book = NewsBook::default();
        let t = book.begin(11, 42, "english", NEWS_SUMMARY, false, start).unwrap();
        book.complete(&t, &Err(NewsFailure::http(429, Some("90"))), start);
        assert_eq!(book.read(&t.key(), NEWS_LIST, start).retry_wait, Some(Duration::from_secs(90)));
        assert!(book.begin(11, 42, "english", NEWS_LIST, true, start + Duration::from_secs(89)).is_none());
        let later = start + Duration::from_secs(90);
        let retry = book.begin(11, 42, "english", NEWS_LIST, true, later).unwrap();
        let expired = later + NEWS_TIMEOUT;
        let read = book.read(&retry.key(), NEWS_LIST, expired);
        assert!(read.wait.is_none() && read.result.as_deref().unwrap().is_err());
        let latest = book.begin(11, 42, "english", NEWS_LIST, true, expired).unwrap();
        book.complete(&retry, &Ok(news_rows(20)), expired);
        assert!(book.read(&latest.key(), NEWS_LIST, expired).wait.is_some());
        book.complete(&latest, &Err(NewsFailure::http(451, None)), expired);
        let denied = book.read(&latest.key(), NEWS_LIST, expired);
        assert!(denied.region && !denied.can_retry());
        assert!(book.begin(11, 42, "english", NEWS_LIST, true, expired + Duration::from_secs(3600)).is_none());
        assert_eq!(NewsFailure::http(429, None).retry_after, Some(Duration::from_secs(60)));
        assert!(!NewsFailure::http(503, None).region);
    }

    #[test]
    fn w17_scoped_news_parser_rejects_malformed_distinguishes_legal_empty() {
        for bad in [
            serde_json::json!({}),
            serde_json::json!({"appnews": {"newsitems": null}}),
            serde_json::json!({"appnews": {"newsitems": {}}}),
            serde_json::json!({"appnews": {"newsitems": [null]}}),
            serde_json::json!({"appnews": {"newsitems": [{"gid":"bad","title":"x","contents":""}]}}),
            serde_json::json!({"appnews": {"newsitems": [{"gid":"10","title":"x"}]}}),
            serde_json::json!({"appnews": {"appid": 43, "newsitems": []}}),
        ] { assert!(parse_news(42, NEWS_LIST, &bad).is_err(), "{bad}"); }
        assert!(parse_news(42, NEWS_LIST, &serde_json::json!({"appnews": {"appid": 42, "newsitems": []}})).unwrap().is_empty());
        let good = serde_json::json!({"appnews": {"appid": 42, "newsitems": [
            {"gid":"12","title":"fixture","contents":"{STEAM_CLAN_IMAGE}/x","date":1}
        ]}});
        let list = parse_news(42, NEWS_LIST, &good).unwrap();
        assert_eq!(list[0].id, "12");
        assert!(list[0].contents.contains("clan.akamai.steamstatic.com"));
    }

    #[test]
    fn w52_news_parser_rejects_explicit_cross_app_or_invalid_items_before_limit() {
        for foreign in [
            serde_json::json!(43),
            serde_json::json!("43"),
            serde_json::json!(null),
            serde_json::json!(false),
            serde_json::json!(-1),
            serde_json::json!(42.0),
            serde_json::json!(""),
            serde_json::json!(" 42"),
            serde_json::json!("18446744073709551616"),
            serde_json::json!({}),
        ] {
            let page = serde_json::json!({"appnews": {"appid": 42, "newsitems": [
                {"gid": "12", "title": "matching", "contents": "", "appid": 42},
                {"gid": "13", "title": "untrusted", "contents": "", "appid": foreign},
            ]}});
            // A bad item must not turn into a successful list by being beyond count.
            assert!(parse_news(42, 1, &page).is_err(), "{page}");
        }
    }

    #[test]
    fn w52_news_parser_preserves_matching_numeric_string_and_omitted_appids() {
        let mixed = serde_json::json!({"appnews": {"appid": "42", "newsitems": [
            {"gid": "12", "title": "numeric", "contents": "", "appid": 42},
            {"gid": "13", "title": "string", "contents": "", "appid": "42"},
            {"gid": "14", "title": "aggregate", "contents": ""},
        ]}});
        let all = parse_news(42, NEWS_LIST, &mixed).unwrap();
        assert_eq!(all.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["12", "13", "14"]);
        let limited = parse_news(42, 2, &mixed).unwrap();
        assert_eq!(limited.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["12", "13"]);

        let no_outer_id = serde_json::json!({"appnews": {"newsitems": [
            {"gid": "14", "title": "aggregate", "contents": ""},
        ]}});
        assert_eq!(parse_news(42, NEWS_LIST, &no_outer_id).unwrap()[0].id, "14");
        for empty in [
            serde_json::json!({"appnews": {"newsitems": []}}),
            serde_json::json!({"appnews": {"appid": "42", "newsitems": []}}),
        ] {
            assert!(parse_news(42, NEWS_LIST, &empty).unwrap().is_empty(), "{empty}");
        }
    }
}
