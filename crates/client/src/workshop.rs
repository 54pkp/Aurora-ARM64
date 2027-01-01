//! Workshop downloads and records belong to Aurora's per-library data directory.
//! A selected Steam library contributes an additional read-only inventory;
//! its ACF and content are never mutation targets.
//!
//! Most items are depot content: the item's `hcontent_file` is a manifest in
//! the game's own depot (depot id = app id), fetched and installed like a
//! game. Old ("legacy") items are a single file at `file_url`.

use model::{AppId, SteamId};
use net::Connection;
use proto::*;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

// The native session wires this bounded helper in the follow-up.
#[allow(dead_code)]
pub(crate) mod subscribed_search;

const LEGACY_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LEGACY_ITEM_BYTES: usize = 512 * 1024 * 1024;

/// Sentinel `query_type` passed in `Command::WorkshopQuery` to list the
/// signed-in account's subscribed Workshop items via `PublishedFile.GetUserFiles#1`
/// without altering `Command`/`Event` enums in `crates/client/src/lib.rs`.
pub const WORKSHOP_QUERY_SUBSCRIBED: u32 = u32::MAX;

/// Maximum BFS traversal depth when resolving recursive Workshop `d.children` dependencies.
pub const MAX_DEPENDENCY_DEPTH: usize = 4;

/// Maximum total items (seeds + recursive dependencies) resolved in a single sync pass.
pub const MAX_DEPENDENCY_ITEMS: usize = 128;

/// Returns `true` when `query_type` requests the user's subscribed Workshop items.
pub const fn is_subscribed_query(query_type: u32) -> bool {
    query_type == WORKSHOP_QUERY_SUBSCRIBED
}

/// Download settings for a Workshop sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOptions {
    pub concurrency: u32,
    pub limit_kbps: u64,
    pub preferred_host: Option<String>,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self { concurrency: 16, limit_kbps: 0, preferred_host: None }
    }
}

/// What a sync did.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Items downloaded or updated: (id, title).
    pub downloaded: Vec<(u64, String)>,
    /// Items that failed: (id, title, why).
    pub failed: Vec<(u64, String, String)>,
}

/// The library folder (the one with `steamapps`) for a game's install folder
/// `<library>/steamapps/common/<dir>`.
pub fn library_of(install_dir: &Path) -> Option<PathBuf> {
    let common = install_dir.parent()?;
    let steamapps = common.parent()?;
    let named = |p: &Path, n: &str| p.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(n));
    (named(common, "common") && named(steamapps, "steamapps")).then(|| steamapps.parent().map(Path::to_path_buf)).flatten()
}

pub const SYNC_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const SYNC_RECEIPT_WINDOW: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncBlock {
    /// A complete scan positively found no healthy installation.
    NoInstall,
    /// More than one candidate; do not choose an arbitrary winner.
    Ambiguous,
    /// Missing, incomplete or unavailable scan/volume identity.
    ScanUnknown,
    /// A once-valid witness no longer names the original mounted copy.
    Stale,
    /// No authoritative terminal receipt; never use this as an install failure.
    Unconfirmed,
    Failed,
}

impl SyncBlock {
    pub fn message(self) -> &'static str {
        match self {
            Self::NoInstall => "Workshop sync skipped: no installed copy.",
            Self::Ambiguous => "Workshop sync skipped: more than one installed copy.",
            Self::ScanUnknown => "Workshop sync unavailable: library scan is incomplete.",
            Self::Stale => "Workshop sync stopped: the installed copy changed.",
            Self::Unconfirmed => "Workshop sync result is not confirmed.",
            Self::Failed => "Workshop sync check failed.",
        }
    }
}

pub type SyncResult = Result<Report, SyncBlock>;

/// Compare source rows before falling back to any path or derived copy.
fn unique_sync_row<'a>(app: AppId, libraries: &[PathBuf], complete: bool,
    rows: &'a [model::InstalledGame]) -> Result<&'a model::InstalledGame, SyncBlock>
{
    if !complete || app == 0 { return Err(SyncBlock::ScanUnknown); }
    let mut matches = rows.iter().filter(|row| row.app_id == app);
    let row = matches.next().ok_or(SyncBlock::NoInstall)?;
    // Even identical duplicate rows need an unambiguous, positive witness.
    if matches.next().is_some() { return Err(SyncBlock::Ambiguous); }
    if !row.library.is_absolute() || !libraries.contains(&row.library)
        || library_of(&row.install_dir).as_ref() != Some(&row.library) {
        return Err(SyncBlock::ScanUnknown);
    }
    if row.state != model::InstallState::Installed { return Err(SyncBlock::ScanUnknown); }
    Ok(row)
}

#[derive(Clone, Eq, PartialEq)]
pub struct SyncCopy {
    library: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    install_dir: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mount: local::odin_storage::LibraryId,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    stamp: [(u64, u64, i64, i64); 2],
    app: AppId,
}

/// Pure comparison input for this frame. The ordinary availability check
/// already reads this mount; do not scan/restat on every row or poll the network.
#[derive(Clone)]
pub struct TransferCopyView {
    app: AppId,
    library: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    install_dir: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mount: local::odin_storage::LibraryId,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    stamp: Option<[(u64, u64, i64, i64); 2]>,
}

impl TransferCopyView {
    fn matches(&self, copy: &SyncCopy) -> bool {
        if self.app != copy.app || self.library != copy.library { return false; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        return self.install_dir == copy.install_dir && self.mount == copy.mount
            && self.stamp.is_none_or(|stamp| stamp == copy.stamp);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        true
    }
}

impl SyncCopy {
    /// Cheap presentation test; use the uncollapsed scan, not LocalState.games.
    /// The input/actor boundary must still witness the mount and directories.
    pub fn availability(local: &local::LocalState, app: AppId) -> Result<(), SyncBlock> {
        Self::visible_copy(local, app).map(|_| ())
    }

    pub fn view(&self) -> TransferCopyView {
        TransferCopyView { app: self.app, library: self.library.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            install_dir: self.install_dir.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            mount: self.mount.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            stamp: Some(self.stamp) }
    }

    pub fn visible_copy(local: &local::LocalState, app: AppId) -> Result<TransferCopyView, SyncBlock> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let row = unique_sync_row(app, &local.libraries,
                !local.libraries.is_empty() && local.incomplete_scans.is_empty(),
                &local.installations)?;
            let mount = local::odin_storage::scanned_library(&row.library)
                .map_err(|_| SyncBlock::ScanUnknown)?;
            if !mount.can_restore() { return Err(SyncBlock::ScanUnknown); }
            Ok(TransferCopyView { app, library: row.library.clone(), install_dir: row.install_dir.clone(), mount, stamp: None })
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let _ = (local, app);
            // This surface does not publish the full copy and mount witness.
            Err(SyncBlock::ScanUnknown)
        }
    }

    /// Explicit refresh and the actor's pre-write scan use the same
    /// published local inventory. No root auto-discovery or fallback.
    pub fn scan(root: &Path, app: AppId) -> Result<Self, SyncBlock> {
        if !root.is_absolute() { return Err(SyncBlock::ScanUnknown); }
        let local = local::load(Some(root.to_owned())).map_err(|_| SyncBlock::ScanUnknown)?;
        if local.steam_root != root { return Err(SyncBlock::Stale); }
        Self::capture(&local, app)
    }

    pub fn capture(local: &local::LocalState, app: AppId) -> Result<Self, SyncBlock> {
        Self::availability(local, app)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let row = unique_sync_row(app, &local.libraries, local.incomplete_scans.is_empty(),
                &local.installations)?;
            let mount = local::odin_storage::scanned_library(&row.library)
                .map_err(|_| SyncBlock::ScanUnknown)?;
            if !mount.can_restore() { return Err(SyncBlock::ScanUnknown); }
            let stamp = copy_stamp(app, &row.library, &row.install_dir, &mount)?;
            Ok(Self { library: row.library.clone(), install_dir: row.install_dir.clone(),
                mount, stamp, app })
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Err(SyncBlock::ScanUnknown)
    }

    pub(crate) fn library(&self) -> &Path { &self.library }

    pub(crate) fn recheck(&self) -> Result<(), SyncBlock> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if copy_stamp(self.app, &self.library, &self.install_dir, &self.mount)? != self.stamp {
                return Err(SyncBlock::Stale);
            }
            Ok(())
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Err(SyncBlock::ScanUnknown)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn copy_stamp(app: AppId, library: &Path, install_dir: &Path, mount: &local::odin_storage::LibraryId)
    -> Result<[(u64, u64, i64, i64); 2], SyncBlock>
{
    use std::os::unix::fs::MetadataExt;
    mount.check_launch(install_dir).map_err(|_| SyncBlock::Stale)?;
    let folder = std::fs::symlink_metadata(install_dir).map_err(|_| SyncBlock::Stale)?;
    let acf = std::fs::symlink_metadata(library.join("steamapps").join(format!("appmanifest_{app}.acf")))
        .map_err(|_| SyncBlock::Stale)?;
    if !folder.is_dir() || !acf.is_file() { return Err(SyncBlock::Stale); }
    // Directory and manifest identity complement the positive mount witness,
    // including a reinstall at the same visible pathname.
    mount.check_launch(install_dir).map_err(|_| SyncBlock::Stale)?;
    let identity = |meta: &std::fs::Metadata| (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec());
    Ok([identity(&folder), identity(&acf)])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncTrigger {
    Manual,
    Subscription(crate::WorkshopMutationTicket),
    LegacyManual,
    LegacyItem,
}

impl SyncTrigger {
    pub(crate) fn is_native(self) -> bool {
        matches!(self, Self::Manual | Self::Subscription(_))
    }

    pub(crate) fn accepts(self, item: Option<u64>) -> bool {
        match self {
            Self::Manual | Self::LegacyManual => item.is_none(),
            Self::Subscription(parent) => parent.subscribe && Some(parent.file_id) == item,
            Self::LegacyItem => item.is_some_and(|id| id != 0),
        }
    }
}

/// Read-only, nonterminal observation: never subscription or install evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemTransfer {
    Downloading(Option<u64>),
    Receiving { received: u64, total: Option<u64> },
    UpdatePending(Option<u64>),
}

impl ItemTransfer {
    fn received(received: u64, total: Option<u64>) -> Self {
        // Counters can be sampled across a concurrent depot budget adjustment.
        // An inconsistent denominator cannot justify a displayed percentage.
        Self::Receiving { received, total: total.filter(|&n| n != 0 && n >= received) }
    }
}

#[derive(Clone)]
enum TransferSource {
    Seen(ItemTransfer),
    Depot(std::sync::Weak<depot::Progress>),
}

impl TransferSource {
    fn sample(&self) -> Option<ItemTransfer> {
        match self {
            Self::Seen(value) => Some(*value),
            Self::Depot(weak) => {
                use std::sync::atomic::Ordering::Relaxed;
                let p = weak.upgrade()?;
                // Read the real phase under its own lock; Preparing/Checking,
                // terminal, pause or poisoned state are not Downloading.
                let phase = p.phase.try_lock().ok()?;
                if *phase != depot::Phase::Downloading || p.ended.load(Relaxed)
                    || p.cancel.load(Relaxed) || p.paused.load(Relaxed) { return None; }
                let received = p.downloaded.load(Relaxed);
                let size = p.download_total.load(Relaxed);
                if received != 0 { Some(ItemTransfer::received(received, Some(size))) }
                else if size != 0 { Some(ItemTransfer::Downloading(Some(size))) }
                else { None } // verified staged bytes are not transfer
            }
        }
    }
}

/// An observation-only sink for one game-originated download. Its issuer is
/// the authenticated session actor, not the client request or the writer.
pub(crate) struct GameTransferReadback {
    item: u64,
    // Outer None permanently retires the sink; inner None is no current bytes.
    slot: std::sync::Mutex<Option<Option<TransferSource>>>,
}

impl GameTransferReadback {
    pub(crate) fn new(item: u64) -> Self {
        Self { item, slot: std::sync::Mutex::new(Some(None)) }
    }

    fn observe(&self, item: u64, source: Option<TransferSource>) {
        if (item == self.item || (item == 0 && source.is_none()))
            && let Ok(mut slot) = self.slot.lock()
            && let Some(current) = slot.as_mut()
        {
            *current = source;
        }
    }

    pub(crate) fn sample(&self) -> Option<(u64, Option<u64>)> {
        let slot = self.slot.try_lock().ok()?;
        let ItemTransfer::Receiving { received, total } = slot.as_ref()?.as_ref()?.sample()? else { return None };
        Some((received, total))
    }

    pub(crate) fn retire(&self) {
        if let Ok(mut slot) = self.slot.lock() { *slot = None; }
    }
}

// Keep the actor's separately scanned, full copy witness (including inode
// stamps). The view can suppress a sample but never create this authority.
type TransferSlot = std::sync::Mutex<Option<(u64, TransferSource, Option<PublicationLease>, SyncCopy)>>;

#[derive(Clone)]
pub struct SyncTicket {
    owner: SteamId,
    epoch: u64,
    app: AppId,
    attempt: u64,
    trigger: SyncTrigger,
    copy: Result<SyncCopy, SyncBlock>,
    expires: std::time::Instant,
    claim: Arc<std::sync::atomic::AtomicBool>,
    transfer: Arc<TransferSlot>,
}

impl std::fmt::Debug for SyncTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkshopSyncTicket").field("app", &self.app)
            .field("attempt", &self.attempt).finish_non_exhaustive()
    }
}

impl SyncTicket {
    pub fn manual(owner: SteamId, epoch: u64, app: AppId, copy: Result<SyncCopy, SyncBlock>, now: std::time::Instant)
        -> Option<Self>
    {
        Self::issue(owner, epoch, app, SyncTrigger::Manual, copy, now)
    }

    pub fn subscription(owner: SteamId, epoch: u64, app: AppId, parent: crate::WorkshopMutationTicket,
        copy: Result<SyncCopy, SyncBlock>, now: std::time::Instant) -> Option<Self>
    {
        Self::issue(owner, epoch, app, SyncTrigger::Subscription(parent), copy, now)
    }

    pub(crate) fn issue(owner: SteamId, epoch: u64, app: AppId, trigger: SyncTrigger,
        copy: Result<SyncCopy, SyncBlock>, now: std::time::Instant) -> Option<Self>
    {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if owner == 0 || epoch == 0 || app == 0 || copy.as_ref().is_ok_and(|c| c.app != app)
            || matches!(trigger, SyncTrigger::Subscription(p)
                if p.owner != owner || p.app_id != app || !p.subscribe || p.file_id == 0) {
            return None;
        }
        let attempt = NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).ok()?;
        let expires = now.checked_add(SYNC_RECEIPT_WINDOW)?;
        Some(Self { owner, epoch, app, attempt, trigger, copy, expires, claim: Arc::new(AtomicBool::new(false)), transfer: Default::default() })
    }

    pub fn app_id(&self) -> AppId { self.app }
    pub fn trigger(&self) -> SyncTrigger { self.trigger }
    pub fn is_manual(&self) -> bool { self.trigger == SyncTrigger::Manual }
    pub fn attempt(&self) -> u64 { self.attempt }
    pub fn remaining(&self, now: std::time::Instant) -> Duration { self.expires.saturating_duration_since(now) }
    pub fn expired(&self, now: std::time::Instant) -> bool { now >= self.expires }
    pub(crate) fn copy(&self) -> Result<&SyncCopy, SyncBlock> { self.copy.as_ref().map_err(|e| *e) }
    pub(crate) fn claim(&self) -> bool {
        !self.claim.swap(true, std::sync::atomic::Ordering::AcqRel)
    }

    pub fn matches_session(&self, owner: SteamId, epoch: u64) -> bool {
        owner != 0 && epoch != 0 && (self.owner, self.epoch) == (owner, epoch)
    }

    pub fn current_transfer(&self, owner: SteamId, epoch: u64, app: AppId, item: u64,
        copy: &TransferCopyView, now: std::time::Instant) -> Option<ItemTransfer>
    {
        if !self.matches_session(owner, epoch) || self.app != app || item == 0 || self.expired(now)
            || !self.trigger.is_native() || !copy.matches(self.copy().ok()?)
            || matches!(self.trigger, SyncTrigger::Subscription(parent) if parent.file_id != item) {
            return None;
        }
        let slot = self.transfer.try_lock().ok()?;
        let (observed_item, source, lease, confirmed_copy) = slot.as_ref()?;
        if *observed_item != item || confirmed_copy != self.copy().ok()? { return None; }
        // The slot is last-value-only and belongs to this one immutable ticket.
        // A retired write grant cannot authorize even presentation of stale progress.
        match lease { Some(lease) => lease.while_current(|| source.sample()).flatten(), None => source.sample() }
    }

    pub fn same_attempt(&self, other: &Self) -> bool {
        self.matches_session(other.owner, other.epoch) && self.app == other.app
            && self.attempt == other.attempt && self.trigger == other.trigger && self.copy == other.copy
    }
}

type ItemScope = (SteamId, u64, AppId, u64);
use depot::install::PublicationLease;

/// Only the session actor admits a write. A new subscribe gets a fresh grant;
/// unsubscribe retires the preceding grant without touching local content.
#[derive(Default)]
pub(crate) struct ItemAttempts {
    lanes: std::sync::Mutex<BTreeMap<ItemScope, std::sync::Weak<ItemLane>>>,
}

#[derive(Default)]
struct ItemLane {
    current: std::sync::Mutex<Option<PublicationLease>>,
    // Distinct generations must not concurrently write the same staging files.
    writer: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Clone)]
pub(crate) struct ItemAttempt { grant: PublicationLease, lane: Arc<ItemLane> }

impl ItemAttempt {
    pub(crate) fn live(&self) -> bool { self.grant.while_current(|| ()).is_some() }
    pub(crate) fn emit(&self, emit: impl FnOnce()) { let _ = self.grant.while_current(emit); }
    pub(crate) async fn writer(&self) -> tokio::sync::OwnedMutexGuard<()> { self.lane.writer.clone().lock_owned().await }
}

impl ItemAttempts {
    pub(crate) fn retire(&self, key: ItemScope) { let _ = self.replace(key, false); }

    pub(crate) fn replace(&self, key: ItemScope, issue: bool) -> Option<ItemAttempt> {
        let mut lanes = self.lanes.lock().unwrap_or_else(|e| e.into_inner());
        lanes.retain(|_, lane| lane.strong_count() != 0);
        let lane = match lanes.get(&key).and_then(|lane| lane.upgrade()) {
            Some(lane) => lane,
            None if issue => {
                let lane = Arc::new(ItemLane::default());
                lanes.insert(key, Arc::downgrade(&lane));
                lane
            }
            None => return None,
        };
        let mut current = lane.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = current.take() { old.retire(); }
        let grant = issue.then(PublicationLease::issue)?;
        *current = Some(grant.clone());
        drop(current);
        Some(ItemAttempt { grant, lane })
    }

    pub(crate) fn retire_all(&self) {
        let mut lanes = self.lanes.lock().unwrap_or_else(|e| e.into_inner());
        for lane in lanes.values().filter_map(|lane| lane.upgrade()) {
            if let Some(old) = lane.current.lock().unwrap_or_else(|e| e.into_inner()).take() { old.retire(); }
        }
        lanes.clear();
    }
}

impl Drop for ItemAttempts {
    fn drop(&mut self) { self.retire_all(); }
}

pub(crate) struct SyncGate {
    live: Arc<dyn Fn() -> Result<(), SyncBlock> + Send + Sync>,
    terminal: std::sync::Mutex<Option<SyncBlock>>,
    publication: Option<PublicationLease>,
    scan: Option<Arc<dyn Fn() -> Result<(), SyncBlock> + Send + Sync>>,
    readback: Option<(SyncTicket, SyncCopy)>,
    game_readback: Option<Arc<GameTransferReadback>>,
}

impl SyncGate {
    pub(crate) fn new(live: Arc<dyn Fn() -> Result<(), SyncBlock> + Send + Sync>) -> Self {
        Self { live, terminal: std::sync::Mutex::new(None), scan: None, publication: None,
            readback: None, game_readback: None }
    }

    pub(crate) fn with_readback(mut self, ticket: SyncTicket, checked_copy: SyncCopy) -> Self {
        if ticket.trigger.is_native() && ticket.copy().ok() == Some(&checked_copy) {
            self.readback = Some((ticket, checked_copy));
        }
        self
    }

    fn observe(&self, item: u64, source: Option<TransferSource>) {
        if let Some(game) = &self.game_readback { game.observe(item, source.clone()); }
        let Some((ticket, checked_copy)) = &self.readback else { return };
        if let Ok(mut slot) = ticket.transfer.lock() {
            *slot = source.filter(|_| item != 0 &&
                !matches!(ticket.trigger, SyncTrigger::Subscription(t) if t.file_id != item))
                .map(|src| (item, src, self.publication.clone(), checked_copy.clone()));
        }
    }

    fn observe_update(&self, item: u64, me: SteamId, local: Option<&Installed>, reason: UpdateReason) {
        let pending = local.is_some_and(|r| r.subscribed_by == me) &&
            matches!(reason, UpdateReason::ManifestChanged | UpdateReason::TimestampNewer
                | UpdateReason::TimestampDrift | UpdateReason::LegacySizeChanged);
        self.observe(item, pending.then_some(TransferSource::Seen(ItemTransfer::UpdatePending(None))));
    }

    fn response_headers(&self, item: u64, response_size: Option<u64>) {
        let Some((ticket, _)) = &self.readback else { return };
        if let Ok(mut slot) = ticket.transfer.lock()
            && let Some((seen, TransferSource::Seen(ItemTransfer::UpdatePending(size)), _, _)) = slot.as_mut()
            && *seen == item {
            // A validated header can refine an independently confirmed update.
            // Never publish the catalogue's fallback expected_size as wire data.
            *size = response_size;
        }
    }

    pub(crate) fn with_scan(mut self, scan: Arc<dyn Fn() -> Result<(), SyncBlock> + Send + Sync>) -> Self {
        self.scan = Some(scan);
        self
    }

    pub(crate) fn with_item(mut self, attempt: Option<&ItemAttempt>) -> Self {
        self.publication = attempt.map(|a| a.grant.clone());
        self
    }

    async fn after_catalogue(&self) -> Result<(), String> {
        self.check()?;
        if let Some(scan) = &self.scan {
            let scan = scan.clone();
            let outcome = match tokio::time::timeout(SYNC_PROBE_TIMEOUT,
                tokio::task::spawn_blocking(move || scan())).await
            {
                Ok(Ok(result)) => result,
                _ => Err(SyncBlock::ScanUnknown),
            };
            if let Err(block) = outcome {
                if let Ok(mut terminal) = self.terminal.lock() { terminal.get_or_insert(block); }
                return Err(block.message().into());
            }
        }
        self.check()
    }

    fn check(&self) -> Result<(), String> {
        let mut first = self.terminal.lock().map_err(|_| SyncBlock::Unconfirmed.message().to_owned())?;
        match *first {
            Some(block) => Err(block.message().into()),
            None => (self.live)().and_then(|()| {
                if self.publication.as_ref().is_some_and(|g| g.while_current(|| ()).is_none()) {
                    Err(SyncBlock::Unconfirmed)
                } else { Ok(()) }
            }).map_err(|block| {
                *first = Some(block);
                block.message().into()
            }),
        }
    }

    fn failure(&self) -> Option<SyncBlock> {
        self.terminal.lock().map_or(Some(SyncBlock::Unconfirmed), |result| *result)
    }
}

impl Drop for SyncGate {
    fn drop(&mut self) { self.observe(0, None); }
}

struct EndItemReadback<'a>(Option<&'a SyncGate>);
impl Drop for EndItemReadback<'_> {
    fn drop(&mut self) { if let Some(gate) = self.0 { gate.observe(0, None); } }
}

// A check followed by a write is insufficient: admission can interleave in
// that gap. Only short synchronous publication is serialized with retirement.
fn commit_sync<T>(gate: Option<&SyncGate>, write: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    ensure_sync(gate)?;
    if let Some(grant) = gate.and_then(|g| g.publication.as_ref()) {
        grant.while_current(write).ok_or_else(|| SyncBlock::Unconfirmed.message().to_owned())?
    } else { write() }
}

fn ensure_sync(gate: Option<&SyncGate>) -> Result<(), String> {
    match gate { Some(gate) => gate.check(), None => Ok(()) }
}

#[cfg(test)]
#[test]
fn m48h_game_sink_filters_other_items_and_cannot_be_revived() {
    let sink = Arc::new(GameTransferReadback::new(7));
    let mut gate = SyncGate::new(Arc::new(|| Ok(())));
    gate.game_readback = Some(sink.clone());
    let push = |item, received| gate.observe(item,
        Some(TransferSource::Seen(ItemTransfer::received(received, Some(100)))));
    push(8, 55);
    assert_eq!(sink.sample(), None);
    push(7, 23);
    assert_eq!(sink.sample(), Some((23, Some(100))));
    push(8, 55);
    assert_eq!(sink.sample(), Some((23, Some(100))));
    sink.retire();
    push(7, 44);
    assert_eq!(sink.sample(), None);
    drop(gate);
    assert_eq!(sink.sample(), None);
}

#[cfg(test)]
fn readout_fixture_copy(name: &str) -> SyncCopy {
    let root = Path::new(if cfg!(windows) { "X:/" } else { "/" }).join(name);
    SyncCopy {
        app: 42, library: root.clone(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        install_dir: root.join("steamapps/common/synthetic"),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        mount: serde_json::from_value(serde_json::json!({
            "root":root, "canonical":root, "boot":"offline", "mount":1, "unique_mount":2,
            "mount_point":"/", "device":3, "root_inode":4, "apps_inode":5, "apps_device":3
        })).unwrap(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        stamp: [(1,2,3,4); 2],
    }
}

#[cfg(test)]
#[tokio::test]
async fn m35s_workshop_current_attempt_reads_real_progress_and_headers_never_catalogue_bytes() {
    use ItemTransfer::{Downloading, Receiving, UpdatePending};
    use std::{sync::atomic::Ordering::Relaxed, time::Instant};
    let now = Instant::now();
    let copy = readout_fixture_copy("A");
    let view = copy.view();
    let ticket = SyncTicket::manual(77, 6, 42, Ok(copy.clone()), now).unwrap();
    let gate = SyncGate::new(Arc::new(|| Ok(()))).with_readback(ticket.clone(), copy.clone());
    let read = || ticket.current_transfer(77, 6, 42, 7, &view, now);
    let old = Installed { size: 99_999, updated: 10, manifest: 11, subscribed_by: 77 };
    let progress = workshop_progress(2, 0);
    gate.observe(7, Some(TransferSource::Depot(Arc::downgrade(&progress))));
    progress.download_total.store(4096, Relaxed);
    assert_eq!(read(), None, "Preparing/Checking is not Update pending");
    progress.set_phase(depot::Phase::Downloading);
    assert_eq!(read(), Some(Downloading(Some(4096))));
    progress.downloaded.store(23, Relaxed);
    assert_eq!(read(), Some(Receiving { received: 23, total: Some(4096) }));
    progress.downloaded.store(0, Relaxed);
    assert_eq!(ticket.current_transfer(77,6,42,8,&view,now), None);
    assert_eq!(ticket.current_transfer(77,6,43,7,&view,now), None);
    assert_eq!(ticket.current_transfer(79,6,42,7,&view,now), None);
    assert_eq!(ticket.current_transfer(77,7,42,7,&view,now), None);
    assert_eq!(ticket.current_transfer(77,6,42,7,&readout_fixture_copy("B").view(),now), None);
    assert_eq!(ticket.current_transfer(77,6,42,7,&view,now + SYNC_RECEIPT_WINDOW), None);
    progress.paused.store(true, Relaxed);
    assert_eq!(read(), None);
    progress.paused.store(false, Relaxed);
    progress.set_phase(depot::Phase::Done);
    assert_eq!(read(), None, "terminal phase is not a completed-item receipt");
    for (record,reason) in [(None, UpdateReason::ManifestChanged),
        (Some(&old), UpdateReason::MissingOrEmptyLocalDir), (Some(&old), UpdateReason::CorruptLocalPath)] {
        gate.observe_update(7,77,record,reason);
        assert_eq!(read(),None);
    }
    gate.observe_update(7,41,Some(&old),UpdateReason::ManifestChanged);
    assert_eq!(read(),None,"other owner");
    let fresh = SyncTicket::manual(77,6,42,Ok(copy),now).unwrap();
    assert!(!fresh.same_attempt(&ticket));
    let wrong_gate = SyncGate::new(Arc::new(||Ok(()))).with_readback(fresh.clone(), readout_fixture_copy("B"));
    wrong_gate.observe_update(7,77,Some(&old),UpdateReason::ManifestChanged);
    assert_eq!(fresh.current_transfer(77,6,42,7,&view,now),None,"a mismatched worker witness cannot publish");
    assert_eq!(fresh.current_transfer(77,6,42,7,&view,now),None,"a new attempt cannot inherit this slot");
    for response_len in [None, Some(4)] {
        progress.set_phase(depot::Phase::Downloading);
        gate.observe(7,Some(TransferSource::Depot(Arc::downgrade(&progress))));
        assert_eq!(read(),Some(Downloading(Some(4096))));
        gate.observe_update(7,77,Some(&old),UpdateReason::ManifestChanged);
        assert_eq!(read(),Some(UpdatePending(None)),"phase change revokes the prior counter");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let expected_metadata = Some(4);
        let body = fetch_legacy_observed(LegacyDiagContext { app_id:42, publishedfileid:7 },
            expected_metadata, true, Some(&gate), |_| {
                let (seen,t,v) = (seen.clone(),ticket.clone(),view.clone());
                let mut chunks = vec![vec![1], vec![], vec![2,3,4]].into_iter();
                std::future::ready(Ok(LegacyResponse { status:200, content_length:response_len,
                    content_range:None, etag:None, body:LegacyBody::Observe(Box::new(move || {
                        seen.lock().unwrap().push(t.current_transfer(77,6,42,7,&v,now));
                        Ok(chunks.next())
                    })) }))
            }).await.unwrap();
        assert_eq!(body,[1,2,3,4]);
        assert_eq!(*seen.lock().unwrap(), [
            Some(UpdatePending(response_len)),
            Some(Receiving { received: 1, total: response_len }),
            Some(Receiving { received: 1, total: response_len }),
            Some(Receiving { received: 4, total: response_len }),
        ]);
        assert_eq!(read(),None,"response ended");
    }
    gate.observe_update(7,77,Some(&old),UpdateReason::ManifestChanged);
    let result = fetch_legacy_observed(LegacyDiagContext { app_id:42,publishedfileid:7 }, None,
        false,Some(&gate), |_| std::future::ready(Err(LegacyFetchError::Fatal("fixture".into())))).await;
    assert!(result.is_err());
    assert_eq!(read(),None,"read failure never leaves pending or download progress behind");
}

#[cfg(test)]
#[test]
fn w52_workshop_sync_unique_unmerged_copy_and_scan_health() {
    let root = Path::new(if cfg!(windows) { "X:/" } else { "/" });
    let (a, b) = (root.join("fixtureA"), root.join("fixtureB"));
    let row = |library: &Path, folder: &str, state| model::InstalledGame {
        app_id: 42, name: "synthetic".into(), library: library.into(),
        install_dir: library.join("steamapps/common").join(folder),
        state, size_on_disk: 1, last_updated: None, last_update_bytes: None,
        last_played: None, playtime_minutes: None,
    };
    let game = row(&a, "fixture", model::InstallState::Installed);
    let locations = [a.clone(), b.clone()];
    let confirmed = std::slice::from_ref(&game);
    assert_eq!(unique_sync_row(42, &locations, true, confirmed).unwrap().library, a);
    assert_eq!(unique_sync_row(42, &locations, true, &[]).unwrap_err(), SyncBlock::NoInstall);
    assert_eq!(unique_sync_row(42, &locations, false, confirmed).unwrap_err(), SyncBlock::ScanUnknown);
    assert_eq!(unique_sync_row(42, &[], true, confirmed).unwrap_err(), SyncBlock::ScanUnknown);
    let multi = [game.clone(), row(&b, "fixture", model::InstallState::Installed)];
    assert_eq!(unique_sync_row(42, &locations, true, &multi).unwrap_err(), SyncBlock::Ambiguous);
    assert_eq!(unique_sync_row(42, &locations, true, &[game.clone(), game.clone()]).unwrap_err(), SyncBlock::Ambiguous);
    let partial = row(&a, "fixture", model::InstallState::Downloading);
    assert_eq!(unique_sync_row(42, &locations, true, &[partial]).unwrap_err(), SyncBlock::ScanUnknown);
    assert_eq!(unique_sync_row(42, &locations, true, confirmed).unwrap().app_id, 42);
}

#[cfg(test)]
#[test]
fn w52_workshop_sync_ticket_rejects_cross_scope_duplicate_and_retry() {
    let now = std::time::Instant::now();
    let denied = Err(SyncBlock::ScanUnknown);
    let old = SyncTicket::manual(7, 12, 42, denied.clone(), now).unwrap();
    let retry = SyncTicket::manual(7, 12, 42, denied.clone(), now).unwrap();
    let other_epoch = SyncTicket::manual(7, 13, 42, denied.clone(), now).unwrap();
    let parent = crate::WorkshopMutationTicket::new(7, 42, 4, true).unwrap();
    let auto = SyncTicket::subscription(7, 12, 42, parent, denied.clone(), now).unwrap();
    assert!(old.same_attempt(&old.clone()) && old.claim() && !old.clone().claim());
    assert!(!old.same_attempt(&retry) && !old.same_attempt(&other_epoch) && !old.same_attempt(&auto));
    assert!(!auto.matches_session(8, 12) && !auto.matches_session(7, 13));
    assert!(auto.trigger().accepts(Some(4)) && !auto.trigger().accepts(Some(5)) && !auto.trigger().accepts(None));
    assert!(SyncTicket::subscription(7, 12, 43, parent, denied, now).is_none());
    assert!(old.expired(now + SYNC_RECEIPT_WINDOW));
}

#[cfg(test)]
#[test]
fn w52_workshop_sync_guard_latches_stale_no_write_and_new_retry() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
    let current = Arc::new(AtomicBool::new(true));
    let observe = current.clone();
    let gate = SyncGate::new(Arc::new(move || observe.load(Relaxed).then_some(()).ok_or(SyncBlock::Stale)));
    let writes = AtomicUsize::new(0);
    assert!(ensure_sync(Some(&gate)).is_ok());
    current.store(false, Relaxed);
    if ensure_sync(Some(&gate)).is_ok() { writes.fetch_add(1, Relaxed); }
    current.store(true, Relaxed);
    if ensure_sync(Some(&gate)).is_ok() { writes.fetch_add(1, Relaxed); }
    assert_eq!(gate.failure(), Some(SyncBlock::Stale));
    assert_eq!(writes.load(Relaxed), 0);
    let retry = SyncGate::new(Arc::new(|| Ok(())));
    assert!(ensure_sync(Some(&retry)).is_ok());

    let attempts = ItemAttempts::default();
    let scope = (77, 3, 42, 101);
    let first = attempts.replace(scope, true).unwrap();
    let gate = SyncGate::new(Arc::new(|| Ok(()))).with_item(Some(&first));
    for different in [(88, 3, 42, 101), (77, 4, 42, 101), (77, 3, 43, 101), (77, 3, 42, 102)] {
        attempts.retire(different);
        assert!(gate.check().is_ok());
    }
    attempts.retire(scope);
    assert!(commit_sync(Some(&gate), || -> Result<(), String> { panic!("stale write") }).is_err());
    assert_eq!(gate.failure(), Some(SyncBlock::Unconfirmed));
    let next = attempts.replace(scope, true).unwrap();
    assert!(!first.live() && next.live());
    assert!(gate.check().is_err());
}

const SUBSCRIPTION_PAGE_SIZE: usize = 100;
const SUBSCRIPTION_MAX_PAGES: u32 = 20;
const SUBSCRIPTION_INCOMPLETE: &str = "Workshop subscription list is incomplete. Try again.";

// Like FavoriteScan, a missing total, changing snapshot, inconsistent
// reported offset, or unfinished short page is not authoritative. Unlike
// a positive favorite lookup, sync needs the entire list in source order.
#[derive(Default)]
struct SubscriptionScan {
    total: Option<u32>,
    offset_base: Option<u32>,
    ordered: Vec<u64>,
    seen: HashSet<u64>,
}
impl SubscriptionScan {
    fn page(&mut self, r: CPublishedFileGetUserFilesResponse) -> Result<bool, &'static str> {
        self.page_with_size(&r, SUBSCRIPTION_PAGE_SIZE)
    }

    fn page_with_size(
        &mut self, r: &CPublishedFileGetUserFilesResponse, page_size: usize,
    ) -> Result<bool, &'static str> {
        let total = r.total.ok_or(SUBSCRIPTION_INCOMPLETE)?;
        let got = r.publishedfiledetails.len();
        let next = self.ordered.len().checked_add(got).ok_or(SUBSCRIPTION_INCOMPLETE)?;
        let complete = next == total as usize;
        if self.total.is_some_and(|old| old != total)
            || got > page_size || next > total as usize
            || (!complete && got != page_size)
        {
            return Err(SUBSCRIPTION_INCOMPLETE);
        }
        // GetUserFiles declares optional startindex, not a mandatory base.
        // When it is supplied, require one consistent zero- or one-based
        // offset relative to the actual already admitted rows.
        let offset_base = if let Some(start) = r.startindex {
            let base = start.checked_sub(self.ordered.len() as u32).ok_or(SUBSCRIPTION_INCOMPLETE)?;
            if base > 1 || self.offset_base.is_some_and(|old| old != base) {
                return Err(SUBSCRIPTION_INCOMPLETE);
            }
            Some(base)
        } else {
            self.offset_base
        };
        let mut new_ids = HashSet::with_capacity(got);
        let mut order = Vec::with_capacity(got);
        for detail in &r.publishedfiledetails {
            let id = detail.publishedfileid();
            if id == 0 || self.seen.contains(&id) || !new_ids.insert(id) {
                return Err(SUBSCRIPTION_INCOMPLETE);
            }
            order.push(id);
        }
        // Admit a whole valid page, never just its usable prefix.
        self.total = Some(total);
        self.offset_base = offset_base;
        self.ordered.extend(order);
        self.seen.extend(new_ids);
        Ok(complete)
    }
}

async fn subscribed_with<F, Fut>(mut fetch: F) -> Result<Vec<u64>, String>
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = Result<CPublishedFileGetUserFilesResponse, String>>,
{
    let mut scan = SubscriptionScan::default();
    for page in 1..=SUBSCRIPTION_MAX_PAGES {
        let r = fetch(page).await?;
        if scan.page(r)? {
            return Ok(scan.ordered);
        }
    }
    // Even twenty valid full pages are only a prefix if the last reported
    // total has not been reached. Never expose that prefix as a sync result.
    Err(SUBSCRIPTION_INCOMPLETE.into())
}

/// Every item this account subscribes to for `app`, or a retryable error
/// rather than an incomplete subscription snapshot.
pub async fn subscribed(conn: &Connection, me: SteamId, app: AppId) -> Result<Vec<u64>, String> {
    subscribed_with(|page| async move {
        let req = CPublishedFileGetUserFilesRequest {
            steamid: Some(me),
            appid: Some(app),
            page: Some(page),
            numperpage: Some(SUBSCRIPTION_PAGE_SIZE as u32),
            r#type: Some("mysubscriptions".into()),
            ids_only: Some(true),
            return_vote_data: Some(false),
            cache_max_age_seconds: Some(0),
            ..Default::default()
        };
        conn.call::<_, CPublishedFileGetUserFilesResponse>("PublishedFile.GetUserFiles#1", &req).await.map_err(|e| {
            let diag = e.diagnostic();
            tracing::warn!(
                app_id = app,
                page,
                error_class = diag.class.code(),
                retryable = diag.retryable,
                http_status = diag.http_status,
                eresult = diag.eresult,
                "workshop: PublishedFile.GetUserFiles failed"
            );
            e.to_string()
        })
    }).await
}

/// An exact Workshop detail visit, not a general grant to vote elsewhere.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VoteScope {
    pub owner: SteamId,
    pub launch_epoch: u64,
    pub app: AppId,
    pub item: u64,
    pub detail_attempt: u64,
}

impl VoteScope {
    fn valid(self) -> bool {
        self.owner != 0 && self.launch_epoch != 0 && self.app != 0
            && self.item != 0 && self.detail_attempt != 0
    }

    pub(crate) fn current(self, owner: SteamId, epoch: u64, online: bool) -> bool {
        self.valid() && online && self.owner == owner && self.launch_epoch == epoch
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoteDirection { Up, Down }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserVote {
    NotVoted,
    VoteLater,
    Voted(VoteDirection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoteOp {
    Read,
    Confirm { expected: UserVote, direction: VoteDirection },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoteFailure { Unavailable, Unconfirmed }

pub type VoteResult = Result<UserVote, VoteFailure>;
pub(crate) type VoteSender = tokio::sync::oneshot::Sender<VoteResult>;
pub const WORKSHOP_VOTE_TIMEOUT: Duration = Duration::from_secs(18);

/// Cloning a queued command cannot duplicate its one vote or its receipt.
/// Dropping the exact visit's receiver revokes undispatched work.
#[derive(Clone)]
pub struct VoteRequest {
    scope: VoteScope,
    op: VoteOp,
    reply: Arc<std::sync::Mutex<Option<VoteSender>>>,
}

impl VoteRequest {
    pub fn new(scope: VoteScope, op: VoteOp)
        -> Option<(Self, tokio::sync::oneshot::Receiver<VoteResult>)>
    {
        if !scope.valid() || matches!(op, VoteOp::Confirm { expected, direction }
            if expected == UserVote::Voted(direction))
        {
            return None;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        Some((Self { scope, op, reply: Arc::new(std::sync::Mutex::new(Some(tx))) }, rx))
    }

    pub(crate) fn take(&self) -> Option<(VoteScope, VoteOp, VoteSender)> {
        self.reply.lock().ok()?.take().map(|reply| (self.scope, self.op, reply))
    }

    pub(crate) fn reject(&self) {
        if let Some((_, _, reply)) = self.take() {
            let _ = reply.send(Err(VoteFailure::Unavailable));
        }
    }
}

fn vote_summary(item: u64, reply: &CPublishedFileGetUserVoteSummaryResponse) -> VoteResult {
    // Proto defaults apply only to a single, matching receipt. No row,
    // malformed duplicates or contradictory bits cannot prove "not voted".
    let [row] = reply.summaries.as_slice() else { return Err(VoteFailure::Unavailable); };
    if row.publishedfileid() != item || item == 0 {
        return Err(VoteFailure::Unavailable);
    }
    match (row.vote_for(), row.vote_against(), row.vote_later()) {
        (true, false, false) => Ok(UserVote::Voted(VoteDirection::Up)),
        (false, true, false) => Ok(UserVote::Voted(VoteDirection::Down)),
        (false, false, true) => Ok(UserVote::VoteLater),
        (false, false, false) => Ok(UserVote::NotVoted),
        _ => Err(VoteFailure::Unavailable),
    }
}

fn valid_vote_target(scope: VoteScope, reply: &CPublishedFileGetDetailsResponse) -> bool {
    matches!(reply.publishedfiledetails.as_slice(), [row] if
        row.publishedfileid() == scope.item && row.consumer_appid() == scope.app
        && row.result() == net::eresult::OK as u32 && row.file_type() == 0 && !row.banned()
        && !row.spoiler_tag() && !row.maybe_inappropriate_sex()
        && !row.content_descriptorids.iter().any(|id| crate::hub::MATURE.contains(id)))
}

async fn read_user_vote(conn: &Connection, item: u64) -> VoteResult {
    let reply: CPublishedFileGetUserVoteSummaryResponse = conn.call(
        "PublishedFile.GetUserVoteSummary#1",
        &CPublishedFileGetUserVoteSummaryRequest { publishedfileids: vec![item] },
    ).await.map_err(|_| VoteFailure::Unavailable)?;
    vote_summary(item, &reply)
}

// The single write is reachable only through a matching pre-read. RPC OK
// alone is never displayed as success; the same live account must read it back.
async fn vote_with<Check, Read, Write>(
    op: VoteOp, live: impl Fn() -> bool,
    check: impl FnOnce() -> Check, read: impl Fn() -> Read,
    write: impl FnOnce(VoteDirection) -> Write,
) -> VoteResult
where
    Check: std::future::Future<Output = Result<(), VoteFailure>>,
    Read: std::future::Future<Output = VoteResult>,
    Write: std::future::Future<Output = Result<(), VoteFailure>>,
{
    if !live() { return Err(VoteFailure::Unavailable); }
    check().await?;
    if !live() { return Err(VoteFailure::Unavailable); }
    let before = read().await?;
    if !live() { return Err(VoteFailure::Unavailable); }
    let VoteOp::Confirm { expected, direction } = op else { return Ok(before); };
    let desired = UserVote::Voted(direction);
    if before != expected || before == desired {
        return Err(VoteFailure::Unconfirmed);
    }
    write(direction).await.map_err(|_| VoteFailure::Unconfirmed)?;
    if !live() { return Err(VoteFailure::Unconfirmed); }
    match read().await {
        Ok(after) if after == desired && live() => Ok(after),
        _ => Err(VoteFailure::Unconfirmed),
    }
}

pub(crate) async fn perform_vote(
    conn: Connection, scope: VoteScope, op: VoteOp, sender: VoteSender,
    current: impl Fn() -> bool,
) {
    let result = {
        let conn = &conn;
        let live = || current() && !sender.is_closed() && !conn.is_closed()
            && conn.is_logged_on() && conn.steam_id() == scope.owner;
        let work = vote_with(op, live, || async {
            // Verify actual app/file ownership independently of the UI.
            let reply = conn.call("PublishedFile.GetDetails#1", &CPublishedFileGetDetailsRequest {
                publishedfileids: vec![scope.item], appid: Some(scope.app),
                includevotes: Some(false), short_description: Some(true), ..Default::default()
            }).await.map_err(|_| VoteFailure::Unavailable)?;
            valid_vote_target(scope, &reply).then_some(()).ok_or(VoteFailure::Unavailable)
        }, || read_user_vote(conn, scope.item), |direction| async move {
            let rc = crate::game_ugc::vote(conn, scope.item, direction == VoteDirection::Up).await;
            (rc == net::eresult::OK).then_some(()).ok_or(VoteFailure::Unconfirmed)
        });
        tokio::time::timeout(WORKSHOP_VOTE_TIMEOUT, work).await
            .unwrap_or(Err(VoteFailure::Unconfirmed))
    };
    if current() && !conn.is_closed() && conn.is_logged_on() && conn.steam_id() == scope.owner {
        let _ = sender.send(result);
    }
}

#[cfg(test)]
#[test]
fn w52_workshop_user_vote_requires_single_exact_personal_receipt() {
    let mut reply = CPublishedFileGetUserVoteSummaryResponse::default();
    assert_eq!(vote_summary(7, &reply), Err(VoteFailure::Unavailable));
    reply.summaries.push(Default::default());
    reply.summaries[0].publishedfileid = Some(8);
    assert_eq!(vote_summary(7, &reply), Err(VoteFailure::Unavailable));
    reply.summaries[0].publishedfileid = Some(7);
    assert_eq!(vote_summary(7, &reply), Ok(UserVote::NotVoted));
    reply.summaries[0].vote_later = Some(true);
    assert_eq!(vote_summary(7, &reply), Ok(UserVote::VoteLater));
    reply.summaries[0].vote_later = Some(false);
    reply.summaries[0].vote_for = Some(true);
    assert_eq!(vote_summary(7, &reply), Ok(UserVote::Voted(VoteDirection::Up)));
    reply.summaries[0].vote_against = Some(true);
    assert_eq!(vote_summary(7, &reply), Err(VoteFailure::Unavailable));
    reply.summaries[0].vote_for = Some(false);
    assert_eq!(vote_summary(7, &reply), Ok(UserVote::Voted(VoteDirection::Down)));
    reply.summaries.push(reply.summaries[0].clone());
    assert_eq!(vote_summary(7, &reply), Err(VoteFailure::Unavailable));
}

#[cfg(test)]
#[test]
fn w52_workshop_vote_detail_guard_requires_visible_exact_app_and_item() {
    let scope = VoteScope { owner: 9, launch_epoch: 3, app: 42, item: 7, detail_attempt: 5 };
    let mut reply = CPublishedFileGetDetailsResponse::default();
    assert!(!valid_vote_target(scope, &reply));
    reply.publishedfiledetails.push(PublishedFileDetails {
        publishedfileid: Some(scope.item), consumer_appid: Some(scope.app),
        result: Some(net::eresult::OK as u32), ..Default::default()
    });
    assert!(valid_vote_target(scope, &reply));
    assert!(!valid_vote_target(VoteScope { app: 43, ..scope }, &reply));
    assert!(!valid_vote_target(VoteScope { item: 8, ..scope }, &reply));
    reply.publishedfiledetails[0].result = Some(net::eresult::ACCESS_DENIED as u32);
    assert!(!valid_vote_target(scope, &reply));
    reply.publishedfiledetails[0].result = Some(net::eresult::OK as u32);
    reply.publishedfiledetails[0].content_descriptorids = vec![crate::hub::MATURE[0]];
    assert!(!valid_vote_target(scope, &reply));
}

#[cfg(test)]
#[tokio::test]
async fn w52_workshop_vote_once_only_after_match_and_current_readback() {
    use std::{cell::Cell, future::ready};
    let scope = VoteScope { owner: 9, launch_epoch: 3, app: 42, item: 7, detail_attempt: 5 };
    assert!(scope.current(9, 3, true));
    assert!(!scope.current(8, 3, true) && !scope.current(9, 4, true) && !scope.current(9, 3, false));
    let op = VoteOp::Confirm { expected: UserVote::NotVoted, direction: VoteDirection::Up };
    let (request, mut receipt) = VoteRequest::new(scope, op).unwrap();
    let clone = request.clone();
    request.reject();
    assert!(clone.take().is_none());
    assert_eq!(receipt.try_recv().unwrap(), Err(VoteFailure::Unavailable));

    let up = UserVote::Voted(VoteDirection::Up);
    let down = UserVote::Voted(VoteDirection::Down);
    for (check_ok, before, after, disconnect, write_ok, expected_writes, expected) in [
        (true, Ok(UserVote::NotVoted), Ok(up), false, true, 1, Ok(up)),
        (false, Ok(UserVote::NotVoted), Ok(up), false, true, 0, Err(VoteFailure::Unavailable)),
        (true, Err(VoteFailure::Unavailable), Ok(up), false, true, 0, Err(VoteFailure::Unavailable)),
        (true, Ok(down), Ok(up), false, true, 0, Err(VoteFailure::Unconfirmed)),
        (true, Ok(UserVote::NotVoted), Ok(down), false, true, 1, Err(VoteFailure::Unconfirmed)),
        (true, Ok(UserVote::NotVoted), Ok(up), true, true, 1, Err(VoteFailure::Unconfirmed)),
        (true, Ok(UserVote::NotVoted), Ok(up), false, false, 1, Err(VoteFailure::Unconfirmed)),
    ] {
        let reads = Cell::new(0);
        let writes = Cell::new(0);
        let live = Cell::new(true);
        let result = vote_with(op, || live.get(),
            || ready(check_ok.then_some(()).ok_or(VoteFailure::Unavailable)),
            || {
                let count = reads.get();
                reads.set(count + 1);
                ready(if count == 0 { before } else { after })
            },
            |direction| {
                assert_eq!(direction, VoteDirection::Up);
                writes.set(writes.get() + 1);
                live.set(!disconnect);
                ready(write_ok.then_some(()).ok_or(VoteFailure::Unconfirmed))
            },
        ).await;
        assert_eq!((result, writes.get()), (expected, expected_writes));
        assert_eq!(reads.get(), if !check_ok { 0 } else if expected_writes == 1 && write_ok && !disconnect { 2 } else { 1 });
    }
    assert_eq!(vote_with(VoteOp::Read, || false,
        || -> std::future::Ready<_> { panic!("offline check must not dispatch") },
        || -> std::future::Ready<_> { panic!("offline read must not dispatch") },
        |_| -> std::future::Ready<_> { panic!("offline write must not dispatch") },
    ).await, Err(VoteFailure::Unavailable));
    assert_eq!(vote_with(VoteOp::Read, || true, || ready(Ok(())), || ready(Ok(up)),
        |_| -> std::future::Ready<_> { panic!("a read must never vote") },
    ).await, Ok(up));
}

/// Native Workshop favorites use the existing PublishedFile list, never
/// subscription state, download, or a global favorite-count statistic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FavoriteScope {
    pub owner: SteamId,
    pub launch_epoch: u64,
    pub app: AppId,
    pub item: u64,
}
impl FavoriteScope {
    fn valid(self) -> bool {
        self.owner != 0 && self.launch_epoch != 0 && self.app != 0
            && self.app <= i32::MAX as u32 && self.item != 0
    }
    pub(crate) fn current(self, owner: SteamId, epoch: u64, online: bool) -> bool {
        self.valid() && online && self.owner == owner && self.launch_epoch == epoch
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FavoriteOp {
    Read,
    Set { expected: bool, desired: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FavoriteFailure { Unavailable, Unconfirmed }
pub type FavoriteResult = Result<bool, FavoriteFailure>;
pub(crate) type FavoriteSender = tokio::sync::oneshot::Sender<FavoriteResult>;

/// Cloneable commands still have a single consumer. Dropping the UI's
/// visit-bound receiver cancels any operation not yet dispatched.
#[derive(Clone)]
pub struct FavoriteRequest {
    scope: FavoriteScope,
    op: FavoriteOp,
    reply: Arc<std::sync::Mutex<Option<FavoriteSender>>>,
}

impl FavoriteRequest {
    pub fn new(scope: FavoriteScope, op: FavoriteOp)
        -> Option<(Self, tokio::sync::oneshot::Receiver<FavoriteResult>)>
    {
        if !scope.valid() || matches!(op, FavoriteOp::Set { expected, desired } if expected == desired) {
            return None;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        Some((Self { scope, op, reply: Arc::new(std::sync::Mutex::new(Some(tx))) }, rx))
    }
    pub(crate) fn take(&self) -> Option<(FavoriteScope, FavoriteOp, FavoriteSender)> {
        self.reply.lock().ok()?.take().map(|reply| (self.scope, self.op, reply))
    }
    pub(crate) fn reject(&self) {
        if let Some((_, _, reply)) = self.take() {
            let _ = reply.send(Err(FavoriteFailure::Unavailable));
        }
    }
}

// A truncated/duplicated/failed favorites list is never authoritative
// absence. Positive membership requires the exact item on a valid page.
const FAVORITE_PAGE_SIZE: usize = 100;
const FAVORITE_MAX_PAGES: u32 = 20;

#[derive(Default)]
struct FavoriteScan {
    total: Option<u32>,
    offset_base: Option<u32>,
    seen: BTreeSet<u64>,
}
impl FavoriteScan {
    fn page(&mut self, target: u64, total: Option<u32>, start: Option<u32>, ids: &[u64])
        -> Result<Option<bool>, FavoriteFailure>
    {
        let total = total.ok_or(FavoriteFailure::Unavailable)?;
        // The proto only declares an optional startindex. Accept a
        // consistent zero- or one-based index when reported; never accept
        // skipped/overlapping reported positions.
        if let Some(start) = start {
            let Some(base) = start.checked_sub(self.seen.len() as u32) else {
                return Err(FavoriteFailure::Unavailable);
            };
            if base > 1 || self.offset_base.is_some_and(|prior| prior != base) {
                return Err(FavoriteFailure::Unavailable);
            }
            self.offset_base = Some(base);
        }
        if self.total.is_some_and(|prior| prior != total)
            || ids.len() > FAVORITE_PAGE_SIZE || self.seen.len().saturating_add(ids.len()) > total as usize
            || ids.iter().any(|id| *id == 0 || self.seen.contains(id))
            || ids.iter().copied().collect::<BTreeSet<_>>().len() != ids.len()
        {
            return Err(FavoriteFailure::Unavailable);
        }
        self.total = Some(total);
        self.seen.extend(ids.iter().copied());
        if self.seen.contains(&target) { return Ok(Some(true)); }
        if self.seen.len() == total as usize { return Ok(Some(false)); }
        if ids.len() != FAVORITE_PAGE_SIZE { return Err(FavoriteFailure::Unavailable); }
        Ok(None)
    }
}

async fn favorite_read(conn: &Connection, scope: FavoriteScope, live: &impl Fn() -> bool)
    -> FavoriteResult
{
    let mut scan = FavoriteScan::default();
    for page in 1..=FAVORITE_MAX_PAGES {
        if !live() { return Err(FavoriteFailure::Unavailable); }
        let req = CPublishedFileGetUserFilesRequest {
            steamid: Some(scope.owner), appid: Some(scope.app), page: Some(page),
            numperpage: Some(FAVORITE_PAGE_SIZE as u32), r#type: Some("myfavorites".into()),
            ids_only: Some(true), return_vote_data: Some(false), cache_max_age_seconds: Some(0),
            ..Default::default()
        };
        let r: CPublishedFileGetUserFilesResponse = conn.call("PublishedFile.GetUserFiles#1", &req)
            .await.map_err(|_| FavoriteFailure::Unavailable)?;
        if !live() { return Err(FavoriteFailure::Unavailable); }
        let ids: Vec<_> = r.publishedfiledetails.iter().map(|d| d.publishedfileid()).collect();
        if let Some(found) = scan.page(scope.item, r.total, r.startindex, &ids)? { return Ok(found); }
    }
    Err(FavoriteFailure::Unavailable)
}

// Called only by the authenticated actor after exact owner/login/online
// admission. No account credentials, local configuration or downloads.
pub(crate) async fn perform_favorite(
    conn: Connection, scope: FavoriteScope, op: FavoriteOp, reply: FavoriteSender,
    current: impl Fn() -> bool,
) {
    let result = {
        let live = || current() && !reply.is_closed() && !conn.is_closed();
        let work = async {
            if !live() { return Err(FavoriteFailure::Unavailable); }
            let details: CPublishedFileGetDetailsResponse = conn.call("PublishedFile.GetDetails#1",
                &CPublishedFileGetDetailsRequest { publishedfileids: vec![scope.item], ..Default::default() })
                .await.map_err(|_| FavoriteFailure::Unavailable)?;
            if !live() || details.publishedfiledetails.len() != 1
                || !details.publishedfiledetails.iter().all(|d| d.publishedfileid() == scope.item
                    && d.consumer_appid() == scope.app && d.result() == 1 && !d.banned()) {
                return Err(FavoriteFailure::Unavailable);
            }
            let actual = favorite_read(&conn, scope, &live).await?;
            let FavoriteOp::Set { expected, desired } = op else { return Ok(actual); };
            // A late selection or changed server value must not be treated as
            // permission to toggle. list=2 is the existing Steam favorite
            // mutation (game_ugc.rs); list 1/subscriptions is not involved.
            if actual != expected || !live() { return Err(FavoriteFailure::Unconfirmed); }
            let rc = crate::game_ugc::subscribe(&conn, scope.app, scope.item, 2, desired).await;
            if rc != net::eresult::OK || !live() { return Err(FavoriteFailure::Unconfirmed); }
            match favorite_read(&conn, scope, &live).await {
                Ok(confirmed) if confirmed == desired => Ok(confirmed),
                _ => Err(FavoriteFailure::Unconfirmed),
            }
        };
        tokio::time::timeout(Duration::from_secs(20), work).await
            .unwrap_or(Err(FavoriteFailure::Unconfirmed))
    };
    if current() && !conn.is_closed() {
        let _ = reply.send(result);
    }
}

#[test]
fn w52_favorite_scan_requires_complete_exact_membership_and_single_use_scope() {
    let scope = FavoriteScope { owner: 7, launch_epoch: 9, app: 42, item: 77 };
    assert!(scope.current(7, 9, true));
    assert!(!scope.current(8, 9, true) && !scope.current(7, 10, true) && !scope.current(7, 9, false));
    let (request, mut rx) = FavoriteRequest::new(scope, FavoriteOp::Set { expected: false, desired: true }).unwrap();
    let duplicate = request.clone();
    let (_, _, reply) = request.take().unwrap();
    duplicate.reject();
    assert!(duplicate.take().is_none());
    reply.send(Ok(true)).unwrap();
    assert_eq!(rx.try_recv().unwrap(), Ok(true));
    assert!(FavoriteRequest::new(scope, FavoriteOp::Set { expected: true, desired: true }).is_none());
    assert_eq!(FavoriteScan::default().page(77, Some(0), Some(0), &[]), Ok(Some(false)));
    assert_eq!(FavoriteScan::default().page(77, Some(1), Some(0), &[77]), Ok(Some(true)));
    assert!(FavoriteScan::default().page(77, None, None, &[]).is_err());
    assert!(FavoriteScan::default().page(77, Some(2), None, &[1]).is_err());
    assert!(FavoriteScan::default().page(77, Some(2), None, &[77,77]).is_err());
    let first: Vec<_> = (1000..1100).collect();
    let mut scan = FavoriteScan::default();
    assert_eq!(scan.page(77, Some(101), Some(0), &first), Ok(None));
    assert_eq!(scan.page(77, Some(101), Some(100), &[77]), Ok(Some(true)));
    let mut scan = FavoriteScan::default();
    assert_eq!(scan.page(77, Some(101), Some(1), &first), Ok(None));
    assert_eq!(scan.page(77, Some(101), Some(101), &[88]), Ok(Some(false)));
    let mut scan = FavoriteScan::default();
    assert_eq!(scan.page(77, Some(101), Some(0), &first), Ok(None));
    assert!(scan.page(77, Some(101), Some(99), &[88]).is_err());
    let mut scan = FavoriteScan::default();
    assert_eq!(scan.page(77, Some(101), Some(0), &first), Ok(None));
    assert!(scan.page(77, Some(100), Some(100), &[]).is_err());
}

// Consume each requested id once. Never let an unrelated detail choose a path.
fn take_detail(
    pending: &mut std::collections::BTreeSet<u64>,
    app: AppId,
    id: u64,
    consumer: AppId,
    banned: bool,
    success: bool,
) -> Option<bool> {
    if id == 0 || !pending.remove(&id) {
        return None;
    }
    Some(success && app != 0 && app == consumer && !banned)
}

#[test]
fn workshop_details_must_belong_to_the_requested_game() {
    let mut pending = [7, 8, 9, 10, 11].into();
    assert_eq!(take_detail(&mut pending, 42, 0, 42, false, true), None);
    assert_eq!(take_detail(&mut pending, 42, 99, 42, false, true), None);
    assert_eq!(take_detail(&mut pending, 42, 7, 42, false, true), Some(true));
    assert_eq!(take_detail(&mut pending, 42, 7, 42, false, true), None);
    assert_eq!(take_detail(&mut pending, 42, 8, 43, false, true), Some(false));
    assert_eq!(take_detail(&mut pending, 42, 9, 42, true, true), Some(false));
    assert_eq!(take_detail(&mut pending, 42, 10, 42, false, false), Some(false));
    assert_eq!(pending, [11].into());
}

#[derive(Debug, Default)]
struct DependencyGaps {
    ambiguous: BTreeSet<u64>,
    missing: std::collections::BTreeSet<u64>,
    deferred: std::collections::BTreeSet<u64>,
    more_deferred: bool,
}

impl DependencyGaps {
    fn defer(&mut self, id: u64, cap: usize) {
        if !self.deferred.contains(&id) {
            if self.deferred.len() < cap.clamp(1, MAX_DEPENDENCY_ITEMS) { self.deferred.insert(id); }
            else { self.more_deferred = true; }
        }
    }
}

/// Resolve seed items and their transitive `children` dependencies using
/// bounded BFS (`depth <= max_depth`, total unique items `<= max_items`,
/// `HashSet` visited guard for cycle safety).
async fn resolve_dependencies_bfs<T, F, Fut>(
    seeds: Vec<u64>,
    max_depth: usize,
    max_items: usize,
    check_current: impl Fn() -> Result<(), String>,
    mut fetch_batch: F,
) -> Result<(Vec<(u64, T)>, HashSet<u64>, DependencyGaps), String>
where
    F: FnMut(Vec<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<(u64, T, Vec<u64>)>, String>>,
{
    let mut visited: HashSet<u64> = HashSet::new();
    let mut frontier: Vec<(u64, usize)> = Vec::new();
    let max_items = max_items.min(MAX_DEPENDENCY_ITEMS);
    let mut gaps = DependencyGaps::default();
    for id in seeds {
        if id == 0 || visited.contains(&id) { continue; }
        if visited.len() == max_items { gaps.defer(id, max_items); continue; }
        visited.insert(id);
        frontier.push((id, 0));
    }
    let mut resolved = Vec::new();
    while !frontier.is_empty() {
        let batch_ids: Vec<u64> = frontier.iter().map(|&(id, _)| id).collect();
        let depth_by_id: HashMap<u64, usize> = frontier.iter().copied().collect();
        // A retired attempt must not request another frontier or admit a late reply.
        check_current()?;
        let fetched = fetch_batch(batch_ids.clone()).await;
        check_current()?;
        let fetched = fetched?;
        // An ambiguous detail must not choose a payload or introduce children.
        // Count only requested IDs: bookkeeping remains bounded by the frontier.
        let mut seen = HashSet::new();
        let ambiguous: HashSet<_> = fetched.iter()
            .map(|(id, _, _)| *id)
            .filter(|id| depth_by_id.contains_key(id) && !seen.insert(*id))
            .collect();
        let mut returned: HashSet<u64> = HashSet::new();
        let mut next_frontier = Vec::new();
        for (id, item, children) in fetched {
            let Some(&depth) = depth_by_id.get(&id) else { continue };
            if ambiguous.contains(&id) || !returned.insert(id) {
                continue;
            }
            resolved.push((id, item));
            for cid in children {
                if cid == 0 || visited.contains(&cid) { continue; }
                if depth >= max_depth || visited.len() == max_items { gaps.defer(cid, max_items); continue; }
                visited.insert(cid);
                next_frontier.push((cid, depth + 1));
            }
        }
        for id in batch_ids {
            if ambiguous.contains(&id) {
                gaps.ambiguous.insert(id);
            } else if !returned.contains(&id) {
                gaps.missing.insert(id);
            }
        }
        frontier = next_frontier;
    }
    Ok((resolved, visited, gaps))
}


#[test]
fn w53_workshop_retired_details_do_not_admit_children_or_publish() {
    use std::{
        cell::{Cell, RefCell},
        future::{Future, poll_fn},
        task::{Context, Poll, Waker},
    };

    for reply in [
        Ok(vec![(1, "parent", vec![2])]),
        Ok(vec![(1, "parent", vec![])]),
        Err("synthetic denied detail request".to_owned()),
    ] {
        let live = Cell::new(true);
        let calls = RefCell::new(Vec::new());
        let mut lookup = std::pin::pin!(resolve_dependencies_bfs(
            vec![1],
            4,
            8,
            || live.get().then_some(()).ok_or_else(|| SyncBlock::Unconfirmed.message().into()),
            |batch| {
                calls.borrow_mut().push(batch.clone());
                assert_eq!(batch, [1], "a retired request must not start another detail batch");
                let mut reply = Some(reply.clone());
                let mut waiting = true;
                poll_fn(move |cx| {
                    if std::mem::take(&mut waiting) {
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                    Poll::Ready(reply.take().unwrap())
                })
            },
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(lookup.as_mut().poll(&mut cx).is_pending());
        live.set(false);
        let Poll::Ready(result) = lookup.as_mut().poll(&mut cx) else {
            panic!("retired lookup did not stop after the outstanding reply");
        };
        assert_eq!(result.unwrap_err(), SyncBlock::Unconfirmed.message());
        assert_eq!(*calls.borrow(), [vec![1]]);
    }
}

#[test]
fn w53_workshop_unconfirmed_lookup_stops_before_dispatch() {
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };

    let mut lookup = std::pin::pin!(resolve_dependencies_bfs(
        vec![1],
        4,
        8,
        || Err(SyncBlock::Unconfirmed.message().into()),
        |_| -> std::future::Ready<Result<Vec<(u64, (), Vec<u64>)>, String>> {
            panic!("retired lookup must not dispatch")
        },
    ));
    let mut cx = Context::from_waker(Waker::noop());
    let Poll::Ready(result) = lookup.as_mut().poll(&mut cx) else {
        panic!("retired lookup unexpectedly awaited the service");
    };
    assert_eq!(result.unwrap_err(), SyncBlock::Unconfirmed.message());
}

#[test]
fn w53_workshop_dependency_denial_stays_an_error_and_fresh_retry_completes() {
    use std::{
        future::{Future, ready},
        task::{Context, Poll, Waker},
    };

    for denied in [true, false] {
        let mut calls = Vec::new();
        {
            let mut lookup = std::pin::pin!(resolve_dependencies_bfs(
                vec![1],
                4,
                8,
                || Ok(()),
                |batch| {
                    calls.push(batch.clone());
                    ready(match batch.as_slice() {
                        [1] => Ok(vec![(1, "parent", vec![2])]),
                        [2] if denied => Err("synthetic dependency not authorized".to_owned()),
                        [2] => Ok(vec![(2, "child", vec![])]),
                        _ => panic!("unexpected dependency request: {batch:?}"),
                    })
                },
            ));
            let mut cx = Context::from_waker(Waker::noop());
            let Poll::Ready(result) = lookup.as_mut().poll(&mut cx) else {
                panic!("synthetic replies are immediate");
            };
            if denied {
                assert_eq!(result.unwrap_err(), "synthetic dependency not authorized");
            } else {
                let (resolved, visited, gaps) = result.unwrap();
                assert_eq!(resolved, [(1, "parent"), (2, "child")]);
                assert_eq!(visited, HashSet::from([1, 2]));
                assert!(gaps.missing.is_empty() && gaps.ambiguous.is_empty() && gaps.deferred.is_empty());
            }
        }
        assert_eq!(calls, [vec![1], vec![2]]);
    }
}

/// Download (or update) `items`, or every subscribed item when `items` is
/// empty. Traverses `d.children` dependencies via bounded BFS (depth cap `<= 4`,
/// item cap <= 128, cycle-safe) on both single-item and full-app sync.
/// A subscription snapshot is not authority to remove local content.
pub async fn sync(
    conn: &Connection,
    me: SteamId,
    app: AppId,
    library: &Path,
    cell_id: u32,
    items: Vec<u64>,
    options: SyncOptions,
) -> Result<Report, String> {
    sync_path(conn, me, app, library, cell_id, items, options, None).await
}

pub(crate) async fn sync_game_observed(
    conn: &Connection, me: SteamId, app: AppId, library: &Path, cell_id: u32,
    readback: Arc<GameTransferReadback>,
) -> Result<Report, String> {
    // No new install/scan/publication grant: this is the existing game sync
    // path with only the worker's observation sink attached.
    let mut gate = SyncGate::new(Arc::new(|| Ok(())));
    let item = readback.item;
    gate.game_readback = Some(readback);
    sync_path(conn, me, app, library, cell_id, vec![item], SyncOptions::default(), Some(&gate)).await
}

pub(crate) async fn sync_guarded(
    conn: &Connection, me: SteamId, app: AppId, library: &Path, cell_id: u32, items: Vec<u64>,
    options: SyncOptions, gate: &SyncGate,
) -> SyncResult {
    let result = sync_path(conn, me, app, library, cell_id, items, options, Some(gate)).await;
    // If supersession raced a depot cancellation or an installer error, it
    // is an unconfirmed authority, not a transfer failure.
    if gate.publication.is_some() { let _ = gate.check(); }
    if let Some(reason) = gate.failure() { return Err(reason); }
    result.map_err(|_| SyncBlock::Failed)
}

#[allow(clippy::too_many_arguments)]
async fn sync_path(
    conn: &Connection, me: SteamId, app: AppId, library: &Path, cell_id: u32, items: Vec<u64>,
    options: SyncOptions, gate: Option<&SyncGate>,
) -> Result<Report, String> {
    ensure_sync(gate)?;
    sync_with_catalogue_guarded(
        conn, me, app, library, cell_id, items, options, subscribed(conn, me, app), gate,
        |batch| async move {
            let req = CPublishedFileGetDetailsRequest {
                publishedfileids: batch,
                includechildren: Some(true),
                ..Default::default()
            };
            conn.call("PublishedFile.GetDetails#1", &req).await.map_err(|e| {
                let diag = e.diagnostic();
                tracing::warn!(
                    app_id = app,
                    error_class = diag.class.code(),
                    retryable = diag.retryable,
                    http_status = diag.http_status,
                    eresult = diag.eresult,
                    "workshop: PublishedFile.GetDetails failed"
                );
                e.to_string()
            })
        },
    ).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateReason {
    UpToDate,
    NotInstalled,
    ManifestChanged,
    TimestampNewer,
    TimestampDrift,
    LegacySizeChanged,
    IncompleteLocalStage,
    MissingOrEmptyLocalDir,
    CorruptLocalPath,
}

impl UpdateReason {
    const fn code(self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::NotInstalled => "not_installed",
            Self::ManifestChanged => "manifest_changed",
            Self::TimestampNewer => "timestamp_newer",
            Self::TimestampDrift => "timestamp_drift",
            Self::LegacySizeChanged => "legacy_size_changed",
            Self::IncompleteLocalStage => "incomplete_local_stage",
            Self::MissingOrEmptyLocalDir => "missing_or_empty_local_dir",
            Self::CorruptLocalPath => "corrupt_local_path",
        }
    }
}

const MAX_LOCAL_SCAN_DEPTH: usize = 16;
const MAX_LOCAL_SCAN_ENTRIES: usize = 16_384;

fn is_plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && plain_record_part(&m))
}

fn dir_has_any_entry(dir: &Path) -> bool {
    std::fs::read_dir(dir).ok().and_then(|mut it| it.next()).is_some()
}

fn is_sirpart_name(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().to_ascii_lowercase().ends_with(".sirpart")
}

/// Bounded, symlink-safe scan for leftover `.sirpart` staging files inside a
/// private Workshop item directory. Returns `true` when any `.sirpart` is
/// found or when the directory cannot be safely inspected.
fn has_incomplete_sirpart(dir: &Path) -> bool {
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((cur, depth)) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&cur) else { return true };
        if !meta.is_dir() || !plain_record_part(&meta) {
            return true;
        }
        let Ok(entries) = std::fs::read_dir(&cur) else { return true };
        for entry in entries {
            seen += 1;
            if seen > MAX_LOCAL_SCAN_ENTRIES {
                tracing::warn!(
                    entries_scanned = seen,
                    max_entries = MAX_LOCAL_SCAN_ENTRIES,
                    "workshop: .sirpart scan reached entry limit"
                );
                return false;
            }
            let Ok(entry) = entry else { return true };
            if is_sirpart_name(&entry.file_name()) {
                return true;
            }
            let path = entry.path();
            let Ok(em) = std::fs::symlink_metadata(&path) else { return true };
            if !plain_record_part(&em) {
                return true;
            }
            if em.is_dir() && depth < MAX_LOCAL_SCAN_DEPTH {
                stack.push((path, depth + 1));
            }
        }
    }
    false
}

/// Remove leftover `.sirpart` files inside a private Workshop item directory
/// ONLY after a full `depot::install` has committed every manifest file.
/// Never follows symlinks and never touches non-`.sirpart` mod files.
/// Returns `(removed_count, failed_count, scan_truncated)`.
fn cleanup_orphan_sirparts(dir: &Path) -> (usize, usize, bool) {
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    let mut removed = 0usize;
    let mut failed = 0usize;
    while let Some((cur, depth)) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&cur) else { continue };
        if !meta.is_dir() || !plain_record_part(&meta) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&cur) else { continue };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_LOCAL_SCAN_ENTRIES {
                return (removed, failed, true);
            }
            let path = entry.path();
            let Ok(em) = std::fs::symlink_metadata(&path) else { continue };
            if !plain_record_part(&em) {
                continue;
            }
            if em.is_file() && is_sirpart_name(&entry.file_name()) {
                match std::fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(_) => failed += 1,
                }
            } else if em.is_dir() && depth < MAX_LOCAL_SCAN_DEPTH {
                stack.push((path, depth + 1));
            }
        }
    }
    (removed, failed, false)
}

/// Decide whether one Workshop item is genuinely up-to-date or requires an
/// install/update/resume pass. Recognizes pre-isolation Aurora records in
/// `external_dir` without trusting a Steam copy whose own ACF is stale or
/// masking a corrupt/symlinked private path.
#[allow(clippy::too_many_arguments)]
fn classify_item_update(
    installed: Option<&Installed>,
    external_record: Option<(Option<u64>, Option<u64>)>,
    private_dir: &Path,
    external_dir_exists: bool,
    remote_manifest: u64,
    remote_updated: u32,
    remote_file_size: u64,
) -> UpdateReason {
    let private_meta = std::fs::symlink_metadata(private_dir).ok();
    let private_dir_present = private_meta.is_some();
    let private_dir_exists = private_meta.as_ref().is_some_and(|m| m.is_dir() && plain_record_part(m));
    if private_dir_present && !private_dir_exists {
        return UpdateReason::CorruptLocalPath;
    }

    let steam_current = external_dir_exists
        && external_record.is_some_and(|(m, t)| {
            m == Some(remote_manifest) && t.is_some_and(|n| n >= u64::from(remote_updated))
        });

    if let Some(i) = installed {
        if i.manifest != remote_manifest {
            return if !private_dir_present && steam_current {
                UpdateReason::UpToDate
            } else {
                UpdateReason::ManifestChanged
            };
        }
        if i.updated < remote_updated {
            return if !private_dir_present && steam_current {
                UpdateReason::UpToDate
            } else {
                UpdateReason::TimestampNewer
            };
        }
        if remote_manifest == 0 && remote_updated > 0 && i.updated > remote_updated {
            return UpdateReason::TimestampDrift;
        }
        if remote_manifest == 0 && remote_file_size > 0 && i.size != remote_file_size {
            return UpdateReason::LegacySizeChanged;
        }
        if private_dir_exists {
            if has_incomplete_sirpart(private_dir) {
                return UpdateReason::IncompleteLocalStage;
            }
            if i.size > 0 && !dir_has_any_entry(private_dir) {
                return UpdateReason::MissingOrEmptyLocalDir;
            }
            return UpdateReason::UpToDate;
        }
        // Pre-isolation Aurora records may still point into Steam's content tree.
        // Only honor that fallback when Steam's own ACF does not prove it stale.
        let external_conflicts = external_record.is_some_and(|(m, t)| {
            m != Some(remote_manifest) || !t.is_some_and(|n| n >= u64::from(remote_updated))
        });
        if external_dir_exists && !external_conflicts {
            return UpdateReason::UpToDate;
        }
        return UpdateReason::MissingOrEmptyLocalDir;
    }

    if !private_dir_present && steam_current {
        return UpdateReason::UpToDate;
    }
    UpdateReason::NotInstalled
}

enum CdnState {
    Pending,
    Ready(Arc<depot::Cdn>),
    Failed(String),
}

struct WorkshopServerRefresher {
    conn: Connection,
    cell_id: u32,
    app: AppId,
}

impl depot::cdn::ServerPoolRefresher for WorkshopServerRefresher {
    fn refresh(&self) -> depot::cdn::ServerRefreshFuture {
        let conn = self.conn.clone();
        let cell_id = self.cell_id;
        let app = self.app;
        Box::pin(async move {
            crate::download::content_servers_for_apps(&conn, cell_id, &[app])
                .await
                .map_err(|e| {
                    let diag = e.diagnostic();
                    tracing::warn!(
                        app_id = app,
                        cell_id,
                        error_class = diag.class.code(),
                        retryable = diag.retryable,
                        http_status = diag.http_status,
                        "workshop: mid-sync CDN server pool refresh failed"
                    );
                    e.to_string()
                })
        })
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn sync_with_catalogue<F, Fut>(
    conn: &Connection, me: SteamId, app: AppId, library: &Path, cell_id: u32, items: Vec<u64>,
    options: SyncOptions, subscriptions: impl std::future::Future<Output = Result<Vec<u64>, String>>,
    details: F,
) -> Result<Report, String>
where
    F: FnMut(Vec<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<CPublishedFileGetDetailsResponse, String>>,
{
    sync_with_catalogue_guarded(conn, me, app, library, cell_id, items, options,
        subscriptions, None, details).await
}

#[allow(clippy::too_many_arguments)]
async fn sync_with_catalogue_guarded<F, Fut>(
    conn: &Connection,
    me: SteamId,
    app: AppId,
    library: &Path,
    cell_id: u32,
    items: Vec<u64>,
    options: SyncOptions,
    subscriptions: impl std::future::Future<Output = Result<Vec<u64>, String>>,
    gate: Option<&SyncGate>,
    details: F,
) -> Result<Report, String>
where
    F: FnMut(Vec<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<CPublishedFileGetDetailsResponse, String>>,
{
    ensure_sync(gate)?;
    let conn = conn.clone();
    let cdn_state = Arc::new(tokio::sync::Mutex::new(CdnState::Pending));
    let owned_record = workshop_record_path(library, app);
    sync_with_ops_guarded(me, app, library, items, subscriptions, details, move |d, dir| {
        let conn = conn.clone();
        let options = options.clone();
        let cdn_state = cdn_state.clone();
        let owned_record = owned_record.clone();
        async move {
            ensure_sync(gate)?;
            let manifest = d.hcontent_file();
            if manifest != 0 {
                let cdn = {
                    let mut guard = cdn_state.lock().await;
                    match &*guard {
                        CdnState::Ready(c) => Ok(c.clone()),
                        CdnState::Failed(err) => Err(err.clone()),
                        CdnState::Pending => {
                            match crate::download::content_servers_for_apps(&conn, cell_id, &[app]).await {
                                Ok(mut servers) => {
                                    let valid_preferred =
                                        options.preferred_host.clone().filter(|h| depot::cdn::valid_host(h));
                                    if let Some(host) = valid_preferred.as_ref() {
                                        if let Some(pos) = servers.iter().position(|s| {
                                            s.host == *host || s.effective_vhost() == host.as_str()
                                        }) {
                                            let entry = servers.remove(pos);
                                            servers.insert(0, entry);
                                        } else {
                                            servers.insert(0, depot::Server::simple(host.clone(), true, 0.0));
                                        }
                                    }
                                    let mut builder = depot::Cdn::new(servers)
                                        .with_proxy(crate::download::cdn_proxy_config())
                                        .with_auth_provider(crate::download::cdn_auth_provider(conn.clone(), app))
                                        .with_server_refresher(Arc::new(WorkshopServerRefresher {
                                            conn: conn.clone(),
                                            cell_id,
                                            app,
                                        }));
                                    if let Some(host) = valid_preferred {
                                        builder = builder.with_preferred_host(host);
                                    }
                                    let c = Arc::new(builder);
                                    if c.server_count() == 0 {
                                        let msg = "Steam returned no eligible content servers".to_string();
                                        tracing::warn!(
                                            app_id = app,
                                            publishedfileid = d.publishedfileid(),
                                            cell_id,
                                            "workshop: no eligible CDN servers returned"
                                        );
                                        *guard = CdnState::Failed(msg.clone());
                                        Err(msg)
                                    } else {
                                        c.rank().await;
                                        *guard = CdnState::Ready(c.clone());
                                        Ok(c)
                                    }
                                }
                                Err(err) => {
                                    let diag = err.diagnostic();
                                    let msg = err.to_string();
                                    tracing::warn!(
                                        app_id = app,
                                        publishedfileid = d.publishedfileid(),
                                        cell_id,
                                        error_class = diag.class.code(),
                                        retryable = diag.retryable,
                                        http_status = diag.http_status,
                                        "workshop: CDN server discovery failed"
                                    );
                                    if !diag.retryable {
                                        *guard = CdnState::Failed(msg.clone());
                                    }
                                    Err(msg)
                                }
                            }
                        }
                    }
                }?;
                let ws_root = owned_record.as_deref().and_then(|p| p.parent()).map(|p| p.join("workshop"));
                let prev_gid = owned_record
                    .as_deref()
                    .and_then(|p| Record::read(p, app).ok())
                    .and_then(|r| r.installed.get(&d.publishedfileid()).map(|i| i.manifest))
                    .filter(|&m| m != 0 && m != manifest);
                depot_item_with_id_and_cache(
                    &conn,
                    cdn,
                    app,
                    d.publishedfileid(),
                    manifest,
                    prev_gid,
                    ws_root.as_deref(),
                    &dir,
                    options.concurrency,
                    options.limit_kbps,
                    gate,
                )
                .await
            } else if !d.file_url().is_empty() {
                if d.file_size() > MAX_LEGACY_ITEM_BYTES as u64 {
                    tracing::warn!(
                        app_id = app,
                        publishedfileid = d.publishedfileid(),
                        file_size = d.file_size(),
                        max_bytes = MAX_LEGACY_ITEM_BYTES,
                        "workshop: legacy item exceeds size cap"
                    );
                    Err("Workshop item exceeds 512 MiB limit".into())
                } else {
                    let expected_size = (d.file_size() > 0).then_some(d.file_size());
                    let ctx = LegacyDiagContext { app_id: app, publishedfileid: d.publishedfileid() };
                    legacy_item_with_context(ctx, d.file_url(), d.filename(), &[], expected_size, &dir, gate).await
                }
            } else {
                tracing::warn!(
                    app_id = app,
                    publishedfileid = d.publishedfileid(),
                    "workshop: item details contain neither manifest nor legacy file_url"
                );
                Err("Steam has no files for this item".into())
            }
        }
    }, gate)
    .await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn sync_with_ops<F, Fut, I, IFut>(
    me: SteamId, app: AppId, library: &Path, items: Vec<u64>,
    subscriptions: impl std::future::Future<Output = Result<Vec<u64>, String>>,
    details: F, install_item: I,
) -> Result<Report, String>
where
    F: FnMut(Vec<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<CPublishedFileGetDetailsResponse, String>>,
    I: FnMut(PublishedFileDetails, PathBuf) -> IFut,
    IFut: std::future::Future<Output = Result<u64, String>>,
{
    sync_with_ops_guarded(me, app, library, items, subscriptions, details, install_item, None).await
}

#[allow(clippy::too_many_arguments)]
async fn sync_with_ops_guarded<F, Fut, I, IFut>(
    me: SteamId,
    app: AppId,
    library: &Path,
    items: Vec<u64>,
    subscriptions: impl std::future::Future<Output = Result<Vec<u64>, String>>,
    mut details: F,
    mut install_item: I,
    gate: Option<&SyncGate>,
) -> Result<Report, String>
where
    F: FnMut(Vec<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<CPublishedFileGetDetailsResponse, String>>,
    I: FnMut(PublishedFileDetails, PathBuf) -> IFut,
    IFut: std::future::Future<Output = Result<u64, String>>,
{
    ensure_sync(gate)?;
    let explicit_items = !items.is_empty();
    let ids = if explicit_items { items } else { subscriptions.await? };
    ensure_sync(gate)?;
    let mut report = Report::default();
    let seed_ids: Vec<u64> = ids.into_iter().filter(|&id| id != 0).collect();
    if seed_ids.is_empty() {
        tracing::debug!(app_id = app, explicit_items, "workshop sync skipped: no seed items");
        return Ok(report);
    }
    tracing::debug!(app_id = app, seed_count = seed_ids.len(), explicit_items, "workshop sync starting");

    let owned = workshop_record_path(library, app).ok_or("Aurora Workshop record directory unavailable")?;
    let private = owned.parent().ok_or("invalid Aurora Workshop record")?;
    let ws = private.join("workshop");
    let record = Record::read(&owned, app).map_err(|e| {
        tracing::warn!(app_id = app, error = %e, "workshop: private Aurora record unreadable; aborting sync");
        e.to_string()
    })?;
    let external = depot::install::resolve_inside(library, "steamapps/workshop").ok();
    let external_items = match external.as_deref() {
        Some(p) => match steam_records(p, app) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(
                    app_id = app,
                    error = %e,
                    "workshop: external Steam ACF unreadable; continuing with private record only"
                );
                BTreeMap::new()
            }
        },
        None => BTreeMap::new(),
    };
    let (resolved, _, gaps) = resolve_dependencies_bfs(
        seed_ids,
        MAX_DEPENDENCY_DEPTH,
        MAX_DEPENDENCY_ITEMS,
        || ensure_sync(gate),
        |batch| {
            let response = details(batch);
            async move {
                let resp = response.await?;
                Ok(resp
                    .publishedfiledetails
                    .into_iter()
                    .map(|d| {
                        let id = d.publishedfileid();
                        let valid = d.result() == 1 && app != 0 && d.consumer_appid() == app && !d.banned();
                        let children = if valid {
                            d.children
                                .iter()
                                .filter(|c| c.file_type() == 0)
                                .map(|c| c.publishedfileid())
                                .filter(|&cid| cid != 0 && cid != id)
                                .collect()
                        } else {
                            Vec::new()
                        };
                        (id, d, children)
                    })
                    .collect())
            }
        },
    )
    .await?;
    // A second copy can appear while subscribed/detail pages are in flight.
    // Recheck the complete candidate set before any new staged writes.
    if let Some(gate) = gate { gate.after_catalogue().await?; }

    let mut up_to_date_count = 0usize;
    let mut pending: std::collections::BTreeSet<u64> = resolved.iter().map(|(id, _)| *id).collect();
    for (_, d) in &resolved {
        let id = d.publishedfileid();
        match take_detail(&mut pending, app, id, d.consumer_appid(), d.banned(), d.result() == 1) {
            None => continue,
            Some(false) => {
                tracing::warn!(
                    app_id = app,
                    publishedfileid = id,
                    consumer_appid = d.consumer_appid(),
                    banned = d.banned(),
                    result = d.result(),
                    "workshop item unavailable for app"
                );
                report.failed.push((id, id.to_string(), "Workshop item unavailable for this game".into()));
                continue;
            }
            Some(true) => {}
        }
        let title = d.title().to_string();
        let manifest = d.hcontent_file();
        let dir = match depot::install::resolve_inside(&ws, &format!("content/{app}/{id}")) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(app_id = app, publishedfileid = id, error = %e, "workshop item path rejected");
                report.failed.push((id, title, e.to_string()));
                continue;
            }
        };
        let external_dir = external
            .as_deref()
            .and_then(|ws| depot::install::resolve_inside(ws, &format!("content/{app}/{id}")).ok())
            .is_some_and(|p| is_plain_dir(&p));
        let local_rec = record.installed.get(&id);
        let reason = classify_item_update(
            local_rec,
            external_items.get(&id).copied(),
            &dir,
            external_dir,
            manifest,
            d.time_updated(),
            d.file_size(),
        );
        if reason == UpdateReason::UpToDate {
            up_to_date_count += 1;
            if let Some(local) = local_rec
                && local.updated > d.time_updated()
            {
                tracing::debug!(
                    app_id = app,
                    publishedfileid = id,
                    manifest,
                    local_updated = local.updated,
                    remote_updated = d.time_updated(),
                    reason = reason.code(),
                    "workshop item up-to-date despite local timestamp ahead of remote"
                );
            } else {
                tracing::debug!(
                    app_id = app,
                    publishedfileid = id,
                    manifest,
                    remote_updated = d.time_updated(),
                    reason = reason.code(),
                    "workshop item already up-to-date"
                );
            }
            continue;
        }
        tracing::info!(
            app_id = app,
            publishedfileid = id,
            reason = reason.code(),
            local_manifest = local_rec.map(|i| i.manifest),
            remote_manifest = manifest,
            local_updated = local_rec.map(|i| i.updated),
            remote_updated = d.time_updated(),
            local_size = local_rec.map(|i| i.size),
            remote_size = d.file_size(),
            "workshop item requires update or install"
        );
        ensure_sync(gate)?;
        // Only an identified earlier record and positive update reason are a
        // pending update; no local files / a failed probe are not that evidence.
        let _end_item = EndItemReadback(gate);
        if let Some(gate) = gate { gate.observe_update(id, me, local_rec, reason); }
        let result = install_item(d.clone(), dir).await;
        if let Some(gate) = gate { gate.observe(0, None); }
        ensure_sync(gate)?;
        match result {
            Ok(size) => {
                tracing::info!(
                    app_id = app,
                    publishedfileid = id,
                    manifest,
                    size,
                    reason = reason.code(),
                    "workshop {app}/{id} ({title}): {size} bytes"
                );
                // Merge only the completed item against the latest private
                // record; a simultaneous sync must not revert a sibling item.
                match commit_sync(gate, || record_completed_item(
                    &owned,
                    app,
                    id,
                    Installed { size, updated: d.time_updated(), manifest, subscribed_by: me },
                )) {
                    Ok(()) => report.downloaded.push((id, title)),
                    Err(e) => {
                        tracing::warn!(
                            app_id = app,
                            publishedfileid = id,
                            error = %e,
                            "workshop {app}/{id} record commit: {e}"
                        );
                        report.failed.push((id, title, e));
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    app_id = app,
                    publishedfileid = id,
                    manifest,
                    reason = reason.code(),
                    error = %e,
                    "workshop {app}/{id}: {e}"
                );
                report.failed.push((id, title, e));
            }
        }
    }
    // Not returned is different from not queried. Never declare bounded,
    // unvisited children installed, absent, or successfully synchronized.
    let deferred_count = gaps.deferred.len();
    let ambiguous_count = gaps.ambiguous.len();
    let missing_count = gaps.missing.len() + pending.len();
    if deferred_count > 0 || ambiguous_count > 0 || missing_count > 0 {
        tracing::warn!(
            app_id = app,
            deferred = deferred_count,
            more_deferred = gaps.more_deferred,
            ambiguous = ambiguous_count,
            missing = missing_count,
            "workshop sync encountered dependency resolution gaps"
        );
    }
    for (index, id) in gaps.deferred.into_iter().enumerate() {
        let why = if index == 0 && gaps.more_deferred {
            "Dependency not checked: traversal limit reached; additional items were not checked"
        } else { "Dependency not checked: traversal limit reached" };
        report.failed.push((id, id.to_string(), why.into()));
    }
    for id in gaps.ambiguous {
        report.failed.push((id, id.to_string(), "Workshop returned ambiguous details for the requested item".into()));
    }
    for id in gaps.missing.into_iter().chain(pending) {
        report.failed.push((id, id.to_string(), "Steam returned no details for Workshop item".into()));
    }
    tracing::info!(
        app_id = app,
        downloaded = report.downloaded.len(),
        up_to_date = up_to_date_count,
        failed = report.failed.len(),
        "workshop sync finished"
    );
    ensure_sync(gate)?;
    Ok(report)
}

/// Persist only the completed item without clobbering sibling records.
fn record_completed_item(path: &Path, app: AppId, id: u64, item: Installed) -> Result<(), String> {
    Record::update(path, app, |record| {
        record.installed.insert(id, item);
        Ok(true)
    }).map_err(|e| e.to_string())?;
    Ok(())
}

fn workshop_progress(concurrency: u32, limit_kbps: u64) -> Arc<depot::Progress> {
    let progress = Arc::new(depot::Progress::default());
    let concurrency = if concurrency == 0 { 16 } else { concurrency.clamp(1, 64) };
    progress.concurrency.store(concurrency, std::sync::atomic::Ordering::Relaxed);
    progress.limit_kbps.store(limit_kbps, std::sync::atomic::Ordering::Relaxed);
    progress
}

fn matches_workshop_manifest(manifest: &depot::Manifest, app: AppId, gid: u64) -> bool {
    app != 0 && gid != 0 && manifest.depot == app && manifest.gid == gid
}

fn workshop_manifest_cache_path(
    ws: &Path,
    app: AppId,
    publishedfileid: u64,
    gid: u64,
) -> Option<PathBuf> {
    if app == 0 || publishedfileid == 0 || gid == 0 {
        return None;
    }
    depot::install::resolve_inside(ws, &format!("manifests/{app}_{publishedfileid}_{gid}.manifest")).ok()
}

/// Fetch, unzip, parse, and identity-verify a Workshop depot manifest via
/// [`depot::Cdn::manifest_verified`], resetting the pooled HTTP/proxy client
/// and retrying once on transient proxy/transport failures while failing fast
/// on terminal auth (HTTP 401/403/407, MRC denied) or integrity errors.
async fn fetch_depot_manifest_verified(
    cdn: &depot::Cdn,
    app: AppId,
    publishedfileid: u64,
    gid: u64,
    request_code: u64,
) -> Result<depot::Manifest, depot::Error> {
    let mut attempt = 0usize;
    loop {
        attempt += 1;
        match cdn.manifest_verified(app, gid, request_code).await {
            Ok(manifest) => return Ok(manifest),
            Err(err) => {
                let diag = err.diagnostic();
                tracing::warn!(
                    app_id = app,
                    publishedfileid,
                    manifest_gid = gid,
                    attempt,
                    uses_proxy = cdn.uses_proxy(),
                    error_class = diag.class.code(),
                    retryable = diag.retryable,
                    http_status = diag.http_status,
                    "workshop: verified manifest fetch failed"
                );
                if diag.class.should_reset_pool() {
                    cdn.reset_http_pool();
                }
                if attempt < 2 && diag.retryable && !diag.class.is_terminal_auth() && cdn.server_count() > 0 {
                    continue;
                }
                return Err(err);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn install_depot_manifest_atomic(
    cdn: Arc<depot::Cdn>, app: AppId, publishedfileid: u64, gid: u64, prev_gid: Option<u64>,
    ws_root: Option<&Path>, manifest: depot::Manifest, key: Vec<u8>, dir: &Path, concurrency: u32, limit_kbps: u64,
) -> Result<u64, String> {
    install_depot_manifest_guarded(cdn, app, publishedfileid, gid, prev_gid, ws_root, manifest,
        key, dir, concurrency, limit_kbps, None).await
}

#[allow(clippy::too_many_arguments)]
async fn install_depot_manifest_guarded(
    cdn: Arc<depot::Cdn>,
    app: AppId,
    publishedfileid: u64,
    gid: u64,
    prev_gid: Option<u64>,
    ws_root: Option<&Path>,
    mut manifest: depot::Manifest,
    key: Vec<u8>,
    dir: &Path,
    concurrency: u32,
    limit_kbps: u64,
    gate: Option<&SyncGate>,
) -> Result<u64, String> {
    if !matches_workshop_manifest(&manifest, app, gid) {
        tracing::warn!(
            app_id = app,
            publishedfileid,
            expected_gid = gid,
            actual_depot = manifest.depot,
            actual_gid = manifest.gid,
            "workshop: depot manifest identity mismatch"
        );
        return Err("Workshop depot manifest identity mismatch".into());
    }
    manifest.decrypt_names(&key).map_err(|e| {
        let diag = e.diagnostic();
        tracing::warn!(
            app_id = app,
            publishedfileid,
            manifest_gid = gid,
            error_class = diag.class.code(),
            "workshop: depot manifest filename decryption failed"
        );
        e.to_string()
    })?;
    let size = manifest.original_size;
    let prev_manifest_path = ws_root.and_then(|ws| {
        prev_gid
            .filter(|&prev| prev != 0 && prev != gid)
            .and_then(|prev| workshop_manifest_cache_path(ws, app, publishedfileid, prev))
    });
    let old_manifest = prev_manifest_path.as_deref().and_then(|path| {
        let prev = prev_gid?;
        match depot::Manifest::read_verified(path, app, prev) {
            Ok(old) => Some(old),
            Err(err) => {
                tracing::debug!(
                    app_id = app,
                    publishedfileid,
                    previous_manifest_gid = prev,
                    error_class = err.classify().code(),
                    "workshop: previous cached manifest unavailable; skipping obsolete diff"
                );
                None
            }
        }
    });
    let mut resuming = is_plain_dir(dir) && has_incomplete_sirpart(dir);
    tracing::debug!(
        app_id = app,
        publishedfileid,
        manifest_gid = gid,
        original_size = size,
        resuming,
        has_previous_manifest = old_manifest.is_some(),
        uses_proxy = cdn.uses_proxy(),
        "workshop: starting depot manifest install"
    );
    commit_sync(gate, || {
        depot::install::ensure_real_dir(dir).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())
    })?;

    let mut attempt = 0usize;
    loop {
        attempt += 1;
        ensure_sync(gate)?;
        let job = depot::DepotJob {
            depot: app,
            manifest: manifest.clone(),
            key: key.clone(),
            old: old_manifest.clone(),
        };
        let progress = workshop_progress(concurrency, limit_kbps);
        if let Some(gate) = gate {
            gate.observe(publishedfileid, Some(TransferSource::Depot(Arc::downgrade(&progress))));
        }
        let installed = match gate.and_then(|g| g.publication.clone()) {
            Some(lease) => depot::install::install_with_lease(cdn.clone(), dir, vec![job], progress, lease).await,
            None => depot::install(cdn.clone(), dir, vec![job], progress).await,
        };
        match installed {
            Ok(_) => break,
            Err(err) => {
                let diag = err.diagnostic();
                tracing::warn!(
                    app_id = app,
                    publishedfileid,
                    manifest_gid = gid,
                    attempt,
                    resuming,
                    uses_proxy = cdn.uses_proxy(),
                    error_class = diag.class.code(),
                    retryable = diag.retryable,
                    http_status = diag.http_status,
                    "workshop: depot manifest install failed; preserving staged files for resume"
                );
                if diag.class.should_reset_pool() {
                    cdn.reset_http_pool();
                }
                if attempt < 2 && diag.retryable && !diag.class.is_terminal_auth() && cdn.server_count() > 0 {
                    resuming = true;
                    continue;
                }
                return Err(err.to_string());
            }
        }
    }

    commit_sync(gate, || {
        if let Some(cur_manifest_path) = ws_root.and_then(|ws| workshop_manifest_cache_path(ws, app, publishedfileid, gid)) {
            if let Err(err) = manifest.write_atomic(&cur_manifest_path) {
                tracing::warn!(
                    app_id = app,
                    publishedfileid,
                    manifest_gid = gid,
                    error_class = err.classify().code(),
                    "workshop: failed to persist verified manifest cache after commit"
                );
            } else if let Some(prev_path) = prev_manifest_path
                && prev_path != cur_manifest_path
                && let Ok(meta) = std::fs::symlink_metadata(&prev_path)
                && meta.is_file()
                && plain_record_part(&meta)
            {
                let _ = std::fs::remove_file(&prev_path);
            }
        }

        let (removed, failed, truncated) = cleanup_orphan_sirparts(dir);
        if removed > 0 || failed > 0 || truncated {
            tracing::debug!(
                app_id = app,
                publishedfileid,
                manifest_gid = gid,
                orphan_sirparts_removed = removed,
                orphan_sirparts_failed = failed,
                scan_truncated = truncated,
                "workshop: cleaned up post-commit staging files"
            );
        }
        Ok(())
    })?;
    Ok(size)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn install_depot_manifest(
    cdn: Arc<depot::Cdn>,
    app: AppId,
    gid: u64,
    manifest: depot::Manifest,
    key: Vec<u8>,
    dir: &Path,
    concurrency: u32,
    limit_kbps: u64,
) -> Result<u64, String> {
    install_depot_manifest_atomic(cdn, app, 0, gid, None, None, manifest, key, dir, concurrency, limit_kbps).await
}

/// An item stored as a manifest in the game's depot (depot id = app id).
#[allow(clippy::too_many_arguments)]
async fn depot_item_with_id_and_cache(
    conn: &Connection,
    cdn: Arc<depot::Cdn>,
    app: AppId,
    publishedfileid: u64,
    gid: u64,
    prev_gid: Option<u64>,
    ws_root: Option<&Path>,
    dir: &Path,
    concurrency: u32,
    limit_kbps: u64,
    gate: Option<&SyncGate>,
) -> Result<u64, String> {
    ensure_sync(gate)?;
    let key = crate::download::depot_key(conn, app, app).await.map_err(|e| {
        if let crate::download::DepotKeyError::Transport(ref err) = e {
            let diag = err.diagnostic();
            tracing::warn!(
                app_id = app,
                publishedfileid,
                manifest_gid = gid,
                error_class = diag.class.code(),
                retryable = diag.retryable,
                "workshop: depot key RPC failed"
            );
        }
        e.to_string()
    })?;
    let code = crate::download::request_code(conn, app, app, gid, "public").await.map_err(|e| {
        let diag = e.diagnostic();
        tracing::warn!(
            app_id = app,
            publishedfileid,
            manifest_gid = gid,
            error_class = diag.class.code(),
            retryable = diag.retryable,
            "workshop: manifest request code denied or failed"
        );
        e.to_string()
    })?;
    let manifest = fetch_depot_manifest_verified(&cdn, app, publishedfileid, gid, code)
        .await
        .map_err(|e| e.to_string())?;
    install_depot_manifest_guarded(
        cdn,
        app,
        publishedfileid,
        gid,
        prev_gid,
        ws_root,
        manifest,
        key,
        dir,
        concurrency,
        limit_kbps,
        gate,
    )
    .await
}

fn normalize_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

fn build_legacy_http_client(proxy: &net::connection::ProxyResolution) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(LEGACY_TIMEOUT)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if attempt.url().scheme() != "https" {
                attempt.error("refusing non-HTTPS redirect")
            } else {
                attempt.follow()
            }
        }));
    builder = match proxy {
        net::connection::ProxyResolution::Direct => builder.no_proxy(),
        net::connection::ProxyResolution::Url(raw) => {
            let normalized = normalize_proxy_url(raw);
            match reqwest::Proxy::all(&normalized) {
                Ok(p) => builder.no_proxy().proxy(p),
                Err(_) => {
                    tracing::warn!("workshop: invalid legacy proxy URL configured; falling back to direct");
                    builder.no_proxy()
                }
            }
        }
    };
    builder.build().unwrap_or_default()
}

struct LegacyHttpPool {
    state: std::sync::Mutex<Option<(u64, net::connection::ProxyResolution, reqwest::Client)>>,
}

impl LegacyHttpPool {
    fn new() -> Self {
        Self { state: std::sync::Mutex::new(None) }
    }

    fn client_for_proxy(
        &self,
        proxy: net::connection::ProxyResolution,
    ) -> (u64, net::connection::ProxyResolution, reqwest::Client) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((pool_gen, ref cached_proxy, ref client)) = *guard
            && *cached_proxy == proxy
        {
            return (pool_gen, cached_proxy.clone(), client.clone());
        }
        let next_gen = guard.as_ref().map_or(1, |(g, _, _)| g.saturating_add(1));
        let client = build_legacy_http_client(&proxy);
        *guard = Some((next_gen, proxy.clone(), client.clone()));
        (next_gen, proxy, client)
    }

    fn client_for_host(&self, host: &str) -> (u64, net::connection::ProxyResolution, reqwest::Client) {
        let proxy = net::connection::resolve_proxy_for_host(host);
        self.client_for_proxy(proxy)
    }

    fn reset_if_gen(&self, seen_gen: u64) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some((pool_gen, ref proxy, _)) = *guard else {
            return false;
        };
        if pool_gen != seen_gen {
            return false;
        }
        let next_gen = pool_gen.saturating_add(1);
        let proxy_clone = proxy.clone();
        let client = build_legacy_http_client(&proxy_clone);
        *guard = Some((next_gen, proxy_clone, client));
        true
    }
}

fn legacy_http_pool() -> &'static LegacyHttpPool {
    static POOL: std::sync::OnceLock<LegacyHttpPool> = std::sync::OnceLock::new();
    POOL.get_or_init(LegacyHttpPool::new)
}

fn validate_https_url(url: &str) -> Result<reqwest::Url, String> {
    if url.is_empty() || url.contains('\\') || url.chars().any(|c| c.is_control()) {
        return Err("invalid Workshop item URL".into());
    }
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid Workshop item URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("refusing non-HTTPS Workshop item URL".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.host_str().is_none_or(|h| h.is_empty()) {
        return Err("invalid Workshop item URL authority".into());
    }
    Ok(parsed)
}

fn is_safe_filename(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.ends_with(' ') || name.ends_with('.') {
        return false;
    }
    if name.contains(['/', '\\', ':', '\0']) || name.chars().any(|c| (c as u32) < 0x20) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("");
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!((comps.next(), comps.next()), (Some(std::path::Component::Normal(s)), None) if !s.is_empty())
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn safe_legacy_filename(filename: &str) -> String {
    let raw = filename.rsplit(['/', '\\']).next().unwrap_or("");
    if is_safe_filename(raw) {
        raw.to_string()
    } else {
        "item".to_string()
    }
}

fn decode_hex_sha1(hex_str: &str) -> Option<[u8; 20]> {
    if hex_str.len() != 40 || !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 20];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex_str[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn parse_expected_sha1(file_sha: &[u8]) -> Result<Option<[u8; 20]>, String> {
    if file_sha.is_empty() {
        return Ok(None);
    }
    if file_sha.len() == 20 {
        let mut out = [0u8; 20];
        out.copy_from_slice(file_sha);
        return Ok(Some(out));
    }
    let text = std::str::from_utf8(file_sha).map_err(|_| "invalid Workshop SHA-1 checksum".to_string())?.trim();
    if text.is_empty() {
        return Ok(None);
    }
    decode_hex_sha1(text).map(Some).ok_or_else(|| "invalid Workshop SHA-1 checksum".into())
}

fn verify_legacy_sha1(bytes: &[u8], file_sha: &[u8]) -> Result<(), String> {
    if let Some(expected) = parse_expected_sha1(file_sha)? {
        let actual: [u8; 20] = Sha1::digest(bytes).into();
        if actual != expected {
            return Err("Workshop item failed SHA-1 checksum verification".into());
        }
    }
    Ok(())
}

fn append_capped(buf: &mut Vec<u8>, chunk: &[u8], max_bytes: usize) -> Result<(), String> {
    let new_len = buf.len().checked_add(chunk.len()).ok_or("Workshop item size overflow")?;
    if new_len > max_bytes {
        return Err(format!("Workshop item exceeds {} MiB limit", max_bytes / (1024 * 1024)));
    }
    buf.extend_from_slice(chunk);
    Ok(())
}

const MAX_LEGACY_ATTEMPTS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct LegacyRequest {
    range_start: Option<u64>,
    if_range: Option<String>,
}

enum LegacyFetchError {
    Retryable(String),
    Fatal(String),
}

enum LegacyBody {
    Http { response: reqwest::Response, pool: &'static LegacyHttpPool, generation: u64 },
    #[cfg(test)]
    Chunks(std::collections::VecDeque<Result<Vec<u8>, String>>),
    #[cfg(test)]
    Observe(Box<dyn FnMut() -> Result<Option<Vec<u8>>, String> + Send + Sync>),
}

impl LegacyBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        match self {
            Self::Http { response, pool, generation } => response
                .chunk()
                .await
                .map(|opt| opt.map(|b| b.to_vec()))
                .map_err(|err| {
                    let err = depot::Error::Http(err.without_url());
                    // Headers may arrive before a proxy cut. Invalidate only
                    // the generation that failed, not a sibling's new pool.
                    if err.classify().should_reset_pool() {
                        pool.reset_if_gen(*generation);
                    }
                    err.to_string()
                }),
            #[cfg(test)]
            Self::Observe(read) => read(),
            #[cfg(test)]
            Self::Chunks(queue) => match queue.pop_front() {
                Some(Ok(chunk)) => Ok(Some(chunk)),
                Some(Err(e)) => Err(e),
                None => Ok(None),
            },
        }
    }
}

struct LegacyResponse {
    status: u16,
    content_length: Option<u64>,
    content_range: Option<String>,
    etag: Option<String>,
    body: LegacyBody,
}

#[derive(Debug, Clone, Copy, Default)]
struct LegacyDiagContext {
    app_id: AppId,
    publishedfileid: u64,
}

fn strong_etag(raw: Option<&str>) -> Option<String> {
    let tag = raw?.trim();
    if tag.len() < 2
        || tag.len() > 256
        || tag.starts_with("W/")
        || tag.starts_with("w/")
        || !tag.starts_with('"')
        || !tag.ends_with('"')
        || tag[1..tag.len() - 1].contains('"')
        || tag.chars().any(char::is_control)
    {
        return None;
    }
    Some(tag.to_owned())
}

fn parse_decimal_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

fn parse_content_range(header: &str) -> Option<(u64, u64, u64)> {
    let trimmed = header.trim();
    if trimmed.len() < 6 || !trimmed[..5].eq_ignore_ascii_case("bytes") {
        return None;
    }
    let after_unit = &trimmed[5..];
    if !after_unit.starts_with([' ', '\t']) {
        return None;
    }
    let rest = after_unit.trim_start_matches([' ', '\t']);
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = parse_decimal_u64(start)?;
    let end = parse_decimal_u64(end)?;
    let total = parse_decimal_u64(total)?;
    if start > end || end >= total || total == 0 || total > MAX_LEGACY_ITEM_BYTES as u64 {
        return None;
    }
    Some((start, end, total))
}

#[cfg(test)]
async fn fetch_legacy_with_resume<F, Fut>(
    expected_size: Option<u64>,
    has_sha: bool,
    fetch: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(LegacyRequest) -> Fut,
    Fut: std::future::Future<Output = Result<LegacyResponse, LegacyFetchError>>,
{
    fetch_legacy_with_resume_ctx(LegacyDiagContext::default(), expected_size, has_sha, fetch).await
}

#[cfg(test)]
async fn fetch_legacy_with_resume_ctx<F, Fut>(
    ctx: LegacyDiagContext,
    expected_size: Option<u64>,
    has_sha: bool,
    fetch: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(LegacyRequest) -> Fut,
    Fut: std::future::Future<Output = Result<LegacyResponse, LegacyFetchError>>,
{
    fetch_legacy_observed(ctx, expected_size, has_sha, None, fetch).await
}

async fn fetch_legacy_observed<F, Fut>(
    ctx: LegacyDiagContext,
    expected_size: Option<u64>,
    has_sha: bool,
    gate: Option<&SyncGate>,
    mut fetch: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(LegacyRequest) -> Fut,
    Fut: std::future::Future<Output = Result<LegacyResponse, LegacyFetchError>>,
{
    if expected_size.is_some_and(|len| len > MAX_LEGACY_ITEM_BYTES as u64) {
        tracing::warn!(
            app_id = ctx.app_id,
            publishedfileid = ctx.publishedfileid,
            expected_size,
            "workshop: legacy expected_size exceeds 512 MiB cap"
        );
        return Err("Workshop item exceeds 512 MiB limit".into());
    }
    let mut bytes = Vec::new();
    let mut known_total = expected_size;
    let mut validator_etag: Option<String> = None;
    let mut allow_range = true;
    let mut resumed_any = false;
    let mut last_err = String::from("Workshop item download failed");

    for attempt in 0..MAX_LEGACY_ATTEMPTS {
        // An error/retry discards both the last phase and its byte source.
        let _end_response = EndItemReadback(gate);
        let body_observed = |received, total| {
            if let Some(gate) = gate {
                gate.observe(ctx.publishedfileid,
                    Some(TransferSource::Seen(ItemTransfer::received(received, total))));
            }
        };
        if attempt > 0 {
            // Give a transient proxy cut a bounded recovery window without
            // increasing the request budget or retrying a permanent error.
            tokio::time::sleep(Duration::from_millis(200 * attempt as u64)).await;
        }
        let attempt_num = attempt + 1;
        let can_resume = allow_range
            && !bytes.is_empty()
            && (validator_etag.is_some() || has_sha)
            && known_total.is_none_or(|total| (bytes.len() as u64) < total);
        let req = if can_resume {
            resumed_any = true;
            LegacyRequest {
                range_start: Some(bytes.len() as u64),
                if_range: validator_etag.clone(),
            }
        } else {
            bytes.clear();
            LegacyRequest { range_start: None, if_range: None }
        };
        allow_range = true;

        if req.range_start.is_some() {
            tracing::debug!(
                app_id = ctx.app_id,
                publishedfileid = ctx.publishedfileid,
                attempt = attempt_num,
                max_attempts = MAX_LEGACY_ATTEMPTS,
                range_start = req.range_start,
                has_if_range = req.if_range.is_some(),
                known_total,
                "workshop: resuming legacy download"
            );
        }

        let mut resp = match fetch(req.clone()).await {
            Ok(resp) => resp,
            Err(LegacyFetchError::Fatal(err)) => {
                tracing::warn!(
                    app_id = ctx.app_id,
                    publishedfileid = ctx.publishedfileid,
                    attempt = attempt_num,
                    error = %err,
                    "workshop: fatal legacy fetch error; aborting retries"
                );
                return Err(err);
            }
            Err(LegacyFetchError::Retryable(err)) => {
                tracing::warn!(
                    app_id = ctx.app_id,
                    publishedfileid = ctx.publishedfileid,
                    attempt = attempt_num,
                    max_attempts = MAX_LEGACY_ATTEMPTS,
                    bytes_received = bytes.len(),
                    known_total,
                    error = %err,
                    "workshop: retryable legacy fetch error"
                );
                last_err = err;
                continue;
            }
        };

        match resp.status {
            200 => {
                if resp.content_length.is_some_and(|len| len > MAX_LEGACY_ITEM_BYTES as u64) {
                    return Err("Workshop item exceeds 512 MiB limit".into());
                }
                if let (Some(cl), Some(exp)) = (resp.content_length, expected_size)
                    && cl != exp
                {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        content_length = cl,
                        expected_size = exp,
                        "workshop: legacy Content-Length disagrees with declared file_size"
                    );
                    return Err("Workshop item size mismatch".into());
                }
                if req.range_start.is_some() {
                    tracing::info!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        previous_bytes = bytes.len(),
                        "workshop: server answered 200 to Range request; restarting full download"
                    );
                }
                bytes.clear();
                let init_cap = resp.content_length.unwrap_or(0).min(1024 * 1024) as usize;
                if bytes.capacity() < init_cap {
                    bytes.reserve(init_cap - bytes.capacity());
                }
                let response_size = resp.content_length;
                if let Some(gate) = gate { gate.response_headers(ctx.publishedfileid, response_size); }
                known_total = resp.content_length.or(expected_size);
                validator_etag = strong_etag(resp.etag.as_deref());

                let mut stream_err = None;
                loop {
                    match resp.body.next_chunk().await {
                        Ok(Some(chunk)) => {
                            append_capped(&mut bytes, &chunk, MAX_LEGACY_ITEM_BYTES)?;
                            if known_total.is_some_and(|total| bytes.len() as u64 > total) {
                                tracing::warn!(
                                    app_id = ctx.app_id,
                                    publishedfileid = ctx.publishedfileid,
                                    bytes_received = bytes.len(),
                                    known_total,
                                    "workshop: legacy download exceeded declared length"
                                );
                                return Err("Workshop item exceeded declared length".into());
                            }
                            if !chunk.is_empty() { body_observed(bytes.len() as u64, response_size); }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            stream_err = Some(e);
                            break;
                        }
                    }
                }
                if let Some(e) = stream_err {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        max_attempts = MAX_LEGACY_ATTEMPTS,
                        bytes_received = bytes.len(),
                        known_total,
                        can_resume_next = !bytes.is_empty() && (validator_etag.is_some() || has_sha),
                        error = %e,
                        "workshop: legacy 200 stream interrupted"
                    );
                    last_err = e;
                    continue;
                }
                if let Some(cl) = resp.content_length
                    && bytes.len() as u64 != cl
                {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        bytes_received = bytes.len(),
                        content_length = cl,
                        "workshop: legacy 200 download truncated before Content-Length"
                    );
                    last_err = "truncated Workshop item download".into();
                    continue;
                }
                if let Some(exp) = expected_size
                    && bytes.len() as u64 != exp
                {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        bytes_received = bytes.len(),
                        expected_size = exp,
                        "workshop: legacy 200 download length disagrees with expected_size"
                    );
                    last_err = "Workshop item size mismatch".into();
                    continue;
                }
                tracing::debug!(
                    app_id = ctx.app_id,
                    publishedfileid = ctx.publishedfileid,
                    attempt = attempt_num,
                    bytes_received = bytes.len(),
                    resumed = resumed_any,
                    "workshop: legacy download completed via 200"
                );
                return Ok(bytes);
            }
            206 => {
                let Some(offset) = req.range_start else {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        "workshop: unexpected 206 Partial Content without Range request; resetting"
                    );
                    bytes.clear();
                    validator_etag = None;
                    known_total = expected_size;
                    allow_range = false;
                    last_err = "unexpected 206 Partial Content response".into();
                    continue;
                };
                let parsed = resp.content_range.as_deref().and_then(parse_content_range);
                let etag_ok = match (&validator_etag, resp.etag.as_deref()) {
                    (Some(old), Some(raw_new)) => strong_etag(Some(raw_new)).as_deref() == Some(old.as_str()),
                    _ => true,
                };
                let Some((_start, end, total)) = parsed.filter(|&(start, end, total)| {
                    start == offset
                        && known_total.is_none_or(|kt| total == kt)
                        && expected_size.is_none_or(|exp| total == exp)
                        && resp.content_length.is_none_or(|cl| cl == end - start + 1)
                        && etag_ok
                }) else {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        requested_offset = offset,
                        etag_ok,
                        known_total,
                        "workshop: 206 partial response mismatch; falling back to fresh full download"
                    );
                    bytes.clear();
                    validator_etag = None;
                    known_total = expected_size;
                    allow_range = false;
                    last_err = "Workshop partial response range mismatch".into();
                    continue;
                };
                let response_size = Some(total);
                if let Some(gate) = gate { gate.response_headers(ctx.publishedfileid, response_size); }
                known_total = Some(total);

                let mut stream_err = None;
                let mut overflowed = false;
                loop {
                    match resp.body.next_chunk().await {
                        Ok(Some(chunk)) => {
                            append_capped(&mut bytes, &chunk, MAX_LEGACY_ITEM_BYTES)?;
                            if bytes.len() as u64 > end + 1 {
                                overflowed = true;
                                break;
                            }
                            if !chunk.is_empty() { body_observed(bytes.len() as u64, response_size); }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            stream_err = Some(e);
                            break;
                        }
                    }
                }
                if overflowed {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        bytes_received = bytes.len(),
                        range_end = end,
                        "workshop: 206 response overflowed Content-Range; falling back to fresh download"
                    );
                    bytes.clear();
                    validator_etag = None;
                    known_total = expected_size;
                    allow_range = false;
                    last_err = "Workshop partial response overflowed range".into();
                    continue;
                }
                if let Some(e) = stream_err {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        bytes_received = bytes.len(),
                        known_total,
                        error = %e,
                        "workshop: legacy 206 resume stream interrupted"
                    );
                    last_err = e;
                    continue;
                }
                if bytes.len() as u64 == total {
                    tracing::debug!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        bytes_received = bytes.len(),
                        resumed = true,
                        "workshop: legacy download completed via 206 resume"
                    );
                    return Ok(bytes);
                }
                if bytes.len() as u64 == offset {
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        offset,
                        total,
                        "workshop: 206 resume made zero progress; falling back to fresh download"
                    );
                    bytes.clear();
                    validator_etag = None;
                    known_total = expected_size;
                    allow_range = false;
                } else {
                    tracing::debug!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        attempt = attempt_num,
                        bytes_received = bytes.len(),
                        range_end = end,
                        total,
                        "workshop: partial 206 chunk advanced resume cursor"
                    );
                }
                last_err = "truncated Workshop item download".into();
            }
            416 if req.range_start.is_some() => {
                tracing::warn!(
                    app_id = ctx.app_id,
                    publishedfileid = ctx.publishedfileid,
                    attempt = attempt_num,
                    range_start = req.range_start,
                    "workshop: HTTP 416 Range Not Satisfiable; resetting to full download"
                );
                bytes.clear();
                validator_etag = None;
                known_total = expected_size;
                allow_range = false;
                last_err = "Workshop HTTP status 416".into();
            }
            408 | 429 | 500..=599 => {
                tracing::warn!(
                    app_id = ctx.app_id,
                    publishedfileid = ctx.publishedfileid,
                    attempt = attempt_num,
                    max_attempts = MAX_LEGACY_ATTEMPTS,
                    status = resp.status,
                    bytes_received = bytes.len(),
                    "workshop: transient legacy HTTP status; retaining partial progress for retry"
                );
                last_err = format!("Workshop HTTP status {}", resp.status);
            }
            other => {
                tracing::warn!(
                    app_id = ctx.app_id,
                    publishedfileid = ctx.publishedfileid,
                    attempt = attempt_num,
                    status = other,
                    "workshop: permanent legacy HTTP error; aborting retries"
                );
                return Err(format!("Workshop HTTP status {other}"));
            }
        }
    }
    tracing::warn!(
        app_id = ctx.app_id,
        publishedfileid = ctx.publishedfileid,
        max_attempts = MAX_LEGACY_ATTEMPTS,
        bytes_received = bytes.len(),
        known_total,
        error = %last_err,
        "workshop: legacy download exhausted retry budget"
    );
    Err(last_err)
}

/// An old-style item: one file on Steam's UGC servers.
#[cfg_attr(not(test), allow(dead_code))]
async fn legacy_item(url: &str, filename: &str, file_sha: &[u8], dir: &Path) -> Result<u64, String> {
    legacy_item_with_size(url, filename, file_sha, None, dir).await
}

#[cfg_attr(not(test), allow(dead_code))]
async fn legacy_item_with_size(
    url: &str,
    filename: &str,
    file_sha: &[u8],
    expected_size: Option<u64>,
    dir: &Path,
) -> Result<u64, String> {
    legacy_item_with_context(LegacyDiagContext::default(), url, filename, file_sha, expected_size, dir, None).await
}

async fn legacy_item_with_context(
    ctx: LegacyDiagContext,
    url: &str,
    filename: &str,
    file_sha: &[u8],
    expected_size: Option<u64>,
    dir: &Path,
    gate: Option<&SyncGate>,
) -> Result<u64, String> {
    ensure_sync(gate)?;
    let parsed_url = validate_https_url(url)?;
    let has_sha = parse_expected_sha1(file_sha)?.is_some();
    let name = safe_legacy_filename(filename);

    let bytes = fetch_legacy_observed(ctx, expected_size, has_sha, gate, |req| {
        let url = parsed_url.clone();
        async move {
            let host = url.host_str().unwrap_or("steamusercontent.com");
            let (client_gen, proxy, client) = legacy_http_pool().client_for_host(host);
            let uses_proxy = !matches!(proxy, net::connection::ProxyResolution::Direct);
            let mut builder = client.get(url);
            if let Some(offset) = req.range_start {
                builder = builder.header(reqwest::header::RANGE, format!("bytes={offset}-"));
                if let Some(etag) = req.if_range {
                    builder = builder.header(reqwest::header::IF_RANGE, etag);
                }
            }
            let resp = match builder.send().await {
                Ok(resp) => resp,
                Err(e) => {
                    let depot_err = depot::Error::Http(e);
                    let diag = depot_err.diagnostic();
                    tracing::warn!(
                        app_id = ctx.app_id,
                        publishedfileid = ctx.publishedfileid,
                        uses_proxy,
                        error_class = diag.class.code(),
                        retryable = diag.retryable,
                        http_status = diag.http_status,
                        "workshop: legacy HTTP request failed"
                    );
                    if diag.class == depot::ErrorClass::ProxyAuthRequired {
                        return Err(LegacyFetchError::Fatal("Workshop proxy authentication required (HTTP 407)".into()));
                    }
                    if diag.class.should_reset_pool() {
                        legacy_http_pool().reset_if_gen(client_gen);
                    }
                    return Err(if diag.retryable {
                        LegacyFetchError::Retryable(depot_err.to_string())
                    } else {
                        LegacyFetchError::Fatal(depot_err.to_string())
                    });
                }
            };
            if resp.url().scheme() != "https" {
                return Err(LegacyFetchError::Fatal("refusing non-HTTPS Workshop redirect".into()));
            }
            let status = resp.status().as_u16();
            if status == 407 {
                tracing::warn!(
                    app_id = ctx.app_id,
                    publishedfileid = ctx.publishedfileid,
                    uses_proxy,
                    error_class = depot::ErrorClass::ProxyAuthRequired.code(),
                    http_status = 407,
                    "workshop: legacy proxy authentication required"
                );
                return Err(LegacyFetchError::Fatal("Workshop proxy authentication required (HTTP 407)".into()));
            }
            if matches!(status, 502 | 503 | 504) {
                legacy_http_pool().reset_if_gen(client_gen);
            }
            let content_length = resp.content_length();
            let content_range = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let etag = resp
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            Ok(LegacyResponse {
                status,
                content_length,
                content_range,
                etag,
                body: LegacyBody::Http { response: resp, pool: legacy_http_pool(), generation: client_gen },
            })
        }
    })
    .await?;
    publish_legacy_item_bytes_guarded(dir, &name, &bytes, file_sha, gate)
}

/// The complete-body publication seam; never reached on a failed fetch.
/// Keep the real checksum and private-write guards in this shared path.
#[cfg(test)]
fn publish_legacy_item_bytes(dir: &Path, name: &str, bytes: &[u8], file_sha: &[u8]) -> Result<u64, String> {
    publish_legacy_item_bytes_guarded(dir, name, bytes, file_sha, None)
}

fn publish_legacy_item_bytes_guarded(dir: &Path, name: &str, bytes: &[u8], file_sha: &[u8],
    gate: Option<&SyncGate>,
) -> Result<u64, String> {
    ensure_sync(gate)?;
    if !is_safe_filename(name) || bytes.len() > MAX_LEGACY_ITEM_BYTES {
        return Err("invalid Workshop item payload".into());
    }
    verify_legacy_sha1(bytes, file_sha)?;

    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let dir_meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if is_symlink_or_reparse(&dir_meta) || !dir_meta.is_dir() {
        return Err("refusing symlink Workshop directory".into());
    }
    let target = dir.join(name);
    if let Ok(tm) = std::fs::symlink_metadata(&target)
        && is_symlink_or_reparse(&tm)
    {
        return Err("refusing symlink Workshop file".into());
    }
    // Publish a new private inode; do not mutate a pre-existing linked file.
    if gate.is_some_and(|g| g.publication.is_some()) {
        // Stage and flush the potentially large payload outside the actor's
        // revocation lock. A losing attempt only drops its own private temp.
        use std::io::Write;
        crate::store::ensure_private_dir(dir).map_err(|e| e.to_string())?;
        let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        staged.write_all(bytes).and_then(|()| staged.as_file().sync_all()).map_err(|e| e.to_string())?;
        commit_sync(gate, || {
            // The private-directory/ancestor witness can change during the flush.
            crate::store::ensure_private_dir(dir).map_err(|e| e.to_string())?;
            let parent = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
            if is_symlink_or_reparse(&parent) || !parent.is_dir()
                || std::fs::symlink_metadata(&target).is_ok_and(|m| is_symlink_or_reparse(&m)) {
                return Err("refusing changed Workshop destination".into());
            }
            staged.persist(&target).map(|_| ()).map_err(|e| e.error.to_string())
        })?;
    } else {
        // Keep legacy/manual publication and all copy/liveness checks unchanged.
        ensure_sync(gate)?;
        crate::store::write_private(&target, bytes).map_err(|e| e.to_string())?;
    }
    Ok(bytes.len() as u64)
}

#[cfg(test)]
mod legacy_tests {
    use super::*;

    #[test]
    fn legacy_item_rejects_plaintext_http() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let hit_srv = hit.clone();
            let srv = tokio::spawn(async move {
                if let Ok((mut sock, _)) = tokio::time::timeout(std::time::Duration::from_millis(250), listener.accept()).await.unwrap_or(Err(std::io::Error::other("timeout"))) {
                    hit_srv.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntest").await;
                }
            });

            let dir = std::env::temp_dir().join(format!("sir-ws-http-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let url = format!("http://{addr}/item.bin");
            let res = legacy_item(&url, r"sub\mod.pak", &[], &dir).await;
            let _ = srv.await;
            let _ = std::fs::remove_dir_all(&dir);

            assert!(res.is_err(), "legacy_item accepted plaintext HTTP URL!");
            assert!(!hit.load(std::sync::atomic::Ordering::SeqCst), "legacy_item connected over plaintext HTTP!");
        });
    }

    #[test]
    fn s4_3_verified_legacy_update_preserves_old_item_and_private_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().canonicalize().unwrap();
        let app: AppId = 990_901;
        let item = 990_902;
        let peer = 990_903;
        let owner = 76561197960265729;
        let owned = workshop_record_path(&library, app).unwrap();
        assert!(owned.starts_with(&library));
        let ws = owned.parent().unwrap().join("workshop/content").join(app.to_string());
        let dir = ws.join(item.to_string());
        let sibling = ws.join(peer.to_string());
        let old = b"complete synthetic revision one";
        let new = b"complete synthetic revision two";
        let digest: [u8; 20] = Sha1::digest(new).into();
        let sibling_bytes = b"unchanged synthetic sibling";
        let name = "content.bin";
        let size = publish_legacy_item_bytes(&dir, name, old, &[]).unwrap();
        record_completed_item(&owned, app, item, Installed { size, updated: 1, manifest: 0, subscribed_by: owner }).unwrap();
        let size = publish_legacy_item_bytes(&sibling, name, sibling_bytes, &[]).unwrap();
        record_completed_item(&owned, app, peer, Installed { size, updated: 1, manifest: 0, subscribed_by: owner }).unwrap();
        let record_before = std::fs::read(&owned).unwrap();

        // A short/corrupt complete-body candidate cannot publish bytes or a
        // new private record; the success-only record seam is never entered.
        assert!(publish_legacy_item_bytes(&dir, name, &new[..new.len() / 2], &digest).is_err());
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), old);
        assert_eq!(std::fs::read(&owned).unwrap(), record_before);

        let size = publish_legacy_item_bytes(&dir, name, new, &digest).unwrap();
        record_completed_item(&owned, app, item, Installed { size, updated: 2, manifest: 0, subscribed_by: owner }).unwrap();
        let after = Record::read(&owned, app).unwrap();
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), new);
        assert_eq!(after.installed[&item].updated, 2);
        assert_eq!(after.installed[&item].size, new.len() as u64);
        assert_eq!(after.installed[&peer].updated, 1);
        assert_eq!(after.installed[&peer].subscribed_by, owner);
        assert_eq!(std::fs::read(sibling.join(name)).unwrap(), sibling_bytes);
        assert!(!library.join("steamapps").exists());
    }

    #[test]
    fn legacy_filename_cap_and_sha1_verification() {
        assert_eq!(safe_legacy_filename(r"nested\folder\cool_map.bsp"), "cool_map.bsp");
        assert_eq!(safe_legacy_filename("nested/folder/cool_map.bsp"), "cool_map.bsp");
        assert_eq!(safe_legacy_filename(r"..\.."), "item");
        assert_eq!(safe_legacy_filename(".."), "item");
        assert_eq!(safe_legacy_filename("."), "item");
        assert_eq!(safe_legacy_filename(""), "item");
        assert_eq!(safe_legacy_filename("CON.zip"), "item");

        assert!(validate_https_url("https://steamuserimages-a.akamaihd.net/ugc/123/mod.zip").is_ok());
        assert!(validate_https_url("http://steamuserimages-a.akamaihd.net/ugc/123/mod.zip").is_err());
        assert!(validate_https_url("file:///etc/passwd").is_err());
        assert!(validate_https_url("https://user:pass@example.com/mod.zip").is_err());

        let payload = b"workshop-legacy-payload";
        let digest: [u8; 20] = Sha1::digest(payload).into();
        let hex_upper: String = digest.iter().map(|b| format!("{b:02X}")).collect();
        let hex_lower: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert!(verify_legacy_sha1(payload, &[]).is_ok());
        assert!(verify_legacy_sha1(payload, &digest).is_ok());
        assert!(verify_legacy_sha1(payload, hex_upper.as_bytes()).is_ok());
        assert!(verify_legacy_sha1(payload, hex_lower.as_bytes()).is_ok());
        assert!(verify_legacy_sha1(b"tampered", &digest).is_err());
        assert!(verify_legacy_sha1(b"tampered", hex_lower.as_bytes()).is_err());
        assert!(verify_legacy_sha1(payload, b"not-a-valid-sha1").is_err());

        let mut buf = Vec::new();
        assert!(append_capped(&mut buf, &[0u8; 1024], 2048).is_ok());
        assert!(append_capped(&mut buf, &[0u8; 1024], 2048).is_ok());
        assert!(append_capped(&mut buf, &[0u8; 1], 2048).is_err());
    }

    #[test]
    fn l11_08_legacy_stream_cut_resumes_with_etag_range_and_publishes_atomically() {
        assert_eq!(parse_content_range("bytes 50-99/100"), Some((50, 99, 100)));
        assert_eq!(parse_content_range("bytes */100"), None);
        assert_eq!(parse_content_range("bytes 50-99/*"), None);
        assert_eq!(parse_content_range("bytes 60-50/100"), None);
        assert_eq!(parse_content_range("bytes 0-100/100"), None);
        assert_eq!(strong_etag(Some("\"rev-2\"")), Some("\"rev-2\"".into()));
        assert_eq!(strong_etag(Some("W/\"rev-2\"")), None);
        assert_eq!(strong_etag(Some("\"bad\r\ntag\"")), None);

        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let temp = tempfile::tempdir().unwrap();
            let library = temp.path().canonicalize().unwrap();
            let app: AppId = 991_001;
            let item = 991_002;
            let peer = 991_003;
            let owner = 76561197960265729;
            let owned = workshop_record_path(&library, app).unwrap();
            let ws = owned.parent().unwrap().join("workshop/content").join(app.to_string());
            let dir = ws.join(item.to_string());
            let sibling = ws.join(peer.to_string());

            let old = b"legacy-v1-complete-bytes";
            let new = b"legacy-v2-complete-payload-after-resume";
            let new_sha: [u8; 20] = Sha1::digest(new).into();
            let split = 16usize;

            let old_size = publish_legacy_item_bytes(&dir, "mod.bin", old, &[]).unwrap();
            record_completed_item(&owned, app, item, Installed { size: old_size, updated: 10, manifest: 0, subscribed_by: owner }).unwrap();
            let peer_size = publish_legacy_item_bytes(&sibling, "mod.bin", b"peer-v1", &[]).unwrap();
            record_completed_item(&owned, app, peer, Installed { size: peer_size, updated: 10, manifest: 0, subscribed_by: owner }).unwrap();

            let mut requests = Vec::new();
            let body = fetch_legacy_with_resume(Some(new.len() as u64), true, |req| {
                requests.push(req.clone());
                let resp = match req.range_start {
                    None => LegacyResponse {
                        status: 200,
                        content_length: Some(new.len() as u64),
                        content_range: None,
                        etag: Some("\"v2-etag\"".into()),
                        body: LegacyBody::Chunks(
                            [Ok(new[..split].to_vec()), Err("simulated TCP reset".into())].into(),
                        ),
                    },
                    Some(offset) => {
                        assert_eq!(offset, split as u64);
                        assert_eq!(req.if_range.as_deref(), Some("\"v2-etag\""));
                        let tail = new[split..].to_vec();
                        LegacyResponse {
                            status: 206,
                            content_length: Some(tail.len() as u64),
                            content_range: Some(format!("bytes {}-{}/{}", split, new.len() - 1, new.len())),
                            etag: Some("\"v2-etag\"".into()),
                            body: LegacyBody::Chunks([Ok(tail)].into()),
                        }
                    }
                };
                std::future::ready(Ok(resp))
            })
            .await
            .unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(body, new);

            let size = publish_legacy_item_bytes(&dir, "mod.bin", &body, &new_sha).unwrap();
            record_completed_item(&owned, app, item, Installed { size, updated: 20, manifest: 0, subscribed_by: owner }).unwrap();
            let after = Record::read(&owned, app).unwrap();
            assert_eq!(std::fs::read(dir.join("mod.bin")).unwrap(), new);
            assert_eq!(after.installed[&item].updated, 20);
            assert_eq!(after.installed[&item].size, new.len() as u64);
            assert_eq!(std::fs::read(sibling.join("mod.bin")).unwrap(), b"peer-v1");
            assert_eq!(after.installed[&peer].updated, 10);
        });
    }

    #[test]
    fn l11_08_legacy_range_fallback_and_mismatch_guards_never_splice_or_corrupt() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let full = b"0123456789abcdef0123456789abcdef";

            // 1) Tampered Content-Range start offset on 206 must NOT splice; falls back to fresh 200.
            let mut calls = 0usize;
            let got = fetch_legacy_with_resume(Some(full.len() as u64), false, |req| {
                calls += 1;
                let resp = match calls {
                    1 => {
                        assert_eq!(req.range_start, None);
                        LegacyResponse {
                            status: 200,
                            content_length: Some(full.len() as u64),
                            content_range: None,
                            etag: Some("\"v2\"".into()),
                            body: LegacyBody::Chunks([Ok(full[..10].to_vec()), Err("drop".into())].into()),
                        }
                    }
                    2 => {
                        assert_eq!(req.range_start, Some(10));
                        LegacyResponse {
                            status: 206,
                            content_length: Some(22),
                            content_range: Some(format!("bytes 0-21/{}", full.len())),
                            etag: Some("\"v2\"".into()),
                            body: LegacyBody::Chunks([Ok(vec![b'X'; 22])].into()),
                        }
                    }
                    _ => {
                        assert_eq!(req.range_start, None);
                        LegacyResponse {
                            status: 200,
                            content_length: Some(full.len() as u64),
                            content_range: None,
                            etag: Some("\"v2\"".into()),
                            body: LegacyBody::Chunks([Ok(full.to_vec())].into()),
                        }
                    }
                };
                std::future::ready(Ok(resp))
            })
            .await
            .unwrap();
            assert_eq!(calls, 3);
            assert_eq!(got, full);

            // 2) Without a strong ETag or SHA-1, never splice partial bytes; retry fresh from 0.
            let mut seen_ranges = Vec::new();
            let got_no_validator = fetch_legacy_with_resume(Some(full.len() as u64), false, |req| {
                seen_ranges.push(req.range_start);
                let resp = if seen_ranges.len() == 1 {
                    LegacyResponse {
                        status: 200,
                        content_length: Some(full.len() as u64),
                        content_range: None,
                        etag: Some("W/\"weak\"".into()),
                        body: LegacyBody::Chunks([Ok(full[..8].to_vec()), Err("drop".into())].into()),
                    }
                } else {
                    LegacyResponse {
                        status: 200,
                        content_length: Some(full.len() as u64),
                        content_range: None,
                        etag: None,
                        body: LegacyBody::Chunks([Ok(full.to_vec())].into()),
                    }
                };
                std::future::ready(Ok(resp))
            })
            .await
            .unwrap();
            assert_eq!(seen_ranges, vec![None, None]);
            assert_eq!(got_no_validator, full);

            // 3) 416 Range Not Satisfiable resets offset and recovers with fresh 200.
            let mut step = 0usize;
            let got_416 = fetch_legacy_with_resume(Some(full.len() as u64), true, |req| {
                step += 1;
                let resp = match step {
                    1 => LegacyResponse {
                        status: 200,
                        content_length: Some(full.len() as u64),
                        content_range: None,
                        etag: Some("\"v2\"".into()),
                        body: LegacyBody::Chunks([Ok(full[..12].to_vec()), Err("cut".into())].into()),
                    },
                    2 => {
                        assert_eq!(req.range_start, Some(12));
                        LegacyResponse {
                            status: 416,
                            content_length: None,
                            content_range: None,
                            etag: None,
                            body: LegacyBody::Chunks([].into()),
                        }
                    }
                    _ => {
                        assert_eq!(req.range_start, None);
                        LegacyResponse {
                            status: 200,
                            content_length: Some(full.len() as u64),
                            content_range: None,
                            etag: Some("\"v3\"".into()),
                            body: LegacyBody::Chunks([Ok(full.to_vec())].into()),
                        }
                    }
                };
                std::future::ready(Ok(resp))
            })
            .await
            .unwrap();
            assert_eq!(step, 3);
            assert_eq!(got_416, full);

            // 4) Changed ETag on 206 is rejected instead of splicing mixed revisions.
            let mut etag_step = 0usize;
            let err = fetch_legacy_with_resume(Some(full.len() as u64), true, |_req| {
                etag_step += 1;
                let resp = match etag_step {
                    1 => LegacyResponse {
                        status: 200,
                        content_length: Some(full.len() as u64),
                        content_range: None,
                        etag: Some("\"old\"".into()),
                        body: LegacyBody::Chunks([Ok(full[..10].to_vec()), Err("cut".into())].into()),
                    },
                    2 => LegacyResponse {
                        status: 206,
                        content_length: Some(22),
                        content_range: Some(format!("bytes 10-31/{}", full.len())),
                        etag: Some("\"different\"".into()),
                        body: LegacyBody::Chunks([Ok(vec![b'Z'; 22])].into()),
                    },
                    _ => {
                        return std::future::ready(Err(LegacyFetchError::Retryable("offline".into())));
                    }
                };
                std::future::ready(Ok(resp))
            })
            .await;
            assert!(err.is_err());
        });
    }

    #[test]
    fn l11_08_legacy_truncation_size_mismatch_and_permanent_http_errors_preserve_v1() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            // 1) Close-delimited truncated body shorter than Steam's declared file_size fails closed.
            let err = fetch_legacy_with_resume(Some(64), false, |_| {
                std::future::ready(Ok(LegacyResponse {
                    status: 200,
                    content_length: None,
                    content_range: None,
                    etag: None,
                    body: LegacyBody::Chunks([Ok(vec![b'a'; 32])].into()),
                }))
            })
            .await;
            assert!(err.is_err());

            // 2) Content-Length disagreeing with declared expected_size stops on attempt 1.
            let mut cl_calls = 0usize;
            let err = fetch_legacy_with_resume(Some(64), false, |_| {
                cl_calls += 1;
                std::future::ready(Ok(LegacyResponse {
                    status: 200,
                    content_length: Some(32),
                    content_range: None,
                    etag: None,
                    body: LegacyBody::Chunks([Ok(vec![b'a'; 32])].into()),
                }))
            })
            .await;
            assert!(err.is_err());
            assert_eq!(cl_calls, 1);

            // 3) Permanent HTTP 403 / 404 stops immediately without retries.
            for status in [403u16, 404] {
                let mut calls = 0usize;
                let err = fetch_legacy_with_resume(None, false, |_| {
                    calls += 1;
                    std::future::ready(Ok(LegacyResponse {
                        status,
                        content_length: None,
                        content_range: None,
                        etag: None,
                        body: LegacyBody::Chunks([].into()),
                    }))
                })
                .await;
                assert!(err.is_err());
                assert_eq!(calls, 1);
            }

            // 4) Fatal security error (e.g. HTTPS downgrade) aborts immediately without retries.
            let mut fatal_calls = 0usize;
            let err = fetch_legacy_with_resume(None, false, |_| {
                fatal_calls += 1;
                std::future::ready(Err(LegacyFetchError::Fatal("refusing non-HTTPS Workshop redirect".into())))
            })
            .await;
            assert!(err.is_err());
            assert_eq!(fatal_calls, 1);
        });
    }
}

struct Installed {
    size: u64,
    updated: u32,
    manifest: u64,
    subscribed_by: SteamId,
}

/// Aurora-owned metadata, isolated by the native canonical library path.
pub fn workshop_record_path(library: &Path, app: AppId) -> Option<PathBuf> {
    if app == 0 || !library.is_absolute() { return None; }
    let library = library.canonicalize().ok()?;
    #[cfg(not(test))]
    let data = crate::store::local_data_dir();
    // Unit tests, including restart fixtures, never use the person's data root.
    #[cfg(test)]
    let data = {
        if !library.starts_with(std::env::temp_dir().canonicalize().ok()?) { return None; }
        library.join(".aurora-test-data")
    };
    private_record_path(&data, &library, app)
}

fn private_record_path(data: &Path, library: &Path, app: AppId) -> Option<PathBuf> {
    if app == 0 || !data.is_absolute() || !library.is_absolute() { return None; }
    let tag = Sha1::digest(library.as_os_str().as_encoded_bytes());
    let root = data.join("workshop-records");
    let dir = root.join(format!("{tag:x}"));
    for path in [data, root.as_path(), dir.as_path()] {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() && plain_record_part(&meta) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return None,
        }
    }
    Some(dir.join(format!("appworkshop_{app}.acf")))
}

fn plain_record_part(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)] {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return false; }
    }
    !meta.file_type().is_symlink()
}

/// Private, writable ACF. A read-only Steam observation never becomes a
/// private ownership record or a template for a subsequent write.
#[derive(Default)]
struct Record {
    installed: BTreeMap<u64, Installed>,
}

// Shared, bounded, non-creating reader. Missing ACF is a valid empty source.
fn read_acf(file: &Path) -> std::io::Result<Option<vdf::Obj>> {
    use std::io::{Error, ErrorKind, Read};
    const MAX: u64 = 8 * 1024 * 1024;
    let bad = || Error::new(ErrorKind::InvalidData, "invalid Workshop ACF");
    let meta = match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if !meta.is_file() || !plain_record_part(&meta) || meta.len() > MAX { return Err(bad()); }
    let mut text = String::new();
    std::fs::File::open(file)?.take(MAX + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX { return Err(bad()); }
    vdf::parse(text.trim_start_matches('\u{feff}')).map(Some).map_err(|_| bad())
}

// Tolerate real Steam ACF field order, extra fields and missing Details.
// Only installed rows are evidence of installations; Details may list pending items.
fn steam_records(ws: &Path, app: AppId) -> std::io::Result<BTreeMap<u64, (Option<u64>, Option<u64>)>> {
    use std::io::{Error, ErrorKind};
    let mut ids = BTreeMap::new();
    let Some(doc) = read_acf(&ws.join(format!("appworkshop_{app}.acf")))? else { return Ok(ids) };
    let bad = || Error::new(ErrorKind::InvalidData, "mismatched Steam Workshop ACF");
    let root = doc.path(&["AppWorkshop"]).filter(|r| r.u64("appid") == Some(u64::from(app))).ok_or_else(bad)?;
    if let Some(items) = root.obj("WorkshopItemsInstalled") {
        for (key, entry) in items.iter() {
            let Some(id) = key.parse::<u64>().ok().filter(|n| *n != 0 && n.to_string() == key) else { continue };
            let Some(entry) = entry.as_obj() else { continue };
            if ids.insert(id, (entry.u64("manifest"), entry.u64("timeupdated"))).is_some() { return Err(bad()); }
        }
    }
    Ok(ids)
}

impl Record {
    fn read(file: &Path, app: AppId) -> std::io::Result<Self> {
        let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid Aurora Workshop record");
        let Some(doc) = read_acf(file)? else { return Ok(Self::default()) };
        let root = doc.path(&["AppWorkshop"]).ok_or_else(invalid)?;
        if root.u64("appid") != Some(u64::from(app)) { return Err(invalid()); }
        let details = root.obj("WorkshopItemDetails").ok_or_else(invalid)?;
        let items = root.obj("WorkshopItemsInstalled").ok_or_else(invalid)?;
        let mut installed = BTreeMap::new();
        for (key, value) in items.iter() {
            let id = key.parse::<u64>().ok().filter(|id| *id != 0 && id.to_string() == key).ok_or_else(invalid)?;
            let obj = value.as_obj().ok_or_else(invalid)?;
            let detail = details.obj(key).ok_or_else(invalid)?;
            let updated = obj.u64("timeupdated").and_then(|n| u32::try_from(n).ok()).ok_or_else(invalid)?;
            let entry = Installed {size: obj.u64("size").ok_or_else(invalid)?, updated,
                manifest: obj.u64("manifest").ok_or_else(invalid)?,
                subscribed_by: detail.u64("subscribedby").ok_or_else(invalid)?};
            if installed.insert(id, entry).is_some() { return Err(invalid()); }
        }
        Ok(Self { installed })
    }

    fn update(path: &Path, app: AppId, change: impl FnOnce(&mut Self) -> std::io::Result<bool>) -> std::io::Result<bool> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = LOCK.lock().map_err(|_| std::io::Error::other("Workshop record unavailable"))?;
        let dir = path.parent().ok_or_else(|| std::io::Error::other("missing private record directory"))?;
        let mut record = Self::read(path, app)?;
        if !change(&mut record)? { return Ok(false); }
        record.save(dir, app)?;
        Ok(true)
    }

    fn save(&self, ws: &Path, app: AppId) -> std::io::Result<()> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let mut installed = vdf::Obj::default();
        let mut details = vdf::Obj::default();
        for (id, i) in &self.installed {
            installed = installed.with_obj(
                &id.to_string(),
                vdf::Obj::default().with("size", i.size.to_string()).with("timeupdated", i.updated.to_string()).with("manifest", i.manifest.to_string()),
            );
            details = details.with_obj(
                &id.to_string(),
                vdf::Obj::default()
                    .with("manifest", i.manifest.to_string())
                    .with("timeupdated", i.updated.to_string())
                    .with("timetouched", now.to_string())
                    .with("subscribedby", i.subscribed_by.to_string()),
            );
        }
        let total = self.installed.values().fold(0u64, |sum, item| sum.saturating_add(item.size));
        let doc = vdf::Obj::default().with_obj(
            "AppWorkshop",
            vdf::Obj::default()
                .with("appid", app.to_string())
                .with("SizeOnDisk", total.to_string())
                .with("NeedsUpdate", "0")
                .with("NeedsDownload", "0")
                .with("TimeLastUpdated", now.to_string())
                .with("TimeLastAppRan", now.to_string())
                .with_obj("WorkshopItemsInstalled", installed)
                .with_obj("WorkshopItemDetails", details),
        );
        crate::store::write_private(&ws.join(format!("appworkshop_{app}.acf")), vdf::write(&doc).as_bytes())
    }
}

fn workshop_item_handle(ws: &Path, app: AppId, file_id: u64, size: u64, updated: u64) -> local::manage::WorkshopItem {
    local::manage::WorkshopItem {
        id: file_id,
        size,
        updated,
        folder: ws.join("content").join(app.to_string()).join(file_id.to_string()),
    }
}

/// Safely prune one unsubscribed Workshop item's local directory and `appworkshop_<app>.acf`
/// entry strictly via `local::manage::delete_workshop_files` (symlink/escape-checked).
pub fn prune_unsubscribed_item(library: &Path, app: AppId, file_id: u64) -> Result<bool, String> {
    if app == 0 || file_id == 0 {
        tracing::warn!(app_id = app, publishedfileid = file_id, "workshop prune rejected: invalid identifier");
        return Err("invalid Workshop item identifier".into());
    }
    let owned = workshop_record_path(library, app).ok_or("Aurora Workshop record unavailable")?;
    let ws = owned.parent().ok_or("invalid Aurora Workshop record")?.join("workshop");
    let item = workshop_item_handle(&ws, app, file_id, 0, 0);
    let result = Record::update(&owned, app, |record| {
        if !record.installed.contains_key(&file_id) {
            return Err(std::io::Error::other("No Aurora-owned record for the selected Workshop item"));
        }
        // A legacy record may correspond to content under Steam's tree.
        // Neither an external observation nor that old record grants deletion there.
        if !depot::install::resolve_inside(&ws, &format!("content/{app}/{file_id}"))
            .is_ok_and(|p| p.is_dir()) {
            return Err(std::io::Error::other("No verified private Workshop directory for this item"));
        }
        // No remote subscription path reaches this separate local action.
        local::manage::delete_workshop_files(&item).map_err(std::io::Error::other)?;
        record.installed.remove(&file_id);
        Ok(true)
    }).map_err(|e| e.to_string());
    match &result {
        Ok(pruned) => tracing::info!(app_id = app, publishedfileid = file_id, pruned, "workshop: pruned unsubscribed item"),
        Err(err) => tracing::warn!(app_id = app, publishedfileid = file_id, error = %err, "workshop: prune refused"),
    }
    result
}

/// Policy for local files when unsubscribing from a Workshop item.
/// Legacy wire inputs. Neither variant grants permission to modify the filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalDeleteConfirmation {
    /// Default safe behavior: keep local files and ACF record intact.
    KeepLocalFiles,
    /// Legacy combined request: preserve files just as for an ordinary unsubscribe.
    ConfirmedDelete,
}

/// Read-only inventory for an app in the selected library. A named entry is
/// not necessarily a verified installation (e.g. orphan, link or stale ACF).
#[derive(Default)]
pub struct WorkshopInventory {
    pub installed: BTreeSet<u64>,
    pub entries: BTreeSet<u64>,
    pub incomplete: bool,
}

fn inspect_content(ws: &Path, app: AppId, records: &BTreeSet<u64>, view: &mut WorkshopInventory) -> Option<()> {
    let folder = depot::install::resolve_inside(ws, &format!("content/{app}")).ok()?;
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    for (i, entry) in entries.enumerate() {
        if i >= 32_768 { return None; }
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.parse::<u64>().ok()) else { continue };
        if id == 0 || name.to_str() != Some(id.to_string().as_str()) { continue; }
        view.entries.insert(id);
        let meta = std::fs::symlink_metadata(entry.path()).ok()?;
        if records.contains(&id) && meta.is_dir() && plain_record_part(&meta) {
            view.installed.insert(id);
        }
    }
    Some(())
}

/// The optional private record is provided by workshop_record_path. Reading
/// either source never creates a directory and never imports Steam records.
pub fn read_workshop_inventory(library: &Path, app: AppId, private_record: Option<&Path>) -> Option<WorkshopInventory> {
    if app == 0 || !library.is_absolute() { return None; }
    let meta = std::fs::symlink_metadata(library).ok()?;
    if !meta.is_dir() || !plain_record_part(&meta) { return None; }
    let mut view = WorkshopInventory::default();
    let mut private_rows = BTreeSet::new();
    if let Some(file) = private_record {
        match Record::read(file, app) {
            Ok(record) => private_rows.extend(record.installed.into_keys()),
            Err(e) => {
                tracing::warn!(app_id = app, source = "private_record", error = %e, "workshop inventory incomplete");
                view.incomplete = true;
            }
        }
        let ws = file.parent()?.join("workshop");
        if inspect_content(&ws, app, &private_rows, &mut view).is_none() {
            tracing::warn!(app_id = app, source = "private_content", "workshop inventory content scan incomplete");
            view.incomplete = true;
        }
    } else {
        view.incomplete = true;
    }
    // Pre-isolation private records may point into this same external content
    // tree. They are read-only too; prune/sync never select this as a target.
    match depot::install::resolve_inside(library, "steamapps/workshop") {
        Ok(ws) => {
            let mut external_rows = private_rows;
            match steam_records(&ws, app) {
                Ok(items) => external_rows.extend(items.into_keys()),
                Err(e) => {
                    tracing::warn!(app_id = app, source = "steam_acf", error = %e, "workshop external inventory incomplete");
                    view.incomplete = true;
                }
            }
            if inspect_content(&ws, app, &external_rows, &mut view).is_none() {
                tracing::warn!(app_id = app, source = "steam_content", "workshop external content scan incomplete");
                view.incomplete = true;
            }
        }
        Err(_) => view.incomplete = true,
    }
    Some(view)
}

/// Only IDs with a matching record *and* a real local item directory.
pub fn installed_ids(library: &Path, app: AppId) -> BTreeSet<u64> {
    let record = workshop_record_path(library, app);
    read_workshop_inventory(library, app, record.as_deref()).map(|v| v.installed).unwrap_or_default()
}

/// Summarize one view of visible requirements. Absence from a paged response
/// or an incomplete disk scan is unknown, not evidence that a mod is missing.
pub fn dependency_gaps(
    evidence: impl IntoIterator<Item = (u64, Option<bool>, Option<bool>)>,
) -> (BTreeSet<u64>, usize) {
    let mut seen = BTreeSet::new();
    let mut missing = BTreeSet::new();
    let mut unknown = 0;
    for (id, subscribed, installed) in evidence {
        if id == 0 || !seen.insert(id) { continue; }
        match (subscribed, installed) {
            (Some(false), _) | (_, Some(false)) => { missing.insert(id); }
            (Some(true), Some(true)) => {}
            _ => unknown += 1,
        }
    }
    (missing, unknown)
}

/// Identify required dependency IDs that are missing (not subscribed or not installed locally).
pub fn missing_dependencies(
    required: &[u64],
    subscribed: &std::collections::BTreeSet<u64>,
    installed: &std::collections::BTreeSet<u64>,
) -> Vec<u64> {
    let mut missing = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for &id in required {
        if id == 0 || !seen.insert(id) {
            continue;
        }
        if !subscribed.contains(&id) || !installed.contains(&id) {
            missing.push(id);
        }
    }
    missing
}

/// An unsubscribe receipt authorizes no filesystem mutation. Keep accepting the
/// legacy flag so commands queued by an older UI cannot delete a user's files.
pub fn apply_unsubscribe_local_policy(
    _library: &Path,
    _app: AppId,
    _file_id: u64,
    _policy: LocalDeleteConfirmation,
) -> Result<bool, String> {
    Ok(false)
}

#[cfg(test)]
pub(crate) mod workshop_preserve_fixture {
    use super::*;

    pub const APP: AppId = 42;
    pub const OTHER_APP: AppId = 43;
    pub const KEEP: u64 = 101;
    pub const OTHER: u64 = 102;
    pub const OWNER: SteamId = 77;
    pub const TEMP_PREFIX: &str = "aurora-workshop-fixture-";

    pub struct Fixture {
        _temp: tempfile::TempDir,
        pub library: PathBuf,
        other_library: PathBuf,
        app_bytes: Vec<u8>,
        other_app_bytes: Vec<u8>,
        other_library_bytes: Vec<u8>,
    }

    fn ws(lib: &Path) -> PathBuf {
        acf(lib, APP).parent().unwrap().join("workshop")
    }

    fn acf(lib: &Path, app: AppId) -> PathBuf {
        workshop_record_path(lib, app).unwrap()
    }

    fn payload(lib: &Path, app: AppId, item: u64) -> PathBuf {
        ws(lib)
            .join("content")
            .join(app.to_string())
            .join(item.to_string())
            .join("edited.dat")
    }

    fn add(lib: &Path, app: AppId, items: &[(u64, &[u8])]) -> Vec<u8> {
        std::fs::create_dir_all(lib.join("steamapps/workshop")).unwrap();
        let mut record = Record {
            installed: BTreeMap::new(),
        };
        for (id, bytes) in items {
            let path = payload(lib, app, *id);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
            record.installed.insert(
                *id,
                Installed {
                    size: bytes.len() as u64,
                    updated: 7,
                    manifest: 18,
                    subscribed_by: OWNER,
                },
            );
        }
        record.save(acf(lib, app).parent().unwrap(), app).unwrap();
        std::fs::read(acf(lib, app)).unwrap()
    }

    impl Fixture {
        pub fn new() -> Self {
            let temp = tempfile::Builder::new().prefix(TEMP_PREFIX).tempdir().unwrap();
            let library = temp.path().join("owned-library");
            let other_library = temp.path().join("other-library");
            let app_bytes = add(
                &library,
                APP,
                &[(KEEP, b"user edit"), (OTHER, b"same-game other item")],
            );
            let other_app_bytes = add(&library, OTHER_APP, &[(KEEP, b"other app")]);
            let other_library_bytes = add(&other_library, APP, &[(KEEP, b"other disk")]);
            Self {
                _temp: temp,
                library,
                other_library,
                app_bytes,
                other_app_bytes,
                other_library_bytes,
            }
        }

        pub fn assert_siblings_preserved(&self) {
            assert_eq!(
                std::fs::read(payload(&self.library, APP, OTHER)).unwrap(),
                b"same-game other item"
            );
            assert_eq!(
                std::fs::read(payload(&self.library, OTHER_APP, KEEP)).unwrap(),
                b"other app"
            );
            assert_eq!(
                std::fs::read(payload(&self.other_library, APP, KEEP)).unwrap(),
                b"other disk"
            );
            assert_eq!(
                std::fs::read(acf(&self.library, OTHER_APP)).unwrap(),
                self.other_app_bytes
            );
            assert_eq!(
                std::fs::read(acf(&self.other_library, APP)).unwrap(),
                self.other_library_bytes
            );
        }

        pub fn assert_kept(&self) {
            assert_eq!(
                std::fs::read(payload(&self.library, APP, KEEP))
                    .ok()
                    .as_deref(),
                Some(b"user edit".as_slice()),
                "a normal Workshop action must preserve locally edited content"
            );
            assert_eq!(
                std::fs::read(acf(&self.library, APP)).unwrap(),
                self.app_bytes
            );
            assert_eq!(installed_ids(&self.library, APP), [KEEP, OTHER].into());
            self.assert_siblings_preserved();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subscription_page(total: Option<u32>, startindex: Option<u32>, ids: &[u64]) -> CPublishedFileGetUserFilesResponse {
        CPublishedFileGetUserFilesResponse {
            total, startindex,
            publishedfiledetails: ids.iter().map(|&id| PublishedFileDetails {
                publishedfileid: Some(id), ..Default::default()
            }).collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn w52_subscription_scan_returns_complete_order_only() {
        // Keep the server order rather than sorting by ID. A full first page
        // followed by its exact final 50 is valid for all supported offsets.
        let ids: Vec<u64> = (1..=150).rev().collect();
        for offset in [Some(0), Some(1), None] {
            let mut pages = Vec::new();
            let result = subscribed_with(|page| {
                pages.push(page);
                let (from, until) = match page {
                    1 => (0, 100),
                    2 => (100, 150),
                    _ => panic!("must stop on the exact total"),
                };
                std::future::ready(Ok(subscription_page(Some(150), offset.map(|base| base + from as u32), &ids[from..until])))
            }).await.unwrap();
            assert_eq!(pages, [1, 2]);
            assert_eq!(result, ids);
        }

        // No previously admitted pages are returned after a later RPC failure.
        let mut failed_pages = Vec::new();
        let err = subscribed_with(|page| {
            failed_pages.push(page);
            std::future::ready(match page {
                1 => Ok(subscription_page(Some(150), Some(0), &ids[..100])),
                2 => Err("synthetic subscription page failure".into()),
                _ => panic!("failed scan must stop"),
            })
        }).await.unwrap_err();
        assert_eq!(err, "synthetic subscription page failure");
        assert_eq!(failed_pages, [1, 2]);

        // Zero only when explicitly known to be zero.
        assert!(subscribed_with(|page| {
            assert_eq!(page, 1);
            std::future::ready(Ok(subscription_page(Some(0), Some(0), &[])))
        }).await.unwrap().is_empty());
    }

    #[test]
    fn w52_subscription_scan_rejects_incomplete_or_ambiguous_pages() {
        let first: Vec<u64> = (1..=100).collect();
        let short: Vec<u64> = (101..=150).collect();
        for (total, start, ids) in [
            (None, None, &[][..]),
            (Some(150), Some(0), &first[..50]),
            (Some(150), Some(0), &[][..]),
            (Some(0), Some(0), &[1][..]),
            (Some(1), Some(2), &[1][..]),
            (Some(1), Some(0), &[0][..]),
            (Some(2), Some(0), &[1,1][..]),
            (Some(99), Some(0), &first[..]),
            (Some(150), Some(0), &[1u64; 101][..]),
        ] {
            assert_eq!(SubscriptionScan::default().page(subscription_page(total, start, ids)), Err(SUBSCRIPTION_INCOMPLETE));
        }
        // Repeated pages, overlap, missing offset positions and changing totals
        // never become a complete snapshot, even where lengths would fit.
        for (total, start, ids) in [
            (Some(200), Some(100), &first[..]),
            (Some(200), Some(0), &first[..]),
            (Some(150), Some(99), &short[..]),
            (Some(150), Some(101), &short[..]),
            (Some(151), Some(100), &short[..]),
            (Some(150), Some(100), &short[..49]),
            (Some(150), Some(100), &[][..]),
            (Some(150), Some(100), &first[..50]),
            (None, Some(100), &short[..]),
        ] {
            let initial_total = if total == Some(200) { 200 } else { 150 };
            let mut scan = SubscriptionScan::default();
            assert_eq!(scan.page(subscription_page(Some(initial_total), Some(0), &first)), Ok(false));
            assert_eq!(scan.page(subscription_page(total, start, ids)), Err(SUBSCRIPTION_INCOMPLETE));
            assert_eq!(scan.ordered, first); // rejection doesn't admit a prefix of the bad page
        }
        let mut scan = SubscriptionScan::default();
        assert_eq!(scan.page(subscription_page(Some(150), None, &first)), Ok(false));
        assert_eq!(scan.page(subscription_page(Some(150), Some(101), &short)), Ok(true));
        // Missing IDs in an ids_only reply are zero, not valid subscription evidence.
        let mut malformed = subscription_page(Some(1), Some(0), &[7]);
        malformed.publishedfiledetails[0].publishedfileid = None;
        assert_eq!(SubscriptionScan::default().page(malformed), Err(SUBSCRIPTION_INCOMPLETE));
    }

    #[tokio::test]
    async fn w52_subscription_scan_twenty_page_cap_is_not_a_success_condition() {
        for total in [2000, 2001] {
            let mut requests = Vec::new();
            let result = subscribed_with(|page| {
                requests.push(page);
                let offset = (page - 1) * SUBSCRIPTION_PAGE_SIZE as u32;
                let ids: Vec<_> = (u64::from(offset) + 1..=u64::from(offset) + 100).collect();
                std::future::ready(Ok(subscription_page(Some(total), Some(offset), &ids)))
            }).await;
            assert_eq!(requests, (1..=SUBSCRIPTION_MAX_PAGES).collect::<Vec<_>>());
            if total == 2000 {
                assert_eq!(result.unwrap(), (1..=2000u64).collect::<Vec<_>>());
            } else {
                assert_eq!(result.unwrap_err(), SUBSCRIPTION_INCOMPLETE);
            }
        }
    }

    #[tokio::test]
    async fn w53_workshop_old_auto_sync_cannot_commit_after_exact_unsubscribe() {
        use workshop_preserve_fixture::{APP, Fixture, KEEP, OTHER, OWNER};
        use std::{cell::Cell, future::ready};
        let fixture = Fixture::new();
        let attempts = ItemAttempts::default();
        let key = (OWNER, 3, APP, KEEP);
        let old = attempts.replace(key, true).unwrap();
        let sibling = attempts.replace((OWNER, 3, APP, OTHER), true).unwrap();
        let old_gate = SyncGate::new(Arc::new(|| Ok(()))).with_item(Some(&old));
        let writes = Cell::new(0);
        let successes = Cell::new(0);
        let detail = |batch: Vec<u64>| ready(Ok(CPublishedFileGetDetailsResponse {
            publishedfiledetails: batch.into_iter().map(|id| PublishedFileDetails {
                publishedfileid: Some(id), result: Some(1), consumer_appid: Some(APP),
                hcontent_file: Some(31), time_updated: Some(15), ..Default::default()
            }).collect(),
        }));
        let (at_commit, waiting) = tokio::sync::oneshot::channel();
        let (release, held) = tokio::sync::oneshot::channel();
        let mut handshake = Some((at_commit, held));
        let g = &old_gate;
        let count = &writes;
        let old_sync = sync_with_ops_guarded(OWNER, APP, &fixture.library, vec![KEEP],
            ready(Ok(vec![])), detail, |_, dir| {
                let (at_commit, held) = handshake.take().unwrap();
                async move {
                    at_commit.send(()).unwrap();
                    held.await.unwrap(); // fake installer, paused just before its first visible write
                    let result = publish_legacy_item_bytes_guarded(&dir, "edited.dat", b"stale payload", &[], Some(g));
                    if result.is_ok() { count.set(count.get() + 1); }
                    result
                }
            }, Some(g));
        let unsubscribe = async {
            waiting.await.unwrap();
            attempts.retire(key); // exact actor admission; no delete action
            release.send(()).unwrap();
        };
        let (old_result, ()) = tokio::join!(old_sync, unsubscribe);
        assert!(old_result.is_err());
        old.emit(|| successes.set(successes.get() + 1)); // could not enqueue a successful terminal receipt
        assert_eq!((writes.get(), successes.get()), (0, 0));
        assert_eq!(old_gate.failure(), Some(SyncBlock::Unconfirmed));
        fixture.assert_kept(); // exact original manifest bytes, edited content, unrelated items and copies

        let fresh = attempts.replace(key, true).unwrap();
        for (id, attempt) in [(OTHER, sibling), (KEEP, fresh)] {
            let gate = SyncGate::new(Arc::new(|| Ok(()))).with_item(Some(&attempt));
            let report = sync_with_ops_guarded(OWNER, APP, &fixture.library, vec![id],
                ready(Ok(vec![])), detail, |_, dir| ready(
                    publish_legacy_item_bytes_guarded(&dir, "new.dat", b"fresh payload", &[], Some(&gate))
                ), Some(&gate)).await.unwrap();
            assert_eq!(report.downloaded.iter().map(|d| d.0).collect::<Vec<_>>(), vec![id]);
            assert!(report.failed.is_empty());
            attempt.emit(|| successes.set(successes.get() + 1));
        }
        assert_eq!(successes.get(), 2);
    }

    #[tokio::test]
    async fn w52_subscription_scan_error_blocks_sync_and_a_fresh_retry_or_explicit_item_can_succeed() {
        use workshop_preserve_fixture::{APP, Fixture, OTHER, OWNER};
        let fixture = Fixture::new();
        let detail_calls = std::cell::Cell::new(0);
        let install_calls = std::cell::Cell::new(0);
        let mut pages = Vec::new();
        let partial = subscribed_with(|page| {
            pages.push(page);
            std::future::ready(Ok(subscription_page(Some(2), Some(0), &[OTHER])))
        });
        let err = sync_with_ops(
            OWNER, APP, &fixture.library, Vec::new(), partial,
            |_| {
                detail_calls.set(detail_calls.get() + 1);
                std::future::ready(Err("must not query details from an incomplete snapshot".into()))
            },
            |_, _| {
                install_calls.set(install_calls.get() + 1);
                std::future::ready(Err("must not install from an incomplete snapshot".into()))
            },
        ).await.unwrap_err();
        assert_eq!(err, SUBSCRIPTION_INCOMPLETE);
        assert_eq!(pages, [1]);
        assert_eq!((detail_calls.get(), install_calls.get()), (0, 0));
        fixture.assert_kept();

        // A fresh user retry starts at page one and sees a genuine complete
        // list. The other local item is not deleted even if absent from it.
        let mut retry_pages = Vec::new();
        let retry = subscribed_with(|page| {
            retry_pages.push(page);
            std::future::ready(Ok(subscription_page(Some(1), Some(0), &[OTHER])))
        });
        let details = |batch: Vec<u64>| {
            assert_eq!(batch, [OTHER]);
            std::future::ready(Ok(CPublishedFileGetDetailsResponse {
                publishedfiledetails: vec![PublishedFileDetails {
                    publishedfileid: Some(OTHER), result: Some(1), consumer_appid: Some(APP),
                    hcontent_file: Some(18), time_updated: Some(7), ..Default::default()
                }],
            }))
        };
        let no_install = |_: PublishedFileDetails, _: PathBuf|
            std::future::ready(Err::<u64, String>("identical manifest must not install".into()));
        let report = sync_with_ops(OWNER, APP, &fixture.library, Vec::new(), retry, details, no_install).await.unwrap();
        assert_eq!(retry_pages, [1]);
        assert!(report.downloaded.is_empty() && report.failed.is_empty());
        fixture.assert_kept();

        // An explicit item does not need a subscription snapshot at all.
        let unused = std::future::poll_fn(|_| -> std::task::Poll<Result<Vec<u64>, String>> {
            panic!("explicit sync must not poll subscription pages")
        });
        let report = sync_with_ops(OWNER, APP, &fixture.library, vec![OTHER], unused, details, no_install).await.unwrap();
        assert!(report.downloaded.is_empty() && report.failed.is_empty());
        fixture.assert_kept();
    }

    async fn sync_kept_workshop_fixture(remaining: &[u64], missing_details: bool) {
        use workshop_preserve_fixture::{APP, Fixture, OTHER, OWNER};

        let fixture = Fixture::new();
        // Each call reopens the saved Record; the process fixture tests a fresh executable.
        // No connection, user, network or downloads can be reached.
        for _ in 0..2 {
            let conn = Connection::closed();
            let report = sync_with_catalogue(
                &conn,
                OWNER,
                APP,
                &fixture.library,
                0,
                Vec::new(),
                SyncOptions::default(),
                std::future::ready(Ok(remaining.to_vec())),
                |batch| {
                    assert_eq!(batch, [OTHER]);
                    let publishedfiledetails = if missing_details {
                        vec![]
                    } else {
                        vec![PublishedFileDetails {
                            publishedfileid: Some(OTHER),
                            result: Some(1),
                            consumer_appid: Some(APP),
                            hcontent_file: Some(18),
                            time_updated: Some(7),
                            ..Default::default()
                        }]
                    };
                    std::future::ready(Ok(CPublishedFileGetDetailsResponse {
                        publishedfiledetails,
                    }))
                },
            )
            .await
            .unwrap();
            fixture.assert_kept();
            assert!(report.downloaded.is_empty());
            assert_eq!(report.failed.len(), usize::from(missing_details));
        }
    }

    #[tokio::test]
    async fn workshop_commands_and_replies_full_sync_preserves_local_when_subscription_list_is_empty()
     {
        sync_kept_workshop_fixture(&[], false).await;
    }

    #[tokio::test]
    async fn workshop_commands_and_replies_full_sync_preserves_local_when_another_item_remains() {
        sync_kept_workshop_fixture(&[workshop_preserve_fixture::OTHER], false).await;
    }

    #[tokio::test]
    async fn workshop_commands_and_replies_full_sync_preserves_local_when_details_are_missing() {
        sync_kept_workshop_fixture(&[workshop_preserve_fixture::OTHER], true).await;
    }


    #[test]
    fn workshop_commands_and_replies_full_sync_preserves_local_in_fresh_process() {
        use std::process::{Command, Stdio};
        use workshop_preserve_fixture::{APP, Fixture, KEEP, OTHER, OWNER, TEMP_PREFIX};

        const FILTER: &str = concat!(
            "workshop::tests::",
            "workshop_commands_and_replies_full_sync_preserves_local_in_fresh_process"
        );
        const TICKET: &str = "AURORA_PRIVATE_WORKSHOP_RESTART_V1";
        const MARKER: &str = ".aurora-workshop-test-parent";

        if let Some(ticket) = std::env::var_os(TICKET) {
            let ticket = ticket.to_str().expect("parent ticket must be ASCII");
            let (name, parent_pid) = ticket.split_once(':').expect("invalid parent ticket");
            let suffix = name
                .strip_prefix(TEMP_PREFIX)
                .expect("requires a fixture directory");
            assert!(suffix.len() >= 6 && suffix.bytes().all(|ch| ch.is_ascii_alphanumeric()));
            let parent_pid = parent_pid.parse::<u32>().expect("numeric parent PID");
            assert!(parent_pid > 0 && parent_pid != std::process::id());

            // The ticket cannot supply an arbitrary directory. Resolve only
            // the scoped fixture below the shared canonical temporary root.
            let root = std::env::temp_dir().canonicalize().unwrap().join(name);
            for entry in [
                root.clone(),
                root.join(MARKER),
                root.join("owned-library"),
                root.join("owned-library/steamapps"),
                root.join("owned-library/steamapps/workshop"),
                workshop_record_path(&root.join("owned-library"), APP).unwrap(),
            ] {
                assert_eq!(
                    entry.canonicalize().unwrap(),
                    entry,
                    "fixture path redirected"
                );
            }
            assert_eq!(
                std::fs::read_to_string(root.join(MARKER)).unwrap(),
                ticket,
                "parent must create the private fixture marker"
            );

            let library = root.join("owned-library");
            assert_eq!(installed_ids(&library, APP), [KEEP, OTHER].into());
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let conn = Connection::closed();
            let report = runtime
                .block_on(sync_with_catalogue(
                    &conn,
                    OWNER,
                    APP,
                    &library,
                    0,
                    Vec::new(),
                    SyncOptions::default(),
                    std::future::ready(Ok(vec![])),
                    |_: Vec<u64>| {
                        std::future::ready(Err("empty fixture list must not fetch details".into()))
                    },
                ))
                .unwrap();
            assert!(report.downloaded.is_empty() && report.failed.is_empty());
            println!(
                "private Workshop restart worker finished {}",
                std::process::id()
            );
            return;
        }

        let fixture = Fixture::new();
        let root = fixture.library.parent().unwrap();
        let ticket = format!(
            "{}:{}",
            root.file_name().unwrap().to_str().unwrap(),
            std::process::id()
        );
        std::fs::write(root.join(MARKER), &ticket).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", FILTER, "--test-threads=1", "--nocapture"])
            .env(TICKET, &ticket)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        assert_ne!(pid, std::process::id());
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let stalled = child.wait_with_output().unwrap();
                panic!(
                    "private Workshop child {pid} timed out and was reaped: {}",
                    String::from_utf8_lossy(&stalled.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success()
                && stdout.contains(&format!("private Workshop restart worker finished {pid}")),
            "child {pid} did not complete the exact fixture: {stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        fixture.assert_kept();
    }

    #[test]
    fn finds_the_library_of_an_install() {
        let lib = PathBuf::from("Games").join("SteamLibrary");
        let p = lib.join("steamapps").join("common").join("Human Fall Flat");
        assert_eq!(library_of(&p), Some(lib));
        assert_eq!(library_of(&PathBuf::from("Games").join("Somewhere")), None);
        #[cfg(windows)]
        {
            let wp = Path::new(r"D:\Games\SteamLibrary\steamapps\common\Human Fall Flat");
            assert_eq!(library_of(wp), Some(PathBuf::from(r"D:\Games\SteamLibrary")));
            assert_eq!(library_of(Path::new(r"C:\Games\Somewhere")), None);
        }
    }

    #[test]
    fn private_record_paths_are_library_scoped_and_never_the_steam_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("aurora");
        let a = tmp.path().join("library-a"); let b = tmp.path().join("library-b");
        let private = private_record_path(&data,&a,42).unwrap();
        assert!(private.starts_with(data.join("workshop-records")));
        assert_ne!(private, a.join("steamapps/workshop/appworkshop_42.acf"));
        assert_ne!(private, private_record_path(&data,&b,42).unwrap());
        assert_ne!(private, private_record_path(&data,&a,43).unwrap());
        assert!(!data.exists());
    }

    #[test]
    fn private_acf_updates_preserve_sibling_items_and_refuse_corrupt_input() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("owned-records");
        let private = dir.join("appworkshop_42.acf");
        let foreign = temp.path().join("library/steamapps/workshop/appworkshop_42.acf");
        for id in [12, 23] {
            Record::update(&private, 42, |record| {
                record.installed.insert(id, Installed {size:1, updated:2, manifest:3, subscribed_by:4});
                Ok(true)
            }).unwrap();
        }
        assert_eq!(Record::read(&private,42).unwrap().installed.keys().copied().collect::<Vec<_>>(), [12,23]);
        assert!(!foreign.exists());
        std::fs::write(&private, b"invalid fixture").unwrap();
        assert!(Record::update(&private,42, |_| panic!("do not overwrite unreadable records")).is_err());
        assert_eq!(std::fs::read(&private).unwrap(), b"invalid fixture");
        assert!(!foreign.exists());
    }

    #[test]
    fn record_round_trips() {
        let dir = std::env::temp_dir().join(format!("sir-ws-{}", std::process::id()));
        let mut r = Record { installed: BTreeMap::new() };
        r.installed.insert(42, Installed { size: 10, updated: 5, manifest: 7, subscribed_by: 9 });
        r.save(&dir, 477160).unwrap();
        let back = Record::read(&dir.join("appworkshop_477160.acf"), 477160).unwrap();
        let i = &back.installed[&42];
        assert_eq!((i.size, i.updated, i.manifest, i.subscribed_by), (10, 5, 7, 9));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_workshop_content_dir() {
        let root = std::env::temp_dir().join(format!("sir-ws-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("workshop");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("content")).unwrap();
        assert!(depot::install::resolve_inside(&ws, "content/477160/99").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_options_defaults() {
        let opts = SyncOptions::default();
        assert_eq!(opts.concurrency, 16);
        assert_eq!(opts.limit_kbps, 0);
        assert_eq!(opts.preferred_host, None);
    }

    #[test]
    fn workshop_progress_sets_concurrency_and_limit() {
        use std::sync::atomic::Ordering;

        let p0 = workshop_progress(0, 0);
        assert_eq!(p0.concurrency.load(Ordering::Relaxed), 16);
        assert_eq!(p0.limit_kbps.load(Ordering::Relaxed), 0);

        let p_valid = workshop_progress(24, 5_000);
        assert_eq!(p_valid.concurrency.load(Ordering::Relaxed), 24);
        assert_eq!(p_valid.limit_kbps.load(Ordering::Relaxed), 5_000);

        let p_clamped = workshop_progress(128, 12_345);
        assert_eq!(p_clamped.concurrency.load(Ordering::Relaxed), 64);
        assert_eq!(p_clamped.limit_kbps.load(Ordering::Relaxed), 12_345);
    }

    #[test]
    fn ordinary_unsubscribe_does_not_even_open_local_storage() {
        for policy in [LocalDeleteConfirmation::KeepLocalFiles, LocalDeleteConfirmation::ConfirmedDelete] {
            assert_eq!(apply_unsubscribe_local_policy(Path::new(""), 0, 0, policy), Ok(false));
        }
    }

    #[test]
    fn legacy_delete_flag_cannot_delete_user_mods_or_their_inventory() {
        let lib = std::env::temp_dir().join(format!("sir-ws-unsub-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lib);
        std::fs::create_dir_all(&lib).unwrap();
        let record_path = workshop_record_path(&lib, 477160).unwrap();
        let ws = record_path.parent().unwrap().join("workshop");
        let item_dir = ws.join("content").join("477160").join("9001");
        std::fs::create_dir_all(&item_dir).unwrap();
        let user_file = item_dir.join("custom_mod.pak");
        std::fs::write(&user_file, b"user-data").unwrap();

        let mut rec = Record { installed: BTreeMap::new() };
        rec.installed.insert(9001, Installed { size: 9, updated: 100, manifest: 55, subscribed_by: 77 });
        rec.save(workshop_record_path(&lib, 477160).unwrap().parent().unwrap(), 477160).unwrap();

        // Default unsubscribe policy MUST preserve local files and ACF record.
        let deleted = apply_unsubscribe_local_policy(&lib, 477160, 9001, LocalDeleteConfirmation::KeepLocalFiles).unwrap();
        assert!(!deleted);
        assert!(user_file.is_file());
        assert!(installed_ids(&lib, 477160).contains(&9001));

        // Even an old combined delete-and-unsubscribe request is remote-only.
        let deleted = apply_unsubscribe_local_policy(&lib, 477160, 9001, LocalDeleteConfirmation::ConfirmedDelete).unwrap();
        assert!(!deleted);
        assert_eq!(std::fs::read(&user_file).unwrap(), b"user-data");
        assert!(installed_ids(&lib, 477160).contains(&9001));

        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn private_and_steam_inventory_merge_without_granting_ownership_or_rewriting_steam() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path();
        let private = workshop_record_path(library, 42).unwrap();
        let ws = library.join("steamapps/workshop");
        let owned_ws = private.parent().unwrap().join("workshop");
        for id in [1, 2, 3, 5] { std::fs::create_dir_all(ws.join(format!("content/42/{id}"))).unwrap(); }
        for id in [2, 4] { std::fs::create_dir_all(owned_ws.join(format!("content/42/{id}"))).unwrap(); }
        let acf = ws.join("appworkshop_42.acf");
        // Real Steam need not write our canonical schema; a pending Details-only
        // item (3) and a missing folder (6) must not be counted as installed.
        let official = br#""AppWorkshop" { "Extra" "ok" "appid" "42"
            "WorkshopItemDetails" { "3" { "subscribedby" "7" } }
            "WorkshopItemsInstalled" { "1" { "manifest" "17" } "2" { } "6" { } } }"#;
        std::fs::write(&acf, official).unwrap();
        std::fs::write(ws.join("content/42/1/local.txt"), b"user edit").unwrap();
        Record::update(&private, 42, |r| {
            for id in [2, 4, 5] {
                r.installed.insert(id, Installed { size: 1, updated: 2, manifest: 17, subscribed_by: 7 });
            }
            Ok(true)
        }).unwrap();
        let ids = installed_ids(library, 42);
        assert_eq!(ids, [1, 2, 4, 5].into()); // 5 is a legacy, read-only installation.
        assert_eq!(missing_dependencies(&[6, 1, 3, 2, 4, 3], &[1, 2, 3, 4, 6].into(), &ids), [6, 3]);
        assert!(!apply_unsubscribe_local_policy(library, 42, 1, LocalDeleteConfirmation::KeepLocalFiles).unwrap());
        assert!(prune_unsubscribed_item(library, 42, 1).is_err()); // official only
        assert!(prune_unsubscribed_item(library, 42, 5).is_err()); // old private record, external payload
        assert!(prune_unsubscribed_item(library, 42, 2).unwrap()); // only the private copy
        assert!(ws.join("content/42/2").is_dir());
        assert!(!owned_ws.join("content/42/2").exists());
        assert_eq!(installed_ids(library, 42), [1, 2, 4, 5].into());
        assert_eq!(std::fs::read(&acf).unwrap(), official.as_slice());
        assert_eq!(std::fs::read(ws.join("content/42/1/local.txt")).unwrap(), b"user edit");
        assert!(!Record::read(&private, 42).unwrap().installed.contains_key(&1));
        // A malformed/wrong-app source must not suppress the other good source.
        std::fs::write(&acf, br#""AppWorkshop" { "appid" "43" "WorkshopItemsInstalled" { "1" {} } }"#).unwrap();
        assert_eq!(installed_ids(library, 42), [4, 5].into());
        std::fs::write(&acf, official).unwrap();
        std::fs::write(&private, b"malformed").unwrap();
        assert_eq!(installed_ids(library, 42), [1, 2].into());
    }

    #[test]
    fn external_scan_never_creates_a_file_or_private_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let record = workshop_record_path(tmp.path(), 42).unwrap();
        assert!(installed_ids(tmp.path(), 42).is_empty());
        assert!(!record.exists());
        assert!(!record.parent().unwrap().exists());
        assert!(!tmp.path().join("steamapps").exists());
    }

    #[test]
    fn dependency_gaps_keep_unknown_separate_from_confirmed_missing() {
        let (missing, unknown) = dependency_gaps([
            (0, None, None), (5, Some(true), None), (6, None, Some(false)),
            (7, Some(false), Some(true)), (7, Some(false), Some(true)), (8, Some(true), Some(true)),
        ]);
        assert_eq!(missing, [6, 7].into());
        assert_eq!(unknown, 1);
    }

    #[test]
    fn missing_dependencies_reports_unsubscribed_and_uninstalled_items() {
        let subscribed: std::collections::BTreeSet<u64> = [10, 20].into();
        let installed: std::collections::BTreeSet<u64> = [10, 30].into();
        let missing = missing_dependencies(&[0, 10, 20, 30, 40, 20, 40], &subscribed, &installed);
        assert_eq!(missing, vec![20, 30, 40]);
    }

    #[test]
    fn workshop_query_subscribed_sentinel_routes_uniquely() {
        assert_eq!(WORKSHOP_QUERY_SUBSCRIBED, u32::MAX);
        assert!(is_subscribed_query(WORKSHOP_QUERY_SUBSCRIBED));
        for standard in [0, 1, 3, 9, 12, 14, 21] {
            assert!(!is_subscribed_query(standard));
        }
    }

    #[test]
    fn missing_dependency_is_reported_once_and_distinguished_from_an_unqueried_child() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let (_, visited, gaps) = resolve_dependencies_bfs(vec![1], 4, 3, || Ok(()), |batch| async move {
                Ok(batch.into_iter().filter(|id| *id != 2).map(|id| (id, (),
                    if id == 1 { vec![2,2,3,4,1,0] } else { vec![2,4] })).collect())
            }).await.unwrap();
            assert_eq!(visited, HashSet::from([1,2,3]));
            assert_eq!(gaps.missing.into_iter().collect::<Vec<_>>(), [2]);
            assert_eq!(gaps.deferred.into_iter().collect::<Vec<_>>(), [4]);
            assert!(!gaps.more_deferred);
        });
    }

    #[test]
    fn ambiguous_dependency_details_cannot_expand_the_graph_or_select_a_payload() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let (resolved, visited, gaps) = resolve_dependencies_bfs(vec![1, 2], 4, 8, || Ok(()), |batch| async move {
                assert_eq!(batch, vec![1, 2]);
                Ok(vec![(1, "first", vec![3]), (99, "foreign", vec![5]),
                        (2, "unique", vec![]), (1, "conflicting", vec![4])])
            }).await.unwrap();
            assert_eq!(resolved, [(2, "unique")]);
            assert_eq!(visited, [1, 2].into_iter().collect());
            assert_eq!(gaps.ambiguous, [1].into_iter().collect());
            assert!(gaps.missing.is_empty());
        });
    }

    #[test]
    fn bounded_bfs_resolves_dag_and_terminates_on_cycles() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            // Graph with diamond + cycle: 1 -> [2, 3], 2 -> [4, 1], 3 -> [4, 5], 4 -> [2], 5 -> []
            let graph: HashMap<u64, Vec<u64>> = [
                (1, vec![2, 3, 0]),
                (2, vec![4, 1]),
                (3, vec![4, 5]),
                (4, vec![2]),
                (5, vec![]),
            ]
            .into();
            let (resolved, visited, missing) = resolve_dependencies_bfs(
                vec![1, 1, 0],
                MAX_DEPENDENCY_DEPTH,
                MAX_DEPENDENCY_ITEMS,
                || Ok(()),
                |batch| {
                    let g = graph.clone();
                    async move {
                        Ok(batch
                            .into_iter()
                            .filter_map(|id| g.get(&id).map(|ch| (id, format!("mod-{id}"), ch.clone())))
                            .collect())
                    }
                },
            )
            .await
            .unwrap();
            let ids: Vec<u64> = resolved.into_iter().map(|(id, _)| id).collect();
            assert_eq!(ids, vec![1, 2, 3, 4, 5]);
            assert_eq!(visited, [1, 2, 3, 4, 5].into_iter().collect());
            assert!(missing.missing.is_empty());
        });
    }

    #[test]
    fn bounded_bfs_enforces_depth_cap_and_item_cap() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            // Linear chain 1 -> 2 -> 3 -> 4 -> 5 -> 6 -> 7; depth cap = 4 -> stops at 5 (depth 4).
            let (resolved, visited, missing) = resolve_dependencies_bfs(
                vec![1],
                MAX_DEPENDENCY_DEPTH,
                MAX_DEPENDENCY_ITEMS,
                || Ok(()),
                |batch| async move {
                    Ok(batch
                        .into_iter()
                        .map(|id| (id, id, if id < 7 { vec![id + 1] } else { vec![] }))
                        .collect())
                },
            )
            .await
            .unwrap();
            let ids: Vec<u64> = resolved.into_iter().map(|(id, _)| id).collect();
            assert_eq!(ids, vec![1, 2, 3, 4, 5]);
            assert!(!visited.contains(&6));
            assert!(missing.missing.is_empty());
            assert_eq!(missing.deferred.into_iter().collect::<Vec<_>>(), [6]);

            // Wide fanout of 200 children from root 1; item cap = 128 -> caps strictly at 128.
            let (capped, visited_cap, _) = resolve_dependencies_bfs(
                vec![1],
                MAX_DEPENDENCY_DEPTH,
                MAX_DEPENDENCY_ITEMS,
                || Ok(()),
                |batch| async move {
                    Ok(batch
                        .into_iter()
                        .map(|id| {
                            let children = if id == 1 { (2..=201).collect() } else { vec![] };
                            (id, id, children)
                        })
                        .collect())
                },
            )
            .await
            .unwrap();
            assert_eq!(capped.len(), MAX_DEPENDENCY_ITEMS);
            assert_eq!(visited_cap.len(), MAX_DEPENDENCY_ITEMS);
        });
    }

    #[cfg(unix)]
    #[test]
    fn prune_unsubscribed_item_refuses_symlink_escape() {
        let root = std::env::temp_dir().join(format!("sir-ws-prune-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("important.txt"), b"safe").unwrap();

        let lib = root.join("lib");
        let ws = lib.join("steamapps").join("workshop");
        let app_dir = ws.join("content").join("620");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::os::unix::fs::symlink(&outside, app_dir.join("555")).unwrap();

        let res = prune_unsubscribed_item(&lib, 620, 555);
        assert!(res.is_err());
        assert_eq!(std::fs::read(outside.join("important.txt")).unwrap(), b"safe");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn synthetic_depot_manifest(app: AppId, gid: u64, name: &str, chunks_data: &[&[u8]]) -> depot::Manifest {
        let mut full = Vec::new();
        let mut chunks = Vec::new();
        let mut offset = 0u64;
        for part in chunks_data {
            full.extend_from_slice(part);
            chunks.push(depot::manifest::Chunk {
                sha: Sha1::digest(part).to_vec(),
                offset,
                size: part.len() as u32,
                compressed: part.len() as u32,
            });
            offset += part.len() as u64;
        }
        let file_sha = Sha1::digest(&full).to_vec();
        let size = full.len() as u64;
        depot::Manifest {
            depot: app,
            gid,
            encrypted_names: false,
            files: vec![depot::manifest::FileEntry {
                name: name.into(),
                size,
                sha: file_sha,
                chunks,
                directory: false,
                executable: false,
                link: None,
            }],
            original_size: size,
            compressed_size: size,
        }
    }

    #[test]
    fn l11_08_update_detection_covers_manifest_timestamp_legacy_size_partial_and_external() {
        let temp = tempfile::tempdir().unwrap();
        let populated = temp.path().join("populated");
        std::fs::create_dir_all(&populated).unwrap();
        std::fs::write(populated.join("mod.tmod"), b"v1").unwrap();
        let missing = temp.path().join("missing");
        let empty = temp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let staged = temp.path().join("staged");
        std::fs::create_dir_all(staged.join("nested")).unwrap();
        std::fs::write(staged.join("mod.tmod"), b"v1").unwrap();
        std::fs::write(staged.join("nested/mod.tmod.sirpart"), b"half").unwrap();

        let rec_v1 = Installed { size: 100, updated: 1000, manifest: 501, subscribed_by: 77 };
        let rec_legacy = Installed { size: 64, updated: 1000, manifest: 0, subscribed_by: 77 };

        // Up-to-date private depot item.
        assert_eq!(
            classify_item_update(Some(&rec_v1), None, &populated, false, 501, 1000, 0),
            UpdateReason::UpToDate
        );
        // Not installed anywhere.
        assert_eq!(
            classify_item_update(None, None, &missing, false, 501, 1000, 0),
            UpdateReason::NotInstalled
        );
        // Newer manifest AND rollback manifest with older timestamp both trigger update.
        assert_eq!(
            classify_item_update(Some(&rec_v1), None, &populated, false, 502, 1001, 0),
            UpdateReason::ManifestChanged
        );
        assert_eq!(
            classify_item_update(Some(&rec_v1), None, &populated, false, 500, 900, 0),
            UpdateReason::ManifestChanged
        );
        // Same manifest, newer timestamp.
        assert_eq!(
            classify_item_update(Some(&rec_v1), None, &populated, false, 501, 1005, 0),
            UpdateReason::TimestampNewer
        );
        // Legacy item with same timestamp but changed declared file_size triggers update.
        assert_eq!(
            classify_item_update(Some(&rec_legacy), None, &populated, false, 0, 1000, 128),
            UpdateReason::LegacySizeChanged
        );
        assert_eq!(
            classify_item_update(Some(&rec_legacy), None, &populated, false, 0, 1000, 64),
            UpdateReason::UpToDate
        );
        // Leftover .sirpart in nested subdir prevents falsely skipping as UpToDate.
        assert_eq!(
            classify_item_update(Some(&rec_v1), None, &staged, false, 501, 1000, 0),
            UpdateReason::IncompleteLocalStage
        );
        // Empty private dir when installed.size > 0 requires re-download.
        assert_eq!(
            classify_item_update(Some(&rec_v1), None, &empty, false, 501, 1000, 0),
            UpdateReason::MissingOrEmptyLocalDir
        );
        // Pre-isolation Aurora record in external_dir without conflicting Steam ACF is UpToDate.
        assert_eq!(
            classify_item_update(Some(&rec_v1), None, &missing, true, 501, 1000, 0),
            UpdateReason::UpToDate
        );
        // Missing private dir MUST NOT trust external_dir when Steam ACF proves external_dir is stale!
        assert_eq!(
            classify_item_update(Some(&rec_v1), Some((Some(400), Some(900))), &missing, true, 501, 1000, 0),
            UpdateReason::MissingOrEmptyLocalDir
        );
        // Steam-only current item (no private dir) is recognized as UpToDate.
        assert_eq!(
            classify_item_update(None, Some((Some(501), Some(1000))), &missing, true, 501, 1000, 0),
            UpdateReason::UpToDate
        );
        // Stale private dir MUST still update even if Steam's external_dir has v2 (private dir wins receipt lookup).
        assert_eq!(
            classify_item_update(Some(&rec_v1), Some((Some(502), Some(2000))), &populated, true, 502, 2000, 0),
            UpdateReason::ManifestChanged
        );
    }

    #[tokio::test]
    async fn l11_08_depot_manifest_identity_mismatch_is_rejected_before_disk_touch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("content/42/101");
        let cdn = Arc::new(depot::Cdn::new(vec![]));

        assert!(!matches_workshop_manifest(&synthetic_depot_manifest(42, 777, "a.bin", &[b"ok"]), 0, 777));
        assert!(!matches_workshop_manifest(&synthetic_depot_manifest(42, 777, "a.bin", &[b"ok"]), 42, 0));
        assert!(!matches_workshop_manifest(&synthetic_depot_manifest(43, 777, "a.bin", &[b"ok"]), 42, 777));
        assert!(!matches_workshop_manifest(&synthetic_depot_manifest(42, 778, "a.bin", &[b"ok"]), 42, 777));

        let wrong_depot = synthetic_depot_manifest(43, 777, "a.bin", &[b"ok"]);
        let err = install_depot_manifest(cdn.clone(), 42, 777, wrong_depot, vec![0u8; 32], &dir, 4, 0)
            .await
            .unwrap_err();
        assert!(err.contains("mismatch"), "unexpected error: {err}");
        assert!(!dir.exists(), "mismatched manifest must not create target directory");

        let wrong_gid = synthetic_depot_manifest(42, 778, "a.bin", &[b"ok"]);
        let err = install_depot_manifest(cdn, 42, 777, wrong_gid, vec![0u8; 32], &dir, 4, 0)
            .await
            .unwrap_err();
        assert!(err.contains("mismatch"), "unexpected error: {err}");
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn l11_08_depot_interrupted_update_preserves_old_files_and_resumes_from_sirpart() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().canonicalize().unwrap();
        let app: AppId = 4200;
        let item = 7001;
        let peer = 7002;
        let owner: SteamId = 76561197960265729;
        let owned = workshop_record_path(&library, app).unwrap();
        let ws = owned.parent().unwrap().join("workshop");
        let item_dir = ws.join(format!("content/{app}/{item}"));
        let peer_dir = ws.join(format!("content/{app}/{peer}"));

        // Seed intact v1 and sibling item.
        std::fs::create_dir_all(&item_dir).unwrap();
        std::fs::create_dir_all(&peer_dir).unwrap();
        std::fs::write(item_dir.join("mod.pak"), b"V1_OLD_CONTENT!!").unwrap();
        std::fs::write(peer_dir.join("peer.pak"), b"PEER_UNTOUCHED").unwrap();
        record_completed_item(&owned, app, item, Installed { size: 16, updated: 100, manifest: 1001, subscribed_by: owner }).unwrap();
        record_completed_item(&owned, app, peer, Installed { size: 14, updated: 100, manifest: 2001, subscribed_by: owner }).unwrap();
        let acf_before = std::fs::read(&owned).unwrap();

        // v2 has two chunks; stage chunk 1 verified and chunk 2 corrupted/incomplete in `.sirpart`.
        let v2_c1 = b"V2_CHUNK_ONE____";
        let v2_c2 = b"V2_CHUNK_TWO____";
        let v2_manifest = synthetic_depot_manifest(app, 1002, "mod.pak", &[v2_c1, v2_c2]);
        let mut partial = Vec::new();
        partial.extend_from_slice(v2_c1);
        partial.extend_from_slice(b"CORRUPTED_TAIL!!");
        std::fs::write(item_dir.join("mod.pak.sirpart"), &partial).unwrap();

        let make_details = || {
            CPublishedFileGetDetailsResponse {
                publishedfiledetails: vec![PublishedFileDetails {
                    publishedfileid: Some(item),
                    result: Some(1),
                    consumer_appid: Some(app),
                    title: Some("Resumable Mod".into()),
                    hcontent_file: Some(1002),
                    time_updated: Some(200),
                    ..Default::default()
                }],
            }
        };

        // Pass 1: offline CDN (0 servers) fails because chunk 2 is unverified.
        // Old v1 bytes, partial `.sirpart`, private ACF, and sibling must all stay intact.
        let m1 = v2_manifest.clone();
        let report_cut = sync_with_ops(
            owner,
            app,
            &library,
            vec![item],
            std::future::ready(Ok(vec![])),
            |_| std::future::ready(Ok(make_details())),
            move |d, dir| {
                let m = m1.clone();
                async move {
                    install_depot_manifest(
                        Arc::new(depot::Cdn::new(vec![])),
                        app,
                        d.hcontent_file(),
                        m,
                        vec![0u8; 32],
                        &dir,
                        4,
                        0,
                    )
                    .await
                }
            },
        )
        .await
        .unwrap();
        assert!(report_cut.downloaded.is_empty());
        assert_eq!(report_cut.failed.len(), 1);
        assert_eq!(report_cut.failed[0].0, item);
        assert_eq!(std::fs::read(item_dir.join("mod.pak")).unwrap(), b"V1_OLD_CONTENT!!");
        assert!(item_dir.join("mod.pak.sirpart").is_file(), "interrupted .sirpart must be preserved for resume");
        assert_eq!(std::fs::read(&owned).unwrap(), acf_before);
        assert_eq!(std::fs::read(peer_dir.join("peer.pak")).unwrap(), b"PEER_UNTOUCHED");

        // Pass 2: remaining chunk 2 arrives in `.sirpart`; offline depot::install verifies both chunks and commits v2.
        let mut complete_v2 = Vec::new();
        complete_v2.extend_from_slice(v2_c1);
        complete_v2.extend_from_slice(v2_c2);
        std::fs::write(item_dir.join("mod.pak.sirpart"), &complete_v2).unwrap();

        let m2 = v2_manifest.clone();
        let report_resumed = sync_with_ops(
            owner,
            app,
            &library,
            vec![item],
            std::future::ready(Ok(vec![])),
            |_| std::future::ready(Ok(make_details())),
            move |d, dir| {
                let m = m2.clone();
                async move {
                    install_depot_manifest(
                        Arc::new(depot::Cdn::new(vec![])),
                        app,
                        d.hcontent_file(),
                        m,
                        vec![0u8; 32],
                        &dir,
                        4,
                        0,
                    )
                    .await
                }
            },
        )
        .await
        .unwrap();
        assert!(report_resumed.failed.is_empty());
        assert_eq!(report_resumed.downloaded, vec![(item, "Resumable Mod".into())]);
        assert_eq!(std::fs::read(item_dir.join("mod.pak")).unwrap(), complete_v2);
        assert!(!item_dir.join("mod.pak.sirpart").exists());
        let rec_after = Record::read(&owned, app).unwrap();
        assert_eq!(rec_after.installed[&item].manifest, 1002);
        assert_eq!(rec_after.installed[&item].updated, 200);
        assert_eq!(rec_after.installed[&item].size, complete_v2.len() as u64);
        assert_eq!(rec_after.installed[&peer].manifest, 2001);
        assert_eq!(std::fs::read(peer_dir.join("peer.pak")).unwrap(), b"PEER_UNTOUCHED");

        // Pass 3: already up-to-date; installer must not be invoked again.
        let report_noop = sync_with_ops(
            owner,
            app,
            &library,
            vec![item],
            std::future::ready(Ok(vec![])),
            |_| std::future::ready(Ok(make_details())),
            |_, _| async { panic!("up-to-date item must not be re-downloaded") },
        )
        .await
        .unwrap();
        assert!(report_noop.downloaded.is_empty() && report_noop.failed.is_empty());
    }

    #[tokio::test]
    async fn l11_08_depot_superseded_update_cleans_orphan_sirparts_only_after_commit() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("content/42/88");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let v3_bytes = b"V3_FRESH_FILE_BYTES";
        let manifest = synthetic_depot_manifest(42, 3003, "new.bin", &[v3_bytes]);
        std::fs::write(dir.join("new.bin.sirpart"), v3_bytes).unwrap();
        std::fs::write(dir.join("sub/old_v2.bin.sirpart"), b"stale-stage").unwrap();
        std::fs::write(dir.join("keep_user.txt"), b"preserve-me").unwrap();
        assert!(has_incomplete_sirpart(&dir));

        let size = install_depot_manifest(
            Arc::new(depot::Cdn::new(vec![])),
            42,
            3003,
            manifest,
            vec![0u8; 32],
            &dir,
            4,
            0,
        )
        .await
        .unwrap();
        assert_eq!(size, v3_bytes.len() as u64);
        assert_eq!(std::fs::read(dir.join("new.bin")).unwrap(), v3_bytes);
        assert!(!dir.join("sub/old_v2.bin.sirpart").exists());
        assert_eq!(std::fs::read(dir.join("keep_user.txt")).unwrap(), b"preserve-me");
        assert!(!has_incomplete_sirpart(&dir));
    }

    #[tokio::test]
    async fn l11_08_sync_isolates_item_and_cdn_failures_while_preserving_siblings_and_gaps() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().canonicalize().unwrap();
        let app: AppId = 5100;
        let owner: SteamId = 77;
        let owned = workshop_record_path(&library, app).unwrap();
        let ws = owned.parent().unwrap().join("workshop/content").join(app.to_string());

        // Pre-install item 20 at v1 so we prove its failure leaves v1 record intact.
        std::fs::create_dir_all(ws.join("20")).unwrap();
        std::fs::write(ws.join("20/data.bin"), b"v1").unwrap();
        record_completed_item(&owned, app, 20, Installed { size: 2, updated: 5, manifest: 201, subscribed_by: owner }).unwrap();

        let report = sync_with_ops(
            owner,
            app,
            &library,
            vec![10, 20, 30],
            std::future::ready(Ok(vec![])),
            |batch| {
                let mut rows = Vec::new();
                for id in batch {
                    match id {
                        10 => rows.push(PublishedFileDetails {
                            publishedfileid: Some(10),
                            result: Some(1),
                            consumer_appid: Some(app),
                            title: Some("Item A".into()),
                            hcontent_file: Some(101),
                            time_updated: Some(10),
                            children: vec![published_file_details::Child {
                                publishedfileid: Some(40),
                                file_type: Some(0),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }),
                        20 => rows.push(PublishedFileDetails {
                            publishedfileid: Some(20),
                            result: Some(1),
                            consumer_appid: Some(app),
                            title: Some("Item B".into()),
                            hcontent_file: Some(202),
                            time_updated: Some(20),
                            ..Default::default()
                        }),
                        30 => rows.push(PublishedFileDetails {
                            publishedfileid: Some(30),
                            result: Some(1),
                            consumer_appid: Some(app),
                            title: Some("Item C".into()),
                            hcontent_file: Some(0),
                            file_url: Some("https://example.invalid/c.bin".into()),
                            time_updated: Some(30),
                            ..Default::default()
                        }),
                        _ => {} // Child 40 intentionally omitted -> missing gap.
                    }
                }
                std::future::ready(Ok(CPublishedFileGetDetailsResponse { publishedfiledetails: rows }))
            },
            |d, dir| async move {
                match d.publishedfileid() {
                    10 | 30 => {
                        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                        std::fs::write(dir.join("ok.bin"), b"ok").map_err(|e| e.to_string())?;
                        Ok(2)
                    }
                    20 => Err("CDN unavailable for item 20".into()),
                    other => Err(format!("unexpected item {other}")),
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(report.downloaded, vec![(10, "Item A".into()), (30, "Item C".into())]);
        let failed_ids: BTreeSet<u64> = report.failed.iter().map(|(id, _, _)| *id).collect();
        assert_eq!(failed_ids, BTreeSet::from([20, 40]));

        let rec = Record::read(&owned, app).unwrap();
        assert_eq!(rec.installed[&10].manifest, 101);
        assert_eq!(rec.installed[&20].manifest, 201);
        assert_eq!(rec.installed[&20].updated, 5);
        assert_eq!(rec.installed[&30].updated, 30);

        // Non-canonical numeric keys in private ACF must fail closed.
        let bad_acf = temp.path().join("bad_appworkshop.acf");
        std::fs::write(
            &bad_acf,
            br#""AppWorkshop" { "appid" "5100"
                "WorkshopItemsInstalled" { "042" { "size" "1" "timeupdated" "2" "manifest" "3" } }
                "WorkshopItemDetails" { "042" { "subscribedby" "77" } } }"#,
        )
        .unwrap();
        assert!(Record::read(&bad_acf, 5100).is_err());
    }

    #[test]
    fn l11_08_deep_boundaries_corrupt_path_timestamp_drift_etag_and_range_headers() {
        // 1. Corrupt local path (regular file where private_dir should be) is NEVER masked by steam_current.
        let temp = tempfile::tempdir().unwrap();
        let file_not_dir = temp.path().join("not_a_dir");
        std::fs::write(&file_not_dir, b"bogus").unwrap();
        let populated = temp.path().join("ok_dir");
        std::fs::create_dir_all(&populated).unwrap();
        std::fs::write(populated.join("mod.bin"), b"ok").unwrap();

        let rec_depot = Installed { size: 64, updated: 2000, manifest: 501, subscribed_by: 77 };
        let rec_legacy = Installed { size: 64, updated: 2000, manifest: 0, subscribed_by: 77 };

        assert_eq!(
            classify_item_update(
                Some(&rec_depot),
                Some((Some(501), Some(2000))),
                &file_not_dir,
                true,
                501,
                2000,
                0,
            ),
            UpdateReason::CorruptLocalPath
        );
        assert_eq!(
            classify_item_update(
                None,
                Some((Some(501), Some(2000))),
                &file_not_dir,
                true,
                501,
                2000,
                0,
            ),
            UpdateReason::CorruptLocalPath
        );

        // 2. Legacy item timestamp rollback/drift (i.updated > remote_updated > 0) triggers TimestampDrift.
        assert_eq!(
            classify_item_update(Some(&rec_legacy), None, &populated, false, 0, 1500, 64),
            UpdateReason::TimestampDrift
        );
        // Remote timestamp == 0 does not spuriously flag drift when size matches.
        assert_eq!(
            classify_item_update(Some(&rec_legacy), None, &populated, false, 0, 0, 64),
            UpdateReason::UpToDate
        );
        // Depot item with identical manifest GID stays UpToDate even if local timestamp is ahead.
        assert_eq!(
            classify_item_update(Some(&rec_depot), None, &populated, false, 501, 1500, 0),
            UpdateReason::UpToDate
        );

        // 3. RFC 9110 strong_etag and case-insensitive Content-Range boundaries.
        assert_eq!(strong_etag(Some("\"abc-123\"")), Some("\"abc-123\"".into()));
        assert_eq!(strong_etag(Some("  \"rev\"  ")), Some("\"rev\"".into()));
        for bad_etag in ["*", "unquoted", "\"bad\"quote\"", "W/\"weak\"", "w/\"weak\"", "\"\"", "\"a\nb\""] {
            if bad_etag == "\"\"" {
                // Empty opaque-tag `""` is syntactically quoted strong ETag.
                assert_eq!(strong_etag(Some(bad_etag)), Some("\"\"".into()));
            } else {
                assert_eq!(strong_etag(Some(bad_etag)), None, "must reject {bad_etag:?}");
            }
        }
        assert_eq!(parse_content_range("Bytes 10-19/32"), Some((10, 19, 32)));
        assert_eq!(parse_content_range("BYTES  0-0/1"), Some((0, 0, 1)));
        assert_eq!(parse_content_range("bytes10-19/32"), None);
        assert_eq!(parse_content_range("items 10-19/32"), None);
    }

    #[tokio::test]
    async fn m48h_legacy_206_reports_only_accepted_wire_bytes_of_current_response() {
        use ItemTransfer::Receiving;
        let now = std::time::Instant::now();
        let copy = readout_fixture_copy("wire-progress");
        let view = copy.view();
        let ticket = SyncTicket::manual(77, 6, 42, Ok(copy.clone()), now).unwrap();
        let gate = SyncGate::new(Arc::new(|| Ok(()))).with_readback(ticket.clone(), copy);
        let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut hop = 0;
        let data = fetch_legacy_observed(
            LegacyDiagContext { app_id: 42, publishedfileid: 7 },
            Some(23), true, Some(&gate), |req| {
                hop += 1;
                let (status, length, range, chunks) = if hop == 1 {
                    assert_eq!(req.range_start, None);
                    (200, 23, None, vec![Ok(vec![1; 9]), Err("synthetic cut".into())])
                } else {
                    assert_eq!(req.range_start, Some(9));
                    assert_eq!(req.if_range.as_deref(), Some("\"same\""));
                    assert_eq!(ticket.current_transfer(77, 6, 42, 7, &view, now), None);
                    (206, 14, Some("bytes 9-22/23".into()), vec![Ok(vec![2; 4]), Ok(vec![3; 10])])
                };
                let (ticket, view, observed) = (ticket.clone(), view.clone(), observed.clone());
                let mut chunks = chunks.into_iter();
                std::future::ready(Ok(LegacyResponse {
                    status, content_length: Some(length), content_range: range,
                    etag: Some("\"same\"".into()),
                    body: LegacyBody::Observe(Box::new(move || {
                        observed.lock().unwrap().push(ticket.current_transfer(77, 6, 42, 7, &view, now));
                        chunks.next().transpose()
                    })),
                }))
            },
        ).await.unwrap();
        assert_eq!(hop, 2);
        assert_eq!(data, [vec![1; 9], vec![2; 4], vec![3; 10]].concat());
        assert_eq!(*observed.lock().unwrap(), [
            None,
            Some(Receiving { received: 9, total: Some(23) }),
            None,
            Some(Receiving { received: 13, total: Some(23) }),
            Some(Receiving { received: 23, total: Some(23) }),
        ]);
        assert_eq!(ticket.current_transfer(77, 6, 42, 7, &view, now), None);
    }

    #[tokio::test]
    async fn l11_08_legacy_resume_multihop_transient_503_if_range_200_and_zero_progress_guard() {
        let full = b"0123456789abcdef0123456789abcdef";
        let ctx = LegacyDiagContext { app_id: 730, publishedfileid: 888_001 };

        // 1. Multi-hop 206 resume (0..10 -> 10..19 -> 20..31) completes cleanly in 3 attempts.
        let mut hop = 0usize;
        let got = fetch_legacy_with_resume_ctx(ctx, Some(full.len() as u64), true, |req| {
            hop += 1;
            let resp = match hop {
                1 => {
                    assert_eq!(req.range_start, None);
                    LegacyResponse {
                        status: 200,
                        content_length: Some(full.len() as u64),
                        content_range: None,
                        etag: Some("\"hop-v1\"".into()),
                        body: LegacyBody::Chunks([Ok(full[..10].to_vec()), Err("cut 1".into())].into()),
                    }
                }
                2 => {
                    assert_eq!(req.range_start, Some(10));
                    assert_eq!(req.if_range.as_deref(), Some("\"hop-v1\""));
                    LegacyResponse {
                        status: 206,
                        content_length: Some(10),
                        content_range: Some(format!("Bytes 10-19/{}", full.len())),
                        etag: Some("\"hop-v1\"".into()),
                        body: LegacyBody::Chunks([Ok(full[10..20].to_vec())].into()),
                    }
                }
                _ => {
                    assert_eq!(req.range_start, Some(20));
                    assert_eq!(req.if_range.as_deref(), Some("\"hop-v1\""));
                    LegacyResponse {
                        status: 206,
                        content_length: Some(12),
                        content_range: Some(format!("bytes 20-31/{}", full.len())),
                        etag: Some("\"hop-v1\"".into()),
                        body: LegacyBody::Chunks([Ok(full[20..].to_vec())].into()),
                    }
                }
            };
            std::future::ready(Ok(resp))
        })
        .await
        .unwrap();
        assert_eq!(hop, 3);
        assert_eq!(got, full);

        // 2. Transient HTTP 503 during resume preserves partial buffer and resumes at exact offset on attempt 3.
        let mut step = 0usize;
        let got_503 = fetch_legacy_with_resume_ctx(ctx, Some(full.len() as u64), false, |req| {
            step += 1;
            let resp = match step {
                1 => LegacyResponse {
                    status: 200,
                    content_length: Some(full.len() as u64),
                    content_range: None,
                    etag: Some("\"s503\"".into()),
                    body: LegacyBody::Chunks([Ok(full[..14].to_vec()), Err("rst".into())].into()),
                },
                2 => {
                    assert_eq!(req.range_start, Some(14));
                    LegacyResponse {
                        status: 503,
                        content_length: None,
                        content_range: None,
                        etag: None,
                        body: LegacyBody::Chunks([].into()),
                    }
                }
                _ => {
                    assert_eq!(req.range_start, Some(14));
                    assert_eq!(req.if_range.as_deref(), Some("\"s503\""));
                    LegacyResponse {
                        status: 206,
                        content_length: Some(18),
                        content_range: Some(format!("bytes 14-31/{}", full.len())),
                        etag: Some("\"s503\"".into()),
                        body: LegacyBody::Chunks([Ok(full[14..].to_vec())].into()),
                    }
                }
            };
            std::future::ready(Ok(resp))
        })
        .await
        .unwrap();
        assert_eq!(step, 3);
        assert_eq!(got_503, full);

        // 3. RFC 9110 If-Range fallback: server responds 200 OK with updated full representation.
        let v2 = b"UPDATED_FULL_REPRESENTATION_DATA";
        let mut if_step = 0usize;
        let got_v2 = fetch_legacy_with_resume_ctx(ctx, None, false, |req| {
            if_step += 1;
            let resp = match if_step {
                1 => LegacyResponse {
                    status: 200,
                    content_length: Some(full.len() as u64),
                    content_range: None,
                    etag: Some("\"rev-1\"".into()),
                    body: LegacyBody::Chunks([Ok(full[..12].to_vec()), Err("cut".into())].into()),
                },
                _ => {
                    assert_eq!(req.range_start, Some(12));
                    assert_eq!(req.if_range.as_deref(), Some("\"rev-1\""));
                    LegacyResponse {
                        status: 200,
                        content_length: Some(v2.len() as u64),
                        content_range: None,
                        etag: Some("\"rev-2\"".into()),
                        body: LegacyBody::Chunks([Ok(v2.to_vec())].into()),
                    }
                }
            };
            std::future::ready(Ok(resp))
        })
        .await
        .unwrap();
        assert_eq!(if_step, 2);
        assert_eq!(got_v2, v2);

        // 4. Zero-progress 206 response resets allow_range and recovers via fresh 200 on attempt 3.
        let mut zp_step = 0usize;
        let got_zp = fetch_legacy_with_resume_ctx(ctx, Some(full.len() as u64), false, |req| {
            zp_step += 1;
            let resp = match zp_step {
                1 => LegacyResponse {
                    status: 200,
                    content_length: Some(full.len() as u64),
                    content_range: None,
                    etag: Some("\"zp\"".into()),
                    body: LegacyBody::Chunks([Ok(full[..10].to_vec()), Err("cut".into())].into()),
                },
                2 => {
                    assert_eq!(req.range_start, Some(10));
                    LegacyResponse {
                        status: 206,
                        content_length: Some(22),
                        content_range: Some(format!("bytes 10-31/{}", full.len())),
                        etag: Some("\"zp\"".into()),
                        body: LegacyBody::Chunks([].into()),
                    }
                }
                _ => {
                    assert_eq!(req.range_start, None);
                    LegacyResponse {
                        status: 200,
                        content_length: Some(full.len() as u64),
                        content_range: None,
                        etag: Some("\"zp\"".into()),
                        body: LegacyBody::Chunks([Ok(full.to_vec())].into()),
                    }
                }
            };
            std::future::ready(Ok(resp))
        })
        .await
        .unwrap();
        assert_eq!(zp_step, 3);
        assert_eq!(got_zp, full);
    }

    #[tokio::test]
    async fn l11_08_corrupt_local_state_and_structured_sync_diagnostics_carry_app_and_file_context() {
        use std::sync::Mutex;
        use tracing::{
            Event, Metadata, Subscriber,
            field::{Field, Visit},
            span::{Attributes, Id, Record as SpanRecord},
        };

        struct Capture(Arc<Mutex<Vec<String>>>);
        struct Line(String);
        impl Visit for Line {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(self.0, "{}={value:?};", field.name());
            }
        }
        impl Subscriber for Capture {
            fn enabled(&self, _: &Metadata<'_>) -> bool { true }
            fn new_span(&self, _: &Attributes<'_>) -> Id { Id::from_u64(1) }
            fn record(&self, _: &Id, _: &SpanRecord<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                let mut line = Line(String::new());
                event.record(&mut line);
                self.0.lock().unwrap().push(line.0);
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }

        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().canonicalize().unwrap();
        let app: AppId = 6200;
        let owner: SteamId = 77;
        let owned = workshop_record_path(&library, app).unwrap();
        let steam_ws = library.join("steamapps/workshop");
        std::fs::create_dir_all(&steam_ws).unwrap();

        // 1. Corrupt external Steam ACF must NOT abort sync; it logs a warning and proceeds via private record.
        std::fs::write(steam_ws.join(format!("appworkshop_{app}.acf")), b"corrupt steam acf").unwrap();
        let ws = owned.parent().unwrap().join("workshop/content").join(app.to_string());
        std::fs::create_dir_all(ws.join("100")).unwrap();
        std::fs::write(ws.join("100/mod.pak"), b"current").unwrap();
        record_completed_item(&owned, app, 100, Installed { size: 7, updated: 500, manifest: 9001, subscribed_by: owner }).unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let guard = tracing::subscriber::set_default(Capture(events.clone()));
        let report = sync_with_ops(
            owner,
            app,
            &library,
            vec![100, 200],
            std::future::ready(Ok(vec![])),
            |_| {
                std::future::ready(Ok(CPublishedFileGetDetailsResponse {
                    publishedfiledetails: vec![
                        // 100: same manifest, local timestamp ahead of remote -> UpToDate + drift diagnostic
                        PublishedFileDetails {
                            publishedfileid: Some(100),
                            result: Some(1),
                            consumer_appid: Some(app),
                            title: Some("Current Mod".into()),
                            hcontent_file: Some(9001),
                            time_updated: Some(400),
                            ..Default::default()
                        },
                        // 200: not installed -> install fails with simulated error
                        PublishedFileDetails {
                            publishedfileid: Some(200),
                            result: Some(1),
                            consumer_appid: Some(app),
                            title: Some("Failing Mod".into()),
                            hcontent_file: Some(9002),
                            time_updated: Some(600),
                            ..Default::default()
                        },
                    ],
                }))
            },
            |d, _| async move {
                assert_eq!(d.publishedfileid(), 200);
                Err("simulated CDN timeout".into())
            },
        )
        .await
        .unwrap();
        drop(guard);

        assert!(report.downloaded.is_empty());
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, 200);

        let logs = events.lock().unwrap().join("\n");
        assert!(logs.contains("app_id=6200;"), "missing app_id context: {logs}");
        assert!(logs.contains("publishedfileid=100;"), "missing up-to-date publishedfileid: {logs}");
        assert!(logs.contains("publishedfileid=200;"), "missing failed publishedfileid: {logs}");
        assert!(logs.contains("reason=\"up_to_date\""), "missing up_to_date reason: {logs}");
        assert!(logs.contains("reason=\"not_installed\""), "missing not_installed reason: {logs}");
        assert!(logs.contains("external Steam ACF unreadable"), "missing corrupt external ACF warning: {logs}");

        // 2. Corrupt private Aurora record fails closed before any install attempt.
        std::fs::write(&owned, b"corrupt private record").unwrap();
        let err = sync_with_ops(
            owner,
            app,
            &library,
            vec![200],
            std::future::ready(Ok(vec![])),
            |_| std::future::ready(Err("must not query details when private record is corrupt".into())),
            |_, _| async { panic!("must not install when private record is corrupt") },
        )
        .await;
        assert!(err.is_err());
    }

    fn zip_manifest_for_cdn(manifest: &depot::Manifest) -> Vec<u8> {
        use std::io::Write;
        let raw = manifest.to_bytes();
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file(
                "manifest",
                zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            z.write_all(&raw).unwrap();
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    async fn spawn_mock_workshop_cdn<F>(handler: F) -> (String, Arc<std::sync::atomic::AtomicUsize>)
    where
        F: Fn(usize, String) -> (u16, Vec<u8>) + Send + Sync + 'static,
    {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let hits_conn = hits_srv.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = match sock.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let target = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_string();
                    let call_idx = hits_conn.fetch_add(1, Ordering::SeqCst);
                    let (status, body) = handler(call_idx, target);
                    let reason = match status {
                        200 => "OK",
                        407 => "Proxy Authentication Required",
                        502 => "Bad Gateway",
                        _ => "Error",
                    };
                    let header = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });
        (addr.to_string(), hits)
    }

    #[tokio::test]
    async fn w94_s4_3_manifest_verified_fails_over_corrupt_and_wrong_gid_origins_and_rejects_407_fast() {
        use std::sync::atomic::Ordering;

        let valid_manifest = synthetic_depot_manifest(4200, 7001, "mod.pak", &[b"VERIFIED_MOD_BYTES"]);
        let valid_zip = zip_manifest_for_cdn(&valid_manifest);
        let wrong_gid_zip = zip_manifest_for_cdn(&synthetic_depot_manifest(4200, 9999, "wrong.pak", &[b"BAD"]));

        // 1. Corrupt/wrong-GID primary origin fails over cleanly to healthy secondary origin via cdn.manifest_verified().
        let wrong_clone = wrong_gid_zip.clone();
        let (bad_host, bad_hits) = spawn_mock_workshop_cdn(move |idx, _| {
            if idx == 0 {
                (200, wrong_clone.clone())
            } else {
                (200, b"PK\x03\x04corrupt-truncated-zip".to_vec())
            }
        })
        .await;
        let good_clone = valid_zip.clone();
        let (good_host, good_hits) = spawn_mock_workshop_cdn(move |_, _| (200, good_clone.clone())).await;

        let mut bad_server = depot::Server::simple(bad_host, false, 1.0);
        bad_server.priority_class = 0;
        let mut good_server = depot::Server::simple(good_host, false, 2.0);
        good_server.priority_class = 1;
        let cdn = depot::Cdn::new(vec![bad_server, good_server]).with_proxy(depot::ProxyConfig::Direct);

        let fetched = fetch_depot_manifest_verified(&cdn, 4200, 9001, 7001, 555_123)
            .await
            .expect("manifest_verified must fail over from wrong-GID origin to healthy origin");
        assert_eq!((fetched.depot, fetched.gid, fetched.files.len()), (4200, 7001, 1));
        assert_eq!(fetched.files[0].name, "mod.pak");
        assert!(bad_hits.load(Ordering::SeqCst) >= 1);
        assert_eq!(good_hits.load(Ordering::SeqCst), 1);

        // 2. request_code == 0 fails fast with ManifestRequestCodeDenied without issuing HTTP requests.
        let (unused_host, unused_hits) = spawn_mock_workshop_cdn(|_, _| (200, vec![])).await;
        let cdn_zero = depot::Cdn::new(vec![depot::Server::simple(unused_host, false, 0.0)])
            .with_proxy(depot::ProxyConfig::Direct);
        let zero_err = fetch_depot_manifest_verified(&cdn_zero, 4200, 9001, 7001, 0)
            .await
            .unwrap_err();
        assert_eq!(zero_err.classify(), depot::ErrorClass::ManifestRequestCodeDenied);
        assert_eq!(unused_hits.load(Ordering::SeqCst), 0);

        // 3. HTTP 407 Proxy Authentication Required fails fast on attempt 1 without retrying.
        let (auth_host, auth_hits) = spawn_mock_workshop_cdn(|_, _| (407, vec![])).await;
        let cdn_407 = depot::Cdn::new(vec![depot::Server::simple(auth_host, false, 0.0)])
            .with_proxy(depot::ProxyConfig::Direct);
        let err_407 = fetch_depot_manifest_verified(&cdn_407, 4200, 9001, 7001, 555_123)
            .await
            .unwrap_err();
        assert_eq!(err_407.classify(), depot::ErrorClass::ProxyAuthRequired);
        assert_eq!(err_407.http_status(), Some(407));
        assert_eq!(auth_hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn s4_3_l11_08_legacy_body_drop_evicts_failed_pool_before_verified_atomic_resume() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Private loopback fixture only. Production URL validation remains HTTPS-only.
        static POOL: std::sync::OnceLock<LegacyHttpPool> = std::sync::OnceLock::new();
        let pool = POOL.get_or_init(LegacyHttpPool::new);
        let (old_generation, _, _) = pool.client_for_proxy(net::connection::ProxyResolution::Direct);
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("item.bin");
        std::fs::write(&item, b"previous item").unwrap();
        let before_publish = item.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    assert!(headers.len() < 4096);
                    headers.push(socket.read_u8().await.unwrap());
                }
                let headers = String::from_utf8_lossy(&headers).to_ascii_lowercase();
                assert_eq!(std::fs::read(&before_publish).unwrap(), b"previous item");
                if attempt == 0 {
                    assert!(!headers.contains("\r\nrange:"));
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nETag: \"v2\"\r\nConnection: close\r\n\r\nnew").await.unwrap();
                } else {
                    assert!(headers.contains("\r\nrange: bytes=3-\r\n"));
                    assert!(headers.contains("\r\nif-range: \"v2\"\r\n"));
                    socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nContent-Range: bytes 3-10/11\r\nETag: \"v2\"\r\nConnection: close\r\n\r\n-payload").await.unwrap();
                }
                socket.shutdown().await.unwrap();
            }
        });

        let fixture_client = reqwest::Client::builder().no_proxy().build().unwrap();
        let body = tokio::time::timeout(Duration::from_secs(5), fetch_legacy_with_resume(Some(11), true, |req| {
            let client = fixture_client.clone();
            async move {
                let (generation, _, _) = pool.client_for_proxy(net::connection::ProxyResolution::Direct);
                let mut request = client.get(format!("http://{addr}/item"));
                if let Some(offset) = req.range_start {
                    assert_eq!(generation, old_generation + 1);
                    assert!(!pool.reset_if_gen(old_generation), "a stale callback must leave the fresh pool intact");
                    request = request.header(reqwest::header::RANGE, format!("bytes={offset}-"));
                    request = request.header(reqwest::header::IF_RANGE, req.if_range.unwrap());
                }
                let response = request.send().await.unwrap();
                Ok(LegacyResponse {
                    status: response.status().as_u16(),
                    content_length: response.content_length(),
                    content_range: response.headers().get(reqwest::header::CONTENT_RANGE).map(|h| h.to_str().unwrap().to_string()),
                    etag: response.headers().get(reqwest::header::ETAG).map(|h| h.to_str().unwrap().to_string()),
                    body: LegacyBody::Http { response, pool, generation },
                })
            }
        })).await.unwrap().unwrap();
        server.await.unwrap();
        assert_eq!(body, b"new-payload");
        assert_eq!(std::fs::read(&item).unwrap(), b"previous item");
        let sha = Sha1::digest(&body);
        assert_eq!(publish_legacy_item_bytes(dir.path(), "item.bin", &body, &sha).unwrap(), 11);
        assert_eq!(std::fs::read(&item).unwrap(), b"new-payload");
    }

    #[tokio::test]
    async fn w94_s4_3_proxy_disconnect_502_evicts_pool_and_recovers_manifest_and_legacy_pool() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // 1. Real loopback HTTP proxy: attempt 0 returns HTTP 502 (stale proxy gateway fault);
        //    attempt 1 serves valid zipped manifest over the proxied CDN request.
        let manifest = synthetic_depot_manifest(4200, 8002, "proxied.pak", &[b"PROXIED_PAYLOAD"]);
        let manifest_zip = zip_manifest_for_cdn(&manifest);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = proxy_hits.clone();
        let zip_srv = manifest_zip.clone();
        let proxy_task = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap_or(Err(std::io::Error::other("timeout"))) else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = match sock.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => continue,
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    req.contains("/depot/4200/manifest/8002/5/998877"),
                    "expected proxied manifest request, got: {req}"
                );
                let hit = hits_srv.fetch_add(1, Ordering::SeqCst);
                if hit == 0 {
                    let _ = sock
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                } else {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        zip_srv.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&zip_srv).await;
                    break;
                }
            }
        });

        let cdn = depot::Cdn::new(vec![depot::Server::simple("cdn.workshop.invalid", false, 0.0)])
            .with_proxy(depot::ProxyConfig::Url(proxy_addr.to_string()));
        assert!(cdn.uses_proxy());

        let recovered = fetch_depot_manifest_verified(&cdn, 4200, 9002, 8002, 998877)
            .await
            .expect("proxy 502 must evict pool and recover on retry");
        let _ = proxy_task.await;
        assert_eq!((recovered.depot, recovered.gid), (4200, 8002));
        assert_eq!(recovered.files[0].name, "proxied.pak");
        assert!(proxy_hits.load(Ordering::SeqCst) >= 2);

        // 2. LegacyHttpPool generation tracking & proxy normalization.
        assert_eq!(normalize_proxy_url(" 127.0.0.1:7897 "), "http://127.0.0.1:7897");
        assert_eq!(normalize_proxy_url("http://127.0.0.1:7897"), "http://127.0.0.1:7897");

        let pool = LegacyHttpPool::new();
        let (g1, p1, _) = pool.client_for_proxy(net::connection::ProxyResolution::Url("127.0.0.1:7897".into()));
        let (g1_same, _, _) = pool.client_for_proxy(net::connection::ProxyResolution::Url("127.0.0.1:7897".into()));
        assert_eq!(g1, g1_same);
        assert_eq!(p1, net::connection::ProxyResolution::Url("127.0.0.1:7897".into()));

        // Resetting the active generation evicts stale sockets; stale generation reset is ignored.
        assert!(pool.reset_if_gen(g1));
        assert!(!pool.reset_if_gen(g1));
        let (g2, _, _) = pool.client_for_proxy(net::connection::ProxyResolution::Url("127.0.0.1:7897".into()));
        assert_eq!(g2, g1 + 1);

        // Switching proxy resolution cleanly advances generation.
        let (g3, p3, _) = pool.client_for_proxy(net::connection::ProxyResolution::Direct);
        assert_eq!(g3, g2 + 1);
        assert_eq!(p3, net::connection::ProxyResolution::Direct);
    }

    #[tokio::test]
    async fn w94_s4_3_atomic_update_manifest_cache_removes_obsolete_files_and_survives_interrupted_resume() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().canonicalize().unwrap();
        let app: AppId = 4200;
        let item = 7001;
        let owned = workshop_record_path(&library, app).unwrap();
        let ws = owned.parent().unwrap().join("workshop");
        let dir = ws.join(format!("content/{app}/{item}"));
        std::fs::create_dir_all(&dir).unwrap();

        let make_multi_file_manifest = |gid: u64, files: &[(&str, &[u8])]| -> depot::Manifest {
            let mut entries = Vec::new();
            let mut total = 0u64;
            for &(name, data) in files {
                let sha = Sha1::digest(data).to_vec();
                let len = data.len() as u64;
                total += len;
                entries.push(depot::manifest::FileEntry {
                    name: name.into(),
                    size: len,
                    sha: sha.clone(),
                    chunks: vec![depot::manifest::Chunk {
                        sha,
                        offset: 0,
                        size: data.len() as u32,
                        compressed: data.len() as u32,
                    }],
                    directory: false,
                    executable: false,
                    link: None,
                });
            }
            depot::Manifest {
                depot: app,
                gid,
                encrypted_names: false,
                files: entries,
                original_size: total,
                compressed_size: total,
            }
        };

        // Phase 1: Install v1 (old_only.pak + shared.pak) via staged `.sirpart` and persist verified v1 manifest atomically.
        let v1_old = b"V1_OBSOLETE_MOD_FILE";
        let v1_shared = b"V1_SHARED_DATA";
        let m_v1 = make_multi_file_manifest(1001, &[("old_only.pak", v1_old), ("shared.pak", v1_shared)]);
        std::fs::write(dir.join("old_only.pak.sirpart"), v1_old).unwrap();
        std::fs::write(dir.join("shared.pak.sirpart"), v1_shared).unwrap();
        std::fs::write(dir.join("user_config.ini"), b"keep_user_settings=1").unwrap();

        let size_v1 = install_depot_manifest_atomic(
            Arc::new(depot::Cdn::new(vec![])),
            app,
            item,
            1001,
            None,
            Some(&ws),
            m_v1,
            vec![0u8; 32],
            &dir,
            4,
            0,
        )
        .await
        .unwrap();
        assert_eq!(size_v1, (v1_old.len() + v1_shared.len()) as u64);
        assert_eq!(std::fs::read(dir.join("old_only.pak")).unwrap(), v1_old);
        assert_eq!(std::fs::read(dir.join("shared.pak")).unwrap(), v1_shared);

        let v1_cache = workshop_manifest_cache_path(&ws, app, item, 1001).unwrap();
        let cached_v1 = depot::Manifest::read_verified(&v1_cache, app, 1001).unwrap();
        assert_eq!(cached_v1.files.len(), 2);

        // Phase 2: Interrupted v2 update (shared.pak updated + new_v2.pak added, old_only.pak dropped).
        // Only shared.pak.sirpart is verified; new_v2.pak.sirpart is missing -> fails with 0-server offline CDN.
        // Atomic barrier must leave v1 files, v1 cached manifest, and user_config.ini completely intact!
        let v2_shared = b"V2_SHARED_DATA_UPDATED";
        let v2_new = b"V2_NEW_CONTENT_FILE";
        let m_v2 = make_multi_file_manifest(1002, &[("shared.pak", v2_shared), ("new_v2.pak", v2_new)]);
        std::fs::write(dir.join("shared.pak.sirpart"), v2_shared).unwrap();

        let cut_err = install_depot_manifest_atomic(
            Arc::new(depot::Cdn::new(vec![])),
            app,
            item,
            1002,
            Some(1001),
            Some(&ws),
            m_v2.clone(),
            vec![0u8; 32],
            &dir,
            4,
            0,
        )
        .await
        .unwrap_err();
        assert!(!cut_err.is_empty());
        assert_eq!(std::fs::read(dir.join("old_only.pak")).unwrap(), v1_old);
        assert_eq!(std::fs::read(dir.join("shared.pak")).unwrap(), v1_shared);
        assert!(!dir.join("new_v2.pak").exists());
        assert!(dir.join("shared.pak.sirpart").is_file(), "staged .sirpart preserved for resume");
        assert!(depot::Manifest::read_verified(&v1_cache, app, 1001).is_ok());

        // Phase 3: Complete v2 stage and resume -> commits v2 atomically, removes obsolete old_only.pak,
        // preserves user_config.ini, atomically caches v2 manifest, and removes superseded v1 manifest cache!
        std::fs::write(dir.join("new_v2.pak.sirpart"), v2_new).unwrap();
        let size_v2 = install_depot_manifest_atomic(
            Arc::new(depot::Cdn::new(vec![])),
            app,
            item,
            1002,
            Some(1001),
            Some(&ws),
            m_v2,
            vec![0u8; 32],
            &dir,
            4,
            0,
        )
        .await
        .unwrap();
        assert_eq!(size_v2, (v2_shared.len() + v2_new.len()) as u64);
        assert_eq!(std::fs::read(dir.join("shared.pak")).unwrap(), v2_shared);
        assert_eq!(std::fs::read(dir.join("new_v2.pak")).unwrap(), v2_new);
        assert!(!dir.join("old_only.pak").exists(), "obsolete v1 file must be removed after atomic v2 commit");
        assert_eq!(std::fs::read(dir.join("user_config.ini")).unwrap(), b"keep_user_settings=1");
        assert!(!has_incomplete_sirpart(&dir));

        let v2_cache = workshop_manifest_cache_path(&ws, app, item, 1002).unwrap();
        let cached_v2 = depot::Manifest::read_verified(&v2_cache, app, 1002).unwrap();
        assert_eq!(cached_v2.files.len(), 2);
        assert!(!v1_cache.exists(), "superseded v1 manifest cache must be removed after v2 commit");
    }
}
