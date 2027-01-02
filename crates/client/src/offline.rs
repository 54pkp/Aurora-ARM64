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
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// Send play time and stats recorded offline to Steam once back online
/// (`Player.RecordDisconnectedPlaytime`, `ClientStoreUserStats2`), as
/// Steam's own client does.
pub const SEND_TO_STEAM: bool = true;

/// Accounts signed in with "Remember me" refused stay strictly in memory:
/// never persist offline account snapshots, playtime, or stats caches to disk.
static EPHEMERAL_ACCOUNTS: LazyLock<Mutex<HashSet<SteamId>>> = LazyLock::new(Mutex::default);

pub fn mark_ephemeral(steam_id: SteamId) {
    if steam_id == 0 {
        return;
    }
    let mut set = EPHEMERAL_ACCOUNTS.lock().unwrap_or_else(|p| p.into_inner());
    set.insert(steam_id);
}

pub fn clear_ephemeral(steam_id: SteamId) {
    if steam_id == 0 {
        return;
    }
    let mut set = EPHEMERAL_ACCOUNTS.lock().unwrap_or_else(|p| p.into_inner());
    set.remove(&steam_id);
}

pub fn is_ephemeral(steam_id: SteamId) -> bool {
    if steam_id == 0 {
        return false;
    }
    let set = EPHEMERAL_ACCOUNTS.lock().unwrap_or_else(|p| p.into_inner());
    set.contains(&steam_id)
}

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

/// Why an account cannot enter offline mode from local disk state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineUnavailable {
    InvalidAccount,
    NoCachedAccount,
    AccountMismatch,
    CorruptCache,
}

impl OfflineUnavailable {
    pub const fn reason(self) -> &'static str {
        match self {
            Self::InvalidAccount | Self::CorruptCache => "No offline data for this account",
            Self::NoCachedAccount | Self::AccountMismatch => {
                "This account hasn't signed in online on this PC yet, so it can't start in offline mode."
            }
        }
    }

    /// The actor currently reports offline startup failure as fixed text.
    /// This is a presentation classification only, never a cache/permission
    /// check. Do not accept a substring, appended diagnostic, or translated text.
    pub fn is_startup_reason(reason: &str) -> bool {
        [Self::InvalidAccount, Self::NoCachedAccount, Self::AccountMismatch, Self::CorruptCache]
            .into_iter().any(|unavailable| unavailable.reason() == reason)
    }

    /// Offline startup failures require a prior online sign-in rather than an automatic retry loop.
    pub const fn is_retryable(self) -> bool {
        false
    }
}

impl std::fmt::Display for OfflineUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

fn decode_account(owner: SteamId, text: &str) -> Option<AccountCache> {
    // Structs may deserialize from positional arrays too. A snapshot must
    // explicitly name its owner, account, apps (possibly []) and timestamp.
    if !text.trim_start().starts_with('{') { return None; }
    let cache: AccountCache = serde_json::from_str(text).ok()?;
    cache.belongs_to(owner).then_some(cache)
}

// This is a wire-byte limit, not an app-count or freshness policy. Leave
// headroom for large libraries with DLC, depots, artwork and launch metadata.
// Never expose a valid prefix of an oversized or interrupted snapshot.
const ACCOUNT_SNAPSHOT_MAX_BYTES: usize = 128 * 1024 * 1024;

fn read_account_snapshot(
    mut source: impl std::io::Read,
    budget: usize,
    size_hint: usize,
    steam_id: SteamId,
    account: Option<&str>,
) -> Result<AccountCache, OfflineUnavailable> {
    use std::io::{ErrorKind, Read};
    use OfflineUnavailable::{AccountMismatch, CorruptCache};

    let mut text = String::new();
    text.try_reserve_exact(size_hint.min(budget)).map_err(|_| CorruptCache)?;
    let len = source.by_ref().take(budget as u64).read_to_string(&mut text)
        .map_err(|_| CorruptCache)?;
    if len == budget {
        // EOF at the exact limit is valid; one extra byte rejects the whole
        // input, including when metadata understated a growing file.
        match source.read_exact(&mut [0_u8; 1]) {
            Err(err) if err.kind() == ErrorKind::UnexpectedEof => {}
            _ => return Err(CorruptCache),
        }
    }
    if !text.trim_start().starts_with('{') {
        return Err(CorruptCache);
    }
    let cache: AccountCache = serde_json::from_str(&text).map_err(|_| CorruptCache)?;
    if !cache.belongs_to(cache.steam_id) {
        return Err(CorruptCache);
    }
    // A valid snapshot for a full 64-bit owner or login name other than
    // the expected one stays distinct from malformed input.
    if cache.steam_id != steam_id || account.is_some_and(|expected| !cache.matches_name(expected)) {
        return Err(AccountMismatch);
    }
    Ok(cache)
}

fn read_account_at(path: &Path, steam_id: SteamId, account: Option<&str>) -> Result<AccountCache, OfflineUnavailable> {
    use OfflineUnavailable::{CorruptCache, NoCachedAccount};

    let file = std::fs::File::open(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound { NoCachedAccount } else { CorruptCache }
    })?;
    let metadata = file.metadata().map_err(|_| CorruptCache)?;
    if !metadata.is_file() || metadata.len() > ACCOUNT_SNAPSHOT_MAX_BYTES as u64 {
        return Err(CorruptCache);
    }
    read_account_snapshot(file, ACCOUNT_SNAPSHOT_MAX_BYTES, metadata.len() as usize, steam_id, account)
}

fn inspect_account_at(path: &Path, steam_id: SteamId, account: &str) -> Result<AccountCache, OfflineUnavailable> {
    if steam_id == 0 || account.trim().is_empty() {
        return Err(OfflineUnavailable::InvalidAccount);
    }
    read_account_at(path, steam_id, Some(account))
}

pub fn load_account(steam_id: SteamId) -> Option<AccountCache> {
    if steam_id == 0 { return None; }
    read_account_at(&dir(steam_id).join("account.json"), steam_id, None).ok()
}

#[cfg(test)]
mod account_snapshot_reader_tests {
    use super::*;
    use std::io::Cursor;

    const OWNER: SteamId = 76_561_197_960_265_729;

    fn fixture(owner: SteamId, name: &str) -> AccountCache {
        AccountCache {
            steam_id: owner,
            account: name.into(),
            saved: 1,
            ..Default::default()
        }
    }

    #[test]
    fn exact_budget_accepts_eof_but_a_growing_snapshot_is_not_a_valid_prefix() {
        let mut wire = serde_json::to_vec(&fixture(OWNER, "test")).unwrap();
        let budget = wire.len();
        let mut source = Cursor::new(wire.as_slice());
        assert!(read_account_snapshot(&mut source, budget, 1, OWNER, Some("TEST")).is_ok());
        assert_eq!(source.position(), budget as u64);

        wire.extend_from_slice(b"   ");
        let mut source = Cursor::new(wire.as_slice());
        assert_eq!(
            read_account_snapshot(&mut source, budget, 1, OWNER, Some("test")).unwrap_err(),
            OfflineUnavailable::CorruptCache,
        );
        assert_eq!(source.position(), budget as u64 + 1);
    }

    #[test]
    fn malformed_snapshot_is_not_a_cross_account_match_or_empty_library() {
        let mut wire = serde_json::to_vec(&fixture(OWNER, "test")).unwrap();
        let limit = 4096;
        assert_eq!(
            read_account_snapshot(wire.as_slice(), limit, 0, OWNER + (1_u64 << 32), Some("test")).unwrap_err(),
            OfflineUnavailable::AccountMismatch,
        );
        assert_eq!(
            read_account_snapshot(wire.as_slice(), limit, 0, OWNER, Some("other")).unwrap_err(),
            OfflineUnavailable::AccountMismatch,
        );
        wire.pop();
        for invalid in [wire.as_slice(), b"[]", b"{\xFF}", b"{\"steam_id\":0,\"account\":\"\",\"apps\":[],\"saved\":0}"] {
            assert_eq!(
                read_account_snapshot(invalid, limit, 0, OWNER, Some("test")).unwrap_err(),
                OfflineUnavailable::CorruptCache,
            );
        }
    }

    #[test]
    fn a_complete_looking_prefix_is_not_an_offline_snapshot_after_a_read_failure() {
        use std::io::{ErrorKind, Read};

        struct FaultAfterPrefix<'a>(Cursor<&'a [u8]>);

        impl Read for FaultAfterPrefix<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if buf.is_empty() {
                    return Ok(0);
                }
                let read = self.0.read(buf)?;
                if read == 0 {
                    return Err(ErrorKind::Other.into());
                }
                Ok(read)
            }
        }

        let wire = serde_json::to_vec(&fixture(OWNER, "sample")).unwrap();
        for budget in [wire.len(), wire.len() + 1] {
            let input = FaultAfterPrefix(Cursor::new(wire.as_slice()));
            assert_eq!(
                read_account_snapshot(input, budget, 1, OWNER, Some("sample")).unwrap_err(),
                OfflineUnavailable::CorruptCache,
            );
            let exact_owner = read_account_snapshot(
                wire.as_slice(), budget, 1, OWNER, Some("SAMPLE"),
            ).unwrap();
            assert_eq!(exact_owner.saved, 1);
            assert!(exact_owner.apps.is_empty());
        }
    }

    #[test]
    fn offline_preview_and_empty_history_never_replace_a_live_refresh_receipt() {
        let mut old = fixture(OWNER, "sample");
        old.apps.push(OwnedApp { app_id: 42, ..Default::default() });
        let old_wire = serde_json::to_string(&old).unwrap();
        let mut refresh = CacheRefresh::default();
        let abandoned = refresh.begin(true);
        refresh.disconnected();

        let preview = read_account_snapshot(
            old_wire.as_bytes(), 4096, 0, OWNER, Some("SAMPLE"),
        ).unwrap();
        assert_eq!(preview.saved, 1);
        assert!(preview.apps.iter().map(|app| app.app_id).eq([42]));
        let empty_wire = serde_json::to_vec(&fixture(OWNER, "sample")).unwrap();
        let empty = read_account_snapshot(
            empty_wire.as_slice(), 4096, 0, OWNER, Some("sample"),
        ).unwrap();
        assert!(empty.apps.is_empty());
        assert!(!can_replace(&empty, &old_wire, false));
        for bad in [b"".as_slice(), br#"{"steam_id":1,"account":"sample","apps":null,"saved":1}"#] {
            assert_eq!(
                read_account_snapshot(bad, 4096, 0, OWNER, Some("sample")).unwrap_err(),
                OfflineUnavailable::CorruptCache,
            );
        }

        let declined = refresh.begin(false);
        assert!(!refresh.received(declined));
        let current = refresh.begin(true);
        assert!(!refresh.received(abandoned));
        assert!(!refresh.can_publish(true));
        assert!(refresh.received(current));
        assert!(!refresh.can_publish(false));
        assert!(refresh.can_publish(true));
        assert!(!refresh.received(current));
        assert!(refresh.can_publish(true));
        refresh.disconnected();
        assert!(!refresh.received(current));
        assert!(!refresh.can_publish(true));
    }


    #[test]
    fn m53s_same_login_spelling_never_substitutes_owner_during_return() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("account.json");
        let first = (7u64<<32) | 0x553;
        let other = (8u64<<32) | 0x553;
        assert_eq!(model::account_id(first), model::account_id(other));
        let cache = |owner, stamp, app_id, persona: &str| AccountCache {
            steam_id: owner, account: "DummySharedLogin".into(), saved: stamp,
            persona_name: persona.to_owned(), apps: vec![OwnedApp { app_id, ..Default::default() }],
            ..Default::default()
        };
        let old = cache(first,1,71,"Dummy first");
        let fresh = cache(first,2,72,"Dummy current");
        let foreign = cache(other,3,81,"Dummy other");
        let old_wire = serde_json::to_string(&old).unwrap();
        let fresh_wire = serde_json::to_string(&fresh).unwrap();
        let foreign_wire = serde_json::to_string(&foreign).unwrap();
        std::fs::write(&path,&old_wire).unwrap();
        // Historical saved timestamp is not a login-only expiration policy.
        let result=inspect_account_at(&path,first,"dummysharedlogin").unwrap();
        assert_eq!((result.steam_id,result.saved,result.apps[0].app_id),(first,1,71));
        assert_eq!(inspect_account_at(&path,other,"DUMMYSHAREDLOGIN").unwrap_err(),OfflineUnavailable::AccountMismatch);
        assert!(!can_replace(&foreign,&old_wire,false));
        let mut refresh=CacheRefresh::default();
        let retired=refresh.begin(true);
        refresh.disconnected();
        assert!(!refresh.received(retired));
        assert!(!refresh.can_publish(true));
        let next=refresh.begin(true);
        assert!(!refresh.received(retired));
        assert!(refresh.received(next));
        assert!(refresh.can_publish(true));
        assert!(can_replace(&fresh,&old_wire,false));
        std::fs::write(&path,&fresh_wire).unwrap();
        assert!(!can_replace(&old,&fresh_wire,false),"older snapshots cannot replace fresh online data");
        refresh.disconnected();
        assert!(!refresh.can_publish(true));
        assert!(!refresh.received(next));
        let again=inspect_account_at(&path,first,"DUMMYSHAREDLOGIN").unwrap();
        assert_eq!((again.steam_id,again.saved,again.apps[0].app_id),(first,2,72));
        assert_eq!(std::fs::read_to_string(&path).unwrap(),fresh_wire);

        // Only the user's selected full owner can read valid same-name snapshots.
        std::fs::write(&path,&foreign_wire).unwrap();
        let denial=inspect_account_at(&path,first,"dummysharedlogin").unwrap_err();
        assert_eq!(denial,OfflineUnavailable::AccountMismatch);
        assert!(OfflineUnavailable::is_startup_reason(denial.reason()) && !denial.is_retryable());
        assert_eq!(inspect_account_at(&path,other,"dummysharedlogin").unwrap().apps[0].app_id,81);
        assert!(!can_replace(&fresh,&foreign_wire,false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(),foreign_wire);
    }

    #[test]
    fn m53s_same_name_corrupt_or_expired_refresh_is_not_retry_or_identity_mismatch() {
        let owner=(9u64<<32)|0x554;
        let alias=(10u64<<32)|0x554;
        let base=tempfile::tempdir().unwrap();
        let path=base.path().join("account.json");
        let blank=serde_json::json!({
            "steam_id":owner,"account":"DummyLogin","persona_name":"",
            "saved":1,"apps":[{"app_id":71,"name":"Dummy Game","kind":"game","launch":[]}]
        });
        let data=serde_json::to_vec(&blank).unwrap();
        std::fs::write(&path,&data).unwrap();
        assert!(inspect_account_at(&path,owner,"DummyLogin").is_ok());
        for field in ["saved","apps"] {
            let mut malformed=blank.clone();
            malformed[field]=if field=="saved"{serde_json::json!(0)}else{serde_json::json!(null)};
            let wire=serde_json::to_vec(&malformed).unwrap();
            std::fs::write(&path,&wire).unwrap();
            for target in [owner,alias] {
                let err=inspect_account_at(&path,target,"DummyLogin").unwrap_err();
                assert_eq!(err,OfflineUnavailable::CorruptCache);
                assert!(!err.is_retryable()&&OfflineUnavailable::is_startup_reason(err.reason()));
            }
            assert_eq!(std::fs::read(&path).unwrap(),wire);
        }
        for wire in [
            b"{\"steam_id\":1,\"account\":\"DummyLogin\",\"apps\":[]".as_slice(),
            b"{\"steam_id\":1,\"steam_id\":2,\"account\":\"DummyLogin\",\"saved\":1,\"apps\":[]}",
            b"[1,\"DummyLogin\",[],1]",
            b"{\"steam_id\":1,\"account\":\"DummyLogin\",\"apps\":[],\"saved\":1}\xff",
        ] {
            std::fs::write(&path,wire).unwrap();
            assert_eq!(inspect_account_at(&path,owner,"DummyLogin").unwrap_err(),OfflineUnavailable::CorruptCache);
            assert_eq!(std::fs::read(&path).unwrap(),wire);
        }
        // Exact startup message classification is not authentication retry classification.
        assert!(!OfflineUnavailable::is_startup_reason("The login session expired, try again"));
        assert!(!OfflineUnavailable::is_startup_reason("No offline data for this account (old response)"));
        let mut refresh=CacheRefresh::default();
        let expired=refresh.begin(true);
        refresh.disconnected();
        let declined=refresh.begin(false);
        assert!(!refresh.received(expired) && !refresh.received(declined) && !refresh.can_publish(true));
        std::fs::write(&path,&data).unwrap();
        assert!(inspect_account_at(&path,owner,"DUMMYLOGIN").is_ok());
        assert!(!refresh.can_publish(true),"valid old cache never authorizes live refresh");
        let current=refresh.begin(true);
        assert!(!refresh.received(expired));
        assert!(refresh.received(current));
        assert!(refresh.can_publish(true));
        assert!(!refresh.can_publish(false));
    }

    #[test]
    fn a_large_valid_historical_library_loads_in_full_without_an_age_gate() {
        let mut source = fixture(OWNER, "test");
        source.apps = (1..=16_384)
            .map(|app_id| OwnedApp {
                app_id,
                name: format!("Synthetic title {app_id}"),
                kind: "game".into(),
                supported_languages: vec!["english".into(), "schinese".into(), "french".into()],
                ..Default::default()
            })
            .collect();
        let wire = serde_json::to_vec(&source).unwrap();
        let cache = read_account_snapshot(
            wire.as_slice(), ACCOUNT_SNAPSHOT_MAX_BYTES, wire.len(), OWNER, None,
        ).unwrap();
        assert_eq!(cache.saved, 1);
        assert!(cache.apps.iter().map(|app| app.app_id).eq(1..=16_384));
    }
}

pub fn inspect_account_for(steam_id: SteamId, account: &str) -> Result<AccountCache, OfflineUnavailable> {
    if steam_id == 0 || account.trim().is_empty() {
        return Err(OfflineUnavailable::InvalidAccount);
    }
    if is_ephemeral(steam_id) {
        return Err(OfflineUnavailable::NoCachedAccount);
    }
    inspect_account_at(&dir(steam_id).join("account.json"), steam_id, account)
}

pub(super) fn load_account_for(steam_id: SteamId, account: &str) -> Option<AccountCache> {
    inspect_account_for(steam_id, account).ok()
}

/// Remove all cached offline files for `steam_id` (used when removing an account
/// or refusing "Remember me"). Refuses to remove a directory owned by a different
/// 64-bit SteamID sharing the same low 32-bit account id.
pub fn purge_account(steam_id: SteamId) -> std::io::Result<()> {
    if crate::store::qa_transfers_active() { return Err(std::io::ErrorKind::PermissionDenied.into()); }
    if steam_id == 0 {
        return Ok(());
    }
    purge_account_at(&dir(steam_id), steam_id)
}

fn purge_account_at(account_dir: &Path, owner: SteamId) -> std::io::Result<()> {
    if owner == 0 {
        return Ok(());
    }
    let _playtime_guard = PLAYTIME_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _cloud_guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    match std::fs::symlink_metadata(account_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => return Ok(()),
        Ok(_) => {}
    }
    if let Ok(text) = std::fs::read_to_string(account_dir.join("account.json"))
        && text.trim_start().starts_with('{')
        && let Ok(existing) = serde_json::from_str::<AccountCache>(&text)
        && existing.belongs_to(existing.steam_id)
        && existing.steam_id != owner
    {
        return Ok(());
    }
    match std::fs::remove_dir_all(account_dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn save_account(cache: &AccountCache) {
    // Keep the existing public entry point conservative. Only the session
    // can attest that an empty library came from a completed online refresh.
    if !cache.apps.is_empty() && !is_ephemeral(cache.steam_id) {
        save_confirmed_account(cache, snapshot_number(), &Default::default());
    }
}

fn can_replace(cache: &AccountCache, text: &str, certified_empty: bool) -> bool {
    // Ownership is the full id, not the 32-bit directory name. Check just
    // the header on regular refreshes without allocating another library.
    #[derive(Deserialize)]
    struct Owner { steam_id: SteamId, account: String, saved: u64 }

    if cache.apps.is_empty() {
        return decode_account(cache.steam_id, text).is_some_and(|old|
            old.matches_name(&cache.account) && (certified_empty || old.apps.is_empty())
                && old.saved <= cache.saved);
    }
    text.trim_start().starts_with('{') && serde_json::from_str::<Owner>(text).is_ok_and(|old|
        old.steam_id == cache.steam_id && cache.matches_name(&old.account) && old.saved <= cache.saved)
}

pub(super) fn snapshot_number() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn save_online_snapshot(cache: AccountCache, gaps: std::sync::Arc<crate::pics::Gaps>) {
    if is_ephemeral(cache.steam_id) {
        return;
    }
    // Assign before scheduling. Blocking tasks may start in reverse order
    // and the historical on-disk timestamp has only second granularity.
    let order = snapshot_number();
    tokio::task::spawn_blocking(move || save_confirmed_account(&cache, order, &gaps));
}

pub(super) fn publish_in_order(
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
    if !cache.belongs_to(cache.steam_id) || is_ephemeral(cache.steam_id) { return; }
    let path = dir(cache.steam_id).join("account.json");
    // Preserve unreadable, conflicting or newer snapshots. Never replace a
    // healthy nonempty library with an ambiguous empty result.
    static WRITES: std::sync::Mutex<BTreeMap<SteamId, u64>> = std::sync::Mutex::new(BTreeMap::new());
    let Ok(mut writes) = WRITES.lock() else { return };
    save_confirmed_account_at(&path, &mut writes, cache, order, gaps);
}

fn save_confirmed_account_at(
    path: &Path,
    writes: &mut BTreeMap<SteamId, u64>,
    cache: &AccountCache,
    order: u64,
    gaps: &crate::pics::Gaps,
) {
    if !cache.belongs_to(cache.steam_id) || is_ephemeral(cache.steam_id) { return; }
    let Ok(json) = serde_json::to_vec(cache) else { return };
    publish_in_order(writes, cache.steam_id, order, || {
        match std::fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(text) if can_replace(cache, &text, gaps.certified_empty()) => {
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
        match crate::store::write_private(path, &json) {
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

    pub(super) fn accepts(&self, turn: u64) -> bool {
        self.turn == turn && self.accepted && !self.ready
    }

    pub(super) fn received(&mut self, turn: u64) -> bool {
        // Ignore late responses without revoking a newer successful refresh.
        if !self.accepts(turn) {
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
        assert!(!can_replace(&empty, &row.to_string(), false));
        assert!(can_replace(&empty, &row.to_string(), true));
        assert!(can_replace(&full, &row.to_string(), false));
        for (field, value) in [("steam_id", json!(OWNER + (1 << 32))), ("account", json!("Other")), ("saved", json!(3))] {
            let mut previous = row.clone();
            previous[field] = value;
            assert!(!can_replace(&full, &previous.to_string(), false));
            assert!(!can_replace(&empty, &previous.to_string(), true));
        }
    }

    #[test]
    fn withholding_a_partial_does_not_mark_the_catalog_ready() {
        let mut gate = CacheRefresh::default();
        let old = gate.begin(true);
        let turn = gate.begin(true);
        assert!(!gate.accepts(old));
        assert!(gate.accepts(turn));
        assert!(!gate.can_publish(true));
        assert!(gate.received(turn));
        assert!(gate.can_publish(true));
        assert!(!gate.accepts(turn));
        gate.disconnected();
        assert!(!gate.can_publish(true));
    }

    #[test]
    fn large_verified_snapshot_loads_without_waiting_for_online_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        let expected: Vec<model::OwnedApp> = (1..=21_073).map(|app_id| model::OwnedApp {
            app_id, name: format!("Synthetic title {app_id}"), kind: "game".into(),
            ..Default::default()
        }).collect();
        let rows = super::AccountCache { steam_id: OWNER, account: "Sample".into(), apps: expected, saved: 1,
            ..Default::default() };
        std::fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();
        let start = std::time::Instant::now();
        let saved = super::inspect_account_at(&path, OWNER, "Sample").unwrap();
        eprintln!("21,073-title verified local preview loaded in {:?} (no CM)", start.elapsed());
        assert_eq!(saved.apps.len(), 21_073);
        assert_eq!(saved.apps.last().unwrap().app_id, 21_073);
        assert!(super::inspect_account_at(&path, OWNER + (1 << 32), "Sample").is_err());
        assert!(super::inspect_account_at(&path, OWNER, "different").is_err());
        let mut gate = CacheRefresh::default();
        gate.begin(true);
        assert!(!gate.can_publish(true));
    }

    #[test]
    fn unexplained_prior_membership_keeps_large_account_bytes_and_write_order() {
        use crate::pics::Catalog;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        let ids: Vec<model::AppId> = (1..=21_073).collect();
        let current = &ids[..27];
        let original = super::AccountCache {
            steam_id: OWNER, account: "agy-test-saved-library".into(), saved: 1,
            apps: ids.iter().map(|&app_id| model::OwnedApp {
                app_id, name: format!("Saved {app_id}"), kind: "game".into(), ..Default::default()
            }).collect(),
            ..Default::default()
        };
        let mut writes = std::collections::BTreeMap::new();
        super::save_confirmed_account_at(&path, &mut writes, &original, 1, &Default::default());
        let before = std::fs::read(&path).unwrap();
        for projection in [current, &ids[..80], &[][..]] {
            let sparse = Catalog::fixture_with_previous(&ids, None, projection);
            let next = super::AccountCache { apps: sparse.apps, saved: 2, ..original.clone() };
            // Even an erroneously scheduled delayed snapshot must not write
            // either this plausible 27-row result or an ambiguous empty one.
            super::save_confirmed_account_at(&path, &mut writes, &next, 2, &sparse.gaps);
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert_eq!(writes.get(&OWNER), Some(&1));
        }
        assert_eq!(super::inspect_account_at(&path, OWNER, &original.account).unwrap().apps.len(), ids.len());
        let proven = Catalog::fixture_with_previous(&ids, Some(&ids), current);
        let next = super::AccountCache { apps: proven.apps, saved: 3, ..original.clone() };
        super::save_confirmed_account_at(&path, &mut writes, &next, 3, &proven.gaps);
        assert_eq!(std::fs::read(&path).unwrap(), serde_json::to_vec(&next).unwrap());
        assert_eq!(writes.get(&OWNER), Some(&3));
        super::save_confirmed_account_at(&path, &mut writes, &original, 2, &Default::default());
        assert_eq!(std::fs::read(&path).unwrap(), serde_json::to_vec(&next).unwrap());
    }

    #[test]
    fn complete_multi_shard_catalog_persists_readback_and_survives_later_partial_interrupt() {
        use crate::pics::Catalog;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        let ids: Vec<model::AppId> = (1..=21_073).collect();
        let make_apps = |slice: &[model::AppId]| -> Vec<model::OwnedApp> {
            slice.iter().map(|&app_id| model::OwnedApp {
                app_id, name: format!("Title {app_id}"), kind: "game".into(), ..Default::default()
            }).collect()
        };
        let initial = super::AccountCache {
            steam_id: OWNER, account: "agy-test-full-readback".into(), saved: 100,
            apps: make_apps(&ids), ..Default::default()
        };
        let mut writes = std::collections::BTreeMap::new();
        super::save_confirmed_account_at(&path, &mut writes, &initial, 1, &Default::default());
        let saved_bytes = std::fs::read(&path).unwrap();
        let readback = super::inspect_account_at(&path, OWNER, &initial.account).unwrap();
        assert_eq!(readback.apps.len(), 21_073);
        assert_eq!(readback.apps.first().unwrap().app_id, 1);
        assert_eq!(readback.apps.last().unwrap().app_id, 21_073);

        // Simulate QA112-like interrupted partial refresh (80 of 21,073 apps, complete=false).
        let partial = Catalog::fixture(&ids, &ids[..80], &[]);
        assert!(!partial.gaps.is_empty());
        let partial_cache = super::AccountCache { apps: partial.apps, saved: 200, ..initial.clone() };
        super::save_confirmed_account_at(&path, &mut writes, &partial_cache, 2, &partial.gaps);
        assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
        assert_eq!(writes.get(&OWNER), Some(&1));

        // A later complete full refresh (21,075 apps, complete=true) cleanly replaces and reads back.
        let expanded: Vec<model::AppId> = (1..=21_075).collect();
        let complete = Catalog::fixture(&expanded, &expanded, &[]);
        assert!(complete.gaps.is_empty());
        let complete_cache = super::AccountCache { apps: make_apps(&expanded), saved: 300, ..initial.clone() };
        super::save_confirmed_account_at(&path, &mut writes, &complete_cache, 3, &complete.gaps);
        assert_eq!(writes.get(&OWNER), Some(&3));
        let updated = super::inspect_account_at(&path, OWNER, &initial.account).unwrap();
        assert_eq!(updated.apps.len(), 21_075);
        assert_eq!(updated.apps.last().unwrap().app_id, 21_075);
        assert_eq!(updated.saved, 300);
    }

    #[test]
    fn terminal_rejections_allow_account_snapshot_update_while_transient_and_mass_denial_preserve_no_wipe() {
        use crate::pics::Catalog;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        let previous: Vec<model::AppId> = (1..=200).collect();
        let expected: Vec<model::AppId> = (1..=203).collect();
        let make_apps = |slice: &[model::AppId]| -> Vec<model::OwnedApp> {
            slice.iter().map(|&app_id| model::OwnedApp {
                app_id, name: format!("Title {app_id}"), kind: "game".into(), ..Default::default()
            }).collect()
        };
        let initial = super::AccountCache {
            steam_id: OWNER, account: "agy-w91-a3".into(), saved: 100,
            apps: make_apps(&previous), ..Default::default()
        };
        let mut writes = std::collections::BTreeMap::new();
        super::save_confirmed_account_at(&path, &mut writes, &initial, 1, &Default::default());
        let saved_bytes = std::fs::read(&path).unwrap();

        // Transient missing app (198) + terminal rejections: NO-WIPE preserves disk bytes.
        let transient = Catalog::fixture_with_terminal(
            &expected, &(1..=197).collect::<Vec<_>>(), &[199, 200], &[201, 202, 203], &previous,
        );
        assert!(!transient.gaps.is_empty());
        let transient_cache = super::AccountCache { apps: transient.apps, saved: 200, ..initial.clone() };
        super::save_confirmed_account_at(&path, &mut writes, &transient_cache, 2, &transient.gaps);
        assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
        assert_eq!(writes.get(&OWNER), Some(&1));

        // Mass terminal denial (100 of 200 previous apps): NO-WIPE preserves disk bytes.
        let mass_denied = Catalog::fixture_with_terminal(
            &expected, &(1..=100).collect::<Vec<_>>(), &(101..=200).collect::<Vec<_>>(), &[201, 202, 203], &previous,
        );
        assert!(!mass_denied.gaps.is_empty());
        let mass_cache = super::AccountCache { apps: mass_denied.apps, saved: 250, ..initial.clone() };
        super::save_confirmed_account_at(&path, &mut writes, &mass_cache, 3, &mass_denied.gaps);
        assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
        assert_eq!(writes.get(&OWNER), Some(&1));

        // Only permanent server-side rejections (denied_missing_token=2, inline_rejected=3): persists cleanly!
        let complete = Catalog::fixture_with_terminal(
            &expected, &(1..=198).collect::<Vec<_>>(), &[199, 200], &[201, 202, 203], &previous,
        );
        assert!(complete.gaps.is_empty());
        let complete_cache = super::AccountCache { apps: make_apps(&(1..=198).collect::<Vec<_>>()), saved: 300, ..initial.clone() };
        super::save_confirmed_account_at(&path, &mut writes, &complete_cache, 4, &complete.gaps);
        assert_eq!(writes.get(&OWNER), Some(&4));
        let updated = super::inspect_account_at(&path, OWNER, &initial.account).unwrap();
        assert_eq!(updated.apps.len(), 198);
        assert_eq!(updated.saved, 300);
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

static PLAYTIME_LOCK: Mutex<()> = Mutex::new(());

fn playtime_path(steam_id: SteamId) -> PathBuf {
    dir(steam_id).join("playtime.json")
}

fn play_session_sort_key(s: &PlaySession) -> (AppId, u64, bool, u64, bool) {
    (s.app_id, s.start, s.offline, s.seconds, s.reported)
}

type PlaySpan = (u128, u128); // half-open; permits the second starting at u64::MAX

fn play_span(s: &PlaySession) -> PlaySpan {
    let start = u128::from(s.start);
    (start, (start + u128::from(s.seconds)).min(u128::from(u64::MAX) + 1))
}

fn union_spans(mut spans: Vec<PlaySpan>, join_adjacent: bool) -> Vec<PlaySpan> {
    spans.sort_unstable();
    let mut out: Vec<PlaySpan> = Vec::new();
    for (lo, hi) in spans {
        if let Some(last) = out.last_mut()
            && (lo < last.1 || (join_adjacent && lo == last.1))
        {
            last.1 = last.1.max(hi);
        } else {
            // Keep separate unsent sessions; merge already-reported adjacent receipts.
            out.push((lo, hi));
        }
    }
    out
}

/// Normalize per app and connection mode. Report receipts own the seconds they
/// cover even when a late checkpoint or earlier partial receipt has a different start.
pub fn merge_play_sessions(existing: &[PlaySession], incoming: &[PlaySession]) -> Vec<PlaySession> {
    let mut spans: BTreeMap<(AppId, bool), (Vec<PlaySpan>, Vec<PlaySpan>)> = BTreeMap::new();
    let mut legacy = BTreeMap::new();
    for s in existing.iter().chain(incoming) {
        if s.app_id == 0 || s.seconds == 0 { continue; }
        if s.start == 0 {
            // Unknown start: only an exact legacy record can be reconciled.
            *legacy.entry((s.app_id, s.offline, s.seconds)).or_insert(false) |= s.reported;
        } else {
            let (reported, pending) = spans.entry((s.app_id, s.offline)).or_default();
            (if s.reported { reported } else { pending }).push(play_span(s));
        }
    }
    let mut merged: Vec<_> = legacy.into_iter().map(|((app_id, offline, seconds), reported)|
        PlaySession { app_id, start: 0, seconds, offline, reported }).collect();
    for ((app_id, offline), (reported, pending)) in spans {
        let mut emit = |lo: u128, hi: u128, reported: bool| {
            if lo < hi {
                // Real starts are >= 1, so each emitted start and duration fits u64.
                merged.push(PlaySession { app_id, start: lo as u64, seconds: (hi - lo) as u64, offline, reported });
            }
        };
        let reported = union_spans(reported, true);
        for &(lo, hi) in &reported { emit(lo, hi, true); }
        for (mut lo, hi) in union_spans(pending, false) {
            let idx = reported.partition_point(|&(_, end)| end <= lo);
            for &(ack_lo, ack_hi) in &reported[idx..] {
                if ack_lo >= hi { break; }
                emit(lo, ack_lo, false);
                lo = lo.max(ack_hi);
                if lo >= hi { break; }
            }
            emit(lo, hi, false);
        }
    }
    merged.sort_by_key(play_session_sort_key);
    merged
}

/// Deduplicated, normalized offline play sessions that still need to be sent to Steam.
pub fn unsent_play_sessions(sessions: &[PlaySession]) -> Vec<PlaySession> {
    merge_play_sessions(&[], sessions)
        .into_iter()
        .filter(|s| !s.reported && s.seconds > 0)
        .collect()
}

pub fn play_sessions(steam_id: SteamId) -> Vec<PlaySession> {
    if steam_id == 0 {
        return Vec::new();
    }
    play_sessions_at(&playtime_path(steam_id))
}

fn play_sessions_at(path: &Path) -> Vec<PlaySession> {
    let raw: Vec<PlaySession> = read(path).unwrap_or_default();
    merge_play_sessions(&[], &raw)
}

pub fn record_play(steam_id: SteamId, s: PlaySession) {
    if steam_id == 0 || is_ephemeral(steam_id) {
        return;
    }
    record_play_at(&playtime_path(steam_id), s);
}

fn record_play_at(path: &Path, s: PlaySession) {
    if s.app_id == 0 || s.seconds == 0 {
        return;
    }
    let _guard = PLAYTIME_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Only an absent ledger is a fresh one. Do not replace bytes we could not read or decode.
    let raw: Vec<PlaySession> = match std::fs::read_to_string(path) {
        Ok(json) => match serde_json::from_str(&json) {
            Ok(sessions) => sessions,
            Err(err) => {
                tracing::warn!("offline playtime not recorded: invalid ledger ({:?})", err.classify());
                return;
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => {
            tracing::warn!("offline playtime not recorded: unreadable ledger ({:?})", err.kind());
            return;
        }
    };
    let merged = merge_play_sessions(&raw, &[s]);
    if merged != raw {
        write(path, &merged);
    }
}

/// Mark these sessions as sent to Steam.
pub fn mark_reported(steam_id: SteamId, sent: &[PlaySession]) {
    if steam_id == 0 || sent.is_empty() || is_ephemeral(steam_id) {
        return;
    }
    mark_reported_at(&playtime_path(steam_id), sent);
}

fn mark_reported_at(path: &Path, sent: &[PlaySession]) {
    if sent.is_empty() {
        return;
    }
    let _guard = PLAYTIME_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let raw: Vec<PlaySession> = read(path).unwrap_or_default();
    if raw.is_empty() {
        return;
    }
    let normalized = reconcile_play_receipts(&raw, sent);
    if normalized != raw {
        write(path, &normalized);
    }
}

/// An acknowledgement can consume existing pending seconds, never manufacture new playtime.
fn reconcile_play_receipts(recorded: &[PlaySession], sent: &[PlaySession]) -> Vec<PlaySession> {
    let recorded = merge_play_sessions(&[], recorded);
    let mut receipts = Vec::new();
    let mut by_game: BTreeMap<(AppId, bool), Vec<&PlaySession>> = BTreeMap::new();
    for ack in sent.iter().filter(|s| s.app_id != 0 && s.seconds != 0) {
        by_game.entry((ack.app_id, ack.offline)).or_default().push(ack);
    }
    for row in recorded.iter().filter(|s| !s.reported) {
        let Some(acks) = by_game.get(&(row.app_id, row.offline)) else { continue };
        for &ack in acks {
            if row.start == 0 || ack.start == 0 {
                if row.start == ack.start && row.seconds == ack.seconds {
                    receipts.push(PlaySession { reported: true, ..row.clone() });
                }
                continue;
            }
            let (lo, hi) = play_span(row);
            let (a, b) = play_span(ack);
            let (lo, hi) = (lo.max(a), hi.min(b));
            if lo < hi {
                receipts.push(PlaySession { start: lo as u64, seconds: (hi - lo) as u64,
                    reported: true, ..row.clone() });
            }
        }
    }
    merge_play_sessions(&recorded, &receipts)
}

/// Per game: (seconds played while not connected, of those not on Steam yet).
/// Use the same coverage as upload: checkpoints and late receipts must not inflate the UI.
pub fn playtime_totals(sessions: &[PlaySession]) -> Vec<(AppId, u64, u64)> {
    persisted_play_history(sessions, None).into_iter()
        .map(|(app, total, pending, _)| (app, total, pending)).collect()
}

/// For display from one owner's persisted ledger, never from a running timer.
/// Duration accounting stays independent of the clock or the availability of a start.
pub fn persisted_play_history(sessions: &[PlaySession], now: Option<u64>) -> Vec<(AppId, u64, u64, Option<u64>)> {
    let mut by_app: BTreeMap<AppId, (u64, u64, Option<u64>)> = BTreeMap::new();
    let mut end_by_mode = BTreeMap::new();
    for s in merge_play_sessions(&[], sessions) {
        let e = by_app.entry(s.app_id).or_default();
        e.0 = e.0.saturating_add(s.seconds);
        if !s.reported { e.1 = e.1.saturating_add(s.seconds); }
        if let Some(start) = local::valid_personal_last_played(Some(s.start), now) {
            let (lo, hi) = play_span(&s);
            // A partial upload can split one play into adjacent pending/ack spans.
            // A boundary touching a receipt is not proof of another game launch.
            let prev = end_by_mode.insert((s.app_id, s.offline), (hi, s.reported));
            let receipt_boundary = prev.is_some_and(|(end, ack)| end == lo && (ack || s.reported));
            if !receipt_boundary { e.2 = e.2.max(Some(start)); }
        }
    }
    by_app.into_iter().map(|(app, (total, pending, last))| (app, total, pending, last)).collect()
}

/// Newest independently validated personal time. Callers first bind both
/// candidates to the same current owner and app. Offline duration balances
/// contain no timestamp evidence; never synthesize a date from their seconds.
pub fn latest_personal_last_played(remote: Option<u64>, local: Option<u64>, now: Option<u64>) -> Option<u64> {
    local::valid_personal_last_played(remote, now).max(local::valid_personal_last_played(local, now))
}

#[test]
fn m45v_reload_separate_owner_ledgers_keeps_starts_but_not_ack_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.json");
    let b = tmp.path().join("b.json");
    let row = |app_id, start, seconds| PlaySession { app_id, start, seconds, offline: true, reported: false };
    record_play_at(&a, row(42, 390, 60));
    record_play_at(&b, row(41, 100, 60));
    record_play_at(&b, row(42, 300, 60));
    // Sent duration is removed from the pending total without changing the proved start.
    mark_reported_at(&b, &[row(42, 320, 20)]);
    assert_eq!(persisted_play_history(&play_sessions_at(&a), Some(400)), [(42, 60, 60, Some(390))]);
    assert_eq!(persisted_play_history(&play_sessions_at(&b), Some(400)),
        [(41, 60, 60, Some(100)), (42, 60, 40, Some(300))]);
}

#[test]
fn m45v_persisted_start_is_not_a_receipt_boundary_or_an_invalid_clock() {
    let row = |app_id, start, seconds, reported| PlaySession { app_id, start, seconds, reported, offline: true };
    let sessions = [row(41, 50, 20, false), row(41, 100, 120, false), row(41, 120, 60, true),
        row(41, 600, 30, false), row(42, 0, 180, false), row(43, 700, 60, true), row(44, 99, 0, false)];
    assert_eq!(persisted_play_history(&sessions, Some(400)),
        [(41, 170, 110, Some(100)), (42, 180, 180, None), (43, 60, 0, None)]);
    assert!(persisted_play_history(&sessions, None).iter().all(|r| r.3.is_none()));
    assert_eq!(playtime_totals(&sessions), [(41, 170, 110), (42, 180, 180), (43, 60, 0)]);
}

#[test]
fn w52_latest_personal_played_uses_latest_valid_not_provider_priority() {
    assert_eq!(latest_personal_last_played(Some(100), Some(300), Some(400)), Some(300));
    assert_eq!(latest_personal_last_played(Some(300), Some(100), Some(400)), Some(300));
    assert_eq!(latest_personal_last_played(Some(401), Some(300), Some(400)), Some(300));
    assert_eq!(latest_personal_last_played(Some(100), Some(u64::MAX), Some(400)), Some(100));
    assert_eq!(latest_personal_last_played(Some(0), None, Some(400)), None);
    assert_eq!(latest_personal_last_played(Some(100), Some(300), None), None);
    assert_eq!(latest_personal_last_played(Some(400), None, Some(400)), Some(400));
}

/// Combine remote Steam playtime with unreported offline sessions deterministically
/// without double-counting sessions already reported to Steam.
pub fn reconnect_playtime_minutes(
    remote_minutes: Option<u64>,
    sessions: &[PlaySession],
    app_id: AppId,
) -> Option<u64> {
    if app_id == 0 {
        return remote_minutes;
    }
    let pending_secs = playtime_totals(sessions)
        .into_iter()
        .find(|(id, _, _)| *id == app_id)
        .map(|(_, _, pending)| pending)
        .unwrap_or(0);
    let extra_minutes = pending_secs / 60;
    remote_minutes
        .or((extra_minutes > 0).then_some(0))
        .map(|base| base.saturating_add(extra_minutes))
}

/// Games whose saves changed while offline: (app, install folder).
fn cloud_path(steam_id: SteamId) -> PathBuf {
    if let Some(root) = crate::store::qa_cloud_dir() {
        return root.join(format!("cloud-pending-{steam_id}.json"));
    }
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
    if owner == 0 || app == 0 || dir.as_os_str().is_empty() {
        return Err(QUEUE_ERROR);
    }
    let mut matching = list.iter().filter(|p| p.0 == app);
    let Some(row) = matching.next() else { return Ok(Claim::Absent) };
    if row.1 != dir || matching.next().is_some() {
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
    if steam_id == 0 { return Err(std::io::ErrorKind::InvalidInput.into()); }
    match crate::store::read_scoped(cloud_path(steam_id)) {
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
    if owner == 0 || list.iter().any(|p| p.0 == 0 || p.1.as_os_str().is_empty() || !seen.insert(p.0)
        || p.2.as_ref().is_some_and(|v| !v.belongs(owner, p.0)))
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(list)
}

fn pending_write(steam_id: SteamId, list: &[PendingSave]) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(list).map_err(std::io::Error::other)?;
    crate::store::write_scoped(&cloud_path(steam_id), &bytes)
}

fn hold_path(steam_id: SteamId, app_id: AppId) -> PathBuf {
    if let Some(root) = crate::store::qa_cloud_dir() {
        return root.join(format!("cloud-pending-{steam_id}-{app_id}.hold"));
    }
    dir(steam_id).join(format!("cloud-pending-{app_id}.hold"))
}

fn retry_allowed(marker: std::io::Result<Vec<u8>>) -> bool {
    match marker {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(v) => v == b"clear",
    }
}

pub(crate) fn retry_cloud_pending(steam_id: SteamId, app_id: AppId) -> bool {
    retry_allowed(crate::store::read_scoped(hold_path(steam_id, app_id)))
}

pub(crate) fn hold_cloud_pending(steam_id: SteamId, app_id: AppId) -> std::io::Result<()> {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    if pending_checked(steam_id)?.iter().any(|p| p.0 == app_id && p.2.as_ref().is_none_or(|v| v.belongs(steam_id, app_id))) {
        crate::store::write_scoped(&hold_path(steam_id, app_id), b"held")?;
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
    crate::store::write_scoped(&hold_path(steam_id, app_id), b"held").map_err(|_| QUEUE_ERROR)
}

pub fn remove_cloud_pending(steam_id: SteamId, app_id: AppId) {
    let _ = finish_pending(steam_id, app_id, None);
}

pub(crate) fn complete_cloud_pending(steam_id: SteamId, app_id: AppId, dir: &Path, claim: &Claim) -> Result<(), &'static str> {
    finish_pending(steam_id, app_id, Some((dir, claim)))
}

// A legacy caller can discard its unproven row; it cannot consume a newer
// owned upload merely because both refer to the same app.
fn completion_matches(list: &[PendingSave], owner: SteamId, app: AppId,
    expected: Option<(&Path, &Claim)>) -> Result<bool, &'static str> {
    if owner == 0 || app == 0 { return Err(QUEUE_ERROR); }
    if let Some((dir, claim)) = expected {
        if &claim_in(list, owner, app, dir)? != claim { return Err(PAUSED); }
        // A successful explicit sync may clear an orphaned hold with an absent claim.
        return Ok(true);
    }
    match list.iter().find(|p| p.0 == app) {
        Some(row) if row.2.is_none() => Ok(true),
        Some(_) => Err(PAUSED),
        None => Ok(false),
    }
}

fn finish_pending(steam_id: SteamId, app_id: AppId, expected: Option<(&Path, &Claim)>) -> Result<(), &'static str> {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    let mut list = pending_checked(steam_id).map_err(|_| QUEUE_ERROR)?;
    if !completion_matches(&list, steam_id, app_id, expected)? { return Ok(()); }
    let before = list.len();
    list.retain(|p| p.0 != app_id);
    if list.len() != before {
        pending_write(steam_id, &list).map_err(|_| QUEUE_ERROR)?;
    }
    if !retry_cloud_pending(steam_id, app_id) {
        if let Err(e) = crate::store::write_scoped(&hold_path(steam_id, app_id), b"clear") {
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
    fn an_absent_queue_is_not_permission_for_an_unknown_owner_game_or_directory() {
        for (owner, app, dir) in [(0, 7, "game"), (11, 0, "game"), (11, 7, "")] {
            assert!(claim_in(&[], owner, app, Path::new(dir)).is_err());
        }
        assert!(matches!(claim_in(&[], 11, 7, Path::new("game")), Ok(Claim::Absent)));
        assert!(decode_pending(11, br#"[[7,""]]"#).is_err());
    }

    #[test]
    fn an_aliased_owner_cannot_append_an_unrelated_game_to_someone_elses_queue() {
        let owner = (1u64 << 32) + 71;
        let foreign = (2u64 << 32) + 71;
        let data = serde_json::to_vec(&serde_json::json!([[7, "fixture", {
            "version": 1, "owner": owner, "app": 7, "scope": "a".repeat(40), "files": {}
        }]])).unwrap();
        let mut list = decode_pending(owner, &data).unwrap();
        let path = Path::new("fixture");
        let claim = claim_in(&list, owner, 7, path).unwrap();
        assert_eq!(completion_matches(&list, owner, 7, Some((path, &claim))), Ok(true));
        assert_eq!(completion_matches(&list, owner, 7, Some((path, &Claim::Absent))), Err(PAUSED));
        assert_eq!(completion_matches(&list, owner, 7, None), Err(PAUSED));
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

// Serialize same-process read/modify/write edits, including the public
// replacement entry's current-file gate. The view's unavailable default is
// never write authorization. External replacement/receipt generations are
// still the caller's responsibility.
static STATS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, PartialEq, Eq)]
enum StatsReadBlocked {
    Unreadable(std::io::ErrorKind),
    InvalidUtf8,
    InvalidSnapshot,
}

// Only actual NotFound means no prior ledger. GameStats has serde defaults
// for backward-compatible object fields; do not accept positional arrays as
// a valid empty snapshot, or any malformed/invalid UTF-8 source bytes.
fn checked_stats_record(source: std::io::Result<Vec<u8>>) -> Result<Option<GameStats>, StatsReadBlocked> {
    let bytes = match source {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(StatsReadBlocked::Unreadable(err.kind())),
    };
    let json = std::str::from_utf8(&bytes).map_err(|_| StatsReadBlocked::InvalidUtf8)?;
    if !json.trim_start().starts_with('{') {
        return Err(StatsReadBlocked::InvalidSnapshot);
    }
    serde_json::from_str(json).map(Some).map_err(|_| StatsReadBlocked::InvalidSnapshot)
}

#[derive(Clone, Copy)]
enum StatsEdit<'a> {
    Replace(&'a GameStats),
    Remember(&'a Stats),
    Store { values: &'a [(u32, u32)], reset: bool },
    Sent,
}

// All four write entrances share this exact read gate. Test the production
// edit and write callback on synthetic bytes/IO errors without a real path.
fn apply_stats_edit(
    source: std::io::Result<Vec<u8>>,
    edit: StatsEdit<'_>,
    persist: impl FnOnce(&GameStats),
) -> Result<(), StatsReadBlocked> {
    let existing = checked_stats_record(source)?;
    // A receipt cannot consume changes in an absent ledger.
    if matches!(edit, StatsEdit::Sent) && existing.is_none() {
        return Ok(());
    }
    let mut g = existing.unwrap_or_default();
    match edit {
        StatsEdit::Replace(s) => g = s.clone(),
        StatsEdit::Remember(stats) => g.stats = Some(stats.clone()),
        StatsEdit::Store { values, reset } => {
            if reset {
                g.reset = true;
                g.pending.clear();
            }
            for &(id, v) in values {
                g.pending.insert(id, v);
            }
        }
        StatsEdit::Sent => {
            g.pending.clear();
            g.reset = false;
        }
    }
    persist(&g);
    Ok(())
}

fn edit_stats(steam_id: SteamId, app_id: AppId, edit: StatsEdit<'_>) {
    if steam_id == 0 || app_id == 0 || is_ephemeral(steam_id) {
        return;
    }
    let _guard = STATS_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // Preserve Remember-me refusal even if it changed while waiting.
    if is_ephemeral(steam_id) { return; }
    let path = stats_path(steam_id, app_id);
    if let Err(reason) = apply_stats_edit(std::fs::read(&path), edit, |g| {
        if !is_ephemeral(steam_id) { write(&path, g); }
    }) {
        // Do not include private stats contents or account paths in logs.
        tracing::warn!("offline stats not saved: existing ledger unavailable ({reason:?})");
    }
}

pub fn load_stats(steam_id: SteamId, app_id: AppId) -> GameStats {
    if steam_id == 0 || app_id == 0 {
        return GameStats::default();
    }
    // The view retains the unavailable/default result, but no write entrance
    // uses this lossy API to initialize a prior unreadable ledger.
    checked_stats_record(std::fs::read(stats_path(steam_id, app_id)))
        .ok().flatten().unwrap_or_default()
}

pub fn save_stats(steam_id: SteamId, app_id: AppId, s: &GameStats) {
    edit_stats(steam_id, app_id, StatsEdit::Replace(s));
}

/// Remember stats Steam just sent (keeps pending offline changes).
pub fn remember_stats(steam_id: SteamId, app_id: AppId, stats: &Stats) {
    edit_stats(steam_id, app_id, StatsEdit::Remember(stats));
}

/// The game stored stats while offline: keep them for later and show them
/// to the game next time it starts offline.
pub fn store_offline(steam_id: SteamId, app_id: AppId, values: &[(u32, u32)], reset: bool) {
    edit_stats(steam_id, app_id, StatsEdit::Store { values, reset });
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
            let on = bits.checked_shr(a.bit).is_some_and(|v| v & 1 == 1);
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
    if steam_id == 0 {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir(steam_id).join("stats")) else { return Vec::new() };
    let mut pending: Vec<AppId> = entries
        .flatten()
        .filter_map(|e| e.path().file_stem()?.to_str()?.parse::<AppId>().ok())
        .filter(|app| {
            if *app == 0 {
                return false;
            }
            let g = load_stats(steam_id, *app);
            !g.pending.is_empty() || g.reset
        })
        .collect();
    pending.sort_unstable();
    pending
}

/// The pending changes were sent: forget them.
pub fn stats_sent(steam_id: SteamId, app_id: AppId) {
    edit_stats(steam_id, app_id, StatsEdit::Sent);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::protocol::{Achievement, Stat};

    #[test]
    fn late_receipt_covers_split_tail_without_inventing_seconds() {
        let original = PlaySession { app_id: 17, start: 100, seconds: 120, offline: true, reported: false };
        let receipt = |start, seconds| PlaySession { start, seconds, ..original.clone() };
        let partial = reconcile_play_receipts(std::slice::from_ref(&original), &[receipt(100, 60)]);
        assert_eq!(unsent_play_sessions(&partial), vec![receipt(160, 60)]);
        let full = reconcile_play_receipts(&partial, &[receipt(100, 300)]);
        assert_eq!(playtime_totals(&full), vec![(17, 120, 0)]);
        assert_eq!(full, vec![PlaySession { reported: true, ..original.clone() }]);
        assert!(unsent_play_sessions(&full).is_empty());
        assert_eq!(reconcile_play_receipts(&full, &[receipt(120, 10)]), full);
        assert_eq!(playtime_totals(&merge_play_sessions(&full, &[original.clone()])), vec![(17, 120, 0)]);
        let middle = reconcile_play_receipts(std::slice::from_ref(&original), &[receipt(140, 20)]);
        assert_eq!(unsent_play_sessions(&middle), vec![receipt(100, 40), receipt(160, 60)]);
    }

    #[test]
    fn totals_split_reported() {
        let s = |app, secs, reported| PlaySession { app_id: app, start: 1, seconds: secs, offline: true, reported };
        let t = playtime_totals(&[s(10, 60, true), s(10, 120, false), s(20, 30, false)]);
        // The two app-10 checkpoints start at the same instant: only the last 60s are unsent.
        assert_eq!(t, vec![(10, 120, 60), (20, 30, 30)]);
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

    fn synthetic_stats(crc: u32) -> Stats {
        Stats {
            crc,
            stats: vec![Stat { id: 1, name: "synthetic-stat".into(), kind: 1, value: 3, default: 1, ..Default::default() }],
            achievements: Vec::new(),
        }
    }

    #[test]
    fn w52_stats_all_write_entrances_preserve_bad_json_invalid_utf8_and_read_errors() {
        use std::io::ErrorKind;
        let baseline = synthetic_stats(7);
        let replacement = GameStats { stats: Some(baseline.clone()), pending: [(1, 9)].into_iter().collect(), reset: true };
        for edit in [
            StatsEdit::Replace(&replacement),
            StatsEdit::Remember(&baseline),
            StatsEdit::Store { values: &[(1, 5)], reset: false },
            StatsEdit::Store { values: &[(1, 5)], reset: true },
            StatsEdit::Sent,
        ] {
            // Include positional, wrong field types, and an invalid UTF-8
            // unknown field: serde defaults cannot launder malformed bytes.
            for (bytes, expected) in [
                (br#"{"stats":"#.to_vec(), StatsReadBlocked::InvalidSnapshot),
                (b"[]".to_vec(), StatsReadBlocked::InvalidSnapshot),
                (b"null".to_vec(), StatsReadBlocked::InvalidSnapshot),
                (br#"{"pending":true}"#.to_vec(), StatsReadBlocked::InvalidSnapshot),
                (b"{\"reset\":false,\"future\":\"\xff\"}".to_vec(), StatsReadBlocked::InvalidUtf8),
                (Vec::new(), StatsReadBlocked::InvalidSnapshot),
            ] {
                let original = bytes.clone();
                let mut storage = bytes;
                let source = Ok(storage.clone());
                let result = apply_stats_edit(source, edit, |next| {
                    storage = serde_json::to_vec(next).unwrap();
                });
                assert_eq!(result, Err(expected));
                assert_eq!(storage, original);
            }
            for kind in [ErrorKind::PermissionDenied, ErrorKind::InvalidData,
                ErrorKind::Interrupted, ErrorKind::Other, ErrorKind::IsADirectory]
            {
                let mut writes = 0;
                assert_eq!(apply_stats_edit(Err(kind.into()), edit, |_| writes += 1),
                    Err(StatsReadBlocked::Unreadable(kind)));
                assert_eq!(writes, 0);
            }
        }
    }

    #[test]
    fn w52_stats_only_missing_initializes_and_absent_receipt_does_not_create() {
        let baseline = synthetic_stats(12);
        let replacement = GameStats { stats: Some(baseline.clone()), pending: [(6, 9)].into_iter().collect(), reset: true };
        let edits = [
            (StatsEdit::Replace(&replacement), replacement.clone()),
            (StatsEdit::Remember(&baseline), GameStats { stats: Some(baseline.clone()), ..Default::default() }),
        ];
        for (edit, expected) in edits {
            let mut saved = None;
            assert_eq!(apply_stats_edit(Err(std::io::ErrorKind::NotFound.into()), edit, |next| saved = Some(next.clone())), Ok(()));
            assert_eq!(serde_json::to_value(saved.unwrap()).unwrap(), serde_json::to_value(expected).unwrap());
        }
        let mut saved = None;
        assert_eq!(apply_stats_edit(Err(std::io::ErrorKind::NotFound.into()),
            StatsEdit::Store { values: &[(4, 7)], reset: true }, |next| saved = Some(next.clone())), Ok(()));
        let saved = saved.unwrap();
        assert!(saved.stats.is_none() && saved.reset);
        assert_eq!(saved.pending, [(4, 7)].into_iter().collect());
        assert_eq!(apply_stats_edit(Err(std::io::ErrorKind::NotFound.into()), StatsEdit::Sent,
            |_| panic!("acknowledgement cannot create an absent ledger")), Ok(()));
        // An older valid empty object is not corruption; retain compatibility.
        let mut saved = None;
        assert_eq!(apply_stats_edit(Ok(b"{}".to_vec()), StatsEdit::Store { values: &[(2, 8)], reset: false },
            |next| saved = Some(next.clone())), Ok(()));
        assert_eq!(saved.unwrap().pending, [(2, 8)].into_iter().collect());
    }

    fn apply_stats_fixture(storage: &mut Vec<u8>, edit: StatsEdit<'_>) -> GameStats {
        apply_stats_edit(Ok(storage.clone()), edit, |next| {
            *storage = serde_json::to_vec(next).unwrap();
        }).unwrap();
        checked_stats_record(Ok(storage.clone())).unwrap().unwrap()
    }

    #[test]
    fn w52_stats_valid_incremental_edits_keep_baseline_pending_and_reset_until_ack() {
        let first = synthetic_stats(8);
        let second = synthetic_stats(9);
        let g = GameStats { stats: Some(first), pending: [(1, 4), (2, 99)].into_iter().collect(), reset: true };
        let mut storage = serde_json::to_vec(&g).unwrap();
        let updated = apply_stats_fixture(&mut storage, StatsEdit::Remember(&second));
        assert_eq!(updated.stats.unwrap().crc, 9);
        assert_eq!(updated.pending, g.pending);
        assert!(updated.reset);
        let updated = apply_stats_fixture(&mut storage, StatsEdit::Store { values: &[(1, 5), (3, 7)], reset: false });
        assert_eq!(updated.stats.as_ref().unwrap().crc, 9);
        assert_eq!(updated.pending, [(1, 5), (2, 99), (3, 7)].into_iter().collect());
        assert!(updated.reset);
        assert_eq!(offline_view(&updated).unwrap().stats[0].value, 5);
        let updated = apply_stats_fixture(&mut storage, StatsEdit::Store { values: &[(3, 10)], reset: true });
        assert_eq!(updated.stats.as_ref().unwrap().crc, 9);
        assert_eq!(updated.pending, [(3, 10)].into_iter().collect());
        assert!(updated.reset);
        let updated = apply_stats_fixture(&mut storage, StatsEdit::Sent);
        assert_eq!(updated.stats.as_ref().unwrap().crc, 9);
        assert!(updated.pending.is_empty() && !updated.reset);
        let replacement = GameStats { stats: Some(synthetic_stats(10)), pending: [(1, 22)].into_iter().collect(), reset: true };
        let updated = apply_stats_fixture(&mut storage, StatsEdit::Replace(&replacement));
        assert_eq!(serde_json::to_value(updated).unwrap(), serde_json::to_value(replacement).unwrap());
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

    #[test]
    fn offline_view_ignores_out_of_range_achievement_bits_safely() {
        let g = GameStats {
            stats: Some(Stats {
                crc: 1,
                stats: vec![],
                achievements: vec![Achievement { name: "BAD".into(), block: 21, bit: 64, ..Default::default() }],
            }),
            pending: [(21, u32::MAX)].into_iter().collect(),
            reset: false,
        };
        let v = offline_view(&g).unwrap();
        assert!(!v.achievements[0].unlocked);
    }

    #[test]
    fn inspect_account_reports_clear_reason_for_missing_mismatch_and_corrupt_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("account.json");
        let owner = (1u64 << 32) + 55;
        let other = (2u64 << 32) + 55;

        assert_eq!(inspect_account_at(&path, 0, "alice").unwrap_err(), OfflineUnavailable::InvalidAccount);
        assert_eq!(inspect_account_at(&path, owner, "  ").unwrap_err(), OfflineUnavailable::InvalidAccount);
        let missing = inspect_account_at(&path, owner, "alice").unwrap_err();
        assert_eq!(missing, OfflineUnavailable::NoCachedAccount);
        assert!(missing.reason().contains("online sign-in") || missing.reason().contains("offline mode"));

        std::fs::write(&path, "not valid json").unwrap();
        assert_eq!(inspect_account_at(&path, owner, "alice").unwrap_err(), OfflineUnavailable::CorruptCache);

        let valid = serde_json::json!({
            "steam_id": owner,
            "account": "Alice",
            "saved": 1_700_000_000,
            "apps": [{"app_id": 440, "name": "TF2", "kind": "game", "launch": []}]
        });
        std::fs::write(&path, valid.to_string()).unwrap();

        let ok = inspect_account_at(&path, owner, "alice").unwrap();
        assert_eq!(ok.steam_id, owner);
        assert_eq!(ok.apps.len(), 1);
        assert_eq!(inspect_account_at(&path, owner, "bob").unwrap_err(), OfflineUnavailable::AccountMismatch);
        assert_eq!(inspect_account_at(&path, other, "alice").unwrap_err(), OfflineUnavailable::AccountMismatch);
    }

    #[test]
    fn purge_account_removes_own_cache_and_preserves_aliased_foreign_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = (1u64 << 32) + 88;
        let foreign = (2u64 << 32) + 88;
        let acct_dir = tmp.path().join("88");
        std::fs::create_dir_all(acct_dir.join("stats")).unwrap();
        let snapshot = serde_json::json!({
            "steam_id": owner,
            "account": "Alice",
            "saved": 100,
            "apps": []
        });
        std::fs::write(acct_dir.join("account.json"), snapshot.to_string()).unwrap();
        std::fs::write(acct_dir.join("playtime.json"), "[]").unwrap();
        std::fs::write(acct_dir.join("stats").join("440.json"), "{}").unwrap();

        // A foreign 64-bit owner sharing the low 32 bits must not delete Alice's cache.
        purge_account_at(&acct_dir, foreign).unwrap();
        assert!(acct_dir.join("account.json").exists());
        assert!(acct_dir.join("playtime.json").exists());

        // SteamID 0 is always a no-op.
        purge_account_at(&acct_dir, 0).unwrap();
        assert!(acct_dir.exists());

        // Matching owner removes all cached state cleanly.
        purge_account_at(&acct_dir, owner).unwrap();
        assert!(!acct_dir.exists());
    }

    #[test]
    fn ephemeral_accounts_are_tracked_and_cleared_per_steam_id() {
        let alice = (9u64 << 32) + 901;
        let bob = (9u64 << 32) + 902;
        clear_ephemeral(alice);
        clear_ephemeral(bob);
        assert!(!is_ephemeral(0));
        assert!(!is_ephemeral(alice));
        mark_ephemeral(0);
        assert!(!is_ephemeral(0));
        mark_ephemeral(alice);
        assert!(is_ephemeral(alice));
        assert!(!is_ephemeral(bob));
        clear_ephemeral(alice);
        assert!(!is_ephemeral(alice));
    }

    fn offline_playtime_append_fixture() -> PlaySession {
        PlaySession {
            app_id: 440,
            start: 1000,
            seconds: 120,
            offline: true,
            reported: false,
        }
    }

    #[test]
    fn recording_offline_playtime_preserves_malformed_json() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("playtime.json");
        for original in [
            b"".as_slice(),
            br#"[{"app_id":440,"start":1000,"seconds":120,"offline":true},"#.as_slice(),
            br#"{"pending":[]}"#.as_slice(),
        ] {
            std::fs::write(&path, original).unwrap();
            record_play_at(&path, offline_playtime_append_fixture());
            assert_eq!(std::fs::read(&path).unwrap().as_slice(), original);
        }
    }

    #[test]
    fn recording_offline_playtime_preserves_non_utf8_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("playtime.json");
        let original = b"[{\xff}]";
        std::fs::write(&path, original).unwrap();
        record_play_at(&path, offline_playtime_append_fixture());
        assert_eq!(std::fs::read(&path).unwrap().as_slice(), original);
    }

    #[test]
    fn recording_offline_playtime_creates_a_missing_ledger() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("playtime.json");
        let pending = offline_playtime_append_fixture();
        assert_eq!(
            std::fs::read(&path).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        record_play_at(&path, pending.clone());
        let saved: Vec<PlaySession> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved, vec![pending]);
    }

    #[test]
    fn recording_offline_playtime_after_partial_ack_retains_receipt_and_delta() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("playtime.json");
        let initial = offline_playtime_append_fixture();
        record_play_at(&path, initial.clone());
        let ack = PlaySession { start: 1030, seconds: 30, ..initial.clone() };
        mark_reported_at(&path, std::slice::from_ref(&ack));

        let extended = PlaySession { seconds: 180, ..initial.clone() };
        record_play_at(&path, extended.clone());
        let committed_bytes = std::fs::read(&path).unwrap();
        record_play_at(&path, extended);
        assert_eq!(std::fs::read(&path).unwrap(), committed_bytes);
        let raw: Vec<PlaySession> = serde_json::from_slice(&committed_bytes).unwrap();
        assert_eq!(
            raw,
            vec![
                PlaySession { seconds: 30, ..initial.clone() },
                PlaySession { reported: true, ..ack },
                PlaySession { start: 1060, seconds: 120, ..initial },
            ]
        );
        assert_eq!(playtime_totals(&raw), vec![(440, 180, 150)]);
    }

    #[test]
    fn offline_playtime_merges_deterministically_without_double_counting() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("playtime.json");

        // Duplicate recordings of the same session do not double-count.
        let s1 = PlaySession { app_id: 440, start: 1_700_000_000, seconds: 120, offline: true, reported: false };
        record_play_at(&path, s1.clone());
        record_play_at(&path, s1.clone());
        // Invalid app_id == 0 is ignored.
        record_play_at(&path, PlaySession { app_id: 0, start: 1_700_000_000, seconds: 300, offline: true, reported: false });
        assert_eq!(play_sessions_at(&path), vec![s1.clone()]);
        assert_eq!(playtime_totals(&play_sessions_at(&path)), vec![(440, 120, 120)]);

        // Checkpointing a longer duration for the same session extends it instead of duplicating.
        let s1_longer = PlaySession { seconds: 300, ..s1.clone() };
        record_play_at(&path, s1_longer.clone());
        assert_eq!(play_sessions_at(&path), vec![s1_longer.clone()]);
        assert_eq!(playtime_totals(&play_sessions_at(&path)), vec![(440, 300, 300)]);

        // Reconnect reports the 300s session; effective playtime never double-counts.
        assert_eq!(reconnect_playtime_minutes(Some(10), &play_sessions_at(&path), 440), Some(15));
        mark_reported_at(&path, &[s1_longer.clone()]);
        let after_report = play_sessions_at(&path);
        assert_eq!(playtime_totals(&after_report), vec![(440, 300, 0)]);
        assert_eq!(reconnect_playtime_minutes(Some(15), &after_report, 440), Some(15));

        // Replaying the already-reported span is a no-op; continuing past it records only the delta.
        record_play_at(&path, s1_longer.clone());
        assert_eq!(playtime_totals(&play_sessions_at(&path)), vec![(440, 300, 0)]);
        let continued = PlaySession { seconds: 480, ..s1 };
        record_play_at(&path, continued);
        let with_delta = play_sessions_at(&path);
        assert_eq!(playtime_totals(&with_delta), vec![(440, 480, 180)]);
        assert_eq!(reconnect_playtime_minutes(Some(15), &with_delta, 440), Some(18));

        // Direct deduplication in playtime_totals handles duplicate reported/unreported copies.
        let dup_slice = vec![
            PlaySession { app_id: 570, start: 5000, seconds: 180, offline: true, reported: true },
            PlaySession { app_id: 570, start: 5000, seconds: 180, offline: true, reported: false },
            PlaySession { app_id: 570, start: 6000, seconds: 60, offline: false, reported: false },
            PlaySession { app_id: 570, start: 6000, seconds: 60, offline: false, reported: false },
        ];
        assert_eq!(playtime_totals(&dup_slice), vec![(570, 240, 60)]);
        assert_eq!(reconnect_playtime_minutes(Some(100), &dup_slice, 570), Some(101));
        assert_eq!(reconnect_playtime_minutes(None, &dup_slice, 570), Some(1));
    }

    #[test]
    fn w52_offline_startup_reason_is_exact_and_never_a_permission() {
        for cause in [OfflineUnavailable::InvalidAccount, OfflineUnavailable::NoCachedAccount,
            OfflineUnavailable::AccountMismatch, OfflineUnavailable::CorruptCache] {
            assert!(OfflineUnavailable::is_startup_reason(cause.reason()));
            assert!(!cause.is_retryable());
            assert!(!OfflineUnavailable::is_startup_reason(&format!("{} (detail)", cause.reason())));
        }
        for unrelated in ["", "Offline", "The login session expired, try again",
            "request timed out", "No personal license"] {
            assert!(!OfflineUnavailable::is_startup_reason(unrelated));
        }
    }

    #[test]
    fn uncached_first_launch_returns_actionable_non_retryable_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_path = tmp.path().join("account.json");
        let fresh_owner = (7u64 << 32) + 404;

        // First-time launch with no cached account fails cleanly with an actionable reason.
        let err = inspect_account_at(&missing_path, fresh_owner, "newuser").unwrap_err();
        assert_eq!(err, OfflineUnavailable::NoCachedAccount);
        assert!(!err.is_retryable());
        assert_eq!(err.to_string(), err.reason());
        assert!(err.reason().contains("signed in online"));

        // Every OfflineUnavailable variant is non-retryable and has a non-empty reason.
        for variant in [
            OfflineUnavailable::InvalidAccount,
            OfflineUnavailable::NoCachedAccount,
            OfflineUnavailable::AccountMismatch,
            OfflineUnavailable::CorruptCache,
        ] {
            assert!(!variant.is_retryable());
            assert!(!variant.reason().trim().is_empty());
            assert_eq!(variant.to_string(), variant.reason());
        }

        // Empty, whitespace, truncated, or directory paths fail as CorruptCache without panicking.
        for bad in ["", "   ", "{", "[]"] {
            std::fs::write(&missing_path, bad).unwrap();
            assert_eq!(
                inspect_account_at(&missing_path, fresh_owner, "newuser").unwrap_err(),
                OfflineUnavailable::CorruptCache
            );
        }
        let dir_path = tmp.path().join("not-a-file");
        std::fs::create_dir_all(&dir_path).unwrap();
        assert_eq!(
            inspect_account_at(&dir_path, fresh_owner, "newuser").unwrap_err(),
            OfflineUnavailable::CorruptCache
        );

        // Ephemeral ("Remember me" refused) accounts never enter offline mode.
        let ephemeral_id = (7u64 << 32) + 405;
        mark_ephemeral(ephemeral_id);
        assert_eq!(
            inspect_account_for(ephemeral_id, "tempuser").unwrap_err(),
            OfflineUnavailable::NoCachedAccount
        );
        clear_ephemeral(ephemeral_id);
    }

    #[test]
    fn cached_offline_multi_account_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let alice_id = (1u64 << 32) + 1001;
        let bob_id = (1u64 << 32) + 1002;
        let aliased_alice = (2u64 << 32) + 1001;

        let alice_dir = tmp.path().join("1001");
        let bob_dir = tmp.path().join("1002");
        let alice_account_path = alice_dir.join("account.json");
        let bob_account_path = bob_dir.join("account.json");

        let alice_cache: AccountCache = serde_json::from_value(serde_json::json!({
            "steam_id": alice_id,
            "account": "Alice",
            "persona_name": "AliceP",
            "saved": 1_700_000_100,
            "apps": [
                {"app_id": 440, "name": "TF2", "kind": "game", "launch": [], "install_dir": "Team Fortress 2"}
            ]
        }))
        .unwrap();
        let bob_cache: AccountCache = serde_json::from_value(serde_json::json!({
            "steam_id": bob_id,
            "account": "Bob",
            "persona_name": "BobP",
            "saved": 1_700_000_200,
            "apps": [
                {"app_id": 620, "name": "Portal 2", "kind": "game", "launch": [], "install_dir": "Portal 2"}
            ]
        }))
        .unwrap();
        let aliased_cache: AccountCache = serde_json::from_value(serde_json::json!({
            "steam_id": aliased_alice,
            "account": "Intruder",
            "saved": 1_700_000_300,
            "apps": [
                {"app_id": 999, "name": "Foreign", "kind": "game", "launch": []}
            ]
        }))
        .unwrap();

        let gaps = crate::pics::Gaps::default();
        let mut writes = BTreeMap::new();
        save_confirmed_account_at(&alice_account_path, &mut writes, &alice_cache, 1, &gaps);
        save_confirmed_account_at(&bob_account_path, &mut writes, &bob_cache, 2, &gaps);
        // An aliased 64-bit owner sharing the low 32-bit directory cannot overwrite Alice's snapshot.
        save_confirmed_account_at(&alice_account_path, &mut writes, &aliased_cache, 3, &gaps);

        let loaded_alice = inspect_account_at(&alice_account_path, alice_id, "alice").unwrap();
        assert_eq!(loaded_alice.steam_id, alice_id);
        assert_eq!(loaded_alice.apps.len(), 1);
        assert_eq!(loaded_alice.apps[0].app_id, 440);
        assert_eq!(loaded_alice.apps[0].install_dir, "Team Fortress 2");

        let loaded_bob = inspect_account_at(&bob_account_path, bob_id, "BOB").unwrap();
        assert_eq!(loaded_bob.steam_id, bob_id);
        assert_eq!(loaded_bob.apps.len(), 1);
        assert_eq!(loaded_bob.apps[0].app_id, 620);
        assert_eq!(loaded_bob.apps[0].install_dir, "Portal 2");

        // Cross-account inspection fails closed with AccountMismatch.
        assert_eq!(
            inspect_account_at(&alice_account_path, bob_id, "bob").unwrap_err(),
            OfflineUnavailable::AccountMismatch
        );
        assert_eq!(
            inspect_account_at(&alice_account_path, aliased_alice, "intruder").unwrap_err(),
            OfflineUnavailable::AccountMismatch
        );
        assert_eq!(
            inspect_account_at(&bob_account_path, alice_id, "alice").unwrap_err(),
            OfflineUnavailable::AccountMismatch
        );

        // Offline playtime files are isolated per account directory.
        let alice_playtime = alice_dir.join("playtime.json");
        let bob_playtime = bob_dir.join("playtime.json");
        record_play_at(
            &alice_playtime,
            PlaySession { app_id: 440, start: 1_700_001_000, seconds: 240, offline: true, reported: false },
        );
        record_play_at(
            &bob_playtime,
            PlaySession { app_id: 620, start: 1_700_002_000, seconds: 600, offline: true, reported: false },
        );
        assert_eq!(playtime_totals(&play_sessions_at(&alice_playtime)), vec![(440, 240, 240)]);
        assert_eq!(playtime_totals(&play_sessions_at(&bob_playtime)), vec![(620, 600, 600)]);
    }

    #[test]
    fn idempotent_playtime_reconciliation_across_reconnect_flaps() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("playtime.json");

        // Record an offline session and flush it on reconnect #1.
        let initial = PlaySession { app_id: 440, start: 1_700_000_000, seconds: 180, offline: true, reported: false };
        record_play_at(&path, initial.clone());
        let first_batch = unsent_play_sessions(&play_sessions_at(&path));
        assert_eq!(first_batch, vec![initial.clone()]);

        // Simulate in-flight checkpoint extension while the reconnect #1 RPC is still in flight.
        let extended = PlaySession { seconds: 300, ..initial.clone() };
        record_play_at(&path, extended);
        assert_eq!(playtime_totals(&play_sessions_at(&path)), vec![(440, 300, 300)]);

        // Reconnect #1 RPC succeeds for the 180s snapshot: only the 120s tail remains unsent.
        mark_reported_at(&path, &first_batch);
        let after_first = play_sessions_at(&path);
        assert_eq!(playtime_totals(&after_first), vec![(440, 300, 120)]);
        let second_batch = unsent_play_sessions(&after_first);
        assert_eq!(
            second_batch,
            vec![PlaySession { app_id: 440, start: 1_700_000_180, seconds: 120, offline: true, reported: false }]
        );
        assert_eq!(reconnect_playtime_minutes(Some(13), &after_first, 440), Some(15));

        // Flaky network flap re-applies the first receipt repeatedly: strictly idempotent.
        mark_reported_at(&path, &first_batch);
        mark_reported_at(&path, &first_batch);
        assert_eq!(play_sessions_at(&path), after_first);

        // Reconnect #2 flushes the 120s delta; repeated mark_reported calls stay idempotent.
        mark_reported_at(&path, &second_batch);
        mark_reported_at(&path, &second_batch);
        let after_second = play_sessions_at(&path);
        assert_eq!(playtime_totals(&after_second), vec![(440, 300, 0)]);
        assert!(unsent_play_sessions(&after_second).is_empty());
        assert_eq!(reconnect_playtime_minutes(Some(15), &after_second, 440), Some(15));

        // Order independence of merge_play_sessions across pending/reported permutations.
        let pending_long = PlaySession { app_id: 570, start: 2_000, seconds: 300, offline: true, reported: false };
        let reported_short = PlaySession { app_id: 570, start: 2_000, seconds: 180, offline: true, reported: true };
        let reported_long = PlaySession { app_id: 570, start: 2_000, seconds: 300, offline: true, reported: true };
        assert_eq!(
            merge_play_sessions(&[pending_long.clone()], &[reported_short.clone()]),
            merge_play_sessions(&[reported_short.clone()], &[pending_long])
        );
        assert_eq!(
            merge_play_sessions(&[reported_short.clone()], &[reported_long.clone()]),
            merge_play_sessions(&[reported_long], &[reported_short])
        );

        // Legacy duplicate entries on disk are normalized before upload.
        let legacy_path = tmp.path().join("legacy-playtime.json");
        let legacy_raw = vec![initial.clone(), initial.clone()];
        write(&legacy_path, &legacy_raw);
        assert_eq!(play_sessions_at(&legacy_path), vec![initial.clone()]);
        assert_eq!(unsent_play_sessions(&play_sessions_at(&legacy_path)), vec![initial.clone()]);

        // Marking reported on a missing/purged file never resurrects deleted sessions.
        let purged_path = tmp.path().join("purged-playtime.json");
        mark_reported_at(&purged_path, &[initial]);
        assert!(play_sessions_at(&purged_path).is_empty());
    }

    #[test]
    fn reconnect_cache_refresh_and_status_recovery_across_flaps() {
        let mut refresh = CacheRefresh::default();
        // Offline startup cannot publish snapshots before an online catalog refresh completes.
        assert!(!refresh.can_publish(false));
        assert!(!refresh.can_publish(true));

        // First reconnect starts a refresh, then flakes before the response returns.
        let flap1 = refresh.begin(true);
        refresh.disconnected();
        assert!(!refresh.received(flap1));
        assert!(!refresh.can_publish(true));

        // Second reconnect succeeds; stale flap1 response is ignored while flap2 restores online publish readiness.
        let flap2 = refresh.begin(true);
        assert!(!refresh.received(flap1));
        assert!(refresh.received(flap2));
        assert!(refresh.can_publish(true));
        assert!(!refresh.can_publish(false));

        // Another disconnect immediately revokes publish readiness until a fresh online refresh completes.
        refresh.disconnected();
        assert!(!refresh.can_publish(true));
        let flap3 = refresh.begin(true);
        assert!(!refresh.received(flap2));
        assert!(refresh.received(flap3));
        assert!(refresh.can_publish(true));
    }

    #[test]
    fn w52_m27v_offline_startup_reasons_stay_exact_across_account_switch_and_ephemeral() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("account.json");
        let alice = (7u64 << 32) + 701;
        let bob = (7u64 << 32) + 702;

        // Uncached account yields an exact non-retryable startup reason requiring online sign-in.
        let uncached = inspect_account_at(&path, alice, "alice").unwrap_err();
        assert_eq!(uncached, OfflineUnavailable::NoCachedAccount);
        assert!(OfflineUnavailable::is_startup_reason(uncached.reason()));
        assert!(!uncached.is_retryable());

        // Switching to another account against Alice's cache yields AccountMismatch,
        // never Alice's snapshot or a retryable error.
        let snapshot = serde_json::json!({
            "steam_id": alice,
            "account": "alice",
            "saved": 1_700_000_000,
            "apps": []
        });
        std::fs::write(&path, snapshot.to_string()).unwrap();
        assert!(inspect_account_at(&path, alice, "ALICE").is_ok());
        let switched = inspect_account_at(&path, bob, "bob").unwrap_err();
        assert_eq!(switched, OfflineUnavailable::AccountMismatch);
        assert!(OfflineUnavailable::is_startup_reason(switched.reason()));
        assert!(!switched.is_retryable());

        // Ephemeral account ("Remember me" refused) cannot enter offline mode even if inspected.
        mark_ephemeral(bob);
        let ephemeral = inspect_account_for(bob, "bob").unwrap_err();
        assert_eq!(ephemeral, OfflineUnavailable::NoCachedAccount);
        assert!(OfflineUnavailable::is_startup_reason(ephemeral.reason()));
        clear_ephemeral(bob);
    }
}
