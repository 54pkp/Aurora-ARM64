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
        tracing::warn!("couldn't save {}: {e}", path.display());
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The last successful sign-in, enough to show the library offline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountCache {
    pub steam_id: SteamId,
    pub account: String,
    pub persona_name: String,
    pub avatar_hash: Option<String>,
    pub country: String,
    pub apps: Vec<OwnedApp>,
    pub friends: Vec<(SteamId, Relationship)>,
    /// Friends' names and avatars (their status isn't kept: it's unknown offline).
    pub personas: Vec<Persona>,
    /// Unix seconds of the snapshot.
    pub saved: u64,
}

pub fn load_account(steam_id: SteamId) -> Option<AccountCache> {
    read(&dir(steam_id).join("account.json"))
}

pub fn save_account(cache: &AccountCache) {
    if cache.steam_id == 0 || cache.apps.is_empty() {
        return; // Never replace a good snapshot with an empty one.
    }
    write(&dir(cache.steam_id).join("account.json"), cache);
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
    read(&cloud_path(steam_id)).unwrap_or_default()
}

// A queue entry points at a live directory. After a local-only run that
// directory no longer represents the session which requested the upload.
// Keep the old queue (including its path) visible. A separate per-account
// marker suppresses unattended retries until a successful, authorized sync.
static CLOUD_QUEUE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn pending_checked(steam_id: SteamId) -> std::io::Result<Vec<(AppId, PathBuf)>> {
    match std::fs::read(cloud_path(steam_id)) {
        Ok(data) => serde_json::from_slice(&data).map_err(std::io::Error::other),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn pending_write(steam_id: SteamId, list: &[(AppId, PathBuf)]) -> std::io::Result<()> {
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
    if pending_checked(steam_id)?.iter().any(|(a, _)| *a == app_id) {
        crate::store::write_private(&hold_path(steam_id, app_id), b"held")?;
    }
    Ok(())
}

pub fn add_cloud_pending(steam_id: SteamId, app_id: AppId, install_dir: &Path) {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    let Ok(mut list) = pending_checked(steam_id) else {
        tracing::warn!("Could not read the cloud queue. Keeping it unchanged.");
        return;
    };
    // Never replace an earlier, paused directory with a different library.
    if !retry_cloud_pending(steam_id, app_id) && list.iter().any(|(a, _)| *a == app_id) {
        return;
    }
    list.retain(|(a, _)| *a != app_id);
    list.push((app_id, install_dir.to_path_buf()));
    if let Err(e) = pending_write(steam_id, &list) {
        tracing::warn!("Could not update the cloud queue: {e}");
    }
}

pub fn remove_cloud_pending(steam_id: SteamId, app_id: AppId) {
    finish_pending(steam_id, app_id, None);
}

pub(crate) fn complete_cloud_pending(steam_id: SteamId, app_id: AppId, dir: &Path) {
    finish_pending(steam_id, app_id, Some(dir));
}

fn finish_pending(steam_id: SteamId, app_id: AppId, dir: Option<&Path>) {
    let _guard = CLOUD_QUEUE.lock().unwrap_or_else(|p| p.into_inner());
    let Ok(mut list) = pending_checked(steam_id) else { return };
    if list.iter().any(|(a, d)| *a == app_id && dir.is_some_and(|p| d != p)) {
        return;
    }
    let before = list.len();
    list.retain(|(a, _)| *a != app_id);
    if list.len() != before && pending_write(steam_id, &list).is_err() {
        return;
    }
    if !retry_cloud_pending(steam_id, app_id) {
        if let Err(e) = crate::store::write_private(&hold_path(steam_id, app_id), b"clear") {
            tracing::warn!("Cloud retry remains paused: {e}");
        }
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
