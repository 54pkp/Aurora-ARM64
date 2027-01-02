//! Library collections kept in step with Steam.
//!
//! Steam stores them in the CloudConfigStore, namespace 1, one entry per
//! collection: key `user-collections.<id>`, value JSON
//! `{"id":…,"name":…,"added":[app ids],"removed":[…]}`. Favorites and
//! Hidden are the entries `favorite` and `hidden`; collections the player
//! made are `uc-<random>`. Dynamic collections (a `filterSpec` instead of a
//! list) are only read, never written.
//!
//! The library keeps the state it last agreed on with Steam (the "base").
//! At sign-in it merges base, this PC and Steam three ways, so changes made
//! on either side can be reconciled. The upload path is intentionally
//! limited to pre-existing Favorites/Hidden. Neither refreshing a remote
//! version nor receiving a transport reply proves a custom compare-and-swap
//! or conflict contract. Local rule definitions have their own storage.

use model::AppId;
use net::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The Steam namespace that holds library collections.
const NAMESPACE: u32 = 1;

/// One collection's contents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub games: BTreeSet<AppId>,
}

/// Collections by Steam id ("favorite", "hidden", "uc-…").
pub type Collections = BTreeMap<String, Entry>;

/// Queue provenance belongs to a transport, not to the response arrival time.
pub(crate) fn queue_stamp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .unwrap_or(u64::MAX)
}

pub(crate) fn admits_queued(since: u64, issued: u64) -> bool {
    since < issued && issued != u64::MAX
}

/// Held only through admission or enqueue, never across an RPC. A write
/// retires reads already issued; a later read waits for that write's receipt
/// before taking its snapshot. Replacing the transport retires the whole book.
#[derive(Default)]
pub(crate) struct ReceiptOrder {
    next: u64,
    read: Option<u64>,
    write: Option<(u64, tokio::sync::watch::Sender<()>)>,
    floor: Option<u64>,
    seen_read_version: Option<u64>,
    retired: bool,
}

impl ReceiptOrder {
    fn next_id(&mut self) -> Option<u64> {
        if self.retired { return None; }
        self.next = self.next.checked_add(1)?;
        Some(self.next)
    }

    pub(crate) fn begin_read(&mut self) -> Option<(u64, Option<tokio::sync::watch::Receiver<()>>)> {
        let id = self.next_id()?;
        self.read = Some(id);
        Some((id, self.write.as_ref().map(|(_, done)| done.subscribe())))
    }

    pub(crate) fn may_read(&self, id: u64) -> bool {
        !self.retired && self.read == Some(id) && self.write.is_none()
    }

    /// 'None' is a fresh RPC error, not an unversioned successful snapshot.
    /// Without a version, preserve initial legacy reads but never replace
    /// already versioned evidence. A repeated accepted revision is not a
    /// new snapshot; an upload's revision can first be viewed by a new load.
    pub(crate) fn finish_read(&mut self, id: u64, mark: Option<Option<u64>>) -> bool {
        if !self.may_read(id) { return false; }
        self.read = None;
        if let Some(version) = mark {
            let version = version.filter(|n| *n != 0);
            if self.floor.is_some_and(|floor| version.is_none_or(|n| n < floor))
                || version.is_some_and(|n| self.seen_read_version == Some(n))
            {
                return false;
            }
            if let Some(n) = version {
                self.floor = Some(n);
                self.seen_read_version = Some(n);
            }
        }
        true
    }

    pub(crate) fn begin_write(&mut self) -> Option<u64> {
        if self.write.is_some() { return None; }
        let id = self.next_id()?;
        self.read = None;
        self.write = Some((id, tokio::sync::watch::channel(()).0));
        Some(id)
    }

    pub(crate) fn finish_write(&mut self, id: u64, version: Option<u64>, publish: impl FnOnce()) {
        if self.retired || self.write.as_ref().map(|(pending, _)| *pending) != Some(id) { return; }
        if let Some(n) = version.filter(|n| *n != 0) {
            self.floor = Some(self.floor.map_or(n, |floor| floor.max(n)));
        }
        // The UI must see its exact save result before a waiting reload can
        // publish. Dropping the sender releases just this write's waiters.
        publish();
        self.write = None;
    }

    pub(crate) fn retire(&mut self) {
        self.retired = true;
        self.read = None;
        self.write = None;
    }
}

/// An empty legacy response has no namespace version. A foreign or ambiguous
/// namespace is not a snapshot of these collections.
pub(crate) fn snapshot_namespace(response: &proto::webui::CCloudConfigStoreDownloadResponse)
    -> Result<Option<&proto::webui::CCloudConfigStoreNamespaceData>, String>
{
    let mut rows = response.data.iter().filter(|row| row.enamespace == Some(NAMESPACE));
    let row = rows.next();
    if rows.next().is_some() { return Err("Ambiguous collection namespace".into()); }
    if row.is_none() && !response.data.is_empty() { return Err("Missing collection namespace".into()); }
    Ok(row)
}

fn upload_version(response: &proto::webui::CCloudConfigStoreUploadResponse) -> Option<u64> {
    let mut rows = response.versions.iter().filter(|row| row.enamespace == Some(NAMESPACE));
    let row = rows.next()?;
    if rows.next().is_some() { return None; }
    row.version.filter(|n| *n != 0)
}

/// A new id for a collection made here, in Steam's own form.
pub fn new_id() -> String {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    // splitmix64 over the time and a counter: unique enough for ids that
    // only have to differ within one account.
    let mut x = nanos ^ COUNTER.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (std::process::id() as u64) << 32;
    let mut id = String::from("uc-");
    for _ in 0..12 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        id.push(ALPHABET[(z % ALPHABET.len() as u64) as usize] as char);
    }
    id
}

/// Three-way merge of collections: `base` is what this PC and Steam last
/// agreed on. Games added or removed on either side since then are kept;
/// a collection deleted on one side and untouched on the other goes; one
/// new on both sides (no base) gets the games of both.
pub fn merge(base: &Collections, local: &Collections, remote: &Collections) -> Collections {
    let ids: BTreeSet<&String> = base.keys().chain(local.keys()).chain(remote.keys()).collect();
    let mut out = Collections::new();
    for id in ids {
        let (b, l, r) = (base.get(id), local.get(id), remote.get(id));
        let merged = match (b, l, r) {
            (_, None, None) => None,
            // New on one side.
            (None, Some(x), None) | (None, None, Some(x)) => Some(x.clone()),
            // Deleted on one side: gone, unless the other side changed it.
            (Some(b), Some(x), None) | (Some(b), None, Some(x)) => (x != b).then(|| x.clone()),
            (None, Some(l), Some(r)) => Some(Entry {
                name: if l.name.trim().is_empty() { r.name.clone() } else { l.name.clone() },
                games: l.games.union(&r.games).copied().collect(),
            }),
            (Some(b), Some(l), Some(r)) => {
                let mut games: BTreeSet<AppId> = b.games.clone();
                for side in [l, r] {
                    games.extend(side.games.difference(&b.games));
                }
                for side in [l, r] {
                    for gone in b.games.difference(&side.games) {
                        games.remove(gone);
                    }
                }
                let name = if l.name != b.name { l.name.clone() } else { r.name.clone() };
                Some(Entry { name, games })
            }
        };
        if let Some(m) = merged {
            out.insert(id.clone(), m);
        }
    }
    tracing::debug!(
        base_groups = base.len(),
        local_groups = local.len(),
        remote_groups = remote.len(),
        merged_groups = out.len(),
        "collections: completed 3-way merge"
    );
    out
}

/// What to send so Steam matches `local`: (changed or new, deleted ids).
pub fn diff(base: &Collections, local: &Collections) -> (Vec<(String, Entry)>, Vec<String>) {
    let save = local.iter().filter(|(id, e)| base.get(*id) != Some(e)).map(|(id, e)| (id.clone(), e.clone())).collect();
    // Favorites and Hidden always exist in Steam; never delete them.
    let delete = base.keys().filter(|id| !local.contains_key(*id) && !matches!(id.as_str(), "favorite" | "hidden")).cloned().collect();
    (save, delete)
}

/// W185 safety gate. The current upload accepts snapshots, not atomic member
/// operations. Custom Steam collections (including unknown/dynamic keys) must
/// stay read-only until the server's stale-version behavior is verified.
/// Favorites and Hidden are separate, pre-existing system features.
fn writable_system_key(id: &str) -> bool { matches!(id, "favorite" | "hidden") }

/// Keep held changes out of the send/ack/retry cycle. Do not advance the base
/// for held keys, and do not let one held collection block an unrelated favorite.
pub fn safe_cloud_diff(base: &Collections, local: &Collections) -> (Vec<(String, Entry)>, Vec<String>, bool) {
    let (mut save, delete) = diff(base, local);
    let total_save = save.len();
    let held_saves = save.iter().filter(|(id, _)| !writable_system_key(id)).count();
    let held_deletes = delete.len();
    let held = held_deletes > 0 || held_saves > 0;
    save.retain(|(id, _)| writable_system_key(id));
    if held {
        tracing::debug!(
            writable_saves = save.len(),
            total_save,
            held_saves,
            held_deletes,
            "collections: held non-system Steam collection mutations"
        );
    }
    // The two writable system rows can be updated, but never deleted.
    (save, Vec::new(), held)
}

/// Authoritative transport boundary, including stale or directly queued commands.
/// Reject a mixed unsafe command atomically; the normal planner splits it first.
fn guard_cloud_upload(save: &[(String, Entry)], delete: &[String]) -> Result<(), String> {
    let blocked_saves = save.iter().filter(|(id, _)| !writable_system_key(id)).count();
    if !delete.is_empty() || blocked_saves > 0 {
        tracing::warn!(
            save_count = save.len(),
            blocked_saves,
            delete_count = delete.len(),
            "collections: rejected non-system Steam cloud collection write"
        );
        Err("Steam user collections are read-only to protect changes made on other devices.".into())
    } else {
        Ok(())
    }
}

/// The JSON Steam stores for a collection, keeping any fields Steam put in
/// the old value that we don't know about.
pub fn value(old: Option<&str>, id: &str, e: &Entry) -> String {
    let mut map: Map<String, Value> = old.and_then(|o| serde_json::from_str::<Value>(o).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default();
    map.insert("id".into(), Value::from(id));
    // Favorites and Hidden have Steam's own names; keep them.
    if !e.name.is_empty() || !map.contains_key("name") {
        map.insert("name".into(), Value::from(e.name.clone()));
    }
    map.insert("added".into(), Value::from(e.games.iter().copied().collect::<Vec<AppId>>()));
    map.insert("removed".into(), Value::Array(Vec::new()));
    map.remove("filterSpec");
    Value::Object(map).to_string()
}

fn dynamic_value(value: &str) -> bool {
    serde_json::from_str::<Value>(value).is_ok_and(|v| v.get("filterSpec").is_some())
}

/// Upload allowed system rows only. Verify every key before the first RPC.
pub async fn save(conn: &Connection, save: &[(String, Entry)], delete: &[String]) -> Result<(), String> {
    save_receipt(conn, save, delete).await.map(|_| ())
}

pub(crate) async fn save_receipt(conn: &Connection, save: &[(String, Entry)], delete: &[String])
    -> Result<Option<u64>, String>
{
    use proto::webui::*;
    guard_cloud_upload(save, delete)?;
    if save.is_empty() && delete.is_empty() { return Ok(None); }
    let current: CCloudConfigStoreDownloadResponse = conn
        .call("CloudConfigStore.Download#1", &CCloudConfigStoreDownloadRequest { versions: vec![CCloudConfigStoreNamespaceVersion { enamespace: Some(NAMESPACE), version: Some(0) }] })
        .await
        .map_err(|e| e.to_string())?;
    let data = current.data.iter().find(|d| d.enamespace() == NAMESPACE);
    let known: BTreeMap<&str, &CCloudConfigStoreEntry> = data.map(|d| d.entries.iter().map(|e| (e.key(), e)).collect()).unwrap_or_default();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0);
    let mut entries = Vec::new();
    for (id, e) in save {
        let key = format!("user-collections.{id}");
        let old = known.get(key.as_str());
        if old.is_some_and(|row| !row.is_deleted() && dynamic_value(row.value())) {
            tracing::warn!(collection_id = %id, "collections: refusing to overwrite dynamic Steam collection");
            return Err("Steam collection became dynamic; refusing to replace its filter.".to_owned());
        }
        entries.push(CCloudConfigStoreEntry {
            value: Some(value(old.filter(|o| !o.is_deleted()).map(|o| o.value()), id, e)),
            key: Some(key),
            is_deleted: Some(false),
            timestamp: Some(now),
            version: old.and_then(|o| o.version),
        });
    }
    let uploaded = entries.len();
    let req = CCloudConfigStoreUploadRequest { data: vec![CCloudConfigStoreNamespaceData { enamespace: Some(NAMESPACE), version: data.and_then(|d| d.version), entries, horizon: None }] };
    let receipt: CCloudConfigStoreUploadResponse =
        conn.call("CloudConfigStore.Upload#1", &req).await.map_err(|e| e.to_string())?;
    tracing::debug!(uploaded, "collections: uploaded Steam system collections");
    Ok(upload_version(&receipt))
}

/// Invisible BiDi / zero-width / BOM format characters that must never forge
/// distinct category names or mask an empty category label.
fn is_invisible_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
    )
}

/// Canonical, case-folded, whitespace-collapsed category identity that strips
/// invisible format characters and treats control characters as separators.
/// Empty, whitespace-only, and invisible-only labels normalize to `""`.
pub fn canonical_category_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|&c| !is_invisible_format_char(c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Kind of a heterogeneous library category / collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CategoryKind {
    Favorites,
    Hidden,
    StaticSteam,
    DynamicSteam,
    LocalShelf,
    Platform,
    Tag,
}

impl CategoryKind {
    pub const fn is_hidden(self) -> bool {
        matches!(self, Self::Hidden)
    }

    pub const fn is_dynamic(self) -> bool {
        matches!(self, Self::DynamicSteam)
    }

    pub const fn is_static(self) -> bool {
        matches!(self, Self::Favorites | Self::StaticSteam | Self::LocalShelf)
    }

    pub const fn is_system(self) -> bool {
        matches!(self, Self::Favorites | Self::Hidden)
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::Favorites => "favorites",
            Self::Hidden => "hidden",
            Self::StaticSteam => "static_steam",
            Self::DynamicSteam => "dynamic_steam",
            Self::LocalShelf => "local_shelf",
            Self::Platform => "platform",
            Self::Tag => "tag",
        }
    }
}

/// One normalized category/collection membership group for heterogeneous
/// P08.02 filtering and duplicate/hidden counting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryGroup {
    pub id: String,
    pub name: String,
    pub kind: CategoryKind,
    pub games: BTreeSet<AppId>,
}

impl CategoryGroup {
    /// Construct a deduplicated category group, discarding invalid `0` AppIds.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        kind: CategoryKind,
        games: impl IntoIterator<Item = AppId>,
    ) -> Self {
        let id = id.into();
        let name = name.into();
        let mut set = BTreeSet::new();
        let mut invalid_zero = 0usize;
        let mut duplicates = 0usize;
        for app in games {
            if app == 0 {
                invalid_zero += 1;
            } else if !set.insert(app) {
                duplicates += 1;
            }
        }
        if invalid_zero > 0 || duplicates > 0 {
            tracing::debug!(
                group_id = %id,
                kind = kind.code(),
                unique_games = set.len(),
                duplicates_dropped = duplicates,
                invalid_zero_dropped = invalid_zero,
                "collections: normalized category group membership"
            );
        }
        Self { id, name, kind, games: set }
    }

    /// Wrap a Steam cloud `Entry`, classifying system/static/dynamic kind.
    pub fn from_steam(id: &str, entry: &Entry, dynamic: bool) -> Self {
        let kind = match id {
            "favorite" => CategoryKind::Favorites,
            "hidden" => CategoryKind::Hidden,
            _ if dynamic => CategoryKind::DynamicSteam,
            _ => CategoryKind::StaticSteam,
        };
        Self::new(id, entry.name.clone(), kind, entry.games.iter().copied())
    }

    /// Wrap a parsed `model::SteamCollection`.
    pub fn from_steam_collection(col: &model::SteamCollection) -> Self {
        let kind = match col.id.as_str() {
            "favorite" => CategoryKind::Favorites,
            "hidden" => CategoryKind::Hidden,
            _ if col.dynamic => CategoryKind::DynamicSteam,
            _ => CategoryKind::StaticSteam,
        };
        Self::new(col.id.clone(), col.name.clone(), kind, col.games.iter().copied())
    }

    /// Wrap an Aurora local shelf group.
    pub fn from_local_shelf(shelf_id: u64, entry: &Entry) -> Self {
        Self::new(
            format!("local:{shelf_id}"),
            entry.name.clone(),
            CategoryKind::LocalShelf,
            entry.games.iter().copied(),
        )
    }

    pub fn canonical_name(&self) -> String {
        canonical_category_name(&self.name)
    }

    fn effective_hidden(&self) -> bool {
        self.kind.is_hidden() || self.id == "hidden"
    }

    fn effective_favorites(&self) -> bool {
        matches!(self.kind, CategoryKind::Favorites) || self.id == "favorite"
    }
}

/// How hidden apps participate in heterogeneous category filtering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HiddenPolicy {
    /// Default library view: hidden apps are excluded even if they also belong
    /// to favorites, custom, dynamic, local, platform, or tag categories.
    #[default]
    ExcludeHidden,
    /// Allow hidden apps to match alongside visible apps.
    IncludeHidden,
    /// Restrict results strictly to hidden apps.
    OnlyHidden,
}

/// Composable heterogeneous filter predicate over `CategoryGroup`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CategoryPredicate {
    Kind(CategoryKind),
    GroupId(String),
    GroupName(String),
    Platform(String),
    Tag(String),
    StaticOnly,
    DynamicOnly,
    AnyOf(Vec<CategoryPredicate>),
    AllOf(Vec<CategoryPredicate>),
    Not(Box<CategoryPredicate>),
}

/// Heterogeneous library filter combining hidden-app visibility policy with
/// zero or more AND-ed category predicates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CategoryFilter {
    pub hidden: HiddenPolicy,
    pub predicates: Vec<CategoryPredicate>,
}

const MAX_FILTER_DEPTH: usize = 16;

fn normalized_universe(catalog: Option<&[AppId]>, groups: &[CategoryGroup]) -> (BTreeSet<AppId>, usize, BTreeSet<AppId>) {
    let mut dropped = 0usize;
    let mut out_of_catalog = BTreeSet::new();
    let universe = match catalog {
        Some(items) => {
            let mut set = BTreeSet::new();
            for &id in items {
                if id == 0 || !set.insert(id) {
                    dropped += 1;
                }
            }
            for g in groups {
                for &id in &g.games {
                    if id != 0 && !set.contains(&id) {
                        out_of_catalog.insert(id);
                    }
                }
            }
            set
        }
        None => {
            let mut set = BTreeSet::new();
            for g in groups {
                for &id in &g.games {
                    if id != 0 {
                        set.insert(id);
                    }
                }
            }
            set
        }
    };
    (universe, dropped, out_of_catalog)
}

fn collect_hidden_apps(universe: &BTreeSet<AppId>, groups: &[CategoryGroup]) -> BTreeSet<AppId> {
    let mut hidden = BTreeSet::new();
    for g in groups {
        if g.effective_hidden() {
            for &id in &g.games {
                if universe.contains(&id) {
                    hidden.insert(id);
                }
            }
        }
    }
    hidden
}

fn eval_predicate(
    pred: &CategoryPredicate,
    candidates: &BTreeSet<AppId>,
    groups: &[CategoryGroup],
    depth: usize,
) -> BTreeSet<AppId> {
    if depth >= MAX_FILTER_DEPTH {
        tracing::warn!(
            max_depth = MAX_FILTER_DEPTH,
            "collections: category filter nesting depth exceeded; failing closed"
        );
        return BTreeSet::new();
    }
    match pred {
        CategoryPredicate::Kind(kind) => groups
            .iter()
            .filter(|g| g.kind == *kind || (*kind == CategoryKind::Hidden && g.effective_hidden()) || (*kind == CategoryKind::Favorites && g.effective_favorites()))
            .flat_map(|g| g.games.iter().copied())
            .filter(|id| candidates.contains(id))
            .collect(),
        CategoryPredicate::GroupId(target_id) => {
            if target_id.is_empty() {
                tracing::debug!(reason = "empty_group_id", "collections: empty GroupId predicate matched nothing");
                return BTreeSet::new();
            }
            groups
                .iter()
                .filter(|g| g.id == *target_id)
                .flat_map(|g| g.games.iter().copied())
                .filter(|id| candidates.contains(id))
                .collect()
        }
        CategoryPredicate::GroupName(raw) => {
            let wanted = canonical_category_name(raw);
            if wanted.is_empty() {
                tracing::debug!(reason = "empty_group_name", "collections: empty GroupName predicate matched nothing");
                return BTreeSet::new();
            }
            groups
                .iter()
                .filter(|g| g.canonical_name() == wanted)
                .flat_map(|g| g.games.iter().copied())
                .filter(|id| candidates.contains(id))
                .collect()
        }
        CategoryPredicate::Platform(raw) => {
            let wanted = canonical_category_name(raw);
            if wanted.is_empty() {
                tracing::debug!(reason = "empty_platform_name", "collections: empty Platform predicate matched nothing");
                return BTreeSet::new();
            }
            groups
                .iter()
                .filter(|g| g.kind == CategoryKind::Platform && g.canonical_name() == wanted)
                .flat_map(|g| g.games.iter().copied())
                .filter(|id| candidates.contains(id))
                .collect()
        }
        CategoryPredicate::Tag(raw) => {
            let wanted = canonical_category_name(raw);
            if wanted.is_empty() {
                tracing::debug!(reason = "empty_tag_name", "collections: empty Tag predicate matched nothing");
                return BTreeSet::new();
            }
            groups
                .iter()
                .filter(|g| g.kind == CategoryKind::Tag && g.canonical_name() == wanted)
                .flat_map(|g| g.games.iter().copied())
                .filter(|id| candidates.contains(id))
                .collect()
        }
        CategoryPredicate::StaticOnly => groups
            .iter()
            .filter(|g| g.kind.is_static() && !g.effective_hidden())
            .flat_map(|g| g.games.iter().copied())
            .filter(|id| candidates.contains(id))
            .collect(),
        CategoryPredicate::DynamicOnly => groups
            .iter()
            .filter(|g| g.kind.is_dynamic() && !g.effective_hidden())
            .flat_map(|g| g.games.iter().copied())
            .filter(|id| candidates.contains(id))
            .collect(),
        CategoryPredicate::AnyOf(parts) => {
            let mut acc = BTreeSet::new();
            for part in parts {
                acc.extend(eval_predicate(part, candidates, groups, depth + 1));
            }
            acc
        }
        CategoryPredicate::AllOf(parts) => {
            let mut acc = candidates.clone();
            for part in parts {
                acc = eval_predicate(part, &acc, groups, depth + 1);
                if acc.is_empty() {
                    break;
                }
            }
            acc
        }
        CategoryPredicate::Not(inner) => {
            let excluded = eval_predicate(inner, candidates, groups, depth + 1);
            candidates.difference(&excluded).copied().collect()
        }
    }
}

/// Filter library apps across heterogeneous categories (`Favorites`, `Hidden`,
/// `StaticSteam`, `DynamicSteam`, `LocalShelf`, `Platform`, `Tag`).
///
/// `HiddenPolicy` is applied before predicate evaluation so hidden apps never
/// leak through `ExcludeHidden` (including under `Not(...)` predicates).
pub fn filter_category_apps(
    catalog: Option<&[AppId]>,
    groups: &[CategoryGroup],
    filter: &CategoryFilter,
) -> BTreeSet<AppId> {
    let (universe, dropped_catalog, out_of_catalog) = normalized_universe(catalog, groups);
    let hidden = collect_hidden_apps(&universe, groups);
    let mut current: BTreeSet<AppId> = match filter.hidden {
        HiddenPolicy::ExcludeHidden => universe.difference(&hidden).copied().collect(),
        HiddenPolicy::IncludeHidden => universe.clone(),
        HiddenPolicy::OnlyHidden => hidden.clone(),
    };
    for pred in &filter.predicates {
        current = eval_predicate(pred, &current, groups, 0);
        if current.is_empty() {
            break;
        }
    }
    tracing::debug!(
        universe = universe.len(),
        hidden = hidden.len(),
        matched = current.len(),
        predicate_count = filter.predicates.len(),
        catalog_dropped = dropped_catalog,
        out_of_catalog = out_of_catalog.len(),
        hidden_policy = ?filter.hidden,
        "collections: evaluated heterogeneous category filter"
    );
    current
}

/// Per-group membership counts with exact visible/hidden split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupCount {
    pub id: String,
    pub name: String,
    pub canonical_name: String,
    pub kind: CategoryKind,
    pub is_empty_name: bool,
    pub total_count: usize,
    pub visible_count: usize,
    pub hidden_count: usize,
    pub out_of_catalog_count: usize,
}

/// Deduplicated counts for overlapping / case-variant category names sharing
/// the same non-empty `canonical_category_name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedCategoryCount {
    pub canonical_name: String,
    pub display_name: String,
    pub source_group_ids: Vec<String>,
    pub kinds: BTreeSet<CategoryKind>,
    pub total_count: usize,
    pub visible_count: usize,
    pub hidden_count: usize,
    pub duplicate_overlap_count: usize,
}

/// Aggregate duplicate-free and hidden-aware counts across all heterogeneous
/// categories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CategorySummary {
    pub unique_total: usize,
    pub unique_visible: usize,
    pub unique_hidden: usize,
    pub unique_favorites: usize,
    pub visible_favorites: usize,
    pub unique_categorized_visible: usize,
    pub unique_uncategorized_visible: usize,
    pub hidden_also_in_other_groups: usize,
    pub out_of_catalog_apps: usize,
    pub catalog_duplicates_dropped: usize,
    pub per_group: Vec<GroupCount>,
    pub by_canonical_name: BTreeMap<String, MergedCategoryCount>,
    pub unnamed_group_ids: Vec<String>,
}

/// Compute exact duplicate-free and hidden-aware counts across heterogeneous
/// categories, isolating empty-named categories and deduplicating overlapping
/// or case-variant category names without double-counting or under-counting.
pub fn summarize_categories(catalog: Option<&[AppId]>, groups: &[CategoryGroup]) -> CategorySummary {
    let (universe, catalog_duplicates_dropped, out_of_catalog) = normalized_universe(catalog, groups);
    let hidden = collect_hidden_apps(&universe, groups);
    let mut favorites = BTreeSet::new();
    let mut categorized_visible = BTreeSet::new();
    let mut hidden_in_other = BTreeSet::new();
    let mut per_group = Vec::with_capacity(groups.len());
    let mut unnamed_group_ids = Vec::new();

    struct MergeAcc {
        display_name: String,
        source_group_ids: Vec<String>,
        kinds: BTreeSet<CategoryKind>,
        games: BTreeSet<AppId>,
        raw_member_sum: usize,
    }
    let mut merged: BTreeMap<String, MergeAcc> = BTreeMap::new();

    for g in groups {
        let canonical = g.canonical_name();
        let is_empty_name = canonical.is_empty();
        let is_hidden_group = g.effective_hidden();
        let is_fav_group = g.effective_favorites();

        let mut in_universe = BTreeSet::new();
        let mut group_out_of_catalog = 0usize;
        for &id in &g.games {
            if id == 0 {
                continue;
            }
            if universe.contains(&id) {
                in_universe.insert(id);
            } else {
                group_out_of_catalog += 1;
            }
        }

        let total_count = in_universe.len();
        let hidden_count = if is_hidden_group {
            total_count
        } else {
            in_universe.iter().filter(|id| hidden.contains(*id)).count()
        };
        let visible_count = total_count.saturating_sub(hidden_count);

        if is_fav_group {
            favorites.extend(in_universe.iter().copied());
        }
        if !is_hidden_group {
            for &id in &in_universe {
                if hidden.contains(&id) {
                    hidden_in_other.insert(id);
                } else {
                    categorized_visible.insert(id);
                }
            }
        }

        if !g.kind.is_system() && !is_hidden_group && !is_fav_group {
            if is_empty_name {
                unnamed_group_ids.push(g.id.clone());
            } else {
                let acc = merged.entry(canonical.clone()).or_insert_with(|| MergeAcc {
                    display_name: g.name.trim().to_owned(),
                    source_group_ids: Vec::new(),
                    kinds: BTreeSet::new(),
                    games: BTreeSet::new(),
                    raw_member_sum: 0,
                });
                acc.source_group_ids.push(g.id.clone());
                acc.kinds.insert(g.kind);
                acc.raw_member_sum = acc.raw_member_sum.saturating_add(total_count);
                acc.games.extend(in_universe.iter().copied());
            }
        }

        per_group.push(GroupCount {
            id: g.id.clone(),
            name: g.name.clone(),
            canonical_name: canonical,
            kind: g.kind,
            is_empty_name,
            total_count,
            visible_count,
            hidden_count,
            out_of_catalog_count: group_out_of_catalog,
        });
    }

    let mut canonical_collisions = 0usize;
    let by_canonical_name: BTreeMap<String, MergedCategoryCount> = merged
        .into_iter()
        .map(|(key, acc)| {
            if acc.source_group_ids.len() > 1 {
                canonical_collisions += 1;
            }
            let total_count = acc.games.len();
            let hidden_count = acc.games.iter().filter(|id| hidden.contains(*id)).count();
            let visible_count = total_count.saturating_sub(hidden_count);
            let duplicate_overlap_count = acc.raw_member_sum.saturating_sub(total_count);
            (
                key.clone(),
                MergedCategoryCount {
                    canonical_name: key,
                    display_name: acc.display_name,
                    source_group_ids: acc.source_group_ids,
                    kinds: acc.kinds,
                    total_count,
                    visible_count,
                    hidden_count,
                    duplicate_overlap_count,
                },
            )
        })
        .collect();

    let unique_total = universe.len();
    let unique_hidden = hidden.len();
    let unique_visible = unique_total.saturating_sub(unique_hidden);
    let unique_favorites = favorites.len();
    let visible_favorites = favorites.difference(&hidden).count();
    let unique_categorized_visible = categorized_visible.len();
    let unique_uncategorized_visible = unique_visible.saturating_sub(unique_categorized_visible);
    let hidden_also_in_other_groups = hidden_in_other.len();
    let out_of_catalog_apps = out_of_catalog.len();

    if !unnamed_group_ids.is_empty() || canonical_collisions > 0 || out_of_catalog_apps > 0 {
        tracing::warn!(
            unnamed_groups = unnamed_group_ids.len(),
            canonical_collisions,
            out_of_catalog_apps,
            hidden_also_in_other_groups,
            "collections: category summary resolved anomalies without double-counting"
        );
    } else {
        tracing::debug!(
            unique_total,
            unique_visible,
            unique_hidden,
            unique_favorites,
            visible_favorites,
            hidden_also_in_other_groups,
            groups = per_group.len(),
            "collections: computed category summary"
        );
    }

    CategorySummary {
        unique_total,
        unique_visible,
        unique_hidden,
        unique_favorites,
        visible_favorites,
        unique_categorized_visible,
        unique_uncategorized_visible,
        hidden_also_in_other_groups,
        out_of_catalog_apps,
        catalog_duplicates_dropped,
        per_group,
        by_canonical_name,
        unnamed_group_ids,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, games: &[AppId]) -> Entry {
        Entry { name: name.into(), games: games.iter().copied().collect() }
    }
    fn map(items: &[(&str, Entry)]) -> Collections {
        items.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    // Apply precisely the accepted save plan to an in-memory remote (no I/O).
    // A raw queued command is checked independently at the transport boundary.
    fn w185_simulate(base: &Collections, local: &Collections, remote: &mut Collections) -> bool {
        let (writes, deletes, held) = safe_cloud_diff(base, local);
        guard_cloud_upload(&writes, &deletes).unwrap();
        for (key, row) in writes { remote.insert(key, row); }
        for key in deletes { remote.remove(&key); }
        held
    }

    #[test]
    fn w185_remote_member_added_is_not_overwritten() {
        let base = map(&[("uc-a", e("Cloud", &[1]))]);
        let local = map(&[("uc-a", e("Cloud", &[1, 2]))]);
        let mut remote = map(&[("uc-a", e("Cloud", &[1, 9]))]);
        let raw = diff(&base, &local);
        assert!(guard_cloud_upload(&raw.0, &raw.1).is_err());
        assert!(w185_simulate(&base, &local, &mut remote));
        assert_eq!(remote["uc-a"].games, [1, 9].into_iter().collect());
    }

    #[test]
    fn w185_remote_member_removed_is_not_resurrected() {
        let base = map(&[("uc-a", e("Cloud", &[1, 2]))]);
        let local = map(&[("uc-a", e("Cloud", &[1, 2, 5]))]);
        let mut remote = map(&[("uc-a", e("Cloud", &[1]))]);
        assert!(w185_simulate(&base, &local, &mut remote));
        assert_eq!(remote["uc-a"].games, [1].into_iter().collect());
    }

    #[test]
    fn w185_concurrent_static_changes_stay_held_without_blocking_system_rows() {
        let base = map(&[("uc-a", e("Old", &[1, 2])), ("uc-gone", e("X", &[7])), ("favorite", e("", &[1]))]);
        let local = map(&[("uc-a", e("Local", &[2, 3])), ("favorite", e("", &[1, 5]))]);
        let mut remote = map(&[("uc-a", e("Remote", &[1, 8])), ("uc-gone", e("Renamed", &[7, 9])), ("favorite", e("", &[1]))]);
        assert!(w185_simulate(&base, &local, &mut remote));
        assert_eq!(remote["uc-a"], e("Remote", &[1, 8]));
        assert_eq!(remote["uc-gone"], e("Renamed", &[7, 9]));
        assert_eq!(remote["favorite"], e("", &[1, 5]));
        let raw = diff(&base, &local);
        assert!(guard_cloud_upload(&raw.0, &raw.1).is_err());
        assert!(guard_cloud_upload(&[], &["hidden".into()]).is_err());
    }

    #[test]
    fn w185_dynamic_and_unknown_cloud_keys_refuse_write_or_delete() {
        // A formerly static key might now have filterSpec remotely. The gate
        // rejects it before Download/Upload, so even an unobserved transition is safe.
        assert!(dynamic_value(r#"{"filterSpec":{"tag":1},"extra":"kept"}"#));
        for key in ["uc-switched", "unknown-future-format"] {
            assert!(guard_cloud_upload(&[(key.into(), e("X", &[2]))], &[]).is_err());
            assert!(guard_cloud_upload(&[], &[key.into()]).is_err());
        }
    }

    #[test]
    fn w181_dynamic_cloud_definition_is_protected() {
        assert!(dynamic_value(r#"{"filterSpec":{"tag":3},"added":[]}"#));
        assert!(dynamic_value(r#"{"filterSpec":{}}"#));
        assert!(dynamic_value(r#"{"filterSpec":null}"#)); // same presence test as the Steam parser
        assert!(!dynamic_value(r#"{"name":"A","added":[3]}"#));
    }

    #[test]
    fn merges_changes_from_both_sides() {
        let base = map(&[("favorite", e("", &[1, 2])), ("uc-a", e("A", &[10])), ("uc-gone-here", e("G", &[5])), ("uc-gone-there", e("T", &[6]))]);
        let local = map(&[("favorite", e("", &[1, 2, 3])), ("uc-a", e("A2", &[10])), ("uc-gone-there", e("T", &[6])), ("uc-new-here", e("N", &[7]))]);
        let remote = map(&[("favorite", e("", &[2, 4])), ("uc-a", e("A", &[10, 11])), ("uc-gone-here", e("G", &[5])), ("uc-new-there", e("M", &[8]))]);
        let m = merge(&base, &local, &remote);
        // 3 added here, 4 added there, 1 removed there.
        assert_eq!(m["favorite"], e("", &[2, 3, 4]));
        // Renamed here, game added there.
        assert_eq!(m["uc-a"], e("A2", &[10, 11]));
        assert!(!m.contains_key("uc-gone-here"));
        assert!(!m.contains_key("uc-gone-there"));
        assert_eq!(m["uc-new-here"], e("N", &[7]));
        assert_eq!(m["uc-new-there"], e("M", &[8]));
    }

    #[test]
    fn first_sync_unites_both_sides() {
        let local = map(&[("favorite", e("", &[1]))]);
        let remote = map(&[("favorite", e("Favorites", &[2]))]);
        assert_eq!(merge(&Collections::new(), &local, &remote)["favorite"], e("Favorites", &[1, 2]));
    }

    #[test]
    fn diff_finds_changes_and_deletes_but_keeps_favorites() {
        let base = map(&[("favorite", e("", &[1])), ("hidden", e("", &[])), ("uc-a", e("A", &[1])), ("uc-b", e("B", &[2]))]);
        let local = map(&[("favorite", e("", &[1, 2])), ("uc-a", e("A", &[1]))]);
        let (save, delete) = diff(&base, &local);
        assert_eq!(save, vec![("favorite".to_string(), e("", &[1, 2]))]);
        assert_eq!(delete, vec!["uc-b".to_string()]);
    }

    #[test]
    fn value_keeps_unknown_fields_and_steam_names() {
        let v = value(Some(r#"{"id":"favorite","name":"Favorites","added":[1],"removed":[2],"extra":true}"#), "favorite", &e("", &[3, 1]));
        let v: Value = serde_json::from_str(&v).unwrap();
        assert_eq!(v["name"], "Favorites");
        assert_eq!(v["added"], serde_json::json!([1, 3]));
        assert_eq!(v["removed"], serde_json::json!([]));
        assert_eq!(v["extra"], true);
    }

    #[test]
    fn ids_look_like_steams() {
        let (a, b) = (new_id(), new_id());
        assert!(a.starts_with("uc-") && a.len() == 15);
        assert_ne!(a, b);
    }

    #[test]
    fn p08_02_heterogeneous_category_filtering_mixed_predicates_and_hidden_policy() {
        let catalog = [10, 20, 30, 40, 50, 60, 70, 80, 10, 0];
        let groups = vec![
            CategoryGroup::from_steam("favorite", &e("Favorites", &[10, 20, 50]), false),
            CategoryGroup::from_steam("hidden", &e("Hidden", &[20, 60]), false),
            CategoryGroup::from_steam("uc-static", &e("Co-op Nights", &[10, 30, 60]), false),
            CategoryGroup::from_steam("uc-dyn", &e("Installed RPGs", &[10, 20, 40]), true),
            CategoryGroup::from_local_shelf(64, &e("Upscaling · DLSS SR", &[10, 40, 50]), ),
            CategoryGroup::new("plat:deck", "Steam Deck Verified", CategoryKind::Platform, [10, 20, 30, 70]),
            CategoryGroup::new("plat:native", "Linux Native", CategoryKind::Platform, [40, 70]),
            CategoryGroup::new("tag:dlss", "DLSS SR", CategoryKind::Tag, [10, 40, 60]),
            CategoryGroup::new("tag:hdr", "HDR", CategoryKind::Tag, [30, 50]),
        ];

        // 1. Default ExcludeHidden excludes hidden apps (20, 60) even when present in Favorites/Dynamic/Tag.
        let fav_visible = filter_category_apps(
            Some(&catalog),
            &groups,
            &CategoryFilter {
                hidden: HiddenPolicy::ExcludeHidden,
                predicates: vec![CategoryPredicate::Kind(CategoryKind::Favorites)],
            },
        );
        assert_eq!(fav_visible, BTreeSet::from([10, 50]));

        // 2. IncludeHidden surfaces hidden favorites too.
        let fav_all = filter_category_apps(
            Some(&catalog),
            &groups,
            &CategoryFilter {
                hidden: HiddenPolicy::IncludeHidden,
                predicates: vec![CategoryPredicate::Kind(CategoryKind::Favorites)],
            },
        );
        assert_eq!(fav_all, BTreeSet::from([10, 20, 50]));

        // 3. OnlyHidden intersects hidden apps with mixed heterogeneous predicates (hidden AND tag:dlss -> 60).
        let hidden_dlss = filter_category_apps(
            Some(&catalog),
            &groups,
            &CategoryFilter {
                hidden: HiddenPolicy::OnlyHidden,
                predicates: vec![CategoryPredicate::Tag("  dlss\u{3000}sr ".into())],
            },
        );
        assert_eq!(hidden_dlss, BTreeSet::from([60]));

        // 4. Mixed predicate: (Platform("Steam Deck Verified") OR Platform("Linux Native")) AND DynamicOnly AND Not(Tag("HDR")).
        // Deck|Native visible = {10, 30, 40, 70}; DynamicOnly visible = {10, 40}; Not(HDR) keeps {10, 40}.
        let mixed = filter_category_apps(
            Some(&catalog),
            &groups,
            &CategoryFilter {
                hidden: HiddenPolicy::ExcludeHidden,
                predicates: vec![
                    CategoryPredicate::AnyOf(vec![
                        CategoryPredicate::Platform("steam   deck verified".into()),
                        CategoryPredicate::Platform("LINUX NATIVE".into()),
                    ]),
                    CategoryPredicate::DynamicOnly,
                    CategoryPredicate::Not(Box::new(CategoryPredicate::Tag("hdr".into()))),
                ],
            },
        );
        assert_eq!(mixed, BTreeSet::from([10, 40]));

        // 5. StaticOnly vs DynamicOnly separation (app 40 is in LocalShelf + Dynamic, app 30 is StaticSteam only).
        let static_not_dynamic = filter_category_apps(
            Some(&catalog),
            &groups,
            &CategoryFilter {
                hidden: HiddenPolicy::ExcludeHidden,
                predicates: vec![
                    CategoryPredicate::StaticOnly,
                    CategoryPredicate::Not(Box::new(CategoryPredicate::DynamicOnly)),
                ],
            },
        );
        // Visible static = {10, 30, 40, 50}; visible dynamic = {10, 40} -> difference = {30, 50}.
        assert_eq!(static_not_dynamic, BTreeSet::from([30, 50]));

        // 6. Not(...) under ExcludeHidden must NEVER leak hidden apps (20, 60).
        let visible_not_fav = filter_category_apps(
            Some(&catalog),
            &groups,
            &CategoryFilter {
                hidden: HiddenPolicy::ExcludeHidden,
                predicates: vec![CategoryPredicate::Not(Box::new(CategoryPredicate::Kind(
                    CategoryKind::Favorites,
                )))],
            },
        );
        assert_eq!(visible_not_fav, BTreeSet::from([30, 40, 70, 80]));

        // 7. Empty combinators & empty/invisible query names fail safely without matching unnamed groups.
        let mut with_unnamed = groups.clone();
        with_unnamed.push(CategoryGroup::new("uc-unnamed", "   \u{200b}  ", CategoryKind::StaticSteam, [80]));
        for empty_pred in [
            CategoryPredicate::AnyOf(vec![]),
            CategoryPredicate::GroupId(String::new()),
            CategoryPredicate::GroupName("   \u{200b}\u{feff} ".into()),
            CategoryPredicate::Platform(String::new()),
            CategoryPredicate::Tag("\t\n".into()),
        ] {
            let res = filter_category_apps(
                Some(&catalog),
                &with_unnamed,
                &CategoryFilter { hidden: HiddenPolicy::IncludeHidden, predicates: vec![empty_pred] },
            );
            assert!(res.is_empty());
        }
        // Empty AllOf([]) is vacuously true over the hidden-policy candidate set.
        let all_visible = filter_category_apps(
            Some(&catalog),
            &with_unnamed,
            &CategoryFilter {
                hidden: HiddenPolicy::ExcludeHidden,
                predicates: vec![CategoryPredicate::AllOf(vec![])],
            },
        );
        assert_eq!(all_visible, BTreeSet::from([10, 30, 40, 50, 70, 80]));

        // 8. Excessively nested predicates fail closed cleanly without stack overflow.
        let mut deep = CategoryPredicate::Kind(CategoryKind::Favorites);
        for _ in 0..=MAX_FILTER_DEPTH {
            deep = CategoryPredicate::AllOf(vec![deep]);
        }
        let deep_res = filter_category_apps(
            Some(&catalog),
            &groups,
            &CategoryFilter { hidden: HiddenPolicy::IncludeHidden, predicates: vec![deep] },
        );
        assert!(deep_res.is_empty());
    }

    #[test]
    fn p08_02_duplicate_hidden_overlapping_and_empty_category_counting_invariants() {
        // Catalog contains duplicates (10 twice, 20 twice) and invalid AppId 0, plus uncategorized 80.
        let catalog = [10, 10, 20, 20, 30, 40, 50, 80, 0];
        let groups = vec![
            // App 20 is in BOTH Hidden (twice across two hidden sources) AND Favorites AND overlapping RPG categories.
            CategoryGroup::from_steam("favorite", &e("Favorites", &[10, 20]), false),
            CategoryGroup::from_steam("hidden", &e("", &[20, 50, 999]), false),
            CategoryGroup::new("hidden-extra", "Hidden", CategoryKind::Hidden, [20, 0]),
            // Case-variant, whitespace-variant, and invisible-char overlapping custom/local/tag groups sharing 10 and 20!
            CategoryGroup::new("uc-rpg-1", "  RPG  Classics ", CategoryKind::StaticSteam, [10, 20, 30, 10, 999]),
            CategoryGroup::new("local:64", "rpg\u{3000}classics", CategoryKind::LocalShelf, [20, 30, 40]),
            CategoryGroup::new("tag:rpg", "RPG\u{200b} Classics", CategoryKind::Tag, [10, 40]),
            // Empty / whitespace-only / invisible-only category names must stay isolated, never merged together.
            CategoryGroup::new("uc-blank-1", "", CategoryKind::StaticSteam, [30]),
            CategoryGroup::new("uc-blank-2", " \u{200b}\u{feff}\t ", CategoryKind::LocalShelf, [40]),
            // Empty group with zero members.
            CategoryGroup::new("uc-empty", "Empty Shelf", CategoryKind::LocalShelf, []),
        ];

        let summary = summarize_categories(Some(&catalog), &groups);
        // Universe = {10, 20, 30, 40, 50, 80} -> 6 unique valid apps.
        assert_eq!(summary.unique_total, 6);
        assert_eq!(summary.catalog_duplicates_dropped, 3); // duplicate 10, duplicate 20, invalid 0
        assert_eq!(summary.unique_hidden, 2); // {20, 50}
        assert_eq!(summary.unique_visible, 4); // {10, 30, 40, 80}
        assert_eq!(summary.unique_visible + summary.unique_hidden, summary.unique_total);
        assert_eq!(summary.unique_favorites, 2); // {10, 20}
        assert_eq!(summary.visible_favorites, 1); // {10}
        assert_eq!(summary.unique_categorized_visible, 3); // {10, 30, 40}
        assert_eq!(summary.unique_uncategorized_visible, 1); // {80}
        assert_eq!(
            summary.unique_categorized_visible + summary.unique_uncategorized_visible,
            summary.unique_visible
        );
        // Hidden app 20 is in Favorite + RPG groups; hidden app 50 is ONLY in Hidden.
        assert_eq!(summary.hidden_also_in_other_groups, 1);
        // App 999 is referenced by groups but absent from catalog (counted once, never inflating unique_total).
        assert_eq!(summary.out_of_catalog_apps, 1);

        // Every per-group row obeys visible + hidden == total.
        for g in &summary.per_group {
            assert_eq!(g.visible_count + g.hidden_count, g.total_count, "group {}", g.id);
        }
        let rpg_steam = summary.per_group.iter().find(|g| g.id == "uc-rpg-1").unwrap();
        assert_eq!((rpg_steam.total_count, rpg_steam.visible_count, rpg_steam.hidden_count, rpg_steam.out_of_catalog_count), (3, 2, 1, 1));

        // Canonical merge consolidates all 3 "rpg classics" variants without double-counting shared apps!
        // Raw member counts: uc-rpg-1 ({10,20,30}=3) + local:64 ({20,30,40}=3) + tag:rpg ({10,40}=2) = 8 raw -> 4 unique ({10,20,30,40}), overlap=4.
        let merged_rpg = &summary.by_canonical_name["rpg classics"];
        assert_eq!(merged_rpg.source_group_ids, vec!["uc-rpg-1", "local:64", "tag:rpg"]);
        assert_eq!(
            merged_rpg.kinds,
            BTreeSet::from([CategoryKind::StaticSteam, CategoryKind::LocalShelf, CategoryKind::Tag])
        );
        assert_eq!((merged_rpg.total_count, merged_rpg.visible_count, merged_rpg.hidden_count), (4, 3, 1));
        assert_eq!(merged_rpg.duplicate_overlap_count, 4);

        // Empty-named groups are isolated in unnamed_group_ids and NEVER inserted under key "".
        assert!(!summary.by_canonical_name.contains_key(""));
        assert_eq!(summary.unnamed_group_ids, vec!["uc-blank-1", "uc-blank-2"]);

        // Empty Shelf still appears cleanly with 0 counts.
        let empty_shelf = &summary.by_canonical_name["empty shelf"];
        assert_eq!((empty_shelf.total_count, empty_shelf.visible_count, empty_shelf.hidden_count), (0, 0, 0));

        // Open-universe mode (catalog = None) includes 999 as hidden + in uc-rpg-1 without double-counting.
        let open = summarize_categories(None, &groups);
        assert_eq!(open.out_of_catalog_apps, 0);
        assert_eq!(open.unique_total, 6); // {10, 20, 30, 40, 50, 999} (no uncategorized 80)
        assert_eq!(open.unique_hidden, 3); // {20, 50, 999}
        assert_eq!(open.unique_visible, 3); // {10, 30, 40}
        assert_eq!(open.hidden_also_in_other_groups, 2); // {20, 999}
    }

    #[test]
    fn p08_02_steam_collection_bridge_and_whitespace_merge_fallback() {
        let dyn_col = model::SteamCollection {
            id: "uc-dyn-1".into(),
            name: "Deck Verified".into(),
            games: vec![10, 10, 0, 20],
            dynamic: true,
        };
        let fav_col = model::SteamCollection {
            id: "favorite".into(),
            name: String::new(),
            games: vec![20, 30],
            dynamic: false,
        };
        let g_dyn = CategoryGroup::from_steam_collection(&dyn_col);
        let g_fav = CategoryGroup::from_steam_collection(&fav_col);
        assert_eq!(g_dyn.kind, CategoryKind::DynamicSteam);
        assert_eq!(g_dyn.games, BTreeSet::from([10, 20]));
        assert_eq!(g_fav.kind, CategoryKind::Favorites);
        assert_eq!(g_fav.games, BTreeSet::from([20, 30]));

        // Whitespace-only local name on first sync falls back to remote name.
        let local = map(&[("uc-1", e("   ", &[1]))]);
        let remote = map(&[("uc-1", e("Remote Name", &[2]))]);
        assert_eq!(merge(&Collections::new(), &local, &remote)["uc-1"], e("Remote Name", &[1, 2]));
    }
    #[test]
    fn m53a_same_base_late_unchanged_cloud_preserves_renames_and_deltas_by_id() {
        let base=map(&[("uc-a",e("Old", &[1,2])),("uc-b",e("Same", &[70]))]);
        let local=map(&[("uc-a",e("Same", &[2,3])),("uc-b",e("Same", &[70]))]);
        let late_snapshot=base.clone();
        let first=merge(&base,&local,&late_snapshot);
        assert_eq!(first,local);
        assert_eq!(merge(&base,&first,&late_snapshot),local);
        let fresh=map(&[("uc-a",e("Old", &[1,2,4])),("uc-b",e("Same", &[70,71]))]);
        let next=merge(&base,&first,&fresh);
        assert_eq!(next["uc-a"],e("Same",&[2,3,4]));
        assert_eq!(next["uc-b"],e("Same",&[70,71]));
        let (writes,deletes,held)=safe_cloud_diff(&fresh,&next);
        assert!(held && writes.is_empty() && deletes.is_empty());
    }

    #[test]
    fn m53a_same_display_name_dynamic_static_local_are_separate_ids_not_write_targets() {
        let groups=vec![
            CategoryGroup::from_steam("uc-static",&e("Same",&[10,20]),false),
            CategoryGroup::from_steam("uc-dyn",&e("Same",&[20,30]),true),
            CategoryGroup::from_local_shelf(64,&e("Same",&[30,40])),
        ];
        let filt=|id:&str|filter_category_apps(None,&groups,&CategoryFilter{
            hidden:HiddenPolicy::IncludeHidden,predicates:vec![CategoryPredicate::GroupId(id.into())]});
        assert_eq!(filt("uc-static"),[10,20].into());
        assert_eq!(filt("uc-dyn"),[20,30].into());
        assert_eq!(filt("local:64"),[30,40].into());
        let summary=summarize_categories(None,&groups);
        assert_eq!(summary.per_group.len(),3);
        assert_eq!(summary.by_canonical_name["same"].total_count,4,"name aggregate only, not identity");
        assert_eq!(summary.by_canonical_name["same"].duplicate_overlap_count,2);
        for id in ["uc-static","uc-dyn","local:64"] {
            assert!(guard_cloud_upload(&[(id.into(),e("Same",&[99]))],&[]).is_err());
        }
    }

}


/// Pure collection member identity shared with managed desktop tests.
/// This exposes no local shelf persistence, account storage or mutation APIs.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64"),
    all(target_os = "windows", debug_assertions, feature = "windows-test-profile")))]
pub mod member_identity {
    use super::AppId;
    use serde::{Deserialize, Serialize};

    /// Aurora-only resolved identity. A shortcut ID is not a Steam AppID;
    /// its source namespace and stable entity are part of equality.
    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    pub enum Member {
        Steam(AppId),
        Shortcut { owner: u64, app_id: AppId, source: ShortcutSource, entity: String },
        /// Historical untyped membership: never infer a shortcut from it.
        Legacy(AppId),
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    pub enum ShortcutSource { UserImport, Plugin }

    impl Member {
        pub fn app_id(&self) -> AppId {
            match self { Self::Steam(id) | Self::Legacy(id) => *id, Self::Shortcut { app_id, .. } => *app_id }
        }

        pub fn valid(&self, owner: u64) -> bool {
            if owner == 0 || self.app_id() == 0 { return false; }
            match self {
                Self::Shortcut { owner: actual, entity, .. } => *actual == owner && entity.len() == 64
                    && entity.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                _ => true,
            }
        }

        /// Legacy high-bit shortcuts are unproven and must not enter ordinary
        /// game routing. Low legacy IDs still need a current owned Steam row.
        pub fn native_projection(&self) -> Option<AppId> {
            match self {
                Self::Steam(id) if *id != 0 => Some(*id),
                Self::Legacy(id) if *id != 0 && *id < 0x8000_0000 => Some(*id),
                _ => None,
            }
        }

        pub fn resolved_identity(&self) -> Option<Self> {
            match self {
                Self::Legacy(_) => self.native_projection().map(Self::Steam),
                _ => Some(self.clone()),
            }
        }
    }
}

/// Cross-platform pure catalog facet data and matching. No account, storage,
/// member projection, or collection write authority is provided here.
pub mod facets;

/// Local-only collections. These never enter the Steam three-way merge.
/// The private envelope deliberately cannot be passed to save() or diff().
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub mod local {
    use super::{AppId, Entry};
    pub use super::member_identity::{Member, ShortcutSource};
    // Preserve the native API and persisted enum/field representation. The
    // data and predicate implementation are the same on every platform.
    pub use super::facets::{FacetInstall, FacetFacts, FacetDeck, FacetSteamOs,
        FacetCompatibility, FULL_CONTROLLER_CATEGORY};
    use std::collections::{BTreeMap, BTreeSet};
    use serde::{Deserialize, Serialize};
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};

    static REVISION: AtomicU64 = AtomicU64::new(1);

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Shelf {
        owner: u64,
        groups: Vec<Entry>,
        // Old snapshots used the original slot as the key. Assign it once on load.
        #[serde(default)]
        ids: Vec<u64>,
        #[serde(default)]
        generation: u64,
        /// Optional backward-compatible local-only rule registry, keyed by
        /// stable Shelf ID (not display name, ordinal or Steam collection key).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        title_rules: BTreeMap<u64, TitleRule>,
        // Rule only: no stale membership cache, and never a Steam filterSpec.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        facet_rules: BTreeMap<u64, FacetRule>,
        // Atomic alongside stable group ID, name, generation and rule. The
        // numeric Entry.games projection contains native-only compatibility IDs.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        typed_members: BTreeMap<u64, BTreeSet<Member>>,
    }

    fn native_projection(members: &BTreeSet<Member>) -> BTreeSet<AppId> {
        members.iter().filter_map(Member::native_projection).collect()
    }

    /// V1 supports exact PICS category IDs, language keys and installation
    /// state. OR within each field, AND between nonempty fields.
    /// V2 is explicitly created from the native Library filter: all selected
    /// categories must match, with one language and one install scope at most.
    /// V3 additionally stores exact native controller/Deck/SteamOS facets.
    /// The old serialized fields retain V1/V2 semantics; never migrate them.
    /// Missing facts are not negative observations; unknown versions fail.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct FacetRule {
        version: u8,
        categories: BTreeSet<u32>,
        install: BTreeSet<FacetInstall>,
        languages: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compatibility: Option<FacetCompatibility>,
    }

    impl FacetRule {
        pub fn new(categories: BTreeSet<u32>, install: BTreeSet<FacetInstall>,
            languages: BTreeSet<String>) -> Result<Self, Error> {
            let rule = Self { version: 1, categories, install, compatibility:None,
                languages: languages.into_iter().map(|s| s.trim().to_ascii_lowercase()).collect() };
            rule.validate()?;
            Ok(rule)
        }
        /// Persist the native library's AND-category semantics without
        /// changing any previously saved V1 (OR-category) rules.
        pub fn new_library(categories: BTreeSet<u32>, install: BTreeSet<FacetInstall>,
            languages: BTreeSet<String>) -> Result<Self, Error> {
            let rule = Self { version: 2, categories, install, compatibility:None,
                languages: languages.into_iter().map(|s| i18n::library_language_key(&s).into_owned()).collect() };
            rule.validate()?;
            Ok(rule)
        }
        /// Only a truly active compatibility facet needs V3. Ordinary new
        /// Library predicates retain the exact V2 representation.
        pub fn new_library_compat(categories:BTreeSet<u32>,install:BTreeSet<FacetInstall>,
            languages:BTreeSet<String>,compatibility:FacetCompatibility)->Result<Self,Error> {
            if !compatibility.active() {return Self::new_library(categories,install,languages);}
            let rule=Self{version:3,categories,install,compatibility:Some(compatibility),
                languages:languages.into_iter().map(|s|i18n::library_language_key(&s).into_owned()).collect()};
            rule.validate()?;
            Ok(rule)
        }
        fn validate(&self) -> Result<(), Error> {
            if !matches!(self.version, 1 | 2 | 3) || self.categories.len() > 128 || self.languages.len() > 64
                || (self.version >= 2 && (self.install.len() > 1 || self.languages.len() > 1))
                || ((self.version==3) != self.compatibility.is_some())
                || self.compatibility.is_some_and(|c|!c.active())
                || self.categories.contains(&0)
                || self.languages.iter().any(|s| s.is_empty() || s.len() > 64
                    || !s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c,b'_'|b'-')))
                || (self.categories.is_empty() && self.install.is_empty() && self.languages.is_empty() && self.compatibility.is_none())
            { return Err(Error::Stale); }
            Ok(())
        }
        /// An incomplete discovery pass is not a confirmed empty collection.
        /// True wins within the OR group; a proved mismatch in another group
        /// cannot subsequently be rescued by installation evidence.
        pub fn install_unconfirmed(&self, facts: &FacetFacts) -> bool {
            let (l,r) = (facts.installed_local,facts.installed_remote);
            if (l.is_some() && r.is_some()) || !self.metadata_matches(facts)
                || self.install_matches(l,r) { return false; }
            [false,true].into_iter().any(|lv| [false,true].into_iter().any(|rv|
                self.install_matches(Some(l.unwrap_or(lv)),Some(r.unwrap_or(rv)))))
        }
        fn metadata_matches(&self, facts: &FacetFacts) -> bool {
            super::facets::metadata_matches(self.version, &self.categories, &self.languages,
                self.compatibility, facts)
        }
        fn install_matches(&self, local: Option<bool>, remote: Option<bool>) -> bool {
            super::facets::install_matches(&self.install, local, remote)
        }
        fn matches(&self, facts: &FacetFacts) -> bool {
            self.metadata_matches(facts) && self.install_matches(facts.installed_local,facts.installed_remote)
        }
        pub fn project<'a>(&self, owner: u64, rows: impl IntoIterator<Item=(&'a Member, &'a FacetFacts)>)
            -> Result<BTreeSet<Member>, Error> {
            self.validate()?;
            if owner == 0 { return Err(Error::Account); }
            let mut seen = BTreeSet::new();
            let mut members = BTreeSet::new();
            for (member, facts) in rows {
                if !member.valid(owner) || matches!(member, Member::Legacy(_)) || !seen.insert(member)
                { return Err(Error::Stale); }
                // No version has a shortcut metadata provider. A recycled AppID
                // must not transfer a Steam row's facts to a different member.
                if matches!(member, Member::Steam(_)) && self.matches(facts) {
                    members.insert(member.clone());
                }
            }
            Ok(members)
        }
    }

    /// An Aurora-local literal title rule. No Steam filterSpec interpretation.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct TitleRule(String);

    impl TitleRule {
        pub fn new(query: &str) -> Result<Self, Error> {
            let query = query.trim();
            if !valid_edit_name(query) { return Err(Error::Name); }
            Ok(Self(query.into()))
        }

        pub fn query(&self) -> &str { &self.0 }

        /// Only the caller's fresh, verified catalog can supply candidates.
        /// Empty *results* are valid; empty predicates are not.
        pub fn project<'a>(&self, catalog: impl IntoIterator<Item = (AppId, &'a str)>) -> Result<BTreeSet<AppId>, Error> {
            if Self::new(self.query()).as_ref() != Ok(self) { return Err(Error::Name); }
            let needle = canonical_name(self.query());
            let mut seen = BTreeSet::new();
            let mut members = BTreeSet::new();
            for (id, name) in catalog {
                if id == 0 || !seen.insert(id) { return Err(Error::Stale); }
                if canonical_name(name).contains(&needle) {
                    members.insert(id);
                    if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
                }
            }
            Ok(members)
        }

        pub fn project_members<'a>(&self, owner: u64,
            catalog: impl IntoIterator<Item = (Member, &'a str)>) -> Result<BTreeSet<Member>, Error> {
            if Self::new(self.query()).as_ref() != Ok(self) { return Err(Error::Name); }
            if owner == 0 { return Err(Error::Account); }
            let needle = canonical_name(self.query());
            let mut seen = BTreeSet::new();
            let mut members = BTreeSet::new();
            for (member, name) in catalog {
                if !member.valid(owner) || matches!(member, Member::Legacy(_))
                    || !seen.insert(member.clone()) { return Err(Error::Stale); }
                if canonical_name(name).contains(&needle) {
                    members.insert(member);
                    if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
                }
            }
            Ok(members)
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    pub enum Error { Account, Name, Duplicate, Limit, Stale, Busy, Storage }

    const MAX_NAME_CHARS: usize = 128;
    const MAX_SHELVES: usize = 256;
    const LEGACY_ID_BASE: u64 = 64;
    pub const MAX_CREATE_MEMBERS: usize = 4096;

    /// Local receipt after the exact atomic snapshot has been read back while
    /// holding the existing sibling lock. Not a Steam/cloud receipt.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CreatedCollection {
        pub id: u64,
        pub members: usize,
        pub generation: u64,
    }

    /// Stable account-local collection identity captured before the editor opens.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RenameTarget {
        pub owner: u64,
        pub key: u64,
        pub generation: u64,
    }

    /// Atomic write returned success but exact readback did not.
    #[derive(Debug)]
    pub struct RenameReceipt {
        target: RenameTarget,
        expected: Shelf,
    }

    /// A read-only observation. A newer shelf is not proof of the original rename.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RenameReadback {
        Confirmed,
        Undetermined,
        Superseded { removed: bool },
    }

    #[derive(Debug)]
    pub enum RenameError {
        BeforeWrite(Error),
        WrittenUnconfirmed(RenameReceipt),
    }

    #[derive(Debug)]
    enum CommitError {
        BeforeWrite(Error),
        WrittenUnconfirmed,
    }

    pub enum Edit<'a> {
        Create(&'a str, AppId),
        CreateMany(&'a str, Vec<AppId>),
        Set(u64, AppId, bool),
        /// Exact typed shortcut toggle; never aliases a numeric Steam AppID.
        SetShortcut(u64, Member, bool),
        SetMany(u64, Vec<AppId>),
        /// Exact membership replacement, including clearing an existing group.
        ReplaceMembers(u64, std::collections::BTreeSet<AppId>),
        Rename(u64, &'a str),
        Delete(u64),
    }

    pub fn revision() -> u64 { REVISION.load(Ordering::Acquire) }

    /// Canonical case-folded, whitespace-collapsed shelf identity matching
    /// P08 Tech Collections preview and local-shelf deduplication.
    pub fn canonical_name(name: &str) -> String {
        name.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>().join(" ")
    }

    // New local edits must use the same display-independent collision key
    // as heterogeneous category summaries. Legacy stored labels can contain
    // invisible formatting: keep decoding their original identities so a
    // user can rename the exact shelf and repair the ambiguity, rather than
    // dropping or coalescing any older row. Title matching is unchanged.
    fn shelf_edit_name_key(name: &str) -> String {
        super::canonical_category_name(name)
    }

    fn has_invisible_format_char(name: &str) -> bool {
        name.chars().any(super::is_invisible_format_char)
    }

    fn valid(name: &str) -> bool {
        !name.is_empty()
            && name.trim() == name
            && name.chars().count() <= MAX_NAME_CHARS
            && !name.chars().any(char::is_control)
            && !super::canonical_category_name(name).is_empty()
    }

    fn valid_edit_name(name: &str) -> bool {
        valid(name) && !has_invisible_format_char(name)
    }

    impl Shelf {
        pub fn groups(&self) -> &[Entry] { &self.groups }

        pub fn members(&self, id: u64) -> Result<BTreeSet<Member>, Error> {
            let index = self.index(id)?;
            Ok(self.typed_members.get(&id).cloned().unwrap_or_else(||
                self.groups[index].games.iter().copied().map(Member::Legacy).collect()))
        }

        pub fn member_count(&self, id: u64) -> Result<usize, Error> { Ok(self.members(id)?.len()) }

        pub fn native_member_ids(&self, id: u64) -> Result<BTreeSet<AppId>, Error> {
            Ok(native_projection(&self.members(id)?))
        }

        fn set_members(&mut self, id: u64, members: BTreeSet<Member>) -> Result<(), Error> {
            let index = self.index(id)?;
            self.groups[index].games = native_projection(&members);
            self.typed_members.insert(id, members);
            Ok(())
        }

        /// Count distinct non-zero apps across all local shelves, split into
        /// `(unique_visible, unique_hidden_overlap)` so apps shared by multiple
        /// shelves or marked hidden are never double-counted or under-counted.
        pub fn count_visible_members(&self, hidden: &std::collections::BTreeSet<AppId>) -> (usize, usize) {
            let mut visible = std::collections::BTreeSet::new();
            let mut hidden_overlap = std::collections::BTreeSet::new();
            for (i, _) in self.groups.iter().enumerate() {
                for id in self.native_member_ids(self.id(i)).unwrap_or_default() {
                    if id == 0 {
                        continue;
                    }
                    if hidden.contains(&id) {
                        hidden_overlap.insert(id);
                    } else {
                        visible.insert(id);
                    }
                }
            }
            (visible.len(), hidden_overlap.len())
        }

        fn path(owner: u64) -> std::path::PathBuf {
            // Opening/canceling an editor must not create a directory or lock.
            crate::store::config_dir_for_read().join(format!("local-collections-{owner}.json"))
        }

        fn decode(owner: u64, input: io::Result<Vec<u8>>) -> Result<Self, Error> {
            if owner == 0 {
                tracing::warn!(reason = "zero_owner", "collections::local: decode rejected");
                return Err(Error::Account);
            }
            let mut data: Shelf = match input {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Shelf { owner, groups: vec![], ids: vec![], generation: 0, title_rules: BTreeMap::new(), facet_rules: BTreeMap::new(), typed_members: BTreeMap::new() },
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| {
                    tracing::warn!(reason = "invalid_json", "collections::local: snapshot decode failed");
                    Error::Storage
                })?,
                Err(e) => {
                    tracing::warn!(reason = "io_read_failed", kind = ?e.kind(), "collections::local: snapshot read failed");
                    return Err(Error::Storage);
                }
            };
            if data.owner != owner {
                tracing::warn!(reason = "owner_mismatch", "collections::local: snapshot owner mismatch");
                return Err(Error::Account);
            }
            let mut names = std::collections::BTreeSet::new();
            if data.groups.len() > MAX_SHELVES
                || data.groups.iter().any(|g| {
                    !valid(&g.name) || !names.insert(canonical_name(&g.name)) || g.games.contains(&0)
                })
            {
                tracing::warn!(
                    group_count = data.groups.len(),
                    reason = "invalid_or_duplicate_group",
                    "collections::local: snapshot validation failed"
                );
                return Err(Error::Storage);
            }
            if data.generation == 0 && data.ids.is_empty() {
                data.ids = (0..data.groups.len() as u64).collect();
            }
            let mut seen = std::collections::BTreeSet::new();
            if data.ids.len() != data.groups.len() || data.ids.iter().any(|&id|
                !seen.insert(id) || id >= LEGACY_ID_BASE && id - LEGACY_ID_BASE >= data.generation) {
                tracing::warn!(
                    group_count = data.groups.len(),
                    id_count = data.ids.len(),
                    generation = data.generation,
                    reason = "invalid_shelf_ids",
                    "collections::local: snapshot id table invalid"
                );
                return Err(Error::Storage);
            }
            // The old envelope has no type evidence. Keep all historical
            // raw memberships as Legacy, exposing only low native candidates
            // to old APIs; no old ordinal may become a shortcut identity.
            for (&id, members) in &data.typed_members {
                let index = data.index(id).map_err(|_| Error::Storage)?;
                if members.len() > MAX_CREATE_MEMBERS || members.iter().any(|m| !m.valid(owner))
                    || native_projection(members) != data.groups[index].games
                { return Err(Error::Storage); }
            }
            for i in 0..data.groups.len() {
                let id = data.id(i);
                if !data.typed_members.contains_key(&id) {
                    let members: BTreeSet<_> = data.groups[i].games.iter().copied().map(Member::Legacy).collect();
                    if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Storage); }
                    data.set_members(id, members).map_err(|_| Error::Storage)?;
                }
            }
            for (&id, rule) in &data.facet_rules {
                let i = data.index(id).map_err(|_| Error::Storage)?;
                if rule.validate().is_err() || data.title_rules.contains_key(&id)
                    || !data.groups[i].games.is_empty() || !data.members(id)?.is_empty()
                { return Err(Error::Storage); }
            }
            for (&id, rule) in &data.title_rules {
                let index = data.index(id).map_err(|_| Error::Storage)?;
                if TitleRule::new(rule.query()).as_ref() != Ok(rule)
                    || data.member_count(data.id(index))? > MAX_CREATE_MEMBERS
                {
                    return Err(Error::Storage);
                }
            }
            Ok(data)
        }

        pub fn load(owner: u64) -> Result<Self, Error> {
            if owner == 0 { return Err(Error::Account); }
            Self::decode(owner, std::fs::read(Self::path(owner)))
        }

        pub fn id(&self, index: usize) -> u64 { self.ids[index] }

        pub fn generation(&self) -> u64 { self.generation }

        /// Pure preview validation of a multi-member creation. The selected
        /// apps additionally need current-account catalog verification by the UI.
        pub fn validate_create(&self, owner: u64, expected_generation: u64, name: &str,
            members: &std::collections::BTreeSet<AppId>) -> Result<(), Error> {
            if owner == 0 || owner != self.owner { return Err(Error::Account); }
            if expected_generation != self.generation { return Err(Error::Stale); }
            if members.is_empty() || members.contains(&0) { return Err(Error::Stale); }
            if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
            self.edited(owner, Edit::CreateMany(name, members.iter().copied().collect())).map(|_| ())
        }

        /// One approved local batch, no cloud calls, no inferred AppID. The
        /// receipt is made only from the verified snapshot returned by apply.
        pub fn create_many(&mut self, owner: u64, expected_generation: u64, name: &str,
            members: &std::collections::BTreeSet<AppId>) -> Result<CreatedCollection, Error> {
            self.validate_create(owner, expected_generation, name, members)?;
            self.apply(owner, Edit::CreateMany(name, members.iter().copied().collect()))?;
            let index = self.groups.len().checked_sub(1).ok_or(Error::Storage)?;
            if self.groups[index].games != *members { return Err(Error::Storage); }
            Ok(CreatedCollection { id: self.id(index), members: self.groups[index].games.len(), generation: self.generation })
        }

        fn create_members_snapshot(&self, owner: u64, expected_generation: u64, raw: &str,
            members: &BTreeSet<Member>) -> Result<Self, Error> {
            if owner == 0 || owner != self.owner { return Err(Error::Account); }
            self.create_group_snapshot(owner, expected_generation, raw, members, false)
        }

        fn create_group_snapshot(&self, owner: u64, expected_generation: u64, raw: &str,
            members: &BTreeSet<Member>, allow_empty: bool) -> Result<Self, Error> {
            if owner == 0 || owner != self.owner { return Err(Error::Account); }
            if expected_generation != self.generation || (!allow_empty && members.is_empty())
                || members.iter().any(|m| !m.valid(owner) || matches!(m, Member::Legacy(_)))
            { return Err(Error::Stale); }
            if members.len() > MAX_CREATE_MEMBERS || self.groups.len() >= MAX_SHELVES { return Err(Error::Limit); }
            let name = raw.trim();
            if !valid_edit_name(name) { return Err(Error::Name); }
            if self.groups.iter().any(|g| shelf_edit_name_key(&g.name) == shelf_edit_name_key(name)) {
                return Err(Error::Duplicate);
            }
            let mut next = self.clone();
            let id = self.generation.checked_add(LEGACY_ID_BASE).ok_or(Error::Storage)?;
            next.ids.push(id);
            next.groups.push(Entry { name: name.into(), games: native_projection(members) });
            next.typed_members.insert(id, members.clone());
            next.generation = self.generation.checked_add(1).ok_or(Error::Storage)?;
            Ok(next)
        }

        pub fn create_members(&mut self, owner: u64, generation: u64, name: &str,
            members: &BTreeSet<Member>) -> Result<CreatedCollection, Error> {
            let next = self.create_members_snapshot(owner, generation, name, members)?;
            let id = next.id(next.groups.len() - 1);
            self.commit_at(owner, next, &Self::path(owner), crate::store::write_private)?;
            if self.members(id)? != *members { return Err(Error::Storage); }
            Ok(CreatedCollection { id, members: members.len(), generation: self.generation })
        }

        pub fn facet_rule(&self, id: u64) -> Option<&FacetRule> { self.facet_rules.get(&id) }

        fn facet_snapshot(&self, owner: u64, generation: u64, name: &str, rule: &FacetRule)
            -> Result<Self, Error> {
            rule.validate()?;
            let mut next = self.create_group_snapshot(owner, generation, name, &BTreeSet::new(), true)?;
            let id = next.id(next.groups.len() - 1);
            next.facet_rules.insert(id, rule.clone());
            Ok(next)
        }

        pub fn validate_facet_create(&self, owner: u64, generation: u64, name: &str, rule: &FacetRule)
            -> Result<(), Error> {
            self.facet_snapshot(owner, generation, name, rule).map(|_| ())
        }

        /// One scoped save, locked CAS and exact post-write decode. The count
        /// is computed from the supplied fresh typed catalog, not persisted.
        pub fn create_facet<'a>(&mut self, owner: u64, generation: u64, name: &str, rule: &FacetRule,
            rows: impl IntoIterator<Item=(&'a Member, &'a FacetFacts)>, reviewed: &BTreeSet<Member>)
            -> Result<CreatedCollection, Error> {
            if rule.project(owner, rows)? != *reviewed { return Err(Error::Stale); }
            let next = self.facet_snapshot(owner, generation, name, rule)?;
            let id = next.id(next.groups.len() - 1);
            self.commit_at(owner, next, &Self::path(owner), crate::store::write_private)?;
            Ok(CreatedCollection { id, members: reviewed.len(), generation: self.generation })
        }

        pub fn title_rule(&self, id: u64) -> Option<&TitleRule> {
            self.title_rules.get(&id)
        }

        fn title_rule_snapshot(&self, owner: u64, generation: u64, id: u64,
            rule: TitleRule, members: BTreeSet<AppId>) -> Result<Self, Error> {
            if owner == 0 || owner != self.owner { return Err(Error::Account); }
            if generation != self.generation || members.contains(&0) { return Err(Error::Stale); }
            if TitleRule::new(rule.query()).as_ref() != Ok(&rule) { return Err(Error::Name); }
            if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
            // The numeric compatibility entry cannot silently discard a
            // typed shortcut or an unresolved old high-bit member.
            if self.members(id)?.iter().any(|m| m.native_projection().is_none()) { return Err(Error::Stale); }
            self.title_member_snapshot(owner, generation, id, rule, members.into_iter().map(Member::Steam).collect())
        }

        fn title_member_snapshot(&self, owner: u64, generation: u64, id: u64,
            rule: TitleRule, members: BTreeSet<Member>) -> Result<Self, Error> {
            if owner == 0 || owner != self.owner { return Err(Error::Account); }
            if generation != self.generation || self.facet_rules.contains_key(&id) || members.iter().any(|m| !m.valid(owner)
                || matches!(m, Member::Legacy(_))) { return Err(Error::Stale); }
            if TitleRule::new(rule.query()).as_ref() != Ok(&rule) { return Err(Error::Name); }
            if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
            let mut next = self.clone();
            next.set_members(id, members)?;
            next.title_rules.insert(id, rule);
            if next != *self {
                next.generation = self.generation.checked_add(1).ok_or(Error::Storage)?;
            }
            Ok(next)
        }

        pub fn recompute_title_members(&mut self, owner: u64, generation: u64, id: u64,
            rule: TitleRule, members: BTreeSet<Member>) -> Result<CreatedCollection, Error> {
            let next = self.title_member_snapshot(owner, generation, id, rule, members)?;
            self.commit_at(owner, next, &Self::path(owner), crate::store::write_private)?;
            Ok(CreatedCollection { id, members: self.member_count(id)?, generation: self.generation })
        }

        /// Persist the reviewed local projection and rule as one transaction.
        /// The production caller re-projects the fresh account catalog first.
        pub fn recompute_title_rule(&mut self, owner: u64, generation: u64, id: u64,
            rule: TitleRule, members: BTreeSet<AppId>) -> Result<CreatedCollection, Error> {
            let next = self.title_rule_snapshot(owner, generation, id, rule, members)?;
            self.commit_at(owner, next, &Self::path(owner), crate::store::write_private)?;
            let index = self.index(id)?;
            Ok(CreatedCollection { id, members: self.groups[index].games.len(), generation: self.generation })
        }

        fn index(&self, id: u64) -> Result<usize, Error> {
            self.ids.iter().position(|&key| key == id).ok_or(Error::Stale)
        }

        fn edited(&self, owner: u64, edit: Edit<'_>) -> Result<Self, Error> {
            if owner == 0 || owner != self.owner { return Err(Error::Account); }
            match &edit {
                Edit::Set(id, ..) | Edit::SetShortcut(id, ..) | Edit::ReplaceMembers(id, ..) | Edit::SetMany(id, ..)
                    if self.title_rules.contains_key(id) || self.facet_rules.contains_key(id) => return Err(Error::Stale),
                _ => {}
            }
            let mut next = self.clone();
            match edit {
                Edit::Create(_, 0) | Edit::Set(_, 0, _) => return Err(Error::Stale),
                Edit::Create(raw, id) => {
                    let name = raw.trim();
                    if !valid_edit_name(name) { return Err(Error::Name); }
                    let key_name = shelf_edit_name_key(name);
                    if next.groups.iter().any(|g| shelf_edit_name_key(&g.name) == key_name) {
                        return Err(Error::Duplicate);
                    }
                    if next.groups.len() >= MAX_SHELVES { return Err(Error::Limit); }
                    let key = self.generation.checked_add(LEGACY_ID_BASE).ok_or(Error::Storage)?;
                    next.ids.push(key);
                    next.groups.push(Entry { name: name.into(), games: [id].into_iter().collect() });
                    next.typed_members.insert(key, [Member::Steam(id)].into_iter().collect());
                }
                Edit::CreateMany(raw, ids) => {
                    if ids.is_empty() || ids.contains(&0) { return Err(Error::Stale); }
                    let name = raw.trim();
                    if !valid_edit_name(name) { return Err(Error::Name); }
                    let key_name = shelf_edit_name_key(name);
                    if next.groups.iter().any(|g| shelf_edit_name_key(&g.name) == key_name) {
                        return Err(Error::Duplicate);
                    }
                    if next.groups.len() >= MAX_SHELVES { return Err(Error::Limit); }
                    if ids.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
                    let key = self.generation.checked_add(LEGACY_ID_BASE).ok_or(Error::Storage)?;
                    next.ids.push(key);
                    let members: BTreeSet<_> = ids.into_iter().map(Member::Steam).collect();
                    next.groups.push(Entry { name: name.into(), games: native_projection(&members) });
                    next.typed_members.insert(key, members);
                }
                Edit::Rename(key, raw) => {
                    let index = self.index(key)?;
                    let name = raw.trim();
                    if !valid_edit_name(name) { return Err(Error::Name); }
                    let key_name = shelf_edit_name_key(name);
                    if self.groups.iter().enumerate().any(|(i,g)| i != index && shelf_edit_name_key(&g.name) == key_name) {
                        return Err(Error::Duplicate);
                    }
                    next.groups[index].name = name.into();
                }
                Edit::Delete(key) => {
                    let index = self.index(key)?;
                    next.ids.remove(index);
                    next.groups.remove(index);
                    next.title_rules.remove(&key);
                    next.facet_rules.remove(&key);
                    next.typed_members.remove(&key);
                }
                Edit::Set(key, id, add) => {
                    let mut members = self.members(key)?;
                    if add {
                        if Member::Legacy(id).native_projection().is_some() { members.remove(&Member::Legacy(id)); }
                        members.insert(Member::Steam(id));
                    } else {
                        if Member::Legacy(id).native_projection().is_some() { members.remove(&Member::Legacy(id)); }
                        members.remove(&Member::Steam(id));
                    }
                    if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
                    next.set_members(key, members)?;
                }
                Edit::SetShortcut(key, member, add) => {
                    if !matches!(&member, Member::Shortcut { .. }) || !member.valid(owner) {
                        return Err(Error::Stale);
                    }
                    let mut members = self.members(key)?;
                    // The prior typed state and complete shelf generation
                    // are verified by the caller and the existing locked CAS.
                    if add { members.insert(member); } else { members.remove(&member); }
                    if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
                    next.set_members(key, members)?;
                }
                Edit::ReplaceMembers(key, ids) => {
                    if ids.contains(&0) { return Err(Error::Stale); }
                    if ids.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
                    if self.members(key)?.iter().any(|m| m.native_projection().is_none()) {
                        return Err(Error::Stale); // exact typed review is required for non-native members
                    }
                    next.set_members(key, ids.into_iter().map(Member::Steam).collect())?;
                }
                Edit::SetMany(key, ids) => {
                    if ids.contains(&0) { return Err(Error::Stale); }
                    let mut members = self.members(key)?;
                    for id in ids {
                        if Member::Legacy(id).native_projection().is_some() { members.remove(&Member::Legacy(id)); }
                        members.insert(Member::Steam(id));
                    }
                    if members.len() > MAX_CREATE_MEMBERS { return Err(Error::Limit); }
                    next.set_members(key, members)?;
                }
            }
            if next != *self {
                next.generation = self.generation.checked_add(1).ok_or(Error::Storage)?;
            }
            Ok(next)
        }

        // Lock a stable sibling, never the JSON inode replaced by write_private.
        // Keep this file across launches. Closing the handle releases the OS lock.
        fn lock(path: &std::path::Path) -> Result<std::fs::File, Error> {
            let dir = path.parent().ok_or(Error::Storage)?;
            crate::store::ensure_private_dir(dir).map_err(|_| Error::Storage)?;
            let lock_path = path.with_extension("lock");
            if let Ok(meta) = std::fs::symlink_metadata(&lock_path) {
                if meta.file_type().is_symlink() {
                    return Err(Error::Storage);
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if meta.file_attributes() & 0x400 != 0 {
                        return Err(Error::Storage);
                    }
                }
            }
            let mut options = std::fs::OpenOptions::new();
            options.read(true).write(true).create(true).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let file = options.open(&lock_path).map_err(|_| Error::Storage)?;
            if !file.metadata().map_err(|_| Error::Storage)?.is_file() { return Err(Error::Storage); }
            fs4::FileExt::try_lock(&file).map_err(|e| match e {
                fs4::TryLockError::WouldBlock => Error::Busy,
                _ => Error::Storage,
            })?;
            Ok(file)
        }

        pub fn rename_target(&self, owner: u64, key: u64) -> Result<RenameTarget, Error> {
            if owner == 0 || owner != self.owner { return Err(Error::Account); }
            self.index(key)?;
            Ok(RenameTarget { owner, key, generation: self.generation })
        }

        /// One explicit rename, or a receipt which can ONLY be read back.
        pub fn rename_checked(&mut self, owner: u64, target: RenameTarget, name: &str)
            -> Result<(), RenameError> {
            self.rename_at(owner, target, name, &Self::path(owner), crate::store::write_private,
                |path| std::fs::read(path))
        }

        fn rename_at(&mut self, owner: u64, target: RenameTarget, name: &str, path: &std::path::Path,
            write: impl FnOnce(&std::path::Path, &[u8]) -> io::Result<()>,
            readback: impl FnOnce(&std::path::Path) -> io::Result<Vec<u8>>,
        ) -> Result<(), RenameError> {
            if owner != target.owner { return Err(RenameError::BeforeWrite(Error::Account)); }
            if self.rename_target(owner, target.key).map_err(RenameError::BeforeWrite)? != target {
                return Err(RenameError::BeforeWrite(Error::Stale));
            }
            let next = self.edited(owner, Edit::Rename(target.key, name))
                .map_err(RenameError::BeforeWrite)?;
            match self.commit_checked_at(owner, next.clone(), path, write, readback) {
                Ok(()) => Ok(()),
                Err(CommitError::BeforeWrite(error)) => Err(RenameError::BeforeWrite(error)),
                Err(CommitError::WrittenUnconfirmed) => Err(RenameError::WrittenUnconfirmed(
                    RenameReceipt { target, expected: next })),
            }
        }

        /// Reconcile with one validated owner snapshot. Only an exact receipt
        /// confirms the write. A strictly later generation can retire the
        /// ticket and show current state, never confirm or replay the rename.
        pub fn recheck_rename(&mut self, owner: u64, receipt: &RenameReceipt)
            -> Result<RenameReadback, Error> {
            self.recheck_rename_at(owner, receipt, &Self::path(owner))
        }

        fn recheck_rename_at(&mut self, owner: u64, receipt: &RenameReceipt,
            path: &std::path::Path) -> Result<RenameReadback, Error> {
            let target = receipt.target;
            if owner != target.owner { return Err(Error::Account); }
            if self.rename_target(owner, target.key)? != target { return Err(Error::Stale); }
            let fresh = Self::decode(owner, std::fs::read(path))?;
            let observation = if fresh == receipt.expected {
                RenameReadback::Confirmed
            } else if fresh.generation > receipt.expected.generation {
                RenameReadback::Superseded { removed: fresh.index(target.key).is_err() }
            } else {
                // Equal-but-different, regressed or missing snapshots do not
                // establish an authoritative successor (not even a deletion).
                return Ok(RenameReadback::Undetermined);
            };
            *self = fresh;
            REVISION.fetch_add(1, Ordering::Release);
            Ok(observation)
        }

        pub fn apply(&mut self, owner: u64, edit: Edit<'_>) -> Result<(), Error> {
            self.apply_at(owner, edit, &Self::path(owner), crate::store::write_private)
        }

        fn apply_at(
            &mut self, owner: u64, edit: Edit<'_>, path: &std::path::Path,
            write: impl FnOnce(&std::path::Path, &[u8]) -> io::Result<()>,
        ) -> Result<(), Error> {
            let next = self.edited(owner, edit).inspect_err(|err| {
                tracing::debug!(error = ?err, generation = self.generation, "collections::local: edit rejected");
            })?;
            self.commit_at(owner, next, path, write)
        }

        fn commit_at(
            &mut self, owner: u64, next: Self, path: &std::path::Path,
            write: impl FnOnce(&std::path::Path, &[u8]) -> io::Result<()>,
        ) -> Result<(), Error> {
            self.commit_checked_at(owner, next, path, write, |path| std::fs::read(path))
                .map_err(|error| match error {
                    CommitError::BeforeWrite(error) => error,
                    CommitError::WrittenUnconfirmed => Error::Storage,
                })
        }

        fn commit_checked_at(
            &mut self, owner: u64, next: Self, path: &std::path::Path,
            write: impl FnOnce(&std::path::Path, &[u8]) -> io::Result<()>,
            readback: impl FnOnce(&std::path::Path) -> io::Result<Vec<u8>>,
        ) -> Result<(), CommitError> {
            let _lock = Self::lock(path).inspect_err(|err| {
                tracing::warn!(error = ?err, "collections::local: failed to acquire shelf lock");
            }).map_err(CommitError::BeforeWrite)?;
            if Self::decode(owner, std::fs::read(path)).map_err(CommitError::BeforeWrite)? != *self {
                tracing::warn!(
                    expected_generation = self.generation,
                    "collections::local: disk snapshot diverged; refusing stale write"
                );
                return Err(CommitError::BeforeWrite(Error::Stale));
            }
            if next == *self { return Ok(()); }
            let bytes = serde_json::to_vec(&next)
                .map_err(|_| CommitError::BeforeWrite(Error::Storage))?;
            // write_private returns Err only before a completed atomic rename.
            write(path, &bytes).map_err(|e| {
                tracing::warn!(kind = ?e.kind(), "collections::local: atomic snapshot write failed");
                CommitError::BeforeWrite(Error::Storage)
            })?;
            // A successful writer return is not sufficient. Verify the full
            // account, generation, IDs, names and members under this lock.
            // On a mismatched/unreadable receipt, invalidate other projections,
            // but never publish an unverified in-memory success.
            REVISION.fetch_add(1, Ordering::Release);
            let verified = Self::decode(owner, readback(path))
                .map_err(|_| CommitError::WrittenUnconfirmed)?;
            if verified != next {
                tracing::warn!(reason = "readback_mismatch", "collections::local: snapshot not confirmed");
                return Err(CommitError::WrittenUnconfirmed);
            }
            *self = verified;
            tracing::debug!(
                groups = self.groups.len(),
                generation = self.generation,
                "collections::local: committed shelf snapshot"
            );
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn w35_facet_members_recompute_from_typed_current_owner_evidence() {
            let rule = FacetRule::new([2,3].into(),[FacetInstall::Local].into(),
                ["schinese".to_owned(),"japanese".to_owned()].into()).unwrap();
            let facts = |cat, language:&str, installed| FacetFacts {
                categories:vec![cat], languages:vec![language.into()],
                installed_local:installed, installed_remote:None, ..Default::default()
            };
            let a = Member::Steam(7);
            let b = Member::Steam(8);
            let c = Member::Steam(9);
            let mut row_a = facts(2,"SCHINESE",Some(true));
            let row_b = facts(3,"english",Some(true));
            let mut row_c = facts(3,"english",Some(true));
            let project = |a_f:&FacetFacts,c_f:&FacetFacts| rule.project(41,[(&a,a_f),(&b,&row_b),(&c,c_f)]);
            assert_eq!(project(&row_a,&row_c).unwrap(),[a.clone()].into());
            row_c.languages = vec!["japanese".into()];
            assert_eq!(project(&row_a,&row_c).unwrap(),[a.clone(),c.clone()].into());
            row_a.installed_local = Some(false);
            assert_eq!(project(&row_a,&row_c).unwrap(),[c.clone()].into());
            row_c.installed_local = None;
            assert!(project(&row_a,&row_c).unwrap().is_empty());
            let uninstalled = FacetRule::new(Default::default(),[FacetInstall::NotInstalled].into(),Default::default()).unwrap();
            assert!(uninstalled.project(41,[(&a,&row_a)]).unwrap().is_empty()); // Unknown remote is not false.
            row_a.installed_remote = Some(false);
            assert_eq!(uninstalled.project(41,[(&a,&row_a)]).unwrap(),[a.clone()].into());
            assert_eq!(rule.project(0,[(&a,&row_a)]),Err(Error::Account));
            assert_eq!(rule.project(41,[(&a,&row_a),(&a,&row_c)]),Err(Error::Stale));
            assert_eq!(rule.project(41,[(&Member::Legacy(7),&row_a)]),Err(Error::Stale));
            let foreign = Member::Shortcut { owner:42, app_id:7, source:ShortcutSource::UserImport, entity:"e".repeat(64) };
            assert_eq!(rule.project(41,[(&foreign,&row_a)]),Err(Error::Stale));
        }
        #[test]
        fn w35_facet_schema_does_not_store_members_or_replace_an_earlier_rule() {
            let shelf=empty(41);
            let rule=FacetRule::new([2].into(),Default::default(),Default::default()).unwrap();
            let base=shelf.generation();
            assert_eq!(shelf.validate_facet_create(42,base,"Facet",&rule),Err(Error::Account));
            assert_eq!(shelf.validate_facet_create(41,base+1,"Facet",&rule),Err(Error::Stale));
            let mut next=shelf.facet_snapshot(41,base,"Facet",&rule).unwrap();
            let id=next.id(next.groups().len()-1);
            assert!(next.validate_facet_create(41,next.generation(),"Facet",&rule).is_err());
            assert_eq!(next.facet_rule(id),Some(&rule));
            assert!(next.members(id).unwrap().is_empty());
            assert!(next.title_rule(id).is_none());
            let persisted=serde_json::to_vec(&next).unwrap();
            assert_eq!(Shelf::decode(41,Ok(persisted)).unwrap(),next);
            let mut bad=next.clone();
            bad.facet_rules.get_mut(&id).unwrap().version=3;
            assert!(Shelf::decode(41,Ok(serde_json::to_vec(&bad).unwrap())).is_err());
            next.title_rules.insert(id,TitleRule::new("Cat").unwrap());
            assert!(Shelf::decode(41,Ok(serde_json::to_vec(&next).unwrap())).is_err());
            assert!(FacetRule::new(Default::default(),Default::default(),Default::default()).is_err());
            // No production account paths or installs touched in this fixture.
            assert!(shelf.facet_rule(id).is_none());
        }

        #[test]
        fn w52_library_facet_v2_roundtrip_preserves_v1_and_distinguishes_empty_predicates() {
            let categories = [2, 29].into();
            let install = [FacetInstall::Local].into();
            let language = ["schinese".to_owned()].into();
            let v1 = FacetRule::new(categories, install, language).unwrap();
            let v2 = FacetRule::new_library(v1.categories.clone(), v1.install.clone(),
                v1.languages.clone()).unwrap();
            assert_eq!(v1.version, 1);
            assert_eq!(v2.version, 2);
            let partial = Member::Steam(7);
            let all = Member::Steam(8);
            let unknown = Member::Steam(9);
            let shortcut = Member::Shortcut { owner: 41, app_id: 10,
                source: ShortcutSource::UserImport, entity: "e".repeat(64) };
            let facts = |categories, language: &str, installed_local| FacetFacts {
                categories, languages: vec![language.into()], installed_local, installed_remote: None, ..Default::default()
            };
            let first = facts(vec![29], "schinese", Some(true));
            let second = facts(vec![2,29], " SCHINESE ", Some(true));
            let third = facts(vec![2,29], "schinese", None);
            let rows = [(&partial,&first),(&all,&second),(&unknown,&third),(&shortcut,&second)];
            // V1 OR and its exact language handling are not silently migrated.
            assert_eq!(v1.project(41,rows).unwrap(), [partial.clone()].into());
            assert_eq!(v2.project(41,rows).unwrap(), [all.clone()].into());
            assert!(v2.install_unconfirmed(&third));
            assert!(!v2.install_unconfirmed(&facts(vec![29], "schinese", None)));
            assert!(v2.project(41,[(&partial,&first)]).unwrap().is_empty());
            assert!(v2.project(41,std::iter::empty()).unwrap().is_empty());
            assert!(FacetRule::new_library(Default::default(),Default::default(),Default::default()).is_err());
            assert!(FacetRule::new_library([2].into(),[FacetInstall::Local,FacetInstall::NotInstalled].into(),Default::default()).is_err());
            let shelf = empty(41);
            let first_shelf = shelf.facet_snapshot(41,shelf.generation(),"V1",&v1).unwrap();
            let second_shelf = first_shelf.facet_snapshot(41,first_shelf.generation(),"V2",&v2).unwrap();
            let decoded = Shelf::decode(41,Ok(serde_json::to_vec(&second_shelf).unwrap())).unwrap();
            assert_eq!(decoded.facet_rule(decoded.id(0)),Some(&v1));
            assert_eq!(decoded.facet_rule(decoded.id(1)),Some(&v2));
            assert_eq!(decoded.facet_rule(decoded.id(0)).unwrap().project(41,rows).unwrap(),[partial.clone()].into());
            assert_eq!(decoded.facet_rule(decoded.id(1)).unwrap().project(41,rows).unwrap(),[all.clone()].into());
            // Missing mandatory compatibility in a V3 envelope fails at the entire shelf boundary.
            let mut bad=decoded.clone();
            bad.facet_rules.get_mut(&decoded.id(1)).unwrap().version=3;
            assert!(Shelf::decode(41,Ok(serde_json::to_vec(&bad).unwrap())).is_err());
        }

        #[test]
        fn w53_library_facet_rules_use_live_language_identity() {
            let categories = BTreeSet::from([2, 29]);
            let install = BTreeSet::from([FacetInstall::Local]);
            let compat = FacetCompatibility { controller_full: true, deck: FacetDeck::Verified,
                steamos: FacetSteamOs::Compatible };
            let steam = Member::Steam(7);
            let shortcut = Member::Shortcut { owner: 41, app_id: 7,
                source: ShortcutSource::UserImport, entity: "a".repeat(64) };
            let facts = |language: &str| FacetFacts {
                categories: vec![2, 29, 28], languages: vec![language.into()],
                installed_local: Some(true), installed_remote: Some(false),
                deck_compat: Some(3), steamos_compat: Some(2),
            };
            let aliases: [(&str, &str, &[&str], &str); 4] = [
                (" KO ", "koreana", &["koreana", " korean ", "ko"], "japanese"),
                ("Simplified Chinese", "schinese",
                    &["schinese", "zh-cn", "Simplified Chinese", "sc_schinese"], "tchinese"),
                ("Brazilian Portuguese", "brazilian", &["brazilian", "pt-br"], "portuguese"),
                ("es-419", "latam", &["latam", "es-419"], "spanish"),
            ];
            for (input, canonical, aliases, other) in aliases {
                let wanted = BTreeSet::from([input.to_owned()]);
                let v2 = FacetRule::new_library(categories.clone(), install.clone(), wanted.clone()).unwrap();
                let v3 = FacetRule::new_library_compat(categories.clone(), install.clone(), wanted, compat).unwrap();
                for rule in [v2, v3] {
                    assert_eq!(rule.languages, BTreeSet::from([canonical.to_owned()]));
                    assert!(rule.project(41, std::iter::empty()).unwrap().is_empty());
                    for alias in aliases {
                        let current = facts(alias);
                        assert_eq!(rule.project(41, [(&steam, &current), (&shortcut, &current)]).unwrap(),
                            BTreeSet::from([steam.clone()]));
                    }
                    for mismatch in [facts(other), facts("  "), FacetFacts {
                        languages: Vec::new(), ..facts(canonical)
                    }, FacetFacts { categories: vec![29, 28], ..facts(canonical)
                    }, FacetFacts { installed_local: Some(false), ..facts(canonical) }] {
                        assert!(rule.project(41, [(&steam, &mismatch)]).unwrap().is_empty());
                    }
                    let unverified = FacetFacts { deck_compat: Some(2), ..facts(canonical) };
                    assert_eq!(rule.project(41, [(&steam, &unverified)]).unwrap().is_empty(), rule.version == 3);
                }
            }

            // Reopening an older rule must not require rewriting its saved key.
            let v2 = FacetRule::new_library(categories.clone(), install.clone(),
                BTreeSet::from(["schinese".to_owned()])).unwrap();
            let v3 = FacetRule::new_library_compat(categories.clone(), install.clone(),
                BTreeSet::from(["schinese".to_owned()]), compat).unwrap();
            for rule in [v2, v3] {
                let mut saved = serde_json::to_value(rule).unwrap();
                saved["languages"] = serde_json::json!(["zh-cn"]);
                let reopened: FacetRule = serde_json::from_value(saved).unwrap();
                assert_eq!(reopened.languages, BTreeSet::from(["zh-cn".to_owned()]));
                assert_eq!(reopened.project(41, [(&steam, &facts("Simplified Chinese"))]).unwrap(),
                    BTreeSet::from([steam.clone()]));
            }

            let v1 = FacetRule::new(categories.clone(), install.clone(),
                BTreeSet::from(["schinese".to_owned()])).unwrap();
            assert_eq!(v1.project(41, [(&steam, &facts("SCHINESE"))]).unwrap(),
                BTreeSet::from([steam.clone()]));
            for alias in ["zh-cn", " SCHINESE "] {
                assert!(v1.project(41, [(&steam, &facts(alias))]).unwrap().is_empty());
            }
            for invalid in ["Unlisted Dialect".to_owned(), "  ".to_owned(), "a".repeat(65)] {
                let invalid = BTreeSet::from([invalid]);
                assert!(FacetRule::new_library(categories.clone(), install.clone(), invalid.clone()).is_err());
                assert!(FacetRule::new_library_compat(categories.clone(), install.clone(), invalid, compat).is_err());
            }
            let multiple = BTreeSet::from(["ko".to_owned(), "zh-cn".to_owned()]);
            assert!(FacetRule::new_library(categories.clone(), install.clone(), multiple.clone()).is_err());
            assert!(FacetRule::new_library_compat(categories, install, multiple, compat).is_err());
        }

        #[test]
        fn w52_library_facet_v3_compat_roundtrip_and_catalog_change_preserve_old_versions() {
            let cats=BTreeSet::from([2,29]);
            let lang=BTreeSet::from(["schinese".to_owned()]);
            let install=BTreeSet::from([FacetInstall::Local]);
            let v1=FacetRule::new(cats.clone(),install.clone(),lang.clone()).unwrap();
            let v2=FacetRule::new_library(cats.clone(),install.clone(),lang.clone()).unwrap();
            let compat=FacetCompatibility {controller_full:true,deck:FacetDeck::PlayableOrVerified,
                steamos:FacetSteamOs::CompatibleOrUntested};
            let v3=FacetRule::new_library_compat(cats.clone(),install.clone(),lang.clone(),compat).unwrap();
            assert_eq!(v3.version,3);
            let repr1=serde_json::to_value(&v1).unwrap();
            let repr2=serde_json::to_value(&v2).unwrap();
            assert!(repr1.get("compatibility").is_none()&&repr2.get("compatibility").is_none());
            assert_eq!(FacetRule::new_library_compat(cats.clone(),install.clone(),lang.clone(),Default::default()).unwrap(),v2);
            assert_eq!(serde_json::from_value::<FacetRule>(repr1).unwrap(),v1);
            assert_eq!(serde_json::from_value::<FacetRule>(repr2).unwrap(),v2);

            let shelf=empty(41);
            let shelf=shelf.facet_snapshot(41,shelf.generation(),"v1",&v1).unwrap();
            let shelf=shelf.facet_snapshot(41,shelf.generation(),"v2",&v2).unwrap();
            let shelf=shelf.facet_snapshot(41,shelf.generation(),"v3",&v3).unwrap();
            let reopened=Shelf::decode(41,Ok(serde_json::to_vec(&shelf).unwrap())).unwrap();
            assert_eq!(reopened.facet_rule(reopened.id(0)),Some(&v1));
            assert_eq!(reopened.facet_rule(reopened.id(1)),Some(&v2));
            let rule=reopened.facet_rule(reopened.id(2)).unwrap();
            assert_eq!(rule,&v3);
            assert!(reopened.members(reopened.id(2)).unwrap().is_empty()); // persist rule, never stale membership
            let a=Member::Steam(11);
            let shortcut=Member::Shortcut{owner:41,app_id:11,source:ShortcutSource::UserImport,entity:"e".repeat(64)};
            let foreign=Member::Shortcut{owner:42,app_id:11,source:ShortcutSource::UserImport,entity:"f".repeat(64)};
            let mut f=FacetFacts {categories:vec![2,29,28],languages:vec![" SCHINESE ".into()],
                installed_local:Some(true),installed_remote:Some(false),deck_compat:Some(2),steamos_compat:None};
            assert_eq!(rule.project(41,[(&a,&f),(&shortcut,&f)]).unwrap(),[a.clone()].into());
            assert_eq!(rule.project(41,[(&foreign,&f)]),Err(Error::Stale));
            f.categories.retain(|c|*c!=29);
            assert!(rule.project(41,[(&a,&f)]).unwrap().is_empty());
            f.categories.push(29);f.deck_compat=None;
            assert!(rule.project(41,[(&a,&f)]).unwrap().is_empty());
            f.deck_compat=Some(3);f.steamos_compat=Some(1);
            assert!(rule.project(41,[(&a,&f)]).unwrap().is_empty());
            f.steamos_compat=Some(2);f.installed_local=Some(false);
            assert!(rule.project(41,[(&a,&f)]).unwrap().is_empty());
            f.installed_local=None;
            assert!(rule.install_unconfirmed(&f));
            f.categories.retain(|c|*c!=28);
            assert!(!rule.install_unconfirmed(&f));
            f.categories.push(28);f.installed_local=Some(true);
            assert_eq!(rule.project(41,[(&a,&f)]).unwrap(),[a].into());
            let only=FacetRule::new_library_compat(Default::default(),Default::default(),Default::default(),
                FacetCompatibility{deck:FacetDeck::Verified,..Default::default()}).unwrap();
            assert_eq!(only.version,3);
            let bad_fields=FacetRule::new_library_compat(cats.clone(),[FacetInstall::Local,FacetInstall::NotInstalled].into(),lang,compat);
            assert!(bad_fields.is_err());
            let mut invalid=v3.clone();invalid.version=2;
            assert!(invalid.validate().is_err());
            invalid.version=4;assert!(invalid.validate().is_err());
            invalid.version=3;invalid.compatibility=None;assert!(invalid.validate().is_err());
            invalid.compatibility=Some(Default::default());assert!(invalid.validate().is_err());
            let mut raw=serde_json::to_value(&v3).unwrap();
            raw["compatibility"]["deck"]=serde_json::json!("Invented");
            assert!(serde_json::from_value::<FacetRule>(raw).is_err());
            let mut raw=serde_json::to_value(&v3).unwrap();
            raw["compatibility"]["unmodeled"]=serde_json::json!(true);
            assert!(serde_json::from_value::<FacetRule>(raw).is_err());
        }
        #[test]
        fn w35_facet_locked_readback_stale_writer_and_title_rule_coexist() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("synthetic-facets.json");
            let mut shelf = empty(41);
            let rule = FacetRule::new([2].into(), Default::default(), Default::default()).unwrap();
            let next = shelf.facet_snapshot(41,0,"Facet",&rule).unwrap();
            let id = next.id(0);
            let stale = shelf.clone();
            assert!(matches!(shelf.commit_checked_at(41,next.clone(),&path,
                crate::store::write_private, |_| Ok(b"{}".to_vec())), Err(CommitError::WrittenUnconfirmed)));
            assert_eq!(shelf,stale);
            let current = Shelf::decode(41,std::fs::read(&path)).unwrap();
            assert_eq!(current,next);
            assert_eq!(shelf.commit_at(41,next.clone(),&path,|_,_| panic!("stale writer ran")),Err(Error::Stale));
            assert!(current.edited(41,Edit::Set(id,7,true)).is_err());
            assert!(current.title_member_snapshot(41,current.generation(),id,TitleRule::new("cat").unwrap(),BTreeSet::new()).is_err());
            let mut coexist=current.create_members_snapshot(41,current.generation(),"Titles",&[Member::Steam(7)].into()).unwrap();
            let second=coexist.id(1);
            coexist=coexist.title_member_snapshot(41,coexist.generation(),second,TitleRule::new("cat").unwrap(),[Member::Steam(7)].into()).unwrap();
            assert!(coexist.title_rule(second).is_some());
            assert_eq!(coexist.facet_rule(id),Some(&rule));
            assert_eq!(Shelf::decode(41,Ok(serde_json::to_vec(&coexist).unwrap())).unwrap(),coexist);
        }

        fn empty(owner: u64) -> Shelf {
            Shelf::decode(owner, Err(io::Error::from(io::ErrorKind::NotFound))).unwrap()
        }

        fn shortcut(owner: u64, id: AppId, source: ShortcutSource, entity: char) -> Member {
            Member::Shortcut { owner, app_id: id, source, entity: entity.to_string().repeat(64) }
        }

        #[test]
        fn w29_typed_shelf_atomic_identity_native_projection_and_rollback() {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("typed-shelf.json");
            let mut shelf = empty(41);
            let local = shortcut(41, 7, ShortcutSource::UserImport, 'a');
            let plugin = shortcut(41, 7, ShortcutSource::Plugin, 'b');
            let set = BTreeSet::from([Member::Steam(7), local.clone(), plugin.clone()]);
            assert_eq!(shelf.create_members_snapshot(41, 0, "Mixed", &BTreeSet::from([
                shortcut(42, 7, ShortcutSource::UserImport, 'a')])).unwrap_err(), Error::Stale);
            let next = shelf.create_members_snapshot(41, 0, "Mixed", &set).unwrap();
            let id = next.id(0);
            assert_eq!(next.members(id).unwrap(), set);
            assert_eq!(next.member_count(id).unwrap(), 3);
            assert_eq!(next.groups()[0].games, BTreeSet::from([7]));
            let before = shelf.clone();
            assert_eq!(shelf.commit_at(41, next.clone(), &path,
                |_, _| Err(io::ErrorKind::PermissionDenied.into())), Err(Error::Storage));
            assert_eq!(shelf, before);
            assert_eq!(shelf.commit_at(41, next.clone(), &path, |_, _| Ok(())), Err(Error::Storage));
            assert_eq!(shelf, before);
            shelf.commit_at(41, next, &path, crate::store::write_private).unwrap();
            assert_eq!(Shelf::decode(41, std::fs::read(&path)).unwrap(), shelf);
            let native_removed = shelf.edited(41, Edit::Set(id, 7, false)).unwrap();
            assert_eq!(native_removed.members(id).unwrap(), BTreeSet::from([local, plugin]));
            assert!(native_removed.groups()[0].games.is_empty());
            assert_eq!(shelf.edited(41, Edit::ReplaceMembers(id, BTreeSet::new())), Err(Error::Stale));
            assert!(shelf.edited(41, Edit::Delete(id)).unwrap().members(id).is_err());
        }

        #[test]
        fn w29_legacy_raw_ids_keep_unresolved_high_bit_and_title_rule_is_typed() {
            let raw = br#"{"owner":41,"groups":[{"name":"Old","games":[7,2147483649]}]}"#.to_vec();
            let old = Shelf::decode(41, Ok(raw)).unwrap();
            let id = old.id(0);
            assert_eq!(old.members(id).unwrap(), BTreeSet::from([Member::Legacy(7), Member::Legacy(2147483649)]));
            assert_eq!(old.groups()[0].games, BTreeSet::from([7]));
            assert_eq!(Member::Legacy(7).resolved_identity(), Some(Member::Steam(7)));
            assert_eq!(Member::Legacy(2147483649).resolved_identity(), None);
            let first = shortcut(41, 2147483649, ShortcutSource::Plugin, 'a');
            let second = shortcut(41, 2147483649, ShortcutSource::Plugin, 'b');
            let rule = TitleRule::new("cat").unwrap();
            let members = rule.project_members(41, [(Member::Steam(7), "Cat Game"),
                (first.clone(), "Cat Tool"), (second, "Other")]).unwrap();
            assert_eq!(members, BTreeSet::from([Member::Steam(7), first]));
            let next = old.title_member_snapshot(41, old.generation(), id, rule.clone(), members.clone()).unwrap();
            assert_eq!(next.members(id).unwrap(), members);
            assert_eq!(next.title_rule(id), Some(&rule));
            assert_eq!(next.groups()[0].games, BTreeSet::from([7]));
            assert_eq!(Shelf::decode(41, Ok(serde_json::to_vec(&next).unwrap())).unwrap(), next);
            let empty = next.title_member_snapshot(41, next.generation(), id, rule, BTreeSet::new()).unwrap();
            assert!(empty.members(id).unwrap().is_empty());
        }

        #[test]
        fn w16_rename_before_write_failure_never_dispatches_or_mutates() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("shelf.json");
            let mut shelf = empty(41);
            shelf.apply_at(41, Edit::Create("A", 7), &path, crate::store::write_private).unwrap();
            shelf.apply_at(41, Edit::Create("B", 8), &path, crate::store::write_private).unwrap();
            let target = shelf.rename_target(41, shelf.id(0)).unwrap();
            let before = shelf.clone();
            let bytes = std::fs::read(&path).unwrap();
            let no_write = |_: &std::path::Path, _: &[u8]| -> io::Result<()> {
                panic!("unexpected rename write")
            };
            let no_read = |_: &std::path::Path| -> io::Result<Vec<u8>> { panic!("unexpected readback") };
            assert!(matches!(shelf.rename_at(42, target, "Changed", &path, no_write, no_read),
                Err(RenameError::BeforeWrite(Error::Account))));
            assert!(matches!(shelf.rename_at(41, target, " b ", &path, no_write, no_read),
                Err(RenameError::BeforeWrite(Error::Duplicate))));
            let stale = RenameTarget { generation: target.generation - 1, ..target };
            assert!(matches!(shelf.rename_at(41, stale, "Changed", &path, no_write, no_read),
                Err(RenameError::BeforeWrite(Error::Stale))));
            let lock = Shelf::lock(&path).unwrap();
            assert!(matches!(shelf.rename_at(41, target, "Changed", &path, no_write, no_read),
                Err(RenameError::BeforeWrite(Error::Busy))));
            drop(lock);
            assert!(matches!(shelf.rename_at(41, target, "Changed", &path,
                |_, _| Err(io::Error::from(io::ErrorKind::PermissionDenied)), no_read),
                Err(RenameError::BeforeWrite(Error::Storage))));
            assert_eq!(shelf, before);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }

        #[test]
        fn w16_rename_success_and_concurrent_generation_are_exact() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("shelf.json");
            let mut shelf = empty(41);
            shelf.apply_at(41, Edit::Create("A", 7), &path, crate::store::write_private).unwrap();
            let ticket = shelf.rename_target(41, shelf.id(0)).unwrap();
            let mut stale = shelf.clone();
            shelf.rename_at(41, ticket, "Changed", &path, crate::store::write_private,
                |path| std::fs::read(path)).unwrap();
            assert_eq!(shelf.id(0), ticket.key);
            assert_eq!(shelf.generation(), ticket.generation + 1);
            assert_eq!(shelf.groups()[0].name, "Changed");
            assert!(matches!(stale.rename_at(41, ticket, "Other", &path,
                |_, _| panic!("stale write"), |_| panic!("stale readback")),
                Err(RenameError::BeforeWrite(Error::Stale))));
            assert_eq!(stale.groups()[0].name, "A");
            assert_eq!(Shelf::decode(41, std::fs::read(&path)).unwrap(), shelf);
        }

        #[test]
        fn w16_rename_write_then_failed_readback_rechecks_original_ticket_without_write() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("shelf.json");
            let mut shelf = empty(41);
            shelf.apply_at(41, Edit::CreateMany("A", vec![7, 9]), &path, crate::store::write_private).unwrap();
            let target = shelf.rename_target(41, shelf.id(0)).unwrap();
            let before = shelf.clone();
            let receipt = match shelf.rename_at(41, target, "Changed", &path,
                crate::store::write_private, |_| Err(io::Error::from(io::ErrorKind::PermissionDenied))) {
                Err(RenameError::WrittenUnconfirmed(receipt)) => receipt,
                other => panic!("expected unconfirmed receipt: {other:?}"),
            };
            assert_eq!(shelf, before);
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(shelf.recheck_rename_at(42, &receipt, &path), Err(Error::Account));
            assert_eq!(shelf, before);
            assert_eq!(shelf.recheck_rename_at(41, &receipt, &path), Ok(RenameReadback::Confirmed));
            assert_eq!(shelf.id(0), target.key);
            assert_eq!(shelf.generation(), target.generation + 1);
            assert_eq!(shelf.groups()[0].name, "Changed");
            assert_eq!(shelf.groups()[0].games, before.groups()[0].games);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(shelf.recheck_rename_at(41, &receipt, &path), Err(Error::Stale));
        }

        #[test]
        fn w16_rename_receipt_rejects_deleted_then_same_name_recreated() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("shelf.json");
            let mut shelf = empty(41);
            shelf.apply_at(41, Edit::Create("A", 7), &path, crate::store::write_private).unwrap();
            let target = shelf.rename_target(41, shelf.id(0)).unwrap();
            let receipt = match shelf.rename_at(41, target, "Changed", &path,
                crate::store::write_private, |_| Err(io::Error::from(io::ErrorKind::PermissionDenied))) {
                Err(RenameError::WrittenUnconfirmed(receipt)) => receipt,
                other => panic!("expected unconfirmed receipt: {other:?}"),
            };
            let mut fresh = Shelf::decode(41, std::fs::read(&path)).unwrap();
            fresh.apply_at(41, Edit::Delete(target.key), &path, crate::store::write_private).unwrap();
            fresh.apply_at(41, Edit::Create("Changed", 7), &path, crate::store::write_private).unwrap();
            assert_ne!(fresh.id(0), target.key);
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(shelf.recheck_rename_at(41, &receipt, &path),
                Ok(RenameReadback::Superseded { removed: true }));
            assert!(shelf.rename_target(41, target.key).is_err());
            assert_eq!(shelf, fresh);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }

        #[test]
        fn m29p_rename_receipt_superseded_is_not_success_or_rollback() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("shelf.json");
            let mut shelf = empty(41);
            shelf.apply_at(41, Edit::Create("A", 7), &path, crate::store::write_private).unwrap();
            shelf.apply_at(41, Edit::Create("B", 8), &path, crate::store::write_private).unwrap();
            let original = shelf.clone();
            let target = shelf.rename_target(41, shelf.id(0)).unwrap();
            let other_key = shelf.id(1);
            let mut rename_writes = 0;
            let receipt = match shelf.rename_at(41, target, "Changed", &path,
                |path, data| {
                    rename_writes += 1;
                    crate::store::write_private(path, data)
                },
                |_| Err(io::Error::from(io::ErrorKind::PermissionDenied))) {
                Err(RenameError::WrittenUnconfirmed(receipt)) => receipt,
                other => panic!("expected unconfirmed receipt: {other:?}"),
            };
            assert_eq!(shelf, original);
            assert_eq!(shelf.recheck_rename_at(41, &receipt, &path.with_extension("missing")),
                Ok(RenameReadback::Undetermined));
            assert_eq!(shelf, original);

            let mut fresh = Shelf::decode(41, std::fs::read(&path)).unwrap();
            // At the original generation, even a valid same-owner snapshot
            // with the expected name is not evidence unless the whole shelf matches.
            let other_path = tmp.path().join("other.json");
            let mut divergent = fresh.clone();
            divergent.groups[1].name = "Divergent".into();
            crate::store::write_private(&other_path, &serde_json::to_vec(&divergent).unwrap()).unwrap();
            assert_eq!(shelf.recheck_rename_at(41, &receipt, &other_path), Ok(RenameReadback::Undetermined));
            assert_eq!(shelf, original);

            // The original desired name survives, but an independent edit
            // has raised generation. This cannot masquerade as confirmation.
            fresh.apply_at(41, Edit::Rename(other_key, "Edited B"), &path, crate::store::write_private).unwrap();
            assert_eq!(fresh.generation(), receipt.expected.generation() + 1);
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(shelf.recheck_rename_at(42, &receipt, &path), Err(Error::Account));
            assert_eq!(shelf, original);
            assert_eq!(shelf.recheck_rename_at(41, &receipt, &path),
                Ok(RenameReadback::Superseded { removed: false }));
            assert_eq!(shelf.groups()[0].name, "Changed");
            assert_eq!(shelf, fresh);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);

            // Another edit renamed the exact original key. Show the later
            // name unchanged and never write/replay the original draft.
            fresh.apply_at(41, Edit::Rename(target.key, "Later"), &path, crate::store::write_private).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let mut original_view = original;
            assert_eq!(original_view.recheck_rename_at(41, &receipt, &path),
                Ok(RenameReadback::Superseded { removed: false }));
            assert_eq!(original_view.groups()[0].name, "Later");
            assert_eq!(original_view.recheck_rename_at(41, &receipt, &path), Err(Error::Stale));
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(rename_writes, 1);
        }

        #[test]
        fn w11_title_rule_projection_is_literal_and_allows_zero_matches() {
            assert!(TitleRule::new("  ").is_err());
            assert!(TitleRule::new("bad\u{200b}").is_err());
            let rule = TitleRule::new("  CAt  ").unwrap();
            assert_eq!(rule.query(), "CAt");
            assert_eq!(rule.project([(1, "Cat Hero"), (2, "Dog"), (3, "Caterpillar")]).unwrap(), BTreeSet::from([1, 3]));
            assert!(rule.project([(2, "Dog")]).unwrap().is_empty());
            assert_eq!(rule.project([(0, "Cat")]), Err(Error::Stale));
            assert_eq!(rule.project([(1, "Cat"), (1, "Dog")]), Err(Error::Stale));
        }

        #[test]
        fn w11_title_rule_atomic_readback_and_concurrent_rename_keep_authority() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("shelf.json");
            let mut original = empty(41);
            original.apply_at(41, Edit::CreateMany("Shelf", vec![9]), &path, crate::store::write_private).unwrap();
            let key = original.id(0);
            let generation = original.generation();
            let rule = TitleRule::new("War").unwrap();
            assert_eq!(original.title_rule_snapshot(42, generation, key, rule.clone(), BTreeSet::new()), Err(Error::Account));
            assert_eq!(original.title_rule_snapshot(41, generation + 1, key, rule.clone(), BTreeSet::new()), Err(Error::Stale));
            let planned = original.title_rule_snapshot(41, generation, key, rule.clone(), BTreeSet::from([2, 4])).unwrap();
            let mut stale = original.clone();
            original.apply_at(41, Edit::Rename(key, "Concurrent name"), &path, crate::store::write_private).unwrap();
            assert_eq!(stale.commit_at(41, planned, &path, |_, _| panic!("conflict wrote data")), Err(Error::Stale));
            assert_eq!(stale.groups()[0].name, "Shelf");
            let mut fresh = Shelf::decode(41, std::fs::read(&path)).unwrap();
            let planned = fresh.title_rule_snapshot(41, fresh.generation(), key, rule, BTreeSet::from([2, 4])).unwrap();
            assert_eq!(fresh.commit_at(41, planned.clone(), &path, |_, _| Ok(())), Err(Error::Storage));
            assert!(fresh.title_rule(key).is_none());
            fresh.commit_at(41, planned, &path, crate::store::write_private).unwrap();
            assert_eq!(fresh.groups()[0], Entry { name: "Concurrent name".into(), games: BTreeSet::from([2, 4]) });
            assert_eq!(fresh.title_rule(key).unwrap().query(), "War");
            assert_eq!(Shelf::decode(41, std::fs::read(&path)).unwrap(), fresh);
            assert_eq!(fresh.edited(41, Edit::Set(key, 9, true)), Err(Error::Stale));
            let renamed = fresh.edited(41, Edit::Rename(key, "Renamed")).unwrap();
            assert_eq!(renamed.title_rule(key), fresh.title_rule(key));
            assert!(renamed.edited(41, Edit::Delete(key)).unwrap().title_rule(key).is_none());
        }

        #[test]
        fn w09_create_preview_validates_account_generation_name_and_members() {
            let initial = empty(41);
            let ids = [7, 9].into_iter().collect();
            assert_eq!(initial.validate_create(42, 0, "New", &ids), Err(Error::Account));
            assert_eq!(initial.validate_create(41, 1, "New", &ids), Err(Error::Stale));
            assert_eq!(initial.validate_create(41, 0, "New", &Default::default()), Err(Error::Stale));
            assert_eq!(initial.validate_create(41, 0, "New", &[0, 7].into_iter().collect()), Err(Error::Stale));
            assert_eq!(initial.validate_create(41, 0, " ", &ids), Err(Error::Name));
            assert!(initial.validate_create(41, 0, " New ", &ids).is_ok());
            let next = initial.edited(41, Edit::CreateMany("New", vec![7, 9])).unwrap();
            assert_eq!(next.validate_create(41, next.generation(), " new ", &ids), Err(Error::Duplicate));
            assert_eq!(next.validate_create(41, 0, "Other", &ids), Err(Error::Stale));
            assert_eq!(next.groups()[0].games, ids);
        }

        #[test]
        fn w09_write_return_without_exact_readback_is_not_success() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("shelf.json");
            let mut shelf = empty(41);
            let initial = shelf.clone();
            assert_eq!(shelf.apply_at(41, Edit::CreateMany("New", vec![7, 9]), &path, |_, _| Ok(())), Err(Error::Storage));
            assert_eq!(shelf, initial);
            assert!(!path.exists());
            let wrong = empty(41).edited(41, Edit::CreateMany("Other", vec![9])).unwrap();
            assert_eq!(shelf.apply_at(41, Edit::CreateMany("New", vec![7, 9]), &path, |p, _| {
                crate::store::write_private(p, &serde_json::to_vec(&wrong).unwrap())
            }), Err(Error::Storage));
            assert_eq!(shelf, initial);
            assert_eq!(Shelf::decode(41, std::fs::read(&path)).unwrap(), wrong);
            // Retry after explicit reload and validation is one new write.
            let mut reloaded = Shelf::decode(41, std::fs::read(&path)).unwrap();
            reloaded.apply_at(41, Edit::CreateMany("New", vec![7, 9]), &path, crate::store::write_private).unwrap();
            assert_eq!(reloaded.groups()[1].games, [7, 9].into_iter().collect());
            assert_eq!(Shelf::decode(41, std::fs::read(&path)).unwrap(), reloaded);
        }

        #[test]
        fn edit_is_account_scoped_and_does_not_normalize_away_hidden_members() {
            let a = empty(41).edited(41, Edit::Create("  周末游戏  ", 7)).unwrap();
            assert_eq!(a.groups()[0].name, "周末游戏");
            assert_eq!(a.edited(42, Edit::Set(64, 7, false)), Err(Error::Account));
            assert_eq!(Shelf::decode(42, Ok(serde_json::to_vec(&a).unwrap())), Err(Error::Account));
            assert!(empty(42).groups().is_empty());
            let mut a = a;
            for id in [8, 9, 99, 9] { a = a.edited(41, Edit::Set(64, id, true)).unwrap(); }
            let b = a.edited(41, Edit::Set(64, 7, false)).unwrap();
            assert_eq!(b.groups()[0].games, [8,9,99].into_iter().collect());
            assert_eq!(b.edited(41, Edit::Set(64, 7, false)).unwrap(), b);
            assert_eq!(Shelf::decode(41, Ok(serde_json::to_vec(&b).unwrap())).unwrap(), b);
        }

        #[test]
        fn rename_delete_and_recreate_keep_identity_and_full_membership() {
            let a = Shelf::decode(41, Ok(br#"{"owner":41,"groups":[{"name":"A","games":[7,9,99]},{"name":"B","games":[99]}]}"#.to_vec())).unwrap();
            assert_eq!(a.edited(42, Edit::Delete(0)), Err(Error::Account));
            assert_eq!(a.edited(41, Edit::Rename(0, " b ")), Err(Error::Duplicate));
            assert_eq!(a.edited(41, Edit::Rename(0, " A ")).unwrap(), a);
            let b = a.edited(41, Edit::Rename(0, " 周末 ")).unwrap();
            assert_eq!(b.groups()[0].games, a.groups()[0].games);
            assert_eq!(b.groups()[0].name, "周末");
            let c = b.edited(41, Edit::Delete(0)).unwrap();
            assert_eq!(c.id(0), 1);
            assert_eq!(c.groups()[0], a.groups()[1]);
            assert_eq!(c.edited(41, Edit::Delete(0)), Err(Error::Stale));
            let d = c.edited(41, Edit::Create("A", 7)).unwrap();
            assert_ne!(d.id(1), 0);
            assert_eq!(Shelf::decode(41, Ok(serde_json::to_vec(&d).unwrap())).unwrap(), d);
        }

        #[test]
        fn rename_at_limit_allows_case_change_but_rejects_invalid_names_and_ids() {
            let mut a = empty(1);
            for i in 0..MAX_SHELVES { a = a.edited(1, Edit::Create(&format!("Name {i}"), 7)).unwrap(); }
            assert_eq!(a.edited(1, Edit::Create("extra", 8)), Err(Error::Limit));
            let b = a.edited(1, Edit::Rename(64, "name 0")).unwrap();
            assert_eq!(b.groups()[0].name, "name 0");
            assert_eq!(b.edited(1, Edit::Rename(64, &"字".repeat(MAX_NAME_CHARS + 1))), Err(Error::Name));
            assert!(b.edited(1, Edit::Rename(64, &"字".repeat(MAX_NAME_CHARS))).is_ok());
            let mut c = b.edited(1, Edit::Delete(64)).unwrap().edited(1, Edit::Create("extra", 8)).unwrap();
            c.ids[1] = c.ids[0];
            assert_eq!(Shelf::decode(1, Ok(serde_json::to_vec(&c).unwrap())), Err(Error::Storage));
        }

        #[test]
        fn invalid_names_owners_and_damaged_snapshots_fail_closed() {
            let a = empty(1).edited(1, Edit::Create("测试 A", 1)).unwrap();
            assert_eq!(a.edited(1, Edit::Create("测试 a", 2)), Err(Error::Duplicate));
            for n in [" ", "a\nb", &"名".repeat(MAX_NAME_CHARS + 1)] {
                assert_eq!(a.edited(1, Edit::Create(n, 2)), Err(Error::Name));
            }
            assert_eq!(Shelf::decode(0, Ok(vec![])), Err(Error::Account));
            assert_eq!(Shelf::decode(1, Ok(b"broken".to_vec())), Err(Error::Storage));
            assert_eq!(a.edited(1, Edit::Set(99, 1, false)), Err(Error::Stale));
            let empty_group = a.edited(1, Edit::Set(64, 1, false)).unwrap();
            assert_eq!(empty_group.groups().len(), 1);
            assert!(empty_group.groups()[0].games.is_empty());
        }

        #[test]
        fn atomic_membership_writes_once_preserves_id_and_refuses_stale_or_failed_writes() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("shelf.json");
            let write = crate::store::write_private;
            let mut first = empty(41);
            assert_eq!(first.apply_at(41, Edit::CreateMany("Empty", vec![]), &path, write), Err(Error::Stale));
            assert!(!path.exists());
            first.apply_at(41, Edit::CreateMany("Unique", vec![10, 20]), &path, write).unwrap();
            let id = first.id(0);
            let mut reader = first.clone();
            let mut writes = 0;
            first.apply_at(41, Edit::ReplaceMembers(id, [20, 30].into_iter().collect()), &path, |p, bytes| {
                writes += 1;
                write(p, bytes)
            }).unwrap();
            assert_eq!(writes, 1);
            assert_eq!(first.id(0), id);
            assert_eq!(first.groups()[0].games, [20, 30].into_iter().collect());
            assert_eq!(first.generation, reader.generation + 1);
            assert_eq!(reader.apply_at(41, Edit::Delete(id), &path, |_, _| panic!("stale writer")), Err(Error::Stale));
            first.apply_at(41, Edit::ReplaceMembers(id, [10, 20].into_iter().collect()), &path, write).unwrap();
            assert_eq!(first.groups(), reader.groups()); // same row after ABA
            assert_eq!(reader.apply_at(41, Edit::Delete(id), &path, |_, _| panic!("ABA writer")), Err(Error::Stale));

            let snapshot = first.clone();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(first.apply_at(41, Edit::ReplaceMembers(id, [40].into_iter().collect()), &path,
                |_, _| Err(io::Error::other("test write failure"))), Err(Error::Storage));
            assert_eq!(first, snapshot);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            first.apply_at(41, Edit::ReplaceMembers(id, [10, 20].into_iter().collect()), &path,
                |_, _| panic!("no-op wrote")).unwrap();
            assert_eq!(first, snapshot);

            first.apply_at(41, Edit::ReplaceMembers(id, Default::default()), &path, write).unwrap();
            let again = Shelf::decode(41, std::fs::read(&path)).unwrap();
            assert_eq!(again.id(0), id);
            assert!(again.groups()[0].games.is_empty());
            assert_eq!(again, first);
            first.apply_at(41, Edit::Delete(id), &path, write).unwrap();
            assert!(Shelf::decode(41, std::fs::read(&path)).unwrap().groups().is_empty());
        }

        #[test]
        fn m29p_typed_shortcut_membership_never_aliases_steam_or_other_source() {
            let mut shelf = empty(41).edited(41, Edit::Create("Mixed", 7)).unwrap();
            let key = shelf.id(0);
            let steam = Member::Steam(7);
            let a = Member::Shortcut { owner:41, app_id:7, source:ShortcutSource::UserImport, entity:"a".repeat(64) };
            let b = Member::Shortcut { owner:41, app_id:7, source:ShortcutSource::Plugin, entity:"a".repeat(64) };
            let c = Member::Shortcut { owner:41, app_id:7, source:ShortcutSource::Plugin, entity:"b".repeat(64) };
            for item in [&a,&b,&c] { shelf = shelf.edited(41, Edit::SetShortcut(key,item.clone(),true)).unwrap(); }
            assert_eq!(shelf.members(key).unwrap(), [steam.clone(),a.clone(),b.clone(),c.clone()].into_iter().collect());
            assert_eq!(shelf.native_member_ids(key).unwrap(), [7].into_iter().collect());
            let removed=shelf.edited(41, Edit::SetShortcut(key,b.clone(),false)).unwrap();
            assert_eq!(removed.members(key).unwrap(), [steam.clone(),a.clone(),c.clone()].into_iter().collect());
            assert_eq!(removed.generation(),shelf.generation()+1);
            assert!(removed.edited(42,Edit::SetShortcut(key,b.clone(),true)).is_err());
            assert!(removed.edited(41,Edit::SetShortcut(key,steam,false)).is_err());
            assert!(removed.edited(41,Edit::SetShortcut(key+1,b,true)).is_err());
        }

        #[test]
        fn batch_set_many_and_create_many_update_in_single_generation() {
            let ids: Vec<AppId> = (1..=191).collect();
            let a = empty(1).edited(1, Edit::CreateMany("PCGW · DLSS SR", ids.clone())).unwrap();
            assert_eq!(a.groups().len(), 1);
            assert_eq!(a.groups()[0].games.len(), 191);
            assert_eq!(a.generation, 1);
            let key = a.id(0);
            let b = a.edited(1, Edit::SetMany(key, vec![192, 193, 1])).unwrap();
            assert_eq!(b.groups()[0].games.len(), 193);
            assert_eq!(b.generation, 2);
            assert_eq!(b.edited(1, Edit::SetMany(key, vec![0, 5])), Err(Error::Stale));
        }

        #[test]
        fn p08_canonical_name_prevents_whitespace_and_invisible_duplicate_shelves() {
            assert_eq!(canonical_name("  Steam   Deck\u{3000}Verified "), "steam deck verified");
            let a = empty(41).edited(41, Edit::CreateMany("Steam  Deck", vec![10, 20])).unwrap();
            let id = a.id(0);
            // Whitespace-variant or full-width-space duplicates must be rejected so P08 replay stays unambiguous.
            assert_eq!(a.edited(41, Edit::Create("Steam Deck", 30)), Err(Error::Duplicate));
            assert_eq!(a.edited(41, Edit::CreateMany("steam\u{3000}deck", vec![30])), Err(Error::Duplicate));
            // Invisible BiDi / zero-width spoofing names are rejected on create and rename.
            for bad in ["Steam\u{200b}Deck", "DLSS\u{202e}SR", "\u{feff}FSR"] {
                assert_eq!(a.edited(41, Edit::Create(bad, 30)), Err(Error::Name));
                assert_eq!(a.edited(41, Edit::Rename(id, bad)), Err(Error::Name));
            }
            // Normalizing a shelf's own spacing via Rename is allowed, while colliding with a sibling is refused.
            let b = a.edited(41, Edit::Rename(id, "Steam Deck")).unwrap();
            assert_eq!(b.groups()[0].name, "Steam Deck");
            let c = b.edited(41, Edit::Create("PCGW · FSR 3", 40)).unwrap();
            let fsr_id = c.id(1);
            assert_eq!(c.edited(41, Edit::Rename(fsr_id, "steam   deck")), Err(Error::Duplicate));
        }

        #[test]
        fn p08_repeat_import_set_many_is_zero_write_idempotent_and_detects_stale_disk() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("p08-shelf.json");
            let write = crate::store::write_private;
            let mut shelf = empty(718);
            shelf.apply_at(718, Edit::CreateMany("Deck Verified", vec![10, 20, 30, 10]), &path, write).unwrap();
            let id = shelf.id(0);
            let mut stale = shelf.clone();
            let gen_before = shelf.generation;
            let bytes_before = std::fs::read(&path).unwrap();

            // Re-importing identical / subset / empty additions must perform zero writes and keep generation intact.
            for replay in [vec![], vec![10, 30], vec![20, 20, 10]] {
                shelf
                    .apply_at(718, Edit::SetMany(id, replay), &path, |_, _| panic!("idempotent replay wrote"))
                    .unwrap();
                assert_eq!(shelf.generation, gen_before);
                assert_eq!(std::fs::read(&path).unwrap(), bytes_before);
            }

            // Adding one new member writes once; stale reader's no-op replay must still detect stale disk state.
            let mut writes = 0usize;
            shelf
                .apply_at(718, Edit::SetMany(id, vec![30, 40]), &path, |p, b| {
                    writes += 1;
                    write(p, b)
                })
                .unwrap();
            assert_eq!(writes, 1);
            assert_eq!(shelf.groups()[0].games, [10, 20, 30, 40].into_iter().collect());
            assert_eq!(
                stale.apply_at(718, Edit::SetMany(id, vec![]), &path, |_, _| panic!("stale replay wrote")),
                Err(Error::Stale)
            );
        }

        #[test]
        fn p08_multi_category_tech_shelves_stay_isolated_from_steam_cloud_diff() {
            let mut shelf = empty(718);
            shelf = shelf.edited(718, Edit::CreateMany("Deck Verified", vec![10, 20])).unwrap();
            shelf = shelf.edited(718, Edit::CreateMany("Upscaling · DLSS SR", vec![20, 30])).unwrap();
            shelf = shelf.edited(718, Edit::CreateMany("Runtime · Linux Native", vec![40])).unwrap();
            assert_eq!(shelf.groups().len(), 3);
            let deck_id = shelf.id(0);
            let dlss_id = shelf.id(1);
            let native_id = shelf.id(2);

            // Editing one category shelf never mutates sibling category memberships or IDs.
            let updated = shelf.edited(718, Edit::ReplaceMembers(dlss_id, [30, 50].into_iter().collect())).unwrap();
            assert_eq!(updated.id(0), deck_id);
            assert_eq!(updated.id(1), dlss_id);
            assert_eq!(updated.id(2), native_id);
            assert_eq!(updated.groups()[0].games, [10, 20].into_iter().collect());
            assert_eq!(updated.groups()[1].games, [30, 50].into_iter().collect());
            assert_eq!(updated.groups()[2].games, [40].into_iter().collect());

            // Even if a Tech collection key were ever inserted into a Steam Collections map,
            // safe_cloud_diff holds it and guard_cloud_upload refuses writing it back to Steam.
            let base = super::super::Collections::new();
            let mut local = super::super::Collections::new();
            local.insert("uc-tech-dlss".into(), Entry { name: "Upscaling · DLSS SR".into(), games: [30, 50].into() });
            local.insert("favorite".into(), Entry { name: String::new(), games: [10].into() });
            let (writes, deletes, held) = super::super::safe_cloud_diff(&base, &local);
            assert!(held);
            assert!(deletes.is_empty());
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0].0, "favorite");
            assert!(super::super::guard_cloud_upload(
                &[("uc-tech-dlss".into(), Entry { name: "Upscaling · DLSS SR".into(), games: [30, 50].into() })],
                &[]
            ).is_err());
        }

        #[test]
        fn p08_02_local_shelf_decode_rejects_whitespace_duplicates_and_invisible_names_and_counts_hidden_cleanly() {
            // Disk snapshot with whitespace-variant duplicate shelf names must fail closed.
            let dup_ws = br#"{"owner":41,"groups":[{"name":"Steam  Deck","games":[10]},{"name":"steam deck","games":[20]}]}"#;
            assert_eq!(Shelf::decode(41, Ok(dup_ws.to_vec())), Err(Error::Storage));

            // Disk snapshot with invisible-only shelf name must fail closed.
            let invisible_only = "{\"owner\":41,\"groups\":[{\"name\":\"\u{200b}\u{feff}\",\"games\":[10]}]}";
            assert_eq!(Shelf::decode(41, Ok(invisible_only.as_bytes().to_vec())), Err(Error::Storage));

            // Overlapping shelves + hidden members count accurately without double-counting.
            let mut shelf = empty(41);
            shelf = shelf.edited(41, Edit::CreateMany("Deck Verified", vec![10, 20, 30])).unwrap();
            shelf = shelf.edited(41, Edit::CreateMany("DLSS SR", vec![20, 30, 40])).unwrap();
            let hidden = [20, 99].into_iter().collect();
            // Unique shelf apps = {10, 20, 30, 40}; hidden overlap = {20} (1); visible = {10, 30, 40} (3).
            assert_eq!(shelf.count_visible_members(&hidden), (3, 1));
        }
        #[test]
        fn m53a_legacy_visually_same_shelf_blocks_new_collision_without_touching_existing_ids() {
            let raw="{\"owner\":41,\"groups\":[{\"name\":\"Steam\u{200b} Deck\",\"games\":[10]},{\"name\":\"Other\",\"games\":[20,21]}]}";
            let shelf=Shelf::decode(41,Ok(raw.as_bytes().to_vec())).unwrap();
            let first=shelf.id(0);let second=shelf.id(1);
            assert_eq!(shelf.groups()[0].name,"Steam\u{200b} Deck");
            assert_eq!(shelf.edited(41,Edit::Rename(second,"Steam Deck")),Err(Error::Duplicate));
            assert_eq!(shelf.edited(41,Edit::Create("Steam Deck",30)),Err(Error::Duplicate));
            assert_eq!(shelf.edited(41,Edit::CreateMany("Steam Deck",vec![30,40])),Err(Error::Duplicate));
            let m=BTreeSet::from([Member::Steam(30)]);
            assert_eq!(shelf.create_members_snapshot(41,shelf.generation(),"Steam Deck",&m),Err(Error::Duplicate));
            let rule=FacetRule::new([2].into(),Default::default(),Default::default()).unwrap();
            assert_eq!(shelf.validate_facet_create(41,shelf.generation(),"Steam Deck",&rule),Err(Error::Duplicate));
            let old_target=shelf.rename_target(41,second).unwrap();
            let renamed=shelf.edited(41,Edit::Rename(first,"Recovered")).unwrap();
            let added=renamed.edited(41,Edit::Set(second,30,true)).unwrap();
            let removed=added.edited(41,Edit::Set(second,20,false)).unwrap();
            assert_ne!(removed.rename_target(41,second).unwrap(),old_target);
            let final_shelf=removed.edited(41,Edit::Rename(second,"Steam Deck")).unwrap();
            assert_eq!(final_shelf.id(0),first);assert_eq!(final_shelf.id(1),second);
            assert_eq!(final_shelf.groups()[0].games,[10].into());
            assert_eq!(final_shelf.groups()[1].games,[21,30].into());
            assert_eq!(final_shelf.generation(),shelf.generation()+4);
            assert_eq!(Shelf::decode(41,Ok(serde_json::to_vec(&final_shelf).unwrap())).unwrap(),final_shelf);
        }

        #[test]
        fn m53a_historical_invisible_collision_is_readable_and_repair_by_exact_id_is_safe() {
            // Existing old snapshots are not rewritten, merged or deleted merely
            // because their display-equivalent labels collide.
            let raw="{\"owner\":41,\"groups\":[{\"name\":\"Steam\u{200b} Deck\",\"games\":[10]},{\"name\":\"Steam Deck\",\"games\":[20]}]}";
            let shelf=Shelf::decode(41,Ok(raw.as_bytes().to_vec())).unwrap();
            let a=shelf.id(0);let b=shelf.id(1);
            assert_eq!(shelf.edited(41,Edit::Rename(a,"Steam Deck")),Err(Error::Duplicate));
            let next=shelf.edited(41,Edit::Rename(a,"Recovered")).unwrap();
            let next=next.edited(41,Edit::Set(a,11,true)).unwrap();
            assert_eq!(next.id(0),a);assert_eq!(next.id(1),b);
            assert_eq!(next.groups()[0].games,[10,11].into());
            assert_eq!(next.groups()[1].games,[20].into());
            assert_eq!(next.groups()[1].name,"Steam Deck");
        }

    }
}
