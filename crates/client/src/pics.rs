//! Resolving owned licenses into named apps via PICS (Steam's product info service).
//!
//! licenses -> package info (binary KV, lists app ids) -> app access tokens
//! -> app info (text KV with name, type, launch options).

use crate::Error;
use model::{AppId, LaunchOption, OwnedApp};
use net::{Connection, emsg};
use proto::*;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::time::Duration;

type Result<T> = std::result::Result<T, Error>;

/// App types shown in the library.
const LIBRARY_TYPES: &[&str] = &["game", "demo", "application", "tool", "music", "video", "dlc"];

/// Bump when [`parse_localized_app`] reads something new, so saved libraries are
/// fetched again in full instead of missing the new field.
// Preserve the Linux/Windows split when migrating the old negative cache.
const PREVIOUS_PARSE_VERSION: u32 = if cfg!(target_os = "linux") { 5 } else { 4 };
const PARSE_VERSION: u32 = PREVIOUS_PARSE_VERSION + 16;
/// A full refresh at least this often, whatever the change numbers say.
const FULL_EVERY: u64 = 7 * 24 * 60 * 60;

/// What the last library refresh found, so the next sign-in only asks
/// Steam for what changed since (PICS change numbers, like Steam's own
/// appinfo cache) instead of every app the account owns.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Cache {
    // The directory key is only the low 32 bits of the Steam ID.
    owner: model::SteamId,
    parse_version: u32,
    /// Menu language used for names and artwork, not depot language.
    language: String,
    app_version: String,
    /// Unix seconds of the last full refresh.
    full_at: u64,
    change_number: u32,
    /// Each owned package's app ids.
    packages: BTreeMap<u32, Vec<AppId>>,
    /// Library apps, as resolved.
    apps: Vec<OwnedApp>,
    /// Other app ids already looked at (not shown in the library).
    others: BTreeSet<AppId>,
}

impl Cache {
    fn matches_language(&self, language: &str) -> bool {
        // Empty on pre-localization caches. Do not reuse untranslated names.
        !self.language.is_empty() && self.language == language
    }
}

// Transport gaps are properties of this refresh, never ownership grants.
// They do not belong in account.json or pics.json.
pub(super) struct Catalog {
    pub(super) apps: Vec<OwnedApp>,
    pub(super) gaps: Gaps,
    pub(super) checkpoint: Option<Checkpoint>,
    pub(super) withdrawn: HashSet<AppId>,
}

#[cfg(test)]
impl Catalog {
    pub(super) fn fixture(expected: &[AppId], resolved: &[AppId], withdrawn: &[AppId]) -> Self {
        let cache = Cache {
            packages: BTreeMap::from([(1, expected.to_vec())]),
            apps: resolved.iter().map(|&app_id| OwnedApp { app_id, ..Default::default() }).collect(),
            ..Default::default()
        };
        let gaps = Gaps::from_cache(&cache, &[(1, 0)]);
        Self { apps: cache.apps.clone(), gaps, checkpoint: Some(Checkpoint(cache)), withdrawn: withdrawn.iter().copied().collect() }
    }
}

pub(super) struct Checkpoint(Cache);

impl Checkpoint {
    pub(super) fn publish(self) {
        static WRITES: std::sync::Mutex<BTreeMap<model::SteamId, u64>> =
            std::sync::Mutex::new(BTreeMap::new());
        let owner = self.0.owner;
        let order = crate::offline::snapshot_number();
        tokio::task::spawn_blocking(move || {
            let Ok(bytes) = serde_json::to_vec(&self.0) else { return };
            let Ok(mut writes) = WRITES.lock() else { return };
            crate::offline::publish_in_order(&mut writes, owner, order, || {
                if crate::offline::is_ephemeral(owner) { return false; }
                match write_checkpoint(&cache_path(owner), &self.0, &bytes, || {
                    crate::offline::load_account(owner).map(|account| account.steam_id)
                }) {
                    Ok(true) => true,
                    Ok(false) => {
                        tracing::warn!("PICS checkpoint kept: owner or persisted watermark not verified");
                        false
                    }
                    Err(e) => {
                        tracing::warn!("PICS checkpoint could not be saved ({:?})", e.kind());
                        false
                    }
                }
            });
        });
    }
}

#[derive(Deserialize)]
struct CheckpointWatermark {
    #[serde(default)]
    owner: model::SteamId,
    change_number: u32,
    full_at: u64,
}

// Recheck on disk under the publication lock, rather than trusting the
// snapshot read before a slow refresh. A legacy file without an owner is
// replaceable only with a verified account snapshot for this directory.
fn write_checkpoint(
    path: &std::path::Path, next: &Cache, bytes: &[u8],
    legacy_owner: impl FnOnce() -> Option<model::SteamId>,
) -> std::io::Result<bool> {
    if next.owner == 0 || next.change_number == 0 || next.full_at == 0 { return Ok(false); }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            let text = std::fs::read_to_string(path)?;
            if !text.trim_start().starts_with('{') { return Ok(false); }
            let Ok(old) = serde_json::from_str::<CheckpointWatermark>(&text) else { return Ok(false); };
            let owner = if old.owner == 0 { legacy_owner() } else { Some(old.owner) };
            if owner != Some(next.owner) || old.change_number > next.change_number || old.full_at > next.full_at {
                return Ok(false);
            }
        }
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    crate::store::write_private(path, bytes)?;
    Ok(true)
}

fn cache_for_owner(owner: model::SteamId, cache: Cache) -> Option<Cache> {
    (owner != 0 && cache.owner == owner).then_some(cache)
}

/// Remove known revoked memberships even when another package is incomplete.
/// An unreturned still-licensed package remains uncertain, not revoked.
fn withdrawn_apps(
    prior: &BTreeMap<u32, Vec<AppId>>, observed: &BTreeMap<u32, Vec<AppId>>,
    licenses: &[(u32, u64)],
) -> HashSet<AppId> {
    let owned: HashSet<_> = licenses.iter().map(|(id, _)| *id).collect();
    let remaining: HashSet<_> = observed.values().flatten().copied().chain(
        prior.iter().filter(|(id, _)| owned.contains(*id) && !observed.contains_key(*id))
            .flat_map(|(_, ids)| ids.iter().copied())
    ).collect();
    prior.values().flatten().copied().filter(|id| !remaining.contains(id)).collect()
}

#[derive(Default)]
pub(super) struct Gaps {
    packages: bool,
    apps: HashSet<AppId>,
    // An older visible app may be absent from even an apparently complete
    // sparse package reply. Without its verified prior membership there is
    // no proof that the user lost that app.
    unexplained_previous: HashSet<AppId>,
    certified_empty: bool,
}

impl Gaps {
    fn from_cache(cache: &Cache, licenses: &[(u32, u64)]) -> Self {
        let known: HashSet<_> = cache.apps.iter().map(|a| a.app_id)
            .chain(cache.others.iter().copied()).collect();
        let packages = licenses.iter().any(|(id, _)| !cache.packages.contains_key(id));
        let apps: HashSet<_> = cache.packages.values().flatten().copied()
            .filter(|id| !known.contains(id)).collect();
        let certified_empty = !packages && apps.is_empty() && cache.apps.is_empty();
        Self { packages, apps, unexplained_previous: HashSet::new(), certified_empty }
    }

    fn for_refresh(
        cache: &Cache, licenses: &[(u32, u64)], previous: &HashSet<AppId>,
        withdrawn: &HashSet<AppId>,
    ) -> Self {
        let mut gaps = Self::from_cache(cache, licenses);
        let visible: HashSet<_> = cache.apps.iter().map(|a| a.app_id).collect();
        // The preview can be larger than pics.json (especially legacy
        // checkpoints without a verified owner). Do not equate an absent
        // app with a certified refund just because every returned package
        // and app-info row was accounted for.
        gaps.unexplained_previous = previous.iter().copied()
            .filter(|id| !visible.contains(id) && !withdrawn.contains(id))
            .collect();
        gaps.certified_empty &= gaps.unexplained_previous.is_empty();
        gaps
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.packages && self.apps.is_empty() && self.unexplained_previous.is_empty()
    }

    pub(super) fn certified_empty(&self) -> bool { self.certified_empty }

    pub(super) fn preserves(&self, previous: &[OwnedApp], fresh: &[OwnedApp]) -> bool {
        let visible: HashSet<_> = fresh.iter().map(|a| a.app_id).collect();
        previous.iter().all(|a| visible.contains(&a.app_id)
            || (!self.packages && !self.apps.contains(&a.app_id) && !self.unexplained_previous.contains(&a.app_id)))
    }
}

// Older clients cached a missing reply as either a non-game or an
// empty package. Replay only that uncertain subset once. Keep the
// platform-specific entries and the PICS change number for incrementals.
fn compatible_cache(mut cache: Cache) -> Option<Cache> {
    if [PREVIOUS_PARSE_VERSION, PREVIOUS_PARSE_VERSION + 2, PREVIOUS_PARSE_VERSION + 4,
        PREVIOUS_PARSE_VERSION + 6, PREVIOUS_PARSE_VERSION + 8, PREVIOUS_PARSE_VERSION + 10,
        PREVIOUS_PARSE_VERSION + 12, PREVIOUS_PARSE_VERSION + 14]
        .contains(&cache.parse_version) {
        // Reuse known packages, but refresh older app-info projections (such
        // as single-language artwork) once for this account.
        cache.apps.clear();
        cache.others.clear();
        cache.packages.retain(|_, ids| !ids.is_empty());
        cache.parse_version = PARSE_VERSION;
    }
    (cache.parse_version == PARSE_VERSION).then_some(cache)
}

fn cache_path(steam_id: model::SteamId) -> std::path::PathBuf {
    crate::offline::dir(steam_id).join("pics.json")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Use an explicit Steam UI preference before Aurora's current client locale.
pub(super) fn artwork_language() -> &'static str {
    crate::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name())
}

/// The library for these licenses. With a saved library, only the packages
/// and apps that changed since are fetched (falls back to everything).
pub(super) async fn resolve(
    conn: &Connection, licenses: &[(u32, u64)], created: &[(u32, u32)],
    steam_id: model::SteamId, mut previous: HashSet<AppId>,
    before_retry: impl FnOnce(HashSet<AppId>),
) -> Result<Catalog> {
    let started = std::time::Instant::now();
    let language = artwork_language();
    let prior: Option<Cache> = if crate::offline::is_ephemeral(steam_id) {
        None
    } else {
        crate::offline::read(&cache_path(steam_id)).and_then(|c| cache_for_owner(steam_id, c))
    };
    let previous_packages = prior.as_ref().map(|c| c.packages.clone()).unwrap_or_default();
    if let Some(c) = &prior {
        previous.extend(c.apps.iter().map(|app| app.app_id));
    }
    let saved = prior
        .filter(|c: &Cache| c.app_version == env!("CARGO_PKG_VERSION") && c.change_number != 0 && c.matches_language(language))
        .filter(|c| unix_now().saturating_sub(c.full_at) < FULL_EVERY)
        .and_then(compatible_cache);
    let changes = changes_since(conn, saved.as_ref().map_or(0, |c| c.change_number)).await;
    let current = changes.as_ref().map(|c| c.current_change_number()).unwrap_or(0);
    let (cache, how) = match (saved, changes) {
        (Some(c), Ok(ch)) if incremental_from(&ch, c.change_number) => {
            let (c, fetched) = update(conn, licenses, c, &ch, language, &previous).await?;
            (c, format!("{fetched} changed (change {})", ch.current_change_number()))
        }
        _ => (full(conn, licenses, language, &previous).await?, "full refresh".to_string()),
    };
    let mut cache = cache;
    cache.owner = steam_id;
    cache.change_number = current;
    cache.parse_version = PARSE_VERSION;
    cache.language = language.into();
    cache.app_version = env!("CARGO_PKG_VERSION").to_string();
    let gaps = Gaps::from_cache(&cache, licenses);
    if !gaps.is_empty() {
        // Do not defer an already proven withdrawal while the retry is on
        // the wire. This update carries no new apps or checkpoint.
        before_retry(withdrawn_apps(&previous_packages, &cache.packages, licenses));
        tracing::info!(missing_packages = gaps.packages, missing_apps = gaps.apps.len(), "PICS catalog has gaps; retrying unresolved rows once");
        let retry = retry_catalog_gaps(
            &mut cache, licenses, &previous,
            async |missing| package_apps(conn, missing).await,
            |missing| async move { catalog_app_info(conn, &missing, language).await },
        );
        let retry_budget = catalog_budget(gaps.apps.len(), 30, 240);
        match tokio::time::timeout(retry_budget, retry).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => tracing::warn!("PICS gap retry failed"),
            Err(_) => tracing::warn!("PICS gap retry deadline elapsed"),
        }
    }
    let mut apps = cache.apps.clone();
    let added = first_acquisition(&cache.packages, created);
    for app in &mut apps {
        app.library_sort.acquired = added.get(&app.app_id).copied();
    }
    let withdrawn = withdrawn_apps(&previous_packages, &cache.packages, licenses);
    let gaps = Gaps::for_refresh(&cache, licenses, &previous, &withdrawn);
    if !gaps.unexplained_previous.is_empty() {
        tracing::warn!(unexplained_previous = gaps.unexplained_previous.len(),
            "PICS refresh does not account for the previous visible library");
    }
    // Ending the packet stream is not proof of per-ID coverage. Let only
    // the session that accepts this generation publish a complete checkpoint.
    let checkpoint = (current != 0 && gaps.is_empty()).then_some(Checkpoint(cache));
    apps.sort_by_key(|a| a.name.to_lowercase());
    tracing::info!(
        "library: {} apps in {:.1} s ({how}), complete={}",
        apps.len(), started.elapsed().as_secs_f32(), gaps.is_empty()
    );
    Ok(Catalog { apps, gaps, checkpoint, withdrawn })
}

// Only an incremental for this exact nonzero base may reuse cached rows.
fn incremental_from(reply: &CMsgClientPicsChangesSinceResponse, since: u32) -> bool {
    since != 0 && reply.since_change_number == Some(since) && reply.current_change_number() >= since
        && !(reply.force_full_update() || reply.force_full_app_update() || reply.force_full_package_update())
}

async fn changes_since(conn: &Connection, since: u32) -> Result<CMsgClientPicsChangesSinceResponse> {
    let req = CMsgClientPicsChangesSinceRequest { since_change_number: Some(since), send_app_info_changes: Some(true), send_package_info_changes: Some(true), ..Default::default() };
    Ok(conn.request(emsg::CLIENT_PICS_CHANGES_SINCE_REQUEST, &req).await?.body()?)
}

/// Everything, from scratch.
async fn full(conn: &Connection, licenses: &[(u32, u64)], language: &str, previous: &HashSet<AppId>) -> Result<Cache> {
    let packages = package_apps(conn, licenses).await?;
    let ids: BTreeSet<AppId> = packages.values().flatten().copied().collect();
    tracing::info!("{} licenses -> {} app ids", licenses.len(), ids.len());
    let mut cache = Cache { packages, full_at: unix_now(), ..Default::default() };
    fetch_apps(conn, &mut cache, ids.into_iter().collect(), language, previous).await?;
    Ok(cache)
}

/// Only what changed: new or changed packages, then new or changed apps.
async fn update(conn: &Connection, licenses: &[(u32, u64)], mut cache: Cache, ch: &CMsgClientPicsChangesSinceResponse, language: &str, previous: &HashSet<AppId>) -> Result<(Cache, usize)> {
    let changed_packages: HashSet<u32> = ch.package_changes.iter().map(|p| p.packageid()).collect();
    let stale = stale_packages(&mut cache, licenses, &changed_packages);
    if !stale.is_empty() {
        let fresh = package_apps(conn, &stale).await?;
        record_packages(&mut cache, &stale, fresh);
    }
    let changed_apps: HashSet<AppId> = ch.app_changes.iter().map(|a| a.appid()).collect();
    // Never treat a cached negative as conclusive for a previously visible app.
    cache.others.retain(|id| !previous.contains(id));
    let fetch = apps_to_fetch(&mut cache, &changed_apps);
    let n = fetch.len();
    if n > 0 {
        fetch_apps(conn, &mut cache, fetch, language, previous).await?;
    }
    Ok((cache, n))
}

/// Forget packages no longer owned; the owned ones that are new or changed.
fn stale_packages(cache: &mut Cache, licenses: &[(u32, u64)], changed: &HashSet<u32>) -> Vec<(u32, u64)> {
    let owned: HashSet<u32> = licenses.iter().map(|l| l.0).collect();
    cache.packages.retain(|p, _| owned.contains(p));
    licenses.iter().copied().filter(|(p, _)| !cache.packages.contains_key(p) || changed.contains(p)).collect()
}

/// Forget apps no longer owned and changed ones; the apps to fetch (new or changed).
fn apps_to_fetch(cache: &mut Cache, changed: &HashSet<AppId>) -> Vec<AppId> {
    let ids: BTreeSet<AppId> = cache.packages.values().flatten().copied().collect();
    let known: HashSet<AppId> = cache.apps.iter().map(|a| a.app_id).chain(cache.others.iter().copied()).collect();
    let fetch: Vec<AppId> = ids.iter().copied().filter(|id| !known.contains(id) || changed.contains(id)).collect();
    let refetch: HashSet<AppId> = fetch.iter().copied().collect();
    cache.apps.retain(|a| ids.contains(&a.app_id) && !refetch.contains(&a.app_id));
    cache.others.retain(|id| ids.contains(id) && !refetch.contains(id));
    fetch
}

// Only a positive non-library classification or an explicit unknown id
// can enter the negative cache. Failed downloads and malformed metadata
// must remain eligible for the very next incremental refresh.
fn record_apps(cache: &mut Cache, apps: Vec<OwnedApp>, unknown: BTreeSet<AppId>) {
    cache.others.extend(unknown);
    for a in apps {
        if LIBRARY_TYPES.contains(&a.kind.as_str()) {
            cache.others.remove(&a.app_id);
            cache.apps.push(a);
        } else if !a.kind.trim().is_empty() {
            cache.others.insert(a.app_id);
        }
    }
}

fn record_packages(cache: &mut Cache, stale: &[(u32, u64)], fresh: BTreeMap<u32, Vec<AppId>>) {
    // Missing is different from an explicit, successfully decoded empty package.
    for (id, _) in stale {
        if let Some(ids) = fresh.get(id) {
            cache.packages.insert(*id, ids.clone());
        } else {
            cache.packages.remove(id);
        }
    }
}

fn record_catalog_apps(
    cache: &mut Cache, mut apps: Vec<OwnedApp>, mut unknown: BTreeSet<AppId>,
    previous: &HashSet<AppId>,
) {
    // Neither an unknown marker nor a non-library projection is evidence
    // that a previously visible licensed app was withdrawn. Leave the ID
    // unresolved until a usable row or verified membership removal.
    unknown.retain(|id| !previous.contains(id));
    apps.retain(|a| !previous.contains(&a.app_id) || LIBRARY_TYPES.contains(&a.kind.as_str()));
    record_apps(cache, apps, unknown);
}

// The cache is still private to this refresh. Only unresolved memberships
// and metadata are requested; no preview record supplies a missing answer.
async fn retry_catalog_gaps<F, Fut>(
    cache: &mut Cache, licenses: &[(u32, u64)], previous: &HashSet<AppId>,
    packages: impl AsyncFnOnce(&[(u32, u64)]) -> Result<BTreeMap<u32, Vec<AppId>>>,
    apps: F,
) -> Result<()>
where
    F: Fn(Vec<AppId>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<(Vec<OwnedApp>, BTreeSet<AppId>)>> + Send,
{
    let missing: Vec<_> = licenses.iter().copied().filter(|(id, _)| !cache.packages.contains_key(id)).collect();
    if !missing.is_empty() {
        let fresh = packages(&missing).await?;
        record_packages(cache, &missing, fresh);
    }
    let missing = apps_to_fetch(cache, &HashSet::new());
    fetch_catalog_batches(cache, &missing, previous, apps).await;
    Ok(())
}

const CATALOG_BATCH: usize = 200;
const CATALOG_PARALLEL: usize = 4;

// Small retries retain the old 30s budget. Large catalogs need a finite
// number of concurrent waves, not a single deadline for 100+ CM jobs.
fn catalog_budget(ids: usize, base: u64, cap: u64) -> Duration {
    let waves = ids.div_ceil(CATALOG_BATCH * CATALOG_PARALLEL) as u64;
    Duration::from_secs(base.saturating_add(waves.saturating_sub(1).saturating_mul(10)).min(cap))
}

// Each completed request writes only into this refresh's private cache.
// Cancellation or an individual failure must not discard other completed
// batches. Gaps::from_cache still decides coverage for the exact licenses.
async fn fetch_catalog_batches<F, Fut>(
    cache: &mut Cache, ids: &[AppId], previous: &HashSet<AppId>, apps: F,
)
where
    F: Fn(Vec<AppId>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<(Vec<OwnedApp>, BTreeSet<AppId>)>> + Send,
{
    use futures_util::stream::{self, StreamExt};
    let chunks: Vec<_> = ids.chunks(CATALOG_BATCH).map(|chunk| chunk.to_vec()).collect();
    let batches = stream::iter(chunks.into_iter().map(move |chunk| {
        let request = apps(chunk.clone());
        async move {
            let result = tokio::time::timeout(Duration::from_secs(75), request).await;
            (chunk, result)
        }
    })).buffer_unordered(CATALOG_PARALLEL);
    futures_util::pin_mut!(batches);
    let mut failures = 0usize;
    let mut response_rows = 0usize;
    while let Some((chunk, result)) = batches.next().await {
        match result {
            Ok(Ok((mut rows, mut unknown))) => {
                // A response for a different batch cannot satisfy this one.
                let expected: HashSet<_> = chunk.iter().copied().collect();
                let mut seen = HashSet::new();
                rows.retain(|app| expected.contains(&app.app_id) && seen.insert(app.app_id));
                unknown.retain(|id| expected.contains(id) && !seen.contains(id));
                response_rows += rows.len() + unknown.len();
                record_catalog_apps(cache, rows, unknown, previous);
            }
            _ => failures += 1,
        }
    }
    tracing::info!(requested = ids.len(), response_rows, failed_batches = failures,
        "PICS catalog batch pass ended (coverage verified separately)");
}

async fn catalog_app_info(conn: &Connection, ids: &[AppId], language: &str) -> Result<(Vec<OwnedApp>, BTreeSet<AppId>)> {
    let tokens = app_tokens(conn, ids).await?;
    app_info_status(conn, ids, &tokens, language, true).await
}

async fn fetch_apps(conn: &Connection, cache: &mut Cache, ids: Vec<AppId>, language: &str, previous: &HashSet<AppId>) -> Result<()> {
    let budget = catalog_budget(ids.len(), 60, 300);
    if tokio::time::timeout(budget, fetch_catalog_batches(cache, &ids, previous,
        |chunk| async move { catalog_app_info(conn, &chunk, language).await })).await.is_err()
    {
        tracing::warn!("PICS catalog request deadline elapsed; retaining completed private batches");
    }
    Ok(())
}

async fn product_info(
    conn: &Connection,
    req: &CMsgClientPicsProductInfoRequest,
) -> Result<Vec<CMsgClientPicsProductInfoResponse>> {
    conn.request_many_decoded(
        emsg::CLIENT_PICS_PRODUCT_INFO_REQUEST,
        req,
        |r: &CMsgClientPicsProductInfoResponse| !r.response_pending(),
    )
    .await
    .map_err(Error::from)
}

// Only an explicit, parseable appids object (which can be empty) is
// authoritative; unknown packages, missing tokens and bad KV are gaps.
fn decode_package_apps(buf: &[u8]) -> Option<Vec<AppId>> {
    let kv = vdf::binary::parse(buf.get(4..)?).ok()?;
    let mut tables = kv.iter().filter_map(|(_, v)| v.get("appids"));
    let apps = tables.next()?.as_obj()?;
    if tables.next().is_some() { return None; }
    let ids: Option<BTreeSet<AppId>> = apps.iter()
        .map(|(_, a)| a.as_str()?.parse::<AppId>().ok().filter(|id| *id != 0)).collect();
    Some(ids?.into_iter().collect())
}

/// Each package's app ids.
async fn package_apps(conn: &Connection, licenses: &[(u32, u64)]) -> Result<BTreeMap<u32, Vec<AppId>>> {
    let mut out: BTreeMap<u32, Vec<AppId>> = BTreeMap::new();
    let mut conflicts = HashSet::new();
    for chunk in licenses.chunks(500) {
        let expected: HashSet<_> = chunk.iter().map(|(id, _)| *id).collect();
        let req = CMsgClientPicsProductInfoRequest {
            packages: chunk
                .iter()
                .map(|&(id, token)| c_msg_client_pics_product_info_request::PackageInfo {
                    packageid: Some(id),
                    access_token: Some(token),
                })
                .collect(),
            ..Default::default()
        };
        for resp in product_info(conn, &req).await? {
            if resp.meta_data_only() { continue; }
            for pkg in resp.packages {
                let id = pkg.packageid();
                if !expected.contains(&id) || pkg.missing_token() || conflicts.contains(&id) {
                    continue;
                }
                let Some(ids) = pkg.buffer.as_deref().and_then(decode_package_apps) else { continue };
                if out.get(&id).is_some_and(|prior| prior != &ids) {
                    out.remove(&id);
                    conflicts.insert(id);
                } else {
                    out.insert(id, ids);
                }
            }
        }
    }
    Ok(out)
}

async fn app_tokens(conn: &Connection, ids: &[AppId]) -> Result<HashMap<AppId, u64>> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(500) {
        let reply = conn
            .request(
                emsg::CLIENT_PICS_ACCESS_TOKEN_REQUEST,
                &CMsgClientPicsAccessTokenRequest { appids: chunk.to_vec(), packageids: vec![] },
            )
            .await?;
        let resp: CMsgClientPicsAccessTokenResponse = reply.body()?;
        out.extend(resp.app_access_tokens.iter().map(|t| (t.appid(), t.access_token())));
    }
    Ok(out)
}

async fn app_info(
    conn: &Connection,
    ids: &[AppId],
    tokens: &HashMap<AppId, u64>,
) -> Result<Vec<OwnedApp>> {
    app_info_status(conn, ids, tokens, artwork_language(), false).await.map(|(apps, _)| apps)
}

async fn app_info_status(
    conn: &Connection,
    ids: &[AppId],
    tokens: &HashMap<AppId, u64>,
    language: &str,
    for_catalog: bool,
) -> Result<(Vec<OwnedApp>, BTreeSet<AppId>)> {
    use futures_util::stream::{self, StreamExt, TryStreamExt};
    let http = crate::http();
    // A few batches at once instead of one after another.
    let requests: Vec<CMsgClientPicsProductInfoRequest> = ids
        .chunks(200)
        .map(|chunk| CMsgClientPicsProductInfoRequest {
            apps: chunk
                .iter()
                .map(|&id| c_msg_client_pics_product_info_request::AppInfo {
                    appid: Some(id),
                    access_token: tokens.get(&id).copied(),
                    only_public_obsolete: None,
                })
                .collect(),
            ..Default::default()
        })
        .collect();
    let replies: Vec<_> = stream::iter(requests.into_iter().map(|req| {
        let conn = conn.clone();
        async move {
            let expected: HashSet<_> = req.apps.iter().map(|app| app.appid()).collect();
            Ok::<_, Error>((expected, product_info(&conn, &req).await?))
        }
    }))
    .buffer_unordered(4)
    .try_collect()
    .await?;
    Ok(resolve_app_info_rows(replies, language, for_catalog, |id, host, sha| {
        let http = http.clone();
        async move { fetch_http(&http, &host, id, &sha).await }
    }).await)
}

// Inline and verified HTTP bodies use the same refresh-local UI language.
// No secondary lookup can fall back to a different current locale halfway
// through a catalog refresh (e.g. schinese becoming english in sparse rows).
async fn resolve_app_info_rows<F, Fut>(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str, for_catalog: bool, fetch: F,
) -> (Vec<OwnedApp>, BTreeSet<AppId>)
where
    F: Fn(AppId, String, Vec<u8>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Option<String>> + Send,
{
    use futures_util::stream::{self, StreamExt};
    let requested: usize = replies.iter().map(|(ids, _)| ids.len()).sum();
    let (mut out, remote, unknown) = app_info_rows(replies, language, for_catalog);
    let (inline, locators) = (out.len(), remote.len());
    // Four catalog batches are already concurrent; cap their combined HTTP
    // fanout at the previous 16. Non-catalog callers keep their old limit.
    let fetched: Vec<Option<OwnedApp>> = stream::iter(remote.into_iter().map(|(id, host, sha)| {
        let body = fetch(id, host, sha);
        async move { body.await.and_then(|text| parse_localized_app(id, text.trim_end_matches('\0'), language)) }
    }))
    .buffer_unordered(if for_catalog { 16 / CATALOG_PARALLEL } else { 16 })
    .collect()
    .await;
    out.extend(fetched.into_iter().flatten());
    if for_catalog {
        tracing::debug!(requested, inline, locators, verified_http = out.len() - inline,
            unknown = unknown.len(), "PICS catalog batch response classification");
    }
    (out, unknown)
}

type AppInfoLocator = (AppId, String, Vec<u8>);

// Metadata-only responses confer no classification, but an authenticated
// same-request host+SHA locator can be fetched and verified like any other
// large PICS body. Never accept a metadata-only unknown marker as coverage.
fn app_info_rows(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str, for_catalog: bool,
) -> (Vec<OwnedApp>, Vec<AppInfoLocator>, BTreeSet<AppId>) {
    let mut out = Vec::new();
    let mut remote = Vec::new();
    let mut unknown = BTreeSet::new();
    let mut has_record = HashSet::new();
    for (expected, replies) in replies {
        for resp in replies {
            let metadata = for_catalog && resp.meta_data_only();
            if !metadata {
                unknown.extend(resp.unknown_appids.into_iter().filter(|id| expected.contains(id)));
            }
            let host = resp.http_host.filter(|h| is_valid_http_host(h));
            for app in resp.apps {
                let id = app.appid();
                if !expected.contains(&id) { continue; }
                has_record.insert(id);
                if for_catalog && app.missing_token() { continue; }
                let body = (!metadata).then_some(app.buffer.as_deref()).flatten().filter(|b| !b.is_empty());
                if let Some(buf) = body {
                    if let Some(a) = parse_localized_app(id, String::from_utf8_lossy(buf).trim_end_matches('\0'), language) {
                        out.push(a);
                    }
                } else if let (Some(h), Some(sha)) = (host.clone(), app.sha.filter(|sha| sha.len() == 20)) {
                    remote.push((id, h, sha));
                }
            }
        }
    }
    // Do not waste HTTP slots on an already decoded inline record or an
    // identical locator repeated in multiple packets.
    let inline: HashSet<_> = out.iter().map(|app| app.app_id).collect();
    let mut seen = HashSet::new();
    remote.retain(|locator| !inline.contains(&locator.0) && seen.insert(locator.clone()));
    unknown.retain(|id| !has_record.contains(id));
    (out, remote, unknown)
}

/// One app's whole PICS app info (the `appinfo` object), with its access token.
pub async fn raw_app_info(conn: &Connection, id: AppId) -> Option<vdf::Obj> {
    let tokens = app_tokens(conn, &[id]).await.unwrap_or_default();
    let req = CMsgClientPicsProductInfoRequest {
        apps: vec![c_msg_client_pics_product_info_request::AppInfo { appid: Some(id), access_token: tokens.get(&id).copied(), only_public_obsolete: None }],
        ..Default::default()
    };
    let http = crate::http();
    for resp in product_info(conn, &req).await.ok()? {
        let host = resp.http_host.clone().filter(|h| !h.is_empty());
        if let Some(app) = resp.apps.into_iter().find(|a| a.appid() == id) {
            let text = match app.buffer.as_deref().filter(|b| !b.is_empty()) {
                Some(buf) => String::from_utf8_lossy(buf).into_owned(),
                None => fetch_http(&http, host.as_deref()?, id, app.sha.as_deref()?).await?,
            };
            return vdf::parse(text.trim_end_matches('\0')).ok()?.obj("appinfo").cloned();
        }
    }
    None
}

/// Names of any apps, from their public info (no ownership needed).
pub async fn names(conn: &Connection, ids: &[AppId]) -> Result<Vec<(AppId, String)>> {
    let apps = app_info(conn, ids, &HashMap::new()).await?;
    Ok(apps.into_iter().filter(|a| a.name != "Unknown").map(|a| (a.app_id, a.name)).collect())
}

/// `(dlc, parent game, name)` for the DLC among `ids`, from their public info.
pub async fn dlc_parents(conn: &Connection, ids: &[AppId]) -> Result<Vec<(AppId, AppId, String)>> {
    let apps = app_info(conn, ids, &HashMap::new()).await?;
    Ok(apps.into_iter().filter_map(|a| a.parent.map(|p| (a.app_id, p, a.name))).collect())
}

const MAX_PICS_COMPRESSED_BYTES: usize = 32 * 1024 * 1024;
const MAX_PICS_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

fn is_valid_http_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-')) {
        return false;
    }
    let name = match host.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            if port.parse::<u16>().ok().is_none_or(|p| p == 0) {
                return false;
            }
            h
        }
        None => host,
    };
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return false;
    }
    name.split('.').all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'))
}

fn decode_and_verify_pics(bytes: &[u8], expected_sha: &[u8]) -> Option<String> {
    if expected_sha.len() != 20 {
        return None;
    }
    let mut decoded = Vec::new();
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut gz = flate2::read::GzDecoder::new(bytes).take((MAX_PICS_DECOMPRESSED_BYTES + 1) as u64);
        gz.read_to_end(&mut decoded).ok()?;
        if decoded.len() > MAX_PICS_DECOMPRESSED_BYTES {
            return None;
        }
    } else {
        if bytes.len() > MAX_PICS_DECOMPRESSED_BYTES {
            return None;
        }
        decoded.extend_from_slice(bytes);
    }

    // Valve's PICS `app.sha` is the 20-byte SHA-1 of the uncompressed VDF
    // payload without its trailing NUL byte (`decoded[..len-1]`), matching
    // inline `app.buffer`; also accept an exact SHA-1 match on the raw
    // `.txt.gz` stream or uncompressed bytes without a NUL terminator.
    let without_nul = decoded.strip_suffix(b"\0").unwrap_or(&decoded);
    let matches_sha = Sha1::digest(without_nul).as_slice() == expected_sha
        || Sha1::digest(&decoded).as_slice() == expected_sha
        || Sha1::digest(bytes).as_slice() == expected_sha;
    if !matches_sha {
        return None;
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

async fn fetch_http(http: &reqwest::Client, host: &str, id: AppId, sha: &[u8]) -> Option<String> {
    if sha.len() != 20 || !is_valid_http_host(host) {
        return None;
    }
    let sha_hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
    let url = format!("https://{host}/appinfo/{id}/sha/{sha_hex}.txt.gz");
    let parsed = reqwest::Url::parse(&url).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let mut resp = tokio::time::timeout(Duration::from_secs(30), http.get(parsed).send())
        .await
        .ok()?
        .ok()?
        .error_for_status()
        .ok()?;
    if resp.url().scheme() != "https" {
        return None;
    }
    if resp.content_length().is_some_and(|len| len > MAX_PICS_COMPRESSED_BYTES as u64) {
        return None;
    }
    let mut bytes = Vec::with_capacity(resp.content_length().unwrap_or(0).min(256 * 1024) as usize);
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(30), resp.chunk()).await.ok()?.ok()? {
        if bytes.len().checked_add(chunk.len()).is_none_or(|n| n > MAX_PICS_COMPRESSED_BYTES) {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    decode_and_verify_pics(&bytes, sha)
}

fn first_acquisition(packages: &BTreeMap<u32, Vec<AppId>>, created: &[(u32, u32)]) -> HashMap<AppId, u32> {
    let mut dates = HashMap::<AppId, u32>::new();
    for &(package, stamp) in created {
        if stamp == 0 { continue; }
        for &id in packages.get(&package).into_iter().flatten() {
            dates.entry(id).and_modify(|d| *d = (*d).min(stamp)).or_insert(stamp);
        }
    }
    dates
}

#[cfg(test)]
fn parse_app(id: AppId, text: &str) -> Option<OwnedApp> {
    parse_localized_app(id, text, "english")
}

fn parse_localized_app(id: AppId, text: &str, language: &str) -> Option<OwnedApp> {
    let kv = vdf::parse(text).ok()?;
    let info = kv.obj("appinfo")?;
    // Never relabel a verified body for a different app as the requested ID.
    if info.str("appid").is_some_and(|raw| raw.parse::<AppId>().ok() != Some(id)) { return None; }
    let common = info.obj("common")?;
    let launch = info
        .path(&["config", "launch"])
        .map(|l| {
            l.iter()
                .filter_map(|(_, v)| {
                    let o = v.as_obj()?;
                    Some(LaunchOption {
                        executable: o.str("executable").unwrap_or_default().into(),
                        arguments: o.str("arguments").unwrap_or_default().into(),
                        working_dir: o.str("workingdir").unwrap_or_default().into(),
                        description: o.str("description").unwrap_or_default().into(),
                        os_list: o
                            .obj("config")
                            .and_then(|c| c.str("oslist"))
                            .unwrap_or_default()
                            .into(),
                        beta_key: o
                            .obj("config")
                            .and_then(|c| c.str("betakey"))
                            .unwrap_or_default()
                            .into(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let artwork = art_paths(common);
    let mut legacy_art = Vec::new();
    let mut seen_slots = HashSet::new();
    for locale in [language, "english", ""] {
        for item in artwork.iter().filter(|item| item.language == locale) {
            if let Some(file) = model::art::catalog_slot(&item.path)
                && seen_slots.insert(file) && item.path != file
            {
                legacy_art.push(item.path.clone());
            }
        }
    }
    Some(OwnedApp {
        app_id: id,
        name: common.obj("name_localized").and_then(|n| n.str(language))
            .filter(|n| !n.trim().is_empty()).or_else(|| common.str("name").filter(|n| !n.trim().is_empty()))
            .or_else(|| common.obj("name_localized").and_then(|n| n.str("english")).filter(|n| !n.trim().is_empty()))
            .unwrap_or("Unknown").to_owned(),
        kind: common.str("type").unwrap_or_default().to_lowercase(),
        launch,
        icon: common.str("icon").or(common.str("clienticon")).filter(|s| !s.is_empty()).map(String::from),
        parent: common.u64("parent").map(|p| p as AppId).filter(|p| *p != 0),
        install_dir: info.path(&["config"]).and_then(|c| c.str("installdir")).unwrap_or_default().to_string(),
        install_script: info.path(&["extended"]).and_then(|e| e.str("installscript")).filter(|s| !s.is_empty()).map(String::from),
        depots: parse_depots(info),
        supported_languages: crate::game_language::declared(common),
        branches: parse_branches(info),
        cloud: parse_cloud(info),
        store_assets: !artwork.is_empty() || common.obj("header_image").is_some()
            || common.str("store_asset_mtime").is_some() || common.obj("library_assets").is_some(),
        art: legacy_art,
        artwork,
        logo_anchor: parse_library_logo_anchor(common),
        library_sort: model::LibrarySortMetadata {
            release: common.u64("steam_release_date").filter(|t| *t != 0),
            review_percent: common.u64("review_percentage").filter(|v| *v <= 100).map(|v| v as u8),
            metacritic: common.u64("metacritic_score").filter(|v| (1..=100).contains(v)).map(|v| v as u8),
            acquired: None,
        },
        categories: common.obj("category").map(|c| c.iter().filter_map(|(k, _)| k.strip_prefix("category_")?.parse().ok()).collect()).unwrap_or_default(),
        genres: common.obj("genres").map(|g| g.iter().filter_map(|(_, v)| v.as_str()?.parse().ok()).collect()).unwrap_or_default(),
        deck: common.obj("steam_deck_compatibility").and_then(|d| d.u64("category")).unwrap_or(0) as u8,
    })
}

fn parse_library_logo_anchor(common: &vdf::Obj) -> Option<model::LibraryLogoAnchor> {
    use model::LibraryLogoAnchor::*;
    // Full app info nests this with the actual asset. Older compact metadata
    // sometimes only exposes library_assets/logo_position.
    [
        &["library_assets_full", "library_logo", "logo_position"][..],
        &["library_assets", "logo_position"][..],
    ].into_iter().find_map(|path| {
        let value = common.path(path)?.str("pinned_position")?.trim();
        match value.to_ascii_lowercase().as_str() {
            "bottomleft" => Some(BottomLeft),
            "centertop" | "topcenter" => Some(CenterTop),
            "centercenter" => Some(CenterCenter),
            "centerbottom" | "bottomcenter" => Some(CenterBottom),
            _ => None,
        }
    })
}

// Scalar artwork has no locale key. A recognized filename suffix carries its
// locale; an unknown suffix must never be mistaken for language-neutral art.
fn scalar_art_locale(path: &str, file: &str) -> Option<String> {
    let stem = path.rsplit('/').next()?.rsplit_once('.')?.0;
    let names: &[&str] = match file {
        "library_600x900.jpg" => model::art::PORTRAIT_STEMS,
        "header.jpg" => &["library_header", "header"],
        "library_hero.jpg" => &["library_hero"],
        "logo.png" => &["library_logo", "logo"],
        _ => return None,
    };
    let suffix = names.iter().copied().find_map(|name| {
        let rest = stem.strip_prefix(name)?;
        if rest.is_empty() { Some("") } else { rest.strip_prefix('_') }
    })?;
    if suffix.is_empty() || suffix == "2x" { return Some(String::new()); }
    let locale = suffix.strip_prefix("2x_").or_else(|| suffix.strip_suffix("_2x")).unwrap_or(suffix);
    let token = crate::game_language::canonical_token(locale)?;
    crate::game_language::platform_key(&token).then_some(token)
}

/// Keep the declared paths per slot and locale. Do not infer a default from
/// whichever translation happened to appear first in PICS.
fn art_paths(common: &vdf::Obj) -> Vec<model::art::CatalogPath> {
    use model::art::{CatalogPath, catalog_slot};
    fn collect(
        image: &vdf::Value, file: &str, store_asset_mtime: Option<u64>, double_density: bool,
        out: &mut Vec<CatalogPath>,
    ) {
        let mut add = |language: &str, path: &str| {
            if catalog_slot(path) == Some(file) {
                out.push(CatalogPath { language: language.into(), path: path.into(), double_density, store_asset_mtime });
            }
        };
        if let Some(path) = image.as_str() {
            if let Some(locale) = scalar_art_locale(path, file) { add(&locale, path); }
        } else if let Some(locales) = image.as_obj() {
            // Prefer a platform key over an alternate spelling in the same source.
            let mut aliases = Vec::new();
            for (key, value) in locales.iter() {
                let Some(path) = value.as_str() else { continue };
                let locale = key.to_ascii_lowercase();
                if locale == "default" {
                    add("", path);
                } else if crate::game_language::platform_key(&locale) {
                    add(&locale, path);
                } else if let Some(token) = crate::game_language::canonical_token(&locale)
                    && crate::game_language::platform_key(&token)
                {
                    aliases.push((token, path));
                }
            }
            for (token, path) in aliases { add(&token, path); }
        }
    }
    let mut paths = Vec::new();
    let store_asset_mtime = common.u64("store_asset_mtime").filter(|mtime| *mtime != 0);
    if let Some(header) = common.get("header_image") {
        collect(header, "header.jpg", store_asset_mtime, false, &mut paths);
    }
    for key in ["library_assets_full", "library_assets"] {
        let Some(assets) = common.obj(key) else { continue };
        for (asset, file) in [
            ("library_header", "header.jpg"),
            ("library_capsule", "library_600x900.jpg"),
            ("game_capsule", "library_600x900.jpg"),
            ("library_hero", "library_hero.jpg"),
            ("library_logo", "logo.png"),
        ] {
            if let Some(value) = assets.get(asset) {
                let low = value.get("image");
                let high = value.get("image2x");
                let high_alias = value.get("image_2x");
                if low.is_none() && high.is_none() && high_alias.is_none() {
                    collect(value, file, store_asset_mtime, false, &mut paths);
                } else {
                    if let Some(image) = low {
                        collect(image, file, store_asset_mtime, false, &mut paths);
                    }
                    let preferred_start = paths.len();
                    if let Some(image) = high {
                        collect(image, file, store_asset_mtime, true, &mut paths);
                    }
                    if let Some(image) = high_alias {
                        // A sparse image2x table wins only where it supplies a
                        // valid path for this slot and locale.
                        let mut fallback = Vec::new();
                        collect(image, file, store_asset_mtime, true, &mut fallback);
                        let preferred = &paths[preferred_start..];
                        fallback.retain(|entry| !preferred.iter().any(|p| p.language == entry.language));
                        paths.extend(fallback);
                    }
                }
            }
        }
    }
    paths
}

/// The `ufs` section: Steam Cloud quota, Auto-Cloud save folders, and
/// cross-platform `rootoverrides`.
///
/// Both Windows and Linux rules are preserved with their `platforms` tags so
/// `cloud::Target` can select the rule set matching the actual installed/launched
/// build (Proton vs native Linux) at sync time.
fn parse_cloud(info: &vdf::Obj) -> Option<model::CloudConfig> {
    let ufs = info.obj("ufs")?;
    let quota = ufs.u64("quota").unwrap_or(0);
    let save_files: Vec<model::SaveRule> = ufs
        .obj("savefiles")
        .map(|s| {
            s.iter()
                .filter_map(|(_, v)| {
                    let o = v.as_obj()?;
                    let platforms: Vec<String> = o
                        .obj("platforms")
                        .map(|p| {
                            p.iter()
                                .filter_map(|(_, v)| v.as_str().map(|s| s.trim().to_lowercase()))
                                .filter(|s| !s.is_empty())
                                .collect()
                        })
                        .unwrap_or_default();
                    let keep = platforms.is_empty()
                        || platforms.iter().any(|p| {
                            matches!(p.as_str(), "windows" | "linux" | "all")
                                || (cfg!(target_os = "macos") && p == "macos")
                        });
                    if !keep {
                        return None;
                    }
                    Some(model::SaveRule {
                        root: o.str("root").unwrap_or_default().to_string(),
                        path: o.str("path").unwrap_or_default().to_string(),
                        pattern: o.str("pattern").unwrap_or("*").to_string(),
                        recursive: o.str("recursive") == Some("1"),
                        platforms,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let root_overrides: Vec<model::RootOverride> = ufs
        .obj("rootoverrides")
        .map(|overrides| {
            overrides
                .iter()
                .filter_map(|(_, v)| {
                    let o = v.as_obj()?;
                    let root = o.str("root").unwrap_or_default().trim().to_string();
                    let os = o.str("os").unwrap_or_default().trim().to_lowercase();
                    let use_instead = o.str("useinstead").unwrap_or_default().trim().to_string();
                    if root.is_empty() || os.is_empty() || use_instead.is_empty() {
                        return None;
                    }
                    let os_compare = o.str("oscompare").unwrap_or("=").trim().to_string();
                    let add_path = o.str("addpath").unwrap_or_default().to_string();
                    let path_transforms = o
                        .obj("pathtransforms")
                        .map(|pts| {
                            pts.iter()
                                .filter_map(|(_, tv)| {
                                    let to = tv.as_obj()?;
                                    Some(model::PathTransform {
                                        find: to.str("find").unwrap_or_default().to_string(),
                                        replace: to.str("replace").unwrap_or_default().to_string(),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(model::RootOverride {
                        root,
                        os,
                        os_compare,
                        use_instead,
                        add_path,
                        path_transforms,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (quota > 0 || !save_files.is_empty() || !root_overrides.is_empty()).then_some(model::CloudConfig {
        quota,
        max_files: ufs.u64("maxnumfiles").unwrap_or(0) as u32,
        save_files,
        root_overrides,
    })
}

#[cfg(test)]
mod cloud_platform_tests {
    use super::parse_cloud;

    fn parse_rules(launch: &str) -> Vec<(String, Vec<String>)> {
        let data = r#""config" { "launch" { LAUNCH } }
            "ufs" { "savefiles" {
                "1" { "root" "LinuxHome" "platforms" { "1" "Linux" } }
                "2" { "root" "GameInstall" "platforms" { "1" "windows" } }
                "3" { "root" "SteamCloudDocuments" "platforms" { "1" "all" } }
                "4" { "root" "LinuxXdgDataHome" }
                "5" { "root" "MacHome" "platforms" { "1" "macos" } }
            } }"#.replace("LAUNCH", launch);
        parse_cloud(&vdf::parse(&data).unwrap())
            .unwrap()
            .save_files
            .into_iter()
            .map(|r| (r.root, r.platforms))
            .collect()
    }

    #[test]
    fn preserves_both_windows_and_linux_rules_with_platforms() {
        for launch in [
            r#""0" { "executable" "game" "config" { "oslist" "linux" } }"#,
            r#""0" { "executable" "game" "config" { "oslist" "linux" } }
               "1" { "executable" "game.exe" "config" { "oslist" "windows" } }"#,
            r#""0" { "executable" "game.exe" "config" { "oslist" "windows" } }"#,
        ] {
            let rows = parse_rules(launch);
            assert!(rows.iter().any(|(r, p)| r == "LinuxHome" && p == &vec!["linux".to_string()]));
            assert!(rows.iter().any(|(r, p)| r == "GameInstall" && p == &vec!["windows".to_string()]));
            assert!(rows.iter().any(|(r, p)| r == "SteamCloudDocuments" && p == &vec!["all".to_string()]));
            assert!(rows.iter().any(|(r, p)| r == "LinuxXdgDataHome" && p.is_empty()));
            if !cfg!(target_os = "macos") {
                assert!(!rows.iter().any(|(r, _)| r == "MacHome"));
            }
        }
    }

    #[test]
    fn parses_ufs_rootoverrides_with_addpath_and_pathtransforms() {
        let data = r#""ufs" {
            "quota" "10485760"
            "rootoverrides" {
                "0" {
                    "root" "WinMyDocuments"
                    "os" "Linux"
                    "oscompare" "="
                    "useinstead" "LinuxXdgDataHome"
                    "addpath" "VVVVVV/saves"
                    "pathtransforms" {
                        "0" {
                            "find" "My Games/VVVVVV"
                            "replace" ""
                        }
                    }
                }
            }
        }"#;
        let cfg = parse_cloud(&vdf::parse(data).unwrap()).unwrap();
        assert_eq!(cfg.root_overrides.len(), 1);
        let ov = &cfg.root_overrides[0];
        assert_eq!(ov.root, "WinMyDocuments");
        assert_eq!(ov.os, "linux");
        assert_eq!(ov.os_compare, "=");
        assert_eq!(ov.use_instead, "LinuxXdgDataHome");
        assert_eq!(ov.add_path, "VVVVVV/saves");
        assert_eq!(ov.path_transforms.len(), 1);
        assert_eq!(ov.path_transforms[0].find, "My Games/VVVVVV");
        assert_eq!(ov.path_transforms[0].replace, "");
    }
}

fn parse_depots(info: &vdf::Obj) -> Vec<model::DepotInfo> {
    let Some(depots) = info.obj("depots") else { return Vec::new() };
    depots
        .iter()
        .filter_map(|(id, v)| {
            let id: u32 = id.parse().ok()?;
            if id == 0 { return None; }
            let o = v.as_obj()?;
            // A malformed DLC reference must not become base content or a
            // different owned product via truncation. Keep shared references
            // out of the ordinary depot pool even if the source ID is broken.
            let mut refs = o.iter().filter(|(k, _)| k.eq_ignore_ascii_case("dlcappid"));
            let dlc_app = match refs.next() {
                None => None,
                Some((_, value)) => {
                    let dlc = value.as_str()?.trim().parse::<AppId>().ok()?;
                    if dlc == 0 || refs.next().is_some() { return None; }
                    Some(dlc)
                }
            };
            let config = o.obj("config");
            let c = |k: &str| config.and_then(|c| c.str(k)).unwrap_or_default().to_string();
            let mut manifests = Vec::new();
            if let Some(m) = o.obj("manifests") {
                for (branch, val) in m.iter() {
                    // New format: { "gid": .., "size": .. }; old: plain gid.
                    let (gid, size) = match val {
                        vdf::Value::Obj(x) => (x.u64("gid").unwrap_or(0), x.u64("size").unwrap_or(0)),
                        vdf::Value::Str(s) => (s.parse().unwrap_or(0), 0),
                    };
                    if gid != 0 {
                        manifests.push((branch.to_string(), gid, size));
                    }
                }
            }
            Some(model::DepotInfo {
                id,
                os: c("oslist"),
                arch: c("osarch"),
                language: c("language"),
                realm: c("realm"),
                low_violence: c("lowviolence") == "1",
                dlc_app,
                shared_install: o.get("depotfromapp").is_some() || o.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case("sharedinstall") && v.as_str().map(str::trim) != Some("0")
                }),
                manifests,
            })
        })
        .collect()
}

fn parse_branches(info: &vdf::Obj) -> Vec<model::Branch> {
    let Some(branches) = info.path(&["depots", "branches"]) else { return Vec::new() };
    let mut out: Vec<model::Branch> = branches
        .iter()
        .filter_map(|(name, v)| {
            let o = v.as_obj()?;
            Some(model::Branch {
                name: name.to_string(),
                description: o.str("description").unwrap_or_default().to_string(),
                build_id: o.u64("buildid").unwrap_or(0),
                updated: o.u64("timeupdated").unwrap_or(0),
                password: o.str("pwdrequired") == Some("1"),
            })
        })
        .collect();
    out.sort_by_key(|b| (b.name != "public", std::cmp::Reverse(b.updated)));
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn game_language_shared_content_uses_pics_and_old_cache_can_load() {
        let text = r#""appinfo" { "common" {
            "name" "Shared content"
            "languages" { "english" "1" "stale" "1" }
            "supported_languages" { "schinese" { "supported" "true" } "japanese" { "supported" "true" } }
        } "depots" { "43" { "manifests" { "public" "1234" } } } }"#;
        let app = super::parse_app(42, text).unwrap();
        assert_eq!(app.depots.len(), 1);
        assert!(app.depots[0].language.is_empty());
        assert_eq!(app.supported_languages, ["schinese", "japanese"]);
        let selected = crate::game_language::resolve(Some(&app), "", None, Some("english"));
        assert_eq!(selected.current, "schinese");
        assert_eq!(selected.available, app.supported_languages);
        let mut old = serde_json::to_value(&app).unwrap();
        old.as_object_mut().unwrap().remove("supported_languages");
        let old: model::OwnedApp = serde_json::from_value(old).unwrap();
        assert!(old.supported_languages.is_empty());
        assert_eq!(crate::game_language::resolve(Some(&old), "", Some("japanese"), None).current, "japanese");
    }

    #[test]
    fn game_language_update_keeps_installed_language_depots_without_rewriting() {
        use crate::download::{InstallRequest, pick_depots};
        use std::collections::HashSet;
        let app = super::parse_app(42, r#""appinfo" {
            "common" { "languages" { "english" "1" "schinese" "1" "japanese" "1" } }
            "depots" {
                "43" { "config" { "oslist" "linux" } "manifests" { "public" "22" } }
                "44" { "config" { "language" "japanese" } "manifests" { "public" "23" } }
                "45" { "config" { "language" "schinese" } "manifests" { "public" "24" } }
                "46" { "config" { "language" "english" } "manifests" { "public" "25" } }
            } }"#).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("steamapps/common/game");
        std::fs::create_dir_all(&dir).unwrap();
        let file = tmp.path().join("steamapps/appmanifest_42.acf");
        let original = r#""AppState" { "UserConfig" { "language" "japanese" } "MountedConfig" { "language" "german" } }"#;
        std::fs::write(&file, original).unwrap();
        let (installed, _, _) = crate::ipc::manifest_info(42, &dir);
        let current = crate::game_language::resolve(Some(&app), "", installed.as_deref(), Some("schinese")).current;
        let mut req = InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id: 42, library: tmp.path().into(), steam_root: tmp.path().into(), branch: "public".into(),
            language: current, skip_dlc: vec![], add_dlc: vec![], platform: "linux".into(),
        };
        let ids = |req: &InstallRequest, existing| pick_depots(&app, &HashSet::new(), req, &existing).iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(ids(&req, HashSet::from([43, 44])), [43, 44]);
        req.language = crate::game_language::resolve(Some(&app), "schinese", None, Some("english")).current;
        assert_eq!(ids(&req, HashSet::new()), [43, 45]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }

    const W177_PICS: &str = r#""appinfo" { "common" {
        "name" "Might & Mushroom" "type" "Game"
        "name_localized" { "schinese" "红伞伞之战-肉鸽自走棋-" "french" "   " }
        "header_image" { "english" "aa/header.jpg" "schinese" "bb/header.jpg" }
        "library_assets_full" {
            "library_logo" { "image" { "english" "aa/logo.png" "schinese" "bb/logo_schinese.png" } }
            "library_hero" { "image" { "english" "aa/library_hero.jpg" "schinese" "library_hero_schinese.jpg" } }
            "library_capsule" { "image" { "english" "aa/library_600x900.jpg" "schinese" "bb/library_capsule_schinese.jpg" } }
        }
    } }"#;

    #[test]
    fn scalar_artwork_filename_preserves_locale_and_density() {
        let id = 4_001_770_010;
        let body = r#""appinfo" { "common" {
            "name" "Synthetic artwork" "type" "Game" "store_asset_mtime" "42"
            "header_image" "h/header_schinese.jpg"
            "library_assets_full" {
                "library_capsule" { "image" "zh/library_capsule_schinese.jpg"
                    "image2x" "dense/library_capsule_2x_schinese.webp"
                    "image_2x" { "schinese" "ignored/library_capsule_schinese_2x.jpg"
                        "english" "en/library_capsule_2x.jpg" } }
                "library_hero" { "image" "h/library_hero_zh-cn.jpg" }
                "library_logo" { "image" "unknown/logo_notareallanguage.png" }
            }
            "library_assets" { "game_capsule" { "image" "default/game_capsule.jpg" } }
        } }"#;
        let app = super::parse_localized_app(id, body, "schinese").unwrap();
        assert!(app.artwork.iter().any(|p| p.path == "h/header_schinese.jpg" && p.language == "schinese"));
        assert!(app.artwork.iter().any(|p| p.path == "h/library_hero_zh-cn.jpg" && p.language == "schinese"));
        assert!(!app.artwork.iter().any(|p| p.path.starts_with("unknown/") || p.path.starts_with("ignored/")));
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let paths = model::art::catalog_paths_by_locale_and_density(id, "library_600x900.jpg", "schinese", true);
        assert_eq!(paths[0][0], ["dense/library_capsule_2x_schinese.webp"]);
        assert_eq!(paths[0][1], ["zh/library_capsule_schinese.jpg"]);
        assert_eq!(paths[1][0], ["en/library_capsule_2x.jpg"]);
        assert_eq!(paths[2][1], ["default/game_capsule.jpg"]);
        let foreign = model::art::catalog_paths_by_locale(id, "library_600x900.jpg", "japanese");
        assert!(foreign[0].is_empty() && foreign[1] == ["en/library_capsule_2x.jpg"]
            && foreign[2] == ["default/game_capsule.jpg"]);
        assert!(model::art::catalog_paths_by_locale(id, "header.jpg", "japanese").iter().all(Vec::is_empty));
    }

    #[test]
    fn w177_localized_catalog_reaches_renderer_art_urls() {
        let lang = i18n::Lang::from_code("zh-CN").unwrap().steam_name();
        assert_eq!(lang, "schinese");
        let id = 4231860;
        let app = super::parse_localized_app(id, W177_PICS, lang).unwrap();
        assert_eq!(app.name, "红伞伞之战-肉鸽自走棋-");
        assert_eq!(app.art.len(), 4);
        assert_eq!(app.artwork.len(), 8);
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        for (url, first, english, default) in [
            (model::art::header(id), "bb/header.jpg", "aa/header.jpg", "header.jpg"),
            (model::art::logo(id), "bb/logo_schinese.png", "aa/logo.png", "logo.png"),
            (model::art::hero(id), "library_hero_schinese.jpg", "aa/library_hero.jpg", "library_hero.jpg"),
            (model::art::capsule(id), "bb/library_capsule_schinese.jpg", "aa/library_600x900.jpg", "library_600x900.jpg"),
        ] {
            assert!(url.contains("?aurora_art=schinese,"));
            let chain = model::art::candidate_urls(&url).unwrap();
            assert_eq!(chain.len(), if default == "library_600x900.jpg" { 6 } else { 4 });
            assert!(chain[0].ends_with(&format!("/{id}/{first}")));
            assert!(chain[1].ends_with(&format!("/{id}/{english}")));
            assert!(chain[2].ends_with(&format!("/store_item_assets/steam/apps/{id}/{default}")));
            assert!(chain[3].ends_with(&format!("/steam/apps/{id}/{default}")));
        }
    }

    #[test]
    fn w177_locale_cache_rejects_previous_language_and_unversioned_data() {
        let old: super::Cache = serde_json::from_str("{}").unwrap();
        assert!(!old.matches_language("schinese"));
        let zh = super::Cache { language: "schinese".into(), ..Default::default() };
        assert!(!zh.matches_language("english"));
        assert!(zh.matches_language("schinese"));
    }

    #[test]
    fn w177_classic_english_asset_beats_unrelated_translation() {
        let id = 4_001_770_008;
        let app = super::parse_localized_app(id, &W177_PICS.replace("aa/logo.png", "logo.png"), "japanese").unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "japanese");
        let chain = model::art::candidate_urls(&model::art::logo(id)).unwrap();
        assert_eq!(chain.len(), 2);
        assert!(chain[0].ends_with("/store_item_assets/steam/apps/4001770008/logo.png"));
        assert!(chain[1].ends_with("/steam/apps/4001770008/logo.png"));
    }

    #[test]
    fn w177_untranslated_catalog_falls_back_to_english_per_slot() {
        let id = 4_001_770_007;
        let app = super::parse_localized_app(id, W177_PICS, "french").unwrap();
        assert_eq!(app.name, "Might & Mushroom");
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "french");
        let chain = model::art::candidate_urls(&model::art::header(id)).unwrap();
        assert_eq!(chain.len(), 3);
        assert!(chain[0].ends_with("/aa/header.jpg"));
        assert!(chain[2].ends_with("/steam/apps/4001770007/header.jpg"));
    }

    #[test]
    fn artwork_language_changes_reuse_catalog_without_cross_locale_cache_keys() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static ENGLISH: AtomicBool = AtomicBool::new(false);
        let id = 4_001_770_009;
        let app = super::parse_localized_app(id, W177_PICS, "english").unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || {
            if ENGLISH.load(Ordering::Relaxed) { "english" } else { "schinese" }
        });
        let chinese = model::art::header(id);
        ENGLISH.store(true, Ordering::Relaxed);
        let english = model::art::header(id);
        assert_ne!(chinese, english);
        assert!(chinese.ends_with("?aurora_art=schinese,aa/header.jpg"));
        assert!(english.ends_with("?aurora_art=english"));
        assert_eq!(model::art::candidate_urls(&english).unwrap().len(), 3);
    }

    #[test]
    fn artwork_image2x_stays_with_its_locale_and_slot() {
        let text = r#""appinfo" { "common" { "name" "Pack" "type" "Game"
            "library_assets_full" { "library_capsule" {
                "image2x" { "english" "en/library_600x900_2x.jpg" "schinese" "zh/library_capsule_schinese_2x.jpg" }
                "image" { "schinese" "zh/library_capsule_schinese.jpg" "russian" "ru/library_600x900.jpg" }
            } }
        } }"#;
        let id = 4_001_770_010;
        let app = super::parse_app(id, text).unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let paths = model::art::catalog_paths(id, "library_600x900.jpg");
        assert_eq!(paths, ["zh/library_capsule_schinese.jpg", "zh/library_capsule_schinese_2x.jpg", "en/library_600x900_2x.jpg"]);
        let local = model::art::catalog_paths_by_locale(id, "library_600x900.jpg", "schinese");
        assert_eq!(local[0], paths[..2]);
        assert_eq!(local[1], paths[2..]);
        assert!(local[2].is_empty());
        assert!(model::art::catalog_paths_by_locale(id, "header.jpg", "schinese").iter().all(Vec::is_empty));
        let chain = model::art::candidate_urls(&model::art::capsule(id)).unwrap();
        assert_eq!(chain.len(), 7);
        assert!(chain.iter().all(|url| !url.ends_with("/header.jpg")));
        assert_eq!(chain[5], model::art::portrait_fallback(id));
        assert!(chain[6].ends_with("/steam/apps/4001770010/portrait.png?v=2"));

        let no_catalog = model::art::candidate_urls(&model::art::capsule(4_001_770_012)).unwrap();
        assert_eq!(no_catalog.len(), 4);
        assert!(no_catalog[0].ends_with("/store_item_assets/steam/apps/4001770012/library_600x900.jpg"));
        assert_eq!(no_catalog[2], model::art::portrait_fallback(4_001_770_012));
    }

    #[test]
    fn header_card_without_pics_uses_same_app_modern_then_classic_header() {
        let id = 4_012_052_101;
        let request = model::art::header_for_locale(id, "schinese", true);
        let (slot, urls) = model::art::candidate_urls_with_slot(&request).unwrap();
        assert_eq!(slot, "header.jpg");
        assert_eq!(urls.len(), 2);
        assert!(urls[0].contains("/store_item_assets/steam/apps/"));
        assert!(urls[1].contains("/steam/apps/"));
        assert!(urls.iter().all(|url| url.ends_with(&format!("/{id}/header.jpg"))));

        model::art::remember(id, "exact-source/header_schinese_2x.png");
        let direct = model::art::header_for_locale(id, "schinese", true);
        let (slot, urls) = model::art::candidate_urls_with_slot(&direct).unwrap();
        model::art::replace_catalog(std::iter::once((id, &[][..])), || "schinese");
        assert_eq!(slot, "header.jpg");
        assert!(urls[0].ends_with(&format!("/{id}/exact-source/header_schinese_2x.png")));
        assert!(urls.iter().all(|url| !url.contains("library_hero") && !url.contains("library_capsule")));
    }

    #[test]
    fn artwork_raster_variants_preserve_locale_slot_and_migrate_the_old_projection() {
        let text = r#""appinfo" { "common" { "name" "Raster fixture" "type" "Game"
            "header_image" { "schinese" "zh/header_schinese_2x.png" "english" "en/header.jpeg" }
            "library_assets_full" { "library_capsule" {
                "image" {
                    "schinese" "zh/library_capsule_schinese.png" "english" "en/library_600x900.jpg"
                    "default" "wrong/header.png"
                }
                "image2x" { "schinese" "zh/library_capsule_schinese_2x.webp"
                    "english" "en/library_capsule_english.svg" }
            } }
        } }"#;
        let id = 4_001_770_013;
        let app = super::parse_localized_app(id, text, "schinese").unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let paths = model::art::catalog_paths_by_locale(id, "library_600x900.jpg", "schinese");
        assert_eq!(paths[0], ["zh/library_capsule_schinese.png", "zh/library_capsule_schinese_2x.webp"]);
        assert_eq!(paths[1], ["en/library_600x900.jpg"]);
        assert!(paths[2].is_empty());
        let chain = model::art::candidate_urls(&model::art::capsule(id)).unwrap();
        assert!(chain[0].ends_with("/zh/library_capsule_schinese.png"));
        assert!(chain[1].ends_with("/zh/library_capsule_schinese_2x.webp"));
        assert!(chain[2].ends_with("/en/library_600x900.jpg"));
        assert_eq!(chain[5], model::art::portrait_fallback(id));
        assert_eq!(model::art::catalog_slot("hashed/library_capsule_pt_br_2x.webp"), Some("library_600x900.jpg"));
        let header = model::art::candidate_urls(&model::art::header(id)).unwrap();
        assert!(header[0].ends_with("/zh/header_schinese_2x.png"));
        assert!(header[1].ends_with("/en/header.jpeg"));

        let old = super::Cache {
            parse_version: super::PREVIOUS_PARSE_VERSION + 8,
            language: "english".into(),
            apps: vec![app],
            packages: [(9, vec![id])].into(),
            change_number: 42,
            ..Default::default()
        };
        let migrated = super::compatible_cache(old).unwrap();
        assert!(migrated.apps.is_empty());
        assert_eq!(migrated.packages[&9], [id]);
        assert_eq!(migrated.change_number, 42);
        assert!(migrated.matches_language("english"));
        assert!(!migrated.matches_language("schinese"));
    }

    #[test]
    fn artwork_foreign_only_header_preserves_pics_version_for_schinese() {
        let id = 4_001_770_201;
        let text = r#""appinfo" { "common" { "name" "Synthetic header" "type" "Game"
            "store_asset_mtime" "42"
            "header_image" { "tchinese" "tw/header_tchinese.png" "french" "fr/header_french.jpg" }
        } }"#;
        let app = super::parse_localized_app(id, text, "schinese").unwrap();
        assert_eq!(app.artwork.len(), 2);
        assert!(app.artwork.iter().all(|p| p.store_asset_mtime == Some(42)
            && p.language != "schinese" && p.language != "english"));
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let chains = model::art::catalog_paths_by_locale_and_density(id, "header.jpg", "schinese", true);
        let request = model::art::header_for_locale(id, "schinese", true);
        model::art::replace_catalog(std::iter::once((id, &[][..])), || "english");
        assert!(chains.iter().flatten().all(Vec::is_empty));
        let (slot, urls) = model::art::candidate_urls_with_slot(&request).unwrap();
        assert_eq!(slot, "header.jpg");
        assert!(request.ends_with("?aurora_art=schinese&t=42"));
        assert_eq!(urls, [
            format!("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg?t=42"),
            format!("https://cdn.akamai.steamstatic.com/steam/apps/{id}/header.jpg"),
        ]);
    }

    #[test]
    fn artwork_dense_alias_fills_only_missing_valid_locales() {
        let text = r#""appinfo" { "common" { "name" "Mixed density tables" "type" "Game"
            "library_assets_full" { "library_header" {
                "image" { "schinese" "zh/library_header_schinese.png" }
                "image2x" {
                    "english" "en/library_header_english_2x.png"
                    "schinese" "wrong/library_capsule_2x_schinese.png"
                }
                "image_2x" {
                    "zh-CN" "zh/library_header_2x_schinese.webp"
                    "english" "duplicate/library_header_2x_english.png"
                    "tchinese" "tw/library_header_tchinese_2x.png"
                }
            } }
        } }"#;
        let id = 4_001_770_016;
        let app = super::parse_localized_app(id, text, "schinese").unwrap();
        assert_eq!(model::art::slot("library_header_2x_schinese.webp"), "header.jpg");
        assert_eq!(model::art::slot("library_header_schinese_2x.png"), "header.jpg");
        assert_eq!(model::art::slot("library_capsule_2x_schinese.png"), "library_600x900.jpg");
        assert!(app.artwork.iter().all(|p| !p.path.starts_with("wrong/") && !p.path.starts_with("duplicate/")));
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let tiers = model::art::catalog_paths_by_locale_and_density(id, "header.jpg", "schinese", true);
        assert_eq!(tiers[0][0], ["zh/library_header_2x_schinese.webp"]);
        assert_eq!(tiers[0][1], ["zh/library_header_schinese.png"]);
        assert_eq!(tiers[1][0], ["en/library_header_english_2x.png"]);
        assert!(tiers[2].iter().all(Vec::is_empty));
        let traditional = model::art::catalog_paths_by_locale_and_density(id, "header.jpg", "tchinese", true);
        assert_eq!(traditional[0][0], ["tw/library_header_tchinese_2x.png"]);
        let other =
            model::art::catalog_paths_by_locale_and_density(id, "library_600x900.jpg", "schinese", true);
        assert!(other.iter().flatten().all(Vec::is_empty));
        let url = model::art::header_for_locale(id, "schinese", true);
        let chain = model::art::candidate_urls(&url).unwrap();
        assert!(chain[0].ends_with("/zh/library_header_2x_schinese.webp"));
        assert!(chain[1].ends_with("/zh/library_header_schinese.png"));
        assert!(chain[2].ends_with("/en/library_header_english_2x.png"));
    }

    #[test]
    fn artwork_density_keeps_pics_metadata_and_rejects_clear_hero_blur_aliasing() {
        // Metadata fixture: names reflect the recorded slot shapes, not claims
        // that this account possesses these game images at a given density.
        let text = r#""appinfo" { "common" { "name" "Density fixture" "type" "Game"
            "store_asset_mtime" "1234567"
            "library_assets_full" {
                "library_capsule" {
                    "image" {
                        "zh-CN" "alias/library_capsule_zh-cn.jpg"
                        "schinese" "zh/library_capsule_schinese.jpg"
                        "english" "en/library_capsule.jpg"
                        "tchinese" "tw/library_capsule.jpg"
                    }
                    "image_2x" {
                        "zh-Hans" "dense/library_capsule.jpg"
                        "english" "en/library_capsule_2x.jpg"
                    }
                }
                "library_hero" { "image" {
                    "schinese" "wrong/library_hero_blur.jpg"
                    "english" "en/library_hero.jpg"
                } }
            }
        } }"#;
        let id = 4_001_770_015;
        let app = super::parse_localized_app(id, text, "schinese").unwrap();
        assert!(app.store_assets);
        assert!(app.artwork.iter().all(|p| !p.path.contains("hero_blur")));
        let round_trip: model::OwnedApp =
            serde_json::from_str(&serde_json::to_string(&app).unwrap()).unwrap();
        assert!(round_trip.artwork.iter().any(|p| p.language == "schinese"
            && p.double_density && p.path == "dense/library_capsule.jpg"));
        let art = &round_trip.artwork;
        let contract = model::art::catalog_slot;
        assert_eq!(contract("hash/game_capsule_2x_schinese.PNG"), Some("library_600x900.jpg"));
        assert_eq!(contract("hash/game_capsule_schinese_2x_2x.jpg"), None);
        assert_eq!(contract("hash/library_hero_blur_schinese.jpg"), None);
        assert_eq!(contract("hash/library_hero_schinese.jpg"), Some("library_hero.jpg"));
        model::art::replace_catalog(std::iter::once((id, art.as_slice())), || "english");
        // A PICS image_2x declaration with an ordinary basename stays in
        // the high-density local-cache tier rather than being inferred from its name.
        let tiers = model::art::catalog_paths_by_locale_and_density(
            id, "library_600x900.jpg", "schinese", true,
        );
        assert_eq!(tiers[0][0], vec!["dense/library_capsule.jpg".to_owned()]);
        assert_eq!(tiers[0][1], vec!["zh/library_capsule_schinese.jpg".to_owned()]);
        assert_eq!(tiers[1][0], vec!["en/library_capsule_2x.jpg".to_owned()]);
        let normal = model::art::capsule_for_locale(id, "schinese", false);
        let hi = model::art::capsule_for_locale(id, "schinese", true);
        assert_ne!(normal, hi);
        assert!(model::art::candidate_urls(&normal).unwrap()[0]
            .ends_with("/zh/library_capsule_schinese.jpg?t=1234567"));
        let sources = model::art::candidate_urls(&hi).unwrap();
        assert!(sources[0].ends_with("/dense/library_capsule.jpg?t=1234567"));
        assert!(sources[1].ends_with("/zh/library_capsule_schinese.jpg?t=1234567"));
        assert!(sources[2].ends_with("/en/library_capsule_2x.jpg?t=1234567"));
        assert!(sources.iter().all(|u| !u.contains("/tw/") && !u.contains("/alias/")));
        assert_eq!(model::art::portrait_paths_by_locale(id, "schinese", true)[0],
            ["dense/library_capsule.jpg", "zh/library_capsule_schinese.jpg"]);
        let hero = model::art::hero_for_locale(id, "schinese");
        let (slot, candidates) = model::art::candidate_urls_with_slot(&hero).unwrap();
        assert_eq!(slot, "library_hero.jpg");
        assert!(candidates[0].ends_with("/en/library_hero.jpg?t=1234567"));
        assert!(candidates.iter().all(|u| !u.contains("blur") && !u.contains("capsule")));
        let previous = super::Cache { parse_version: super::PREVIOUS_PARSE_VERSION + 14,
            apps: vec![app], packages: [(1, vec![id])].into(), ..Default::default() };
        let migrated = super::compatible_cache(previous).unwrap();
        assert!(migrated.apps.is_empty());
        assert_eq!(migrated.packages[&1], [id]);
    }

    #[test]
    fn artwork_version_changes_cache_keys_without_changing_locale_or_fallback_order() {
        let id = 4_001_770_014;
        let base = W177_PICS.replace("\"name\" \"Might", "\"store_asset_mtime\" \"1700000000\" \"name\" \"Might");
        let request = |text: &str| {
            let app = super::parse_localized_app(id, text, "schinese").unwrap();
            let round_trip: model::OwnedApp =
                serde_json::from_str(&serde_json::to_string(&app).unwrap()).unwrap();
            model::art::replace_catalog(std::iter::once((id, round_trip.artwork.as_slice())), || "schinese");
            model::art::capsule(id)
        };
        let old = request(&base);
        let new = request(&base.replace("1700000000", "1700000001"));
        assert_ne!(old, new);
        let old_urls = model::art::candidate_urls(&old).unwrap();
        let new_urls = model::art::candidate_urls(&new).unwrap();
        assert_eq!(old_urls.len(), 6);
        assert!(old_urls[0].ends_with("/bb/library_capsule_schinese.jpg?t=1700000000"));
        assert!(old_urls[1].ends_with("/aa/library_600x900.jpg?t=1700000000"));
        assert!(old_urls[2].ends_with("/library_600x900.jpg?t=1700000000"));
        assert_eq!(old_urls, new_urls.iter().map(|url| url.replace("1700000001", "1700000000")).collect::<Vec<_>>());
        assert_eq!(old_urls[3..], new_urls[3..]);
        assert!(new_urls[4..].iter().all(|url| url.ends_with("/portrait.png?v=2")));
        for invalid in ["0", "01700000001", "-1", "1700000001&t=2"] {
            assert!(model::art::candidate_urls(&new.replace("1700000001", invalid)).is_none());
        }
        let legacy = request(W177_PICS);
        assert_eq!(model::art::candidate_urls(&legacy).unwrap()[0],
            old_urls[0].trim_end_matches("?t=1700000000"));
    }

    #[test]
    fn legacy_art_without_language_uses_the_default() {
        let id = 4_001_770_011;
        let legacy: model::OwnedApp = serde_json::from_str(
            r#"{"app_id":4001770011,"name":"Old","kind":"game","launch":[],"art":["aa/header.jpg"]}"#,
        ).unwrap();
        assert_eq!(legacy.art, ["aa/header.jpg"]);
        assert!(legacy.artwork.is_empty());
        model::art::replace_catalog(std::iter::once((id, legacy.artwork.as_slice())), || "schinese");
        assert!(model::art::header(id).ends_with("/steam/apps/4001770011/header.jpg"));
    }

    #[test]
    fn finds_new_style_art() {
        let text = r#""appinfo" { "common" { "name" "Pack" "type" "DLC"
            "header_image" { "english" "3833/header.jpg" "russian" "77aa/header.jpg" "default" "def/header.jpg" }
            "library_assets_full" { "library_capsule" { "image" { "english" "ac2f/library_600x900.jpg" } }
                "library_logo" { "image" { "english" "logo.png" } } } } }"#;
        let id = 3891560;
        let app = super::parse_app(id, text).unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "english");
        let chain = model::art::candidate_urls(&model::art::header(id)).unwrap();
        assert_eq!(chain.len(), 4);
        assert!(chain[0].ends_with("/store_item_assets/steam/apps/3891560/3833/header.jpg"));
        assert!(chain[1].ends_with("/def/header.jpg"));
        assert!(chain[3].ends_with("/steam/apps/3891560/header.jpg"));
        let logo = model::art::candidate_urls(&model::art::logo(id)).unwrap();
        assert_eq!(logo.len(), 2);
        assert!(logo[1].ends_with("/steam/apps/3891560/logo.png"));
    }

    #[test]
    fn w11_appinfo_logo_position_is_per_app_and_legacy_cache_is_compatible() {
        use model::LibraryLogoAnchor::*;
        let data = |full: &str, compact: &str| format!(
            r#""appinfo" {{ "common" {{ "name" "Logo Fixture" "type" "Game"
                "library_assets_full" {{ "library_logo" {{ "logo_position" {{ "pinned_position" "{full}" }} }} }}
                "library_assets" {{ "logo_position" {{ "pinned_position" "{compact}" }} }}
            }} }}"#,
        );
        for (full, compact, expected) in [
            ("CenterCenter", "BottomLeft", Some(CenterCenter)),
            ("BottomLeft", "CenterCenter", Some(BottomLeft)),
            ("CenterTop", "", Some(CenterTop)),
            ("centerbottom", "", Some(CenterBottom)),
            ("bad value", " BottomLeft ", Some(BottomLeft)),
            (" CenterRight ", "", None),
        ] {
            let app = super::parse_app(42, &data(full, compact)).unwrap();
            assert_eq!(app.logo_anchor, expected);
            let encoded = serde_json::to_string(&app).unwrap();
            let restored: model::OwnedApp = serde_json::from_str(&encoded).unwrap();
            assert_eq!(restored.logo_anchor, expected);
        }
        let pre_w11: model::OwnedApp = serde_json::from_str(
            r#"{"app_id":42,"name":"Previous cache","kind":"game","launch":[]}"#,
        ).unwrap();
        assert_eq!(pre_w11.logo_anchor, None);
        assert!(!serde_json::to_string(&pre_w11).unwrap().contains("logo_anchor"));
    }

    #[test]
    fn parses_appinfo_text() {
        let text = r#""appinfo" { "appid" "440" "common" { "name" "Team Fortress 2" "type" "Game" }
            "config" { "launch" { "0" { "executable" "tf_win64.exe" "arguments" "-game tf"
            "config" { "oslist" "windows" } } } } }"#;
        let app = super::parse_app(440, text).unwrap();
        assert_eq!(app.name, "Team Fortress 2");
        assert_eq!(app.kind, "game");
        assert_eq!(app.launch[0].executable, "tf_win64.exe");
        assert_eq!(app.launch[0].beta_key, "");
    }

    #[test]
    fn parses_launch_betakey() {
        let text = r#""appinfo" { "appid" "1281930" "common" { "name" "tModLoader" "type" "Game" }
            "config" { "launch" {
                "0" { "executable" "tModLoader.exe" "config" { "betakey" "1.3-legacy" "oslist" "windows" } }
                "3" { "executable" "start-tModLoader.bat" "config" { "oslist" "windows" } }
                "5" { "executable" "start-tModLoader.sh" "config" { "oslist" "linux" } }
            } } }"#;
        let app = super::parse_app(1281930, text).unwrap();
        assert_eq!(app.launch.len(), 3);
        assert_eq!(app.launch[0].executable, "tModLoader.exe");
        assert_eq!(app.launch[0].beta_key, "1.3-legacy");
        assert_eq!(app.launch[1].executable, "start-tModLoader.bat");
        assert_eq!(app.launch[1].beta_key, "");
        assert_eq!(app.launch[2].executable, "start-tModLoader.sh");
        assert_eq!(app.launch[2].beta_key, "");
    }

    #[test]
    fn invalid_depot_references_never_become_base_content() {
        let info = vdf::parse(r#""depots" {
            "0" { "manifests" { "public" "1" } }
            "1" { "dlcappid" "bad" }
            "2" { "dlcappid" "4294967395" }
            "3" { "dlcappid" "99" "DLCAppID" "100" }
            "4" { "depotfromapp" "bad" }
            "5" { "dlcappid" "99" "sharedinstall" "0" }
            "6" { "sharedinstall" "1" }
            "7" { "dlcappid" "0" }
        }"#).unwrap();
        let depots = super::parse_depots(&info);
        assert_eq!(depots.iter().map(|d| (d.id, d.dlc_app, d.shared_install)).collect::<Vec<_>>(),
            [(4, None, true), (5, Some(99), false), (6, None, true)]);
    }

    #[test]
    fn parses_depot_realm() {
        let text = r#""appinfo" { "appid" "431960" "common" { "name" "Wallpaper Engine" "type" "Application" }
            "depots" {
                "431961" { "config" { "oslist" "windows" } "manifests" { "public" { "gid" "5060075082323178717" "size" "826555680" } } }
                "431966" { "config" { "realm" "steamchina" } "manifests" { "public" { "gid" "5369633619945201395" "size" "8190813" } } }
                "431967" { "config" { "realm" "steamglobal" } "manifests" { "public" { "gid" "12345" "size" "100" } } }
            } }"#;
        let app = super::parse_app(431960, text).unwrap();
        let d = |id: u32| app.depots.iter().find(|d| d.id == id).unwrap();
        assert_eq!(d(431961).realm, "");
        assert!(d(431961).is_global_realm());
        assert_eq!(d(431966).realm, "steamchina");
        assert!(!d(431966).is_global_realm());
        assert_eq!(d(431967).realm, "steamglobal");
        assert!(d(431967).is_global_realm());
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn app(id: AppId) -> OwnedApp {
        OwnedApp { app_id: id, kind: "game".into(), ..Default::default() }
    }

    #[test]
    fn incremental_requires_the_expected_generation_and_forward_watermark() {
        let mut reply = CMsgClientPicsChangesSinceResponse {
            since_change_number: Some(100), current_change_number: Some(100), ..Default::default()
        };
        assert!(incremental_from(&reply, 100));
        assert!(!incremental_from(&reply, 0));
        assert!(!incremental_from(&reply, 99));
        reply.current_change_number = Some(99);
        assert!(!incremental_from(&reply, 100));
        reply.current_change_number = None;
        assert!(!incremental_from(&reply, 100));
        reply.current_change_number = Some(101);
        assert!(incremental_from(&reply, 100));
        reply.force_full_package_update = Some(true);
        assert!(!incremental_from(&reply, 100));
        reply.force_full_package_update = None;
        reply.since_change_number = None;
        assert!(!incremental_from(&reply, 100));
    }

    #[test]
    fn checkpoint_preserves_other_owners_and_newer_disk_watermarks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pics.json");
        let next = Cache { owner: (1 << 32) | 17, change_number: 101, full_at: 50, ..Default::default() };
        let bytes = serde_json::to_vec(&next).unwrap();
        for (owner, change_number, full_at) in [(17, 100, 49), (next.owner, 102, 49), (next.owner, 100, 51)] {
            let prior = serde_json::to_vec(&Cache { owner, change_number, full_at, ..Default::default() }).unwrap();
            std::fs::write(&path, &prior).unwrap();
            assert!(!write_checkpoint(&path, &next, &bytes, || panic!("owner already present")).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), prior);
        }
        std::fs::write(&path, b"damaged").unwrap();
        assert!(!write_checkpoint(&path, &next, &bytes, || None).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"damaged");
        let old = b"{\"change_number\":100,\"full_at\":49}";
        std::fs::write(&path, old).unwrap();
        for owner in [None, Some(17)] {
            assert!(!write_checkpoint(&path, &next, &bytes, || owner).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), old);
        }
        assert!(write_checkpoint(&path, &next, &bytes, || Some(next.owner)).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(write_checkpoint(&path, &next, &bytes, || panic!("owner already present")).unwrap());
    }

    #[test]
    fn migrate_only_old_negative_cache_entries_on_this_platform() {
        let mut c = compatible_cache(Cache {
            owner: 1,
            parse_version: PREVIOUS_PARSE_VERSION,
            app_version: "fixture".into(), language: "english".into(), full_at: 42, change_number: 100,
            packages: BTreeMap::from([(1, vec![10, 11]), (2, vec![])]),
            apps: vec![app(10)], others: BTreeSet::from([11]),
        }).unwrap();
        assert_eq!(c.parse_version, PARSE_VERSION);
        assert_eq!((c.change_number, c.full_at), (100, 42));
        assert_eq!(c.app_version, "fixture");
        assert_eq!(stale_packages(&mut c, &[(1, 0), (2, 0)], &HashSet::new()), vec![(2, 0)]);
        assert_eq!(apps_to_fetch(&mut c, &HashSet::new()), vec![10,11]);
        assert!(c.apps.is_empty());
        c.others.insert(11);
        c.packages.insert(2, vec![]);
        let second = compatible_cache(c).unwrap();
        assert!(second.others.contains(&11));
        assert!(second.packages.contains_key(&2));
        // Base and single-lane caches must refetch app metadata after the schema merge.
        for version in [PREVIOUS_PARSE_VERSION + 2, PREVIOUS_PARSE_VERSION + 4, PREVIOUS_PARSE_VERSION + 6] {
            let migrated = compatible_cache(Cache { parse_version: version, apps: vec![app(10)],
                packages: BTreeMap::from([(1, vec![10])]), change_number: 100, ..Default::default() }).unwrap();
            assert!(migrated.apps.is_empty());
            assert_eq!(migrated.packages.get(&1), Some(&vec![10]));
            assert_eq!(migrated.change_number, 100);
        }
        // Old Linux-only rules and Windows-only rules must never be mixed.
        for version in [0, PREVIOUS_PARSE_VERSION - 1, PREVIOUS_PARSE_VERSION + 1, PARSE_VERSION + 1] {
            assert!(compatible_cache(Cache { parse_version: version, ..Default::default() }).is_none());
        }
    }

    #[test]
    fn gaps_retry_without_turning_a_partial_library_into_an_offline_replacement() {
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10, 11, 12, 13, 14])]),
            ..Default::default()
        };
        let mut non_game = app(12);
        non_game.kind = "config".into();
        let mut no_type = app(14);
        no_type.kind.clear();
        record_apps(&mut cache, vec![app(10), non_game, no_type], BTreeSet::from([13]));
        let gaps = Gaps::from_cache(&cache, &[(1, 0)]);
        assert!(!gaps.is_empty());
        // 11 had a transient HTTP failure. 14 had no usable type.
        assert_eq!(apps_to_fetch(&mut cache, &HashSet::new()), vec![11, 14]);
        assert_eq!(cache.others, BTreeSet::from([12, 13]));
        assert!(!gaps.preserves(&[app(10), app(11)], &cache.apps));
        // A change in count alone is not an error. 20 was refunded.
        assert!(gaps.preserves(&[app(10), app(20)], &cache.apps));
        // A new successful title cannot disguise a missing older title.
        assert!(!gaps.preserves(&[app(10), app(11)], &[app(10), app(30)]));
        record_apps(&mut cache, vec![app(11), app(14)], BTreeSet::new());
        let recovered = Gaps::from_cache(&cache, &[(1, 0)]);
        assert!(recovered.is_empty());
        assert!(recovered.preserves(&[app(10), app(11)], &cache.apps));
        assert!(apps_to_fetch(&mut cache, &HashSet::new()).is_empty());
    }

    #[tokio::test]
    async fn catalog_retry_uses_only_actual_gaps_and_never_fills_from_preview() {
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10, 11]), (2, vec![])]),
            apps: vec![app(10)],
            ..Default::default()
        };
        let licenses = [(1, 0), (2, 0), (3, 42)];
        let previous = HashSet::from([10, 11, 12]);
        assert!(!Gaps::from_cache(&cache, &licenses).is_empty());
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |missing| {
                assert_eq!(missing, &[(3, 42)]);
                Ok(BTreeMap::from([(3, vec![12])]))
            },
            |missing: Vec<AppId>| async move {
                assert_eq!(missing, [11, 12]);
                Ok((vec![app(11)], BTreeSet::from([12])))
            },
        ).await.unwrap();
        assert!(!Gaps::from_cache(&cache, &licenses).is_empty());
        assert_eq!(cache.apps.iter().map(|app| app.app_id).collect::<Vec<_>>(), [10, 11]);
        // An explicit unknown app-info response did not turn a formerly
        // visible licensed app into a revocation. Only its ID is retried.
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("already verified packages, including the empty one"),
            |missing: Vec<AppId>| async move {
                assert_eq!(missing, [12]);
                Ok((vec![app(12)], BTreeSet::new()))
            },
        ).await.unwrap();
        assert!(Gaps::from_cache(&cache, &licenses).is_empty());
    }

    #[tokio::test]
    async fn catalog_private_batches_survive_timeout_and_retry_only_remaining_coverage() {
        let ids: Vec<AppId> = (1..=600).collect();
        let licenses = [(1, 0)];
        let previous: HashSet<_> = ids.iter().copied().collect();
        let mut cache = Cache { packages: BTreeMap::from([(1, ids.clone())]), ..Default::default() };
        let timed = tokio::time::timeout(Duration::from_millis(50), fetch_catalog_batches(
            &mut cache, &ids, &previous, |chunk: Vec<AppId>| async move {
                if chunk[0] == 201 { std::future::pending::<()>().await; }
                Ok((chunk.iter().copied().map(app).collect(), BTreeSet::new()))
            },
        )).await;
        assert!(timed.is_err());
        let gaps = Gaps::from_cache(&cache, &licenses);
        assert!(!gaps.is_empty());
        assert_eq!(cache.apps.len(), 400);
        assert_eq!(gaps.apps, (201..=400).collect());
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("known packages must not be refetched"),
            |chunk: Vec<AppId>| async move {
                assert_eq!(chunk, (201..=400).collect::<Vec<_>>());
                Ok((chunk.iter().copied().map(app).collect(), BTreeSet::new()))
            },
        ).await.unwrap();
        assert!(Gaps::from_cache(&cache, &licenses).is_empty());
        assert_eq!(cache.apps.len(), 600);
        assert_eq!(catalog_budget(200, 30, 240), Duration::from_secs(30));
        assert_eq!(catalog_budget(21_427, 30, 240), Duration::from_secs(240));
    }

    #[tokio::test]
    async fn qa101_sized_catalog_completes_after_one_failed_batch_is_retried() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ids: Vec<AppId> = (1..=21_467).collect();
        let previous: HashSet<_> = (1..=21_073).collect();
        let licenses = [(1, 0)];
        let mut cache = Cache { packages: BTreeMap::from([(1, ids.clone())]), ..Default::default() };
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let (active_ref, peak_ref) = (&active, &peak);
        fetch_catalog_batches(&mut cache, &ids, &previous, move |chunk: Vec<AppId>| async move {
            peak_ref.fetch_max(active_ref.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            active_ref.fetch_sub(1, Ordering::SeqCst);
            if chunk[0] == 401 { return Err(Error::Other("synthetic CM failure".into())); }
            let mut rows: Vec<_> = chunk.iter().copied().map(app).collect();
            rows.push(app(30_000)); // unrequested response cannot satisfy any gap
            Ok((rows, BTreeSet::new()))
        }).await;
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!((2..=CATALOG_PARALLEL).contains(&peak.load(Ordering::SeqCst)));
        let gaps = Gaps::from_cache(&cache, &licenses);
        assert!(!gaps.is_empty());
        assert_eq!(gaps.apps, (401..=600).collect());
        assert_eq!(cache.apps.len(), 21_267);
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("already covered packages"),
            |chunk: Vec<AppId>| async move {
                assert_eq!(chunk, (401..=600).collect::<Vec<_>>());
                Ok((chunk.iter().copied().map(app).collect(), BTreeSet::new()))
            },
        ).await.unwrap();
        assert!(Gaps::from_cache(&cache, &licenses).is_empty());
        assert_eq!(cache.apps.len(), 21_467);
    }

    #[test]
    fn metadata_only_locators_are_not_coverage_and_need_verified_same_app_body() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let payload = b"\"appinfo\" { \"appid\" \"1\" \"common\" { \"name\" \"one\" \"type\" \"Game\" } }";
        let sha = Sha1::digest(payload).to_vec();
        let host = "clientconfig.akamai.steamstatic.com".to_owned();
        let meta = CMsgClientPicsProductInfoResponse {
            meta_data_only: Some(true), http_host: Some(host.clone()), unknown_appids: vec![2],
            apps: vec![
                AppInfo { appid: Some(1), sha: Some(sha.clone()), ..Default::default() },
                AppInfo { appid: Some(3), sha: Some(sha.clone()), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(4), sha: Some(vec![1]), ..Default::default() },
                AppInfo { appid: Some(5), buffer: Some(payload.to_vec()), ..Default::default() },
                AppInfo { appid: Some(99), sha: Some(sha.clone()), ..Default::default() },
            ], ..Default::default()
        };
        let terminal = CMsgClientPicsProductInfoResponse { unknown_appids: vec![1, 6], ..Default::default() };
        let (rows, remote, unknown) = app_info_rows(vec![(HashSet::from([1, 2, 3, 4, 5, 6]), vec![meta.clone(), meta, terminal])], "english", true);
        assert!(rows.is_empty());
        assert_eq!(remote, vec![(1, host, sha.clone())]);
        assert_eq!(unknown, BTreeSet::from([6]));
        let text = decode_and_verify_pics(payload, &sha).unwrap();
        assert_eq!(parse_localized_app(1, &text, "english").unwrap().app_id, 1);
        assert!(parse_localized_app(2, &text, "english").is_none());
        assert!(decode_and_verify_pics(b"wrong body", &sha).is_none());
    }

    #[test]
    fn a_missing_package_is_retried_but_an_explicit_empty_one_is_not() {
        let owned = [(1, 0), (2, 0), (3, 0)];
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10]), (2, vec![20])]),
            apps: vec![app(10), app(20)], ..Default::default()
        };
        record_packages(&mut cache, &owned[1..], BTreeMap::from([(3, vec![])]));
        assert!(apps_to_fetch(&mut cache, &HashSet::new()).is_empty());
        assert_eq!(stale_packages(&mut cache, &owned, &HashSet::new()), vec![(2, 0)]);
        assert_eq!(cache.apps.len(), 1);
        let gaps = Gaps::from_cache(&cache, &owned);
        assert!(!gaps.preserves(&[app(10), app(20)], &cache.apps));
        assert!(gaps.preserves(&[app(10)], &cache.apps));
        record_packages(&mut cache, &owned[1..2], BTreeMap::from([(2, vec![20])]));
        assert_eq!(apps_to_fetch(&mut cache, &HashSet::new()), vec![20]);
    }

    #[test]
    fn only_new_or_changed_things_are_fetched() {
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10, 11]), (2, vec![20]), (3, vec![30])]),
            apps: vec![app(10), app(11), app(20), app(30)],
            others: BTreeSet::from([12]),
            ..Default::default()
        };
        cache.packages.get_mut(&1).unwrap().push(12);
        // Package 3 refunded, package 4 new, package 2 changed.
        let licenses = [(1, 0), (2, 0), (4, 0)];
        let stale = stale_packages(&mut cache, &licenses, &HashSet::from([2]));
        assert_eq!(stale, vec![(2, 0), (4, 0)]);
        assert!(!cache.packages.contains_key(&3));
        // Package 2 now also has 21; package 4 brings 40.
        cache.packages.insert(2, vec![20, 21]);
        cache.packages.insert(4, vec![40]);
        // App 11 changed upstream; app 99 changed but isn't ours.
        let fetch = apps_to_fetch(&mut cache, &HashSet::from([11, 99]));
        assert_eq!(fetch, vec![11, 21, 40]);
        let kept: Vec<AppId> = cache.apps.iter().map(|a| a.app_id).collect();
        assert_eq!(kept, vec![10, 20], "30 is gone with its package, 11 is fetched again");
        assert_eq!(cache.others, BTreeSet::from([12]));
    }

    #[test]
    fn sparse_success_and_unknown_old_titles_are_not_complete() {
        let ids: Vec<AppId> = (1..=21_073).collect();
        let previous = ids.iter().copied().collect();
        let mut cache = Cache {
            packages: BTreeMap::from([(1, ids.clone())]),
            apps: ids.iter().copied().map(app).collect(),
            ..Default::default()
        };
        assert_eq!(apps_to_fetch(&mut cache, &previous), ids);
        record_catalog_apps(&mut cache, (1..=35).map(app).collect(), BTreeSet::from([36]), &previous);
        assert_eq!(cache.apps.len(), 35);
        let gaps = Gaps::from_cache(&cache, &[(1, 0)]);
        assert!(!gaps.is_empty());
        assert!(gaps.apps.contains(&36) && gaps.apps.contains(&21_073));
        assert!(!gaps.certified_empty());
        assert!(!gaps.preserves(&[app(1), app(36)], &[app(1), app(35)]));
        assert_eq!(apps_to_fetch(&mut cache, &HashSet::new()).len(), 21_073 - 35);
        record_catalog_apps(&mut cache, (36..=21_073).map(app).collect(), BTreeSet::new(), &previous);
        assert!(Gaps::from_cache(&cache, &[(1, 0)]).is_empty());
    }

    #[tokio::test]
    async fn qa104_sparse_successful_batches_do_not_replace_saved_catalog() {
        let ids: Vec<AppId> = (1..=21_467).collect();
        let previous: HashSet<_> = (1..=21_073).collect();
        let licenses = [(1, 0)];
        let mut cache = Cache { packages: BTreeMap::from([(1, ids.clone())]), ..Default::default() };
        // Both passes succeed at the transport level, but return only 44
        // then 23 additional rows. Neither a terminal reply nor a successful
        // retry may turn the 67-row projection into a replacement.
        fetch_catalog_batches(&mut cache, &ids, &previous, |chunk: Vec<AppId>| async move {
            Ok((chunk.into_iter().filter(|id| *id <= 44).map(app).collect(), BTreeSet::new()))
        }).await;
        assert_eq!(cache.apps.len(), 44);
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("already verified package"),
            |chunk: Vec<AppId>| async move {
                Ok((chunk.into_iter().filter(|id| *id <= 67).map(app).collect(), BTreeSet::new()))
            },
        ).await.unwrap();
        assert_eq!(cache.apps.len(), 67);
        let withdrawn = HashSet::new();
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn);
        assert_eq!(gaps.apps.len(), 21_400);
        assert_eq!(gaps.unexplained_previous.len(), 21_006);
        assert!(!gaps.is_empty() && !gaps.certified_empty());
        assert!(!gaps.preserves(&[app(1), app(21_073)], &cache.apps));
    }

    #[test]
    fn sparse_membership_without_verified_previous_packages_cannot_certify_removal() {
        let licenses = [(1, 0)];
        let previous = HashSet::from([10, 11, 12]);
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10])]),
            apps: vec![app(10)], ..Default::default()
        };
        // A legacy/ownerless PICS checkpoint supplied no verified old
        // package mapping. Even a self-consistent small reply is not enough.
        let withdrawn = withdrawn_apps(&BTreeMap::new(), &cache.packages, &licenses);
        assert!(Gaps::from_cache(&cache, &licenses).is_empty());
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn);
        assert_eq!(gaps.unexplained_previous, HashSet::from([11, 12]));
        assert!(!gaps.is_empty() && !gaps.certified_empty());
        assert!(!gaps.preserves(&[app(11)], &cache.apps));

        // The same shrink is legitimate when the prior memberships are
        // proven and the currently licensed package explicitly removed IDs.
        let prior = BTreeMap::from([(1, vec![10, 11, 12])]);
        let withdrawn = withdrawn_apps(&prior, &cache.packages, &licenses);
        assert_eq!(withdrawn, HashSet::from([11, 12]));
        assert!(Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn).is_empty());

        cache.apps.clear();
        cache.packages.insert(1, vec![]);
        assert!(!Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new()).certified_empty());
        let withdrawn = withdrawn_apps(&prior, &cache.packages, &licenses);
        let empty = Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn);
        assert!(empty.is_empty() && empty.certified_empty());
    }

    #[test]
    fn prior_library_app_non_library_projection_remains_an_unresolved_gap() {
        let previous = HashSet::from([10]);
        let mut cache = Cache { packages: BTreeMap::from([(1, vec![10, 11])]), ..Default::default() };
        let mut stale_type = app(10);
        stale_type.kind = "config".into();
        let mut non_library = app(11);
        non_library.kind = "config".into();
        record_catalog_apps(&mut cache, vec![stale_type, non_library], BTreeSet::from([10]), &previous);
        assert_eq!(cache.others, BTreeSet::from([11]));
        let gaps = Gaps::for_refresh(&cache, &[(1, 0)], &previous, &HashSet::new());
        assert_eq!(gaps.apps, HashSet::from([10]));
        assert!(!gaps.is_empty());
        record_catalog_apps(&mut cache, vec![app(10)], BTreeSet::new(), &previous);
        assert!(Gaps::for_refresh(&cache, &[(1, 0)], &previous, &HashSet::new()).is_empty());
    }

    #[tokio::test]
    async fn localized_schinese_inline_and_verified_http_use_same_refresh_locale() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let text = |id| format!(r#""appinfo" {{
            "appid" "{id}" "common" {{ "name" "English" "type" "Game"
            "name_localized" {{ "schinese" "合成中文名" "english" "English" }}
            "header_image" {{ "english" "en/header.jpg" "schinese" "zh/header.jpg" }} }}
        }}"#);
        let inline = text(101);
        let remote = text(102);
        let hash = Sha1::digest(remote.as_bytes()).to_vec();
        let wrong_body = text(999);
        let wrong_hash = Sha1::digest(wrong_body.as_bytes()).to_vec();
        let reply = CMsgClientPicsProductInfoResponse {
            http_host: Some("fixture.example".into()),
            apps: vec![
                AppInfo { appid: Some(101), buffer: Some(inline.into_bytes()), ..Default::default() },
                AppInfo { appid: Some(102), sha: Some(hash), ..Default::default() },
                AppInfo { appid: Some(103), sha: Some(wrong_hash), ..Default::default() },
                AppInfo { appid: Some(104), sha: Some(vec![1; 20]), ..Default::default() },
            ], ..Default::default()
        };
        let (rows, unknown) = resolve_app_info_rows(
            vec![(HashSet::from([101, 102, 103, 104]), vec![reply])],
            "schinese", true, |id, host, sha| {
                assert_eq!(host, "fixture.example");
                let bytes = if id == 103 { wrong_body.clone() } else { remote.clone() };
                async move { decode_and_verify_pics(bytes.as_bytes(), &sha) }
            },
        ).await;
        assert!(unknown.is_empty());
        assert_eq!(rows.iter().map(|a| a.app_id).collect::<BTreeSet<_>>(), BTreeSet::from([101, 102]));
        assert!(rows.iter().all(|a| a.name == "合成中文名" && a.art == ["zh/header.jpg"]));
        assert!(rows.iter().all(|a| a.artwork.iter().any(|p| p.language == "schinese" && p.path == "zh/header.jpg")));
    }

    #[test]
    fn verified_memberships_can_shrink_or_empty_without_revoking_a_missing_package() {
        let prior = BTreeMap::from([(1, vec![10, 11]), (2, vec![20]), (3, vec![30, 11])]);
        let licenses = [(1, 0), (2, 0)];
        let observed = BTreeMap::from([(1, vec![11])]); // package 2 did not answer.
        assert_eq!(withdrawn_apps(&prior, &observed, &licenses), HashSet::from([10, 30]));
        let empty = BTreeMap::from([(1, vec![]), (2, vec![])]);
        assert_eq!(withdrawn_apps(&prior, &empty, &licenses), HashSet::from([10, 11, 20, 30]));
        assert!(Gaps::from_cache(&Cache { packages: empty, ..Default::default() }, &licenses).certified_empty());
        assert!(Gaps::from_cache(&Cache::default(), &[]).certified_empty());
        assert!(!Gaps::from_cache(&Cache::default(), &licenses).certified_empty());
        assert!(cache_for_owner(17, Cache { owner: (1 << 32) | 17, ..Default::default() }).is_none());
        assert!(cache_for_owner(17, Cache::default()).is_none());
        assert!(cache_for_owner(17, Cache { owner: 17, ..Default::default() }).is_some());
    }

    #[test]
    fn package_rows_need_explicit_valid_appids() {
        let mut body = vec![1, 0, 0, 0];
        body.extend_from_slice(b"\x001\x00\x00appids\x00\x08\x08\x08");
        assert_eq!(decode_package_apps(&body), Some(vec![]));
        let mut body = vec![1, 0, 0, 0];
        body.extend_from_slice(b"\x001\x00\x00appids\x00\x010\x00440\x00\x08\x08\x08");
        assert_eq!(decode_package_apps(&body), Some(vec![440]));
        let mut invalid = vec![1, 0, 0, 0];
        invalid.extend_from_slice(b"\x001\x00\x00appids\x00\x010\x00bad\x00\x08\x08\x08");
        assert_eq!(decode_package_apps(&invalid), None);
        assert_eq!(decode_package_apps(&body[..body.len()-3]), None);
        assert_eq!(decode_package_apps(b"\x01\x00\x00\x00\x001\x00\x08\x08"), None);
        assert_eq!(decode_package_apps(b"\x01\x00\x00\x00\x08"), None);
    }

    #[test]
    fn nothing_changed_fetches_nothing() {
        let mut cache = Cache { packages: BTreeMap::from([(1, vec![10])]), apps: vec![app(10)], ..Default::default() };
        assert!(stale_packages(&mut cache, &[(1, 0)], &HashSet::new()).is_empty());
        assert!(apps_to_fetch(&mut cache, &HashSet::new()).is_empty());
        assert_eq!(cache.apps.len(), 1);
    }

    #[test]
    fn validates_pics_http_host_and_verifies_appinfo_sha1() {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;

        assert!(is_valid_http_host("clientconfig.akamai.steamstatic.com"));
        assert!(is_valid_http_host("steamcache.local:8443"));
        assert!(is_valid_http_host("127.0.0.1:443"));
        assert!(!is_valid_http_host(""));
        assert!(!is_valid_http_host("evil.com/../../etc"));
        assert!(!is_valid_http_host("user:pass@evil.com"));
        assert!(!is_valid_http_host("evil.com?query=1"));
        assert!(!is_valid_http_host("evil.com#frag"));
        assert!(!is_valid_http_host("evil..com"));
        assert!(!is_valid_http_host("evil.com:0"));
        assert!(!is_valid_http_host("evil.com:99999"));
        assert!(!is_valid_http_host("evil.com:80:80"));

        let vdf_body = b"\"appinfo\"\n{\n\t\"appid\"\t\"440\"\n}\n";
        let mut with_nul = vdf_body.to_vec();
        with_nul.push(0);

        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&with_nul).unwrap();
        let gz_bytes = enc.finish().unwrap();

        // Valve PICS sha = 20-byte SHA-1 of uncompressed VDF without trailing NUL.
        let pics_sha: [u8; 20] = Sha1::digest(vdf_body).into();
        let gz_sha: [u8; 20] = Sha1::digest(&gz_bytes).into();

        let decoded = decode_and_verify_pics(&gz_bytes, &pics_sha).expect("valid Valve PICS .txt.gz should verify");
        assert_eq!(decoded.trim_end_matches('\0').as_bytes(), vdf_body);

        let decoded_gz_sha = decode_and_verify_pics(&gz_bytes, &gz_sha).expect("direct .txt.gz SHA-1 should also verify");
        assert_eq!(decoded_gz_sha.trim_end_matches('\0').as_bytes(), vdf_body);

        // Empty, short, or mismatched SHA-1 MUST be rejected.
        assert!(decode_and_verify_pics(&gz_bytes, &[]).is_none());
        assert!(decode_and_verify_pics(&gz_bytes, &pics_sha[..19]).is_none());
        let mut wrong_sha = pics_sha;
        wrong_sha[0] ^= 0x55;
        assert!(decode_and_verify_pics(&gz_bytes, &wrong_sha).is_none());

        // Tampered .txt.gz MUST be rejected.
        let mut tampered_enc = GzEncoder::new(Vec::new(), Compression::default());
        tampered_enc.write_all(b"\"appinfo\"\n{\n\t\"appid\"\t\"666\"\n}\n\0").unwrap();
        let tampered_gz = tampered_enc.finish().unwrap();
        assert!(decode_and_verify_pics(&tampered_gz, &pics_sha).is_none());

        // `fetch_http` rejects invalid host or non-20-byte sha before touching the network.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let client = reqwest::Client::new();
            assert!(fetch_http(&client, "evil.com/escape", 440, &pics_sha).await.is_none());
            assert!(fetch_http(&client, "127.0.0.1:1", 440, &[]).await.is_none());
        });
    }
}

#[cfg(test)]
mod w177_library_tests {
    use super::*;
    #[test]
    fn w177_pic_keys_and_account_acquisition() {
        let app = parse_app(11, r#""appinfo" { "common" { "type" "game" "steam_release_date" "123" "review_percentage" "87" "metacritic_score" "79" } }"#).unwrap();
        assert_eq!((app.library_sort.release, app.library_sort.review_percent, app.library_sort.metacritic), (Some(123), Some(87), Some(79)));
        let packages = BTreeMap::from([(1, vec![11,12]), (2, vec![11]), (3, vec![13])]);
        assert_eq!(first_acquisition(&packages, &[(1, 120),(2, 100),(3, 0),(4,90)]), HashMap::from([(11,100),(12,120)]));
    }
}
