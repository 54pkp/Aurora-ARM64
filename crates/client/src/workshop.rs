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

/// Every item this account subscribes to for `app`.
pub async fn subscribed(conn: &Connection, me: SteamId, app: AppId) -> Result<Vec<u64>, String> {
    let mut ids = Vec::new();
    for page in 1..=20 {
        let req = CPublishedFileGetUserFilesRequest {
            steamid: Some(me),
            appid: Some(app),
            page: Some(page),
            numperpage: Some(100),
            r#type: Some("mysubscriptions".into()),
            ids_only: Some(true),
            return_vote_data: Some(false),
            ..Default::default()
        };
        let r: CPublishedFileGetUserFilesResponse = conn.call("PublishedFile.GetUserFiles#1", &req).await.map_err(|e| e.to_string())?;
        let got = r.publishedfiledetails.len();
        ids.extend(r.publishedfiledetails.iter().map(|d| d.publishedfileid()));
        if got < 100 || ids.len() as u32 >= r.total() {
            break;
        }
    }
    Ok(ids)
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
        let fetched = fetch_batch(batch_ids.clone()).await?;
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
    sync_with_catalogue(
        conn, me, app, library, cell_id, items, options, subscribed(conn, me, app),
        |batch| async move {
            let req = CPublishedFileGetDetailsRequest {
                publishedfileids: batch,
                includechildren: Some(true),
                ..Default::default()
            };
            conn.call("PublishedFile.GetDetails#1", &req).await.map_err(|e| e.to_string())
        },
    ).await
}

#[allow(clippy::too_many_arguments)]
async fn sync_with_catalogue<F, Fut>(
    conn: &Connection,
    me: SteamId,
    app: AppId,
    library: &Path,
    cell_id: u32,
    items: Vec<u64>,
    options: SyncOptions,
    subscriptions: impl std::future::Future<Output = Result<Vec<u64>, String>>,
    mut details: F,
) -> Result<Report, String>
where
    F: FnMut(Vec<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<CPublishedFileGetDetailsResponse, String>>,
{
    let ids = if items.is_empty() { subscriptions.await? } else { items };
    let mut report = Report::default();
    let seed_ids: Vec<u64> = ids.into_iter().filter(|&id| id != 0).collect();
    if seed_ids.is_empty() {
        return Ok(report);
    }

    let owned = workshop_record_path(library, app).ok_or("Aurora Workshop record directory unavailable")?;
    let private = owned.parent().ok_or("invalid Aurora Workshop record")?;
    let ws = private.join("workshop");
    let record = Record::read(&owned, app).map_err(|e| e.to_string())?;
    let external = depot::install::resolve_inside(library, "steamapps/workshop").ok();
    let external_items = external.as_deref().and_then(|p| steam_records(p, app).ok()).unwrap_or_default();
    let (resolved, _, gaps) = resolve_dependencies_bfs(
        seed_ids,
        MAX_DEPENDENCY_DEPTH,
        MAX_DEPENDENCY_ITEMS,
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

    let mut pending: std::collections::BTreeSet<u64> = resolved.iter().map(|(id, _)| *id).collect();
    let mut cdn: Option<Arc<depot::Cdn>> = None;
    for (_, d) in &resolved {
        let id = d.publishedfileid();
        match take_detail(&mut pending, app, id, d.consumer_appid(), d.banned(), d.result() == 1) {
            None => continue,
            Some(false) => {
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
                report.failed.push((id, title, e.to_string()));
                continue;
            }
        };
        let external_dir = external.as_deref().and_then(|ws|
            depot::install::resolve_inside(ws, &format!("content/{app}/{id}")).ok()
        ).is_some_and(|p| p.is_dir());
        let owned_current = record.installed.get(&id)
            .is_some_and(|i| i.manifest == manifest && i.updated >= d.time_updated());
        let steam_current = external_items.get(&id).is_some_and(|(m, t)|
            *m == Some(manifest) && t.is_some_and(|n| n >= u64::from(d.time_updated())));
        // Also recognize pre-isolation Aurora records whose files are still
        // in the old library. Never overwrite or purge those files.
        if (owned_current && (dir.is_dir() || external_dir)) || (external_dir && steam_current) {
            continue;
        }
        let result = if manifest != 0 {
            if cdn.is_none() {
                let mut servers = crate::download::content_servers_for_app(conn, cell_id, Some(app)).await?;
                let valid_preferred = options.preferred_host.clone().filter(|h| depot::cdn::valid_host(h));
                if let Some(host) = valid_preferred.as_ref() {
                    if let Some(pos) = servers.iter().position(|s| s.host == *host || s.effective_vhost() == host.as_str()) {
                        let entry = servers.remove(pos);
                        servers.insert(0, entry);
                    } else {
                        servers.insert(0, depot::Server::simple(host.clone(), true, 0.0));
                    }
                }
                let mut builder = depot::Cdn::new(servers)
                    .with_proxy(crate::download::cdn_proxy_config())
                    .with_auth_provider(crate::download::cdn_auth_provider(conn.clone(), app));
                if let Some(host) = valid_preferred {
                    builder = builder.with_preferred_host(host);
                }
                let c = Arc::new(builder);
                if c.server_count() == 0 {
                    report.failed.push((id, title, "Steam returned no eligible content servers".into()));
                    continue;
                }
                c.rank().await;
                cdn = Some(c);
            }
            depot_item(conn, cdn.clone().unwrap(), app, manifest, &dir, options.concurrency, options.limit_kbps).await
        } else if !d.file_url().is_empty() {
            if d.file_size() > MAX_LEGACY_ITEM_BYTES as u64 {
                Err("Workshop item exceeds 512 MiB limit".into())
            } else {
                legacy_item(d.file_url(), d.filename(), &[], &dir).await
            }
        } else {
            Err("Steam has no files for this item".into())
        };
        match result {
            Ok(size) => {
                tracing::info!("workshop {app}/{id} ({title}): {size} bytes");
                // Merge only the completed item against the latest private
                // record; a simultaneous sync must not revert a sibling item.
                record_completed_item(&owned, app, id, Installed { size, updated: d.time_updated(), manifest, subscribed_by: me })?;
                report.downloaded.push((id, title));
            }
            Err(e) => {
                tracing::warn!("workshop {app}/{id}: {e}");
                report.failed.push((id, title, e));
            }
        }
    }
    // Not returned is different from not queried. Never declare bounded,
    // unvisited children installed, absent, or successfully synchronized.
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

/// An item stored as a manifest in the game's depot (depot id = app id).
async fn depot_item(
    conn: &Connection,
    cdn: Arc<depot::Cdn>,
    app: AppId,
    gid: u64,
    dir: &Path,
    concurrency: u32,
    limit_kbps: u64,
) -> Result<u64, String> {
    let key = crate::download::depot_key(conn, app, app).await.map_err(|e| e.to_string())?;
    let code = crate::download::request_code(conn, app, app, gid, "public").await.map_err(|e| e.to_string())?;
    let raw = cdn.manifest(app, gid, code).await.map_err(|e| e.to_string())?;
    let mut manifest = depot::Manifest::from_cdn(&raw).map_err(|e| e.to_string())?;
    manifest.decrypt_names(&key).map_err(|e| e.to_string())?;
    let size = manifest.original_size;
    depot::install::ensure_real_dir(dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let job = depot::DepotJob { depot: app, manifest, key, old: None };
    depot::install(cdn, dir, vec![job], workshop_progress(concurrency, limit_kbps)).await.map_err(|e| e.to_string())?;
    Ok(size)
}

fn legacy_http() -> &'static reqwest::Client {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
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
            }))
            .build()
            .unwrap_or_default()
    })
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

/// An old-style item: one file on Steam's UGC servers.
async fn legacy_item(url: &str, filename: &str, file_sha: &[u8], dir: &Path) -> Result<u64, String> {
    let parsed_url = validate_https_url(url)?;
    let _ = parse_expected_sha1(file_sha)?;
    let name = safe_legacy_filename(filename);

    let mut resp = legacy_http()
        .get(parsed_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?;
    if resp.url().scheme() != "https" {
        return Err("refusing non-HTTPS Workshop redirect".into());
    }
    if resp.content_length().is_some_and(|len| len > MAX_LEGACY_ITEM_BYTES as u64) {
        return Err("Workshop item exceeds 512 MiB limit".into());
    }
    let init_cap = resp.content_length().unwrap_or(0).min(1024 * 1024) as usize;
    let mut bytes = Vec::with_capacity(init_cap);
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        append_capped(&mut bytes, &chunk, MAX_LEGACY_ITEM_BYTES)?;
    }
    publish_legacy_item_bytes(dir, &name, &bytes, file_sha)
}

/// The complete-body publication seam; never reached on a failed fetch.
/// Keep the real checksum and private-write guards in this shared path.
fn publish_legacy_item_bytes(dir: &Path, name: &str, bytes: &[u8], file_sha: &[u8]) -> Result<u64, String> {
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
    crate::store::write_private(&target, bytes).map_err(|e| e.to_string())?;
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
            let id = key.parse::<u64>().ok().filter(|id| *id != 0).ok_or_else(invalid)?;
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
        return Err("invalid Workshop item identifier".into());
    }
    let owned = workshop_record_path(library, app).ok_or("Aurora Workshop record unavailable")?;
    let ws = owned.parent().ok_or("invalid Aurora Workshop record")?.join("workshop");
    let item = workshop_item_handle(&ws, app, file_id, 0, 0);
    Record::update(&owned, app, |record| {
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
    }).map_err(|e| e.to_string())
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
            Err(_) => view.incomplete = true,
        }
        let ws = file.parent()?.join("workshop");
        if inspect_content(&ws, app, &private_rows, &mut view).is_none() { view.incomplete = true; }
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
                Err(_) => view.incomplete = true,
            }
            if inspect_content(&ws, app, &external_rows, &mut view).is_none() { view.incomplete = true; }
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
            let (_, visited, gaps) = resolve_dependencies_bfs(vec![1], 4, 3, |batch| async move {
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
            let (resolved, visited, gaps) = resolve_dependencies_bfs(vec![1, 2], 4, 8, |batch| async move {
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
}
