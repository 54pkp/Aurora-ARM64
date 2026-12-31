//! Store: rendered natively from Steam's store JSON (no web view).
//! Payment is the only step that leaves the app: Steam only accepts it on its website.
//! Search suggestions, redesigned Store bar, Discovery Queue walkthrough,
//! microtrailers on hover, and wishlist reordering adapted from upstream work by `madonchik123`.

use ui::widgets::EditMenu;
use i18n::t;
use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use model::AppId;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use store::browse::BrowseInfo;
use store::{Details, Item, Section, html::Block};
use self::{platform_filter::{HomePlatformCache, PlatformCatalog, home_scope}, platforms::{LABELS as PLATFORM_LABELS, PlatformSelection}};
use ui::{Theme, icons, widgets as w};

#[path = "store_more.rs"]
mod more;
pub(crate) use more::{NativeShelf,NativeShelfScope,NativeShelfStamp,NativeShelfPage,NativeShelfStatus,NativeShelfClassification,NativeShelfAction,native_query_offer};
#[path = "store_discovery.rs"]
mod discovery;
#[path = "store_suggest.rs"]
mod suggest;
#[path = "store_micro.rs"]
mod micro;
#[path = "store_points.rs"]
mod points;
mod platform_filter;
mod platforms;

const WISHLIST_RETRY_QUOTE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq)]
enum WishItemsRetry { Queued, Started }

struct WishItemsProgress {
    items: Vec<store::query::QueryItem>,
    by_id: HashSet<AppId>,
    observed_at: HashMap<AppId, Instant>,
    // Rows copied from the previous attempt keep their original expiry.
    carried: HashSet<AppId>,
    retry: Option<WishItemsRetry>,
    snapshot: Arc<[store::query::QueryItem]>,
    total_requested: usize,
    done: bool,
    error: Option<String>,
}

impl WishItemsProgress {
    fn new(total_requested: usize) -> Self {
        Self {
            items: Vec::with_capacity(total_requested.min(256)),
            by_id: HashSet::with_capacity(total_requested.min(256)),
            observed_at: HashMap::new(),
            carried: HashSet::new(),
            retry: None,
            snapshot: Arc::from(Vec::new()),
            total_requested,
            done: total_requested == 0,
            error: None,
        }
    }

    fn push_chunk(&mut self, chunk: Vec<store::query::QueryItem>) -> bool {
        let mut added = false;
        let now = Instant::now();
        for item in chunk {
            if item.app_id != 0 && self.by_id.insert(item.app_id) {
                self.observed_at.insert(item.app_id, now);
                self.items.push(item);
                added = true;
            }
        }
        if added {
            self.snapshot = Arc::from(self.items.as_slice());
        }
        added
    }

    fn quote_fresh(&self, item: &store::query::QueryItem, now: Instant) -> bool {
        self.observed_at.get(&item.app_id).is_some_and(|seen|
            now.saturating_duration_since(*seen) < WISHLIST_RETRY_QUOTE_TTL)
            && native_query_offer(item).is_some()
    }

    fn queue_retry(&self, ids: &[AppId], now: Instant) -> Option<Self> {
        if !self.done { return None; }
        let mut next = Self::new(ids.len());
        next.retry = Some(WishItemsRetry::Queued);
        for item in &self.items {
            let id = item.app_id;
            if ids.binary_search(&id).is_ok() && self.quote_fresh(item, now) {
                next.by_id.insert(id);
                next.carried.insert(id);
                next.observed_at.insert(id, self.observed_at[&id]);
                next.items.push(item.clone());
            }
        }
        if next.items.len() == ids.len() { return None; }
        next.snapshot = Arc::from(next.items.as_slice());
        Some(next)
    }

    // These immutable quotes were validated when copied. Only their original
    // observation deadline or provider's timed discount can now expire them.
    fn expire_carried(&mut self, now: Instant) -> Option<Duration> {
        if self.carried.is_empty() { return None; }
        let mut next_expiry: Option<Duration> = None;
        let mut expired = HashSet::new();
        let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok();
        for item in &self.items {
            let id = item.app_id;
            if !self.carried.contains(&id) { continue; }
            let observation = WISHLIST_RETRY_QUOTE_TTL.saturating_sub(
                now.saturating_duration_since(self.observed_at[&id]));
            let remaining = if item.discount_ends == 0 {
                observation
            } else {
                observation.min(wall.map_or(Duration::ZERO, |wall|
                    Duration::from_secs(item.discount_ends).saturating_sub(wall)))
            };
            if remaining.is_zero() {
                expired.insert(id);
            } else {
                next_expiry = Some(next_expiry.map_or(remaining, |expiry| expiry.min(remaining)));
            }
        }
        if !expired.is_empty() {
            self.items.retain(|item| !expired.contains(&item.app_id));
            for id in expired {
                self.carried.remove(&id);
                self.by_id.remove(&id);
                self.observed_at.remove(&id);
            }
            self.snapshot = Arc::from(self.items.as_slice());
        }
        next_expiry
    }

    fn finish(&mut self, result: store::Result<Vec<store::query::QueryItem>>) {
        match result {
            Ok(final_items) => {
                self.push_chunk(final_items);
                self.error = None;
            }
            Err(e) => {
                // A later chunk can fail after earlier pages were hydrated.
                self.error = Some(e.to_string());
            }
        }
        self.done = true;
    }

    fn batch(&self) -> WishlistItemsBatch {
        WishlistItemsBatch {
            items: self.snapshot.clone(),
            total_requested: self.total_requested,
            done: self.done,
            error: self.error.clone(),
        }
    }
}

/// One weak, epoch-bound publication target for both initial fetches and retries.
#[derive(Clone)]
struct WishItemsRead {
    slot: Weak<Mutex<WishItemsProgress>>,
    epoch_ref: Arc<AtomicU64>,
    epoch: u64,
    egui: egui::Context,
}

impl WishItemsRead {
    fn cancelled(&self) -> bool {
        self.epoch_ref.load(Ordering::Acquire) != self.epoch || self.slot.strong_count() == 0
    }

    fn publish(&self, chunk: Vec<store::query::QueryItem>) {
        if self.cancelled() { return; }
        if let Some(slot) = self.slot.upgrade() {
            let updated = {
                let mut guard = slot.lock().unwrap();
                !guard.done && guard.push_chunk(chunk)
            };
            if updated { self.egui.request_repaint(); }
        }
    }

    fn finish(&self, result: store::Result<Vec<store::query::QueryItem>>) {
        if self.cancelled() { return; }
        if let Some(slot) = self.slot.upgrade() {
            {
                let mut guard = slot.lock().unwrap();
                if guard.done { return; }
                guard.finish(result);
            }
            self.egui.request_repaint();
        }
    }
}

/// Lightweight per-frame snapshot of progressively hydrated wishlist items.
#[derive(Clone)]
pub(crate) struct WishlistItemsBatch {
    pub items: Arc<[store::query::QueryItem]>,
    pub total_requested: usize,
    pub done: bool,
    pub error: Option<String>,
}

enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}
type Shared<T> = Arc<Mutex<Load<T>>>;

// Read-only anonymous package metadata: exactly one in flight, at most eight
// recent outcomes (including misses), 60s maximum age and 2s start spacing.
// No raw response bytes are saved, and a view change cannot attach old results.
type PackageQuery = store::edition_options::PackageQuery;
type PackagePrice = store::edition_options::PackagePrice;
type PackageResult = (PackageQuery, std::time::Instant, PackageObservation);
#[derive(Clone)]
pub(crate) enum PackageObservation {
    Loading,
    Busy,
    Retry { since: std::time::Instant },
    Unavailable,
    Ready(PackagePrice),
}
const PACKAGE_PRICE_TTL: std::time::Duration = std::time::Duration::from_secs(60);
const PACKAGE_PRICE_GAP: std::time::Duration = std::time::Duration::from_secs(2);
const PACKAGE_PRICE_LIMIT: usize = 8;

#[derive(Default)]
struct PackagePriceReads {
    scope: Option<(model::SteamId, u64, AppId, u64, u64)>, // owner, launch, app, login, visit
    active: Option<(PackageQuery, Shared<Option<PackagePrice>>, tokio::task::AbortHandle, std::time::Instant)>,
    cache: Vec<PackageResult>,
    last_started: Option<std::time::Instant>,
}
impl PackagePriceReads {
    fn retire(&mut self) {
        if let Some((_, _, worker, _)) = self.active.take() { worker.abort(); }
        self.scope = None;
        self.cache.clear();
        // Keep start spacing even across app/login/visit changes.
    }
    fn poll(&mut self, now: std::time::Instant) {
        self.cache.retain(|(_, at, _)| now.duration_since(*at) < PACKAGE_PRICE_TTL);
        let result = self.active.as_ref().and_then(|(_, slot, _, started)| {
            if now.duration_since(*started) >= std::time::Duration::from_secs(4) {
                return Some(PackageObservation::Retry { since: now });
            }
            let value = slot.try_lock().ok()?;
            package_price_outcome(&value, now)
        });
        if let Some(result) = result {
            let (key, _, worker, started) = self.active.take().expect("finished package read");
            worker.abort();
            // Age from request start, never from a UI poll after a long sleep.
            if now.duration_since(started) < PACKAGE_PRICE_TTL {
                self.remember(key, started, result);
            }
        }
    }
    fn remember(&mut self, key: PackageQuery, at: std::time::Instant, result: PackageObservation) {
        self.cache.retain(|(old, _, _)| old != &key);
        if self.cache.len() == PACKAGE_PRICE_LIMIT { self.cache.remove(0); }
        self.cache.push((key, at, result));
    }

    fn cached_blocking(&self, query: &PackageQuery, now: std::time::Instant) -> bool {
        self.cache.iter().any(|(key, at, result)|
            key == query && now.duration_since(*at) < PACKAGE_PRICE_TTL && match result {
                PackageObservation::Ready(_) | PackageObservation::Unavailable => true,
                PackageObservation::Retry { since } => now.duration_since(*since) < PACKAGE_PRICE_GAP,
                PackageObservation::Busy | PackageObservation::Loading => false,
            })
    }

    fn can_start(&self, query: &PackageQuery, now: std::time::Instant) -> bool {
        package_read_start_allowed(self.active.is_some(), self.cached_blocking(query, now), self.last_started, now)
    }

    fn observe_denial(&mut self, key: PackageQuery, now: std::time::Instant) -> bool {
        if self.active.as_ref().is_some_and(|(active, _, _, _)| active == &key)
            || self.cached_blocking(&key, now)
        {
            return false;
        }
        self.remember(key, now, PackageObservation::Busy);
        true
    }

    fn observations(&self, now: std::time::Instant) -> HashMap<u32, PackageObservation> {
        let mut observed = HashMap::new();
        for (key, at, result) in &self.cache {
            if now.duration_since(*at) >= PACKAGE_PRICE_TTL { continue; }
            if matches!(result, PackageObservation::Ready(value) if !value.matches(key)) { continue; }
            observed.insert(key.package_id(), result.clone());
        }
        if let Some((key, _, _, _)) = &self.active {
            observed.insert(key.package_id(), PackageObservation::Loading);
        }
        observed
    }
}

fn package_price_outcome(
    value: &Load<Option<PackagePrice>>,
    now: std::time::Instant,
) -> Option<PackageObservation> {
    match value {
        Load::Loading => None,
        Load::Ready(Some(result)) => Some(PackageObservation::Ready(result.clone())),
        Load::Ready(None) => Some(PackageObservation::Unavailable),
        Load::Failed(_) => Some(PackageObservation::Retry { since: now }),
    }
}
fn package_read_start_allowed(active: bool, cached: bool, last: Option<std::time::Instant>,
    now: std::time::Instant) -> bool {
    !active && !cached && last.is_none_or(|time| now.duration_since(time) >= PACKAGE_PRICE_GAP)
}

#[cfg(test)]
#[test]
fn m25b_failed_package_read_keeps_base_quote_and_suppresses_retry_burst() {
    use std::time::{Duration,Instant};
    let start=Instant::now();
    assert!(package_price_outcome(&Load::Loading, start).is_none());
    assert!(matches!(package_price_outcome(&Load::Failed("synthetic timeout".into()), start),
        Some(PackageObservation::Retry { since }) if since == start));
    assert!(matches!(package_price_outcome(&Load::Ready(None), start),
        Some(PackageObservation::Unavailable)));
    assert!(!package_read_start_allowed(true,false,None,start));
    assert!(!package_read_start_allowed(false,true,None,start));
    assert!(!package_read_start_allowed(false,false,Some(start),start+Duration::from_millis(1999)));
    assert!(package_read_start_allowed(false,false,Some(start),start+Duration::from_secs(2)));
}

// The native Search grid starts with one ranked SearchSuggestions result.
// Query's offset service does not accept this text. Explicit expansion asks
// for a larger bounded prefix of the same suggestion request, never page two.
const NATIVE_SEARCH_LIMIT: u32 = 19;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NativeSearchNextKind { Load, Loading, Retry, Refresh }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NativeSearchNext {
    pub(crate) generation: u64,
    revision: u64,
    limit: u32,
    pub(crate) kind: NativeSearchNextKind,
}

#[cfg(test)]
impl NativeSearchNext {
    pub(crate) fn fixture(generation: u64, revision: u64, limit: u32, kind: NativeSearchNextKind) -> Self {
        Self { generation, revision, limit, kind }
    }
}

struct NativeSearchExtension {
    limit: u32,
    slot: Shared<store::query::SearchPage>,
    worker: tokio::task::AbortHandle,
}
impl Drop for NativeSearchExtension {
    fn drop(&mut self) { self.worker.abort(); }
}

struct NativeSearchRead {
    query: String,
    excluded: Vec<u32>,
    account_tags: Option<Arc<[u32]>>,
    slot: Shared<store::query::SearchPage>,
    worker: tokio::task::AbortHandle,
    drawn: bool,
    published: bool,
    generation: u64,
    revision: u64,
    expanded: Option<store::query::SearchPage>,
    extension: Option<NativeSearchExtension>,
    extension_error: Option<NativeSearchNextKind>,
    exhausted: bool,
}

impl NativeSearchRead {
    fn result(&self) -> Option<Result<store::query::SearchPage, String>> {
        if let Some(page) = &self.expanded {
            return Some(Ok(page.clone()));
        }
        match &*self.slot.lock().unwrap() {
            Load::Loading => None,
            Load::Ready(page) => Some(Ok(page.clone())),
            Load::Failed(error) => Some(Err(error.clone())),
        }
    }

    fn with_page<R>(&self, f: impl FnOnce(&store::query::SearchPage) -> R) -> Option<R> {
        if let Some(page) = &self.expanded { return Some(f(page)); }
        match &*self.slot.lock().unwrap() {
            Load::Ready(page) => Some(f(page)),
            _ => None,
        }
    }

    fn next(&self) -> Option<NativeSearchNext> {
        if !self.published || self.exhausted { return None; }
        let (limit, kind) = if let Some(extension) = &self.extension {
            (extension.limit, NativeSearchNextKind::Loading)
        } else {
            (self.with_page(|page| page.next_suggestion_limit()).flatten()?,
             self.extension_error.unwrap_or(NativeSearchNextKind::Load))
        };
        Some(NativeSearchNext { generation: self.generation, revision: self.revision, limit, kind })
    }

    fn cancel_extension(&mut self) {
        if self.extension.take().is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    fn poll_extension(&mut self) {
        let Some(extension) = &self.extension else { return; };
        let complete = match &*extension.slot.lock().unwrap() {
            Load::Loading => return,
            Load::Ready(page) => Ok(page.clone()),
            Load::Failed(error) => Err(error.clone()),
        };
        let limit = extension.limit;
        self.extension = None; // retire the exact completed worker/slot
        self.revision = self.revision.wrapping_add(1);
        match complete {
            Ok(page) => match self.with_page(|old| old.verified_suggestion_growth(&page, limit)).flatten() {
                Some(true) => {
                    self.expanded = Some(page);
                    self.extension_error = None;
                }
                Some(false) => {
                    // The verified replacement may add tag evidence for an
                    // existing app even without adding rows. Reproject the
                    // current cards; do not spuriously reopen pagination.
                    self.expanded = Some(page);
                    self.exhausted = true;
                    self.extension_error = None;
                }
                None => {
                    // Never concatenate reordered or incomplete prefixes.
                    self.extension_error = Some(NativeSearchNextKind::Refresh);
                }
            },
            Err(_) => self.extension_error = Some(NativeSearchNextKind::Retry),
        }
    }
}

impl Drop for NativeSearchRead {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct StoreShotKey {
    pub(crate) full: String,
    pub(crate) thumb: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoreShotScope {
    pub(crate) account: (model::SteamId, u64),
    pub(crate) app: AppId,
    country: String,
    language: String,
    generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoreShot {
    pub(crate) scope: StoreShotScope,
    pub(crate) key: StoreShotKey,
    pub(crate) ordinal: usize,
}

impl StoreShot {
    #[cfg(test)]
    pub(crate) fn fixture(app: AppId, ordinal: usize, key: StoreShotKey) -> Self {
        Self {
            scope: StoreShotScope {
                account: (41, 1), app, country: "us".into(), language: "english".into(),
                generation: 1,
            },
            key,
            ordinal,
        }
    }
}

pub(crate) enum StoreShotFeed {
    Waiting,
    Unavailable,
    Failed,
    Empty,
    Ready(Vec<StoreShot>),
}

fn scope_store_shots(
    scope: StoreShotScope,
    shots: impl Iterator<Item = StoreShotKey>,
) -> StoreShotFeed {
    let mut seen = HashSet::new();
    let mut has_entries = false;
    let mut valid = Vec::new();
    for (ordinal, key) in shots.enumerate() {
        has_entries = true;
        if key.full.starts_with("https://") && key.thumb.starts_with("https://")
            && seen.insert(key.clone())
        {
            valid.push(StoreShot { scope: scope.clone(), key, ordinal });
        }
    }
    if !valid.is_empty() { StoreShotFeed::Ready(valid) }
    else if has_entries { StoreShotFeed::Failed }
    else { StoreShotFeed::Empty }
}

type StoreFront = (Vec<Item>, Vec<Section>);

const MAX_CURATOR_RECS_CACHE: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
struct CuratorsScope {
    owner: model::SteamId,
    launch_epoch: u64,
    country: String,
    language: String,
    excluded_descriptors: Vec<u32>,
}

struct CuratorsDirectoryRead {
    scope: CuratorsScope,
    slot: Shared<Arc<store::CuratorsPage>>,
    worker: Option<tokio::task::AbortHandle>,
}

impl Drop for CuratorsDirectoryRead {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

struct CuratorRecsRead {
    scope: CuratorsScope,
    slot: Shared<Arc<store::CuratorRecommendationsPage>>,
    worker: Option<tokio::task::AbortHandle>,
}

impl Drop for CuratorRecsRead {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

struct HomeHeroProjection<'a> {
    items: Vec<&'a Item>,
    pending: bool,
}

// Count only distinct eligible cards toward the existing personal hero
// minimum. A pending rating may sustain the group's anonymous skeleton, but
// can never supply hero art. No state or source ordering is mutated.
fn project_home_hero<'a>(
    items: &'a [Item], minimum: usize, limit: usize,
    mut rating: impl FnMut(AppId) -> Option<bool>,
) -> HomeHeroProjection<'a> {
    let mut eligible = HashSet::new();
    let mut safe = Vec::new();
    let mut pending = false;
    for item in items {
        if item.app_id == 0 { continue; }
        let status = rating(item.app_id);
        if status == Some(false) || !eligible.insert(item.app_id) { continue; }
        match status {
            Some(true) if safe.len() < limit => safe.push(item),
            None => pending = true,
            _ => {}
        }
    }
    if eligible.len() < minimum {
        safe.clear();
        pending = false;
    }
    HomeHeroProjection { items: safe, pending }
}

struct HomeShelfCard<'a> {
    item: &'a Item,
    ready: bool,
}

// Reserve a confirmed card only after its final local eligibility check. A
// pending placeholder has a separate reservation, so an unresolved earlier
// copy cannot exclude a later newly verified card. Preserve source order.
fn project_home_shelf<'a>(
    items: impl IntoIterator<Item = &'a Item>,
    shown: &mut HashSet<AppId>,
    pending: &mut HashSet<AppId>,
    mut rating: impl FnMut(AppId) -> Option<bool>,
) -> Vec<HomeShelfCard<'a>> {
    let mut local = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let id = item.app_id;
        if id == 0 { continue; }
        let status = rating(id);
        if status == Some(false) || shown.contains(&id) || !local.insert(id) {
            continue;
        }
        match status {
            Some(true) => {
                shown.insert(id);
                pending.remove(&id);
                out.push(HomeShelfCard { item, ready: true });
            }
            None if pending.insert(id) => out.push(HomeShelfCard { item, ready: false }),
            _ => {}
        }
    }
    out
}

const RECS_ADMISSION_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
const RECS_CARDS_DEADLINE: std::time::Duration = std::time::Duration::from_secs(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClassicRecsScope {
    owner: model::SteamId,
    launch_epoch: u64,
    language: &'static str,
}

#[derive(Default)]
struct ClassicRecsRead {
    scope: Option<ClassicRecsScope>,
    last_send: Option<std::time::Instant>,
}

impl ClassicRecsRead {
    fn set_scope(&mut self, scope: Option<ClassicRecsScope>) -> bool {
        if self.scope == scope {
            return false;
        }
        self.scope = scope;
        self.last_send = None;
        true
    }

    fn admission_grace(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        let sent = self.last_send?;
        let left = RECS_ADMISSION_GRACE.saturating_sub(now.saturating_duration_since(sent));
        (!left.is_zero()).then_some(left)
    }

    fn can_request(
        &self,
        now: std::time::Instant,
        pending: bool,
        has_result: bool,
        failed: u8,
        explicit: bool,
    ) -> bool {
        self.scope.is_some()
            && !pending
            && self.admission_grace(now).is_none()
            && if explicit {
                !has_result || failed != 0
            } else {
                self.last_send.is_none() && !has_result && failed == 0
            }
    }
}

struct PersonalShelves {
    sections: Arc<[Section]>,
    metadata_incomplete: bool,
}

struct Players {
    asked: std::time::Instant,
    slot: Shared<Option<u32>>,
    last: Option<u32>,
}

#[derive(Clone, PartialEq)]
enum View {
    Home,
    Section(String),
    Search(String),
    /// Everything by a developer or publisher: ("developer" | "publisher", name).
    Creator(String, String),
    App(AppId),
    Browse,
    Discovery(usize),
    Points,
    Wishlist,
    Cart,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FullSearchKey {
    term: String,
    owner: model::SteamId,
    login: u64,
    connection: Option<u64>,
    connection_floor: u64,
    locale: (String, String),
    wallet: Option<i32>,
    platform: u8,
    descriptors: Vec<u32>,
    tags: RecommendationPreference,
    revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FullTarget { App(AppId), Retry }

#[derive(Clone)]
struct FullPaint {
    // Reflow invalidates previous-frame activation, not the AppID return anchor.
    geometry: (u32, u32),
    visit: u64,
    frame: u64,
    targets: Vec<FullTarget>,
    visible: HashSet<FullTarget>,
}

struct FullSearchRead {
    key: FullSearchKey,
    native_visit: Option<u64>,
    generation: u64,
    slot: Shared<platform_filter::FullSearchPage>,
    rated: HashSet<AppId>,
    focus: Option<FullTarget>,
    painted: Option<FullPaint>,
}

#[derive(Clone)]
struct FullNativeInput {
    term: String,
    owner: model::SteamId,
    login: u64,
    visit: u64,
    depth: usize,
    frame: u64,
    active: bool,
    restricted: bool,
    dir: Option<crate::bigpicture::focus::Dir>,
    confirm: bool,
}

#[derive(Clone)]
struct FullReturnAnchor {
    key: FullSearchKey,
    visit: u64,
    depth: usize,
    app: AppId,
    child_seen: bool,
}

fn full_return_after_route(mut a: FullReturnAnchor, term: Option<&str>, child: Option<AppId>,
    owner: model::SteamId, login: u64, visit: u64, depth: usize, restricted: bool) -> Option<FullReturnAnchor> {
    if restricted || a.key.owner != owner || a.key.login != login { return None; }
    if child == Some(a.app) && depth == a.depth + 1 {
        a.child_seen = true;
        Some(a)
    } else if term == Some(a.key.term.as_str()) && depth == a.depth && (a.visit == visit || a.child_seen) {
        Some(a)
    } else { None }
}

fn full_native_key() -> egui::Id { egui::Id::unique("bp-store-full-search-native") }
fn full_return_key() -> egui::Id { egui::Id::unique("bp-store-full-search-return") }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FullEmpty { Loading, Failed, Filtered, Empty }
fn full_empty(source_had_hits: bool, source_zero: bool, unknown: bool,
    waiting: bool, filtered: bool) -> FullEmpty {
    if waiting { FullEmpty::Loading }
    else if unknown || (!source_had_hits && !source_zero) { FullEmpty::Failed }
    else if filtered || source_had_hits { FullEmpty::Filtered }
    else { FullEmpty::Empty }
}

fn full_target_after_move(targets: &[FullTarget], focus: Option<FullTarget>,
    dir: crate::bigpicture::focus::Dir) -> Option<FullTarget> {
    let i = focus.and_then(|target| targets.iter().position(|row| *row == target));
    match dir {
        crate::bigpicture::focus::Dir::Up => i.map_or_else(|| targets.first().copied(), |i| targets.get(i.saturating_sub(1)).copied()),
        crate::bigpicture::focus::Dir::Down => i.map_or_else(|| targets.first().copied(), |i| targets.get((i+1).min(targets.len().saturating_sub(1))).copied()),
        _ => focus,
    }
}

// egui already maps logical points through the device scale. Apply the live
// Big Picture UI preference once, not the physical pixels-per-point again.
fn native_full_row_scale(native: bool, live_pct: Option<u8>) -> f32 {
    if native { (f32::from(live_pct.unwrap_or(100)) / 100.0).clamp(1.0, 2.0) } else { 1.0 }
}

fn native_full_row_height(scale: f32) -> f32 { 84.0 * scale }

#[test]
fn m29c_embedded_full_row_tracks_logical_scale_once() {
    for (pct, expected) in [(100, 84.0), (142, 119.28), (150, 126.0), (200, 168.0)] {
        assert!((native_full_row_height(native_full_row_scale(true, Some(pct))) - expected).abs() < 0.01);
        assert_eq!(native_full_row_height(native_full_row_scale(false, Some(pct))), 84.0);
    }
    assert_eq!(native_full_row_scale(true, None), 1.0);
}

fn full_confirm_target(previous: Option<&HashSet<FullTarget>>, target: FullTarget,
    fully_visible: bool, focused: bool) -> bool {
    fully_visible && focused && previous.is_some_and(|v| v.contains(&target))
}

pub struct Store {
    /// A game's reviews (read, or write your own).
    reviews: Option<super::reviews::ReviewWindow>,
    recs_read: ClassicRecsRead,
    /// Hydrated only from the current scoped recommendation result.
    recs: Option<(model::StoreRecommendations, Shared<PersonalShelves>)>,
    /// A view opened inside the store, to record in Back/Forward history.
    nav_out: Option<Option<String>>,
    /// Set while the app navigates us (Back, Forward, links): don't record again.
    in_nav: bool,
    /// A free game being added to the account.
    free_pending: HashMap<AppId, FreeAttempt>,
    /// Text in the Browse page's tag search box.
    tag_query: String,
    rt: tokio::runtime::Handle,
    egui: egui::Context,
    api: PlatformCatalog,
    home_platforms: HomePlatformCache,
    front: Option<Shared<Arc<StoreFront>>>,
    curators_directory: Option<CuratorsDirectoryRead>,
    curator_recs: HashMap<u64, CuratorRecsRead>,
    curator_recs_order: Vec<u64>,
    details: HashMap<AppId, Shared<Arc<Details>>>,
    details_generations: HashMap<AppId, u64>,
    details_sequence: u64,
    package_price_reads: PackagePriceReads,
    browse: HashMap<AppId, Shared<Arc<BrowseInfo>>>,
    /// Games whose details, info, players and price history are kept.
    recent: super::RecentApps,
    /// People playing each game right now, refreshed every minute.
    players: HashMap<AppId, Players>,
    tags: Option<Shared<HashMap<u32, String>>>,
    /// When the tag names were last asked for (to retry after failure/empty answer).
    tags_asked: Option<std::time::Instant>,
    /// (country, language) the caches were loaded with.
    locale: (String, String),
    /// Current State-authoritative account/login epoch, including anonymous
    /// or offline preview. A reconnect must not reuse a previous consent.
    detail_session: (model::SteamId, u64),
    /// Content descriptors per app, for the mature content filter.
    ratings: Arc<Mutex<HashMap<AppId, Vec<u32>>>>,
    ratings_pending: Vec<AppId>,
    /// Bounded, positive top-tag evidence from the same exact Browse batch.
    recommendation_item_tags: Arc<Mutex<HashMap<AppId, Vec<u32>>>>,
    recommendation_preference: RecommendationPreference,
    ratings_busy: Arc<Mutex<bool>>,
    /// Descriptor ids the user chose to hide.
    hidden: std::collections::BTreeSet<u32>,
    /// Mature pages the user chose to view this session.
    allowed: HashSet<AppId>,
    /// Text in the Store subnav search bar.
    bar_query: String,
    /// Search-as-you-type game suggestions under the Store search bar.
    suggest: suggest::Suggest,
    /// Active microtrailer hovering on a store card.
    micro: micro::Micro,
    micro_preferences: micro::Preferences,
    /// Points Shop catalog state.
    points: points::Points,
    /// Discovery Queue walkthrough state.
    discovery: Option<Result<Vec<AppId>, String>>,
    discovery_visible: Option<Vec<AppId>>,
    discovery_projection_pending: bool,
    discovery_skip: Option<(Arc<()>, std::time::Instant)>,
    discovery_bp_visit: Option<u64>,
    discovery_bp_instance: u64,
    discovery_bp_lease: u64,
    discovery_bp_spent: Option<discovery::BpDiscoveryCard>,
    discovery_bp_pending: Option<discovery::BpDiscoveryCard>,
    discovery_bp_ready: Option<discovery::BpDiscoveryCard>,
    discovery_wait: bool,
    discovery_late: bool,
    discovery_asked: Option<std::time::Instant>,
    discovery_request: Option<discovery::QueueRequest>,
    discovery_cache_scope: Option<(u64,u64)>,
    discovery_queue_frame: Option<(u64,bool)>,
    /// Local demo toggles so `--demo` interactions stay responsive without Steam.
    demo_followed: HashMap<AppId, bool>,
    demo_ignored: HashMap<AppId, bool>,
    demo_wish_removed: HashSet<AppId>,
    demo_wish_added: Vec<(AppId, u64)>,
    search: Option<(View, Shared<Arc<[Item]>>)>,
    full_search: Option<FullSearchRead>,
    full_search_generation: u64,
    view: View,
    hero: usize,
    hero_changed: f64,
    shelf_page: HashMap<String, usize>,
    section_page: HashMap<String, u32>,
    shot: usize,
    /// The strip item last scrolled into view, so a new pick gets centered once.
    shot_centered: Option<usize>,
    /// Games on your account (library + installed), for "In library" marks.
    owned: HashSet<AppId>,
    owned_source: Option<(model::SteamId, usize)>,
    owned_installed: Vec<AppId>,
    /// The trailer playing in the media area: (source URL, player).
    trailer: Option<(String, video::Player)>,
    /// Only a rendered player keeps its decoder alive, not the surrounding page.
    trailer_drawn: bool,
    /// Grace period for Store dialogs.
    frames: u64,
    drawn_frame: u64,
    wishlist_drawn_frame: u64,
    filters: store::query::Filters,
    browse_page: u32,
    page_starts: Vec<u32>,
    page_filters: Option<store::query::Filters>,
    browse_price_scope: Option<more::BrowsePriceScope>,
    native_shelf: Option<more::NativeShelfRead>,
    native_shelf_access_generation: u64,
    native_shelf_request_sequence: u64,
    query_view: Option<View>,
    query: Option<(store::query::Filters, u32, Shared<Arc<(Vec<store::query::QueryItem>, more::PageRest)>>)>,
    hide_owned: bool,
    wish: more::WishView,
    wish_items: Option<(Vec<AppId>, Arc<Mutex<WishItemsProgress>>)>,
    #[cfg(test)]
    wish_test_reads: Option<Vec<(Vec<AppId>, WishItemsRead)>>,
    // Raw market identity also covers unsupported/unknown wallet codes for
    // which the narrower monetary-ceiling BrowsePriceScope is absent.
    wish_market: Option<(String, Option<i32>)>,
    cart_names: Option<(Vec<u32>, Shared<Vec<(u32, String, String, AppId)>>)>,
    /// Steam's "Added to your cart!" popup, for one game.
    cart_popup: Option<more::CartPopup>,
    gift: Option<more::Gift>,
    history: HashMap<AppId, Shared<store::itad::PriceHistory>>,
    itad_key: String,
    price_log: std::collections::BTreeMap<AppId, Vec<(u64, u64)>>,
    price_log_dirty: bool,
    cart_pending: bool,
    cart_browser: Option<Arc<()>>,
    /// AuroraDefault's search, kept apart from native Search and the Store page.
    tv_search: Option<(String, Shared<Vec<Item>>)>,
    native_search: Option<NativeSearchRead>,
    native_search_generation: u64,
    /// Bumped on locale reset, account switch, or offline transition so stale HTTP replies drop silently.
    fetch_epoch: Arc<AtomicU64>,
    /// Bumped when cart names, details, or content filters change.
    cart_titles_rev: Arc<AtomicU64>,
    /// Cached package-id → title map for the Cart page.
    cart_titles_cache: Mutex<((u64, usize, usize, usize, usize), Arc<HashMap<u32, String>>)>,
    /// Tracks whether the Steam session is currently online (guards hover microtrailers).
    online: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
struct Saved {
    hidden: Vec<u32>,
    #[serde(deserialize_with = "load_platform_mask")]
    platform_mask: u8,
    itad_key: String,
    price_log: std::collections::BTreeMap<AppId, Vec<(u64, u64)>>,
}

fn load_platform_mask<'de, D: serde::Deserializer<'de>>(de: D) -> Result<u8, D::Error> {
    // Invalid optional new data cannot discard the other saved preferences.
    let raw = <serde_json::Value as serde::Deserialize>::deserialize(de)?;
    Ok(raw.as_u64().and_then(|value| u8::try_from(value).ok()).unwrap_or(0))
}

impl Store {
    pub fn new(rt: tokio::runtime::Handle, egui: egui::Context) -> Self {
        Self {
            reviews: None,
            recs_read: ClassicRecsRead::default(),
            recs: None,
            rt,
            egui,
            api: PlatformCatalog::default(),
            home_platforms: HomePlatformCache::default(),
            front: None,
            curators_directory: None,
            curator_recs: HashMap::new(),
            curator_recs_order: Vec::new(),
            details: HashMap::new(),
            details_generations: HashMap::new(),
            details_sequence: 0,
            package_price_reads: Default::default(),
            browse: HashMap::new(),
            recent: super::RecentApps::new(24),
            players: HashMap::new(),
            tags: None,
            tags_asked: None,
            locale: ("us".into(), "english".into()),
            detail_session: (0, 0),
            ratings: Default::default(),
            ratings_pending: Vec::new(),
            recommendation_item_tags: Default::default(),
            recommendation_preference: RecommendationPreference::Public,
            ratings_busy: Default::default(),
            hidden: [3, 4].into_iter().collect(),
            allowed: Default::default(),
            bar_query: String::new(),
            suggest: Default::default(),
            micro: Default::default(),
            micro_preferences: Default::default(),
            points: Default::default(),
            discovery: None,
            discovery_visible: None,
            discovery_projection_pending: false,
            discovery_skip: None,
            discovery_bp_visit: None,
            discovery_bp_instance: 0,
            discovery_bp_lease: 0,
            discovery_bp_spent: None,
            discovery_bp_pending: None,
            discovery_bp_ready: None,
            discovery_wait: false,
            discovery_late: false,
            discovery_asked: None,
            discovery_request: None,
            discovery_cache_scope: None,
            discovery_queue_frame: None,
            demo_followed: HashMap::new(),
            demo_ignored: HashMap::new(),
            demo_wish_removed: HashSet::new(),
            demo_wish_added: Vec::new(),
            filters: Default::default(),
            browse_page: 0,
            page_starts: vec![0],
            page_filters: None,
            browse_price_scope: None,
            native_shelf: None,
            native_shelf_access_generation: 1,
            native_shelf_request_sequence: 0,
            query_view: None,
            query: None,
            hide_owned: false,
            wish: Default::default(),
            wish_items: None,
            #[cfg(test)]
            wish_test_reads: None,
            wish_market: None,
            cart_names: None,
            cart_popup: None,
            gift: None,
            history: HashMap::new(),
            nav_out: None,
            in_nav: false,
            free_pending: HashMap::new(),
            tag_query: String::new(),
            itad_key: String::new(),
            price_log: Default::default(),
            price_log_dirty: false,
            cart_pending: false,
            cart_browser: None,
            tv_search: None,
            native_search: None,
            native_search_generation: 0,
            search: None,
            full_search: None,
            full_search_generation: 0,
            view: View::Home,
            hero: 0,
            hero_changed: 0.0,
            shelf_page: HashMap::new(),
            section_page: HashMap::new(),
            shot: 0,
            shot_centered: None,
            owned: Default::default(),
            owned_source: None,
            owned_installed: Vec::new(),
            trailer: None,
            frames: 0,
            drawn_frame: 0,
            wishlist_drawn_frame: 0,
            trailer_drawn: false,
            fetch_epoch: Arc::new(AtomicU64::new(1)),
            cart_titles_rev: Arc::new(AtomicU64::new(1)),
            cart_titles_cache: Mutex::new(((0, 0, 0, 0, 0), Arc::new(HashMap::new()))),
            online: true,
        }
    }

    fn bump_fetch_epoch(&self) -> u64 {
        self.fetch_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn set_platform_selection(&mut self, selection: PlatformSelection) {
        if self.api.selection == selection {
            return;
        }
        self.api.selection = selection;
        self.invalidate_native_shelf();
        self.home_platforms.retire();
        // Replace only affected slots. Old workers keep immutable old settings
        // and weak output slots, so A -> B -> A cannot revive the original A.
        self.front = None;
        self.recs = None;
        self.shelf_page.clear();
        self.hero = 0;
        self.section_page.clear();
        self.query = None;
        self.query_view = None;
        self.browse_page = 0;
        self.page_starts = vec![0];
        self.page_filters = None;
        self.search = None;
        self.full_search = None;
        self.tv_search = None;
        self.retire_native_search();
        let open = self.suggest.open;
        self.suggest.close(&mut self.bar_query);
        self.suggest = Default::default();
        self.suggest.open = open;
        self.micro = Default::default();
        self.egui.request_repaint();
    }

    pub(super) fn bump_cart_titles(&self) {
        self.cart_titles_rev.fetch_add(1, Ordering::Release);
    }

    fn fetch<T: Send + 'static>(&self, fut: impl Future<Output = store::Result<T>> + Send + 'static) -> Shared<T> {
        self.fetch_abortable(fut).0
    }

    fn fetch_abortable<T: Send + 'static>(
        &self, fut: impl Future<Output = store::Result<T>> + Send + 'static,
    ) -> (Shared<T>, tokio::task::AbortHandle) {
        let slot = Arc::new(Mutex::new(Load::Loading));
        let out = Arc::downgrade(&slot);
        let epoch_ref = self.fetch_epoch.clone();
        let epoch = epoch_ref.load(Ordering::Acquire);
        let cart_titles_rev = self.cart_titles_rev.clone();
        let ctx = self.egui.clone();
        let worker = self.rt.spawn(async move {
            let r = fut.await;
            if epoch_ref.load(Ordering::Acquire) != epoch {
                return;
            }
            let Some(out) = out.upgrade() else {
                return;
            };
            *out.lock().unwrap() = match r {
                Ok(v) => Load::Ready(v),
                Err(e) => Load::Failed(e.to_string()),
            };
            cart_titles_rev.fetch_add(1, Ordering::Release);
            ctx.request_repaint();
        });
        (slot, worker.abort_handle())
    }

    /// Keep `id`'s page data; forget the game shown longest ago.
    fn touch(&mut self, id: AppId) {
        if let Some(old) = self.recent.touch(id) {
            self.details_generations.remove(&old);
            if self.details.remove(&old).is_some() {
                self.bump_cart_titles();
            }
            self.browse.remove(&old);
            self.players.remove(&old);
            self.history.remove(&old);
        }
    }

    fn set_details_slot(&mut self, id: AppId, slot: Shared<Arc<Details>>) {
        self.details_sequence = self.details_sequence.wrapping_add(1);
        self.details_generations.insert(id, self.details_sequence);
        self.details.insert(id, slot);
    }

    fn details(&mut self, id: AppId) -> Option<Arc<Details>> {
        self.details_result(id).and_then(Result::ok)
    }

    // Native saver General source only: no provider/locale refresh, no
    // allowed override, no use of the descriptor decoder's missing-as-empty
    // fallback. A nonempty actual descriptor list is required and bound to
    // this exact current account/transport/details generation.
    #[cfg(target_os = "linux")]
    pub(crate) fn saver_shot_general_receipt(&self, state:&client::State, id:AppId)->Option<(u64,bool)>{
        let owner=crate::offline_ui::session_owner(state)?;
        if !self.online || !state.online() || state.connection_attempt.is_some()
            || state.launch_epoch==0 || state.catalog_license_epoch!=state.launch_epoch
            || self.detail_session!=(owner,state.launch_epoch) || !state.has_current_catalog_license(id){return None;}
        let generation=*self.details_generations.get(&id)?;
        if generation==0{return None;}
        let slot=self.details.get(&id)?.try_lock().ok()?;
        let Load::Ready(details)=&*slot else{return None;};
        if details.app_id!=id || details.content_descriptors.is_empty()
            || details.content_descriptors.iter().any(|id|!(1..=5).contains(id)){return None;}
        Some((generation,!details.content_descriptors.iter().any(|id|matches!(*id,3|4))))
    }

    pub(crate) fn cached_details(&self, id: AppId) -> Option<Arc<Details>> {
        let slot = self.details.get(&id)?;
        match &*slot.lock().unwrap() {
            Load::Ready(d) if detail_payload_matches(id, d) => Some(d.clone()),
            _ => None,
        }
    }

    pub(crate) fn details_result(&mut self, id: AppId) -> Option<Result<Arc<Details>, String>> {
        self.touch(id);
        if !self.details.contains_key(&id) {
            let api = self.api.clone();
            let slot = self.fetch(async move { api.details(id).await.map(Arc::new) });
            self.set_details_slot(id, slot);
            self.bump_cart_titles();
        }
        match &*self.details[&id].lock().unwrap() {
            Load::Ready(d) if detail_payload_matches(id, d) => Some(Ok(d.clone())),
            Load::Ready(_) => Some(Err(format!("app {id} isn't available in the store"))),
            Load::Failed(error) => Some(Err(error.clone())),
            Load::Loading => None,
        }
    }

    // A new result for the same AppID is not a continuation of the old
    // action surface. Consumers can use this only for the accepted payload.
    pub(crate) fn detail_action_generation(&self, id: AppId) -> Option<u64> {
        self.cached_details(id)?;
        self.details_generations.get(&id).copied()
    }

    pub(crate) fn detail_current_offer(&self, ctx: &Ctx, details: &Details) -> DetailOffer {
        let offer = detail_offer(details);
        if offer != DetailOffer::Paid {
            return offer;
        }
        let wallet = ctx.state.wallet.map(|w| w.1);
        match detail_paid_terms(details) {
            Some((currency, _)) if wallet.is_none_or(|code|
                model::currency(code).0.eq_ignore_ascii_case(currency)) => offer,
            _ => DetailOffer::Unavailable,
        }
    }

    // Same AppDetails, market, language and denomination; never borrow
    // another edition's amount or use an app-level price as a package quote.
    pub(crate) fn detail_cart_package(
        &self,
        ctx: &Ctx,
        id: AppId,
        details: &Details,
    ) -> Option<(u32, u64, String)> {
        if !detail_payload_matches(id, details)
            || self.detail_current_offer(ctx, details) != DetailOffer::Paid
            || self.detail_session != (ctx.state.steam_id, ctx.state.launch_epoch)
        {
            return None;
        }
        let current = self.cached_details(id)?;
        if !std::ptr::eq(details, current.as_ref()) {
            return None;
        }
        let wallet = ctx.state.wallet.map(|w| w.1);
        let market = model::store_country(wallet, ctx.state.country.trim())?;
        let (currency, _) = detail_paid_terms(details)?;
        if !market.eq_ignore_ascii_case(&self.locale.0) {
            return None;
        }
        let package = details.package_id.filter(|&package| package != 0)?;
        details.edition_options.package_query(id, &market, currency, &self.locale.1, package)?;
        let groups = details.edition_options.for_current(id, &market, currency)?;
        let amount = detail_named_package_amount(groups, package, currency)?;
        Some((package, amount, currency.to_owned()))
    }

    pub(crate) fn retry_details(&mut self, id: AppId) {
        self.touch(id);
        self.browse.remove(&id);
        self.players.remove(&id);
        self.history.remove(&id);
        let api = self.api.clone();
        let slot = self.fetch(async move { api.refresh_details(id).await.map(Arc::new) });
        self.set_details_slot(id, slot);
        self.bump_cart_titles();
    }

    fn browse_info(&mut self, id: AppId) -> Option<Arc<BrowseInfo>> {
        self.touch(id);
        if !self.browse.contains_key(&id) {
            let api = self.api.clone();
            let slot = self.fetch(async move {
                exact_detail_browse(id, api.browse(&[id]).await?)
            });
            self.browse.insert(id, slot);
        }
        match &*self.browse[&id].lock().unwrap() {
            Load::Ready(b) if id != 0 && b.app_id == id => Some(b.clone()),
            _ => None,
        }
    }

    /// People in the game right now (Steam's count). Asked again every
    /// minute while the page is open; the last number stays meanwhile.
    fn current_players(&mut self, id: AppId) -> Option<u32> {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(60);
        if self.players.get(&id).is_none_or(|p| p.asked.elapsed() >= EVERY) {
            let last = self.players.get(&id).and_then(|p| p.last);
            let api = self.api.clone();
            let slot = self.fetch(async move { api.current_players(id).await });
            self.players.insert(id, Players { asked: std::time::Instant::now(), slot, last });
        }
        self.egui.request_repaint_after(EVERY);
        let p = self.players.get_mut(&id)?;
        let ready = match &*p.slot.lock().unwrap() {
            Load::Ready(n) => Some(*n),
            _ => None,
        };
        if let Some(n) = ready {
            p.last = n;
        }
        p.last
    }

    /// Every Steam tag whose name contains `query` (case-insensitive), by name.
    fn find_tags(&mut self, query: &str) -> Vec<(u32, String)> {
        self.tag_name(0);
        let q = query.trim().to_lowercase();
        let Some(slot) = &self.tags else { return Vec::new() };
        let Load::Ready(all) = &*slot.lock().unwrap() else { return Vec::new() };
        let mut found: Vec<(u32, String)> = all.iter().filter(|(_, n)| n.to_lowercase().contains(&q)).map(|(id, n)| (*id, n.clone())).collect();
        // Names that start with the query first, then alphabetical.
        found.sort_by_key(|(_, n)| (!n.to_lowercase().starts_with(&q), n.to_lowercase()));
        found
    }

    fn tag_name(&mut self, id: u32) -> Option<String> {
        self.tag_names_ready();
        match &*self.tags.as_ref()?.lock().unwrap() {
            Load::Ready(m) => m.get(&id).cloned(),
            _ => None,
        }
    }

    /// Steam's tag names, requested once and retried after 10s on failure or empty answer.
    fn tag_names_ready(&mut self) -> bool {
        const RETRY: std::time::Duration = std::time::Duration::from_secs(10);
        let state = self.tags.as_ref().map(|s| match &*s.lock().unwrap() {
            Load::Ready(m) if !m.is_empty() => Some(true),
            Load::Loading => None,
            _ => Some(false),
        });
        let retry = matches!(state, Some(Some(false))) && self.tags_asked.is_none_or(|a| a.elapsed() >= RETRY);
        if self.tags.is_none() || retry {
            let api = self.api.clone();
            self.tags = Some(self.fetch(async move { api.tag_names().await }));
            self.tags_asked = Some(std::time::Instant::now());
        } else if matches!(state, Some(Some(false))) {
            self.egui.request_repaint_after(RETRY);
        }
        matches!(state, Some(Some(true)))
    }

    /// Retire per-session details and consent on an actual current-State change.
    fn sync_detail_session(&mut self, state: &client::State) {
        let current = (state.steam_id, state.launch_epoch);
        if self.detail_session != current {
            self.detail_session = current;
            // Use the actual applied State, not the payload of a potentially
            // stale/foreign event. Revoke old per-session view consent and the
            // destinations of old details/browse/ratings workers together.
            self.allowed.clear();
            self.reset_locale_cache();
        }
    }

    /// Follow the wallet's country (prices) and the interface language.
    /// `false` while signed in but Steam hasn't said the country yet.
    fn sync_locale(&mut self, ctx: &Ctx) -> bool {
        self.sync_detail_session(ctx.state);
        let wallet = ctx.state.wallet.map(|w| w.1);
        self.observe_wishlist_market(&ctx.state.country, wallet);
        let Some(country) = model::store_country(wallet, ctx.state.country.trim()) else {
            self.sync_browse_price_scope(None);
            if ctx.state.steam_id != 0 {
                // Do not allow workers scoped to the previous country to
                // reappear if the country first goes unknown and then returns.
                if !self.locale.0.is_empty() {
                    self.locale.0.clear();
                    self.reset_locale_cache();
                }
                return false;
            }
            return self.sync_locale_to("us".into());
        };
        if !self.sync_locale_to(country) {
            return false;
        }
        self.sync_browse_price_scope(more::BrowsePriceScope::resolve(
            ctx.state.steam_id, &ctx.state.country, &self.locale.0, wallet,
        ));
        true
    }

    fn observe_wishlist_market(&mut self, country: &str, wallet: Option<i32>) {
        let market = (country.trim().to_ascii_lowercase(),wallet);
        if self.wish_market.as_ref() != Some(&market) {
            self.wish_market = Some(market);
            self.wish_items = None;
        }
    }

    fn sync_browse_price_scope(&mut self, scope: Option<more::BrowsePriceScope>) {
        if self.browse_price_scope != scope {
            self.browse_price_scope = scope;
            self.invalidate_native_shelf();
            // The wishlist batch is priced too. Dropping its strong slot
            // retires the old weak worker even if locale country is unchanged.
            self.wish_items = None;
            // Never carry a monetary ceiling into another wallet/market, or
            // leave its old worker attached to the new Browse view.
            if self.filters.max_price.take().is_some()
                || self.page_filters.as_ref().is_some_and(|f| f.max_price.is_some())
            {
                self.browse_page = 0;
                self.page_starts = vec![0];
                self.page_filters = None;
                if self.query_view.as_ref() == Some(&View::Browse) {
                    self.query = None;
                    self.query_view = None;
                }
            }
        }
    }

    fn sync_locale_to(&mut self, country: String) -> bool {
        let country = country.trim().to_ascii_lowercase();
        if country.is_empty() {
            return false;
        }
        let language = i18n::language().steam_name();
        if self.locale.0 != country {
            self.sync_browse_price_scope(None);
        }
        if (self.locale.0.as_str(), self.locale.1.as_str()) != (country.as_str(), language) {
            self.api = self.api.with_locale(&country, language);
            self.locale = (country, language.to_string());
            self.reset_locale_cache();
        }
        true
    }

    fn reset_locale_cache(&mut self) {
        self.package_price_reads.retire();
        self.invalidate_native_shelf();
        self.home_platforms.retire();
        self.retire_points_context(false);
        self.bump_fetch_epoch();
        self.front = None;
        self.curators_directory = None;
        self.curator_recs.clear();
        self.curator_recs_order.clear();
        self.details.clear();
        self.details_generations.clear();
        self.browse.clear();
        self.recent.clear();
        self.players.clear();
        self.history.clear();
        self.wish_items = None;
        self.cart_names = None;
        self.bump_cart_titles();
        self.recs = None;
        self.stop_trailer();
        self.micro = Default::default();
        self.shot = 0;
        self.shot_centered = None;
        self.query = None;
        self.query_view = None;
        self.section_page.clear();
        self.browse_page = 0;
        self.page_starts = vec![0];
        self.page_filters = None;
        self.tv_search = None;
        self.retire_native_search();
        self.search = None;
        self.full_search = None;
        let open = self.suggest.open;
        self.suggest.close(&mut self.bar_query);
        self.suggest = Default::default();
        self.suggest.open = open;
        self.tags = None;
        self.tags_asked = None;
        // A worker keeps both Arcs. Clearing a map in place would allow its
        // late completion to write old descriptors or mark a new request idle.
        self.ratings = Default::default();
        self.recommendation_item_tags = Default::default();
        self.ratings_busy = Default::default();
        self.ratings_pending.clear();
        self.invalidate_discovery_projection();
    }

    fn cancel_on_page_exit(&mut self) {
        self.retire_points_visit();
        self.cart_browser = None;
        self.cart_popup = None;
        self.gift = None;
        // Shared card previews retire in micro_end_frame, including native
        // Store Tab draws that do not renew the desktop page lifetime.
        self.stop_trailer();
        self.discovery_skip = None;
        self.discovery_bp_pending = None;
        self.discovery_bp_ready = None;
        self.retire_discovery_read();
        self.discovery_queue_frame=None;
        self.wish.cancel_edit();
        self.suggest.close(&mut self.bar_query);
        self.suggest = Default::default();
    }

    fn cancel_transient_on_offline(&mut self) {
        self.package_price_reads.retire();
        self.home_platforms.retire();
        self.retire_points_context(true);
        self.online = false;
        self.stop_trailer();
        self.micro = Default::default();
        self.retire_recommendation_preferences();
        self.suggest.close(&mut self.bar_query);
        self.suggest = Default::default();
        self.discovery_skip = None;
        self.discovery_bp_pending = None;
        self.discovery_bp_ready = None;
        self.retire_discovery_read();
        self.discovery_queue_frame = None;
        self.discovery_cache_scope = None;
        self.replace_discovery_queue(None);
        self.wish.pending = None;
        self.wish.cancel_edit();
        self.free_pending.clear();
        self.invalidate_native_shelf();
        self.bump_fetch_epoch();
        if self.front.as_ref().is_some_and(|slot|
            !matches!(&*slot.lock().unwrap(), Load::Ready(_)))
        {
            self.front = None;
        }
        if self.curators_directory.as_ref().is_some_and(|read|
            !matches!(&*read.slot.lock().unwrap(), Load::Ready(_)))
        {
            self.curators_directory = None;
        } else if let Some(read) = self.curators_directory.as_mut()
            && let Some(worker) = read.worker.take()
        {
            worker.abort();
        }
        self.curator_recs.retain(|_, read| {
            let ready = matches!(&*read.slot.lock().unwrap(), Load::Ready(_));
            if ready && let Some(worker) = read.worker.take() {
                worker.abort();
            }
            ready
        });
        self.curator_recs_order.retain(|id| self.curator_recs.contains_key(id));
        self.full_search = None;
        if self.search.as_ref().is_some_and(|(_, s)| is_loading(s)) {
            self.search = None;
        }
        if self.tv_search.as_ref().is_some_and(|(_, s)| is_loading(s)) {
            self.tv_search = None;
        }
        self.retire_native_search();
        if self.query.as_ref().is_some_and(|(_, _, s)| is_loading(s)) {
            self.query = None;
        }
        if self.wish_items.as_ref().is_some_and(|(_, p)| {
            let p = p.lock().unwrap();
            !p.done || p.retry.is_some()
        }) {
            self.wish_items = None;
        }
        if self.cart_names.as_ref().is_some_and(|(_, s)| is_loading(s)) {
            self.cart_names = None;
        }
        self.reset_personal_scope(None);
        if self.tags.as_ref().is_some_and(is_loading) {
            self.tags = None;
            self.tags_asked = None;
        }
        self.details.retain(|_, slot| matches!(&*slot.lock().unwrap(), Load::Ready(_)));
        self.details_generations.retain(|id, _| self.details.contains_key(id));
        self.bump_cart_titles();
        self.browse.retain(|_, s| !is_loading(s));
        self.players.retain(|_, p| !is_loading(&p.slot));
        self.history.retain(|_, s| !is_loading(s));
        self.ratings_busy = Default::default();
        self.recommendation_item_tags = Default::default();
        self.ratings_pending.clear();
    }

    fn take_ratings_batch(&mut self) -> Vec<AppId> {
        let count = self.ratings_pending.len().min(100);
        self.ratings_pending.drain(..count).collect()
    }

    /// `Some(true)` = fine to show, `Some(false)` = filtered out by the
    /// user's content preferences, `None` = not known yet (show a placeholder).
    fn safe(&mut self, id: AppId) -> Option<bool> {
        // No descriptor can exclude an item in an empty filter. With exclusions
        // active, only an explicitly allowed app may bypass local classification.
        if let Some(known) = self.cached_rating_visibility(id) {
            return Some(known);
        }
        if !self.ratings_pending.contains(&id) {
            self.ratings_pending.push(id);
        }
        None
    }

    fn cached_rating_visibility(&self, id: AppId) -> Option<bool> {
        if self.allowed.contains(&id) || self.hidden.is_empty() {
            return Some(true);
        }
        self.ratings.lock().unwrap().get(&id).map(|ids| self.rating_allows(ids))
    }

    fn rating_allows(&self, ids: &[u32]) -> bool {
        !ids.iter().any(|id| self.hidden.contains(id))
    }

    fn fetch_shelf_ratings(&self, ids: Vec<AppId>, fresh: bool) -> more::NativeShelfRatingsWorker {
        let api = self.api.clone();
        self.fetch_abortable(async move {
            let requested: HashSet<_> = ids.iter().copied().collect();
            // Only a returned, requested app supplies classification. Never
            // manufacture an empty descriptor list for an omitted app.
            let items = if fresh { api.browse_fresh(&ids).await? } else { api.browse(&ids).await? };
            Ok(items.into_iter()
                .filter(|item| requested.contains(&item.app_id))
                .map(|item| (item.app_id, item.content_descriptors))
                .collect())
        })
    }

    /// Read the current account projection once on the real presentation
    /// route; the registry sends the already-shared scoped preferences read.
    pub(crate) fn prepare_recommendation_view(&mut self, ctx: &Ctx) {
        self.sync_detail_session(ctx.state);
        self.prepare_recommendation_preferences(ctx.state);
    }

    fn recommendation_tag_visible(&mut self, id: AppId) -> Option<bool> {
        let evidence = self.recommendation_item_tags.lock().unwrap().get(&id).cloned();
        let gate = recommendation_tag_gate(&self.recommendation_preference, evidence.as_deref());
        if gate.is_none() && matches!(&self.recommendation_preference, RecommendationPreference::Known(ids) if !ids.is_empty())
            && evidence.is_none() && !self.ratings_pending.contains(&id) {
            self.ratings_pending.push(id);
        }
        gate
    }

    fn recommendation_visibility(&mut self, id: AppId) -> Option<bool> {
        let rating = self.safe(id);
        if rating == Some(false) { return rating; }
        let tags = self.recommendation_tag_visible(id);
        match (rating, tags) {
            (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        }
    }

    pub(crate) fn recommendation_shown(&mut self, id: AppId) -> Option<bool> {
        let visible = self.recommendation_visibility(id);
        self.flush_ratings();
        visible
    }


    /// Seed in-memory provider and classification replies for the isolated
    /// native Store Home test, without starting a transport or ratings worker.
    #[cfg(test)]
    pub(crate) fn fixture_seed_native_store_home(
        &mut self, ctx: &Ctx, sections: Vec<Section>, admitted: &[AppId],
        denied_rating: AppId, denied_tag: AppId,
    ) -> bool {
        if self.native_shelf_scope(ctx).is_none() {
            return false;
        }
        self.prepare_recommendation_view(ctx);
        self.hidden.insert(5);
        self.recommendation_preference = RecommendationPreference::Known(Arc::from([88_001]));
        *self.ratings_busy.lock().unwrap() = true;
        self.ratings_pending.clear();
        {
            let mut ratings = self.ratings.lock().unwrap();
            let mut tags = self.recommendation_item_tags.lock().unwrap();
            ratings.clear();
            tags.clear();
            for &app in admitted {
                ratings.insert(app, Vec::new());
                tags.insert(app, vec![88_002]);
            }
            ratings.insert(denied_rating, vec![5]);
            tags.insert(denied_rating, vec![88_002]);
            ratings.insert(denied_tag, Vec::new());
            tags.insert(denied_tag, vec![88_001]);
        }
        self.front = Some(Arc::new(Mutex::new(Load::Ready(Arc::new((Vec::new(), sections))))));
        true
    }

    /// Fetch content descriptors for everything that asked this frame.
    fn flush_ratings(&mut self) {
        if self.ratings_pending.is_empty() || *self.ratings_busy.lock().unwrap() {
            return;
        }
        *self.ratings_busy.lock().unwrap() = true;
        let ids = self.take_ratings_batch();
        let (api, out, busy, ctx) = (self.api.clone(), self.ratings.clone(), self.ratings_busy.clone(), self.egui.clone());
        let tag_out = self.recommendation_item_tags.clone();
        let requested: HashSet<_> = ids.iter().copied().collect();
        self.rt.spawn(async move {
            match api.browse(&ids).await {
                Ok(items) => {
                    let mut m = out.lock().unwrap();
                    // An omitted classification is unknown, not an empty
                    // descriptor list. Never release it under active filters.
                    let mut tags = tag_out.lock().unwrap();
                    for &id in &requested { tags.entry(id).or_default(); }
                    for i in items {
                        if requested.contains(&i.app_id) {
                            // Browse top tags are bounded positive evidence;
                            // absent/empty tags cannot prove no match.
                            tags.insert(i.app_id, i.tags);
                            m.insert(i.app_id, i.content_descriptors);
                        }
                    }
                }
                Err(e) => tracing::warn!("content ratings: {e}"),
            }
            *busy.lock().unwrap() = false;
            ctx.request_repaint();
        });
    }

    fn open(&mut self, view: View) {
        if self.view==View::Points || view==View::Points { self.retire_points_visit(); }
        self.discovery_skip = None;
        self.discovery_bp_pending = None;
        self.discovery_bp_ready = None;
        if !matches!(view, View::Discovery(_)) {
            self.retire_discovery_read();
            self.discovery_queue_frame=None;
        }
        self.wish.cancel_edit();
        self.cart_browser = None;
        self.cart_popup = None;
        self.gift = None;
        self.stop_trailer();
        self.micro = Default::default();
        self.suggest.close(&mut self.bar_query);
        self.suggest = Default::default();
        if let View::App(_) | View::Discovery(_) = view {
            self.shot = 0;
            self.shot_centered = None;
        }
        // Opened from inside the store: put it in the app's Back history,
        // so Back returns to the previous store page.
        if !self.in_nav && view != self.view {
            self.nav_out = Some(view_arg(&view));
            if let View::Section(id) = &view { self.section_page.remove(id); }
        }
        self.view = view;
    }

    #[cfg(test)]
    pub(crate) fn current_search_query(&self) -> Option<&str> {
        if let View::Search(q) = &self.view { Some(q) } else { None }
    }

    pub(super) fn start_search(&mut self, q: String) {
        self.search = None;
        self.full_search = None;
        self.open(View::Search(q));
    }

    /// This view's address on Steam's store (for "Copy page URL").
    fn page_url(&self, me: model::SteamId) -> String {
        const STORE: &str = "https://store.steampowered.com";
        let app = |id: AppId| format!("{STORE}/app/{id}/");
        match &self.view {
            View::Home => format!("{STORE}/"),
            View::Section(id) => match id.as_str() {
                "specials" => format!("{STORE}/specials"),
                "top_sellers" => format!("{STORE}/charts/topselling"),
                "new_releases" => format!("{STORE}/explore/new/"),
                "coming_soon" => format!("{STORE}/explore/upcoming/"),
                _ => format!("{STORE}/"),
            },
            View::Search(q) => crate::links::with_query(&format!("{STORE}/search/"), &[("term", q)]),
            View::Creator(kind, name) => crate::links::with_query(&format!("{STORE}/search/"), &[(if kind == "publisher" { "publisher" } else { "developer" }, name)]),
            View::App(id) => app(*id),
            View::Browse => format!("{STORE}/search/"),
            View::Discovery(pos) => self.discovery_published_app(*pos).map(app).unwrap_or_else(|| format!("{STORE}/explore/")),
            View::Points => format!("{STORE}/points/shop"),
            View::Wishlist => format!("{STORE}/wishlist/profiles/{me}/"),
            View::Cart => format!("{STORE}/cart/"),
        }
    }

    /// Background art URL for the active desktop Store page, honoring
    /// discovery projection state and the session's mature-content gate.
    fn page_background_url(&mut self) -> Option<String> {
        let id = match &self.view {
            View::App(id) => *id,
            View::Discovery(pos) => self.discovery_published_app(*pos)?,
            _ => return None,
        };
        let bg_url = self.details.get(&id).and_then(|s| match &*s.lock().unwrap() {
            Load::Ready(d) if detail_payload_matches(id, d) => Some(d.background.clone()),
            _ => None,
        })?;
        // Keep the existing App/Discovery age/content gate on its own art too.
        // The gated foreground is rendered below; do not display the cached
        // background before the current session's gate permits it.
        if matches!(&self.view, View::App(_) | View::Discovery(_))
            && !self.allowed.contains(&id)
            && self.details_mature(id)
        {
            return None;
        }
        Some(bg_url)
    }

    pub(super) fn wishlist_entries(&self, ctx: &Ctx) -> Option<Vec<(AppId, u64)>> {
        let base = ctx.state.wishlist.as_ref()?;
        if ctx.state.account != "demo" {
            return Some(base.clone());
        }
        let mut list: Vec<(AppId, u64)> = base.iter().filter(|(id, _)| !self.demo_wish_removed.contains(id)).copied().collect();
        for &(id, added) in &self.demo_wish_added {
            if !list.iter().any(|(x, _)| *x == id) {
                list.push((id, added));
            }
        }
        Some(list)
    }

    pub(crate) fn wishlist_editable(&self, ctx: &Ctx) -> bool {
        if ctx.state.account == "demo" {
            ctx.state.wishlist.is_some()
        } else {
            !self.wish.heart_pending && self.wish.pending.is_none() && ctx.state.wishlist_ticket().is_some()
        }
    }

    pub(crate) fn is_wishlisted(&self, ctx: &Ctx, id: AppId) -> bool {
        self.wishlist_entries(ctx).is_some_and(|l| l.iter().any(|(a, _)| *a == id))
    }

    pub(crate) fn toggle_wishlist(&mut self, ctx: &mut Ctx, id: AppId, wished: bool) {
        if !self.wishlist_editable(ctx) || wished != self.is_wishlisted(ctx, id) {
            return;
        }
        if ctx.state.account == "demo" {
            if wished {
                self.demo_wish_removed.insert(id);
                self.demo_wish_added.retain(|(x, _)| *x != id);
            } else {
                self.demo_wish_removed.remove(&id);
                if !self.demo_wish_added.iter().any(|(x, _)| *x == id) {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    self.demo_wish_added.push((id, now));
                }
            }
            if let Some(order) = &mut self.wish.pending {
                order.retain(|&item| item != id);
                if !wished {
                    order.push(id);
                }
            }
            self.wish.cancel_edit();
            return;
        }
        if let Some(ticket) = ctx.state.wishlist_ticket() {
            self.wish.heart_pending = true;
            ctx.send(if wished { client::Command::WishlistRemove { app_id: id, ticket } } else { client::Command::WishlistAdd { app_id: id, ticket } });
        }
    }

    /// A developer's or publisher's games, like their store page.
    fn open_creator(&mut self, kind: &str, name: &str) {
        self.search = None;
        self.full_search = None;
        self.open(View::Creator(kind.to_string(), name.to_string()));
    }

    /// Browse everything with one tag (clicked on a game page).
    fn open_tag(&mut self, tag: u32) {
        self.filters = store::query::Filters { tags: vec![tag], ..Default::default() };
        self.browse_page = 0;
        self.page_starts = vec![0];
        self.page_filters = None;
        self.open(View::Browse);
    }

    /// A tag id from its (localized) name, e.g. a genre on a game page.
    fn tag_by_name(&mut self, name: &str) -> Option<u32> {
        self.tag_name(0);
        match &*self.tags.as_ref()?.lock().unwrap() {
            Load::Ready(m) => m.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)).map(|(id, _)| *id),
            _ => None,
        }
    }
}

/// Normalize wishlist app IDs for shared cache keying (removes `0`, sorts, deduplicates).
pub(crate) fn normalize_wishlist_batch_ids(app_ids: &[AppId]) -> Vec<AppId> {
    let mut ids: Vec<AppId> = app_ids.iter().copied().filter(|&id| id != 0).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Normalize wishlist app IDs in caller rank order (removes `0`, deduplicates in-order)
/// so progressive hydration fetches Page 1 items in the very first HTTP chunk.
pub(crate) fn normalize_wishlist_rank_ids(app_ids: &[AppId]) -> Vec<AppId> {
    let mut seen = HashSet::with_capacity(app_ids.len());
    let mut out = Vec::with_capacity(app_ids.len());
    for &id in app_ids {
        if id != 0 && seen.insert(id) {
            out.push(id);
        }
    }
    out
}

// Public/unknown startup follows the existing Search fallback. Once a
// current scoped preference is retired, never temporarily reveal the old
// excluded population while waiting for the replacement readback.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RecommendationPreference {
    Public,
    Awaiting,
    Known(Arc<[u32]>),
}

fn recommendation_tag_gate(preference: &RecommendationPreference, tags: Option<&[u32]>) -> Option<bool> {
    match preference {
        RecommendationPreference::Public => Some(true),
        RecommendationPreference::Awaiting => None,
        RecommendationPreference::Known(excluded) if excluded.is_empty() => Some(true),
        RecommendationPreference::Known(excluded) => tags.filter(|tags| !tags.is_empty())
            .map(|tags| !tags.iter().any(|tag| excluded.binary_search(tag).is_ok())),
    }
}

#[test]
fn m24c_excluded_tags_are_positive_evidence_not_a_descriptor_override() {
    use RecommendationPreference::*;
    let known = Known(Arc::from([7,11]));
    assert_eq!(recommendation_tag_gate(&known,Some(&[11,42])),Some(false));
    assert_eq!(recommendation_tag_gate(&known,Some(&[42])),Some(true));
    assert_eq!(recommendation_tag_gate(&known,Some(&[])),None);
    assert_eq!(recommendation_tag_gate(&known,None),None);
    assert_eq!(recommendation_tag_gate(&Known(Arc::from([])),None),Some(true));
    assert_eq!(recommendation_tag_gate(&Awaiting,Some(&[42])),None);
    assert_eq!(recommendation_tag_gate(&Public,None),Some(true));
}

fn project_native_search_tags(
    mut page: store::query::SearchPage, current_tags: Option<&[u32]>,
) -> Result<store::query::SearchPage, String> {
    let Some(tags) = current_tags else {
        // No authenticated snapshot yet (or it retired). The existing
        // public ranked results still pass descriptor and platform checks,
        // but an unfiltered total is not a total for the account preference.
        if !(page.store_total == Some(0) && page.items.is_empty()) {
            page.store_total = None;
        }
        return Ok(page);
    };
    let withheld_unknown = page.project_account_excluded_tags(tags);
    if withheld_unknown && page.items.is_empty() && page.next_suggestion_limit().is_none() {
        // A missing metadata response is not a definitive empty search.
        return Err("Store search tags are unavailable.".to_owned());
    }
    Ok(page)
}

/// What Big Picture reads from the store: the same data, cache and
/// content filter as the store page.
impl Store {
    fn big_picture_known_offline_market(state: &client::State) -> bool {
        state.link == client::Link::Offline && state.launch_epoch != 0
            && crate::offline_ui::session_owner(state).is_some()
            && model::store_country(state.wallet.map(|w| w.1), state.country.trim()).is_some()
    }

    /// Native read-only classification; unlike shown(), this cannot queue
    /// content-rating hydration. The caller synchronizes owner/locale first.
    pub(crate) fn big_picture_cached_visibility(&self, id: AppId) -> Option<bool> {
        if id == 0 {
            return None;
        }
        if self.allowed.contains(&id) || self.hidden.is_empty() {
            return Some(true);
        }
        let details = self.cached_details(id)?;
        Some(!details.content_descriptors.iter().any(|d| self.hidden.contains(d)))
    }

    /// The front page (featured games and sections) in the account's currency.
    pub(crate) fn front_for(&mut self, ctx: &Ctx) -> Option<Result<Arc<StoreFront>, String>> {
        if !self.sync_locale(ctx) {
            return None;
        }
        if !ctx.state.online() {
            if Self::big_picture_known_offline_market(ctx.state) {
                return self.front_data().and_then(Result::ok).map(Ok);
            }
            return None;
        }
        if self.front.is_none() {
            let api = self.api.clone();
            self.front = Some(self.fetch(async move { api.front().await.map(Arc::new) }));
        }
        self.flush_ratings();
        self.front_data()
    }

    /// Retry only a failed slot still owned by the current session and locale.
    /// Dropping its destination cannot change a successful or in-flight read.
    pub(crate) fn retry_front(&mut self, ctx: &Ctx) {
        if ctx.state.online() && self.sync_locale(ctx) && matches!(self.front_data(), Some(Err(_))) {
            self.front = None;
            let _ = self.front_for(ctx);
        }
    }

    fn curators_scope(&self, ctx: &Ctx) -> CuratorsScope {
        CuratorsScope {
            owner: ctx.state.steam_id,
            launch_epoch: ctx.state.launch_epoch,
            country: self.locale.0.clone(),
            language: self.locale.1.clone(),
            excluded_descriptors: self.hidden.iter().copied().collect(),
        }
    }

    /// Scoped read-only public Steam Curators directory with offline guardrails.
    pub(crate) fn curators_for(&mut self, ctx: &Ctx) -> Option<Result<Arc<store::CuratorsPage>, String>> {
        if !self.sync_locale(ctx) {
            return None;
        }
        let scope = self.curators_scope(ctx);
        if !ctx.state.online() {
            if Self::big_picture_known_offline_market(ctx.state)
                && let Some(read) = &self.curators_directory
                && read.scope == scope
                && let Load::Ready(page) = &*read.slot.lock().unwrap()
            {
                return Some(Ok(page.clone()));
            }
            return None;
        }
        if self.curators_directory.as_ref().is_none_or(|read| read.scope != scope) {
            let api = self.api.clone();
            let (slot, worker) = self.fetch_abortable(async move {
                api.curators(0, store::MAX_CURATORS_COUNT).await.map(Arc::new)
            });
            self.curators_directory = Some(CuratorsDirectoryRead {
                scope,
                slot,
                worker: Some(worker),
            });
        }
        let read = self.curators_directory.as_ref()?;
        match &*read.slot.lock().unwrap() {
            Load::Loading => None,
            Load::Ready(page) => Some(Ok(page.clone())),
            Load::Failed(err) => Some(Err(err.clone())),
        }
    }

    /// Explicitly retry loading the public Steam Curators directory.
    pub(crate) fn retry_curators(&mut self, ctx: &Ctx) {
        self.curators_directory = None;
        if ctx.state.online() {
            let _ = self.curators_for(ctx);
        }
    }

    /// Scoped read-only recommendations for one Steam Curator with offline and
    /// content-descriptor guardrails.
    pub(crate) fn curator_recommendations_for(
        &mut self,
        ctx: &Ctx,
        clan_id: u64,
    ) -> Option<Result<Arc<store::CuratorRecommendationsPage>, String>> {
        if clan_id == 0 {
            return Some(Ok(Arc::new(store::CuratorRecommendationsPage::default())));
        }
        if !self.sync_locale(ctx) {
            return None;
        }
        let scope = self.curators_scope(ctx);
        if !ctx.state.online() {
            if Self::big_picture_known_offline_market(ctx.state)
                && let Some(read) = self.curator_recs.get(&clan_id)
                && read.scope == scope
                && let Load::Ready(page) = &*read.slot.lock().unwrap()
            {
                return Some(Ok(page.clone()));
            }
            return None;
        }
        if self.curator_recs.get(&clan_id).is_none_or(|read| read.scope != scope) {
            self.curator_recs.remove(&clan_id);
            self.curator_recs_order.retain(|&id| id != clan_id);
            while self.curator_recs_order.len() >= MAX_CURATOR_RECS_CACHE {
                let oldest = self.curator_recs_order.remove(0);
                self.curator_recs.remove(&oldest);
            }
            let api = self.api.clone();
            let excluded = scope.excluded_descriptors.clone();
            let (slot, worker) = self.fetch_abortable(async move {
                api.curator_recommendations(clan_id, 0, store::MAX_CURATORS_COUNT, &excluded)
                    .await
                    .map(Arc::new)
            });
            self.curator_recs_order.push(clan_id);
            self.curator_recs.insert(
                clan_id,
                CuratorRecsRead {
                    scope,
                    slot,
                    worker: Some(worker),
                },
            );
        }
        let read = self.curator_recs.get(&clan_id)?;
        match &*read.slot.lock().unwrap() {
            Load::Loading => None,
            Load::Ready(page) => Some(Ok(page.clone())),
            Load::Failed(err) => Some(Err(err.clone())),
        }
    }

    /// Explicitly retry loading one curator's recommendations.
    pub(crate) fn retry_curator_recommendations(&mut self, ctx: &Ctx, clan_id: u64) {
        self.curator_recs.remove(&clan_id);
        self.curator_recs_order.retain(|&id| id != clan_id);
        if ctx.state.online() && clan_id != 0 {
            let _ = self.curator_recommendations_for(ctx, clan_id);
        }
    }

    /// A fresh visit replaces any earlier native generation, even for the
    /// same text. One ranked response supplies both rows and any server total.
    pub(crate) fn search_for_view(&mut self, ctx: &Ctx, query: &str, fresh: bool)
        -> Option<Result<store::query::SearchPage, String>>
    {
        // Do this before checking locale availability: returning to the same
        // locale or text must not resurrect the retired request.
        if fresh || !ctx.state.online() {
            self.retire_native_search();
        }
        if !ctx.state.online() || !self.sync_locale(ctx) {
            return None;
        }
        let account_tags = self.native_search_tag_ids(ctx);
        let excluded = self.hidden.iter().copied().collect();
        let result = self.poll_native_search(query, excluded, account_tags.clone(), |api, term, limit, filter| async move {
            api.search_suggestions(&term, limit, &filter).await
        });
        result.map(|page| page.and_then(|page| project_native_search_tags(page, account_tags.as_deref())))
    }

    fn poll_native_search<F>(
        &mut self, query: &str, excluded: Vec<u32>, account_tags: Option<Arc<[u32]>>,
        read: impl FnOnce(PlatformCatalog, String, u32, Vec<u32>) -> F,
    ) -> Option<Result<store::query::SearchPage, String>>
    where
        F: Future<Output = store::Result<store::query::SearchPage>> + Send + 'static,
    {
        if self.native_search.as_ref().is_none_or(|current| {
            current.query != query || current.excluded != excluded
        }) {
            self.retire_native_search();
            let (slot, worker) = self.fetch_abortable(read(
                self.api.clone(), query.to_owned(), NATIVE_SEARCH_LIMIT, excluded.clone(),
            ));
            self.native_search_generation = self.native_search_generation.wrapping_add(1);
            self.native_search = Some(NativeSearchRead {
                query: query.to_owned(), excluded, account_tags, slot, worker, drawn: false,
                published: false, generation: self.native_search_generation, revision: 0, expanded: None,
                extension: None, extension_error: None, exhausted: false,
            });
        } else {
            self.sync_native_search_account_tags(account_tags);
        }
        let current = self.native_search.as_mut()?;
        current.drawn = true;
        current.poll_extension();
        let result = current.result();
        current.published |= result.is_some();
        result
    }

    fn sync_native_search_account_tags(&mut self, tags: Option<Arc<[u32]>>) {
        let Some(read) = self.native_search.as_mut() else { return; };
        if read.account_tags == tags {
            return;
        }
        // Compare the actual normalized set, not a count or a hash. Keep
        // the current ranked public data for immediate reprojection; old
        // continuation/actions cannot transfer to a different admission set.
        read.account_tags = tags;
        read.cancel_extension();
        read.extension_error = None;
        read.exhausted = false;
        self.native_search_generation = self.native_search_generation.wrapping_add(1);
        read.generation = self.native_search_generation;
    }

    pub(crate) fn native_search_next(&self) -> Option<NativeSearchNext> {
        self.native_search.as_ref()?.next()
    }

    pub(crate) fn native_search_provider_generation(&self) -> Option<u64> {
        self.native_search.as_ref().filter(|read| read.published).map(|read| read.generation)
    }

    pub(crate) fn native_search_has_full_entry(&self) -> bool {
        self.native_search.as_ref().is_some_and(|read| read.published
            && (read.next().is_some() || read.expanded.is_some() || read.exhausted))
    }

    /// This call is reachable only from a current painted Search action.
    /// The exact provider ticket prevents a late physical release from
    /// attaching to a new query, retry, locale or platform selection.
    pub(crate) fn start_native_search_next(&mut self, ctx: &Ctx, query: &str, ticket: NativeSearchNext) -> bool {
        if !ctx.state.online() || ctx.state.steam_id == 0 || !self.sync_locale(ctx) {
            return false;
        }
        let account_tags = self.native_search_tag_ids(ctx);
        self.sync_native_search_account_tags(account_tags);
        let excluded: Vec<_> = self.hidden.iter().copied().collect();
        self.begin_native_search_next(query, excluded, ticket, |api, term, limit, excluded| async move {
            api.search_suggestions(&term, limit, &excluded).await
        })
    }

    fn begin_native_search_next<F>(&mut self, query: &str, excluded: Vec<u32>, ticket: NativeSearchNext,
        read: impl FnOnce(PlatformCatalog, String, u32, Vec<u32>) -> F) -> bool
    where F: Future<Output = store::Result<store::query::SearchPage>> + Send + 'static
    {
        let Some(current) = self.native_search.as_ref() else { return false; };
        if current.query != query || current.excluded != excluded || current.next() != Some(ticket)
            || ticket.kind == NativeSearchNextKind::Loading {
            return false;
        }
        if ticket.kind == NativeSearchNextKind::Refresh {
            // Explicit full refresh of this query: do not present reordered
            // data as an append. The visit retires its old result action IDs.
            self.retire_native_search();
            return true;
        }
        let (slot, worker) = self.fetch_abortable(read(
            self.api.clone(), query.to_owned(), ticket.limit, excluded,
        ));
        let current = self.native_search.as_mut().expect("current native search");
        current.revision = current.revision.wrapping_add(1);
        current.extension_error = None;
        current.extension = Some(NativeSearchExtension { limit: ticket.limit, slot, worker });
        self.egui.request_repaint();
        true
    }

    pub(crate) fn cancel_native_search_next(&mut self) {
        if let Some(current) = self.native_search.as_mut() {
            current.cancel_extension();
        }
    }

    pub(crate) fn retire_native_search(&mut self) {
        self.native_search = None;
    }

    /// Leaving via a local result must not accept a not-yet-painted reply.
    /// Preserve an already observed response for exact same-view Back focus.
    pub(crate) fn retire_unpublished_native_search(&mut self) {
        if self.native_search.as_ref().is_some_and(|read| !read.published) {
            self.retire_native_search();
        } else {
            // A published prefix can remain for same-view Back; never retain
            // an unpublished continuation across a departed visit.
            self.cancel_native_search_next();
        }
    }

    fn finish_native_search_frame(&mut self) {
        if self.native_search.as_mut().is_some_and(|read| !std::mem::take(&mut read.drawn)) {
            self.retire_unpublished_native_search();
        }
    }

    /// AuroraDefault keeps the existing list-only lookup and visibility checks.
    pub(crate) fn search_for(&mut self, ctx: &Ctx, query: &str) -> Option<Result<Vec<Item>, String>> {
        if !ctx.state.online() {
            self.tv_search = None;
            return None;
        }
        if !self.sync_locale(ctx) {
            return None;
        }
        if self.tv_search.as_ref().is_none_or(|(q, _)| q != query) {
            let (api, term) = (self.api.clone(), query.to_owned());
            self.tv_search = Some((query.to_owned(), self.fetch(async move { api.search(&term).await })));
        }
        let (_, slot) = self.tv_search.as_ref()?;
        match &*slot.lock().unwrap() {
            Load::Loading => None,
            Load::Ready(items) => Some(Ok(items.clone())),
            Load::Failed(error) => Some(Err(error.clone())),
        }
    }

    pub(crate) fn retry_search(&mut self, ctx: &Ctx, query: &str) {
        if query.is_empty() || !ctx.state.online() || !self.sync_locale(ctx) { return; }
        let failed = self.tv_search.as_ref().is_some_and(|(term, slot)|
            term == query && matches!(&*slot.lock().unwrap(), Load::Failed(_)));
        if failed {
            self.tv_search = None;
            let _ = self.search_for(ctx, query);
        }
    }

    /// `None` while locale or content descriptors are still loading.
    pub(crate) fn big_picture_access(&mut self, ctx: &Ctx, id: AppId) -> Option<Result<bool, String>> {
        if id == 0 || !self.sync_locale(ctx) {
            return None;
        }
        if !ctx.state.online() {
            if Self::big_picture_known_offline_market(ctx.state) {
                return self.big_picture_cached_visibility(id).map(Ok);
            }
            return None;
        }
        if self.allowed.contains(&id) || self.hidden.is_empty() {
            return Some(Ok(true));
        }
        if let Some(classified) = self.shown(id) {
            return Some(Ok(classified));
        }
        self.details_result(id).map(|result| result.map(|details| {
            !details.content_descriptors.iter().any(|descriptor| self.hidden.contains(descriptor))
        }))
    }

    pub(crate) fn big_picture_details(
        &mut self, ctx: &Ctx, id: AppId,
    ) -> Option<Result<Arc<Details>, String>> {
        if id == 0 || !self.sync_locale(ctx) {
            return None;
        }
        if ctx.state.online() {
            return self.details_result(id);
        }
        if Self::big_picture_known_offline_market(ctx.state)
            && self.big_picture_cached_visibility(id) == Some(true)
        {
            return self.cached_details(id).map(Ok);
        }
        None
    }

    pub(crate) fn retry_big_picture_details(&mut self, ctx: &Ctx, id: AppId) {
        if id != 0 && ctx.state.online() && self.sync_locale(ctx) {
            self.retry_details(id);
        }
    }

    pub(crate) fn allow_big_picture_page(&mut self, id: AppId) {
        if self.allowed.insert(id) {
            self.bump_cart_titles();
        }
    }

    pub(crate) fn big_picture_screenshots(
        &mut self, ctx: &Ctx, id: AppId, account: (model::SteamId, u64),
    ) -> StoreShotFeed {
        if id == 0 || account.0 != ctx.state.steam_id || account.0 == 0 || !ctx.state.online() {
            return StoreShotFeed::Unavailable;
        }
        match self.big_picture_access(ctx, id) {
            None => return StoreShotFeed::Waiting,
            Some(Ok(false)) => return StoreShotFeed::Unavailable,
            Some(Err(_)) => return StoreShotFeed::Failed,
            Some(Ok(true)) => (),
        }
        let d = match self.details_result(id) {
            None => return StoreShotFeed::Waiting,
            Some(Err(_)) => return StoreShotFeed::Failed,
            Some(Ok(d)) => d,
        };
        let Some(&generation) = self.details_generations.get(&id) else {
            return StoreShotFeed::Unavailable;
        };
        scope_store_shots(
            StoreShotScope {
                account, app: id, country: self.locale.0.clone(), language: self.locale.1.clone(),
                generation,
            },
            d.screenshots.iter().map(|shot| StoreShotKey {
                full: shot.full.clone(), thumb: shot.thumb.clone(),
            }),
        )
    }

    pub(crate) fn retry_big_picture_screenshots(
        &mut self, ctx: &Ctx, id: AppId, account: (model::SteamId, u64),
    ) {
        if matches!(self.big_picture_screenshots(ctx, id, account), StoreShotFeed::Failed) {
            self.retry_details(id);
        }
    }

    /// Native StoreApp only. The paint source must still be the exact current
    /// accepted details slot; the UI supplies an inspection only for a fresh
    /// visible row activation. Polling/painting alone never creates a request.
    pub(crate) fn package_price_observations(&mut self, ctx: &Ctx, details: &Details,
        login: u64, visit: u64, inspect: Option<u32>) -> HashMap<u32, PackageObservation> {
        let state = ctx.state;
        let id = details.app_id;
        if id == 0 || login == 0 || state.steam_id == 0
            || state.phase != client::state::Phase::LoggedIn || state.account == "demo"
            || !state.online() || !self.online || !self.sync_locale(ctx)
            || !matches!(self.big_picture_access(ctx,id), Some(Ok(true)))
            || !self.cached_details(id).is_some_and(|d| std::ptr::eq(d.as_ref(), details)) {
            self.package_price_reads.retire();
            return HashMap::new();
        }
        let Some(currency) = details.price.as_ref().map(|p| p.currency.trim()) else {
            self.package_price_reads.retire();
            return HashMap::new();
        };
        let (market, language) = self.locale.clone();
        let query = |package| details.edition_options.package_query(id,&market,currency,&language,package);
        let scope = (state.steam_id, state.launch_epoch, id, login, visit);
        if self.package_price_reads.scope != Some(scope) {
            self.package_price_reads.retire();
            self.package_price_reads.scope = Some(scope);
        }
        let now = std::time::Instant::now();
        self.package_price_reads.poll(now);
        if let Some((key, _, _, _)) = &self.package_price_reads.active
            && query(key.package_id()).as_ref() != Some(key) {
            // A changed/faded row cannot write into the current projection.
            if let Some((_,_,worker,_)) = self.package_price_reads.active.take() { worker.abort(); }
        }
        self.package_price_reads.cache.retain(|(key,_,_)| query(key.package_id()).as_ref() == Some(key));
        if let Some(key) = inspect.and_then(query) {
            if self.package_price_reads.can_start(&key, now) {
                let api = self.api.clone();
                let request = key.clone();
                // Same native runtime and fetch epoch, independent of cart-title
                // revision: this read has no commerce effects.
                let slot = Arc::new(Mutex::new(Load::Loading));
                let out = Arc::downgrade(&slot);
                let epoch_ref = self.fetch_epoch.clone();
                let epoch = epoch_ref.load(Ordering::Acquire);
                let repaint = self.egui.clone();
                let worker = self.rt.spawn(async move {
                    let result = api.package_price(&request).await;
                    if epoch_ref.load(Ordering::Acquire) != epoch { return; }
                    let Some(out) = out.upgrade() else { return; };
                    *out.lock().unwrap() = match result {
                        Ok(value) => Load::Ready(value), Err(e) => Load::Failed(e.to_string()),
                    };
                    repaint.request_repaint();
                });
                self.package_price_reads.last_started = Some(now);
                self.package_price_reads.active = Some((key,slot,worker.abort_handle(),now));
                self.egui.request_repaint();
            } else if self.package_price_reads.observe_denial(key, now) {
                self.egui.request_repaint();
            }
        }
        if let Some((_,_,_,started)) = &self.package_price_reads.active {
            self.egui.request_repaint_after(std::time::Duration::from_secs(4).saturating_sub(now.duration_since(*started)));
        }
        // Busy/retry is a previous attempt's receipt: it does not poll for
        // input or start a read without a fresh activation.
        for (_, at, _) in &self.package_price_reads.cache {
            self.egui.request_repaint_after(PACKAGE_PRICE_TTL.saturating_sub(now.duration_since(*at)));
        }
        self.package_price_reads.observations(now)
    }

    pub(crate) fn details_for(&mut self, ctx: &Ctx, id: AppId) -> Option<Arc<Details>> {
        if !matches!(self.big_picture_access(ctx, id), Some(Ok(true))) {
            return None;
        }
        self.big_picture_details(ctx, id).and_then(Result::ok)
    }

    /// Shared progressive wishlist hydration for both Desktop and Big Picture.
    /// Keys the cache by sorted deduped IDs (so drag-reordering doesn't invalidate the cache),
    /// while fetching in rank order so Page 1 hydrates in the very first HTTP request.
    pub(super) fn wishlist_items_progressive(&mut self, app_ids: &[AppId]) -> WishlistItemsBatch {
        self.wishlist_drawn_frame = self.frames;
        let cache_key = normalize_wishlist_batch_ids(app_ids);
        if cache_key.is_empty() {
            self.wish_items = None;
            return WishlistItemsBatch {
                items: Arc::from(Vec::new()),
                total_requested: 0,
                done: true,
                error: None,
            };
        }
        if self.wish_items.as_ref().is_none_or(|(k, _)| *k != cache_key) {
            if !self.online {
                self.wish_items = None;
                return WishlistItemsBatch { items: Arc::from(Vec::new()), total_requested: cache_key.len(),
                    done: true, error: Some(store::Error::OfflinePreview.to_string()) };
            }
            let rank_ids = normalize_wishlist_rank_ids(app_ids);
            let progress = Arc::new(Mutex::new(WishItemsProgress::new(rank_ids.len())));
            self.start_wishlist_read(rank_ids, &progress);
            self.wish_items = Some((cache_key, progress));
        }
        let (_, progress) = self.wish_items.as_ref().expect("just set");
        let progress = Arc::clone(progress);
        let (batch, retry_ids, next_expiry) = {
            let mut guard = progress.lock().unwrap();
            let next_expiry = guard.expire_carried(Instant::now());
            let retry_ids = if guard.retry == Some(WishItemsRetry::Queued) {
                guard.retry = Some(WishItemsRetry::Started);
                Some(normalize_wishlist_rank_ids(app_ids).into_iter()
                    .filter(|id| !guard.by_id.contains(id)).collect::<Vec<_>>())
            } else {
                None
            };
            (guard.batch(), retry_ids, next_expiry)
        };
        if let Some(ids) = retry_ids {
            self.start_wishlist_read(ids, &progress);
        }
        if let Some(delay) = next_expiry {
            self.egui.request_repaint_after(delay);
        }
        batch
    }

    fn start_wishlist_read(&mut self, ids: Vec<AppId>, progress: &Arc<Mutex<WishItemsProgress>>) {
        let read = WishItemsRead {
            slot: Arc::downgrade(progress),
            epoch_ref: self.fetch_epoch.clone(),
            epoch: self.fetch_epoch.load(Ordering::Acquire),
            egui: self.egui.clone(),
        };
        #[cfg(test)]
        if let Some(requests) = &mut self.wish_test_reads {
            requests.push((ids, read));
            return;
        }
        let api = self.api.clone();
        let cancel = read.clone();
        let chunks = read.clone();
        self.rt.spawn(async move {
            let result = api.items_progressive(&ids, move || cancel.cancelled(),
                move |chunk| chunks.publish(chunk)).await;
            read.finish(result);
        });
    }

    /// Progressively hydrate wishlist items using `IStoreBrowseService/GetItems`
    /// (`api.items_progressive`), sharing the same `wish_items` cache as desktop Wishlist
    /// so Page 1 appears after chunk 1 without N+1 `/api/appdetails` requests.
    pub(crate) fn bp_wishlist_items(
        &mut self,
        ctx: &Ctx,
        app_ids: &[AppId],
    ) -> Option<WishlistItemsBatch> {
        if !self.sync_locale(ctx) {
            return None;
        }
        Some(self.wishlist_items_progressive(app_ids))
    }

    /// Queue a single explicit retry without blanking usable same-scope rows.
    pub(crate) fn bp_retry_wishlist_items(&mut self) {
        if !self.online { return; }
        let Some((ids, progress)) = &mut self.wish_items else { return; };
        let retry = progress.lock().unwrap().queue_retry(ids, Instant::now());
        if let Some(retry) = retry {
            // Retire the old weak publication target. The next paint revalidates
            // the complete scope before any retry can reach the provider.
            *progress = Arc::new(Mutex::new(retry));
        }
    }

    /// `Some(true)` = fine to show, `Some(false)` = hidden by the mature
    /// content settings, `None` = not known yet.
    pub(crate) fn shown(&mut self, id: AppId) -> Option<bool> {
        let r = self.safe(id);
        self.flush_ratings();
        r
    }
}

impl Extension for Store {
    fn manifest(&self) -> Manifest {
        Manifest { id: "store", name: "Store", author: "Aurora", description: "The Steam store, rendered natively", core: true, ..Manifest::DEFAULT }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("store", "Store", icons::STORE).main().order(10)]
    }

    fn on_event(&mut self, event: &client::Event, ctx: &mut Ctx) {
        let was_online = self.online;
        self.online = ctx.state.online();
        self.sync_micro_scope(ctx.state);
        if !was_online && self.online && matches!(event, client::Event::Link(client::Link::Online)) {
            // An offline preview may use a completed initial snapshot, but
            // it is never the seed of a retry on a new connection.
            self.wish_items = None;
        }
        if matches!(event,client::Event::Wallet{..}|client::Event::AccountInfo{..}) {
            // Observe market boundaries while a wishlist batch exists, not
            // only on its next paint. A -> B -> A cannot inherit that quote.
            // A live native Points visit must also observe the applied market
            // here, even when none of the other Store surfaces are active.
            if !self.reconcile_native_points_market(ctx)
                && (self.wish_items.is_some() || self.full_search.is_some())
            {
                let _ = self.sync_locale(ctx);
            }
            if self.full_search.as_ref().is_some_and(|read| read.key.wallet != ctx.state.wallet.map(|wallet| wallet.1)) { self.full_search = None; }
            self.reconcile_native_shelf_market(ctx);
        }
        if matches!(event, client::Event::Link(link) if *link != client::Link::Online) {
            self.cancel_transient_on_offline();
        } else if matches!(event, client::Event::LaunchEpoch { .. }) {
            self.sync_detail_session(ctx.state);
            self.retire_points_context(true);
            self.reset_personal_scope(None);
            self.reconcile_discovery_scope(ctx.state);
        }
        if let Some(r) = &mut self.reviews {
            r.on_event(event, ctx);
        }
        if matches!(event, client::Event::Wishlist(_) | client::Event::Link(_) | client::Event::WishlistStatus(_)) {
            if !matches!(event, client::Event::WishlistStatus(client::WishlistStatus::Saving)) {
                self.wish.pending = None;
            }
            self.wish.cancel_edit();
        }
        if matches!(event, client::Event::Cart(_) | client::Event::CartStatus(_) | client::Event::Link(_)
            | client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
            | client::Event::ConnectionError { .. } | client::Event::LoginFailed(_)) {
            self.cart_pending = false;
            self.cart_browser = None;
            self.gift = None;
            if !matches!(event, client::Event::Cart(_) | client::Event::CartStatus(
                client::CartStatus::Ready(_) | client::CartStatus::Updating)) {
                self.cart_popup = None;
                self.cart_names = None;
                self.bump_cart_titles();
            }
        }
        if matches!(event, client::Event::Link(_) | client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
            | client::Event::ConnectionError { .. } | client::Event::LoginFailed(_)) {
            self.discovery_skip = None;
            self.discovery_bp_pending = None;
            self.discovery_bp_ready = None;
        }
        if let client::Event::DiscoverySkipped { request, confirmed } = event {
            if self.finish_skip(ctx, request, *confirmed) {
                self.egui.request_repaint();
            }
        }
        if let client::Event::DiscoveryQueueScoped { owner, launch_epoch, request, result } = event {
            self.finish_queue_read(ctx, *owner, *launch_epoch, request, result);
        }
        // Unticketed legacy receipts remain public for legacy callers, but
        // never own this Store's native or desktop queue loader.
        if matches!(event, client::Event::Apps(_)) {
            // Equal-size catalog refreshes can still change the app IDs.
            self.owned_source = None;
        }
        if matches!(event, client::Event::LoggedIn { .. } | client::Event::LoggedOut { .. }
            | client::Event::ConnectionError { .. } | client::Event::LoginFailed(_)) {
            self.owned_source = None;
            self.owned.clear();
            self.invalidate_native_shelf();
            self.detail_session = (ctx.state.steam_id, ctx.state.launch_epoch);
            self.allowed.clear();
            // Old detail workers only hold weak slot references. Retire their
            // destinations so a previous account cannot populate the next viewer.
            self.details.clear();
            self.details_generations.clear();
            self.bump_cart_titles();
            self.wish = Default::default();
            self.free_pending.clear();
            // The review window retires itself on an account change.
            // Keep an unsent draft across a reconnect of the same account.
            self.points = Default::default();
            self.bar_query.clear();
            let signed_out = matches!(event, client::Event::LoggedOut { .. }
                | client::Event::ConnectionError { .. } | client::Event::LoginFailed(_));
            if matches!(self.view, View::Search(_) | View::Creator(_, _) | View::Discovery(_))
                || (signed_out && self.view == View::Wishlist)
            {
                self.view = View::Home;
                self.nav_out = None;
            }
            self.suggest = Default::default();
            self.sync_browse_price_scope(None);
            self.reset_locale_cache();
            // A new account: its own picks and discovery queue.
            self.reset_personal_scope(None);
            self.replace_discovery_queue(None);
            self.discovery_bp_visit = None;
            self.retire_discovery_read();
            self.discovery_queue_frame = None;
            self.discovery_cache_scope = None;
            self.demo_followed.clear();
            self.demo_ignored.clear();
            self.demo_wish_removed.clear();
            self.demo_wish_added.clear();
        }
        // The legacy reply has no owner, epoch or request ticket. It is never
        // permission to mark an app owned, clear an intent, re-send, or toast a
        // prior viewer's error. Both surfaces project the accepted catalog below.
        if matches!(event, client::Event::FreeLicense { .. } | client::Event::CurrentCatalogLicense(_)) {
            self.egui.request_repaint();
        }
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        self.in_nav = true;
        self.nav_out = None;
        match arg {
            Some(a) if a.starts_with("section:") => self.open(View::Section(a.trim_start_matches("section:").to_string())),
            Some(a) if a.starts_with("search:") => self.start_search(a["search:".len()..].to_owned()),
            Some(a) if a.starts_with("developer:") || a.starts_with("publisher:") => {
                let (kind, name) = a.split_once(':').unwrap_or_default();
                self.open_creator(kind, name);
            }
            Some(a) if a.starts_with("tag:") => {
                if let Ok(tag) = a.trim_start_matches("tag:").parse() {
                    self.open_tag(tag);
                }
            }
            Some("browse") => self.open(View::Browse),
            Some("discovery") => self.open(View::Discovery(0)),
            Some(a) if a.starts_with("discovery/") => {
                let pos = a.trim_start_matches("discovery/").parse().unwrap_or(0);
                self.open(View::Discovery(pos));
            }
            Some("points") => self.open(View::Points),
            Some(a) if a.starts_with("points:") => {
                if let Ok(id) = a.trim_start_matches("points:").parse() {
                    self.open_points_game(id);
                } else {
                    self.open(View::Points);
                }
            }
            Some("wishlist") => self.open(View::Wishlist),
            Some("cart") => self.open(View::Cart),
            Some(a) => {
                if let Ok(id) = a.trim_start_matches("app:").parse() {
                    self.open(View::App(id));
                }
            }
            None => self.open(View::Home),
        }
        self.in_nav = false;
    }

    fn tick(&mut self, ctx: &mut Ctx) {
        // Only active Home reads enqueue; use the existing Store fetch executor.
        let scope = if self.api.selection.active() { home_scope(ctx.state) } else { None };
        self.home_platforms.sync(scope);
        if let Some(ids) = self.home_platforms.next_batch(std::time::Instant::now()) {
            let api = self.api.clone();
            let batch = ids.clone();
            let slot = self.fetch(async move {
                api.item_platform_evidence(&batch).await.map(|proof| (std::time::Instant::now(), proof))
            });
            self.home_platforms.attach(ids, slot);
        }
        // Registry ticks follow both desktop and Big Picture rendering.
        self.finish_native_search_frame();
        self.tick_micro_preferences(ctx);
        self.micro_end_frame();
        if !std::mem::take(&mut self.trailer_drawn) {
            self.stop_trailer();
        }
        self.tick_queue_read();
        self.frames += 1;
        // Big Picture and desktop share a worker, but only wishlist draws renew it.
        // A completed retry also contains carry-over observations from this visit.
        if self.frames.saturating_sub(self.wishlist_drawn_frame) > 2
            && self.wish_items.as_ref().is_some_and(|(_, p)| {
                let p = p.lock().unwrap();
                !p.done || p.retry.is_some()
            })
        {
            self.wish_items = None;
        }
        if self.frames.saturating_sub(self.drawn_frame) > 2 {
            self.cancel_on_page_exit();
        }
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        self.drawn_frame = self.frames;
        self.online = ctx.state.online();
        self.sync_micro_scope(ctx.state);
        let language = i18n::language().steam_name();
        let scope = classic_recs_scope(ctx.state, language);
        self.reset_personal_scope(scope);
        if !self.online {
            self.stop_trailer();
            self.micro = Default::default();
        }
        let native_points=Self::native_points_present(ui.ctx());
        if let Some(arg) = self.nav_out.take() && !native_points {
            ctx.navigate("store", arg);
        }
        let t = ctx.theme.clone();
        let source = (ctx.state.steam_id, ctx.state.apps.as_ref().map_or(0, |a| a.len()));
        let installed = ctx.local.games.iter().map(|g| g.app_id);
        if self.owned_source != Some(source) || !self.owned_installed.iter().copied().eq(installed.clone()) {
            self.owned_source = Some(source);
            self.owned_installed = installed.collect();
            self.owned = ctx.state.apps.as_ref().map(|a| a.keys().copied().collect()).unwrap_or_default();
            self.owned.extend(self.owned_installed.iter().copied());
        }
        if native_points {
            // Only the existing Points catalog is exposed inside this native
            // visit. Do not draw the regular store subnav, cart, gifting,
            // wishlist or recommendation actions in this read-only shell.
            if self.view!=View::Points || !Self::native_points_allowed(ui.ctx()) {
                self.retire_points_visit();
                if Self::native_points_restricted(ui.ctx()) {
                    ui.label(w::text(t!("Restricted by Family View PIN"),15.0,t.text));
                }
                return;
            }
            if !self.sync_locale(ctx) {
                self.retire_points_visit();
                ui.label(w::text(t!("Waiting for your store region. Prices will appear when Steam provides it."),15.0,t.text));
                return;
            }
            let visit=Self::native_points_visit(ui.ctx());
            egui::ScrollArea::vertical().id_salt(("native-read-only-points",visit))
                .auto_shrink([false,false]).show(ui,|ui|self.points_page(ui,&t,ctx));
            return;
        }
        if self.view == View::Cart && (!ctx.state.online() || ctx.state.account == "demo" || ctx.state.steam_id == 0) {
            // A local snapshot does not need a country, recommendations, or store metadata.
            egui::ScrollArea::vertical().show(ui, |ui| {
                if w::button(ui, &t, None, t!("Back"), w::Kind::Secondary, w::Size::Md).clicked() {
                    self.open(View::Home);
                    return;
                }
                self.cart_page(ui, &t, ctx);
            });
            return;
        }
        if let Some(load) = ctx.state.wishlist_load(false) {
            ctx.send(load);
        } else if let Some(retry) = ctx.state.wishlist_load(true) {
            let reason = if matches!(ctx.state.wishlist_status, client::WishlistStatus::Unconfirmed(_)) {
                t!("Your wishlist change hasn't been confirmed. Reload to check it.")
            } else {
                t!("Couldn't load your wishlist.")
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(w::text(reason, 14.0, t.text));
                if w::button(ui, &t, Some(icons::REFRESH), t!("Reload wishlist"), w::Kind::Secondary, w::Size::Md).clicked() {
                    ctx.send(retry);
                }
            });
        }
        if !self.sync_locale(ctx) {
            self.stop_trailer();
            self.micro = Default::default();
            self.discovery_skip = None;
            self.wish.cancel_edit();
            self.suggest.close(&mut self.bar_query);
            self.suggest = Default::default();
            // Don't load prices in the wrong currency while sign-in finishes.
            ui.label(w::text(t!("Waiting for your store region. Prices will appear when Steam provides it."), 15.0, t.text));
            if w::button(ui, &t, Some(icons::BACK), t!("Back to Library"), w::Kind::Secondary, w::Size::Md).clicked() {
                ctx.navigate("library", None);
            }
            return;
        }

        if !self.cart_pending {
            if let Some(read) = ctx.state.cart_load(false) {
                self.cart_pending = true;
                ctx.send(read);
            } else if matches!(ctx.state.cart_status, client::CartStatus::Failed(_) | client::CartStatus::Unconfirmed(_))
                && let Some(retry) = ctx.state.cart_load(true) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(w::text(Self::cart_note(ctx.state), 14.0, t.text));
                    if w::button(ui, &t, Some(icons::REFRESH), t!("Reload cart"), w::Kind::Secondary, w::Size::Md).clicked() {
                        self.cart_pending = true;
                        ctx.send(retry);
                    }
                });
            }
        }
        if self.front.is_none() {
            let api = self.api.clone();
            self.front = Some(self.fetch(async move { api.front().await.map(Arc::new) }));
        }
        let url = self.page_url(ctx.state.steam_id);
        crate::links::page_url_menu(ui, &url);
        let scroll = egui::ScrollArea::vertical();
        let scroll = if let View::App(id) = &self.view {
            // A new account/login or locale read is a different detail
            // surface even for the same AppID. Do not reuse its old UI IDs.
            scroll.id_salt(("store-app", id, self.detail_session,
                self.fetch_epoch.load(Ordering::Acquire)))
        } else {
            scroll.id_salt(("store", view_key(&self.view)))
        };
        scroll.auto_shrink([false, false]).show(ui, |ui| {
            // Paint game background art from the very top of the page so the
            // Store sub-bar and Discovery Queue bar merge seamlessly into it.
            if let Some(url) = self.page_background_url() {
                let full = ui.max_rect();
                let bg = Rect::from_min_size(full.min, vec2(full.width(), 580.0));
                if w::paint_cover(ui, bg, &url, CornerRadius::ZERO) {
                    ui.painter().rect_filled(bg, CornerRadius::ZERO, t.bg.gamma_multiply(0.55));
                }
                w::fade_down(ui, bg, t.bg, 0.0);
            }
            ui.add_space(6.0);
            w::centered(ui, 1200.0, 28.0, |ui| {
                self.subnav(ui, &t, ctx);
            });
            ui.add_space(4.0);
            match self.view.clone() {
                View::App(id) if !self.allowed.contains(&id) && self.details_mature(id) => self.mature_gate(ui, &t, id),
                View::App(id) => self.app_page(ui, &t, ctx, id),
                View::Discovery(pos) => self.discovery_page(ui, &t, ctx, pos),
                view => {
                    ui.add_space(8.0);
                    w::centered(ui, 1200.0, 28.0, |ui| {
                        if self.api.selection.active()
                            && matches!(&view, View::Home | View::Section(_) | View::Search(_) | View::Creator(_, _) | View::Browse)
                        {
                            ui.add(egui::Label::new(w::text(t!("Only games with confirmed platform support are shown."), 13.5, t.text_dim)).wrap());
                            ui.add_space(8.0);
                        }
                        match view {
                            View::Home => self.home(ui, &t, ctx),
                            View::Section(id) => self.section(ui, &t, &id),
                            View::Search(q) => self.full_search_results(ui, &t, ctx, &q),
                            View::Creator(kind, name) => {
                                let title = if kind == "publisher" { t!("Published by {name}", name = name) } else { t!("Developed by {name}", name = name) };
                                self.search_results(ui, &t, &title)
                            }
                            View::Browse => self.browse_page(ui, &t, ctx),
                            View::Points => self.points_page(ui, &t, ctx),
                            View::Wishlist => self.wishlist_page(ui, &t, ctx),
                            View::Cart => self.cart_page(ui, &t, ctx),
                            View::App(_) | View::Discovery(_) => {}
                        }
                        ui.add_space(40.0);
                    });
                }
            }
        });
        if let Some(r) = &mut self.reviews {
            if !r.show(ui, &t, ctx) {
                self.reviews = None;
            }
        }
        self.flush_ratings();
        self.gift_dialog(ui, &t, ctx);
        self.cart_popup_ui(ui, &t, ctx);
    }

    fn settings(&mut self, ui: &mut Ui, ctx: &mut Ctx) -> bool {
        let t = ctx.theme.clone();
        ui.label(w::text_semibold(t!("Mature content"), 15.0, t.text));
        ui.label(w::text(t!("Choose which kinds of content the store shows. Hidden games don't appear in lists, and opening one asks first."), 12.5, t.text_dim));
        ui.add_space(8.0);
        for (id, label) in DESCRIPTORS {
            let mut show = !self.hidden.contains(id);
            if w::check(ui, &t, &mut show, w::text(i18n::tr_dyn(label), 14.0, t.text)).changed() {
                if show {
                    self.hidden.remove(id);
                } else {
                    self.hidden.insert(*id);
                }
                self.retire_native_search();
                self.full_search = None;
                self.invalidate_native_shelf();
                self.bump_cart_titles();
            }
        }
        ui.add_space(14.0);
        ui.label(w::text_semibold(t!("Price history"), 15.0, t.text));
        ui.add(egui::Label::new(w::text(t!("Paste a free IsThereAnyDeal API key to see each game's price history and all-time low on its store page. Get one at isthereanydeal.com/apps/my."), 12.5, t.text_dim)).wrap());
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut self.itad_key).password(true).hint_text(t!("API key")).desired_width(320.0).margin(vec2(10.0, 8.0))).with_edit_menu();
            if r.changed() {
                self.history.clear();
            }
            if ui.link(w::text(t!("Get a key"), 12.5, t.accent)).clicked() {
                crate::links::open_http("https://isthereanydeal.com/apps/my/");
            }
        });
        true
    }

    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn save(&self) -> Option<String> {
        serde_json::to_string(&Saved { hidden: self.hidden.iter().copied().collect(),
            platform_mask: self.api.selection.mask(), itad_key: self.itad_key.clone(), price_log: self.price_log.clone() }).ok()
    }

    fn load(&mut self, data: &str) {
        let excluded = self.hidden.clone();
        if let Ok(saved) = serde_json::from_str::<Saved>(data) {
            self.hidden = saved.hidden.into_iter().collect();
            self.set_platform_selection(PlatformSelection::from_mask(saved.platform_mask));
            self.itad_key = saved.itad_key;
            self.price_log = saved.price_log;
            self.bump_cart_titles();
        } else if let Ok(h) = serde_json::from_str(data) {
            // Older format: just the hidden descriptors.
            self.hidden = h;
            self.set_platform_selection(PlatformSelection::default());
            self.bump_cart_titles();
        }
        if self.hidden != excluded {
            self.full_search = None;
            self.home_platforms.retire();
            self.micro.stop();
            self.retire_native_search();
            self.invalidate_native_shelf();
        }
    }
}

fn view_key(v: &View) -> String {
    match v {
        View::Home => "home".into(),
        View::Section(s) => format!("s:{s}"),
        View::Search(q) => format!("q:{q}"),
        View::Creator(k, n) => format!("c:{k}:{n}"),
        View::App(id) => format!("a:{id}"),
        View::Browse => "browse".into(),
        View::Discovery(pos) => format!("d:{pos}"),
        View::Points => "points".into(),
        View::Wishlist => "wishlist".into(),
        View::Cart => "cart".into(),
    }
}

// The actual API returns item identities. A singleton request is not proof
// that its last row belongs to the requested game; omit ambiguous metadata.
fn exact_detail_browse(id: AppId, items: Vec<BrowseInfo>) -> store::Result<Arc<BrowseInfo>> {
    let mut matches = items.into_iter().filter(|item| id != 0 && item.app_id == id);
    let item = matches.next().ok_or(store::Error::NotFound(id))?;
    if matches.next().is_some() {
        return Err(store::Error::NotFound(id));
    }
    Ok(Arc::new(item))
}

fn desktop_detail_owned(ctx: &Ctx, id: AppId) -> bool {
    ctx.state.apps.as_ref().is_some_and(|a| a.contains_key(&id))
        || ctx.local.games.iter().any(|g| g.app_id == id)
}

fn detail_payload_matches(id: AppId, d: &Details) -> bool {
    id != 0 && d.app_id == id && !d.name.trim().is_empty()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DetailOffer {
    ComingSoon,
    FreeTrial,
    TrialWithoutLicenseOffer,
    Free,
    Paid,
    Unavailable,
}

pub(crate) fn detail_offer(d: &Details) -> DetailOffer {
    if d.coming_soon {
        DetailOffer::ComingSoon
    } else if d.kind == "demo" {
        if d.is_free { DetailOffer::FreeTrial } else { DetailOffer::TrialWithoutLicenseOffer }
    } else if d.is_free {
        DetailOffer::Free
    } else if detail_paid_terms(d).is_some() {
        DetailOffer::Paid
    } else {
        DetailOffer::Unavailable
    }
}

pub(crate) fn detail_demo_label() -> &'static str {
    match i18n::language() {
        i18n::Lang::English => "Demo",
        i18n::Lang::SimplifiedChinese => "\u{8bd5}\u{73a9}\u{7248}",
        i18n::Lang::Russian => "\u{414}\u{435}\u{43c}\u{43e}\u{432}\u{435}\u{440}\u{441}\u{438}\u{44f}",
        i18n::Lang::French => "D\u{e9}mo",
        i18n::Lang::Spanish => "Demo",
    }
}

fn detail_paid_terms(d: &Details) -> Option<(&str, u64)> {
    let price = d.price.as_ref()?;
    let currency = price.currency.trim();
    let amount = price.final_.filter(|&amount| amount > 0 && i64::try_from(amount).is_ok())?;
    (currency.len() == 3 && currency.bytes().all(|byte| byte.is_ascii_alphabetic()))
        .then_some((currency, amount))
}

fn detail_named_package_amount(
    groups: &[store::edition_options::EditionGroup],
    package: u32,
    currency: &str,
) -> Option<u64> {
    if package == 0 {
        return None;
    }
    let mut rows = groups.iter().flat_map(|g| &g.packages).filter(|p| p.package_id == package);
    let row = rows.next()?;
    if rows.next().is_some() {
        return None;
    }
    row.price.as_ref()?.amount_for_currency(currency).filter(|&amount| amount > 0)
}

fn detail_columns(total: f32) -> (f32, f32, bool) {
    let total = total.max(1.0);
    let right = (total * 0.34).clamp(300.0, 420.0);
    let left = total - right - 24.0;
    if left < 320.0 { (total, total, true) }
    else { (left, right, false) }
}

fn detail_row_layout(stacked: bool) -> Layout {
    if stacked { Layout::top_down(Align::Min) }
    else { Layout::left_to_right(Align::Min) }
}

/// Padding that clamps i8 margins for very wide windows.
fn pad_margin(ui: &Ui, max: f32) -> f32 {
    ((ui.available_width() - max) / 2.0).max(28.0)
}

impl Store {
    fn front_data(&self) -> Option<Result<Arc<StoreFront>, String>> {
        match &*self.front.as_ref()?.lock().unwrap() {
            Load::Loading => None,
            Load::Ready(d) => Some(Ok(d.clone())),
            Load::Failed(e) => Some(Err(e.clone())),
        }
    }

    /// Single-line Store bar: Home, Browse dropdown (filters + lists), Discovery queue,
    /// search-as-you-type search box, and Wishlist & Cart on the right.
    fn subnav(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let width = ui.available_width();
        let (bar, _) = ui.allocate_exact_size(vec2(width, 36.0), Sense::hover());
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)));
        let ui = &mut row;
        ui.spacing_mut().item_spacing.x = 6.0;

        if w::nav_tab_icon(ui, t, Some(icons::SPARKLE), t!("Featured"), self.view == View::Home, 34.0).clicked() {
            self.open(View::Home);
        }
        let in_browse = matches!(self.view, View::Browse | View::Section(_));
        let browse_btn = w::nav_tab_icon(ui, t, Some(icons::SLIDERS), &format!("{}  {}", t!("Browse|store"), icons::CARET_DOWN), in_browse, 34.0);
        egui::Popup::from_toggle_button_response(&browse_btn).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(230.0).show(|ui| {
            w::menu_spacing(ui);
            if w::menu_item(ui, t, icons::SLIDERS, t!("All games, with filters")).clicked() {
                self.open(View::Browse);
                ui.close();
            }
            let front = self.front_data().and_then(Result::ok);
            for s in front.as_deref().into_iter().flat_map(|(_, sections)| sections) {
                let icon = match s.id.as_str() {
                    "specials" => icons::TAG,
                    "top_sellers" => icons::FIRE,
                    "new_releases" => icons::STAR,
                    _ => icons::CALENDAR,
                };
                if w::menu_item(ui, t, icon, &i18n::tr_dyn(&s.title)).clicked() {
                    self.open(View::Section(s.id.clone()));
                    ui.close();
                }
            }
        });
        if ctx.state.steam_id != 0
            && w::nav_tab_icon(ui, t, Some(icons::STACK), t!("Discovery queue"), matches!(self.view, View::Discovery(_)), 34.0).clicked()
        {
            self.open(View::Discovery(0));
        }
        if w::nav_tab_icon(ui, t, Some(icons::GIFT), t!("Points Shop"), self.view == View::Points, 34.0).clicked() {
            self.open(View::Points);
        }
        let search_view = self.search.as_ref().map(|(view, _)| view.clone())
            .or_else(|| self.full_search.as_ref().map(|read| View::Search(read.key.term.clone())));
        if let Some(view) = search_view.as_ref() {
            let label = match view {
                View::Creator(_, name) => name.clone(),
                View::Search(q) => format!("“{q}”"),
                _ => unreachable!("only search views own a search slot"),
            };
            if ui.available_width() > 540.0 && w::nav_tab_icon(ui, t, Some(icons::SEARCH), &label, &self.view == view, 34.0).clicked() {
                self.open(view.clone());
            }
        }

        let cart_label = Self::cart_count_label(ctx.state);
        let wish_label = match self.wishlist_entries(ctx) {
            Some(list) => format!("{} ({})", t!("Wishlist"), list.len()),
            None => t!("Wishlist").to_string(),
        };
        let tab_w = |lbl: &str| ui.painter().layout_no_wrap(lbl.to_string(), w::font_medium(13.0), t.text).size().x + 48.0;
        let right_reserve = tab_w(&cart_label) + if ctx.state.steam_id != 0 { tab_w(&wish_label) + 6.0 } else { 0.0 } + 16.0;
        let search_w = (ui.available_width() - right_reserve).clamp(150.0, 320.0);
        if ui.available_width() > right_reserve + 90.0 {
            ui.add_space(4.0);
            self.search_box(ui, t, ctx, search_w);
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if w::nav_tab_icon(ui, t, Some(icons::CART), &cart_label, self.view == View::Cart, 34.0).clicked() {
                self.open(View::Cart);
            }
            if ctx.state.steam_id != 0
                && w::nav_tab_icon(ui, t, Some(icons::HEART), &wish_label, self.view == View::Wishlist, 34.0).clicked()
            {
                self.open(View::Wishlist);
            }
        });
    }

    fn home(&mut self, ui: &mut Ui, t: &Theme, ctx: &Ctx) {
        self.prepare_recommendation_view(ctx);
        self.personal(ctx);
        self.personal_status(ui, t, ctx);
        let Some(data) = self.front_data() else {
            let w_ = ui.available_width();
            let (r, _) = ui.allocate_exact_size(vec2(w_, 380.0), Sense::hover());
            w::skeleton(ui, t, r, t.corner());
            return;
        };
        let front = match data {
            Ok(d) => d,
            Err(e) => {
                w::empty(ui, t, icons::WARNING, t!("The store didn't load"), &e);
                if w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Md).clicked() {
                    self.front = None;
                }
                return;
            }
        };
        let (spotlight, sections) = front.as_ref();
        // Recommendations remain scoped to the same authenticated visit.
        let recommendations = self.recs_read.scope
            .filter(|scope| classic_recs_scope(ctx.state, scope.language) == Some(*scope))
            .and_then(|_| self.personal_sections());
        let personal = recommendations.as_deref().unwrap_or_default();
        let mut shown = HashSet::new();
        let mut pending = HashSet::new();

        // Only the first personal group may supply the personal hero. If it
        // cannot currently draw safe art, keep the official spotlight.
        let (mut hero_drawn, mut hero_pending) = personal.first()
            .map_or((false, false), |s| self.carousel(ui, t, &s.items, Some(&s.title), &mut shown));
        if !hero_drawn {
            let (drawn, checking) = self.carousel(ui, t, spotlight, None, &mut shown);
            hero_drawn = drawn;
            hero_pending |= checking;
        }
        if hero_drawn {
            ui.add_space(32.0);
        } else if hero_pending {
            let w_ = ui.available_width();
            let (r, _) = ui.allocate_exact_size(vec2(w_, 400.0), Sense::hover());
            w::skeleton(ui, t, r, t.corner());
            ui.add_space(32.0);
        }
        // Not choosing the first group is not permission to discard it.
        // Cards already in the carousel are the only ones consumed by it;
        // the remainder, including pending skeletons, remain shelf candidates.
        for section in personal.iter().chain(sections.iter()) {
            let items: Vec<_> = section.items.iter().collect();
            if self.shelf(ui, t, section, &items, &mut shown, &mut pending) {
                ui.add_space(28.0);
            }
        }
    }

    fn reset_personal_scope(&mut self, scope: Option<ClassicRecsScope>) {
        if self.recs_read.set_scope(scope) {
            self.recs = None;
            self.shelf_page.retain(|id, _| !id.starts_with("you-"));
        }
    }

    fn ask_for_picks(&mut self, ctx: &Ctx, explicit: bool) {
        let Some(scope) = self.recs_read.scope else { return };
        if classic_recs_scope(ctx.state, scope.language) != Some(scope) {
            return;
        }
        let language = scope.language;
        let now = std::time::Instant::now();
        if !self.recs_read.can_request(
            now,
            ctx.state.store_recs_pending(language),
            ctx.state.store_recs_for(language).is_some(),
            ctx.state.store_recs_failed(language),
            explicit,
        ) {
            return;
        }
        let ticket = client::store_recs::StoreRecsTicket::new(scope.owner, scope.launch_epoch, language);
        // Ctx deliberately exposes a fire-and-forget command. The real Client
        // routes this through try_store_recs. A UI attempt does NOT mean that
        // the worker accepted it; only State's current Started goes pending.
        ctx.send(client::Command::LoadStoreRecommendations { ticket });
        self.recs_read.last_send = Some(now);
        self.egui.request_repaint_after(RECS_ADMISSION_GRACE);
    }

    fn personal(&mut self, ctx: &Ctx) {
        let Some(scope) = self.recs_read.scope else { return };
        self.ask_for_picks(ctx, false);
        let Some(recs) = ctx.state.store_recs_for(scope.language) else {
            self.recs = None;
            return;
        };
        if self.recs.as_ref().is_some_and(|(r, _)| r == recs) {
            return;
        }
        if picks_empty(recs) {
            self.recs = Some((
                recs.clone(),
                Arc::new(Mutex::new(Load::Ready(PersonalShelves {
                    sections: Arc::from(Vec::<Section>::new()),
                    metadata_incomplete: false,
                }))),
            ));
            return;
        }
        let recs = recs.clone();
        let api = self.api.clone();
        let picks = recs.clone();
        let titles: Vec<(String, String)> = [
            ("ml", t!("Recommended for you")),
            ("friends", t!("Popular with your friends")),
            ("on_sale", t!("Recommended specials")),
            ("free", t!("Free games you might like")),
            ("coming_soon", t!("Upcoming games you might like")),
        ]
        .into_iter()
        .map(|(id, title)| (id.to_string(), title.to_string()))
        .collect();
        let tag_title = t!("Top picks in {tag}", tag = "{tag}").to_string();
        let shelves = self.fetch(async move {
            // Shelf id → app ids, in the order Steam gave them.
            let mut lists: Vec<(String, Vec<AppId>)> = picks.queues.clone();
            let mut friends = picks.friends.clone();
            friends.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
            lists.push(("friends".into(), friends.into_iter().map(|(a, _)| a).collect()));
            let ids: Vec<AppId> = lists.iter().flat_map(|(_, l)| l.iter().copied()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
            let tag0 = picks.tags.first().cloned();
            let tag1 = picks.tags.get(1).cloned();
            // Hydration cannot make successful recommendation sources disappear
            // simply because one independent card lookup failed or timed out.
            let items_fut = async {
                if ids.is_empty() {
                    Some(Vec::new())
                } else {
                    tokio::time::timeout(RECS_CARDS_DEADLINE, api.recommendation_cards(&ids))
                        .await.ok().and_then(Result::ok)
                }
            };
            let tag_items = |api: PlatformCatalog, entry: Option<(u32, String)>| async move {
                let Some((tag, name)) = entry else { return (None, false) };
                let filters = store::query::Filters {
                    tags: vec![tag], sort: store::query::Sort::TopSellers, ..Default::default()
                };
                match tokio::time::timeout(RECS_CARDS_DEADLINE, api.query_page(&filters, 0, 24))
                    .await.ok().and_then(Result::ok)
                {
                    Some(page) => (Some((tag, name, page.items)), false),
                    None => (None, true),
                }
            };
            let (items_res, (tag0_res, tag0_failed), (tag1_res, tag1_failed)) = tokio::join!(
                items_fut,
                tag_items(api.clone(), tag0),
                tag_items(api.clone(), tag1),
            );
            let metadata_incomplete = items_res.is_none() || tag0_failed || tag1_failed;
            let cards: HashMap<AppId, Item> = items_res.unwrap_or_default().into_iter()
                .map(|q| (q.app_id, query_card(q))).collect();
            let mut out = Vec::new();
            for (id, title) in &titles {
                let Some((_, list)) = lists.iter().find(|(l, _)| l == id) else { continue };
                let items: Vec<Item> = list.iter().filter_map(|a| cards.get(a).cloned()).collect();
                out.push(Section { id: format!("you-{id}"), title: title.clone(), items });
            }
            // Your two favourite tags, best-selling first.
            for (tag, name, items) in [tag0_res, tag1_res].into_iter().flatten() {
                out.push(Section { id: format!("you-tag-{tag}"), title: tag_title.replace("{tag}", &name), items: items.into_iter().map(query_card).collect() });
            }
            Ok(PersonalShelves { sections: Arc::from(out), metadata_incomplete })
        });
        self.recs = Some((recs, shelves));
    }

    fn personal_status(&mut self, ui: &mut Ui, t: &Theme, ctx: &Ctx) {
        let Some(scope) = self.recs_read.scope else { return };
        let now = std::time::Instant::now();
        let pending = ctx.state.store_recs_pending(scope.language);
        let failed = ctx.state.store_recs_failed(scope.language);
        let picks = ctx.state.store_recs_for(scope.language);
        let wait = self.recs_read.admission_grace(now);
        if let Some(left) = wait {
            self.egui.request_repaint_after(left);
        }
        let (cards_pending, cards_failed) = self.recs.as_ref().map_or((false, false), |(_, slot)| {
            match &*slot.lock().unwrap() {
                Load::Loading => (true, false),
                Load::Ready(shelves) => (false, shelves.metadata_incomplete),
                Load::Failed(_) => (false, true),
            }
        });
        let retry_sources = self.recs_read.can_request(now, pending, picks.is_some(), failed, true);
        let retry_cards = cards_failed && failed == 0 && !pending;
        let message = if pending {
            t!("Loading recommendations…").to_string()
        } else if failed != 0 {
            let title = if failed & client::store_recs::STORE_RECS_ALL_FAILED == client::store_recs::STORE_RECS_ALL_FAILED {
                t!("Couldn't load your recommendations.")
            } else {
                t!("Some recommendation sources couldn't load.")
            };
            format!("{title} {}", failed_picks_names(failed))
        } else if picks.is_none() {
            if wait.is_some() {
                t!("Waiting for the recommendation request…").to_string()
            } else {
                t!("The recommendation request wasn't confirmed.").to_string()
            }
        } else if cards_pending {
            t!("Loading recommendation cards…").to_string()
        } else if cards_failed {
            t!("Some recommendation cards couldn't load.").to_string()
        } else if picks.is_some_and(picks_empty) {
            t!("No recommendations right now.").to_string()
        } else {
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(w::text(message, 14.0, t.text));
            if (retry_sources || retry_cards)
                && w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Md).clicked()
            {
                if retry_sources {
                    self.ask_for_picks(ctx, true);
                } else {
                    self.recs = None;
                    self.egui.request_repaint();
                }
            }
        });
    }

    fn personal_sections(&self) -> Option<Arc<[Section]>> {
        match &*self.recs.as_ref()?.1.lock().unwrap() {
            Load::Ready(s) => Some(s.sections.clone()),
            _ => None,
        }
    }

    fn home_item_rating(&mut self, id: AppId, exclude_owned: bool) -> Option<bool> {
        if id == 0 || (exclude_owned && self.owned.contains(&id)) {
            Some(false)
        } else {
            self.recommendation_visibility(id)
        }
    }

    /// Return whether a hero surface was drawn and whether its own eligible
    /// ratings remain unresolved. No header or click target for an empty hero.
    fn carousel(&mut self, ui: &mut Ui, t: &Theme, candidates: &[Item], title: Option<&str>,
        shown: &mut HashSet<AppId>,
    ) -> (bool, bool) {
        let personal = title.is_some();
        let projection = project_home_hero(candidates, if personal { 3 } else { 0 },
            if personal { 10 } else { usize::MAX }, |id| self.home_item_rating(id, personal));
        if projection.items.is_empty() {
            return (false, projection.pending);
        }
        let items = projection.items;
        let now = ui.input(|i| i.time);
        let n = items.len();
        self.hero %= n;
        if let Some(title) = title {
            ui.label(w::text_bold(title, 20.0, t.text));
            ui.add_space(8.0);
        }
        let width = ui.available_width();
        let (rect, hover) = ui.allocate_exact_size(vec2(width, 400.0), Sense::hover());
        if !hover.hovered() && n > 1 {
            let elapsed = now - self.hero_changed;
            if elapsed >= 8.0 {
                self.hero = (self.hero + 1) % n;
                self.hero_changed = now;
            }
            let remaining = (8.0 - (now - self.hero_changed)).max(0.1);
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(remaining));
        }
        let item = items[self.hero];
        // Ratings can resolve while the UI is constructing the surface. Recheck
        // before creating the card/interaction, and never reuse an old card ID.
        let rating = self.home_item_rating(item.app_id, personal);
        if rating != Some(true) {
            if rating.is_none() {
                w::skeleton(ui, t, rect, t.corner());
            }
            ui.ctx().request_repaint();
            return (true, projection.pending || rating.is_none());
        }
        let resp = ui.interact(rect, ui.make_persistent_id(("store-home-hero", personal, item.app_id)), Sense::click());

        let p = ui.painter();
        p.rect_filled(rect, t.corner(), t.surface);
        let img = Rect::from_min_size(rect.min, vec2(rect.width() * 0.64, rect.height()));
        let r_img = CornerRadius { nw: t.radius, sw: t.radius, ne: 0, se: 0 };
        w::image_or_skeleton(ui, t, img, item.large.as_deref().unwrap_or(&item.header), r_img);
        let owned = self.owned.contains(&item.app_id);
        if owned {
            in_library_badge(ui, t, img);
        }

        // Right panel: title, screenshots, price.
        let side = Rect::from_min_max(pos2(img.right(), rect.top()), rect.max).shrink2(vec2(22.0, 22.0));
        // Everything above the price row, so nothing can run into it.
        let bottom = Rect::from_min_max(pos2(side.left(), side.bottom() - 30.0), side.max);
        let upper = Rect::from_min_max(side.min, pos2(side.right(), bottom.top() - 12.0));
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(upper).layout(Layout::top_down(Align::Min)));
        c.set_clip_rect(upper.expand(1.0).intersect(ui.clip_rect()));
        c.add(egui::Label::new(w::text_bold(&item.name, 22.0, t.text)).truncate());
        c.add_space(8.0);
        if let Some(d) = self.details(item.app_id) {
            // Screenshots: two rows if they fit above the tags, else one.
            let tags_h = 30.0;
            let room = (upper.bottom() - c.cursor().top() - tags_h - 10.0).max(0.0);
            let mut tw = (side.width() - 8.0) / 2.0;
            let rows = if 2.0 * tw * 0.5625 + 8.0 <= room { 2 } else { 1 };
            if rows == 1 && tw * 0.5625 > room {
                tw = room / 0.5625;
            }
            for row in d.screenshots.chunks(2).take(rows) {
                c.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for s in row {
                        let (r, _) = ui.allocate_exact_size(vec2(tw, tw * 0.5625), Sense::hover());
                        w::image_or_skeleton(ui, t, r, &s.thumb, t.corner_small());
                    }
                });
            }
            c.add_space(10.0);
            // One row of genre pills: stop at the first one that doesn't fit.
            c.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for g in d.genres.iter().take(4) {
                    let need = ui.painter().layout_no_wrap(g.clone(), w::font(12.0), t.text_dim).size().x + 22.0;
                    if need > ui.available_width() {
                        break;
                    }
                    w::pill(ui, g, t.text_dim, t.raised);
                }
            });
        } else {
            let tw = side.width();
            let (r, _) = c.allocate_exact_size(vec2(tw, (tw * 0.56).min(upper.height() - 40.0).max(0.0)), Sense::hover());
            w::skeleton(&c, t, r, t.corner_small());
        }
        // Price on the right first; the label gets what's left and shortens itself.
        let mut b = ui.new_child(egui::UiBuilder::new().max_rect(bottom).layout(Layout::right_to_left(Align::Center)));
        if owned {
            b.label(w::text_semibold(t!("In library"), 14.0, t.play));
        } else if let Some((label, original, discount)) = item_price_tag(&item.price) {
            w::price_tag(&mut b, t, &label, original.as_deref(), discount);
        }
        b.add_space(10.0);
        b.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let label = if item.price.discount > 0 { t!("Special offer") } else { t!("Now available") };
            ui.add(egui::Label::new(w::text_medium(label, 13.0, t.text_dim)).truncate());
        });

        // Arrows and dots.
        for (dir, x) in [(-1i32, rect.left() - 18.0), (1, rect.right() + 18.0)] {
            let r = Rect::from_center_size(pos2(x, rect.center().y), vec2(32.0, 60.0));
            let a = ui.interact(r, egui::Id::unique(("hero-arrow", dir)), Sense::click());
            let col = if a.hovered() { t.text } else { t.text_faint };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, if dir < 0 { icons::BACK } else { icons::CARET_RIGHT }, w::font(26.0), col);
            if a.clicked() {
                self.hero = (self.hero as i32 + dir).rem_euclid(n as i32) as usize;
                self.hero_changed = now;
            }
        }
        let dots_w = n as f32 * 18.0;
        for i in 0..n {
            let c = pos2(rect.center().x - dots_w / 2.0 + i as f32 * 18.0 + 9.0, rect.bottom() + 16.0);
            let r = Rect::from_center_size(c, vec2(14.0, 14.0));
            let d = ui.interact(r, egui::Id::unique(("hero-dot", i)), Sense::click());
            let on = i == self.hero;
            ui.painter().rect_filled(Rect::from_center_size(c, vec2(if on { 18.0 } else { 8.0 }, 4.0)), CornerRadius::same(2), if on { t.accent } else { t.border });
            if d.clicked() {
                self.hero = i;
                self.hero_changed = now;
            }
        }
        ui.add_space(14.0);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
            && self.home_item_rating(item.app_id, personal) == Some(true)
        {
            self.open(View::App(item.app_id));
        }
        // Only verified members of the actually drawn carousel consume a
        // recommendation. Do not consume denied, pending, duplicate or capped
        // candidates merely because they occurred in the first group.
        shown.extend(items.iter().filter(|i| self.home_item_rating(i.app_id, personal) == Some(true))
            .map(|i| i.app_id));
        (true, projection.pending)
    }

    fn shelf(&mut self, ui: &mut Ui, t: &Theme, s: &Section, items: &[&Item],
        shown: &mut HashSet<AppId>, pending: &mut HashSet<AppId>,
    ) -> bool {
        // Final live projection precedes even the heading and pagination.
        let items = project_home_shelf(items.iter().copied(), shown, pending,
            |id| self.home_item_rating(id, true));
        if items.is_empty() { return false; }
        let card_w = 272.0;
        let gap = 16.0;
        let per = (((ui.available_width() + gap) / (card_w + gap)).floor() as usize).max(1);
        let pages = items.len().div_ceil(per);
        let page = self.shelf_page.get(&s.id).copied().unwrap_or(0).min(pages.saturating_sub(1));
        let mut see_all = false;
        ui.horizontal(|ui| {
            ui.label(w::text_bold(&s.title, 20.0, t.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(page + 1 < pages, |ui| {
                    if w::icon_button(ui, t, icons::CARET_RIGHT, t!("Next"), false, 0).clicked() {
                        self.shelf_page.insert(s.id.clone(), page + 1);
                    }
                });
                ui.add_enabled_ui(page > 0, |ui| {
                    if w::icon_button(ui, t, icons::BACK, t!("Previous"), false, 0).clicked() {
                        self.shelf_page.insert(s.id.clone(), page - 1);
                    }
                });
                ui.add_space(8.0);
                see_all = w::button(ui, t, None, t!("See all"), w::Kind::Ghost, w::Size::Sm).clicked();
            });
        });
        ui.add_space(8.0);
        let actual_w = (ui.available_width() - gap * (per as f32 - 1.0)) / per as f32;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for card in items.iter().skip(page * per).take(per) {
                let item = card.item;
                let id = item.app_id;
                match self.home_item_rating(id, true) {
                    None => {
                        if card.ready {
                            shown.remove(&id);
                            if !pending.insert(id) { continue; }
                        }
                        let h = actual_w * 215.0 / 460.0 + 64.0;
                        let (r, _) = ui.allocate_exact_size(vec2(actual_w, h), Sense::hover());
                        w::skeleton(ui, t, r, t.corner());
                    }
                    // A classification can finish after the projected shelf
                    // admitted an unknown skeleton. An explicit denial must
                    // never reach the artwork or interaction path, nor consume
                    // a later eligible copy in another group.
                    Some(false) => {
                        if card.ready { shown.remove(&id); } else { pending.remove(&id); }
                    }
                    Some(true) => {
                        if !card.ready {
                            if !shown.insert(id) { continue; }
                            pending.remove(&id);
                        }
                        let clicked = ui.push_id(("store-home-shelf-card", &s.id, id), |ui|
                            self.store_card(ui, t, item, actual_w, false)).inner.clicked();
                        if clicked && self.home_item_rating(id, true) == Some(true) {
                            self.open(View::App(id));
                        }
                    }
                }
            }
        });
        if see_all && items.iter().any(|card| self.home_item_rating(card.item.app_id, true) != Some(false)) {
            self.open(View::Section(s.id.clone()));
        }
        true
    }

    fn section(&mut self, ui: &mut Ui, t: &Theme, id: &str) {
        let Some((title, mut f)) = more::section_query(id) else {
            // Personal shelves are already full and remain locally gated.
            let section = self.personal_sections().and_then(|rows| rows.iter().find(|s| s.id == id).cloned())
                .or_else(|| self.front_data().and_then(|result| result.ok()).and_then(|front| front.1.iter().find(|s| s.id == id).cloned()));
            let Some(section) = section else {
                w::loading(ui, t, t!("Loading…"));
                return;
            };
            let items: Vec<_> = section.items.iter().filter(|i| self.safe(i.app_id) == Some(true)).collect();
            w::page_title(ui, t, &i18n::tr_dyn(&section.title), Some(&t!("{n} games", n = items.len())));
            self.grid(ui, t, &items);
            return;
        };
        f.hidden_descriptors = self.hidden.iter().copied().collect();
        f.hidden_descriptors.sort_unstable();
        let view = View::Section(id.to_owned());
        let mut page = self.section_page.get(id).copied().unwrap_or(0);
        if self.query_view.as_ref() == Some(&view) && self.query.as_ref().is_some_and(|(key, _, _)| *key != f) {
            page = 0;
            self.section_page.insert(id.to_owned(), page);
        }
        if self.query_view.as_ref() != Some(&view) || self.query.as_ref().is_none_or(|(key, p, _)| *key != f || *p != page) {
            let (api, ff) = (self.api.clone(), f.clone());
            let (start, count) = store::query::page_window(page, 48);
            let slot = self.fetch(async move {
                api.query_page(&ff, start, count).await.map(|p| Arc::new(more::PageRest::query_page(p)))
            });
            self.query = Some((f, page, slot));
            self.query_view = Some(view);
        }
        let result = self.query.as_ref().and_then(|(_, _, slot)| more::snapshot(slot));
        let title = i18n::tr_dyn(title);
        match result {
            None => { w::page_title(ui, t, &title, None); w::loading(ui, t, t!("Loading…")); }
            Some(Err(e)) => {
                w::page_title(ui, t, &title, None);
                w::empty(ui, t, icons::WARNING, t!("The store didn't load"), &e);
            }
            Some(Ok(result)) => {
                let (items, rest) = result.as_ref();
                let count = rest.total.map(|n| t!("{n} games", n = thousands(n)));
                w::page_title(ui, t, &title, count.as_deref());
                let mut safe = Vec::new();
                let mut checking = false;
                for item in items {
                    match self.safe(item.app_id) {
                        Some(true) => safe.push(item),
                        None => checking = true,
                        Some(false) => {}
                    }
                }
                if safe.is_empty() {
                    if checking { w::loading(ui, t, t!("Loading…")); }
                    else { ui.label(w::text(t!("No results on this page."), 14.0, t.text_dim)); }
                }
                self.query_grid(ui, t, &safe);
                self.section_page.insert(id.to_owned(), more::pager(ui, t, page, *rest));
            }
        }
    }

    // Keep the authoritative formatted text beside the query result until the
    // last paint step; the legacy Price/Item structs have no text fields.
    fn query_grid(&mut self, ui: &mut Ui, t: &Theme, items: &[&store::query::QueryItem]) {
        let gap = 16.0;
        let per = (((ui.available_width() + gap) / (272.0 + gap)).floor() as usize).max(1);
        let cw = (ui.available_width() - gap * (per as f32 - 1.0)) / per as f32;
        for row in items.chunks(per) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &query in row {
                    let item = query_card(query.clone());
                    let owned = self.owned.contains(&item.app_id);
                    let price = more::result_row_price(query).map(|(label, original, discount)|
                        (label, original.map(str::to_owned), discount));
                    if ui.push_id(("section-query-card", item.app_id, query.package_id),
                        |ui| self.store_card_price(ui, t, &item, cw, owned, price)).inner.clicked()
                    {
                        self.open(View::App(item.app_id));
                    }
                }
            });
            ui.add_space(gap);
        }
    }

    fn grid(&mut self, ui: &mut Ui, t: &Theme, items: &[&Item]) {
        let gap = 16.0;
        let per = (((ui.available_width() + gap) / (272.0 + gap)).floor() as usize).max(1);
        let cw = (ui.available_width() - gap * (per as f32 - 1.0)) / per as f32;
        for row in items.chunks(per) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &item in row {
                    let owned = self.owned.contains(&item.app_id);
                    if self.store_card(ui, t, item, cw, owned).clicked() {
                        self.open(View::App(item.app_id));
                    }
                }
            });
            ui.add_space(gap);
        }
    }

    // Only fetch after page() has resolved the wallet country and UI language.
    // A locale change also invalidates results while the same view stays open.
    fn ensure_search(&mut self) {
        if self.search.as_ref().is_some_and(|(key, _)| key == &self.view) {
            return;
        }
        let api = self.api.clone();
        let slot = match self.view.clone() {
            View::Creator(kind, name) => {
                self.fetch(async move { api.creator(&kind, &name).await.map(Arc::from) })
            }
            _ => return,
        };
        self.search = Some((self.view.clone(), slot));
    }

    fn current_search_items(&self) -> Option<Result<Arc<[Item]>, String>> {
        let (key, slot) = self.search.as_ref()?;
        if key != &self.view {
            return None;
        }
        match &*slot.lock().unwrap() {
            Load::Loading => None,
            Load::Ready(v) => Some(Ok(v.clone())),
            Load::Failed(e) => Some(Err(e.clone())),
        }
    }

    fn full_search_key(&mut self, ctx: &Ctx, term: &str) -> FullSearchKey {
        let tags = match self.native_search_tag_ids(ctx) {
            Some(ids) => RecommendationPreference::Known(ids),
            None if self.recommendation_preference != RecommendationPreference::Public => RecommendationPreference::Awaiting,
            None => RecommendationPreference::Public,
        };
        FullSearchKey { term: term.to_owned(), owner: ctx.state.steam_id, login: ctx.state.launch_epoch,
            connection: ctx.state.connection_attempt, connection_floor: ctx.state.connection_attempt_floor,
            locale: self.locale.clone(), wallet: ctx.state.wallet.map(|wallet| wallet.1),
            platform: self.api.selection.mask(), descriptors: self.hidden.iter().copied().collect(),
            tags, revision: ctx.state.store_preferences_revision }
    }

    /// Exact store search route only. The outer page owns B, app navigation,
    /// PIN and every other Store surface as before.
    pub(crate) fn route_native_full_search_input(ctx: &egui::Context, term: Option<&str>,
        child: Option<AppId>, owner: model::SteamId, login: u64, visit: u64, depth: usize,
        active: bool, restricted: bool, presses: &mut Vec<(crate::bigpicture::input::Press, bool)>)
    {
        use crate::bigpicture::input::Press;
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| {
            if let Some(a) = d.get_temp::<FullReturnAnchor>(full_return_key()) {
                if let Some(a) = full_return_after_route(a,term,child,owner,login,visit,depth,restricted) {
                    d.insert_temp(full_return_key(),a);
                } else {
                    d.remove::<FullReturnAnchor>(full_return_key());
                }
            }
            d.remove::<FullNativeInput>(full_native_key());
        });
        let Some(term) = term else { return; };
        let covered = presses.iter().any(|(p,_)| matches!(p, Press::Guide | Press::QuickAccess | Press::ToggleOsk | Press::Start));
        let owns = active && !restricted && !covered;
        let back = presses.iter().any(|(p,_)| *p == Press::B);
        let active = owns && !back;
        let dir = active.then(|| presses.iter().rev().find_map(|(p,_)|
            if let Press::Move(dir) = *p { Some(dir) } else { None })).flatten();
        let confirm = active && matches!(presses.as_slice(), [(Press::A, _)]);
        // Keep B with the outer stack, but drain coincident A/Move so a
        // returning/underlying page cannot inherit the result-list press.
        if owns || restricted && !covered {
            presses.retain(|(p,_)| !matches!(p, Press::Move(_) | Press::A));
        }
        ctx.data_mut(|d| d.insert_temp(full_native_key(), FullNativeInput {
            term: term.to_owned(), owner, login, visit, depth, frame, active, restricted, dir, confirm,
        }));
    }

    fn ensure_full_search<F>(&mut self, key: &FullSearchKey, native_visit: Option<u64>,
        fetch: impl FnOnce(PlatformCatalog, String, Vec<u32>) -> F)
    where F: Future<Output=store::Result<platform_filter::FullSearchPage>> + Send + 'static {
        if self.full_search.as_ref().is_some_and(|read| &read.key == key && read.native_visit == native_visit) { return; }
        let slot = self.fetch(fetch(self.api.clone(), key.term.clone(), key.descriptors.clone()));
        self.full_search_generation = self.full_search_generation.wrapping_add(1);
        self.full_search = Some(FullSearchRead { key: key.clone(), native_visit, generation: self.full_search_generation,
            slot, rated: HashSet::new(), focus: None, painted: None });
    }

    fn current_full_search_result(&self, key: &FullSearchKey, native_visit: Option<u64>) -> Option<Result<platform_filter::FullSearchPage,String>> {
        let read = self.full_search.as_ref().filter(|read| &read.key == key && read.native_visit == native_visit)?;
        if self.view != View::Search(key.term.clone()) { return None; }
        match &*read.slot.lock().unwrap() {
            Load::Loading => None, Load::Ready(page) => Some(Ok(page.clone())), Load::Failed(err) => Some(Err(err.clone())),
        }
    }

    fn project_full_search_rows(&mut self,key:&FullSearchKey,read:&mut FullSearchRead,
        mut result: platform_filter::FullSearchPage) -> (Vec<Item>,FullEmpty) {
        let mut rows=Vec::new();
        let tag_unknown = match &key.tags {
            RecommendationPreference::Known(tags) => result.page.project_account_excluded_tags(tags),
            _ => false,
        };
        let mut known_filtered = result.source_had_hits && result.page.items.is_empty() && !tag_unknown;
        let mut unknown = tag_unknown || result.platform_unknown;
        let mut rating_unknown = false;
        let mut seen = HashSet::new();
        for item in result.page.items {
            let id = item.app_id;
            if id == 0 || !seen.insert(id) { continue; }
            // At most one classification request for a missing row in
            // this read, including while the shared batch is in flight.
            let rating = if !self.hidden.is_empty() && read.rated.contains(&id)
                && !self.allowed.contains(&id) && !self.ratings.lock().unwrap().contains_key(&id) {
                None
            } else {
                let rating = self.safe(id);
                if rating.is_none() { read.rated.insert(id); }
                rating
            };
            match rating {
                Some(true) => rows.push(item),
                Some(false) => known_filtered = true,
                None => { unknown = true; rating_unknown = true; },
            }
        }
        let waiting = rating_unknown && (!self.ratings_pending.is_empty() || *self.ratings_busy.lock().unwrap());
        let filter_active = !key.descriptors.is_empty() || key.platform != 0
            || matches!(&key.tags, RecommendationPreference::Known(tags) if !tags.is_empty());
        let state = full_empty(result.source_had_hits,result.source_zero,unknown,waiting,known_filtered || filter_active);
        (rows,state)
    }

    fn full_search_results(&mut self, ui: &mut Ui, t: &Theme, ctx: &Ctx, term: &str) {
        w::page_title(ui, t, &t!("Results for “{q}”", q = term), None);
        let native = ui.ctx().data(|d| d.get_temp::<FullNativeInput>(full_native_key()))
            .filter(|n| n.frame == ui.ctx().cumulative_frame_nr());
        if native.as_ref().is_some_and(|n| n.term != term || n.owner != ctx.state.steam_id
            || n.login != ctx.state.launch_epoch) {
            self.full_search = None;
            w::loading(ui,t,t!("Searching…"));
            return;
        }
        if native.as_ref().is_some_and(|n| n.restricted) {
            self.full_search = None;
            w::empty(ui,t,icons::WARNING,t!("Restricted by Family View PIN"),"");
            return;
        }
        if !ctx.state.online() {
            self.full_search = None;
            w::empty(ui,t,icons::WARNING,t!("Search failed"),t!("Offline"));
            return;
        }
        if native.is_some() && (ctx.state.phase != client::state::Phase::LoggedIn
            || ctx.state.steam_id == 0 || ctx.state.launch_epoch == 0
            || ctx.state.store_preferences_connection().is_none()) {
            self.full_search = None;
            w::loading(ui,t,t!("Searching…"));
            return;
        }
        let key = self.full_search_key(ctx, term);
        if key.tags == RecommendationPreference::Awaiting {
            self.full_search = None;
            w::loading(ui,t,t!("Searching…"));
            return;
        }
        let native_visit = native.as_ref().map(|n| n.visit);
        self.ensure_full_search(&key, native_visit, |api,q,excluded| async move { api.full_search(&q,&excluded).await });
        let result = self.current_full_search_result(&key,native_visit);
        let mut read = self.full_search.take().expect("current scoped full search");
        let (rows,state) = match result {
            Some(Ok(result)) => self.project_full_search_rows(&key,&mut read,result),
            Some(Err(_)) => (Vec::new(),FullEmpty::Failed),
            None => (Vec::new(),FullEmpty::Loading),
        };
        let retry = state != FullEmpty::Loading || !rows.is_empty();
        let mut targets = Vec::new();
        if retry { targets.push(FullTarget::Retry); }
        targets.extend(rows.iter().map(|item| FullTarget::App(item.app_id)));
        let active = native.as_ref().is_some_and(|n| n.active && n.owner == key.owner && n.login == key.login)
            && ui.is_enabled() && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard();
        let live_pct = ui.ctx().data(|d| d.get_temp::<u8>(egui::Id::unique("aurora_decky_live_scale_pct")));
        let row_scale = native_full_row_scale(native.is_some(), live_pct);
        let geometry = (row_scale.to_bits(), ui.available_width().to_bits());
        let stable = native.as_ref().zip(read.painted.as_ref()).is_some_and(|(n,paint)|
            n.visit == paint.visit && paint.frame.checked_add(1) == Some(n.frame) && paint.geometry == geometry && paint.targets == targets);
        if !read.focus.is_some_and(|target| targets.contains(&target)) {
            read.focus = rows.first().map(|item| FullTarget::App(item.app_id)).or_else(|| targets.first().copied());
        }
        // An exact child return may survive a fresh read, but only the
        // current same-key row owns it. Missing/filtered AppID falls back
        // to a safe current target, never the previous row ordinal.
        let returning = native.as_ref().and_then(|n| ui.ctx().data(|d| d.get_temp::<FullReturnAnchor>(full_return_key()))
            .filter(|a| a.child_seen && a.depth == n.depth && a.key.term == term));
        let mut reveal = false;
        if let Some(a) = returning.as_ref().filter(|_| !targets.is_empty()) {
            if a.key == key && targets.contains(&FullTarget::App(a.app)) {
                read.focus = Some(FullTarget::App(a.app));
            } else { read.focus = retry.then_some(FullTarget::Retry); }
            reveal = true;
            ui.ctx().data_mut(|d| d.remove::<FullReturnAnchor>(full_return_key()));
        }
        if stable && active {
            if let Some(dir) = native.as_ref().and_then(|n| n.dir) {
                read.focus = full_target_after_move(&targets, read.focus, dir);
                reveal = true;
            }
        }
        let confirm = active && stable && returning.is_none() && native.as_ref().is_some_and(|n| n.confirm)
            && !ui.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released());
        let previously_visible = read.painted.as_ref().map(|p| &p.visible);
        let mut visible = HashSet::new();
        let mut picked = None;
        let mut retry_clicked = false;
        if rows.is_empty() {
            match state {
                FullEmpty::Loading => w::loading(ui,t,t!("Searching…")),
                FullEmpty::Failed => w::empty(ui,t,icons::WARNING,t!("Search failed"),t!("Try a different name.")),
                FullEmpty::Filtered => w::empty(ui,t,icons::SEARCH,t!("No results"),t!("No items match your filters.")),
                FullEmpty::Empty => w::empty(ui,t,icons::SEARCH,t!("No results"),t!("Try a different name.")),
            };
        }
        if retry {
                let r = ui.push_id(("full-search-retry",read.generation,native.as_ref().map(|n|n.visit)), |ui|
                    w::button(ui,t,Some(icons::REFRESH),t!("Try again"),w::Kind::Secondary,w::Size::Md)).inner;
                let fully_visible = ui.clip_rect().contains_rect(r.rect);
                if fully_visible { visible.insert(FullTarget::Retry); }
                if native.is_some() && read.focus == Some(FullTarget::Retry) {
                    ui.painter().rect_stroke(r.rect,t.corner(),egui::Stroke::new(2.0,t.accent),egui::StrokeKind::Inside);
                    if reveal || confirm && !fully_visible { ui.scroll_to_rect(r.rect,Some(Align::Center)); }
                }
                retry_clicked = returning.is_none() && (native.is_none() || active) && fully_visible && (r.clicked()
                    || confirm && full_confirm_target(previously_visible,FullTarget::Retry,fully_visible,read.focus == Some(FullTarget::Retry)));
        }
        for item in &rows {
            let target = FullTarget::App(item.app_id);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(),native_full_row_height(row_scale)),Sense::hover());
            let id = ui.make_persistent_id(("store-full-search",read.generation,native.as_ref().map(|n|n.visit),item.app_id));
            let resp = ui.interact(rect,id,Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let focused = native.is_some() && read.focus == Some(target);
            let fully_visible = ui.clip_rect().contains_rect(rect);
            if fully_visible { visible.insert(target); }
            self.paint_search_result_row(ui,t,item,rect,&resp);
            if focused {
                ui.painter().rect_stroke(rect,t.corner(),egui::Stroke::new(2.0,t.accent),egui::StrokeKind::Inside);
                if reveal || confirm && !fully_visible { ui.scroll_to_rect(rect,Some(Align::Center)); }
                if confirm && fully_visible && !previously_visible.is_some_and(|v| v.contains(&target)) {
                    ui.scroll_to_rect(rect,Some(Align::Center));
                }
            }
            if returning.is_none() && (native.is_none() || active) && fully_visible && (resp.clicked()
                || confirm && full_confirm_target(previously_visible,target,fully_visible,focused)) {
                picked = Some(item.app_id);
            }
            ui.add_space(8.0);
        }
        read.painted = native.as_ref().filter(|_| active).map(|n| FullPaint {
            visit:n.visit,frame:n.frame,geometry,targets,visible,
        });
        if retry_clicked {
            self.full_search = None;
            ui.ctx().request_repaint();
        } else {
            self.full_search = Some(read);
            if let Some(app) = picked {
                if let Some(n) = native.as_ref() {
                    ui.ctx().data_mut(|d| d.insert_temp(full_return_key(),FullReturnAnchor {
                        key,visit:n.visit,depth:n.depth,app,child_seen:false,
                    }));
                }
                self.open(View::App(app));
            }
        }
    }

    fn search_results(&mut self, ui: &mut Ui, t: &Theme, title: &str) {
        w::page_title(ui, t, title, None);
        self.ensure_search();
        let items = self.current_search_items();
        match items {
            None => w::loading(ui, t, t!("Searching…")),
            Some(Err(e)) => w::empty(ui, t, icons::WARNING, t!("Search failed"), &e),
            Some(Ok(v)) if v.is_empty() => w::empty(ui, t, icons::SEARCH, t!("No results"), t!("Try a different name.")),
            Some(Ok(v)) => {
                let v: Vec<_> = v.iter().filter(|i| self.safe(i.app_id) == Some(true)).collect();
                if v.is_empty() && !self.ratings_pending.is_empty() {
                    w::loading(ui, t, t!("Searching…"));
                }
                for item in &v {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 84.0), Sense::click());
                    self.paint_search_result_row(ui,t,item,rect,&resp);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.open(View::App(item.app_id));
                    }
                    ui.add_space(8.0);
                }
            }
        }
    }

    fn paint_search_result_row(&self, ui: &mut Ui, t: &Theme, item: &Item, rect: Rect, resp: &egui::Response) {
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
        ui.painter().rect_filled(rect, t.corner(), w::mix(t.surface, t.surface_hover, hover));
        let scale = rect.height() / 84.0;
        let image_w = (137.0 * scale).min(rect.width().max(0.0) * 0.36);
        let image_h = image_w * (64.0 / 137.0);
        let img = Rect::from_min_size(pos2(rect.left() + 10.0 * scale, rect.center().y - image_h * 0.5), vec2(image_w, image_h));
        w::image_or_skeleton(ui, t, img, &item.header, t.corner_small());
        let right = (rect.right() - 16.0 * scale).max(rect.left());
        let left = (img.right() + 16.0 * scale).min(right);
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom()))).layout(Layout::left_to_right(Align::Center)));
        c.set_clip_rect(ui.clip_rect().intersect(rect));
        c.vertical(|ui| {
            ui.add_space(18.0 * scale);
            ui.label(w::text_semibold(&item.name, 16.0 * scale, t.text));
            if item.windows {
                ui.label(w::text(icons::WINDOWS, 13.0 * scale, t.text_faint));
            }
        });
        c.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if self.owned.contains(&item.app_id) {
                w::pill(ui, t!("In library"), t.play, t.play.gamma_multiply(0.15));
            } else if let Some((label, original, discount)) = item_price_tag(&item.price) {
                w::price_tag(ui, t, &label, original.as_deref(), discount);
            }
        });
    }

    fn app_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId) {
        self.drawn_frame = self.frames;
        let max = 1200.0;
        let pad = pad_margin(ui, max);
        let d = match self.details_result(id) {
            Some(Ok(d)) => d,
            Some(Err(e)) => {
                egui::Frame::new().inner_margin(Margin::same(32)).show(ui, |ui| {
                    if w::button(ui, t, Some(icons::ARROW_LEFT), t!("Store"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        self.open(View::Home);
                    }
                    w::empty(ui, t, icons::WARNING, t!("This game isn't available"), &e);
                    if w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Md).clicked() {
                        self.retry_details(id);
                    }
                });
                return;
            }
            None => {
                w::loading(ui, t, t!("Loading game…"));
                return;
            }
        };

        ui.add_space(6.0);
        w::centered(ui, max, pad.min(28.0), |ui| {
            ui.horizontal(|ui| {
                if w::button(ui, t, Some(icons::ARROW_LEFT), t!("Store"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    self.open(View::Home);
                }
                if let Some(g) = d.genres.first() {
                    ui.label(w::text(icons::CARET_RIGHT, 13.0, t.text_dim));
                    if link(ui, t, g, 13.0, t.text_dim).clicked() {
                        if let Some(tag) = self.tag_by_name(g) {
                            self.open_tag(tag);
                        }
                    }
                }
            });
            ui.add_space(6.0);
            ui.label(w::text_bold(&d.name, 34.0, Color32::WHITE));
            ui.add_space(14.0);

            let (left_w, right_w, stacked) = detail_columns(ui.available_width());
            ui.with_layout(detail_row_layout(stacked), |ui| {
                ui.spacing_mut().item_spacing.x = 24.0;
                if stacked { ui.spacing_mut().item_spacing.y = 24.0; }
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    let trailers = self.browse_info(id).map(|b| b.trailers.clone()).unwrap_or_default();
                    self.media(ui, t, &d, &trailers, left_w, ctx.state.online());
                });
                ui.vertical(|ui| {
                    ui.set_width(right_w);
                    let (r, _) = ui.allocate_exact_size(vec2(right_w, right_w * 215.0 / 460.0), Sense::hover());
                    if media_rect_visible(ui, r) {
                        w::image_or_skeleton(ui, t, r, &d.header, t.corner_small());
                    }
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(w::text(&d.short_description, 14.0, t.text_dim)).wrap());
                    ui.add_space(10.0);
                    let info = self.browse_info(id);
                    egui::Grid::new("app-facts").num_columns(2).spacing(vec2(14.0, 6.0)).show(ui, |ui| {
                        if let Some(r) = info.as_ref().and_then(|i| i.reviews.clone()) {
                            ui.label(w::caption_text(&t, t!("REVIEWS")));
                            ui.horizontal(|ui| {
                                ui.label(w::text_semibold(i18n::tr_dyn(&r.label), 13.5, review_color(t, r.score)));
                                ui.label(w::text(t!("({percent}% of {count})", percent = r.percent_positive, count = thousands(r.count)), 12.5, t.text_faint));
                            });
                            ui.end_row();
                        } else if let Some(r) = d.recommendations {
                            fact(ui, t, t!("REVIEWS"), &format!("{} {}", icons::THUMBS_UP, thousands(r)));
                        }
                        if let Some(m) = d.metacritic {
                            ui.label(w::caption_text(&t, t!("METACRITIC")));
                            let col = if m >= 75 { Color32::from_rgb(0x66, 0xCC, 0x33) } else if m >= 50 { t.away } else { t.danger };
                            w::pill(ui, &m.to_string(), Color32::BLACK, col);
                            ui.end_row();
                        }
                        if let Some(n) = self.current_players(id) {
                            ui.label(w::caption_text(&t, t!("PLAYING NOW")));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let (dot, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                                ui.painter().circle_filled(dot.center(), 4.0, t.play);
                                ui.label(w::text_semibold(thousands(n as u64), 13.5, t.text));
                            })
                            .response
                            .on_hover_text(t!("People playing on Steam right now. Updates every minute."));
                            ui.end_row();
                        }
                        fact(ui, t, t!("Release"), &d.release_date);
                        for (label, kind, names) in [(t!("Developer"), "developer", &d.developers), (t!("Publisher"), "publisher", &d.publishers)] {
                            if names.is_empty() {
                                continue;
                            }
                            ui.label(w::caption_text(t, label));
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                for (i, name) in names.iter().enumerate() {
                                    if i > 0 {
                                        ui.label(w::text(", ", 13.0, t.text_dim));
                                    }
                                    if link(ui, t, name, 13.0, t.accent).on_hover_text(t!("All games by {name}", name = name)).clicked() {
                                        self.open_creator(kind, name);
                                    }
                                }
                            });
                            ui.end_row();
                        }
                    });
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        // Popular tags (or the genres before tags load); each opens Browse with it.
                        let tags: Vec<(Option<u32>, String)> = info.as_ref().map(|i| i.tags.iter().take(8).filter_map(|id| Some((Some(*id), self.tag_name(*id)?))).collect()).unwrap_or_default();
                        let list: Vec<(Option<u32>, String)> = if tags.is_empty() { d.genres.iter().map(|g| (None, g.clone())).collect() } else { tags };
                        for (id, name) in &list {
                            if tag_chip(ui, t, name).clicked() {
                                if let Some(tag) = id.or_else(|| self.tag_by_name(name)) {
                                    self.open_tag(tag);
                                }
                            }
                        }
                    });
                });
            });
            ui.add_space(28.0);

            // Purchase box.
            let offer = self.detail_current_offer(ctx, &d);
            let free = matches!(offer, DetailOffer::Free | DetailOffer::FreeTrial);
            let free_claim = if free { self.free_claim(ctx, id) } else { FreeClaim::Unknown };
            let owned = if free { free_claim == FreeClaim::Owned } else { desktop_detail_owned(ctx, id) };
            let cart_package = self.detail_cart_package(ctx, id, &d);
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let title = match offer {
                    DetailOffer::Paid if !owned && cart_package.is_some() => t!("Buy {name}", name = d.name).to_string(),
                    DetailOffer::Free if !owned => t!("Play {name}", name = d.name).to_string(),
                    _ => d.name.clone(),
                };
                let title_width = ui.painter().layout_no_wrap(title.to_string(), w::font_bold(18.0), t.text).size().x;
                let action_stack = stacked || ui.available_width() < 680.0
                    || title_width > ui.available_width() * 0.5;
                let row = if action_stack { Layout::top_down(Align::Min) }
                    else { Layout::left_to_right(Align::Center) };
                ui.with_layout(row, |ui| {
                    ui.vertical(|ui| {
                        ui.add(egui::Label::new(w::text_bold(title, 18.0, t.text)).wrap());
                        let (win, mac, lin) = d.platforms;
                        let mut plats = String::new();
                        for (on, i) in [(win, icons::WINDOWS), (mac, icons::APPLE), (lin, icons::LINUX)] {
                            if on {
                                plats.push_str(i);
                                plats.push_str("  ");
                            }
                        }
                        ui.label(w::text(plats, 15.0, t.text_dim));
                    });
                    let actions = if action_stack { Layout::top_down(Align::Min) }
                        else { Layout::right_to_left(Align::Center) };
                    ui.with_layout(actions, |ui| {
                        if owned {
                            if w::button(ui, t, Some(icons::BOOKS), t!("In your library"), w::Kind::Play, w::Size::Lg).clicked() {
                                ctx.navigate("library", Some(id.to_string()));
                            }
                            // Preserve the owned route independently of store sale
                            // evidence. Gift controls still require the exact package.
                            if let Some((pkg, amount, currency)) = &cart_package {
                                ui.add_space(8.0);
                                let price = Some((store::Price::format(*amount, currency), None, 0));
                                self.purchase_actions(ui, t, ctx, id, Some(*pkg), &d.name, price.clone(), true);
                                if let Some((label, _, _)) = &price {
                                    w::price_tag(ui, t, label, None, 0);
                                }
                            }
                        } else if free {
                            let label = match free_claim {
                                FreeClaim::Ready => t!("Add to library"),
                                FreeClaim::Waiting => t!("Waiting for confirmation"),
                                _ => t!("License not confirmed"),
                            };
                            let generation = self.detail_action_generation(id);
                            let r = ui.push_id(("store-detail-free", id, generation, offer), |ui| {
                                ui.add_enabled_ui(generation.is_some() && free_claim == FreeClaim::Ready, |ui|
                                    w::button(ui, t, Some(icons::PLUS), label, w::Kind::Play, w::Size::Lg)).inner
                            }).inner;
                            if r.clicked() && self.view == View::App(id)
                                && !more::purchase_review_interrupted(ui)
                            {
                                self.claim_free(ctx, id);
                            }
                            ui.add_space(8.0);
                            if offer == DetailOffer::FreeTrial {
                                ui.label(w::text_semibold(detail_demo_label(), 15.0, t.text));
                            }
                            ui.label(w::text_semibold(t!("Free"), 15.0, t.text));
                        } else if offer == DetailOffer::ComingSoon {
                            w::pill(ui, t!("Coming soon"), t.text, t.raised);
                            ui.add_space(8.0);
                            self.purchase_actions(ui, t, ctx, id, None, &d.name, None, false);
                        } else if let Some((pkg, amount, currency)) = &cart_package {
                            let label = store::Price::format(*amount, currency);
                            self.purchase_actions(ui, t, ctx, id, Some(*pkg), &d.name, Some((label.clone(), None, 0)), false);
                            ui.add_space(8.0);
                            w::price_tag(ui, t, &label, None, 0);
                            if let Some((_, cents)) = detail_paid_terms(&d) { self.log_price(id, cents); }
                        } else {
                            if offer == DetailOffer::TrialWithoutLicenseOffer {
                                ui.label(w::text_semibold(detail_demo_label(), 15.0, t.text));
                            }
                            // No payload evidence for a purchasable local package.
                            // Do not diagnose a region lock from silence alone.
                            ui.label(w::text_semibold(t!("Unavailable"), 15.0, t.text_dim));
                            self.purchase_actions(ui, t, ctx, id, None, &d.name, None, false);
                        }
                    });
                });
            });
            ui.add_space(12.0);
            self.reviews_card(ui, t, id, &d.name, owned);
            ui.add_space(28.0);

            ui.with_layout(detail_row_layout(stacked), |ui| {
                ui.spacing_mut().item_spacing.x = 24.0;
                if stacked { ui.spacing_mut().item_spacing.y = 24.0; }
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    if !d.is_free {
                        self.price_history(ui, t, id);
                    }
                    w::section(ui, t, t!("About this game"), None);
                    blocks(ui, t, &d.about, left_w);
                    ui.add_space(24.0);
                    w::section(ui, t, t!("System requirements"), None);
                    ui.columns(2, |cols| {
                        cols[0].label(w::text_semibold(t!("Minimum"), 14.0, t.text_dim));
                        blocks(&mut cols[0], t, &d.requirements_min, left_w / 2.0);
                        cols[1].label(w::text_semibold(t!("Recommended"), 14.0, t.text_dim));
                        blocks(&mut cols[1], t, &d.requirements_rec, left_w / 2.0);
                    });
                });
                ui.vertical(|ui| {
                    ui.set_width(right_w);
                    self.relevance(ui, t, ctx, id, &d);
                    ui.add_space(12.0);
                    if !d.categories.is_empty() {
                        w::card(t).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(w::text_semibold(t!("Features"), 14.0, t.text));
                            ui.add_space(4.0);
                            for c in &d.categories {
                                ui.horizontal(|ui| {
                                    ui.label(w::text(feature_icon(c), 15.0, t.accent));
                                    ui.label(w::text(c, 13.5, t.text_dim));
                                });
                            }
                        });
                        ui.add_space(12.0);
                    }
                    w::card(t).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(w::text_semibold(t!("Languages"), 14.0, t.text));
                        ui.add(egui::Label::new(w::text(d.languages.replace("*languages with full audio support", ""), 12.5, t.text_dim)).wrap());
                        if let Some(site) = &d.website {
                            ui.add_space(8.0);
                            if ui.link(w::text(format!("{}  {}", icons::GLOBE, t!("Official website")), 13.0, t.accent)).clicked() {
                                crate::links::open_page(ui.ctx(), site);
                            }
                        }
                    });
                });
            });
        });
    }

    fn media(&mut self, ui: &mut Ui, t: &Theme, d: &Details, trailers: &[store::browse::Trailer], width: f32, online: bool) {
        // Trailers come first in the strip, like on Steam. `self.shot` counts
        // trailers first, then screenshots.
        let n_tr = trailers.len();
        let total = n_tr + d.screenshots.len();
        let sizing_pass = !ui.is_visible() || ui.ctx().will_discard();
        if total == 0 {
            if !sizing_pass {
                self.stop_trailer();
            }
            let (r, _) = ui.allocate_exact_size(vec2(width, width * 0.5625), Sense::hover());
            if !sizing_pass && media_rect_visible(ui, r) {
                w::image_or_skeleton(ui, t, r, &d.header, t.corner());
            }
            return;
        }
        self.shot %= total;
        let (main, resp) = ui.allocate_exact_size(vec2(width, width * 0.5625), Sense::click());
        let main_visible = !sizing_pass && media_rect_visible(ui, main);
        if !sizing_pass {
            if self.shot >= n_tr || !online {
                // Leaving the trailers or going offline stops playback cleanly.
                self.stop_trailer();
            }
            if self.shot < n_tr {
                let tr = &trailers[self.shot];
                let source = if online {
                    tr.hls.clone().map(video::Source::Hls).or_else(|| tr.micro_mp4.clone().map(video::Source::Mp4))
                } else {
                    None
                };
                if let Some(src) = source {
                    let keep_fullscreen = self.trailer.as_ref().is_some_and(|(_, p)| p.fullscreen);
                    if main_visible || keep_fullscreen {
                        if self.trailer.as_ref().is_none_or(|(url, _)| url != src.url()) {
                            // A picked trailer plays right away (muted until the user
                            // turns sound on once), like Steam; full screen carries over.
                            let url = src.url().to_string();
                            let mut p = video::Player::new(&self.rt, ui.ctx(), src, video::widget::options(ui.ctx()));
                            p.fullscreen = keep_fullscreen;
                            self.trailer = Some((url, p));
                        }
                        let (_, p) = self.trailer.as_mut().expect("just set");
                        let ended = video::widget::show(ui, t, main, p, &tr.thumbnail, &tr.name).ended;
                        let still_owned = main_visible || p.fullscreen;
                        if ended {
                            // Like Steam: on to the next trailer or screenshot.
                            self.step_shot(1, total);
                        }
                        if still_owned && (!ended || self.shot < n_tr) {
                            self.drawn_frame = self.frames;
                            self.trailer_drawn = true;
                        } else {
                            self.stop_trailer();
                        }
                    } else {
                        self.stop_trailer();
                    }
                } else {
                    self.stop_trailer();
                    if main_visible {
                        w::image_or_skeleton(ui, t, main, &tr.thumbnail, t.corner());
                        ui.painter().text(main.left_bottom() + vec2(16.0, -16.0), Align2::LEFT_BOTTOM, &tr.name, w::font_semibold(15.0), Color32::WHITE);
                    }
                }
            } else if main_visible {
                let s = &d.screenshots[self.shot - n_tr];
                if !w::paint_cover(ui, main, &s.full, t.corner()) {
                    w::image_or_skeleton(ui, t, main, &s.thumb, t.corner());
                }
            }
            // Previous / next on the sides while the pointer is over it, like Steam.
            if main_visible && total > 1 && ui.rect_contains_pointer(main) {
                for (dir, icon, x) in [(-1i32, icons::CARET_LEFT, main.left() + 30.0), (1, icons::CARET_RIGHT, main.right() - 30.0)] {
                    let r = Rect::from_center_size(pos2(x, main.center().y), vec2(44.0, 64.0));
                    let b = ui.interact(r, ui.scope_id().with(("media-arrow", dir)), Sense::click());
                    ui.painter().rect_filled(r, CornerRadius::same(6), Color32::from_black_alpha(if b.hovered() { 200 } else { 130 }));
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, w::font(24.0), Color32::WHITE);
                    if b.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.step_shot(dir, total);
                    }
                }
            } else if main_visible && resp.clicked() && self.shot >= n_tr {
                self.step_shot(1, total);
            }
        }
        ui.add_space(8.0);
        self.strip(ui, t, d, trailers, width);
    }

    /// Move the highlight by one, wrapping around.
    fn step_shot(&mut self, dir: i32, total: usize) {
        self.shot = (self.shot as i32 + dir).rem_euclid(total as i32) as usize;
    }

    /// The thumbnail strip: arrows at both ends, and the picked thumbnail
    /// scrolls to the middle, like Steam's.
    fn strip(&mut self, ui: &mut Ui, t: &Theme, d: &Details, trailers: &[store::browse::Trailer], width: f32) {
        let n_tr = trailers.len();
        let total = n_tr + d.screenshots.len();
        let arrow_w = 28.0;
        let sizing_pass = !ui.is_visible() || ui.ctx().will_discard();
        let shot = self.shot;
        let center_now = self.shot_centered != Some(shot);
        let mut centered = false;
        let mut pick = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let arrow = |ui: &mut Ui, icon: &str| -> bool {
                let (r, b) = ui.allocate_exact_size(vec2(arrow_w, STRIP_THUMB_H), Sense::click());
                if sizing_pass || !media_rect_visible(ui, r) {
                    return false;
                }
                let hover = ui.ctx().animate_bool_with_time(b.id, b.hovered(), 0.1);
                ui.painter().rect_filled(r, t.corner_small(), w::mix(t.raised, t.surface_hover, hover));
                ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, w::font(18.0), w::mix(t.text_dim, t.text, hover));
                b.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
            };
            if arrow(ui, icons::CARET_LEFT) && total > 0 {
                pick = Some((shot + total - 1) % total);
            }
            let inner = (width - 2.0 * (arrow_w + 6.0)).max(100.0);
            ui.allocate_ui(vec2(inner, 80.0), |ui| {
                let strip_clip = Rect::from_min_size(ui.cursor().min, vec2(inner, 80.0)).intersect(ui.clip_rect());
                let strip_visible = !sizing_pass && ui.is_visible() && strip_clip.is_positive();
                let target_x = (center_now && strip_visible && total > 0)
                    .then(|| strip_center_offset(shot, total, inner));
                let mut scroll = egui::ScrollArea::horizontal()
                    .id_salt("shots")
                    .max_width(inner)
                    .auto_shrink([false, true])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
                if let Some(x) = target_x {
                    scroll = scroll.horizontal_scroll_offset(x);
                }
                let out = scroll.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = STRIP_GAP;
                        for i in 0..total {
                            let (_, r) = ui.allocate_space(vec2(STRIP_THUMB_W, STRIP_THUMB_H));
                            if sizing_pass || !media_rect_visible(ui, r) || !r.intersect(strip_clip).is_positive() {
                                continue;
                            }
                            let resp = ui.interact(r, ui.scope_id().with(("shot-thumb", i)), Sense::click());
                            if i < n_tr {
                                let tr = &trailers[i];
                                w::image_or_skeleton(ui, t, r, &tr.thumbnail, t.corner_small());
                                ui.painter().circle_filled(r.center(), 14.0, Color32::from_black_alpha(150));
                                ui.painter().text(r.center() + vec2(1.5, 0.0), Align2::CENTER_CENTER, icons::PLAY, w::font(14.0), Color32::WHITE);
                            } else {
                                w::image_or_skeleton(ui, t, r, &d.screenshots[i - n_tr].thumb, t.corner_small());
                            }
                            if i == shot {
                                ui.painter().rect_stroke(r, t.corner_small(), Stroke::new(2.0, Color32::WHITE), egui::StrokeKind::Inside);
                            } else if !resp.hovered() {
                                ui.painter().rect_filled(r, t.corner_small(), Color32::from_black_alpha(90));
                            }
                            let resp = if i < n_tr { resp.on_hover_text(&trailers[i].name) } else { resp };
                            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                pick = Some(i);
                            }
                        }
                    });
                });
                if let Some(x) = target_x {
                    let actual_max = (out.content_size.x - out.inner_rect.width()).max(0.0);
                    let expected = x.clamp(0.0, actual_max);
                    if (out.state.clamped_offset().x - expected).abs() <= 1.0 {
                        centered = true;
                    } else {
                        ui.ctx().request_repaint();
                    }
                }
            });
            if arrow(ui, icons::CARET_RIGHT) && total > 0 {
                pick = Some((shot + 1) % total);
            }
        });
        if centered && !sizing_pass {
            self.shot_centered = Some(self.shot);
        }
        if let Some(i) = pick {
            self.shot = i;
            self.shot_centered = None;
            ui.ctx().request_repaint();
        }
    }
}

const STRIP_THUMB_W: f32 = 128.0;
const STRIP_THUMB_H: f32 = 72.0;
const STRIP_GAP: f32 = 8.0;

fn media_rect_visible(ui: &Ui, rect: Rect) -> bool {
    ui.is_visible()
        && rect.is_positive()
        && ui.is_rect_visible(rect)
        && rect.intersect(ui.clip_rect()).is_positive()
}

fn strip_center_offset(shot: usize, total: usize, viewport_w: f32) -> f32 {
    if total == 0 || !viewport_w.is_finite() || viewport_w <= 0.0 {
        return 0.0;
    }
    let shot = shot.min(total - 1);
    let stride = STRIP_THUMB_W + STRIP_GAP;
    let content_w = total as f32 * STRIP_THUMB_W + total.saturating_sub(1) as f32 * STRIP_GAP;
    let max_offset = (content_w - viewport_w).max(0.0);
    let item_center = shot as f32 * stride + STRIP_THUMB_W * 0.5;
    (item_center - viewport_w * 0.5).clamp(0.0, max_offset)
}

/// Text that underlines on hover, like Steam's store links.
fn link(ui: &mut Ui, t: &Theme, text: &str, size: f32, color: Color32) -> egui::Response {
    let r = ui.add(egui::Label::new(w::text(text, size, color)).sense(Sense::click()).selectable(false));
    if r.hovered() {
        ui.painter().hline(r.rect.x_range(), r.rect.bottom() - 1.0, Stroke::new(1.0, t.text));
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A tag on a game page: a pill you can click.
fn tag_chip(ui: &mut Ui, t: &Theme, name: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(name.to_string(), w::font(12.5), t.text_dim);
    let (r, resp) = ui.allocate_exact_size(galley.size() + vec2(20.0, 10.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect_filled(r, CornerRadius::same(4), w::mix(t.raised, t.accent.gamma_multiply(0.35), hover));
    let color = w::mix(t.text_dim, t.text, hover);
    ui.painter().galley(r.center() - galley.size() / 2.0, galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn fact(ui: &mut Ui, t: &Theme, label: &str, value: &str) {
    ui.label(w::caption_text(t, label));
    ui.add(egui::Label::new(w::text(value, 13.0, t.text)).truncate());
    ui.end_row();
}

pub(crate) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Store {
    /// Store game card with hover microtrailer playback, keeping `"In library"`
    /// painted above any playing preview clip.
    pub(super) fn store_card(&mut self, ui: &mut Ui, t: &Theme, item: &Item, width: f32, owned: bool) -> egui::Response {
        self.store_card_price(ui, t, item, width, owned, item_price_tag(&item.price))
    }

    fn store_card_price(&mut self, ui: &mut Ui, t: &Theme, item: &Item, width: f32, owned: bool,
        price: Option<(String, Option<String>, u8)>) -> egui::Response
    {
        let (r, img) = card_with_price(ui, t, item, width, owned, price);
        if self.online {
            self.micro(ui, item.app_id, r.id, img, CornerRadius { nw: t.radius, ne: t.radius, sw: 0, se: 0 }, r.hovered());
        } else {
            self.micro = Default::default();
        }
        if owned && ui.is_rect_visible(img) {
            in_library_badge(ui, t, img);
        }
        r
    }
}

/// One store card: header art, name, price. Returns the card response and art rect.
fn card_with_price(ui: &mut Ui, t: &Theme, item: &Item, width: f32, owned: bool,
    price: Option<(String, Option<String>, u8)>) -> (egui::Response, Rect)
{
    let h = width * 215.0 / 460.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, h + 64.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return (resp, Rect::from_min_size(rect.min, vec2(width, h)));
    }
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.15);
    let lift = rect.translate(vec2(0.0, -3.0 * hover));
    let p = ui.painter();
    if hover > 0.0 {
        p.rect_filled(lift.translate(vec2(0.0, 10.0)), t.corner(), Color32::from_black_alpha((80.0 * hover) as u8));
    }
    p.rect_filled(lift, t.corner(), w::mix(t.surface, t.surface_hover, hover));
    let img = Rect::from_min_size(lift.min, vec2(width, h));
    w::image_or_skeleton(ui, t, img, &item.header, CornerRadius { nw: t.radius, ne: t.radius, sw: 0, se: 0 });
    let body = Rect::from_min_max(pos2(lift.left() + 12.0, img.bottom() + 8.0), lift.max - vec2(12.0, 8.0));
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(Layout::top_down(Align::Min)));
    c.spacing_mut().item_spacing.y = 2.0;
    c.add(egui::Label::new(w::text_medium(&item.name, 14.0, t.text)).truncate());
    c.with_layout(Layout::right_to_left(Align::Center), |ui| {
        // Like Steam: games you own say so instead of showing a price.
        if owned {
            ui.label(w::text_semibold(t!("In library"), 13.0, t.play));
        } else if let Some((label, original, discount)) = price {
            w::price_tag(ui, t, &label, original.as_deref(), discount);
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if item.windows {
                ui.label(w::text(icons::WINDOWS, 13.0, t.text_faint));
            }
        });
    });
    (resp.on_hover_cursor(egui::CursorIcon::PointingHand), img)
}

/// "In library" ribbon on a store picture's top-left corner, like Steam's.
fn in_library_badge(ui: &Ui, t: &Theme, img: Rect) {
    let text = format!("{}  {}", icons::CHECK, t!("In library"));
    let galley = ui.painter().layout_no_wrap(text, w::font_semibold(11.5), Color32::WHITE);
    let r = Rect::from_min_size(img.min + vec2(8.0, 8.0), galley.size() + vec2(14.0, 8.0));
    ui.painter().rect_filled(r, CornerRadius::same(4), t.play.gamma_multiply(0.92));
    ui.painter().galley(r.min + vec2(7.0, 4.0), galley, Color32::WHITE);
}

/// A measured character range in a native article galley, with the original
/// explicitly supplied target (never the painted caption).
pub(crate) struct ArticleLinkSpan {
    pub start: usize,
    pub end: usize,
    pub target: store::html::ArticleLink,
}

pub(crate) fn article_link_job(
    kind: store::html::ArticleTextKind, runs: &[store::html::ArticleRun],
    width: f32, size: f32, heading_size: f32, color: Color32, accent: Color32,
) -> (LayoutJob, Vec<ArticleLinkSpan>) {
    use store::html::ArticleTextKind;
    let mut job = LayoutJob::default();
    job.wrap.max_width = width.max(1.0);
    job.wrap.max_rows = usize::MAX;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = None;
    let font = |bold| {
        if kind == ArticleTextKind::Heading { w::font_bold(heading_size) }
        else if bold { w::font_semibold(size) } else { w::font(size) }
    };
    let mut cursor = 0usize;
    let mut spans = Vec::new();
    if kind == ArticleTextKind::Bullet {
        job.append("•  ", 0.0, TextFormat { font_id: font(false), color, ..Default::default() });
        cursor += 3;
    }
    let mut first = true;
    for run in runs {
        if run.text.is_empty() { continue; }
        if !first {
            job.append(" ", 0.0, TextFormat { font_id: font(false), color, ..Default::default() });
            cursor += 1;
        }
        first = false;
        let start = cursor;
        cursor += run.text.chars().count();
        let target = run.link.as_ref().filter(|target| article_review_url(target).is_some());
        let ink = if target.is_some() { accent } else { color };
        job.append(&run.text, 0.0, TextFormat {
            font_id: font(run.bold), color: ink,
            underline: if target.is_some() { egui::Stroke::new(1.0, accent) } else { egui::Stroke::NONE },
            ..Default::default()
        });
        if let Some(target) = target {
            spans.push(ArticleLinkSpan { start, end: cursor, target: target.clone() });
        }
    }
    (job, spans)
}

/// Construct only actual line rectangles covered by this explicit span. A
/// wrapped link never receives the whole paragraph's clickable bounding box.
pub(crate) fn article_link_rects(
    galley: &egui::Galley, at: egui::Pos2, span: &ArticleLinkSpan,
) -> Vec<Rect> {
    if span.start >= span.end { return Vec::new(); }
    let start = galley.pos_from_cursor(egui::text::CCursor::new(span.start));
    let end = galley.pos_from_cursor(egui::text::CCursor::new(span.end));
    let row_for = |cursor: Rect| galley.rows.iter().position(|line| {
        let r = line.rect();
        r.top() <= cursor.center().y && cursor.center().y <= r.bottom()
    });
    let (Some(first), Some(last)) = (row_for(start), row_for(end)) else { return Vec::new(); };
    galley.rows.iter().enumerate().filter_map(|(index, line)| {
        if index < first || index > last { return None; }
        let r = line.rect();
        let left = if index == first { start.left().max(r.left()) } else { r.left() };
        let right = if index == last { end.left().min(r.right()) } else { r.right() };
        (right > left && r.height() > 0.0).then(|| {
            Rect::from_min_max(egui::pos2(left, r.top()), egui::pos2(right, r.bottom())).translate(at.to_vec2())
        })
    }).collect()
}

/// The article follows the same explicit browser-confirmation and exact URL
/// validation policy as received chat links. No HTTP request is issued here.
pub(crate) fn article_review_url(target: &store::html::ArticleLink) -> Option<String> {
    let raw = target.as_str();
    ui::steam_text::validate_chat_url(raw).filter(|safe| safe == raw)
}

#[derive(Clone, Copy)]
struct ArticleReviewFrame {
    frame: u64,
    rect: Rect,
    opened: Option<u64>,
}

struct ArticleReviewAdvance {
    id: egui::Id,
    command: Option<egui::SetOpenCommand>,
    confirmed: bool,
}

/// Egui 0.37's real pointer-click response reads Context::input. Observe
/// every Context-dependent value *before* the non-reentrant data_mut lock.
/// Use the same one sample to advance the review and toggle its popup.
fn article_review_advance(response: &egui::Response) -> ArticleReviewAdvance {
    let clicked = response.clicked();
    let frame = response.ctx.cumulative_frame_nr();
    let rect = response.interact_rect;
    let id = response.id.with("review-frame");
    let (opened, invalidated) = response.ctx.data_mut(|data| {
        let previous = data.get_temp::<ArticleReviewFrame>(id);
        let prior = previous.filter(|previous| {
            previous.rect == rect
                && (previous.frame == frame || previous.frame.checked_add(1) == Some(frame))
        });
        let opened = if clicked { Some(frame) } else { prior.and_then(|previous| previous.opened) };
        let invalidated = prior.is_none() && previous.is_some_and(|previous| previous.opened.is_some());
        data.insert_temp(id, ArticleReviewFrame { frame, rect, opened });
        (opened, invalidated)
    });
    // A reflow/hidden interval cannot move an earlier confirmation onto the
    // re-laid-out link. A real activation still opens a brand-new review
    // (or toggles the existing popup closed), never confirms this frame.
    let command = if clicked {
        Some(egui::SetOpenCommand::Toggle)
    } else if invalidated {
        Some(egui::SetOpenCommand::Bool(false))
    } else {
        None
    };
    ArticleReviewAdvance {
        id, command, confirmed: opened.is_some_and(|opened| opened < frame),
    }
}

fn linked_article_desktop(
    ui: &mut Ui, t: &Theme, kind: store::html::ArticleTextKind,
    runs: &[store::html::ArticleRun], width: f32, ordinal: usize,
) {
    if kind == store::html::ArticleTextKind::Heading { ui.add_space(12.0); }
    let (job, spans) = article_link_job(kind, runs, width, 14.0, 13.5, t.text_dim, t.accent);
    let galley = ui.painter().layout_job(job);
    let (r, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(r.min, galley.clone(), t.text_dim);
    let clip = ui.clip_rect();
    for (index, span) in spans.iter().enumerate() {
        let Some(url) = article_review_url(&span.target) else { continue; };
        for (line, rect) in article_link_rects(&galley, r.min, span).into_iter().enumerate() {
            if !ui.is_enabled() || !ui.is_visible() || !clip.contains_rect(rect)
                || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
            { continue; }
            let id = ui.id().with(("article-link", ordinal, index, line, &galley.job.text, &span.target));
            let response = ui.interact(rect, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let review = article_review_advance(&response);
            let review_id = review.id;
            let confirmed_frame = review.confirmed;
            // The initial link activation only opens review. The popup shows
            // the literal target; a second explicit action may copy/open it.
            egui::Popup::from_response(&response)
                .open_memory(review.command)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .width(360.0)
                .show(|ui| {
                    ui.label(w::text_semibold(t!("Open in browser"), 14.0, t.text));
                    ui.add(egui::Label::new(w::text(&url, 13.5, t.text_dim)).wrap());
                    if ui.add_enabled(confirmed_frame, egui::Button::new(t!("Copy link"))).clicked() {
                        ui.ctx().copy_text(url.clone());
                        ui.ctx().data_mut(|data| data.remove::<ArticleReviewFrame>(review_id));
                        ui.close();
                    }
                    let blocked = crate::links::external_browser_blocked_in_session();
                    if blocked { ui.label(t!("Not available in Aurora")); }
                    if ui.add_enabled(confirmed_frame && !blocked, egui::Button::new(t!("Open in browser"))).clicked()
                        && !crate::links::external_browser_blocked_in_session()
                        && let Some(current) = article_review_url(&span.target)
                    {
                        crate::links::open_http(&current);
                        ui.ctx().data_mut(|data| data.remove::<ArticleReviewFrame>(review_id));
                        ui.close();
                    }
                    if ui.button(t!("Cancel")).clicked() {
                        ui.ctx().data_mut(|data| data.remove::<ArticleReviewFrame>(review_id));
                        ui.close();
                    }
                });
        }
    }
    ui.add_space(4.0);
}

#[test]
fn w41_linked_article_keeps_unicode_ranges_and_wraps_without_caption_url_inference() {
    use store::html::{ArticleLink, ArticleRun, ArticleTextKind};
    let long = "中文章节".repeat(65);
    let target = ArticleLink::from_explicit("https://example.invalid/article").unwrap();
    let runs = [
        ArticleRun { text: "前文".into(), bold: false, link: None },
        ArticleRun { text: long.clone(), bold: true, link: Some(target.clone()) },
        ArticleRun { text: "后文 https://example.invalid/no-target".into(), bold: false, link: None },
    ];
    for scale in [1.0_f32, 1.25, 1.42, 1.5] {
        let (job, spans) = article_link_job(ArticleTextKind::Bullet, &runs, 95.0 * scale,
            21.0 * scale, 27.0 * scale, Color32::WHITE, Color32::LIGHT_BLUE);
        assert_eq!(job.text, format!("•  前文 {long} 后文 https://example.invalid/no-target"));
        assert_eq!(spans.len(), 1);
        let span = &spans[0];
        assert_eq!(span.target, target);
        assert_eq!(job.text.chars().skip(span.start).take(span.end - span.start).collect::<String>(), long);
        assert!(job.wrap.break_anywhere && job.wrap.max_rows == usize::MAX && job.wrap.overflow_character.is_none());
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("fixture")));
            let galley = p.layout_job(job.clone());
            let rects = article_link_rects(&galley, egui::Pos2::ZERO, span);
            assert!(rects.len() > 1);
            assert!(rects.iter().all(|r| r.is_positive() && r.right() <= galley.size().x + 1.0));
        });
        textures.finish(&mut out);
    }
}

#[test]
fn w52_native_article_real_click_review_requires_later_frame_and_reflow_retires_it() {
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput};
    let ctx = egui::Context::default();
    ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(900., 600.));
    let original = Rect::from_min_size(pos2(60., 70.), vec2(180., 28.));
    let reflowed = original.translate(vec2(0., 84.));
    let id = egui::Id::new("w52-article-link-real-pointer");
    let mut time = 0.;
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut frame = |rect: Option<Rect>, events: Vec<Event>| {
        time += 0.02;
        let mut observed = (false, false, None);
        let mut output = ctx.run_ui(RawInput {
            screen_rect: Some(screen), time: Some(time), events, ..Default::default()
        }, |ui| {
            let Some(rect) = rect else { return; };
            let response = ui.interact(rect, id, Sense::click());
            // This must be an actual pointer release recognized by egui,
            // not a synthetic boolean that skips Response::clicked_by.
            let real_click = response.clicked_by(PointerButton::Primary);
            let review = article_review_advance(&response);
            observed.0 = real_click;
            observed.1 = review.confirmed;
            egui::Popup::from_response(&response)
                .open_memory(review.command)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .width(360.)
                .show(|ui| {
                    // No clipboard, browser, URL, transaction or effect.
                    let button = ui.add_enabled(review.confirmed, egui::Button::new("Confirm fixture"));
                    observed.2 = Some(button.enabled());
                    assert!(!button.clicked(), "article activation must not confirm a popup");
                });
        });
        textures.finish(&mut output);
        observed
    };
    let pointer = |at, pressed| Event::PointerButton {
        pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
    };

    // Register the link on an earlier frame and use genuine press/release.
    assert_eq!(frame(Some(original), vec![]), (false, false, None));
    frame(Some(original), vec![Event::PointerMoved(original.center())]);
    assert_eq!(frame(Some(original), vec![pointer(original.center(), true)]), (false, false, None));
    assert_eq!(frame(Some(original), vec![pointer(original.center(), false)]),
        (true, false, Some(false)), "the real release opens a disabled first-frame review");
    assert_eq!(frame(Some(original), vec![]), (false, true, Some(true)));

    // The same ID can move after a wrapped line/reflow. It must not borrow
    // the old enabled review or allow a release from the prior geometry to
    // confirm the new one.
    assert_eq!(frame(Some(reflowed), vec![]), (false, false, None));
    frame(Some(reflowed), vec![Event::PointerMoved(reflowed.center())]);
    assert_eq!(frame(Some(reflowed), vec![pointer(reflowed.center(), true)]),
        (false, false, None));
    assert_eq!(frame(Some(reflowed), vec![pointer(reflowed.center(), false)]),
        (true, false, Some(false)), "reflow requires a new independent review");
    assert_eq!(frame(Some(reflowed), vec![]), (false, true, Some(true)));

    // Hidden or absent link/visit loses the previous receipt even if the
    // exact same painted identity and geometry come back later.
    assert_eq!(frame(None, vec![]), (false, false, None));
    assert_eq!(frame(Some(reflowed), vec![]), (false, false, None));
}

/// Reserve the same slot before loading, never resize article flow to the
/// decoded dimensions, and don't animate permanent loader failures.
pub(super) fn article_image(ui: &mut Ui, t: &Theme, url: &str, width: f32, aspect: f32) {
    let width = width.max(1.0);
    let (slot, _) = ui.allocate_exact_size(vec2(width, width * aspect), Sense::hover());
    if !ui.is_rect_visible(slot) {
        return;
    }
    let state = store::html::valid_http_url(url).map_or(w::ImageState::Missing, |url|
        w::paint_contain_state(ui, slot, &url, Align2::CENTER_CENTER));
    match state {
        w::ImageState::Ready => {}
        w::ImageState::Loading => w::skeleton(ui, t, slot, t.corner_small()),
        w::ImageState::Missing => w::placeholder(ui, t, slot, t!("Image unavailable"), t.corner_small()),
    }
}

#[cfg(test)]
#[test]
fn w53_desktop_article_images_keep_height_and_stop_repainting_after_http_4xx() {
    use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
    use std::sync::atomic::{AtomicU8, AtomicUsize};
    use std::time::Duration;

    const URL: &str = "https://fixture.invalid/article-image.jpg";
    struct Loader { phase: AtomicU8, calls: AtomicUsize, texture: SizedTexture }
    impl TextureLoader for Loader {
        fn id(&self) -> &str { "w53-article-image-states" }
        fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
            if w::parse_sized(uri).map_or(uri, |(url, ..)| url) != URL {
                return Err(LoadError::NotSupported);
            }
            self.calls.fetch_add(1, Ordering::Relaxed);
            match self.phase.load(Ordering::Relaxed) {
                0 => Ok(TexturePoll::Pending { size: None }),
                1 => Ok(TexturePoll::Ready { texture: self.texture.clone() }),
                2 => Err(LoadError::Loading("HTTP 404 fixture".into())),
                _ => Err(LoadError::Loading("HTTP 410 fixture".into())),
            }
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    for zoom in [1.0,1.5] {
        let ctx = egui::Context::default();
        ctx.set_zoom_factor(zoom);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let image = ctx.load_texture("synthetic article pixel",
            egui::ColorImage::filled([2,2], Color32::RED), egui::TextureOptions::LINEAR);
        let loader = Arc::new(Loader { phase: AtomicU8::new(0), calls: AtomicUsize::new(0),
            texture: SizedTexture::new(image.id(), vec2(640.0,480.0)) });
        ctx.add_texture_loader(loader.clone());
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::daylight();
        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1050.0,1200.0));
        let mut heights = None;
        for phase in [0,0,1,2,2,3,3] {
            loader.phase.store(phase, Ordering::Relaxed);
            loader.calls.store(0, Ordering::Relaxed);
            let mut measured = (0.0,0.0);
            let mut out=ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                let start=ui.cursor().min.y;
                article_image(ui, &theme, URL, 420.0, 0.3);
                let middle=ui.cursor().min.y;
                blocks(ui, &theme, &[Block::Image(URL.into())], 420.0);
                measured=(middle-start,ui.cursor().min.y-middle);
            });
            textures.with_frame(&mut out, |frame, output| {
                assert_eq!(*heights.get_or_insert(measured), measured);
                assert_eq!(loader.calls.load(Ordering::Relaxed), 2);
                let unavailable = output.shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.job.text == t!("Image unavailable"))).count();
                assert_eq!(unavailable, if phase >= 2 { 2 } else { 0 });
                let painted = output.shapes.iter().any(|shape| match &shape.shape {
                    egui::Shape::Mesh(mesh) => mesh.texture_id == image.id(),
                    egui::Shape::Rect(rect) => rect.brush.as_ref().is_some_and(|b| b.fill_texture_id == image.id()),
                    _ => false,
                });
                assert_eq!(painted, phase == 1);
                if painted { assert!(frame.image(image.id()).is_some()); }
                if phase >= 2 {
                    assert_ne!(output.viewport_output[&egui::ViewportId::ROOT].repaint_delay, Duration::from_millis(33),
                        "missing art must not schedule the loading skeleton");
                }
            });
        }
    }
}

/// Lay out store HTML / Steam BBCode blocks.
pub fn blocks(ui: &mut Ui, t: &Theme, blocks: &[Block], width: f32) {
    let job = |runs: &[(String, bool)], color: Color32| {
        let mut job = LayoutJob::default();
        for (i, (text, bold)) in runs.iter().enumerate() {
            let sep = if i > 0 { " " } else { "" };
            let font = if *bold { w::font_semibold(14.0) } else { w::font(14.0) };
            job.append(&format!("{sep}{text}"), 0.0, TextFormat { font_id: font, color, line_height: Some(21.0), ..Default::default() });
        }
        job.wrap.max_width = width;
        job
    };
    for (ordinal, b) in blocks.iter().enumerate() {
        match b {
            Block::Heading(s) => {
                ui.add_space(12.0);
                ui.label(w::text_bold(s.to_uppercase(), 13.5, t.text));
                ui.add_space(2.0);
            }
            Block::Paragraph(runs) => {
                ui.add(egui::Label::new(job(runs, t.text_dim)).wrap());
                ui.add_space(4.0);
            }
            Block::Bullet(runs) => {
                ui.horizontal_top(|ui| {
                    ui.label(w::text("•", 14.0, t.text_faint));
                    ui.add(egui::Label::new(job(runs, t.text_dim)).wrap());
                });
            }
            Block::Linked { kind, runs } => linked_article_desktop(ui, t, *kind, runs, width, ordinal),
            Block::Image(url) => {
                ui.add_space(6.0);
                article_image(ui, t, url, width.min(860.0), 9.0 / 16.0);
                ui.add_space(6.0);
            }
            Block::Video(id) => {
                let Some(id) = crate::links::valid_youtube_id(id) else { continue };
                ui.add_space(6.0);
                let w_ = width.min(640.0);
                let (r, resp) = ui.allocate_exact_size(vec2(w_, w_ * 0.5625), Sense::click());
                w::image_or_skeleton(ui, t, r, &format!("https://img.youtube.com/vi/{id}/hqdefault.jpg"), t.corner_small());
                ui.painter().rect_filled(r, t.corner_small(), Color32::from_black_alpha(60));
                ui.painter().circle_filled(r.center(), 30.0, Color32::from_rgb(0xE5, 0x2D, 0x27));
                ui.painter().text(r.center() + vec2(2.0, 0.0), Align2::CENTER_CENTER, icons::PLAY, w::font(26.0), Color32::WHITE);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("Watch on YouTube")).clicked() {
                    crate::links::open_youtube(id);
                }
                ui.add_space(6.0);
            }
        }
    }
}

impl Store {
    /// "Is this game relevant to you?" — what Steam users check before buying.
    fn relevance(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId, d: &Details) {
        let info = self.browse_info(id);
        let local = ctx.local.games.iter().find(|g| g.app_id == id);
        let owned = ctx.state.apps.as_ref().is_some_and(|a| a.contains_key(&id)) || local.is_some();
        let top_seller = matches!(self.front_data(), Some(Ok(front)) if front.1.iter().any(|s| s.id == "top_sellers" && s.items.iter().any(|i| i.app_id == id)));
        let playing = ctx.state.friends_playing(id);

        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::text_semibold(t!("Is this game relevant to you?"), 15.0, t.text));
            ui.add_space(6.0);
            let row = |ui: &mut Ui, icon: &str, color: Color32, text: String| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(w::text(icon, 15.0, color));
                    ui.label(w::text(text, 13.5, t.text_dim));
                });
            };
            if let Some(m) = local.and_then(|g| g.playtime_minutes).filter(|m| *m > 0) {
                row(ui, icons::INFO, t.away, t!("You've played {time}", time = ui::playtime(m)));
            } else if owned {
                row(ui, icons::CHECK, t.play, t!("It's already in your library").to_string());
            }
            if let Some(r) = info.as_ref().and_then(|i| i.reviews.as_ref()) {
                let (icon, color) = if r.score >= 7 { (icons::CHECK, t.play) } else if r.score <= 4 { (icons::X, t.danger) } else { (icons::INFO, t.away) };
                row(ui, icon, color, t!("User reviews: {label}", label = i18n::tr_dyn(&r.label)));
            }
            if top_seller {
                row(ui, icons::CHECK, t.play, t!("In the Top Sellers").to_string());
            }
            if let Some(m) = d.metacritic.filter(|m| *m >= 75) {
                row(ui, icons::CHECK, t.play, t!("Metacritic score: {score}", score = m));
            }
            if !playing.is_empty() {
                row(ui, icons::USERS, t.in_game, t!("Friends playing right now: {n}", n = playing.len()));
                ui.horizontal_wrapped(|ui| {
                    for p in playing.iter().take(8) {
                        w::avatar(ui, t, &model::art::avatar(p.avatar_hash.as_deref()), 30.0, Some(t.in_game)).on_hover_text(&p.name);
                    }
                });
            }
            if d.coming_soon {
                row(ui, icons::CALENDAR, t.accent, t!("Not released yet").to_string());
            }
        });
    }
}

impl Store {
    /// Reviews, right under the purchase box like on Steam: the score, and
    /// big buttons to read what players say or write your own.
    fn reviews_card(&mut self, ui: &mut Ui, t: &Theme, id: AppId, name: &str, owned: bool) {
        let info = self.browse_info(id);
        let tint = info.as_ref().and_then(|i| i.reviews.as_ref()).map(|r| review_color(t, r.score)).unwrap_or(t.accent);
        egui::Frame::new()
            .fill(w::mix(t.surface, tint, 0.10))
            .stroke(egui::Stroke::new(1.0, w::mix(t.border, tint, 0.45)))
            .corner_radius(t.corner())
            .inner_margin(Margin::symmetric(20, 16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let hint = t!("See what players think of {name}.", name = name);
                let hint_width = ui.painter().layout_no_wrap(hint.to_string(), w::font(13.0), t.text_dim).size().x;
                let action_stack = ui.available_width() < 680.0 || hint_width > ui.available_width() * 0.5;
                let row = if action_stack { Layout::top_down(Align::Min) }
                    else { Layout::left_to_right(Align::Center) };
                ui.with_layout(row, |ui| {
                    ui.label(w::text(icons::CHATS, 26.0, tint));
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.label(w::text_bold(t!("Player reviews"), 17.0, t.text));
                        match info.as_ref().and_then(|i| i.reviews.clone()) {
                            Some(r) => {
                                ui.horizontal(|ui| {
                                    ui.label(w::text_semibold(i18n::tr_dyn(&r.label), 14.5, tint));
                                    ui.label(w::text(t!("({percent}% of {count})", percent = r.percent_positive, count = thousands(r.count)), 13.0, t.text_dim));
                                });
                            }
                            None => {
                                ui.add(egui::Label::new(w::text(hint, 13.0, t.text_dim)).wrap());
                            }
                        }
                    });
                    let actions = if action_stack { Layout::top_down(Align::Min) }
                        else { Layout::right_to_left(Align::Center) };
                    ui.with_layout(actions, |ui| {
                        if owned && w::button(ui, t, Some(icons::NOTE), t!("Write a review"), w::Kind::Play, w::Size::Lg).clicked() {
                            self.reviews = Some(super::reviews::ReviewWindow::new(id, name, owned, true));
                        }
                        if w::button(ui, t, Some(icons::THUMBS_UP), t!("Read reviews"), w::Kind::Primary, w::Size::Lg).clicked() {
                            self.reviews = Some(super::reviews::ReviewWindow::new(id, name, owned, false));
                        }
                    });
                });
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    ui.label(w::text(t!("Browse by:"), 12.5, t.text_dim));
                    let presets = [
                        (t!("Most helpful"), model::ReviewFilter::default()),
                        (t!("Most recent"), model::ReviewFilter { order: model::ReviewOrder::Recent, ..Default::default() }),
                        (t!("Funniest"), model::ReviewFilter { order: model::ReviewOrder::Funny, ..Default::default() }),
                        (t!("Positive|review"), model::ReviewFilter { kind: model::ReviewKind::Positive, ..Default::default() }),
                        (t!("Negative|review"), model::ReviewFilter { kind: model::ReviewKind::Negative, ..Default::default() }),
                    ];
                    for (label, filter) in presets {
                        if w::chip(ui, t, label, false).clicked() {
                            self.reviews = Some(super::reviews::ReviewWindow::with_filter(id, name, owned, false, filter));
                        }
                    }
                });
            });
    }
}

fn review_color(t: &Theme, score: u32) -> Color32 {
    match score {
        7..=9 => Color32::from_rgb(0x66, 0xC0, 0xF4),
        5..=6 => Color32::from_rgb(0xB9, 0xA0, 0x74),
        _ => t.danger,
    }
}

/// Icon for a store "feature" category (Co-op, Trading Cards, ...).
fn feature_icon(name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.contains("single") || n.contains("одиноч") {
        icons::USER
    } else if n.contains("multi") || n.contains("co-op") || n.contains("pvp") || n.contains("мульти") || n.contains("кооп") {
        icons::USERS
    } else if n.contains("achiev") || n.contains("достиж") {
        icons::TROPHY
    } else if n.contains("card") || n.contains("карточ") {
        icons::TAG
    } else if n.contains("cloud") || n.contains("облак") {
        icons::DOWNLOAD
    } else if n.contains("controller") || n.contains("контрол") {
        icons::CONTROLLER
    } else if n.contains("workshop") || n.contains("мастерск") {
        icons::SLIDERS
    } else if n.contains("anti-cheat") || n.contains("vac") || n.contains("античит") {
        icons::SHIELD
    } else if n.contains("purchase") || n.contains("покуп") {
        icons::CART
    } else {
        icons::CHECK
    }
}

const DESCRIPTORS: &[(u32, &str)] = &[
    (1, "Some nudity or sexual content"),
    (2, "Frequent violence or gore"),
    (3, "Adult-only sexual content"),
    (4, "Frequent nudity or sexual content"),
    (5, "General mature content"),
];

impl Store {
    /// Local OS preferences, independent of the descriptor/PIN gate.
    pub(crate) fn bp_platform_rows(&self) -> Vec<(u8, &'static str, bool)> {
        PLATFORM_LABELS.iter().enumerate().map(|(index, &label)| {
            let id = index as u8;
            (id, label, self.api.selection.selected(id))
        }).collect()
    }

    pub(crate) fn bp_toggle_platform(&mut self, id: u8) {
        self.set_platform_selection(self.api.selection.toggle(id));
    }

    pub(crate) fn bp_platform_mask(&self) -> u8 {
        self.api.selection.mask()
    }

    /// Presentation identity for the current Store Platform selection/cache.
    /// Exact A -> B -> A changes and scope retirement cannot revive old input.
    pub(crate) fn bp_platform_revision(&self) -> u64 {
        self.home_platforms.revision()
    }

    /// Companion for native Home recommendation consumers. This is not a
    /// descriptor gate, license check or a global catalog result count.
    pub(crate) fn bp_platform_allows(&mut self, ctx: &Ctx, id: AppId) -> Option<Result<bool, String>> {
        let selection = self.api.selection;
        if !selection.active() { return Some(Ok(true)); }
        let scope = home_scope(ctx.state);
        if scope.is_none() || !self.sync_locale(ctx) {
            self.home_platforms.sync(None);
            return None;
        }
        self.home_platforms.sync(scope);
        self.home_platforms.read(selection, id, std::time::Instant::now(), &self.egui)
    }

    /// Big Picture shares the very same descriptor set used to filter store items.
    pub(crate) fn bp_descriptor_rows(&self) -> Vec<(u32, &'static str, bool)> {
        DESCRIPTORS.iter().map(|&(id, name)| (id, name, !self.hidden.contains(&id))).collect()
    }

    pub(crate) fn bp_toggle_descriptor(&mut self, id: u32) {
        if DESCRIPTORS.iter().any(|&(allowed, _)| id == allowed) {
            if !self.hidden.remove(&id) { self.hidden.insert(id); }
            self.home_platforms.retire();
            self.micro.stop();
            self.retire_native_search();
            self.full_search = None;
            self.invalidate_native_shelf();
            self.bump_cart_titles();
        }
    }

    /// True if the app's page should be gated by the user's content settings.
    fn details_mature(&mut self, id: AppId) -> bool {
        match self.safe(id) {
            Some(ok) => !ok,
            // Until we know, use the details call if it has already answered.
            None => self.details(id).is_some_and(|d| d.content_descriptors.iter().any(|x| self.hidden.contains(x))),
        }
    }

    /// Steam-style mature content notice instead of the page.
    fn mature_gate(&mut self, ui: &mut Ui, t: &Theme, id: AppId) {
        let name = self.details(id).map(|d| d.name.clone()).unwrap_or_default();
        let notes = self.details(id).and_then(|d| d.content_notes.clone());
        ui.add_space(80.0);
        w::centered(ui, 560.0, 32.0, |ui| {
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(w::text(icons::WARNING, 30.0, t.away));
                ui.label(w::text_bold(&name, 22.0, t.text));
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(t!("This game contains content you chose to hide in your store preferences."), 14.0, t.text_dim)).wrap());
                if let Some(n) = notes {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(w::text(t!("Developer's description: {notes}", notes = n), 12.5, t.text_faint)).wrap());
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if w::button(ui, t, Some(icons::ARROW_LEFT), t!("Back to the store"), w::Kind::Primary, w::Size::Md).clicked() {
                        self.open(View::Home);
                    }
                    if w::button(ui, t, None, t!("View page"), w::Kind::Secondary, w::Size::Md).clicked() {
                        if self.allowed.insert(id) {
                            self.bump_cart_titles();
                        }
                    }
                });
            });
        });
    }
}

/// The store link for a view, as `on_navigate` reads it.
fn view_arg(view: &View) -> Option<String> {
    match view {
        View::Home => None,
        View::Section(id) => Some(format!("section:{id}")),
        View::Search(q) => Some(format!("search:{q}")),
        View::Creator(kind, name) => Some(format!("{kind}:{name}")),
        View::App(id) => Some(format!("app:{id}")),
        View::Browse => Some("browse".into()),
        View::Discovery(0) => Some("discovery".into()),
        View::Discovery(pos) => Some(format!("discovery/{pos}")),
        View::Points => Some("points".into()),
        View::Wishlist => Some("wishlist".into()),
        View::Cart => Some("cart".into()),
    }
}

fn is_loading<T>(slot: &Shared<T>) -> bool {
    matches!(&*slot.lock().unwrap(), Load::Loading)
}

fn picks_empty(picks: &model::StoreRecommendations) -> bool {
    picks.queues.iter().all(|(_, ids)| ids.is_empty())
        && picks.friends.is_empty()
        && picks.tags.is_empty()
}

fn failed_picks_names(failed: u8) -> String {
    [
        t!("Recommended for you"),
        t!("Recommended specials"),
        t!("Free games you might like"),
        t!("Upcoming games you might like"),
        t!("Popular with your friends"),
        t!("Recommended tags"),
    ]
    .into_iter()
    .enumerate()
    .filter(|(i, _)| failed & (1u8 << i) != 0)
    .map(|(_, name)| name.to_string())
    .collect::<Vec<_>>()
    .join(", ")
}

fn classic_recs_scope(
    state: &client::State,
    language: &'static str,
) -> Option<ClassicRecsScope> {
    (state.online() && state.steam_id != 0 && state.launch_epoch != 0 && state.account != "demo")
        .then_some(ClassicRecsScope {
            owner: state.steam_id,
            launch_epoch: state.launch_epoch,
            language,
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FreeClaim {
    Ready,
    Waiting,
    Unconfirmed,
    Unknown,
    Owned,
}

#[derive(Clone, Debug)]
struct FreeAttempt {
    owner: model::SteamId,
    epoch: u64,
    start_turn: u64,
    started: std::time::Instant,
}

impl Store {
    // This Store instance is shared by the BP and desktop frontends. Keeping
    // each AppID separate prevents A → B → A from minting a second request.
    pub(crate) fn free_claim(&self, ctx: &Ctx, id: AppId) -> FreeClaim {
        use FreeClaim::*;
        let state = ctx.state;
        if !can_claim_free(state) || id == 0 {
            return Unknown;
        }
        let pending = self
            .free_pending
            .get(&id)
            .filter(|p| p.owner == state.steam_id && p.epoch == state.launch_epoch);
        let publication = state.current_catalog_license.as_ref().filter(|p| {
            crate::offline_ui::session_owner(state) == Some(p.owner)
                && p.epoch != 0
                && p.epoch == state.launch_epoch
                && p.epoch == state.catalog_license_epoch
                && p.turn != 0
                && p.turn != state.catalog_license_retired_turn
                && p.apps.is_some()
        });
        if let Some(p) = publication {
            if state.has_current_catalog_license(id)
                && pending.is_none_or(|intent| p.turn > intent.start_turn)
            {
                return Owned;
            }
            if let Some(intent) = pending {
                if intent.started.elapsed() < std::time::Duration::from_secs(30) {
                    return Waiting;
                }
                // No automatic retry. Only a later accepted *negative* catalog
                // after the wait can expose a new, explicit user action.
                if p.turn <= intent.start_turn || p.apps.as_ref().is_some_and(|v| v.contains(&id)) {
                    return Unconfirmed;
                }
            }
            if p.apps.as_ref().is_some_and(|v| !v.contains(&id))
                && !state.apps.as_ref().is_some_and(|v| v.contains_key(&id))
                && !ctx.local.games.iter().any(|game| game.app_id == id)
            {
                return Ready;
            }
        }
        match pending {
            Some(p) if p.started.elapsed() < std::time::Duration::from_secs(30) => Waiting,
            Some(_) => Unconfirmed,
            None => Unknown,
        }
    }

    pub(crate) fn claim_free(&mut self, ctx: &mut Ctx, id: AppId) -> bool {
        // Recheck accepted details as well as the live negative catalog at the
        // actual tap. A hidden, replaced, paid or missing item cannot send.
        if self.free_claim(ctx, id) != FreeClaim::Ready
            || !self.cached_details(id).is_some_and(|d| {
                matches!(detail_offer(&d), DetailOffer::Free | DetailOffer::FreeTrial)
                    && (self.allowed.contains(&id)
                        || !d
                            .content_descriptors
                            .iter()
                            .any(|v| self.hidden.contains(v)))
            })
        {
            return false;
        }
        let Some(receipt) = ctx.state.current_catalog_license.as_ref() else {
            return false;
        };
        let (owner, epoch) = (ctx.state.steam_id, ctx.state.launch_epoch);
        self.free_pending
            .retain(|_, p| p.owner == owner && p.epoch == epoch);
        self.free_pending.insert(
            id,
            FreeAttempt {
                owner,
                epoch,
                start_turn: receipt.turn,
                started: std::time::Instant::now(),
            },
        );
        ctx.send(client::Command::RequestFreeLicense { app_id: id });
        self.egui
            .request_repaint_after(std::time::Duration::from_secs(30));
        true
    }
}

fn can_claim_free(state: &client::State) -> bool {
    state.online() && state.steam_id != 0 && state.account != "demo"
}

fn infer_currency(formatted: &str) -> Option<&'static str> {
    let s = formatted.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains("CDN$") { return Some("CAD"); }
    if s.contains("Mex$") { return Some("MXN"); }
    if s.contains("HK$") { return Some("HKD"); }
    if s.contains("NZ$") { return Some("NZD"); }
    if s.contains("A$") { return Some("AUD"); }
    if s.contains("S$") { return Some("SGD"); }
    if s.contains("R$") { return Some("BRL"); }
    if s.contains("CHF") { return Some("CHF"); }
    if s.contains("Rp") { return Some("IDR"); }
    // "kr" is shared by multiple real currencies; do not guess NOK.
    if s.contains("zł") { return Some("PLN"); }
    if s.contains('€') { return Some("EUR"); }
    if s.contains('£') { return Some("GBP"); }
    if s.contains('₽') { return Some("RUB"); }
    if s.contains('₸') { return Some("KZT"); }
    if s.contains('₴') { return Some("UAH"); }
    if s.contains('₺') { return Some("TRY"); }
    if s.contains('₩') { return Some("KRW"); }
    if s.contains('₹') { return Some("INR"); }
    if s.contains('₫') { return Some("VND"); }
    if s.contains('₪') { return Some("ILS"); }
    // ¥ and $ are ambiguous without the actual currency code. Query rows paint the source text instead.
    if s.starts_with("R ") { return Some("ZAR"); }
    None
}

/// Price display for a store card, carousel item, or search row: `(label, original, discount)`.
/// Returns `None` when Steam omitted a price (e.g. coming soon or unavailable in this region).
fn item_price_tag(price: &store::Price) -> Option<(String, Option<String>, u8)> {
    let label = price.label();
    if price.final_.is_none() || label.trim().is_empty() { return None; }
    Some((crate::builtin::localized_price_label(&label), price.original_label(), price.discount))
}

/// A store card from a store query result.
pub(super) fn query_card(q: store::query::QueryItem) -> Item {
    let mut price = q.price;
    if q.coming_soon || (!q.is_free && q.formatted_price.is_none() && q.package_id.is_none()) {
        price = store::Price::default();
    } else {
        if q.is_free && price.final_.is_none() {
            price.final_ = Some(0);
        }
        if price.currency.is_empty()
            && let Some(iso) = q.formatted_price.as_deref().and_then(infer_currency)
        {
            price.currency = iso.to_string();
        }
    }
    Item { app_id: q.app_id, name: q.name, header: q.header, large: q.capsule, price, windows: q.platforms.0 }
}

#[cfg(test)]
mod tests {
    use super::{View, view_arg};

    fn offline_store() -> (tokio::runtime::Runtime, super::Store) {
        // No worker can run until a test explicitly drives this runtime.
        // Tests that drive it attach synthetic futures, not transport reads.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let store = super::Store::new(rt.handle().clone(), egui::Context::default());
        (rt, store)
    }

    #[test]
    fn w52_m25h_wishlist_market_aba_discards_weak_batch_even_without_ceiling_scope() {
        use std::sync::{Arc,Mutex};
        let (_rt,mut store)=offline_store();
        // Unsupported synthetic wallet codes leave BrowsePriceScope absent;
        // nevertheless the actual raw market event invalidates hydration.
        store.observe_wishlist_market("US",Some(900));
        let slot=Arc::new(Mutex::new(super::WishItemsProgress::new(2)));
        let old=Arc::downgrade(&slot);
        store.wish_items=Some((vec![42,43],slot));
        store.observe_wishlist_market(" us ",Some(900));
        assert!(old.upgrade().is_some());
        store.observe_wishlist_market("US",Some(901));
        assert!(store.wish_items.is_none() && old.upgrade().is_none());
        store.observe_wishlist_market("US",Some(900));
        assert!(store.wish_items.is_none());
        let slot=Arc::new(Mutex::new(super::WishItemsProgress::new(2)));
        let old=Arc::downgrade(&slot);
        store.wish_items=Some((vec![42,43],slot));
        store.observe_wishlist_market("CN",Some(900));
        assert!(old.upgrade().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w52_saver_shot_general_receipt_requires_current_nonempty_known_descriptors(){
        use client::{Event,Link};
        let (_rt,mut store)=offline_store();
        let owner=76561197960265735;
        let app=42;
        let mut state=client::State::default();
        state.apply(&Event::LoggedIn{steam_id:owner,account:"fixture".into()});
        state.apply(&Event::LaunchEpoch{owner,epoch:11});
        state.apply(&Event::Link(Link::Online));
        state.apps=Some(std::collections::BTreeMap::from([(app,model::OwnedApp{
            app_id:app,kind:"game".into(),..Default::default()
        })]));
        for apps in [None,Some(std::sync::Arc::new(std::collections::BTreeSet::from([app])))]{
            state.apply(&Event::CurrentCatalogLicense(client::CurrentCatalogLicense{owner,epoch:11,turn:2,apps}));
        }
        store.online=true;store.detail_session=(owner,11);
        let put=|store:&mut super::Store,id,ids:Vec<u32>|{
            store.set_details_slot(app,std::sync::Arc::new(std::sync::Mutex::new(super::Load::Ready(
                std::sync::Arc::new(super::Details{app_id:id,content_descriptors:ids,..Default::default()})
            ))));
        };
        assert!(store.saver_shot_general_receipt(&state,app).is_none());
        for ids in [vec![],vec![0,2],vec![2,999]]{
            put(&mut store,app,ids);
            assert!(store.saver_shot_general_receipt(&state,app).is_none());
        }
        put(&mut store,app,vec![2,5]);
        let (generation,allowed)=store.saver_shot_general_receipt(&state,app).unwrap();
        assert!(allowed);
        for ids in [vec![3],vec![2,4]]{
            put(&mut store,app,ids);
            let (new,allowed)=store.saver_shot_general_receipt(&state,app).unwrap();
            assert_ne!(new,generation);assert!(!allowed);
        }
        put(&mut store,app+1,vec![2]);
        assert!(store.saver_shot_general_receipt(&state,app).is_none());
        put(&mut store,app,vec![2]);
        assert!(store.saver_shot_general_receipt(&state,app).is_some());
        state.apply(&Event::LoggedIn{steam_id:owner,account:"fixture".into()});
        assert!(store.saver_shot_general_receipt(&state,app).is_none());
        state.apply(&Event::LaunchEpoch{owner,epoch:12});
        state.apply(&Event::Link(Link::Online));
        assert!(store.saver_shot_general_receipt(&state,app).is_none());
    }

    #[test]
    fn shared_free_claim_requires_new_accepted_app_evidence_and_never_replays() {
        use super::FreeClaim::*;
        let (_rt, mut store) = offline_store();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = client::State::default();
        let publication = |owner, epoch, turn, apps: Option<&[model::AppId]>| {
            client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
                owner,
                epoch,
                turn,
                apps: apps.map(|a| std::sync::Arc::new(a.iter().copied().collect())),
            })
        };
        state.apply(&client::Event::LoggedIn {
            steam_id: 7,
            account: "fixture".into(),
        });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch {
            owner: 7,
            epoch: 11,
        });
        state.apply(&publication(7, 11, 1, None));
        state.apply(&publication(7, 11, 1, Some(&[])));
        assert!(
            !with_ctx(&state, &tx, |cx| store.claim_free(cx, 80)),
            "no accepted free item yet"
        );
        for (name, coming_soon) in [("   ", false), ("Synthetic trial", true)] {
            store.set_details_slot(80, std::sync::Arc::new(std::sync::Mutex::new(super::Load::Ready(
                std::sync::Arc::new(super::Details {
                    app_id: 80, name: name.into(), kind: "demo".into(), is_free: true,
                    coming_soon, ..Default::default()
                }),
            ))));
            assert!(!with_ctx(&state, &tx, |cx| store.claim_free(cx, 80)));
            assert!(rx.try_recv().is_err(), "invalid payload cannot send a command");
        }
        store.set_details_slot(
            80,
            std::sync::Arc::new(std::sync::Mutex::new(super::Load::Ready(
                std::sync::Arc::new(super::Details {
                    app_id: 80,
                    name: "Synthetic free game".into(),
                    is_free: true,
                    ..Default::default()
                }),
            ))),
        );
        with_ctx(&state, &tx, |cx| {
            assert_eq!(store.free_claim(cx, 80), Ready);
            assert!(store.claim_free(cx, 80));
            assert!(!store.claim_free(cx, 80));
            assert_eq!(store.free_claim(cx, 81), Ready);
        });
        assert!(matches!(
            rx.try_recv(),
            Ok(client::Command::RequestFreeLicense { app_id: 80 })
        ));
        assert!(rx.try_recv().is_err());
        store.cancel_on_page_exit();
        for result in [Ok(()), Err("unscoped test result".into())] {
            assert!(
                run_event(
                    &mut store,
                    &state,
                    &client::Event::FreeLicense { app_id: 80, result }
                )
                .is_empty()
            );
            assert_eq!(
                with_ctx(&state, &tx, |cx| store.free_claim(cx, 80)),
                Waiting
            );
        }
        state.apply(&publication(8, 11, 2, Some(&[80]))); // wrong viewer
        state.apply(&publication(7, 11, 1, Some(&[80]))); // prior turn already consumed
        assert_eq!(
            with_ctx(&state, &tx, |cx| store.free_claim(cx, 80)),
            Waiting
        );
        store.free_pending.get_mut(&80).unwrap().started -= std::time::Duration::from_secs(31);
        assert_eq!(
            with_ctx(&state, &tx, |cx| store.free_claim(cx, 80)),
            Unconfirmed
        );
        assert!(rx.try_recv().is_err());
        state.apply(&publication(7, 11, 2, None));
        state.apply(&publication(7, 11, 2, Some(&[81]))); // not this app; can re-arm only on an explicit click
        assert_eq!(with_ctx(&state, &tx, |cx| store.free_claim(cx, 80)), Ready);
        assert!(rx.try_recv().is_err());
        state.apply(&client::Event::Apps(vec![model::OwnedApp {
            app_id: 80,
            ..Default::default()
        }]));
        state.apply(&publication(7, 11, 3, None));
        state.apply(&publication(7, 11, 3, Some(&[80])));
        assert_eq!(with_ctx(&state, &tx, |cx| store.free_claim(cx, 80)), Owned);
        state.apply(&client::Event::Link(client::Link::Offline));
        assert_eq!(
            with_ctx(&state, &tx, |cx| store.free_claim(cx, 80)),
            Unknown
        );
        state.apply(&client::Event::LoggedIn {
            steam_id: 9,
            account: "other".into(),
        });
        assert_eq!(
            with_ctx(&state, &tx, |cx| store.free_claim(cx, 80)),
            Unknown
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn native_offline_market_is_cache_only_even_with_a_known_country() {
        let (_runtime, mut store) = offline_store();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 12 });
        state.apply(&client::Event::Link(client::Link::Offline));
        state.country = "us".into();
        with_ctx(&state, &tx, |ctx| {
            assert!(store.front_for(ctx).is_none());
            store.hidden.insert(4);
            assert_eq!(store.big_picture_access(ctx, 440), None);
            assert!(store.big_picture_details(ctx, 440).is_none());
            store.retry_big_picture_details(ctx, 440);
            assert!(store.search_for_view(ctx, "synthetic", true).is_none());
        });
        assert!(store.front.is_none() && store.details.is_empty() && store.ratings_pending.is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn native_offline_front_accepts_only_a_ready_exact_owner_market() {
        let (_runtime, mut store) = offline_store();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 12 });
        state.apply(&client::Event::Link(client::Link::Offline));
        state.country = "us".into();
        assert!(with_ctx(&state, &tx, |ctx| store.front_for(ctx)).is_none());
        let fake = std::sync::Arc::new((vec![], vec![]));
        store.front = Some(std::sync::Arc::new(std::sync::Mutex::new(super::Load::Ready(fake.clone()))));
        let ready = with_ctx(&state, &tx, |ctx| store.front_for(ctx)).unwrap().unwrap();
        assert!(std::sync::Arc::ptr_eq(&ready, &fake));
        state.apply(&client::Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 2 }));
        assert!(with_ctx(&state, &tx, |ctx| store.front_for(ctx)).is_none());
        state.apply(&client::Event::Link(client::Link::Offline));
        state.country = "gb".into();
        assert!(with_ctx(&state, &tx, |ctx| store.front_for(ctx)).is_none());
        assert!(store.front.is_none() && rx.try_recv().is_err());
    }

    #[test]
    fn store_platform_preference_roundtrips_without_replacing_descriptors() {
        use extensions::Extension;
        let (_rt, mut store) = offline_store();
        store.load(r#"{"hidden":[4],"platform_mask":"unrecognized"}"#);
        assert!(store.hidden.contains(&4));
        assert_eq!(store.bp_platform_rows(), [(0, "Windows", false), (1, "macOS", false), (2, "Linux", false)]);
        store.bp_toggle_platform(0);
        store.bp_toggle_platform(2);
        store.bp_toggle_platform(255);
        let saved = store.save().unwrap();
        let (_rt_restore, mut restored) = offline_store();
        restored.load(&saved);
        assert!(restored.hidden.contains(&4));
        assert_eq!(restored.bp_platform_rows(), [(0, "Windows", true), (1, "macOS", false), (2, "Linux", true)]);
        restored.load("[3]");
        assert!(restored.hidden.contains(&3));
        assert!(restored.bp_platform_rows().iter().all(|row| !row.2));
    }

    fn poll_synthetic_search(
        store: &mut super::Store, term: &str, excluded: Vec<u32>,
    ) -> Option<Result<store::query::SearchPage, String>> {
        store.poll_native_search(term, excluded, None, |_, _, _, _| std::future::pending())
    }

    fn synthetic_search_page(total: u64) -> store::query::SearchPage {
        store::query::SearchPage { store_total: Some(total), ..Default::default() }
    }

    fn seed_synthetic_search(
        store: &mut super::Store, term: &str, excluded: Vec<u32>, page: store::query::SearchPage,
    ) -> super::Shared<store::query::SearchPage> {
        assert!(poll_synthetic_search(store, term, excluded).is_none());
        let read = store.native_search.as_ref().unwrap();
        *read.slot.lock().unwrap() = super::Load::Ready(page);
        read.slot.clone()
    }

    #[test]
    fn store_platform_toggle_replaces_old_search_and_browse_scopes_even_after_rollback() {
        let (_rt, mut store) = offline_store();
        let prior_catalog = store.api.clone();
        let prior = seed_synthetic_search(&mut store, "same", vec![4], synthetic_search_page(81));
        store.browse_page = 3;
        store.page_starts = vec![0, 48, 96, 144];
        store.query = Some((store.filters.clone(), 3, super::Shared::new(
            std::sync::Mutex::new(super::Load::Loading))));
        store.query_view = Some(View::Browse);
        store.bp_toggle_platform(1);
        assert!(store.api.selection.active() && !prior_catalog.selection.active());
        assert!(store.query.is_none() && store.query_view.is_none() && store.native_search.is_none());
        assert_eq!(store.browse_page, 0);
        assert_eq!(store.page_starts, [0]);
        assert!(poll_synthetic_search(&mut store, "same", vec![4]).is_none());
        let filtered = store.native_search.as_ref().unwrap().slot.clone();
        store.bp_toggle_platform(1);
        assert!(!store.api.selection.active());
        *prior.lock().unwrap() = super::Load::Ready(synthetic_search_page(999));
        assert!(poll_synthetic_search(&mut store, "same", vec![4]).is_none());
        let back = &store.native_search.as_ref().unwrap().slot;
        assert!(!std::sync::Arc::ptr_eq(back, &prior) && !std::sync::Arc::ptr_eq(back, &filtered));
    }

    fn synthetic_home_item(id: model::AppId) -> super::Item {
        super::Item { app_id: id, name: format!("Synthetic card {id}"),
            price: Default::default(), header: String::new(), large: None, windows: false }
    }

    #[test]
    fn w52_store_home_projection_preserves_fallback_and_final_eligible_order() {
        use super::{project_home_hero, project_home_shelf};
        use std::collections::{HashMap, HashSet};
        let first: Vec<_> = [1, 2, 1, 3, 4].into_iter().map(synthetic_home_item).collect();
        let official: Vec<_> = [10, 11, 10].into_iter().map(synthetic_home_item).collect();
        let second: Vec<_> = [10, 4, 5, 2, 6, 5].into_iter().map(synthetic_home_item).collect();
        let mut ratings = HashMap::from([(10, Some(true)), (11, Some(true)),
            (1, None), (2, None), (3, None), (4, Some(false)),
            (5, Some(true)), (6, Some(false))]);
        let rating = |id| ratings.get(&id).copied().flatten();
        let empty = project_home_hero(&[], 3, 10, rating);
        assert!(empty.items.is_empty() && !empty.pending);
        let waiting = project_home_hero(&first, 3, 10, rating);
        assert!(waiting.items.is_empty() && waiting.pending);
        let public = project_home_hero(&official, 0, usize::MAX, rating);
        assert_eq!(public.items.iter().map(|item| item.app_id).collect::<Vec<_>>(), [10, 11]);
        let mut shown = public.items.iter().map(|item| item.app_id).collect::<HashSet<_>>();
        let mut pending = HashSet::new();
        let waiting_shelf = project_home_shelf(&first, &mut shown, &mut pending, rating);
        assert_eq!(waiting_shelf.iter().map(|c| c.item.app_id).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(waiting_shelf.iter().all(|card| !card.ready));
        assert!(!shown.contains(&2));
        // The earlier pending skeleton is not an eligibility claim. Late
        // approval can appear in the next group; late denial cannot.
        ratings.insert(2, Some(true));
        ratings.insert(1, Some(false));
        let second_cards = project_home_shelf(&second, &mut shown, &mut pending,
            |id| ratings.get(&id).copied().flatten());
        assert_eq!(second_cards.iter().map(|c| c.item.app_id).collect::<Vec<_>>(), [5, 2]);
        assert!(second_cards.iter().all(|card| card.ready));
        assert!(project_home_shelf(&second, &mut shown, &mut pending,
            |id| ratings.get(&id).copied().flatten()).is_empty());
        assert!(project_home_hero(&first, 3, 10, |_| Some(false)).items.is_empty());
        // First group all owned is indistinguishable here from other explicitly
        // excluded cards; a later eligible group is not consumed by it.
        let mut owned = HashSet::from([1, 2, 3, 4]);
        let owned_out = project_home_shelf(&first, &mut HashSet::new(), &mut HashSet::new(),
            |id| if owned.contains(&id) { Some(false) } else { Some(true) });
        assert!(owned_out.is_empty());
        owned.remove(&4);
        let one = project_home_hero(&first, 3, 10,
            |id| Some(!owned.contains(&id)));
        assert!(one.items.is_empty() && !one.pending);
        let one_shelf = project_home_shelf(&first, &mut HashSet::new(), &mut HashSet::new(),
            |id| Some(!owned.contains(&id)));
        assert_eq!(one_shelf.iter().map(|c| c.item.app_id).collect::<Vec<_>>(), [4]);

        let normal: Vec<_> = (1..=13).map(synthetic_home_item).collect();
        let hero = project_home_hero(&normal, 3, 10, |_| Some(true));
        assert_eq!(hero.items.iter().map(|item| item.app_id).collect::<Vec<_>>(), (1..=10).collect::<Vec<_>>());
        let mut used: HashSet<_> = hero.items.iter().map(|item| item.app_id).collect();
        let remaining = project_home_shelf(&normal, &mut used, &mut HashSet::new(), |_| Some(true));
        assert_eq!(remaining.iter().map(|c| c.item.app_id).collect::<Vec<_>>(), [11, 12, 13]);
    }

    #[test]
    fn w52_store_home_pending_or_denied_personal_hero_keeps_real_public_carousel() {
        let (_rt, mut store) = offline_store();
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        store.online = false;
        store.hidden.insert(3);
        store.owned.insert(10); // official hero historically keeps the existing owned ribbon
        for id in [10, 11, 20] {
            store.ratings.lock().unwrap().insert(id, vec![1]);
            // Preload inert local failure: details() cannot spawn a metadata request.
            store.set_details_slot(id, super::Shared::new(std::sync::Mutex::new(
                super::Load::Failed("synthetic unavailable".into()))));
        }
        let first = super::Section { id:"you-first".into(), title:"Synthetic first".into(),
            items: [1, 2, 3].into_iter().map(synthetic_home_item).collect() };
        let official: Vec<_> = [10, 11, 10].into_iter().map(synthetic_home_item).collect();
        let second = super::Section { id:"you-second".into(), title:"Synthetic second".into(),
            items: [10, 11, 20, 20].into_iter().map(synthetic_home_item).collect() };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 1080.0));
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut frame = |store: &mut super::Store, now, checking| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                ..Default::default() }, |ui| {
                let mut shown = std::collections::HashSet::new();
                let mut pending = std::collections::HashSet::new();
                let (drawn, waiting) = store.carousel(ui, &ui::Theme::default(), &first.items,
                    Some(&first.title), &mut shown);
                assert!(!drawn);
                assert_eq!(waiting, checking);
                assert!(shown.is_empty());
                assert!(store.carousel(ui, &ui::Theme::default(), &official, None, &mut shown).0);
                assert_eq!(shown, std::collections::HashSet::from([10, 11]));
                let personal_items: Vec<_> = first.items.iter().collect();
                assert_eq!(store.shelf(ui, &ui::Theme::default(), &first, &personal_items,
                    &mut shown, &mut pending), checking);
                let later_items: Vec<_> = second.items.iter().collect();
                assert!(store.shelf(ui, &ui::Theme::default(), &second, &later_items,
                    &mut shown, &mut pending));
                assert_eq!(shown, std::collections::HashSet::from([10, 11, 20]));
                assert_eq!(store.hero, if now >= 8.0 { 1 } else { 0 });
            });
            textures.finish(&mut out);
            assert!(store.view == View::Home);
        };
        frame(&mut store, 1.0, true);
        for id in [1, 2, 3] {
            store.ratings.lock().unwrap().insert(id, vec![3]);
        }
        frame(&mut store, 9.0, false);
    }

    #[test]
    fn w52_shelf_late_denied_rating_retains_no_card_or_skeleton() {
        let (_rt, mut store) = offline_store();
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        store.hidden.insert(3);
        let item = super::Item { app_id: 42, name: "synthetic-private-rating".into(),
            price: Default::default(), header: String::new(), large: None, windows: false };
        let section = super::Section { id: "fixture".into(), title: "Fixture".into(), items: vec![item] };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut frame = |store: &mut super::Store, items: &[&super::Item]| {
            let mut height = 0.0;
            let mut drawn = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut shown = std::collections::HashSet::new();
                let mut pending = std::collections::HashSet::new();
                height = ui.scope(|ui| {
                    drawn = store.shelf(ui, &ui::Theme::default(), &section, items,
                        &mut shown, &mut pending);
                }).response.rect.height();
                assert!(shown.is_empty(), "unresolved/denied cards never claim a visible slot");
            });
            textures.finish(&mut out);
            (height, drawn)
        };
        let earlier_projection = [&section.items[0]];
        assert_eq!(store.cached_rating_visibility(42), None);
        assert!(store.ratings_pending.is_empty(), "checking evidence alone must not start a request");
        assert_eq!(store.safe(42), None);
        let (pending, pending_drawn) = frame(&mut store, &earlier_projection);
        store.ratings.lock().unwrap().insert(42, vec![3]);
        assert_eq!(store.safe(42), Some(false));
        assert_eq!(store.cached_rating_visibility(42), Some(false));
        let (denied, denied_drawn) = frame(&mut store, &earlier_projection);
        let (empty, empty_drawn) = frame(&mut store, &[]);
        assert!(pending_drawn && !denied_drawn && !empty_drawn, "empty/denied group draws no heading");
        assert!(pending > denied + 50.0, "pending is only the original skeleton");
        assert!((denied - empty).abs() < 1.0, "late denial draws no card or skeleton");
        assert!(store.view == View::Home, "late rating denial must preserve the Store home view");
    }

    #[test]
    fn library_search_empty_filter_does_not_starve_suggestions_and_active_filter_fails_closed() {
        let (_rt, mut store) = offline_store();
        store.hidden.clear();
        // A server total and an explicit excluded-descriptor scope do not
        // establish each item's local visibility.
        let item = store::Item { app_id: 42, name: "Result".into(), price: Default::default(),
            header: String::new(), large: None, windows: false };
        let page = store::query::SearchPage { items: vec![item], ..synthetic_search_page(54) };
        seed_synthetic_search(&mut store, "portal", vec![], page.clone());
        let result = poll_synthetic_search(&mut store, "portal", vec![]).unwrap().unwrap();
        assert_eq!(result.store_total, Some(54));
        assert_eq!(store.shown(result.items[0].app_id), Some(true));
        assert!(store.ratings_pending.is_empty() && !*store.ratings_busy.lock().unwrap());
        store.hidden.insert(3);
        seed_synthetic_search(&mut store, "portal", vec![3], page);
        let filtered = poll_synthetic_search(&mut store, "portal", vec![3]).unwrap().unwrap();
        assert_eq!(store.safe(filtered.items[0].app_id), None);
        assert_eq!(store.ratings_pending, [42]);
        store.ratings.lock().unwrap().insert(42, vec![3]);
        assert_eq!(store.safe(42), Some(false));
        store.ratings.lock().unwrap().insert(43, vec![1]);
        assert_eq!(store.safe(43), Some(true));
        store.allowed.insert(42);
        assert_eq!(store.safe(42), Some(true));
    }

    #[test]
    fn w52_native_store_tags_reproject_same_ranked_rows_and_retire_old_actions() {
        let (_rt, mut store) = offline_store();
        let response = serde_json::json!({"response":{"metadata":{"total_matching_records":200},
            "store_items":[
                {"id":17,"appid":17,"item_type":0,"name":"A","tags":[{"tagid":7}]},
                {"id":18,"appid":18,"item_type":0,"name":"B","tags":[{"tagid":11}]},
                {"id":19,"appid":19,"item_type":0,"name":"C","tags":[]}
            ]}}).to_string();
        let page = store::query::decode_suggestion_response(response.as_bytes(), 19).unwrap().0;
        let ids = |page: &store::query::SearchPage| page.items.iter().map(|item| item.app_id).collect::<Vec<_>>();
        let first_slot = seed_synthetic_search(&mut store, "portal", vec![3], page.clone());
        assert!(poll_synthetic_search(&mut store, "portal", vec![3]).unwrap().is_ok());
        assert_eq!(super::project_native_search_tags(page.clone(), None).unwrap().store_total, None);
        assert_eq!(super::project_native_search_tags(page.clone(), Some(&[])).unwrap().store_total, Some(200));

        store.sync_native_search_account_tags(Some(std::sync::Arc::from([7])));
        let a = store.native_search_next().unwrap();
        assert_eq!(ids(&super::project_native_search_tags(page.clone(), Some(&[7])).unwrap()), [18, 19]);
        assert!(store.begin_native_search_next("portal", vec![3], a, |_, _, _, _| std::future::pending()));
        let retired_slot = store.native_search.as_ref().unwrap().extension.as_ref().unwrap().slot.clone();

        // Same count, different actual preference: no reuse or merged late page.
        store.sync_native_search_account_tags(Some(std::sync::Arc::from([11])));
        let b = store.native_search_next().unwrap();
        assert_ne!(a.generation, b.generation);
        assert_eq!(ids(&super::project_native_search_tags(page.clone(), Some(&[11])).unwrap()), [17, 19]);
        assert!(store.native_search.as_ref().unwrap().extension.is_none());
        *retired_slot.lock().unwrap() = super::Load::Ready(synthetic_search_page(999));

        store.sync_native_search_account_tags(Some(std::sync::Arc::from([7])));
        assert_ne!(store.native_search_next().unwrap().generation, a.generation);
        assert!(!store.begin_native_search_next("portal", vec![3], a, |_, _, _, _| std::future::pending()));
        assert!(std::sync::Arc::ptr_eq(&store.native_search.as_ref().unwrap().slot, &first_slot));
        assert_eq!(ids(&super::project_native_search_tags(page, Some(&[7])).unwrap()), [18, 19]);
    }

    #[test]
    fn w52_native_store_late_tag_evidence_retires_an_existing_candidate() {
        let (_rt, mut store) = offline_store();
        let page = |limit, tags| {
            let wire = serde_json::json!({"response":{"metadata":{"total_matching_records":200},
                "store_items":[{"id":17,"appid":17,"item_type":0,"name":"A","tags":tags}]
            }}).to_string();
            store::query::decode_suggestion_response(wire.as_bytes(), limit).unwrap().0
        };
        let no_match = page(19, serde_json::json!([{"tagid":11}]));
        seed_synthetic_search(&mut store, "portal", vec![3], no_match.clone());
        assert!(poll_synthetic_search(&mut store, "portal", vec![3]).is_some());
        store.sync_native_search_account_tags(Some(std::sync::Arc::from([7])));
        assert_eq!(super::project_native_search_tags(no_match, Some(&[7])).unwrap().items.len(), 1);
        let ticket = store.native_search_next().unwrap();
        assert!(store.begin_native_search_next("portal", vec![3], ticket, |_, _, _, _| std::future::pending()));
        let read = store.native_search.as_mut().unwrap();
        *read.extension.as_ref().unwrap().slot.lock().unwrap() =
            super::Load::Ready(page(38, serde_json::json!([{"tagid":7}])));
        read.poll_extension();
        assert!(read.next().is_none(), "no fake pagination growth");
        let replaced = super::project_native_search_tags(read.result().unwrap().unwrap(), Some(&[7])).unwrap();
        assert!(replaced.items.is_empty());
        assert_eq!(replaced.store_total, None);
    }

    #[test]
    fn native_search_keeps_total_and_retires_old_filter_or_query_generation() {
        let (_rt, mut store) = offline_store();
        let first = seed_synthetic_search(&mut store, "portal", vec![3, 4], synthetic_search_page(81));
        assert_eq!(poll_synthetic_search(&mut store, "portal", vec![3, 4]).unwrap().unwrap().store_total, Some(81));

        // A changed descriptor scope cannot reuse the previous query's total.
        assert!(poll_synthetic_search(&mut store, "portal", vec![4]).is_none());
        let second = store.native_search.as_ref().unwrap().slot.clone();
        assert!(!std::sync::Arc::ptr_eq(&second, &first));
        *first.lock().unwrap() = super::Load::Ready(synthetic_search_page(999));
        assert!(poll_synthetic_search(&mut store, "portal", vec![4]).is_none());

        // A -> B -> A during debounce still retires an earlier same-text slot.
        store.retire_native_search();
        assert!(poll_synthetic_search(&mut store, "portal", vec![4]).is_none());
        assert!(!std::sync::Arc::ptr_eq(&second, &store.native_search.as_ref().unwrap().slot));
    }

    #[test]
    fn native_search_aborts_in_flight_edit_locale_relogin_and_exit_without_transport() {
        use std::time::Duration;
        for retire in [
            super::Store::retire_native_search as fn(&mut super::Store),
            |store| { assert!(store.sync_locale_to("ca".into())); },
            |store| {
                let mut state = client::State::default();
                state.steam_id = 42;
                state.launch_epoch = 1;
                store.sync_detail_session(&state);
            },
            super::Store::retire_unpublished_native_search,
            super::Store::finish_native_search_frame,
        ] {
            let (rt, mut store) = offline_store();
            assert!(store.sync_locale_to("us".into()));
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            assert!(store.poll_native_search("portal", vec![3], None, |_, term, limit, excluded| async move {
                assert_eq!((term.as_str(), limit, excluded.as_slice()), ("portal", 19, &[3][..]));
                started_tx.send(()).unwrap();
                reply_rx.await.map_err(|_| store::Error::OfflinePreview)
            }).is_none());
            rt.block_on(started_rx).unwrap();
            store.finish_native_search_frame(); // still drawn in this frame
            let pending = store.native_search.as_ref().unwrap();
            let worker = pending.worker.clone();
            let stale = pending.slot.clone();
            retire(&mut store);
            assert!(store.native_search.is_none());
            rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(1), async {
                    while !worker.is_finished() {
                        tokio::task::yield_now().await;
                    }
                }).await.expect("retiring the slot must abort the in-flight worker");
            });
            assert!(reply_tx.send(synthetic_search_page(999)).is_err());
            assert!(super::is_loading(&stale));
            assert!(poll_synthetic_search(&mut store, "portal", vec![3]).is_none());
        }
    }

    #[test]
    fn w52_native_suggestion_expansion_rejects_late_slot_and_reordered_prefix() {
        use super::NativeSearchNextKind as Kind;
        let page = |limit, ids: &[u32]| {
            let response=serde_json::json!({"response":{"metadata":{"total_matching_records":200},
                "store_items":ids.iter().map(|id|serde_json::json!({"item_type":0,"id":id,"name":"Fixture"})).collect::<Vec<_>>() }});
            store::query::decode_suggestion_response(&serde_json::to_vec(&response).unwrap(),limit).unwrap().0
        };
        let (_rt,mut store)=offline_store();
        let _=seed_synthetic_search(&mut store,"query",vec![3],page(19,&[1,1,2]));
        assert_eq!(poll_synthetic_search(&mut store,"query",vec![3]).unwrap().unwrap().items.len(),2);
        let start = |store:&mut super::Store,ticket| store.begin_native_search_next("query",vec![3],ticket,
            |_,_,_,_| std::future::pending());
        let first=store.native_search_next().unwrap();
        assert_eq!(first.kind,Kind::Load);
        assert!(start(&mut store,first));
        assert!(!start(&mut store,first)); // same physical release cannot start twice
        let stale=store.native_search.as_ref().unwrap().extension.as_ref().unwrap().slot.clone();
        store.retire_unpublished_native_search(); // B: retain published prefix only
        let fresh=store.native_search_next().unwrap();
        assert_ne!(first,fresh); assert!(start(&mut store,fresh));
        let actual=store.native_search.as_ref().unwrap().extension.as_ref().unwrap().slot.clone();
        *stale.lock().unwrap()=super::Load::Ready(page(38,&[1,1,2,999]));
        assert_eq!(poll_synthetic_search(&mut store,"query",vec![3]).unwrap().unwrap().items.len(),2);
        *actual.lock().unwrap()=super::Load::Failed("synthetic transport failure".into());
        assert_eq!(poll_synthetic_search(&mut store,"query",vec![3]).unwrap().unwrap().items.len(),2);
        let retry=store.native_search_next().unwrap(); assert_eq!(retry.kind,Kind::Retry);
        assert!(start(&mut store,retry)); assert!(!start(&mut store,retry));
        let retried=store.native_search.as_ref().unwrap().extension.as_ref().unwrap().slot.clone();
        *actual.lock().unwrap()=super::Load::Ready(page(38,&[1,1,2,999]));
        *retried.lock().unwrap()=super::Load::Ready(page(38,&[1,1,2,3]));
        let accepted=poll_synthetic_search(&mut store,"query",vec![3]).unwrap().unwrap();
        assert_eq!(accepted.items.iter().map(|item|item.app_id).collect::<Vec<_>>(),[1,2,3]);
        let more=store.native_search_next().unwrap(); assert_eq!(more.kind,Kind::Load);
        assert!(start(&mut store,more));
        let reordered=store.native_search.as_ref().unwrap().extension.as_ref().unwrap().slot.clone();
        *reordered.lock().unwrap()=super::Load::Ready(page(57,&[1,2,1,3,4]));
        assert_eq!(poll_synthetic_search(&mut store,"query",vec![3]).unwrap().unwrap().items.len(),3);
        let refresh=store.native_search_next().unwrap(); assert_eq!(refresh.kind,Kind::Refresh);
        assert!(start(&mut store,refresh)); assert!(store.native_search.is_none());
        let _=seed_synthetic_search(&mut store,"query",vec![3],page(19,&[8,9]));
        let _=poll_synthetic_search(&mut store,"query",vec![3]);
        assert!(!start(&mut store,refresh)); // retired full view cannot authorize new one
        let fresh=store.native_search_next().unwrap(); assert!(start(&mut store,fresh));
        let no_growth=store.native_search.as_ref().unwrap().extension.as_ref().unwrap().slot.clone();
        *no_growth.lock().unwrap()=super::Load::Ready(page(38,&[8,9,9]));
        assert_eq!(poll_synthetic_search(&mut store,"query",vec![3]).unwrap().unwrap().items.len(),2);
        assert!(store.native_search_next().is_none()); // no increment stops
        assert!(store.native_search_has_full_entry()); // explicit Store remains
    }

    #[test]
    fn native_search_outgoing_and_back_only_reuse_published_responses() {
        let (_rt, mut store) = offline_store();
        store.hidden.clear();
        let old = seed_synthetic_search(&mut store, "portal", vec![], synthetic_search_page(99));
        // The worker has answered, but the active view has not consumed the
        // result. An outgoing frame must not retain it for later Back.
        assert!(!store.native_search.as_ref().unwrap().published);
        store.finish_native_search_frame();
        store.finish_native_search_frame();
        assert!(store.native_search.is_none());

        let current = seed_synthetic_search(&mut store, "portal", vec![], synthetic_search_page(54));
        assert!(!std::sync::Arc::ptr_eq(&current, &old));
        assert_eq!(poll_synthetic_search(&mut store, "portal", vec![]).unwrap().unwrap().store_total, Some(54));
        store.retire_unpublished_native_search();
        store.finish_native_search_frame();
        store.finish_native_search_frame();
        assert_eq!(poll_synthetic_search(&mut store, "portal", vec![]).unwrap().unwrap().store_total, Some(54));
        assert!(std::sync::Arc::ptr_eq(&current, &store.native_search.as_ref().unwrap().slot));
    }

    #[test]
    fn w181_store_filters_persist_and_ignore_unknown_descriptors() {
        use extensions::Extension;
        let (_rt, mut store) = offline_store();
        let id = super::DESCRIPTORS[0].0;
        store.hidden.clear();
        store.bp_toggle_descriptor(id);
        assert!(store.bp_descriptor_rows().iter().any(|&(key, _, shown)| key == id && !shown));
        store.bp_toggle_descriptor(u32::MAX);
        assert_eq!(store.hidden.len(), 1);
        let saved = store.save().expect("store settings should serialize");
        let (_rt2, mut restored) = offline_store();
        restored.load(&saved);
        assert!(restored.hidden.contains(&id));
        restored.bp_toggle_descriptor(id);
        assert!(restored.bp_descriptor_rows().iter().any(|&(key, _, shown)| key == id && shown));
    }

    #[test]
    fn w33_personal_recs_scope_retires_late_cards_on_language_relogin_and_disconnect() {
        use super::{ClassicRecsScope, Load, PersonalShelves, Section};
        use std::sync::{Arc, Mutex};
        let (_rt, mut store) = offline_store();
        let old_scope = ClassicRecsScope { owner: 41, launch_epoch: 1, language: "french" };
        store.reset_personal_scope(Some(old_scope));
        let old = Arc::new(Mutex::new(Load::Loading));
        store.recs = Some((model::StoreRecommendations::default(), old.clone()));
        store.recs_read.last_send = Some(std::time::Instant::now());
        store.shelf_page.insert("you-tag-42".into(), 3);

        let chinese = ClassicRecsScope { language: "schinese", ..old_scope };
        store.reset_personal_scope(Some(chinese));
        *old.lock().unwrap() = Load::Ready(PersonalShelves {
            sections: Arc::from(vec![Section { id: "you-tag-42".into(), title: "old-label".into(), items: vec![] }]),
            metadata_incomplete: false,
        });
        assert!(store.personal_sections().is_none());
        assert!(!store.shelf_page.contains_key("you-tag-42"));
        assert!(store.recs_read.last_send.is_none());

        let now = std::time::Instant::now();
        store.recs_read.last_send = Some(now);
        store.reset_personal_scope(Some(ClassicRecsScope { launch_epoch: 2, ..chinese }));
        assert!(store.recs_read.can_request(now, false, false, 0, false));
        store.reset_personal_scope(None);
        assert!(!store.recs_read.can_request(now, false, false, 0, false));
    }

    #[test]
    fn w33_personal_recs_true_empty_single_flight_and_explicit_failure_retry() {
        use super::{ClassicRecsRead, ClassicRecsScope, picks_empty, RECS_ADMISSION_GRACE};
        let now = std::time::Instant::now();
        let mut read = ClassicRecsRead::default();
        read.set_scope(Some(ClassicRecsScope { owner: 41, launch_epoch: 1, language: "english" }));
        assert!(picks_empty(&model::StoreRecommendations::default()));
        assert!(!read.can_request(now, false, true, 0, false));
        assert!(!read.can_request(now, false, true, 0, true));
        assert!(!read.can_request(now, true, false, 0, false));
        assert!(read.can_request(now, false, false, 0, false));

        read.last_send = Some(now);
        assert!(!read.can_request(now, false, false, 0, true));
        let later = now + RECS_ADMISSION_GRACE;
        assert!(!read.can_request(later, false, false, 0, false));
        assert!(read.can_request(later, false, false, 0, true));
        assert!(!read.can_request(later, false, true, 1 << 4, false));
        assert!(read.can_request(later, false, true, 1 << 4, true));
        assert!(!read.can_request(later, true, true, 1 << 4, true));
        assert!(read.can_request(later, false, false, client::store_recs::STORE_RECS_ALL_FAILED, true));
    }


    #[test]
    fn stale_locale_workers_cannot_replace_new_ratings_or_clear_new_busy_flag() {
        let (_rt, mut store) = offline_store();
        let old = store.ratings.clone();
        let busy = store.ratings_busy.clone();
        *busy.lock().unwrap() = true;
        store.ratings_pending.push(5);
        store.suggest.open = true;
        store.suggest.sel = Some(4);
        store.sync_locale_to("jp".into());
        assert!(!*store.ratings_busy.lock().unwrap());
        assert!(store.ratings_pending.is_empty() && store.suggest.open && store.suggest.sel.is_none());
        *store.ratings_busy.lock().unwrap() = true;
        old.lock().unwrap().insert(5, vec![3]);
        *busy.lock().unwrap() = false;
        assert_eq!(store.cached_rating_visibility(5), None);
        assert!(store.ratings_pending.is_empty());
        assert_eq!(store.safe(5), None);
        assert!(*store.ratings_busy.lock().unwrap());
        assert!(store.ratings.lock().unwrap().is_empty());
    }

    #[test]
    fn w11_store_market_change_retires_price_ceiling_and_old_page_slot() {
        let (_rt, mut store) = offline_store();
        store.sync_locale_to("us".into());
        let us = super::more::BrowsePriceScope::resolve(41, "US", "us", Some(1));
        assert!(us.is_some());
        assert!(super::more::BrowsePriceScope::resolve(41, "CN", "us", Some(1)).is_none());
        assert!(super::more::BrowsePriceScope::resolve(41, "US", "us", None).is_none());
        store.sync_browse_price_scope(us.clone());
        store.filters.max_price = Some(500);
        store.filters.only_discounted = true;
        store.browse_page = 1;
        store.page_starts = vec![0, 87];
        store.page_filters = Some(store.filters.clone());
        store.section_page.insert("specials".into(), 3);
        let old = super::Shared::new(std::sync::Mutex::new(super::Load::Loading));
        store.query = Some((store.filters.clone(), 1, old.clone()));
        store.query_view = Some(super::View::Browse);
        store.sync_browse_price_scope(us);
        assert_eq!(store.filters.max_price, Some(500));
        assert_eq!(store.browse_page, 1);

        store.sync_locale_to("cn".into());
        assert!(store.browse_price_scope.is_none() && store.filters.max_price.is_none());
        assert!(store.filters.only_discounted);
        assert_eq!((store.browse_page, store.page_starts.as_slice()), (0, &[0][..]));
        assert!(store.page_filters.is_none() && store.section_page.is_empty());
        *old.lock().unwrap() = super::Load::Ready(std::sync::Arc::new(super::more::PageRest::query_page(
            store::query::QueryPage { store_total: Some(111), next_start: Some(135), ..Default::default() },
        )));
        assert!(store.query.is_none() && store.query_view.is_none());
    }

    fn full_key_fixture(store: &super::Store, term: &str) -> super::FullSearchKey {
        super::FullSearchKey { term: term.into(), owner: 7, login: 8, connection: None,
            connection_floor: 2, locale: store.locale.clone(), wallet: Some(1), platform: 0,
            descriptors: vec![], tags: super::RecommendationPreference::Known(std::sync::Arc::from([])), revision: 1 }
    }

    #[test]
    fn m26l_full_search_empty_and_app_focus_are_evidence_bound() {
        use super::{FullEmpty::*,FullTarget::*,full_empty,full_target_after_move,full_confirm_target};
        use crate::bigpicture::focus::Dir;
        assert_eq!(full_empty(false,true,false,false,false),Empty);
        assert_eq!(full_empty(true,false,false,false,true),Filtered);
        assert_eq!(full_empty(true,false,true,true,true),Loading);
        assert_eq!(full_empty(true,false,true,false,true),Failed);
        assert_eq!(full_empty(false,false,false,false,false),Failed);
        let targets=[Retry,App(7),App(9)];
        assert_eq!(full_target_after_move(&targets,Some(App(7)),Dir::Down),Some(App(9)));
        assert_eq!(full_target_after_move(&targets,Some(App(7)),Dir::Up),Some(Retry));
        let prior=std::collections::HashSet::from([App(7)]);
        assert!(full_confirm_target(Some(&prior),App(7),true,true));
        assert!(!full_confirm_target(Some(&prior),App(9),true,true));
        assert!(!full_confirm_target(Some(&prior),App(7),false,true));
        assert!(!full_confirm_target(Some(&prior),App(7),true,false));
    }

    #[test]
    fn m26l_full_search_real_decoder_combines_current_tag_and_descriptor_evidence() {
        use super::{FullEmpty,RecommendationPreference,platform_filter::FullSearchPage};
        let (_rt,mut store)=offline_store();
        store.hidden.insert(3);
        let mut key=full_key_fixture(&store,"same");
        key.descriptors=vec![3];
        key.tags=RecommendationPreference::Known(std::sync::Arc::from([7]));
        store.ensure_full_search(&key,Some(1),|_,_,_|std::future::pending());
        let mut read=store.full_search.take().unwrap();
        let response=serde_json::json!({"response":{"metadata":{"total_matching_records":3},
            "store_items":[
                {"id":17,"appid":17,"item_type":0,"name":"A","tags":[{"tagid":7}]},
                {"id":18,"appid":18,"item_type":0,"name":"B","tags":[{"tagid":11}]},
                {"id":19,"appid":19,"item_type":0,"name":"C","tags":[{"tagid":11}]}
            ]}}).to_string();
        let page=store::query::decode_suggestion_response(response.as_bytes(),50).unwrap().0;
        let candidate=FullSearchPage{page,source_had_hits:true,source_zero:false,platform_unknown:false};
        {
            let mut ratings=store.ratings.lock().unwrap();
            ratings.insert(17,vec![1]);
            ratings.insert(18,vec![3]);
            ratings.insert(19,vec![1]);
        }
        let (rows,_)=store.project_full_search_rows(&key,&mut read,candidate.clone());
        assert_eq!(rows.iter().map(|item|item.app_id).collect::<Vec<_>>(),[19]);
        store.ratings.lock().unwrap().insert(19,vec![3]);
        let (rows,state)=store.project_full_search_rows(&key,&mut read,candidate.clone());
        assert!(rows.is_empty());
        assert_eq!(state,FullEmpty::Filtered);
        store.ratings.lock().unwrap().remove(&19);
        let (rows,state)=store.project_full_search_rows(&key,&mut read,candidate);
        assert!(rows.is_empty());
        assert_eq!(state,FullEmpty::Loading);
        let unknown=FullSearchPage{page:Default::default(),source_had_hits:true,source_zero:false,platform_unknown:true};
        let (rows,state)=store.project_full_search_rows(&key,&mut read,unknown);
        assert!(rows.is_empty());
        assert_eq!(state,FullEmpty::Failed);
    }

    #[test]
    fn m26l_native_search_return_observes_exact_child_and_never_consumes_back() {
        use super::{FullReturnAnchor,FullNativeInput,full_return_key,full_native_key};
        use crate::bigpicture::{focus::Dir, input::Press};
        let (_rt,store)=offline_store();
        let ctx=egui::Context::default();
        let key=full_key_fixture(&store,"same");
        let mut input=vec![(Press::B,false),(Press::A,false),(Press::Move(Dir::Down),false)];
        super::Store::route_native_full_search_input(&ctx,Some("same"),None,7,8,1,4,true,false,&mut input);
        assert_eq!(input,vec![(Press::B,false)]);
        assert!(!ctx.data(|d|d.get_temp::<FullNativeInput>(full_native_key()).unwrap()).confirm);
        ctx.data_mut(|d|d.insert_temp(full_return_key(),FullReturnAnchor{key:key.clone(),visit:1,depth:4,app:99,child_seen:false}));
        super::Store::route_native_full_search_input(&ctx,None,Some(99),7,8,2,5,true,false,&mut Vec::new());
        assert!(ctx.data(|d|d.get_temp::<FullReturnAnchor>(full_return_key()).unwrap()).child_seen);
        super::Store::route_native_full_search_input(&ctx,Some("same"),None,7,8,3,4,true,false,&mut Vec::new());
        assert!(ctx.data(|d|d.get_temp::<FullReturnAnchor>(full_return_key())).is_some());
        super::Store::route_native_full_search_input(&ctx,Some("same"),None,8,8,4,4,true,false,&mut Vec::new());
        assert!(ctx.data(|d|d.get_temp::<FullReturnAnchor>(full_return_key())).is_none());
    }

    #[test]
    fn locale_change_invalidates_results_and_keeps_creator_search_distinct() {
        let (_rt, mut store) = offline_store();
        store.start_search("developer:雪".into());
        assert!(store.search.is_none() && store.full_search.is_none());
        store.sync_locale_to("jp".into());
        let jp = full_key_fixture(&store,"developer:雪");
        store.ensure_full_search(&jp, None, |_,_,_| std::future::pending());
        let pending = store.full_search.as_ref().unwrap().slot.clone();
        assert_eq!(store.full_search.as_ref().unwrap().key,jp);
        store.ensure_full_search(&jp, None, |_,_,_| std::future::pending());
        assert!(std::sync::Arc::ptr_eq(&store.full_search.as_ref().unwrap().slot, &pending));
        store.sync_locale_to("cn".into());
        assert!(store.search.is_none() && store.full_search.is_none());
        let cn = full_key_fixture(&store,"developer:雪");
        store.ensure_full_search(&cn, None, |_,_,_| std::future::pending());
        assert!(!std::sync::Arc::ptr_eq(&store.full_search.as_ref().unwrap().slot,&pending));
        store.open_creator("developer", "雪");
        assert!(store.search.is_none() && store.full_search.is_none());
        store.ensure_search();
        assert!(store.search.unwrap().0 == View::Creator("developer".into(), "雪".into()));
    }

    #[test]
    fn ratings_batch_keeps_the_tail_without_reordering() {
        let (_rt, mut store) = offline_store();
        store.ratings_pending = (1..=211).collect();
        for n in [0, 100] {
            assert_eq!(store.take_ratings_batch(), (n + 1..=n + 100).collect::<Vec<_>>());
        }
        assert_eq!(store.take_ratings_batch(), (201..=211).collect::<Vec<_>>());
        assert!(store.take_ratings_batch().is_empty());
    }

    #[test]
    fn encodes_discovery_routes() {
        assert_eq!(view_arg(&View::Discovery(0)).as_deref(), Some("discovery"));
        assert_eq!(view_arg(&View::Discovery(4)).as_deref(), Some("discovery/4"));
        assert_eq!(view_arg(&View::Browse).as_deref(), Some("browse"));
    }

    fn run_event(store: &mut super::Store, state: &client::State, event: &client::Event) -> Vec<extensions::Action> {
        use extensions::Extension;
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        store.on_event(event, &mut ctx);
        actions
    }

    fn run_tick(store: &mut super::Store, state: &client::State) {
        use extensions::Extension;
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        store.tick(&mut ctx);
    }

    #[test]
    fn page_exit_and_offline_cancel_discovery_wishlist_suggest_and_trailer_state() {
        let (_rt, mut store) = offline_store();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "alice".into() });
        state.country = "us".into();

        // Simulate active discovery skip/wait, wishlist edit, suggest popup, trailer drawn flag, and cart browser.
        store.open(View::Discovery(0));
        store.discovery_wait = true;
        store.discovery_asked = Some(std::time::Instant::now());
        store.discovery_skip = Some((std::sync::Arc::new(()), std::time::Instant::now()));
        store.wish.heart_pending = true;
        store.suggest.open = true;
        store.cart_browser = Some(std::sync::Arc::new(()));
        store.trailer_drawn = true;

        store.wish_items = Some((vec![570], std::sync::Arc::new(std::sync::Mutex::new(super::WishItemsProgress::new(1)))));
        // Tick 3 frames without Store::page() drawing -> triggers page-exit cleanup.
        store.drawn_frame = 0;
        store.frames = 0;
        for _ in 0..3 {
            run_tick(&mut store, &state);
        }
        assert!(store.discovery_skip.is_none());
        assert!(!store.discovery_wait && store.discovery_asked.is_none());
        assert!(store.wish_items.is_none());
        assert!(!store.wish.heart_pending);
        assert!(!store.suggest.open);
        assert!(store.cart_browser.is_none());
        assert!(!store.trailer_drawn && store.trailer.is_none());

        // Late DiscoveryQueue reply after page exit must not overwrite discovery state.
        run_event(&mut store, &state, &client::Event::DiscoveryQueue(Ok(vec![570, 730])));
        assert!(store.discovery.is_none());

        // Offline transition cancels in-flight loading slots, discovery wait, free_pending, and wishlist pending
        // while retaining already-loaded detail pages.
        store.discovery_wait = true;
        store.free_pending.insert(570, super::FreeAttempt { owner: state.steam_id, epoch: state.launch_epoch, start_turn: 1, started: std::time::Instant::now() });
        store.wish.pending = Some(vec![570]);
        store.start_search("hades".into());
        let key=full_key_fixture(&store,"hades");
        store.ensure_full_search(&key, None, |_,_,_| std::future::pending());
        let ready_slot = super::Shared::new(std::sync::Mutex::new(super::Load::Ready(
            std::sync::Arc::new(super::Details { app_id: 10, name: "Cached".into(), ..Default::default() }),
        )));
        let loading_slot = super::Shared::new(std::sync::Mutex::new(super::Load::Loading));
        store.details.insert(10, ready_slot);
        store.details.insert(20, loading_slot);

        let offline = client::Event::Link(client::Link::Offline);
        state.apply(&offline);
        run_event(&mut store, &state, &offline);
        assert!(!store.online);
        assert!(!store.discovery_wait && store.discovery_skip.is_none());
        assert!(store.free_pending.is_empty());
        assert!(store.wish.pending.is_none() && !store.wish.heart_pending);
        assert!(store.search.is_none() && store.full_search.is_none());
        assert!(store.details.contains_key(&10));
        assert!(!store.details.contains_key(&20));

        // Even if an offline DiscoveryQueue or late FreeLicense arrives, neither mutates state or toasts.
        assert!(run_event(&mut store, &state, &client::Event::DiscoveryQueue(Ok(vec![620]))).is_empty());
        assert!(store.discovery.is_none());
        assert!(run_event(&mut store, &state, &client::Event::FreeLicense { app_id: 570, result: Ok(()) }).is_empty());
    }

    #[test]
    fn w52_store_browse_requires_unique_actual_app_and_current_session() {
        let (_rt, mut store) = offline_store();
        let row = |app_id| store::browse::BrowseInfo {
            app_id,
            reviews: Some(store::browse::Reviews {
                label: format!("synthetic {app_id}"),
                percent_positive: app_id,
                count: u64::from(app_id),
                score: 4,
            }),
            ..Default::default()
        };
        assert!(super::exact_detail_browse(42, vec![]).is_err());
        assert!(super::exact_detail_browse(42, vec![row(99)]).is_err());
        assert!(super::exact_detail_browse(0, vec![row(0)]).is_err());
        assert!(super::exact_detail_browse(42, vec![row(42), row(42)]).is_err());
        let current = super::exact_detail_browse(42, vec![row(42), row(99)]).unwrap();
        assert_eq!(current.app_id, 42);
        assert_eq!(current.reviews.as_ref().unwrap().percent_positive, 42);

        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
        store.sync_detail_session(&state);
        store.open(View::App(42));
        store.ratings.lock().unwrap().insert(42, vec![3]);
        assert!(store.details_mature(42));
        store.allowed.insert(42);
        assert!(!store.details_mature(42));
        let old = std::sync::Arc::new(std::sync::Mutex::new(super::Load::Ready(current)));
        store.browse.insert(42, old.clone());
        // The same AppID returning after a market change gets a fresh cache
        // destination; its old in-flight or retained result must not revive.
        assert_eq!(store.ratings_for(42), Some((42, 42)));
        store.sync_locale_to("jp".into());
        assert!(store.browse.is_empty());
        *old.lock().unwrap() = super::Load::Ready(std::sync::Arc::new(row(42)));
        store.sync_locale_to("us".into());
        assert!(store.browse.is_empty());
        assert_eq!(store.ratings_for(42), None);
        assert!(!std::sync::Arc::ptr_eq(&store.browse[&42], &old));
        let old = store.browse[&42].clone();
        *old.lock().unwrap() = super::Load::Ready(std::sync::Arc::new(row(42)));
        // Market changes alone do not grant or revoke the existing consent.
        assert!(store.allowed.contains(&42));
        let wrong = std::sync::Arc::new(std::sync::Mutex::new(super::Load::Ready(
            std::sync::Arc::new(row(99)))));
        store.browse.insert(99, wrong.clone());
        assert_eq!(store.ratings_for(42), Some((42, 42)));
        store.open(View::App(99));
        // Legacy/malformed cache values are checked again at consumption.
        *wrong.lock().unwrap() = super::Load::Ready(std::sync::Arc::new(row(42)));
        assert_eq!(store.ratings_for(99), None);

        let foreign = client::Event::LaunchEpoch { owner: 99, epoch: 12 };
        state.apply(&foreign);
        run_event(&mut store, &state, &foreign);
        assert!(store.allowed.contains(&42));
        let next = client::Event::LaunchEpoch { owner: 7, epoch: 12 };
        state.apply(&next);
        run_event(&mut store, &state, &next);
        assert!(store.allowed.is_empty() && store.browse.is_empty());
        // Simulate an old worker holding an old slot: it cannot reattach it.
        *old.lock().unwrap() = super::Load::Ready(std::sync::Arc::new(row(42)));
        store.open(View::App(42));
        assert!(store.browse.is_empty());
        assert_eq!(store.ratings_for(42), None);
        assert!(!std::sync::Arc::ptr_eq(&store.browse[&42], &old));
        store.allowed.insert(42);
        let other = client::Event::LoggedIn { steam_id: 8, account: "other-fixture".into() };
        state.apply(&other);
        store.sync_detail_session(&state);
        assert!(store.allowed.is_empty() && store.browse.is_empty());
    }

    #[test]
    fn w52_store_detail_narrow_columns_never_allocate_negative_or_overlap() {
        for width in [220.0_f32, 320.0, 500.0, 643.0, 700.0, 1000.0, 1200.0] {
            let (left, right, stacked) = super::detail_columns(width);
            assert!(left > 0.0 && right > 0.0);
            if stacked { assert_eq!((left, right), (width, width)); }
            else { assert!((left + right + 24.0 - width).abs() < 0.01 && left >= 320.0); }
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width + 100.0, 1000.0));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.with_layout(super::detail_row_layout(stacked), |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(24.0, 24.0);
                    let (a, _) = ui.allocate_exact_size(egui::vec2(left, 20.0), egui::Sense::hover());
                    let (b, _) = ui.allocate_exact_size(egui::vec2(right, 20.0), egui::Sense::hover());
                    if stacked { assert!(b.top() >= a.bottom()); }
                    else { assert!(b.left() >= a.right()); }
                });
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn account_switch_and_auth_failure_reset_store_state_and_stale_views() {
        let (_rt, mut store) = offline_store();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "alice".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:11});
        state.apply(&client::Event::AccountInfo { persona_name: "alice".into(), country: "us".into() });
        store.open(View::Discovery(2));
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();
        with_ctx(&state,&tx,|ctx|store.ask_queue(ctx,false));
        let request=match rx.try_recv() {
            Ok(client::Command::LoadDiscoveryQueueScoped{owner:7,launch_epoch:11,request,..})=>request,
            _=>panic!("expected exact desktop request"),
        };
        run_event(&mut store,&state,&client::Event::DiscoveryQueueScoped{owner:7,launch_epoch:11,request,
            result:Ok(vec![100,200,300])});
        assert_eq!(with_ctx(&state,&tx,|ctx|store.queue_state_for(ctx,false)),Some(Ok(vec![100,200,300])));
        assert_eq!(store.discovery.as_ref().and_then(|r| r.as_ref().ok()).map(Vec::as_slice), Some(&[100, 200, 300][..]));

        store.free_pending.insert(100, super::FreeAttempt { owner: state.steam_id, epoch: state.launch_epoch, start_turn: 1, started: std::time::Instant::now() });
        store.owned.insert(100);
        store.allowed.insert(200);
        store.open(View::Wishlist);

        let failed = client::Event::LoginFailed("expired".into());
        state.apply(&failed);
        run_event(&mut store, &state, &failed);
        assert!(store.view == View::Home);
        assert!(store.discovery.is_none() && !store.discovery_wait);
        assert!(store.free_pending.is_empty() && store.owned.is_empty() && store.allowed.is_empty());

        // Switching to a new account also drops stale discovery/free/search state.
        let login = client::Event::LoggedIn { steam_id: 9, account: "bob".into() };
        state.apply(&login);
        store.start_search("old".into());
        let key=full_key_fixture(&store,"old");
        store.ensure_full_search(&key, None, |_,_,_| std::future::pending());
        store.free_pending.insert(55, super::FreeAttempt { owner: state.steam_id, epoch: state.launch_epoch, start_turn: 1, started: std::time::Instant::now() });
        run_event(&mut store, &state, &login);
        assert!(store.view == View::Home && store.search.is_none() && store.full_search.is_none() && store.free_pending.is_empty());
    }

    #[test]
    fn stale_async_responses_never_overwrite_replaced_search_or_mismatched_detail_view() {
        let (rt, mut store) = offline_store();
        type FullPage = super::platform_filter::FullSearchPage;
        let (tx_old, rx_old) = tokio::sync::oneshot::channel::<store::Result<FullPage>>();
        let (tx_new, rx_new) = tokio::sync::oneshot::channel::<store::Result<FullPage>>();
        store.view = View::Search("first".into());
        let first = full_key_fixture(&store,"first");
        store.ensure_full_search(&first, None, |_,_,_| async move { rx_old.await.unwrap() });
        let old_slot = store.full_search.as_ref().unwrap().slot.clone();
        store.view = View::Search("second".into());
        let second = full_key_fixture(&store,"second");
        assert!(store.current_full_search_result(&first,None).is_none());
        assert!(store.current_full_search_result(&second,None).is_none());
        store.ensure_full_search(&second, None, |_,_,_| async move { rx_new.await.unwrap() });
        let old_weak = std::sync::Arc::downgrade(&old_slot);
        drop(old_slot);
        assert!(old_weak.upgrade().is_none());
        let page = |id, name: &str| FullPage {
            page: store::query::SearchPage { items: vec![super::Item { app_id:id,name:name.into(),
                header:String::new(),large:None,price:store::Price::default(),windows:true }], ..Default::default() },
            source_had_hits:true,source_zero:false,platform_unknown:false,
        };
        assert!(tx_old.send(Ok(page(1,"Stale"))).is_ok());
        assert!(tx_new.send(Ok(page(2,"Current"))).is_ok());
        rt.block_on(async {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        });
        let current = store.current_full_search_result(&second,None).unwrap().unwrap().page.items;
        assert_eq!(current.len(),1);
        assert_eq!((current[0].app_id,current[0].name.as_str()),(2,"Current"));
        // Same text / different current tag receipt cannot reuse a worker.
        let mut tags_changed = second.clone();
        tags_changed.tags = super::RecommendationPreference::Known(std::sync::Arc::from([17]));
        let old_slot = store.full_search.as_ref().unwrap().slot.clone();
        assert!(store.current_full_search_result(&tags_changed,None).is_none());
        store.ensure_full_search(&tags_changed, None, |_,_,_| std::future::pending());
        assert!(!std::sync::Arc::ptr_eq(&old_slot,&store.full_search.as_ref().unwrap().slot));
        let older_visit = store.full_search.as_ref().unwrap().slot.clone();
        store.ensure_full_search(&tags_changed, Some(99), |_,_,_| std::future::pending());
        assert!(!std::sync::Arc::ptr_eq(&older_visit,&store.full_search.as_ref().unwrap().slot));
        assert!(store.current_full_search_result(&tags_changed,None).is_none());

        // Bumping fetch_epoch (e.g. locale reset) also drops in-flight replies even if an Arc is held.
        let (tx_stale_epoch, rx_stale_epoch) = tokio::sync::oneshot::channel::<store::Result<u32>>();
        let held = store.fetch(async move { rx_stale_epoch.await.unwrap() });
        store.reset_locale_cache();
        tx_stale_epoch.send(Ok(99)).unwrap();
        rt.block_on(async {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        });
        assert!(matches!(&*held.lock().unwrap(), super::Load::Loading));

        // Detail view rejects a mismatched AppId payload.
        let wrong = super::Shared::new(std::sync::Mutex::new(super::Load::Ready(
            std::sync::Arc::new(super::Details { app_id: 999, name: "Wrong".into(), ..Default::default() }),
        )));
        store.details.insert(42, wrong);
        assert!(matches!(store.details_result(42), Some(Err(_))));
    }

    #[test]
    fn m28v_detail_ignores_empty_or_wrong_payload_and_does_not_infer_a_license_offer() {
        use super::{detail_offer, detail_payload_matches, DetailOffer, Details};
        let mut d = Details { app_id: 42, ..Default::default() };
        assert!(!detail_payload_matches(42, &d));
        d.name = "   ".into();
        assert!(!detail_payload_matches(42, &d));
        d.name = "Synthetic".into();
        assert!(!detail_payload_matches(43, &d));
        assert!(detail_payload_matches(42, &d));

        // A package ID, a zero amount or a formatted string isn't a free
        // license, a payable offer, or proof about the reason for absence.
        d.package_id = Some(10);
        d.price_text = Some("Free".into());
        assert_eq!(detail_offer(&d), DetailOffer::Unavailable);
        d.price = Some(store::Price { final_: Some(0), currency: "USD".into(), ..Default::default() });
        assert_eq!(detail_offer(&d), DetailOffer::Unavailable);
        d.kind = "demo".into();
        assert_eq!(detail_offer(&d), DetailOffer::TrialWithoutLicenseOffer);
        d.is_free = true;
        assert_eq!(detail_offer(&d), DetailOffer::FreeTrial);
        d.coming_soon = true;
        assert_eq!(detail_offer(&d), DetailOffer::ComingSoon);
        d.coming_soon = false;
        d.is_free = false;
        d.kind = "game".into();
        d.price.as_mut().unwrap().final_ = Some(100);
        assert_eq!(detail_offer(&d), DetailOffer::Paid);
    }

    #[test]
    fn m28v_package_quote_never_borrows_another_edition_or_region() {
        use store::edition_options::{EditionGroup, EditionPackage, EditionPrice};
        let row = |package_id, amount, currency: &str| EditionPackage {
            package_id,
            name: None,
            price: Some(EditionPrice { final_in_minor_units: amount, currency: currency.into() }),
        };
        let mut groups = vec![EditionGroup { key: None, title: None, packages: vec![
            row(20, 2319, "USD"), row(10, 1099, "USD"), row(30, 1499, "EUR"),
        ] }];
        let observe = super::detail_named_package_amount;
        assert_eq!(observe(&groups, 10, "USD"), Some(1099));
        assert_eq!(observe(&groups, 20, "USD"), Some(2319));
        assert_eq!(observe(&groups, 30, "USD"), None);
        assert_eq!(observe(&groups, 99, "USD"), None);
        groups[0].packages.push(row(10, 1099, "USD"));
        assert_eq!(observe(&groups, 10, "USD"), None);
        assert_eq!(observe(&groups, 20, "USD"), Some(2319));
    }

    #[test]
    fn free_price_region_labels_and_free_claim_guards_are_accurate() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            // Unpriced / coming-soon / region-unavailable items never claim "Free".
            assert_eq!(super::item_price_tag(&store::Price::default()), None);

            let base_query = store::query::QueryItem {
                app_id: 730,
                name: "Sample".into(),
                header: String::new(),
                capsule: None,
                price: store::Price { initial: Some(0), final_: Some(0), discount: 0, currency: String::new() },
                formatted_price: None,
                formatted_original: None,
                package_id: None,
                giftable: false,
                review_label: None,
                review_percent: 0,
                review_score: 0,
                review_count: 0,
                platforms: (true, false, false),
                released: 0,
                tags: Vec::new(),
                coming_soon: true,
                release_text: "TBA".into(),
                is_free: false,
                demo: None,
                discount_ends: 0,
            };
            let upcoming = super::query_card(base_query.clone());
            assert_eq!(super::item_price_tag(&upcoming.price), None);

            let mut unpriced_region = base_query.clone();
            unpriced_region.coming_soon = false;
            assert_eq!(super::item_price_tag(&super::query_card(unpriced_region).price), None);

            // Real free game localizes cleanly to "免费".
            let mut free_item = base_query.clone();
            free_item.coming_soon = false;
            free_item.is_free = true;
            assert_eq!(super::item_price_tag(&super::query_card(free_item).price), Some(("免费".into(), None, 0)));

            // Ambiguous raw currency is displayed directly in query rows; legacy cards must not invent an ISO code.
            let mut cny_item = base_query.clone();
            cny_item.coming_soon = false;
            cny_item.package_id = Some(10);
            cny_item.price = store::Price { initial: Some(6800), final_: Some(3400), discount: 50, currency: String::new() };
            cny_item.formatted_price = Some("¥ 34.00".into());
            cny_item.formatted_original = Some("¥ 68.00".into());
            assert_eq!(super::more::result_row_price(&cny_item), Some(("¥ 34.00".into(), Some("¥ 68.00"), 50)));
            let cny_card = super::query_card(cny_item);
            assert!(cny_card.price.currency.is_empty());
            assert_eq!(super::item_price_tag(&cny_card.price), None);

            let mut jpy_item = base_query;
            jpy_item.coming_soon = false;
            jpy_item.package_id = Some(11);
            jpy_item.price = store::Price { initial: Some(198_000), final_: Some(198_000), discount: 0, currency: String::new() };
            jpy_item.formatted_price = Some("¥ 1,980".into());
            assert_eq!(super::more::result_row_price(&jpy_item), Some(("¥ 1,980".into(), None, 0)));
            let jpy_card = super::query_card(jpy_item);
            assert!(jpy_card.price.currency.is_empty());
            assert_eq!(super::item_price_tag(&jpy_card.price), None);
        });

        // Locale normalization rejects blank regions and trims/lowercases valid ones.
        let (_rt, mut store) = offline_store();
        assert!(!store.sync_locale_to("   ".into()));
        assert!(store.sync_locale_to(" CN ".into()));
        assert_eq!(store.locale.0, "cn");

        // Free license claim requires online, signed-in, non-demo account.
        let mut state = client::State::default();
        assert!(!super::can_claim_free(&state));
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "demo".into() });
        assert!(!super::can_claim_free(&state));
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "alice".into() });
        assert!(super::can_claim_free(&state));
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(!super::can_claim_free(&state));
    }

    fn with_ctx<R>(
        state: &client::State,
        tx: &tokio::sync::mpsc::UnboundedSender<client::Command>,
        f: impl FnOnce(&mut extensions::Ctx<'_>) -> R,
    ) -> R {
        with_ctx_actions(state, tx, f).0
    }

    fn with_ctx_actions<R>(
        state: &client::State,
        tx: &tokio::sync::mpsc::UnboundedSender<client::Command>,
        f: impl FnOnce(&mut extensions::Ctx<'_>) -> R,
    ) -> (R, Vec<extensions::Action>) {
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let client = client::Client::from_sender(tx.clone());
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut ctx = extensions::Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        (f(&mut ctx), actions)
    }

    // Use the real Store/Ctx and cache generations. Its current-thread executor is
    // never driven: scheduling is observable as the Loading destination, not an HTTP request.
    #[test]
    fn m29c_store_front_and_search_retry_single_current_slot_without_transport() {
        use std::sync::{Arc, Mutex};
        let (_rt, mut store) = offline_store();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
        state.apply(&client::Event::Link(client::Link::Online));
        state.country = "US".into();
        with_ctx(&state, &tx, |cx| assert!(store.sync_locale(cx)));
        let front = Arc::new(Mutex::new(super::Load::Failed("fixture error".into())));
        store.front = Some(front.clone());
        assert!(with_ctx(&state, &tx, |cx| store.front_for(cx)).unwrap().is_err());
        with_ctx(&state, &tx, |cx| store.retry_front(cx));
        let started = store.front.clone().unwrap();
        assert!(!Arc::ptr_eq(&started, &front));
        assert!(matches!(&*started.lock().unwrap(), super::Load::Loading));
        with_ctx(&state, &tx, |cx| store.retry_front(cx));
        assert!(Arc::ptr_eq(store.front.as_ref().unwrap(), &started));
        let results = Arc::new(Mutex::new(super::Load::Failed("fixture search".into())));
        store.tv_search = Some(("a".into(), results.clone()));
        with_ctx(&state, &tx, |cx| store.retry_search(cx, "b"));
        assert!(Arc::ptr_eq(&store.tv_search.as_ref().unwrap().1, &results));
        with_ctx(&state, &tx, |cx| store.retry_search(cx, "a"));
        let search = store.tv_search.as_ref().unwrap().1.clone();
        assert!(!Arc::ptr_eq(&search, &results));
        assert!(matches!(&*search.lock().unwrap(), super::Load::Loading));
        with_ctx(&state, &tx, |cx| store.retry_search(cx, "a"));
        assert!(Arc::ptr_eq(&store.tv_search.as_ref().unwrap().1, &search));
        state.apply(&client::Event::Link(client::Link::Offline));
        store.front = Some(front.clone());
        with_ctx(&state, &tx, |cx| store.retry_front(cx));
        assert!(Arc::ptr_eq(&front, store.front.as_ref().unwrap()));
        with_ctx(&state, &tx, |cx| assert!(store.search_for(cx, "a").is_none()));
        assert!(store.tv_search.is_none());
        // A same query in the next login cannot revive the previous failed workers.
        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "fixture-b".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 8, epoch: 12 });
        state.apply(&client::Event::Link(client::Link::Online));
        state.country = "US".into();
        store.tv_search = Some(("a".into(), results));
        with_ctx(&state, &tx, |cx| store.retry_front(cx));
        with_ctx(&state, &tx, |cx| store.retry_search(cx, "a"));
        assert!(store.front.is_none() && store.tv_search.is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn big_picture_discovery_queue_survives_multi_frame_ticks_and_advances() {
        let (_rt, mut store) = offline_store();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "alice".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:11});
        state.country = "us".into();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        // Simulate Big Picture running many frames without desktop Store::page().
        store.frames = 100;
        store.drawn_frame = 0;

        // Frame 1: native arrival establishes a visit before requesting state.
        assert!(store.bp_discovery_enter_visit(10));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        assert!(store.discovery_wait && store.discovery_asked.is_some());
        let queue_req=match rx.try_recv(){
            Ok(client::Command::LoadDiscoveryQueueScoped{country,rebuild:false,owner:7,launch_epoch:11,request}) if country=="us"=>request,
            _=>panic!("expected scoped LoadDiscoveryQueue"),
        };
        assert!(rx.try_recv().is_err());
        run_tick(&mut store, &state);

        // Frames 2..=10: registry ticks must not cancel the in-flight discovery queue request
        // or cause duplicate LoadDiscoveryQueue commands.
        for _ in 0..9 {
            assert!(!store.bp_discovery_enter_visit(10));
            assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
            assert!(store.discovery_wait && store.discovery_asked.is_some());
            assert!(rx.try_recv().is_err());
            run_tick(&mut store, &state);
        }

        // Legacy response cannot claim this wait. Current receipt is staged
        // until the next actual discovery draw, then sanitized.
        run_event(&mut store,&state,&client::Event::DiscoveryQueue(Ok(vec![99])));
        assert!(store.discovery_wait);
        run_event(&mut store,&state,&client::Event::DiscoveryQueueScoped{
            owner:7,launch_epoch:11,request:queue_req,result:Ok(vec![0,570,570,730])});
        assert!(store.discovery_wait && store.discovery.is_none());
        assert_eq!(with_ctx(&state,&tx,|ctx|store.bp_discovery_state(ctx)),Some(Ok(vec![570,730])));
        assert!(!store.discovery_wait && store.discovery_asked.is_none());

        // Advance from pos 0 to pos 1 and survive multiple Big Picture ticks before confirmation.
        let card = store.bp_discovery_card(0).expect("loaded first card");
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, card)), None);
        assert!(store.bp_discovery_advancing());
        let skip_req = match rx.try_recv() {
            Ok(client::Command::SkipDiscoveryQueueItem { app_id: 570, owner: 7, request }) => request,
            _ => panic!("expected SkipDiscoveryQueueItem"),
        };
        for _ in 0..5 {
            assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, card)), None);
            assert_eq!(
                with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)),
                Some(Ok(vec![570, 730]))
            );
            assert!(store.bp_discovery_advancing());
            assert!(skip_req.upgrade().is_some());
            run_tick(&mut store, &state);
        }

        let req_arc = skip_req.upgrade().expect("in-flight skip request must stay alive");
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request: req_arc, confirmed: true });
        assert!(store.bp_discovery_advancing());
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, card)), Some(1));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, card)), None);
        assert!(!store.bp_discovery_advancing());

        // Explicit cancel clears wait/asked/late flags immediately as well as skip flags.
        with_ctx(&state, &tx, |ctx| store.bp_discovery_ask(ctx, true));
        assert!(store.discovery_wait && store.discovery_asked.is_some());
        store.discovery_late = true;
        store.bp_discovery_cancel();
        assert!(!store.discovery_wait && store.discovery_asked.is_none() && !store.discovery_late);
        assert!(!store.bp_discovery_advancing());
    }

    fn w42_live_discovery_fixture() -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
        state.apply(&client::Event::Link(client::Link::Online));
        // Switching owner clears the previous account's market. The current
        // account reports its region after login, as it does in the client.
        state.apply(&client::Event::AccountInfo { persona_name: "fixture".into(), country: "us".into() });
        state
    }

    // Present a real scoped queue read through the Store event and draw paths.
    // A raw vector alone does not establish the current locale or card lease.
    fn w42_present_fixture_queue(
        store: &mut super::Store,
        state: &client::State,
        tx: &tokio::sync::mpsc::UnboundedSender<client::Command>,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<client::Command>,
    ) {
        assert!(store.bp_discovery_enter_visit(20));
        assert_eq!(with_ctx(state, tx, |ctx| store.bp_discovery_state(ctx)), None);
        let request = match rx.try_recv() {
            Ok(client::Command::LoadDiscoveryQueueScoped {
                owner: 7, launch_epoch: 11, rebuild: false, country, request,
            }) if country == "us" => request,
            other => panic!("expected the current fixture market read, got {other:?}"),
        };
        run_event(store, state, &client::Event::DiscoveryQueueScoped {
            owner: 7, launch_epoch: 11, request: request.clone(), result: Ok(vec![91, 92]),
        });
        assert!(store.bp_discovery_card(0).is_none(), "staged is not published");
        assert_eq!(with_ctx(state, tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![91, 92])));
        assert!(request.upgrade().is_none());
        assert!(rx.try_recv().is_err());
    }

    // Inspect the private channel, not an actor/service or a user's queue.
    fn w42_discovery_skip_request(
        store: &mut super::Store,
        state: &client::State,
        tx: &tokio::sync::mpsc::UnboundedSender<client::Command>,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<client::Command>,
        card: super::discovery::BpDiscoveryCard,
    ) -> std::sync::Arc<()> {
        assert_eq!(with_ctx(state, tx, |ctx| store.bp_discovery_advance(ctx, card)), None);
        match rx.try_recv() {
            Ok(client::Command::SkipDiscoveryQueueItem { app_id: 91, owner: 7, request }) => {
                request.upgrade().expect("live fixture request")
            }
            other => panic!("expected an exact fixture step, got {other:?}"),
        }
    }

    #[test]
    fn w42_discovery_child_and_same_frame_return_revoke_ready_and_pending() {
        let (_rt, mut store) = offline_store();
        let state = w42_live_discovery_fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        w42_present_fixture_queue(&mut store, &state, &tx, &mut rx);
        let first = store.bp_discovery_card(0).unwrap();
        let request = w42_discovery_skip_request(&mut store, &state, &tx, &mut rx, first);
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request, confirmed: true });
        assert!(store.bp_discovery_advancing());

        // The details opening revokes before the end-of-draw poll, in the
        // same render frame. B returns to the original identity, not its lease.
        store.bp_discovery_cancel();
        assert!(store.bp_discovery_enter_visit(22));
        let returned = store.bp_discovery_card(0).unwrap();
        assert_ne!(first, returned);
        assert_eq!(first.focus_id("details"), returned.focus_id("details"));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, returned)), None);
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, first)), None);
        assert!(rx.try_recv().is_err());

        // Route re-entry alone also fences an old actor receipt when B and
        // another transition occur without missing a render frame.
        let request = w42_discovery_skip_request(&mut store, &state, &tx, &mut rx, returned);
        assert!(store.bp_discovery_enter_visit(24));
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request, confirmed: true });
        let reopened = store.bp_discovery_card(0).unwrap();
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, reopened)), None);
        assert!(!store.bp_discovery_advancing());
    }

    #[test]
    fn w42_discovery_reload_same_app_position_has_a_fresh_one_shot_ticket() {
        let (_rt, mut store) = offline_store();
        let state = w42_live_discovery_fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        w42_present_fixture_queue(&mut store, &state, &tx, &mut rx);
        let before = store.bp_discovery_card(0).unwrap();
        let old = w42_discovery_skip_request(&mut store, &state, &tx, &mut rx, before);
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request: old.clone(), confirmed: true });

        with_ctx(&state, &tx, |ctx| store.bp_discovery_ask(ctx, true));
        let reload = match rx.try_recv() {
            Ok(client::Command::LoadDiscoveryQueueScoped { rebuild: true, owner: 7, launch_epoch: 11, request, .. }) => request,
            _ => panic!("expected scoped reload"),
        };
        assert!(store.bp_discovery_card(0).is_none());
        run_event(&mut store, &state, &client::Event::DiscoveryQueue(Ok(vec![91, 92])));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        run_event(&mut store, &state, &client::Event::DiscoveryQueueScoped {
            owner: 7, launch_epoch: 11, request: reload, result: Ok(vec![91, 92]),
        });
        assert!(store.bp_discovery_card(0).is_none(), "receipt is staged until the queue is drawn");
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![91, 92])));
        let after = store.bp_discovery_card(0).unwrap();
        assert_ne!(before, after);
        assert_ne!(before.focus_id("details"), after.focus_id("details"));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, before)), None);
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, after)), None);
        assert!(rx.try_recv().is_err());

        let request = w42_discovery_skip_request(&mut store, &state, &tx, &mut rx, after);
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request: old, confirmed: true });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, after)), None);
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request: request.clone(), confirmed: true });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, after)), None);
        assert!(rx.try_recv().is_err());
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, after)), Some(1));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, after)), None);
        assert!(rx.try_recv().is_err());
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request, confirmed: true });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, after)), None);
    }

    #[test]
    fn w42_discovery_offline_and_missing_presentations_do_not_consume_ready_steps() {
        let (_rt, mut store) = offline_store();
        let mut state = w42_live_discovery_fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        w42_present_fixture_queue(&mut store, &state, &tx, &mut rx);
        let card = store.bp_discovery_card(0).unwrap();
        let request = w42_discovery_skip_request(&mut store, &state, &tx, &mut rx, card);
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request, confirmed: true });
        assert!(store.bp_discovery_advancing());

        // A presentation gap retains the *same* queue and focus identity,
        // but never its old one-shot authority or a completed step.
        store.frames += 2;
        store.drawn_frame = store.frames; // a different Store page remained visible
        assert!(!store.bp_discovery_enter_visit(20));
        let after_gap = store.bp_discovery_card(0).unwrap();
        assert_ne!(card, after_gap);
        assert_eq!(card.focus_id("details"), after_gap.focus_id("details"));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, card)), None);
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, after_gap)), None);
        assert!(rx.try_recv().is_err());
        assert!(!store.bp_discovery_advancing());

        let request = w42_discovery_skip_request(&mut store, &state, &tx, &mut rx, after_gap);
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request: request.clone(), confirmed: true });
        assert!(store.bp_discovery_advancing());
        let offline = client::Event::Link(client::Link::Offline);
        state.apply(&offline);
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, after_gap)), None);
        assert!(!store.bp_discovery_advancing());
        assert!(store.bp_discovery_card(0).is_none());
        run_event(&mut store, &state, &offline);

        // Reconnection is different: the old queue is not a focus target.
        // A fresh queue receipt is still not a fresh tag-preference receipt.
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 12 });
        assert!(store.bp_discovery_enter_visit(20));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        let fresh = match rx.try_recv() {
            Ok(client::Command::LoadDiscoveryQueueScoped {
                owner: 7, launch_epoch: 12, rebuild: false, country, request,
            }) if country == "us" => request,
            other => panic!("expected fresh non-rebuild read, got {other:?}"),
        };
        run_event(&mut store, &state, &client::Event::DiscoverySkipped { request, confirmed: true });
        run_event(&mut store, &state, &client::Event::DiscoveryQueueScoped {
            owner: 7, launch_epoch: 12, request: fresh, result: Ok(vec![91, 92]),
        });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        assert_eq!(store.discovery, Some(Ok(vec![91, 92])));
        assert_eq!(store.recommendation_preference, super::RecommendationPreference::Awaiting);
        assert!(store.bp_discovery_card(0).is_none());
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_advance(ctx, after_gap)), None);
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_poll_advance(ctx, after_gap)), None);
        assert!(rx.try_recv().is_err());
        assert!(!store.bp_discovery_advancing());
    }

    #[test]
    fn m34y_discovery_unknown_market_cannot_publish_before_current_market_read() {
        let (_rt, mut store) = offline_store();
        let mut state = w42_live_discovery_fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.apply(&client::Event::AccountInfo { persona_name: "fixture".into(), country: String::new() });
        assert!(store.bp_discovery_enter_visit(30));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        let unknown = match rx.try_recv() {
            Ok(client::Command::LoadDiscoveryQueueScoped {
                owner: 7, launch_epoch: 11, rebuild: false, country, request,
            }) if country.is_empty() => request,
            other => panic!("expected unlocalized read, got {other:?}"),
        };
        run_event(&mut store, &state, &client::Event::DiscoveryQueueScoped {
            owner: 7, launch_epoch: 11, request: unknown.clone(), result: Ok(vec![91]),
        });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        assert_eq!(store.discovery, Some(Ok(vec![91])));
        assert!(store.bp_discovery_card(0).is_none());
        assert!(rx.try_recv().is_err());

        state.apply(&client::Event::AccountInfo { persona_name: "fixture".into(), country: "ca".into() });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        let current = match rx.try_recv() {
            Ok(client::Command::LoadDiscoveryQueueScoped {
                owner: 7, launch_epoch: 11, rebuild: false, country, request,
            }) if country == "ca" => request,
            other => panic!("expected a replacement CA read, got {other:?}"),
        };
        assert!(!with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &unknown, &Ok(vec![999]))));
        assert!(store.bp_discovery_card(0).is_none());
        run_event(&mut store, &state, &client::Event::DiscoveryQueueScoped {
            owner: 7, launch_epoch: 11, request: current, result: Ok(vec![92]),
        });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![92])));
        assert!(store.bp_discovery_card(0).is_some());
        assert!(rx.try_recv().is_err(), "no implicit step or rebuild");
    }

    #[test]
    fn w44_discovery_same_frame_visit_retires_a_staged_native_read() {
        let (_rt, mut store) = offline_store();
        let state = w42_live_discovery_fixture();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        assert!(store.bp_discovery_enter_visit(20));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        let old = match rx.try_recv() {
            Ok(client::Command::LoadDiscoveryQueueScoped { request, .. }) => request,
            _ => panic!("expected first scoped read"),
        };
        assert!(with_ctx(&state, &tx, |ctx| store.finish_queue_read(ctx, 7, 11, &old, &Ok(vec![91]))));
        assert!(store.bp_discovery_card(0).is_none(), "receipt is staged until drawing");
        assert!(store.bp_discovery_enter_visit(21));
        assert!(old.upgrade().is_none(), "new visit retires the old read even in the same frame");

        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        let current = match rx.try_recv() {
            Ok(client::Command::LoadDiscoveryQueueScoped { request, .. }) => request,
            _ => panic!("expected new-visit scoped read"),
        };
        run_event(&mut store, &state, &client::Event::DiscoveryQueueScoped {
            owner: 7, launch_epoch: 11, request: old, result: Ok(vec![91]),
        });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        run_event(&mut store, &state, &client::Event::DiscoveryQueueScoped {
            owner: 7, launch_epoch: 11, request: current, result: Ok(vec![92]),
        });
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), Some(Ok(vec![92])));
        assert!(store.bp_discovery_card(0).is_some());
    }

    #[test]
    fn w43_discovery_replacement_cancel_and_login_gate_old_queue_receipts() {
        let (_rt,mut store)=offline_store();
        let mut state=client::State::default();
        state.apply(&client::Event::LoggedIn{steam_id:7,account:"fixture".into()});
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:11});
        state.apply(&client::Event::Link(client::Link::Online));
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();
        let pending=|command:client::Command|match command{
            client::Command::LoadDiscoveryQueueScoped{request,..}=>request,
            _=>panic!("expected scoped queue"),
        };
        let event=|request:std::sync::Weak<()>,epoch:u64,ids:Vec<model::AppId>|
            client::Event::DiscoveryQueueScoped{owner:7,launch_epoch:epoch,request,result:Ok(ids)};
        assert!(store.bp_discovery_enter_visit(20));
        with_ctx(&state,&tx,|ctx|store.bp_discovery_ask(ctx,false));
        let old=pending(rx.try_recv().unwrap());
        with_ctx(&state,&tx,|ctx|store.bp_discovery_ask(ctx,true));
        let rebuilt=pending(rx.try_recv().unwrap());
        assert!(old.upgrade().is_none());
        run_event(&mut store,&state,&event(old,11,vec![99]));
        run_event(&mut store,&state,&event(rebuilt.clone(),10,vec![98]));
        assert_eq!(with_ctx(&state,&tx,|ctx|store.bp_discovery_state(ctx)),None);
        run_event(&mut store,&state,&event(rebuilt.clone(),11,vec![42]));
        // Staged reply during an abandoned visit must never adopt a queue.
        run_tick(&mut store,&state);
        store.drawn_frame=store.frames; // another Store page renders, not discovery
        run_tick(&mut store,&state);
        assert!(rebuilt.upgrade().is_none());
        assert!(store.discovery.is_none());
        assert!(store.bp_discovery_enter_visit(21));
        assert_eq!(with_ctx(&state,&tx,|ctx|store.bp_discovery_state(ctx)),None);
        let current=pending(rx.try_recv().unwrap());
        run_event(&mut store,&state,&event(rebuilt,11,vec![77]));
        let offline=client::Event::Link(client::Link::Offline);
        state.apply(&offline);
        run_event(&mut store,&state,&offline);
        assert!(current.upgrade().is_none());
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:12});
        state.apply(&client::Event::Link(client::Link::Online));
        assert!(store.bp_discovery_enter_visit(22));
        assert_eq!(with_ctx(&state,&tx,|ctx|store.bp_discovery_state(ctx)),None);
        let fresh=pending(rx.try_recv().unwrap());
        run_event(&mut store,&state,&event(current,11,vec![88]));
        run_event(&mut store,&state,&event(fresh.clone(),12,vec![0,5,5,8]));
        run_event(&mut store,&state,&event(fresh,12,vec![123])); // duplicate cannot replace staged result
        assert!(store.discovery.is_none(), "the receipt must be staged until a Discovery draw");
        // A valid queue receipt does not authorize showing recommendations.
        // Reconnect retired the old account preference scope, and this fixture
        // supplies no fresh exclusion readback for epoch 12.
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);
        assert_eq!(store.discovery, Some(Ok(vec![5, 8])));
        assert_eq!(store.recommendation_preference, super::RecommendationPreference::Awaiting);
        assert!(store.bp_discovery_card(0).is_none());
        assert!(!store.discovery_wait);
        with_ctx(&state,&tx,|ctx|store.bp_discovery_ask(ctx,true));
        let cancelled=pending(rx.try_recv().unwrap());
        store.bp_discovery_cancel();
        assert!(cancelled.upgrade().is_none());
        run_event(&mut store,&state,&event(cancelled,12,vec![99]));
        assert!(store.discovery.is_none());
        with_ctx(&state,&tx,|ctx|store.bp_discovery_ask(ctx,true));
        let expired=pending(rx.try_recv().unwrap());
        store.discovery_asked=Some(std::time::Instant::now()-std::time::Duration::from_secs(31));
        run_event(&mut store,&state,&event(expired.clone(),12,vec![99]));
        assert!(matches!(with_ctx(&state,&tx,|ctx|store.bp_discovery_state(ctx)),Some(Err(_))));
        assert!(expired.upgrade().is_none() && store.discovery_late);
    }

    #[test]
    fn discovery_queue_fast_fails_offline_without_waiting_and_recovers_online() {
        let (_rt, mut store) = offline_store();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        // Signed-out / offline account fails immediately instead of waiting 30s.
        let mut state = client::State::default();
        let offline_res = with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx));
        assert_eq!(
            offline_res,
            Some(Err(i18n::t!("Offline. Connect to load your discovery queue.").to_string()))
        );
        assert!(!store.discovery_wait && store.discovery_asked.is_none() && !store.discovery_late);
        assert!(rx.try_recv().is_err());

        // Signed-in account with Link::Offline also fast-fails on retry.
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "alice".into() });
        state.apply(&client::Event::Link(client::Link::Offline));
        with_ctx(&state, &tx, |ctx| store.bp_discovery_ask(ctx, false));
        assert_eq!(
            with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)),
            Some(Err(i18n::t!("Offline. Connect to load your discovery queue.").to_string()))
        );
        assert!(!store.discovery_wait && rx.try_recv().is_err());

        // Once back online, retrying dispatches a fresh exact request and enters loading state.
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:12});
        state.country = "cn".into();
        with_ctx(&state, &tx, |ctx| store.bp_discovery_ask(ctx, false));
        assert!(store.discovery_wait && store.discovery_asked.is_some());
        assert!(matches!(
            rx.try_recv(),
            Ok(client::Command::LoadDiscoveryQueueScoped { country, rebuild: false, owner:7, launch_epoch:12, .. }) if country == "cn"
        ));
        assert_eq!(with_ctx(&state, &tx, |ctx| store.bp_discovery_state(ctx)), None);

        // Offline demo account still loads DEMO_QUEUE immediately.
        let mut demo_state = client::State::default();
        demo_state.apply(&client::Event::LoggedIn { steam_id: 0, account: "demo".into() });
        demo_state.apply(&client::Event::Link(client::Link::Offline));
        let (_rt2, mut demo_store) = offline_store();
        let demo_queue = with_ctx(&demo_state, &tx, |ctx| demo_store.bp_discovery_state(ctx));
        assert!(matches!(demo_queue, Some(Ok(q)) if !q.is_empty()));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn desktop_discovery_page_url_and_background_respect_projection_and_mature_gate() {
        let (_rt, mut store) = offline_store();
        let seed_details = |store: &mut super::Store, id: model::AppId, descriptors: Vec<u32>| {
            store.set_details_slot(
                id,
                std::sync::Arc::new(std::sync::Mutex::new(super::Load::Ready(
                    std::sync::Arc::new(super::Details {
                        app_id: id,
                        name: format!("Synthetic App {id}"),
                        background: format!("https://example.invalid/bg/{id}.jpg"),
                        content_descriptors: descriptors.clone(),
                        ..Default::default()
                    }),
                ))),
            );
            store.ratings.lock().unwrap().insert(id, descriptors);
        };
        seed_details(&mut store, 91, vec![]);
        seed_details(&mut store, 92, vec![3]);

        store.view = super::View::Discovery(0);
        store.discovery = Some(Ok(vec![91, 92]));
        store.discovery_visible = Some(vec![92]);

        // Pending, waiting, or timed-out queues never leak excluded or stale cards.
        store.discovery_projection_pending = true;
        assert_eq!(store.page_url(7), "https://store.steampowered.com/explore/");
        assert_eq!(store.page_background_url(), None);
        store.discovery_projection_pending = false;
        store.discovery_wait = true;
        assert_eq!(store.page_url(7), "https://store.steampowered.com/explore/");
        assert_eq!(store.page_background_url(), None);
        store.discovery_wait = false;
        store.discovery_late = true;
        assert_eq!(store.page_url(7), "https://store.steampowered.com/explore/");
        assert_eq!(store.page_background_url(), None);
        store.discovery_late = false;

        // Filtered queue exposes the projected card's URL, but hides background
        // art while the mature content gate is active.
        assert_eq!(store.page_url(7), "https://store.steampowered.com/app/92/");
        assert_eq!(store.page_background_url(), None);

        // Once explicitly allowed in this session, background art belongs to 92.
        store.allowed.insert(92);
        assert_eq!(
            store.page_background_url().as_deref(),
            Some("https://example.invalid/bg/92.jpg")
        );

        // Empty projected queue falls back to /explore/ with no background art.
        store.discovery_visible = Some(vec![]);
        assert_eq!(store.page_url(7), "https://store.steampowered.com/explore/");
        assert_eq!(store.page_background_url(), None);

        // App view keeps the same mature-content background gate.
        store.view = super::View::App(92);
        store.allowed.remove(&92);
        assert_eq!(store.page_background_url(), None);
        store.allowed.insert(92);
        assert_eq!(
            store.page_background_url().as_deref(),
            Some("https://example.invalid/bg/92.jpg")
        );
    }

    #[test]
    fn bp_wishlist_batch_normalizes_and_bounds_chunk_requests() {
        let mut raw = vec![0, 570, 730, 570, 0, 440];
        for id in 1000..1305 {
            raw.push(id);
        }
        let normalized = super::normalize_wishlist_batch_ids(&raw);
        assert!(!normalized.contains(&0));
        assert_eq!(normalized.len(), 308);
        assert!(normalized.windows(2).all(|w| w[0] < w[1]));
        let chunks = normalized.chunks(50).count();
        assert_eq!(chunks, 7, "308 wishlisted apps must hydrate in <= ceil(N/50) batches");
    }

    fn fake_wishlist_item(app_id: super::AppId) -> store::query::QueryItem {
        store::query::QueryItem {
            app_id,
            name: format!("App {app_id}"),
            header: String::new(),
            capsule: None,
            price: store::Price::default(),
            formatted_price: Some("$9.99".into()),
            formatted_original: None,
            package_id: None,
            giftable: false,
            review_label: None,
            review_percent: 0,
            review_score: 0,
            review_count: 0,
            platforms: (true, false, true),
            released: 0,
            tags: Vec::new(),
            coming_soon: false,
            release_text: String::new(),
            is_free: false,
            demo: None,
            discount_ends: 0,
        }
    }

    #[test]
    fn wishlist_rank_ids_preserve_order_and_progressive_cache_handles_chunks_and_cancellation() {
        let rank_ids = super::normalize_wishlist_rank_ids(&[0, 900, 42, 900, 0, 777, 42]);
        assert_eq!(rank_ids, vec![900, 42, 777]);
        assert_eq!(
            super::normalize_wishlist_batch_ids(&[900, 42, 777]),
            super::normalize_wishlist_batch_ids(&[777, 900, 42])
        );

        let fake_item = fake_wishlist_item;

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = client::State::default();
        let (_rt, mut store) = offline_store();
        crate::builtin::with_language(i18n::Lang::English, || {
            assert!(with_ctx(&state, &tx, |ctx| store.sync_locale(ctx)));
            let epoch_before = store.fetch_epoch.load(std::sync::atomic::Ordering::Acquire);

            let progress = std::sync::Arc::new(std::sync::Mutex::new(super::WishItemsProgress::new(3)));
            let weak = std::sync::Arc::downgrade(&progress);
            let cache_key = super::normalize_wishlist_batch_ids(&[900, 42, 777]);
            store.wish_items = Some((cache_key.clone(), progress.clone()));

            // Chunk 1 arrives: bp_wishlist_items exposes partial results while done == false.
            assert!(progress.lock().unwrap().push_chunk(vec![fake_item(900), fake_item(42)]));
            let snap1 = with_ctx(&state, &tx, |ctx| store.bp_wishlist_items(ctx, &[900, 42, 777]))
                .expect("locale ready");
            assert_eq!(snap1.items.len(), 2);
            assert_eq!(snap1.total_requested, 3);
            assert!(!snap1.done);
            assert!(snap1.error.is_none());

            // Reordering wishlist entries reuses the shared sorted cache key & cached Arc snapshot.
            let snap_reordered = with_ctx(&state, &tx, |ctx| store.bp_wishlist_items(ctx, &[777, 900, 42]))
                .expect("locale ready");
            assert!(std::sync::Arc::ptr_eq(&snap1.items, &snap_reordered.items));

            // A late failure keeps the independently usable first page plus a retryable error.
            { let mut p = super::WishItemsProgress::new(2);
              p.push_chunk(vec![fake_item(900)]);
              p.finish(Err(store::Error::NotFound(42)));
              let partial = p.batch();
              assert!(partial.done && partial.error.is_some());
              assert_eq!(partial.items[0].app_id, 900); }

            // Bumping fetch_epoch invalidates stale in-flight tasks.
            let epoch_after = store.bump_fetch_epoch();
            assert_ne!(epoch_after, epoch_before);

            // Going offline cancels in-flight (!done) wishlist hydration and releases the strong Arc.
            drop(progress);
            assert_eq!(weak.strong_count(), 1);
            store.cancel_transient_on_offline();
            assert!(store.wish_items.is_none());
            assert_eq!(weak.strong_count(), 0);

            // Retry is an online action; the earlier cancellation set online=false.
            store.online = true;
            // Duplicate retry while hydrating must not cancel or re-enqueue.
            let progress2 = std::sync::Arc::new(std::sync::Mutex::new(super::WishItemsProgress::new(2)));
            let weak2 = std::sync::Arc::downgrade(&progress2);
            store.wish_items = Some((cache_key.clone(), progress2));
            assert_eq!(weak2.strong_count(), 1);
            store.bp_retry_wishlist_items();
            assert_eq!(weak2.strong_count(), 1);
            { let p = weak2.upgrade().unwrap(); let mut p = p.lock().unwrap();
              p.done = true; p.error = Some("interrupted".into()); }
            store.bp_retry_wishlist_items();
            assert_eq!(weak2.strong_count(), 0);

            // Completed (done == true) wishlist cache survives offline transitions.
            let progress3 = std::sync::Arc::new(std::sync::Mutex::new(super::WishItemsProgress::new(1)));
            progress3.lock().unwrap().finish(Ok(vec![fake_item(900)]));
            store.wish_items = Some((cache_key, progress3));
            store.cancel_transient_on_offline();
            assert!(store.wish_items.is_some());
        });
    }

    #[test]
    fn m30a_wishlist_partial_retry_keeps_exact_observed_cards_and_retires_old_scope() {
        use extensions::Extension;
        use super::{Store, WishItemsRead, WishlistItemsBatch, native_query_offer};

        fn take_read(store: &mut Store, ids: &[super::AppId]) -> WishItemsRead {
            let reads = store.wish_test_reads.as_mut().expect("synthetic browse transport");
            assert_eq!(reads.len(), 1, "one provider request per explicit attempt");
            let (requested, read) = reads.pop().unwrap();
            assert_eq!(requested, ids);
            read
        }

        fn offer(batch: &WishlistItemsBatch, id: super::AppId) -> Option<(String, u8)> {
            batch.items.iter().find(|item| item.app_id == id).and_then(native_query_offer)
        }

        let ids = [900, 42, 777];
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = client::State::default();
        state.country = "US".into();
        let read_frame = |store: &mut Store, state: &client::State, ids: &[super::AppId]| {
            let (batch, actions) = with_ctx_actions(state, &tx, |ctx| store.bp_wishlist_items(ctx, ids));
            assert!(actions.is_empty());
            batch.expect("market and language resolved")
        };
        let (_rt, mut store) = offline_store();
        store.wish_test_reads = Some(Vec::new());
        store.online = true;

        // The native On sale filter only registers a card with a positive
        // discount. Check its real quote projection and stable AppID each frame.
        let mut sale = fake_wishlist_item(900);
        sale.price.discount = 50;
        let regular = fake_wishlist_item(42);
        let mut unknown = fake_wishlist_item(777);
        unknown.formatted_price = None;
        let known_cards = |batch: &WishlistItemsBatch| {
            assert_eq!(batch.total_requested, ids.len());
            assert_eq!(offer(batch, 900), Some(("$9.99".into(), 50)));
            assert_eq!(offer(batch, 42), Some(("$9.99".into(), 0)));
            let sale_rows = batch.items.iter().filter_map(|it|
                native_query_offer(it).filter(|(_, discount)| *discount > 0).map(|_| it.app_id))
                .collect::<Vec<_>>();
            assert_eq!(sale_rows.first(), Some(&900), "the focused sale card remains registered");
        };

        let before_locale = crate::builtin::with_language(i18n::Lang::English, || {
            assert!(read_frame(&mut store, &state, &ids).items.is_empty());
            let original = take_read(&mut store, &ids);
            original.publish(vec![sale.clone(), regular.clone(), unknown.clone()]);
            let first = read_frame(&mut store, &state, &ids);
            known_cards(&first);
            assert_eq!(offer(&first, 777), None);
            original.finish(Err(store::Error::NotFound(777)));

            store.bp_retry_wishlist_items();
            store.bp_retry_wishlist_items();
            let retry = read_frame(&mut store, &state, &[42, 900, 777, 900]);
            known_cards(&retry);
            assert!(!retry.done && retry.error.is_none() && offer(&retry, 777).is_none());
            let failed = take_read(&mut store, &[777]);
            assert!(original.cancelled(), "previous attempt cannot publish to the new slot");
            original.publish(vec![fake_wishlist_item(777)]);
            store.bp_retry_wishlist_items();
            let delayed = read_frame(&mut store, &state, &ids);
            assert!(std::sync::Arc::ptr_eq(&retry.items, &delayed.items));
            assert!(store.wish_test_reads.as_ref().unwrap().is_empty());
            failed.finish(Err(store::Error::NotFound(777)));
            let still_partial = read_frame(&mut store, &state, &ids);
            known_cards(&still_partial);
            assert!(still_partial.done && still_partial.error.is_some());
            assert_eq!(offer(&still_partial, 777), None);

            store.bp_retry_wishlist_items();
            known_cards(&read_frame(&mut store, &state, &ids));
            let next = take_read(&mut store, &[777]);
            let mut returned = fake_wishlist_item(777);
            returned.price.discount = 20;
            next.publish(vec![returned.clone()]);
            let late = read_frame(&mut store, &state, &ids);
            known_cards(&late);
            assert_eq!(offer(&late, 777), Some(("$9.99".into(), 20)));
            next.finish(Ok(vec![returned]));
            let complete = read_frame(&mut store, &state, &ids);
            known_cards(&complete);
            assert!(complete.done && complete.error.is_none() && complete.items.len() == 3);
            store.bp_retry_wishlist_items();
            assert!(read_frame(&mut store, &state, &ids).done);
            assert!(store.wish_test_reads.as_ref().unwrap().is_empty());

            // Retained receipts can age out even without a new press. Simulate
            // the exact TTL edge without sleeping or running a network runtime.
            let (_, slot) = store.wish_items.as_ref().unwrap();
            slot.lock().unwrap().observed_at.insert(
                900, super::Instant::now() - super::WISHLIST_RETRY_QUOTE_TTL);
            let expired = read_frame(&mut store, &state, &ids);
            assert_eq!(offer(&expired, 900), None);
            assert_eq!(offer(&expired, 42), Some(("$9.99".into(), 0)));

            store.bp_retry_wishlist_items();
            assert_eq!(offer(&read_frame(&mut store, &state, &ids), 900), None);
            let before_leave = take_read(&mut store, &[900]);
            for _ in 0..3 { with_ctx(&state, &tx, |ctx| store.tick(ctx)); }
            assert!(before_leave.cancelled());
            before_leave.publish(vec![sale.clone()]);
            assert!(read_frame(&mut store, &state, &ids).items.is_empty());
            let before_apps = take_read(&mut store, &ids);
            before_apps.publish(vec![sale.clone(), regular.clone()]);
            before_apps.finish(Err(store::Error::NotFound(777)));
            store.bp_retry_wishlist_items();
            assert!(read_frame(&mut store, &state, &[900, 42, 778]).items.is_empty());
            let before_market = take_read(&mut store, &[900, 42, 778]);
            assert!(before_apps.cancelled());

            before_market.publish(vec![sale.clone(), regular.clone()]);
            before_market.finish(Err(store::Error::NotFound(778)));
            store.bp_retry_wishlist_items();
            known_cards(&read_frame(&mut store, &state, &[900, 42, 778]));
            let before_aba = take_read(&mut store, &[778]);
            store.observe_wishlist_market("CN", None);
            store.observe_wishlist_market("US", None);
            before_aba.publish(vec![fake_wishlist_item(778)]);
            before_aba.finish(Ok(Vec::new()));
            assert!(before_aba.cancelled());
            assert!(read_frame(&mut store, &state, &[900, 42, 778]).items.is_empty());
            let before_disconnect = take_read(&mut store, &[900, 42, 778]);

            store.cancel_transient_on_offline();
            before_disconnect.publish(vec![sale.clone()]);
            assert!(before_disconnect.cancelled());
            let offline = read_frame(&mut store, &state, &ids);
            assert!(offline.items.is_empty() && offline.done && offline.error.is_some());
            store.online = true;
            assert!(read_frame(&mut store, &state, &ids).items.is_empty());
            let prior_owner = take_read(&mut store, &ids);
            prior_owner.publish(vec![sale.clone()]);
            state.steam_id = 76561197960265735;
            state.launch_epoch = 11;
            assert!(read_frame(&mut store, &state, &ids).items.is_empty());
            assert!(prior_owner.cancelled());
            let prior_locale = take_read(&mut store, &ids);
            prior_locale.publish(vec![sale.clone(), regular.clone()]);
            prior_locale
        });
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert!(read_frame(&mut store, &state, &ids).items.is_empty());
            assert!(before_locale.cancelled());
            before_locale.finish(Ok(vec![sale.clone()]));
            let chinese = take_read(&mut store, &ids);
            chinese.publish(vec![sale, regular]);
            chinese.finish(Err(store::Error::NotFound(777)));
            store.bp_retry_wishlist_items();
            let partial = read_frame(&mut store, &state, &ids);
            known_cards(&partial);
            assert_eq!(offer(&partial, 777), None);
            take_read(&mut store, &[777]);
        });
        assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    }


    #[test]
    fn bp_discovery_ignore_and_follow_work_in_demo_and_online() {
        crate::builtin::with_language(i18n::Lang::English, check_bp_discovery_ignore_and_follow);
    }

    fn check_bp_discovery_ignore_and_follow() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut demo_state = client::State::default();
        demo_state.account = "demo".into();
        let (_rt, mut store) = offline_store();

        // Real discovery actions are bound to a current presented queue;
        // initialize it before the original follow assertion.
        store.bp_discovery_enter_visit(1);
        with_ctx(&demo_state, &tx, |ctx| store.bp_discovery_state(ctx));
        assert!(!with_ctx(&demo_state, &tx, |ctx| store.bp_discovery_is_followed(ctx, 1145360)));
        let followed = with_ctx(&demo_state, &tx, |ctx| store.bp_discovery_toggle_follow(ctx, 1145360));
        assert_eq!(followed, Some(true));
        assert!(with_ctx(&demo_state, &tx, |ctx| store.bp_discovery_is_followed(ctx, 1145360)));

        // Ignoring in demo mode marks ignored and advances immediately to pos + 1.
        assert!(!store.bp_discovery_enter_visit(1));
        with_ctx(&demo_state, &tx, |ctx| store.bp_discovery_state(ctx));
        let demo_card = store.bp_discovery_card(0).expect("loaded demo card");
        let (next, actions) = with_ctx_actions(&demo_state, &tx, |ctx| store.bp_discovery_ignore_and_advance(ctx, demo_card));
        assert_eq!(next, Some(1));
        assert!(matches!(actions.as_slice(), [extensions::Action::Toast(msg)] if msg == i18n::t!("Not interested")));
        assert!(with_ctx(&demo_state, &tx, |ctx| store.bp_discovery_is_ignored(ctx, 1145360)));
        assert!(store.bp_discovery_enter_visit(2)); // deliberate return to the card
        let demo_card = store.bp_discovery_card(0).unwrap();
        let (next, actions) = with_ctx_actions(&demo_state, &tx, |ctx| store.bp_discovery_ignore_and_advance(ctx, demo_card));
        assert_eq!(next, None);
        assert!(matches!(actions.as_slice(), [extensions::Action::Toast(msg)] if msg == i18n::t!("Interested again")));
        assert!(!with_ctx(&demo_state, &tx, |ctx| store.bp_discovery_is_ignored(ctx, 1145360)));
        assert!(rx.try_recv().is_err());

        // Online mode emits real Command::FollowApp and Command::IgnoreApp + SkipDiscoveryQueueItem.
        let mut online_state = client::State::default();
        online_state.apply(&client::Event::LoggedIn {
            steam_id: 76561198000000001,
            account: "alice".into(),
        });
        online_state.apply(&client::Event::Link(client::Link::Online));
        let (_rt2, mut online_store) = offline_store();
        online_store.replace_discovery_queue(Some(Ok(vec![11,12,413150])));
        online_store.bp_discovery_enter_visit(1);

        assert_eq!(
            with_ctx(&online_state, &tx, |ctx| online_store.bp_discovery_toggle_follow(ctx, 413150)),
            Some(true)
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(client::Command::FollowApp { app_id: 413150, follow: true })
        ));

        online_store.replace_discovery_queue(Some(Ok(vec![11, 12, 413150])));
        assert!(online_store.bp_discovery_enter_visit(2));
        let online_card = online_store.bp_discovery_card(2).expect("loaded fixture card");
        let (pending, actions) = with_ctx_actions(&online_state, &tx, |ctx| {
            online_store.bp_discovery_ignore_and_advance(ctx, online_card)
        });
        assert_eq!(pending, None);
        assert!(actions.is_empty());
        assert!(matches!(
            rx.try_recv(),
            Ok(client::Command::IgnoreApp { app_id: 413150, ignore: true })
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(client::Command::SkipDiscoveryQueueItem { app_id: 413150, .. })
        ));
        assert!(rx.try_recv().is_err());

        // Use a fresh queue so a pending skip cannot mask an unwanted second skip.
        online_store.bp_discovery_cancel();
        assert!(online_store.bp_discovery_enter_visit(2));
        let online_card = online_store.bp_discovery_card(2).expect("same card, new visit");
        online_state.ignored_apps.insert(413150);
        let (next, actions) = with_ctx_actions(&online_state, &tx, |ctx| {
            online_store.bp_discovery_ignore_and_advance(ctx, online_card)
        });
        assert_eq!(next, None);
        assert!(actions.is_empty());
        assert!(matches!(rx.try_recv(), Ok(client::Command::IgnoreApp { app_id: 413150, ignore: false })));
        assert!(rx.try_recv().is_err());

        // An offline preference request fails before a queue step exists.
        online_state.apply(&client::Event::Link(client::Link::Offline));
        let (next, actions) = with_ctx_actions(&online_state, &tx, |ctx| {
            online_store.bp_discovery_ignore_and_advance(ctx, online_card)
        });
        assert_eq!(next, None);
        assert!(matches!(actions.as_slice(), [extensions::Action::Toast(msg)] if msg == i18n::t!("You're offline")));
        assert!(!online_store.bp_discovery_advancing());
        assert!(rx.try_recv().is_err());

        // After a fresh online ignore is dispatched, the queue-step feedback
        // belongs only to its exact receipt. A stale success cannot advance it.
        online_state.apply(&client::Event::Link(client::Link::Online));
        online_state.ignored_apps.remove(&413150);
        let (next, actions) = with_ctx_actions(&online_state, &tx, |ctx| {
            online_store.bp_discovery_ignore_and_advance(ctx, online_card)
        });
        assert_eq!(next, None);
        assert!(actions.is_empty());
        assert!(matches!(
            rx.try_recv(),
            Ok(client::Command::IgnoreApp { app_id: 413150, ignore: true })
        ));
        let request = match rx.try_recv() {
            Ok(client::Command::SkipDiscoveryQueueItem { app_id: 413150, request, .. }) => {
                request.upgrade().expect("the step is still pending")
            }
            other => panic!("expected a queue step, got {other:?}"),
        };
        let stale = client::Event::DiscoverySkipped { request: std::sync::Arc::new(()), confirmed: true };
        assert!(run_event(&mut online_store, &online_state, &stale).is_empty());
        assert!(online_store.bp_discovery_advancing());
        assert_eq!(with_ctx(&online_state, &tx, |ctx| online_store.bp_discovery_poll_advance(ctx, online_card)), None);

        let rejected = client::Event::DiscoverySkipped { request: request.clone(), confirmed: false };
        let actions = run_event(&mut online_store, &online_state, &rejected);
        assert!(matches!(actions.as_slice(), [extensions::Action::Toast(msg)] if msg == i18n::t!("Steam didn't confirm this queue step. Try again.")));
        let late = client::Event::DiscoverySkipped { request, confirmed: true };
        assert!(run_event(&mut online_store, &online_state, &late).is_empty());
        assert!(!online_store.bp_discovery_advancing());
        assert_eq!(with_ctx(&online_state, &tx, |ctx| online_store.bp_discovery_poll_advance(ctx, online_card)), None);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn store_gallery_visible_media_lifetime() {
        use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Stroke, pos2, vec2};
        use std::collections::HashSet;
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        struct MediaLoadWitness {
            uris: Mutex<Vec<String>>,
        }
        impl MediaLoadWitness {
            fn record(&self, uri: &str) {
                self.uris.lock().unwrap().push(uri.to_owned());
            }
            fn take_bases(&self) -> HashSet<String> {
                self.uris
                    .lock()
                    .unwrap()
                    .drain(..)
                    .map(|uri| uri.split('#').next().unwrap_or(&uri).to_owned())
                    .collect()
            }
        }
        impl egui::load::BytesLoader for MediaLoadWitness {
            fn id(&self) -> &str {
                "m29j-store-gallery-visible-media-bytes"
            }
            fn load(&self, _: &egui::Context, uri: &str) -> egui::load::BytesLoadResult {
                self.record(uri);
                Err(egui::load::LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }
        impl egui::load::ImageLoader for MediaLoadWitness {
            fn id(&self) -> &str {
                "m29j-store-gallery-visible-media-image"
            }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::load::SizeHint) -> egui::load::ImageLoadResult {
                self.record(uri);
                Ok(egui::load::ImagePoll::Pending { size: None })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }
        impl egui::load::TextureLoader for MediaLoadWitness {
            fn id(&self) -> &str {
                "m29j-store-gallery-visible-media-texture"
            }
            fn load(
                &self,
                _: &egui::Context,
                uri: &str,
                _: egui::TextureOptions,
                _: egui::load::SizeHint,
            ) -> egui::load::TextureLoadResult {
                self.record(uri);
                Ok(egui::load::TexturePoll::Pending { size: None })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }

        fn find_selected_thumb_in(clip: Rect, shape: &Shape) -> Option<(Rect, Rect)> {
            match shape {
                Shape::Rect(rect)
                    if rect.stroke == Stroke::new(2.0, egui::Color32::WHITE)
                        && (rect.rect.width() - super::STRIP_THUMB_W).abs() <= 4.0
                        && (rect.rect.height() - super::STRIP_THUMB_H).abs() <= 4.0 =>
                {
                    Some((clip, rect.rect))
                }
                Shape::Vec(shapes) => shapes.iter().find_map(|child| find_selected_thumb_in(clip, child)),
                _ => None,
            }
        }
        fn find_selected_thumb(shapes: &[egui::epaint::ClippedShape]) -> Option<(Rect, Rect)> {
            shapes
                .iter()
                .find_map(|clipped| find_selected_thumb_in(clipped.clip_rect, &clipped.shape))
        }

        let (_rt, mut store) = offline_store();
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let witness = Arc::new(MediaLoadWitness::default());
        ctx.add_bytes_loader(witness.clone());
        ctx.add_image_loader(witness.clone());
        ctx.add_texture_loader(witness.clone());

        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "alice".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.country = "us".into();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        let tr_thumb = |i: usize| format!("https://example.invalid/m29j/tr-{i}.jpg");
        let shot_thumb = |i: usize| format!("https://example.invalid/m29j/shot-{i}-thumb.jpg");
        let shot_full = |i: usize| format!("https://example.invalid/m29j/shot-{i}-full.jpg");
        let header_url = "https://example.invalid/m29j/header.jpg".to_string();

        let trailers = vec![
            store::browse::Trailer {
                name: "Trailer 0".into(),
                thumbnail: tr_thumb(0),
                hls: Some("https://example.invalid/m29j/tr-0.m3u8".into()),
                micro_mp4: None,
            },
            store::browse::Trailer {
                name: "Trailer 1".into(),
                thumbnail: tr_thumb(1),
                hls: None,
                micro_mp4: Some("https://example.invalid/m29j/tr-1.mp4".into()),
            },
        ];
        let screenshots: Vec<store::Screenshot> = (0..24)
            .map(|i| store::Screenshot { thumb: shot_thumb(i), full: shot_full(i) })
            .collect();
        let total = trailers.len() + screenshots.len();
        assert_eq!(total, 26);

        let details = super::Details {
            app_id: 42,
            name: "Visible Media Fixture".into(),
            short_description: "Long description text for narrow vertical scroll. ".repeat(12),
            about: vec![store::html::Block::Paragraph(vec![(
                "Extended product description body for vertical scrolling regression. ".repeat(40),
                false,
            )])],
            header: header_url.clone(),
            is_free: true,
            screenshots,
            ..Default::default()
        };
        let browse = super::BrowseInfo { app_id: 42, trailers, ..Default::default() };
        store.set_details_slot(42, Arc::new(Mutex::new(super::Load::Ready(Arc::new(details)))));
        store.browse.insert(42, Arc::new(Mutex::new(super::Load::Ready(Arc::new(browse)))));

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(460.0, 560.0));
        let theme = ui::Theme::default();
        let mut now = 0.0_f64;
        let pointer = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let mut render = |store: &mut super::Store,
                          state: &client::State,
                          scroll_y: Option<f32>,
                          events: Vec<Event>|
         -> (HashSet<String>, Option<(Rect, Rect)>) {
            now += 0.05;
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    time: Some(now),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let mut scroll = egui::ScrollArea::vertical()
                        .id_salt("m29j-store-gallery-vscroll")
                        .auto_shrink([false, false]);
                    if let Some(y) = scroll_y {
                        scroll = scroll.vertical_scroll_offset(y);
                    }
                    scroll.show(ui, |ui| {
                        with_ctx(state, &tx, |ext| {
                            store.app_page(ui, &theme, ext, 42);
                        });
                        ui.add_space(1500.0);
                    });
                },
            );
            let selected = find_selected_thumb(&out.shapes);
            crate::test_textures::finish_frame(&ctx, &mut out);
            (witness.take_bases(), selected)
        };

        // 1. Narrow window with 26 media items: initial render loads only visible
        // strip items and never triggers first-frame requests for offscreen shots.
        let (seen, selected) = render(&mut store, &state, Some(0.0), vec![]);
        assert!(store.trailer.is_some() && store.trailer_drawn);
        assert_eq!(store.shot, 0);
        assert_eq!(store.shot_centered, Some(0));
        let (strip_clip, thumb0_rect) = selected.expect("selected item 0 must be painted inside strip");
        assert!(strip_clip.width() < 360.0);
        assert!(thumb0_rect.left() >= strip_clip.left() - 4.0 && thumb0_rect.right() <= strip_clip.right() + 4.0);
        assert!(seen.contains(&tr_thumb(0)));
        assert!(seen.contains(&tr_thumb(1)));
        assert!(seen.contains(&shot_thumb(0)));
        for offscreen in 1..24 {
            assert!(!seen.contains(&shot_thumb(offscreen)), "offscreen thumb {offscreen} requested on initial frame");
            assert!(!seen.contains(&shot_full(offscreen)), "offscreen full {offscreen} requested on initial frame");
        }
        assert!(!seen.contains(&shot_full(0)));
        run_tick(&mut store, &state);
        assert!(store.trailer.is_some(), "visible trailer survives frame tick");

        // 2. Vertical scroll past main media during ordinary playback releases
        // the trailer immediately and makes no offscreen media image requests.
        let (scrolled_seen, scrolled_selected) = render(&mut store, &state, Some(800.0), vec![]);
        assert!(store.trailer.is_none() && !store.trailer_drawn, "ordinary playback must release offscreen");
        assert!(scrolled_selected.is_none());
        assert!(scrolled_seen.is_empty(), "scrolled-out gallery and header must not request images: {scrolled_seen:?}");
        run_tick(&mut store, &state);
        assert!(store.trailer.is_none());

        // Scrolling back restores ordinary playback.
        let (_back_seen, _) = render(&mut store, &state, Some(0.0), vec![]);
        assert!(store.trailer.is_some() && store.trailer_drawn);
        run_tick(&mut store, &state);
        assert!(store.trailer.is_some());

        // 3. Explicit fullscreen intent survives vertical scroll out of main
        // media across frame ticks, then releases when fullscreen exits or goes offline.
        store.trailer.as_mut().expect("active trailer").1.fullscreen = true;
        for _ in 0..2 {
            let (fs_seen, fs_selected) = render(&mut store, &state, Some(800.0), vec![]);
            assert!(store.trailer.as_ref().is_some_and(|(_, p)| p.fullscreen), "fullscreen trailer must not stop when main scrolls out");
            assert!(store.trailer_drawn);
            assert!(fs_selected.is_none());
            assert!(!fs_seen.contains(&tr_thumb(1)));
            assert!(!fs_seen.contains(&header_url));
            for offscreen in 0..24 {
                assert!(!fs_seen.contains(&shot_thumb(offscreen)));
                assert!(!fs_seen.contains(&shot_full(offscreen)));
            }
            run_tick(&mut store, &state);
            assert!(store.trailer.as_ref().is_some_and(|(_, p)| p.fullscreen), "fullscreen trailer must survive tick");
        }

        // Exiting fullscreen via Escape while main is still scrolled out releases playback immediately.
        let escape = Event::Key {
            key: Key::Escape,
            physical_key: Some(Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let _ = render(&mut store, &state, Some(800.0), vec![escape]);
        assert!(store.trailer.is_none() && !store.trailer_drawn, "exiting fullscreen offscreen must release playback");
        run_tick(&mut store, &state);
        assert!(store.trailer.is_none());

        // Going offline stops even an active fullscreen trailer.
        let _ = render(&mut store, &state, Some(0.0), vec![]);
        store.trailer.as_mut().expect("active trailer").1.fullscreen = true;
        state.apply(&client::Event::Link(client::Link::Offline));
        let _ = render(&mut store, &state, Some(800.0), vec![]);
        assert!(store.trailer.is_none() && !store.trailer_drawn);
        state.apply(&client::Event::Link(client::Link::Online));

        // 4. Forward scroll, backward scroll, jump to last item via left arrow,
        // and clicking a visible strip item keep selection centered and clipped.
        let _ = render(&mut store, &state, Some(0.0), vec![]);
        assert_eq!(store.shot, 0);

        // Step forward to middle screenshot (gallery index 12 -> screenshot 10).
        store.step_shot(12, total);
        let (mid_seen, mid_selected) = render(&mut store, &state, Some(0.0), vec![]);
        assert_eq!(store.shot, 12);
        assert_eq!(store.shot_centered, Some(12));
        assert!(store.trailer.is_none());
        let (mid_clip, mid_rect) = mid_selected.expect("middle item must be visible and selected");
        assert!((mid_rect.center().x - mid_clip.center().x).abs() <= 4.0, "middle item must center in strip");
        assert!(mid_seen.contains(&shot_thumb(10)) && mid_seen.contains(&shot_full(10)));
        assert!(!mid_seen.contains(&tr_thumb(0)) && !mid_seen.contains(&shot_thumb(23)));

        // Step backward to earlier screenshot (gallery index 5 -> screenshot 3).
        store.step_shot(-7, total);
        let (back_seen, back_selected) = render(&mut store, &state, Some(0.0), vec![]);
        assert_eq!(store.shot, 5);
        assert_eq!(store.shot_centered, Some(5));
        let (back_clip, back_rect) = back_selected.expect("backward item must be visible and selected");
        assert!((back_rect.center().x - back_clip.center().x).abs() <= 4.0, "backward item must center in strip");
        assert!(back_seen.contains(&shot_thumb(3)) && back_seen.contains(&shot_full(3)));
        assert!(!back_seen.contains(&shot_thumb(10)) && !back_seen.contains(&shot_thumb(23)));

        // Jump to item 0, then click the real left strip arrow to wrap to the last item (index 25).
        store.shot = 0;
        let (_, sel0) = render(&mut store, &state, Some(0.0), vec![]);
        let (_, rect0) = sel0.expect("item 0 visible before wrap");
        let left_arrow = pos2(rect0.left() - 20.0, rect0.center().y);
        let _ = render(&mut store, &state, Some(0.0), vec![Event::PointerMoved(left_arrow)]);
        let _ = render(&mut store, &state, Some(0.0), vec![pointer(left_arrow, true)]);
        let _ = render(&mut store, &state, Some(0.0), vec![pointer(left_arrow, false)]);
        assert_eq!(store.shot, total - 1, "left arrow from item 0 wraps to last item");
        let (last_seen, last_selected) = render(&mut store, &state, Some(0.0), vec![]);
        assert_eq!(store.shot_centered, Some(total - 1));
        let (last_clip, last_rect) = last_selected.expect("last item must be visible and selected");
        assert!(last_rect.left() >= last_clip.left() - 4.0 && last_rect.right() <= last_clip.right() + 4.0);
        assert!(last_seen.contains(&shot_thumb(23)) && last_seen.contains(&shot_full(23)));
        assert!(!last_seen.contains(&tr_thumb(0)) && !last_seen.contains(&shot_thumb(10)));

        // Click the visible previous thumbnail (index 24 -> screenshot 22) and verify it selects & centers.
        let prev_thumb = pos2(last_rect.center().x - (super::STRIP_THUMB_W + super::STRIP_GAP), last_rect.center().y);
        assert!(last_clip.contains(prev_thumb));
        let _ = render(&mut store, &state, Some(0.0), vec![Event::PointerMoved(prev_thumb)]);
        let _ = render(&mut store, &state, Some(0.0), vec![pointer(prev_thumb, true)]);
        let _ = render(&mut store, &state, Some(0.0), vec![pointer(prev_thumb, false)]);
        assert_eq!(store.shot, total - 2);
        let (prev_seen, prev_selected) = render(&mut store, &state, Some(0.0), vec![]);
        assert_eq!(store.shot_centered, Some(total - 2));
        let (prev_clip, prev_rect) = prev_selected.expect("clicked thumbnail must be selected and visible");
        assert!((prev_rect.center().x - prev_clip.center().x).abs() <= 4.0, "clicked item must center in strip");
        assert!(prev_seen.contains(&shot_thumb(22)) && prev_seen.contains(&shot_full(22)));
        assert!(!prev_seen.contains(&tr_thumb(0)));

        drop(render);

        // 5. Empty gallery (`total == 0`) skips offscreen header art and loads when visible.
        let empty_header = "https://example.invalid/m29j/empty-header.jpg".to_string();
        let empty_details = super::Details {
            app_id: 43,
            name: "Empty Media Fixture".into(),
            header: empty_header.clone(),
            is_free: true,
            ..Default::default()
        };
        now += 0.05;
        let mut out = ctx.run_ui(
            RawInput { screen_rect: Some(screen), focused: true, time: Some(now), ..Default::default() },
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("m29j-empty-vscroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(700.0);
                        store.media(ui, &theme, &empty_details, &[], 360.0, true);
                    });
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!witness.take_bases().contains(&empty_header));

        now += 0.05;
        let mut out = ctx.run_ui(
            RawInput { screen_rect: Some(screen), focused: true, time: Some(now), ..Default::default() },
            |ui| {
                store.media(ui, &theme, &empty_details, &[], 360.0, true);
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(witness.take_bases().contains(&empty_header));
        store.stop_trailer();
    }

    #[test]
    fn m29u_curators_loader_enforces_offline_guardrails_and_cross_session_isolation() {
        use std::sync::{Arc, Mutex};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_rt, mut store) = offline_store();

        let owner_a = 76561198000000101u64;
        let owner_b = 76561198000000202u64;
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: owner_a, account: "alice".into() });
        state.apply(&client::Event::LaunchEpoch { owner: owner_a, epoch: 10 });
        state.country = "US".into();
        state.apply(&client::Event::Link(client::Link::Offline));

        // Offline with no cache: returns None and never dispatches commands or spawns workers.
        assert!(with_ctx(&state, &tx, |ctx| store.curators_for(ctx)).is_none());
        assert!(with_ctx(&state, &tx, |ctx| store.curator_recommendations_for(ctx, 5001)).is_none());
        assert!(store.curators_directory.is_none());
        assert!(store.curator_recs.is_empty());
        assert!(rx.try_recv().is_err());

        // Seed ready caches for owner_a / epoch 10 / US / current hidden descriptors.
        let scope_a = with_ctx(&state, &tx, |ctx| {
            assert!(store.sync_locale(ctx));
            store.curators_scope(ctx)
        });
        let dir_page = Arc::new(store::CuratorsPage {
            curators: vec![store::CuratorSummary {
                clan_id: 5001,
                name: "Indie Picks".into(),
                tagline: "Great indies".into(),
                avatar: None,
                followers: 1200,
            }],
            total_count: Some(1),
        });
        let rec_page = Arc::new(store::CuratorRecommendationsPage {
            clan_id: 5001,
            recommendations: vec![store::CuratorRecommendation {
                app_id: 620,
                item: store::Item {
                    app_id: 620,
                    name: "Portal 2".into(),
                    header: model::art::header(620),
                    large: None,
                    price: store::Price::default(),
                    windows: true,
                },
                blurb: "Must play".into(),
                kind: store::CuratorRecommendationKind::Recommended,
                content_descriptors: vec![],
            }],
            total_count: Some(1),
        });
        store.curators_directory = Some(super::CuratorsDirectoryRead {
            scope: scope_a.clone(),
            slot: Arc::new(Mutex::new(super::Load::Ready(dir_page.clone()))),
            worker: None,
        });
        store.curator_recs.insert(
            5001,
            super::CuratorRecsRead {
                scope: scope_a.clone(),
                slot: Arc::new(Mutex::new(super::Load::Ready(rec_page.clone()))),
                worker: None,
            },
        );
        store.curator_recs_order.push(5001);

        // Same offline session with known market can read the ready cache safely.
        let got_dir = with_ctx(&state, &tx, |ctx| store.curators_for(ctx)).unwrap().unwrap();
        assert_eq!(got_dir.curators.len(), 1);
        assert_eq!(got_dir.curators[0].clan_id, 5001);
        let got_recs = with_ctx(&state, &tx, |ctx| store.curator_recommendations_for(ctx, 5001)).unwrap().unwrap();
        assert_eq!(got_recs.recommendations.len(), 1);
        assert_eq!(got_recs.recommendations[0].app_id, 620);

        // In-flight loading slots are dropped on offline transition while ready slots survive.
        store.curator_recs.insert(
            5002,
            super::CuratorRecsRead {
                scope: scope_a.clone(),
                slot: Arc::new(Mutex::new(super::Load::Loading)),
                worker: None,
            },
        );
        store.curator_recs_order.push(5002);
        store.cancel_transient_on_offline();
        assert!(store.curators_directory.is_some());
        assert!(store.curator_recs.contains_key(&5001));
        assert!(!store.curator_recs.contains_key(&5002));

        // Changing hidden content descriptors invalidates offline read of old descriptor scope.
        store.hidden.insert(2);
        assert!(with_ctx(&state, &tx, |ctx| store.curators_for(ctx)).is_none());
        assert!(with_ctx(&state, &tx, |ctx| store.curator_recommendations_for(ctx, 5001)).is_none());
        store.hidden.remove(&2);
        assert!(with_ctx(&state, &tx, |ctx| store.curators_for(ctx)).is_some());

        // Switching launch_epoch retires cached curator data immediately.
        state.apply(&client::Event::LaunchEpoch { owner: owner_a, epoch: 11 });
        assert!(with_ctx(&state, &tx, |ctx| store.curators_for(ctx)).is_none());
        assert!(store.curators_directory.is_none());
        assert!(store.curator_recs.is_empty());

        // Re-seed for owner_a / epoch 11, then switch to owner_b: zero cross-account leakage.
        let scope_a11 = with_ctx(&state, &tx, |ctx| store.curators_scope(ctx));
        store.curators_directory = Some(super::CuratorsDirectoryRead {
            scope: scope_a11.clone(),
            slot: Arc::new(Mutex::new(super::Load::Ready(dir_page))),
            worker: None,
        });
        store.curator_recs.insert(
            5001,
            super::CuratorRecsRead {
                scope: scope_a11,
                slot: Arc::new(Mutex::new(super::Load::Ready(rec_page))),
                worker: None,
            },
        );
        state.apply(&client::Event::LoggedIn { steam_id: owner_b, account: "bob".into() });
        state.apply(&client::Event::LaunchEpoch { owner: owner_b, epoch: 1 });
        assert!(with_ctx(&state, &tx, |ctx| store.curators_for(ctx)).is_none());
        assert!(with_ctx(&state, &tx, |ctx| store.curator_recommendations_for(ctx, 5001)).is_none());
        assert!(store.curators_directory.is_none());
        assert!(store.curator_recs.is_empty());

        // Retry offline clears failed slots without spawning any network request.
        let scope_b = with_ctx(&state, &tx, |ctx| store.curators_scope(ctx));
        store.curators_directory = Some(super::CuratorsDirectoryRead {
            scope: scope_b.clone(),
            slot: Arc::new(Mutex::new(super::Load::Failed("net err".into()))),
            worker: None,
        });
        store.curator_recs.insert(
            5001,
            super::CuratorRecsRead {
                scope: scope_b,
                slot: Arc::new(Mutex::new(super::Load::Failed("net err".into()))),
                worker: None,
            },
        );
        with_ctx(&state, &tx, |ctx| {
            store.retry_curators(ctx);
            store.retry_curator_recommendations(ctx, 5001);
        });
        assert!(store.curators_directory.is_none());
        assert!(store.curator_recs.is_empty());
        assert!(rx.try_recv().is_err());
    }
}

/// For Big Picture: trailers, review summaries and a trailer player.
impl Store {
    pub(crate) fn trailers_for(&mut self, id: AppId) -> Vec<store::browse::Trailer> {
        self.browse_info(id).map(|b| b.trailers.clone()).unwrap_or_default()
    }

    pub(crate) fn ratings_for(&mut self, id: AppId) -> Option<(u32, u64)> {
        self.browse_info(id).and_then(|b| b.reviews.as_ref().map(|r| (r.percent_positive, r.count)))
    }

    /// Play trailer `i` of a game in `rect` (started if it isn't the one
    /// playing). True when it ended.
    pub(crate) fn play_trailer(&mut self, ctx: &Ctx, ui: &mut Ui, t: &Theme, rect: Rect, id: AppId, i: usize) -> bool {
        // Indices only belong to the browse response used on the details page.
        if !ctx.state.online() || !matches!(self.big_picture_access(ctx, id), Some(Ok(true)))
            || !self.browse.contains_key(&id)
        {
            self.stop_trailer();
            return true;
        }
        let trailers = self.trailers_for(id);
        let Some(tr) = trailers.get(i) else {
            self.stop_trailer();
            return true;
        };
        let Some(src) = tr.hls.clone().map(video::Source::Hls).or_else(|| tr.micro_mp4.clone().map(video::Source::Mp4)) else {
            w::image_or_skeleton(ui, t, rect, &tr.thumbnail, t.corner());
            return false;
        };
        // The registry's idle cleanup also runs while Big Picture draws this player.
        self.drawn_frame = self.frames;
        self.trailer_drawn = true;
        if self.trailer.as_ref().is_none_or(|(url, _)| url != src.url()) {
            let url = src.url().to_string();
            let mut p = video::Player::new(&self.rt, ui.ctx(), src, video::widget::options(ui.ctx()));
            p.play();
            self.trailer = Some((url, p));
        }
        let (_, p) = self.trailer.as_mut().expect("just set");
        p.fullscreen = false;
        video::widget::show(ui, t, rect, p, &tr.thumbnail, &tr.name).ended
    }

    /// Pause/play, or move by `seconds`, the trailer playing.
    pub(crate) fn trailer_control(&mut self, toggle: bool, seconds: f64) {
        if let Some((_, p)) = self.trailer.as_mut() {
            if toggle {
                p.toggle();
            }
            if seconds != 0.0 {
                let to = (p.position() + seconds).clamp(0.0, p.duration().max(0.0));
                p.seek(to);
            }
        }
    }

    pub(crate) fn stop_trailer(&mut self) {
        self.trailer = None;
        self.trailer_drawn = false;
    }
}


#[cfg(test)]
mod scoped_big_picture_shot_tests {
    use super::*;

    fn shot(path: &str) -> StoreShotKey {
        StoreShotKey {
            full: format!("https://example.invalid/{path}"),
            thumb: format!("https://example.invalid/thumb/{path}"),
        }
    }

    #[test]
    fn screenshot_feed_distinguishes_empty_invalid_and_exact_duplicate_pairs() {
        let scope = StoreShot::fixture(7, 0, shot("x")).scope;
        let invalid = StoreShotKey { full: "invalid".into(), ..shot("x") };
        assert!(matches!(scope_store_shots(scope.clone(), [].into_iter()), StoreShotFeed::Empty));
        assert!(matches!(scope_store_shots(scope.clone(), [invalid.clone()].into_iter()), StoreShotFeed::Failed));
        let first = shot("first");
        let other = StoreShotKey { thumb: shot("alternate").thumb, ..first.clone() };
        let StoreShotFeed::Ready(result) = scope_store_shots(
            scope.clone(), [invalid, first.clone(), first.clone(), other.clone()].into_iter(),
        ) else { panic!("expected usable publisher screenshots"); };
        assert_eq!(result.iter().map(|s| s.ordinal).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(result[0].key, first);
        assert_eq!(result[1].key, other);
        assert_eq!(result[0].scope, scope);
    }
}
