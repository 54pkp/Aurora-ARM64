//! Interactive gamepad-friendly Big Picture Workshop screen:
//! Browse, Subscribed, and Session History tabs, OSK search, item detail
//! preview with required dependencies, and Subscribe / Unsubscribe / Sync actions.
use super::super::{osk, steam_skin::SpPalette};
use super::{BigPicture, Frame, Page, Place, compact_row, heading, paint};
use crate::app::native_workshop_catalog::{CatalogReceipt, QueryKey};
use client::{
    Command, Event, WorkshopMutationTicket,
    hub::{self, Response, WorkshopItemFailure, WorkshopItemTicket},
    read_cache::ReadCache,
    workshop::{
        FavoriteFailure, FavoriteOp, FavoriteRequest, FavoriteResult, FavoriteScope,
        UserVote, VoteDirection, VoteFailure, VoteOp, VoteRequest, VoteResult, VoteScope,
        ItemTransfer, SyncBlock, SyncCopy, SyncResult, SyncTicket, SyncTrigger, TransferCopyView, WORKSHOP_VOTE_TIMEOUT,
    },
};
use egui::{Align2, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use model::{AppId, SteamId, WorkshopEntry};
use ui::{icons, widgets as w};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, sync::mpsc, time::{Duration, Instant}};

const CATALOG_PAGE_SIZE: u64 = 30;
use crate::app::NATIVE_WORKSHOP_REQUEST_BASE as WORKSHOP_REQ_BASE;

mod management;
use management::{DependencyEvidence, DependencyFilter, MembershipCheck, PriorReceipt, Unconfirmed};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WorkshopTab {
    #[default]
    Browse,
    Subscribed,
    History,
}

impl WorkshopTab {
    fn label(self) -> &'static str {
        match self {
            Self::Browse => t!("Browse"),
            Self::Subscribed => t!("Subscribed"),
            Self::History => t!("History"),
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Browse => Self::Subscribed,
            Self::Subscribed => Self::History,
            Self::History => Self::Browse,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Browse => Self::History,
            Self::Subscribed => Self::Browse,
            Self::History => Self::Subscribed,
        }
    }
}

#[derive(Clone, Copy)]
enum CatalogSearchAction {
    Submit,
    Clear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WorkshopSort {
    #[default]
    Popular,
    Recent,
    TopRated,
    MostSubscribed,
}

impl WorkshopSort {
    const ALL: [Self; 4] = [Self::Popular, Self::Recent, Self::TopRated, Self::MostSubscribed];

    fn label(self) -> &'static str {
        match self {
            Self::Popular => t!("Popular"),
            Self::Recent => t!("Recent"),
            Self::TopRated => t!("Top rated"),
            Self::MostSubscribed => t!("Most subscribed"),
        }
    }

    /// `(EPublishedFileQueryType, days)` pair matching Steam's Workshop API.
    fn query(self) -> (u32, u32) {
        match self {
            Self::Popular => (3, 7),
            Self::Recent => (1, 0),
            Self::TopRated => (0, 0),
            Self::MostSubscribed => (9, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangeError {
    Subscribe,
    Unsubscribe,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DependencyCoverage {
    #[default]
    Unchecked,
    Complete,
    Empty,
    Incomplete,
}

const CHANGE_NOTES_LIMIT: usize = 10;
const CHANGE_NOTE_TEXT_LIMIT: usize = 240;
const CHANGE_NOTE_RAW_LIMIT: usize = 1024;
const DETAIL_VISIBLE_CHANGE_NOTES: usize = 3;
const MISSING_DEP_TITLE_LIMIT: usize = 48;
const MISSING_DEP_LINE_CHARS: usize = 72;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ChangeNoteRecord {
    time: u64,
    text: String,
}

#[derive(Default)]
struct Record {
    app: AppId,
    title: String,
    description: String,
    size: u64,
    updated: u64,
    change_total: u32,
    change_notes: Vec<ChangeNoteRecord>,
    creator: SteamId,
    public_votes: Option<CommunityVotes>,
    related: Vec<(u64, String)>,
    dependencies: DependencyCoverage,
    // Only positive, scoped reads are subscription evidence; missing
    // time_subscribed does not prove an unsubscribe.
    positive_subscribed: bool,
    detail_cached: bool,
    change: Option<bool>,
    change_error: Option<ChangeError>,
    download: Option<bool>,
    pending: Option<WorkshopMutationTicket>,
    kept_files: bool,
    auto_parent: Option<WorkshopMutationTicket>,
    auto_pending: Option<SyncTicket>,
    auto_latest: u64,
    retired_manual_attempt: u64,
    auto_notice: Option<SyncFailure>,
}

impl Record {
    fn display_title<'a>(&'a self, fallback: &'a str) -> &'a str {
        if self.title.is_empty() { fallback } else { &self.title }
    }

    fn subscription(&self) -> Option<bool> {
        self.change.or(self.positive_subscribed.then_some(true))
    }

    fn observe_subscription_positive(&mut self) {
        self.positive_subscribed = true;
        // The latest exact positive resolves an earlier unconfirmed
        // Subscribe outcome; retain an unrelated failed Unsubscribe notice.
        if self.change_error == Some(ChangeError::Subscribe) {
            self.change_error = None;
        }
        if self.change == Some(false) {
            // A later positive read supersedes the old confirmed removal.
            // Keep the historical Keep-files receipt separate from current
            // membership, and do not present an old transfer as a new one.
            self.change = None;
            self.download = None;
        }
    }

    fn summary(&self) -> &'static str {
        if let Some(notice) = self.change_error_notice() {
            return notice;
        }
        if self.subscription() == Some(false) && self.kept_files {
            t!("Unsubscribed. Local files were kept.")
        } else if self.subscription() == Some(false) {
            t!("Unsubscribed")
        } else if self.download == Some(false) {
            t!("Last download failed")
        } else if self.subscription().is_none() && self.download == Some(true) {
            t!("Last download succeeded")
        } else {
            self.status()
        }
    }

    fn change_error_notice(&self) -> Option<&'static str> {
        match self.change_error {
            Some(ChangeError::Subscribe) => Some(t!("Subscribe result not confirmed.")),
            Some(ChangeError::Unsubscribe) => Some(t!("Unsubscribe result not confirmed.")),
            None => None,
        }
    }

    fn status(&self) -> &'static str {
        match self.subscription() {
            Some(true) => t!("Subscribed"),
            Some(false) => t!("Unsubscribed"),
            None => t!("Subscription unknown"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ListAnchor {
    owner: SteamId,
    app: AppId,
    item: u64,
    neighbor: Option<u64>,
}

// Navigation only: do not carry catalogue entries, receipts, focus geometry,
// or an activation across a reconnect.
#[derive(Clone, Copy)]
struct CatalogReconnectReturn {
    tab: WorkshopTab,
    page: u32,
    anchor: ListAnchor,
    previous_neighbor: Option<u64>,
}

impl CatalogReconnectReturn {
    fn capture(
        live: (WorkshopTab, SteamId, AppId),
        accepted_page: Option<u32>,
        opener: Option<(WorkshopTab, u32, ListAnchor)>,
        secondary: Option<(SteamId, AppId, u64, u64)>,
        carried: Option<Self>,
    ) -> Option<Self> {
        let (tab, owner, app) = live;
        let page = accepted_page?;
        if !matches!(tab, WorkshopTab::Browse | WorkshopTab::Subscribed) || owner == 0 || app == 0 || page == 0 {
            return None;
        }
        if let Some((saved_tab, saved_page, anchor)) = opener
            && (saved_tab, saved_page, anchor.owner, anchor.app) == (tab, page, owner, app)
            && anchor.item != 0
        {
            let previous_neighbor = secondary
                .filter(|&(o, a, i, _)| (o, a, i) == (owner, app, anchor.item))
                .map(|(_, _, _, previous)| previous);
            return Some(Self { tab, page, anchor, previous_neighbor });
        }
        // A second disconnect while awaiting the replacement page does
        // not invalidate the purely navigational, still-scoped opener.
        carried.filter(|saved| {
            (saved.tab, saved.page, saved.anchor.owner, saved.anchor.app) == (tab, page, owner, app)
        })
    }

    fn keeps_focus(self, live: (WorkshopTab, SteamId, AppId), current: Option<Id>, back: Id) -> bool {
        let (tab, owner, app) = live;
        (tab, owner, app) == (self.tab, self.anchor.owner, self.anchor.app)
            && current.is_none_or(|id| id == back || id == catalog_row_id(owner, app, tab, self.anchor.item))
    }

    fn target(self, ids: &[u64]) -> Option<u64> {
        [Some(self.anchor.item), self.anchor.neighbor, self.previous_neighbor]
            .into_iter().flatten().find(|id| ids.contains(id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CatalogFocus {
    tab: WorkshopTab,
    page: u32,
    revision: u64,
    index: usize,
    anchor: ListAnchor,
}

impl CatalogFocus {
    fn needs_reveal(self, tab: WorkshopTab, page: u32, owner: SteamId, app: AppId,
        revision: u64, ids: &[u64], current: Option<Id>) -> bool {
        (self.tab,self.page,self.anchor.owner,self.anchor.app)==(tab,page,owner,app)
            && current==Some(catalog_row_id(owner,app,tab,self.anchor.item))
            && (self.revision!=revision
                || ids.iter().position(|id|*id==self.anchor.item)!=Some(self.index))
    }
}

// Remember only the edge we followed. The parent's title for a dependency
// is not an independent Workshop record or evidence of a subscription.
#[derive(Clone, Copy, PartialEq, Eq)]
struct DependencyLink {
    app: AppId,
    parent: u64,
    child: u64,
}

// A local inventory is evidence of files, never of a user's subscription.
#[derive(Default)]
struct LocalInventory {
    installed: BTreeSet<u64>,
    entries: BTreeSet<u64>,
    incomplete: bool,
}

impl LocalInventory {
    fn state(&self, id: u64) -> Option<bool> {
        if self.installed.contains(&id) { Some(true) }
        else if !self.incomplete && !self.entries.contains(&id) { Some(false) }
        else { None } // Present by name but not verified by the Workshop record.
    }

    fn scan(library: &Path, app: AppId) -> Option<Self> {
        let record = client::workshop::workshop_record_path(library, app);
        Self::scan_at(library, app, record.as_deref())
    }

    fn scan_at(library: &Path, app: AppId, record: Option<&Path>) -> Option<Self> {
        let view = client::workshop::read_workshop_inventory(library, app, record)?;
        Some(Self { installed: view.installed, entries: view.entries, incomplete: view.incomplete })
    }
}

// Detail copy distinguishes incomplete evidence from a check with no match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailLocalInstall {
    Pending,
    Verified,
    NotFound,
    Incomplete,
    RecordsUnverified,
}

impl DetailLocalInstall {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => t!("Checking local installation…"),
            Self::Verified => t!("Local installation verified"),
            Self::NotFound => t!("No local installation found"),
            Self::Incomplete => t!("Local installation verification incomplete"),
            Self::RecordsUnverified => t!("Local records not verified"),
        }
    }
}

// One cached (app, library), with at most one read-only inventory scan in flight.
// A retired key/epoch cannot deliver its result into a different view.
#[derive(Default)]
struct LocalInventoryCache {
    key: Option<(AppId, PathBuf)>,
    epoch: u64,
    waiting: Option<(u64, mpsc::Receiver<Option<LocalInventory>>)>,
    ready: bool,
    result: Option<LocalInventory>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryLocalScan {
    Unavailable,
    Checking,
    Retry,
    Refresh,
}

impl HistoryLocalScan {
    fn can_refresh(self) -> bool {
        matches!(self, Self::Retry | Self::Refresh)
    }

    fn label(self) -> &'static str {
        if self == Self::Retry { t!("Retry") } else { t!("Refresh") }
    }
}

impl LocalInventoryCache {
    fn history_scan(&self, app: AppId) -> HistoryLocalScan {
        if !self.key.as_ref().is_some_and(|(active, _)| *active == app) {
            return HistoryLocalScan::Unavailable;
        }
        // A retired worker still occupies the single read slot until it drains.
        if !self.ready || self.waiting.is_some() {
            return HistoryLocalScan::Checking;
        }
        if self.result.is_some() { HistoryLocalScan::Refresh } else { HistoryLocalScan::Retry }
    }

    fn refresh_history(&mut self, app: AppId) -> bool {
        if !self.history_scan(app).can_refresh() {
            return false;
        }
        self.invalidate(app);
        true
    }

    fn snapshot(&self, app: AppId) -> Option<&LocalInventory> {
        self.key.as_ref().filter(|(a, _)| *a == app)?;
        self.result.as_ref()
    }

    fn pending(&self, app: AppId) -> bool {
        !self.ready && self.key.as_ref().is_some_and(|(active, _)| *active == app)
            && self.waiting.as_ref().is_some_and(|(epoch, _)| *epoch == self.epoch)
    }

    fn invalidate(&mut self, app: AppId) {
        if self.key.as_ref().is_some_and(|(a, _)| *a == app) {
            self.reset();
        }
    }

    fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.ready = false;
        self.result = None;
    }

    fn observe(&mut self, ctx: &egui::Context, app: AppId, library: Option<&Path>) {
        self.observe_with(ctx, app, library, LocalInventory::scan)
    }

    fn observe_with(&mut self, ctx: &egui::Context, app: AppId, library: Option<&Path>,
        scan: impl FnOnce(&Path, AppId) -> Option<LocalInventory> + Send + 'static) {
        if self.key.as_ref().map(|(a, p)| (*a, p.as_path())) != library.map(|p| (app, p)) {
            self.key = library.map(|p| (app, p.to_owned()));
            self.reset();
        }
        if let Some((epoch, rx)) = &self.waiting {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Disconnected) => None,
                Err(mpsc::TryRecvError::Empty) => return,
            };
            if *epoch == self.epoch {
                self.result = result;
                self.ready = true;
            }
            self.waiting = None;
        }
        if self.ready { return; }
        let Some((app, library)) = self.key.clone() else { return };
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        match std::thread::Builder::new().name("workshop-local-inventory".into()).spawn(move || {
            let _ = tx.send(scan(&library, app));
            ctx.request_repaint();
        }) {
            Ok(_) => self.waiting = Some((self.epoch, rx)),
            Err(_) => self.ready = true, // Unknown, retry on explicit refresh.
        }
    }
}

/// The transport ticket deliberately has no UI bits. Keep the actual page
/// visit and parent binding on this surface, where Back and re-entry are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct DetailVisit {
    owner: SteamId,
    launch_epoch: u64,
    app: AppId,
    item: u64,
    language: &'static str,
    page_epoch: u64,
    parent: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FavoriteStatus {
    #[default]
    Unknown,
    Pending(FavoriteOp),
    Ready(bool),
    Failed(FavoriteOp),
}
#[derive(Default)]
struct FavoriteVisit {
    visit: Option<DetailVisit>,
    status: FavoriteStatus,
    pending: Option<(Instant, tokio::sync::oneshot::Receiver<FavoriteResult>)>,
    activation: SubscriptionActivation,
}

impl FavoriteVisit {
    fn align(&mut self, visit: Option<DetailVisit>) {
        if self.visit != visit {
            *self = Self { visit, ..Default::default() };
        }
    }
    fn start(&mut self, visit: DetailVisit, op: FavoriteOp, now: Instant) -> Option<Command> {
        if self.visit != Some(visit) || self.pending.is_some() {
            return None;
        }
        let allowed = match (self.status, op) {
            (FavoriteStatus::Unknown | FavoriteStatus::Failed(_), FavoriteOp::Read) => true,
            (FavoriteStatus::Ready(actual), FavoriteOp::Set { expected, desired }) =>
                actual == expected && expected != desired,
            _ => false,
        };
        if !allowed { return None; }
        let scope = FavoriteScope { owner: visit.owner, launch_epoch: visit.launch_epoch,
            app: visit.app, item: visit.item };
        let (request, rx) = FavoriteRequest::new(scope, op)?;
        self.pending = Some((now + Duration::from_secs(22), rx));
        self.status = FavoriteStatus::Pending(op);
        Some(Command::WorkshopFavorite(request))
    }
    fn poll(&mut self, visit: DetailVisit, now: Instant) -> bool {
        use tokio::sync::oneshot::error::TryRecvError;
        if self.visit != Some(visit) { return false; }
        let FavoriteStatus::Pending(op) = self.status else { return false; };
        let Some((deadline, rx)) = self.pending.as_mut() else { return false; };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) if now < *deadline => return true,
            _ => Err(FavoriteFailure::Unconfirmed),
        };
        self.pending = None;
        self.status = match (op, result) {
            (FavoriteOp::Read, Ok(value)) => FavoriteStatus::Ready(value),
            (FavoriteOp::Set { desired, .. }, Ok(value)) if desired == value => FavoriteStatus::Ready(value),
            _ => FavoriteStatus::Failed(op),
        };
        false
    }
    fn readout(&self) -> (&'static str, Option<FavoriteOp>, Option<bool>) {
        match self.status {
            FavoriteStatus::Unknown | FavoriteStatus::Pending(FavoriteOp::Read) => (t!("Checking…"), None, None),
            FavoriteStatus::Pending(FavoriteOp::Set { .. }) => (t!("Saving…"), None, None),
            FavoriteStatus::Ready(actual) => (
                if actual { t!("Remove from Favorites") } else { t!("Add to Favorites") },
                Some(FavoriteOp::Set { expected: actual, desired: !actual }), Some(actual)),
            FavoriteStatus::Failed(_) => (t!("Retry"), Some(FavoriteOp::Read), None),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct VoteVisitKey { visit: DetailVisit, detail_attempt: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VoteReview { expected: UserVote, direction: VoteDirection }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum VoteStatus {
    #[default]
    Unknown,
    Pending(VoteOp),
    Ready(UserVote),
    Failed(VoteOp),
}

#[derive(Default)]
struct PersonalVoteVisit {
    key: Option<VoteVisitKey>,
    status: VoteStatus,
    pending: Option<(Instant, tokio::sync::oneshot::Receiver<VoteResult>)>,
    review: Option<VoteReview>,
    activation: [WorkshopActivation<VoteGesture>; 2],
    public_may_have_changed: bool,
}

impl PersonalVoteVisit {
    fn align(&mut self, key: Option<VoteVisitKey>) {
        if self.key != key { *self = Self { key, ..Default::default() }; }
    }

    fn read(&mut self, key: VoteVisitKey, now: Instant) -> Option<Command> {
        if !matches!(self.status, VoteStatus::Unknown | VoteStatus::Failed(_)) {
            return None;
        }
        self.start(key, VoteOp::Read, now)
    }

    fn review(&mut self, key: VoteVisitKey, direction: VoteDirection) -> bool {
        if self.key != Some(key) || self.review.is_some() { return false; }
        let VoteStatus::Ready(expected) = self.status else { return false; };
        if expected == UserVote::Voted(direction) { return false; }
        self.review = Some(VoteReview { expected, direction });
        self.activation = Default::default();
        true
    }

    fn confirm(&mut self, key: VoteVisitKey, review: VoteReview, now: Instant) -> Option<Command> {
        if self.key != Some(key) || self.review != Some(review)
            || self.status != VoteStatus::Ready(review.expected)
        {
            return None;
        }
        self.review = None;
        let command = self.start(key, VoteOp::Confirm {
            expected: review.expected, direction: review.direction,
        }, now)?;
        // The vote might have left the client even if its reply times out.
        // Mark the public readout as previously observed until detail refresh.
        self.public_may_have_changed = true;
        Some(command)
    }

    fn start(&mut self, key: VoteVisitKey, op: VoteOp, now: Instant) -> Option<Command> {
        if self.key != Some(key) || self.pending.is_some() { return None; }
        let visit = key.visit;
        let (request, rx) = VoteRequest::new(VoteScope {
            owner: visit.owner, launch_epoch: visit.launch_epoch, app: visit.app, item: visit.item,
            detail_attempt: key.detail_attempt,
        }, op)?;
        self.activation = Default::default();
        self.pending = Some((now + WORKSHOP_VOTE_TIMEOUT + Duration::from_secs(2), rx));
        self.status = VoteStatus::Pending(op);
        Some(Command::WorkshopVote(request))
    }

    fn poll(&mut self, key: VoteVisitKey, now: Instant) -> bool {
        use tokio::sync::oneshot::error::TryRecvError;
        if self.key != Some(key) { return false; }
        let (VoteStatus::Pending(op), Some((deadline, rx))) = (self.status, self.pending.as_mut()) else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) if now < *deadline => return true,
            _ => Err(VoteFailure::Unconfirmed),
        };
        self.pending = None;
        self.activation = Default::default();
        self.status = match (op, result) {
            (VoteOp::Read, Ok(vote)) => VoteStatus::Ready(vote),
            (VoteOp::Confirm { direction, .. }, Ok(vote)) if vote == UserVote::Voted(direction) =>
                VoteStatus::Ready(vote),
            _ => VoteStatus::Failed(op),
        };
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VoteAction {
    Choose(VoteDirection),
    Retry,
    Cancel(VoteReview),
    Confirm(VoteReview),
}

#[derive(Clone, Copy, PartialEq)]
struct VoteGesture {
    key: VoteVisitKey,
    action: VoteAction,
    bounds: Rect,
    clip: Rect,
}

impl WorkshopPressScope for VoteGesture {
    fn bounds(self) -> Rect { self.bounds }
}

enum DetailReadState {
    Pending,
    Received(Box<Result<hub::Item, WorkshopItemFailure>>),
    Ready,
    Failed(WorkshopItemFailure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailRefresh {
    Ready,
    Retry,
    Blocked,
}

struct DetailRead {
    visit: DetailVisit,
    ticket: WorkshopItemTicket,
    deadline: Instant,
    state: DetailReadState,
}

fn detail_failure_label(failure: WorkshopItemFailure) -> &'static str {
    match failure {
        WorkshopItemFailure::TimedOut => t!("request timed out"),
        WorkshopItemFailure::Missing => t!("This item doesn't exist or was removed."),
        WorkshopItemFailure::Private => t!("This item is private or friends-only."),
        WorkshopItemFailure::Rejected | WorkshopItemFailure::Hidden | WorkshopItemFailure::Unavailable => {
            t!("Last Workshop check failed.")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncFailure {
    Check,
    Incomplete,
    Partial,
    Blocked(SyncBlock),
}

impl SyncFailure {
    fn label(self) -> &'static str {
        match self {
            Self::Check => t!("Last Workshop check failed."),
            // Reports omit up-to-date items, so no downloads does not mean
            // that every subscription failed.
            Self::Incomplete => t!("Workshop sync did not complete."),
            Self::Partial => t!("Some Workshop items failed to sync."),
            Self::Blocked(SyncBlock::NoInstall) => t!("Workshop sync skipped: no installed copy."),
            Self::Blocked(SyncBlock::Ambiguous) => t!("Workshop sync skipped: more than one installed copy."),
            Self::Blocked(SyncBlock::ScanUnknown) => t!("Workshop sync unavailable: library scan is incomplete. Refresh to check again."),
            Self::Blocked(SyncBlock::Stale) => t!("Workshop sync stopped: the installed copy changed. Refresh to check again."),
            Self::Blocked(SyncBlock::Unconfirmed) => t!("Workshop sync result is not confirmed."),
            Self::Blocked(SyncBlock::Failed) => t!("Last Workshop check failed."),
        }
    }

    fn receipt(result: &SyncResult) -> Option<Self> {
        match result {
            Err(block) => Some(Self::Blocked(*block)),
            Ok(report) if report.failed.is_empty() => None,
            Ok(report) if report.downloaded.is_empty() => Some(Self::Incomplete),
            Ok(_) => Some(Self::Partial),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct SyncProbeKey {
    owner: SteamId,
    login: u64,
    app: AppId,
    local_revision: u64,
}

struct SyncProbe {
    key: SyncProbeKey,
    expires: Instant,
    pending: Option<mpsc::Receiver<Result<SyncCopy, SyncBlock>>>,
    result: Option<Result<SyncCopy, SyncBlock>>,
}

impl SyncProbe {
    fn start(key: SyncProbeKey, root: PathBuf, now: Instant, ctx: &egui::Context) -> Self {
        let (send, recv) = mpsc::channel();
        let ctx = ctx.clone();
        let thread = std::thread::Builder::new().name("workshop-sync-probe".into()).spawn(move || {
            let _ = send.send(SyncCopy::scan(&root, key.app));
            ctx.request_repaint();
        });
        let failed = thread.is_err();
        Self { key, expires: now + Duration::from_secs(30),
            pending: if failed { None } else { Some(recv) },
            result: if failed { Some(Err(SyncBlock::ScanUnknown)) } else { None } }
    }

    fn poll(&mut self, now: Instant, ctx: &egui::Context) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => { self.result = Some(result); self.pending = None; }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.result = Some(Err(SyncBlock::ScanUnknown));
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(200).min(self.expires.saturating_duration_since(now)));
                }
            }
        }
    }
}

// One UI-local ordered clock is shared with native query/detail attempts.
// The backend mutation ticket identifies the attempt, not its ordering versus
// a read. Both issuing and settling a mutation fence earlier reads.
#[derive(Clone, Copy)]
struct SubscriptionBarrier {
    order: u64,
    pending: Option<WorkshopMutationTicket>,
    deadline: Option<Instant>,
    prior: PriorReceipt,
    unconfirmed: Option<Unconfirmed>,
}

const MAX_SUBSCRIPTION_BARRIERS: usize = 96;

#[derive(Default)]
pub(crate) struct History {
    local_inventory: LocalInventoryCache,
    list_geometry: Option<ListGeometryWitness>,
    owner: SteamId,
    language: &'static str,
    disconnected: bool,
    items: ReadCache<u64, Record, 96>,
    sync_failures: ReadCache<AppId, SyncFailure, 32>,
    blocked: ReadCache<(AppId, u64), WorkshopItemFailure, 96>,
    list_anchor: Option<ListAnchor>,
    catalog_return: Option<(WorkshopTab, u32, ListAnchor)>,
    catalog_reconnect_return: Option<CatalogReconnectReturn>,
    catalog_fallback_neighbor: Option<(SteamId, AppId, u64, u64)>,
    catalog_focus: Option<CatalogFocus>,
    browse_revision: u64,
    sub_revision: u64,
    history_focus_index: Option<usize>,
    list_activation: ListActivation,
    pager_activation: ListActivation,
    local_page: u32,
    dependency: Option<DependencyLink>,
    dependency_path: Vec<u64>,
    dependency_activation: DependencyActivation,
    restore_on_list: bool,
    // Interactive catalog / search / action state (scoped to `catalog_app` and `owner`).
    active_tab: WorkshopTab,
    dependency_filter: DependencyFilter,
    sort: WorkshopSort,
    catalog_app: AppId,
    // Private draft; only explicit Submit or Clear may change the query ticket.
    search_text: String,
    submitted_search: String,
    search_osk_open: bool,
    search_osk_visit: Option<(SteamId, AppId, u64)>,
    search_back_frame: Option<u64>,
    next_req: u64,
    subscription_barriers: BTreeMap<(AppId, u64), SubscriptionBarrier>,
    subscription_retired_floor: u64,
    membership_check: Option<MembershipCheck>,
    membership_check_failed: Option<DetailVisit>,
    browse_page: u32,
    // Navigation only. Until a fresh reply, this is not evidence that any
    // row was shown on the recovered transport.
    browse_resume_page: Option<u32>,
    browse_total: u64,
    browse_items: Vec<WorkshopEntry>,
    browse_receipt: CatalogReceipt,
    sub_page: u32,
    // Navigation intent only: no rows, focus proof or action authority survive reopening.
    sub_resume_page: Option<u32>,
    // The actor sends Online, then echoes LoggedIn for the same transport
    // recovery. A plain LoggedIn without this transition is a new login.
    reconnect_login_echo: bool,
    sub_total: u64,
    sub_items: Vec<WorkshopEntry>,
    sub_receipt: CatalogReceipt,
    detail_read: Option<DetailRead>,
    favorite: FavoriteVisit,
    personal_vote: PersonalVoteVisit,
    description_page: Option<(Id, usize)>,
    detail_launch_epoch: u64,
    confirm_unsubscribe: Option<UnsubscribeReview>,
    manual_sync_activation: WorkshopActivation<ManualSyncPress>,
    manual_syncs: BTreeMap<AppId, SyncTicket>,
    transfer_local_revision: Option<u64>,
    transfer_retired: u64,
    manual_sync_status: ReadCache<AppId, Option<SyncFailure>, 32>,
    sync_probe: Option<SyncProbe>,
    subscription_activation: SubscriptionActivation,
    qa_frame: Option<QaFrame>,
}

// QA projects only these fixed actions, never the painted strings or the
// account, app and item inputs used to generate the internal egui IDs.
#[derive(Clone, Copy)]
enum QaAction {
    Back, Sync, Refresh, CheckSubscription, Browse, Subscribed, History, Search, ClearSearch, Sort, DependencyFilter,
    LocalInventory, Item, PreviousPage, NextPage, Subscribe, Unsubscribe, Dependency,
    CancelUnsubscribe, ConfirmUnsubscribe, Favorite, RetryFavorite,
    VoteUp, VoteDown, VoteRetry, VoteCancel, VoteConfirm,
}

impl QaAction {
    fn codes(self) -> (&'static str, &'static str) {
        match self {
            Self::Back => ("workshop.back", "Back"),
            Self::Sync => ("workshop.sync", "Sync all subscriptions for this game"),
            Self::Refresh => ("workshop.refresh", "Refresh"),
            Self::CheckSubscription => ("workshop.check-subscription", "Check subscription"),
            Self::DependencyFilter => ("workshop.dependency-filter", "Filter requirements"),
            Self::Browse => ("workshop.tab.browse", "Browse"),
            Self::Subscribed => ("workshop.tab.subscribed", "Subscribed"),
            Self::History => ("workshop.tab.history", "History"),
            Self::Search => ("workshop.search", "Search"),
            Self::ClearSearch => ("workshop.clear_search", "Clear search"),
            Self::Sort => ("workshop.sort", "Sort"),
            Self::LocalInventory => ("workshop.local_inventory", "Installed locally"),
            Self::Item => ("workshop.open_item", "Open item"),
            Self::PreviousPage => ("workshop.previous_page", "Previous page"),
            Self::NextPage => ("workshop.next_page", "Next page"),
            Self::Subscribe => ("workshop.subscribe", "Subscribe"),
            Self::Unsubscribe => ("workshop.unsubscribe", "Unsubscribe"),
            Self::Dependency => ("workshop.open_dependency", "Open required item"),
            Self::CancelUnsubscribe => ("workshop.confirm.cancel", "Cancel"),
            Self::ConfirmUnsubscribe => ("workshop.confirm.keep", "Unsubscribe and keep local files"),
            Self::Favorite => ("workshop.favorite", "Favorite"),
            Self::RetryFavorite => ("workshop.favorite.retry", "Retry"),
            Self::VoteUp => ("workshop.vote.up", "Upvote"),
            Self::VoteDown => ("workshop.vote.down", "Downvote"),
            Self::VoteRetry => ("workshop.vote.retry", "Check my vote"),
            Self::VoteCancel => ("workshop.vote.cancel", "Cancel vote"),
            Self::VoteConfirm => ("workshop.vote.confirm", "Confirm vote"),
        }
    }
}

#[derive(Default)]
struct QaFrame {
    page: Option<(SteamId, AppId, Option<u64>)>,
    actions: Vec<(Id, QaAction)>,
    obscured: bool,
}

fn qa_record(frame: Option<&mut QaFrame>, ui: &Ui, id: Id, action: QaAction, hit: &super::Hit) {
    if let Some(frame) = frame.filter(|f| f.page.is_some() && !f.obscured)
        && ui.is_enabled()
        && let Some(response) = hit.response.as_ref()
        && response.rect.is_positive()
    {
        // Explicit labels are fixed action names; never publish painted
        // item titles, account/app/item IDs, or search text. The Workshop
        // static ROOT projection remains the primary path on Odin; do not
        // enable generic capture for this private page.
        crate::bigpicture::qa_state::record_focus_label(id, response.rect, action.codes().1);
        frame.actions.push((id, action));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessState {
    Ready,
    Unauthenticated,
    AccountChanged,
    Invalid,
}

fn access_state(
    exiting: bool,
    demo: bool,
    viewer: Option<SteamId>,
    page_owner: SteamId,
    app: AppId,
    allowed: bool,
) -> AccessState {
    if exiting || app == 0 {
        return AccessState::Invalid;
    }
    if viewer.is_some_and(|v| v != page_owner) {
        return AccessState::AccountChanged;
    }
    if demo || viewer.is_none() || page_owner == 0 || !allowed {
        return AccessState::Unauthenticated;
    }
    AccessState::Ready
}

fn connection_notice(link: &client::Link) -> Option<&'static str> {
    match link {
        client::Link::Online => None,
        client::Link::Reconnecting { .. } => Some(t!("Reconnecting. Workshop updates will resume when online.")),
        client::Link::Offline => Some(t!("Offline. Showing cached Workshop records only.")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnsubscribeChoice {
    Cancel,
    Keep,
}

impl UnsubscribeChoice {
    const ALL: [Self; 2] = [Self::Cancel, Self::Keep];

    fn label(self) -> &'static str {
        match self {
            Self::Cancel => t!("Cancel"),
            Self::Keep => t!("Unsubscribe and keep local files"),
        }
    }

    fn review_label(self, target: UnsubscribeTarget) -> String {
        match self {
            Self::Cancel => self.label().to_owned(),
            Self::Keep => format!("{} · #{}", self.label(), target.item),
        }
    }

    fn focus_id(self, target: UnsubscribeTarget) -> Id {
        let key = match self {
            Self::Cancel => "ws-unsub-cancel",
            Self::Keep => "ws-unsub-keep",
        };
        Id::unique((key, target.owner, target.app, target.item))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UnsubscribeTarget {
    owner: SteamId,
    app: AppId,
    item: u64,
}

// Review navigation survives a different item's catalog invalidation, but
// its original membership evidence never does. Bind any recovery read to
// the opened confirmation visit, not merely the reusable sentinel route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UnsubscribeReview {
    target: UnsubscribeTarget,
    visit: DetailVisit,
    rechecking: bool,
    recheck_positive: Option<u64>,
}

enum UnsubscribeDecision {
    Cancel,
    Send(Command),
}

#[allow(clippy::too_many_arguments)]
fn draw_unsubscribe_confirmation(
    ui: &Ui,
    focus: &mut crate::bigpicture::focus::Focus,
    theme: &ui::Theme,
    steam: bool,
    start: egui::Pos2,
    width: f32,
    scale: f32,
    target: UnsubscribeTarget,
    target_title: &str,
    access: AccessState,
    online: bool,
    active: bool,
    mut qa: Option<&mut QaFrame>,
) -> (f32, Option<UnsubscribeDecision>) {
    let (background, button, outline, normal_ink, muted_ink, highlight) = if steam {
        (
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_7,
            SpPalette::GREYNEUTRAL_8,
            SpPalette::HIGH_EMPHASIS,
            SpPalette::FIELD_LABEL,
            SpPalette::FOCUS_BG,
        )
    } else {
        (
            theme.surface,
            theme.raised,
            theme.border,
            theme.text,
            theme.text_faint,
            theme.surface_hover,
        )
    };
    let p = ui.painter();
    let padding = (12.0 * scale).min(width * 0.1);
    let button_width = (width - 2.0 * padding).max(1.0);
    let button_x = start.x + padding;
    let radius = paint::radius(if steam { 2.0 * scale } else { 12.0 * scale });
    // The confirmation replaces the detail page. Identify its target in
    // the review and in Keep itself, which must be readable to activate.
    let mut heading_job = egui::text::LayoutJob::simple(
        format!("{} · #{}", t!("Unsubscribe"), target.item),
        w::font_semibold(17.0 * scale),
        egui::Color32::WHITE,
        button_width,
    );
    heading_job.wrap.break_anywhere = true;
    let heading = p.layout_job(heading_job);
    let heading_position = pos2(button_x, start.y + padding);
    let heading_rect = Rect::from_min_size(heading_position, heading.size());
    let can_choose = online
        && access == AccessState::Ready
        && target.owner != 0
        && target.app != 0
        && target.item != 0;
    let title = (!target_title.is_empty()).then(|| {
        let mut job = egui::text::LayoutJob::simple(
            target_title.to_owned(),
            w::font_semibold(14.0 * scale),
            egui::Color32::WHITE,
            button_width,
        );
        job.wrap.break_anywhere = true;
        job.wrap.max_rows = 2;
        p.layout_job(job)
    });
    let title_position = pos2(button_x, heading_rect.bottom() + padding * 0.5);
    let mut y = title.as_ref().map_or(heading_rect.bottom(), |text| title_position.y + text.size().y)
        + padding;
    let mut rows = Vec::with_capacity(UnsubscribeChoice::ALL.len());
    for choice in UnsubscribeChoice::ALL {
        // Active is false during a directional move. Keep valid controls
        // registered then, but skip the unavailable confirm so an offline
        // A press can never look like a native confirmation.
        let enabled = choice == UnsubscribeChoice::Cancel || can_choose;
        let ink = if enabled { normal_ink } else { muted_ink };
        let mut job = egui::text::LayoutJob::simple(
            choice.review_label(target),
            w::font_semibold(15.0 * scale),
            egui::Color32::WHITE,
            (button_width - 2.0 * padding).max(1.0),
        );
        job.wrap.break_anywhere = true;
        let text = p.layout_job(job);
        let height = (text.size().y + 2.0 * padding).max(paint::MIN_HIT_TARGET_PX);
        let rect = Rect::from_min_size(pos2(button_x, y), vec2(button_width, height));
        rows.push((choice, enabled, ink, rect, text));
        y += height + 6.0 * scale;
    }
    let bottom = y - 6.0 * scale + padding;
    let card = Rect::from_min_max(start, pos2(start.x + width, bottom));
    p.rect_filled(card, radius, background);
    p.rect_stroke(card, radius, Stroke::new(1.0, outline), StrokeKind::Inside);
    p.galley(heading_position, heading, normal_ink);
    if let Some(title) = title {
        p.with_clip_rect(card.intersect(ui.clip_rect())).galley(title_position, title, muted_ink);
    }

    let mut chosen = None;
    let mut conflicting = false;
    for (choice, enabled, ink, rect, text) in rows {
        let id = choice.focus_id(target);
        let hit = if enabled {
            focus.item(ui, id, rect, ui.clip_rect(), Place::Page)
        } else {
            inert_workshop_hit()
        };
        if hit.focused && steam {
            focus.hide_ring();
        }
        qa_record(qa.as_deref_mut(), ui, id, match choice {
            UnsubscribeChoice::Cancel => QaAction::CancelUnsubscribe,
            UnsubscribeChoice::Keep => QaAction::ConfirmUnsubscribe,
        }, &hit);
        let focused = hit.focused
            || hit
                .response
                .as_ref()
                .is_some_and(|r| r.is_pointer_button_down_on());
        let fill = if focused { highlight } else { button };
        let draw_ink = if steam && focused {
            if enabled { SpPalette::FOCUS_INK } else { SpPalette::GREYNEUTRAL_6 }
        } else {
            ink
        };
        p.rect_filled(rect, radius, fill);
        if !(steam && focused) {
            p.rect_stroke(rect, radius, Stroke::new(1.0, outline), StrokeKind::Inside);
        }
        let text_position = pos2(rect.left() + padding, rect.center().y - text.size().y * 0.5);
        let text_rect = Rect::from_min_size(text_position, text.size());
        let clip = rect.intersect(ui.clip_rect());
        let readable = !text.elided && clip.expand(0.5).contains_rect(text_rect);
        p.with_clip_rect(clip).galley(text_position, text, draw_ink);
        // A controller press already in flight cannot activate a clipped
        // or disabled option. Treat competing inputs as no decision.
        if hit.activated && active && enabled && readable {
            conflicting |= chosen.replace(choice).is_some();
        }
    }
    let decision = (!conflicting)
        .then_some(chosen)
        .flatten()
        .map(|choice| unsubscribe_choice(choice, target));
    (bottom, decision)
}

fn unsubscribe_choice(choice: UnsubscribeChoice, target: UnsubscribeTarget) -> UnsubscribeDecision {
    match choice {
            UnsubscribeChoice::Cancel => UnsubscribeDecision::Cancel,
            UnsubscribeChoice::Keep => UnsubscribeDecision::Send(Command::UnsubscribeWorkshop {
                app_id: target.app,
                file_id: target.item,
            }),
    }
}

fn title(s: &str) -> String {
    // The measured row owns visual wrapping; do not silently discard an
    // otherwise valid suffix before it can distinguish two similar titles.
    // Retain a bounded, sanitized display string for hostile input.
    const TITLE_LIMIT: usize = 256;
    let mut chars = s
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        .skip_while(|c| c.is_whitespace());
    let mut clean: String = chars.by_ref().take(TITLE_LIMIT).collect();
    clean.truncate(clean.trim_end().len());
    if chars.any(|c| !c.is_whitespace()) {
        clean.push('…');
    }
    clean
}

fn format_item_label(id: u64, name: &str) -> String {
    if name.is_empty() { format!("#{id}") } else { format!("#{id}  {name}") }
}

fn format_detail_header(id: u64, state: &str, name: &str) -> String {
    if name.is_empty() { format!("#{id} · {state}") } else { format!("#{id} · {state}  {name}") }
}

/// Detail identity, status and size must remain readable even if a bounded
/// workshop title wraps beyond three lines at compact/high UI scale. Generic
/// captions stay capped; the selected item's actual header grows the page.
fn workshop_detail_header_layout(
    p: &egui::Painter, width: f32, scale: f32, text: &str, color: egui::Color32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), w::font(19.0 * scale), color, width.max(1.0));
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

fn subscription_action_display(
    observed: Option<bool>,
    pending_subscribe: Option<bool>,
    unconfirmed: Option<Unconfirmed>,
) -> (bool, &'static str) {
    // A live detail or list reply may independently observe the new state
    // before the exact mutation receipt. The disabled in-flight or
    // unconfirmed control must preserve the requested attempt direction,
    // never inverting a failed Unsubscribe back to Subscribe.
    match pending_subscribe {
        Some(true) => (false, t!("Subscribing…")),
        Some(false) => (true, t!("Unsubscribing…")),
        None => match unconfirmed {
            Some(original) => (original.is_unsubscribe(), original.notice()),
            None if observed == Some(true) => (true, t!("Unsubscribe")),
            None => (false, t!("Subscribe")),
        },
    }
}

fn valid_workshop_timestamp(unix: u64) -> bool {
    unix != 0 && u32::try_from(unix).is_ok()
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{} KB", bytes / KB)
    } else if bytes > 0 {
        format!("{bytes} B")
    } else {
        String::new()
    }
}

fn clean_bounded_text(s: &str, limit: usize) -> String {
    let clean: String = s
        .chars()
        .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        .take(limit + 1)
        .collect();
    let cut = clean.char_indices().nth(limit).map(|(index, _)| index);
    let mut text = clean[..cut.unwrap_or(clean.len())]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cut.is_some() && !text.is_empty() {
        text.push('…');
    }
    text
}

fn clean_description(s: &str) -> String {
    clean_bounded_text(s, DESCRIPTION_LIMIT)
}

fn clean_change_note_text(raw: &str) -> String {
    use ui::steam_text::{Mode, Piece};
    let prefix: String = raw.chars().take(CHANGE_NOTE_RAW_LIMIT + 1).collect();
    if prefix.is_empty() {
        return String::new();
    }
    let raw_truncated = prefix.chars().nth(CHANGE_NOTE_RAW_LIMIT).is_some();
    let mut plain = String::new();
    for piece in ui::steam_text::parse(&prefix, Mode::Markup) {
        match piece {
            Piece::Text(text, style) | Piece::Emoji(_, text, style)
                if !style.spoiler && !style.faint => plain.push_str(&text),
            Piece::Break | Piece::Rule => plain.push(' '),
            _ => {}
        }
    }
    let mut plain = clean_bounded_text(&plain, CHANGE_NOTE_TEXT_LIMIT);
    if raw_truncated && !plain.is_empty() && !plain.ends_with('…') {
        plain.push('…');
    }
    plain
}

fn clean_change_notes(notes: &[hub::ChangeNote]) -> Vec<ChangeNoteRecord> {
    let mut cleaned = Vec::new();
    for note in notes.iter().take(CHANGE_NOTES_LIMIT * 4) {
        if cleaned.len() >= CHANGE_NOTES_LIMIT {
            break;
        }
        let time = if valid_workshop_timestamp(note.time) { note.time } else { 0 };
        let text = clean_change_note_text(&note.text);
        if time == 0 && text.is_empty() {
            continue;
        }
        cleaned.push(ChangeNoteRecord { time, text });
    }
    cleaned
}

fn format_updated_summary(updated: u64) -> Option<String> {
    valid_workshop_timestamp(updated).then(|| t!("Updated {date}", date = ui::date(updated)))
}

fn format_change_history_lines(change_total: u32, notes: &[ChangeNoteRecord]) -> Vec<String> {
    let total = change_total.max(notes.len() as u32);
    if total == 0 {
        return Vec::new();
    }
    let mut lines = Vec::with_capacity(1 + notes.len().min(DETAIL_VISIBLE_CHANGE_NOTES));
    lines.push(format!("{} · {}", t!("CHANGE NOTES"), t!("{n} in total", n = total)));
    for note in notes.iter().take(DETAIL_VISIBLE_CHANGE_NOTES) {
        match (valid_workshop_timestamp(note.time), !note.text.is_empty()) {
            (true, true) => lines.push(format!("{} — {}", t!("Update: {date}", date = ui::date(note.time)), note.text)),
            (true, false) => lines.push(t!("Update: {date}", date = ui::date(note.time))),
            (false, true) => lines.push(note.text.clone()),
            (false, false) => {}
        }
    }
    lines
}

fn format_missing_dependency_entry(id: u64, name: &str) -> String {
    let clean = clean_bounded_text(name, MISSING_DEP_TITLE_LIMIT);
    if clean.is_empty() {
        format!("#{id}")
    } else {
        format!("#{id} ({clean})")
    }
}

fn missing_dependency_summary_lines(
    missing_ids: &BTreeSet<u64>,
    related: &[(u64, String, &'static str)],
) -> Vec<String> {
    if missing_ids.is_empty() {
        return Vec::new();
    }
    let entries: Vec<String> = missing_ids
        .iter()
        .map(|&id| {
            let name = related
                .iter()
                .find(|(child, _, _)| *child == id)
                .map_or("", |(_, name, _)| name.as_str());
            format_missing_dependency_entry(id, name)
        })
        .collect();
    let mut lines = Vec::new();
    let mut group: Vec<&str> = Vec::new();
    let mut group_chars = 0usize;
    for entry in &entries {
        let len = entry.chars().count();
        let next_chars = if group.is_empty() { len } else { group_chars + 2 + len };
        if !group.is_empty() && (group.len() >= 3 || next_chars > MISSING_DEP_LINE_CHARS) {
            lines.push(t!("Missing required item IDs: {ids}", ids = group.join(", ")));
            group.clear();
            group_chars = 0;
        }
        group_chars = if group.is_empty() { len } else { group_chars + 2 + len };
        group.push(entry.as_str());
    }
    if !group.is_empty() {
        lines.push(t!("Missing required item IDs: {ids}", ids = group.join(", ")));
    }
    lines
}

const DESCRIPTION_LIMIT: usize = 4096;
const DESCRIPTION_PAGE_CHARS: usize = 240;

fn accepted_detail_description(item: &hub::Item) -> String {
    use ui::steam_text::{Mode, Piece};
    // Parse bounded signed markup for plain display only. Link targets,
    // images, stickers and spoiler spans are never followed or painted.
    let prefix: String = item.description.chars().take(DESCRIPTION_LIMIT + 1).collect();
    if prefix.is_empty() {
        return clean_description(&item.entry.description);
    }
    let truncated = prefix.chars().nth(DESCRIPTION_LIMIT).is_some();
    let mut plain = String::new();
    for piece in ui::steam_text::parse(&prefix, Mode::Markup) {
        match piece {
            Piece::Text(text, style) | Piece::Emoji(_, text, style)
                if !style.spoiler && !style.faint => plain.push_str(&text),
            Piece::Break | Piece::Rule => plain.push(' '),
            _ => {}
        }
    }
    let mut plain = clean_description(&plain);
    if truncated && !plain.is_empty() && !plain.ends_with('…') {
        plain.push('…');
    }
    plain
}

fn description_pages(mut text: &str) -> Vec<&str> {
    let mut pages = Vec::new();
    while !text.is_empty() {
        let Some((limit, _)) = text.char_indices().nth(DESCRIPTION_PAGE_CHARS) else {
            pages.push(text);
            break;
        };
        // Prefer a word boundary, but always advance across unbroken CJK/URLs.
        let cut = text[..limit].rfind(' ').filter(|&i| i >= limit / 2).unwrap_or(limit);
        pages.push(&text[..cut]);
        text = text[cut..].trim_start();
    }
    pages
}

// Keep the caption, enabled pager controls, and body on the same presented page.
// Only the next frame consumes an admitted turn.
#[allow(clippy::too_many_arguments)]
fn paint_description_page(
    ui: &mut Ui, x: f32, y: &mut f32, rw: f32, s: f32, ink: egui::Color32,
    pages: &[&str], index: usize,
    pager: impl FnOnce(&mut Ui, &mut f32, usize, usize) -> Option<usize>,
) -> usize {
    let mut next = index;
    let count = pages.len();
    if count > 1 && let Some(dir) = pager(ui, y, index, count) {
        next = match dir { 0 => index.saturating_sub(1), _ => (index + 1).min(count - 1) };
        ui.ctx().request_repaint();
    }
    let mut layout = egui::text::LayoutJob::simple(
        pages[index].to_owned(), w::font(17.0 * s), ink, rw.max(1.0));
    layout.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(layout);
    let height = galley.size().y;
    ui.painter().galley(pos2(x, *y), galley, ink);
    *y += height + 14.0 * s;
    next
}

/// Facts from the public PublishedFile vote counts, not a personal vote or
/// an inferred Steam star value. The provider collapses absent counts and
/// zero votes to the same pair, so neither may be reported as a known rating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CommunityVotes { up: u32, down: u32 }

impl CommunityVotes {
    fn reported(up: u32, down: u32) -> Option<Self> {
        (up != 0 || down != 0).then_some(Self { up, down })
    }
}

fn community_vote_summary(votes: Option<CommunityVotes>, last_known: bool) -> std::borrow::Cow<'static, str> {
    match votes {
        Some(CommunityVotes { up, down }) if last_known =>
            t!("Last known community votes: {up} up, {down} down", up = up, down = down).into(),
        Some(CommunityVotes { up, down }) =>
            t!("Community votes: {up} up, {down} down", up = up, down = down).into(),
        None => t!("Community rating unavailable").into(),
    }
}

fn catalog_page_count(total: u64) -> u32 {
    if total == 0 {
        1
    } else {
        total.div_ceil(CATALOG_PAGE_SIZE).min(u32::MAX as u64) as u32
    }
}

fn shown_catalog_pager(shown_page: Option<u32>, total: u64) -> Option<u32> {
    let pages = catalog_page_count(total);
    shown_page.filter(|page| (1..=pages).contains(page) && pages > 1).map(|_| pages)
}

fn catalog_empty_message(
    tab: WorkshopTab,
    shown_page: Option<u32>,
    total: u64,
    had_rows: bool,
    dependency_filter: DependencyFilter,
    has_search: bool,
) -> &'static str {
    if tab == WorkshopTab::Subscribed && had_rows && dependency_filter != DependencyFilter::All {
        t!("No items on this page match the requirements filter.")
    } else if shown_page.is_none() {
        if tab == WorkshopTab::Subscribed {
            t!("Subscription unknown")
        } else {
            t!("No cached Workshop records.")
        }
    } else if total != 0 {
        t!("No public content on this page.")
    } else if tab == WorkshopTab::Subscribed && has_search {
        t!("No subscribed Workshop items match your search.")
    } else if tab == WorkshopTab::Subscribed {
        t!("You're not subscribed to any Workshop items for this game.")
    } else {
        t!("This game has no Workshop items that match.")
    }
}

fn finish_subscribed_catalog_result(
    receipt: &mut CatalogReceipt,
    page: &mut u32,
    has_search: bool,
    shown_items: &[WorkshopEntry],
    incoming: &[WorkshopEntry],
    request_id: u64,
) -> bool {
    // Account, app, language and committed term changes reset this receipt.
    let Some(shown) = receipt.shown_page().filter(|shown| {
        shown.abs_diff((*page).max(1)) == 1
    }) else {
        return receipt.finish(request_id, true);
    };
    let ambiguous = if has_search {
        // Each search page is sliced from a fresh, complete scan. Changed
        // source order can move an ID across an otherwise valid boundary.
        incoming.iter().any(|row| shown_items.iter().any(|old| old.id == row.id))
    } else if shown_items.len() == CATALOG_PAGE_SIZE as usize
        && incoming.len() == CATALOG_PAGE_SIZE as usize
    {
        // Per-page native replies can carry the right offset and total but
        // repeat the entire previous page. Only compare full distinct sets;
        // legitimate partial overlap and proven empty tails remain valid.
        let ids = |rows: &[WorkshopEntry]| {
            rows.iter().filter_map(|row| (row.id != 0).then_some(row.id))
                .collect::<BTreeSet<_>>()
        };
        let shown_ids = ids(shown_items);
        shown_ids.len() == CATALOG_PAGE_SIZE as usize && shown_ids == ids(incoming)
    } else {
        false
    };
    if !ambiguous {
        return receipt.finish(request_id, true);
    }

    // A stale reply cannot fail or rewrite the current cursor. For the
    // matched ambiguous reply, keep the last accepted page and let Refresh re-read
    // that page in current source order before the user pages again.
    if receipt.finish(request_id, false) {
        *page = shown;
    }
    false
}

fn step_catalog_page(
    bp: &mut BigPicture,
    app: AppId,
    tab: WorkshopTab,
    language: &'static str,
    online: bool,
    dir: usize,
) -> Option<Command> {
    if !online {
        return None;
    }
    let (receipt, total) = match tab {
        WorkshopTab::Browse => (&bp.workshop.browse_receipt, bp.workshop.browse_total),
        WorkshopTab::Subscribed => (&bp.workshop.sub_receipt, bp.workshop.sub_total),
        WorkshopTab::History => return None,
    };
    if receipt.loading() {
        return None;
    }
    let page_num = receipt.shown_page()?;
    let pages = shown_catalog_pager(Some(page_num), total)?;
    let next_page = if dir == 0 && page_num > 1 {
        Some(page_num - 1)
    } else if dir == 1 && page_num < pages {
        Some(page_num + 1)
    } else {
        None
    }?;
    bp.workshop.forget_list_restore();
    if tab == WorkshopTab::Browse {
        bp.workshop.browse_page = next_page;
    } else {
        bp.workshop.sub_page = next_page;
    }
    bp.workshop.build_query_command(app, tab, language)
}

fn adjacent_neighbor(ids: &[u64], id: u64) -> Option<u64> {
    let pos = ids.iter().position(|&x| x == id)?;
    ids.get(pos + 1).copied().or_else(|| pos.checked_sub(1).and_then(|i| ids.get(i).copied()))
}

fn secondary_neighbor(ids: &[u64], id: u64) -> Option<u64> {
    let pos = ids.iter().position(|&x| x == id)?;
    (pos + 1 < ids.len()).then(|| pos.checked_sub(1).and_then(|i| ids.get(i).copied())).flatten()
}

fn resolve_list_target(owner: SteamId, app: AppId, ids: &[u64], anchor: Option<ListAnchor>, back_id: Id) -> Id {
    if let Some(a) = anchor.filter(|a| a.owner == owner && a.app == app) {
        if ids.contains(&a.item) {
            return item_row_id(owner, app, a.item);
        }
        if let Some(next) = a.neighbor.filter(|n| ids.contains(n)) {
            return item_row_id(owner, app, next);
        }
    }
    ids.first().map(|&id| item_row_id(owner, app, id)).unwrap_or(back_id)
}

impl History {
    pub(in crate::bigpicture) fn qa_frame(&mut self, enabled: bool) {
        self.qa_frame = enabled.then(QaFrame::default);
    }

    fn qa_page(&mut self, owner: SteamId, app: AppId, selected: Option<u64>, allowed: bool) {
        if let Some(frame) = self.qa_frame.as_mut() {
            frame.page = allowed.then_some((owner, app, selected));
            frame.actions.clear();
            frame.obscured = false;
        }
    }

    pub(in crate::bigpicture) fn qa_focus_codes(
        &self, page: &Page, current: Id,
    ) -> Option<(&'static str, &'static str)> {
        let Page::Workshop(owner, app, selected) = page else { return None; };
        let frame = self.qa_frame.as_ref()?;
        // A button may navigate during draw. Never project an outgoing page's
        // action against a new page or publish while the search OSK owns input.
        if frame.page != Some((*owner, *app, *selected)) || frame.obscured
            || (selected.is_none() && self.search_osk_open)
        {
            return None;
        }
        frame.actions.iter().find_map(|(id, action)| (*id == current).then(|| action.codes()))
    }

    pub(crate) fn bind(&mut self, owner: SteamId) {
        if self.owner != owner {
            *self = Self { owner, language: self.language, next_req: self.next_req, ..Default::default() };
        }
    }

    pub(crate) fn set_language(&mut self, language: &'static str) {
        if self.language == language {
            return;
        }
        self.language = language;
        for row in self.items.values_mut() {
            row.title.clear();
            row.description.clear();
            for note in &mut row.change_notes {
                note.text.clear();
            }
            row.change_notes.retain(|note| valid_workshop_timestamp(note.time));
            for (_, name) in &mut row.related {
                name.clear();
            }
        }
        self.clear_catalog_pages();
        self.detail_read = None;
        self.favorite.align(None);
        self.personal_vote.align(None);
    }

    fn reset_catalog_for_app(&mut self, app: AppId) {
        if self.catalog_app == app {
            return;
        }
        self.catalog_app = app;
        self.active_tab = WorkshopTab::Browse;
        self.dependency_filter = DependencyFilter::All;
        self.list_anchor = None;
        self.restore_on_list = false;
        self.subscription_activation = SubscriptionActivation::default();
        self.catalog_return = None;
        self.catalog_focus = None;
        self.history_focus_index = None;
        self.list_activation = ListActivation::default();
        self.local_page = 1;
        self.search_text.clear();
        self.submitted_search.clear();
        self.hide_search_osk();
        self.clear_catalog_pages();
        self.detail_read = None;
        self.favorite.align(None);
        self.personal_vote.align(None);
        self.confirm_unsubscribe = None;
        self.dependency = None;
        self.dependency_path.clear();
    }

    /// The management route actually left the stack's current owner/app.
    /// Keep navigation intent, not absent-page read authority. Any later
    /// subscription mutation still settles through its existing barrier and
    /// History; only this scoped subscribed catalog proof is retired.
    pub(in crate::bigpicture) fn retire_subscribed_management_exit(&mut self, owner: SteamId, app: AppId) {
        if owner == 0 || app == 0 || self.owner != owner || self.catalog_app != app {
            return;
        }
        self.catalog_return = None;
        self.catalog_reconnect_return = None;
        self.sub_page = self.sub_resume_page.unwrap_or(1);
        self.sub_receipt = CatalogReceipt::default();
        self.sub_revision = 0;
        self.sub_total = 0;
        self.sub_items.clear();
    }

    fn unsubscribe_target_title(&self, target: UnsubscribeTarget) -> &str {
        if self.owner != target.owner || self.catalog_app != target.app {
            return "";
        }
        self.detail(target.app, target.item)
            .filter(|record| record.detail_cached)
            .map(|record| record.title.trim())
            .filter(|title| !title.is_empty())
            .or_else(|| self.catalog_entry(target.app, target.item).map(|row| row.title.trim()))
            .unwrap_or("")
    }

    fn unsubscribe_review_available(&self, target: UnsubscribeTarget) -> Option<bool> {
        let review = self.confirm_unsubscribe.filter(|r| r.target == target)?;
        if self.disconnected || self.owner != target.owner || self.catalog_app != target.app
            || self.detail_launch_epoch != review.visit.launch_epoch || self.language != review.visit.language
            || self.blocked.contains_key(&(target.app, target.item))
            || self.unconfirmed(target.app, target.item).is_some()
            || self.is_subscribed_in_view(target.app, target.item) == Some(false)
        {
            return None;
        }
        if review.rechecking {
            // Navigation/Cancel only; don't grant a mutation from the
            // retired catalog, an unrelated success or an absent row.
            return Some(false);
        }
        (self.actionable_item(target.app, target.item)
            && self.is_subscribed_in_view(target.app, target.item) == Some(true)).then_some(true)
    }

    fn retire_subscribed_for_mutation(&mut self, ticket: WorkshopMutationTicket) {
        let other = self.confirm_unsubscribe.filter(|r| r.target.owner == ticket.owner
            && r.target.app == ticket.app_id && r.target.item != ticket.file_id
            && self.unsubscribe_review_available(r.target) == Some(true));
        self.retire_subscribed_after_mutation();
        if let Some(review) = other
            && self.unsubscribe_review_available(review.target).is_none()
            && let Some(current) = self.confirm_unsubscribe.as_mut().filter(|r| **r == review)
        {
            current.rechecking = true;
            current.recheck_positive = None;
        }
    }

    fn complete_unsubscribe_recheck(&mut self, visit: DetailVisit) -> bool {
        let Some(review) = self.confirm_unsubscribe.filter(|r| r.rechecking && r.visit == visit) else {
            return false;
        };
        if self.unsubscribe_review_available(review.target) != Some(false)
            || !self.detail_read.as_ref().is_some_and(|r| r.visit == visit
                && review.recheck_positive == Some(r.ticket.attempt)
                && matches!(r.state, DetailReadState::Ready))
            || !self.actionable_item(visit.app, visit.item)
            || self.is_subscribed_in_view(visit.app, visit.item) != Some(true)
        {
            return false;
        }
        self.confirm_unsubscribe = Some(UnsubscribeReview { rechecking: false, recheck_positive: None, ..review });
        true
    }

    fn retire_subscribed_after_mutation(&mut self) {
        let displayed = self.sub_receipt.shown_page();
        let turning = self.sub_receipt.loading()
            && displayed.is_some_and(|page| page != self.sub_page);
        if !turning {
            // A mutation may finish after Back or a failed turn. Refresh the
            // actually shown page and retain its exact return identity.
            let page = displayed.unwrap_or(self.sub_page);
            self.defer_catalog_focus(WorkshopTab::Subscribed, page);
            self.sub_page = page;
        }
        // An explicit turn in flight keeps its destination, never the
        // pre-mutation producer or the outgoing page's action proof.
        self.sub_revision = 0;
        self.sub_receipt = CatalogReceipt::default();
        self.sub_total = 0;
        self.sub_items.clear();
    }


    fn clear_catalog_pages(&mut self) {
        self.forget_list_restore();
        self.clear_browse_page();
        self.sub_revision = 0;
        self.sub_page = 1;
        self.sub_resume_page = None;
        self.sub_total = 0;
        self.sub_items.clear();
        self.sub_receipt = CatalogReceipt::default();
    }

    fn clear_browse_page(&mut self) {
        self.browse_revision = 0;
        self.browse_page = 1;
        self.browse_resume_page = None;
        self.browse_total = 0;
        self.browse_items.clear();
        self.browse_receipt = CatalogReceipt::default();
    }

    fn set_browse_sort(&mut self, sort: WorkshopSort) -> bool {
        if self.sort == sort { return false; }
        self.sort = sort;
        self.forget_list_restore();
        self.clear_browse_page();
        true
    }

    fn defer_catalog_focus(&mut self, tab: WorkshopTab, page: u32) {
        if self.catalog_return.is_none() && let Some(saved) = self.catalog_focus
            && saved.tab == tab && saved.anchor.owner == self.owner && saved.anchor.app == self.catalog_app
        {
            self.catalog_return = Some((tab, page, saved.anchor));
        }
    }

    fn forget_list_restore(&mut self) {
        self.catalog_return = None;
        self.catalog_reconnect_return = None;
        self.catalog_fallback_neighbor = None;
        self.catalog_focus = None;
        self.list_anchor = None;
        self.restore_on_list = false;
        self.history_focus_index = None;
        self.list_geometry = None;
        self.list_activation = ListActivation::default();
        self.pager_activation = ListActivation::default();
    }

    fn hide_search_osk(&mut self) {
        self.search_osk_open = false;
        self.search_osk_visit = None;
    }

    fn discard_search_osk(&mut self) {
        self.hide_search_osk();
        self.search_text.clone_from(&self.submitted_search);
    }

    fn search_osk_field(&self, page: &Page, visit: u64) -> Option<Id> {
        let Page::Workshop(owner, app, None) = *page else { return None; };
        (self.search_osk_open && self.search_osk_visit == Some((owner, app, visit))
            && owner == self.owner && app == self.catalog_app && self.active_tab != WorkshopTab::History)
            .then(|| workshop_search_id(owner, app))
    }

    fn retire_stale_search_osk(&mut self, page: &Page, visit: u64) {
        if self.search_osk_open && self.search_osk_field(page, visit).is_none() {
            self.discard_search_osk();
        }
    }

    pub(in crate::bigpicture) fn close_search_osk_for(&mut self, page: &Page, visit: u64, frame: Option<u64>) -> Option<Id> {
        let field = self.search_osk_field(page, visit)?;
        self.discard_search_osk();
        self.search_back_frame = frame;
        Some(field)
    }

    pub(in crate::bigpicture) fn search_back_fenced(&self, frame: u64) -> bool {
        self.search_back_frame == Some(frame)
    }

    /// List UI is labeled only by the term used by its scoped receipt. A
    /// retained draft is visible in the editor, not in the closed list field.
    fn displayed_search(&self) -> &str {
        if self.search_osk_open { &self.search_text } else { &self.submitted_search }
    }

    // The two tabs share one committed term, not their page numbers.
    // Commit before dispatch (including while offline) so no old response can
    // repopulate either tab. A same-term submit remains a page-local refresh.
    fn apply_catalog_search(&mut self, action: CatalogSearchAction) {
        self.hide_search_osk();
        if matches!(action, CatalogSearchAction::Clear) {
            self.search_text.clear();
        }
        let term = self.search_text.trim();
        if self.submitted_search != term {
            self.submitted_search = term.to_owned();
            self.clear_catalog_pages();
        }
    }

    // Keep only UI intent across a same-owner reconnect; authoritative rows,
    // item details and receipts start fresh. Only the Online recovery path
    // may reattach a separately validated navigation bookmark.
    fn reset_session(&mut self, owner: SteamId, keep_intent: bool) {
        let mut fresh = Self { owner, language: self.language, next_req: self.next_req, ..Default::default() };
        if owner != 0 && owner == self.owner {
            if keep_intent {
                // Initialize the retained catalog like a fresh visit: its cursors start at
                // page one, without a shown page. Only reconnect may restore accepted pages.
                fresh.reset_catalog_for_app(self.catalog_app);
                fresh.active_tab = self.active_tab;
                fresh.dependency_filter = self.dependency_filter;
                fresh.sort = self.sort;
                fresh.search_text = std::mem::take(&mut self.search_text);
                fresh.submitted_search = std::mem::take(&mut self.submitted_search);
            }
            self.mark_pending_unconfirmed();
            fresh.next_req = self.next_req;
            // Preserve only same-account unconfirmed receipts, without old
            // item metadata, read tickets, or mutation authority.
            let barriers = std::mem::take(&mut self.subscription_barriers);
            fresh.subscription_barriers = barriers.into_iter()
                .filter(|(_, barrier)| barrier.unconfirmed.is_some()).collect();
        }
        *self = fresh;
    }

    fn list_query_command(
        &mut self, app: AppId, tab: WorkshopTab, language: &'static str, online: bool, refresh: bool,
    ) -> Option<Command> {
        if !online {
            return None;
        }
        let receipt = match tab {
            WorkshopTab::Browse => &self.browse_receipt,
            WorkshopTab::Subscribed => &self.sub_receipt,
            WorkshopTab::History => return None,
        };
        (refresh || receipt.needs_initial_load())
            .then(|| self.build_query_command(app, tab, language))
            .flatten()
    }

    fn allocate_req(&mut self) -> u64 {
        if self.next_req < WORKSHOP_REQ_BASE {
            self.next_req = WORKSHOP_REQ_BASE;
        }
        self.next_req += 1;
        self.next_req
    }

    fn subscription_read_fresh(&self, app: AppId, item: u64, issued: u64) -> bool {
        // A bounded record-cache eviction must not turn an old reply into
        // fresh evidence. Retiring a settled barrier also advances a local
        // floor; pending barriers cannot be evicted.
        issued >= self.subscription_retired_floor
            && self.subscription_barriers.get(&(app, item))
                .is_none_or(|barrier| barrier.pending.is_none() && barrier.unconfirmed.is_none() && issued > barrier.order)
    }

    fn begin_subscription_barrier(&mut self, ticket: WorkshopMutationTicket) -> bool {
        let key = (ticket.app_id, ticket.file_id);
        if self.subscription_barriers.get(&key).is_some_and(|b| b.pending.is_some() || b.unconfirmed.is_some()) {
            return false;
        }
        if !self.subscription_barriers.contains_key(&key)
            && self.subscription_barriers.len() >= MAX_SUBSCRIPTION_BARRIERS
        {
            let Some((&old, barrier)) = self.subscription_barriers.iter()
                .filter(|(_, b)| b.pending.is_none() && b.unconfirmed.is_none())
                .min_by_key(|(_, b)| b.order)
            else { return false; };
            self.subscription_retired_floor = self.subscription_retired_floor.max(barrier.order);
            self.subscription_barriers.remove(&old);
        }
        let order = self.allocate_req();
        self.subscription_barriers.insert(key, SubscriptionBarrier {
            order, pending: Some(ticket), deadline: Some(Instant::now() + Duration::from_secs(60)),
            prior: PriorReceipt::default(), unconfirmed: None,
        });
        true
    }

    fn settle_subscription_barrier(&mut self, ticket: WorkshopMutationTicket) -> bool {
        let key = (ticket.app_id, ticket.file_id);
        if !self.subscription_barriers.get(&key).is_some_and(|b| b.pending == Some(ticket)) {
            return false;
        }
        let order = self.allocate_req();
        let barrier = self.subscription_barriers.get_mut(&key).expect("checked exact pending ticket");
        barrier.order = order;
        barrier.pending = None;
        barrier.deadline = None;
        true
    }

    /// An exact success settles membership even when the bounded metadata
    /// record no longer exists. Retire this app's subscribed catalogue
    /// independently of the optional record; never resurrect hidden text.
    fn apply_subscription_result(&mut self, ticket: WorkshopMutationTicket, success: bool) {
        if !success {
            // An untyped error can be a lost reply after acceptance. Only
            // an exact read may reconcile it, never an automatic retry.
            self.mark_subscription_unconfirmed(ticket);
            return;
        }
        if ticket.owner != self.owner || !self.settle_subscription_barrier(ticket) {
            return;
        }
        if !self.blocked.contains_key(&(ticket.app_id, ticket.file_id))
            && let Some(row) = self.items.get_mut(&ticket.file_id)
            && row.app == ticket.app_id && row.pending == Some(ticket)
        {
            row.pending = None;
            if ticket.subscribe { row.download = None; }
            row.auto_parent = ticket.subscribe.then_some(ticket);
            row.auto_latest = 0;
            row.auto_notice = None;
            row.kept_files = !ticket.subscribe; // the only reviewed removal here is Keep
            row.change = Some(ticket.subscribe);
            row.change_error = None;
        }
        // The actual membership changed; a missing/hidden Record is not a
        // license to leave the older subscribed count or page authorized.
        if self.catalog_app == ticket.app_id {
            self.retire_subscribed_for_mutation(ticket);
        }
        if self.confirm_unsubscribe.is_some_and(|review| review.target.owner == ticket.owner
            && review.target.app == ticket.app_id && review.target.item == ticket.file_id) {
            self.confirm_unsubscribe = None;
        }
    }

    fn unconfirmed(&self, app: AppId, item: u64) -> Option<Unconfirmed> {
        self.subscription_barriers.get(&(app, item)).and_then(|b| b.unconfirmed)
            .filter(|receipt| receipt.request.owner == self.owner && !self.blocked.contains_key(&(app, item)))
    }

    fn mark_subscription_unconfirmed(&mut self, ticket: WorkshopMutationTicket) {
        if ticket.owner != self.owner || !self.settle_subscription_barrier(ticket) { return; }
        let barrier = self.subscription_barriers.get_mut(&(ticket.app_id, ticket.file_id))
            .expect("settled exact pending ticket");
        barrier.unconfirmed = Some(Unconfirmed { request: ticket, prior: barrier.prior });
        if let Some(row) = self.items.get_mut(&ticket.file_id)
            && row.app == ticket.app_id && row.pending == Some(ticket)
        {
            row.pending = None;
            row.change_error = Some(if ticket.subscribe { ChangeError::Subscribe } else { ChangeError::Unsubscribe });
        }
    }

    fn mark_pending_unconfirmed(&mut self) {
        let pending: Vec<_> = self.subscription_barriers.values().filter_map(|b| b.pending).collect();
        for ticket in pending { self.mark_subscription_unconfirmed(ticket); }
    }

    fn poll_subscription_deadlines(&mut self, now: Instant, ctx: &egui::Context) {
        let mut next = None::<Duration>;
        let mut expired = Vec::new();
        for barrier in self.subscription_barriers.values() {
            if let (Some(ticket), Some(until)) = (barrier.pending, barrier.deadline) {
                if until <= now {
                    expired.push(ticket);
                } else {
                    let remaining = until.saturating_duration_since(now);
                    next = Some(next.map_or(remaining, |old| old.min(remaining)));
                }
            }
        }
        for ticket in expired { self.mark_subscription_unconfirmed(ticket); }
        if let Some(remaining) = next { ctx.request_repaint_after(remaining); }
    }

    fn verified_membership_target(&self, visit: DetailVisit) -> Option<hub::MembershipTarget> {
        if self.disconnected || self.owner != visit.owner || self.detail_launch_epoch != visit.launch_epoch
            || self.catalog_app != visit.app || self.language != visit.language
            || !self.detail_read.as_ref().is_some_and(|read|
                read.visit == visit && matches!(read.state, DetailReadState::Ready))
        {
            return None;
        }
        let creator = self.detail(visit.app, visit.item).filter(|r| r.detail_cached)?.creator;
        let target = hub::MembershipTarget { owner: visit.owner, app: visit.app, creator,
            file: visit.item, kind: hub::FileKind::Items };
        target.is_valid().then_some(target)
    }

    fn apply_verified_membership(&mut self, original: Unconfirmed, verified: bool) -> bool {
        let key = (original.request.app_id, original.request.file_id);
        if self.disconnected || self.catalog_app != key.0 || self.unconfirmed(key.0, key.1) != Some(original) {
            return false;
        }
        if !self.items.get(&key.1).is_some_and(|r| r.app == key.0 && r.detail_cached && r.pending.is_none()) {
            return false;
        }
        let order = self.allocate_req();
        let barrier = self.subscription_barriers.get_mut(&key).expect("checked exact unconfirmed ticket");
        barrier.unconfirmed = None;
        barrier.order = order;
        let row = self.items.get_mut(&key.1).expect("checked exact item");
        // Current membership is evidence, not retroactive mutation success.
        row.change = Some(verified);
        row.positive_subscribed = verified;
        row.change_error = None;
        row.kept_files = !verified && original.prior.subscription == Some(false) && original.prior.kept_files;
        // This is only present membership evidence, not retrospective write
        // success or a Keep-files receipt. It can still invalidate a paged
        // subscribed catalog whose membership may have changed, or whose
        // accepted rows contradict a verified negative.
        if original.prior.subscription != Some(verified)
            || (!verified && self.sub_items.iter().any(|entry| entry.id == key.1))
        {
            self.retire_subscribed_for_mutation(original.request);
        }
        true
    }

    fn poll_membership_check(&mut self, visit: Option<DetailVisit>, cache: &hub::Cache,
        now: Instant, ctx: &egui::Context) {
        if self.membership_check_failed != visit { self.membership_check_failed = None; }
        let Some(check) = self.membership_check.take() else { return; };
        let target = visit.and_then(|v| self.verified_membership_target(v));
        let original = visit.and_then(|v| self.unconfirmed(v.app, v.item));
        if !check.matches(visit, target, original, cache.membership_epoch()) { return; }
        let Some(wait) = check.remaining(now) else {
            self.membership_check_failed = visit;
            return;
        };
        match cache.membership_receipt(&check.ticket) {
            Some(Ok(verified)) => {
                if !self.apply_verified_membership(check.original, *verified) {
                    self.membership_check_failed = visit;
                }
            }
            Some(Err(_)) => self.membership_check_failed = visit,
            None => {
                self.membership_check = Some(check);
                ctx.request_repaint_after(wait);
            }
        }
    }

    fn start_membership_check(&mut self, visit: DetailVisit, cache: &hub::Cache, now: Instant) -> Option<Command> {
        if self.membership_check.is_some() { return None; }
        let original = self.unconfirmed(visit.app, visit.item)?;
        let target = self.verified_membership_target(visit)?;
        let ticket = cache.membership_ticket(target, hub::MembershipList::Subscriptions)?;
        self.membership_check = Some(MembershipCheck::new(visit, target, original, ticket, cache.membership_epoch(), now));
        self.membership_check_failed = None;
        Some(Command::Hub(hub::Request::FileMembership { ticket, set_favorite: None }))
    }

    fn build_query_command(&mut self, app: AppId, tab: WorkshopTab, language: &'static str) -> Option<Command> {
        if app == 0 || self.owner == 0 || self.catalog_app != app || self.disconnected {
            return None;
        }
        self.set_language(language);
        let (subscribed, page, query_type, days) = match tab {
            WorkshopTab::Browse => {
                let (kind, days) = self.sort.query();
                (false, self.browse_page.max(1), kind, days)
            }
            WorkshopTab::Subscribed => (true, self.sub_page.max(1), client::workshop::WORKSHOP_QUERY_SUBSCRIBED, 0),
            WorkshopTab::History => return None,
        };
        let key = QueryKey { owner: self.owner, app, subscribed, page, query_type, days,
            search: self.submitted_search.clone(), language };
        let req = self.allocate_req();
        let receipt = if subscribed { &mut self.sub_receipt } else { &mut self.browse_receipt };
        if !receipt.begin(req, key) {
            return None;
        }
        Some(Command::QueryNativeWorkshop {
            request_id: req, language: language.to_owned(), app_id: app,
            query_type, page, search: self.submitted_search.clone(), days, tags: Vec::new(),
        })
    }

    fn catalog_entry(&self, app: AppId, id: u64) -> Option<&WorkshopEntry> {
        if self.catalog_app != app || id == 0 || self.blocked.contains_key(&(app, id)) {
            return None;
        }
        // When both tabs know this exact ID, present the current tab's
        // accepted listing rather than a sibling tab's older metadata.
        let (current, fallback) = if self.active_tab == WorkshopTab::Browse {
            (&self.browse_items, &self.sub_items)
        } else {
            (&self.sub_items, &self.browse_items)
        };
        current.iter().find(|e| e.id == id)
            .or_else(|| fallback.iter().find(|e| e.id == id))
    }

    fn public_votes(&self, app: AppId, id: u64) -> Option<CommunityVotes> {
        if self.blocked.contains_key(&(app, id)) {
            return None;
        }
        if let Some(record) = self.detail(app, id).filter(|r| r.detail_cached) {
            return record.public_votes;
        }
        self.catalog_entry(app, id)
            .and_then(|entry| CommunityVotes::reported(entry.votes_up, entry.votes_down))
    }

    fn is_subscribed_in_view(&self, app: AppId, id: u64) -> Option<bool> {
        if self.unconfirmed(app, id).is_some() { return None; }
        if let Some(sub) = self.detail(app, id).and_then(Record::subscription) {
            return Some(sub);
        }
        if self.catalog_app == app && !self.blocked.contains_key(&(app, id))
            && !self.items.get(&id).is_some_and(|row| row.app != 0 && row.app != app)
            && self.sub_revision != 0
            && self.subscription_read_fresh(app, id, self.sub_revision)
            && self.sub_items.iter().any(|e| e.id == id) {
            return Some(true);
        }
        None
    }

    fn actionable_item(&self, app: AppId, item: u64) -> bool {
        self.catalog_app == app && item != 0 && !self.blocked.contains_key(&(app, item))
            && !self.detail_read.as_ref().is_some_and(|read| read.visit.app == app
                && read.visit.item == item && matches!(read.state, DetailReadState::Failed(WorkshopItemFailure::Rejected)))
            && (self.detail(app, item).is_some_and(|r| r.detail_cached)
                || self.catalog_entry(app, item).is_some())
    }

    fn track_command(&mut self, target: UnsubscribeTarget, command: Command) -> Option<Command> {
        let UnsubscribeTarget { owner, app, item } = target;
        if self.disconnected || owner == 0 || owner != self.owner || app == 0 || item == 0
            || !self.actionable_item(app, item)
            || self.items.get(&item).is_some_and(|r| (r.app != 0 && r.app != app) || r.pending.is_some())
        { return None; }
        let subscribe = match &command {
            Command::UnsubscribeWorkshop { app_id, file_id } if (*app_id, *file_id) == (app, item)
                && self.is_subscribed_in_view(app, item) == Some(true) => false,
            Command::WorkshopSubscribe { app_id, file_id } if (*app_id, *file_id) == (app, item)
                && self.is_subscribed_in_view(app, item) != Some(true) => true,
            _ => return None,
        };
        let prior = PriorReceipt {
            subscription: self.is_subscribed_in_view(app, item),
            kept_files: self.detail(app, item).is_some_and(|row| row.kept_files),
        };
        let ticket = WorkshopMutationTicket::new(owner, app, item, subscribe)?;
        if !self.begin_subscription_barrier(ticket) { return None; }
        self.subscription_barriers.get_mut(&(app, item)).expect("new barrier").prior = prior;
        let prior_manual = self.manual_syncs.get(&app).map(SyncTicket::attempt);
        let row = self.items.get_or_default(item);
        row.app = app;
        // Keep the last confirmed state while the mutation is pending, even
        // when it was supplied only by the exact subscribed catalogue page.
        if prior.subscription == Some(true) && row.subscription().is_none() {
            row.observe_subscription_positive();
        }
        // Retire ownership of an older automatic worker immediately, without
        // changing confirmed evidence about the previous subscription.
        row.auto_parent = None;
        row.auto_pending = None;
        if subscribe && let Some(attempt) = prior_manual {
            // The previous app-wide sync cannot confirm this new subscription
            // or overwrite its earlier local evidence, even if Subscribe fails.
            // Only a later exact manual attempt may update this row.
            row.retired_manual_attempt = row.retired_manual_attempt.max(attempt);
        }
        row.change_error = None;
        row.pending = Some(ticket);
        Some(Command::WorkshopMutation(ticket))
    }

    fn hide(&mut self, app: AppId, file: u64) {
        self.retire_item_visibility(app, file, WorkshopItemFailure::Hidden);
    }

    fn retire_item_visibility(&mut self, app: AppId, file: u64, reason: WorkshopItemFailure) {
        let reason = if self.blocked.get(&(app, file)) == Some(&WorkshopItemFailure::Hidden) {
            WorkshopItemFailure::Hidden
        } else {
            reason
        };
        self.blocked.insert((app, file), reason);
        if self.confirm_unsubscribe.is_some_and(|review| (review.target.app, review.target.item) == (app, file)) {
            self.confirm_unsubscribe = None;
        }
        if self.catalog_app == app {
            self.browse_items.retain(|row| row.id != file);
            self.sub_items.retain(|row| row.id != file);
        }
        self.items.retain(|id, row| *id != file || (row.app != 0 && row.app != app));
        // Remove the actual cached text. A later eviction from the bounded
        // visibility cache must not unmask an old parent's title.
        for parent in self.items.values_mut().filter(|row| row.app == app) {
            let n = parent.related.len();
            parent.related.retain(|(child, _)| *child != file);
            if parent.related.len() != n {
                parent.dependencies = DependencyCoverage::Incomplete;
            }
        }
    }

    fn observe_detail_epoch(&mut self, owner: SteamId, launch_epoch: u64) {
        if owner == 0 || owner != self.owner || launch_epoch == 0 || launch_epoch <= self.detail_launch_epoch {
            return;
        }
        self.reconnect_login_echo = false;
        if self.detail_launch_epoch != 0 {
            // Same-account replacement also retires previous cached subscription
            // evidence. Preserve filter intent and the monotonically rising attempts.
            let disconnected = self.disconnected;
            self.reset_session(owner, true);
            self.disconnected = disconnected;
        }
        self.detail_launch_epoch = launch_epoch;
    }

    fn align_detail_visit(&mut self, visit: Option<DetailVisit>) {
        self.favorite.align(visit);
        if self.personal_vote.key.is_some_and(|key| Some(key.visit) != visit) {
            self.personal_vote.align(None);
        }
        if self.detail_read.as_ref().is_some_and(|read| Some(read.visit) != visit) {
            self.detail_read = None;
        }
    }

    fn start_detail_read(&mut self, visit: DetailVisit, now: Instant) -> Option<WorkshopItemTicket> {
        if self.detail_read.is_some() || self.disconnected || self.owner == 0 || self.owner != visit.owner
            || self.detail_launch_epoch == 0 || self.detail_launch_epoch != visit.launch_epoch
            || self.language != visit.language || visit.app == 0 || visit.item == 0
            || self.blocked.get(&(visit.app, visit.item)) == Some(&WorkshopItemFailure::Hidden)
        {
            return None;
        }
        let ticket = WorkshopItemTicket {
            owner: visit.owner, launch_epoch: visit.launch_epoch, app_id: visit.app,
            file_id: visit.item, language: visit.language.to_owned(), attempt: self.allocate_req(),
        };
        self.detail_read = Some(DetailRead {
            visit, ticket: ticket.clone(),
            // The actor has a shorter RPC timeout. Also settle lost/no replies locally.
            deadline: now + hub::WORKSHOP_ITEM_READ_TIMEOUT + Duration::from_secs(3),
            state: DetailReadState::Pending,
        });
        Some(ticket)
    }

    fn queue_detail_reply(
        &mut self, ticket: &WorkshopItemTicket, result: &Result<hub::Item, WorkshopItemFailure>, now: Instant,
    ) {
        if self.disconnected || self.owner != ticket.owner || self.detail_launch_epoch != ticket.launch_epoch
            || self.language != ticket.language.as_str()
        {
            return;
        }
        if let Some(read) = &mut self.detail_read
            && &read.ticket == ticket && matches!(read.state, DetailReadState::Pending)
            && now < read.deadline
        {
            // The event pump does not own navigation. Stage but do not apply
            // until the real page confirms the current visit in its render.
            read.state = DetailReadState::Received(Box::new(result.clone()));
        }
    }

    fn poll_detail_read(&mut self, visit: DetailVisit, now: Instant) -> Option<Duration> {
        let mut read = self.detail_read.take().filter(|r| r.visit == visit)?;
        let mut wait = None;
        read.state = match std::mem::replace(&mut read.state, DetailReadState::Ready) {
            DetailReadState::Pending if now < read.deadline => {
                wait = Some(read.deadline.saturating_duration_since(now));
                DetailReadState::Pending
            }
            DetailReadState::Pending => DetailReadState::Failed(WorkshopItemFailure::TimedOut),
            DetailReadState::Received(result) => {
                // A failure never creates a Record or overwrites last-known
                // subscription/installed evidence. Moderation is not absence.
                // A successful detail response can still omit positive
                // membership evidence. Do not confuse Ready or cached
                // subscription with this review's exact fresh positive.
                let positive = result.as_ref().as_ref().is_ok_and(|item| item.subscribed)
                    && self.subscription_read_fresh(visit.app, visit.item, read.ticket.attempt);
                let applied = (*result).and_then(|item|
                    self.apply_detail_item(visit.app, visit.item, &item, read.ticket.attempt));
                match applied {
                    Ok(()) => {
                        if let Some(review) = self.confirm_unsubscribe.as_mut()
                            .filter(|r| r.rechecking && r.visit == visit)
                        {
                            review.recheck_positive = positive.then_some(read.ticket.attempt);
                        }
                        DetailReadState::Ready
                    },
                    Err(reason) => {
                        // This staged reply belongs to the exact current detail read.
                        // An exact Rejected reply retires the old action projection
                        // until a successful exact reread; timeout does not.
                        if matches!(reason, WorkshopItemFailure::Private | WorkshopItemFailure::Missing
                            | WorkshopItemFailure::Hidden | WorkshopItemFailure::Rejected)
                            && !self.items.get(&visit.item).is_some_and(|row| row.app != 0 && row.app != visit.app)
                        {
                            self.retire_item_visibility(visit.app, visit.item, reason);
                        }
                        DetailReadState::Failed(reason)
                    }
                }
            }
            other => other,
        };
        self.detail_read = Some(read);
        wait
    }

    fn detail_refresh(&self, visit: DetailVisit) -> DetailRefresh {
        if self.disconnected || self.owner == 0 || self.owner != visit.owner
            || self.detail_launch_epoch == 0 || self.detail_launch_epoch != visit.launch_epoch
            || self.language != visit.language || visit.app == 0 || visit.item == 0
            || self.blocked.get(&(visit.app, visit.item)) == Some(&WorkshopItemFailure::Hidden)
        {
            return DetailRefresh::Blocked;
        }
        if let Some(read) = &self.detail_read {
            if read.visit != visit {
                return DetailRefresh::Blocked;
            }
            match &read.state {
                // A staged response is still in flight until this exact frame
                // applies it. Refresh must neither replace it nor issue a duplicate.
                DetailReadState::Pending | DetailReadState::Received(_)
                | DetailReadState::Failed(WorkshopItemFailure::Hidden) => return DetailRefresh::Blocked,
                DetailReadState::Failed(_) => return DetailRefresh::Retry,
                DetailReadState::Ready => {}
            }
        }
        if self.blocked.contains_key(&(visit.app, visit.item))
            || self.detail(visit.app, visit.item)
                .is_some_and(|row| row.dependencies == DependencyCoverage::Incomplete)
        {
            DetailRefresh::Retry
        } else {
            DetailRefresh::Ready
        }
    }

    fn rearm_detail_read(&mut self, visit: DetailVisit) -> bool {
        if self.detail_refresh(visit) == DetailRefresh::Blocked {
            return false;
        }
        self.detail_read = None;
        self.membership_check = None;
        self.membership_check_failed = None;
        self.favorite.align(None);
        self.personal_vote.align(None);
        true
    }

    fn detail_failure(&self, visit: DetailVisit) -> Option<WorkshopItemFailure> {
        match self.detail_read.as_ref().filter(|r| r.visit == visit).map(|r| &r.state) {
            Some(DetailReadState::Failed(reason)) => Some(*reason),
            _ => None,
        }
    }

    fn apply_detail_item(&mut self, app: AppId, file_id: u64, item: &hub::Item, issued: u64) -> Result<(), WorkshopItemFailure> {
        let e = &item.entry;
        if file_id == 0 || file_id != e.id || app == 0 || e.app_id != app || item.file_type != 0 {
            return Err(WorkshopItemFailure::Rejected);
        }
        if self.items.get(&file_id).is_some_and(|r| r.app != 0 && r.app != app) {
            return Err(WorkshopItemFailure::Rejected);
        }
        if item.banned || e.mature || e.spoiler {
            self.hide(app, file_id);
            return Err(WorkshopItemFailure::Hidden);
        }
        if self.blocked.get(&(app, file_id)) == Some(&WorkshopItemFailure::Hidden) {
            return Err(WorkshopItemFailure::Hidden);
        }
        // Only a matching positive detail read may reopen a removed/private
        // item. In-flight catalogue rows do not clear this suppression.
        self.blocked.retain(|key, _| *key != (app, file_id));
        let same_app = |child: &&client::hub::FileEntry| {
            child.id != 0 && child.id != e.id && child.app_id == e.app_id
        };
        // A duplicate flagged later in this response must hide every copy,
        // even if the bounded visibility cache evicts the first one.
        let mut hidden: BTreeSet<_> = item.required.iter().filter(same_app)
            .filter(|c| c.mature || c.spoiler).map(|c| c.id).collect();
        if let Some(coverage) = &item.workshop_dependencies {
            hidden.extend(coverage.hidden.iter().copied().filter(|&id| id != 0 && id != file_id));
        }
        for &id in &hidden { self.hide(app, id); }
        let visible = |id| id != 0 && id != file_id && !hidden.contains(&id)
            && !self.blocked.contains_key(&(app, id))
            && !self.items.get(&id).is_some_and(|r| r.app != 0 && r.app != app);
        let mut related = Vec::<(u64, String)>::new();
        for child in item.required.iter().filter(same_app) {
            if !visible(child.id) { continue; }
            if let Some((_, name)) = related.iter_mut().find(|(id, _)| *id == child.id) {
                if name.is_empty() { *name = title(&child.title); }
            } else if related.len() < client::workshop::MAX_DEPENDENCY_ITEMS {
                related.push((child.id, title(&child.title)));
            }
        }
        // The exact active reply is applied only after owner, account epoch,
        // language, app, parent and attempt checks. Never source a fallback
        // relation from another parent's cached row or the catalog.
        let previous = self.items.get(&file_id)
            .filter(|row| row.app == app && row.detail_cached)
            .map_or(&[][..], |row| row.related.as_slice());
        let dependencies = if let Some(coverage) = &item.workshop_dependencies {
            let mut merged = Vec::new();
            let mut seen = BTreeSet::new();
            for id in coverage.order.iter().copied().take(client::workshop::MAX_DEPENDENCY_ITEMS) {
                if !visible(id) || !seen.insert(id) { continue; }
                if let Some((_, name)) = related.iter().find(|(child, _)| *child == id) {
                    merged.push((id, name.clone()));
                } else if coverage.unresolved.contains(&id)
                    && let Some((_, name)) = previous.iter().find(|(child, _)| *child == id)
                {
                    merged.push((id, name.clone()));
                }
            }
            related = merged;
            // A privacy-filtered or discarded child is not proof that the
            // entire set is ready. Keep only the already accepted visible
            // rows; never surface the hidden identities or their count.
            if coverage.incomplete || !coverage.hidden.is_empty() || !hidden.is_empty()
                || !coverage.unresolved.is_empty()
                || coverage.order.len() > client::workshop::MAX_DEPENDENCY_ITEMS
                || coverage.order.iter().any(|id| !visible(*id)
                    || !related.iter().any(|(child, _)| child == id))
                || item.required.iter().any(|child| !same_app(&child) || !coverage.order.contains(&child.id))
            {
                DependencyCoverage::Incomplete
            } else if coverage.order.is_empty() && coverage.hidden.is_empty() {
                DependencyCoverage::Empty
            } else {
                DependencyCoverage::Complete
            }
        } else if !item.required.is_empty() || !hidden.is_empty() {
            // The provider did not supply the full declared coverage.
            DependencyCoverage::Incomplete
        } else {
            DependencyCoverage::Unchecked
        };
        for (cid, name) in &mut related {
            if name.is_empty() && let Some((_, prev)) = previous.iter().find(|(id, _)| *id == *cid) {
                *name = prev.clone();
            }
        }
        let positive = item.subscribed && self.subscription_read_fresh(app, file_id, issued);
        let change_notes = clean_change_notes(&item.change_notes);
        let change_total = item.change_total.max(change_notes.len() as u32);
        let row = self.items.get_or_default(file_id);
        row.app = e.app_id;
        let fresh_title = title(&e.title);
        if !fresh_title.is_empty() {
            row.title = fresh_title;
        }
        row.description = accepted_detail_description(item);
        if e.size > 0 {
            row.size = e.size;
        }
        if valid_workshop_timestamp(e.updated) {
            row.updated = e.updated;
        }
        row.change_total = change_total;
        row.change_notes = change_notes;
        row.creator = e.creator;
        row.public_votes = CommunityVotes::reported(e.votes_up, e.votes_down);
        row.detail_cached = true;
        if positive && row.pending.is_none() {
            row.observe_subscription_positive();
        }
        row.related = related;
        row.dependencies = dependencies;
        Ok(())
    }

    pub(crate) fn event(&mut self, event: &Event) {
        match event {
            Event::LoggedOut { .. }
            | Event::LoginFailed(_)
            | Event::ConnectionError { .. }
            | Event::LoginCancelled => {
                *self = Self { language: self.language, next_req: self.next_req, ..Default::default() };
                return;
            }
            Event::LoggedIn { steam_id, account } => {
                // A new login clears catalog proof even for the same account.
                // The connected actor's ordered Online/LoggedIn recovery
                // pair is not an independent login.
                let next = if account == "demo" { 0 } else { *steam_id };
                if std::mem::take(&mut self.reconnect_login_echo) && next != 0 && next == self.owner {
                    // Online already retired every old transport proof. In
                    // particular do not replace the accepted-page intent
                    // with the old pending page or erase it on this echo.
                    return;
                }
                self.reset_session(next, self.disconnected);
                return;
            }
            Event::LaunchEpoch { owner, epoch } => {
                self.observe_detail_epoch(*owner, *epoch);
                return;
            }
            Event::Link(link) => {
                if matches!(link, client::Link::Online) {
                    if self.disconnected {
                        let browse_resume = self.browse_resume_page;
                        let sub_resume = self.sub_resume_page;
                        let accepted_page = match self.active_tab {
                            WorkshopTab::Browse => browse_resume,
                            WorkshopTab::Subscribed => sub_resume,
                            WorkshopTab::History => None,
                        };
                        let bookmark = CatalogReconnectReturn::capture(
                            (self.active_tab, self.owner, self.catalog_app),
                            accepted_page, self.catalog_return, self.catalog_fallback_neighbor,
                            self.catalog_reconnect_return,
                        );
                        self.reset_session(self.owner, true);
                        self.discard_search_osk();
                        if self.owner != 0 && self.catalog_app != 0 {
                            self.browse_resume_page = browse_resume;
                            self.browse_page = browse_resume.unwrap_or(1);
                            self.sub_resume_page = sub_resume;
                            self.sub_page = sub_resume.unwrap_or(1);
                            self.catalog_reconnect_return = bookmark;
                            self.reconnect_login_echo = true;
                        }
                    }
                } else {
                    self.reconnect_login_echo = false;
                    self.disconnected = true;
                    self.mark_pending_unconfirmed();
                    self.membership_check = None;
                    self.detail_read = None;
                    self.favorite.align(None);
                    self.personal_vote.align(None);
                    self.browse_receipt.retire_pending();
                    self.sub_receipt.retire_pending();
                    self.confirm_unsubscribe = None;
                }
                return;
            }
            _ => {}
        }
        // The ARM64 client revokes the worker sink at login-generation changes.
        // During the gap before the next login, never apply queued network receipts.
        if self.owner == 0 || self.disconnected { return; }
        match event {
            Event::Hub(Response::WorkshopItem { ticket, result }) => {
                self.queue_detail_reply(ticket, result, Instant::now());
            }
            Event::WorkshopMutationResult { ticket, result } => {
                self.apply_subscription_result(*ticket, result.is_ok());
            }
            Event::WorkshopResults { request_id, total, items } if *request_id != 0 => {
                if self.browse_receipt.finish(*request_id, true) {
                    let pages = catalog_page_count(*total);
                    // Only this matched success can change the reconnect
                    // intent. A shrunk result bounds the page number, but
                    // the surviving page still needs its own fresh reply.
                    self.browse_resume_page = self.browse_receipt.shown_page().map(|page| page.min(pages));
                    if self.browse_receipt.shown_page().is_some_and(|page| page > pages) {
                        self.defer_catalog_focus(WorkshopTab::Browse, pages);
                        self.browse_page = pages;
                        self.browse_revision = 0;
                        self.browse_total = 0;
                        self.browse_receipt = CatalogReceipt::default();
                        self.browse_items.clear();
                        if let Some((WorkshopTab::Browse, _, anchor)) = self.catalog_return {
                            self.catalog_return = Some((WorkshopTab::Browse, pages, anchor));
                        }
                    } else {
                        if let Some(page) = self.browse_receipt.shown_page() {
                            self.browse_page = page;
                        }
                        self.browse_revision = *request_id;
                        self.browse_total = *total;
                        let mut seen = BTreeSet::new();
                        self.browse_items = items.iter()
                            .filter(|row| row.id != 0 && seen.insert(row.id) && !self.blocked.contains_key(&(self.catalog_app, row.id)))
                            .cloned().collect();
                    }
                } else if finish_subscribed_catalog_result(
                    &mut self.sub_receipt, &mut self.sub_page, !self.submitted_search.is_empty(),
                    &self.sub_items, items, *request_id,
                ) {
                    let pages = catalog_page_count(*total);
                    self.sub_resume_page = self.sub_receipt.shown_page().map(|page| page.min(pages));
                    if self.sub_receipt.shown_page().is_some_and(|page| page > pages) {
                        self.defer_catalog_focus(WorkshopTab::Subscribed, pages);
                        self.sub_page = pages;
                        self.sub_revision = 0;
                        self.sub_total = 0;
                        self.sub_receipt = CatalogReceipt::default();
                        self.sub_items.clear();
                        // Return to the surviving page rather than stranding
                        // focus on the now-empty deleted last page.
                        if let Some((WorkshopTab::Subscribed, _, anchor)) = self.catalog_return {
                            self.catalog_return = Some((WorkshopTab::Subscribed, pages, anchor));
                        }
                    } else {
                        if let Some(page) = self.sub_receipt.shown_page() {
                            self.sub_page = page;
                        }
                        self.sub_revision = *request_id;
                        self.sub_total = *total;
                        let mut seen = BTreeSet::new();
                        self.sub_items = items.iter()
                            .filter(|row| row.id != 0 && seen.insert(row.id) && !self.blocked.contains_key(&(self.catalog_app, row.id)))
                            .cloned().collect();
                        let app = self.catalog_app;
                        // Only the accepted subscribed query is positive
                        // membership evidence. Browse results and omissions
                        // in a page have no such authority. Do not populate
                        // History with unrelated catalogue-only rows.
                        for item in &self.sub_items {
                            if self.subscription_read_fresh(app, item.id, *request_id)
                                && let Some(row) = self.items.get_mut(&item.id)
                                && row.app == app && row.pending.is_none()
                            {
                                row.observe_subscription_positive();
                            }
                        }
                    }
                }
            }
            Event::WorkshopQueryFailed { request_id, .. } => {
                // A localized status and the existing Refresh action are sufficient;
                // raw transport/identity details do not belong in a catalog row.
                if !self.browse_receipt.finish(*request_id, false) {
                    self.sub_receipt.finish(*request_id, false);
                }
            }
            Event::WorkshopSyncStarted { ticket } => self.auto_sync_started(ticket),
            Event::WorkshopSyncScoped { ticket, result } => {
                self.scoped_sync_finished(ticket, result, Instant::now());
            }
            Event::WorkshopSync { app_id, result } if *app_id != 0 => {
                self.local_inventory.invalidate(*app_id);
                // Legacy/launch notifications may refresh read-only files.
                // They never own native in-flight tickets or their feedback.
                if self.manual_syncs.contains_key(app_id) || self.manual_sync_status.get(app_id).is_some() {
                    return;
                }
                let failure = match result {
                    Err(_) => Some(SyncFailure::Check),
                    Ok(report) if report.failed.is_empty() => None,
                    Ok(report) if report.downloaded.is_empty() => Some(SyncFailure::Incomplete),
                    Ok(_) => Some(SyncFailure::Partial),
                };
                if let Some(failure) = failure {
                    self.sync_failures.insert(*app_id, failure);
                } else {
                    self.sync_failures.retain(|id, _| id != app_id);
                }
                if let Ok(report) = result { self.apply_download_report(*app_id, report, None); }
            }
            _ => {}
        }
    }

    fn begin_scoped_sync(&mut self, ticket: SyncTicket) -> bool {
        let app = ticket.app_id();
        if !ticket.is_manual() || !ticket.matches_session(self.owner, self.detail_launch_epoch)
            || self.manual_syncs.contains_key(&app) || self.disconnected
        {
            return false;
        }
        self.manual_syncs.insert(app, ticket);
        true
    }

    fn observe_transfer_revision(&mut self, revision: u64) {
        if self.transfer_local_revision.replace(revision).is_some_and(|old| old != revision) {
            // No unstamped presentation token may survive a rescan/reinstall,
            // including a replacement at the same path on the same mount.
            for t in self.manual_syncs.values().chain(self.items.values().filter_map(|r| r.auto_pending.as_ref())) {
                self.transfer_retired = self.transfer_retired.max(t.attempt());
            }
        }
    }

    fn transfer_ticket(&self, app: AppId, item: u64) -> Option<&SyncTicket> {
        if self.disconnected || self.blocked.contains_key(&(app, item))
            || self.unconfirmed(app, item).is_some() || self.is_subscribed_in_view(app, item) != Some(true) {
            return None;
        }
        let row = self.items.get(&item);
        if row.is_some_and(|r| r.app != app || r.pending.is_some()) { return None; }
        let manual = self.manual_syncs.get(&app).filter(|t| row.is_none_or(|r|
            t.attempt() > r.retired_manual_attempt && t.attempt() > r.auto_latest && r.auto_parent.is_none()));
        // Choose the accepted attempt first, not the first one with bytes.
        // Never fall back to a previously superseded receipt.
        manual.into_iter().chain(row.and_then(|r| r.auto_pending.as_ref()))
            .max_by_key(|t| t.attempt()).filter(|t| t.attempt() > self.transfer_retired)
    }

    fn projected_transfer(&self, app: AppId, item: u64, copy: Option<&TransferCopyView>,
        now: Instant, ctx: &egui::Context) -> Option<ItemTransfer> {
        let copy = copy?;
        let ticket = self.transfer_ticket(app, item)?;
        if !ticket.expired(now) { ctx.request_repaint_after(Duration::from_millis(250)); }
        ticket.current_transfer(self.owner, self.detail_launch_epoch, app, item, copy, now)
    }

    fn auto_sync_started(&mut self, ticket: &SyncTicket) {
        let SyncTrigger::Subscription(parent) = ticket.trigger() else { return };
        if !ticket.matches_session(self.owner, self.detail_launch_epoch)
            || self.blocked.contains_key(&(parent.app_id, parent.file_id))
        { return; }
        let Some(row) = self.items.get_mut(&parent.file_id) else { return };
        if row.app == parent.app_id && row.auto_parent == Some(parent)
            && row.auto_pending.is_none() && row.auto_latest == 0 {
            row.auto_latest = ticket.attempt();
            row.auto_pending = Some(ticket.clone());
        }
    }

    fn scoped_sync_finished(&mut self, ticket: &SyncTicket, result: &SyncResult, now: Instant) {
        if !ticket.matches_session(self.owner, self.detail_launch_epoch) { return; }
        let app = ticket.app_id();
        let timeout = Err(SyncBlock::Unconfirmed);
        let result = if ticket.expired(now) { &timeout } else { result };
        match ticket.trigger() {
            SyncTrigger::Manual => {
                if !self.manual_syncs.get(&app).is_some_and(|expected| expected.same_attempt(ticket)) {
                    return;
                }
                self.manual_syncs.remove(&app);
                self.manual_sync_status.insert(app, SyncFailure::receipt(result));
                if let Ok(report) = result {
                    self.apply_download_report(app, report, Some(ticket.attempt()));
                }
            }
            SyncTrigger::Subscription(parent) => {
                if self.blocked.contains_key(&(app, parent.file_id)) { return; }
                let Some(row) = self.items.get_mut(&parent.file_id) else { return };
                if row.app != app || row.auto_parent != Some(parent)
                    || !row.auto_pending.as_ref().is_some_and(|expected| expected.same_attempt(ticket))
                { return; }
                row.auto_parent = None;
                row.auto_pending = None;
                row.auto_notice = SyncFailure::receipt(result);
                // The automatic report can include dependencies. Only its
                // original reviewed item belongs to this receipt.
                if let Ok(report) = result {
                    if report.failed.iter().any(|x| x.0 == parent.file_id) {
                        row.download = Some(false);
                    } else if report.downloaded.iter().any(|x| x.0 == parent.file_id) {
                        row.download = Some(true);
                    }
                }
            }
            SyncTrigger::LegacyManual | SyncTrigger::LegacyItem => return,
        }
        self.local_inventory.invalidate(app);
    }

    fn apply_download_report(&mut self, app: AppId, report: &client::workshop::Report, attempt: Option<u64>) {
        for (id, ok) in report.downloaded.iter().map(|x| (x.0, true))
            .chain(report.failed.iter().map(|x| (x.0, false)))
        {
            if id == 0 || self.blocked.contains_key(&(app, id)) { continue; }
            if self.items.get(&id).is_some_and(|row| row.app != 0 && row.app != app) { continue; }
            let row = self.items.get_or_default(id);
            row.app = app;
            if row.pending.is_some_and(|ticket| ticket.subscribe) || row.change == Some(false) {
                continue;
            }
            match attempt {
                None if row.auto_parent.is_none() && row.auto_pending.is_none()
                    && row.auto_latest == 0 && row.retired_manual_attempt == 0 => {}
                Some(turn) if row.auto_latest < turn && row.retired_manual_attempt < turn => {
                    if row.auto_parent.is_some() || row.auto_pending.is_some() {
                        // An unstarted subscription has no observed sync order.
                        // Only retire a positively identified older presentation.
                        let Some(auto) = row.auto_pending.as_ref() else { continue };
                        let SyncTrigger::Subscription(parent) = auto.trigger() else { continue };
                        if row.auto_parent != Some(parent) || row.auto_latest != auto.attempt() {
                            continue;
                        }
                        row.auto_parent = None;
                        row.auto_pending = None;
                    }
                    // The newer exact per-item response owns the presentation.
                    // This does not retire the worker or grant a new write.
                    row.auto_notice = None;
                }
                _ => continue,
            }
            row.download = Some(ok);
        }
    }

    fn retire_expired_syncs(&mut self, now: Instant, ctx: &egui::Context, app: AppId, item: Option<u64>) {
        let manual = self.manual_syncs.get(&app);
        let auto = item.and_then(|id| self.items.get(&id))
            .filter(|row| row.app == app).and_then(|row| row.auto_pending.as_ref());
        for pending in [manual.cloned(), auto.cloned()].into_iter().flatten() {
            if pending.expired(now) {
                self.scoped_sync_finished(&pending, &Err(SyncBlock::Unconfirmed), now);
            } else {
                ctx.request_repaint_after(pending.remaining(now));
            }
        }
    }

    fn sync_notice(&self, app: AppId) -> Option<&'static str> {
        self.manual_sync_status.get(&app).copied().unwrap_or_else(|| self.sync_failures.get(&app).copied())
            .map(SyncFailure::label)
    }

    // Read-only source admission uses the very same viewer/owner gate as the
    // destination. Cache evidence additionally belongs to this login and app.
    pub(super) fn detail_entry(&self, exiting: bool, demo: bool, viewer: Option<SteamId>,
        session: SteamId, epoch: u64, app: AppId, link: &client::Link, declared: bool)
        -> Option<(SteamId, bool)> {
        let owner = viewer?;
        if access_state(exiting, demo, viewer, owner, app, self.allows(demo, session, owner, app)) != AccessState::Ready
            || epoch == 0 || self.detail_launch_epoch != epoch { return None; }
        let cached = self.detail_cached_entry(viewer, epoch, app);
        match link {
            client::Link::Online if !self.disconnected && (declared || cached) => Some((owner, false)),
            client::Link::Offline if cached => Some((owner, true)),
            _ => None,
        }
    }

    pub(super) fn detail_cached_entry(&self, viewer: Option<SteamId>, epoch: u64, app: AppId) -> bool {
        self.owner != 0 && viewer == Some(self.owner) && epoch != 0 && self.detail_launch_epoch == epoch && app != 0
            && self.items.iter().any(|(&file, record)| file != 0 && record.app == app
                && !self.blocked.contains_key(&(app, file)) && (record.detail_cached || record.subscription().is_some()))
    }

    pub(super) fn show_cached_entry(&mut self, app: AppId) {
        self.reset_catalog_for_app(app);
        self.active_tab = WorkshopTab::History;
    }

    pub(crate) fn has(&self, app: AppId) -> bool {
        app != 0 && (self.sync_notice(app).is_some() || self.items.values().any(|r| r.app == app))
    }

    fn allows(&self, demo: bool, session_owner: SteamId, page_owner: SteamId, app: AppId) -> bool {
        !demo && page_owner != 0 && page_owner == session_owner && page_owner == self.owner && app != 0
    }

    fn detail(&self, app: AppId, id: u64) -> Option<&Record> {
        if app == 0 || id == 0 || self.blocked.contains_key(&(app, id)) { return None; }
        self.items.get(&id).filter(|r| r.app == app)
    }

    fn listed_ids(&self, app: AppId) -> Vec<u64> {
        if app == 0 { return Vec::new(); }
        let mut ids: Vec<_> = self.items.iter()
            .filter(|&(id, r)| r.app == app && !self.blocked.contains_key(&(app, *id)))
            .map(|(&id, r)| {
                let tier = match r.subscription() {
                    Some(true) => 0u8,
                    None => 1,
                    Some(false) => 2,
                };
                (tier, id)
            })
            .collect();
        ids.sort_unstable();
        let mut ordered: Vec<_> = ids.into_iter().map(|(_, id)| id).collect();
        let seen: BTreeSet<_> = ordered.iter().copied().collect();
        ordered.extend(self.subscription_barriers.keys().filter_map(|&(row_app, item)|
            (row_app == app && !seen.contains(&item) && self.unconfirmed(app, item).is_some()).then_some(item)));
        if let Some(disk) = self.local_inventory.snapshot(app) {
            let listed: BTreeSet<_> = ordered.iter().copied().collect();
            ordered.extend(disk.installed.iter().copied().filter(|id| !listed.contains(id)
                && *id != UNSUBSCRIBE_REVIEW && !self.blocked.contains_key(&(app, *id))
                && !self.items.get(id).is_some_and(|r| r.app != app)));
        }
        ordered
    }

    fn visible_dependencies(&self, app: AppId, parent: u64) -> impl Iterator<Item = (u64, &str)> {
        let ancestors = self.dependency_path.iter().position(|id| *id == parent)
            .map_or(&[][..], |i| &self.dependency_path[..=i]);
        let mut seen = BTreeSet::new();
        self.detail(app, parent).into_iter().flat_map(|item| &item.related)
            .filter(move |&(child, _)| *child != 0 && *child != parent && !ancestors.contains(child)
                && seen.insert(*child) && !self.blocked.contains_key(&(app, *child))
                && !self.items.get(child).is_some_and(|r| r.app != 0 && r.app != app))
            .map(|(child, name)| (*child, name.as_str()))
    }

    fn dependency_coverage_in_view(&self, app: AppId, parent: u64) -> DependencyCoverage {
        let Some(row) = self.detail(app, parent) else { return DependencyCoverage::Unchecked };
        if row.related.len() != self.visible_dependencies(app, parent).count()
            || (row.dependencies == DependencyCoverage::Unchecked && !row.related.is_empty())
        {
            // Other exact replies may hide a child after the parent read;
            // ancestor/cycle and scope filters may also remove visible rows.
            DependencyCoverage::Incomplete
        } else {
            row.dependencies
        }
    }

    fn dependency_context(&self, app: AppId, id: u64) -> Option<(u64, &str)> {
        let link = self.dependency.filter(|link| link.app == app && link.child == id && id != link.parent)?;
        // Revalidate on every frame, including after a refresh or eviction.
        self.visible_dependencies(app, link.parent)
            .find(|&(child, _)| child == id)
            .map(|(_, name)| (link.parent, name))
    }

    fn uncached_dependency_parent(&self, app: AppId, id: u64) -> Option<u64> {
        // A sync/error row does not supply a child's detail metadata.
        if self.detail(app, id).is_some_and(|r| r.detail_cached) || self.catalog_entry(app, id).is_some() { return None; }
        self.dependency_context(app, id).map(|(parent, _)| parent)
    }

    fn detail_local_install(&self, app: AppId, id: u64) -> DetailLocalInstall {
        let Some(inventory) = self.local_inventory.snapshot(app) else {
            return if self.local_inventory.pending(app) {
                DetailLocalInstall::Pending
            } else {
                DetailLocalInstall::RecordsUnverified
            };
        };
        match inventory.state(id) {
            Some(true) => DetailLocalInstall::Verified,
            Some(false) => DetailLocalInstall::NotFound,
            None => DetailLocalInstall::Incomplete,
        }
    }

    fn detail_status_label(&self, app: AppId, id: u64) -> &'static str {
        if let Some(original) = self.unconfirmed(app, id) {
            return original.notice();
        }
        let detail = self.detail(app, id);
        if let Some(notice) = detail.and_then(Record::change_error_notice) {
            return notice;
        }
        match self.is_subscribed_in_view(app, id) {
            Some(true) => t!("Subscribed"),
            Some(false) if detail.is_some_and(|r| r.kept_files) => t!("Unsubscribed. Local files were kept."),
            Some(false) => t!("Unsubscribed"),
            None => t!("Subscription unknown"),
        }
    }

    #[cfg(test)]
    fn catalog_row_hint(&self, app: AppId, entry: &WorkshopEntry, dependency: Option<DependencyEvidence>) -> String {
        self.catalog_hint(app, entry, dependency, false)
    }

    fn catalog_hint(
        &self, app: AppId, entry: &WorkshopEntry, dependency: Option<DependencyEvidence>, live_transfer: bool,
    ) -> String {
        if let Some(notice) = self.unconfirmed(app, entry.id)
            .map(Unconfirmed::notice)
            .or_else(|| self.detail(app, entry.id).and_then(Record::change_error_notice))
        {
            return notice.to_owned();
        }
        // This number is publication metadata, not bytes in the current attempt.
        let size_str = if live_transfer { String::new() } else { format_bytes(entry.size) };
        let mut hint = if self.is_subscribed_in_view(app, entry.id) == Some(true) {
            if size_str.is_empty() {
                t!("Subscribed").to_owned()
            } else {
                format!("{} · {}", t!("Subscribed"), t!("Published item size: {size}", size = size_str))
            }
        } else {
            size_str
        };
        if let Some(evidence) = dependency {
            if !hint.is_empty() {
                hint.push_str(" · ");
            }
            hint.push_str(evidence.label());
        }
        hint
    }

    fn history_row_hint(&self, app: AppId, id: u64) -> &'static str {
        if let Some(original) = self.unconfirmed(app, id) {
            original.notice()
        } else if let Some(item) = self.detail(app, id) {
            item.summary()
        } else {
            t!("Installed locally")
        }
    }

    fn related_rows(&self, app: AppId, id: u64) -> Vec<(u64, String, &'static str)> {
        self.visible_dependencies(app, id)
            .map(|(child, name)| {
                let cached = self.detail(app, child);
                let label = cached.map_or(name, |r| r.display_title(name)).to_owned();
                let local = self.local_inventory.snapshot(app).and_then(|disk| disk.state(child));
                let state = if let Some(notice) = self.unconfirmed(app, child)
                    .map(Unconfirmed::notice)
                    .or_else(|| cached.and_then(Record::change_error_notice))
                {
                    notice
                } else {
                    match (self.is_subscribed_in_view(app, child), local) {
                        (Some(false), _) if cached.is_some_and(|r| r.kept_files) => t!("Unsubscribed. Local files were kept."),
                        (Some(false), _) => t!("Unsubscribed"),
                        (Some(true), Some(false)) => t!("Subscribed; awaiting download or sync"),
                        (Some(true), Some(true)) => t!("Subscribed and installed locally"),
                        (Some(true), None) => t!("Subscribed; local installation unconfirmed"),
                        (None, Some(false)) => t!("Not installed locally; subscription unknown"),
                        (None, Some(true)) => t!("Installed locally"),
                        (None, None) => cached.map_or(t!("Details not cached"), Record::summary),
                    }
                };
                (child, label, state)
            })
            .collect()
    }

    // Return (known missing, unconfirmed). A gap in a paginated subscription
    // listing or an unreadable disk is not evidence that an item is missing.
    fn management_dependency_evidence(&self, app: AppId, item: u64) -> DependencyEvidence {
        if self.disconnected || self.catalog_app != app || self.is_subscribed_in_view(app, item) != Some(true)
            || !self.detail(app, item).is_some_and(|row| row.detail_cached)
        {
            return DependencyEvidence::Unknown;
        }
        let (missing, unknown) = self.dependency_gaps(app, item);
        let complete = matches!(self.dependency_coverage_in_view(app, item),
            DependencyCoverage::Complete | DependencyCoverage::Empty);
        DependencyEvidence::classify(!missing.is_empty(), complete, unknown != 0)
    }

    fn dependency_gaps(&self, app: AppId, id: u64) -> (BTreeSet<u64>, usize) {
        let disk = self.local_inventory.snapshot(app);
        client::workshop::dependency_gaps(self.visible_dependencies(app, id).map(|(child, _)|
            (child, self.is_subscribed_in_view(app, child), disk.and_then(|local| local.state(child)))))
    }

    #[cfg(test)]
    fn missing_dependency_count(&self, app: AppId, id: u64) -> (usize, usize) {
        let (missing, unknown) = self.dependency_gaps(app, id);
        (missing.len(), unknown)
    }
}

fn item_header_with_size(id: u64, status: &str, title: &str, metadata_size: u64, live: bool) -> String {
    let mut header = format_detail_header(id, status, title);
    if !live && metadata_size != 0 {
        header.push_str(&format!(" · {}", t!("Published item size: {size}", size = format_bytes(metadata_size))));
    }
    header
}

fn transfer_text(transfer: ItemTransfer) -> String {
    let (phase, size) = match transfer {
        ItemTransfer::Downloading(size) => (t!("Downloading"), size),
        ItemTransfer::Receiving { received, total } => {
            let phase = t!("Downloading");
            let have = format_bytes(received);
            return match total.filter(|&n| n != 0 && n >= received) {
                Some(total) => {
                    let percent = (u128::from(received) * 100) / u128::from(total);
                    format!("{phase} · {have} / {} ({percent}%)", format_bytes(total))
                }
                None => format!("{phase} · {have} · {}", t!("Current transfer size unknown")),
            };
        }
        ItemTransfer::UpdatePending(size) => (t!("Update pending"), size),
    };
    let measured = match size {
        None => t!("Current transfer size unknown").to_owned(),
        Some(n) => {
            let bytes = if n == 0 { "0 B".to_owned() } else { format_bytes(n) };
            t!("Current transfer size: {size}", size = bytes)
        }
    };
    format!("{phase} · {measured}")
}

// Common row/detail presentation. One wrapped, inert line: no response,
// focus ID, subscription/catalogue mutation, network request or control.
fn paint_transfer_readout(p: &egui::Painter, pos: egui::Pos2, width: f32, scale: f32,
    color: egui::Color32, transfer: ItemTransfer) -> Rect {
    paint::wrapped(p, pos, &transfer_text(transfer), w::font(17.0 * scale), color, width.max(1.0), 3)
}

fn caption(ui: &Ui, f: &Frame, y: &mut f32, text: &str) {
    let color = if f.is_steam_skin() {
        SpPalette::GREYNEUTRAL_12
    } else {
        f.t.text_dim
    };
    let rect = paint::wrapped(ui.painter(), pos2(f.view.left() + f.pad, *y), text,
        w::font(19.0 * f.s), color, f.view.width() - 2.0 * f.pad, 3);
    *y += rect.height() + 14.0 * f.s;
}

#[allow(clippy::too_many_arguments)]
fn ws_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    label: &str,
    hint: &str,
    action: QaAction,
) -> super::Hit {
    if !f.is_steam_skin() {
        let hit = compact_row(bp, ui, f, id, rect, icon, label, hint);
        if !matches!(action, QaAction::Dependency) {
            qa_record(bp.workshop.qa_frame.as_mut(), ui, id, action, &hit);
        }
        return hit;
    }
    let s = f.s;
    let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
    if !matches!(action, QaAction::Dependency) {
        qa_record(bp.workshop.qa_frame.as_mut(), ui, id, action, &hit);
    }
    if hit.focused {
        bp.focus.hide_ring();
    }
    let p = ui.painter();
    let r = paint::radius(2.0 * s);
    let (fill, ink, sub_ink, border) = if hit.focused {
        (
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::FOCUS_BG,
        )
    } else {
        (
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_12,
            SpPalette::GREYNEUTRAL_11,
            SpPalette::GREYNEUTRAL_8,
        )
    };
    p.rect_filled(rect, r, fill);
    p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
    let cy = rect.center().y;
    let icon_x = rect.left() + 18.0 * s;
    p.text(
        pos2(icon_x, cy),
        Align2::LEFT_CENTER,
        icon,
        w::font(19.0 * s),
        if hit.focused { ink } else { SpPalette::BLUE_8 },
    );
    let hint_w = if hint.is_empty() {
        0.0
    } else {
        let hw = paint::text_width(p, hint, w::font_semibold(15.0 * s));
        paint::line(
            p,
            pos2(rect.right() - 16.0 * s, cy),
            Align2::RIGHT_CENTER,
            hint,
            w::font_semibold(15.0 * s),
            sub_ink,
            (rect.width() * 0.35).max(1.0),
        );
        hw + 24.0 * s
    };
    let text_x = icon_x + 30.0 * s;
    paint::line(
        p,
        pos2(text_x, cy),
        Align2::LEFT_CENTER,
        label,
        w::font_semibold(18.0 * s),
        ink,
        (rect.right() - text_x - hint_w - 16.0 * s).max(1.0),
    );
    hit
}

// Measure title and secondary label before registering the actual item hit.
// The hint reservation is its capped rendered width, never its unbounded
// original width. Narrow 150% layouts stack the hint and grow the same row.
struct WorkshopItemLayout {
    height:f32, stacked:bool, title:Option<std::sync::Arc<egui::Galley>>,
    hint:Option<std::sync::Arc<egui::Galley>>,
}
fn workshop_item_layout(p:&egui::Painter,width:f32,s:f32,label:&str,hint:&str,steam:bool)->WorkshopItemLayout {
    let base=(64.0*s).max(44.0);
    if !steam{return WorkshopItemLayout{height:base,stacked:false,title:None,hint:None};}
    let available=(width-64.0*s).max(1.0);
    let hint_font=w::font_semibold(15.0*s);
    let hint_width=if hint.is_empty(){0.0}else{paint::text_width(p,hint,hint_font.clone()).min(available*0.35)};
    let gap=if hint_width>0.0{16.0*s}else{0.0};
    let stacked=hint_width>0.0&&available-hint_width-gap<128.0*s;
    let layout=|text:&str,font,limit:f32,rows|{
        let mut job=egui::text::LayoutJob::simple(text.to_owned(),font,egui::Color32::PLACEHOLDER,limit.max(1.0));
        job.wrap.max_rows=rows;job.wrap.break_anywhere=true;job.wrap.overflow_character=Some('\u{2026}');
        p.layout_job(job)
    };
    let title=layout(label,w::font_semibold(18.0*s),if stacked {available}else{available-hint_width-gap},3);
    let hint=(!hint.is_empty()).then(||layout(hint,hint_font,if stacked{available}else{hint_width},if stacked{2}else{1}));
    let secondary=hint.as_ref().map_or(0.0,|g|g.size().y);
    let height=base.max(20.0*s+if stacked{title.size().y+secondary+6.0*s}else{title.size().y.max(secondary)});
    WorkshopItemLayout{height,stacked,title:Some(title),hint}
}
fn workshop_item_row(bp:&mut BigPicture,ui:&mut Ui,f:&Frame,id:Id,rect:Rect,label:&str,hint:&str,layout:WorkshopItemLayout)->super::Hit{
    if layout.title.is_none(){return ws_row(bp,ui,f,id,rect,icons::CUBE,label,hint,QaAction::Item);}
    let hit=bp.focus.item(ui,id,rect,ui.clip_rect(),Place::Page);
    qa_record(bp.workshop.qa_frame.as_mut(),ui,id,QaAction::Item,&hit);
    if hit.focused{bp.focus.hide_ring();}
    paint_measured_item(ui.painter(), rect, f.s, hit.focused, label, hint, layout);
    hit
}
fn paint_measured_item(p:&egui::Painter, rect: Rect, s:f32, focused:bool,
    label:&str, hint:&str, layout:WorkshopItemLayout) {
    let Some(title) = layout.title else { return };
    let cy=rect.center().y;
    let (fill,ink,sub_ink,border)=if focused {
        (SpPalette::FOCUS_BG,SpPalette::FOCUS_INK,SpPalette::GREYNEUTRAL_6,SpPalette::FOCUS_BG)
    }else{(SpPalette::GREYNEUTRAL_6,SpPalette::GREYNEUTRAL_12,SpPalette::GREYNEUTRAL_11,SpPalette::GREYNEUTRAL_8)};
    let r=paint::radius(2.0*s);
    p.rect_filled(rect,r,fill);p.rect_stroke(rect,r,Stroke::new(1.0,border),StrokeKind::Inside);
    p.text(pos2(rect.left()+18.0*s,cy),Align2::LEFT_CENTER,icons::CUBE,w::font(19.0*s),
        if focused{ink}else{SpPalette::BLUE_8});
    let tx=rect.left()+48.0*s;
    if layout.stacked {
        let h=layout.hint.as_ref().map_or(0.0,|g|g.size().y);
        let y=cy-(title.size().y+h+6.0*s)/2.0;
        let title_rect=paint::line_galley(p,pos2(tx,y),Align2::LEFT_TOP,label,title,ink);
        if let Some(g)=layout.hint{
            paint::line_galley(p,pos2(tx,title_rect.bottom()+6.0*s),Align2::LEFT_TOP,hint,g,sub_ink);
        }
    }else{
        paint::line_galley(p,pos2(tx,cy),Align2::LEFT_CENTER,label,title,ink);
        if let Some(g)=layout.hint{
            paint::line_galley(p,pos2(rect.right()-16.0*s,cy),Align2::RIGHT_CENTER,hint,g,sub_ink);
        }
    }
}

fn item_row_id(owner: SteamId, app: AppId, id: u64) -> Id {
    Id::unique(("ws-item", owner, app, id))
}

fn catalog_row_id(owner: SteamId, app: AppId, tab: WorkshopTab, id: u64) -> Id {
    Id::unique(("ws-cat", owner, app, tab as u8, id))
}

// A row is an exact entity and view, not an index or painted title. Retire
// old contact/A proofs on receipt replacement, page/sort change, geometry
// shift, missing frame, account/login change, or a higher input owner.
#[derive(Clone, Copy, PartialEq)]
struct ListRowScope {
    owner: SteamId, app: AppId, tab: WorkshopTab, page: u32,
    epoch: u64, page_epoch: u64, revision: u64, item: u64,
    subscription: Option<bool>, bounds: Rect, clip: Rect,
}
// Keep geometry separate from input receipts: a previously visible controller
// row can need reveal without changing its catalog receipt, index or ID.
#[derive(Clone, Copy)]
struct ListGeometryWitness {
    scope: ListRowScope,
    frame: u64,
    content_top: f32,
    scale: f32,
}

impl ListGeometryWitness {
    fn needs_reveal(self, next: Self) -> bool {
        let (a, b) = (self.scope, next.scope);
        if (a.owner, a.app, a.tab, a.page, a.epoch, a.page_epoch, a.revision, a.item)
            != (b.owner, b.app, b.tab, b.page, b.epoch, b.page_epoch, b.revision, b.item)
            || self.frame.checked_add(1) != Some(next.frame)
            || !a.clip.contains_rect(a.bounds)
            || !b.clip.is_positive() || !b.clip.is_finite()
            || !b.bounds.is_positive() || !b.bounds.is_finite()
            || b.clip.contains_rect(b.bounds)
        {
            return false;
        }

        let changed = |a: f32, b: f32| (a - b).abs() > 0.5;
        self.scale != next.scale
            || changed(a.bounds.width(), b.bounds.width())
            || changed(a.bounds.height(), b.bounds.height())
            || changed(a.clip.height(), b.clip.height())
            // Exclude the page's scroll translation, but include reflow of
            // preceding rows, a new status banner, and responsive wrapping.
            || changed(a.bounds.top() - self.content_top, b.bounds.top() - next.content_top)
    }
}

#[derive(Clone, Copy)]
struct ListObservation {
    scope: ListRowScope,
    contact: Option<super::super::RecordingContactDown>,
}
#[derive(Default)]
struct ListActivation {
    frame: Option<u64>,
    previous: Vec<ListObservation>,
    current: Vec<ListObservation>,
    seen: BTreeSet<u64>,
}
impl ListActivation {
    fn begin(&mut self, frame:u64, active:bool) {
        if !active { *self=Self::default(); }
        else if self.frame!=Some(frame) {
            if self.frame.and_then(|f|f.checked_add(1))==Some(frame) {
                std::mem::swap(&mut self.previous,&mut self.current);
            } else { self.previous.clear(); }
            self.current.clear(); self.seen.clear(); self.frame=Some(frame);
        }
    }
    fn observe(&mut self, scope:ListRowScope, full:bool, activated:bool,
        fresh_a:bool, primary_click:bool, events:&[egui::Event])->DependencyIntent {
        if self.frame.is_none() || !self.seen.insert(scope.item) { return DependencyIntent::Ignore; }
        if !full {
            return if activated && (fresh_a||primary_click) { DependencyIntent::Reveal } else { DependencyIntent::Ignore };
        }
        let old=self.previous.iter().find(|r|r.scope==scope);
        let stable=old.is_some();
        let (contact,release)=super::super::recording_contact_edges(events,scope.bounds,old.and_then(|r|r.contact),stable);
        self.current.push(ListObservation{scope,contact});
        if activated && stable && ((primary_click&&release)||(fresh_a&&!primary_click)) {
            DependencyIntent::Open
        } else { DependencyIntent::Ignore }
    }
}
fn list_full_response(scope:ListRowScope, hit:&super::Hit)->bool {
    scope.bounds.is_finite() && scope.bounds.is_positive() && scope.clip.is_finite()
        && scope.clip.is_positive() && scope.clip.contains_rect(scope.bounds)
        && hit.response.as_ref().is_some_and(|r|r.enabled() && r.rect==scope.bounds && r.interact_rect==scope.bounds)
}
fn list_gesture(bp:&mut BigPicture,ui:&Ui,scope:ListRowScope,hit:&super::Hit,controller:bool)->DependencyIntent{
    scoped_list_gesture(&mut bp.workshop.list_activation,ui,scope,hit,controller)
}
fn scoped_list_gesture(activation:&mut ListActivation,ui:&Ui,scope:ListRowScope,hit:&super::Hit,controller:bool)->DependencyIntent {
    let primary=hit.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
    let full=list_full_response(scope,hit);
    ui.input(|input|{
        let pointer=input.pointer.primary_down()||input.pointer.primary_released()
            || input.events.iter().any(|e|matches!(e,egui::Event::Touch{..}));
        activation.observe(scope,full,hit.activated,controller&&!pointer,primary,&input.events)
    })
}
fn recover_list_focus(bp:&mut BigPicture,id:Id){
    bp.focus.take_press();
    bp.focus.current=Some(id);
    bp.focus.by_pointer=false;
    bp.focus.moved=true;
    bp.preferred=Some(id);
}
fn reveal_list_bounds(bp: &mut BigPicture, f: &Frame, top: f32, bounds: Rect, clip: Rect) {
    reveal_list_scroller(bp.scroller("page"), f.view.top(), f.s, top, bounds, clip);
}

fn reveal_list_scroller(
    scroller: &mut super::super::focus::Scroller,
    view_top: f32,
    scale: f32,
    top: f32,
    bounds: Rect,
    clip: Rect,
) {
    let offset = (clip.top() - view_top).max(0.0);
    scroller.reveal(bounds.top() - top - offset, bounds.bottom() - top - offset, clip.height(), 12.0 * scale);
}
fn recover_reflowed_list_row(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, layout: ListGeometryWitness,
) {
    if bp.focus.current != Some(id) || bp.focus.by_pointer || bp.focus.moved
        || !bp.workshop.list_geometry.is_some_and(|previous| previous.needs_reveal(layout))
        || ui.input(|input| input.smooth_scroll_delta.y != 0.0
            || input.pointer.primary_down() || input.pointer.primary_released()
            || input.events.iter().any(|e| matches!(e, egui::Event::Touch { .. })))
    {
        return;
    }
    // Just reveal the same row. No old A, pager proof, or pointer contact
    // can open another target while this layout is being reconciled.
    recover_list_focus(bp, id);
    bp.workshop.list_activation.begin(layout.frame, false);
    bp.workshop.pager_activation.begin(layout.frame, false);
    reveal_list_bounds(bp, f, layout.content_top, layout.scope.bounds, layout.scope.clip);
    ui.ctx().request_repaint();
}

fn history_page_for_index(index:usize)->u32 {
    1+(index as u64/CATALOG_PAGE_SIZE).min(u64::from(u32::MAX-1)) as u32
}

fn open_catalog_detail(bp: &mut BigPicture, tab: WorkshopTab, page: u32, anchor: ListAnchor, now: f64) {
    bp.workshop.catalog_reconnect_return = None;
    bp.workshop.catalog_return = Some((tab, page, anchor));
    bp.focus.current = Some(catalog_row_id(anchor.owner, anchor.app, tab, anchor.item));
    bp.focus.by_pointer = false;
    bp.open(Page::Workshop(anchor.owner, anchor.app, Some(anchor.item)), now);
}

// Only the live catalog may consume a return bookmark or clear it on
// explicit navigation. A settling receipt can arrive behind a cover or in a
// discarded layout pass; let the next live pass reconcile the exact identity.
fn take_catalog_return(
    pending: &mut Option<(WorkshopTab, u32, ListAnchor)>,
    live: (WorkshopTab, SteamId, AppId),
    settled_page: Option<u32>,
    current: Option<Id>,
    back: Id,
    focus_pass: bool,
) -> Option<ListAnchor> {
    if !focus_pass {
        return None;
    }
    let (tab, owner, app) = live;
    let (saved_tab, saved_page, anchor) = (*pending)?;
    let returned_row = catalog_row_id(owner, app, tab, anchor.item);
    if (saved_tab, anchor.owner, anchor.app) != live
        || current.is_some_and(|id| id != back && id != returned_row)
    {
        *pending = None;
        return None;
    }
    let page = settled_page?;
    *pending = None;
    (page == saved_page).then_some(anchor)
}

/// Reconcile focus against the currently accepted page, not the cached rows
/// left on screen by a pending or failed refresh.
fn reconcile_catalog_focus(
    bp: &mut BigPicture,
    scope: (WorkshopTab, SteamId, AppId),
    ids: &[u64],
    back: Id,
    focus_pass: bool,
) -> (bool, Option<u64>) {
    let (tab, owner, app) = scope;
    let (receipt, revision) = match tab {
        WorkshopTab::Browse => (&bp.workshop.browse_receipt, bp.workshop.browse_revision),
        WorkshopTab::Subscribed => (&bp.workshop.sub_receipt, bp.workshop.sub_revision),
        WorkshopTab::History => return (false, None),
    };
    let settled_page = receipt.shown_page().filter(|_| !receipt.loading() && !receipt.failed());
    if let Some(bookmark) = bp.workshop.catalog_reconnect_return {
        // An explicit directional move may itself make this pass ineligible
        // to restore. Retire it immediately instead of waiting for a later
        // direction that happens to return to Back.
        let moved = bp.focus.moved && bp.focus.direction_source_id().is_some()
            && bp.page() == Page::Workshop(owner, app, None);
        if moved {
            bp.workshop.catalog_reconnect_return = None;
        } else if !focus_pass {
            return (false, None);
        } else if !bookmark.keeps_focus(scope, bp.focus.current, back) {
            bp.workshop.catalog_reconnect_return = None;
        } else if let Some(page) = settled_page.filter(|_| !bp.workshop.disconnected) {
            bp.workshop.catalog_reconnect_return = None;
            if page == bookmark.page {
                let row = bookmark.target(ids);
                recover_list_focus(bp, row.map_or(back, |id| catalog_row_id(owner, app, tab, id)));
                return (true, row);
            }
        } else {
            // The old row is not present while awaiting authoritative data.
            // Park on the actual Back control rather than an arbitrary pill.
            if bp.focus.current != Some(back) {
                recover_list_focus(bp, back);
            }
            return (false, None);
        }
    }
    let returned = take_catalog_return(
        &mut bp.workshop.catalog_return, scope, settled_page, bp.focus.current, back, focus_pass,
    );
    // Visibility retirement can remove a preceding row without advancing the
    // transport receipt. Recover on a live pass only.
    let refreshed = settled_page.filter(|_| focus_pass).and_then(|page| {
        bp.workshop.catalog_focus.filter(|saved| {
            saved.needs_reveal(tab, page, owner, app, revision, ids, bp.focus.current)
        })
    });
    let Some(anchor) = returned.or_else(|| refreshed.map(|saved| saved.anchor)) else {
        return (false, None);
    };
    let row = catalog_return_target_with_fallback(anchor, bp.workshop.catalog_fallback_neighbor, ids);
    recover_list_focus(bp, row.map_or(back, |id| catalog_row_id(owner, app, tab, id)));
    (true, row)
}

fn catalog_return_target(anchor: ListAnchor, ids: &[u64]) -> Option<u64> {
    catalog_return_target_with_fallback(anchor, None, ids)
}

fn catalog_return_target_with_fallback(
    anchor: ListAnchor,
    fallback: Option<(SteamId, AppId, u64, u64)>,
    ids: &[u64],
) -> Option<u64> {
    if ids.contains(&anchor.item) {
        Some(anchor.item)
    } else {
        anchor.neighbor.filter(|id| ids.contains(id))
            .or_else(|| fallback
                .filter(|&(owner, app, item, _)| (owner, app, item) == (anchor.owner, anchor.app, anchor.item))
                .map(|(_, _, _, prev)| prev)
                .filter(|id| ids.contains(id)))
            .or_else(|| ids.first().copied())
    }
}

fn anchor_item(bp: &mut BigPicture, owner: SteamId, app: AppId, id: u64) {
    bp.focus.current = Some(item_row_id(owner, app, id));
    bp.focus.by_pointer = false;
}

const MAX_DEPENDENCY_DEPTH: usize = 32;
// Published file IDs are nonzero. Only the local confirmation route may use
// this sentinel; it returns before all catalog/detail/sync dispatch below.
const UNSUBSCRIBE_REVIEW: u64 = 0;

// Keep the stable focus ID for navigation/back; bind each actual press to
// the action/state and full visible geometry so an asynchronous direction
// change cannot turn old Subscribe release into a new Unsubscribe review.
#[derive(Clone, Copy, PartialEq)]
struct SubscriptionScope {
    target: UnsubscribeTarget,
    launch_epoch: u64,
    page_epoch: u64,
    subscription: Option<bool>,
    bounds: Rect,
    clip: Rect,
}

trait WorkshopPressScope: Copy + PartialEq {
    fn bounds(self) -> Rect;
}

impl WorkshopPressScope for SubscriptionScope {
    fn bounds(self) -> Rect { self.bounds }
}

struct WorkshopActivation<S> {
    last: Option<(u64, S, Option<super::super::RecordingContactDown>)>,
}

impl<S> Default for WorkshopActivation<S> {
    fn default() -> Self { Self { last: None } }
}

type SubscriptionActivation = WorkshopActivation<SubscriptionScope>;

impl<S: WorkshopPressScope> WorkshopActivation<S> {
    fn observe(&mut self, frame: u64, scope: Option<S>, activated: bool,
        fresh_a: bool, primary_click: bool, events: &[egui::Event]) -> bool {
        let previous = self.last.take();
        let Some(scope) = scope else { return false };
        let stable = previous.is_some_and(|(old, target, _)| old.checked_add(1) == Some(frame) && target == scope);
        let (contact, release) = super::super::recording_contact_edges(events, scope.bounds(),
            previous.and_then(|(_, _, contact)| contact), stable);
        self.last = Some((frame, scope, contact));
        activated && stable && ((primary_click && release) || (fresh_a && !primary_click))
    }
}

fn subscription_row(target: UnsubscribeTarget) -> Id {
    Id::unique(("ws-toggle-sub", target.owner, target.app, target.item))
}

fn begin_unsubscribe(bp: &mut BigPicture, target: UnsubscribeTarget, now: f64) {
    if target.item == 0 || bp.page() != Page::Workshop(target.owner, target.app, Some(target.item)) { return; }
    bp.focus.current = Some(subscription_row(target));
    bp.focus.by_pointer = false;
    bp.open(Page::Workshop(target.owner, target.app, Some(UNSUBSCRIBE_REVIEW)), now);
    bp.workshop.confirm_unsubscribe = Some(UnsubscribeReview {
        target, visit: unsubscribe_review_visit(bp, target), rechecking: false, recheck_positive: None,
    });
    let cancel = UnsubscribeChoice::Cancel.focus_id(target);
    bp.focus.current = Some(cancel);
    bp.preferred = Some(cancel);
    bp.focus.moved = true;
}

fn unsubscribe_review_visit(bp: &BigPicture, target: UnsubscribeTarget) -> DetailVisit {
    let parent = match bp.stack.iter().rev().nth(2) {
        Some(Page::Workshop(owner, app, Some(item))) if (*owner, *app) == (target.owner, target.app)
            && *item != UNSUBSCRIBE_REVIEW => Some(*item),
        _ => None,
    };
    DetailVisit { owner: target.owner, app: target.app, item: target.item,
        launch_epoch: bp.workshop.detail_launch_epoch, language: bp.workshop.language,
        page_epoch: bp.page_focus_epoch, parent }
}

fn review_target(bp: &BigPicture, owner: SteamId, app: AppId) -> Option<UnsubscribeTarget> {
    let review = bp.workshop.confirm_unsubscribe?;
    let target = review.target;
    (target.owner == owner && target.owner == bp.workshop.owner && target.app == app && target.item != 0
        && bp.page() == Page::Workshop(owner, app, Some(UNSUBSCRIBE_REVIEW))
        && bp.stack.iter().rev().nth(1) == Some(&Page::Workshop(owner, app, Some(target.item)))
        && review.visit == unsubscribe_review_visit(bp, target))
        .then_some(target)
}

fn finish_unsubscribe(bp: &mut BigPicture, target: UnsubscribeTarget, decision: UnsubscribeDecision, now: f64) -> Option<Command> {
    if review_target(bp, target.owner, target.app) != Some(target) { return None; }
    let command = match decision {
        UnsubscribeDecision::Cancel => None,
        UnsubscribeDecision::Send(command) => {
            if bp.workshop.unsubscribe_review_available(target) != Some(true) { return None; }
            // Do not pop on a stale or rejected admission. The navigation
            // edge belongs to actual Cancel or this exact admitted action.
            Some(bp.workshop.track_command(target, command)?)
        }
    };
    bp.workshop.confirm_unsubscribe = None;
    bp.workshop.align_detail_visit(None);
    bp.back(now);
    bp.focus.current = Some(subscription_row(target));
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    command
}

fn dependency_row_id(owner: SteamId, link: DependencyLink) -> Id {
    Id::unique(("ws-related", owner, link.app, link.parent, link.child))
}

fn sync_dependency_path(bp: &mut BigPicture, owner: SteamId, app: AppId) {
    let mut path: Vec<_> = bp.stack.iter().rev().map_while(|page| match page {
        Page::Workshop(who, game, Some(id)) if *who == owner && *game == app && *id != 0 => Some(*id),
        _ => None,
    }).take(MAX_DEPENDENCY_DEPTH).collect();
    path.reverse();
    bp.workshop.dependency = match path.as_slice() {
        [.., parent, child] => Some(DependencyLink { app, parent: *parent, child: *child }),
        _ => None,
    };
    bp.workshop.dependency_path = path;
}

#[derive(Clone, Copy, PartialEq)]
struct DependencyRowScope {
    owner: SteamId,
    launch_epoch: u64,
    page_epoch: u64,
    link: DependencyLink,
    bounds: Rect,
    clip: Rect,
}

#[derive(Clone, Copy)]
struct DependencyRowObservation {
    scope: DependencyRowScope,
    contact_down: Option<super::super::RecordingContactDown>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DependencyIntent {
    Ignore,
    Reveal,
    Open,
}

#[derive(Default)]
struct DependencyActivation {
    frame: Option<u64>,
    previous: Vec<DependencyRowObservation>,
    current: Vec<DependencyRowObservation>,
    seen: BTreeSet<u64>,
}

impl DependencyActivation {
    fn begin(&mut self, frame: u64, active: bool) {
        if !active {
            self.frame = None;
            self.previous.clear();
            self.current.clear();
            self.seen.clear();
        } else if self.frame != Some(frame) {
            if self.frame.and_then(|last| last.checked_add(1)) == Some(frame) {
                std::mem::swap(&mut self.previous, &mut self.current);
            } else {
                self.previous.clear();
            }
            self.current.clear();
            self.seen.clear();
            self.frame = Some(frame);
        }
    }

    fn observe(
        &mut self, scope: DependencyRowScope, full_response: bool, activated: bool,
        fresh_a: bool, primary_click: bool, events: &[egui::Event],
    ) -> (DependencyIntent, bool) {
        if self.frame.is_none() || !self.seen.insert(scope.link.child) {
            return (DependencyIntent::Ignore, false);
        }
        if !full_response {
            return (if activated && (fresh_a || primary_click) {
                DependencyIntent::Reveal
            } else {
                DependencyIntent::Ignore
            }, false);
        }
        let previous = self.previous.iter().find(|row| row.scope == scope);
        let stable = previous.is_some();
        // Reuse ROOT's raw contact matcher: same pointer or touch ID, inside
        // the same stable geometry, without substituting an egui release alone.
        let (contact_down, release) = super::super::recording_contact_edges(
            events, scope.bounds, previous.and_then(|row| row.contact_down), stable,
        );
        self.current.push(DependencyRowObservation { scope, contact_down });
        let fresh_contact = primary_click && release;
        let authorized = activated && stable && (fresh_contact || (fresh_a && !primary_click));
        (if authorized { DependencyIntent::Open } else { DependencyIntent::Ignore }, stable)
    }
}

fn dependency_full_response(scope: DependencyRowScope, hit: &super::Hit) -> bool {
    scope.bounds.is_finite() && scope.bounds.is_positive()
        && scope.clip.is_finite() && scope.clip.is_positive() && scope.clip.contains_rect(scope.bounds)
        && hit.response.as_ref().is_some_and(|r| {
            r.enabled() && r.rect == scope.bounds && r.interact_rect == scope.bounds
        })
}

fn open_dependency(bp: &mut BigPicture, link: DependencyLink, now: f64) -> bool {
    let owner = bp.workshop.owner;
    if owner == 0 || bp.page() != Page::Workshop(owner, link.app, Some(link.parent)) { return false; }
    sync_dependency_path(bp, owner, link.app);
    if bp.workshop.dependency_path.len() >= MAX_DEPENDENCY_DEPTH
        || bp.workshop.dependency_path.contains(&link.child)
        || !bp.workshop.visible_dependencies(link.app, link.parent).any(|(id, _)| id == link.child)
    { return false; }
    bp.focus.current = Some(dependency_row_id(owner, link));
    bp.focus.by_pointer = false;
    bp.open(Page::Workshop(owner, link.app, Some(link.child)), now);
    sync_dependency_path(bp, owner, link.app);
    true
}

fn finish_detail(
    bp: &mut BigPicture, ctx: &egui::Context, chosen: Option<DependencyLink>, now: f64, height: f32,
) -> f32 {
    // The host still clamps the outgoing parent's scroller with this height.
    // Navigation must not replace it with the selected row's bottom.
    if let Some(link) = chosen && open_dependency(bp, link, now) {
        ctx.request_repaint();
    }
    height
}

fn finish_list(bp: &mut BigPicture, activated: Option<ListAnchor>, now: f64, height: f32) -> f32 {
    if let Some(anchor) = activated {
        bp.workshop.list_anchor = Some(anchor);
        bp.workshop.restore_on_list = true;
        anchor_item(bp, anchor.owner, anchor.app, anchor.item);
        bp.open(Page::Workshop(anchor.owner, anchor.app, Some(anchor.item)), now);
    }
    // The outer frame still clamps the outgoing list's scroller after open().
    height
}

fn inert_workshop_hit() -> super::Hit {
    super::Hit { focused: false, activated: false, glow: 0.0, response: None }
}

/// Register only real actions. Shared Muted buttons elsewhere intentionally
/// retain focus; Workshop needs DPAD to step across them (offline/in-flight
/// sync or subscription, first/last page) without landing on a no-op.
/// Preserve the shared idle dimensions and colors for both skins.
#[allow(clippy::too_many_arguments)]
fn workshop_pill(
    bp: &mut BigPicture, ui: &Ui, theme: &ui::Theme, s: f32, id: Id,
    at: egui::Pos2, room: f32, icon: Option<&str>, label: &str, kind: paint::Kind, action: QaAction,
) -> (Rect, super::Hit) {
    let preferred = paint::pill_width(ui, icon.is_some(), label, s);
    let width = preferred.min(room.max(1.0));
    let slot = Rect::from_min_size(at, vec2(width, 72.0 * s));
    let steam = super::is_steam_skin(ui.ctx());
    if kind != paint::Kind::Muted && width >= paint::MIN_HIT_TARGET_PX {
        let hit = if width == preferred {
            super::button_with_theme(bp, ui, theme, s, id, at, 0.0, icon, label, kind, None).1
        } else if steam {
            use crate::bigpicture::steam_ui::primitives::{SpButtonKind, sp_button};
            let h = (50.0 * s).max(paint::MIN_HIT_TARGET_PX).min(slot.height());
            let rect = Rect::from_center_size(slot.center(), vec2(width, h));
            let kind = match kind {
                paint::Kind::Primary => SpButtonKind::InstallBlue,
                paint::Kind::Play => SpButtonKind::PlayGreen,
                paint::Kind::Danger => SpButtonKind::Danger,
                paint::Kind::Secondary | paint::Kind::Muted => SpButtonKind::Neutral,
            };
            sp_button(ui, &mut bp.focus, id, rect, ui.clip_rect(), icon, label, kind, None, s)
        } else {
            let hit = bp.focus.item(ui, id, slot, ui.clip_rect(), Place::Page);
            let shown = paint::pill(ui, theme, slot, icon, label, kind, &hit, s, None);
            if hit.focused { bp.focus.ring_around(shown, shown.height() / 2.0); }
            hit
        };
        if full_workshop_pill(ui.clip_rect().intersect(ui.ctx().content_rect()), &hit) {
            qa_record(bp.workshop.qa_frame.as_mut(), ui, id, action, &hit);
        }
        return (slot, hit);
    }
    let hit = inert_workshop_hit();
    if steam {
        use crate::bigpicture::steam_skin::{SpMetrics, SpTypography};
        let h = (50.0 * s).max(paint::MIN_HIT_TARGET_PX).min(slot.height());
        let rect = Rect::from_center_size(slot.center(), vec2(slot.width(), h));
        let p = ui.painter();
        let radius = paint::radius(SpMetrics::RADIUS_SM * s);
        p.rect_filled(rect, radius, SpPalette::GREYNEUTRAL_5);
        p.rect_stroke(rect, radius, Stroke::new(1.0, SpPalette::GREYNEUTRAL_8), StrokeKind::Inside);
        let text = match (icon, label.is_empty()) {
            (Some(ic), false) => format!("{ic}  {label}"),
            (Some(ic), true) => ic.to_owned(),
            (None, _) => label.to_owned(),
        };
        paint::line(p, rect.center(), Align2::CENTER_CENTER, &text, w::font_bold(SpTypography::FIELD_LABEL * s),
            SpPalette::GREYNEUTRAL_10, (rect.width() - 20.0 * s).max(1.0));
    } else {
        paint::pill(ui, theme, slot, icon, label, paint::Kind::Muted, &hit, s, None);
    }
    (slot, hit)
}

fn full_workshop_pill(clip: Rect, hit: &super::Hit) -> bool {
    hit.response.as_ref().is_some_and(|response| {
        response.enabled() && response.rect.is_finite() && response.rect.is_positive()
            && response.rect == response.interact_rect && clip.contains_rect(response.rect)
    })
}

fn workshop_tab_id(owner: SteamId, app: AppId, tab: WorkshopTab) -> Id {
    let prefix = match tab {
        WorkshopTab::Browse => "ws-tab-browse",
        WorkshopTab::Subscribed => "ws-tab-sub",
        WorkshopTab::History => "ws-tab-history",
    };
    Id::unique((prefix, owner, app))
}

pub(in crate::bigpicture) fn management_row_id(owner: SteamId, app: AppId) -> Id {
    Id::unique(("ws-subscribed-entry", owner, app))
}

// Actual navigation ownership comes from the management list's stack
// entry, not from a remembered tab, title, assumed current page or response.
// Its same-owner/app detail visit is still part of the same route.
pub(in crate::bigpicture) fn management_catalog_scope(stack: &[Page]) -> Option<(SteamId, AppId, usize)> {
    let Page::Workshop(owner, app, _) = *stack.last()? else { return None; };
    if owner == 0 || app == 0 { return None; }
    let mut root = stack.len() - 1;
    while root > 0 && matches!(stack.get(root - 1),
        Some(Page::Workshop(other_owner, other_app, _)) if *other_owner == owner && *other_app == app)
    {
        root -= 1;
    }
    if root == 0 || stack.get(root - 1) != Some(&Page::GameManage(app))
        || stack.get(root) != Some(&Page::Workshop(owner, app, None))
    {
        return None;
    }
    Some((owner, app, root))
}

fn workshop_toolbar_back(bp: &mut BigPicture, owner: SteamId, app: AppId, selected: Option<u64>, now: f64) {
    bp.workshop.search_osk_open = false;
    bp.workshop.align_detail_visit(None);
    bp.workshop.confirm_unsubscribe = None;
    if selected.is_some() && bp.workshop.list_anchor.is_some_and(|a| a.owner == owner && a.app == app) {
        bp.workshop.restore_on_list = true;
    }
    bp.back(now);
    if selected.is_some() && bp.page() == Page::Workshop(owner, app, None) {
        bp.focus.by_pointer = false;
    }
}

fn prepare_subscribed_entry(history: &mut History, app: AppId) {
    history.reset_catalog_for_app(app);
    history.discard_search_osk();
    let resume_page = history.sub_resume_page;
    if resume_page.is_none() && !history.submitted_search.is_empty() {
        history.search_text.clear();
        history.submitted_search.clear();
        history.clear_catalog_pages();
    } else {
        // Requery the last accepted page (or its surviving page after shrink),
        // not an unconfirmed page turn. A new visit never reuses old receipts.
        history.forget_list_restore();
        history.sub_page = resume_page.unwrap_or(1);
        history.sub_total = 0;
        history.sub_revision = 0;
        history.sub_items.clear();
        history.sub_receipt = CatalogReceipt::default();
    }
    history.active_tab = WorkshopTab::Subscribed;
    if resume_page.is_none() {
        history.dependency_filter = DependencyFilter::All;
    }
}

pub(in crate::bigpicture) fn open_subscribed(bp: &mut BigPicture, ui: &Ui, f: &Frame, app: AppId, source: Id) -> bool {
    let Some(owner) = super::super::identity::viewer(&f.app.state) else { return false; };
    if !bp.workshop.allows(f.app.demo, f.app.state.steam_id, owner, app)
        || source != management_row_id(owner, app) || bp.page() != Page::GameManage(app)
        || !bp.active || f.app.exiting || !ui.is_enabled() || ui.ctx().will_discard()
        || ui.ctx().current_pass_index() != 0 || !super::super::handoff::focused(ui.ctx())
        || bp.osk_open() || bp.pin_modal_open() || bp.is_lock_screen_active()
        || bp.cloud_conflict.is_open() || bp.launch_dialog || bp.manage.launch.is_some()
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.game_gear_menu.is_some()
        || bp.library_filter_drawer.is_some() || bp.activate_product.is_open()
    {
        return false;
    }
    if !navigate_subscribed(bp, owner, app, source, f.now) { return false; }
    ui.ctx().request_repaint();
    true
}

fn navigate_subscribed(bp: &mut BigPicture, owner: SteamId, app: AppId, source: Id, now: f64) -> bool {
    if owner == 0 || owner != bp.workshop.owner || app == 0
        || source != management_row_id(owner, app) || bp.page() != Page::GameManage(app)
    {
        return false;
    }
    let previous = bp.focus.current;
    let pointer = bp.focus.by_pointer;
    // open() remembers the exact source focus and Back restores that page entry.
    bp.focus.current = Some(source);
    bp.focus.by_pointer = false;
    let target = Page::Workshop(owner, app, None);
    bp.open(target.clone(), now);
    if bp.page() != target {
        bp.focus.current = previous;
        bp.focus.by_pointer = pointer;
        return false;
    }
    prepare_subscribed_entry(&mut bp.workshop, app);
    let tab = workshop_tab_id(owner, app, WorkshopTab::Subscribed);
    bp.focus.take_press();
    bp.focus.redirect_direction(tab);
    bp.preferred = Some(tab);
    true
}

fn history_refresh_id(bp: &BigPicture, owner: SteamId, app: AppId) -> Id {
    Id::unique(("ws-history-refresh", owner, app, bp.page_focus_epoch, bp.workshop.local_inventory.epoch))
}

fn request_history_refresh(bp: &mut BigPicture, owner: SteamId, app: AppId, id: Id) -> bool {
    if bp.workshop.owner != owner || bp.page() != Page::Workshop(owner, app, None)
        || bp.workshop.active_tab != WorkshopTab::History
        || id != history_refresh_id(bp, owner, app)
        || !bp.workshop.local_inventory.refresh_history(app)
    {
        return false;
    }
    // During the single local read the Retry/Refresh pill is inert. Keep
    // focus on the stable History tab rather than a disappearing list row.
    if bp.focus.current == Some(id) {
        recover_list_focus(bp, workshop_tab_id(owner, app, WorkshopTab::History));
    }
    true
}

fn step_workshop_tab(bp: &mut BigPicture, owner: SteamId, app: AppId, forward: bool) {
    bp.workshop.forget_list_restore();
    bp.workshop.active_tab = if forward { bp.workshop.active_tab.next() } else { bp.workshop.active_tab.prev() };
    let target = workshop_tab_id(owner, app, bp.workshop.active_tab);
    bp.focus.take_press();
    bp.focus.redirect_direction(target);
    bp.preferred = Some(target);
}

fn draw_pill_row(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    x: f32,
    rw: f32,
    y: &mut f32,
    items: &[(Id, Option<&str>, &str, paint::Kind, QaAction)],
) -> Option<usize> {
    draw_pill_row_inner(bp,ui,f,x,rw,y,items,PillRowInput::Plain)
}

// Stable control IDs support focus navigation; direction contact/A evidence
// belongs to the exact current page/receipt/geometry, not that reusable ID.
#[derive(Clone, Copy)]
struct PagerView {
    owner:SteamId, app:AppId, tab:WorkshopTab, page:u32, revision:u64,
}
impl PagerView {
    fn scope(self, direction:usize, epoch:u64, page_epoch:u64, bounds:Rect, clip:Rect)->ListRowScope{
        ListRowScope{owner:self.owner,app:self.app,tab:self.tab,page:self.page,epoch,page_epoch,
            revision:self.revision,item:direction as u64+1,subscription:None,bounds,clip}
    }
    fn hit_scope(self,direction:usize,epoch:u64,page_epoch:u64,clip:Rect,hit:&super::Hit)->Option<ListRowScope>{
        // Steam's painted face is shorter than the 72 CSS layout slot.
        // Bind to the real response face, not its surrounding layout slot.
        let bounds=hit.response.as_ref()?.rect;
        Some(self.scope(direction,epoch,page_epoch,bounds,clip))
    }
}
fn draw_pager_row(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,x:f32,rw:f32,y:&mut f32,
    items:&[(Id,Option<&str>,&str,paint::Kind,QaAction)],view:PagerView,active:bool)->Option<usize>{
    bp.workshop.pager_activation.begin(ui.ctx().cumulative_frame_nr(),active);
    draw_pill_row_inner(bp,ui,f,x,rw,y,items,PillRowInput::Pager(view))
}
fn history_pager_revision(ids:&[u64])->u64 {
    use std::hash::{Hash,Hasher};
    let mut hash=std::collections::hash_map::DefaultHasher::new();
    ids.hash(&mut hash);
    hash.finish()
}
// Sync acts on every subscription for one game, never on the selected file.
#[derive(Clone, Copy, PartialEq)]
struct ManualSyncList {
    key: SyncProbeKey,
    tab: WorkshopTab,
    page_epoch: u64,
}

#[derive(Clone, Copy)]
struct WorkshopToolbarPage {
    key: SyncProbeKey, tab: WorkshopTab, page_epoch: u64, selected: Option<u64>,
}

impl WorkshopToolbarPage {
    fn sync_list(self) -> Option<ManualSyncList> {
        (self.selected.is_none() && matches!(self.tab, WorkshopTab::Browse | WorkshopTab::Subscribed))
            .then_some(ManualSyncList { key: self.key, tab: self.tab, page_epoch: self.page_epoch })
    }

    fn controls(self, back: Id, syncing: bool, sync_available: bool, retry: bool, refresh_available: bool)
        -> Vec<(Id, Option<&'static str>, &'static str, paint::Kind, QaAction)> {
        let id = |role: &'static str| Id::unique((role, self.key.owner, self.key.app, self.selected));
        let mut items = vec![(back, Some(icons::CARET_LEFT), t!("Back"), paint::Kind::Secondary, QaAction::Back)];
        if self.sync_list().is_some() {
            let label = if syncing { t!("Syncing this game's subscriptions") } else { t!("Sync all subscriptions for this game") };
            let kind = if sync_available { paint::Kind::Primary } else { paint::Kind::Muted };
            items.push((id("ws-sync"), Some(icons::DOWNLOAD), label, kind, QaAction::Sync));
        }
        if self.selected.is_some() || self.tab != WorkshopTab::History {
            let label = if retry { t!("Retry") } else { t!("Refresh") };
            let kind = if refresh_available { paint::Kind::Secondary } else { paint::Kind::Muted };
            items.push((id("ws-refresh"), Some(icons::REFRESH), label, kind, QaAction::Refresh));
        }
        items
    }
}

fn admit_manual_list_sync(history: &mut History, list: ManualSyncList, copy: Result<SyncCopy, SyncBlock>,
    now: Instant) -> Option<SyncTicket> {
    let app = list.key.app;
    let copy = match copy {
        Ok(copy) => copy,
        Err(reason) => {
            history.manual_sync_status.insert(app, Some(SyncFailure::Blocked(reason)));
            return None;
        }
    };
    let ticket = SyncTicket::manual(list.key.owner, list.key.login, app, Ok(copy), now)?;
    history.begin_scoped_sync(ticket.clone()).then_some(ticket)
}

#[derive(Clone, Copy, PartialEq)]
struct ManualSyncPress { list: ManualSyncList, bounds: Rect, clip: Rect }

impl WorkshopPressScope for ManualSyncPress {
    fn bounds(self) -> Rect { self.bounds }
}

fn manual_sync_pressed(activation: &mut WorkshopActivation<ManualSyncPress>, ui: &Ui,
    list: Option<ManualSyncList>, clip: Rect, hit: &super::Hit, controller: bool) -> bool {
    let scope = list.filter(|_| full_workshop_pill(clip, hit)).and_then(|list|
        hit.response.as_ref().map(|r| ManualSyncPress { list, bounds: r.rect, clip }));
    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let frame = ui.ctx().cumulative_frame_nr();
    ui.input(|i| activation.observe(frame, scope, hit.activated, controller && hit.focused, clicked, &i.events))
}

#[derive(Clone, Copy)]
enum PillRowInput { Plain, Pager(PagerView), Toolbar(Option<ManualSyncList>) }

fn draw_pill_row_inner(
    bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,x:f32,rw:f32,y:&mut f32,
    items:&[(Id,Option<&str>,&str,paint::Kind,QaAction)],input:PillRowInput,
)->Option<usize>{
    let s = f.s;
    let gap = 12.0 * s;
    let pill_h = 72.0 * s;
    let mut cx = x;
    let mut cy = *y;
    let mut activated = None;
    let mut scope_caption = None;
    for (idx, (id, icon, label, kind, action)) in items.iter().enumerate() {
        let preferred = paint::pill_width(ui, icon.is_some(), label, s);
        if matches!(action, QaAction::Sync) && preferred > rw.max(1.0) {
            // Never let a narrow, ellipsized button hide that this is game-wide.
            scope_caption = Some(*label);
        }
        let wdt = preferred.min(rw.max(1.0));
        if cx > x && cx + wdt > x + rw {
            cx = x;
            cy += pill_h + gap;
        }
        let controller=bp.recording_fresh_a&&bp.focus.controller_press_on(*id)&&!bp.focus.moved;
        let (r, hit) = workshop_pill(bp, ui, &f.t, s, *id, pos2(cx, cy), rw - (cx - x), *icon, label, *kind, *action);
        let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
        if matches!(action, QaAction::Sync) {
            // A release from an earlier list visit, tab, app, copy or covered frame
            // is not a new request. Use the actual visible face, not its layout slot.
            let list = match input { PillRowInput::Toolbar(list) => list, _ => None };
            if manual_sync_pressed(&mut bp.workshop.manual_sync_activation, ui, list, clip, &hit, controller) {
                activated.get_or_insert(idx);
            }
        } else if let PillRowInput::Pager(view) = input {
            if *kind!=paint::Kind::Muted
                && let Some(scope)=view.hit_scope(idx,f.app.state.launch_epoch,bp.page_focus_epoch,clip,&hit)
                && scoped_list_gesture(&mut bp.workshop.pager_activation,ui,scope,&hit,controller)==DependencyIntent::Open {
                activated.get_or_insert(idx);
            }
        } else if hit.activated && full_workshop_pill(clip, &hit) {
            activated = Some(idx);
        }
        cx += r.width() + gap;
    }
    *y = cy + pill_h + (14.0 * s).max(8.0);
    if let Some(label) = scope_caption { caption(ui, f, y, label); }
    activated
}

fn workshop_search_id(owner: SteamId, app: AppId) -> Id {
    Id::unique(("ws-search", owner, app))
}

struct WorkshopSearchLayout {
    field: Rect,
    clear: Option<Rect>,
    bottom: f32,
}

fn workshop_search_layout(at: egui::Pos2, width: f32, scale: f32, clear_width: Option<f32>) -> WorkshopSearchLayout {
    let field_height = (60.0 * scale).max(44.0);
    let width = width.max(0.0);
    let gap = 12.0 * scale;
    let pill_height = 72.0 * scale;
    if let Some(clear_width) = clear_width {
        let clear_width = clear_width.min(width);
        let inline = width >= 160.0 * scale + gap + clear_width;
        let field_width = if inline { width - gap - clear_width } else { width };
        let field_top = if inline { at.y + (pill_height - field_height).max(0.0) * 0.5 } else { at.y };
        let field = Rect::from_min_size(pos2(at.x, field_top), vec2(field_width, field_height));
        let clear_at = if inline { pos2(field.right() + gap, at.y) } else { pos2(at.x, field.bottom() + gap) };
        let clear = Rect::from_min_size(clear_at, vec2(clear_width, pill_height));
        WorkshopSearchLayout { field, clear: Some(clear), bottom: field.bottom().max(clear.bottom()) }
    } else {
        let field = Rect::from_min_size(at, vec2(width, field_height));
        WorkshopSearchLayout { field, clear: None, bottom: field.bottom() }
    }
}

fn draw_search_bar(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    x: f32,
    rw: f32,
    y: &mut f32,
    owner: SteamId,
    app: AppId,
    active: bool,
) -> Option<CatalogSearchAction> {
    let s = f.s;
    let can_clear = !bp.workshop.displayed_search().is_empty() || !bp.workshop.submitted_search.is_empty();
    let clear_width = can_clear.then(|| paint::pill_width(ui, true, t!("Clear"), s));
    let layout = workshop_search_layout(pos2(x, *y), rw, s, clear_width);
    let field = layout.field;
    let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let search_id = workshop_search_id(owner, app);
    let hit = if field.width() >= paint::MIN_HIT_TARGET_PX {
        bp.focus.item(ui, search_id, field, clip, Place::Page)
    } else {
        inert_workshop_hit()
    };
    let field_visible = full_workshop_pill(clip, &hit);
    if field_visible {
        qa_record(bp.workshop.qa_frame.as_mut(), ui, search_id, QaAction::Search, &hit);
    }

    let editing = bp.workshop.search_osk_open;
    let p = ui.painter();
    let steam_skin = f.is_steam_skin();
    let r = paint::radius(if steam_skin { 2.0 * s } else { 10.0 * s });
    let active_steam = steam_skin && (hit.focused || editing);
    let (fill, border, icon_col) = if steam_skin {
        if active_steam {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
        } else {
            (SpPalette::GREYNEUTRAL_6, SpPalette::GREYNEUTRAL_8, SpPalette::GREYNEUTRAL_11)
        }
    } else if hit.focused || editing {
        (f.t.surface, f.t.accent, f.t.accent)
    } else {
        (f.t.surface, f.t.border, f.t.text_dim)
    };
    if hit.focused && steam_skin {
        bp.focus.hide_ring();
    } else if hit.focused {
        bp.focus.ring_around(field, 10.0 * s);
    }
    p.rect_filled(field, r, fill);
    if !active_steam {
        p.rect_stroke(field, r, Stroke::new(if hit.focused || editing { 2.0 } else { 1.0 }, border), StrokeKind::Inside);
    }
    let show_icon = field.width() >= 100.0 * s;
    if show_icon {
        p.text(
            pos2(field.left() + 18.0 * s, field.center().y),
            Align2::LEFT_CENTER,
            icons::SEARCH,
            w::font(19.0 * s),
            icon_col,
        );
    }
    let horizontal_pad = (16.0 * s).min(field.width() * 0.25);
    let inner = Rect::from_min_max(
        pos2(field.left() + if show_icon { 48.0 * s } else { horizontal_pad }, field.top() + 8.0 * s),
        pos2(field.right() - horizontal_pad, field.bottom() - 8.0 * s),
    );
    let caret = if editing {
        bp.osk.caret
    } else {
        bp.workshop.displayed_search().chars().count()
    };
    let field_theme = if active_steam {
        let mut t = f.t.clone();
        t.text = SpPalette::FOCUS_INK;
        t.text_faint = SpPalette::GREYNEUTRAL_10;
        t.accent = SpPalette::BLUE_8;
        Some(t)
    } else if steam_skin {
        let mut t = f.t.clone();
        t.text = SpPalette::HIGH_EMPHASIS;
        t.text_faint = SpPalette::GREYNEUTRAL_11;
        t.accent = SpPalette::BLUE_8;
        Some(t)
    } else {
        None
    };
    osk::paint_single_line_field(
        p,
        inner,
        bp.workshop.displayed_search(),
        t!("Search the Workshop"),
        w::font_semibold(18.0 * s),
        field_theme.as_ref().unwrap_or(&f.t),
        f.now,
        editing,
        caret,
        editing && bp.osk.selected_all,
    );

    let mut action = None;
    let action_active = active && !ui.ctx().will_discard() && bp.page() == Page::Workshop(owner, app, None);
    if action_active && ((field_visible && hit.activated) || (f.x && !editing && hit.response.is_some())) {
        if editing {
            bp.workshop.hide_search_osk();
        } else {
            bp.workshop.search_osk_open = true;
            bp.workshop.search_osk_visit = Some((owner, app, bp.page_focus_epoch));
            bp.osk.field_rect = Some(field);
            bp.osk.sync_target(search_id, &bp.workshop.search_text);
            bp.osk.reset_focus();
        }
        ui.ctx().request_repaint();
    }

    if let Some(clear) = layout.clear {
        let clear_id = Id::unique(("ws-search-clear", owner, app));
        let (_, clear_hit) = workshop_pill(
            bp, ui, &f.t, s, clear_id, clear.min, clear.width(), Some(icons::TRASH), t!("Clear"),
            paint::Kind::Secondary, QaAction::ClearSearch,
        );
        if action_active && clear_hit.activated && full_workshop_pill(clip, &clear_hit) {
            // The Clear control may disappear next frame. Return focus to the
            // stable field, but do not retire the term until the list commits.
            bp.focus.current = Some(search_id);
            bp.focus.by_pointer = false;
            bp.preferred = Some(search_id);
            bp.focus.moved = true;
            action = Some(CatalogSearchAction::Clear);
            ui.ctx().request_repaint();
        }
    }

    if action.is_none() && bp.workshop.search_osk_open {
        // Stay suppressed this frame even if the OSK closes while painting.
        if let Some(qa) = bp.workshop.qa_frame.as_mut() {
            qa.obscured = true;
        }
        bp.osk.field_rect = Some(field);
        let (phys_edited, _) = osk::edit_physical_segment(
            &mut bp.osk,
            &mut bp.workshop.search_text,
            ui.ctx(),
            true,
            false,
            true,
            false,
        );
        if phys_edited {
            ui.ctx().request_repaint();
        }
        let actions = osk::draw_overlay(
            &mut bp.osk,
            ui,
            &f.t,
            s,
            f.view,
            f.now,
            t!("Search"),
            osk::OskInput::default(),
        );
        for osk_action in actions {
            ui.ctx().request_repaint();
            let out = osk::apply_overlay_action(
                &mut bp.osk,
                &mut bp.workshop.search_text,
                osk_action,
                Some(96),
                false,
            );
            if out.copy {
                ui.ctx().copy_text(bp.workshop.search_text.clone());
            }
            if out.cut {
                osk::delete_before_caret(&mut bp.osk, &mut bp.workshop.search_text, false);
            }
            if out.request_paste {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
            if out.submitted {
                action = Some(CatalogSearchAction::Submit);
                break;
            } else if out.hide {
                bp.workshop.discard_search_osk();
                break;
            }
        }
    }

    *y = layout.bottom + (14.0 * s).max(8.0);
    action
}

fn trigger_catalog_query(bp: &mut BigPicture, f: &mut Frame, app: AppId, tab: WorkshopTab) {
    if f.app.state.link != client::Link::Online {
        return;
    }
    let language = i18n::language().steam_name();
    if let Some(cmd) = bp.workshop.build_query_command(app, tab, language) {
        f.app.client.send(cmd);
    }
}

fn vote_button_id(visit: DetailVisit, slot: usize) -> Id {
    Id::unique(("ws-personal-vote", visit.owner, visit.app, visit.item, slot))
}

fn vote_direction_slot(direction: VoteDirection) -> usize {
    match direction { VoteDirection::Up => 0, VoteDirection::Down => 1 }
}

fn vote_focus(bp: &mut BigPicture, visit: DetailVisit, slot: usize) {
    let id = vote_button_id(visit, slot);
    bp.focus.current = Some(id);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
}

fn draw_personal_vote(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, y: &mut f32,
    key: VoteVisitKey, active: bool,
) -> Option<Command> {
    let now = Instant::now();
    let mut read = None;
    if active && bp.workshop.personal_vote.status == VoteStatus::Unknown {
        read = bp.workshop.personal_vote.read(key, now);
    }
    if bp.workshop.personal_vote.poll(key, now) {
        ui.ctx().request_repaint_after(Duration::from_millis(75));
    }
    let vote = &bp.workshop.personal_vote;
    let (label, buttons) = if let Some(review) = vote.review {
        let label = match review.direction {
            VoteDirection::Up => t!("Send this upvote?"),
            VoteDirection::Down => t!("Send this downvote?"),
        };
        (label, [
            Some((t!("Cancel"), QaAction::VoteCancel, Some(VoteAction::Cancel(review)))),
            Some((t!("Confirm vote"), QaAction::VoteConfirm, Some(VoteAction::Confirm(review)))),
        ])
    } else if let VoteStatus::Failed(op) = vote.status {
        (match op {
            VoteOp::Read => t!("Your vote could not be checked."),
            VoteOp::Confirm { .. } => t!("Vote not confirmed. Check your vote before trying again."),
        }, [Some((t!("Check my vote"), QaAction::VoteRetry, Some(VoteAction::Retry))), None])
    } else {
        let observed = match vote.status { VoteStatus::Ready(actual) => Some(actual), _ => None };
        let label = match vote.status {
            VoteStatus::Ready(UserVote::Voted(VoteDirection::Up)) => t!("You upvoted this item."),
            VoteStatus::Ready(UserVote::Voted(VoteDirection::Down)) => t!("You downvoted this item."),
            VoteStatus::Ready(UserVote::VoteLater) => t!("You chose to vote later."),
            VoteStatus::Ready(UserVote::NotVoted) => t!("You haven't voted on this item."),
            VoteStatus::Pending(VoteOp::Confirm { .. }) => t!("Confirming your vote…"),
            _ => t!("Checking your vote…"),
        };
        (label, [
            Some((t!("Upvote"), QaAction::VoteUp, observed.filter(|&v| v != UserVote::Voted(VoteDirection::Up))
                .map(|_| VoteAction::Choose(VoteDirection::Up)))),
            Some((t!("Downvote"), QaAction::VoteDown, observed.filter(|&v| v != UserVote::Voted(VoteDirection::Down))
                .map(|_| VoteAction::Choose(VoteDirection::Down)))),
        ])
    };
    caption(ui, f, y, label);
    let mut acted = None;
    for (slot, button) in buttons.into_iter().enumerate() {
        let Some((label, qa, action)) = button else {
            bp.workshop.personal_vote.activation[slot] = Default::default();
            continue;
        };
        let id = vote_button_id(key.visit, slot);
        let controller = bp.recording_fresh_a && bp.focus.controller_press_on(id) && !bp.focus.moved;
        let kind = if action.is_some() { paint::Kind::Secondary } else { paint::Kind::Muted };
        let (rect, hit) = workshop_pill(bp, ui, &f.t, f.s, id,
            pos2(f.view.left() + f.pad, *y), f.view.width() - 2.0 * f.pad, None, label, kind, qa);
        *y += rect.height() + (14.0 * f.s).max(8.0);
        let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
        let scope = hit.response.as_ref().filter(|r| active && acted.is_none() && r.enabled()
            && r.rect.is_finite() && r.rect.is_positive() && r.rect == r.interact_rect && clip.contains_rect(r.rect))
            .and_then(|r| action.map(|action| VoteGesture { key, action, bounds: r.rect, clip }));
        let click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let frame = ui.ctx().cumulative_frame_nr();
        if ui.input(|i| bp.workshop.personal_vote.activation[slot].observe(frame, scope,
            hit.activated, controller && hit.focused, click, &i.events))
        {
            acted = action;
        }
    }
    if let Some(action) = acted {
        let vote = &mut bp.workshop.personal_vote;
        let reply = match action {
            VoteAction::Choose(direction) => {
                if vote.review(key, direction) { vote_focus(bp, key.visit, 0); }
                None
            }
            VoteAction::Cancel(review) => {
                vote.review = None;
                vote.activation = Default::default();
                vote_focus(bp, key.visit, vote_direction_slot(review.direction));
                None
            }
            VoteAction::Confirm(review) => {
                let result = vote.confirm(key, review, now);
                if result.is_some() { vote_focus(bp, key.visit, vote_direction_slot(review.direction)); }
                result
            }
            VoteAction::Retry => vote.read(key, now),
        };
        ui.ctx().request_repaint();
        return reply.or(read);
    }
    if read.is_some() { ui.ctx().request_repaint(); }
    read
}

fn observe_workshop_inventory(bp: &mut BigPicture, ctx: &egui::Context, f: &Frame, app: AppId) {
    let mut copies = f.app.local.games.iter().filter(|game| game.app_id == app).map(|game| &game.library);
    let library = copies.next().filter(|library| library.is_absolute()
        && copies.all(|other| other == *library) && f.app.local.libraries.contains(*library)
        && !f.app.local.incomplete_scans.contains(*library)).map(PathBuf::as_path);
    bp.workshop.local_inventory.observe(ctx, app, library);
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32,
                   owner: SteamId, app: AppId, selected: Option<u64>) -> f32 {
    let viewer = super::super::identity::viewer(&f.app.state);
    let allowed = bp.workshop.allows(f.app.demo, f.app.state.steam_id, owner, app);
    let access = access_state(f.app.exiting, f.app.demo, viewer, owner, app, allowed);
    if matches!(access, AccessState::Invalid | AccessState::AccountChanged) {
        bp.workshop.align_detail_visit(None);
        bp.back(f.now);
        return 0.0;
    }
    if access == AccessState::Ready {
        bp.workshop.observe_detail_epoch(owner, f.app.state.launch_epoch);
    }
    bp.workshop.reset_catalog_for_app(app);
    let workshop_page = Page::Workshop(owner, app, selected);
    if bp.page() == workshop_page {
        bp.workshop.retire_stale_search_osk(&workshop_page, bp.page_focus_epoch);
    }
    bp.workshop.qa_page(owner, app, selected, access == AccessState::Ready);
    // B/Esc already popped the isolated review in the shared navigation router.
    // Discard its activation for this frame instead of replaying it on the detail.
    let review_closed = selected != Some(UNSUBSCRIBE_REVIEW) && bp.workshop.confirm_unsubscribe.take().is_some();
    let active = bp.active && !review_closed
        && !bp.workshop.search_back_fenced(ui.ctx().cumulative_frame_nr())
        && ui.ctx().current_pass_index() == 0
        && ui.is_enabled()
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && !bp.focus.moved
        && super::super::handoff::focused(ui.ctx());
    let online = f.app.state.link == client::Link::Online;
    let read_only_history = bp.workshop.active_tab == WorkshopTab::History;
    let session_ready = online && access == AccessState::Ready && !bp.workshop.disconnected
        && f.app.state.phase == client::state::Phase::LoggedIn && f.app.state.launch_epoch != 0
        && f.app.state.launch_epoch == bp.workshop.detail_launch_epoch
        && bp.page() == Page::Workshop(owner, app, selected);
    let mutation_ready = session_ready && !read_only_history;
    let action_context = active && !ui.ctx().will_discard()
        && !bp.osk_open() && !bp.pin_modal_open() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !bp.is_lock_screen_active() && bp.manage.launch.is_none();
    let mutation_active = action_context && mutation_ready;
    let language = i18n::language().steam_name();
    bp.workshop.set_language(language);
    let presentation_visit = selected.filter(|&id| id != 0 && id != UNSUBSCRIBE_REVIEW)
        .filter(|&id| access == AccessState::Ready && bp.page() == Page::Workshop(owner, app, Some(id)))
        .map(|item| {
            sync_dependency_path(bp, owner, app);
            DetailVisit {
                owner, launch_epoch: f.app.state.launch_epoch, app, item, language,
                page_epoch: bp.page_focus_epoch,
                parent: bp.workshop.dependency.map(|link| link.parent),
            }
        });
    let detail_visit = presentation_visit.filter(|_| online
        && f.app.state.phase == client::state::Phase::LoggedIn && f.app.state.launch_epoch != 0);
    let review_visit = review_target(bp, owner, app).and_then(|target| {
        bp.workshop.confirm_unsubscribe.filter(|r| r.target == target && r.rechecking
            && bp.workshop.unsubscribe_review_available(target) == Some(false)).map(|r| r.visit)
    }).filter(|_| session_ready);
    bp.workshop.align_detail_visit(detail_visit.or(review_visit));
    if presentation_visit.is_none() {
        bp.workshop.description_page = None;
    }
    let s = f.s;
    let (x, rw) = (f.view.left() + f.pad, f.view.width() - 2.0 * f.pad);
    let mut y = top + 20.0 * s;
    heading(ui, f, &mut y, t!("Workshop"));
    let row_h = (64.0 * s).max(44.0);
    let rect = |y| Rect::from_min_size(pos2(x, y), vec2(rw, row_h));
    let back_id = Id::unique(("ws-back", owner, app, selected));
    bp.preferred = Some(back_id);

    if selected == Some(UNSUBSCRIBE_REVIEW) {
        // An unrelated accepted mutation can retire the entire subscribed
        // page without settling the current reviewed item. Re-read only
        // this exact item, once, on this review visit. Cancel stays available
        // through a timeout; privacy/scope revocation retires the review.
        let mut recovered = false;
        if let Some(visit) = review_visit.filter(|_| mutation_ready && ui.ctx().current_pass_index() == 0) {
            let now = Instant::now();
            if let Some(ticket) = bp.workshop.start_detail_read(visit, now) {
                f.app.client.send(Command::Hub(hub::Request::WorkshopItem { ticket }));
                ui.ctx().request_repaint();
            }
            if let Some(remaining) = bp.workshop.poll_detail_read(visit, now) {
                ui.ctx().request_repaint_after(remaining);
            }
            recovered = bp.workshop.complete_unsubscribe_recheck(visit);
            if recovered {
                // The first recovered frame still registers only Cancel.
                // No release/held confirm from the unavailable surface can
                // now be reinterpreted as a confirmed mutation.
                bp.focus.current = Some(UnsubscribeChoice::Cancel.focus_id(
                    UnsubscribeTarget { owner: visit.owner, app: visit.app, item: visit.item }));
                bp.focus.by_pointer = false;
                bp.focus.moved = true;
                ui.ctx().request_repaint();
            }
        }
        let Some(target) = review_target(bp, owner, app).filter(|&t| access == AccessState::Ready
            && bp.workshop.unsubscribe_review_available(t).is_some()) else {
            bp.workshop.confirm_unsubscribe = None;
            bp.back(f.now);
            return 0.0;
        };
        bp.preferred = Some(UnsubscribeChoice::Cancel.focus_id(target));
        let can_send = mutation_ready && !recovered
            && bp.workshop.unsubscribe_review_available(target) == Some(true)
            && !bp.workshop.detail(app, target.item).is_some_and(|r| r.pending.is_some());
        let target_title = bp.workshop.unsubscribe_target_title(target).to_owned();
        let (bottom, decision) = draw_unsubscribe_confirmation(ui, &mut bp.focus, &f.t, f.is_steam_skin(),
            pos2(x, y), rw, s, target, &target_title, access, can_send, active && !recovered && !ui.ctx().will_discard(), bp.workshop.qa_frame.as_mut());
        if let Some(decision) = decision {
            if matches!(&decision, UnsubscribeDecision::Cancel) || (mutation_active && can_send) {
                if let Some(command) = finish_unsubscribe(bp, target, decision, f.now) { f.app.client.send(command); }
            }
            ui.ctx().request_repaint();
        }
        return bottom - top + 24.0 * s;
    }
    if access == AccessState::Unauthenticated {
        if ws_row(bp, ui, f, back_id, rect(y), icons::CARET_LEFT, t!("Back"), "", QaAction::Back).activated && active {
            bp.back(f.now);
            ui.ctx().request_repaint();
            return 0.0;
        }
        y += row_h + (14.0 * s).max(8.0);
        caption(ui, f, &mut y, t!("Sign in to view Workshop activity."));
        return y - top + 24.0 * s;
    }

    // Refresh on item detail also retries the local probe when offline.
    let now = Instant::now();
    bp.workshop.retire_expired_syncs(now, ui.ctx(), app, selected);
    bp.workshop.poll_subscription_deadlines(now, ui.ctx());
    let probe_key = SyncProbeKey { owner, login: f.app.state.launch_epoch, app, local_revision: f.app.local_rev };
    if bp.workshop.sync_probe.as_ref().is_some_and(|p| p.key != probe_key || now >= p.expires) {
        bp.workshop.sync_probe = None;
    }
    if let Some(probe) = &mut bp.workshop.sync_probe { probe.poll(now, ui.ctx()); }
    bp.workshop.observe_transfer_revision(f.app.local_rev);
    let visible_copy = match &bp.workshop.sync_probe {
        Some(probe) => probe.result.as_ref().map_or(Err(SyncBlock::ScanUnknown), |r| r.as_ref().map(SyncCopy::view).map_err(|e| *e)),
        None => SyncCopy::visible_copy(&f.app.local, app),
    };
    let availability = visible_copy.as_ref().map(|_| ()).map_err(|e| *e);
    let transfer_view = if session_ready { visible_copy.as_ref().ok() } else { None };
    let syncing = bp.workshop.manual_syncs.contains_key(&app);
    let detail_refresh = detail_visit.map(|visit| bp.workshop.detail_refresh(visit));
    let refresh_available = (online || selected.is_some()) && detail_refresh != Some(DetailRefresh::Blocked);
    let toolbar_page = WorkshopToolbarPage { key: probe_key, tab: bp.workshop.active_tab, page_epoch: bp.page_focus_epoch, selected };
    let toolbar = toolbar_page.controls(back_id, syncing, mutation_ready && !syncing && availability.is_ok(),
        detail_refresh == Some(DetailRefresh::Retry), refresh_available);
    let sync_input = toolbar_page.sync_list().filter(|_| mutation_active && !syncing && availability.is_ok());
    if let Some(idx) = draw_pill_row_inner(bp, ui, f, x, rw, &mut y, &toolbar, PillRowInput::Toolbar(sync_input)) && active {
        match toolbar[idx].4 {
            QaAction::Back => {
                workshop_toolbar_back(bp, owner, app, selected, f.now);
                ui.ctx().request_repaint();
                return 0.0;
            }
            QaAction::Sync if let Some(list) = sync_input => {
                let copy = match &bp.workshop.sync_probe {
                    Some(probe) => probe.result.clone().unwrap_or(Err(SyncBlock::ScanUnknown)),
                    None => SyncCopy::capture(&f.app.local, app),
                };
                if let Some(ticket) = admit_manual_list_sync(&mut bp.workshop, list, copy, now)
                    && !f.app.client.try_sync_workshop(ticket.clone()) {
                    bp.workshop.scoped_sync_finished(&ticket, &Err(SyncBlock::Unconfirmed), now);
                }
                ui.ctx().request_repaint();
            }
            QaAction::Refresh if refresh_available => {
                if mutation_ready && availability.is_err() && bp.workshop.sync_probe.as_ref().is_none_or(|p| p.pending.is_none()) {
                    bp.workshop.sync_probe = Some(SyncProbe::start(probe_key, f.app.local.steam_root.clone(), now, ui.ctx()));
                }
                if detail_visit.is_none_or(|visit| bp.workshop.rearm_detail_read(visit)) {
                    bp.workshop.local_inventory.invalidate(app);
                    if selected.is_none() {
                        let tab = bp.workshop.active_tab;
                        trigger_catalog_query(bp, f, app, tab);
                    }
                    ui.ctx().request_repaint();
                }
            }
            _ => {}
        }
    }

    if read_only_history {
        caption(ui, f, &mut y, t!("Workshop activity is read only."));
    }
    if let Some(notice) = connection_notice(&f.app.state.link) {
        caption(ui, f, &mut y, notice);
    }
    if let Some(notice) = bp.workshop.sync_notice(app)
        .or_else(|| mutation_ready.then(|| availability.err().map(|reason| SyncFailure::Blocked(reason).label())).flatten())
    {
        caption(ui, f, &mut y, notice);
    }
    if let Some(notice) = selected.and_then(|id| bp.workshop.detail(app, id))
        .and_then(|row| row.auto_notice).map(SyncFailure::label)
    {
        caption(ui, f, &mut y, notice);
    }

    // This local inventory is not a subscription list. Bind it to the
    // selected healthy installation, including on the History tab offline.
    if selected.is_none() {
        bp.workshop.poll_membership_check(None, &f.app.state.hub, now, ui.ctx());
    }
    let observed_local_inventory = selected.is_some() || bp.workshop.active_tab != WorkshopTab::Browse;
    let history_on_entry = selected.is_none() && bp.workshop.active_tab == WorkshopTab::History;
    if observed_local_inventory {
        observe_workshop_inventory(bp, ui.ctx(), f, app);
    }
    if let Some(id) = selected {
        bp.workshop.search_osk_open = false;
        if detail_visit.is_none() {
            sync_dependency_path(bp, owner, app);
        }
        let mut read_failure = None;
        if let Some(visit) = detail_visit {
            let now = Instant::now();
            if ui.ctx().current_pass_index() == 0
                && let Some(ticket) = bp.workshop.start_detail_read(visit, now)
            {
                f.app.client.send(Command::Hub(hub::Request::WorkshopItem { ticket }));
                ui.ctx().request_repaint();
            }
            let previous_failure = bp.workshop.detail_failure(visit);
            let previous_coverage = bp.workshop.detail(visit.app, visit.item).map(|row| row.dependencies);
            if let Some(remaining) = bp.workshop.poll_detail_read(visit, now) {
                ui.ctx().request_repaint_after(remaining);
            }
            read_failure = bp.workshop.detail_failure(visit).or_else(|| {
                bp.workshop.blocked.get(&(visit.app, visit.item)).copied()
            });
            if bp.workshop.detail_failure(visit) != previous_failure
                || bp.workshop.detail(visit.app, visit.item).map(|row| row.dependencies) != previous_coverage
            {
                // Update the toolbar label after its current frame already rendered.
                ui.ctx().request_repaint();
            }
            if let Some(reason) = read_failure {
                caption(ui, f, &mut y, detail_failure_label(reason));
            }
        }

        bp.workshop.poll_membership_check(detail_visit.filter(|_| session_ready), &f.app.state.hub, now, ui.ctx());
        if let Some(original) = bp.workshop.unconfirmed(app, id) {
            caption(ui, f, &mut y, original.notice());
            caption(ui, f, &mut y, original.prior_notice());
            let busy = bp.workshop.membership_check.is_some();
            let available = session_ready && !busy && detail_visit
                .is_some_and(|visit| bp.workshop.verified_membership_target(visit).is_some());
            let order = bp.workshop.subscription_barriers.get(&(app, id)).map_or(0, |barrier| barrier.order);
            let check = [(Id::unique(("ws-membership-check", owner, app, id, bp.page_focus_epoch, order)),
                Some(icons::REFRESH), if busy { t!("Checking subscription…") } else { t!("Check subscription") },
                if available { paint::Kind::Secondary } else { paint::Kind::Muted }, QaAction::CheckSubscription)];
            if draw_pill_row(bp, ui, f, x, rw, &mut y, &check).is_some()
                && action_context && available && bp.page() == workshop_page
                && let Some(visit) = detail_visit
                && let Some(cmd) = bp.workshop.start_membership_check(visit, &f.app.state.hub, now)
            {
                f.app.client.send(cmd); // exact read-only Membership; never resubmit the mutation
                ui.ctx().request_repaint();
            }
            if bp.workshop.membership_check_failed == detail_visit && detail_visit.is_some() {
                caption(ui, f, &mut y, t!("Subscription could not be verified. Check again."));
            } else if !available && !busy {
                caption(ui, f, &mut y, t!("Refresh the item online before checking its subscription."));
            }
        }

        if let Some(&reason) = bp.workshop.blocked.get(&(app, id)) {
            bp.workshop.favorite.align(None);
            bp.workshop.personal_vote.align(None);
            bp.workshop.description_page = None;
            if read_failure != Some(reason) {
                caption(ui, f, &mut y, detail_failure_label(reason));
            }
            return y - top + 24.0 * s;
        }

        let dependency = bp
            .workshop
            .dependency_context(app, id)
            .map(|(parent, name)| (parent, name.to_owned()));
        let catalog = bp.workshop.catalog_entry(app, id).cloned();
        let detail = bp.workshop.detail(app, id);
        let sub_state = bp.workshop.is_subscribed_in_view(app, id);
        let status_label = bp.workshop.detail_status_label(app, id);

        let display_name = detail
            .map(|item| {
                item.display_title(dependency.as_ref().map_or("", |(_, name)| name.as_str()))
                    .to_owned()
            })
            .filter(|n| !n.is_empty())
            .or_else(|| catalog.as_ref().map(|c| title(&c.title)).filter(|n| !n.is_empty()))
            .or_else(|| dependency.as_ref().map(|(_, name)| name.clone()).filter(|n| !n.is_empty()))
            .unwrap_or_default();

        let size_bytes = detail
            .map(|d| d.size)
            .filter(|&sz| sz > 0)
            .or_else(|| catalog.as_ref().map(|c| c.size))
            .unwrap_or(0);
        let updated_unix = detail
            .map(|d| d.updated)
            .filter(|&ts| valid_workshop_timestamp(ts))
            .or_else(|| catalog.as_ref().map(|c| c.updated).filter(|&ts| valid_workshop_timestamp(ts)))
            .unwrap_or(0);
        let desc_text = detail.filter(|d| d.detail_cached)
            .map(|d| d.description.clone())
            .or_else(|| catalog.as_ref().map(|c| clean_description(&c.description)))
            .unwrap_or_default();
        let creator = detail.filter(|d| d.detail_cached).map_or(0, |d| d.creator);

        let transfer = bp.workshop.projected_transfer(app, id, transfer_view, now, ui.ctx());
        let local_install = bp.workshop.detail_local_install(app, id);
        let has_item_details = detail.is_some() || catalog.is_some() || dependency.is_some();
        if !has_item_details && local_install != DetailLocalInstall::Verified {
            if read_failure.is_none() {
                caption(ui, f, &mut y, if bp.workshop.detail_read.is_some() {
                    t!("Loading…")
                } else {
                    t!("No cached Workshop records.")
                });
            }
        } else {
            let header = item_header_with_size(id, status_label, &display_name, size_bytes, transfer.is_some());
            let color = if f.is_steam_skin() { SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
            let galley = workshop_detail_header_layout(ui.painter(), rw, s, &header, color);
            let height = galley.size().y;
            ui.painter().galley(pos2(x, y), galley, color);
            y += height + 14.0 * s;
            // The native detail supplies an author ID, not a public name.
            // Only project a matching persona already read for this login.
            if creator != 0 {
                let name = f.app.state.personas.get(&creator).filter(|p| p.steam_id == creator)
                    .map(|p| title(&p.name)).unwrap_or_default();
                if !name.is_empty() {
                    caption(ui, f, &mut y, &t!("By {name}", name = name));
                }
            }
            if let Some(updated_line) = format_updated_summary(updated_unix) {
                caption(ui, f, &mut y, &updated_line);
            }
            if let Some(parent) = bp.workshop.uncached_dependency_parent(app, id) {
                caption(ui, f, &mut y, &t!("Required by item #{parent}. No other details are cached.", parent = parent));
            }
        }
        if let Some(value) = transfer {
            let color = if f.is_steam_skin() { SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
            let readout = paint_transfer_readout(ui.painter(), pos2(x, y), rw, s, color, value);
            y = readout.bottom() + 10.0 * s;
        }
        caption(ui, f, &mut y, local_install.label());
        // A matching ACF and folder are evidence of installation only.
        // Do not offer account mutations on a local-only observation.
        if !has_item_details {
            bp.workshop.favorite.align(None);
            bp.workshop.personal_vote.align(None);
            bp.workshop.description_page = None;
            return y - top + 24.0 * s;
        }

        // Subscribe / Cancel-default Unsubscribe action controls.
        {
            let target = UnsubscribeTarget { owner, app, item: id };
            let sub_btn_id = subscription_row(target);
            let pending = detail.and_then(|r| r.pending).map(|ticket| ticket.subscribe);
            let unconfirmed = bp.workshop.unconfirmed(app, id);
            let available = mutation_ready && pending.is_none() && unconfirmed.is_none()
                && bp.workshop.actionable_item(app, id);
            let (is_unsub, btn_label) = subscription_action_display(sub_state, pending, unconfirmed);
            let (btn_icon, btn_kind) = if is_unsub {
                (Some(icons::MINUS), if available { paint::Kind::Danger } else { paint::Kind::Muted })
            } else {
                (Some(icons::PLUS), if available { paint::Kind::Play } else { paint::Kind::Muted })
            };
            let qa_action = if is_unsub { QaAction::Unsubscribe } else { QaAction::Subscribe };
            let controller = bp.recording_fresh_a && bp.focus.controller_press_on(sub_btn_id) && !bp.focus.moved;
            let (slot, hit) = workshop_pill(bp, ui, &f.t, s, sub_btn_id, pos2(x, y), rw, btn_icon, btn_label, btn_kind, qa_action);
            y += slot.height() + (14.0 * s).max(8.0);
            let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
            let scope = hit.response.as_ref().filter(|r| mutation_active && available && r.enabled()
                && r.rect.is_finite() && r.rect.is_positive() && r.rect == r.interact_rect && clip.contains_rect(r.rect))
                .map(|r| SubscriptionScope { target, launch_epoch: f.app.state.launch_epoch,
                    page_epoch: bp.page_focus_epoch, subscription: sub_state, bounds: r.rect, clip });
            let click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
            let events = ui.input(|i| i.events.clone());
            if bp.workshop.subscription_activation.observe(ui.ctx().cumulative_frame_nr(), scope,
                hit.activated, controller && hit.focused, click, &events) {
                if is_unsub {
                    begin_unsubscribe(bp, target, f.now);
                    ui.ctx().request_repaint();
                    return y - top + 24.0 * s;
                } else if let Some(command) = bp.workshop.track_command(target, Command::WorkshopSubscribe { app_id: app, file_id: id }) {
                    f.app.client.send(command);
                }
                ui.ctx().request_repaint();
            }
        }

        // Favorites are an independent account/list receipt. Do not infer
        // membership from global counts, subscriptions or installed files.
        let favorite_visit = detail_visit.filter(|visit| mutation_ready
            && bp.workshop.detail_read.as_ref().is_some_and(|read|
                read.visit == *visit && matches!(read.state, DetailReadState::Ready))
            && bp.workshop.actionable_item(app, id));
        bp.workshop.favorite.align(favorite_visit);
        let now = Instant::now();
        if let Some(visit) = favorite_visit {
            if mutation_active && bp.workshop.favorite.status == FavoriteStatus::Unknown
                && let Some(command) = bp.workshop.favorite.start(visit, FavoriteOp::Read, now) {
                f.app.client.send(command);
                ui.ctx().request_repaint();
            }
            if bp.workshop.favorite.poll(visit, now) {
                ui.ctx().request_repaint_after(Duration::from_millis(75));
            }
        }
        let (label, op, observed) = if favorite_visit.is_some() {
            bp.workshop.favorite.readout()
        } else { (t!("Favorites status unavailable"), None, None) };
        if let FavoriteStatus::Failed(attempt) = bp.workshop.favorite.status {
            caption(ui, f, &mut y, if attempt == FavoriteOp::Read {
                t!("Favorites status unavailable")
            } else { t!("Favorites status unconfirmed") });
        }
        let favorite_id = Id::unique(("ws-favorite", owner, app, id));
        let favorite_kind = if op.is_some() { paint::Kind::Secondary } else { paint::Kind::Muted };
        let favorite_action = if op == Some(FavoriteOp::Read) { QaAction::RetryFavorite } else { QaAction::Favorite };
        let controller = bp.recording_fresh_a && bp.focus.controller_press_on(favorite_id) && !bp.focus.moved;
        let (slot, hit) = workshop_pill(bp, ui, &f.t, s, favorite_id, pos2(x, y), rw, None,
            label, favorite_kind, favorite_action);
        y += slot.height() + (14.0 * s).max(8.0);
        let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
        // Same fully visible geometry/neutral activation contract as the
        // existing subscription button, with an independent state witness.
        let scope = hit.response.as_ref().filter(|r| mutation_active && favorite_visit.is_some()
            && op.is_some() && r.enabled() && r.rect.is_finite() && r.rect.is_positive()
            && r.rect == r.interact_rect && clip.contains_rect(r.rect))
            .map(|r| SubscriptionScope { target: UnsubscribeTarget { owner, app, item:id },
                launch_epoch:f.app.state.launch_epoch, page_epoch:bp.page_focus_epoch,
                subscription:observed, bounds:r.rect, clip });
        let click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let events = ui.input(|i| i.events.clone());
        if bp.workshop.favorite.activation.observe(ui.ctx().cumulative_frame_nr(), scope,
            hit.activated, controller && hit.focused, click, &events) {
            if let (Some(visit), Some(op)) = (favorite_visit, op)
                && let Some(command) = bp.workshop.favorite.start(visit, op, now) {
                f.app.client.send(command);
                ui.ctx().request_repaint();
            }
        }

        // Keep an async rating readout after the primary controls. Its
        // arrival must not reflow their hit rectangles or add a focus item.
        let fresh_detail = detail_visit.and_then(|visit| bp.workshop.detail_read.as_ref().filter(|read|
            read.visit == visit && matches!(read.state, DetailReadState::Ready))
            .map(|read| VoteVisitKey { visit, detail_attempt: read.ticket.attempt }));
        let vote_key = fresh_detail.filter(|_| mutation_ready && bp.workshop.actionable_item(app, id));
        bp.workshop.personal_vote.align(vote_key);
        if catalog.is_some() || bp.workshop.detail(app, id).is_some_and(|row| row.detail_cached) {
            let cached = fresh_detail.is_none() || bp.workshop.personal_vote.public_may_have_changed;
            let summary = community_vote_summary(bp.workshop.public_votes(app, id), cached);
            caption(ui, f, &mut y, &summary);
        }
        if let Some(key) = vote_key {
            if let Some(command) = draw_personal_vote(bp, ui, f, &mut y, key, mutation_active) {
                f.app.client.send(command);
            }
        } else if !online {
            caption(ui, f, &mut y, t!("Your vote is unavailable offline."));
        }

        let mut chosen_dependency = None;
        if let Some(item) = bp.workshop.detail(app, id) {
            let download = (item.subscription() != Some(false)).then_some(item.download).flatten();
            let related = bp.workshop.related_rows(app, id);
            let (missing_ids, unconfirmed) = bp.workshop.dependency_gaps(app, id);
            let missing_deps = missing_ids.len();

            if let Some(ok) = download {
                caption(ui, f, &mut y, if ok { t!("Last download succeeded") } else { t!("Last download failed") });
            }
            let dependency_coverage = bp.workshop.dependency_coverage_in_view(app, id);
            let dependencies_incomplete = dependency_coverage == DependencyCoverage::Incomplete;
            if dependencies_incomplete {
                caption(ui, f, &mut y, t!("Some required items could not be verified."));
            } else if dependency_coverage == DependencyCoverage::Empty {
                caption(ui, f, &mut y, t!("No required items."));
            }
            if !related.is_empty() {
                if dependencies_incomplete || missing_deps > 0 || unconfirmed > 0 {
                    let summary = if dependencies_incomplete {
                        t!("Known required items: {total} ({missing} missing, {unknown} unconfirmed).", total = related.len(), missing = missing_deps, unknown = unconfirmed)
                    } else {
                        t!("Required items: {total} ({missing} missing, {unknown} unconfirmed).", total = related.len(), missing = missing_deps, unknown = unconfirmed)
                    };
                    caption(ui, f, &mut y, &summary);
                    // Keep every bounded dependency ID and resolved title accessible,
                    // without feeding an entire long list into one three-line caption.
                    for line in missing_dependency_summary_lines(&missing_ids, &related) {
                        caption(ui, f, &mut y, &line);
                    }
                } else {
                    caption(
                        ui,
                        f,
                        &mut y,
                        &t!("Required items: {total} (all subscribed and installed locally).", total = related.len()),
                    );
                }
                let epoch = f.app.state.launch_epoch;
                let page_epoch = bp.page_focus_epoch;
                let clear = active && epoch != 0 && epoch == bp.workshop.detail_launch_epoch
                    && bp.page() == Page::Workshop(owner, app, Some(id))
                    && !ui.ctx().will_discard() && !bp.osk_open() && !bp.pin_modal_open()
                    && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
                    && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
                    && !bp.is_lock_screen_active() && bp.manage.launch.is_none();
                bp.workshop.dependency_activation.begin(ui.ctx().cumulative_frame_nr(), clear);
                for (child, name, state) in related {
                    let bounds = rect(y);
                    let link = DependencyLink { app, parent: id, child };
                    let key = dependency_row_id(owner, link);
                    let row_text = format_detail_header(child, state, &name);
                    if bp.workshop.dependency_path.len() >= MAX_DEPENDENCY_DEPTH {
                        caption(ui, f, &mut y, &row_text);
                        continue;
                    }
                    let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
                    let scope = DependencyRowScope { owner, launch_epoch: epoch, page_epoch, link, bounds, clip };
                    // Focus::item consumes it even when the row is clipped.
                    // Capture the verified physical A/keyboard edge before that call.
                    let controller = bp.recording_fresh_a && bp.focus.controller_press_on(key) && !bp.focus.moved;
                    let hit = ws_row(bp, ui, f, key, bounds, icons::CUBE, &row_text, state, QaAction::Dependency);
                    if clear && !ui.ctx().will_discard() {
                        let primary_click = hit.response.as_ref()
                            .is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
                        let full = dependency_full_response(scope, &hit);
                        let (intent, stable) = ui.input(|input| {
                            let pointer_edge = input.pointer.primary_down() || input.pointer.primary_released()
                                || input.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
                            bp.workshop.dependency_activation.observe(
                                scope, full, hit.activated, controller && !pointer_edge, primary_click, &input.events,
                            )
                        });
                        if stable {
                            qa_record(bp.workshop.qa_frame.as_mut(), ui, key, QaAction::Dependency, &hit);
                        }
                        if intent == DependencyIntent::Open {
                            chosen_dependency.get_or_insert(link);
                        }
                        if intent == DependencyIntent::Reveal {
                            // Do not navigate or replay the consumed input on
                            // settle. A fresh edge/contact can open it later.
                            let clip_offset = (clip.top() - f.view.top()).max(0.0);
                            bp.scroller("page").reveal(y - top - clip_offset,
                                y - top - clip_offset + bounds.height(), clip.height(), 12.0 * s);
                            ui.ctx().request_repaint();
                        } else if hit.activated && !stable && full {
                            ui.ctx().request_repaint();
                        }
                    }
                    y += row_h + (8.0 * s).max(6.0);
                }
            }
        }
        if let Some(visit) = presentation_visit {
            let pages = description_pages(&desc_text);
            if !pages.is_empty() {
                // The page cursor and focus keys belong to this visit and exact
                // description; a replaced response or re-entry starts at one.
                let key = Id::unique(("ws-description", visit, &desc_text));
                let index = bp.workshop.description_page.filter(|(old, _)| *old == key)
                    .map_or(0, |(_, page)| page.min(pages.len() - 1));
                let ink = if f.is_steam_skin() { SpPalette::GREYNEUTRAL_11 } else { f.t.text };
                let next = paint_description_page(ui, x, &mut y, rw, s, ink, &pages, index,
                    |ui, y, index, count| {
                        let page = index + 1;
                        caption(ui, f, y, &t!("Page {page} of {pages}", page = page, pages = count));
                        let pager = [
                            (key.with("previous"), Some(icons::CARET_LEFT), t!("Previous"),
                             if index > 0 { paint::Kind::Secondary } else { paint::Kind::Muted }, QaAction::PreviousPage),
                            (key.with("next"), Some(icons::CARET_RIGHT), t!("Next"),
                             if index + 1 < count { paint::Kind::Secondary } else { paint::Kind::Muted }, QaAction::NextPage),
                        ];
                        draw_pill_row(bp, ui, f, x, rw, y, &pager).filter(|_| active
                            && !ui.ctx().will_discard() && chosen_dependency.is_none())
                    });
                bp.workshop.description_page = Some((key, next));
            } else {
                bp.workshop.description_page = None;
            }
        }
        let change_lines = bp.workshop.detail(app, id)
            .filter(|d| d.detail_cached)
            .map(|item| format_change_history_lines(item.change_total, &item.change_notes))
            .unwrap_or_default();
        for line in &change_lines {
            caption(ui, f, &mut y, line);
        }
        return finish_detail(bp, ui.ctx(), chosen_dependency, f.now, y - top + 24.0 * s);
    }

    // List view: clear detail-only transient state.
    bp.workshop.dependency = None;
    bp.workshop.dependency_path.clear();
    bp.workshop.confirm_unsubscribe = None;

    // LT / RT cycle Browse / Subscribed / History when not typing in OSK.
    if active && !bp.workshop.search_osk_open && f.lt != f.rt {
        // An old item/search/pager may vanish when switching tabs. Land on
        // the selected tab and discard any same-frame A press.
        step_workshop_tab(bp, owner, app, f.rt);
        ui.ctx().request_repaint();
    }

    // Tab pills: Browse / Subscribed / History.
    let tabs = [
        (
            workshop_tab_id(owner, app, WorkshopTab::Browse),
            Some(icons::SEARCH),
            WorkshopTab::Browse.label(),
            if bp.workshop.active_tab == WorkshopTab::Browse { paint::Kind::Primary } else { paint::Kind::Secondary },
            QaAction::Browse,
        ),
        (
            workshop_tab_id(owner, app, WorkshopTab::Subscribed),
            Some(icons::CHECK),
            WorkshopTab::Subscribed.label(),
            if bp.workshop.active_tab == WorkshopTab::Subscribed { paint::Kind::Primary } else { paint::Kind::Secondary },
            QaAction::Subscribed,
        ),
        (
            workshop_tab_id(owner, app, WorkshopTab::History),
            Some(icons::CLOCK),
            WorkshopTab::History.label(),
            if bp.workshop.active_tab == WorkshopTab::History { paint::Kind::Primary } else { paint::Kind::Secondary },
            QaAction::History,
        ),
    ];
    if let Some(tab_idx) = draw_pill_row(bp, ui, f, x, rw, &mut y, &tabs) && active {
        let next = match tab_idx {
            0 => WorkshopTab::Browse,
            1 => WorkshopTab::Subscribed,
            _ => WorkshopTab::History,
        };
        if bp.workshop.active_tab != next {
            bp.workshop.forget_list_restore();
            bp.workshop.active_tab = next;
            bp.workshop.search_osk_open = false;
            ui.ctx().request_repaint();
        }
    }

    match bp.workshop.active_tab {
        WorkshopTab::Browse | WorkshopTab::Subscribed => {
            let tab = bp.workshop.active_tab;
            let search_action = draw_search_bar(bp, ui, f, x, rw, &mut y, owner, app, active);
            let mut refresh = search_action.is_some();
            if let Some(action) = search_action {
                bp.workshop.apply_catalog_search(action);
            }

            if tab == WorkshopTab::Browse {
                let sort_pills: Vec<_> = WorkshopSort::ALL
                    .iter()
                    .map(|&sort| {
                        (
                            Id::unique(("ws-sort", owner, app, sort as u8)),
                            None,
                            sort.label(),
                            if bp.workshop.sort == sort { paint::Kind::Primary } else { paint::Kind::Secondary },
                            QaAction::Sort,
                        )
                    })
                    .collect();
                if let Some(sort_idx) = draw_pill_row(bp, ui, f, x, rw, &mut y, &sort_pills) && active {
                    let chosen = WorkshopSort::ALL[sort_idx];
                    if bp.workshop.set_browse_sort(chosen) {
                        refresh = true;
                        ui.ctx().request_repaint();
                    }
                }
            }

            let mut filter_changed = false;
            if tab == WorkshopTab::Subscribed {
                caption(ui, f, &mut y, t!("Filter requirements on this page"));
                let filters = DependencyFilter::ALL.map(|filter| {
                    (Id::unique(("ws-dependency-filter", owner, app, filter as u8)),
                        None, filter.label(), if bp.workshop.dependency_filter == filter {
                            paint::Kind::Primary
                        } else {
                            paint::Kind::Secondary
                        }, QaAction::DependencyFilter)
                });
                if let Some(index) = draw_pill_row(bp, ui, f, x, rw, &mut y, &filters)
                    && action_context && !bp.workshop.search_osk_open && !bp.focus.moved
                    && bp.page() == workshop_page
                {
                    let next = DependencyFilter::ALL[index];
                    if bp.workshop.dependency_filter != next {
                        bp.workshop.dependency_filter = next;
                        // The filter is local to the displayed raw page.
                        // Only re-anchor to an actual current page, not a
                        // pending turn or a disconnected transport's rows.
                        bp.workshop.sub_resume_page = if !bp.workshop.disconnected
                            && bp.workshop.sub_revision != 0
                        {
                            bp.workshop.sub_receipt.shown_page()
                                .map(|page| page.min(catalog_page_count(bp.workshop.sub_total)))
                        } else { None };
                        bp.workshop.forget_list_restore();
                        bp.focus.take_press();
                        bp.focus.redirect_direction(filters[index].0);
                        bp.preferred = Some(filters[index].0);
                        filter_changed = true;
                        ui.ctx().request_repaint();
                    }
                }
            }

            // Dispatch at most once for the final term/sort of this frame.
            // Only the visible catalog tab can auto-fetch after reconnect.
            if let Some(cmd) = bp.workshop.list_query_command(app, tab, i18n::language().steam_name(), online, refresh) {
                f.app.client.send(cmd);
            }

            let (receipt, total, mut entries, revision) = if tab == WorkshopTab::Browse {
                (&bp.workshop.browse_receipt, bp.workshop.browse_total, bp.workshop.browse_items.clone(),bp.workshop.browse_revision)
            } else {
                (&bp.workshop.sub_receipt, bp.workshop.sub_total, bp.workshop.sub_items.clone(),bp.workshop.sub_revision)
            };
            let (loading, failed, shown_page) = (receipt.loading(), receipt.failed(), receipt.shown_page());
            // Only a successful receipt owns visible rows, the pager and the return anchor.
            let page_num = shown_page.unwrap_or(1);
            let mut dependencies = BTreeMap::new();
            let had_rows = !entries.is_empty();
            if tab == WorkshopTab::Subscribed && shown_page.is_some() {
                let filter = bp.workshop.dependency_filter;
                // Sort/filter the accepted, bounded page only. Unseen pages
                // retain their genuine service count and are not negatives.
                for entry in &entries {
                    dependencies.insert(entry.id, bp.workshop.management_dependency_evidence(app, entry.id));
                }
                entries.retain(|entry| filter.matches(dependencies[&entry.id]));
            }

            // On the Subscribed tab the service remains authoritative. Let a
            // user open every local installation even when the service is offline.
            if tab == WorkshopTab::Subscribed && bp.workshop.local_inventory.snapshot(app)
                .is_some_and(|disk| !disk.installed.is_empty()) {
                let key = Id::unique(("ws-local-inventory", owner, app));
                let hit = ws_row(bp, ui, f, key, rect(y), icons::CUBE, t!("Installed locally"), t!("History"), QaAction::LocalInventory);
                y += row_h + (10.0 * s).max(6.0);
                if hit.activated && active {
                    bp.workshop.forget_list_restore();
                    bp.workshop.active_tab = WorkshopTab::History;
                    bp.workshop.local_page = 1;
                    ui.ctx().request_repaint();
                    return y - top + 24.0 * s;
                }
            }
            let ids:Vec<_>=entries.iter().map(|row|row.id).collect();
            let focus_pass = active && ui.is_visible() && !ui.ctx().will_discard()
                && !bp.osk_open() && !bp.workshop.search_osk_open
                && !bp.pin_modal_open() && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
                && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open() && !bp.is_lock_screen_active()
                && bp.manage.launch.is_none() && bp.page()==Page::Workshop(owner,app,None);
            let (recovered, reveal) =
                reconcile_catalog_focus(bp, (tab, owner, app), &ids, back_id, focus_pass);
            let list_active=active && !recovered && !filter_changed && !bp.focus.moved && !loading && shown_page.is_some()
                && !ui.ctx().will_discard() && !bp.osk_open() && !bp.workshop.search_osk_open
                && !bp.pin_modal_open() && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
                && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open() && !bp.is_lock_screen_active()
                && bp.manage.launch.is_none() && bp.page()==Page::Workshop(owner,app,None);
            bp.workshop.list_activation.begin(ui.ctx().cumulative_frame_nr(),list_active);
            let clip=f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
            let mut focused_anchor=None;
            let mut focused_geometry = None;
            if failed {
                caption(ui, f, &mut y, &format!("{} · {}", t!("Last Workshop check failed."), t!("Refresh")));
            } else if loading {
                caption(ui, f, &mut y, t!("Loading…"));
            }
            if entries.is_empty() && !loading && !failed {
                let empty_msg = catalog_empty_message(
                    tab,
                    shown_page,
                    total,
                    had_rows,
                    bp.workshop.dependency_filter,
                    !bp.workshop.submitted_search.is_empty(),
                );
                caption(ui, f, &mut y, empty_msg);
            }
            {
                let mut activated_id = None;
                for (index,entry) in entries.iter().enumerate() {
                    let clean_name = title(&entry.title);
                    let label = format_item_label(entry.id, &clean_name);
                    let transfer = bp.workshop.projected_transfer(app, entry.id, transfer_view, now, ui.ctx());
                    let hint = bp.workshop.catalog_hint(app, entry, dependencies.get(&entry.id).copied(), transfer.is_some());
                    let row_id=catalog_row_id(owner,app,tab,entry.id);
                    let layout=workshop_item_layout(ui.painter(),rw,s,&label,&hint,f.is_steam_skin());
                    let bounds=Rect::from_min_size(pos2(x,y),vec2(rw,layout.height));
                    if reveal==Some(entry.id){reveal_list_bounds(bp,f,top,bounds,clip);}
                    let scope=ListRowScope{owner,app,tab,page:page_num,epoch:f.app.state.launch_epoch,
                        page_epoch:bp.page_focus_epoch,revision,item:entry.id,
                        subscription:bp.workshop.is_subscribed_in_view(app,entry.id),bounds,clip};
                    let geometry = ListGeometryWitness {
                        scope, frame: ui.ctx().cumulative_frame_nr(), content_top: top, scale: s,
                    };
                    if list_active {
                        recover_reflowed_list_row(bp, ui, f, row_id, geometry);
                    }
                    let controller=bp.recording_fresh_a&&bp.focus.controller_press_on(row_id)&&!bp.focus.moved;
                    let hit=workshop_item_row(bp,ui,f,row_id,bounds,&label,&hint,layout);
                    if hit.focused {
                        if list_active && !bp.focus.by_pointer {
                            focused_geometry = Some(geometry);
                        }
                        bp.workshop.catalog_fallback_neighbor = secondary_neighbor(&ids, entry.id)
                            .map(|prev| (owner, app, entry.id, prev));
                        focused_anchor=Some(CatalogFocus{tab,page:page_num,revision,index,
                            anchor:ListAnchor{owner,app,item:entry.id,neighbor:adjacent_neighbor(&ids,entry.id)}});
                    }
                    if list_active {
                        match list_gesture(bp,ui,scope,&hit,controller) {
                            DependencyIntent::Open=>{activated_id.get_or_insert(entry.id);}
                            DependencyIntent::Reveal=>{reveal_list_bounds(bp,f,top,bounds,clip);ui.ctx().request_repaint();}
                            DependencyIntent::Ignore=>{}
                        }
                    }
                    y += bounds.height();
                    if let Some(value) = transfer {
                        let inset = (16.0 * s).min(rw.max(0.0) / 4.0);
                        let color = if f.is_steam_skin() { SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
                        let line = paint_transfer_readout(ui.painter(), pos2(x + inset, y), rw - 2.0*inset, s, color, value);
                        y = line.bottom();
                    }
                    y += (10.0*s).max(6.0);
                }
                // The renderer still clamps the outgoing list, so include the
                // pager in its full height before navigating to a detail.

                // A valid receipt can contain no visible rows after removal
                // or moderation. The pager still owns the way off that page.
                if let Some(pages) = shown_catalog_pager(shown_page, total) {
                    let page_text = t!("Page {page} of {pages}", page = page_num, pages = pages);
                    caption(ui, f, &mut y, &page_text);
                    let prev_id = Id::unique(("ws-page-prev", owner, app, tab as u8));
                    let next_id = Id::unique(("ws-page-next", owner, app, tab as u8));
                    let pager = [
                        (
                            prev_id,
                            Some(icons::CARET_LEFT),
                            t!("Previous"),
                            if page_num > 1 && online && !loading { paint::Kind::Secondary } else { paint::Kind::Muted },
                            QaAction::PreviousPage,
                        ),
                        (
                            next_id,
                            Some(icons::CARET_RIGHT),
                            t!("Next"),
                            if page_num < pages && online && !loading { paint::Kind::Secondary } else { paint::Kind::Muted },
                            QaAction::NextPage,
                        ),
                    ];
                    let pager_view=PagerView{owner,app,tab,page:page_num,revision};
                    let pager_active=list_active&&online&&activated_id.is_none();
                    if let Some(dir) = draw_pager_row(bp,ui,f,x,rw,&mut y,&pager,pager_view,pager_active)
                        && pager_active && !bp.focus.moved {
                        if let Some(cmd) = step_catalog_page(bp, app, tab, i18n::language().steam_name(), online, dir) {
                            focused_anchor = None;
                            f.app.client.send(cmd);
                            ui.ctx().request_repaint();
                        }
                    }
                }
                if let Some(id) = activated_id.filter(|id|!ui.ctx().will_discard()&&bp.page()==Page::Workshop(owner,app,None)
                    && entries.iter().any(|entry|entry.id==*id)&&!bp.workshop.blocked.contains_key(&(app,*id))) {
                    let ids: Vec<_> = entries.iter().map(|row| row.id).collect();
                    bp.workshop.catalog_fallback_neighbor = secondary_neighbor(&ids, id)
                        .map(|prev| (owner, app, id, prev));
                    open_catalog_detail(bp, tab, page_num, ListAnchor {
                        owner, app, item: id, neighbor: adjacent_neighbor(&ids, id),
                    }, f.now);
                    ui.ctx().request_repaint();
                }
            }
            if focus_pass && (!loading || focused_anchor.is_some()) {
                bp.workshop.catalog_focus=focused_anchor;
            }
            if ui.ctx().current_pass_index() == 0 {
                bp.workshop.list_geometry = focused_geometry
                    .filter(|_| bp.page() == Page::Workshop(owner, app, None));
            }
            y - top + 24.0 * s
        }
        WorkshopTab::History => {
            bp.workshop.search_osk_open = false;
            // Browse does not poll local inventory. If this frame selected
            // History, align the current library before exposing any receipt.
            if !observed_local_inventory {
                observe_workshop_inventory(bp, ui.ctx(), f, app);
            }
            let scan = bp.workshop.local_inventory.history_scan(app);
            let id = history_refresh_id(bp, owner, app);
            let refresh = [(id, Some(icons::REFRESH), scan.label(),
                if scan.can_refresh() { paint::Kind::Secondary } else { paint::Kind::Muted }, QaAction::Refresh)];
            let refresh_active = history_on_entry && active && !ui.ctx().will_discard()
                && !bp.osk_open() && !bp.pin_modal_open() && bp.game_gear_menu.is_none()
                && bp.library_filter_drawer.is_none() && !bp.cloud_conflict.is_open()
                && !bp.activate_product.is_open() && !bp.is_lock_screen_active() && bp.manage.launch.is_none();
            if draw_pill_row(bp, ui, f, x, rw, &mut y, &refresh).is_some()
                && refresh_active && !bp.focus.moved && request_history_refresh(bp, owner, app, id)
            {
                // Nothing on this route calls the catalog or sync. The next
                // draw starts the same read-only observe worker for this key.
                ui.ctx().request_repaint();
            }
            let scan = bp.workshop.local_inventory.history_scan(app);
            match scan {
                HistoryLocalScan::Checking => caption(ui, f, &mut y, DetailLocalInstall::Pending.label()),
                HistoryLocalScan::Unavailable | HistoryLocalScan::Retry =>
                    caption(ui, f, &mut y, DetailLocalInstall::RecordsUnverified.label()),
                HistoryLocalScan::Refresh if bp.workshop.local_inventory.snapshot(app).is_some_and(|disk| disk.incomplete) =>
                    caption(ui, f, &mut y, DetailLocalInstall::Incomplete.label()),
                HistoryLocalScan::Refresh => {}
            }
            if bp.workshop.local_inventory.snapshot(app).is_none() {
                caption(ui, f, &mut y, t!("Partial session history. Subscriptions and installed files have not been rechecked."));
            }
            let ids = bp.workshop.listed_ids(app);
            // Only a list-origin detail open owns this return. A generic
            // backward transition must not restore an older tab's row.
            let returning = bp.workshop.restore_on_list;
            let focus_anchor=bp.workshop.list_anchor.filter(|a|a.owner==owner&&a.app==app
                && bp.focus.current==Some(item_row_id(owner,app,a.item)));
            let index=focus_anchor.and_then(|a|ids.iter().position(|id|*id==a.item));
            let focused_changed=focus_anchor.is_some()&&(index.is_none()
                || index.is_some_and(|i|history_page_for_index(i)!=bp.workshop.local_page)
                || bp.workshop.history_focus_index.is_some_and(|old|Some(old)!=index));
            let reveal_focus=returning||focused_changed;
            if reveal_focus {
                bp.workshop.restore_on_list = false;
                let target = resolve_list_target(owner, app, &ids, bp.workshop.list_anchor, back_id);
                recover_list_focus(bp,target);
            }
            if ids.is_empty() && bp.workshop.local_inventory.snapshot(app).is_some_and(|disk| !disk.incomplete) {
                caption(ui, f, &mut y, t!("No cached Workshop records."));
            }
            // Bound UI work just like remote catalog pages. On return from a
            // detail view, locate its row before drawing the visible page.
            let pages = catalog_page_count(ids.len() as u64);
            let mut page = bp.workshop.local_page.clamp(1, pages);
            if reveal_focus && let Some(current) = bp.focus.current
                && let Some(index) = ids.iter().position(|id| item_row_id(owner, app, *id) == current) {
                page = history_page_for_index(index);
            }
            bp.workshop.local_page = page;
            if pages > 1 {
                caption(ui, f, &mut y, &t!("Page {page} of {pages}", page = page, pages = pages));
                let pager = [
                    (Id::unique(("ws-local-prev", owner, app)), Some(icons::CARET_LEFT), t!("Previous"),
                        if page > 1 { paint::Kind::Secondary } else { paint::Kind::Muted }, QaAction::PreviousPage),
                    (Id::unique(("ws-local-next", owner, app)), Some(icons::CARET_RIGHT), t!("Next"),
                        if page < pages { paint::Kind::Secondary } else { paint::Kind::Muted }, QaAction::NextPage),
                ];
                let pager_view=PagerView{owner,app,tab:WorkshopTab::History,page,revision:history_pager_revision(&ids)};
                let pager_active=active&&!reveal_focus&&!bp.focus.moved&&!ui.ctx().will_discard()&&!bp.osk_open()
                    && !bp.pin_modal_open()&&bp.game_gear_menu.is_none()&&bp.library_filter_drawer.is_none()
                    && !bp.cloud_conflict.is_open()&&!bp.activate_product.is_open()&&!bp.is_lock_screen_active()
                    && bp.manage.launch.is_none()&&bp.page()==Page::Workshop(owner,app,None);
                if let Some(dir) = draw_pager_row(bp,ui,f,x,rw,&mut y,&pager,pager_view,pager_active)
                    && pager_active&&!bp.focus.moved {
                    let next = match dir { 0 if page > 1 => page - 1, 1 if page < pages => page + 1, _ => page };
                    if next != page {
                        bp.workshop.local_page = next;
                        bp.workshop.forget_list_restore();
                        ui.ctx().request_repaint();
                        return y - top + 24.0 * s;
                    }
                }
            }
            let list_active=active&&!reveal_focus&&!bp.focus.moved&&!ui.ctx().will_discard()&&!bp.osk_open()
                && !bp.pin_modal_open() && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
                && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open() && !bp.is_lock_screen_active()
                && bp.manage.launch.is_none() && bp.page()==Page::Workshop(owner,app,None);
            bp.workshop.list_activation.begin(ui.ctx().cumulative_frame_nr(),list_active);
            let clip=f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
            let mut first_item=!reveal_focus;
            let mut activated=None;
            bp.workshop.history_focus_index=None;
            let mut focused_geometry = None;
            for (index,&id) in ids.iter().enumerate().skip((page - 1) as usize * CATALOG_PAGE_SIZE as usize).take(CATALOG_PAGE_SIZE as usize) {
                let name = bp.workshop.detail(app, id).map_or("", |item| item.title.as_str());
                let label = format_item_label(id, name);
                let hint = bp.workshop.history_row_hint(app, id);
                let item_key = item_row_id(owner, app, id);
                if first_item {
                    bp.preferred = Some(item_key);
                    first_item = false;
                }
                let layout=workshop_item_layout(ui.painter(),rw,s,&label,hint,f.is_steam_skin());
                let bounds=Rect::from_min_size(pos2(x,y),vec2(rw,layout.height));
                let scope=ListRowScope{owner,app,tab:WorkshopTab::History,page,epoch:f.app.state.launch_epoch,
                    page_epoch:bp.page_focus_epoch,revision:0,item:id,
                    subscription:bp.workshop.is_subscribed_in_view(app,id),bounds,clip};
                let geometry = ListGeometryWitness {
                    scope, frame: ui.ctx().cumulative_frame_nr(), content_top: top, scale: s,
                };
                if list_active {
                    recover_reflowed_list_row(bp, ui, f, item_key, geometry);
                }
                let controller=bp.recording_fresh_a&&bp.focus.controller_press_on(item_key)&&!bp.focus.moved;
                let hit=workshop_item_row(bp,ui,f,item_key,bounds,&label,hint,layout);
                let anchor=ListAnchor{owner,app,item:id,neighbor:adjacent_neighbor(&ids,id)};
                if hit.focused {
                    if list_active && !bp.focus.by_pointer {
                        focused_geometry = Some(geometry);
                    }
                    bp.workshop.list_anchor=Some(anchor);
                    bp.workshop.history_focus_index=Some(index);
                    if reveal_focus {reveal_list_bounds(bp,f,top,bounds,clip);}
                }
                if list_active {
                    match list_gesture(bp,ui,scope,&hit,controller){
                        DependencyIntent::Open=>{activated.get_or_insert(anchor);}
                        DependencyIntent::Reveal=>{reveal_list_bounds(bp,f,top,bounds,clip);ui.ctx().request_repaint();}
                        DependencyIntent::Ignore=>{}
                    }
                }
                y+=bounds.height()+(10.0*s).max(6.0);
            }
            if ui.ctx().current_pass_index() == 0 {
                bp.workshop.list_geometry = focused_geometry;
            }
            let activated=activated.filter(|anchor|!ui.ctx().will_discard()&&bp.page()==Page::Workshop(owner,app,None)
                && ids.contains(&anchor.item)&&!bp.workshop.blocked.contains_key(&(app,anchor.item)));
            finish_list(bp, activated, f.now, y - top + 24.0 * s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::hub::{FileEntry, Item};


    #[test]
    fn w52_workshop_search_back_dismisses_only_the_current_editor_and_fences_old_input() {
        let page = Page::Workshop(41, 11, None);
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        bp.workshop.reset_catalog_for_app(11);
        bp.open(page.clone(), 1.0);
        let visit = bp.page_focus_epoch;
        let field = workshop_search_id(41, 11);
        bp.workshop.submitted_search = "already submitted".into();
        bp.workshop.search_text = "not applied".into();
        bp.workshop.search_osk_open = true;
        bp.workshop.search_osk_visit = Some((41, 11, visit));
        assert_eq!(bp.workshop.search_osk_field(&page, visit), Some(field));
        assert!(bp.workshop.search_osk_field(&Page::Workshop(41, 12, None), visit).is_none());
        assert!(bp.workshop.search_osk_field(&page, visit.wrapping_add(1)).is_none());

        bp.launch_dialog = true;
        assert!(!bp.close_workshop_search_osk(Some(31)), "higher modal keeps Back");
        assert!(bp.workshop.search_osk_open);
        bp.launch_dialog = false;
        assert!(bp.close_workshop_search_osk(Some(32)));
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(field));
        assert!(!bp.focus.by_pointer);
        assert_eq!(bp.workshop.search_text, "already submitted");
        assert_eq!(bp.workshop.submitted_search, "already submitted");
        assert!(bp.workshop.search_back_fenced(32));
        assert!(!bp.workshop.search_back_fenced(33));
        assert!(!bp.close_workshop_search_osk(Some(33)), "a later Back follows normal navigation");

        // Unlike global launcher OSKs, Workshop paints its own keyboard; a
        // non-Back navigation must not revive that draft on the next visit.
        bp.workshop.search_text = "old visit draft".into();
        bp.workshop.search_osk_open = true;
        bp.workshop.search_osk_visit = Some((41, 11, visit));
        bp.back(2.0);
        bp.open(page.clone(), 3.0);
        assert_ne!(bp.page_focus_epoch, visit);
        bp.workshop.retire_stale_search_osk(&page, bp.page_focus_epoch);
        assert!(!bp.workshop.search_osk_open);
        assert_eq!(bp.workshop.search_text, "already submitted");
    }

    #[test]
    fn w52_workshop_shared_osk_close_keeps_native_focus() {
        let page = Page::Workshop(41, 11, None);
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        bp.workshop.reset_catalog_for_app(11);
        bp.open(page.clone(), 1.0);
        bp.workshop.submitted_search = "already submitted".into();
        bp.workshop.search_text = "not applied".into();
        bp.workshop.search_osk_open = true;
        bp.workshop.search_osk_visit = Some((41, 11, bp.page_focus_epoch));

        // A launcher-wide close still delegates to the local native owner.
        assert!(!bp.osk_open());
        assert!(bp.close_osk());
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(workshop_search_id(41, 11)));
        assert_eq!(bp.workshop.search_text, "already submitted");
        assert_eq!(bp.workshop.search_back_frame, None);
        assert!(!bp.close_osk());
    }

    #[test]
    fn w52_workshop_search_clear_reflows_inside_content_and_has_a_real_focus_target() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let theme = ui::Theme::default();
        // Use the bundled SteamGameMode bold face and icon fallback without
        // depending on the host font inventory of the headless runner.
        let mut fonts = egui::FontDefinitions::default();
        let bundled: [(&str, &'static [u8]); 2] = [
            ("geist-extrabold", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Geist-ExtraBold.ttf"))),
            ("phosphor", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/Phosphor.ttf"))),
        ];
        for (name, bytes) in bundled {
            fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_static(bytes)));
        }
        fonts.families.insert(w::font_bold(24.0).family, vec!["geist-extrabold".into(), "phosphor".into()]);

        let page = Page::Workshop(77, 42, None);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 640.0));
        for scale in [0.85, 1.0, 1.15, 1.25, 1.5] {
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts.clone());
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            for width in [190.0_f32, 720.0, 920.0] {
                let id = Id::new(("workshop-clear-test", width.to_bits()));
                let mut bp = BigPicture::default();
                bp.focus.current = Some(id);
                bp.workshop.qa_frame(true);
                bp.workshop.qa_page(77, 42, None, true);
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, true);
                    let at = pos2(30.0, 30.0);
                    let label = "Suchfilter zurücksetzen";
                    let requested = paint::pill_width(ui, true, label, scale);
                    let no_term = workshop_search_layout(at, 210.0, scale, None);
                    assert_eq!(no_term.field.width(), 210.0);
                    assert!(no_term.clear.is_none());

                    // 720 pt is not always wide: at 150%, the full label plus
                    // the minimum search field and gutter cannot fit. Keep
                    // that width, and exercise both extremes at every scale.
                    let stacked = if width == 720.0 {
                        let needs_stack = requested + 172.0 * scale > width;
                        if scale == 1.5 {
                            assert!(needs_stack, "the long 150% label forces reflow at 720 pt");
                        }
                        needs_stack
                    } else {
                        width == 190.0
                    };
                    let layout = workshop_search_layout(at, width, scale, Some(requested));
                    let clear = layout.clear.expect("query has a clear action");
                    assert_eq!(clear.top() >= layout.field.bottom(), stacked, "width={width} scale={scale} requested={requested}");
                    assert!(layout.field.right() <= at.x + width + 0.01);
                    assert!(clear.right() <= at.x + width + 0.01);
                    assert!(clear.width() >= paint::MIN_HIT_TARGET_PX);
                    assert!(layout.bottom >= clear.bottom() && layout.bottom >= layout.field.bottom());
                    assert!(!layout.field.intersect(clear).is_positive());
                    let (_, hit) = workshop_pill(
                        &mut bp, ui, &theme, scale, id, clear.min, clear.width(), Some(icons::TRASH),
                        label, paint::Kind::Secondary, QaAction::ClearSearch,
                    );
                    let clip = Rect::from_min_max(at, pos2(at.x + width + 0.02, layout.bottom + 1.0));
                    assert!(full_workshop_pill(clip, &hit));
                    assert!(bp.focus.exists(id));
                    assert!(hit.focused && hit.activated, "a fresh controller A reaches the real Clear target");
                    let response = hit.response.as_ref().expect("Clear registers a pointer response");
                    assert!(clear.expand(0.01).contains_rect(response.interact_rect));
                    assert!(response.interact_rect.contains(clear.center()));
                    assert_eq!(bp.workshop.qa_focus_codes(&page, id), Some(QaAction::ClearSearch.codes()));
                    let clipped = Rect::from_min_max(clip.min, pos2(clip.right(), clear.center().y));
                    assert!(!full_workshop_pill(clipped, &hit), "cropped Clear must not run");
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
            }
        }
    }

    #[test]
    fn m44a_manual_sync_toolbar_rejects_old_contact_after_detail_tab_or_cover() {
        let key = SyncProbeKey { owner: 41, login: 3, app: 11, local_revision: 5 };
        let list = WorkshopToolbarPage { key, tab: WorkshopTab::Subscribed, page_epoch: 10, selected: None };
        let browse = WorkshopToolbarPage { tab: WorkshopTab::Browse, ..list };
        let detail = WorkshopToolbarPage { selected: Some(7), page_epoch: 11, ..list };
        let child = WorkshopToolbarPage { selected: Some(9), page_epoch: 12, ..list };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut activation = WorkshopActivation::default();
        let bounds = Rect::from_min_size(pos2(30.0, 45.0), vec2(210.0, 55.0));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(350.0, 260.0));
        let mut time = 0.0;
        let mut frame = |page: WorkshopToolbarPage, available: bool, uncovered: bool, clip: Rect,
            events: Vec<egui::Event>, fresh_a: bool| {
            let mut result = (Vec::new(), false);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time),
                events, ..Default::default() }, |ui| {
                let rows = page.controls(Id::unique("m44a-back"), false, available, false, true);
                for (id, _, _, kind, action) in rows {
                    result.0.push(action.codes().0);
                    if !matches!(action, QaAction::Sync) { continue; }
                    let response = (kind != paint::Kind::Muted)
                        .then(|| ui.interact(bounds, id, egui::Sense::click()));
                    let hit = super::super::Hit { focused: fresh_a, glow: 0.0,
                        activated: fresh_a || response.as_ref().is_some_and(|r| r.clicked()), response };
                    let scope = page.sync_list().filter(|_| available && uncovered);
                    result.1 = manual_sync_pressed(&mut activation, ui, scope, clip, &hit, fresh_a);
                }
            });
            textures.finish(&mut out);
            time += 0.1;
            result
        };
        let press = |down| vec![egui::Event::PointerMoved(bounds.center()), egui::Event::PointerButton {
            pos: bounds.center(), button: egui::PointerButton::Primary, pressed: down,
            modifiers: egui::Modifiers::NONE,
        }];
        let controls = |d: WorkshopToolbarPage| d.controls(Id::unique("back"), false, true, true, true);
        for page in [detail, child] {
            let buttons = controls(page);
            assert_eq!(buttons.iter().map(|b| b.4.codes().0).collect::<Vec<_>>(), ["workshop.back","workshop.refresh"]);
            assert_eq!(buttons[1].2, t!("Retry"));
        }
        assert_eq!(controls(WorkshopToolbarPage { tab: WorkshopTab::History, ..list }).len(), 1);
        for page in [list, browse] {
            assert_eq!(controls(page)[1].2, t!("Sync all subscriptions for this game"));
            assert_eq!(page.controls(Id::unique("back"), true, false, false, true)[1].2, t!("Syncing this game's subscriptions"));
        }
        assert!(!frame(list, true, true, screen, vec![], false).1);
        assert!(!frame(list, true, true, screen, press(true), false).1);
        assert_eq!(frame(detail, true, true, screen, vec![], false), (vec!["workshop.back","workshop.refresh"],false));
        assert!(!frame(child, true, true, screen, vec![], false).1);
        let returned = WorkshopToolbarPage { page_epoch: 13, ..list };
        assert!(!frame(returned, true, true, screen, press(false), false).1);
        assert!(!frame(returned, true, true, screen, press(true), false).1);
        assert!(frame(returned, true, true, screen, press(false), false).1);
        assert!(!frame(returned, true, true, screen, vec![], false).1);
        // Same face and owner do not transfer pointer authority between tabs or copies.
        for next in [browse, WorkshopToolbarPage { key: SyncProbeKey { app: 12, ..key }, ..list },
            WorkshopToolbarPage { key: SyncProbeKey { local_revision: 6, ..key }, ..list }] {
            frame(returned, true, true, screen, vec![], false);
            frame(returned, true, true, screen, press(true), false);
            assert!(!frame(next, true, true, screen, press(false), false).1);
        }
        // Overlay, clipped face, offline/untrusted state: neither held contact nor A can submit.
        for (available, uncovered, clip) in [(true,false,screen),(true,true,Rect::from_min_max(bounds.min,bounds.center())),
            (false,true,screen)] {
            frame(returned, true, true, screen, vec![], false);
            frame(returned, true, true, screen, press(true), false);
            assert!(!frame(returned, available, uncovered, clip, vec![], true).1);
            assert!(!frame(returned, true, true, screen, press(false), false).1);
        }
        frame(browse, true, true, screen, vec![], false);
        assert!(frame(browse, true, true, screen, vec![], true).1);
        assert!(!frame(browse, true, true, screen, vec![], false).1);
    }

    #[test]
    fn m44a_properties_subscribed_item_and_dependency_never_offer_app_sync() {
        let (owner, app) = (41, 11);
        let key = SyncProbeKey { owner, app, login: 3, local_revision: 1 };
        let mut bp = BigPicture::default();
        bp.workshop.bind(owner);
        bp.workshop.set_language("english");
        bp.workshop.observe_detail_epoch(owner, key.login);
        bp.open(Page::GameManage(app), 1.0);
        assert!(navigate_subscribed(&mut bp, owner, app, management_row_id(owner, app), 2.0));
        for item in [7, 8] {
            bp.workshop.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: item,
                result: Ok(Item { entry: FileEntry { updated: 1_700_000_100 + item, ..file(item, app) }, subscribed: true,
                    required: if item == 7 { vec![file(9, app)] } else { vec![] }, ..Default::default() }) }));
        }
        bp.workshop.sub_items = [7, 8].into_iter().map(|id| WorkshopEntry {
            id, updated: 1_700_000_100 + id, title: format!("Updated {id}"), ..Default::default()
        }).collect();
        bp.workshop.sub_total = 2;
        let screen = |bp: &BigPicture| {
            let Page::Workshop(_, _, selected) = bp.page() else { panic!("workshop route"); };
            WorkshopToolbarPage { key, tab: bp.workshop.active_tab, page_epoch: bp.page_focus_epoch, selected }
        };
        let assert_read_only_toolbar = |bp: &BigPicture| {
            let route = screen(bp);
            assert!(route.sync_list().is_none());
            assert_eq!(route.controls(Id::unique("back"), false, true, false, true)
                .iter().map(|x| x.4.codes().0).collect::<Vec<_>>(), ["workshop.back","workshop.refresh"]);
            assert!(bp.workshop.manual_syncs.is_empty());
        };
        assert!(screen(&bp).sync_list().is_some());
        let anchor = ListAnchor { owner, app, item: 7, neighbor: Some(8) };
        open_catalog_detail(&mut bp, WorkshopTab::Subscribed, 1, anchor, 3.0);
        assert_read_only_toolbar(&bp);
        let refresh_item = |bp: &mut BigPicture, item: u64, parent: Option<u64>| {
            let visit = DetailVisit { owner, app, item, launch_epoch: key.login, language: "english",
                page_epoch: bp.page_focus_epoch, parent };
            bp.workshop.align_detail_visit(Some(visit));
            assert!(bp.workshop.rearm_detail_read(visit));
            let ticket = bp.workshop.start_detail_read(visit, Instant::now()).expect("read-only item request");
            assert_eq!((ticket.owner,ticket.app_id,ticket.file_id), (owner,app,item));
            assert!(bp.workshop.manual_syncs.is_empty());
        };
        refresh_item(&mut bp, 7, None);
        assert!(open_dependency(&mut bp, DependencyLink { app, parent: 7, child: 9 }, 4.0));
        assert_read_only_toolbar(&bp);
        refresh_item(&mut bp, 9, Some(7));
        workshop_toolbar_back(&mut bp, owner, app, Some(9), 5.0);
        assert_eq!(bp.page(), Page::Workshop(owner, app, Some(7)));
        let target = UnsubscribeTarget { owner, app, item: 7 };
        begin_unsubscribe(&mut bp, target, 6.0);
        assert!(finish_unsubscribe(&mut bp, target, UnsubscribeDecision::Cancel, 7.0).is_none());
        assert_read_only_toolbar(&bp);
        workshop_toolbar_back(&mut bp, owner, app, Some(7), 8.0);
        let list = screen(&bp).sync_list().expect("returned to current game's list");
        assert!(admit_manual_list_sync(&mut bp.workshop, list, Err(SyncBlock::ScanUnknown), Instant::now()).is_none());
        assert!(bp.workshop.manual_syncs.is_empty());
        assert_eq!(bp.workshop.is_subscribed_in_view(app, 7), Some(true));
        assert_eq!(bp.workshop.is_subscribed_in_view(app, 8), Some(true));
    }

    #[test]
    fn w105_workshop_real_pills_skip_muted_and_publish_static_actions() {
        use crate::bigpicture::{focus::Dir, qa_state, steam_skin_switch::ActiveSkin};
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1250.0, 350.0));
        let page = Page::Workshop(41, 11, None);
        let back = Id::new("w105-back");
        let sync = Id::new("w105-sync");
        let browse = workshop_tab_id(41, 11, WorkshopTab::Browse);
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
            let mut bp = BigPicture::default();
            bp.open(page.clone(), 1.0);
            bp.focus.current = Some(back);
            let mut time = 1.0;
            let mut draw = |bp: &mut BigPicture, dir, press, muted| {
                bp.workshop.qa_frame(true);
                bp.workshop.qa_page(41, 11, None, true);
                qa_state::begin_explicit_labels(true);
                let mut observed = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), ..Default::default()
                }, |ui| {
                    bp.focus.begin(ui, dir, press);
                    let (_, _) = workshop_pill(bp, ui, &theme, 1.0, back, pos2(15.0, 20.0),
                        f32::INFINITY, None, "Back", paint::Kind::Secondary, QaAction::Back);
                    let (sync_rect, hit) = workshop_pill(bp, ui, &theme, 1.0, sync, pos2(280.0, 20.0),
                        f32::INFINITY, None, "Sync all subscriptions for this game", if muted { paint::Kind::Muted } else { paint::Kind::Primary }, QaAction::Sync);
                    let sync_facts = (bp.focus.exists(sync), hit.activated, hit.response.is_none(),
                        bp.workshop.qa_focus_codes(&page, sync), qa_state::lookup_explicit_label(Some(sync), sync_rect));
                    let (_, _) = workshop_pill(bp, ui, &theme, 1.0, browse, pos2(890.0, 20.0),
                        f32::INFINITY, None, "Browse", paint::Kind::Secondary, QaAction::Browse);
                    observed = Some((sync_facts, bp.workshop.qa_focus_codes(&page, browse)));
                    bp.focus.end(&[back], back);
                });
                textures.finish(&mut out);
                qa_state::begin_explicit_labels(false);
                let ((exists, activated, no_response, code, label), browse_code) = observed.expect("painted both pills");
                assert_eq!(exists, !muted);
                if muted {
                    assert!(!activated && no_response);
                    assert!(code.is_none());
                } else {
                    assert_eq!(code, Some(("workshop.sync", "Sync all subscriptions for this game")));
                    assert_eq!(label.as_deref(), Some("Sync all subscriptions for this game"));
                }
                assert_eq!(browse_code, Some(("workshop.tab.browse", "Browse")));
                time += 0.12;
            };
            draw(&mut bp, None, false, true);
            draw(&mut bp, Some(Dir::Right), false, true);
            assert_eq!(bp.focus.current, Some(browse), "DPAD skips unavailable sync");
            draw(&mut bp, Some(Dir::Left), false, true);
            assert_eq!(bp.focus.current, Some(back));
            draw(&mut bp, None, false, false);
            draw(&mut bp, Some(Dir::Right), false, false);
            assert_eq!(bp.focus.current, Some(sync), "available sync is reachable again");
            draw(&mut bp, None, true, true);
            assert_ne!(bp.focus.current, Some(sync), "pending sync cannot trap stale focus");
        }
    }

    #[test]
    fn w105_workshop_disabled_confirm_is_inert_and_cancel_remains_reachable() {
        let theme = ui::Theme::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(540.0, 360.0));
        let target = UnsubscribeTarget { owner: 41, app: 11, item: 7 };
        let cancel = UnsubscribeChoice::Cancel.focus_id(target);
        let keep = UnsubscribeChoice::Keep.focus_id(target);
        let page = Page::Workshop(41, 11, Some(UNSUBSCRIBE_REVIEW));
        let mut bp = BigPicture::default();
        bp.workshop.qa_frame(true);
        bp.workshop.qa_page(41,11,Some(UNSUBSCRIBE_REVIEW),true);
        bp.focus.current = Some(keep);
        let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()}, |ui| {
            bp.focus.begin(ui,None,true);
            let (_,decision) = draw_unsubscribe_confirmation(ui,&mut bp.focus,&theme,true,
                pos2(10.0,8.0),480.0,1.0,target,"",AccessState::Ready,false,true,bp.workshop.qa_frame.as_mut());
            assert!(decision.is_none());
            assert!(!bp.focus.exists(keep));
            assert!(bp.workshop.qa_focus_codes(&page,keep).is_none());
            assert!(bp.focus.exists(cancel));
            assert_eq!(bp.workshop.qa_focus_codes(&page,cancel),Some(("workshop.confirm.cancel","Cancel")));
            bp.focus.end(&[cancel],cancel);
        });
        textures.finish(&mut out);
        assert_eq!(bp.focus.current,Some(cancel));
    }

    #[test]
    fn w105_workshop_static_subscribe_unsubscribe_labels_and_tab_no_replay() {
        let theme = ui::Theme::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(880.0, 350.0));
        let page = Page::Workshop(41,11,None);
        let target = UnsubscribeTarget { owner:41, app:11, item:7 };
        let mut bp=BigPicture::default();
        bp.workshop.qa_frame(true);
        bp.workshop.qa_page(41,11,None,true);
        bp.focus.current=Some(Id::new("old-item"));
        let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()}, |ui| {
            bp.focus.begin(ui,None,true);
            step_workshop_tab(&mut bp,41,11,true);
            let selected=workshop_tab_id(41,11,WorkshopTab::Subscribed);
            let (_,hit)=workshop_pill(&mut bp,ui,&theme,1.0,selected,pos2(10.0,20.0),f32::INFINITY,
                None,"Subscribed",paint::Kind::Primary,QaAction::Subscribed);
            assert_eq!(bp.focus.current,Some(selected));
            assert!(!hit.activated,"A must not replay on the newly selected tab");
            assert_eq!(bp.workshop.qa_focus_codes(&page,selected),Some(("workshop.tab.subscribed","Subscribed")));
            let id=subscription_row(target);
            let (_,hit)=workshop_pill(&mut bp,ui,&theme,1.0,id,pos2(310.0,20.0),f32::INFINITY,
                None,"Subscribe",paint::Kind::Play,QaAction::Subscribe);
            assert!(!hit.activated);
            assert_eq!(bp.workshop.qa_focus_codes(&page,id),Some(("workshop.subscribe","Subscribe")));
            let other=Id::new("unsub");
            workshop_pill(&mut bp,ui,&theme,1.0,other,pos2(560.0,20.0),f32::INFINITY,None,"Unsubscribe",
                paint::Kind::Danger,QaAction::Unsubscribe);
            assert_eq!(bp.workshop.qa_focus_codes(&page,other),Some(("workshop.unsubscribe","Unsubscribe")));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m54o_unsubscribe_review_identifies_equal_titles_and_missing_metadata() {
        let mut focus = crate::bigpicture::focus::Focus::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(290.0, 365.0));
        let title = "Atelier — édition étendue / 同名工坊素材 ".repeat(5);
        for (item, online, name, crop_heading) in [
            (701, true, title.as_str(), false),
            (702, true, title.as_str(), false),
            (703, false, "", false),
            (704, true, "", true),
        ] {
            let target = UnsubscribeTarget { owner: 41, app: 11, item };
            let mut observation = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if crop_heading {
                    ui.set_clip_rect(Rect::from_min_max(pos2(0.0, 57.0), screen.max));
                }
                focus.begin(ui, None, false);
                let (_, decision) = draw_unsubscribe_confirmation(ui, &mut focus, &ui::Theme::default(),
                    true, pos2(10.0, 8.0), 250.0, 1.5, target, name, AccessState::Ready, online, true, None);
                observation = Some((
                    decision.is_none(),
                    focus.exists(UnsubscribeChoice::Cancel.focus_id(target)),
                    focus.exists(UnsubscribeChoice::Keep.focus_id(target)),
                ));
            });
            textures.finish(&mut out);
            assert_eq!(observation, Some((true, true, online)),
                "title and catalogue availability must not change the original action scope");
            let texts: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(text) => Some(text),
                _ => None,
            }).collect();
            let id_label = format!("{} · #{}", t!("Unsubscribe"), item);
            assert!(texts.iter().any(|text| text.galley.job.text == id_label),
                "review must show the exact item even after catalogue metadata is retired");
            let keep_label = format!("{} · #{}", UnsubscribeChoice::Keep.label(), item);
            assert!(texts.iter().any(|text| text.galley.job.text == keep_label),
                "when scrolled, the action label still names the same target");
            if name.is_empty() {
                assert!(texts.iter().all(|text| text.galley.job.text != title));
            } else {
                let title_galley = &texts.iter().find(|text| text.galley.job.text == title).unwrap().galley;
                assert!(title_galley.rows.len() <= 2 && title_galley.size().x <= 225.5);
                assert!(title_galley.elided, "long titles must not push confirmation off the card");
            }
        }
    }

    #[test]
    fn bigpicture_workshop_unsubscribe_renders_both_choices_and_routes_real_input() {
        use crate::bigpicture::focus::{Dir, Focus};
        use egui::{Event as Input, PointerButton};
        let target = UnsubscribeTarget {
            owner: 77,
            app: 42,
            item: 101,
        };
        for (width, steam) in [(220.0, true), (420.0, false)] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width + 20.0, 260.0));
            let theme = ui::Theme::default();
            let mut focus = Focus::default();
            focus.current = Some(UnsubscribeChoice::Cancel.focus_id(target));
            let mut time = 1.0;
            let mut draw =
                |focus: &mut Focus, dir, a, events, online, viewer, crop: Option<Rect>| {
                    let access =
                        access_state(false, false, Some(viewer), target.owner, target.app, true);
                    let mut sent = Vec::new();
                    let mut canceled = false;
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            time: Some(time),
                            events,
                            ..Default::default()
                        },
                        |ui| {
                            if let Some(crop) = crop {
                                ui.set_clip_rect(crop);
                            }
                            focus.begin(ui, dir, a);
                            let active = !focus.moved;
                            let (_, decision) = draw_unsubscribe_confirmation(
                                ui,
                                focus,
                                &theme,
                                steam,
                                pos2(10.0, 8.0),
                                width,
                                1.0,
                                target,
                                "",
                                access,
                                online,
                                active,
                                None,
                            );
                            match decision {
                                Some(UnsubscribeDecision::Cancel) => canceled = true,
                                Some(UnsubscribeDecision::Send(command)) => sent.push(command),
                                None => {}
                            }
                        },
                    );
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    time += 0.12;
                    (out.shapes, sent, canceled)
                };
            let (shapes, sent, canceled) = draw(&mut focus, None, false, vec![], true, 77, None);
            assert_eq!(
                focus.current,
                Some(UnsubscribeChoice::Cancel.focus_id(target))
            );
            assert!(sent.is_empty() && !canceled);
            let mut centers = Vec::new();
            for choice in UnsubscribeChoice::ALL {
                let (clip, text) = shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.job.text == choice.review_label(target) => {
                            Some((s.clip_rect, t))
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| {
                        panic!("missing visible option {choice:?} at width {width}")
                    });
                let rect = Rect::from_min_size(text.pos, text.galley.size());
                assert!(
                    !text.galley.elided && clip.contains_rect(rect) && screen.contains_rect(rect)
                );
                centers.push(rect.center());
            }

            let (_, sent, canceled) = draw(&mut focus, None, true, vec![], true, 77, None);
            assert!(
                canceled && sent.is_empty(),
                "Cancel is both the first focus and inert"
            );
            let (_, sent, _) = draw(&mut focus, Some(Dir::Down), false, vec![], true, 77, None);
            assert!(sent.is_empty());
            assert_eq!(
                focus.current,
                Some(UnsubscribeChoice::Keep.focus_id(target))
            );
            let (_, sent, _) = draw(&mut focus, None, true, vec![], true, 77, None);
            assert!(matches!(
                sent.as_slice(),
                [Command::UnsubscribeWorkshop {
                    app_id: 42,
                    file_id: 101
                }]
            ));
            {
                let index = 1; // Keep is the only affirmative action.
                let pos = centers[index];
                let press = |pressed| Input::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                let (_, sent, _) = draw(
                    &mut focus,
                    None,
                    false,
                    vec![Input::PointerMoved(pos)],
                    true,
                    77,
                    None,
                );
                assert!(sent.is_empty());
                let (_, sent, _) = draw(&mut focus, None, false, vec![press(true)], true, 77, None);
                assert!(sent.is_empty(), "never dispatch on pointer down");
                let (_, sent, _) =
                    draw(&mut focus, None, false, vec![press(false)], true, 77, None);
                assert!(matches!(
                        sent.as_slice(),
                        [Command::UnsubscribeWorkshop {
                            app_id: 42,
                            file_id: 101
                        }]
                ));
            }

            {
                let choice = UnsubscribeChoice::Keep;
                focus.current = Some(choice.focus_id(target));
                let (_, sent, _) = draw(&mut focus, None, true, vec![], false, 77, None);
                assert!(sent.is_empty(), "offline");
                let (_, sent, _) = draw(&mut focus, None, true, vec![], true, 78, None);
                assert!(sent.is_empty(), "wrong account");
                let (_, sent, _) = draw(
                    &mut focus,
                    None,
                    true,
                    vec![],
                    true,
                    77,
                    Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(screen.width(), 24.0),
                    )),
                );
                assert!(sent.is_empty(), "control only partly or not visible");
            }
        }
    }

    #[test]
    fn workshop_qa_focus_tracks_confirm_and_return() {
        let mut bp = BigPicture::default();
        let target = UnsubscribeTarget { owner: 41, app: 11, item: 7 };
        let list = Page::Workshop(target.owner, target.app, None);
        let detail = Page::Workshop(target.owner, target.app, Some(target.item));
        bp.workshop.bind(target.owner);
        bp.workshop.active_tab = WorkshopTab::History;
        bp.open(list.clone(), 1.0);
        anchor_item(&mut bp, target.owner, target.app, target.item);
        bp.open(detail.clone(), 2.0);
        begin_unsubscribe(&mut bp, target, 3.0);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(540.0, 360.0));
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let theme = ui::Theme::default();

        for (choice, expected) in [
            (UnsubscribeChoice::Cancel, ("workshop.confirm.cancel", "Cancel")),
            (UnsubscribeChoice::Keep, ("workshop.confirm.keep", "Unsubscribe and keep local files")),
        ] {
            bp.workshop.qa_frame(true);
            bp.workshop.qa_page(target.owner, target.app, Some(UNSUBSCRIBE_REVIEW), true);
            let id = choice.focus_id(target);
            bp.focus.current = Some(id);
            let mut out = ctx.run_ui(input(), |ui| {
                bp.focus.begin(ui, None, false);
                let (_, decision) = draw_unsubscribe_confirmation(
                    ui, &mut bp.focus, &theme, true, pos2(10.0, 8.0), 480.0,
                    1.0, target, "", AccessState::Ready, true, true, bp.workshop.qa_frame.as_mut(),
                );
                assert!(decision.is_none());
            });
            textures.finish(&mut out);
            assert_eq!(bp.workshop.qa_focus_codes(&bp.page(), id), Some(expected));
        }

        bp.back(4.0);
        assert_eq!(bp.page(), detail);
        let detail_id = subscription_row(target);
        assert_eq!(bp.focus.current, Some(detail_id));
        assert!(bp.workshop.qa_focus_codes(&bp.page(), detail_id).is_none());
        bp.workshop.qa_frame(true);
        bp.workshop.qa_page(target.owner, target.app, Some(target.item), true);
        let mut out = ctx.run_ui(input(), |ui| {
            bp.focus.begin(ui, None, false);
            let hit = bp.focus.item(ui, detail_id, screen.shrink(12.0), ui.clip_rect(), Place::Page);
            qa_record(bp.workshop.qa_frame.as_mut(), ui, detail_id, QaAction::Unsubscribe, &hit);
        });
        textures.finish(&mut out);
        assert_eq!(bp.workshop.qa_focus_codes(&bp.page(), detail_id), Some(("workshop.unsubscribe", "Unsubscribe")));
        bp.back(5.0);
        assert_eq!(bp.page(), list);
        let list_id = item_row_id(target.owner, target.app, target.item);
        assert_eq!(bp.focus.current, Some(list_id));

        bp.workshop.qa_frame(true);
        bp.workshop.qa_page(target.owner, target.app, None, true);
        let mut out = ctx.run_ui(input(), |ui| {
            bp.focus.begin(ui, None, false);
            let hit = bp.focus.item(ui, list_id, screen.shrink(12.0), ui.clip_rect(), Place::Page);
            qa_record(bp.workshop.qa_frame.as_mut(), ui, list_id, QaAction::Item, &hit);
        });
        textures.finish(&mut out);
        assert_eq!(bp.workshop.qa_focus_codes(&bp.page(), list_id), Some(("workshop.open_item", "Open item")));
        bp.workshop.search_osk_open = true;
        assert!(bp.workshop.qa_focus_codes(&bp.page(), list_id).is_none());
        bp.workshop.search_osk_open = false;
        bp.workshop.qa_frame.as_mut().unwrap().obscured = true; // OSK closed during draw.
        assert!(bp.workshop.qa_focus_codes(&bp.page(), list_id).is_none());
        bp.workshop.qa_frame.as_mut().unwrap().obscured = false;

        bp.back(6.0);
        assert!(bp.workshop.qa_focus_codes(&bp.page(), list_id).is_none());
        bp.workshop.qa_frame(false);
        assert!(bp.workshop.qa_focus_codes(&list, list_id).is_none());
    }

    #[test]
    fn unsubscribe_confirmation_offers_only_remote_state_changes() {
        let target = UnsubscribeTarget { owner:77, app:42, item:7 };
        assert!(matches!(unsubscribe_choice(UnsubscribeChoice::Cancel,target), UnsubscribeDecision::Cancel));
        assert!(matches!(unsubscribe_choice(UnsubscribeChoice::Keep,target),
            UnsubscribeDecision::Send(Command::UnsubscribeWorkshop {app_id:42,file_id:7})));
    }

    #[test]
    fn unsubscribe_back_and_default_cancel_dispatch_nothing() {
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        bp.workshop.fixture_item(&detail());
        let target = UnsubscribeTarget { owner: 41, app: 11, item: 7 };
        let page = Page::Workshop(41, 11, Some(7));
        bp.open(page.clone(), 1.0);
        begin_unsubscribe(&mut bp, target, 2.0);
        assert_eq!(review_target(&bp, 41, 11), Some(target));
        assert_eq!(bp.focus.current, Some(UnsubscribeChoice::Cancel.focus_id(target)));
        // This is the same back edge taken by gamepad B / keyboard Escape.
        bp.focus.current = Some(UnsubscribeChoice::Keep.focus_id(target));
        bp.back(3.0);
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(subscription_row(target)));
        let stale = UnsubscribeDecision::Send(Command::UnsubscribeWorkshopAndDeleteLocal {
            owner: 41, app_id: 11, file_id: 7,
        });
        let mut commands: Vec<_> = finish_unsubscribe(&mut bp, target, stale, 3.0).into_iter().collect();
        begin_unsubscribe(&mut bp, target, 4.0);
        assert_eq!(bp.focus.current, Some(UnsubscribeChoice::Cancel.focus_id(target)));
        commands.extend(finish_unsubscribe(&mut bp, target, UnsubscribeDecision::Cancel, 5.0));
        assert!(commands.is_empty());
        assert_eq!(bp.page(), page);
        assert_eq!(bp.workshop.detail(11, 7).unwrap().subscription(), Some(true));
        assert!(bp.workshop.detail(11, 7).unwrap().pending.is_none());
    }

    impl History {
        /// Register through the real admission path. Never manufacture the
        /// expected ticket by consulting a newer row when delivering a reply.
        fn begin_sync_fixture(&mut self, app: AppId) -> SyncTicket {
            if self.detail_launch_epoch == 0 { self.detail_launch_epoch = 1; }
            let ticket = SyncTicket::manual(self.owner, self.detail_launch_epoch, app,
                Err(SyncBlock::ScanUnknown), Instant::now()).unwrap();
            assert!(self.begin_scoped_sync(ticket.clone()));
            ticket
        }

        fn manual_sync_fixture(&mut self, app: AppId, result: SyncResult) {
            let ticket = self.manual_syncs.get(&app).cloned().unwrap_or_else(|| self.begin_sync_fixture(app));
            self.event(&Event::WorkshopSyncScoped { ticket, result });
        }

        fn fixture_attempt(&mut self, app: AppId, item: u64, subscribe: bool) -> WorkshopMutationTicket {
            self.reset_catalog_for_app(app);
            let target = UnsubscribeTarget { owner: self.owner, app, item };
            let cmd = if subscribe { Command::WorkshopSubscribe {app_id:app,file_id:item} }
                else { Command::UnsubscribeWorkshop {app_id:app,file_id:item} };
            let Some(Command::WorkshopMutation(ticket)) = self.track_command(target, cmd) else { panic!("admission") };
            ticket
        }
        fn fixture_receipt(&mut self, app: AppId, item: u64, subscribe: bool, result: Result<(), String>) {
            let ticket = self.fixture_attempt(app, item, subscribe);
            self.event(&Event::WorkshopMutationResult { ticket, result });
        }
        fn fixture_subscribed_child(&mut self) {
            self.fixture_item(&Event::Hub(Response::Item { language:"english".into(), file_id:8,
                result: Ok(Item {entry:file(8,11), subscribed:true, ..Default::default()}) }));
        }
    }

    #[test]
    fn w40_same_direction_retry_requires_this_attempt_and_owner() {
        let (mut h, _) = tracked_fixture();
        let first = h.fixture_attempt(11,7,false);
        h.event(&Event::WorkshopMutationResult { ticket:first, result:Err("no receipt".into()) });
        let target = UnsubscribeTarget { owner: 41, app: 11, item: 7 };
        assert!(h.track_command(target, Command::UnsubscribeWorkshop { app_id: 11, file_id: 7 }).is_none());
        let unresolved = h.unconfirmed(11, 7).unwrap();
        assert!(h.apply_verified_membership(unresolved, true));
        let retry = h.fixture_attempt(11,7,false);
        assert_ne!(first, retry);
        let other_owner = WorkshopMutationTicket::new(42,11,7,false).unwrap();
        let other_game = WorkshopMutationTicket::new(41,12,7,false).unwrap();
        let opposite = WorkshopMutationTicket::new(41,11,7,true).unwrap();
        for wrong in [first, other_owner, other_game, opposite] {
            for result in [Ok(()), Err("late".into())] {
                h.event(&Event::WorkshopMutationResult {ticket:wrong, result});
                assert_eq!(h.detail(11,7).unwrap().pending, Some(retry));
            }
        }
        h.event(&Event::WorkshopUnsubscribed {file_id:7,result:Ok(())});
        h.event(&Event::WorkshopSync {app_id:11,result:Ok(Default::default())});
        assert_eq!(h.detail(11,7).unwrap().pending, Some(retry));
        assert_eq!(h.detail(11,7).unwrap().subscription(), Some(true));
        h.event(&Event::WorkshopMutationResult {ticket:retry,result:Err("unconfirmed".into())});
        assert_eq!(h.detail(11,7).unwrap().change_error, Some(ChangeError::Unsubscribe));
        assert_eq!(h.detail(11,7).unwrap().subscription(), Some(true));
        h.bind(42);
        h.fixture_item(&detail());
        let next = h.fixture_attempt(11,7,false);
        h.event(&Event::WorkshopMutationResult {ticket:retry,result:Ok(())});
        assert_eq!(h.detail(11,7).unwrap().pending, Some(next));
        h.event(&Event::WorkshopMutationResult {ticket:next,result:Ok(())});
        assert_eq!(h.detail(11,7).unwrap().subscription(), Some(false));
    }

    fn tracked_fixture() -> (History, UnsubscribeTarget) {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        h.reset_catalog_for_app(11);
        h.local_inventory.key = Some((11, PathBuf::from("synthetic-library")));
        h.local_inventory.ready = true;
        h.local_inventory.result = Some(LocalInventory {
            entries: [7, 8].into_iter().collect(), installed: [7, 8].into_iter().collect(), ..Default::default()
        });
        (h, UnsubscribeTarget { owner: 41, app: 11, item: 7 })
    }

    // The recheck scenarios only need a handle to the host; keep BigPicture
    // construction and by-value storage out of their unoptimized test frames.
    #[inline(never)]
    fn m46n_other_receipt_fixture() -> (Box<BigPicture>, UnsubscribeTarget, UnsubscribeTarget, WorkshopMutationTicket) {
        let a = UnsubscribeTarget { owner: 41, app: 11, item: 7 };
        let b = UnsubscribeTarget { item: 8, ..a };
        let mut bp = Box::<BigPicture>::default();
        bp.workshop.bind(a.owner);
        bp.workshop.set_language("english");
        bp.workshop.observe_detail_epoch(a.owner, 3);
        bp.workshop.reset_catalog_for_app(a.app);
        bp.workshop.active_tab = WorkshopTab::Subscribed;
        bp.workshop.fixture_item(&detail());
        let Some(Command::QueryNativeWorkshop { request_id, .. }) =
            bp.workshop.list_query_command(a.app, WorkshopTab::Subscribed, "english", true, false)
        else { panic!("real catalog request") };
        let mut entries = Vec::new();
        for id in [a.item, b.item] {
            let Event::WorkshopResults { items, .. } = search_test_result(request_id, id)
                else { unreachable!() };
            entries.extend(items);
        }
        bp.workshop.event(&Event::WorkshopResults { request_id, total: 2, items: entries });
        let at = bp.workshop.fixture_attempt(a.app, a.item, false);
        bp.open(Page::Workshop(b.owner, b.app, None), 1.0);
        bp.open(Page::Workshop(b.owner, b.app, Some(b.item)), 2.0);
        assert!(bp.workshop.detail(b.app, b.item).is_none());
        assert_eq!(bp.workshop.is_subscribed_in_view(b.app, b.item), Some(true));
        begin_unsubscribe(&mut bp, b, 3.0);
        assert_eq!(review_target(&bp, b.owner, b.app), Some(b));
        assert_eq!(bp.workshop.unsubscribe_review_available(b), Some(true));
        (bp, a, b, at)
    }

    #[test]
    fn m46n_catalog_only_b_review_requires_fresh_exact_detail_after_a_receipt() {
        let (mut bp, a, b, at) = m46n_other_receipt_fixture();
        let now = Instant::now();
        let old_visit = DetailVisit { owner: b.owner, app: b.app, item: b.item, launch_epoch: 3,
            language: "english", page_epoch: bp.page_focus_epoch.wrapping_sub(1), parent: None };
        let old = bp.workshop.start_detail_read(old_visit, now).unwrap();
        bp.workshop.event(&Event::WorkshopMutationResult { ticket: at, result: Ok(()) });
        assert_eq!(bp.workshop.is_subscribed_in_view(a.app, a.item), Some(false));
        assert!(bp.workshop.sub_receipt.needs_initial_load() && bp.workshop.sub_items.is_empty());
        assert_eq!(review_target(&bp, b.owner, b.app), Some(b));
        assert_eq!(bp.workshop.unsubscribe_review_available(b), Some(false));
        assert!(finish_unsubscribe(&mut bp, b, unsubscribe_choice(UnsubscribeChoice::Keep, b), 4.0).is_none());
        assert_eq!(bp.page(), Page::Workshop(b.owner, b.app, Some(UNSUBSCRIBE_REVIEW)));
        let visit = bp.workshop.confirm_unsubscribe.unwrap().visit;
        bp.workshop.align_detail_visit(Some(visit));
        let fresh = bp.workshop.start_detail_read(visit, now).unwrap();
        assert_ne!(old, fresh);
        assert!(bp.workshop.start_detail_read(visit, now).is_none());
        let reply = Item { entry: file(b.item, b.app), subscribed: true, ..Default::default() };
        bp.workshop.event(&Event::Hub(Response::WorkshopItem { ticket: old, result: Ok(reply.clone()) }));
        bp.workshop.poll_detail_read(visit, now);
        assert!(!bp.workshop.complete_unsubscribe_recheck(visit));
        assert_eq!(bp.workshop.unsubscribe_review_available(b), Some(false));
        bp.workshop.event(&Event::WorkshopMutationResult { ticket: at, result: Ok(()) });
        bp.workshop.event(&Event::Hub(Response::WorkshopItem { ticket: fresh, result: Ok(reply) }));
        bp.workshop.poll_detail_read(visit, now);
        assert!(bp.workshop.complete_unsubscribe_recheck(visit));
        assert!(!bp.workshop.complete_unsubscribe_recheck(visit));
        assert_eq!(bp.workshop.unsubscribe_review_available(b), Some(true));
        let Some(Command::WorkshopMutation(bt)) =
            finish_unsubscribe(&mut bp, b, unsubscribe_choice(UnsubscribeChoice::Keep, b), 5.0)
        else { panic!("only refreshed B may be admitted") };
        assert_eq!((bt.owner, bt.app_id, bt.file_id, bt.subscribe), (b.owner, b.app, b.item, false));
        assert_ne!(at, bt);
        assert_eq!(bp.page(), Page::Workshop(b.owner, b.app, Some(b.item)));
        assert_eq!(bp.focus.current, Some(subscription_row(b)));
        assert!(finish_unsubscribe(&mut bp, b, unsubscribe_choice(UnsubscribeChoice::Keep, b), 6.0).is_none());
        assert_eq!(bp.workshop.detail(b.app, b.item).unwrap().pending, Some(bt));
    }

    #[test]
    fn m46n_review_timeout_cancel_and_access_retirement_do_not_admit_keep() {
        for outcome in [WorkshopItemFailure::TimedOut, WorkshopItemFailure::Hidden] {
            let (mut bp, _, b, at) = m46n_other_receipt_fixture();
            bp.workshop.event(&Event::WorkshopMutationResult { ticket: at, result: Ok(()) });
            let visit = bp.workshop.confirm_unsubscribe.unwrap().visit;
            let now = Instant::now();
            bp.workshop.align_detail_visit(Some(visit));
            let fresh = bp.workshop.start_detail_read(visit, now).unwrap();
            bp.workshop.event(&Event::Hub(Response::WorkshopItem { ticket: fresh, result: Err(outcome) }));
            bp.workshop.poll_detail_read(visit, now);
            assert!(!bp.workshop.complete_unsubscribe_recheck(visit));
            assert!(finish_unsubscribe(&mut bp, b, unsubscribe_choice(UnsubscribeChoice::Keep, b), 4.0).is_none());
            assert!(!bp.workshop.subscription_barriers.contains_key(&(b.app, b.item)));
            if outcome == WorkshopItemFailure::TimedOut {
                assert_eq!(bp.workshop.unsubscribe_review_available(b), Some(false));
                let ctx = egui::Context::default();
                let mut ui_textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(540.0, 360.0));
                let keep = UnsubscribeChoice::Keep.focus_id(b);
                let cancel = UnsubscribeChoice::Cancel.focus_id(b);
                bp.focus.current = Some(keep);
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, true);
                    let (_, decision) = draw_unsubscribe_confirmation(ui, &mut bp.focus, &ui::Theme::default(),
                        true, pos2(10.0, 8.0), 480.0, 1.0, b, "", AccessState::Ready, false, true, None);
                    assert!(decision.is_none());
                    assert!(!bp.focus.exists(keep) && bp.focus.exists(cancel));
                    bp.focus.end(&[cancel], cancel);
                });
                ui_textures.finish(&mut output);
                assert!(finish_unsubscribe(&mut bp, b, UnsubscribeDecision::Cancel, 5.0).is_none());
                assert_eq!(bp.page(), Page::Workshop(b.owner, b.app, Some(b.item)));
                assert_eq!(bp.focus.current, Some(subscription_row(b)));
            } else {
                assert!(review_target(&bp, b.owner, b.app).is_none());
                assert!(bp.workshop.confirm_unsubscribe.is_none());
            }
        }
        // A success with no positive membership is not permission.
        let (mut bp, _, b, at) = m46n_other_receipt_fixture();
        bp.workshop.event(&Event::WorkshopMutationResult { ticket: at, result: Ok(()) });
        let visit = bp.workshop.confirm_unsubscribe.unwrap().visit;
        let now = Instant::now();
        let ticket = bp.workshop.start_detail_read(visit, now).unwrap();
        bp.workshop.event(&Event::Hub(Response::WorkshopItem { ticket,
            result: Ok(Item { entry: file(b.item, b.app), subscribed: false, ..Default::default() }) }));
        bp.workshop.poll_detail_read(visit, now);
        assert!(!bp.workshop.complete_unsubscribe_recheck(visit));
        assert_eq!(bp.workshop.unsubscribe_review_available(b), Some(false));
        assert!(finish_unsubscribe(&mut bp, b, unsubscribe_choice(UnsubscribeChoice::Keep, b), 4.0).is_none());
        assert!(finish_unsubscribe(&mut bp, b, UnsubscribeDecision::Cancel, 5.0).is_none());
        let (mut bp, _, b, at) = m46n_other_receipt_fixture();
        bp.workshop.event(&Event::WorkshopMutationResult { ticket: at, result: Ok(()) });
        let old_visit = bp.workshop.confirm_unsubscribe.unwrap().visit;
        bp.back(4.0);
        begin_unsubscribe(&mut bp, b, 5.0);
        assert_ne!(bp.workshop.confirm_unsubscribe.unwrap().visit, old_visit);
        assert!(!bp.workshop.complete_unsubscribe_recheck(old_visit));
        assert_ne!(bp.workshop.unsubscribe_review_available(b), Some(true));
        bp.workshop.event(&Event::Link(client::Link::Offline));
        assert!(bp.workshop.confirm_unsubscribe.is_none());
        assert!(review_target(&bp, b.owner, b.app).is_none());
    }

    #[test]
    fn disconnect_cancels_open_unsubscribe_without_dispatching_a_local_action() {
        let (mut history, target) = tracked_fixture();
        history.confirm_unsubscribe = Some(UnsubscribeReview { target,
            visit: DetailVisit { owner: target.owner, launch_epoch: history.detail_launch_epoch,
                app: target.app, item: target.item, language: history.language, page_epoch: 1, parent: None },
            rechecking: false, recheck_positive: None });
        history.event(&Event::Link(client::Link::Offline));
        assert!(history.confirm_unsubscribe.is_none());
        assert!(history.track_command(target, Command::UnsubscribeWorkshop {
            app_id: target.app, file_id: target.item,
        }).is_none());
        history.event(&Event::Link(client::Link::Online));
        assert!(history.confirm_unsubscribe.is_none());
        assert!(history.detail(target.app, target.item).is_none());
    }

    #[test]
    fn keep_receipt_is_visible_and_resubscribe_retires_old_transfers_immediately() {
        let (mut h, target) = tracked_fixture();
        let keep = || Command::UnsubscribeWorkshop { app_id: 11, file_id: 7 };
        let Command::WorkshopMutation(keep_ticket) = h.track_command(target, keep()).unwrap() else { panic!() };
        assert!(h.track_command(target, keep()).is_none(), "no repeat before receipt");
        assert_eq!(h.detail(11, 7).unwrap().status(), t!("Subscribed"));
        h.event(&Event::WorkshopMutationResult {ticket:keep_ticket,result:Ok(())});
        assert_eq!(h.detail(11, 7).unwrap().summary(), t!("Unsubscribed. Local files were kept."));
        assert_eq!(h.local_inventory.snapshot(11).unwrap().state(7), Some(true));
        h.items.get_mut(&7).unwrap().download = Some(false);
        h.begin_sync_fixture(11);
        let denied = h.fixture_attempt(11,7,true);
        assert_eq!(h.detail(11, 7).unwrap().download, Some(false));
        assert!(h.detail(11, 7).unwrap().kept_files);
        h.event(&Event::WorkshopMutationResult {ticket:denied,result:Err("synthetic denial".into())});
        assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(false));
        assert!(h.detail(11, 7).unwrap().kept_files, "failure preserves the prior known keep-files outcome");
        let unresolved = h.unconfirmed(11, 7).unwrap();
        assert!(h.apply_verified_membership(unresolved, false));
        let retry = h.fixture_attempt(11,7,true);
        h.event(&Event::WorkshopMutationResult {ticket:retry,result:Ok(())});
        assert_eq!(h.detail(11, 7).unwrap().download, None);
        assert!(!h.detail(11, 7).unwrap().kept_files);
        h.event(&Event::WorkshopMutationResult {ticket:retry,result:Err("late duplicate".into())});
        assert!(h.detail(11, 7).unwrap().change_error.is_none());
        let old_sync = || Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![(7, String::new())], failed: vec![],
        }) };
        h.event(&old_sync());
        assert_eq!(h.detail(11, 7).unwrap().download, None);
        assert_eq!(h.detail(11, 7).unwrap().summary(), t!("Subscribed"));
        h.event(&old_sync()); // repeated legacy never owns the new attempt
        assert_eq!(h.detail(11, 7).unwrap().download, None);
        let new = SyncTicket::subscription(41, h.detail_launch_epoch, 11, retry,
            Err(SyncBlock::NoInstall), Instant::now()).unwrap();
        h.event(&Event::WorkshopSyncStarted { ticket: new.clone() });
        h.event(&Event::WorkshopSyncScoped { ticket: new, result: Ok(client::workshop::Report {
            downloaded: vec![(7, String::new())], failed: vec![],
        }) });
        assert_eq!(h.detail(11, 7).unwrap().download, Some(true));
    }

    #[test]
    fn w52_scoped_auto_and_manual_receipts_do_not_claim_each_other() {
        let (mut h, target) = tracked_fixture();
        let manual = h.begin_sync_fixture(11);
        let keep = h.fixture_attempt(11, 7, false);
        h.event(&Event::WorkshopMutationResult { ticket: keep, result: Ok(()) });
        let parent = h.fixture_attempt(11, 7, true);
        h.event(&Event::WorkshopMutationResult { ticket: parent, result: Ok(()) });
        let auto = SyncTicket::subscription(target.owner, h.detail_launch_epoch, 11, parent,
            Err(SyncBlock::NoInstall), Instant::now()).unwrap();
        // A guessed terminal before its own start cannot claim the row.
        h.event(&Event::WorkshopSyncScoped { ticket: auto.clone(), result: Err(SyncBlock::NoInstall) });
        assert!(h.detail(11, 7).unwrap().auto_notice.is_none());
        h.event(&Event::WorkshopSyncStarted { ticket: auto.clone() });
        h.event(&Event::WorkshopSyncScoped { ticket: auto.clone(), result: Err(SyncBlock::NoInstall) });
        assert!(h.manual_syncs.get(&11).unwrap().same_attempt(&manual));
        assert_eq!(h.detail(11, 7).unwrap().auto_notice, Some(SyncFailure::Blocked(SyncBlock::NoInstall)));
        assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(true));
        let before = h.detail(11, 7).unwrap().download;
        h.event(&Event::WorkshopSyncScoped { ticket: manual, result: Ok(client::workshop::Report {
            downloaded: vec![(7, String::new())], failed: vec![],
        }) });
        assert_eq!(h.detail(11, 7).unwrap().download, before);
        assert_eq!(h.detail(11, 7).unwrap().auto_notice, Some(SyncFailure::Blocked(SyncBlock::NoInstall)));
        assert_eq!(h.sync_notice(11), None);
        assert!(!h.manual_syncs.contains_key(&11));
        h.event(&Event::WorkshopSyncStarted { ticket: auto.clone() });
        h.event(&Event::WorkshopSyncScoped { ticket: auto, result: Err(SyncBlock::Failed) });
        assert_eq!(h.detail(11, 7).unwrap().auto_notice, Some(SyncFailure::Blocked(SyncBlock::NoInstall)));
    }

    #[test]
    fn w53_m43h_newer_workshop_item_result_retires_only_older_exact_presentation() {
        let report = |id: u64, ok: bool| -> SyncResult {
            Ok(client::workshop::Report {
                downloaded: if ok { vec![(id, String::new())] } else { vec![] },
                failed: if ok { vec![] } else { vec![(id, String::new(), "synthetic".into())] },
            })
        };
        for (new_ok, old_finished_first) in [(true, false), (false, false), (true, true), (false, true)] {
            let (mut h, target) = tracked_fixture();
            // The automatic ticket is issued before the manual fixture supplies an epoch.
            h.event(&Event::LaunchEpoch { owner: target.owner, epoch: 1 });
            let keep = h.fixture_attempt(11, 7, false);
            h.event(&Event::WorkshopMutationResult { ticket: keep, result: Ok(()) });
            let parent = h.fixture_attempt(11, 7, true);
            h.event(&Event::WorkshopMutationResult { ticket: parent, result: Ok(()) });
            let older = SyncTicket::subscription(target.owner, h.detail_launch_epoch, 11, parent,
                Err(SyncBlock::ScanUnknown), Instant::now()).unwrap();
            h.event(&Event::WorkshopSyncStarted { ticket: older.clone() });

            let other = h.begin_sync_fixture(11);
            h.event(&Event::WorkshopSyncScoped { ticket: other, result: report(8, true) });
            assert!(h.items.get(&7).unwrap().auto_pending.as_ref().unwrap().same_attempt(&older),
                "a manual result for a different item must not retire this automatic presentation");
            let wrong_login = SyncTicket::manual(target.owner, h.detail_launch_epoch + 1, 11,
                Err(SyncBlock::ScanUnknown), Instant::now()).unwrap();
            h.event(&Event::WorkshopSyncScoped { ticket: wrong_login, result: report(7, new_ok) });
            assert!(h.items.get(&7).unwrap().auto_pending.is_some());

            let manual = h.begin_sync_fixture(11);
            assert!(manual.attempt() > older.attempt());
            let old_terminal = || Event::WorkshopSyncScoped { ticket: older.clone(),
                result: report(7, !new_ok) };
            if old_finished_first { h.event(&old_terminal()); }
            h.event(&Event::WorkshopSyncScoped { ticket: manual, result: report(7, new_ok) });
            assert_eq!(h.detail(11, 7).unwrap().download, Some(new_ok));
            assert!(h.detail(11, 7).unwrap().auto_notice.is_none());
            assert!(h.items.get(&7).unwrap().auto_pending.is_none());
            h.event(&Event::WorkshopSyncStarted { ticket: older.clone() });
            h.event(&old_terminal());
            h.event(&Event::WorkshopSyncScoped { ticket: older, result: Err(SyncBlock::Failed) });
            assert_eq!(h.detail(11, 7).unwrap().download, Some(new_ok));
            assert!(h.detail(11, 7).unwrap().auto_notice.is_none());
            assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(true));
            assert_eq!(h.detail(11, 8).unwrap().download, Some(true));
        }
    }

    #[test]
    fn w52_resubscribe_failure_keeps_prior_manual_receipt_retired_per_row() {
        let (mut h, _) = tracked_fixture();
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(),
            file_id: 9,
            result: Ok(Item { entry: file(9, 11), subscribed: false, ..Default::default() }),
        }));
        assert_eq!(h.detail(11, 9).unwrap().subscription(), None);
        let old = h.begin_sync_fixture(11);
        let requested = h.fixture_attempt(11, 9, true);
        h.event(&Event::WorkshopMutationResult { ticket: requested, result: Err("synthetic".into()) });
        let report = || client::workshop::Report {
            downloaded: vec![(9, String::new()), (7, String::new())],
            failed: vec![],
        };
        h.event(&Event::WorkshopSyncScoped { ticket: old, result: Ok(report()) });
        assert_eq!(h.detail(11, 9).unwrap().subscription(), None);
        assert_eq!(h.detail(11, 9).unwrap().download, None);
        assert_eq!(h.detail(11, 7).unwrap().download, Some(true));
        assert!(h.detail(11, 9).unwrap().change_error.is_some());
        let fresh = h.begin_sync_fixture(11);
        h.event(&Event::WorkshopSyncScoped { ticket: fresh, result: Ok(report()) });
        assert_eq!(h.detail(11, 9).unwrap().download, Some(true));
        assert_eq!(h.detail(11, 9).unwrap().subscription(), None);
    }

    #[test]
    fn w52_manual_sync_timeout_retries_without_adopting_late_or_old_epoch_results() {
        let (mut h, _) = tracked_fixture();
        let old = h.begin_sync_fixture(11);
        h.scoped_sync_finished(&old, &Ok(Default::default()), Instant::now() + Duration::from_secs(301));
        assert_eq!(h.sync_notice(11), Some(t!("Workshop sync result is not confirmed.")));
        let retry = h.begin_sync_fixture(11);
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(Default::default()) });
        h.event(&Event::WorkshopSyncScoped { ticket: old, result: Err(SyncBlock::Failed) });
        assert!(h.manual_syncs.get(&11).unwrap().same_attempt(&retry));
        h.observe_detail_epoch(41, 2);
        let resumed = h.begin_sync_fixture(11);
        h.event(&Event::WorkshopSyncScoped { ticket: retry, result: Ok(Default::default()) });
        assert!(h.manual_syncs.get(&11).unwrap().same_attempt(&resumed));
        h.event(&Event::WorkshopSyncScoped { ticket: resumed, result: Err(SyncBlock::Ambiguous) });
        assert_eq!(h.sync_notice(11), Some(t!("Workshop sync skipped: more than one installed copy.")));
    }

    #[test]
    fn w40_prior_game_mutation_does_not_clear_current_game_query_and_sync() {
        let (mut h, target) = tracked_fixture();
        let ticket = h.fixture_attempt(11,7,false);
        h.begin_sync_fixture(11);
        h.reset_catalog_for_app(12);
        h.begin_sync_fixture(12);
        let request = h.build_query_command(12, WorkshopTab::Subscribed, "english").unwrap();
        let Command::QueryNativeWorkshop { request_id, .. } = request else { panic!() };
        assert!(h.sub_receipt.loading());
        h.event(&Event::WorkshopMutationResult {ticket,result:Ok(())});
        assert!(h.sub_receipt.loading());
        assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(false));
        assert!(h.track_command(target, Command::WorkshopSubscribe { app_id: 11, file_id: 7 }).is_none());
        h.event(&Event::WorkshopSync { app_id: 11, result: Err("synthetic".into()) });
        assert!(h.manual_syncs.contains_key(&11), "legacy did not finish the manual request");
        h.manual_sync_fixture(11, Err(SyncBlock::Failed));
        assert!(!h.manual_syncs.contains_key(&11));
        assert!(h.manual_syncs.contains_key(&12));
        h.manual_sync_fixture(11, Ok(client::workshop::Report {
            downloaded: vec![(9, "unpublished title".into())],
            failed: vec![(8, "private title".into(), "private error".into())],
        }));
        assert_eq!(h.sync_notice(11), Some(t!("Some Workshop items failed to sync.")));
        assert_eq!(h.sync_notice(12), None, "another game's partial completion is not visible");
        assert!(h.manual_syncs.contains_key(&12));
        assert!(h.sub_receipt.loading());
        h.manual_sync_fixture(12, Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(91, "hidden title".into(), "hidden error".into())],
        }));
        assert!(!h.manual_syncs.contains_key(&12));
        assert_eq!(h.sync_notice(12), Some(t!("Workshop sync did not complete.")));
        h.manual_sync_fixture(11, Ok(client::workshop::Report::default()));
        assert_eq!(h.sync_notice(11), None);
        assert_eq!(h.sync_notice(12), Some(t!("Workshop sync did not complete.")),
            "another game's clean completion cannot clear this notice");
        h.event(&search_test_result(request_id, 81));
        assert_eq!(h.sub_receipt.shown_page(), Some(1));
        assert_eq!(h.sub_items[0].id, 81);
    }

    #[test]
    fn w40_catalog_shrinking_last_page_requeries_surviving_page() {
        let (mut h, _) = tracked_fixture();
        // Production binds the language before navigating pages. The first
        // locale bind clears page numbers, so setting page 3 before it never
        // actually sent an out-of-range request.
        h.set_language("english");
        let tab = WorkshopTab::Subscribed;
        let total = CATALOG_PAGE_SIZE * 3;
        let result = |request_id, total, id| {
            let Event::WorkshopResults { items, .. } = search_test_result(request_id, id)
                else { unreachable!() };
            Event::WorkshopResults { request_id, total, items }
        };
        let first = h.list_query_command(11, tab, "english", true, false).unwrap();
        let Command::QueryNativeWorkshop { request_id: first_id, page: 1, .. } = first
            else { panic!("initial page") };
        h.event(&result(first_id, total, 71));
        assert_eq!(h.sub_receipt.shown_page(), Some(1));
        assert_eq!(catalog_page_count(h.sub_total), 3);

        h.sub_page = 3;
        let request = h.build_query_command(11, tab, "english").unwrap();
        let Command::QueryNativeWorkshop { request_id: last_id, page: 3, .. } = request
            else { panic!("must query the real last page") };
        h.event(&result(last_id, total, 91));
        assert_eq!(h.sub_receipt.shown_page(), Some(3));
        assert_eq!(h.sub_items[0].id, 91);
        let anchor = ListAnchor { owner: 41, app: 11, item: 91, neighbor: None };
        h.catalog_return = Some((tab, 3, anchor));

        let request = h.list_query_command(11, tab, "english", true, true).unwrap();
        let Command::QueryNativeWorkshop { request_id, page: 3, .. } = request
            else { panic!("refresh must keep the last page") };
        assert!(request_id > last_id);
        h.event(&Event::WorkshopResults { request_id, total: 1, items: vec![] });
        assert_eq!(h.sub_page, 1);
        assert!(h.sub_receipt.needs_initial_load());
        assert!(h.sub_receipt.shown_page().is_none());
        assert!(h.sub_items.is_empty());
        assert_eq!(h.catalog_return, Some((tab, 1, anchor)));
        assert!(h.list_query_command(11, tab, "english", false, false).is_none());
        let next = h.list_query_command(11, tab, "english", true, false).unwrap();
        assert!(matches!(next, Command::QueryNativeWorkshop { page: 1, .. }));
        let Command::QueryNativeWorkshop { request_id: next_id, app_id: 11, language, query_type, .. } = next
            else { panic!("same game surviving page") };
        assert_eq!(language, "english");
        assert_eq!(query_type, client::workshop::WORKSHOP_QUERY_SUBSCRIBED);
        assert!(next_id > request_id);
        assert!(h.list_query_command(11, tab, "english", true, false).is_none());
        // Old last-page outcomes must neither populate rows nor retire the
        // current surviving-page request, even under the same owner/language.
        h.event(&result(last_id, total, 999));
        h.event(&Event::WorkshopQueryFailed { request_id, error: "late".into() });
        assert!(h.sub_receipt.loading());
        assert!(h.sub_receipt.shown_page().is_none());
        assert!(h.sub_items.is_empty());
        h.event(&result(next_id, 1, 71));
        assert_eq!(h.sub_receipt.shown_page(), Some(1));
        assert_eq!(h.sub_total, 1);
        assert_eq!(h.sub_items[0].id, 71);
        assert!(!h.sub_receipt.loading());
        assert!(!h.sub_receipt.needs_initial_load());
    }

    #[test]
    fn w40_subscription_action_requires_current_scope_and_direction() {
        let (mut h, target) = tracked_fixture();
        assert!(h.track_command(target, Command::WorkshopSubscribe { app_id: 11, file_id: 7 }).is_none());
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 50.0));
        let scope = SubscriptionScope { target, launch_epoch: 3, page_epoch: 9,
            subscription: Some(true), bounds: rect, clip: rect };
        let mut g = SubscriptionActivation::default();
        assert!(!g.observe(1, Some(scope), true, true, false, &[]));
        assert!(g.observe(2, Some(scope), true, true, false, &[]));
        let replacement = SubscriptionScope { subscription: Some(false), ..scope };
        assert!(!g.observe(3, Some(replacement), true, true, false, &[]));
        assert!(!g.observe(4, None, true, true, false, &[]));
        assert!(!g.observe(5, Some(replacement), true, true, false, &[]));
        assert!(g.observe(6, Some(replacement), true, true, false, &[]));
    }

    #[test]
    fn opposite_receipts_do_not_consume_pending_keep_and_duplicate_ack_preserves_evidence() {
        let (mut h, _) = tracked_fixture();
        let ticket = h.fixture_attempt(11,7,false);
        for result in [Ok(()), Err("late subscribe failure".into())] {
            h.event(&Event::WorkshopSubscribed { file_id: 7, result });
            let row = h.detail(11, 7).unwrap();
            assert_eq!(row.pending, Some(ticket));
            assert!(row.change_error.is_none());
            assert_eq!(row.subscription(), Some(true));
        }
        for _ in 0..2 {
            h.event(&Event::WorkshopMutationResult {ticket,result:Ok(())});
            assert!(h.detail(11, 7).unwrap().kept_files);
            assert_eq!(h.local_inventory.snapshot(11).unwrap().state(7), Some(true));
        }
    }

    #[test]
    fn m29g_detail_workshop_entry_shares_viewer_epoch_and_readonly_history_gate() {
        let mut h = History::default();
        h.bind(41);
        h.observe_detail_epoch(41, 3);
        let entry = |h: &History, viewer, session, epoch, app, link, catalog|
            h.detail_entry(false, false, viewer, session, epoch, app, &link, catalog);
        assert_eq!(entry(&h, Some(41), 41, 3, 11, client::Link::Online, true), Some((41, false)));
        assert_eq!(entry(&h, Some(41), 41, 3, 11, client::Link::Offline, true), None);
        assert_eq!(entry(&h, None, 41, 3, 11, client::Link::Online, true), None);
        assert_eq!(entry(&h, Some(42), 42, 3, 11, client::Link::Online, true), None);
        assert_eq!(entry(&h, Some(41), 42, 3, 11, client::Link::Online, true), None);
        assert_eq!(entry(&h, Some(41), 41, 4, 11, client::Link::Online, true), None);
        assert!(h.detail_entry(true, false, Some(41), 41, 3, 11, &client::Link::Online, true).is_none());
        assert!(h.detail_entry(false, true, Some(41), 41, 3, 11, &client::Link::Online, true).is_none());
        h.fixture_item(&detail());
        h.event(&Event::Link(client::Link::Offline));
        assert_eq!(entry(&h, Some(41), 41, 3, 11, client::Link::Offline, false), Some((41, true)));
        assert_eq!(entry(&h, Some(41), 41, 3, 12, client::Link::Offline, true), None);
        assert_eq!(entry(&h, Some(41), 41, 3, 11, client::Link::Online, true), None);
        assert_eq!(entry(&h, Some(41), 41, 3, 11,
            client::Link::Reconnecting { attempt: 2, retry_in: 5 }, true), None);
        h.show_cached_entry(11);
        assert_eq!(h.active_tab, WorkshopTab::History);
        h.event(&Event::LoggedIn { steam_id: 41, account: "synthetic".into() });
        h.observe_detail_epoch(41, 4);
        assert_eq!(entry(&h, Some(41), 41, 4, 11, client::Link::Offline, false), None);
    }

    #[test]
    fn disconnected_workshop_refuses_late_changes_and_never_reuses_catalog_request_ids() {
        let (mut h, target) = tracked_fixture();
        let req = h.allocate_req();
        h.event(&Event::Link(client::Link::Offline));
        assert!(h.track_command(target, Command::UnsubscribeWorkshop {app_id: 11, file_id: 7}).is_none());
        h.event(&Event::WorkshopUnsubscribed {file_id: 7, result: Ok(())});
        h.event(&Event::WorkshopSync {app_id: 11, result: Err("stale".into())});
        assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(true));
        assert!(h.sync_failures.get(&11).is_none());
        h.event(&Event::Link(client::Link::Online));
        assert!(h.allocate_req() > req);
        assert!(h.track_command(target, Command::UnsubscribeWorkshopAndDeleteLocal {
            owner: 41, app_id: 11, file_id: 7,
        }).is_none());
    }

    #[test]
    fn cyclic_dependencies_are_unique_bounded_and_return_to_each_exact_parent_row() {
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        for (parent, children) in [(7, vec![7, 8, 8]), (8, vec![7, 9]), (9, vec![7, 8, 10, 10])] {
            bp.workshop.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: parent,
                result: Ok(Item { entry: file(parent, 11), required: children.into_iter().map(|id| file(id, 11)).collect(),
                    ..Default::default() })
            }));
        }
        let link = |parent, child| DependencyLink { app: 11, parent, child };
        bp.open(Page::Workshop(41, 11, Some(7)), 1.0);
        assert!(open_dependency(&mut bp, link(7, 8), 2.0));
        assert!(open_dependency(&mut bp, link(8, 9), 3.0));
        let depth = bp.stack.len();
        for old in [7, 8, 9] { assert!(!open_dependency(&mut bp, link(9, old), 3.0)); }
        assert_eq!(bp.stack.len(), depth);
        assert_eq!(bp.workshop.visible_dependencies(11, 9).map(|(id, _)| id).collect::<Vec<_>>(), vec![10]);
        assert_eq!(bp.workshop.missing_dependency_count(11, 9), (0, 1));
        bp.workshop.local_inventory.key = Some((11, PathBuf::from("fixture")));
        bp.workshop.local_inventory.result = Some(LocalInventory::default());
        assert_eq!(bp.workshop.missing_dependency_count(11, 9), (1, 0));
        for (parent, child) in [(8, 9), (7, 8)] {
            bp.back(4.0);
            assert_eq!(bp.page(), Page::Workshop(41, 11, Some(parent)));
            assert_eq!(bp.focus.current, Some(dependency_row_id(41, link(parent, child))));
        }
        // Maximum depth also bounds a hostile chain of entirely distinct IDs.
        bp.stack = (1..=MAX_DEPENDENCY_DEPTH as u64).map(|id| Page::Workshop(41, 11, Some(id))).collect();
        let last = MAX_DEPENDENCY_DEPTH as u64;
        let row = bp.workshop.items.get_or_default(last);
        row.app = 11;
        row.related = vec![(last + 1, String::new())];
        assert!(!open_dependency(&mut bp, link(last, last + 1), 5.0));
        assert_eq!(bp.stack.len(), MAX_DEPENDENCY_DEPTH);
    }

    fn file(id: u64, app_id: AppId) -> FileEntry {
        FileEntry { id, app_id, title: format!("项目 {id}"), ..Default::default() }
    }

    impl History {
        fn fixture_item(&mut self, event: &Event) {
            if let Event::Hub(Response::Item { file_id, language, result: Ok(item) }) = event
                && self.owner != 0 && !self.disconnected
                && (self.language.is_empty() || language == self.language)
            {
                // Legacy synthetic reads do not carry a native issue order;
                // they cannot overturn later confirmed mutations.
                let _ = self.apply_detail_item(item.entry.app_id, *file_id, item, 0);
            }
        }
    }

    fn detail() -> Event {
        Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 11), subscribed: true,
            required: vec![file(7,11), file(0,11), file(8,11), file(8,11), file(9,12)],
            ..Default::default()
        }) })
    }

    fn detail_visit(item: u64) -> DetailVisit {
        DetailVisit {
            owner: 41, launch_epoch: 3, app: 11, item, language: "english",
            page_epoch: 10, parent: Some(7),
        }
    }

    #[test]
    fn w52_workshop_favorite_receipt_is_visit_bound_and_not_subscription() {
        let visit = detail_visit(77);
        let mut state = FavoriteVisit::default();
        let now = Instant::now();
        state.align(Some(visit));
        let (tx, rx) = tokio::sync::oneshot::channel();
        state.pending = Some((now + Duration::from_secs(1), rx));
        state.status = FavoriteStatus::Pending(FavoriteOp::Read);
        assert!(state.poll(visit, now));
        tx.send(Ok(false)).unwrap();
        assert!(!state.poll(visit, now));
        assert_eq!(state.status, FavoriteStatus::Ready(false));
        let set = FavoriteOp::Set { expected: false, desired: true };
        assert!(matches!(state.start(visit, set, now), Some(Command::WorkshopFavorite(_))));
        assert_eq!(state.status, FavoriteStatus::Pending(set));
        assert!(state.start(visit, set, now).is_none());
        assert_eq!(state.readout().1, None);

        // A late old reply is dropped on same-account relogin, game change,
        // item or page visit change, and a later action uses a new receiver.
        for replacement in [
            DetailVisit { launch_epoch: visit.launch_epoch + 1, ..visit },
            DetailVisit { app: visit.app + 1, ..visit },
            DetailVisit { item: visit.item + 1, ..visit },
            DetailVisit { page_epoch: visit.page_epoch + 1, ..visit },
            DetailVisit { owner: visit.owner + 1, ..visit },
        ] {
            state.align(Some(visit));
            let (tx, rx) = tokio::sync::oneshot::channel();
            state.pending = Some((now + Duration::from_secs(1), rx));
            state.status = FavoriteStatus::Pending(set);
            state.align(Some(replacement));
            assert!(tx.send(Ok(true)).is_err());
            assert_eq!(state.status, FavoriteStatus::Unknown);
            assert!(!state.poll(visit, now));
        }
        state.align(Some(visit));
        for reply in [Err(FavoriteFailure::Unconfirmed), Ok(false)] {
            let (tx, rx) = tokio::sync::oneshot::channel();
            state.pending = Some((now + Duration::from_secs(1), rx));
            state.status = FavoriteStatus::Pending(set);
            tx.send(reply).unwrap();
            state.poll(visit, now);
            assert_eq!(state.status, FavoriteStatus::Failed(set));
            assert_eq!(state.readout().1, Some(FavoriteOp::Read));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        state.pending = Some((now + Duration::from_secs(1), rx));
        state.status = FavoriteStatus::Pending(set);
        tx.send(Ok(true)).unwrap();
        state.poll(visit, now);
        assert_eq!(state.status, FavoriteStatus::Ready(true));
        state.align(None);
        assert_eq!(state.status, FavoriteStatus::Unknown);
    }

    #[test]
    fn w52_workshop_vote_ui_waits_for_distinct_confirmation_and_allows_only_read_retry() {
        let key = VoteVisitKey { visit: detail_visit(8), detail_attempt: 31 };
        let now = Instant::now();
        let mut bp = BigPicture::default();
        let focused = vote_button_id(key.visit, 0);
        bp.focus.current = Some(focused);
        let state = &mut bp.workshop.personal_vote;
        state.align(Some(key));
        let (tx, rx) = tokio::sync::oneshot::channel();
        state.pending = Some((now + Duration::from_secs(1), rx));
        state.status = VoteStatus::Pending(VoteOp::Read);
        assert!(state.poll(key, now));
        assert!(!state.review(key, VoteDirection::Up));
        tx.send(Ok(UserVote::NotVoted)).unwrap();
        assert!(!state.poll(key, now));
        assert_eq!(bp.focus.current, Some(focused));
        let review = VoteReview { expected: UserVote::NotVoted, direction: VoteDirection::Up };
        assert!(state.confirm(key, review, now).is_none(), "intent alone must not send");
        assert!(state.review(key, VoteDirection::Up));
        assert!(state.pending.is_none(), "review is still read-only");
        assert!(state.confirm(VoteVisitKey { detail_attempt: 32, ..key }, review, now).is_none());
        assert!(matches!(state.confirm(key, review, now), Some(Command::WorkshopVote(_))));
        assert!(state.confirm(key, review, now).is_none());
        assert!(state.public_may_have_changed);
        assert_eq!(state.status, VoteStatus::Pending(VoteOp::Confirm {
            expected: review.expected, direction: review.direction,
        }));

        let (tx, rx) = tokio::sync::oneshot::channel();
        state.pending = Some((now + Duration::from_secs(1), rx));
        tx.send(Err(VoteFailure::Unconfirmed)).unwrap();
        assert!(!state.poll(key, now));
        assert!(!state.review(key, VoteDirection::Up));
        assert!(matches!(state.read(key, now), Some(Command::WorkshopVote(_))));
        assert_eq!(state.status, VoteStatus::Pending(VoteOp::Read));
    }

    #[test]
    fn w52_workshop_vote_ui_retires_receipt_and_gesture_on_exact_visit_change() {
        let key = VoteVisitKey { visit: detail_visit(8), detail_attempt: 31 };
        let now = Instant::now();
        let mut state = PersonalVoteVisit::default();
        let bounds = Rect::from_min_size(pos2(20.0, 20.0), vec2(150.0, 50.0));
        let review = VoteReview { expected: UserVote::NotVoted, direction: VoteDirection::Down };
        let gesture = VoteGesture { key, action: VoteAction::Confirm(review), bounds, clip: bounds };
        for next in [
            None, // offline or exited
            Some(VoteVisitKey { detail_attempt: 32, ..key }),
            Some(VoteVisitKey { visit: DetailVisit { app: 12, ..key.visit }, ..key }),
            Some(VoteVisitKey { visit: DetailVisit { item: 9, ..key.visit }, ..key }),
            Some(VoteVisitKey { visit: DetailVisit { page_epoch: 11, ..key.visit }, ..key }),
            Some(VoteVisitKey { visit: DetailVisit { launch_epoch: 4, ..key.visit }, ..key }),
        ] {
            state.align(Some(key));
            let (tx, rx) = tokio::sync::oneshot::channel();
            state.pending = Some((now + Duration::from_secs(1), rx));
            state.status = VoteStatus::Pending(VoteOp::Read);
            assert!(!state.activation[1].observe(1, Some(gesture), false, false, false, &[]));
            state.align(next);
            assert!(tx.send(Ok(UserVote::Voted(VoteDirection::Down))).is_err());
            assert!(!state.poll(key, now));
            assert_eq!(state.status, VoteStatus::Unknown);
            assert!(!state.activation[1].observe(2, next.map(|key| VoteGesture { key, ..gesture }),
                true, true, false, &[]), "an old press cannot confirm on the new visit");
        }
    }

    fn detail_history(visit: DetailVisit) -> History {
        let mut h = History::default();
        h.bind(visit.owner);
        h.set_language(visit.language);
        h.observe_detail_epoch(visit.owner, visit.launch_epoch);
        h
    }

    fn w34_dependency_row_scope() -> DependencyRowScope {
        DependencyRowScope {
            owner: 41,
            launch_epoch: 3,
            page_epoch: 10,
            link: DependencyLink { app: 11, parent: 7, child: 8 },
            bounds: Rect::from_min_max(pos2(10.0, 48.0), pos2(290.0, 90.0)),
            clip: Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 100.0)),
        }
    }

    #[test]
    fn w34_workshop_dependency_cta_clipped_press_reveals_without_replaying() {
        let mut gate = DependencyActivation::default();
        let scope = w34_dependency_row_scope();
        gate.begin(1, true);
        assert_eq!(gate.observe(scope, false, true, true, false, &[]), (DependencyIntent::Reveal, false));
        gate.begin(2, true);
        // First fully revealed frame: the old press, or a new simultaneous
        // edge during settle, cannot enter a row drawn at unstable geometry.
        assert_eq!(gate.observe(scope, true, true, true, false, &[]), (DependencyIntent::Ignore, false));
        gate.begin(3, true);
        assert_eq!(gate.observe(scope, true, true, false, false, &[]), (DependencyIntent::Ignore, true));
        gate.begin(4, true);
        assert_eq!(gate.observe(scope, true, true, true, false, &[]), (DependencyIntent::Open, true));
        assert_eq!(gate.observe(scope, true, true, true, false, &[]), (DependencyIntent::Ignore, false));
        gate.begin(6, true);
        assert_eq!(gate.observe(scope, true, true, true, false, &[]), (DependencyIntent::Ignore, false));
        gate.begin(7, false);
        assert_eq!(gate.observe(scope, true, true, true, false, &[]), (DependencyIntent::Ignore, false));
    }

    #[test]
    fn w34_workshop_dependency_cta_requires_fresh_same_contact_in_stable_scope() {
        let mut gate = DependencyActivation::default();
        let scope = w34_dependency_row_scope();
        let down = |id| egui::Event::Touch {
            device_id: egui::TouchDeviceId(3), id: egui::TouchId(id), phase: egui::TouchPhase::Start,
            pos: scope.bounds.center(), force: None,
        };
        let up = |id| egui::Event::Touch {
            device_id: egui::TouchDeviceId(3), id: egui::TouchId(id), phase: egui::TouchPhase::End,
            pos: scope.bounds.center(), force: None,
        };
        gate.begin(1, true);
        gate.observe(scope, false, false, false, false, &[down(1)]);
        gate.begin(2, true);
        assert_eq!(gate.observe(scope, true, true, false, true, &[up(1)]), (DependencyIntent::Ignore, false));
        gate.begin(3, true);
        gate.observe(scope, true, false, false, false, &[down(2)]);
        gate.begin(4, true);
        assert_eq!(gate.observe(scope, true, true, false, true, &[up(3)]), (DependencyIntent::Ignore, true));
        gate.begin(5, true);
        gate.observe(scope, true, false, false, false, &[down(4)]);
        gate.begin(6, true);
        assert_eq!(gate.observe(scope, true, true, false, true, &[up(4)]), (DependencyIntent::Open, true));
        gate.begin(7, true);
        gate.observe(scope, true, false, false, false, &[down(5)]);
        gate.begin(8, true);
        let other_visit = DependencyRowScope { page_epoch: scope.page_epoch + 1, ..scope };
        assert_eq!(gate.observe(other_visit, true, true, false, true, &[up(5)]), (DependencyIntent::Ignore, false));
    }

    #[test]
    fn w34_workshop_dependency_cta_needs_actual_full_interact_rect() {
        let scope = w34_dependency_row_scope();
        let ctx = egui::Context::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(scope.clip), ..Default::default() }, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.set_clip_rect(scope.clip);
                let hit = focus.item(ui, Id::new("w34-fixture-full"), scope.bounds, scope.clip, Place::Page);
                assert!(dependency_full_response(scope, &hit));
                let clip = Rect::from_min_max(scope.clip.min, pos2(scope.clip.right(), 70.0));
                ui.set_clip_rect(clip);
                let hit = focus.item(ui, Id::new("w34-fixture-clipped"), scope.bounds, clip, Place::Page);
                assert!(hit.response.is_some());
                assert!(!dependency_full_response(DependencyRowScope { clip, ..scope }, &hit));
            });
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    fn w34_apply_signed_dependencies(
        h: &mut History, visit: DetailVisit, required: Vec<FileEntry>, coverage: hub::WorkshopDependencies,
        now: Instant,
    ) {
        // Retry retires the exact attempt without clearing same-generation evidence.
        h.detail_read = None;
        let ticket = h.start_detail_read(visit, now).unwrap();
        let parent = Item {
            entry: file(visit.item, visit.app), subscribed: true, required,
            workshop_dependencies: Some(coverage), ..Default::default()
        };
        h.queue_detail_reply(&ticket, &Ok(parent), now);
        assert!(h.poll_detail_read(visit, now).is_none());
        assert!(matches!(h.detail_read.as_ref().map(|read| &read.state), Some(DetailReadState::Ready)));
        assert_eq!(h.detail_failure(visit), None);
    }

    #[test]
    fn w52_workshop_positive_detail_must_be_issued_after_exact_mutation_settlement() {
        let visit = DetailVisit { parent: None, ..detail_visit(7) };
        let now = Instant::now();
        let positive = Ok(Item { entry: file(7, 11), subscribed: true, ..Default::default() });
        for before in [true, false] {
            let mut h = detail_history(visit);
            h.reset_catalog_for_app(11);
            h.fixture_item(&detail());
            // Both a response already staged at gesture time and a read
            // issued while the mutation is pending must lose to settlement.
            let old = if before {
                let old = h.start_detail_read(visit, now).unwrap();
                h.queue_detail_reply(&old, &positive, now);
                Some(old)
            } else { None };
            let keep = h.fixture_attempt(11, 7, false);
            let old = old.unwrap_or_else(|| h.start_detail_read(visit, now).unwrap());
            h.event(&Event::WorkshopMutationResult { ticket: keep, result: Ok(()) });
            h.queue_detail_reply(&old, &positive, now);
            assert!(h.poll_detail_read(visit, now).is_none());
            assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(false));
            assert!(h.detail(11, 7).unwrap().kept_files);

            // A new same-owner, same-item visit accepts only its own read.
            let fresh_visit = DetailVisit { page_epoch: visit.page_epoch + 1, ..visit };
            h.align_detail_visit(Some(fresh_visit));
            let fresh = h.start_detail_read(fresh_visit, now).unwrap();
            h.queue_detail_reply(&old, &positive, now);
            assert!(h.poll_detail_read(fresh_visit, now).is_some());
            assert_eq!(h.is_subscribed_in_view(11, 7), Some(false));
            h.queue_detail_reply(&fresh, &positive, now);
            assert!(h.poll_detail_read(fresh_visit, now).is_none());
            let row = h.detail(11, 7).unwrap();
            assert_eq!(row.subscription(), Some(true));
            assert_eq!(row.status(), t!("Subscribed"));
            assert!(row.kept_files, "historical Keep receipt is not erased or used as current membership");
            assert!(h.rearm_detail_read(fresh_visit));
            let no_time = h.start_detail_read(fresh_visit, now).unwrap();
            h.queue_detail_reply(&no_time, &Ok(Item { entry: file(7, 11), subscribed: false, ..Default::default() }), now);
            assert!(h.poll_detail_read(fresh_visit, now).is_none());
            assert_eq!(h.is_subscribed_in_view(11, 7), Some(true), "absence of positive detail evidence is not an unsubscribe");
        }
    }

    #[test]
    fn w52_workshop_positive_catalogue_is_exact_and_unrelated_mutation_does_not_erase_evidence() {
        let (mut h, target) = tracked_fixture();
        h.fixture_subscribed_child();
        h.fixture_receipt(11, 7, false, Ok(()));
        h.fixture_receipt(11, 8, false, Ok(()));
        let entry = |id| WorkshopEntry { id, ..Default::default() };
        let issue = |h: &mut History, tab| {
            let Command::QueryNativeWorkshop { request_id, .. } =
                h.build_query_command(11, tab, "english").unwrap() else { panic!("query") };
            request_id
        };
        let reply = |request_id, ids: &[u64]| Event::WorkshopResults {
            request_id, total: ids.len() as u64, items: ids.iter().copied().map(entry).collect(),
        };
        let browse = issue(&mut h, WorkshopTab::Browse);
        h.event(&reply(browse, &[7, 8]));
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(false));
        assert_eq!(h.is_subscribed_in_view(11, 8), Some(false));
        let prior = issue(&mut h, WorkshopTab::Subscribed);
        let in_flight = h.fixture_attempt(11, 7, true);
        h.event(&reply(prior, &[7, 8]));
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(false));
        assert_eq!(h.is_subscribed_in_view(11, 8), Some(true), "unrelated item's fresh positive still counts");
        h.event(&Event::WorkshopMutationResult { ticket: in_flight, result: Err("unconfirmed".into()) });
        assert_eq!(h.is_subscribed_in_view(11, 7), None);
        assert_eq!(h.unconfirmed(11, 7).unwrap().prior.subscription, Some(false));
        let missing = issue(&mut h, WorkshopTab::Subscribed);
        h.event(&reply(missing, &[]));
        assert_eq!(h.is_subscribed_in_view(11, 7), None);
        assert_eq!(h.is_subscribed_in_view(11, 8), Some(true), "one page's omission proves nothing");
        let fresh = issue(&mut h, WorkshopTab::Subscribed);
        h.event(&reply(prior, &[7]));
        assert_eq!(h.is_subscribed_in_view(11, 7), None);
        h.event(&reply(fresh, &[7]));
        assert_eq!(h.is_subscribed_in_view(11, 7), None, "uncertain writes wait for exact membership, not a projected list");
        assert!(h.apply_verified_membership(h.unconfirmed(11, 7).unwrap(), true));
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(true));
        assert_eq!(h.detail(11, 7).unwrap().summary(), t!("Subscribed"));
        assert!(h.track_command(target, Command::WorkshopSubscribe { app_id: 11, file_id: 7 }).is_none());

        let retired = issue(&mut h, WorkshopTab::Subscribed);
        h.bind(42);
        h.reset_catalog_for_app(11);
        let replacement = issue(&mut h, WorkshopTab::Subscribed);
        h.event(&reply(retired, &[7]));
        assert_eq!(h.is_subscribed_in_view(11, 7), None);
        h.event(&reply(replacement, &[8]));
        assert_eq!(h.is_subscribed_in_view(11, 8), Some(true));
    }

    #[test]
    fn w52_workshop_barriers_remain_bounded_without_admitting_retired_or_pending_read() {
        let mut h = History::default();
        h.bind(41);
        let stale = h.allocate_req();
        let pending = WorkshopMutationTicket::new(41, 11, 7, false).unwrap();
        assert!(h.begin_subscription_barrier(pending));
        let during = h.allocate_req();
        for id in 8..(8 + MAX_SUBSCRIPTION_BARRIERS as u64 + 2) {
            let ticket = WorkshopMutationTicket::new(41, 11, id, true).unwrap();
            assert!(h.begin_subscription_barrier(ticket));
            assert!(h.settle_subscription_barrier(ticket));
        }
        assert!(h.subscription_barriers.len() <= MAX_SUBSCRIPTION_BARRIERS);
        assert!(h.subscription_barriers.contains_key(&(11, 7)));
        assert!(!h.subscription_read_fresh(11, 7, during));
        assert!(!h.subscription_read_fresh(11, 8, stale), "evicted settled item cannot admit old reply");
        assert!(h.settle_subscription_barrier(pending));
        assert!(!h.subscription_read_fresh(11, 7, during));
        let fresh = h.allocate_req();
        assert!(h.subscription_read_fresh(11, 7, fresh));
        assert!(h.subscription_read_fresh(11, 8, fresh));
    }

    #[test]
    fn w52_workshop_dependency_coverage_never_calls_visible_subset_complete() {
        let visit = DetailVisit { parent: None, ..detail_visit(7) };
        let now = Instant::now();
        let mut h = detail_history(visit);
        h.fixture_subscribed_child();
        h.local_inventory.key = Some((11, PathBuf::from("synthetic-library")));
        h.local_inventory.ready = true;
        h.local_inventory.result = Some(LocalInventory { installed: [8].into_iter().collect(), ..Default::default() });
        let complete = |order| hub::WorkshopDependencies { order, ..Default::default() };
        w34_apply_signed_dependencies(&mut h, visit, vec![file(8, 11)], complete(vec![8]), now);
        assert_eq!(h.dependency_coverage_in_view(11, 7), DependencyCoverage::Complete);
        assert_eq!(h.missing_dependency_count(11, 7), (0, 0));
        let cases = [
            (vec![file(8, 11), file(9, 11)],
             hub::WorkshopDependencies { hidden: vec![9], ..complete(vec![8, 9]) }),
            (vec![file(8, 11)], complete(vec![8, 0, 7, 99])),
            (vec![file(8, 11), file(10, 12)], complete(vec![8, 10])),
            (vec![file(8, 11)],
             hub::WorkshopDependencies { unresolved: vec![12], ..complete(vec![8, 12]) }),
            (vec![file(8, 11)], complete(std::iter::once(8).chain(100..100 + client::workshop::MAX_DEPENDENCY_ITEMS as u64).collect())),
        ];
        for (required, coverage) in cases {
            w34_apply_signed_dependencies(&mut h, visit, required, coverage, now);
            assert_eq!(h.dependency_coverage_in_view(11, 7), DependencyCoverage::Incomplete);
            let ids: Vec<_> = h.related_rows(11, 7).into_iter().map(|(id, _, _)| id).collect();
            assert_eq!(ids, [8], "visible real item remains usable; hidden/invalid IDs never appear");
            assert_eq!(h.missing_dependency_count(11, 7), (0, 0), "the visible subset is ready, not the full set");
        }
        w34_apply_signed_dependencies(&mut h, visit, vec![file(8, 11)], complete(vec![8]), now);
        h.dependency_path = vec![8, 7];
        assert_eq!(h.dependency_coverage_in_view(11, 7), DependencyCoverage::Incomplete);
        h.dependency_path.clear();
        assert_eq!(h.dependency_coverage_in_view(11, 7), DependencyCoverage::Complete);
        h.hide(11, 8); // later positive redaction removes an already cached child
        assert_eq!(h.dependency_coverage_in_view(11, 7), DependencyCoverage::Incomplete);
        assert!(h.related_rows(11, 7).is_empty());
        w34_apply_signed_dependencies(&mut h, visit, vec![], complete(vec![]), now);
        assert_eq!(h.dependency_coverage_in_view(11, 7), DependencyCoverage::Empty);
    }

    #[test]
    fn w34_workshop_partial_child_read_keeps_parent_ready_and_same_parent_evidence() {
        let visit = DetailVisit { parent: None, ..detail_visit(7) };
        let now = Instant::now();
        let mut h = detail_history(visit);
        let complete = |order| hub::WorkshopDependencies { order, ..Default::default() };
        let partial = |order, unresolved| hub::WorkshopDependencies {
            order, unresolved, incomplete: true, ..Default::default()
        };
        w34_apply_signed_dependencies(&mut h, visit, vec![file(8, 11)], complete(vec![8]), now);
        let ids = |h: &History, app, parent| h.visible_dependencies(app, parent).map(|(id, _)| id).collect::<Vec<_>>();

        // Empty/error from child lookup with two declared IDs has no new
        // authority. The provider fixture tests both replies separately.
        for _ in 0..2 {
            w34_apply_signed_dependencies(&mut h, visit, vec![], partial(vec![8, 9], vec![8, 9]), now);
            assert_eq!(ids(&h, 11, 7), [8]);
            assert_eq!(h.detail(11, 7).unwrap().dependencies, DependencyCoverage::Incomplete);
            assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(true));
        }
        w34_apply_signed_dependencies(&mut h, visit, vec![file(9, 11)], partial(vec![8, 9], vec![8]), now);
        assert_eq!(ids(&h, 11, 7), [8, 9]);

        let other_parent = DetailVisit { item: 6, ..visit };
        w34_apply_signed_dependencies(&mut h, other_parent, vec![], partial(vec![8, 9], vec![8, 9]), now);
        assert!(ids(&h, 11, 6).is_empty());
        let other_app = DetailVisit { app: 12, item: 16, ..visit };
        w34_apply_signed_dependencies(&mut h, other_app, vec![], partial(vec![8, 9], vec![8, 9]), now);
        assert!(ids(&h, 12, 16).is_empty());

        h.catalog_app = 11;
        let cached = WorkshopEntry { id: 8, title: "old title".into(), ..Default::default() };
        h.browse_items.push(cached.clone());
        h.sub_items.push(cached);
        let redacted = hub::WorkshopDependencies { hidden: vec![8], ..partial(vec![8, 9], vec![8, 9]) };
        w34_apply_signed_dependencies(&mut h, visit, vec![file(8, 11)], redacted, now);
        assert_eq!(ids(&h, 11, 7), [9]);
        assert!(h.catalog_entry(11, 8).is_none() && h.browse_items.is_empty() && h.sub_items.is_empty());
        w34_apply_signed_dependencies(&mut h, visit, vec![], partial(vec![8, 9], vec![8, 9]), now);
        assert_eq!(ids(&h, 11, 7), [9]);
        w34_apply_signed_dependencies(&mut h, visit, vec![], complete(vec![]), now);
        assert!(ids(&h, 11, 7).is_empty());
        assert_eq!(h.detail(11, 7).unwrap().dependencies, DependencyCoverage::Empty);

        w34_apply_signed_dependencies(&mut h, visit, vec![file(9, 11)], complete(vec![9]), now);
        h.observe_detail_epoch(visit.owner, visit.launch_epoch + 1);
        let next_epoch = DetailVisit { launch_epoch: visit.launch_epoch + 1, ..visit };
        w34_apply_signed_dependencies(&mut h, next_epoch, vec![], partial(vec![9], vec![9]), now);
        assert!(ids(&h, 11, 7).is_empty());
        h.bind(42);
        h.observe_detail_epoch(42, 1);
        let next_owner = DetailVisit { owner: 42, launch_epoch: 1, ..visit };
        w34_apply_signed_dependencies(&mut h, next_owner, vec![], partial(vec![9], vec![9]), now);
        assert!(ids(&h, 11, 7).is_empty());
    }

    #[test]
    fn w47_workshop_exact_denial_retires_cached_metadata_but_accepts_a_new_exact_read() {
        for reason in [WorkshopItemFailure::Private, WorkshopItemFailure::Missing] {
            let visit = detail_visit(8);
            let now = Instant::now();
            let mut h = detail_history(visit);
            h.reset_catalog_for_app(11);
            h.fixture_item(&detail());
            let mut entry = file(8, 11);
            entry.creator = 99;
            entry.votes_up = 4;
            let item = Item { entry, subscribed: true, description: "Long item evidence".into(), ..Default::default() };
            let ok = Ok(item);
            let first = h.start_detail_read(visit, now).unwrap();
            h.queue_detail_reply(&first, &ok, now);
            assert!(h.poll_detail_read(visit, now).is_none());
            assert!(h.actionable_item(11, 8));
            assert_eq!(h.public_votes(11, 8), Some(CommunityVotes { up: 4, down: 0 }));
            assert_eq!(h.detail(11, 8).unwrap().creator, 99);
            assert!(h.rearm_detail_read(visit));
            let retry = h.start_detail_read(visit, now).unwrap();
            h.queue_detail_reply(&first, &Err(reason), now);
            assert!(h.poll_detail_read(visit, now).is_some(), "old failure must not replace pending current attempt");

            let Some(Command::QueryNativeWorkshop { request_id, .. }) =
                h.build_query_command(11, WorkshopTab::Subscribed, "english") else { panic!("catalog request") };
            let old_entry = WorkshopEntry { id: 8, title: "previously visible".into(), ..Default::default() };
            h.queue_detail_reply(&retry, &Err(reason), now);
            assert!(h.poll_detail_read(visit, now).is_none());
            h.event(&Event::WorkshopResults { request_id, total: 1, items: vec![old_entry] });
            assert_eq!(h.detail_failure(visit), Some(reason));
            assert!(h.detail(11, 8).is_none() && h.catalog_entry(11, 8).is_none());
            assert!(!h.actionable_item(11, 8) && h.is_subscribed_in_view(11, 8).is_none());
            assert!(h.visible_dependencies(11, 7).next().is_none(), "old parent no longer leaks a child title");
            assert_eq!(h.detail(11, 7).unwrap().dependencies, DependencyCoverage::Incomplete);
            assert!(h.rearm_detail_read(visit));
            let current = h.start_detail_read(visit, now).unwrap();
            h.queue_detail_reply(&retry, &ok, now);
            assert!(h.poll_detail_read(visit, now).is_some(), "stale success must not clear the denial");
            assert!(h.detail(11, 8).is_none());
            h.queue_detail_reply(&current, &ok, now);
            assert!(h.poll_detail_read(visit, now).is_none());
            assert!(h.actionable_item(11, 8));
        }
    }

    #[test]
    fn w52_workshop_community_votes_show_small_counts_and_follow_exact_detail() {
        let visit = detail_visit(8);
        let now = Instant::now();
        let mut h = detail_history(visit);
        h.reset_catalog_for_app(visit.app);
        h.browse_items.push(WorkshopEntry { id: visit.item, votes_up: 1, ..Default::default() });
        let cached = CommunityVotes { up: 1, down: 0 };
        assert_eq!(h.public_votes(visit.app, visit.item), Some(cached));
        assert!(community_vote_summary(Some(cached), true).contains('1'));
        assert_ne!(community_vote_summary(Some(cached), true), community_vote_summary(Some(cached), false));
        assert_eq!(h.public_votes(visit.app, visit.item + 1), None);
        assert_eq!(h.public_votes(visit.app + 1, visit.item), None);

        let first = h.start_detail_read(visit, now).unwrap();
        // Zero/omitted public votes never borrow a previous positive count
        // and cannot be populated from the user's vote.
        let item = Item { entry: file(visit.item, visit.app), my_vote: Some(true), ..Default::default() };
        h.queue_detail_reply(&first, &Ok(item), now);
        assert!(h.poll_detail_read(visit, now).is_none());
        assert_eq!(h.public_votes(visit.app, visit.item), None);
        assert_eq!(h.is_subscribed_in_view(visit.app, visit.item), None);
        assert_eq!(h.favorite.status, FavoriteStatus::Unknown);
        assert_eq!(CommunityVotes::reported(0, 0), None);

        assert!(h.rearm_detail_read(visit));
        let refresh = h.start_detail_read(visit, now).unwrap();
        let entry = FileEntry { votes_up: u32::MAX, votes_down: u32::MAX, ..file(visit.item, visit.app) };
        h.queue_detail_reply(&refresh, &Ok(Item { entry, ..Default::default() }), now);
        assert!(h.poll_detail_read(visit, now).is_none());
        let fresh = CommunityVotes { up: u32::MAX, down: u32::MAX };
        assert_eq!(h.public_votes(visit.app, visit.item), Some(fresh));
        h.disconnected = true;
        assert_eq!(h.public_votes(visit.app, visit.item), Some(fresh));

        h.disconnected = false;
        assert!(h.rearm_detail_read(visit));
        let denied = h.start_detail_read(visit, now).unwrap();
        h.queue_detail_reply(&denied, &Err(WorkshopItemFailure::Private), now);
        assert!(h.poll_detail_read(visit, now).is_none());
        assert_eq!(h.public_votes(visit.app, visit.item), None);
    }

    #[test]
    fn w47_workshop_description_pages_keep_bounded_unicode_and_do_not_follow_markup() {
        let description = format!("[b]Visible[/b] [spoiler]private_fixture[/spoiler] {} trailing", "界".repeat(600));
        let item = Item { description, ..Default::default() };
        let text = accepted_detail_description(&item);
        let pages = description_pages(&text);
        assert!(text.starts_with("Visible") && text.ends_with("trailing"));
        assert!(!text.contains("private_fixture") && !text.contains("[b]"));
        assert!(pages.len() >= 3 && pages.iter().all(|p| p.chars().count() <= DESCRIPTION_PAGE_CHARS));
        assert_eq!(pages.concat().split_whitespace().collect::<String>(),
            text.split_whitespace().collect::<String>());
        let bounded = clean_description(&"界".repeat(DESCRIPTION_LIMIT + 5));
        assert!(bounded.ends_with('…') && bounded.chars().count() == DESCRIPTION_LIMIT + 1);
    }

    #[test]
    fn w53_m48s_description_caption_and_body_use_same_presented_page() {
        use crate::test_textures::FrameTextures;
        fn collect(shape: &egui::Shape, texts: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => texts.push(t.galley.job.text.clone()),
                egui::Shape::Vec(v) => for s in v { collect(s, texts); },
                _ => {}
            }
        }
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let text = format!("{} {}", "First page body. ".repeat(15).trim(), "第二页说明。".repeat(13));
            let pages = description_pages(&text);
            assert_eq!(pages.len(), 2);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(650.0, 650.0));
            let mut index = 0;
            for (frame, (direction, shown, expected_next)) in [
                (None, 0, 0), (Some(1), 0, 1), (None, 1, 1), (Some(0), 1, 0),
                (None, 0, 0), (Some(0), 0, 0),
            ].into_iter().enumerate() {
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(frame as f64 + 1.0), ..Default::default()
                }, |ui| {
                    let mut y = 20.0;
                    index = paint_description_page(ui, 20.0, &mut y, 370.0, scale,
                        egui::Color32::WHITE, &pages, index, |ui, y, ordinal, count| {
                            ui.painter().text(pos2(20.0, *y), egui::Align2::LEFT_TOP,
                                format!("Page {} of {count}", ordinal + 1),
                                w::font(19.0 * scale), egui::Color32::WHITE);
                            *y += 40.0 * scale;
                            direction
                        });
                });
                textures.with_frame(&mut output, |_, output| {
                    let mut painted = Vec::new();
                    for entry in &output.shapes { collect(&entry.shape, &mut painted); }
                    assert!(painted.contains(&format!("Page {} of 2", shown + 1)));
                    assert!(painted.iter().any(|label| label == pages[shown]),
                        "frame {frame}, scale {scale}: the caption and description must agree");
                    assert!(!painted.iter().any(|label| label == pages[1 - shown]));
                    assert_eq!(index, expected_next);
                });
            }
        }
    }

    #[test]
    fn w47_workshop_empty_proved_page_has_a_pager_but_unconfirmed_page_does_not() {
        assert_eq!(shown_catalog_pager(None, 90), None);
        assert_eq!(shown_catalog_pager(Some(1), 30), None);
        assert_eq!(shown_catalog_pager(Some(3), 31), None);
        assert_eq!(shown_catalog_pager(Some(2), 31), Some(2));
    }

    #[test]
    fn w47_workshop_long_pill_fits_and_partial_hit_rejects_at_both_scales() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let mut bp = BigPicture::default();
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 350.0));
        for (n, scale) in [1.0, 1.5].into_iter().enumerate() {
            let id = Id::new(("w47-readable-subscribe", n));
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(n as f64 + 1.0), ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                let at = pos2(30.0, 28.0);
                let label = "Review the very long current workshop subscription action";
                assert!(paint::pill_width(ui, true, label, scale) > 180.0);
                let (slot, hit) = workshop_pill(&mut bp, ui, &theme, scale, id, at, 180.0,
                    Some(icons::PLUS), label, paint::Kind::Play, QaAction::Subscribe);
                let rect = hit.response.as_ref().expect("real response").rect;
                assert_eq!(slot.width(), 180.0);
                assert!(slot.contains_rect(rect));
                assert!(full_workshop_pill(slot, &hit));
                let partial = Rect::from_min_max(slot.min, pos2(slot.center().x, slot.bottom()));
                assert!(!full_workshop_pill(partial, &hit));
                let pager=PagerView{owner:41,app:11,tab:WorkshopTab::Browse,page:2,revision:51};
                let full=pager.hit_scope(1,7,9,slot,&hit).unwrap();
                assert_eq!(full.bounds,rect);
                assert!(list_full_response(full,&hit));
                assert!(!list_full_response(pager.hit_scope(1,7,9,partial,&hit).unwrap(),&hit));
                bp.focus.end(&[id], id);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }

    #[test]
    fn w36_workshop_detail_retry_preserves_pending_and_staged_exact_attempt() {
        let visit = detail_visit(8);
        let mut history = detail_history(visit);
        let now = Instant::now();
        assert_eq!(history.detail_refresh(visit), DetailRefresh::Ready);
        let first = history.start_detail_read(visit, now).unwrap();
        assert!(!history.rearm_detail_read(visit));
        assert!(!history.rearm_detail_read(DetailVisit { page_epoch: visit.page_epoch + 1, ..visit }));
        history.queue_detail_reply(&first, &Err(WorkshopItemFailure::TimedOut), now);
        assert!(!history.rearm_detail_read(visit));
        assert_eq!(history.detail_read.as_ref().unwrap().ticket, first);
        assert!(history.poll_detail_read(visit, now).is_none());
        assert_eq!(history.detail_refresh(visit), DetailRefresh::Retry);
        assert!(history.rearm_detail_read(visit));
        let next = history.start_detail_read(visit, now).unwrap();
        assert_ne!(first.attempt, next.attempt);
        history.queue_detail_reply(&first, &Err(WorkshopItemFailure::Unavailable), now);
        assert!(matches!(history.detail_read.as_ref().unwrap().state, DetailReadState::Pending));
        history.queue_detail_reply(&next, &Err(WorkshopItemFailure::Hidden), now);
        assert!(history.poll_detail_read(visit, now).is_none());
        assert!(!history.rearm_detail_read(visit));
        assert!(history.start_detail_read(visit, now).is_none());
    }

    #[test]
    fn w33_workshop_detail_refresh_uses_only_latest_exact_attempt() {
        let visit = detail_visit(8);
        let now = Instant::now();
        let mut h = detail_history(visit);
        let old = h.start_detail_read(visit, now).unwrap();
        h.detail_read = None; // Refresh retires only the read, not the cache.
        let fresh = h.start_detail_read(visit, now).unwrap();
        assert_ne!(old, fresh);
        let result = Ok(Item { entry: file(8, 11), subscribed: true, required: vec![file(9, 11)],
            ..Default::default() });
        h.queue_detail_reply(&fresh, &result, now);
        h.queue_detail_reply(&old, &Ok(Item { entry: file(8, 11), required: vec![file(10, 11)],
            ..Default::default() }), now);
        h.queue_detail_reply(&old, &Err(WorkshopItemFailure::Unavailable), now);
        h.queue_detail_reply(&fresh, &Err(WorkshopItemFailure::Unavailable), now);
        assert!(h.detail(11, 8).is_none()); // Receipt alone never proves the current visit.
        assert!(h.poll_detail_read(visit, now).is_none());
        let row = h.detail(11, 8).unwrap();
        assert_eq!(row.subscription(), Some(true));
        assert_eq!(row.related[0].0, 9);
        assert_eq!(h.detail_failure(visit), None);
    }

    #[test]
    fn w33_workshop_detail_cold_failure_retry_timeout_and_cached_subscriptions() {
        let visit = detail_visit(8);
        let now = Instant::now();
        let mut h = detail_history(visit);
        h.fixture_item(&detail());
        let first = h.start_detail_read(visit, now).unwrap();
        h.queue_detail_reply(&first, &Err(WorkshopItemFailure::Private), now);
        let _ = h.poll_detail_read(visit, now);
        assert_eq!(h.detail_failure(visit), Some(WorkshopItemFailure::Private));
        assert!(h.detail(11, 8).is_none());
        assert_eq!(h.is_subscribed_in_view(11, 8), None);
        assert!(h.start_detail_read(visit, now).is_none()); // no automatic retry

        h.detail_read = None;
        let retry = h.start_detail_read(visit, now).unwrap();
        let later = now + hub::WORKSHOP_ITEM_READ_TIMEOUT + Duration::from_secs(4);
        h.queue_detail_reply(&retry, &Ok(Item { entry: file(8, 11), subscribed: true,
            ..Default::default() }), later);
        let _ = h.poll_detail_read(visit, later);
        assert_eq!(h.detail_failure(visit), Some(WorkshopItemFailure::TimedOut));
        assert!(h.detail(11, 8).is_none());
        assert_eq!(h.detail(11, 7).unwrap().subscription(), Some(true));

        h.detail_read = None;
        let latest = h.start_detail_read(visit, later).unwrap();
        h.queue_detail_reply(&latest, &Ok(Item { entry: file(8, 11), subscribed: true,
            ..Default::default() }), later);
        let _ = h.poll_detail_read(visit, later);
        assert_eq!(h.detail(11, 8).unwrap().subscription(), Some(true));

        h.detail_read = None;
        let failed_refresh = h.start_detail_read(visit, later).unwrap();
        h.queue_detail_reply(&failed_refresh, &Err(WorkshopItemFailure::Unavailable), later);
        let _ = h.poll_detail_read(visit, later);
        assert_eq!(h.detail_failure(visit), Some(WorkshopItemFailure::Unavailable));
        assert_eq!(h.detail(11, 8).unwrap().subscription(), Some(true));
    }

    #[test]
    fn w33_workshop_detail_retires_on_navigation_parent_locale_and_login() {
        let visit = detail_visit(8);
        let now = Instant::now();
        let result = Ok(Item { entry: file(8, 11), subscribed: true, ..Default::default() });
        for changed in [
            DetailVisit { page_epoch: 11, ..visit },
            DetailVisit { parent: Some(77), ..visit },
            DetailVisit { item: 9, ..visit },
            DetailVisit { language: "schinese", ..visit },
            DetailVisit { launch_epoch: 4, ..visit },
            DetailVisit { owner: 42, ..visit },
        ] {
            let mut h = detail_history(visit);
            let ticket = h.start_detail_read(visit, now).unwrap();
            h.queue_detail_reply(&ticket, &result, now);
            h.align_detail_visit(Some(changed));
            let _ = h.poll_detail_read(changed, now);
            assert!(h.detail_read.is_none());
            assert!(h.detail(11, 8).is_none());
        }
        let mut h = detail_history(visit);
        let ticket = h.start_detail_read(visit, now).unwrap();
        h.align_detail_visit(None);
        h.observe_detail_epoch(41, 4);
        let changed = DetailVisit { launch_epoch: 4, page_epoch: 11, ..visit };
        h.start_detail_read(changed, now).unwrap();
        h.queue_detail_reply(&ticket, &result, now);
        assert!(h.poll_detail_read(changed, now).is_some());
        assert!(h.detail(11, 8).is_none());
        h.event(&detail()); // Legacy Item broadcast is not a native refresh receipt.
        assert!(h.detail(11, 7).is_none());
    }

    #[test]
    fn observed_subscription_and_transfer_are_independent() {
        let mut history = History::default();
        history.fixture_item(&detail());
        assert!(!history.has(11));

        let visit = DetailVisit { parent: None, ..detail_visit(7) };
        let now = Instant::now();
        history = detail_history(visit);
        history.reset_catalog_for_app(visit.app);
        let read = history.start_detail_read(visit, now).unwrap();
        let Event::Hub(Response::Item { result: Ok(mut item), .. }) = detail()
            else { panic!("expected Workshop detail fixture"); };
        item.entry.creator = 88;
        history.event(&Event::Hub(Response::WorkshopItem { ticket: read, result: Ok(item) }));
        assert!(history.poll_detail_read(visit, now).is_none());

        history.bind(41);
        let row = history.items.get(&7).unwrap();
        assert_eq!(row.subscription(), Some(true));
        assert_eq!(row.related, vec![(8, "项目 8".into())]);
        assert_eq!(row.download, None);
        assert!(!history.has(12));
        history.fixture_receipt(11, 7, false, Err("failed".into()));
        assert_eq!(history.items.get(&7).unwrap().subscription(), Some(true));
        assert_eq!(history.is_subscribed_in_view(11, 7), None);

        history.event(&Event::WorkshopSync {
            app_id: 11,
            result: Ok(client::workshop::Report {
                downloaded: vec![(7, "downloaded".into())],
                failed: vec![],
            }),
        });
        assert_eq!(history.items.get(&7).unwrap().download, Some(true));
        assert_eq!(history.is_subscribed_in_view(11, 7), None);
        assert!(history.track_command(
            UnsubscribeTarget { owner: 41, app: 11, item: 7 },
            Command::UnsubscribeWorkshop { app_id: 11, file_id: 7 },
        ).is_none());

        // A lost mutation receipt requires a scoped read before any retry.
        let mut cache = hub::Cache::default();
        let Some(Command::Hub(hub::Request::FileMembership { ticket, set_favorite: None })) =
            history.start_membership_check(visit, &cache, now)
        else { panic!("expected read-only membership"); };
        cache.apply(&hub::Response::FileMembership { ticket, result: Ok(true) });
        history.poll_membership_check(Some(visit), &cache, now, &egui::Context::default());
        assert_eq!(history.is_subscribed_in_view(11, 7), Some(true));
        assert_eq!(history.items.get(&7).unwrap().download, Some(true));

        history.fixture_receipt(11, 7, false, Ok(()));
        history.fixture_item(&detail());
        let row = history.items.get(&7).unwrap();
        assert_eq!(row.subscription(), Some(false));
        assert_eq!(row.download, Some(true));
        history.bind(42);
        assert!(!history.has(11));
    }

    #[test]
    fn unassigned_events_never_leak_into_another_game_or_login() {
        let mut h = History::default();
        h.bind(41);
        h.event(&Event::WorkshopSubscribed { file_id: 7, result: Ok(()) });
        assert!(!h.has(11));
        h.fixture_item(&detail());
        assert!(h.has(11));
        h.event(&Event::WorkshopSync { app_id: 12, result: Ok(client::workshop::Report {
            downloaded: vec![(7, "foreign".into())], failed: vec![],
        }) });
        assert_eq!(h.items.get(&7).unwrap().download, None);
        h.bind(0);
        h.bind(41);
        assert!(!h.has(11));
    }

    #[test]
    fn partial_report_is_not_a_subscription_list() {
        let mut history = History::default();
        history.bind(41);
        history.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![(7,"a".into())], failed: vec![(8,"b".into(),"error".into())],
        }) });
        let row = history.items.get(&7).unwrap();
        assert_eq!(row.subscription(), None);
        assert_eq!(row.download, Some(true));
        assert_eq!(history.items.get(&8).unwrap().download, Some(false));
        assert_eq!(history.sync_notice(11), Some(t!("Some Workshop items failed to sync.")));
        history.begin_sync_fixture(11); // Existing explicit Sync now action.
        assert_eq!(history.sync_notice(11), Some(t!("Some Workshop items failed to sync.")),
            "starting a retry does not count as success");
        history.manual_sync_fixture(11, Err(SyncBlock::Failed));
        assert_eq!(history.manual_sync_status.get(&11), Some(&Some(SyncFailure::Blocked(SyncBlock::Failed))));
        assert_eq!(history.sync_notice(11), Some(t!("Last Workshop check failed.")));
        history.event(&Event::WorkshopSubscribed { file_id: 8, result: Ok(()) });
        assert_eq!(history.items.get(&8).unwrap().subscription(), None, "legacy broadcast cannot prove an account mutation");
        history.manual_sync_fixture(11, Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(8, "private title".into(), "private error".into())],
        }));
        assert_eq!(history.sync_notice(11), Some(t!("Workshop sync did not complete.")));
        history.manual_sync_fixture(11, Ok(client::workshop::Report::default()));
        assert_eq!(history.sync_notice(11), None);
        assert_eq!(history.items.get(&8).unwrap().download, Some(false),
            "an unchanged/omitted item gains no new transfer evidence");
        history.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(8, "private title".into(), "private error".into())],
        }) });
        history.bind(42);
        assert_eq!(history.sync_notice(11), None, "account switch clears feedback");
        assert!(history.detail(11, 8).is_none());
        history.bind(0);
        assert!(!history.has(11));
    }

    #[test]
    fn navigation_scopes_filtered_game_dependencies_and_rejects_stale_items() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        assert!(h.detail(11, 7).is_some());
        assert!(h.detail(12, 7).is_none());
        assert!(h.detail(11, 8).is_none());

        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(8, "b".into(), "err".into())],
        }) });
        h.event(&Event::WorkshopSync { app_id: 12, result: Ok(client::workshop::Report {
            downloaded: vec![(20, "c".into())], failed: vec![],
        }) });
        assert_eq!(h.detail(11, 8).unwrap().summary(), t!("Last download failed"));
        assert!(h.detail(12, 20).is_some());
        assert!(h.detail(11, 20).is_none());

        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: file(8, 11), banned: true, ..Default::default()
        }) }));
        assert!(h.detail(11, 8).is_none());
        h.bind(42);
        assert!(h.detail(11, 7).is_none());
    }

    #[test]
    fn stale_errors_blocked_rows_unsubscribed_feedback_and_partial_titles() {
        let mut h = History::default();
        h.bind(41);

        // Clean empty sync must not create a ghost app; prior error clears on clean sync.
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report::default()) });
        assert!(!h.has(11));
        h.event(&Event::WorkshopSync { app_id: 11, result: Err("offline".into()) });
        assert!(h.has(11));
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report::default()) });
        assert!(!h.has(11));

        // Unsubscribing overrides stale download-failure summary without erasing record history.
        h.fixture_item(&detail());
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(8, "b".into(), "err".into())],
        }) });
        assert_eq!(h.related_rows(11, 7)[0].2, t!("Last download failed"));
        h.fixture_subscribed_child();
        h.fixture_receipt(11,8,false,Ok(()));
        assert_eq!(h.detail(11, 8).unwrap().summary(), t!("Unsubscribed. Local files were kept."));
        assert_eq!(h.related_rows(11, 7)[0].2, t!("Unsubscribed. Local files were kept."));

        // Fresher child detail updates related row title; blank partial title preserves existing title.
        let mut renamed = file(8, 11);
        renamed.title = "Fresh Child".into();
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: renamed, subscribed: false, ..Default::default()
        }) }));
        assert_eq!(h.related_rows(11, 7)[0].1, "Fresh Child");
        let mut blank = file(8, 11);
        blank.title = "   ".into();
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: blank, subscribed: false, ..Default::default()
        }) }));
        assert_eq!(h.detail(11, 8).unwrap().title, "Fresh Child");

        // Banned child disappears from list & parent related rows and cannot be resurrected by sync/subscribe.
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: file(8, 11), banned: true, ..Default::default()
        }) }));
        assert!(h.detail(11, 8).is_none());
        assert_eq!(h.listed_ids(11), vec![7]);
        assert!(h.related_rows(11, 7).is_empty());
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![(8, "banned".into())], failed: vec![],
        }) });
        h.event(&Event::WorkshopSubscribed { file_id: 8, result: Ok(()) });
        assert!(h.detail(11, 8).is_none());
        assert_eq!(h.listed_ids(11), vec![7]);
        assert_eq!(format_item_label(8, ""), "#8");
        assert_eq!(format_detail_header(8, t!("Subscription unknown"), ""), format!("#8 · {}", t!("Subscription unknown")));
    }

    #[test]
    fn distinguishes_subscribed_downloaded_resubscribed_and_unsubscribed_rows() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        // Item 9 downloaded via sync only (subscription still unknown, summary surfaces transfer outcome).
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![(9, "mod9".into())], failed: vec![(8, "mod8".into(), "unavailable".into())],
        }) });
        let downloaded_only = h.detail(11, 9).unwrap();
        assert_eq!(downloaded_only.subscription(), None);
        assert_eq!(downloaded_only.status(), t!("Subscription unknown"));
        assert_eq!(downloaded_only.summary(), t!("Last download succeeded"));

        // Unsubscribing moves item 8 to the bottom tier; re-subscribing clears stale pre-unsubscribe failure.
        h.fixture_subscribed_child();
        h.fixture_receipt(11,8,false,Ok(()));
        assert_eq!(h.listed_ids(11), vec![7, 9, 8]);
        assert_eq!(h.detail(11, 8).unwrap().summary(), t!("Unsubscribed. Local files were kept."));

        h.fixture_receipt(11,8,true,Ok(()));
        let resub = h.detail(11, 8).unwrap();
        assert_eq!(resub.subscription(), Some(true));
        assert_eq!(resub.download, None);
        assert_eq!(resub.summary(), t!("Subscribed"));
        assert_eq!(h.listed_ids(11), vec![7, 8, 9]);
    }

    #[test]
    fn missing_detail_recovery_and_reordered_results_stay_stable() {
        let mut h = History::default();
        h.bind(41);

        // Security/visibility guard stays intact while missing detail stays recoverable on-page.
        assert!(h.allows(false, 41, 41, 11));
        assert!(!h.allows(true, 41, 41, 11));
        assert!(!h.allows(false, 41, 42, 11));
        assert!(!h.allows(false, 41, 41, 0));
        assert!(h.detail(11, 77).is_none());

        // Reordered clean item response cannot resurrect a banned item within the same session.
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: file(8, 11), banned: true, ..Default::default()
        }) }));
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: file(8, 11), subscribed: true, ..Default::default()
        }) }));
        assert!(h.detail(11, 8).is_none());

        // Preserve the dependency sort order from the server and fill duplicate blank titles.
        let blank_nine = || FileEntry { title: "  ".into(), ..file(9, 11) };
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 11), subscribed: true,
            required: vec![file(10, 11), blank_nine(), file(9, 11), file(8, 11)],
            ..Default::default()
        }) }));
        let rows: Vec<_> = h.related_rows(11, 7).into_iter().map(|(id, name, _)| (id, name)).collect();
        assert_eq!(rows, vec![(10, "项目 10".into()), (9, "项目 9".into())]);

        // A subsequent reorder changes order but preserves the cached display title.
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 11), subscribed: true,
            required: vec![blank_nine(), file(10, 11)],
            ..Default::default()
        }) }));
        let rows: Vec<_> = h.related_rows(11, 7).into_iter().map(|(id, name, _)| (id, name)).collect();
        assert_eq!(rows, vec![(9, "项目 9".into()), (10, "项目 10".into())]);
    }

    #[test]
    fn hidden_dependency_scrubs_cached_titles_and_does_not_hide_a_foreign_game() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 12), banned: true, ..Default::default()
        }) }));
        assert!(h.detail(11, 7).is_some());
        assert_eq!(h.related_rows(11, 7).len(), 1);
        let mut hidden_child = file(8, 11);
        hidden_child.spoiler = true;
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 6, result: Ok(Item {
            entry: file(6, 11), required: vec![file(8, 11), hidden_child], ..Default::default()
        }) }));
        assert!(h.detail(11, 7).unwrap().related.is_empty());
        assert!(h.detail(11, 6).unwrap().related.is_empty());
        for id in 100..200 { h.hide(11, id); }
        assert!(h.related_rows(11, 7).is_empty());
        h.bind(42);
        assert!(!h.has(11));
        h.fixture_item(&detail());
        assert_eq!(h.related_rows(11, 7).len(), 1);
    }

    #[test]
    fn reconnect_cancel_and_demo_login_clear_stale_workshop_evidence() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        h.event(&Event::WorkshopSync { app_id: 11, result: Err("offline".into()) });
        assert!(h.has(11));

        // Same-account reconnect via LoggedIn wipes stale records and errors.
        h.event(&Event::LoggedIn { steam_id: 41, account: "fixture".into() });
        assert!(!h.has(11));
        assert!(h.detail(11, 7).is_none());

        // Offline -> Online Link transition also retires pre-disconnect records.
        h.fixture_item(&detail());
        assert!(h.has(11));
        h.event(&Event::Link(client::Link::Offline));
        assert!(h.has(11));
        h.event(&Event::Link(client::Link::Online));
        assert!(!h.has(11));

        // LoginCancelled and ConnectionError clear history even before steam_id resets.
        h.fixture_item(&detail());
        h.event(&Event::LoginCancelled);
        assert!(!h.has(11));
        h.bind(41);
        h.fixture_item(&detail());
        h.event(&Event::ConnectionError { account: "fixture".into(), message: "drop".into(), offline_ready: true });
        assert!(!h.has(11));

        // Demo login cannot accumulate or expose Workshop records.
        h.event(&Event::LoggedIn { steam_id: 41, account: "demo".into() });
        h.fixture_item(&detail());
        assert!(!h.has(11));
    }

    #[test]
    fn uncached_dependency_returns_to_exact_parent_row_then_original_list() {
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        bp.workshop.fixture_item(&detail());
        bp.workshop.event(&Event::Link(client::Link::Offline));
        let list = Page::Workshop(41, 11, None);
        bp.open(list.clone(), 1.0);
        anchor_item(&mut bp, 41, 11, 7);
        bp.scroller("page").pos = 180.0;
        bp.open(Page::Workshop(41, 11, Some(7)), 2.0);

        let rows = bp.workshop.related_rows(11, 7);
        assert_eq!(rows, vec![(8, "项目 8".into(), t!("Details not cached"))]);
        open_dependency(&mut bp, DependencyLink { app: 11, parent: 7, child: rows[0].0 }, 3.0);
        assert_eq!(bp.page(), Page::Workshop(41, 11, Some(8)));
        assert_eq!(bp.workshop.dependency_context(11, 8), Some((7, "项目 8")));
        assert!(bp.workshop.detail(11, 8).is_none());
        assert_eq!(bp.workshop.listed_ids(11), vec![7]);

        bp.back(4.0);
        assert_eq!(bp.page(), Page::Workshop(41, 11, Some(7)));
        assert_eq!(bp.focus.current, Some(dependency_row_id(41, DependencyLink { app: 11, parent: 7, child: 8 })));
        bp.back(5.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(item_row_id(41, 11, 7)));
        assert_eq!(bp.scroller("page").pos, 180.0);
    }

    #[test]
    fn dependency_preview_rechecks_the_parent_and_child_visibility() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        assert!(h.dependency_context(11, 8).is_none());
        h.dependency = Some(DependencyLink { app: 11, parent: 7, child: 8 });
        assert!(h.dependency_context(12, 8).is_none());
        assert!(h.dependency_context(11, 9).is_none());

        // The parent no longer lists this child, even though the page is still open.
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 7, result: Ok(Item {
            entry: file(7, 11), ..Default::default()
        }) }));
        assert!(h.dependency_context(11, 8).is_none());
        h.fixture_item(&detail());
        assert_eq!(h.dependency_context(11, 8), Some((7, "项目 8")));
        h.event(&Event::WorkshopSync { app_id: 12, result: Ok(client::workshop::Report {
            downloaded: vec![(8, "other game".into())], failed: vec![],
        }) });
        assert!(h.dependency_context(11, 8).is_none());
        assert!(h.related_rows(11, 7).is_empty());

        h.bind(42);
        h.fixture_item(&detail());
        assert!(h.dependency_context(11, 8).is_none());
        h.dependency = Some(DependencyLink { app: 11, parent: 7, child: 8 });
        h.items.retain(|id, _| *id != 7);
        assert!(h.dependency_context(11, 8).is_none());

        h.fixture_item(&detail());
        h.hide(11, 8);
        assert!(h.dependency_context(11, 8).is_none());
    }

    #[test]
    fn dependency_title_falls_back_for_sync_only_then_prefers_child_detail() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        h.dependency = Some(DependencyLink { app: 11, parent: 7, child: 8 });
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(client::workshop::Report {
            downloaded: vec![], failed: vec![(8, "child".into(), "offline".into())],
        }) });
        let child = h.detail(11, 8).unwrap();
        assert_eq!(child.subscription(), None);
        assert_eq!(child.display_title(h.dependency_context(11, 8).unwrap().1), "项目 8");
        assert!(child.title.is_empty());
        assert_eq!(h.related_rows(11, 7)[0].2, t!("Last download failed"));

        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 8, result: Ok(Item {
            entry: FileEntry { title: "Updated".into(), ..file(8, 11) }, subscribed: true, ..Default::default()
        }) }));
        let child = h.detail(11, 8).unwrap();
        assert_eq!(child.subscription(), Some(true));
        assert_eq!(child.display_title(h.dependency_context(11, 8).unwrap().1), "Updated");
        assert_eq!(h.related_rows(11, 7)[0].1, "Updated");
    }

    #[test]
    fn w44_workshop_list_receipt_and_geometry_are_required_for_fresh_open() {
        let bounds=Rect::from_min_size(pos2(20.0,30.0),vec2(300.0,96.0));
        let scope=ListRowScope{owner:41,app:11,tab:WorkshopTab::Subscribed,page:2,
            epoch:9,page_epoch:10,revision:51,item:74,subscription:Some(true),bounds,clip:bounds.expand(10.0)};
        let mut a=ListActivation::default();
        a.begin(1,true);
        assert_eq!(a.observe(scope,true,true,true,false,&[]),DependencyIntent::Ignore);
        a.begin(2,true);
        assert_eq!(a.observe(scope,true,true,true,false,&[]),DependencyIntent::Open);
        let changed=ListRowScope{revision:52,..scope};
        a.begin(3,true);
        assert_eq!(a.observe(changed,true,true,true,false,&[]),DependencyIntent::Ignore);
        a.begin(4,true);
        assert_eq!(a.observe(ListRowScope{bounds:bounds.translate(vec2(0.0,20.0)),..changed},true,true,true,false,&[]),DependencyIntent::Ignore);
        a.begin(5,true);
        assert_eq!(a.observe(changed,false,true,true,false,&[]),DependencyIntent::Reveal);
        a.begin(6,false);
        a.begin(7,true);
        assert_eq!(a.observe(changed,true,true,true,false,&[]),DependencyIntent::Ignore);
        a.begin(8,true);
        assert_eq!(a.observe(ListRowScope{item:75,..changed},true,true,true,false,&[]),DependencyIntent::Ignore);
        a.begin(9,true);
        assert_eq!(a.observe(ListRowScope{owner:42,..changed},true,true,true,false,&[]),DependencyIntent::Ignore);
        // Raw primary down on old receipt, then old release after replacement.
        let edge=|pressed|egui::Event::PointerButton{pos:bounds.center(),button:egui::PointerButton::Primary,
            pressed,modifiers:egui::Modifiers::NONE};
        a.begin(10,true);
        a.observe(scope,true,false,false,false,&[]);
        a.begin(11,true);
        a.observe(scope,true,false,false,false,&[edge(true)]);
        a.begin(12,true);
        assert_eq!(a.observe(changed,true,true,false,true,&[edge(false)]),DependencyIntent::Ignore);
        a.begin(13,true);
        a.observe(changed,true,false,false,false,&[edge(true)]);
        a.begin(14,true);
        assert_eq!(a.observe(changed,true,true,false,true,&[edge(false)]),DependencyIntent::Open);
    }

    #[test]
    fn w44_workshop_reorder_and_refresh_keep_exact_entity_before_fallback() {
        let anchor=ListAnchor{owner:41,app:11,item:74,neighbor:Some(75)};
        let mut h=History{owner:41,catalog_app:11,catalog_focus:Some(CatalogFocus{tab:WorkshopTab::Subscribed,page:3,revision:51,index:2,anchor}),..Default::default()};
        h.defer_catalog_focus(WorkshopTab::Subscribed,2);
        assert_eq!(h.catalog_return,Some((WorkshopTab::Subscribed,2,anchor)));
        assert_eq!(catalog_return_target(anchor,&[75,1,74]),Some(74));
        assert_eq!(catalog_return_target(anchor,&[75,1]),Some(75));
        assert_eq!(catalog_return_target(anchor,&[]),None);
        let mut ids:Vec<_>=(1..=75).collect();
        let old=ids.iter().position(|id|*id==74).unwrap();
        ids.remove(old); ids.insert(0,74);
        assert_eq!(history_page_for_index(old),3);
        assert_eq!(history_page_for_index(ids.iter().position(|id|*id==74).unwrap()),1);
        h.forget_list_restore();
        assert!(h.catalog_return.is_none()&&h.catalog_focus.is_none());
    }

    #[test]
    fn m26e_workshop_late_search_cannot_consume_return_on_a_discarded_pass() {
        let tab = WorkshopTab::Subscribed;
        let anchor = ListAnchor { owner: 41, app: 620, item: 74, neighbor: Some(75) };
        let mut h = History {
            owner: anchor.owner, catalog_app: anchor.app, active_tab: tab,
            submitted_search: "old".into(), ..Default::default()
        };
        let old = search_test_request(&mut h, tab, true, false, 1, "old");
        h.search_text = "new".into();
        h.apply_catalog_search(CatalogSearchAction::Submit);
        let new = search_test_request(&mut h, tab, true, false, 1, "new");
        h.catalog_return = Some((tab, 1, anchor));
        let live = (tab, anchor.owner, anchor.app);
        let back = Id::unique(("ws-back", anchor.owner, anchor.app, None::<u64>));

        h.event(&search_test_result(old, 999));
        assert!(h.sub_receipt.loading() && h.sub_items.is_empty());
        assert_eq!(take_catalog_return(&mut h.catalog_return, live, None, Some(back), back, true), None);
        h.event(&search_test_result(new, 74));
        h.event(&search_test_result(old, 999)); // must not replace the settled revision
        let shown = h.sub_receipt.shown_page();
        assert_eq!(h.sub_revision, new);
        assert_eq!(h.sub_items[0].id, 74);
        assert_eq!(take_catalog_return(&mut h.catalog_return, live, shown, Some(back), back, false), None);
        assert_eq!(h.catalog_return, Some((tab, 1, anchor)));
        let returned = take_catalog_return(&mut h.catalog_return, live, shown, Some(back), back, true);
        assert_eq!(returned.and_then(|a| catalog_return_target(a, &[75, 74])), Some(74));
        assert_eq!(take_catalog_return(&mut h.catalog_return, live, shown, Some(back), back, true), None);
    }

    #[test]
    fn m26e_workshop_explicit_focus_or_different_scope_retires_bookmark() {
        let tab = WorkshopTab::Browse;
        let anchor = ListAnchor { owner: 41, app: 620, item: 74, neighbor: Some(75) };
        let back = Id::unique(("ws-back", anchor.owner, anchor.app, None::<u64>));
        for (live, current) in [
            ((tab, 41, 620), Some(Id::unique("sort-control"))),
            ((tab, 42, 620), Some(back)),
            ((tab, 41, 621), Some(back)),
            ((WorkshopTab::Subscribed, 41, 620), Some(back)),
        ] {
            let mut pending = Some((tab, 1, anchor));
            assert_eq!(take_catalog_return(&mut pending, live, None, current, back, false), None);
            assert!(pending.is_some());
            assert_eq!(take_catalog_return(&mut pending, live, None, current, back, true), None);
            assert!(pending.is_none());
        }
    }

    #[test]
    fn w52_workshop_same_receipt_removal_preserves_exact_selected_identity() {
        let anchor=ListAnchor{owner:41,app:11,item:74,neighbor:Some(75)};
        let previous=CatalogFocus{tab:WorkshopTab::Browse,page:2,revision:51,index:2,anchor};
        let focus=Some(catalog_row_id(41,11,WorkshopTab::Browse,74));
        assert!(!previous.needs_reveal(WorkshopTab::Browse,2,41,11,51,&[2,3,74,75],focus));
        assert!(previous.needs_reveal(WorkshopTab::Browse,2,41,11,51,&[3,74,75],focus));
        assert_eq!(catalog_return_target(anchor,&[3,74,75]),Some(74));
        assert!(!previous.needs_reveal(WorkshopTab::Browse,2,41,11,51,&[3,74,75],Some(Id::unique("search"))));
        assert!(!previous.needs_reveal(WorkshopTab::Browse,2,42,11,51,&[3,74,75],focus));
        assert!(!previous.needs_reveal(WorkshopTab::Browse,3,41,11,51,&[3,74,75],focus));
        let mut h=History{list_anchor:Some(anchor),restore_on_list:true,history_focus_index:Some(2),
            catalog_focus:Some(previous),..Default::default()};
        h.forget_list_restore();
        assert!(h.list_anchor.is_none()&&!h.restore_on_list&&h.history_focus_index.is_none()
            && h.catalog_focus.is_none());
    }

    #[test]
    fn w52_workshop_scale_reveal_requires_the_previously_visible_exact_row() {
        let clip = Rect::from_min_size(pos2(10.0, 20.0), vec2(420.0, 260.0));
        let bounds = Rect::from_min_size(pos2(20.0, 160.0), vec2(400.0, 60.0));
        for tab in [WorkshopTab::Browse, WorkshopTab::Subscribed, WorkshopTab::History] {
            let scope = ListRowScope { owner: 41, app: 11, tab, page: 2, epoch: 7, page_epoch: 4,
                revision: 5, item: 17, subscription: Some(true), bounds, clip };
            let old = ListGeometryWitness { scope, frame: 11, content_top: -120.0, scale: 1.0 };
            let narrow = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 210.0));
            let reflow = ListGeometryWitness {
                scope: ListRowScope {
                    bounds: Rect::from_min_size(pos2(20.0, 216.0), vec2(280.0, 92.0)),
                    clip: narrow, ..scope
                },
                frame: 12, scale: 1.5, ..old
            };
            assert!(old.needs_reveal(reflow));
            let scroll_only = ListGeometryWitness {
                scope: ListRowScope { bounds: bounds.translate(vec2(0.0, -220.0)), ..scope },
                content_top: old.content_top - 220.0, frame: 12, ..old
            };
            assert!(!old.needs_reveal(scroll_only));
            assert!(!old.needs_reveal(ListGeometryWitness { frame: 13, ..reflow }));
            assert!(!old.needs_reveal(ListGeometryWitness {
                scope: ListRowScope { item: 18, ..reflow.scope }, ..reflow
            }));
            assert!(!old.needs_reveal(ListGeometryWitness {
                scope: ListRowScope { app: 12, ..reflow.scope }, ..reflow
            }));
            assert!(!old.needs_reveal(ListGeometryWitness {
                scope: ListRowScope { page_epoch: 9, ..reflow.scope }, ..reflow
            }));
        }
    }

    #[test]
    fn w52_workshop_pager_rejects_old_contact_after_page_or_receipt_change() {
        let bounds=Rect::from_min_size(pos2(10.0,20.0),vec2(120.0,72.0));
        let clip=Rect::from_min_size(pos2(0.0,0.0),vec2(800.0,600.0));
        let old=PagerView{owner:41,app:11,tab:WorkshopTab::Browse,page:2,revision:51};
        let next=PagerView{page:3,revision:52,..old};
        let scope=old.scope(1,7,9,bounds,clip);
        let changed=next.scope(1,7,9,bounds,clip);
        let press=|pressed|egui::Event::PointerButton{pos:bounds.center(),button:egui::PointerButton::Primary,
            pressed,modifiers:egui::Modifiers::NONE};
        let mut activation=ListActivation::default();
        activation.begin(1,true);
        activation.observe(scope,true,false,false,false,&[]);
        activation.begin(2,true);
        activation.observe(scope,true,false,false,false,&[press(true)]);
        activation.begin(3,true);
        assert_eq!(activation.observe(changed,true,true,false,true,&[press(false)]),DependencyIntent::Ignore);
        activation.begin(4,true);
        activation.observe(changed,true,false,false,false,&[press(true)]);
        activation.begin(5,true);
        assert_eq!(activation.observe(changed,true,true,false,true,&[press(false)]),DependencyIntent::Open);
        activation.begin(6,true);
        assert_eq!(activation.observe(PagerView{revision:53,..next}.scope(1,7,9,bounds,clip),
            true,true,true,false,&[]),DependencyIntent::Ignore);
        assert_ne!(history_pager_revision(&[74,75]),history_pager_revision(&[75,74]));
    }

    #[test]
    fn w44_workshop_long_title_has_measured_multiline_geometry_at_150_percent() {
        let ctx=egui::Context::default();
        let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
            let label="#74  Long title with identical prefixes and distinct identity ".repeat(3);
            let hint="Subscribed and installed locally with a deliberately long localized label";
            let wide=workshop_item_layout(ui.painter(),900.0,1.5,&label,hint,true);
            let narrow=workshop_item_layout(ui.painter(),340.0,1.5,&label,hint,true);
            let title=narrow.title.as_ref().unwrap();
            assert!(title.rows.len()>1&&title.rows.len()<=3);
            assert!(narrow.stacked&&narrow.height>64.0*1.5);
            assert!(title.size().x<=340.0-64.0*1.5+1.0);
            assert!(narrow.hint.as_ref().unwrap().size().x<=340.0-64.0*1.5+1.0);
            assert!(wide.title.as_ref().unwrap().rows.len()>1);
            assert_ne!(catalog_row_id(41,11,WorkshopTab::Subscribed,74),catalog_row_id(41,11,WorkshopTab::Subscribed,75));
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w51_detail_header_retains_bounded_long_identity_status_and_size_at_every_scale() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            // A real sanitized 120-character title with no whitespace forces
            // the compact high-scale header to exceed the former 3-line cap.
            let name = title(&"W".repeat(120));
            assert_eq!(name.chars().count(), 120);
            let header = format!("{} · 1.2 GB", format_detail_header(74, "Subscription unknown", &name));
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let galley = workshop_detail_header_layout(ui.painter(), 240.0, scale, &header, egui::Color32::WHITE);
                assert!(galley.rows.len() > 3);
                assert!(galley.size().x <= 241.0);
                assert!(galley.size().y.is_finite() && galley.size().y > 3.0 * 19.0 * scale);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w51_subscription_action_describes_exact_pending_direction_not_interleaved_readback() {
        for observed in [None, Some(false), Some(true)] {
            assert_eq!(subscription_action_display(observed, Some(true), None), (false, t!("Subscribing…")));
            assert_eq!(subscription_action_display(observed, Some(false), None), (true, t!("Unsubscribing…")));
        }
        assert_eq!(subscription_action_display(Some(true), None, None), (true, t!("Unsubscribe")));
        assert_eq!(subscription_action_display(Some(false), None, None), (false, t!("Subscribe")));
        assert_eq!(subscription_action_display(None, None, None), (false, t!("Subscribe")));
    }

    #[test]
    fn catalog_return_preserves_deep_row_and_recovers_after_removal() {
        let mut bp = BigPicture::default();
        let page = Page::Workshop(41, 11, None);
        bp.open(page.clone(), 1.0);
        bp.scroller("page").pos = 761.0;
        let anchor = ListAnchor { owner: 41, app: 11, item: 74, neighbor: Some(75) };
        open_catalog_detail(&mut bp, WorkshopTab::Subscribed, 3, anchor, 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(catalog_row_id(41, 11, WorkshopTab::Subscribed, 74)));
        assert_eq!(bp.scroller("page").pos, 761.0);
        assert_eq!(bp.workshop.catalog_return, Some((WorkshopTab::Subscribed, 3, anchor)));
        assert_eq!(catalog_return_target(anchor, &[71, 75]), Some(75));
        assert_eq!(catalog_return_target(anchor, &[]), None);
    }

    #[test]
    fn transfer_only_dependency_keeps_parent_and_unknown_subscription() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        h.dependency = Some(DependencyLink { app: 11, parent: 7, child: 8 });
        let row = h.items.get_or_default(8);
        row.app = 11;
        row.download = Some(true);
        assert_eq!(h.uncached_dependency_parent(11, 8), Some(7));
        assert_eq!(h.is_subscribed_in_view(11, 8), None);
        h.items.get_mut(&8).unwrap().detail_cached = true;
        assert_eq!(h.uncached_dependency_parent(11, 8), None);
    }

    #[test]
    fn w36_nested_dependency_keeps_parent_scroll_through_outgoing_clamp() {
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        bp.workshop.fixture_item(&detail());
        bp.open(Page::Workshop(41, 11, None), 1.0);
        let parent = Page::Workshop(41, 11, Some(7));
        bp.open(parent.clone(), 2.0);
        let key = format!("{}/page", parent.key());
        let scroller = bp.scroller("page");
        scroller.pos = 740.0;
        scroller.target = 760.0;
        let link = DependencyLink { app: 11, parent: 7, child: 8 };
        let full_height = 1800.0;
        let height = finish_detail(&mut bp, &egui::Context::default(), Some(link), 3.0, full_height);
        assert_eq!(height, full_height);
        assert_eq!(bp.page(), Page::Workshop(41, 11, Some(8)));
        bp.scroll.get_mut(&key).unwrap().clamp(height, 600.0);
        bp.back(4.0);
        assert_eq!(bp.page(), parent);
        assert_eq!(bp.focus.current, Some(dependency_row_id(41, link)));
        let scroller = bp.scroller("page");
        assert_eq!((scroller.pos, scroller.target), (740.0, 760.0));
    }

    #[test]
    fn opening_detail_preserves_list_target_through_the_outgoing_frame_clamp() {
        let mut bp = BigPicture::default();
        let list = Page::Workshop(41, 11, None);
        bp.open(list.clone(), 1.0);
        let key = format!("{}/page", list.key());
        let sc = bp.scroller("page");
        sc.pos = 740.0;
        sc.target = 760.0;
        let anchor = ListAnchor { owner: 41, app: 11, item: 11, neighbor: Some(12) };
        let height = finish_list(&mut bp, Some(anchor), 2.0, 1800.0);
        assert_eq!(bp.page(), Page::Workshop(41, 11, Some(11)));
        // The renderer captured this key before drawing, even though the page changed.
        bp.scroll.get_mut(&key).unwrap().clamp(height, 600.0);
        bp.back(3.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(item_row_id(41, 11, 11)));
        assert!(bp.workshop.restore_on_list);
        let sc = bp.scroller("page");
        assert_eq!(sc.pos, 740.0);
        assert_eq!(sc.target, 760.0);
    }

    #[test]
    fn workshop_detail_return_restores_anchored_list_row_and_strips_bidi_titles() {
        let mut bp = BigPicture::default();
        let list = Page::Workshop(41, 11, None);
        bp.open(list.clone(), 1.0);
        bp.focus.current = Some(item_row_id(41, 11, 1));
        bp.focus.by_pointer = true;
        bp.scroller("page").pos = 180.0;
        anchor_item(&mut bp, 41, 11, 7);
        bp.open(Page::Workshop(41, 11, Some(7)), 2.0);
        bp.replace_top(Page::Workshop(41, 11, Some(8)), 3.0);
        bp.back(4.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(item_row_id(41, 11, 7)));
        assert!(!bp.focus.by_pointer);
        assert_eq!(bp.scroller("page").pos, 180.0);
        assert_eq!(title("\u{202e}\u{200f}\n\t "), "");
        assert_eq!(title(" \u{202a}Mod\u{202c} "), "Mod");
        // The old 96-character cut collapsed distinguishable valid titles.
        let prefix = "界".repeat(100);
        assert_eq!(title(&format!("{prefix} First")), format!("{prefix} First"));
        assert_ne!(title(&format!("{prefix} First")), title(&format!("{prefix} Second")));
        let long = title(&format!("{}\u{202e}end", "界".repeat(256)));
        assert_eq!(long.chars().count(), 257);
        assert!(long.ends_with('…') && !long.contains('\u{202e}'));
        assert_eq!(title(&format!("{}   ", "界".repeat(256))), "界".repeat(256));
    }

    #[test]
    fn subscribe_and_unsubscribe_errors_surface_notices_without_mutating_state() {
        let mut h = History::default();
        h.bind(41);

        // Unobserved item error must not create a ghost entry.
        h.event(&Event::WorkshopSubscribed { file_id: 7, result: Err("timeout".into()) });
        assert!(h.detail(11, 7).is_none());

        // Observed subscribed item preserves state and surfaces unsubscribe failure.
        h.fixture_item(&detail());
        h.fixture_receipt(11,7,false,Err("denied".into()));
        let row = h.detail(11, 7).unwrap();
        assert_eq!(row.subscription(), Some(true));
        assert_eq!(row.status(), t!("Subscribed"));
        assert_eq!(row.summary(), t!("Unsubscribe result not confirmed."));
        assert_eq!(row.change_error_notice(), Some(t!("Unsubscribe result not confirmed.")));
        assert_eq!(h.is_subscribed_in_view(11, 7), None);

        // Verify current membership before explicitly retrying. Only a true
        // successful mutation still produces the Keep-local-files receipt.
        assert!(h.apply_verified_membership(h.unconfirmed(11, 7).unwrap(), true));
        h.fixture_receipt(11,7,false,Ok(()));
        let row = h.detail(11, 7).unwrap();
        assert_eq!(row.subscription(), Some(false));
        assert_eq!(row.summary(), t!("Unsubscribed. Local files were kept."));
        assert_eq!(row.change_error_notice(), None);

        // Failed re-subscribe keeps Unsubscribed status and surfaces subscribe failure.
        h.fixture_receipt(11,7,true,Err("offline".into()));
        let row = h.detail(11, 7).unwrap();
        assert_eq!(row.subscription(), Some(false));
        assert_eq!(row.summary(), t!("Subscribe result not confirmed."));
        assert_eq!(row.change_error_notice(), Some(t!("Subscribe result not confirmed.")));
        assert_eq!(h.unconfirmed(11, 7).unwrap().prior.subscription, Some(false));
        assert_eq!(h.is_subscribed_in_view(11, 7), None);
    }

    #[test]
    fn w52_exact_rejected_retires_the_old_item_projection_until_its_own_fresh_read() {
        let visit = DetailVisit { parent: None, ..detail_visit(7) };
        let now = Instant::now();
        let mut h = detail_history(visit);
        h.reset_catalog_for_app(visit.app);
        h.browse_items = [7, 8].into_iter().map(|id| WorkshopEntry { id, ..Default::default() }).collect();
        h.sub_items = h.browse_items.clone();
        let old = h.start_detail_read(visit, now).unwrap();
        let current = DetailVisit { page_epoch: visit.page_epoch + 1, ..visit };
        h.align_detail_visit(Some(current));
        let ticket = h.start_detail_read(current, now).unwrap();

        h.queue_detail_reply(&old, &Err(WorkshopItemFailure::Rejected), now);
        assert!(h.poll_detail_read(current, now).is_some());
        assert!(h.actionable_item(11, 7));
        h.queue_detail_reply(&ticket, &Err(WorkshopItemFailure::Rejected), now);
        assert!(h.poll_detail_read(current, now).is_none());
        assert!(!h.actionable_item(11, 7));
        assert!(h.catalog_entry(11, 7).is_none());
        assert!(h.actionable_item(11, 8), "receipt may not affect a neighboring item");
        assert!(h.track_command(UnsubscribeTarget { owner: 41, app: 11, item: 7 },
            Command::WorkshopSubscribe { app_id: 11, file_id: 7 }).is_none());

        assert!(h.rearm_detail_read(current));
        let fresh = h.start_detail_read(current, now).unwrap();
        let item = Ok(Item { entry: file(7, 11), subscribed: true, ..Default::default() });
        h.queue_detail_reply(&old, &item, now);
        assert!(h.poll_detail_read(current, now).is_some());
        assert!(!h.actionable_item(11, 7));
        h.queue_detail_reply(&fresh, &item, now);
        assert!(h.poll_detail_read(current, now).is_none());
        assert!(h.actionable_item(11, 7));
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(true));
    }

    #[test]
    fn w52_unconfirmed_membership_recheck_is_read_only_and_uses_only_the_exact_receipt() {
        let visit = DetailVisit { parent: None, ..detail_visit(7) };
        let now = Instant::now();
        let mut cache = hub::Cache::default();
        let mut h = detail_history(visit);
        h.reset_catalog_for_app(visit.app);
        let read = h.start_detail_read(visit, now).unwrap();
        let item = Item { entry: FileEntry { creator: 88, ..file(7, 11) }, subscribed: true,
            ..Default::default() };
        h.queue_detail_reply(&read, &Ok(item), now);
        assert!(h.poll_detail_read(visit, now).is_none());
        let write = h.fixture_attempt(11, 7, false);
        h.event(&Event::WorkshopMutationResult { ticket: write, result: Err("lost reply".into()) });
        assert_eq!(h.is_subscribed_in_view(11, 7), None);
        let original = h.unconfirmed(11, 7).unwrap();
        assert_eq!(original.prior.subscription, Some(true));
        let Some(Command::Hub(hub::Request::FileMembership { ticket, set_favorite: None })) =
            h.start_membership_check(visit, &cache, now) else { panic!("expected read-only membership"); };
        let other = cache.membership_ticket(h.verified_membership_target(visit).unwrap(),
            hub::MembershipList::Subscriptions).unwrap();
        assert!(h.start_membership_check(visit, &cache, now).is_none());
        cache.apply(&hub::Response::FileMembership { ticket: other, result: Ok(false) });
        let context = egui::Context::default();
        h.poll_membership_check(Some(visit), &cache, now, &context);
        assert_eq!(h.unconfirmed(11, 7), Some(original));
        cache.apply(&hub::Response::FileMembership { ticket, result: Err("incomplete page".into()) });
        h.poll_membership_check(Some(visit), &cache, now, &context);
        assert_eq!(h.membership_check_failed, Some(visit));
        assert_eq!(h.is_subscribed_in_view(11, 7), None);

        let Some(Command::Hub(hub::Request::FileMembership { ticket: fresh, set_favorite: None })) =
            h.start_membership_check(visit, &cache, now) else { panic!("expected another read"); };
        assert_ne!(fresh, ticket);
        cache.apply(&hub::Response::FileMembership { ticket: fresh, result: Ok(false) });
        h.items.get_mut(&7).unwrap().creator = 89;
        h.poll_membership_check(Some(visit), &cache, now, &context);
        assert!(h.unconfirmed(11, 7).is_some(), "old creator receipt cannot resolve the current item");
        let Some(Command::Hub(hub::Request::FileMembership { ticket: current, set_favorite: None })) =
            h.start_membership_check(visit, &cache, now) else { panic!("expected read for current creator"); };
        cache.apply(&hub::Response::FileMembership { ticket: current, result: Ok(false) });
        h.poll_membership_check(Some(visit), &cache, now, &context);
        assert!(h.unconfirmed(11, 7).is_none());
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(false));
        let row = h.detail(11, 7).unwrap();
        assert!(!row.kept_files, "a membership read does not prove the earlier action kept files");
        assert_eq!(row.pending, None);
        assert_eq!(row.download, None);
    }

    #[test]
    fn w52_unconfirmed_submission_survives_same_owner_reconnect_with_no_retry() {
        let (mut h, target) = tracked_fixture();
        let write = h.fixture_attempt(11, 7, false);
        h.event(&Event::Link(client::Link::Offline));
        assert_eq!(h.unconfirmed(11, 7).unwrap().request, write);
        assert!(h.detail(11, 7).unwrap().pending.is_none());
        h.event(&Event::Link(client::Link::Online));
        h.event(&Event::LoggedIn { steam_id: 41, account: "synthetic".into() });
        h.reset_catalog_for_app(11);
        assert!(h.detail(11, 7).is_none(), "no stale private metadata crosses login");
        assert!(h.listed_ids(11).contains(&7), "same-account History retains the receipt reference");
        h.event(&Event::WorkshopMutationResult { ticket: write, result: Ok(()) });
        assert!(h.unconfirmed(11, 7).is_some(), "disconnected receipt cannot confirm");
        h.fixture_item(&detail());
        assert_eq!(h.is_subscribed_in_view(11, 7), None);
        assert!(h.track_command(target, Command::WorkshopSubscribe { app_id: 11, file_id: 7 }).is_none());
        h.bind(42);
        assert!(h.unconfirmed(11, 7).is_none());
        assert!(!h.listed_ids(11).contains(&7));
    }

    #[test]
    fn w52_subscribed_management_enters_the_exact_route_and_back_remembers_the_real_source() {
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        bp.workshop.catalog_app = 11;
        bp.workshop.active_tab = WorkshopTab::History;
        bp.workshop.dependency_filter = DependencyFilter::Missing;
        bp.workshop.sub_page = 17;
        bp.workshop.submitted_search = "stale filter".to_owned();
        bp.open(Page::GameManage(11), 1.0);
        let source = management_row_id(41, 11);
        assert!(!navigate_subscribed(&mut bp, 42, 11, source, 1.1));
        assert!(!navigate_subscribed(&mut bp, 41, 11, management_row_id(41, 12), 1.2));
        assert!(navigate_subscribed(&mut bp, 41, 11, source, 2.0));
        assert_eq!(bp.page(), Page::Workshop(41, 11, None));
        assert_eq!(bp.workshop.active_tab, WorkshopTab::Subscribed);
        assert_eq!(bp.workshop.dependency_filter, DependencyFilter::All);
        assert_eq!(bp.workshop.sub_page, 1);
        assert!(bp.workshop.submitted_search.is_empty());
        assert_eq!(bp.preferred, Some(workshop_tab_id(41, 11, WorkshopTab::Subscribed)));
        bp.back(3.0);
        assert_eq!(bp.page(), Page::GameManage(11));
        assert_eq!(bp.focus.current, Some(source));
        assert!(!bp.focus.by_pointer);
    }

    #[test]
    fn w52_m28o_subscribed_management_reopen_keeps_only_confirmed_page_intent() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Subscribed);
        let mut bp = BigPicture::default();
        bp.workshop.bind(owner);
        bp.workshop.set_language("english");
        bp.open(Page::GameManage(app), 1.0);
        let source = management_row_id(owner, app);
        assert!(navigate_subscribed(&mut bp, owner, app, source, 2.0));

        bp.workshop.search_text = "portal".into();
        bp.workshop.apply_catalog_search(CatalogSearchAction::Submit);
        bp.workshop.dependency_filter = DependencyFilter::Missing;
        bp.workshop.sub_page = 2;
        let shown = search_test_request(&mut bp.workshop, tab, true, false, 2, "portal");
        bp.workshop.event(&search_test_result(shown, 74));
        assert_eq!(bp.workshop.sub_receipt.shown_page(), Some(2));

        // The user starts a page turn and edits a private OSK draft, but leaves
        // before either is witnessed. Reopening only reuses confirmed intent.
        bp.workshop.sub_page = 3;
        let old = search_test_request(&mut bp.workshop, tab, true, true, 3, "portal");
        bp.workshop.search_text = "discarded draft".into();
        bp.workshop.search_osk_open = true;
        bp.back(3.0);
        assert!(navigate_subscribed(&mut bp, owner, app, source, 4.0));
        assert_eq!(bp.workshop.dependency_filter, DependencyFilter::Missing);
        assert_eq!(bp.workshop.search_text, "portal");
        assert!(!bp.workshop.search_osk_open);
        assert_eq!(bp.workshop.sub_page, 2);
        assert_eq!(bp.workshop.sub_revision, 0);
        assert!(bp.workshop.sub_items.is_empty());
        assert!(bp.workshop.list_query_command(app, tab, "english", false, false).is_none());
        bp.workshop.event(&search_test_result(old, 999));
        assert!(bp.workshop.sub_receipt.needs_initial_load());

        let retired = search_test_request(&mut bp.workshop, tab, true, false, 2, "portal");
        bp.back(5.0);
        assert!(navigate_subscribed(&mut bp, owner, app, source, 6.0));
        let fresh = search_test_request(&mut bp.workshop, tab, true, false, 2, "portal");
        assert!(fresh > retired && retired > old);
        bp.workshop.event(&search_test_result(retired, 998));
        assert!(bp.workshop.sub_receipt.loading());
        bp.workshop.event(&Event::WorkshopResults { request_id: fresh, total: 1, items: vec![] });
        assert!(bp.workshop.sub_receipt.needs_initial_load());
        let rebased = search_test_request(&mut bp.workshop, tab, true, false, 1, "portal");
        bp.workshop.event(&search_test_result(rebased, 75));
        assert_eq!(bp.workshop.sub_items[0].id, 75);

        bp.back(7.0);
        bp.open(Page::GameManage(app + 1), 8.0);
        assert!(navigate_subscribed(&mut bp, owner, app + 1, management_row_id(owner, app + 1), 9.0));
        assert_eq!(bp.workshop.sub_page, 1);
        assert!(bp.workshop.sub_resume_page.is_none());
        assert_eq!(bp.workshop.dependency_filter, DependencyFilter::All);
        assert!(bp.workshop.sub_items.is_empty() && bp.workshop.submitted_search.is_empty());
    }

    #[test]
    fn m36p_subscribed_management_exit_retires_gap_replies_before_reopen() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Subscribed);
        for toolbar in [false, true] {
            for order in [0, 1, 2] {
                let mut bp = BigPicture::default();
                bp.workshop.bind(owner);
                bp.workshop.set_language("english");
                bp.open(Page::GameManage(app), 1.0);
                let source = management_row_id(owner, app);
                assert!(navigate_subscribed(&mut bp, owner, app, source, 2.0));
                assert_eq!(bp.workshop_management_scope, Some((owner, app, 1)));
                bp.workshop.search_text = "portal".into();
                bp.workshop.apply_catalog_search(CatalogSearchAction::Submit);
                bp.workshop.dependency_filter = DependencyFilter::Missing;
                bp.workshop.sub_page = 2;
                let shown = search_test_request(&mut bp.workshop, tab, true, false, 2, "portal");
                bp.workshop.event(&search_test_result(shown, 74));
                assert_eq!(bp.workshop.sub_resume_page, Some(2));
                assert_eq!(bp.workshop.sub_receipt.shown_page(), Some(2));

                bp.workshop.sub_page = 1;
                let superseded = search_test_request(&mut bp.workshop, tab, true, true, 1, "portal");
                bp.workshop.sub_page = 3;
                let pending = search_test_request(&mut bp.workshop, tab, true, true, 3, "portal");
                assert!(pending > superseded && superseded > shown);
                let allocation = bp.workshop.next_req;
                let floor = bp.workshop.subscription_retired_floor;

                // Closing only the native search editor neither exits nor
                // retires a current subscribed page query.
                bp.workshop.search_osk_open = true;
                bp.workshop.search_osk_visit = Some((owner, app, bp.page_focus_epoch));
                bp.workshop.search_text = "unsubmitted local draft".into();
                assert!(bp.close_workshop_search_osk(Some(17)));
                assert_eq!(bp.page(), Page::Workshop(owner, app, None));
                assert!(bp.workshop.sub_receipt.loading());
                assert_eq!(bp.workshop.search_text, "portal");
                // Same owner/app actual detail push/pop is still the same
                // route. Only the later actual catalog departure retires.
                bp.open(Page::Workshop(owner, app, Some(74)), 2.2);
                assert!(bp.workshop.sub_receipt.loading());
                if toolbar { workshop_toolbar_back(&mut bp, owner, app, Some(74), 2.3); }
                else { bp.back(2.3); }
                assert_eq!(bp.page(), Page::Workshop(owner, app, None));
                assert!(bp.workshop.sub_receipt.loading());
                assert_eq!(bp.workshop_management_scope, Some((owner, app, 1)));
                bp.workshop.history_focus_index = Some(1);
                if toolbar { workshop_toolbar_back(&mut bp, owner, app, None, 3.0); }
                else { bp.back(3.0); }
                assert_eq!(bp.page(), Page::GameManage(app));
                assert_eq!(bp.focus.current, Some(source));
                assert!(bp.workshop_management_scope.is_none());
                assert_eq!(bp.workshop.history_focus_index, Some(1));
                assert_eq!(bp.workshop.sub_page, 2);
                assert_eq!(bp.workshop.sub_resume_page, Some(2));
                assert_eq!(bp.workshop.submitted_search, "portal");
                assert_eq!(bp.workshop.dependency_filter, DependencyFilter::Missing);
                assert!(!bp.workshop.sub_receipt.loading());
                assert!(!bp.workshop.sub_receipt.failed());
                assert!(bp.workshop.sub_receipt.needs_initial_load());
                assert!(bp.workshop.sub_items.is_empty());

                // All variants arrive in the actual Back -> reopen gap,
                // before a new request exists. A duplicate and a superseded
                // page cannot change intent either. No actual dispatch.
                let late = [
                    search_test_result(pending, 999),
                    Event::WorkshopQueryFailed { request_id: pending, error: "synthetic late".into() },
                    Event::WorkshopResults { request_id: pending, total: 1, items: vec![] },
                ];
                for offset in 0..late.len() {
                    bp.workshop.event(&late[(order + offset) % late.len()]);
                }
                bp.workshop.event(&search_test_result(superseded, 998));
                bp.workshop.event(&search_test_result(shown, 997));
                assert_eq!(bp.workshop.sub_page, 2);
                assert_eq!(bp.workshop.sub_resume_page, Some(2));
                assert_eq!(bp.workshop.sub_revision, 0);
                assert!(bp.workshop.sub_items.is_empty());
                assert!(bp.workshop.sub_receipt.needs_initial_load());
                assert!(!bp.workshop.sub_receipt.failed());
                assert_eq!(bp.workshop.next_req, allocation);
                assert_eq!(bp.workshop.subscription_retired_floor, floor);

                assert!(navigate_subscribed(&mut bp, owner, app, source, 4.0));
                assert_eq!(bp.workshop.dependency_filter, DependencyFilter::Missing);
                assert_eq!(bp.workshop.sub_page, 2);
                assert_eq!(bp.workshop.submitted_search, "portal");
                let fresh = search_test_request(&mut bp.workshop, tab, true, false, 2, "portal");
                assert!(fresh > pending);
                assert!(bp.workshop.list_query_command(app, tab, "english", true, false).is_none());
                bp.workshop.event(&search_test_result(pending, 996));
                bp.workshop.event(&Event::WorkshopQueryFailed { request_id: superseded, error: "late".into() });
                assert!(bp.workshop.sub_receipt.loading() && !bp.workshop.sub_receipt.failed());
                bp.workshop.event(&search_test_result(fresh, 75));
                assert_eq!(bp.workshop.sub_receipt.shown_page(), Some(2));
                assert_eq!(bp.workshop.sub_items[0].id, 75);

                // A genuinely new accepted page's shrink still rebases to
                // the surviving page and requests it once, not old intent.
                bp.workshop.sub_page = 3;
                let shrink = search_test_request(&mut bp.workshop, tab, true, true, 3, "portal");
                bp.workshop.event(&Event::WorkshopResults { request_id: shrink, total: 1, items: vec![] });
                assert_eq!(bp.workshop.sub_resume_page, Some(1));
                assert_eq!(bp.workshop.sub_page, 1);
                assert!(bp.workshop.sub_receipt.needs_initial_load());
                let rebased = search_test_request(&mut bp.workshop, tab, true, false, 1, "portal");
                assert!(bp.workshop.list_query_command(app, tab, "english", true, false).is_none());
                bp.workshop.event(&search_test_result(rebased, 76));
                assert_eq!(bp.workshop.sub_items[0].id, 76);
            }
        }
    }

    #[test]
    fn m36p_subscribed_management_scope_does_not_retire_other_catalogs_or_history() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Subscribed);
        assert_eq!(management_catalog_scope(&[Page::GameManage(app), Page::Workshop(owner, app, None),
            Page::Workshop(owner, app, Some(74))]), Some((owner, app, 1)));
        assert!(management_catalog_scope(&[Page::Workshop(owner, app, None)]).is_none());
        assert!(management_catalog_scope(&[Page::GameManage(app + 1), Page::Workshop(owner, app, None)]).is_none());
        assert!(management_catalog_scope(&[Page::GameManage(app), Page::Workshop(owner, app, None),
            Page::Workshop(owner + 1, app, Some(74))]).is_none());

        let mut bp = BigPicture::default();
        bp.workshop.bind(owner);
        bp.workshop.set_language("english");
        bp.workshop.reset_catalog_for_app(app);
        // Ordinary non-management Workshop is not this retirement route.
        bp.open(Page::Workshop(owner, app, None), 1.0);
        let pending = search_test_request(&mut bp.workshop, tab, true, false, 1, "");
        bp.back(2.0);
        assert!(bp.workshop.sub_receipt.loading());
        bp.workshop.event(&search_test_result(pending, 81));
        assert_eq!(bp.workshop.sub_receipt.shown_page(), Some(1));

        bp.open(Page::GameManage(app), 3.0);
        assert!(navigate_subscribed(&mut bp, owner, app, management_row_id(owner, app), 4.0));
        let fresh = search_test_request(&mut bp.workshop, tab, true, false, 1, "");
        bp.workshop.event(&search_test_result(fresh, 82));
        bp.workshop.sub_page = 2;
        let pending = search_test_request(&mut bp.workshop, tab, true, true, 2, "");
        bp.workshop.active_tab = WorkshopTab::History;
        bp.workshop.history_focus_index = Some(2);
        let local_page = bp.workshop.local_page;
        bp.back(5.0);
        assert_eq!(bp.workshop.active_tab, WorkshopTab::History);
        assert_eq!(bp.workshop.history_focus_index, Some(2));
        assert_eq!(bp.workshop.local_page, local_page);
        bp.workshop.event(&search_test_result(pending, 83));
        assert_eq!(bp.workshop.sub_resume_page, Some(1));
        assert!(bp.workshop.sub_receipt.needs_initial_load());
    }

    #[test]
    fn w52_management_requirements_never_turn_unknown_into_missing_or_ready() {
        use DependencyEvidence::{Missing, Ready, Unknown};
        assert_eq!(DependencyEvidence::classify(false, false, false), Unknown);
        assert_eq!(DependencyEvidence::classify(false, true, true), Unknown);
        assert_eq!(DependencyEvidence::classify(true, false, true), Missing);
        assert_eq!(DependencyEvidence::classify(false, true, false), Ready);
        assert!(!DependencyFilter::Missing.matches(Unknown));
        assert!(DependencyFilter::Unknown.matches(Unknown));
        assert!(!DependencyFilter::Unknown.matches(Missing));
        assert!(DependencyFilter::All.matches(Ready));

        let (mut h, _) = tracked_fixture();
        assert_eq!(h.management_dependency_evidence(11, 7), Unknown);
        let row = h.items.get_mut(&7).unwrap();
        row.related.clear();
        row.dependencies = DependencyCoverage::Empty;
        assert_eq!(h.management_dependency_evidence(11, 7), Ready);
        assert_eq!(h.management_dependency_evidence(12, 7), Unknown);
        h.disconnected = true;
        assert_eq!(h.management_dependency_evidence(11, 7), Unknown);
    }

    #[test]
    fn access_and_connection_notices_handle_offline_and_unauthenticated_states() {
        assert_eq!(access_state(false, false, Some(41), 41, 11, true), AccessState::Ready);
        assert_eq!(access_state(false, false, None, 41, 11, false), AccessState::Unauthenticated);
        assert_eq!(access_state(false, true, Some(41), 41, 11, false), AccessState::Unauthenticated);
        assert_eq!(access_state(false, false, Some(42), 41, 11, false), AccessState::AccountChanged);
        assert_eq!(access_state(true, false, Some(41), 41, 11, true), AccessState::Invalid);
        assert_eq!(access_state(false, false, Some(41), 41, 0, false), AccessState::Invalid);

        assert_eq!(connection_notice(&client::Link::Online), None);
        assert_eq!(
            connection_notice(&client::Link::Offline),
            Some(t!("Offline. Showing cached Workshop records only."))
        );
        assert_eq!(
            connection_notice(&client::Link::Reconnecting { attempt: 2, retry_in: 5 }),
            Some(t!("Reconnecting. Workshop updates will resume when online."))
        );
    }

    #[test]
    fn list_focus_preservation_falls_back_to_neighbor_on_refresh_and_back_navigation() {
        let back = Id::unique(("ws-back", 41u64, 11u32, None::<u64>));
        let ids = vec![7, 8, 9];
        assert_eq!(adjacent_neighbor(&ids, 7), Some(8));
        assert_eq!(adjacent_neighbor(&ids, 8), Some(9));
        assert_eq!(adjacent_neighbor(&ids, 9), Some(8));
        assert_eq!(adjacent_neighbor(&[7], 7), None);

        let anchor = ListAnchor { owner: 41, app: 11, item: 8, neighbor: Some(9) };
        // Reordered list keeps exact focused item.
        assert_eq!(resolve_list_target(41, 11, &[9, 7, 8], Some(anchor), back), item_row_id(41, 11, 8));
        // Vanished item falls back to its recorded neighbor rather than jumping to top.
        assert_eq!(resolve_list_target(41, 11, &[7, 9], Some(anchor), back), item_row_id(41, 11, 9));
        // If both item and neighbor vanished, falls back to first remaining item.
        assert_eq!(resolve_list_target(41, 11, &[7], Some(anchor), back), item_row_id(41, 11, 7));
        // Empty list falls back cleanly to Back.
        assert_eq!(resolve_list_target(41, 11, &[], Some(anchor), back), back);
        // Foreign owner/app anchor is ignored.
        assert_eq!(resolve_list_target(42, 11, &[7, 9], Some(anchor), back), item_row_id(42, 11, 7));
    }

    #[test]
    fn missing_dependency_count_tracks_uncached_unsubscribed_and_subscribed_children() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        // An uncached child and no local snapshot means unconfirmed, not missing.
        assert_eq!(h.missing_dependency_count(11, 7), (0, 1));

        // A subscription alone does not confirm installation.
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(),
            file_id: 8,
            result: Ok(Item { entry: file(8, 11), subscribed: true, ..Default::default() }),
        }));
        assert_eq!(h.missing_dependency_count(11, 7), (0, 1));
        h.local_inventory.key = Some((11, PathBuf::from("fixture")));
        h.local_inventory.result = Some(LocalInventory::default());
        assert_eq!(h.missing_dependency_count(11, 7), (1, 0));
        assert_eq!(h.related_rows(11, 7)[0].2, t!("Subscribed; awaiting download or sync"));
        h.local_inventory.result.as_mut().unwrap().installed.insert(8);
        assert_eq!(h.missing_dependency_count(11, 7), (0, 0));

        // Unsubscribing child 8 marks it missing again.
        h.fixture_receipt(11,8,false,Ok(()));
        assert_eq!(h.missing_dependency_count(11, 7), (1, 0));
    }

    #[test]
    fn workshop_detail_local_install_copy_follows_inventory_evidence_only() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("steamapps/workshop");
        let folder = ws.join("content/11/7");
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        let private = tmp.path().join("private/appworkshop_11.acf");
        std::fs::create_dir_all(tmp.path().join("private/workshop/content/11")).unwrap();
        std::fs::write(&private, br#""AppWorkshop" {
            "appid" "11" "WorkshopItemsInstalled" {} "WorkshopItemDetails" {}
        }"#).unwrap();

        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail()); // A subscribed item in the in-memory fixture.
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(true));
        h.local_inventory.key = Some((11, tmp.path().to_owned()));
        assert_eq!(h.detail_local_install(11, 7), DetailLocalInstall::RecordsUnverified);

        h.local_inventory.result = LocalInventory::scan_at(tmp.path(), 11, Some(&private));
        assert!(!h.local_inventory.snapshot(11).unwrap().incomplete);
        assert_eq!(h.detail_local_install(11, 7), DetailLocalInstall::NotFound);

        std::fs::create_dir(&folder).unwrap();
        h.local_inventory.result = LocalInventory::scan_at(tmp.path(), 11, None);
        assert!(h.local_inventory.snapshot(11).unwrap().incomplete);
        let partial = h.detail_local_install(11, 7);
        assert_eq!(partial, DetailLocalInstall::Incomplete);
        assert_eq!(partial.label(), t!("Local installation verification incomplete"));

        // The folder name alone also cannot establish installation in a full scan.
        h.local_inventory.result = LocalInventory::scan_at(tmp.path(), 11, Some(&private));
        assert!(!h.local_inventory.snapshot(11).unwrap().incomplete);
        assert_eq!(h.detail_local_install(11, 7), DetailLocalInstall::Incomplete);

        std::fs::write(ws.join("appworkshop_11.acf"),
            br#""AppWorkshop" { "appid" "11" "WorkshopItemsInstalled" { "7" { "manifest" "77" } } }"#).unwrap();
        h.local_inventory.result = LocalInventory::scan_at(tmp.path(), 11, Some(&private));
        assert_eq!(h.detail_local_install(11, 7), DetailLocalInstall::Verified);
        assert_eq!(h.detail_local_install(11, 7).label(), t!("Local installation verified"));

        h.local_inventory.invalidate(11);
        assert_eq!(h.detail_local_install(11, 7), DetailLocalInstall::RecordsUnverified);
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(true));
    }

    #[test]
    fn w52_workshop_local_probe_pending_is_limited_to_the_exact_app_and_epoch() {
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        h.local_inventory.key = Some((11, PathBuf::from("fixture-library")));
        let (_tx, rx) = mpsc::channel();
        h.local_inventory.waiting = Some((h.local_inventory.epoch, rx));
        assert_eq!(h.detail_local_install(11, 7), DetailLocalInstall::Pending);
        assert_eq!(h.detail_local_install(12, 7), DetailLocalInstall::RecordsUnverified);
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(true));

        h.local_inventory.invalidate(11);
        assert_eq!(h.detail_local_install(11, 7), DetailLocalInstall::RecordsUnverified);
        h.local_inventory.waiting = None;
        h.local_inventory.ready = true;
        h.local_inventory.result = Some(LocalInventory::default());
        assert_eq!(h.detail_local_install(11, 7), DetailLocalInstall::NotFound);
        assert_eq!(h.is_subscribed_in_view(11, 7), Some(true));
    }

    #[test]
    fn steam_only_acf_is_visible_offline_without_manufacturing_a_subscription() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("steamapps/workshop");
        std::fs::create_dir_all(ws.join("content/11/8")).unwrap();
        let acf = ws.join("appworkshop_11.acf");
        let raw = br#""AppWorkshop" { "WorkshopItemsInstalled" { "8" { "manifest" "77" } } "appid" "11" }"#;
        std::fs::write(&acf, raw).unwrap();
        let mut h = History::default();
        h.bind(41);
        h.fixture_item(&detail());
        h.local_inventory.key = Some((11, tmp.path().to_owned()));
        let private = tmp.path().join("private/appworkshop_11.acf");
        h.local_inventory.result = LocalInventory::scan_at(tmp.path(), 11, Some(&private));
        assert!(h.listed_ids(11).contains(&8));
        assert_eq!(h.is_subscribed_in_view(11, 8), None);
        assert_eq!(h.local_inventory.snapshot(11).unwrap().state(8), Some(true));
        assert_eq!(h.missing_dependency_count(11, 7), (0, 1)); // subscription still unknown
        h.fixture_item(&Event::Hub(Response::Item { language: "english".into(), file_id: 8,
            result: Ok(Item { entry: file(8, 11), subscribed: true, ..Default::default() }) }));
        assert_eq!(h.missing_dependency_count(11, 7), (0, 0));
        assert!(!private.exists());
        assert_eq!(std::fs::read(acf).unwrap(), raw.as_slice());
    }

    #[test]
    fn local_inventory_sync_invalidates_missing_folder_and_rescans_verified_install() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("steamapps/workshop");
        let app_dir = ws.join("content/11");
        std::fs::create_dir_all(&app_dir).unwrap();
        let private = tmp.path().join("aurora-record.acf");
        let contents = r#""AppWorkshop"
{
"appid" "11"
"SizeOnDisk" "1"
"NeedsUpdate" "0"
"NeedsDownload" "0"
"TimeLastUpdated" "1"
"TimeLastAppRan" "1"
"WorkshopItemsInstalled"
{
"8"
{
"size" "1"
"timeupdated" "1"
"manifest" "1"
}
}
"WorkshopItemDetails"
{
"8"
{
"manifest" "1"
"timeupdated" "1"
"timetouched" "1"
"subscribedby" "41"
}
}
}
"#;
        std::fs::write(&private, contents).unwrap();
        let mut h = History::default();
        h.bind(41);
        let cache = &mut h.local_inventory;
        cache.key = Some((11, tmp.path().to_owned()));
        cache.result = LocalInventory::scan_at(tmp.path(), 11, Some(&private));
        cache.ready = true;
        assert_eq!(cache.result.as_ref().unwrap().state(8), Some(false));
        std::fs::create_dir(app_dir.join("8")).unwrap();
        h.event(&Event::WorkshopSync { app_id: 12, result: Ok(Default::default()) });
        assert!(h.local_inventory.ready);
        h.event(&Event::WorkshopSync { app_id: 11, result: Ok(Default::default()) });
        assert!(!h.local_inventory.ready && h.local_inventory.result.is_none());
        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !h.local_inventory.ready {
            let file = private.clone();
            h.local_inventory.observe_with(&ctx, 11, Some(tmp.path()), move |lib, app| LocalInventory::scan_at(lib, app, Some(&file)));
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(h.local_inventory.result.as_ref().unwrap().state(8), Some(true));
        h.local_inventory.observe(&ctx, 11, None);
        assert!(h.local_inventory.result.is_none());
        h.bind(42);
        assert!(h.local_inventory.key.is_none());
    }

    #[test]
    fn old_worker_cannot_publish_after_sync_or_library_change() {
        let mut cache = LocalInventoryCache::default();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        cache.key = Some((11, a.path().to_owned()));
        cache.waiting = Some((cache.epoch, rx));
        cache.invalidate(11);
        cache.observe(&ctx, 11, Some(b.path()));
        let mut stale = LocalInventory::default();
        stale.installed.insert(8);
        tx.send(Some(stale)).unwrap();
        cache.observe(&ctx, 11, Some(b.path()));
        assert!(cache.snapshot(11).is_none());
        assert!(cache.snapshot(12).is_none());
        assert!(!cache.ready);
        assert!(cache.waiting.is_some()); // Fresh scan scheduled for B.
    }

    #[test]
    fn w52_history_local_retry_recovers_same_library_without_catalog_or_false_empty() {
        let mut bp = BigPicture::default();
        let owner = 41;
        let app = 11;
        let library = Path::new("fixture-library");
        let page = Page::Workshop(owner, app, None);
        let ctx = egui::Context::default();
        bp.workshop.bind(owner);
        bp.workshop.reset_catalog_for_app(app);
        bp.workshop.active_tab = WorkshopTab::History;
        bp.open(page.clone(), 1.0);
        let anchor = ListAnchor { owner, app, item: 89, neighbor: None };
        bp.workshop.list_anchor = Some(anchor);
        let cache = &mut bp.workshop.local_inventory;
        cache.key = Some((app, library.to_owned()));
        let (tx, rx) = mpsc::channel();
        cache.waiting = Some((cache.epoch, rx));
        assert_eq!(cache.history_scan(app), HistoryLocalScan::Checking);
        assert!(!cache.refresh_history(app));
        tx.send(None).unwrap();
        cache.observe_with(&ctx, app, Some(library), |_, _| panic!("must not silently retry failure"));
        assert_eq!(cache.history_scan(app), HistoryLocalScan::Retry);
        assert_eq!(cache.history_scan(app).label(), t!("Retry"));
        assert!(cache.snapshot(app).is_none());

        let id = history_refresh_id(&bp, owner, app);
        bp.focus.current = Some(id);
        assert!(request_history_refresh(&mut bp, owner, app, id));
        assert_eq!(bp.page(), page);
        assert_eq!(bp.focus.current, Some(workshop_tab_id(owner, app, WorkshopTab::History)));
        assert!(bp.focus.moved);
        assert_eq!(bp.workshop.list_anchor, Some(anchor));
        let repeat = history_refresh_id(&bp, owner, app);
        assert_ne!(repeat, id);
        assert!(!request_history_refresh(&mut bp, owner, app, id));
        assert!(!request_history_refresh(&mut bp, owner, app, repeat));
        assert!(bp.workshop.list_query_command(app, WorkshopTab::History, "english", false, true).is_none());
        assert!(bp.workshop.list_query_command(app, WorkshopTab::History, "english", true, true).is_none());

        let cache = &mut bp.workshop.local_inventory;
        cache.observe_with(&ctx, app, Some(library), move |actual, actual_app| {
            assert_eq!((actual, actual_app), (library, app));
            Some(LocalInventory::default())
        });
        assert!(!cache.refresh_history(app), "a pending worker must not be replaced");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cache.ready {
            assert!(Instant::now() < deadline, "local worker did not settle");
            cache.observe_with(&ctx, app, Some(library), |_, _| panic!("duplicate local worker"));
            std::thread::yield_now();
        }
        assert_eq!(cache.history_scan(app), HistoryLocalScan::Refresh);
        assert_eq!(cache.history_scan(app).label(), t!("Refresh"));
        assert_eq!(cache.snapshot(app).unwrap().state(89), Some(false), "empty is a real successful receipt");
        assert!(bp.workshop.listed_ids(app).is_empty());
        assert_eq!(bp.focus.current, Some(workshop_tab_id(owner, app, WorkshopTab::History)));
    }

    #[test]
    fn w52_history_refresh_keeps_exact_library_and_never_publishes_a_retired_reply() {
        let mut cache = LocalInventoryCache::default();
        let old = Path::new("old-fixture-library");
        let new = Path::new("replacement-fixture-library");
        let ctx = egui::Context::default();
        let app = 11;
        let (tx, rx) = mpsc::channel();
        cache.key = Some((app, old.to_owned()));
        cache.waiting = Some((cache.epoch, rx));
        let old_epoch = cache.epoch;
        assert_eq!(cache.history_scan(12), HistoryLocalScan::Unavailable);
        cache.observe_with(&ctx, app, Some(new), |_, _| panic!("old worker still occupies the slot"));
        assert_ne!(cache.epoch, old_epoch);
        assert_eq!(cache.history_scan(app), HistoryLocalScan::Checking);
        assert!(!cache.refresh_history(app));

        let mut stale = LocalInventory::default();
        stale.installed.insert(7);
        tx.send(Some(stale)).unwrap();
        cache.observe_with(&ctx, app, Some(new), move |actual, actual_app| {
            assert_eq!((actual, actual_app), (new, app));
            let mut recovered = LocalInventory::default();
            recovered.installed.insert(8);
            Some(recovered)
        });
        assert!(cache.snapshot(app).is_none(), "stale library response must not publish");
        assert_eq!(cache.waiting.as_ref().map(|(epoch, _)| *epoch), Some(cache.epoch));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cache.ready {
            assert!(Instant::now() < deadline, "replacement worker did not settle");
            cache.observe_with(&ctx, app, Some(new), |_, _| panic!("duplicate local worker"));
            std::thread::yield_now();
        }
        let snapshot = cache.snapshot(app).unwrap();
        assert_eq!(snapshot.state(7), Some(false));
        assert_eq!(snapshot.state(8), Some(true));
        assert_eq!(cache.history_scan(app), HistoryLocalScan::Refresh);
        cache.observe_with(&ctx, app, None, |_, _| panic!("missing library is not a scan source"));
        assert_eq!(cache.history_scan(app), HistoryLocalScan::Unavailable);
        assert!(!cache.refresh_history(app));
        assert!(cache.snapshot(app).is_none());
    }

    #[test]
    fn language_switch_clears_stale_titles_and_ignores_pre_switch_item_responses() {
        let mut h = History::default();
        h.bind(41);
        h.set_language("english");
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(),
            file_id: 7,
            result: Ok(Item {
                entry: FileEntry { title: "English Title".into(), ..file(7, 11) },
                subscribed: true,
                required: vec![FileEntry { title: "English Dep".into(), ..file(8, 11) }],
                ..Default::default()
            }),
        }));
        assert_eq!(h.detail(11, 7).unwrap().title, "English Title");
        assert_eq!(h.related_rows(11, 7)[0].1, "English Dep");

        // Switch UI language to schinese: stale localized titles are cleared.
        h.set_language("schinese");
        assert!(h.detail(11, 7).unwrap().title.is_empty());
        assert!(h.related_rows(11, 7)[0].1.is_empty());

        // Late pre-switch English reply is ignored.
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(),
            file_id: 7,
            result: Ok(Item {
                entry: FileEntry { title: "Late English".into(), ..file(7, 11) },
                subscribed: true,
                ..Default::default()
            }),
        }));
        assert!(h.detail(11, 7).unwrap().title.is_empty());

        // Fresh schinese reply populates the localized title cleanly.
        h.fixture_item(&Event::Hub(Response::Item {
            language: "schinese".into(),
            file_id: 7,
            result: Ok(Item {
                entry: FileEntry { title: "中文标题".into(), ..file(7, 11) },
                subscribed: true,
                required: vec![FileEntry { title: "中文依赖".into(), ..file(8, 11) }],
                ..Default::default()
            }),
        }));
        assert_eq!(h.detail(11, 7).unwrap().title, "中文标题");
        assert_eq!(h.related_rows(11, 7)[0].1, "中文依赖");
    }

    fn search_test_request(
        h: &mut History, tab: WorkshopTab, online: bool, refresh: bool, page: u32, term: &str,
    ) -> u64 {
        let Some(Command::QueryNativeWorkshop { request_id, app_id: 620, query_type, page: got_page, search, .. }) =
            h.list_query_command(620, tab, "english", online, refresh)
        else { panic!("missing expected Workshop query"); };
        assert_eq!(got_page, page);
        assert_eq!(search, term);
        assert_eq!(query_type, match tab {
            WorkshopTab::Browse => h.sort.query().0,
            WorkshopTab::Subscribed => client::workshop::WORKSHOP_QUERY_SUBSCRIBED,
            WorkshopTab::History => unreachable!(),
        });
        request_id
    }

    fn search_test_result(request_id: u64, id: u64) -> Event {
        Event::WorkshopResults { request_id, total: 180, items: vec![WorkshopEntry {
            id, title: "Test listing".into(), preview: None, description: String::new(),
            size: 0, subscriptions: 0, favorited: 0, updated: 0, votes_up: 0, votes_down: 0, tags: vec![],
        }] }
    }

    #[test]
    fn w53_subscribed_reconnect_restores_only_the_accepted_page() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Subscribed);
        let mut bp = BigPicture::default();
        bp.workshop.bind(owner);
        bp.workshop.set_language("english");
        bp.workshop.observe_detail_epoch(owner, 12);
        bp.open(Page::GameManage(app), 1.0);
        let opener = management_row_id(owner, app);
        assert!(navigate_subscribed(&mut bp, owner, app, opener, 2.0));

        bp.workshop.search_text = "portal".into();
        bp.workshop.apply_catalog_search(CatalogSearchAction::Submit);
        bp.workshop.dependency_filter = DependencyFilter::Missing;
        bp.workshop.sub_page = 4;
        let accepted = search_test_request(&mut bp.workshop, tab, true, false, 4, "portal");
        bp.workshop.event(&search_test_result(accepted, 404));
        assert_eq!(bp.workshop.sub_resume_page, Some(4));
        bp.workshop.browse_page = 2;
        let browse_accepted = search_test_request(
            &mut bp.workshop, WorkshopTab::Browse, true, false, 2, "portal",
        );
        bp.workshop.event(&search_test_result(browse_accepted, 202));
        bp.workshop.sub_page = 5;
        let pending_page = search_test_request(&mut bp.workshop, tab, true, true, 5, "portal");

        bp.workshop.event(&Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 1 }));
        bp.workshop.event(&search_test_result(pending_page, 505));
        assert!(bp.workshop.list_query_command(app, tab, "english", false, true).is_none());
        // Actor reconnect order: Online, same-owner LoggedIn echo, new
        // transport launch epoch. This is not a standalone fresh login.
        bp.workshop.event(&Event::Link(client::Link::Online));
        // Even a frame between these ordered actor events must issue only
        // page 4 and keep its new ticket when LoggedIn is echoed.
        let recovered = search_test_request(&mut bp.workshop, tab, true, false, 4, "portal");
        bp.workshop.event(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        bp.workshop.event(&Event::LaunchEpoch { owner, epoch: 13 });
        bp.workshop.event(&search_test_result(pending_page, 506));
        assert!(bp.workshop.sub_items.is_empty());
        assert_eq!(bp.workshop.sub_total, 0);
        assert_eq!(bp.workshop.sub_revision, 0);
        assert_eq!(bp.workshop.active_tab, tab);
        assert_eq!(bp.workshop.dependency_filter, DependencyFilter::Missing);
        assert_eq!(bp.workshop.browse_page, 2);
        assert!(bp.workshop.browse_receipt.needs_initial_load());
        assert!(bp.workshop.browse_items.is_empty());
        assert_eq!(bp.workshop.sub_receipt.shown_page(), None);
        assert_eq!(shown_catalog_pager(bp.workshop.sub_receipt.shown_page(), bp.workshop.sub_total), None);
        assert!(recovered > pending_page);
        bp.workshop.event(&Event::WorkshopQueryFailed { request_id: pending_page, error: "late".into() });
        assert!(bp.workshop.sub_receipt.loading() && !bp.workshop.sub_receipt.failed());
        bp.workshop.event(&Event::WorkshopResults { request_id: recovered, total: 76, items: vec![] });
        assert!(bp.workshop.sub_receipt.needs_initial_load(), "shrink requires proof of the surviving page");
        let surviving = search_test_request(&mut bp.workshop, tab, true, false, 3, "portal");
        bp.workshop.event(&Event::WorkshopResults { request_id: surviving, total: 76, items: vec![] });
        assert_eq!(bp.workshop.sub_receipt.shown_page(), Some(3));
        assert_eq!(shown_catalog_pager(bp.workshop.sub_receipt.shown_page(), bp.workshop.sub_total), Some(3));

        bp.back(3.0);
        assert_eq!(bp.page(), Page::GameManage(app));
        assert_eq!(bp.focus.current, Some(opener));
        assert!(navigate_subscribed(&mut bp, owner, app, opener, 4.0));
        let revisit = search_test_request(&mut bp.workshop, tab, true, false, 3, "portal");
        assert!(revisit > surviving);
        bp.workshop.event(&search_test_result(revisit, 303));

        bp.workshop.event(&Event::Link(client::Link::Offline));
        bp.workshop.search_text = "different".into();
        bp.workshop.apply_catalog_search(CatalogSearchAction::Submit);
        bp.workshop.event(&Event::Link(client::Link::Online));
        bp.workshop.event(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        bp.workshop.event(&Event::LaunchEpoch { owner, epoch: 14 });
        let changed = search_test_request(&mut bp.workshop, tab, true, false, 1, "different");
        assert!(changed > revisit);

        // A standalone epoch or login is not the actor's reconnect echo.
        bp.workshop.sub_page = 4;
        let before_epoch = search_test_request(&mut bp.workshop, tab, true, true, 4, "different");
        bp.workshop.event(&search_test_result(before_epoch, 408));
        assert_eq!(bp.workshop.sub_resume_page, Some(4));
        bp.workshop.event(&Event::LaunchEpoch { owner, epoch: 15 });
        assert!(bp.workshop.sub_resume_page.is_none());
        assert_eq!(bp.workshop.sub_page, 1);
        bp.workshop.sub_page = 4;
        let before_login = search_test_request(&mut bp.workshop, tab, true, false, 4, "different");
        // Neither the superseded page-one reply nor a duplicate accepted reply can
        // display stale rows or steal the new epoch's ticket.
        for stale in [changed, before_epoch] {
            bp.workshop.event(&search_test_result(stale, 999));
        }
        assert!(bp.workshop.sub_receipt.loading() && bp.workshop.sub_receipt.shown_page().is_none());
        assert!(bp.workshop.sub_items.is_empty() && bp.workshop.sub_resume_page.is_none());
        bp.workshop.event(&search_test_result(before_login, 409));
        assert_eq!(bp.workshop.sub_resume_page, Some(4));
        bp.workshop.event(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        bp.workshop.reset_catalog_for_app(app);
        assert!(bp.workshop.sub_resume_page.is_none());
        assert_eq!(bp.workshop.sub_page, 1);
        bp.workshop.reset_catalog_for_app(app + 1);
        bp.workshop.set_language("schinese");
        assert!(matches!(bp.workshop.list_query_command(app + 1, tab, "schinese", true, false),
            Some(Command::QueryNativeWorkshop { app_id, page: 1, ref search, .. })
                if app_id == app + 1 && search.is_empty()));
    }

    #[test]
    fn m57g_browse_detail_prefers_the_accepted_current_catalog_row() {
        let (owner, app, item) = (41, 620, 404);
        let mut h = History::default();
        h.bind(owner);
        h.reset_catalog_for_app(app);
        let samples = |request_id, title: &str| Event::WorkshopResults {
            request_id,
            total: 1,
            items: vec![WorkshopEntry {
                id: item,
                title: title.into(),
                ..Default::default()
            }],
        };
        let old_sub = search_test_request(&mut h, WorkshopTab::Subscribed, true, false, 1, "");
        h.event(&samples(old_sub, "Earlier subscribed listing"));
        let old_browse = search_test_request(&mut h, WorkshopTab::Browse, true, false, 1, "");
        assert!(h.set_browse_sort(WorkshopSort::Recent));
        let sort = search_test_request(&mut h, WorkshopTab::Browse, true, false, 1, "");
        h.event(&samples(sort, "Current browse listing"));
        h.event(&samples(old_browse, "Retired browse listing"));
        assert_eq!(
            h.catalog_entry(app, item).map(|row| row.title.as_str()),
            Some("Current browse listing")
        );
        assert_eq!(h.catalog_entry(app + 1, item).map(|row| row.id), None);
        assert_eq!(h.catalog_entry(app, item + 1).map(|row| row.id), None);
        h.active_tab = WorkshopTab::Subscribed;
        assert_eq!(
            h.catalog_entry(app, item).map(|row| row.title.as_str()),
            Some("Earlier subscribed listing")
        );
        assert_eq!(h.is_subscribed_in_view(app, item), Some(true));
    }

    fn m57g_browse_reconnect_with_detail() -> (Box<BigPicture>, u64) {
        let (owner, app, tab) = (41, 620, WorkshopTab::Browse);
        let mut bp = Box::<BigPicture>::default();
        bp.workshop.bind(owner);
        bp.workshop.set_language("english");
        bp.workshop.observe_detail_epoch(owner, 12);
        bp.workshop.reset_catalog_for_app(app);
        bp.workshop.set_browse_sort(WorkshopSort::Recent);
        bp.workshop.search_text = "maps".into();
        bp.workshop
            .apply_catalog_search(CatalogSearchAction::Submit);
        bp.workshop.browse_page = 2;
        let old = search_test_request(&mut bp.workshop, tab, true, false, 2, "maps");
        bp.workshop.event(&m42h_results(old, 34, &[70, 74, 75]));
        bp.open(Page::Workshop(owner, app, None), 1.0);
        bp.workshop.catalog_fallback_neighbor = Some((owner, app, 74, 70));
        open_catalog_detail(
            &mut bp,
            tab,
            2,
            ListAnchor {
                owner,
                app,
                item: 74,
                neighbor: Some(75),
            },
            2.0,
        );
        bp.workshop.event(&Event::Link(client::Link::Offline));
        bp.workshop.event(&Event::Link(client::Link::Online));
        bp.workshop.event(&Event::LoggedIn {
            steam_id: owner,
            account: "fixture".into(),
        });
        bp.workshop.event(&Event::LaunchEpoch { owner, epoch: 13 });
        (bp, old)
    }

    #[test]
    fn m57g_browse_back_waits_for_fresh_page_then_reveals_exact_opener() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Browse);
        let back = Id::unique(("ws-back", owner, app, None::<u64>));
        for (rows, restored) in [
            (&[80, 75, 74][..], Some(74)),
            (&[80, 75][..], Some(75)),
            (&[80, 70][..], Some(70)),
            (&[80][..], None),
            (&[][..], None),
        ] {
            let (mut bp, old) = m57g_browse_reconnect_with_detail();
            assert_eq!(bp.workshop.browse_resume_page, Some(2));
            assert_eq!(bp.workshop.browse_receipt.shown_page(), None);
            assert!(bp.workshop.browse_items.is_empty());
            assert_eq!(bp.workshop.catalog_entry(app, 74).map(|row| row.id), None);
            assert_eq!(bp.workshop.is_subscribed_in_view(app, 74), None);
            if rows.contains(&74) {
                bp.back(3.0);
            } else {
                workshop_toolbar_back(&mut bp, owner, app, Some(74), 3.0);
            }
            assert_eq!(bp.page(), Page::Workshop(owner, app, None));
            let fresh = search_test_request(&mut bp.workshop, tab, true, false, 2, "maps");
            assert!(fresh > old);
            bp.workshop.event(&m42h_results(old, 34, &[999]));
            assert!(bp.workshop.browse_items.is_empty());
            assert_eq!(
                reconcile_catalog_focus(&mut bp, (tab, owner, app), &[], back, true),
                (false, None)
            );
            assert_eq!(bp.focus.current, Some(back));
            bp.workshop.event(&m42h_results(fresh, 34, rows));
            assert_eq!(
                reconcile_catalog_focus(&mut bp, (tab, owner, app), rows, back, false),
                (false, None)
            );
            assert_eq!(
                reconcile_catalog_focus(&mut bp, (tab, owner, app), rows, back, true),
                (true, restored)
            );
            assert_eq!(
                bp.focus.current,
                Some(restored.map_or(back, |id| catalog_row_id(owner, app, tab, id)))
            );
            assert!(bp.focus.moved && !bp.focus.by_pointer);
            assert_eq!(
                reconcile_catalog_focus(&mut bp, (tab, owner, app), rows, back, true),
                (false, None)
            );
        }
    }

    #[test]
    fn m57g_browse_changed_term_or_sort_retires_opener_and_empty_can_refresh() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Browse);
        let back = Id::unique(("ws-back", owner, app, None::<u64>));
        for clear in [false, true] {
            let (mut bp, old) = m57g_browse_reconnect_with_detail();
            bp.back(3.0);
            assert!(bp.workshop.catalog_reconnect_return.is_some());
            let old_retry = search_test_request(&mut bp.workshop, tab, true, false, 2, "maps");
            let term = if clear {
                bp.workshop.apply_catalog_search(CatalogSearchAction::Clear);
                ""
            } else {
                assert!(bp.workshop.set_browse_sort(WorkshopSort::TopRated));
                "maps"
            };
            assert!(bp.workshop.catalog_reconnect_return.is_none());
            let current = search_test_request(&mut bp.workshop, tab, true, false, 1, term);
            for stale in [old, old_retry] {
                bp.workshop.event(&m42h_results(stale, 34, &[74]));
            }
            assert!(bp.workshop.browse_receipt.loading() && bp.workshop.browse_items.is_empty());
            bp.workshop.event(&m42h_results(current, 0, &[]));
            assert_eq!(bp.workshop.browse_receipt.shown_page(), Some(1));
            let refresh = search_test_request(&mut bp.workshop, tab, true, true, 1, term);
            assert!(refresh > current);
            bp.workshop.event(&m42h_results(refresh, 1, &[74]));
            assert_eq!(
                reconcile_catalog_focus(&mut bp, (tab, owner, app), &[74], back, true),
                (false, None)
            );
            assert_eq!(bp.workshop.browse_items[0].id, 74);
        }
    }

    #[test]
    fn m57g_reconnect_bookmark_never_crosses_catalog_tab_or_account() {
        let (owner, app, browse, sub) = (41, 620, WorkshopTab::Browse, WorkshopTab::Subscribed);
        let back = Id::unique(("ws-back", owner, app, None::<u64>));
        let (mut bp, _) = m57g_browse_reconnect_with_detail();
        let old = bp.workshop.catalog_reconnect_return.unwrap();
        let lookup = |s: &mut BigPicture, tab| {
            reconcile_catalog_focus(s, (tab, owner, app), &[74], back, true)
        };
        bp.back(3.0);
        step_workshop_tab(&mut bp, owner, app, true);
        assert_eq!(bp.workshop.active_tab, sub);
        assert!(bp.workshop.catalog_reconnect_return.is_none());
        // A second recovery seeing an old carried bookmark must never
        // reuse it for a different tab with the same owner/app/page.
        bp.workshop.catalog_reconnect_return = Some(old);
        bp.workshop.sub_resume_page = Some(2);
        bp.workshop.event(&Event::Link(client::Link::Offline));
        bp.workshop.event(&Event::Link(client::Link::Online));
        assert!(bp.workshop.catalog_reconnect_return.is_none());
        assert_eq!(lookup(&mut bp, sub), (false, None));

        let (mut bp, _) = m57g_browse_reconnect_with_detail();
        bp.workshop.event(&Event::LoggedIn {
            steam_id: owner + 1,
            account: "different".into(),
        });
        assert!(bp.workshop.catalog_reconnect_return.is_none());
        assert_eq!(lookup(&mut bp, browse), (false, None));
    }

    #[test]
    fn m57g_subscribed_bookmark_keeps_the_same_return_contract() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Subscribed);
        let mut bp = Box::<BigPicture>::default();
        bp.workshop.bind(owner);
        bp.workshop.set_language("english");
        bp.workshop.observe_detail_epoch(owner, 12);
        bp.workshop.reset_catalog_for_app(app);
        bp.workshop.active_tab = tab;
        bp.workshop.sub_page = 3;
        let old = search_test_request(&mut bp.workshop, tab, true, false, 3, "");
        bp.workshop.event(&m42h_results(old, 61, &[74]));
        bp.open(Page::Workshop(owner, app, None), 1.0);
        open_catalog_detail(
            &mut bp,
            tab,
            3,
            ListAnchor {
                owner,
                app,
                item: 74,
                neighbor: None,
            },
            2.0,
        );
        bp.workshop.event(&Event::Link(client::Link::Offline));
        bp.workshop.event(&Event::Link(client::Link::Online));
        bp.workshop.event(&Event::LoggedIn {
            steam_id: owner,
            account: "fixture".into(),
        });
        bp.workshop.event(&Event::LaunchEpoch { owner, epoch: 13 });
        bp.back(3.0);
        let back = Id::unique(("ws-back", owner, app, None::<u64>));
        let fresh = search_test_request(&mut bp.workshop, tab, true, false, 3, "");
        bp.workshop.event(&m42h_results(old, 61, &[74]));
        assert_eq!(bp.workshop.is_subscribed_in_view(app, 74), None);
        assert_eq!(
            reconcile_catalog_focus(&mut bp, (tab, owner, app), &[], back, true),
            (false, None)
        );
        bp.workshop.event(&m42h_results(fresh, 61, &[74]));
        assert_eq!(bp.workshop.is_subscribed_in_view(app, 74), Some(true));
        assert_eq!(
            reconcile_catalog_focus(&mut bp, (tab, owner, app), &[74], back, true),
            (true, Some(74))
        );
    }

    #[test]
    fn w53_browse_reconnect_restores_only_the_accepted_page() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Browse);
        let mut bp = BigPicture::default();
        bp.workshop.bind(owner);
        bp.workshop.set_language("english");
        bp.workshop.observe_detail_epoch(owner, 12);
        bp.workshop.reset_catalog_for_app(app);
        assert!(bp.workshop.set_browse_sort(WorkshopSort::Recent));
        bp.workshop.browse_page = 4;
        let accepted = search_test_request(&mut bp.workshop, tab, true, false, 4, "");
        bp.workshop.event(&search_test_result(accepted, 404));

        // Use the same navigation helper as the drawn Next Page control.
        let Some(Command::QueryNativeWorkshop { request_id: pending, page: 5, .. }) =
            step_catalog_page(&mut bp, app, tab, "english", true, 1)
        else { panic!("missing Browse page turn"); };
        bp.workshop.catalog_return = Some((tab, 4, ListAnchor {
            owner, app, item: 404, neighbor: None,
        }));
        assert_eq!(bp.workshop.browse_receipt.shown_page(), Some(4));
        bp.workshop.event(&Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 1 }));
        bp.workshop.event(&search_test_result(pending, 505));
        assert!(bp.workshop.list_query_command(app, tab, "english", false, true).is_none());

        bp.workshop.event(&Event::Link(client::Link::Online));
        assert_eq!(bp.workshop.active_tab, tab);
        assert_eq!(bp.workshop.sort, WorkshopSort::Recent);
        assert!(bp.workshop.catalog_return.is_none() && bp.workshop.catalog_focus.is_none());
        assert!(bp.workshop.browse_items.is_empty());
        assert_eq!((bp.workshop.browse_total, bp.workshop.browse_revision), (0, 0));
        assert_eq!(bp.workshop.browse_receipt.shown_page(), None);
        assert!(bp.workshop.sub_receipt.needs_initial_load());
        let restored = search_test_request(&mut bp.workshop, tab, true, false, 4, "");
        assert!(restored > pending);

        // The actor's same-account recovery echo must not discard the
        // request issued by a frame between these ordered events.
        bp.workshop.event(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        bp.workshop.event(&Event::LaunchEpoch { owner, epoch: 13 });
        bp.workshop.event(&search_test_result(pending, 506));
        bp.workshop.event(&Event::WorkshopQueryFailed { request_id: pending, error: "late".into() });
        assert!(bp.workshop.browse_receipt.loading() && !bp.workshop.browse_receipt.failed());
        assert!(bp.workshop.list_query_command(app, tab, "english", true, true).is_none());
        assert!(bp.workshop.browse_items.is_empty());

        bp.workshop.event(&Event::WorkshopQueryFailed { request_id: restored, error: "offline".into() });
        assert!(bp.workshop.browse_receipt.failed());
        assert!(bp.workshop.list_query_command(app, tab, "english", true, false).is_none());
        let retry = search_test_request(&mut bp.workshop, tab, true, true, 4, "");
        bp.workshop.event(&Event::WorkshopResults { request_id: retry, total: 76, items: vec![] });
        assert!(bp.workshop.browse_receipt.needs_initial_load());
        assert_eq!(bp.workshop.browse_receipt.shown_page(), None);
        let surviving = search_test_request(&mut bp.workshop, tab, true, false, 3, "");
        bp.workshop.event(&Event::WorkshopResults { request_id: surviving, total: 76, items: vec![] });
        assert_eq!(bp.workshop.browse_receipt.shown_page(), Some(3));
        assert_eq!(shown_catalog_pager(bp.workshop.browse_receipt.shown_page(), bp.workshop.browse_total), Some(3));
    }

    #[test]
    fn w53_browse_reconnect_page_intent_is_retired_on_scope_changes() {
        let (owner, app, tab) = (41, 620, WorkshopTab::Browse);
        // Same-term refresh is intentionally not a scope change. These are
        // the actual entry points for the five changed query dimensions and
        // the two distinct fresh-login transitions.
        for change in ["owner", "app", "term", "sort", "language", "login", "epoch"] {
            let mut h = History::default();
            h.bind(owner);
            h.set_language("english");
            h.observe_detail_epoch(owner, 12);
            h.reset_catalog_for_app(app);
            h.set_browse_sort(WorkshopSort::Recent);
            h.browse_page = 4;
            let accepted = search_test_request(&mut h, tab, true, false, 4, "");
            h.event(&search_test_result(accepted, 404));

            let (mut request_app, mut language) = (app, "english");
            h.event(&Event::Link(client::Link::Offline));
            match change {
                "owner" => {
                    h.event(&Event::LoggedIn { steam_id: owner + 1, account: "other".into() });
                    h.reset_catalog_for_app(app);
                }
                "app" => { request_app += 1; h.reset_catalog_for_app(request_app); }
                "term" => {
                    h.search_text = "portal".into();
                    h.apply_catalog_search(CatalogSearchAction::Submit);
                }
                "sort" => { assert!(h.set_browse_sort(WorkshopSort::TopRated)); }
                // Let the real command entry point observe the locale change.
                "language" => { language = "schinese"; }
                "login" => {
                    h.event(&Event::LoggedIn { steam_id: owner, account: "fresh".into() });
                    h.reset_catalog_for_app(app);
                }
                "epoch" => h.observe_detail_epoch(owner, 13),
                _ => unreachable!(),
            }
            h.event(&Event::Link(client::Link::Online));
            let Some(Command::QueryNativeWorkshop { request_id, page, app_id, .. }) =
                h.list_query_command(request_app, tab, language, true, false)
            else { panic!("missing first Browse query after {change}"); };
            assert_eq!(page, 1, "{change}");
            assert_eq!(app_id, request_app);
            assert!(request_id > accepted && h.browse_resume_page.is_none());
            h.event(&search_test_result(accepted, 999));
            assert!(h.browse_items.is_empty() && h.browse_receipt.loading());
        }
    }

    #[test]
    fn w11_workshop_clear_retires_both_pages_and_interleaved_receipts() {
        let (browse, sub) = (WorkshopTab::Browse, WorkshopTab::Subscribed);
        let mut h = History::default();
        h.bind(41);
        h.set_language("english");
        h.reset_catalog_for_app(620);
        h.search_text = "  portal  ".into();
        h.search_osk_open = true;
        h.apply_catalog_search(CatalogSearchAction::Submit);
        assert_eq!(h.submitted_search, "portal");
        assert!(!h.search_osk_open);

        (h.browse_page, h.sub_page) = (3, 5);
        let old_b = search_test_request(&mut h, browse, true, false, 3, "portal");
        let old_s = search_test_request(&mut h, sub, true, false, 5, "portal");
        h.event(&search_test_result(old_b, 301));
        h.event(&search_test_result(old_s, 501));
        h.catalog_return = Some((sub, 5, ListAnchor { owner: 41, app: 620, item: 501, neighbor: None }));
        h.sub_page = 6;
        let failed_s = search_test_request(&mut h, sub, true, true, 6, "portal");
        h.event(&Event::WorkshopQueryFailed { request_id: failed_s, error: "old failure".into() });
        assert!(h.sub_receipt.failed());
        h.browse_page = 4;
        let late_b = search_test_request(&mut h, browse, true, true, 4, "portal");
        let late_s = search_test_request(&mut h, sub, true, true, 6, "portal");

        // Same transaction used by native pointer/DPAD Clear. Nothing may
        // compare against an already erased committed term.
        h.apply_catalog_search(CatalogSearchAction::Clear);
        assert!(h.search_text.is_empty() && h.submitted_search.is_empty());
        assert_eq!((h.browse_page, h.sub_page), (1, 1));
        assert_eq!((h.browse_total, h.sub_total), (0, 0));
        assert!(h.browse_items.is_empty() && h.sub_items.is_empty());
        assert!(!h.browse_receipt.failed() && !h.sub_receipt.failed());
        assert!(h.catalog_return.is_none());

        let new_b = search_test_request(&mut h, browse, true, true, 1, "");
        assert!(h.list_query_command(620, browse, "english", true, false).is_none());
        assert!(h.sub_receipt.needs_initial_load());
        h.event(&Event::WorkshopQueryFailed { request_id: late_b, error: "late".into() });
        h.event(&search_test_result(late_s, 999));
        h.event(&search_test_result(old_b, 998));
        assert!(h.browse_receipt.loading() && !h.browse_receipt.failed());
        assert!(h.sub_items.is_empty() && h.browse_items.is_empty());

        let new_s = search_test_request(&mut h, sub, true, false, 1, "");
        h.event(&search_test_result(new_s, 101));
        h.event(&search_test_result(late_b, 997));
        h.event(&search_test_result(new_b, 100));
        assert_eq!(h.browse_items[0].id, 100);
        assert_eq!(h.sub_items[0].id, 101);
        assert_eq!((h.browse_receipt.shown_page(), h.sub_receipt.shown_page()), (Some(1), Some(1)));
    }

    #[test]
    fn w11_workshop_offline_search_resumes_only_visible_tab_and_keeps_same_term_refresh() {
        let (browse, sub) = (WorkshopTab::Browse, WorkshopTab::Subscribed);
        let mut h = History::default();
        h.bind(41);
        h.set_language("english");
        h.reset_catalog_for_app(620);
        h.active_tab = sub;
        h.sort = WorkshopSort::Recent;
        h.search_text = "portal".into();
        h.apply_catalog_search(CatalogSearchAction::Submit);
        (h.browse_page, h.sub_page) = (2, 4);
        let old_b = search_test_request(&mut h, browse, true, false, 2, "portal");
        let old_s = search_test_request(&mut h, sub, true, false, 4, "portal");
        h.event(&search_test_result(old_b, 200));
        h.event(&search_test_result(old_s, 400));
        h.event(&Event::Link(client::Link::Offline));
        h.search_text = "  paint  ".into();
        h.search_osk_open = true;
        h.apply_catalog_search(CatalogSearchAction::Submit);
        assert!(h.list_query_command(620, sub, "english", false, true).is_none());
        h.event(&search_test_result(old_s, 999));
        assert_eq!((h.browse_page, h.sub_page), (1, 1));
        assert!(h.browse_items.is_empty() && h.sub_items.is_empty());

        // Both normal in-session reconnect and same-user fresh login followed
        // by Link::Online preserve only the current query intent.
        h.event(&Event::LoggedIn { steam_id: 41, account: "fixture".into() });
        h.event(&Event::Link(client::Link::Online));
        assert_eq!((h.active_tab, h.sort), (sub, WorkshopSort::Recent));
        let recovered_tab = h.active_tab;
        let new_s = search_test_request(&mut h, recovered_tab, true, false, 1, "paint");
        assert!(new_s > old_s);
        assert!(h.list_query_command(620, sub, "english", true, false).is_none());
        assert!(h.browse_receipt.needs_initial_load());
        h.event(&search_test_result(old_b, 999));
        h.event(&search_test_result(new_s, 100));
        assert_eq!(h.sub_items[0].id, 100);
        let new_b = search_test_request(&mut h, browse, true, false, 1, "paint");
        h.event(&search_test_result(new_b, 101));

        h.browse_page = 2;
        let b2 = search_test_request(&mut h, browse, true, true, 2, "paint");
        h.event(&search_test_result(b2, 202));
        let anchor = ListAnchor { owner: 41, app: 620, item: 202, neighbor: None };
        h.catalog_return = Some((browse, 2, anchor));
        h.search_text = "paint".into();
        h.apply_catalog_search(CatalogSearchAction::Submit);
        assert_eq!(h.browse_receipt.shown_page(), Some(2));
        assert_eq!(h.browse_resume_page, Some(2));
        assert_eq!(h.sub_receipt.shown_page(), Some(1));
        assert_eq!(catalog_return_target(h.catalog_return.unwrap().2, &[202]), Some(202));
        let refresh = search_test_request(&mut h, browse, true, true, 2, "paint");
        assert!(h.list_query_command(620, browse, "english", true, true).is_none());
        h.event(&search_test_result(refresh, 203));
        assert_eq!(h.browse_items[0].id, 203);
        assert_eq!(h.sub_items[0].id, 100);

        h.event(&Event::Link(client::Link::Offline));
        h.event(&Event::LoggedIn { steam_id: 42, account: "fixture".into() });
        h.event(&Event::Link(client::Link::Online));
        assert_eq!(h.owner, 42);
        assert!(h.submitted_search.is_empty() && h.catalog_return.is_none());
        assert!(h.list_query_command(620, browse, "english", true, false).is_none());
    }

    #[test]
    fn interactive_tabs_queries_results_and_formatting() {
        assert_eq!(WorkshopTab::Browse.next(), WorkshopTab::Subscribed);
        assert_eq!(WorkshopTab::Subscribed.next(), WorkshopTab::History);
        assert_eq!(WorkshopTab::History.next(), WorkshopTab::Browse);
        assert_eq!(WorkshopTab::Browse.prev(), WorkshopTab::History);

        assert_eq!(WorkshopSort::Popular.query(), (3, 7));
        assert_eq!(WorkshopSort::Recent.query(), (1, 0));
        assert_eq!(WorkshopSort::TopRated.query(), (0, 0));
        assert_eq!(WorkshopSort::MostSubscribed.query(), (9, 0));

        assert_eq!(format_bytes(0), "");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(catalog_page_count(0), 1);
        assert_eq!(catalog_page_count(30), 1);
        assert_eq!(catalog_page_count(31), 2);
        assert_eq!(clean_description(" \u{202e}Hello\n\tWorld "), "Hello World");

        let mut h = History::default();
        h.bind(41);
        h.reset_catalog_for_app(620);
        h.submitted_search = "portal".into();

        // Browse tab emits standard query_type; Subscribed emits WORKSHOP_QUERY_SUBSCRIBED.
        let browse_cmd = h.build_query_command(620, WorkshopTab::Browse, "english").unwrap();
        let browse_req = match browse_cmd {
            Command::QueryNativeWorkshop { request_id, app_id, query_type, search, .. } => {
                assert_eq!(app_id, 620);
                assert_eq!(query_type, 3);
                assert_eq!(search, "portal");
                request_id
            }
            other => panic!("unexpected command: {other:?}"),
        };
        let sub_cmd = h.build_query_command(620, WorkshopTab::Subscribed, "english").unwrap();
        let sub_req = match sub_cmd {
            Command::QueryNativeWorkshop { request_id, app_id, query_type, .. } => {
                assert_eq!(app_id, 620);
                assert_eq!(query_type, client::workshop::WORKSHOP_QUERY_SUBSCRIBED);
                request_id
            }
            other => panic!("unexpected command: {other:?}"),
        };
        assert!(h.build_query_command(620, WorkshopTab::History, "english").is_none());

        let sample = WorkshopEntry {
            id: 777,
            title: "Portal Co-op Map".into(),
            preview: None,
            description: "Fun test chamber".into(),
            size: 4096,
            subscriptions: 12,
            favorited: 3,
            updated: 99,
            votes_up: 10,
            votes_down: 1,
            tags: vec![],
        };
        h.event(&Event::WorkshopResults { request_id: browse_req, total: 1, items: vec![sample.clone()] });
        assert_eq!(h.browse_items.len(), 1);
        assert!(!h.browse_receipt.loading());
        assert_eq!(h.browse_receipt.shown_page(), Some(1));

        h.event(&Event::WorkshopResults { request_id: sub_req, total: 1, items: vec![sample] });
        assert_eq!(h.sub_items.len(), 1);
        assert_eq!(h.is_subscribed_in_view(620, 777), Some(true));

        // A failed page keeps the last successful page; a late result cannot
        // overwrite either the retained rows or a later locale.
        h.browse_page = 2;
        let Some(Command::QueryNativeWorkshop { request_id: second, .. }) =
            h.build_query_command(620, WorkshopTab::Browse, "english") else { panic!("missing page 2") };
        assert_eq!(h.browse_receipt.shown_page(), Some(1));
        h.event(&Event::WorkshopQueryFailed { request_id: second, error: "offline".into() });
        h.event(&Event::WorkshopResults { request_id: second, total: 0, items: vec![] });
        assert!(h.browse_receipt.failed() && !h.browse_receipt.needs_initial_load());
        assert_eq!(h.browse_items[0].id, 777);
        let Some(Command::QueryNativeWorkshop { request_id: retry, page: 2, .. }) =
            h.build_query_command(620, WorkshopTab::Browse, "english") else { panic!("retry lost requested page") };
        h.set_language("schinese");
        h.event(&Event::WorkshopResults { request_id: retry, total: 2, items: vec![] });
        assert_eq!(h.browse_total, 0);
        assert!(h.browse_items.is_empty() && h.browse_receipt.needs_initial_load());
        assert!(h.sub_items.is_empty() && h.sub_receipt.needs_initial_load());

        // Switching to another app resets catalog state cleanly.
        h.reset_catalog_for_app(440);
        assert!(h.browse_items.is_empty());
        assert!(h.sub_items.is_empty());
        assert!(h.submitted_search.is_empty());
    }

    #[test]
    fn m46v_unsearched_subscribed_keeps_last_page_on_a_repeated_full_reply() {
        let mut h = History::default();
        h.bind(41);
        h.set_language("english");
        h.reset_catalog_for_app(620);
        let tab = WorkshopTab::Subscribed;
        h.active_tab = tab;
        let first_ids = (1..=30).collect::<Vec<_>>();
        let repeated = first_ids.iter().copied().rev().collect::<Vec<_>>();
        let next_ids = (30..=59).collect::<Vec<_>>();
        let reply = |request_id, total, ids: &[u64]| Event::WorkshopResults {
            request_id,
            total,
            items: ids.iter().map(|&id| WorkshopEntry {
                id, title: "Same title".into(), ..Default::default()
            }).collect(),
        };
        let first = search_test_request(&mut h, tab, true, false, 1, "");
        h.event(&reply(first, 60, &first_ids));
        let anchor = ListAnchor { owner: 41, app: 620, item: 30, neighbor: Some(29) };
        h.catalog_return = Some((tab, 1, anchor));

        h.sub_page = 2;
        let stale = search_test_request(&mut h, tab, true, true, 2, "");
        h.event(&reply(stale, 90, &repeated));
        assert!(h.sub_receipt.failed());
        assert_eq!((h.sub_receipt.shown_page(), h.sub_page), (Some(1), 1));
        assert_eq!((h.sub_revision, h.sub_total), (first, 60));
        assert_eq!(h.sub_items.iter().map(|item| item.id).collect::<Vec<_>>(), first_ids);
        assert_eq!(h.catalog_return, Some((tab, 1, anchor)));

        let refresh = search_test_request(&mut h, tab, true, true, 1, "");
        h.event(&reply(stale, 90, &repeated));
        assert!(h.sub_receipt.loading());
        h.event(&reply(refresh, 60, &first_ids));
        assert_eq!(h.sub_revision, refresh);

        h.sub_page = 2;
        let next = search_test_request(&mut h, tab, true, true, 2, "");
        h.event(&reply(next, 60, &next_ids));
        assert_eq!((h.sub_receipt.shown_page(), h.sub_revision), (Some(2), next));
        assert_eq!(h.sub_items.iter().map(|item| item.id).collect::<Vec<_>>(), next_ids);

        h.sub_page = 1;
        let back = search_test_request(&mut h, tab, true, true, 1, "");
        h.event(&reply(back, 60, &first_ids));
        assert_eq!((h.sub_receipt.shown_page(), h.sub_revision), (Some(1), back));
        assert_eq!(h.sub_items.iter().map(|item| item.id).collect::<Vec<_>>(), first_ids);
    }

    #[test]
    fn m49u_catalog_switch_keeps_scoped_transfer_and_retry_evidence_separate() {
        let (owner, a, b, old_item, new_item) = (41, 620, 730, 101, 202);
        let mut h = History::default();
        h.bind(owner);
        h.reset_catalog_for_app(a);
        h.active_tab = WorkshopTab::Subscribed;
        h.dependency_filter = DependencyFilter::Missing;
        h.search_text = "旧地图".into();
        h.apply_catalog_search(CatalogSearchAction::Submit);
        let request = |h: &mut History, app: AppId, term: &str| {
            let Some(Command::QueryNativeWorkshop { request_id, app_id, search, page, .. }) =
                h.list_query_command(app, WorkshopTab::Subscribed, "english", true, true)
            else {
                panic!("missing scoped query");
            };
            assert_eq!((app_id, search.as_str(), page), (app, term, 1));
            request_id
        };
        let result = |request_id, item| Event::WorkshopResults {
            request_id, total: 1, items: vec![WorkshopEntry { id: item, ..Default::default() }],
        };
        let success = |ticket: SyncTicket, item| Event::WorkshopSyncScoped {
            ticket, result: Ok(client::workshop::Report {
                downloaded: vec![(item, String::new())], failed: vec![],
            }),
        };

        let first = request(&mut h, a, "旧地图");
        h.event(&Event::WorkshopQueryFailed { request_id: first, error: "synthetic".into() });
        assert!(h.sub_receipt.failed());
        let old_query_retry = request(&mut h, a, "旧地图");
        let failed_transfer = h.begin_sync_fixture(a);
        h.event(&Event::WorkshopSyncScoped {
            ticket: failed_transfer.clone(),
            result: Ok(client::workshop::Report {
                downloaded: vec![],
                failed: vec![(old_item, String::new(), "synthetic".into())],
            }),
        });
        assert_eq!(h.detail(a, old_item).unwrap().download, Some(false));
        let a_retry = h.begin_sync_fixture(a);

        h.reset_catalog_for_app(b);
        assert_eq!(h.active_tab, WorkshopTab::Browse);
        assert_eq!(h.dependency_filter, DependencyFilter::All);
        assert_eq!(h.displayed_search(), "");
        h.active_tab = WorkshopTab::Subscribed;
        h.dependency_filter = DependencyFilter::Unknown;
        h.search_text = "new maps".into();
        h.apply_catalog_search(CatalogSearchAction::Submit);
        let current_query = request(&mut h, b, "new maps");
        h.event(&result(old_query_retry, old_item));
        h.event(&Event::WorkshopQueryFailed { request_id: old_query_retry, error: "late".into() });
        assert!(h.sub_receipt.loading());
        assert!(h.sub_items.is_empty());
        assert_eq!(h.is_subscribed_in_view(b, old_item), None);
        h.event(&result(current_query, new_item));
        assert_eq!(h.is_subscribed_in_view(b, new_item), Some(true));
        let b_sync = h.begin_sync_fixture(b);
        assert!(h.transfer_ticket(b, new_item).unwrap().same_attempt(&b_sync));
        // Late success from the failed attempt is not a new read or transfer.
        h.event(&success(failed_transfer, old_item));
        assert_eq!(h.detail(a, old_item).unwrap().download, Some(false));
        h.event(&success(a_retry, old_item));
        assert_eq!(h.detail(a, old_item).unwrap().download, Some(true));
        assert!(h.detail(b, old_item).is_none());
        assert!(h.transfer_ticket(b, new_item).unwrap().same_attempt(&b_sync));

        h.reset_catalog_for_app(a);
        assert_eq!(h.active_tab, WorkshopTab::Browse);
        assert_eq!(h.dependency_filter, DependencyFilter::All);
        assert_eq!(h.displayed_search(), "");
        h.active_tab = WorkshopTab::Subscribed;
        assert!(h.sub_items.is_empty());
        let a_return = request(&mut h, a, "");
        h.event(&result(current_query, new_item));
        assert!(h.sub_receipt.loading());
        h.event(&result(a_return, old_item));
        assert_eq!(h.sub_items.iter().map(|row| row.id).collect::<Vec<_>>(), [old_item]);
        assert_eq!(h.is_subscribed_in_view(a, old_item), Some(true));
        assert_eq!(h.detail(a, old_item).unwrap().download, Some(true));
        assert_eq!(h.transfer_ticket(a, old_item).map(SyncTicket::attempt), None);
        h.event(&success(b_sync, new_item));
        assert!(h.detail(a, new_item).is_none());
        assert_eq!(h.detail(b, new_item).unwrap().download, Some(true));
        assert_eq!(h.sub_revision, a_return);
    }

    #[test]
    fn m43h_workshop_retry_rebases_a_repeated_id_without_deduping_same_titles() {
        let mut h = History::default();
        h.bind(41);
        h.set_language("english");
        h.reset_catalog_for_app(620);
        h.active_tab = WorkshopTab::Subscribed;
        h.search_text = "portal".into();
        h.apply_catalog_search(CatalogSearchAction::Submit);
        let items = |ids: &[u64]| ids.iter().map(|&id| WorkshopEntry {
            id, title: "Portal".into(), ..Default::default()
        }).collect::<Vec<_>>();
        let reply = |request_id, ids: &[u64]| Event::WorkshopResults {
            request_id, total: 31, items: items(ids),
        };

        let first = search_test_request(&mut h, WorkshopTab::Subscribed, true, false, 1, "portal");
        let first_ids = (1..=30).collect::<Vec<_>>();
        h.event(&reply(first, &first_ids));
        assert_eq!(h.sub_receipt.shown_page(), Some(1));

        h.sub_page = 2;
        let failed = search_test_request(&mut h, WorkshopTab::Subscribed, true, true, 2, "portal");
        h.event(&Event::WorkshopQueryFailed { request_id: failed, error: "offline".into() });
        let retry = search_test_request(&mut h, WorkshopTab::Subscribed, true, true, 2, "portal");
        h.event(&reply(failed, &[30]));
        h.event(&Event::WorkshopQueryFailed { request_id: failed, error: "late".into() });
        assert!(h.sub_receipt.loading());
        assert_eq!(h.sub_page, 2);

        // A second independently valid scan can move id 30 to the next
        // page. The received page is not authoritative alongside the first.
        h.event(&reply(retry, &[30]));
        assert!(h.sub_receipt.failed());
        assert_eq!(h.sub_page, 1);
        assert_eq!(h.sub_receipt.shown_page(), Some(1));
        assert_eq!(h.sub_revision, first);
        assert_eq!(h.sub_items.iter().map(|item| item.id).collect::<Vec<_>>(), first_ids);
        assert_eq!(h.sub_total, 31);

        let refresh = search_test_request(&mut h, WorkshopTab::Subscribed, true, true, 1, "portal");
        let new_first = (1..=29).chain([31]).collect::<Vec<_>>();
        h.event(&reply(refresh, &new_first));
        assert_eq!(h.sub_items.iter().map(|item| item.id).collect::<Vec<_>>(), new_first);
        h.sub_page = 2;
        let next = search_test_request(&mut h, WorkshopTab::Subscribed, true, true, 2, "portal");
        h.event(&reply(next, &[30]));
        assert_eq!(h.sub_receipt.shown_page(), Some(2));
        assert_eq!(h.sub_items.iter().map(|item| item.id).collect::<Vec<_>>(), [30]);

        let superseded = search_test_request(&mut h, WorkshopTab::Subscribed, true, true, 2, "portal");
        h.active_tab = WorkshopTab::Browse;
        h.apply_catalog_search(CatalogSearchAction::Clear);
        let browse = search_test_request(&mut h, WorkshopTab::Browse, true, false, 1, "");
        h.active_tab = WorkshopTab::Subscribed;
        let blank = search_test_request(&mut h, WorkshopTab::Subscribed, true, false, 1, "");
        h.event(&Event::WorkshopQueryFailed { request_id: superseded, error: "old search".into() });
        h.event(&reply(superseded, &[30]));
        assert!(h.sub_receipt.loading());
        assert!(h.browse_receipt.loading());
        h.event(&reply(browse, &[30]));
        assert_eq!(h.browse_revision, browse);
        h.event(&reply(blank, &first_ids));
        assert_eq!(h.sub_receipt.shown_page(), Some(1));
        assert_eq!(h.sub_revision, blank);
    }

    #[test]
    fn m27u_workshop_subscribed_return_recovers_item_or_adjacent_across_filter_and_late_unsubscribe() {
        let mut h = History::default();
        h.bind(41);
        h.set_language("english");
        h.reset_catalog_for_app(620);
        h.active_tab = WorkshopTab::Subscribed;
        h.search_text = "portal".into();
        h.apply_catalog_search(CatalogSearchAction::Submit);

        let entry = |id| WorkshopEntry { id, title: format!("Portal {id}"), ..Default::default() };
        let req1 = search_test_request(&mut h, WorkshopTab::Subscribed, true, false, 1, "portal");
        // Duplicate workshop IDs and zero IDs in a result page are stripped.
        h.event(&Event::WorkshopResults {
            request_id: req1,
            total: 34,
            items: vec![entry(10), entry(20), entry(20), entry(30), entry(0), entry(40)],
        });
        let ids: Vec<_> = h.sub_items.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![10, 20, 30, 40]);
        assert_eq!(adjacent_neighbor(&ids, 30), Some(40));
        assert_eq!(secondary_neighbor(&ids, 30), Some(20));
        assert_eq!(secondary_neighbor(&ids, 10), None);
        assert_eq!(secondary_neighbor(&ids, 40), None);

        // Two-sided adjacent fallback: item -> next -> prev -> first -> None.
        let anchor = ListAnchor { owner: 41, app: 620, item: 30, neighbor: adjacent_neighbor(&ids, 30) };
        let fallback = secondary_neighbor(&ids, 30).map(|prev| (41, 620, 30, prev));
        assert_eq!(catalog_return_target_with_fallback(anchor, fallback, &[10, 20, 30, 40]), Some(30));
        assert_eq!(catalog_return_target_with_fallback(anchor, fallback, &[10, 20, 40]), Some(40));
        assert_eq!(catalog_return_target_with_fallback(anchor, fallback, &[10, 20]), Some(20));
        assert_eq!(catalog_return_target_with_fallback(anchor, fallback, &[10]), Some(10));
        assert_eq!(catalog_return_target_with_fallback(anchor, fallback, &[]), None);

        // Failed page turn leaves sub_page=2 while displayed page is still 1.
        // A late unsubscribe mutation syncs sub_page back to displayed page 1
        // even when no catalog_return bookmark is active.
        h.sub_page = 2;
        let failed_p2 = search_test_request(&mut h, WorkshopTab::Subscribed, true, true, 2, "portal");
        h.event(&Event::WorkshopQueryFailed { request_id: failed_p2, error: "timeout".into() });
        assert_eq!(h.sub_receipt.shown_page(), Some(1));
        assert_eq!(h.sub_page, 2);
        let unsub = h.fixture_attempt(620, 30, false);
        h.event(&Event::WorkshopMutationResult { ticket: unsub, result: Ok(()) });
        assert_eq!(h.sub_page, 1);
        assert!(h.sub_receipt.needs_initial_load());
        assert_eq!((h.sub_revision, h.sub_total), (0, 0));

        // Shrinking last page (page 2 -> page 1) clears stale revision/total
        // and retargets catalog_return to surviving page 1.
        h.sub_page = 2;
        h.catalog_return = Some((WorkshopTab::Subscribed, 2, anchor));
        h.catalog_fallback_neighbor = fallback;
        let p2 = search_test_request(&mut h, WorkshopTab::Subscribed, true, true, 2, "portal");
        h.event(&Event::WorkshopResults { request_id: p2, total: 2, items: vec![] });
        assert_eq!(h.sub_page, 1);
        assert_eq!((h.sub_revision, h.sub_total), (0, 0));
        assert!(h.sub_receipt.needs_initial_load());
        assert_eq!(h.catalog_return, Some((WorkshopTab::Subscribed, 1, anchor)));
        assert_eq!(h.catalog_fallback_neighbor, fallback);

        // Filter switch retires stale restore bookmarks cleanly.
        h.dependency_filter = DependencyFilter::Missing;
        h.forget_list_restore();
        assert!(h.catalog_return.is_none());
        assert!(h.catalog_fallback_neighbor.is_none());
    }

    #[test]
    fn m27u_workshop_touch_and_b_return_restore_focus_without_drift_after_late_refresh() {
        let mut bp = BigPicture::default();
        bp.workshop.bind(41);
        bp.workshop.set_language("english");
        bp.workshop.reset_catalog_for_app(620);
        bp.workshop.active_tab = WorkshopTab::Subscribed;
        bp.workshop.submitted_search = "portal".into();
        let list = Page::Workshop(41, 620, None);
        bp.open(list.clone(), 1.0);

        let ids = [10u64, 20, 30, 40];
        let anchor = ListAnchor { owner: 41, app: 620, item: 30, neighbor: adjacent_neighbor(&ids, 30) };
        bp.workshop.catalog_fallback_neighbor = secondary_neighbor(&ids, 30).map(|prev| (41, 620, 30, prev));
        open_catalog_detail(&mut bp, WorkshopTab::Subscribed, 1, anchor, 2.0);
        assert_eq!(bp.page(), Page::Workshop(41, 620, Some(30)));

        // Controller B return restores saved row focus and keeps bookmark until settled.
        bp.back(3.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(catalog_row_id(41, 620, WorkshopTab::Subscribed, 30)));
        let back_id = Id::unique(("ws-back", 41u64, 620u32, None::<u64>));
        let returned = take_catalog_return(
            &mut bp.workshop.catalog_return,
            (WorkshopTab::Subscribed, 41, 620),
            Some(1),
            bp.focus.current,
            back_id,
            true,
        ).unwrap();
        // Both item 30 and next 40 vanished on late refresh -> falls back to prev 20.
        let target = catalog_return_target_with_fallback(returned, bp.workshop.catalog_fallback_neighbor, &[10, 20]);
        assert_eq!(target, Some(20));
        recover_list_focus(&mut bp, catalog_row_id(41, 620, WorkshopTab::Subscribed, target.unwrap()));
        assert_eq!(bp.focus.current, Some(catalog_row_id(41, 620, WorkshopTab::Subscribed, 20)));
        assert!(!bp.focus.by_pointer);

        // Touch open + touch Back clears by_pointer and restores exact row focus.
        let anchor2 = ListAnchor { owner: 41, app: 620, item: 20, neighbor: Some(10) };
        open_catalog_detail(&mut bp, WorkshopTab::Subscribed, 1, anchor2, 4.0);
        bp.focus.by_pointer = true;
        bp.back(5.0);
        if bp.page() == list {
            bp.focus.by_pointer = false;
        }
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(catalog_row_id(41, 620, WorkshopTab::Subscribed, 20)));
        assert!(!bp.focus.by_pointer);
    }

    // Independent reconnect scenarios must not keep full UI owners in the libtest frame.
    #[inline(never)]
    fn m42h_managed_subscriptions() -> Box<BigPicture> {
        let mut bp = Box::<BigPicture>::default();
        bp.workshop.bind(41);
        bp.workshop.set_language("english");
        bp.open(Page::GameManage(620), 1.0);
        assert!(navigate_subscribed(&mut bp, 41, 620, management_row_id(41, 620), 2.0));
        bp
    }

    fn m42h_results(request_id: u64, total: u64, ids: &[u64]) -> Event {
        let items = ids.iter().map(|&id| {
            let Event::WorkshopResults { mut items, .. } = search_test_result(request_id, id)
                else { unreachable!() };
            items.pop().unwrap()
        }).collect();
        Event::WorkshopResults { request_id, total, items }
    }

    fn m42h_reconcile(bp: &mut BigPicture, back: Id, live: bool) -> (bool, Option<u64>) {
        let ids: Vec<_> = bp.workshop.sub_items.iter().map(|item| item.id).collect();
        reconcile_catalog_focus(bp, (WorkshopTab::Subscribed, 41, 620), &ids, back, live)
    }

    #[test]
    fn m42h_managed_return_waits_for_success_and_reveals_reordered_same_name_id() {
        let mut bp = m42h_managed_subscriptions();
        let tab = WorkshopTab::Subscribed;
        let list = Page::Workshop(41, 620, None);
        let back = Id::unique(("ws-back", 41u64, 620u32, None::<u64>));
        let row = catalog_row_id(41, 620, tab, 74);
        let twin = catalog_row_id(41, 620, tab, 75);
        let initial = search_test_request(&mut bp.workshop, tab, true, false, 1, "");
        bp.workshop.event(&m42h_results(initial, 3, &[80, 74, 75]));
        let anchor = ListAnchor { owner: 41, app: 620, item: 74, neighbor: Some(75) };
        bp.scroller("page").pos = 420.0;
        bp.scroller("page").target = 440.0;
        open_catalog_detail(&mut bp, tab, 1, anchor, 3.0);
        let refresh = search_test_request(&mut bp.workshop, tab, true, true, 1, "");
        workshop_toolbar_back(&mut bp, 41, 620, Some(74), 4.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(row));
        assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (420.0, 440.0));
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));

        bp.workshop.event(&Event::WorkshopQueryFailed { request_id: refresh, error: "offline fixture".into() });
        assert_eq!(bp.workshop.sub_receipt.shown_page(), Some(1)); // Cache remains visible.
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));
        assert!(bp.workshop.catalog_return.is_some());

        let retry = search_test_request(&mut bp.workshop, tab, true, true, 1, "");
        bp.workshop.event(&m42h_results(refresh, 1, &[75])); // Superseded reply.
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));
        bp.workshop.event(&m42h_results(retry, 3, &[80, 75, 74]));
        assert_eq!(bp.workshop.sub_items[1].title, bp.workshop.sub_items[2].title);
        assert_ne!(row, twin);
        assert_eq!(m42h_reconcile(&mut bp, back, false), (false, None)); // Covered/discarded.
        assert!(bp.workshop.catalog_return.is_some());
        assert_eq!(m42h_reconcile(&mut bp, back, true), (true, Some(74)));
        assert_eq!(bp.focus.current, Some(row));
        assert_eq!(bp.preferred, Some(row));
        assert!(bp.focus.moved && !bp.focus.by_pointer);
        let view = Rect::from_min_max(pos2(0.0, 0.0), pos2(600.0, 240.0));
        let clip = Rect::from_min_max(pos2(0.0, 40.0), pos2(600.0, 240.0));
        let new_bounds = Rect::from_min_max(pos2(0.0, 300.0), pos2(600.0, 360.0));
        reveal_list_scroller(bp.scroller("page"), view.top(), 1.0, -420.0, new_bounds, clip);
        assert_eq!(bp.scroller("page").target, 552.0);
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None)); // One shot.
    }

    #[test]
    fn m42h_managed_return_follows_unsubscribe_shrink_and_only_settles_real_empty_page() {
        let mut bp = m42h_managed_subscriptions();
        let tab = WorkshopTab::Subscribed;
        let back = Id::unique(("ws-back", 41u64, 620u32, None::<u64>));
        bp.workshop.sub_page = 2;
        let initial = search_test_request(&mut bp.workshop, tab, true, false, 2, "");
        bp.workshop.event(&m42h_results(initial, CATALOG_PAGE_SIZE + 2, &[74, 75]));
        let anchor = ListAnchor { owner: 41, app: 620, item: 74, neighbor: Some(75) };
        open_catalog_detail(&mut bp, tab, 2, anchor, 3.0);
        let unsub = bp.workshop.fixture_attempt(620, 74, false);
        workshop_toolbar_back(&mut bp, 41, 620, Some(74), 4.0);
        bp.workshop.event(&Event::WorkshopMutationResult { ticket: unsub, result: Ok(()) });
        assert_eq!(bp.workshop.sub_page, 2);
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));

        let obsolete = search_test_request(&mut bp.workshop, tab, true, false, 2, "");
        bp.workshop.event(&m42h_results(obsolete, 2, &[]));
        assert_eq!(bp.workshop.sub_page, 1);
        assert_eq!(bp.workshop.sub_receipt.shown_page(), None);
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));
        assert!(matches!(bp.workshop.catalog_return, Some((WorkshopTab::Subscribed, 1, _))));
        let surviving = search_test_request(&mut bp.workshop, tab, true, false, 1, "");
        bp.workshop.event(&m42h_results(surviving, 2, &[81, 75]));
        assert_eq!(m42h_reconcile(&mut bp, back, true), (true, Some(75)));
        assert_eq!(bp.focus.current, Some(catalog_row_id(41, 620, tab, 75)));

        open_catalog_detail(&mut bp, tab, 1, ListAnchor { item: 75, neighbor: Some(81), ..anchor }, 5.0);
        let empty = search_test_request(&mut bp.workshop, tab, true, true, 1, "");
        workshop_toolbar_back(&mut bp, 41, 620, Some(75), 6.0);
        bp.workshop.event(&m42h_results(empty, 0, &[]));
        assert_eq!(m42h_reconcile(&mut bp, back, true), (true, None));
        assert_eq!(bp.focus.current, Some(back));
        assert!(bp.workshop.catalog_return.is_none());
    }

    fn m45j_reconnecting_subscriptions() -> (Box<BigPicture>, u64) {
        let mut bp = m42h_managed_subscriptions();
        let tab = WorkshopTab::Subscribed;
        bp.workshop.observe_detail_epoch(41, 12);
        bp.workshop.sub_page = 2;
        let initial = search_test_request(&mut bp.workshop, tab, true, false, 2, "");
        bp.workshop.event(&m42h_results(initial, CATALOG_PAGE_SIZE + 3, &[70, 74, 75]));
        assert_eq!(bp.workshop.sub_resume_page, Some(2));
        bp.workshop.catalog_fallback_neighbor = Some((41, 620, 74, 70));
        open_catalog_detail(&mut bp, tab, 2,
            ListAnchor { owner: 41, app: 620, item: 74, neighbor: Some(75) }, 3.0);
        bp.workshop.event(&Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 1 }));
        bp.workshop.event(&Event::Link(client::Link::Online));
        bp.workshop.event(&Event::LoggedIn { steam_id: 41, account: "fixture".into() });
        bp.workshop.event(&Event::LaunchEpoch { owner: 41, epoch: 13 });
        assert_eq!(bp.workshop.sub_resume_page, Some(2));
        assert_eq!(bp.workshop.sub_receipt.shown_page(), None);
        assert!(bp.workshop.sub_items.is_empty());
        assert_eq!(bp.workshop.is_subscribed_in_view(620, 74), None);
        assert!(!bp.workshop.actionable_item(620, 74));
        (bp, initial)
    }

    #[test]
    fn m45j_subscribed_detail_reconnect_back_waits_for_exact_page_then_restores_once() {
        let tab = WorkshopTab::Subscribed;
        let back = Id::unique(("ws-back", 41u64, 620u32, None::<u64>));
        for (use_toolbar, rows, restored) in [
            (false, &[80, 75, 74][..], Some(74)),
            (true, &[80, 75][..], Some(75)),
            (false, &[80, 70][..], Some(70)),
            (true, &[80][..], None),
            (false, &[][..], None),
        ] {
            let (mut bp, old) = m45j_reconnecting_subscriptions();
            if use_toolbar {
                workshop_toolbar_back(&mut bp, 41, 620, Some(74), 4.0);
            } else {
                bp.back(4.0);
            }
            assert_eq!(bp.page(), Page::Workshop(41, 620, None));
            // The intervening loading frame has no rows. Stale replies may
            // not consume the bookmark or establish action evidence.
            let fresh = search_test_request(&mut bp.workshop, tab, true, false, 2, "");
            bp.workshop.event(&m42h_results(old, CATALOG_PAGE_SIZE + 3, &[74]));
            assert!(bp.workshop.sub_items.is_empty());
            assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));
            assert_eq!(bp.focus.current, Some(back));
            assert!(bp.workshop.catalog_reconnect_return.is_some());

            bp.workshop.event(&m42h_results(fresh, CATALOG_PAGE_SIZE + rows.len().max(1) as u64, rows));
            assert_eq!(m42h_reconcile(&mut bp, back, false), (false, None));
            assert!(bp.workshop.catalog_reconnect_return.is_some());
            assert_eq!(m42h_reconcile(&mut bp, back, true), (true, restored));
            assert_eq!(bp.focus.current, Some(restored.map_or(back, |id| catalog_row_id(41, 620, tab, id))));
            assert!(bp.focus.moved && !bp.focus.by_pointer);
            assert!(bp.workshop.catalog_reconnect_return.is_none());
            assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));

            bp.back(5.0);
            assert_eq!(bp.page(), Page::GameManage(620));
            assert_eq!(bp.focus.current, Some(management_row_id(41, 620)));
        }
    }

    #[test]
    fn m45j_reconnect_bookmark_does_not_cross_explicit_navigation_or_session_scope() {
        let (mut bp, _) = m45j_reconnecting_subscriptions();
        bp.back(4.0);
        let back = Id::unique(("ws-back", 41u64, 620u32, None::<u64>));
        let fresh = search_test_request(&mut bp.workshop, WorkshopTab::Subscribed, true, false, 2, "");
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));
        let explicit = workshop_tab_id(41, 620, WorkshopTab::Subscribed);
        bp.focus.current = Some(explicit);
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));
        assert!(bp.workshop.catalog_reconnect_return.is_none());
        bp.workshop.event(&m42h_results(fresh, CATALOG_PAGE_SIZE + 1, &[74]));
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));
        assert_eq!(bp.focus.current, Some(explicit));

        for retire in 0..6 {
            let (mut bp, _) = m45j_reconnecting_subscriptions();
            match retire {
                0 => bp.workshop.event(&Event::LoggedIn { steam_id: 42, account: "other".into() }),
                1 => bp.workshop.event(&Event::LaunchEpoch { owner: 41, epoch: 14 }),
                2 => bp.workshop.reset_catalog_for_app(621),
                3 => step_workshop_tab(&mut bp, 41, 620, true),
                4 => {
                    bp.workshop.search_text = "changed filter".into();
                    bp.workshop.apply_catalog_search(CatalogSearchAction::Submit);
                }
                _ => bp.workshop.retire_subscribed_management_exit(41, 620),
            }
            assert!(bp.workshop.catalog_reconnect_return.is_none());
        }
    }

    #[test]
    fn m45j_reconnect_back_retires_old_contact_until_new_row_is_observed() {
        let (mut bp, old) = m45j_reconnecting_subscriptions();
        let tab = WorkshopTab::Subscribed;
        let back = Id::unique(("ws-back", 41u64, 620u32, None::<u64>));
        let bounds = Rect::from_min_size(pos2(20.0, 30.0), vec2(300.0, 96.0));
        let old_scope = ListRowScope { owner: 41, app: 620, tab, page: 2, epoch: 12,
            page_epoch: bp.page_focus_epoch, revision: old, item: 74, subscription: Some(true),
            bounds, clip: bounds.expand(10.0) };
        let touch = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(1), phase, pos: bounds.center(), force: None };
        bp.back(4.0);
        let fresh = search_test_request(&mut bp.workshop, tab, true, false, 2, "");
        assert_eq!(m42h_reconcile(&mut bp, back, true), (false, None));
        bp.workshop.event(&m42h_results(fresh, CATALOG_PAGE_SIZE + 1, &[74]));
        let (recovered, row) = m42h_reconcile(&mut bp, back, true);
        assert_eq!((recovered, row), (true, Some(74)));
        let new_scope = ListRowScope { epoch: 13, page_epoch: bp.page_focus_epoch, revision: fresh, ..old_scope };
        let activation = &mut bp.workshop.list_activation;
        // The return paint disables activation. Neither a carried release nor
        // a same-batch controller edge can reopen the restored row.
        activation.begin(1, !recovered);
        assert_eq!(activation.observe(new_scope, true, true, true, true,
            &[touch(egui::TouchPhase::End)]), DependencyIntent::Ignore);
        activation.begin(2, true);
        assert_eq!(activation.observe(new_scope, true, true, true, false, &[]), DependencyIntent::Ignore);
        activation.begin(3, true);
        activation.observe(new_scope, true, false, false, false, &[touch(egui::TouchPhase::Start)]);
        activation.begin(4, true);
        assert_eq!(activation.observe(new_scope, true, true, false, true,
            &[touch(egui::TouchPhase::End)]), DependencyIntent::Open);
    }

    #[test]
    fn m43b_workshop_late_unsubscribe_reissues_the_explicit_pending_turn() {
        let mut bp = m42h_managed_subscriptions();
        let tab = WorkshopTab::Subscribed;
        let initial = search_test_request(&mut bp.workshop, tab, true, false, 1, "");
        bp.workshop.event(&m42h_results(initial, CATALOG_PAGE_SIZE + 2, &[74, 75]));
        let anchor = ListAnchor { owner: 41, app: 620, item: 74, neighbor: Some(75) };
        open_catalog_detail(&mut bp, tab, 1, anchor, 3.0);
        let unsub = bp.workshop.fixture_attempt(620, 74, false);
        workshop_toolbar_back(&mut bp, 41, 620, Some(74), 4.0);

        let Some(Command::QueryNativeWorkshop { request_id: before, page: 2, .. }) =
            step_catalog_page(&mut bp, 620, tab, "english", true, 1)
        else { panic!("expected the explicit Next turn"); };
        assert_eq!(bp.workshop.sub_receipt.shown_page(), Some(1));
        assert!(bp.workshop.sub_receipt.loading());
        assert!(bp.workshop.catalog_return.is_none());

        bp.workshop.event(&Event::WorkshopMutationResult { ticket: unsub, result: Ok(()) });
        assert_eq!(bp.workshop.sub_page, 2, "late unsubscribe must not undo Next");
        assert!(bp.workshop.sub_receipt.needs_initial_load());
        assert!(bp.workshop.sub_items.is_empty());
        assert!(bp.workshop.catalog_return.is_none());
        let fresh = search_test_request(&mut bp.workshop, tab, true, false, 2, "");
        assert_ne!(fresh, before);
        bp.workshop.event(&m42h_results(before, CATALOG_PAGE_SIZE + 1, &[99]));
        assert!(bp.workshop.sub_receipt.loading());
        assert!(bp.workshop.sub_items.is_empty());
        bp.workshop.event(&m42h_results(fresh, CATALOG_PAGE_SIZE + 1, &[81]));
        assert_eq!(bp.workshop.sub_receipt.shown_page(), Some(2));
        assert_eq!(bp.workshop.sub_items.iter().map(|item| item.id).collect::<Vec<_>>(), [81]);
        assert_eq!(bp.page(), Page::Workshop(41, 620, None));
        // The old contact has the same geometry as the replacement. Neither
        // its release nor an A edge in the same batch can expose the new item.
        let bounds = Rect::from_min_size(pos2(20.0, 30.0), vec2(300.0, 96.0));
        let old = ListRowScope { owner: 41, app: 620, tab, page: 1, epoch: 9,
            page_epoch: 10, revision: initial, item: 74, subscription: Some(true),
            bounds, clip: bounds.expand(10.0) };
        let replacement = ListRowScope { page: 2, revision: fresh, item: 81, ..old };
        let touch = |phase| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
            phase, pos: bounds.center(), force: None,
        };
        let mut activation = ListActivation::default();
        activation.begin(1, true);
        activation.observe(old, true, false, false, false, &[]);
        activation.begin(2, true);
        activation.observe(old, true, false, false, false, &[touch(egui::TouchPhase::Start)]);
        activation.begin(3, true);
        assert_eq!(activation.observe(replacement, true, true, true, true,
            &[touch(egui::TouchPhase::End)]), DependencyIntent::Ignore);
        activation.begin(4, true);
        assert_eq!(activation.observe(replacement, true, true, true, false, &[]),
            DependencyIntent::Open);
    }


    #[test]
    fn w53_m29s_detail_persists_sanitizes_updated_changelog_and_clears_on_language_switch() {
        let visit = DetailVisit { parent: None, ..detail_visit(7) };
        let now = Instant::now();
        let mut h = detail_history(visit);
        h.reset_catalog_for_app(visit.app);

        let mut notes = vec![
            hub::ChangeNote {
                time: 1_700_000_000,
                text: "[b]v2.0[/b]\n\t[spoiler]hidden_secret[/spoiler] \u{202e}[url=https://bad.example]Fixed crash[/url]".into(),
            },
            hub::ChangeNote {
                time: 1_699_500_000,
                text: "改".repeat(CHANGE_NOTE_TEXT_LIMIT + 40),
            },
            hub::ChangeNote {
                time: 1_699_000_000,
                text: "   \n\t\u{202e}  ".into(),
            },
            hub::ChangeNote {
                time: 0,
                text: "   \u{200f}\t ".into(),
            },
            hub::ChangeNote {
                time: u64::MAX,
                text: "No valid timestamp".into(),
            },
        ];
        for i in 0..12u64 {
            notes.push(hub::ChangeNote {
                time: 1_698_000_000 - i * 86_400,
                text: format!("Release note {i}"),
            });
        }

        let ticket = h.start_detail_read(visit, now).unwrap();
        let item = Item {
            entry: FileEntry { updated: 1_700_000_000, ..file(7, 11) },
            subscribed: true,
            change_total: 16,
            change_notes: notes,
            ..Default::default()
        };
        h.queue_detail_reply(&ticket, &Ok(item), now);
        assert!(h.poll_detail_read(visit, now).is_none());

        let row = h.detail(11, 7).unwrap();
        assert_eq!(row.updated, 1_700_000_000);
        assert_eq!(row.change_total, 16);
        assert_eq!(row.change_notes.len(), CHANGE_NOTES_LIMIT);
        assert_eq!(row.change_notes[0], ChangeNoteRecord {
            time: 1_700_000_000,
            text: "v2.0 Fixed crash".into(),
        });
        assert!(!row.change_notes[0].text.contains("hidden_secret"));
        assert!(!row.change_notes[0].text.contains("bad.example"));
        assert!(!row.change_notes[0].text.contains('\u{202e}'));
        assert!(row.change_notes[1].text.ends_with('…'));
        assert_eq!(row.change_notes[1].text.chars().count(), CHANGE_NOTE_TEXT_LIMIT + 1);
        assert_eq!(row.change_notes[2], ChangeNoteRecord {
            time: 1_699_000_000,
            text: String::new(),
        });
        // Completely blank note (time=0, blank text) was dropped; invalid u64::MAX
        // timestamp normalized to 0 while keeping valid text.
        assert_eq!(row.change_notes[3], ChangeNoteRecord {
            time: 0,
            text: "No valid timestamp".into(),
        });

        let updated_line = format_updated_summary(row.updated).unwrap();
        assert!(updated_line.contains(&ui::date(1_700_000_000)));
        assert!(format_updated_summary(0).is_none());
        assert!(format_updated_summary(u64::MAX).is_none());

        let lines = format_change_history_lines(row.change_total, &row.change_notes);
        assert_eq!(lines.len(), 1 + DETAIL_VISIBLE_CHANGE_NOTES);
        assert!(lines[0].contains("16"));
        assert!(lines[1].contains("v2.0 Fixed crash"));
        assert!(lines[1].contains(&ui::date(1_700_000_000)));
        assert!(lines[3].contains(&ui::date(1_699_000_000)));
        assert!(lines.iter().all(|line| !line.contains("No valid timestamp")));

        // Switching UI language clears localized change-note text and prunes
        // timestamp-less entries so zero stale-language text leaks.
        h.set_language("schinese");
        let cleared = h.detail(11, 7).unwrap();
        assert!(cleared.title.is_empty());
        assert!(cleared.description.is_empty());
        assert_eq!(cleared.updated, 1_700_000_000);
        assert_eq!(cleared.change_total, 16);
        assert!(cleared.change_notes.iter().all(|n| n.text.is_empty() && valid_workshop_timestamp(n.time)));
        assert_eq!(cleared.change_notes.len(), CHANGE_NOTES_LIMIT - 1);

        // Pre-switch English reply is ignored; fresh schinese reply repopulates
        // localized change notes and promotes change_total when total was 0.
        let zh_visit = DetailVisit { language: "schinese", ..visit };
        h.align_detail_visit(Some(zh_visit));
        let zh_ticket = h.start_detail_read(zh_visit, now).unwrap();
        let stale_en = WorkshopItemTicket { language: "english".into(), ..zh_ticket.clone() };
        h.queue_detail_reply(&stale_en, &Ok(Item {
            entry: FileEntry { updated: 1_701_000_000, ..file(7, 11) },
            change_notes: vec![hub::ChangeNote { time: 1_701_000_000, text: "Late English".into() }],
            ..Default::default()
        }), now);
        assert!(h.poll_detail_read(zh_visit, now).is_some());
        assert!(h.detail(11, 7).unwrap().change_notes.iter().all(|n| n.text.is_empty()));

        h.queue_detail_reply(&zh_ticket, &Ok(Item {
            entry: FileEntry { updated: 0, ..file(7, 11) },
            change_total: 0,
            change_notes: vec![
                hub::ChangeNote { time: 1_702_000_000, text: "修复崩溃".into() },
                hub::ChangeNote { time: 1_701_500_000, text: "优化性能".into() },
            ],
            ..Default::default()
        }), now);
        assert!(h.poll_detail_read(zh_visit, now).is_none());
        let refreshed = h.detail(11, 7).unwrap();
        assert_eq!(refreshed.updated, 1_700_000_000, "zero updated in partial reply keeps prior valid timestamp");
        assert_eq!(refreshed.change_total, 2);
        assert_eq!(refreshed.change_notes.len(), 2);
        assert_eq!(refreshed.change_notes[0].text, "修复崩溃");
        assert_eq!(refreshed.change_notes[1].text, "优化性能");
        assert!(format_change_history_lines(0, &[]).is_empty());
    }

    #[test]
    fn w53_m29s_related_rows_prioritize_unconfirmed_and_missing_summary_includes_titles() {
        let mut h = History::default();
        h.bind(41);
        h.set_language("english");
        h.reset_catalog_for_app(11);
        let parent = Item {
            entry: file(7, 11),
            subscribed: true,
            required: vec![
                FileEntry { title: "Core Framework".into(), ..file(8, 11) },
                FileEntry { title: "Audio \u{202e}Patch".into(), ..file(9, 11) },
                FileEntry { title: "   ".into(), ..file(10, 11) },
                FileEntry { title: "VeryLongDependencyTitle".repeat(4), ..file(11, 11) },
            ],
            ..Default::default()
        };
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(), file_id: 7, result: Ok(parent.clone()),
        }));
        // Seed child 8 (unsubscribed/not installed) and child 9 (subscribed/installed).
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(), file_id: 8,
            result: Ok(Item { entry: FileEntry { title: "Core Framework".into(), ..file(8, 11) }, subscribed: false, ..Default::default() }),
        }));
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(), file_id: 9,
            result: Ok(Item { entry: FileEntry { title: "Audio Patch".into(), ..file(9, 11) }, subscribed: true, ..Default::default() }),
        }));
        h.local_inventory.key = Some((11, PathBuf::from("synthetic-library")));
        h.local_inventory.ready = true;
        h.local_inventory.result = Some(LocalInventory {
            installed: [9].into_iter().collect(),
            entries: [9].into_iter().collect(),
            incomplete: false,
        });
        assert_eq!(h.local_inventory.snapshot(11).unwrap().state(8), Some(false));
        assert_eq!(h.local_inventory.snapshot(11).unwrap().state(9), Some(true));

        // Child 8 fails Subscribe (local = Some(false)); child 9 fails Unsubscribe (local = Some(true)).
        h.fixture_receipt(11, 8, true, Err("timeout".into()));
        h.fixture_receipt(11, 9, false, Err("disconnected".into()));
        assert_eq!(h.is_subscribed_in_view(11, 8), None);
        assert_eq!(h.is_subscribed_in_view(11, 9), None);

        let rows = h.related_rows(11, 7);
        assert_eq!(rows[0], (8, "Core Framework".into(), t!("Subscribe result not confirmed.")));
        assert_eq!(rows[1], (9, "Audio Patch".into(), t!("Unsubscribe result not confirmed.")));
        assert_eq!(rows[2], (10, String::new(), t!("Not installed locally; subscription unknown")));

        // Even if the child's Record was cleared across a same-owner reconnect
        // while the unconfirmed barrier survived, related_rows still surfaces
        // the unconfirmed notice rather than falling back to local disk copy.
        h.event(&Event::Link(client::Link::Offline));
        h.event(&Event::Link(client::Link::Online));
        h.reset_catalog_for_app(11);
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(), file_id: 7, result: Ok(parent),
        }));
        h.local_inventory.key = Some((11, PathBuf::from("synthetic-library")));
        h.local_inventory.ready = true;
        h.local_inventory.result = Some(LocalInventory {
            installed: [9].into_iter().collect(),
            entries: [9].into_iter().collect(),
            incomplete: false,
        });
        assert!(h.detail(11, 8).is_none() && h.detail(11, 9).is_none());
        let after_reconnect = h.related_rows(11, 7);
        assert_eq!(after_reconnect[0].2, t!("Subscribe result not confirmed."));
        assert_eq!(after_reconnect[1].2, t!("Unsubscribe result not confirmed."));

        // Missing dependency summary carries resolved titles alongside IDs,
        // sanitizes BiDi/control characters, bounds oversized titles, and falls
        // back cleanly to bare #id when unnamed.
        let mut missing_ids = BTreeSet::from([8u64, 9, 10]);
        let lines = missing_dependency_summary_lines(&missing_ids, &rows);
        let joined = lines.join(" | ");
        assert!(joined.contains("#8 (Core Framework)"), "missing title for 8: {joined}");
        assert!(joined.contains("#9 (Audio Patch)"), "missing sanitized title for 9: {joined}");
        assert!(joined.contains("#10"), "missing fallback ID 10: {joined}");
        assert!(!joined.contains('\u{202e}'));

        missing_ids.insert(11);
        let bounded_lines = missing_dependency_summary_lines(&missing_ids, &rows);
        assert!(bounded_lines.len() >= 2, "long missing title splits onto bounded lines");
        assert!(bounded_lines.iter().any(|l| l.contains("#11 (") && l.contains('…')));
        assert!(missing_dependency_summary_lines(&BTreeSet::new(), &rows).is_empty());

        // Re-caching child 8 and verifying membership restores normal local+subscription notice.
        h.fixture_item(&Event::Hub(Response::Item {
            language: "english".into(), file_id: 8,
            result: Ok(Item { entry: FileEntry { title: "Core Framework".into(), ..file(8, 11) }, ..Default::default() }),
        }));
        let unconfirmed_8 = h.unconfirmed(11, 8).unwrap();
        assert!(h.apply_verified_membership(unconfirmed_8, true));
        assert_eq!(h.related_rows(11, 7)[0].2, t!("Subscribed; awaiting download or sync"));
    }

    #[test]
    fn w53_m29s_unconfirmed_subscribe_and_unsubscribe_display_consistent_across_all_views() {
        let entry = |id| WorkshopEntry {
            id, title: format!("Mod {id}"), size: 4096, ..Default::default()
        };

        // Scenario 1: Unsubscribe failure (prior = Some(true)) via error,
        // timeout, and disconnect keeps Unsubscribe direction across all views.
        for trigger in ["error", "timeout", "disconnect"] {
            let mut h = History::default();
            h.bind(41);
            h.set_language("english");
            h.reset_catalog_for_app(11);
            h.fixture_item(&Event::Hub(Response::Item {
                language: "english".into(), file_id: 7,
                result: Ok(Item { entry: FileEntry { size: 4096, ..file(7, 11) }, subscribed: true, ..Default::default() }),
            }));
            let row_entry = entry(7);
            let ticket = h.fixture_attempt(11, 7, false);
            match trigger {
                "error" => h.event(&Event::WorkshopMutationResult { ticket, result: Err("lost reply".into()) }),
                "timeout" => h.poll_subscription_deadlines(Instant::now() + Duration::from_secs(61), &egui::Context::default()),
                "disconnect" => h.event(&Event::Link(client::Link::Offline)),
                _ => unreachable!(),
            }
            let unconfirmed = h.unconfirmed(11, 7).expect("unconfirmed receipt");
            assert_eq!(unconfirmed.prior.subscription, Some(true));
            assert!(unconfirmed.is_unsubscribe());
            assert_eq!(h.is_subscribed_in_view(11, 7), None);

            let expected = t!("Unsubscribe result not confirmed.");
            assert_eq!(h.catalog_row_hint(11, &row_entry, None), expected, "Browse row ({trigger})");
            assert_eq!(h.catalog_row_hint(11, &row_entry, Some(DependencyEvidence::Unknown)), expected, "Subscribed row ({trigger})");
            assert_eq!(h.history_row_hint(11, 7), expected, "History row ({trigger})");
            assert_eq!(h.detail_status_label(11, 7), expected, "Detail header ({trigger})");
            assert_eq!(h.detail(11, 7).unwrap().summary(), expected);
            assert_eq!(
                subscription_action_display(h.is_subscribed_in_view(11, 7), None, Some(unconfirmed)),
                (true, expected),
                "Detail action button must stay in Unsubscribe direction ({trigger})"
            );

            // Reconnect before verifying in the disconnect branch.
            if trigger == "disconnect" {
                h.event(&Event::Link(client::Link::Online));
                h.reset_catalog_for_app(11);
                h.fixture_item(&Event::Hub(Response::Item {
                    language: "english".into(), file_id: 7,
                    result: Ok(Item { entry: FileEntry { size: 4096, ..file(7, 11) }, subscribed: true, ..Default::default() }),
                }));
            }
            let current_unconfirmed = h.unconfirmed(11, 7).unwrap();
            assert!(h.apply_verified_membership(current_unconfirmed, true));
            assert!(h.unconfirmed(11, 7).is_none());
            assert_eq!(h.detail_status_label(11, 7), t!("Subscribed"));
            assert_eq!(h.history_row_hint(11, 7), t!("Subscribed"));
            assert_eq!(h.catalog_row_hint(11, &row_entry, None), format!("{} · {}", t!("Subscribed"), t!("Published item size: {size}", size="4 KB")));
            assert_eq!(
                h.catalog_row_hint(11, &row_entry, Some(DependencyEvidence::Ready)),
                format!("{} · {} · {}", t!("Subscribed"), t!("Published item size: {size}", size="4 KB"), DependencyEvidence::Ready.label())
            );
            assert_eq!(
                subscription_action_display(h.is_subscribed_in_view(11, 7), None, h.unconfirmed(11, 7)),
                (true, t!("Unsubscribe"))
            );
        }

        // Scenario 2: Subscribe failure (prior = None and prior = Some(false) with kept_files).
        for prior_unsub in [false, true] {
            let mut h = History::default();
            h.bind(41);
            h.set_language("english");
            h.reset_catalog_for_app(11);
            h.fixture_item(&Event::Hub(Response::Item {
                language: "english".into(), file_id: 8,
                result: Ok(Item { entry: FileEntry { size: 4096, ..file(8, 11) }, subscribed: prior_unsub, ..Default::default() }),
            }));
            if prior_unsub {
                h.fixture_receipt(11, 8, false, Ok(()));
                assert_eq!(h.is_subscribed_in_view(11, 8), Some(false));
                assert!(h.detail(11, 8).unwrap().kept_files);
            } else {
                assert_eq!(h.is_subscribed_in_view(11, 8), None);
            }

            let row_entry = entry(8);
            h.fixture_receipt(11, 8, true, Err("timeout".into()));
            let unconfirmed = h.unconfirmed(11, 8).unwrap();
            assert!(!unconfirmed.is_unsubscribe());
            assert_eq!(unconfirmed.prior.subscription, if prior_unsub { Some(false) } else { None });

            let expected = t!("Subscribe result not confirmed.");
            assert_eq!(h.catalog_row_hint(11, &row_entry, None), expected);
            assert_eq!(h.catalog_row_hint(11, &row_entry, Some(DependencyEvidence::Unknown)), expected);
            assert_eq!(h.history_row_hint(11, 8), expected);
            assert_eq!(h.detail_status_label(11, 8), expected);
            assert_eq!(h.detail(11, 8).unwrap().summary(), expected);
            assert_eq!(
                subscription_action_display(h.is_subscribed_in_view(11, 8), None, Some(unconfirmed)),
                (false, expected)
            );

            // Verified still unsubscribed restores normal Subscribe button and
            // preserves prior Keep-files receipt only when prior was confirmed false+kept.
            assert!(h.apply_verified_membership(unconfirmed, false));
            assert!(h.unconfirmed(11, 8).is_none());
            let expected_restored = if prior_unsub {
                t!("Unsubscribed. Local files were kept.")
            } else {
                t!("Unsubscribed")
            };
            assert_eq!(h.detail_status_label(11, 8), expected_restored);
            assert_eq!(h.history_row_hint(11, 8), expected_restored);
            assert_eq!(h.catalog_row_hint(11, &row_entry, None), "4 KB");
            assert_eq!(
                h.catalog_row_hint(11, &row_entry, Some(DependencyEvidence::Unknown)),
                format!("4 KB · {}", DependencyEvidence::Unknown.label())
            );
            assert_eq!(
                subscription_action_display(h.is_subscribed_in_view(11, 8), None, h.unconfirmed(11, 8)),
                (false, t!("Subscribe"))
            );

            // Cross-account switch never leaks unconfirmed state.
            h.fixture_receipt(11, 8, true, Err("offline".into()));
            assert!(h.unconfirmed(11, 8).is_some());
            h.bind(42);
            assert!(h.unconfirmed(11, 8).is_none());
            assert_eq!(h.detail_status_label(11, 8), t!("Subscription unknown"));
            assert_eq!(h.catalog_row_hint(11, &row_entry, None), "4 KB");
        }
    }

    #[test]
    fn m48h_workshop_receiving_only_formats_percentage_for_known_wire_totals() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let label = transfer_text(ItemTransfer::Receiving { received: 23, total: Some(100) });
                assert!(label.contains("23 B / 100 B (23%)"), "{label}");
                for total in [None, Some(0), Some(22)] {
                    let label = transfer_text(ItemTransfer::Receiving { received: 23, total });
                    assert!(label.contains("23 B"));
                    assert!(label.contains(t!("Current transfer size unknown")));
                    assert!(!label.contains('%'), "{label}");
                }
            });
        }
    }

    #[test]
    fn m35s_workshop_readout_list_detail_frames_keep_membership_focus_and_reject_late_press() {
        use client::workshop::ItemTransfer::{Downloading, UpdatePending};
        fn collect(shape: &egui::Shape, texts: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => texts.push(t.galley.job.text.clone()),
                egui::Shape::Vec(v) => for s in v { collect(s,texts); },
                _ => {}
            }
        }
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut t = 0.0;
                for (scale,width) in [(1.42_f32,340.0_f32),(1.0,340.0),(1.5,300.0),(1.0,900.0)] {
                    let mut h = History::default();
                    h.bind(41);
                    h.set_language(lang.steam_name());
                    h.reset_catalog_for_app(11);
                    let name = "Long subscribed item / 已订阅的创意工坊项目 ".repeat(7);
                    let entry = WorkshopEntry { id:7, title:name.clone(), size:8192, ..Default::default() };
                    h.fixture_item(&Event::Hub(Response::Item {
                        language:lang.steam_name().into(), file_id:7, result: Ok(Item {
                            entry:file(7,11), subscribed:true, ..Default::default()
                        })
                    }));
                    h.sub_items = vec![WorkshopEntry {id:8,..Default::default()}, entry.clone()];
                    h.sub_total = 2;
                    let id = catalog_row_id(41,11,WorkshopTab::Subscribed,7);
                    let mut activation = ListActivation::default();
                    let sequence = [Some(Downloading(Some(4096))), Some(UpdatePending(None)),
                        Some(UpdatePending(Some(3072))), None];
                    let mut old_pos = pos2(40.0,35.0);
                    for (i,state) in sequence.into_iter().enumerate() {
                        let canvas = Rect::from_min_size(pos2(0.0,0.0),vec2(width+40.0,900.0));
                        let mut facts = None;
                        let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(canvas),time:Some(t),
                            ..Default::default()}, |ui| {
                            let hint = h.catalog_hint(11,&entry,None,state.is_some());
                            let label = format_item_label(7,&name);
                            let layout = workshop_item_layout(ui.painter(),width,scale,&label,&hint,true);
                            let bounds = Rect::from_min_size(pos2(12.0,22.0),vec2(width,layout.height));
                            paint_measured_item(ui.painter(),bounds,scale,true,&label,&hint,layout);
                            let header = item_header_with_size(7,h.detail_status_label(11,7),&name,entry.size,state.is_some());
                            let g = workshop_detail_header_layout(ui.painter(),width,scale,&header,egui::Color32::WHITE);
                            let header_size = g.size();
                            ui.painter().galley(pos2(12.0,350.0),g,egui::Color32::WHITE);
                            let readouts = state.map(|value| {
                                let paint = |y| paint_transfer_readout(ui.painter(),pos2(12.0,y),
                                    width,scale,egui::Color32::WHITE,value);
                                [paint(bounds.bottom()),paint(350.0+header_size.y)]
                            });
                            let scope = ListRowScope { owner:41, app:11,tab:WorkshopTab::Subscribed,
                                page:1,epoch:3,page_epoch:4,revision:8,item:7,subscription:Some(true),bounds,clip:canvas };
                            let active = i != 2; // new receipt paints behind an input-covering overlay
                            activation.begin(i as u64+1, active);
                            if i == 1 {old_pos=bounds.center();}
                            let edges: Vec<_> = if i == 1 || i == 3 {
                                vec![egui::Event::Touch {device_id:egui::TouchDeviceId(1),id:egui::TouchId(7),
                                    phase:if i==1 {egui::TouchPhase::Start} else {egui::TouchPhase::End},
                                    pos:old_pos,force:None}]
                            } else { vec![] };
                            let intent = if active {
                                activation.observe(scope,true,i==3,false,i==3,&edges)
                            } else { DependencyIntent::Ignore };
                            facts=Some((readouts,header_size,hint,header,intent));
                        });
                        textures.with_frame(&mut out, |_, output| {
                            let (readouts,size,hint,header,intent)=facts.take().expect("real row and detail frame");
                            assert_eq!(intent,DependencyIntent::Ignore);
                            assert!(size.x <= width+1.0 && size.y > 0.0);
                            let mut painted=Vec::new();
                            for entry in &output.shapes { collect(&entry.shape,&mut painted); }
                            if let Some(value)=state {
                                let words=transfer_text(value);
                                assert_eq!(painted.iter().filter(|p| **p==words).count(),2,"row and detail");
                                assert!(!hint.contains("8 KB") && !header.contains("8 KB"));
                                let [row,detail]=readouts.unwrap();
                                assert!(row.width()<=width+1.0 && detail.width()<=width+1.0 && row.bottom()<detail.top());
                                if i==1 {assert!(!words.contains("4 KB") && words.contains(t!("Current transfer size unknown")));}
                            } else {
                                assert!(readouts.is_none());
                                let published = t!("Published item size: {size}", size = "8 KB");
                                assert!(hint.contains(&published) && header.contains(&published));
                                assert!(!painted.iter().any(|p| p==&transfer_text(Downloading(Some(4096)))
                                    || p==&transfer_text(UpdatePending(None)) || p==&transfer_text(UpdatePending(Some(3072)))));
                            }
                            assert_eq!(h.sub_items.iter().map(|e|e.id).collect::<Vec<_>>(),[8,7]);
                            assert_eq!(h.sub_total,2);
                            assert_eq!(catalog_row_id(41,11,WorkshopTab::Subscribed,7),id);
                            assert_eq!(h.is_subscribed_in_view(11,7),Some(true));
                            assert!(h.detail(11,7).is_some_and(|r|r.pending.is_none()&&r.download.is_none()));
                        });
                        t+=0.1;
                    }
                    h.observe_transfer_revision(7);
                    let first=h.begin_sync_fixture(11);
                    assert!(h.transfer_ticket(11,7).is_some_and(|t|t.same_attempt(&first)));
                    h.scoped_sync_finished(&first,&Err(SyncBlock::Unconfirmed),Instant::now());
                    let next=h.begin_sync_fixture(11);
                    h.scoped_sync_finished(&first,&Ok(client::workshop::Report::default()),Instant::now());
                    assert!(h.transfer_ticket(11,7).is_some_and(|t|t.same_attempt(&next)));
                    h.observe_transfer_revision(8);
                    assert!(h.transfer_ticket(11,7).is_none(),"copy refresh invalidates the earlier accepted stamp");
                    h.bind(42);
                    assert!(h.transfer_ticket(11,7).is_none());
                }
            });
        }
    }

    #[test]
    fn w53_m29s_headless_unconfirmed_button_and_changelog_scaling_frames() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let theme = ui::Theme::default();
        let target = UnsubscribeTarget { owner: 41, app: 11, item: 7 };
        let row_entry = WorkshopEntry { id: 7, title: "Lighting Overhaul".into(), size: 8192, updated: 1_700_000_000, ..Default::default() };

        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut time = 1.0;

            for (scale, width) in [(1.0_f32, 920.0_f32), (1.5_f32, 340.0_f32)] {
                let mut bp = BigPicture::default();
                bp.workshop.bind(41);
                bp.workshop.set_language("english");
                bp.workshop.reset_catalog_for_app(11);
                bp.workshop.fixture_item(&Event::Hub(Response::Item {
                    language: "english".into(),
                    file_id: 7,
                    result: Ok(Item {
                        entry: FileEntry { title: "Lighting Overhaul".into(), updated: 1_700_000_000, size: 8192, ..file(7, 11) },
                        subscribed: true,
                        required: vec![FileEntry { title: "Core Framework".into(), ..file(8, 11) }],
                        change_total: 4,
                        change_notes: vec![
                            hub::ChangeNote { time: 1_700_000_000, text: "[b]Fix[/b] shadows".into() },
                        ],
                        ..Default::default()
                    }),
                }));
                bp.workshop.fixture_receipt(11, 7, false, Err("timeout".into()));
                let sub_btn_id = subscription_row(target);
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width + 40.0, 900.0));
                let steam = skin == ActiveSkin::SteamGameMode;

                // Frame 1 (warmup + unconfirmed unsubscribe state) and Frame 2
                // (verified recovery state) reuse the same Context & texture table.
                for verified_recovery in [false, true] {
                    if verified_recovery {
                        let pending = bp.workshop.unconfirmed(11, 7).unwrap();
                        assert!(bp.workshop.apply_verified_membership(pending, true));
                    }
                    bp.workshop.qa_frame(true);
                    bp.workshop.qa_page(41, 11, Some(7), true);
                    let mut paint_facts = None;
                    let mut detail_rect = None;
                    let mut wrapped_widths = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(time), ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, false);
                        let unconfirmed = bp.workshop.unconfirmed(11, 7);
                        let sub_state = bp.workshop.is_subscribed_in_view(11, 7);
                        let hint = bp.workshop.catalog_row_hint(11, &row_entry, Some(DependencyEvidence::Unknown));
                        let list_layout = workshop_item_layout(ui.painter(), width, scale, "#7  Lighting Overhaul", &hint, steam);

                        let status = bp.workshop.detail_status_label(11, 7);
                        let header = format_detail_header(7, status, "Lighting Overhaul");
                        let header_galley = workshop_detail_header_layout(ui.painter(), width, scale, &header, egui::Color32::WHITE);

                        let (is_unsub, btn_label) = subscription_action_display(sub_state, None, unconfirmed);
                        let btn_kind = if unconfirmed.is_none() { paint::Kind::Danger } else { paint::Kind::Muted };
                        let (slot, hit) = workshop_pill(
                            &mut bp, ui, &theme, scale, sub_btn_id, pos2(20.0, 20.0), width,
                            Some(icons::MINUS), btn_label, btn_kind, QaAction::Unsubscribe,
                        );
                        paint_facts = Some((list_layout.height, header_galley.size(), is_unsub, slot,
                            bp.focus.exists(sub_btn_id), hit.response.is_some()));

                        let mut y = slot.bottom() + 12.0 * scale;
                        let Some(item) = bp.workshop.detail(11, 7) else { return; };
                        let Some(updated_line) = format_updated_summary(item.updated) else { return; };
                        let updated_rect = paint::wrapped(ui.painter(), pos2(20.0, y), &updated_line, w::font(19.0 * scale), egui::Color32::WHITE, width, 3);
                        detail_rect = Some(updated_rect);
                        y += updated_rect.height() + 8.0 * scale;
                        let missing_lines = missing_dependency_summary_lines(&BTreeSet::from([8]), &bp.workshop.related_rows(11, 7));
                        for line in &missing_lines {
                            let r = paint::wrapped(ui.painter(), pos2(20.0, y), line, w::font(19.0 * scale), egui::Color32::WHITE, width, 3);
                            wrapped_widths.push(r.width());
                            y += r.height() + 8.0 * scale;
                        }
                        for line in format_change_history_lines(item.change_total, &item.change_notes) {
                            let r = paint::wrapped(ui.painter(), pos2(20.0, y), &line, w::font(19.0 * scale), egui::Color32::WHITE, width, 3);
                            wrapped_widths.push(r.width());
                            y += r.height() + 8.0 * scale;
                        }
                    });
                    textures.with_frame(&mut out, |frame, output| {
                        // Check the resident atlas while this frame's frees are still pending.
                        let font_atlas = egui::TextureId::Managed(0);
                        assert!(frame.image(font_atlas).is_some(), "egui font atlas must be uploaded via real texture consumer");
                        assert!(frame.options(font_atlas).is_some());
                        if let Some(upload) = output.textures_delta.set.get(&font_atlas).and_then(|deltas| deltas.last()) {
                            assert_eq!(frame.options(font_atlas), Some(upload.options));
                        }
                        let (list_height, header_size, is_unsub, slot, focus_exists, response_exists) =
                            paint_facts.expect("workshop layout and button facts");
                        assert!(list_height.is_finite() && list_height >= (64.0 * scale).max(44.0));
                        assert!(header_size.x <= width + 1.0 && header_size.y.is_finite());
                        assert!(is_unsub, "unconfirmed and verified-subscribed states both stay in Unsubscribe direction");
                        assert!(slot.width() <= width + 0.01 && slot.height().is_finite());
                        assert_eq!(focus_exists, verified_recovery);
                        assert_eq!(response_exists, verified_recovery);
                        let updated_rect = detail_rect.expect("subscribed detail and formatted update date");
                        assert!(updated_rect.width() <= width + 1.0 && updated_rect.height().is_finite());
                        for wrapped_width in wrapped_widths {
                            assert!(wrapped_width <= width + 1.0);
                        }
                        fn collect_text(shape: &egui::Shape, out: &mut Vec<String>) {
                            match shape {
                                egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                                egui::Shape::Vec(items) => {
                                    for item in items {
                                        collect_text(item, out);
                                    }
                                }
                                _ => {}
                            }
                        }
                        let mut painted = Vec::new();
                        for clipped in &output.shapes {
                            collect_text(&clipped.shape, &mut painted);
                        }
                        let joined = painted.join("\n");
                        if verified_recovery {
                            assert!(joined.contains(t!("Unsubscribe")), "recovered pill label missing: {joined}");
                            assert!(!joined.contains(t!("Unsubscribe result not confirmed.")));
                        } else {
                            assert!(joined.contains(t!("Unsubscribe result not confirmed.")), "unconfirmed pill label missing: {joined}");
                            assert!(!joined.contains(icons::PLUS), "failed unsubscribe must never paint Subscribe '+' icon");
                        }
                        assert!(joined.contains("Core Framework"), "resolved missing dependency title must paint");
                        assert!(joined.contains("Fix shadows"), "sanitized changelog note must paint");
                    });
                    time += 0.12;
                }
            }
        }
    }

    #[test]
    fn w53_verified_filtered_native_workshop_page_keeps_pager() {
        let (owner, app) = (41, 620);
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(880.0, 420.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut time = 1.0;

        for tab in [WorkshopTab::Browse, WorkshopTab::Subscribed] {
            let mut bp = BigPicture::default();
            bp.workshop.bind(owner);
            bp.workshop.set_language("english");
            bp.workshop.observe_detail_epoch(owner, 9);
            bp.workshop.reset_catalog_for_app(app);
            bp.workshop.active_tab = tab;
            bp.open(Page::Workshop(owner, app, None), time);

            // Page 1: total=31 with all 30 raw Steam rows explicitly filtered.
            let req1 = search_test_request(&mut bp.workshop, tab, true, false, 1, "");
            bp.workshop.event(&Event::WorkshopResults {
                request_id: req1,
                total: 31,
                items: Vec::new(),
            });

            let (shown1, total1, rev1, items1) = if tab == WorkshopTab::Browse {
                (
                    bp.workshop.browse_receipt.shown_page(),
                    bp.workshop.browse_total,
                    bp.workshop.browse_revision,
                    &bp.workshop.browse_items,
                )
            } else {
                (
                    bp.workshop.sub_receipt.shown_page(),
                    bp.workshop.sub_total,
                    bp.workshop.sub_revision,
                    &bp.workshop.sub_items,
                )
            };
            assert_eq!(shown1, Some(1), "verified filtered page 1 must confirm cursor");
            assert_eq!(total1, 31);
            assert_eq!(rev1, req1, "desktop page generation must match raw page request");
            assert!(items1.is_empty(), "filtered item metadata must not leak into catalog");
            assert!(bp.workshop.items.is_empty(), "filtered item metadata must not populate records");
            assert_eq!(shown_catalog_pager(shown1, total1), Some(2));

            let empty_msg = catalog_empty_message(tab, shown1, total1, false, DependencyFilter::All, false);
            assert_eq!(empty_msg, t!("No public content on this page."));
            assert_ne!(empty_msg, t!("You're not subscribed to any Workshop items for this game."));

            // Render verified empty-projection page + pager pills with real texture consumer.
            let prev_id = Id::unique(("ws-page-prev", owner, app, tab as u8));
            let next_id = Id::unique(("ws-page-next", owner, app, tab as u8));
            let page_text = t!("Page {page} of {pages}", page = 1, pages = 2);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                paint::wrapped(ui.painter(), pos2(20.0, 20.0), empty_msg, w::font(20.0), egui::Color32::WHITE, 800.0, 2);
                paint::wrapped(ui.painter(), pos2(20.0, 60.0), &page_text, w::font(18.0), egui::Color32::WHITE, 800.0, 1);
                let _ = workshop_pill(
                    &mut bp, ui, &theme, 1.0, prev_id, pos2(20.0, 100.0), 220.0,
                    Some(icons::CARET_LEFT), t!("Previous"), paint::Kind::Muted, QaAction::PreviousPage,
                );
                let _ = workshop_pill(
                    &mut bp, ui, &theme, 1.0, next_id, pos2(260.0, 100.0), 220.0,
                    Some(icons::CARET_RIGHT), t!("Next"), paint::Kind::Secondary, QaAction::NextPage,
                );
                assert!(!bp.focus.exists(prev_id));
                assert!(bp.focus.exists(next_id));
                bp.focus.end(&[next_id], next_id);
            });
            textures.with_frame(&mut out, |frame, output| {
                let mut painted = Vec::new();
                fn collect_text(shape: &egui::Shape, out: &mut Vec<String>) {
                    match shape {
                        egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                        egui::Shape::Vec(items) => {
                            for item in items {
                                collect_text(item, out);
                            }
                        }
                        _ => {}
                    }
                }
                for clipped in &output.shapes {
                    collect_text(&clipped.shape, &mut painted);
                }
                let joined = painted.join("\n");
                assert!(joined.contains(t!("No public content on this page.")), "missing empty-page copy: {joined}");
                assert!(joined.contains(&page_text), "missing pager label: {joined}");
                assert!(joined.contains(t!("Next")), "missing Next button: {joined}");
                assert!(!joined.contains(t!("You're not subscribed to any Workshop items for this game.")));
                assert!(frame.image(egui::TextureId::Managed(0)).is_some());
            });
            time += 0.12;

            // Single Next action emits exactly one page 2 query for this scope.
            let Some(Command::QueryNativeWorkshop {
                request_id: req2, app_id, query_type, page, search, ..
            }) = step_catalog_page(&mut bp, app, tab, "english", true, 1)
            else {
                panic!("Next on verified filtered page 1 must emit one page 2 query");
            };
            assert!(req2 > req1);
            assert_eq!(app_id, app);
            assert_eq!(page, 2);
            assert!(search.is_empty());
            assert_eq!(query_type, match tab {
                WorkshopTab::Browse => bp.workshop.sort.query().0,
                WorkshopTab::Subscribed => client::workshop::WORKSHOP_QUERY_SUBSCRIBED,
                WorkshopTab::History => unreachable!(),
            });
            assert!(
                step_catalog_page(&mut bp, app, tab, "english", true, 1).is_none(),
                "in-flight page 2 query must not emit a duplicate request"
            );
            assert!(
                bp.workshop.list_query_command(app, tab, "english", true, false).is_none(),
                "idle frame while page 2 is in-flight must not re-query"
            );

            // Stale page 1 reply cannot settle or overwrite the pending page 2 turn.
            bp.workshop.event(&Event::WorkshopResults {
                request_id: req1,
                total: 31,
                items: Vec::new(),
            });
            let loading_after_stale = if tab == WorkshopTab::Browse {
                bp.workshop.browse_receipt.loading()
            } else {
                bp.workshop.sub_receipt.loading()
            };
            assert!(loading_after_stale);

            // Page 2 arrives with the single surviving public card (id=31) and opens its detail.
            let card31 = WorkshopEntry {
                id: 31,
                title: "Public Card 31".into(),
                preview: None,
                description: String::new(),
                size: 4096,
                subscriptions: 12,
                favorited: 3,
                updated: 1_700_000_000,
                votes_up: 10,
                votes_down: 1,
                tags: vec![],
            };
            bp.workshop.event(&Event::WorkshopResults {
                request_id: req2,
                total: 31,
                items: vec![card31.clone()],
            });
            let (shown2, rev2) = if tab == WorkshopTab::Browse {
                (bp.workshop.browse_receipt.shown_page(), bp.workshop.browse_revision)
            } else {
                (bp.workshop.sub_receipt.shown_page(), bp.workshop.sub_revision)
            };
            assert_eq!(shown2, Some(2));
            assert_eq!(rev2, req2);
            assert_eq!(shown_catalog_pager(shown2, 31), Some(2));
            assert_eq!(bp.workshop.catalog_entry(app, 31).map(|e| e.title.as_str()), Some("Public Card 31"));

            // On reconnect the retained page number is only request intent:
            // the real pager geometry must not appear until a fresh reply.
            bp.workshop.event(&Event::Link(client::Link::Offline));
            bp.workshop.event(&Event::Link(client::Link::Online));
            let recovered = search_test_request(&mut bp.workshop, tab, true, false, 2, "");
            for delivered in [false, true] {
                if delivered {
                    bp.workshop.event(&Event::WorkshopResults {
                        request_id: recovered, total: 31, items: vec![card31.clone()],
                    });
                }
                let (receipt, total) = if tab == WorkshopTab::Browse {
                    (&bp.workshop.browse_receipt, bp.workshop.browse_total)
                } else {
                    (&bp.workshop.sub_receipt, bp.workshop.sub_total)
                };
                let pager = receipt.shown_page().and_then(|page| {
                    shown_catalog_pager(Some(page), total).map(|pages| (page, pages))
                });
                let mut previous_presented = false;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), ..Default::default()
                }, |ui| {
                    bp.focus.begin(ui, None, false);
                    if let Some((page, pages)) = pager {
                        let text = t!("Page {page} of {pages}", page = page, pages = pages);
                        paint::wrapped(ui.painter(), pos2(20.0, 60.0), &text, w::font(18.0),
                            egui::Color32::WHITE, 800.0, 1);
                        let _ = workshop_pill(
                            &mut bp, ui, &theme, 1.0, prev_id, pos2(20.0, 100.0), 220.0,
                            Some(icons::CARET_LEFT), t!("Previous"), paint::Kind::Secondary,
                            QaAction::PreviousPage,
                        );
                    }
                    previous_presented = bp.focus.exists(prev_id);
                    bp.focus.end(&[prev_id], prev_id);
                });
                textures.finish(&mut output);
                assert_eq!(pager, delivered.then_some((2, 2)));
                assert_eq!(previous_presented, delivered);
                assert_eq!(bp.workshop.catalog_entry(app, 31).is_some(), delivered);
                time += 0.12;
            }

            open_catalog_detail(
                &mut bp,
                tab,
                2,
                ListAnchor { owner, app, item: 31, neighbor: None },
                time,
            );
            assert_eq!(bp.page(), Page::Workshop(owner, app, Some(31)));

            // True total=0: no pager, and uses the true empty/unsubscribed copy.
            bp.workshop.reset_catalog_for_app(app + 1);
            let req0 = bp.workshop.list_query_command(app + 1, tab, "english", true, false);
            let Some(Command::QueryNativeWorkshop { request_id: req0_id, page: 1, .. }) = req0 else {
                panic!("expected initial query for true-zero app");
            };
            bp.workshop.event(&Event::WorkshopResults {
                request_id: req0_id,
                total: 0,
                items: Vec::new(),
            });
            let shown0 = if tab == WorkshopTab::Browse {
                bp.workshop.browse_receipt.shown_page()
            } else {
                bp.workshop.sub_receipt.shown_page()
            };
            assert_eq!(shown0, Some(1));
            assert_eq!(shown_catalog_pager(shown0, 0), None);
            assert!(step_catalog_page(&mut bp, app + 1, tab, "english", true, 1).is_none());
            let zero_msg = catalog_empty_message(tab, shown0, 0, false, DependencyFilter::All, false);
            if tab == WorkshopTab::Subscribed {
                assert_eq!(zero_msg, t!("You're not subscribed to any Workshop items for this game."));
            } else {
                assert_eq!(zero_msg, t!("This game has no Workshop items that match."));
            }

            // Unverified / contradictory page (WorkshopQueryFailed): never confirms page or allows paging.
            bp.workshop.reset_catalog_for_app(app + 2);
            let req_bad = bp.workshop.list_query_command(app + 2, tab, "english", true, false);
            let Some(Command::QueryNativeWorkshop { request_id: req_bad_id, page: 1, .. }) = req_bad else {
                panic!("expected initial query for failed app");
            };
            bp.workshop.event(&Event::WorkshopQueryFailed {
                request_id: req_bad_id,
                error: "Workshop page could not be verified.".into(),
            });
            let (shown_bad, failed_bad) = if tab == WorkshopTab::Browse {
                (bp.workshop.browse_receipt.shown_page(), bp.workshop.browse_receipt.failed())
            } else {
                (bp.workshop.sub_receipt.shown_page(), bp.workshop.sub_receipt.failed())
            };
            assert_eq!(shown_bad, None);
            assert!(failed_bad);
            assert_eq!(shown_catalog_pager(shown_bad, 31), None);
            assert!(step_catalog_page(&mut bp, app + 2, tab, "english", true, 1).is_none());
        }
    }
}

#[cfg(test)]
#[test]
fn ui_w15_workshop_closed_field_cannot_claim_an_unsubmitted_draft() {
    let mut h = History {
        owner: 42, catalog_app: 73, search_text: "beta".into(),
        submitted_search: "alpha".into(), search_osk_open: true, ..Default::default()
    };
    assert_eq!(h.displayed_search(), "beta");
    h.search_osk_open = false;
    assert_eq!(h.displayed_search(), "alpha");
    for tab in [WorkshopTab::Browse, WorkshopTab::Subscribed] {
        assert!(matches!(h.build_query_command(73, tab, "english"),
            Some(Command::QueryNativeWorkshop { search, .. }) if search == "alpha"));
    }
    h.search_osk_open = true;
    h.apply_catalog_search(CatalogSearchAction::Submit);
    assert_eq!(h.displayed_search(), "beta");
    assert!(matches!(h.build_query_command(73, WorkshopTab::Browse, "english"),
        Some(Command::QueryNativeWorkshop { search, .. }) if search == "beta"));
}


#[cfg(test)]
mod m51o_management_regression {
    use super::*;

    fn key(app: AppId, page: u32) -> QueryKey {
        QueryKey { owner: 41, app, subscribed: true, page, query_type: 0,
            days: 0, search: String::new(), language: "english" }
    }

    fn fixture() -> History {
        let mut h = History { owner:41, catalog_app:11, active_tab:WorkshopTab::Subscribed,
            language:"english", detail_launch_epoch:3, sub_page:2, ..Default::default() };
        let accepted = h.allocate_req();
        assert!(h.sub_receipt.begin(accepted,key(11,2)));
        results(&mut h,accepted,75,&[7,8]);
        assert_eq!(h.sub_receipt.shown_page(),Some(2));
        assert_eq!(h.sub_revision,accepted);
        let row=h.items.get_or_default(7);
        row.app=11;row.detail_cached=true;row.positive_subscribed=true;
        let anchor=ListAnchor {owner:41,app:11,item:8,neighbor:Some(7)};
        h.catalog_focus=Some(CatalogFocus {tab:WorkshopTab::Subscribed,page:2,revision:accepted,index:1,anchor});
        h
    }

    fn results(h: &mut History, request_id: u64, total: u64, ids: &[u64]) {
        h.event(&Event::WorkshopResults {request_id,total,
            items:ids.iter().map(|&id| WorkshopEntry {id,..Default::default()}).collect()});
    }

    fn unsubscribe(h: &mut History) -> WorkshopMutationTicket {
        let Some(Command::WorkshopMutation(ticket))=h.track_command(
            UnsubscribeTarget {owner:41,app:11,item:7},
            Command::UnsubscribeWorkshop {app_id:11,file_id:7})
            else {panic!("synthetic unsubscribe must use the real admission path")};
        ticket
    }

    fn put_current_item(h: &mut History) {
        let row=h.items.get_or_default(8);
        row.app=11;row.detail_cached=true;row.positive_subscribed=true;
        row.title="new item".into();row.download=Some(true);
    }

    #[test]
    fn m51o_exact_success_without_record_retires_only_matching_catalog() {
        for hidden in [false,true] {
            let mut h=fixture();
            let ticket=unsubscribe(&mut h);
            if hidden {
                h.blocked.insert((11,7),WorkshopItemFailure::Hidden);
                h.items.retain(|id,_|*id!=7);
                h.sub_items.retain(|row|row.id!=7);
            } else {
                // Use the actual bounded ReadCache rather than synthesizing a miss.
                for id in 100..(100+96) {h.items.get_or_default(id).app=11;}
            }
            assert!(h.items.get(&7).is_none());
            put_current_item(&mut h);
            let anchor=h.catalog_focus.unwrap().anchor;
            let stale=h.allocate_req();
            assert!(h.sub_receipt.begin(stale,key(11,2)));
            h.event(&Event::WorkshopMutationResult {ticket,result:Ok(())});
            assert!(h.sub_receipt.needs_initial_load(), "successful receipt must retire old count/page even without metadata");
            assert_eq!((h.sub_total,h.sub_revision,h.sub_page),(0,0,2));
            assert!(h.sub_items.is_empty());
            assert_eq!(h.catalog_return,Some((WorkshopTab::Subscribed,2,anchor)));
            assert!(h.items.get(&7).is_none(),"never resurrect hidden or evicted metadata");
            assert_eq!(h.detail(11,8).unwrap().title,"new item");
            assert_eq!(h.detail(11,8).unwrap().download,Some(true));
            results(&mut h,stale,75,&[7,8]);
            assert!(h.sub_receipt.needs_initial_load() && h.sub_items.is_empty());
            let fresh=h.allocate_req();
            assert!(h.sub_receipt.begin(fresh,key(11,2)));
            for result in [Ok(()),Err("late".into())] {
                h.event(&Event::WorkshopMutationResult {ticket,result});
                assert!(h.sub_receipt.loading(),"duplicate result cannot retire replacement");
            }
            results(&mut h,fresh,74,&[8]);
            assert_eq!((h.sub_receipt.shown_page(),h.sub_revision,h.sub_total),(Some(2),fresh,74));
            assert_eq!(h.sub_items.iter().map(|row|row.id).collect::<Vec<_>>(),vec![8]);
        }
    }

    #[test]
    fn m51o_evicted_success_preserves_explicit_page_turn_and_foreign_game() {
        let mut h=fixture();
        let ticket=unsubscribe(&mut h);
        h.items.retain(|id,_|*id!=7);
        h.sub_page=3;
        let old=h.allocate_req();
        assert!(h.sub_receipt.begin(old,key(11,3)));
        h.event(&Event::WorkshopMutationResult {ticket,result:Ok(())});
        assert_eq!(h.sub_page,3,"explicit destination must not revert to outgoing page");
        assert!(h.sub_receipt.needs_initial_load());
        results(&mut h,old,75,&[7,8]);
        assert!(h.sub_receipt.needs_initial_load() && h.sub_items.is_empty());

        let mut h=fixture();
        let ticket=unsubscribe(&mut h);
        h.items.retain(|id,_|*id!=7);
        h.catalog_app=12;
        h.sub_receipt=CatalogReceipt::default();
        let next=h.allocate_req();
        assert!(h.sub_receipt.begin(next,key(12,1)));
        h.event(&Event::WorkshopMutationResult {ticket,result:Ok(())});
        assert!(h.sub_receipt.loading());
        results(&mut h,next,1,&[99]);
        assert_eq!(h.sub_receipt.shown_page(),Some(1));
        assert_eq!(h.sub_items[0].id,99);
    }

    #[test]
    fn m51o_exact_readback_retires_contradictory_page_without_assigning_a_write_success() {
        for verified in [false,true] {
            let mut h=fixture();
            let ticket=unsubscribe(&mut h);
            h.event(&Event::WorkshopMutationResult {ticket,result:Err("lost reply".into())});
            let original=h.unconfirmed(11,7).unwrap();
            put_current_item(&mut h);
            let anchor=h.catalog_focus.unwrap().anchor;
            let old=h.allocate_req();
            assert!(h.sub_receipt.begin(old,key(11,2)));
            assert!(!h.apply_verified_membership(Unconfirmed {request:WorkshopMutationTicket::new(41,11,7,false).unwrap(),..original},verified));
            assert!(h.sub_receipt.loading());
            assert!(h.apply_verified_membership(original,verified));
            assert_eq!(h.is_subscribed_in_view(11,7),Some(verified));
            assert!(!h.detail(11,7).unwrap().kept_files,"membership read does not confirm prior Keep");
            assert_eq!(h.detail(11,8).unwrap().download,Some(true));
            if verified {
                assert!(h.sub_receipt.loading(),"unchanged prior membership is not a mutation success");
                assert!(h.sub_receipt.finish(old,true));
            } else {
                assert!(h.sub_receipt.needs_initial_load(),"verified removal cannot leave stale subscribed rows");
                assert_eq!(h.catalog_return,Some((WorkshopTab::Subscribed,2,anchor)));
                assert!(h.sub_items.is_empty());
                assert_eq!((h.sub_revision,h.sub_total),(0,0));
                assert!(!h.sub_receipt.finish(old,true));
            }
            assert!(!h.apply_verified_membership(original,verified));
        }
    }

    #[test]
    fn m51o_evicted_old_receipt_preserves_new_review_or_requires_fresh_membership() {
        for success in [true,false] {
            let mut h=fixture();
            let ticket=unsubscribe(&mut h);
            h.items.retain(|id,_|*id!=7 && *id!=8);
            let target=UnsubscribeTarget {owner:41,app:11,item:8};
            let review=UnsubscribeReview {target,
                visit:DetailVisit {owner:41,launch_epoch:3,app:11,item:8,
                    language:"english",page_epoch:21,parent:None},
                rechecking:false,recheck_positive:None};
            h.confirm_unsubscribe=Some(review);
            assert_eq!(h.unsubscribe_review_available(target),Some(true));
            h.event(&Event::WorkshopMutationResult {ticket,
                result:if success {Ok(())} else {Err("lost reply".into())}});
            if success {
                assert_eq!(h.unsubscribe_review_available(target),Some(false));
                assert_eq!(h.confirm_unsubscribe.unwrap().target,target);
                assert!(h.confirm_unsubscribe.unwrap().rechecking);
                assert!(h.track_command(target,Command::UnsubscribeWorkshop {app_id:11,file_id:8}).is_none());
            } else {
                assert_eq!(h.confirm_unsubscribe,Some(review));
                assert_eq!(h.unsubscribe_review_available(target),Some(true));
                assert!(h.unconfirmed(11,7).is_some());
                assert!(h.sub_receipt.shown_page().is_some());
            }
            // Duplicate/opposite outcome from this old receipt cannot
            // change B's independently scoped review, focus, or progress.
            let before=h.confirm_unsubscribe;
            h.event(&Event::WorkshopMutationResult {ticket,
                result:if success {Err("late".into())} else {Ok(())}});
            assert_eq!(h.confirm_unsubscribe,before);
            assert!(h.items.get(&8).is_none());
        }
    }
}
