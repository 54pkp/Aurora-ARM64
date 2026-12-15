//! What offline mode needs, kept on disk per account (under
//! `<config>/offline/<account id>/`), like Steam's own client does:
//!
//! - `account.json`: the last successful sign-in (name, avatar, country,
//!   owned apps from PICS with launch options and cloud settings, friends).
//! - `playtime.json`: play sessions while not connected to Steam.
//! - `cloud-pending.json`: games whose saves still need uploading.
//! - `stats/<app>.json`: a game's stats and achievements, with changes made
//!   offline that still need sending.
//!
//! Nothing here is a credential; refresh tokens live in the OS credential
//! store (or `0600` fallback file).

use crate::ipc::protocol::Stats;
use model::{AppId, OwnedApp, Persona, Relationship, SteamId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Send play time and stats recorded offline to Steam once back online
/// (`Player.RecordDisconnectedPlaytime`, `ClientStoreUserStats2`), as
/// Steam's own client does.
pub const SEND_TO_STEAM: bool = true;

pub(crate) fn dir(steam_id: SteamId) -> PathBuf {
    crate::store::config_dir().join("offline").join(model::account_id(steam_id).to_string())
}

pub(crate) fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Write through a private (0600) unique temporary file so a crash never leaves half a file.
pub(crate) fn write<T: Serialize>(path: &Path, value: &T) {
    let Ok(json) = serde_json::to_string(value) else { return };
    if let Err(e) = crate::store::write_private(path, json.as_bytes()) {
        tracing::warn!("offline data could not be saved ({:?})", e.kind());
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The last successful sign-in, enough to show the library offline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountCache {
    pub steam_id: SteamId,
    pub account: String,
    #[serde(default)]
    pub persona_name: String,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    #[serde(default)]
    pub country: String,
    pub apps: Vec<OwnedApp>,
    #[serde(default)]
    pub friends: Vec<(SteamId, Relationship)>,
    /// Friends' names and avatars (their status isn't kept: it's unknown offline).
    #[serde(default)]
    pub personas: Vec<Persona>,
    /// Unix seconds of the snapshot.
    pub saved: u64,
}

impl AccountCache {
    fn belongs_to(&self, owner: SteamId) -> bool {
        owner != 0 && self.steam_id == owner && self.saved != 0
            && !self.account.trim().is_empty()
    }

    fn matches_name(&self, expected: &str) -> bool {
        // Same account-name comparison as store::find. A persona name can change.
        self.account.eq_ignore_ascii_case(expected)
    }
}

fn decode_account(owner: SteamId, text: &str) -> Option<AccountCache> {
    // Structs may deserialize from positional arrays too. A snapshot must
    // explicitly name its owner, account, apps (possibly []) and timestamp.
    if !text.trim_start().starts_with('{') { return None; }
    let cache: AccountCache = serde_json::from_str(text).ok()?;
    cache.belongs_to(owner).then_some(cache)
}

pub fn load_account(steam_id: SteamId) -> Option<AccountCache> {
    if steam_id == 0 { return None; }
    let text = std::fs::read_to_string(dir(steam_id).join("account.json")).ok()?;
    decode_account(steam_id, &text)
}

pub(super) fn load_account_for(steam_id: SteamId, account: &str) -> Option<AccountCache> {
    load_account(steam_id).filter(|cache| cache.matches_name(account))
}

pub fn save_account(cache: &AccountCache) {
    // Keep the existing public entry point conservative. Only the session
    // can attest that an empty library came from a completed online refresh.
    if !cache.apps.is_empty() { save_confirmed_account(cache, snapshot_number(), &Default::default()); }
}

fn can_replace(cache: &AccountCache, text: &str) -> bool {
    // Ownership is the full id, not the 32-bit directory name. Check just
    // the header on regular refreshes without allocating another library.
    #[derive(Deserialize)]
    struct Owner { steam_id: SteamId, account: String, saved: u64 }

    if cache.apps.is_empty() {
        return decode_account(cache.steam_id, text).is_some_and(|old|
            old.matches_name(&cache.account) && old.apps.is_empty() && old.saved <= cache.saved);
    }
    text.trim_start().starts_with('{') && serde_json::from_str::<Owner>(text).is_ok_and(|old|
        old.steam_id == cache.steam_id && cache.matches_name(&old.account) && old.saved <= cache.saved)
}

fn snapshot_number() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn save_online_snapshot(cache: AccountCache, gaps: std::sync::Arc<crate::pics::Gaps>) {
    // Assign before scheduling. Blocking tasks may start in reverse order
    // and the historical on-disk timestamp has only second granularity.
    let order = snapshot_number();
    tokio::task::spawn_blocking(move || save_confirmed_account(&cache, order, &gaps));
}

fn publish_in_order(
    published: &mut BTreeMap<SteamId, u64>,
    owner: SteamId,
    order: u64,
    publish: impl FnOnce() -> bool,
) {
    if published.get(&owner).is_none_or(|last| order > *last) && publish() {
        published.insert(owner, order);
    }
}

fn save_confirmed_account(cache: &AccountCache, order: u64, gaps: &crate::pics::Gaps) {
    if !cache.belongs_to(cache.steam_id) { return; }
    let path = dir(cache.steam_id).join("account.json");
    let Ok(json) = serde_json::to_vec(cache) else { return };
    // Preserve unreadable, conflicting or newer snapshots. Never replace a
    // healthy nonempty library with an ambiguous empty result.
    static WRITES: std::sync::Mutex<BTreeMap<SteamId, u64>> = std::sync::Mutex::new(BTreeMap::new());
    let Ok(mut writes) = WRITES.lock() else { return };
    publish_in_order(&mut writes, cache.steam_id, order, || {
        match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(text) if can_replace(cache, &text) => {
                // Check under the existing publication lock, including delayed
                // writes for persona updates after a partial catalog refresh.
                if !gaps.is_empty() && !decode_account(cache.steam_id, &text)
                    .is_some_and(|old| gaps.preserves(&old.apps, &cache.apps))
                {
                    return false;
                }
            }
            _ => return false,
        }
        match crate::store::write_private(&path, &json) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("offline library could not be saved ({:?})", e.kind());
                false
            }
        }
    });
}

// A cached preview, an old response, or presence data alone must never
// turn into proof that an online library refresh completed.
#[derive(Default)]
pub(super) struct CacheRefresh {
    turn: u64,
    accepted: bool,
    ready: bool,
}

impl CacheRefresh {
    pub(super) fn begin(&mut self, accepted: bool) -> u64 {
        self.turn = self.turn.wrapping_add(1);
        self.accepted = accepted;
        self.ready = false;
        self.turn
    }

    pub(super) fn received(&mut self, turn: u64) -> bool {
        // Ignore late responses without revoking a newer successful refresh.
        if self.turn != turn || !self.accepted || self.ready {
            return false;
        }
        self.ready = true;
        true
    }

    pub(super) fn disconnected(&mut self) {
        self.accepted = false;
        self.ready = false;
    }

    pub(super) fn can_publish(&self, online: bool) -> bool {
        online && self.ready
    }
}

#[cfg(test)]
mod account_cache_tests {
    use super::{CacheRefresh, can_replace, decode_account};
    use serde_json::json;

    const OWNER: u64 = (1 << 32) + 17;

    #[test]
    fn detached_writes_in_the_same_second_keep_the_newest_success_for_each_owner() {
        use super::{publish_in_order, snapshot_number};
        let mut published = std::collections::BTreeMap::new();
        let older = snapshot_number();
        let newer = snapshot_number();
        publish_in_order(&mut published, OWNER, newer, || true);
        publish_in_order(&mut published, OWNER, older, || panic!("stale snapshot"));
        publish_in_order(&mut published, OWNER, newer, || panic!("duplicate"));
        publish_in_order(&mut published, OWNER, snapshot_number(), || false);
        publish_in_order(&mut published, OWNER + 1, older, || true);
        assert_eq!(published[&OWNER], newer);
        assert_eq!(published[&(OWNER + 1)], older);
    }

    #[test]
    fn historical_snapshot_and_explicit_empty_library_are_distinct_from_missing_data() {
        let mut row = json!({"steam_id":OWNER, "account":"Sample", "saved":1, "apps":[]});
        let empty = decode_account(OWNER, &row.to_string()).unwrap();
        assert!(empty.apps.is_empty() && empty.matches_name("sample"));
        assert!(!empty.matches_name("different"));
        row["apps"] = json!([{"app_id":42, "name":"Example", "kind":"game", "launch":[]}]);
        row["future"] = json!(true);
        let old = decode_account(OWNER, &row.to_string()).unwrap();
        assert_eq!(old.apps[0].app_id, 42);
        assert!(old.friends.is_empty() && old.persona_name.is_empty());
        for key in ["steam_id", "account", "apps", "saved"] {
            let mut missing = row.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(decode_account(OWNER, &missing.to_string()).is_none());
        }
    }

    #[test]
    fn malformed_or_wrong_owner_cannot_reuse_the_same_local_directory() {
        let row = json!({"steam_id":OWNER, "account":"Sample", "saved":1, "apps":[]});
        assert!(decode_account(OWNER + (1 << 32), &row.to_string()).is_none());
        for (field, bad) in [("steam_id", json!(0)), ("saved", json!(0)),
            ("account", json!("   ")), ("apps", json!(null)), ("apps", json!([{}]))] {
            let mut item = row.clone();
            item[field] = bad;
            assert!(decode_account(OWNER, &item.to_string()).is_none());
            assert!(decode_account(0, &item.to_string()).is_none());
        }
        for text in ["", "{}", "{", "null", "[4294967313,\"Sample\",\"\",null,\"\",[],[],[],1]"] {
            assert!(decode_account(OWNER, text).is_none());
        }
    }

    #[test]
    fn no_empty_result_or_stale_write_can_destroy_another_library() {
        let mut row = json!({"steam_id":OWNER, "account":"Sample", "saved":2, "apps":[]});
        let empty = decode_account(OWNER, &row.to_string()).unwrap();
        row["apps"] = json!([{"app_id":42, "name":"Example", "kind":"game", "launch":[]}]);
        let full = decode_account(OWNER, &row.to_string()).unwrap();
        assert!(!can_replace(&empty, &row.to_string()));
        assert!(can_replace(&full, &row.to_string()));
        for (field, value) in [("steam_id", json!(OWNER + (1 << 32))), ("account", json!("Other")), ("saved", json!(3))] {
            let mut previous = row.clone();
            previous[field] = value;
            assert!(!can_replace(&full, &previous.to_string()));
        }
    }

    #[test]
    fn only_the_current_confirmed_library_can_refresh_an_offline_snapshot() {
        let mut gate = CacheRefresh::default();
        assert!(!gate.can_publish(true));
        let failed = gate.begin(false);
        assert!(!gate.received(failed));
        assert!(!gate.can_publish(true));
        let old = gate.begin(true);
        let current = gate.begin(true);
        assert!(!gate.received(old));
        assert!(!gate.can_publish(true));
        assert!(gate.received(current));
        assert!(!gate.received(old));
        assert!(!gate.received(current));
        assert!(!gate.can_publish(false));
        assert!(gate.can_publish(true));
        gate.disconnected();
        assert!(!gate.received(current));
        assert!(!gate.can_publish(true));
        let after = gate.begin(true);
        assert!(!gate.can_publish(true));
        assert!(gate.received(after));
        assert!(!gate.received(current));
        assert!(gate.can_publish(true));
    }
}

/// One stretch of play while not connected to Steam.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaySession {
    pub app_id: AppId,
    /// Unix seconds.
    pub start: u64,
    pub seconds: u64,
    /// Played in offline mode (`false`: the connection dropped while playing).
    pub offline: bool,
    /// Sent to Steam since.
    #[serde(default)]
    pub reported: bool,
}

fn playtime_path(steam_id: SteamId) -> PathBuf {
    dir(steam_id).join("playtime.json")
}

pub fn play_sessions(steam_id: SteamId) -> Vec<PlaySession> {
    play_sessions_at(&playtime_path(steam_id))
}

fn play_sessions_at(path: &Path) -> Vec<PlaySession> {
    read(path).unwrap_or_default()
}

pub fn record_play(steam_id: SteamId, s: PlaySession) {
    record_play_at(&playtime_path(steam_id), s);
}

fn record_play_at(path: &Path, s: PlaySession) {
    if s.seconds == 0 {
        return;
    }
    let mut list = play_sessions_at(path);
    list.push(s);
    write(path, &list);
}

/// Mark these sessions as sent to Steam.
pub fn mark_reported(steam_id: SteamId, sent: &[PlaySession]) {
    mark_reported_at(&playtime_path(steam_id), sent);
}

fn mark_reported_at(path: &Path, sent: &[PlaySession]) {
    let mut list = play_sessions_at(path);
    for s in list.iter_mut() {
        if sent.iter().any(|x| x.app_id == s.app_id && x.start == s.start && x.seconds == s.seconds && x.offline == s.offline) {
            s.reported = true;
        }
    }
    write(path, &list);
}

/// Per game: (seconds played while not connected, of those not on Steam yet).
pub fn playtime_totals(sessions: &[PlaySession]) -> Vec<(AppId, u64, u64)> {
    let mut by_app: BTreeMap<AppId, (u64, u64)> = BTreeMap::new();
    for s in sessions {
        let e = by_app.entry(s.app_id).or_default();
        e.0 += s.seconds;
        if !s.reported {
            e.1 += s.seconds;
        }
    }
    by_app.into_iter().map(|(a, (total, pending))| (a, total, pending)).collect()
}

/// Games whose saves changed while offline: (app, install folder).
fn cloud_path(steam_id: SteamId) -> PathBuf {
    dir(steam_id).join("cloud-pending.json")
}

pub fn cloud_pending(steam_id: SteamId) -> Vec<(AppId, PathBuf)> {
    cloud_pending_checked(steam_id).unwrap_or_default()
}

pub(crate) fn cloud_pending_checked(steam_id: SteamId) -> Result<Vec<(AppId, PathBuf)>, &'static str> {
    let list = pending_checked(steam_id).map_err(|_| QUEUE_ERROR)?;
    Ok(list.into_iter().map(|p| (p.0, p.1)).collect())
}

// Keep the per-game caution for legacy records, but only list records
// with a full owner/app proof in settings. Project both from the same read.
pub(crate) fn pending_for_ui(owner: SteamId) -> Result<(Vec<AppId>, Vec<AppId>), &'static str> {
    let list = pending_checked(owner).map_err(|_| QUEUE_ERROR)?;
    Ok(pending_ids(owner, &list))
}

fn pending_ids(owner: SteamId, list: &[PendingSave]) -> (Vec<AppId>, Vec<AppId>) {
    let all = list.iter().map(|p| p.0).collect();
    let owned = list.iter().filter(|p| p.2.as_ref().is_some_and(|v| v.belongs(owner, p.0))).map(|p| p.0).collect();
    (all, owned)
}

// Keep reading old [app, path] records. A new record is an atomic
// [app, path, proof] tuple. There is no separate receipt to get out of
// step with its queue item, even if the client stops mid-write.
use crate::cloud::ownership::{PAUSED, Proof, QUEUE_ERROR};

#[derive(Serialize, Deserialize)]
struct PendingSave(AppId, PathBuf, #[serde(default, skip_serializing_if = "Option::is_none")] Option<Proof>);

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Claim {
    Absent,
    Legacy,
    Verified(Proof),
}

fn claim_in(list: &[PendingSave], owner: SteamId, app: AppId, dir: &Path) -> Result<Claim, &'static str> {
    let mut matching = list.iter().filter(|p| p.0 == app);
    let Some(row) = matching.next() else { return Ok(Claim::Absent) };
    if row.1 != dir || matching.next().is_some() || owner == 0 || app == 0 {
        return Err(QUEUE_ERROR);
    }
    match &row.2 {
        Some(proof) if proof.belongs(owner, app) => Ok(Claim::Verified(proof.clone())),
        Some(_) => Err(QUEUE_ERROR),
        None => Ok(Claim::Legacy),
    }
}

pub(crate) fn pending_claim(owner: SteamId, app: AppId, dir: &Path) -> Result<Claim, &'static str> {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    let list = pending_checked(owner).map_err(|_| QUEUE_ERROR)?;
    claim_in(&list, owner, app, dir)
}

pub(crate) fn pending_proof(owner: SteamId, app: AppId, dir: &Path) -> Result<Option<Proof>, &'static str> {
    match pending_claim(owner, app, dir)? {
        Claim::Absent => Ok(None),
        Claim::Verified(proof) if retry_cloud_pending(owner, app) => Ok(Some(proof)),
        _ => Err(PAUSED),
    }
}

pub(crate) fn stage_pending(
    owner: SteamId, app: AppId, dir: &Path, previous: Option<&Proof>, proof: Proof,
) -> Result<(), &'static str> {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    let mut list = pending_checked(owner).map_err(|_| QUEUE_ERROR)?;
    let expected = previous.cloned().map_or(Claim::Absent, Claim::Verified);
    if !proof.belongs(owner, app) || claim_in(&list, owner, app, dir)? != expected || !retry_cloud_pending(owner, app) {
        return Err(PAUSED);
    }
    list.retain(|p| p.0 != app);
    list.push(PendingSave(app, dir.to_path_buf(), Some(proof)));
    pending_write(owner, &list).map_err(|_| QUEUE_ERROR)
}

// A queue entry points at a live directory. After a local-only run that
// directory no longer represents the session which requested the upload.
// Keep the old queue (including its path) visible. A separate per-account
// marker suppresses unattended retries until a successful, authorized sync.
static CLOUD_QUEUE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn pending_checked(steam_id: SteamId) -> std::io::Result<Vec<PendingSave>> {
    match std::fs::read(cloud_path(steam_id)) {
        Ok(data) => decode_pending(steam_id, &data),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn decode_pending(owner: SteamId, data: &[u8]) -> std::io::Result<Vec<PendingSave>> {
    let list: Vec<PendingSave> = serde_json::from_slice(data).map_err(std::io::Error::other)?;
    // The directory is keyed by the low 32 bits. Reject a foreign or
    // malformed queue before touching even a different game in that file.
    let mut seen = std::collections::HashSet::new();
    if owner == 0 || list.iter().any(|p| p.0 == 0 || !seen.insert(p.0)
        || p.2.as_ref().is_some_and(|v| !v.belongs(owner, p.0)))
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(list)
}

fn pending_write(steam_id: SteamId, list: &[PendingSave]) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(list).map_err(std::io::Error::other)?;
    crate::store::write_private(&cloud_path(steam_id), &bytes)
}

fn hold_path(steam_id: SteamId, app_id: AppId) -> PathBuf {
    dir(steam_id).join(format!("cloud-pending-{app_id}.hold"))
}

fn retry_allowed(marker: std::io::Result<Vec<u8>>) -> bool {
    match marker {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(v) => v == b"clear",
    }
}

pub(crate) fn retry_cloud_pending(steam_id: SteamId, app_id: AppId) -> bool {
    retry_allowed(std::fs::read(hold_path(steam_id, app_id)))
}

pub(crate) fn hold_cloud_pending(steam_id: SteamId, app_id: AppId) -> std::io::Result<()> {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    if pending_checked(steam_id)?.iter().any(|p| p.0 == app_id && p.2.as_ref().is_none_or(|v| v.belongs(steam_id, app_id))) {
        crate::store::write_private(&hold_path(steam_id, app_id), b"held")?;
    }
    Ok(())
}

pub fn add_cloud_pending(steam_id: SteamId, app_id: AppId, install_dir: &Path) {
    if remember_unconfirmed(steam_id, app_id, install_dir).is_err() {
        tracing::warn!("Could not retain the pending cloud save.");
    }
}

pub(crate) fn remember_unconfirmed(steam_id: SteamId, app_id: AppId, install_dir: &Path) -> Result<(), &'static str> {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    let mut list = pending_checked(steam_id).map_err(|_| QUEUE_ERROR)?;
    if claim_in(&list, steam_id, app_id, install_dir)? == Claim::Absent {
        list.push(PendingSave(app_id, install_dir.to_path_buf(), None));
        pending_write(steam_id, &list).map_err(|_| QUEUE_ERROR)?;
    }
    crate::store::write_private(&hold_path(steam_id, app_id), b"held").map_err(|_| QUEUE_ERROR)
}

pub fn remove_cloud_pending(steam_id: SteamId, app_id: AppId) {
    let _ = finish_pending(steam_id, app_id, None);
}

pub(crate) fn complete_cloud_pending(steam_id: SteamId, app_id: AppId, dir: &Path, claim: &Claim) -> Result<(), &'static str> {
    finish_pending(steam_id, app_id, Some((dir, claim)))
}

fn finish_pending(steam_id: SteamId, app_id: AppId, expected: Option<(&Path, &Claim)>) -> Result<(), &'static str> {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    let mut list = pending_checked(steam_id).map_err(|_| QUEUE_ERROR)?;
    if let Some((dir, claim)) = expected {
        if &claim_in(&list, steam_id, app_id, dir)? != claim {
            return Err(PAUSED);
        }
    } else if list.iter().any(|p| p.0 == app_id && p.2.as_ref().is_some_and(|v| !v.belongs(steam_id, app_id))) {
        return Err(QUEUE_ERROR);
    }
    let before = list.len();
    list.retain(|p| p.0 != app_id);
    if list.len() != before {
        pending_write(steam_id, &list).map_err(|_| QUEUE_ERROR)?;
    }
    if !retry_cloud_pending(steam_id, app_id) {
        if let Err(e) = crate::store::write_private(&hold_path(steam_id, app_id), b"clear") {
            tracing::warn!("Cloud retry remains paused: {e}");
            return Err(QUEUE_ERROR);
        }
    }
    Ok(())
}

#[cfg(test)]
mod cloud_ownership {
    use super::*;

    #[test]
    fn legacy_records_are_visible_but_never_a_replay_grant() {
        let old = br#"[[7,"fixture-a"],[8,"fixture-b"]]"#;
        let list: Vec<PendingSave> = serde_json::from_slice(old).unwrap();
        assert!(matches!(claim_in(&list, 11, 7, Path::new("fixture-a")), Ok(Claim::Legacy)));
        assert!(claim_in(&list, 11, 7, Path::new("fixture-b")).is_err());
        assert_eq!(serde_json::to_vec(&list).unwrap(), old);
        let duplicate = br#"[[7,"fixture-a"],[7,"fixture-a"]]"#;
        let bad: Vec<PendingSave> = serde_json::from_slice(duplicate).unwrap();
        assert!(claim_in(&bad, 11, 7, Path::new("fixture-a")).is_err());
        assert!(decode_pending(11, duplicate).is_err());
        assert!(decode_pending(0, old).is_err());
    }

    #[test]
    fn an_aliased_owner_cannot_append_an_unrelated_game_to_someone_elses_queue() {
        let owner = (1u64 << 32) + 71;
        let foreign = (2u64 << 32) + 71;
        let data = serde_json::to_vec(&serde_json::json!([[7, "fixture", {
            "version": 1, "owner": owner, "app": 7, "scope": "a".repeat(40), "files": {}
        }]])).unwrap();
        let mut list = decode_pending(owner, &data).unwrap();
        list.push(PendingSave(8, "fixture".into(), None));
        assert_eq!(pending_ids(owner, &list), (vec![7, 8], vec![7]));
        assert!(pending_ids(foreign, &list).1.is_empty());
        assert!(decode_pending(foreign, &data).is_err());
    }
}

#[cfg(test)]
mod cloud_policy {
    use super::{AppId, PathBuf, retry_allowed};

    #[test]
    fn old_queue_remains_visible_but_a_paused_directory_is_not_replayed() {
        let bytes = br#"[[7,"fixture-a"],[8,"fixture-b"]]"#;
        let queue: Vec<(AppId, PathBuf)> = serde_json::from_slice(bytes).unwrap();
        let retry: Vec<_> = queue.iter().filter_map(|(app, _)| {
            let marker = if *app == 7 { Ok(b"held".to_vec()) } else { Err(std::io::ErrorKind::NotFound.into()) };
            retry_allowed(marker).then_some(*app)
        }).collect();
        assert_eq!(retry, [8]);
        assert_eq!(serde_json::to_vec(&queue).unwrap().as_slice(), bytes.as_slice());
        for invalid in [b"clear\n".as_slice(), b"cle", b"", b"unknown"] {
            assert!(!retry_allowed(Ok(invalid.to_vec())));
        }
        assert!(!retry_allowed(Err(std::io::ErrorKind::PermissionDenied.into())));
    }
}

#[cfg(test)]
#[test]
fn cloud_pending_marker_fails_closed_and_preserves_legacy_queues() {
    use std::io::ErrorKind;
    assert!(retry_allowed(Err(ErrorKind::NotFound.into())));
    assert!(retry_allowed(Ok(b"clear".to_vec())));
    assert!(!retry_allowed(Ok(b"held".to_vec())));
    assert!(!retry_allowed(Ok(Vec::new())));
    assert!(!retry_allowed(Err(ErrorKind::PermissionDenied.into())));
}

/// A game's stats as last loaded from Steam, plus changes made offline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GameStats {
    pub stats: Option<Stats>,
    /// Stat id -> value, stored by the game while offline.
    pub pending: BTreeMap<u32, u32>,
    /// The game asked for a reset while offline.
    pub reset: bool,
}

fn stats_path(steam_id: SteamId, app_id: AppId) -> PathBuf {
    dir(steam_id).join("stats").join(format!("{app_id}.json"))
}

pub fn load_stats(steam_id: SteamId, app_id: AppId) -> GameStats {
    read(&stats_path(steam_id, app_id)).unwrap_or_default()
}

pub fn save_stats(steam_id: SteamId, app_id: AppId, s: &GameStats) {
    write(&stats_path(steam_id, app_id), s);
}

/// Remember stats Steam just sent (keeps pending offline changes).
pub fn remember_stats(steam_id: SteamId, app_id: AppId, stats: &Stats) {
    let mut g = load_stats(steam_id, app_id);
    g.stats = Some(stats.clone());
    save_stats(steam_id, app_id, &g);
}

/// The game stored stats while offline: keep them for later and show them
/// to the game next time it starts offline.
pub fn store_offline(steam_id: SteamId, app_id: AppId, values: &[(u32, u32)], reset: bool) {
    let mut g = load_stats(steam_id, app_id);
    if reset {
        g.reset = true;
        g.pending.clear();
    }
    for &(id, v) in values {
        g.pending.insert(id, v);
    }
    save_stats(steam_id, app_id, &g);
}

/// Cached stats with offline changes applied, for a game starting offline.
pub fn offline_view(g: &GameStats) -> Option<Stats> {
    let mut s = g.stats.clone()?;
    if g.reset {
        for st in &mut s.stats {
            st.value = st.default;
        }
        for a in &mut s.achievements {
            a.unlocked = false;
            a.unlock_time = 0;
        }
    }
    for st in &mut s.stats {
        if let Some(v) = g.pending.get(&st.id) {
            st.value = *v;
        }
    }
    for a in &mut s.achievements {
        if let Some(bits) = g.pending.get(&a.block) {
            let on = (bits >> a.bit) & 1 == 1;
            if on && !a.unlocked {
                a.unlock_time = now() as u32;
            }
            a.unlocked = on;
        }
    }
    Some(s)
}

/// Every game with stats waiting to be sent.
pub fn stats_pending(steam_id: SteamId) -> Vec<AppId> {
    let Ok(entries) = std::fs::read_dir(dir(steam_id).join("stats")) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| e.path().file_stem()?.to_str()?.parse::<AppId>().ok())
        .filter(|app| {
            let g = load_stats(steam_id, *app);
            !g.pending.is_empty() || g.reset
        })
        .collect()
}

/// The pending changes were sent: forget them.
pub fn stats_sent(steam_id: SteamId, app_id: AppId) {
    let mut g = load_stats(steam_id, app_id);
    g.pending.clear();
    g.reset = false;
    save_stats(steam_id, app_id, &g);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::protocol::{Achievement, Stat};

    #[test]
    fn totals_split_reported() {
        let s = |app, secs, reported| PlaySession { app_id: app, start: 1, seconds: secs, offline: true, reported };
        let t = playtime_totals(&[s(10, 60, true), s(10, 120, false), s(20, 30, false)]);
        assert_eq!(t, vec![(10, 180, 120), (20, 30, 30)]);
    }

    #[test]
    fn record_play_and_mark_reported_roundtrip() {
        let dir = std::env::temp_dir().join(format!("sir-offline-playtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("playtime.json");

        // Zero-second sessions are ignored.
        record_play_at(&p, PlaySession { app_id: 440, start: 1000, seconds: 0, offline: true, reported: false });
        assert!(play_sessions_at(&p).is_empty());

        let s1 = PlaySession { app_id: 440, start: 1000, seconds: 180, offline: true, reported: false };
        let s2 = PlaySession { app_id: 730, start: 2000, seconds: 90, offline: false, reported: false };
        record_play_at(&p, s1.clone());
        record_play_at(&p, s2.clone());
        assert_eq!(play_sessions_at(&p), vec![s1.clone(), s2.clone()]);

        // Mark only s1 reported; s2 stays pending.
        mark_reported_at(&p, &[s1.clone()]);
        let after = play_sessions_at(&p);
        assert!(after[0].reported);
        assert!(!after[1].reported);
        assert_eq!(playtime_totals(&after), vec![(440, 180, 0), (730, 90, 90)]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_changes_show_on_top_of_cache() {
        let g = GameStats {
            stats: Some(Stats {
                crc: 1,
                stats: vec![Stat { id: 1, name: "Wins".into(), kind: 1, value: 3, ..Default::default() }, Stat { id: 21, kind: 4, ..Default::default() }],
                achievements: vec![Achievement { name: "A".into(), block: 21, bit: 1, ..Default::default() }],
            }),
            pending: [(1, 5), (21, 0b10)].into_iter().collect(),
            reset: false,
        };
        let v = offline_view(&g).unwrap();
        assert_eq!(v.stats[0].value, 5);
        assert!(v.achievements[0].unlocked);
        assert!(offline_view(&GameStats::default()).is_none());
    }
}
