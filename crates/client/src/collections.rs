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
//! on either side since then both survive; after that, anything this PC
//! changes is uploaded.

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
            (None, Some(l), Some(r)) => Some(Entry { name: if l.name.is_empty() { r.name.clone() } else { l.name.clone() }, games: l.games.union(&r.games).copied().collect() }),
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
    let held = !delete.is_empty() || save.iter().any(|(id, _)| !writable_system_key(id));
    save.retain(|(id, _)| writable_system_key(id));
    // The two writable system rows can be updated, but never deleted.
    (save, Vec::new(), held)
}

/// Authoritative transport boundary, including stale or directly queued commands.
/// Reject a mixed unsafe command atomically; the normal planner splits it first.
fn guard_cloud_upload(save: &[(String, Entry)], delete: &[String]) -> Result<(), String> {
    if !delete.is_empty() || save.iter().any(|(id, _)| !writable_system_key(id)) {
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
    use proto::webui::*;
    guard_cloud_upload(save, delete)?;
    if save.is_empty() && delete.is_empty() { return Ok(()); }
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
    let req = CCloudConfigStoreUploadRequest { data: vec![CCloudConfigStoreNamespaceData { enamespace: Some(NAMESPACE), version: data.and_then(|d| d.version), entries, horizon: None }] };
    conn.call::<_, CCloudConfigStoreUploadResponse>("CloudConfigStore.Upload#1", &req).await.map_err(|e| e.to_string())?;
    Ok(())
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
}


/// Local-only collections. These never enter the Steam three-way merge.
/// The private envelope deliberately cannot be passed to save() or diff().
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub mod local {
    use super::{AppId, Entry};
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
    }

    #[derive(Debug, PartialEq, Eq)]
    pub enum Error { Account, Name, Duplicate, Limit, Stale, Busy, Storage }

    const MAX_NAME_CHARS: usize = 128;
    const MAX_SHELVES: usize = 256;
    const LEGACY_ID_BASE: u64 = 64;

    pub enum Edit<'a> {
        Create(&'a str, AppId),
        CreateMany(&'a str, Vec<AppId>),
        Set(u64, AppId, bool),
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

    fn has_invisible_format_char(name: &str) -> bool {
        name.chars().any(|c| {
            matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
            )
        })
    }

    fn valid(name: &str) -> bool {
        !name.is_empty()
            && name.trim() == name
            && name.chars().count() <= MAX_NAME_CHARS
            && !name.chars().any(char::is_control)
    }

    fn valid_edit_name(name: &str) -> bool {
        valid(name) && !has_invisible_format_char(name)
    }

    impl Shelf {
        pub fn groups(&self) -> &[Entry] { &self.groups }

        fn path(owner: u64) -> std::path::PathBuf {
            crate::store::config_dir().join(format!("local-collections-{owner}.json"))
        }

        fn decode(owner: u64, input: io::Result<Vec<u8>>) -> Result<Self, Error> {
            if owner == 0 { return Err(Error::Account); }
            let mut data: Shelf = match input {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Shelf { owner, groups: vec![], ids: vec![], generation: 0 },
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?,
                Err(_) => return Err(Error::Storage),
            };
            if data.owner != owner { return Err(Error::Account); }
            let mut names = std::collections::BTreeSet::new();
            if data.groups.len() > MAX_SHELVES || data.groups.iter().any(|g|
                !valid(&g.name) || !names.insert(g.name.to_lowercase()) || g.games.contains(&0)) {
                return Err(Error::Storage);
            }
            if data.generation == 0 && data.ids.is_empty() {
                data.ids = (0..data.groups.len() as u64).collect();
            }
            let mut seen = std::collections::BTreeSet::new();
            if data.ids.len() != data.groups.len() || data.ids.iter().any(|&id|
                !seen.insert(id) || id >= LEGACY_ID_BASE && id - LEGACY_ID_BASE >= data.generation) {
                return Err(Error::Storage);
            }
            Ok(data)
        }

        pub fn load(owner: u64) -> Result<Self, Error> {
            if owner == 0 { return Err(Error::Account); }
            Self::decode(owner, std::fs::read(Self::path(owner)))
        }

        pub fn id(&self, index: usize) -> u64 { self.ids[index] }

        fn index(&self, id: u64) -> Result<usize, Error> {
            self.ids.iter().position(|&key| key == id).ok_or(Error::Stale)
        }

        fn edited(&self, owner: u64, edit: Edit<'_>) -> Result<Self, Error> {
            if owner == 0 || owner != self.owner { return Err(Error::Account); }
            let mut next = self.clone();
            match edit {
                Edit::Create(_, 0) | Edit::Set(_, 0, _) => return Err(Error::Stale),
                Edit::Create(raw, id) => {
                    let name = raw.trim();
                    if !valid_edit_name(name) { return Err(Error::Name); }
                    let key_name = canonical_name(name);
                    if next.groups.iter().any(|g| canonical_name(&g.name) == key_name) {
                        return Err(Error::Duplicate);
                    }
                    if next.groups.len() >= MAX_SHELVES { return Err(Error::Limit); }
                    next.ids.push(self.generation.checked_add(LEGACY_ID_BASE).ok_or(Error::Storage)?);
                    next.groups.push(Entry { name: name.into(), games: [id].into_iter().collect() });
                }
                Edit::CreateMany(raw, ids) => {
                    if ids.is_empty() || ids.contains(&0) { return Err(Error::Stale); }
                    let name = raw.trim();
                    if !valid_edit_name(name) { return Err(Error::Name); }
                    let key_name = canonical_name(name);
                    if next.groups.iter().any(|g| canonical_name(&g.name) == key_name) {
                        return Err(Error::Duplicate);
                    }
                    if next.groups.len() >= MAX_SHELVES { return Err(Error::Limit); }
                    next.ids.push(self.generation.checked_add(LEGACY_ID_BASE).ok_or(Error::Storage)?);
                    next.groups.push(Entry { name: name.into(), games: ids.into_iter().collect() });
                }
                Edit::Rename(key, raw) => {
                    let index = self.index(key)?;
                    let name = raw.trim();
                    if !valid_edit_name(name) { return Err(Error::Name); }
                    let key_name = canonical_name(name);
                    if self.groups.iter().enumerate().any(|(i,g)| i != index && canonical_name(&g.name) == key_name) {
                        return Err(Error::Duplicate);
                    }
                    next.groups[index].name = name.into();
                }
                Edit::Delete(key) => {
                    let index = self.index(key)?;
                    next.ids.remove(index);
                    next.groups.remove(index);
                }
                Edit::Set(key, id, add) => {
                    let entry = &mut next.groups[self.index(key)?];
                    if add { entry.games.insert(id); } else { entry.games.remove(&id); }
                }
                Edit::ReplaceMembers(key, ids) => {
                    if ids.contains(&0) { return Err(Error::Stale); }
                    next.groups[self.index(key)?].games = ids;
                }
                Edit::SetMany(key, ids) => {
                    if ids.contains(&0) { return Err(Error::Stale); }
                    let entry = &mut next.groups[self.index(key)?];
                    for id in ids {
                        entry.games.insert(id);
                    }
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

        pub fn apply(&mut self, owner: u64, edit: Edit<'_>) -> Result<(), Error> {
            self.apply_at(owner, edit, &Self::path(owner), crate::store::write_private)
        }

        fn apply_at(
            &mut self, owner: u64, edit: Edit<'_>, path: &std::path::Path,
            write: impl FnOnce(&std::path::Path, &[u8]) -> io::Result<()>,
        ) -> Result<(), Error> {
            let next = self.edited(owner, edit)?;
            let _lock = Self::lock(path)?;
            if Self::decode(owner, std::fs::read(path))? != *self { return Err(Error::Stale); }
            if next == *self { return Ok(()); }
            let bytes = serde_json::to_vec(&next).map_err(|_| Error::Storage)?;
            write(path, &bytes).map_err(|_| Error::Storage)?;
            *self = next;
            REVISION.fetch_add(1, Ordering::Release);
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        fn empty(owner: u64) -> Shelf {
            Shelf::decode(owner, Err(io::Error::from(io::ErrorKind::NotFound))).unwrap()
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
    }
}
